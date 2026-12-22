//! HTTP media downloader with hard integrity verification, real `.part`
//! positioned-write resume lifecycle, dynamic concurrent range chunking,
//! mid-download HTTP 403 URL refresh, strict `Content-Range` validation,
//! HLS fragment streaming, hardened subtitle downloading (VTT/SRT/JSON3),
//! and atomic `ffmpeg` muxing/clipping/transcoding.

pub mod hls;
pub mod io;
pub mod part_meta;
pub mod range;
pub mod subtitles;

#[cfg(test)]
mod tests;

pub use io::sanitize_filename;
pub use subtitles::{json3_to_vtt, vtt_to_srt, SubtitleDownloadResult};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use mh_core::SelectedStream;
use mh_net::{NetClient, RedactedUrl};
use mh_types::classify_io_error;
use mh_types::{MediaFormat, PluginError, PluginResult};
use part_meta::PartMeta;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use tokio::fs;
use tokio::sync::{mpsc, Semaphore};
use tracing::{debug, warn};

use crate::mux::{
    audio_output_extension, choose_mux_extension_with_pref, mux_video_audio_with_extras,
    remux_single_with_extras, MuxExtras,
};
use crate::progress::{DownloadPhase, DownloadProgress};

use io::{make_meta_path, make_part_path, validate_and_commit_part, verify_file_integrity};
use range::RangeRunError;

/// Maximum per-chunk / per-fragment retry attempts on transient network or 5xx/429 errors.
pub(crate) const MAX_CHUNK_RETRIES: u32 = 6;

/// Maximum mid-download URL refreshes attempted after HTTP 403 Forbidden.
pub(crate) const MAX_URL_REFRESHES: u32 = 2;

/// Base backoff duration for chunk/fragment retries.
pub(crate) const CHUNK_RETRY_BASE_MS: u64 = 1_000;

/// Default delay in milliseconds between consecutive subtitle track fetches (avoids HTTP 429).
pub const DEFAULT_SUBTITLE_SLEEP_MS: u64 = 1_200;

/// Monotonic counter for unique `.part.meta.*.tmp` / subtitle atomic save files.
pub(crate) static META_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Fresh stream coordinates returned by [`UrlRefresher::refresh`] when an upstream
/// signed media URL expires (HTTP 403) mid-download.
#[derive(Debug, Clone)]
pub struct RefreshedStream {
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub send_cookies: bool,
}

/// Async callback invoked by [`Downloader`] when a media stream returns HTTP 403
/// mid-download, allowing seamless `.part` resume with a freshly extracted URL.
#[async_trait]
pub trait UrlRefresher: Send + Sync {
    async fn refresh(&self, format_id: &str) -> PluginResult<RefreshedStream>;
}

/// Configuration controlling concurrency, chunk sizing, resume, subtitle pacing, and muxing.
#[derive(Debug, Clone)]
pub struct DownloadOptions {
    /// Maximum concurrent range or fragment requests (default: `4`).
    pub concurrency: usize,
    /// Base byte size per range chunk (default: 1 MiB; dynamically scaled for large files).
    pub chunk_size_bytes: u64,
    /// Path or binary name of `ffmpeg` (default: `"ffmpeg"`).
    pub ffmpeg_bin: String,
    /// Resume from existing `.part` files when `true` (default: `true`).
    pub resume: bool,
    /// Inter-track pacing delay in milliseconds for subtitle downloads (default: `1200` ms).
    pub subtitle_sleep_ms: u64,
    /// Optional global download bandwidth cap in bytes per second.
    pub rate_limit_bps: Option<u64>,
    /// Polling interval override for live HLS playlists in milliseconds
    /// (`None` derives it from `#EXT-X-TARGETDURATION`, clamped to 1–15 s).
    pub live_poll_interval_ms: Option<u64>,
    /// Optional maximum live recording duration in seconds (`None` records until
    /// `#EXT-X-ENDLIST`, stall timeout, or Ctrl-C).
    pub live_max_duration_secs: Option<u64>,
    /// Optional stall timeout in seconds for live HLS playlists when no new segments
    /// arrive across consecutive polls (default: `Some(120)`).
    pub live_stall_timeout_secs: Option<u64>,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            concurrency: 4,
            chunk_size_bytes: 1024 * 1024,
            ffmpeg_bin: "ffmpeg".to_string(),
            resume: true,
            subtitle_sleep_ms: DEFAULT_SUBTITLE_SLEEP_MS,
            rate_limit_bps: None,
            live_poll_interval_ms: None,
            live_max_duration_secs: None,
            live_stall_timeout_secs: Some(120),
        }
    }
}

/// Global byte-rate throttle shared by concurrent download workers.
#[derive(Debug)]
pub(crate) struct RateLimiter {
    rate_bps: u64,
    start: tokio::time::Instant,
    transferred: std::sync::Mutex<u64>,
}

impl RateLimiter {
    pub(crate) fn new(rate_bps: u64) -> Self {
        Self {
            rate_bps: rate_bps.max(1),
            start: tokio::time::Instant::now(),
            transferred: std::sync::Mutex::new(0),
        }
    }

    /// Accounts `bytes` against the budget and sleeps until the transfer schedule allows them.
    pub(crate) async fn consume(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let due = {
            let mut total = match self.transferred.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            *total = total.saturating_add(bytes);
            let secs = *total as f64 / self.rate_bps as f64;
            if !secs.is_finite() || secs <= 0.0 {
                return;
            }
            let clamped = secs.min(86_400.0 * 365.0);
            let Some(due) = self
                .start
                .checked_add(std::time::Duration::from_secs_f64(clamped))
            else {
                return;
            };
            due
        };
        let now = tokio::time::Instant::now();
        if due > now {
            tokio::time::sleep_until(due).await;
        }
    }
}

/// Async downloader backed by [`NetClient`].
#[derive(Debug, Clone)]
pub struct Downloader {
    pub(crate) net: NetClient,
    pub(crate) options: DownloadOptions,
    /// Global cap on simultaneous byte-range requests across *all* formats
    /// (adaptive video + audio download concurrently, so a per-format cap
    /// alone would double the connection count against googlevideo).
    pub(crate) range_gate: Arc<Semaphore>,
}

impl Downloader {
    /// Creates a new `Downloader` sharing the given [`NetClient`].
    pub fn new(net: NetClient, options: DownloadOptions) -> Self {
        let range_gate = Arc::new(Semaphore::new(options.concurrency.max(1)));
        Self {
            net,
            options,
            range_gate,
        }
    }

    async fn is_already_complete(
        &self,
        path: &Path,
        expected_len: Option<u64>,
        container: &str,
    ) -> bool {
        if !self.options.resume {
            return false;
        }
        let part_path = make_part_path(path);
        if fs::metadata(&part_path).await.is_ok() {
            return false;
        }
        verify_file_integrity(path, expected_len, container)
            .await
            .is_ok()
    }

    /// Downloads a [`SelectedStream`] into `output_dir` using `base_name`.
    pub async fn download_selected(
        &self,
        selected: &SelectedStream,
        output_dir: &Path,
        base_name: &str,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<PathBuf> {
        self.download_selected_with_refresher(
            selected,
            output_dir,
            base_name,
            &MuxExtras::default(),
            None,
            None,
            progress_tx,
        )
        .await
    }

    /// Downloads a [`SelectedStream`] into `output_dir` using `base_name`, optionally
    /// embedding chapters/subtitles, overriding container/codec, or trimming a section.
    pub async fn download_selected_with_extras(
        &self,
        selected: &SelectedStream,
        output_dir: &Path,
        base_name: &str,
        extras: &MuxExtras,
        duration_secs: Option<u64>,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<PathBuf> {
        self.download_selected_with_refresher(
            selected,
            output_dir,
            base_name,
            extras,
            duration_secs,
            None,
            progress_tx,
        )
        .await
    }

    /// Downloads a [`SelectedStream`] with full [`MuxExtras`] and an optional
    /// [`UrlRefresher`] for seamless mid-download HTTP 403 recovery.
    #[allow(clippy::too_many_arguments)]
    pub async fn download_selected_with_refresher(
        &self,
        selected: &SelectedStream,
        output_dir: &Path,
        base_name: &str,
        extras: &MuxExtras,
        duration_secs: Option<u64>,
        refresher: Option<&Arc<dyn UrlRefresher>>,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<PathBuf> {
        fs::create_dir_all(output_dir)
            .await
            .map_err(classify_io_error)?;
        let safe_stem = sanitize_filename(base_name);
        match selected {
            SelectedStream::Progressive(fmt) => {
                let src_ext = effective_container(fmt);
                let final_ext = extras.merge_format.extension().unwrap_or(src_ext);
                let src_path = if src_ext == final_ext {
                    output_dir.join(format!("{safe_stem}.{src_ext}"))
                } else {
                    output_dir.join(format!("{safe_stem}.progressive.{src_ext}"))
                };
                let dest = output_dir.join(format!("{safe_stem}.{final_ext}"));
                let check_src = if fmt.is_hls { "hls" } else { src_ext };
                if !self
                    .is_already_complete(
                        &src_path,
                        fmt.content_length.filter(|&n| n > 0),
                        check_src,
                    )
                    .await
                {
                    self.download_format_with_refresher(
                        fmt,
                        &src_path,
                        "progressive",
                        refresher,
                        progress_tx.clone(),
                    )
                    .await?;
                } else {
                    debug!(path = %src_path.display(), "progressive file already complete; skipping download");
                }
                if !extras.is_empty() || src_path != dest {
                    emit_phase(&progress_tx, "mux", DownloadPhase::Muxing, 0, None);
                    remux_single_with_extras(
                        &self.options.ffmpeg_bin,
                        &src_path,
                        &dest,
                        extras,
                        duration_secs,
                    )
                    .await?;
                    verify_file_integrity(&dest, None, final_ext).await?;
                    if src_path != dest {
                        let _ = fs::remove_file(&src_path).await;
                    }
                }
                emit_phase(
                    &progress_tx,
                    "progressive",
                    DownloadPhase::Finished,
                    0,
                    None,
                );
                Ok(dest)
            }
            SelectedStream::AudioOnly(fmt) => {
                let src_ext = effective_container(fmt);
                let final_ext = audio_output_extension(src_ext, extras.audio_codec);
                let src_path = if src_ext == final_ext {
                    output_dir.join(format!("{safe_stem}.{src_ext}"))
                } else {
                    output_dir.join(format!("{safe_stem}.audio_src.{src_ext}"))
                };
                let dest = output_dir.join(format!("{safe_stem}.{final_ext}"));
                let check_src = if fmt.is_hls { "hls" } else { src_ext };
                if !self
                    .is_already_complete(
                        &src_path,
                        fmt.content_length.filter(|&n| n > 0),
                        check_src,
                    )
                    .await
                {
                    self.download_format_with_refresher(
                        fmt,
                        &src_path,
                        "audio",
                        refresher,
                        progress_tx.clone(),
                    )
                    .await?;
                } else {
                    debug!(path = %src_path.display(), "audio file already complete; skipping download");
                }
                if !extras.is_empty() || src_path != dest {
                    emit_phase(&progress_tx, "mux", DownloadPhase::Muxing, 0, None);
                    remux_single_with_extras(
                        &self.options.ffmpeg_bin,
                        &src_path,
                        &dest,
                        extras,
                        duration_secs,
                    )
                    .await?;
                    verify_file_integrity(&dest, None, final_ext).await?;
                    if src_path != dest {
                        let _ = fs::remove_file(&src_path).await;
                    }
                }
                emit_phase(&progress_tx, "audio", DownloadPhase::Finished, 0, None);
                Ok(dest)
            }
            SelectedStream::VideoAndAudio { video, audio } => {
                let v_ext = effective_container(video);
                let a_ext = effective_container(audio);
                let video_tmp = output_dir.join(format!("{safe_stem}.video.{v_ext}"));
                let audio_tmp = output_dir.join(format!("{safe_stem}.audio.{a_ext}"));
                let final_ext = choose_mux_extension_with_pref(v_ext, a_ext, extras.merge_format);
                let final_path = output_dir.join(format!("{safe_stem}.{final_ext}"));

                if extras.is_empty() && self.is_already_complete(&final_path, None, final_ext).await
                {
                    debug!(path = %final_path.display(), "muxed output already complete; skipping");
                    emit_phase(&progress_tx, "mux", DownloadPhase::Finished, 0, None);
                    return Ok(final_path);
                }

                let video_ready = self
                    .is_already_complete(
                        &video_tmp,
                        video.content_length.filter(|&n| n > 0),
                        if video.is_hls { "hls" } else { v_ext },
                    )
                    .await;
                let audio_ready = self
                    .is_already_complete(
                        &audio_tmp,
                        audio.content_length.filter(|&n| n > 0),
                        if audio.is_hls { "hls" } else { a_ext },
                    )
                    .await;

                match (video_ready, audio_ready) {
                    (true, true) => {
                        debug!(
                            video = %video_tmp.display(),
                            audio = %audio_tmp.display(),
                            "both sibling streams already complete; skipping straight to mux"
                        );
                    }
                    (true, false) => {
                        debug!(video = %video_tmp.display(), "video sibling already complete; resuming audio only");
                        self.download_format_with_refresher(
                            audio,
                            &audio_tmp,
                            "audio",
                            refresher,
                            progress_tx.clone(),
                        )
                        .await?;
                    }
                    (false, true) => {
                        debug!(audio = %audio_tmp.display(), "audio sibling already complete; resuming video only");
                        self.download_format_with_refresher(
                            video,
                            &video_tmp,
                            "video",
                            refresher,
                            progress_tx.clone(),
                        )
                        .await?;
                    }
                    (false, false) => {
                        // Download adaptive video and audio concurrently.
                        tokio::try_join!(
                            self.download_format_with_refresher(
                                video,
                                &video_tmp,
                                "video",
                                refresher,
                                progress_tx.clone(),
                            ),
                            self.download_format_with_refresher(
                                audio,
                                &audio_tmp,
                                "audio",
                                refresher,
                                progress_tx.clone(),
                            ),
                        )?;
                    }
                }

                emit_phase(&progress_tx, "mux", DownloadPhase::Muxing, 0, None);
                let mux_result = async {
                    mux_video_audio_with_extras(
                        &self.options.ffmpeg_bin,
                        &video_tmp,
                        &audio_tmp,
                        &final_path,
                        extras,
                        duration_secs,
                    )
                    .await?;
                    verify_file_integrity(&final_path, None, final_ext).await?;
                    Ok::<(), PluginError>(())
                }
                .await;
                let _ = fs::remove_file(&video_tmp).await;
                let _ = fs::remove_file(&audio_tmp).await;
                if let Err(err) = mux_result {
                    let _ = fs::remove_file(&final_path).await;
                    return Err(err);
                }
                emit_phase(&progress_tx, "mux", DownloadPhase::Finished, 0, None);
                Ok(final_path)
            }
        }
    }

    /// Downloads a single [`MediaFormat`] to `dest_path` via a `.part` file,
    /// verifying non-zero size, expected length, and container magic bytes before commit.
    pub async fn download_format(
        &self,
        format: &MediaFormat,
        dest_path: &Path,
        label: &str,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<PathBuf> {
        self.download_format_with_refresher(format, dest_path, label, None, progress_tx)
            .await
    }

    /// Downloads a single [`MediaFormat`] to `dest_path` with optional HTTP 403 mid-download
    /// URL refresh so expired signed URLs resume seamlessly from `.part` + `.part.meta`.
    pub async fn download_format_with_refresher(
        &self,
        format: &MediaFormat,
        dest_path: &Path,
        label: &str,
        refresher: Option<&Arc<dyn UrlRefresher>>,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<PathBuf> {
        if format.is_hls {
            return self
                .download_hls_format(format, dest_path, label, refresher, progress_tx)
                .await;
        }

        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent).await?;
        }
        let part_path = make_part_path(dest_path);
        let meta_path = make_meta_path(&part_path);

        if !self.options.resume {
            let _ = fs::remove_file(&part_path).await;
            let _ = fs::remove_file(&meta_path).await;
        }

        let mut current_url = format.url.clone();
        let mut current_extra_headers = format.headers.clone();
        let mut current_send_cookies = format.send_cookies;
        let mut refreshes_used: u32 = 0;

        loop {
            let existing_meta = if self.options.resume || refreshes_used > 0 {
                PartMeta::load(&meta_path).await
            } else {
                None
            };
            let existing_len = if self.options.resume || refreshes_used > 0 {
                fs::metadata(&part_path).await.map(|m| m.len()).unwrap_or(0)
            } else {
                0
            };

            if refreshes_used == 0 {
                let initial_bytes = existing_meta
                    .as_ref()
                    .map(PartMeta::completed_bytes)
                    .unwrap_or(existing_len);
                emit_phase(
                    &progress_tx,
                    label,
                    DownloadPhase::Starting,
                    initial_bytes,
                    format.content_length.filter(|&n| n > 0),
                );
            }

            let headers = Self::build_headers(&current_extra_headers)?;

            // Use concurrent positioned byte-ranges whenever total_len > 0 is known
            // AND either we are starting fresh or resuming an existing `.part.meta` session.
            let can_use_ranges = existing_meta.is_some() || existing_len == 0;
            if can_use_ranges {
                let probed = match format.content_length {
                    Some(total) if total > 0 => Some(total),
                    _ => {
                        self.probe_range_support(&current_url, &headers, current_send_cookies)
                            .await
                    }
                };
                if let Some(total_len) = probed.filter(|&n| n > 0) {
                    debug!(
                        url = %RedactedUrl(&current_url),
                        total_len,
                        concurrency = self.options.concurrency,
                        resuming = existing_meta.is_some(),
                        send_cookies = current_send_cookies,
                        refreshes_used,
                        "using dynamic positioned byte-range download"
                    );
                    match self
                        .download_concurrent_ranges(
                            &current_url,
                            &headers,
                            current_send_cookies,
                            &part_path,
                            &meta_path,
                            total_len,
                            existing_meta,
                            format.resume_key.as_deref(),
                            label,
                            progress_tx.clone(),
                        )
                        .await
                    {
                        Ok(()) => {
                            validate_and_commit_part(
                                &part_path,
                                &meta_path,
                                dest_path,
                                Some(total_len),
                                &format.container,
                            )
                            .await?;
                            return Ok(dest_path.to_path_buf());
                        }
                        Err(RangeRunError::UrlExpired { status }) => {
                            if let Some(r) = refresher {
                                if refreshes_used < MAX_URL_REFRESHES {
                                    refreshes_used += 1;
                                    warn!(
                                        label,
                                        format_id = %format.format_id,
                                        status,
                                        attempt = refreshes_used,
                                        "stream returned HTTP {status} mid-download; refreshing signed URL and resuming .part"
                                    );
                                    let refreshed = r.refresh(&format.format_id).await?;
                                    current_url = refreshed.url;
                                    current_extra_headers = refreshed.headers;
                                    current_send_cookies = refreshed.send_cookies;
                                    continue;
                                }
                            }
                            return Err(PluginError::Network {
                                message: format!(
                                    "range download returned HTTP {status} (URL expired; refreshes used: {refreshes_used})"
                                ),
                                status: Some(status),
                                retryable: false,
                            });
                        }
                        Err(RangeRunError::ServerIgnoredRange) => {
                            warn!(
                                url = %RedactedUrl(&current_url),
                                "server ignored Range requests (HTTP 200); falling back to single stream"
                            );
                            let _ = fs::remove_file(&meta_path).await;
                            let _ = fs::remove_file(&part_path).await;
                        }
                        Err(RangeRunError::Fatal(err)) => {
                            // NEVER delete `.part` or `.part.meta` on transient or mid-download errors,
                            // so the next invocation resumes from all completed chunks on disk.
                            return Err(err);
                        }
                    }
                }
            }

            let meta_exists = fs::try_exists(&meta_path).await.unwrap_or(false);
            let single_existing = if (self.options.resume || refreshes_used > 0) && !meta_exists {
                fs::metadata(&part_path).await.map(|m| m.len()).unwrap_or(0)
            } else {
                0
            };
            match self
                .download_single_stream(
                    &current_url,
                    &headers,
                    current_send_cookies,
                    &part_path,
                    single_existing,
                    format.content_length.filter(|&n| n > 0),
                    label,
                    progress_tx.clone(),
                )
                .await
            {
                Ok(expected_len) => {
                    validate_and_commit_part(
                        &part_path,
                        &meta_path,
                        dest_path,
                        expected_len,
                        &format.container,
                    )
                    .await?;
                    return Ok(dest_path.to_path_buf());
                }
                Err(PluginError::Network {
                    status: Some(403), ..
                }) if refresher.is_some() && refreshes_used < MAX_URL_REFRESHES => {
                    if let Some(r) = refresher {
                        refreshes_used += 1;
                        warn!(
                            label,
                            format_id = %format.format_id,
                            attempt = refreshes_used,
                            "single-stream download returned HTTP 403; refreshing signed URL and resuming .part"
                        );
                        let refreshed = r.refresh(&format.format_id).await?;
                        current_url = refreshed.url;
                        current_extra_headers = refreshed.headers;
                        current_send_cookies = refreshed.send_cookies;
                        continue;
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// Downloads a small auxiliary file (e.g. a thumbnail) through the validated
    /// `NetClient` streaming policy and writes it atomically to `dest`.
    pub async fn download_sidecar(&self, url: &str, dest: &Path) -> PluginResult<()> {
        let headers = HeaderMap::new();
        let resp = self
            .net
            .stream_get(url, &headers, false)?
            .send()
            .await
            .map_err(|err| PluginError::Network {
                message: format!("sidecar download failed: {err}"),
                status: err.status().map(|s| s.as_u16()),
                retryable: true,
            })?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            return Err(PluginError::Network {
                message: format!("sidecar download returned HTTP {status}"),
                status: Some(status),
                retryable: status >= 500 || status == 429,
            });
        }
        let body = mh_net::read_body_bounded(resp, 16 * 1024 * 1024).await?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).await?;
        }
        let mut os = dest.as_os_str().to_os_string();
        os.push(format!(".tmp.{}", std::process::id()));
        let tmp = PathBuf::from(os);
        fs::write(&tmp, &body).await?;
        fs::rename(&tmp, dest).await?;
        Ok(())
    }

    /// Converts caller-supplied extra headers into a `HeaderMap`.
    ///
    /// Cookie policy (jar injection and `Cookie` stripping for cookie-free clients)
    /// is applied centrally by [`mh_net::NetClient::stream_get`] / `stream_head`, so
    /// this helper only validates and copies the per-format headers.
    pub(crate) fn build_headers(extra: &BTreeMap<String, String>) -> PluginResult<HeaderMap> {
        let mut map = HeaderMap::new();
        for (name, value) in extra {
            let hname = HeaderName::from_bytes(name.as_bytes()).map_err(|err| {
                PluginError::Other(format!("invalid download header '{name}': {err}"))
            })?;
            let hval = HeaderValue::from_str(value).map_err(|err| {
                PluginError::Other(format!("invalid download header value for '{name}': {err}"))
            })?;
            map.insert(hname, hval);
        }
        Ok(map)
    }
}

fn effective_container(fmt: &MediaFormat) -> &str {
    if fmt.is_hls && fmt.container.eq_ignore_ascii_case("m3u8") {
        "ts"
    } else {
        fmt.container.as_str()
    }
}

pub(crate) fn emit_phase(
    tx: &Option<mpsc::Sender<DownloadProgress>>,
    label: &str,
    phase: DownloadPhase,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
) {
    if let Some(tx) = tx {
        let _ = tx.try_send(DownloadProgress {
            label: label.to_string(),
            phase,
            downloaded_bytes,
            total_bytes,
            speed_bps: 0.0,
        });
    }
}

pub(crate) fn emit_progress(
    tx: &Option<mpsc::Sender<DownloadProgress>>,
    label: &str,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    started_at: Instant,
) {
    if let Some(tx) = tx {
        let elapsed = started_at.elapsed().as_secs_f64();
        let speed_bps = if elapsed > 0.0 {
            downloaded_bytes as f64 / elapsed
        } else {
            0.0
        };
        let _ = tx.try_send(DownloadProgress {
            label: label.to_string(),
            phase: DownloadPhase::Downloading,
            downloaded_bytes,
            total_bytes,
            speed_bps,
        });
    }
}
