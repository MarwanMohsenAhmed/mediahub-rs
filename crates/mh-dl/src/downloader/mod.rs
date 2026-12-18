//! HTTP media downloader with hard integrity verification, real `.part`
//! positioned-write resume lifecycle, per-chunk retries, strict `Content-Range`
//! validation, HLS fragment streaming, paced subtitle downloading (VTT/SRT), and
//! atomic `ffmpeg` muxing for adaptive streams.

pub mod hls;
pub mod io;
pub mod part_meta;
pub mod range;
pub mod subtitles;

#[cfg(test)]
mod tests;

pub use io::sanitize_filename;
pub use subtitles::{vtt_to_srt, SubtitleDownloadResult};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Instant;

use mh_core::SelectedStream;
use mh_net::NetClient;
use mh_types::classify_io_error;
use mh_types::{MediaFormat, PluginError, PluginResult};
use part_meta::PartMeta;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, COOKIE};
use tokio::fs;
use tokio::sync::{mpsc, Semaphore};
use tracing::{debug, warn};

use crate::mux::{
    choose_mux_extension, mux_video_audio_with_extras, remux_single_with_extras, MuxExtras,
};
use crate::progress::{DownloadPhase, DownloadProgress};

use io::{make_meta_path, make_part_path, validate_and_commit_part, verify_file_integrity};
use range::RangeRunError;

/// Maximum per-chunk / per-fragment retry attempts on transient network or 5xx/429 errors.
pub(crate) const MAX_CHUNK_RETRIES: u32 = 6;

/// Base backoff duration for chunk/fragment retries.
pub(crate) const CHUNK_RETRY_BASE_MS: u64 = 1_000;

/// Default delay in milliseconds between consecutive subtitle track fetches (avoids HTTP 429).
pub const DEFAULT_SUBTITLE_SLEEP_MS: u64 = 1_200;

/// Monotonic counter for unique `.part.meta.*.tmp` / subtitle atomic save files.
pub(crate) static META_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Configuration controlling concurrency, chunk sizing, resume, subtitle pacing, and muxing.
#[derive(Debug, Clone)]
pub struct DownloadOptions {
    /// Maximum concurrent range or fragment requests (default: `4`).
    pub concurrency: usize,
    /// Byte size per range chunk (default: 1 MiB to minimize lost work on interrupt).
    pub chunk_size_bytes: u64,
    /// Path or binary name of `ffmpeg` (default: `"ffmpeg"`).
    pub ffmpeg_bin: String,
    /// Resume from existing `.part` files when `true` (default: `true`).
    pub resume: bool,
    /// Inter-track pacing delay in milliseconds for subtitle downloads (default: `1200` ms).
    pub subtitle_sleep_ms: u64,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            concurrency: 4,
            chunk_size_bytes: 1024 * 1024,
            ffmpeg_bin: "ffmpeg".to_string(),
            resume: true,
            subtitle_sleep_ms: DEFAULT_SUBTITLE_SLEEP_MS,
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

    pub(crate) fn client_for(&self, send_cookies: bool) -> &reqwest::Client {
        if send_cookies {
            self.net.reqwest_client()
        } else {
            self.net.cookieless_client()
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
        self.download_selected_with_extras(
            selected,
            output_dir,
            base_name,
            &MuxExtras::default(),
            None,
            progress_tx,
        )
        .await
    }

    /// Downloads a [`SelectedStream`] into `output_dir` using `base_name`, optionally
    /// embedding chapters and subtitle tracks via `ffmpeg`.
    pub async fn download_selected_with_extras(
        &self,
        selected: &SelectedStream,
        output_dir: &Path,
        base_name: &str,
        extras: &MuxExtras,
        duration_secs: Option<u64>,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<PathBuf> {
        fs::create_dir_all(output_dir)
            .await
            .map_err(classify_io_error)?;
        let safe_stem = sanitize_filename(base_name);
        match selected {
            SelectedStream::Progressive(fmt) => {
                let ext = effective_container(fmt);
                let dest = output_dir.join(format!("{safe_stem}.{ext}"));
                let check_container = if fmt.is_hls { "hls" } else { ext };
                if !self
                    .is_already_complete(
                        &dest,
                        fmt.content_length.filter(|&n| n > 0),
                        check_container,
                    )
                    .await
                {
                    self.download_format(fmt, &dest, "progressive", progress_tx.clone())
                        .await?;
                } else {
                    debug!(path = %dest.display(), "progressive file already complete; skipping download");
                }
                if !extras.is_empty() {
                    emit_phase(&progress_tx, "mux", DownloadPhase::Muxing, 0, None);
                    remux_single_with_extras(
                        &self.options.ffmpeg_bin,
                        &dest,
                        &dest,
                        extras,
                        duration_secs,
                    )
                    .await?;
                    verify_file_integrity(&dest, None, check_container).await?;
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
                let ext = effective_container(fmt);
                let dest = output_dir.join(format!("{safe_stem}.{ext}"));
                let check_container = if fmt.is_hls { "hls" } else { ext };
                if !self
                    .is_already_complete(
                        &dest,
                        fmt.content_length.filter(|&n| n > 0),
                        check_container,
                    )
                    .await
                {
                    self.download_format(fmt, &dest, "audio", progress_tx.clone())
                        .await?;
                } else {
                    debug!(path = %dest.display(), "audio file already complete; skipping download");
                }
                if !extras.is_empty() {
                    emit_phase(&progress_tx, "mux", DownloadPhase::Muxing, 0, None);
                    remux_single_with_extras(
                        &self.options.ffmpeg_bin,
                        &dest,
                        &dest,
                        extras,
                        duration_secs,
                    )
                    .await?;
                    verify_file_integrity(&dest, None, check_container).await?;
                }
                emit_phase(&progress_tx, "audio", DownloadPhase::Finished, 0, None);
                Ok(dest)
            }
            SelectedStream::VideoAndAudio { video, audio } => {
                let v_ext = effective_container(video);
                let a_ext = effective_container(audio);
                let video_tmp = output_dir.join(format!("{safe_stem}.video.{v_ext}"));
                let audio_tmp = output_dir.join(format!("{safe_stem}.audio.{a_ext}"));
                let final_ext = choose_mux_extension(v_ext, a_ext);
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
                        self.download_format(audio, &audio_tmp, "audio", progress_tx.clone())
                            .await?;
                    }
                    (false, true) => {
                        debug!(audio = %audio_tmp.display(), "audio sibling already complete; resuming video only");
                        self.download_format(video, &video_tmp, "video", progress_tx.clone())
                            .await?;
                    }
                    (false, false) => {
                        // Download adaptive video and audio concurrently.
                        tokio::try_join!(
                            self.download_format(video, &video_tmp, "video", progress_tx.clone()),
                            self.download_format(audio, &audio_tmp, "audio", progress_tx.clone()),
                        )?;
                    }
                }

                emit_phase(&progress_tx, "mux", DownloadPhase::Muxing, 0, None);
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
                let _ = fs::remove_file(&video_tmp).await;
                let _ = fs::remove_file(&audio_tmp).await;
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
        if format.is_hls {
            return self
                .download_hls_format(format, dest_path, label, progress_tx)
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

        let existing_meta = if self.options.resume {
            PartMeta::load(&meta_path).await
        } else {
            None
        };
        let existing_len = if self.options.resume {
            fs::metadata(&part_path).await.map(|m| m.len()).unwrap_or(0)
        } else {
            0
        };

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

        let send_cookies = format.send_cookies;
        let headers = self.build_headers(&format.url, &format.headers, send_cookies)?;

        // Use concurrent positioned byte-ranges whenever total_len > 0 is known
        // AND either we are starting fresh or resuming an existing `.part.meta` session.
        let can_use_ranges = existing_meta.is_some() || existing_len == 0;
        if can_use_ranges {
            let probed = match format.content_length {
                Some(total) if total > 0 => Some(total),
                _ => {
                    self.probe_range_support(&format.url, &headers, send_cookies)
                        .await
                }
            };
            if let Some(total_len) = probed.filter(|&n| n > 0) {
                debug!(
                    url = %format.url,
                    total_len,
                    concurrency = self.options.concurrency,
                    resuming = existing_meta.is_some(),
                    send_cookies,
                    "using positioned byte-range download"
                );
                match self
                    .download_concurrent_ranges(
                        &format.url,
                        &headers,
                        send_cookies,
                        &part_path,
                        &meta_path,
                        total_len,
                        existing_meta,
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
                    Err(RangeRunError::ServerIgnoredRange) => {
                        warn!(
                            url = %format.url,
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

        let single_existing = if self.options.resume && !meta_path.exists() {
            fs::metadata(&part_path).await.map(|m| m.len()).unwrap_or(0)
        } else {
            0
        };
        let expected_len = self
            .download_single_stream(
                &format.url,
                &headers,
                send_cookies,
                &part_path,
                single_existing,
                format.content_length.filter(|&n| n > 0),
                label,
                progress_tx,
            )
            .await?;

        validate_and_commit_part(
            &part_path,
            &meta_path,
            dest_path,
            expected_len,
            &format.container,
        )
        .await?;
        Ok(dest_path.to_path_buf())
    }

    pub(crate) fn build_headers(
        &self,
        url: &str,
        extra: &BTreeMap<String, String>,
        send_cookies: bool,
    ) -> PluginResult<HeaderMap> {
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
        if send_cookies && !map.contains_key(COOKIE) {
            if let Some(cookie) = self.net.cookie_header_for(url) {
                if let Ok(val) = HeaderValue::from_str(&cookie) {
                    map.insert(COOKIE, val);
                }
            }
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
