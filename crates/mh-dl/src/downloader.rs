//! HTTP media downloader with hard integrity verification, real `.part`
//! positioned-write resume lifecycle, per-chunk retries, strict `Content-Range`
//! validation, HLS fragment streaming, subtitle downloading (VTT/SRT), and
//! atomic `ffmpeg` muxing for adaptive streams.

use std::collections::{BTreeMap, HashSet};
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use mh_core::{parse_m3u8, HlsPlaylist, SelectedStream};
use mh_net::NetClient;
use mh_types::{MediaFormat, PluginError, PluginResult, SubtitleTrack};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT_RANGES, CONTENT_RANGE, COOKIE, RANGE,
};
use tokio::fs::{self, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{mpsc, Mutex, Semaphore};
use tokio::task::JoinSet;
use tracing::{debug, warn};

use crate::mux::{choose_mux_extension, mux_video_audio};
use crate::progress::{DownloadPhase, DownloadProgress};

/// Maximum per-chunk / per-fragment retry attempts on transient network or 5xx/429 errors.
const MAX_CHUNK_RETRIES: u32 = 3;

/// Base backoff duration for chunk/fragment retries.
const CHUNK_RETRY_BASE_MS: u64 = 300;

/// Monotonic counter for unique `.part.meta.*.tmp` atomic save files.
static META_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Configuration controlling concurrency, chunk sizing, resume, and muxing.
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
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            concurrency: 4,
            chunk_size_bytes: 1024 * 1024,
            ffmpeg_bin: "ffmpeg".to_string(),
            resume: true,
        }
    }
}

/// Internal error classification for byte-range chunk execution.
enum RangeRunError {
    /// Server ignored `Range` (returned HTTP 200) before any chunks completed;
    /// safe to fall back to single-stream download.
    ServerIgnoredRange,
    /// Transient or terminal error; caller must preserve `.part` and `.part.meta`.
    Fatal(PluginError),
}

/// Sidecar metadata tracking completed byte-range chunks inside a `.part` file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PartMeta {
    total_len: u64,
    chunk_size: u64,
    completed: Vec<bool>,
}

impl PartMeta {
    fn new(total_len: u64, chunk_size: u64) -> Self {
        let count = total_len.div_ceil(chunk_size) as usize;
        Self {
            total_len,
            chunk_size,
            completed: vec![false; count],
        }
    }

    fn completed_bytes(&self) -> u64 {
        let mut bytes = 0u64;
        for (idx, done) in self.completed.iter().enumerate() {
            if *done {
                let start = (idx as u64) * self.chunk_size;
                let end = (start + self.chunk_size).min(self.total_len);
                bytes += end.saturating_sub(start);
            }
        }
        bytes
    }

    fn serialize(&self) -> String {
        let bits: String = self
            .completed
            .iter()
            .map(|&b| if b { '1' } else { '0' })
            .collect();
        format!("v1\n{}\n{}\n{}\n", self.total_len, self.chunk_size, bits)
    }

    fn parse(raw: &str) -> Option<Self> {
        let mut lines = raw.lines();
        if lines.next()? != "v1" {
            return None;
        }
        let total_len: u64 = lines.next()?.trim().parse().ok()?;
        let chunk_size: u64 = lines.next()?.trim().parse().ok()?;
        let bits = lines.next()?.trim();
        if total_len == 0 || chunk_size == 0 {
            return None;
        }
        let expected_count = total_len.div_ceil(chunk_size) as usize;
        if bits.len() != expected_count {
            return None;
        }
        let mut completed = Vec::with_capacity(expected_count);
        for b in bits.bytes() {
            match b {
                b'0' => completed.push(false),
                b'1' => completed.push(true),
                _ => return None,
            }
        }
        Some(Self {
            total_len,
            chunk_size,
            completed,
        })
    }

    async fn load(meta_path: &Path) -> Option<Self> {
        let raw = fs::read_to_string(meta_path).await.ok()?;
        Self::parse(&raw)
    }

    async fn save(&self, meta_path: &Path) -> PluginResult<()> {
        let seq = META_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = PathBuf::from(format!(
            "{}.{}.{}.tmp",
            meta_path.display(),
            std::process::id(),
            seq
        ));
        fs::write(&tmp_path, self.serialize()).await?;
        if fs::rename(&tmp_path, meta_path).await.is_err() {
            let _ = fs::remove_file(meta_path).await;
            if let Err(err) = fs::rename(&tmp_path, meta_path).await {
                let _ = fs::remove_file(&tmp_path).await;
                return Err(PluginError::Io(err));
            }
        }
        Ok(())
    }
}

/// Async downloader backed by [`NetClient`].
#[derive(Debug, Clone)]
pub struct Downloader {
    net: NetClient,
    options: DownloadOptions,
}

impl Downloader {
    /// Creates a new `Downloader` sharing the given [`NetClient`].
    pub fn new(net: NetClient, options: DownloadOptions) -> Self {
        Self { net, options }
    }

    /// Downloads a [`SelectedStream`] into `output_dir` using `base_name`.
    pub async fn download_selected(
        &self,
        selected: &SelectedStream,
        output_dir: &Path,
        base_name: &str,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<PathBuf> {
        fs::create_dir_all(output_dir).await?;
        let safe_stem = sanitize_filename(base_name);
        match selected {
            SelectedStream::Progressive(fmt) => {
                let ext = effective_container(fmt);
                let dest = output_dir.join(format!("{safe_stem}.{ext}"));
                self.download_format(fmt, &dest, "progressive", progress_tx.clone())
                    .await?;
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
                self.download_format(fmt, &dest, "audio", progress_tx.clone())
                    .await?;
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

                // Download adaptive video and audio concurrently.
                tokio::try_join!(
                    self.download_format(video, &video_tmp, "video", progress_tx.clone()),
                    self.download_format(audio, &audio_tmp, "audio", progress_tx.clone()),
                )?;

                emit_phase(&progress_tx, "mux", DownloadPhase::Muxing, 0, None);
                mux_video_audio(
                    &self.options.ffmpeg_bin,
                    &video_tmp,
                    &audio_tmp,
                    &final_path,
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

    /// Downloads matching manual and/or auto-generated subtitle tracks as VTT or SRT files.
    #[allow(clippy::too_many_arguments)]
    pub async fn download_subtitles(
        &self,
        tracks: &[SubtitleTrack],
        output_dir: &Path,
        base_name: &str,
        write_subs: bool,
        write_auto_subs: bool,
        sub_langs: &[String],
        sub_format: &str,
    ) -> PluginResult<Vec<PathBuf>> {
        if !write_subs && !write_auto_subs {
            return Ok(Vec::new());
        }
        fs::create_dir_all(output_dir).await?;
        let safe_stem = sanitize_filename(base_name);
        let target_fmt = if sub_format.eq_ignore_ascii_case("srt") {
            "srt"
        } else {
            "vtt"
        };

        let mut saved = Vec::new();
        let mut seen_keys: HashSet<(String, bool)> = HashSet::new();
        let manual_langs: HashSet<String> = tracks
            .iter()
            .filter(|t| !t.is_auto)
            .map(|t| t.lang.to_ascii_lowercase())
            .collect();

        for track in tracks {
            if track.is_auto && !write_auto_subs {
                continue;
            }
            if !track.is_auto && !write_subs {
                continue;
            }
            if !sub_lang_matches(&track.lang, sub_langs) {
                continue;
            }
            let lang_key = track.lang.to_ascii_lowercase();
            if !seen_keys.insert((lang_key.clone(), track.is_auto)) {
                continue;
            }

            let fetch_url = ensure_vtt_query(&track.url);
            let resp = self
                .net
                .reqwest_client()
                .get(&fetch_url)
                .send()
                .await
                .map_err(|err| PluginError::Network {
                    message: format!("subtitle '{}' request failed: {err}", track.lang),
                    status: err.status().map(|s| s.as_u16()),
                    retryable: true,
                })?;
            if !resp.status().is_success() {
                warn!(
                    lang = %track.lang,
                    status = resp.status().as_u16(),
                    "subtitle download failed; skipping track"
                );
                continue;
            }
            let body = resp.text().await.map_err(|err| PluginError::Network {
                message: format!("subtitle '{}' body read failed: {err}", track.lang),
                status: None,
                retryable: true,
            })?;
            if body.trim().is_empty() {
                continue;
            }

            let content = if target_fmt == "srt" {
                vtt_to_srt(&body)
            } else {
                body
            };

            let safe_lang = sanitize_filename(&track.lang);
            let file_name = if track.is_auto && write_subs && manual_langs.contains(&lang_key) {
                format!("{safe_stem}.{safe_lang}.auto.{target_fmt}")
            } else {
                format!("{safe_stem}.{safe_lang}.{target_fmt}")
            };
            let dest = output_dir.join(file_name);
            fs::write(&dest, content.as_bytes()).await?;
            saved.push(dest);
        }

        Ok(saved)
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

        let headers = self.build_headers(&format.url, &format.headers)?;

        // Use concurrent positioned byte-ranges whenever total_len > 0 is known
        // AND either we are starting fresh or resuming an existing `.part.meta` session.
        let can_use_ranges = existing_meta.is_some() || existing_len == 0;
        if can_use_ranges {
            let probed = match format.content_length {
                Some(total) if total > 0 => Some(total),
                _ => self.probe_range_support(&format.url, &headers).await,
            };
            if let Some(total_len) = probed.filter(|&n| n > 0) {
                debug!(
                    url = %format.url,
                    total_len,
                    concurrency = self.options.concurrency,
                    resuming = existing_meta.is_some(),
                    "using positioned byte-range download"
                );
                match self
                    .download_concurrent_ranges(
                        &format.url,
                        &headers,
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

    /// Resolves an HLS master/media playlist and downloads its segments via [`Self::download_fragments`].
    async fn download_hls_format(
        &self,
        format: &MediaFormat,
        dest_path: &Path,
        label: &str,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<PathBuf> {
        emit_phase(&progress_tx, label, DownloadPhase::Starting, 0, None);
        let headers = self.build_headers(&format.url, &format.headers)?;

        let fetch_playlist = |playlist_url: String, hdrs: HeaderMap| async move {
            let resp = self
                .net
                .reqwest_client()
                .get(&playlist_url)
                .headers(hdrs)
                .send()
                .await
                .map_err(|err| PluginError::Network {
                    message: format!("HLS playlist request failed: {err}"),
                    status: err.status().map(|s| s.as_u16()),
                    retryable: true,
                })?;
            if !resp.status().is_success() {
                return Err(PluginError::Network {
                    message: format!("HLS playlist returned HTTP {}", resp.status()),
                    status: Some(resp.status().as_u16()),
                    retryable: resp.status().as_u16() >= 500 || resp.status().as_u16() == 429,
                });
            }
            let final_url = resp.url().to_string();
            let text = resp.text().await.map_err(|err| PluginError::Network {
                message: format!("HLS playlist body read failed: {err}"),
                status: None,
                retryable: true,
            })?;
            parse_m3u8(&text, &final_url)
        };

        let media = match fetch_playlist(format.url.clone(), headers.clone()).await? {
            HlsPlaylist::Media(m) => m,
            HlsPlaylist::Master(master) => {
                let best = master
                    .variants
                    .iter()
                    .max_by_key(|v| (v.height.unwrap_or(0), v.bandwidth))
                    .ok_or_else(|| PluginError::Unavailable {
                        reason: "HLS master playlist contained no selectable variants".to_string(),
                    })?;
                match fetch_playlist(best.url.clone(), headers).await? {
                    HlsPlaylist::Media(m) => m,
                    HlsPlaylist::Master(_) => {
                        return Err(PluginError::Parse {
                            context: "resolve HLS variant".to_string(),
                            message: "nested master playlist is not supported".to_string(),
                        });
                    }
                }
            }
        };

        let mut fragment_urls = Vec::with_capacity(
            media.segments.len() + usize::from(media.init_segment_url.is_some()),
        );
        if let Some(init_url) = media.init_segment_url {
            fragment_urls.push(init_url);
        }
        for seg in media.segments {
            fragment_urls.push(seg.url);
        }

        self.download_fragments(
            &fragment_urls,
            &format.headers,
            dest_path,
            label,
            progress_tx,
        )
        .await
    }

    /// Downloads ordered fragment URLs concurrently with per-fragment retries,
    /// streaming directly to disk and concatenating without full-fragment RAM buffering.
    /// Cleans up all temporary `.frag.*` files on both success and failure.
    pub async fn download_fragments(
        &self,
        fragment_urls: &[String],
        extra_headers: &BTreeMap<String, String>,
        dest_path: &Path,
        label: &str,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<PathBuf> {
        if fragment_urls.is_empty() {
            return Err(PluginError::Unavailable {
                reason: "fragment list is empty".to_string(),
            });
        }
        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent).await?;
        }
        let part_path = make_part_path(dest_path);
        let meta_path = make_meta_path(&part_path);
        let frag_paths: Vec<PathBuf> = (0..fragment_urls.len())
            .map(|idx| PathBuf::from(format!("{}.frag.{idx}", part_path.display())))
            .collect();

        let result = self
            .run_fragments_inner(
                fragment_urls,
                &frag_paths,
                extra_headers,
                &part_path,
                &meta_path,
                dest_path,
                label,
                progress_tx,
            )
            .await;

        // Always clean up temporary fragment files, even on partial failure.
        for frag in &frag_paths {
            let _ = fs::remove_file(frag).await;
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_fragments_inner(
        &self,
        fragment_urls: &[String],
        frag_paths: &[PathBuf],
        extra_headers: &BTreeMap<String, String>,
        part_path: &Path,
        meta_path: &Path,
        dest_path: &Path,
        label: &str,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<PathBuf> {
        let semaphore = Arc::new(Semaphore::new(self.options.concurrency.max(1)));
        let downloaded_total = Arc::new(AtomicU64::new(0));
        let started_at = Instant::now();
        let mut join_set = JoinSet::new();

        for (idx, url) in fragment_urls.iter().enumerate() {
            let permit = semaphore
                .clone()
                .acquire_owned()
                .await
                .map_err(|err| PluginError::Other(format!("semaphore closed: {err}")))?;
            let client = self.net.reqwest_client().clone();
            let headers = self.build_headers(url, extra_headers)?;
            let url = url.clone();
            let frag_path = frag_paths[idx].clone();
            let counter = Arc::clone(&downloaded_total);
            join_set.spawn(async move {
                let _permit = permit;
                let mut attempt: u32 = 0;
                loop {
                    let mut written = 0u64;
                    let attempt_res: PluginResult<()> = async {
                        let resp = client
                            .get(&url)
                            .headers(headers.clone())
                            .send()
                            .await
                            .map_err(|err| PluginError::Network {
                                message: format!("fragment {idx} request failed: {err}"),
                                status: err.status().map(|s| s.as_u16()),
                                retryable: true,
                            })?;
                        let status = resp.status().as_u16();
                        if !resp.status().is_success() {
                            return Err(PluginError::Network {
                                message: format!("fragment {idx} returned HTTP {status}"),
                                status: Some(status),
                                retryable: status >= 500 || status == 429,
                            });
                        }
                        let mut file = fs::File::create(&frag_path).await?;
                        let mut stream = resp.bytes_stream();
                        while let Some(chunk) = stream.next().await {
                            let chunk = chunk.map_err(|err| PluginError::Network {
                                message: format!("fragment {idx} stream failed: {err}"),
                                status: None,
                                retryable: true,
                            })?;
                            if chunk.is_empty() {
                                continue;
                            }
                            file.write_all(&chunk).await?;
                            let n = chunk.len() as u64;
                            written += n;
                            counter.fetch_add(n, Ordering::Relaxed);
                        }
                        file.flush().await?;
                        if written == 0 {
                            return Err(PluginError::CorruptDownload {
                                reason: format!("fragment {idx} returned 0 bytes"),
                            });
                        }
                        Ok(())
                    }
                    .await;

                    match attempt_res {
                        Ok(()) => return Ok::<(usize, PathBuf), PluginError>((idx, frag_path)),
                        Err(err) => {
                            if written > 0 {
                                counter.fetch_sub(written, Ordering::Relaxed);
                            }
                            if is_retryable_chunk_error(&err) && attempt < MAX_CHUNK_RETRIES {
                                let delay = chunk_backoff(attempt);
                                warn!(
                                    fragment = idx,
                                    attempt,
                                    delay_ms = delay.as_millis() as u64,
                                    error = %err,
                                    "fragment download failed transiently; retrying"
                                );
                                tokio::time::sleep(delay).await;
                                attempt += 1;
                                continue;
                            }
                            return Err(err);
                        }
                    }
                }
            });
        }

        let mut parts: Vec<(usize, PathBuf)> = Vec::with_capacity(fragment_urls.len());
        while let Some(joined) = join_set.join_next().await {
            let item = joined
                .map_err(|err| PluginError::Other(format!("fragment task panicked: {err}")))?;
            parts.push(item?);
            emit_progress(
                &progress_tx,
                label,
                downloaded_total.load(Ordering::Relaxed),
                None,
                started_at,
            );
        }
        parts.sort_by_key(|(idx, _)| *idx);

        // Stream fragments sequentially into `.part` using bounded kernel/async copy.
        let mut out = fs::File::create(part_path).await?;
        let mut total_written = 0u64;
        for (_, frag) in &parts {
            let mut reader = fs::File::open(frag).await?;
            let copied = tokio::io::copy(&mut reader, &mut out).await?;
            total_written += copied;
        }
        out.flush().await?;

        let container = dest_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("bin");
        validate_and_commit_part(
            part_path,
            meta_path,
            dest_path,
            Some(total_written),
            container,
        )
        .await?;
        Ok(dest_path.to_path_buf())
    }

    async fn probe_range_support(&self, url: &str, headers: &HeaderMap) -> Option<u64> {
        let resp = self
            .net
            .reqwest_client()
            .head(url)
            .headers(headers.clone())
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let accepts = resp
            .headers()
            .get(ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("bytes"));
        if !accepts {
            return None;
        }
        resp.content_length().filter(|&len| len > 0)
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_concurrent_ranges(
        &self,
        url: &str,
        headers: &HeaderMap,
        part_path: &Path,
        meta_path: &Path,
        total_len: u64,
        existing_meta: Option<PartMeta>,
        label: &str,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> Result<(), RangeRunError> {
        if total_len == 0 {
            return Err(RangeRunError::Fatal(PluginError::CorruptDownload {
                reason: "upstream reported 0-byte content length".to_string(),
            }));
        }

        let default_chunk = self
            .options
            .chunk_size_bytes
            .min((total_len / self.options.concurrency.max(1) as u64).max(256 * 1024))
            .max(64 * 1024);

        let meta = match existing_meta {
            Some(m) if m.total_len == total_len && fs::metadata(part_path).await.is_ok() => m,
            _ => PartMeta::new(total_len, default_chunk),
        };
        let chunk_size = meta.chunk_size;

        // Immediately create/pre-allocate `.part` so bytes land directly on disk
        // from the first network packet (real resume even on SIGINT/SIGKILL).
        let prealloc = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(part_path)
            .await
            .map_err(|e| RangeRunError::Fatal(PluginError::Io(e)))?;
        let current_file_len = prealloc
            .metadata()
            .await
            .map_err(|e| RangeRunError::Fatal(PluginError::Io(e)))?
            .len();
        if current_file_len != total_len {
            prealloc
                .set_len(total_len)
                .await
                .map_err(|e| RangeRunError::Fatal(PluginError::Io(e)))?;
        }
        drop(prealloc);
        meta.save(meta_path).await.map_err(RangeRunError::Fatal)?;

        let initial_done = meta.completed_bytes();
        let meta_state = Arc::new(Mutex::new(meta));
        let downloaded_total = Arc::new(AtomicU64::new(initial_done));
        let semaphore = Arc::new(Semaphore::new(self.options.concurrency.max(1)));
        let started_at = Instant::now();
        let mut join_set = JoinSet::new();

        let num_chunks = total_len.div_ceil(chunk_size) as usize;
        for idx in 0..num_chunks {
            let already_done = {
                let guard = meta_state.lock().await;
                guard.completed.get(idx).copied().unwrap_or(false)
            };
            if already_done {
                continue;
            }
            let start = (idx as u64) * chunk_size;
            let end = (start + chunk_size).min(total_len) - 1;
            let expected_chunk_len = (end - start) + 1;

            let permit = semaphore.clone().acquire_owned().await.map_err(|err| {
                RangeRunError::Fatal(PluginError::Other(format!("semaphore closed: {err}")))
            })?;
            let client = self.net.reqwest_client().clone();
            let mut req_headers = headers.clone();
            req_headers.insert(
                RANGE,
                HeaderValue::from_str(&format!("bytes={start}-{end}")).map_err(|err| {
                    RangeRunError::Fatal(PluginError::Other(format!("invalid Range header: {err}")))
                })?,
            );
            let url = url.to_string();
            let part_path = part_path.to_path_buf();
            let meta_path = meta_path.to_path_buf();
            let counter = Arc::clone(&downloaded_total);
            let meta_arc = Arc::clone(&meta_state);
            let tx_clone = progress_tx.clone();
            let label_owned = label.to_string();

            join_set.spawn(async move {
                let _permit = permit;
                let mut attempt: u32 = 0;
                loop {
                    let mut written = 0u64;
                    let attempt_res: Result<(), RangeRunError> = async {
                        let resp = client
                            .get(&url)
                            .headers(req_headers.clone())
                            .send()
                            .await
                            .map_err(|err| {
                                RangeRunError::Fatal(PluginError::Network {
                                    message: format!("range chunk {idx} request failed: {err}"),
                                    status: err.status().map(|s| s.as_u16()),
                                    retryable: true,
                                })
                            })?;
                        let status = resp.status().as_u16();
                        if status == 200 {
                            return Err(RangeRunError::ServerIgnoredRange);
                        }
                        if status != 206 {
                            return Err(RangeRunError::Fatal(PluginError::Network {
                                message: format!("range chunk {idx} returned HTTP {status}"),
                                status: Some(status),
                                retryable: status >= 500 || status == 429,
                            }));
                        }

                        // Strictly verify Content-Range bounds before writing any bytes into `.part`.
                        validate_content_range(resp.headers(), start, end, total_len)
                            .map_err(RangeRunError::Fatal)?;

                        // Stream directly into `.part` at `start`.
                        let mut file = OpenOptions::new()
                            .write(true)
                            .open(&part_path)
                            .await
                            .map_err(|e| RangeRunError::Fatal(PluginError::Io(e)))?;
                        file.seek(SeekFrom::Start(start))
                            .await
                            .map_err(|e| RangeRunError::Fatal(PluginError::Io(e)))?;
                        let mut stream = resp.bytes_stream();
                        while let Some(buf) = stream.next().await {
                            let buf = buf.map_err(|err| {
                                RangeRunError::Fatal(PluginError::Network {
                                    message: format!("range chunk {idx} stream failed: {err}"),
                                    status: None,
                                    retryable: true,
                                })
                            })?;
                            if buf.is_empty() {
                                continue;
                            }
                            if written + (buf.len() as u64) > expected_chunk_len {
                                return Err(RangeRunError::Fatal(PluginError::CorruptDownload {
                                    reason: format!(
                                        "range chunk {idx} exceeded expected length ({expected_chunk_len} bytes)"
                                    ),
                                }));
                            }
                            file.write_all(&buf)
                                .await
                                .map_err(|e| RangeRunError::Fatal(PluginError::Io(e)))?;
                            let n = buf.len() as u64;
                            written += n;
                            let total_so_far = counter.fetch_add(n, Ordering::Relaxed) + n;
                            emit_progress(
                                &tx_clone,
                                &label_owned,
                                total_so_far,
                                Some(total_len),
                                started_at,
                            );
                        }
                        file.flush()
                            .await
                            .map_err(|e| RangeRunError::Fatal(PluginError::Io(e)))?;

                        if written != expected_chunk_len {
                            return Err(RangeRunError::Fatal(PluginError::CorruptDownload {
                                reason: format!(
                                    "range chunk {idx} truncated: got {written} bytes, expected {expected_chunk_len}"
                                ),
                            }));
                        }

                        let mut guard = meta_arc.lock().await;
                        if let Some(slot) = guard.completed.get_mut(idx) {
                            *slot = true;
                        }
                        guard.save(&meta_path).await.map_err(RangeRunError::Fatal)?;
                        Ok(())
                    }
                    .await;

                    match attempt_res {
                        Ok(()) => return Ok(()),
                        Err(RangeRunError::ServerIgnoredRange) => {
                            if written > 0 {
                                counter.fetch_sub(written, Ordering::Relaxed);
                            }
                            return Err(RangeRunError::ServerIgnoredRange);
                        }
                        Err(RangeRunError::Fatal(err)) => {
                            if written > 0 {
                                counter.fetch_sub(written, Ordering::Relaxed);
                            }
                            if is_retryable_chunk_error(&err) && attempt < MAX_CHUNK_RETRIES {
                                let delay = chunk_backoff(attempt);
                                warn!(
                                    chunk = idx,
                                    attempt,
                                    delay_ms = delay.as_millis() as u64,
                                    error = %err,
                                    "range chunk failed transiently; retrying"
                                );
                                tokio::time::sleep(delay).await;
                                attempt += 1;
                                continue;
                            }
                            return Err(RangeRunError::Fatal(err));
                        }
                    }
                }
            });
        }

        let mut first_err: Option<RangeRunError> = None;
        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    if first_err.is_none() {
                        first_err = Some(err);
                        join_set.abort_all();
                    }
                }
                Err(join_err) if join_err.is_cancelled() && first_err.is_some() => {
                    // Expected cancellation of sibling tasks after abort_all().
                }
                Err(join_err) => {
                    if first_err.is_none() {
                        first_err = Some(RangeRunError::Fatal(PluginError::Other(format!(
                            "chunk task panicked: {join_err}"
                        ))));
                        join_set.abort_all();
                    }
                }
            }
        }

        if let Some(err) = first_err {
            // Only allow single-stream fallback if zero chunks were completed.
            if matches!(err, RangeRunError::ServerIgnoredRange) {
                let any_done = {
                    let guard = meta_state.lock().await;
                    guard.completed.iter().any(|&b| b)
                };
                if any_done {
                    return Err(RangeRunError::Fatal(PluginError::Network {
                        message: "server unexpectedly returned HTTP 200 mid-range download"
                            .to_string(),
                        status: Some(200),
                        retryable: true,
                    }));
                }
            }
            return Err(err);
        }

        let all_done = {
            let guard = meta_state.lock().await;
            guard.completed.iter().all(|&b| b)
        };
        if !all_done {
            return Err(RangeRunError::Fatal(PluginError::CorruptDownload {
                reason: "not all byte-range chunks completed".to_string(),
            }));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_single_stream(
        &self,
        url: &str,
        headers: &HeaderMap,
        part_path: &Path,
        existing_len: u64,
        total_hint: Option<u64>,
        label: &str,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<Option<u64>> {
        let mut req_headers = headers.clone();
        if existing_len > 0 {
            req_headers.insert(
                RANGE,
                HeaderValue::from_str(&format!("bytes={existing_len}-"))
                    .map_err(|err| PluginError::Other(format!("invalid Range header: {err}")))?,
            );
        }
        let resp = self
            .net
            .reqwest_client()
            .get(url)
            .headers(req_headers)
            .send()
            .await
            .map_err(|err| PluginError::Network {
                message: format!("download request failed: {err}"),
                status: err.status().map(|s| s.as_u16()),
                retryable: true,
            })?;
        let status = resp.status().as_u16();
        if status == 416 && existing_len > 0 {
            if let Some(total) = parse_content_range_total(resp.headers()) {
                if total > 0 && existing_len == total {
                    debug!(
                        part = %part_path.display(),
                        existing_len,
                        "server returned 416 matching exact size; treating part as complete"
                    );
                    return Ok(Some(total));
                }
            }
            return Err(PluginError::CorruptDownload {
                reason: format!(
                    "server returned HTTP 416 for existing .part ({existing_len} bytes) without matching Content-Range"
                ),
            });
        }
        if !(200..300).contains(&status) {
            return Err(PluginError::Network {
                message: format!("download returned HTTP {status}"),
                status: Some(status),
                retryable: status >= 500 || status == 429,
            });
        }

        let append = existing_len > 0 && status == 206;
        if existing_len > 0 && status == 200 {
            debug!("server ignored Range header (HTTP 200); restarting download from scratch");
        }
        let expected_total = resp
            .content_length()
            .filter(|&len| len > 0)
            .map(|len| if append { len + existing_len } else { len })
            .or(total_hint.filter(|&len| len > 0));

        let mut file = if append {
            OpenOptions::new().append(true).open(part_path).await?
        } else {
            fs::File::create(part_path).await?
        };
        let mut downloaded = if append { existing_len } else { 0 };
        let started_at = Instant::now();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|err| PluginError::Network {
                message: format!("download stream failed: {err}"),
                status: None,
                retryable: true,
            })?;
            if chunk.is_empty() {
                continue;
            }
            file.write_all(&chunk).await?;
            downloaded += chunk.len() as u64;
            emit_progress(&progress_tx, label, downloaded, expected_total, started_at);
        }
        file.flush().await?;

        if downloaded == 0 {
            return Err(PluginError::CorruptDownload {
                reason: "upstream returned HTTP 200 with 0 bytes".to_string(),
            });
        }
        if let Some(exp) = expected_total {
            if downloaded != exp {
                return Err(PluginError::CorruptDownload {
                    reason: format!(
                        "incomplete download: received {downloaded} bytes, expected {exp} bytes"
                    ),
                });
            }
        }
        Ok(expected_total)
    }

    fn build_headers(
        &self,
        url: &str,
        extra: &BTreeMap<String, String>,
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
        if !map.contains_key(COOKIE) {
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

fn is_retryable_chunk_error(err: &PluginError) -> bool {
    match err {
        PluginError::Network {
            retryable: true, ..
        } => true,
        PluginError::CorruptDownload { reason } => reason.contains("truncated"),
        _ => false,
    }
}

fn chunk_backoff(attempt: u32) -> Duration {
    let shift = attempt.min(4);
    Duration::from_millis(CHUNK_RETRY_BASE_MS.saturating_mul(1u64 << shift))
}

/// Validates that an HTTP `206 Partial Content` response carries a `Content-Range`
/// header matching the requested byte span `bytes <start>-<end>/<total_len|*>`.
fn validate_content_range(
    headers: &HeaderMap,
    expected_start: u64,
    expected_end: u64,
    expected_total: u64,
) -> PluginResult<()> {
    let raw = headers
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| PluginError::CorruptDownload {
            reason: format!(
                "HTTP 206 missing Content-Range header (expected bytes {expected_start}-{expected_end}/{expected_total})"
            ),
        })?;
    let spec = raw
        .trim()
        .strip_prefix("bytes ")
        .or_else(|| raw.trim().strip_prefix("BYTES "))
        .ok_or_else(|| PluginError::CorruptDownload {
            reason: format!("malformed Content-Range header '{raw}'"),
        })?;
    let (range_part, total_part) =
        spec.split_once('/')
            .ok_or_else(|| PluginError::CorruptDownload {
                reason: format!("malformed Content-Range header '{raw}'"),
            })?;
    let (start_s, end_s) =
        range_part
            .split_once('-')
            .ok_or_else(|| PluginError::CorruptDownload {
                reason: format!("malformed Content-Range range '{raw}'"),
            })?;
    let got_start: u64 = start_s
        .trim()
        .parse()
        .map_err(|_| PluginError::CorruptDownload {
            reason: format!("invalid Content-Range start in '{raw}'"),
        })?;
    let got_end: u64 = end_s
        .trim()
        .parse()
        .map_err(|_| PluginError::CorruptDownload {
            reason: format!("invalid Content-Range end in '{raw}'"),
        })?;
    if got_start != expected_start || got_end != expected_end {
        return Err(PluginError::CorruptDownload {
            reason: format!(
                "Content-Range mismatch: got bytes {got_start}-{got_end}, expected {expected_start}-{expected_end}"
            ),
        });
    }
    let total_trimmed = total_part.trim();
    if total_trimmed != "*" {
        let got_total: u64 = total_trimmed
            .parse()
            .map_err(|_| PluginError::CorruptDownload {
                reason: format!("invalid Content-Range total in '{raw}'"),
            })?;
        if got_total != expected_total {
            return Err(PluginError::CorruptDownload {
                reason: format!(
                    "Content-Range total mismatch: got {got_total}, expected {expected_total}"
                ),
            });
        }
    }
    Ok(())
}

fn parse_content_range_total(headers: &HeaderMap) -> Option<u64> {
    let val = headers.get(CONTENT_RANGE)?.to_str().ok()?;
    let (_, total_str) = val.rsplit_once('/')?;
    total_str.trim().parse::<u64>().ok()
}

fn sub_lang_matches(track_lang: &str, requested: &[String]) -> bool {
    if requested.is_empty() {
        return true;
    }
    let track_lower = track_lang.to_ascii_lowercase();
    requested.iter().any(|req| {
        let r = req.trim().to_ascii_lowercase();
        r == "all"
            || r == "*"
            || track_lower == r
            || track_lower.starts_with(&format!("{r}-"))
            || track_lower.starts_with(&format!("{r}_"))
    })
}

fn ensure_vtt_query(raw_url: &str) -> String {
    if raw_url.contains("fmt=") {
        raw_url.to_string()
    } else if raw_url.contains('?') {
        format!("{raw_url}&fmt=vtt")
    } else {
        format!("{raw_url}?fmt=vtt")
    }
}

/// Converts a WebVTT subtitle document into standard SubRip (`.srt`) format.
pub fn vtt_to_srt(vtt: &str) -> String {
    let normalized = vtt.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::new();
    let mut cue_idx: u64 = 1;

    for block in normalized.split("\n\n") {
        let lines: Vec<&str> = block
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if lines.is_empty() {
            continue;
        }
        let first = lines[0];
        if first.starts_with("WEBVTT")
            || first.starts_with("NOTE")
            || first.starts_with("STYLE")
            || first.starts_with("REGION")
        {
            continue;
        }

        // Find the cue timing line containing `-->`.
        let Some(time_pos) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let timing_raw = lines[time_pos];
        let Some((start_raw, end_and_settings)) = timing_raw.split_once("-->") else {
            continue;
        };
        let end_raw = end_and_settings
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim();
        let start_srt = normalize_srt_timestamp(start_raw.trim());
        let end_srt = normalize_srt_timestamp(end_raw);

        let text_lines: Vec<String> = lines[time_pos + 1..]
            .iter()
            .map(|l| strip_vtt_tags(l))
            .filter(|l| !l.is_empty())
            .collect();
        if text_lines.is_empty() {
            continue;
        }

        use std::fmt::Write as _;
        let _ = writeln!(&mut out, "{cue_idx}");
        let _ = writeln!(&mut out, "{start_srt} --> {end_srt}");
        for tl in text_lines {
            let _ = writeln!(&mut out, "{tl}");
        }
        out.push('\n');
        cue_idx += 1;
    }

    out
}

fn normalize_srt_timestamp(ts: &str) -> String {
    let cleaned = ts.replace('.', ",");
    let colon_count = cleaned.bytes().filter(|&b| b == b':').count();
    if colon_count == 1 {
        format!("00:{cleaned}")
    } else {
        cleaned
    }
}

fn strip_vtt_tags(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_tag = false;
    for ch in line.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.trim().to_string()
}

fn make_part_path(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

fn make_meta_path(part_path: &Path) -> PathBuf {
    let mut os = part_path.as_os_str().to_os_string();
    os.push(".meta");
    PathBuf::from(os)
}

/// Hard download integrity gate: checks non-zero size, expected length, and
/// container magic bytes before renaming `.part` to `dest_path`.
async fn validate_and_commit_part(
    part_path: &Path,
    meta_path: &Path,
    dest_path: &Path,
    expected_len: Option<u64>,
    container: &str,
) -> PluginResult<()> {
    if let Err(err) = verify_file_integrity(part_path, expected_len, container).await {
        // Remove corrupt/empty .part so it can never be mistaken for valid media.
        let _ = fs::remove_file(part_path).await;
        let _ = fs::remove_file(meta_path).await;
        return Err(err);
    }
    if let Err(first_err) = fs::rename(part_path, dest_path).await {
        let _ = fs::remove_file(dest_path).await;
        if let Err(second_err) = fs::rename(part_path, dest_path).await {
            return Err(PluginError::Other(format!(
                "failed moving {} to {} ({first_err}; retry: {second_err})",
                part_path.display(),
                dest_path.display()
            )));
        }
    }
    let _ = fs::remove_file(meta_path).await;
    Ok(())
}

/// Verifies a media file is non-empty, matches `expected_len` (when known),
/// and begins with valid container magic bytes for known container types.
async fn verify_file_integrity(
    path: &Path,
    expected_len: Option<u64>,
    container: &str,
) -> PluginResult<()> {
    let meta = fs::metadata(path)
        .await
        .map_err(|err| PluginError::CorruptDownload {
            reason: format!("output file missing ({}): {err}", path.display()),
        })?;
    let actual_len = meta.len();
    if actual_len == 0 {
        return Err(PluginError::CorruptDownload {
            reason: format!("downloaded file is 0 bytes ({})", path.display()),
        });
    }
    if let Some(exp) = expected_len.filter(|&n| n > 0) {
        if actual_len != exp {
            return Err(PluginError::CorruptDownload {
                reason: format!(
                    "size mismatch for {}: got {actual_len} bytes, expected {exp} bytes",
                    path.display()
                ),
            });
        }
    }

    let mut file = fs::File::open(path).await?;
    let mut header = [0u8; 16];
    let n = file.read(&mut header).await?;
    let head = &header[..n];

    let ext = container.to_ascii_lowercase();
    let valid_magic = match ext.as_str() {
        "mp4" | "m4a" | "m4v" | "mov" | "3gp" => {
            head.len() >= 8
                && matches!(
                    &head[4..8],
                    b"ftyp" | b"styp" | b"moov" | b"mdat" | b"free" | b"wide"
                )
        }
        "webm" | "mkv" => head.len() >= 4 && head[0..4] == [0x1A, 0x45, 0xDF, 0xA3],
        "ts" | "m2ts" => !head.is_empty() && head[0] == 0x47,
        _ => true,
    };

    if !valid_magic {
        return Err(PluginError::CorruptDownload {
            reason: format!("container magic-byte check failed for '{ext}' ({actual_len} bytes)"),
        });
    }
    Ok(())
}

fn emit_phase(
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

fn emit_progress(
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

/// Sanitizes an arbitrary media title into a safe cross-platform filename.
pub fn sanitize_filename(input: &str) -> String {
    let mut out = String::new();
    for (count, ch) in input.chars().enumerate() {
        if count >= 120 {
            break;
        }
        let forbidden = matches!(
            ch,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'..='\x1f'
        );
        if forbidden {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        "mediahub_download".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mh_net::NetConfig;
    use mh_types::FormatProvenance;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;
    use std::thread;

    fn fake_mp4_payload(len: usize) -> Vec<u8> {
        let mut buf = vec![0x42u8; len.max(16)];
        buf[0..4].copy_from_slice(&[0x00, 0x00, 0x00, 0x18]);
        buf[4..8].copy_from_slice(b"ftyp");
        buf[8..12].copy_from_slice(b"isom");
        buf
    }

    fn fake_ts_payload(len: usize) -> Vec<u8> {
        let mut buf = vec![0x11u8; len.max(188)];
        buf[0] = 0x47;
        buf
    }

    fn make_test_format(url: String, content_length: Option<u64>) -> MediaFormat {
        MediaFormat {
            format_id: "18".to_string(),
            url,
            container: "mp4".to_string(),
            mime_type: Some("video/mp4".to_string()),
            video_codec: Some("avc1.42001E".to_string()),
            audio_codec: Some("mp4a.40.2".to_string()),
            width: Some(640),
            height: Some(360),
            fps: Some(30.0),
            bitrate_bps: Some(500_000),
            audio_sample_rate: Some(44_100),
            audio_channels: Some(2),
            content_length,
            has_video: true,
            has_audio: true,
            is_hls: false,
            headers: BTreeMap::new(),
            provenance: FormatProvenance {
                client_name: "TEST".to_string(),
                client_version: "1.0".to_string(),
                extracted_at_unix: 1_700_000_000,
                direct_url: true,
                note: None,
            },
        }
    }

    fn spawn_mock_http_server(
        payload: Vec<u8>,
        max_requests: usize,
    ) -> Result<String, std::io::Error> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        thread::spawn(move || {
            for _ in 0..max_requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut req_buf = [0u8; 2048];
                let n = stream.read(&mut req_buf).unwrap_or(0);
                let req_text = String::from_utf8_lossy(&req_buf[..n]);
                let is_head = req_text.starts_with("HEAD ");
                let range_hdr = req_text.lines().find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    if k.eq_ignore_ascii_case("range") {
                        Some(v.trim().to_string())
                    } else {
                        None
                    }
                });

                if let Some(range_val) = range_hdr {
                    if let Some(spec) = range_val.strip_prefix("bytes=") {
                        let (s_str, e_str) = spec.split_once('-').unwrap_or(("0", ""));
                        let start: usize = s_str.parse().unwrap_or(0);
                        let end: usize = if e_str.is_empty() {
                            payload.len().saturating_sub(1)
                        } else {
                            e_str
                                .parse::<usize>()
                                .unwrap_or(payload.len().saturating_sub(1))
                                .min(payload.len().saturating_sub(1))
                        };
                        if start < payload.len() && start <= end {
                            let slice = &payload[start..=end];
                            let resp = format!(
                                "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                payload.len(),
                                slice.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            if !is_head {
                                let _ = stream.write_all(slice);
                            }
                            continue;
                        }
                    }
                }

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                if !is_head && !payload.is_empty() {
                    let _ = stream.write_all(&payload);
                }
            }
        });
        Ok(format!("http://{addr}/video.mp4"))
    }

    #[test]
    fn sanitizes_windows_unsafe_names() {
        assert_eq!(sanitize_filename("a/b:c*d?e"), "a_b_c_d_e");
        assert_eq!(sanitize_filename(""), "mediahub_download");
        assert_eq!(sanitize_filename("El Waili - track"), "El Waili - track");
        let arabic = "الوايلي ".repeat(30);
        assert!(sanitize_filename(&arabic).chars().count() <= 120);
    }

    #[test]
    fn converts_vtt_to_srt_cleanly() {
        let vtt = "\
WEBVTT
Kind: captions
Language: en

00:00.500 --> 00:02.750 align:start position:0%
Hello <c>world</c>

00:01:02.100 --> 00:01:05.250
Second <00:01:03.000>line
";
        let srt = vtt_to_srt(vtt);
        assert!(srt.contains("1\n00:00:00,500 --> 00:00:02,750\nHello world\n"));
        assert!(srt.contains("2\n00:01:02,100 --> 00:01:05,250\nSecond line\n"));
    }

    #[tokio::test]
    async fn rejects_zero_byte_download_without_committing(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let url = spawn_mock_http_server(Vec::new(), 4)?;
        let net = NetClient::new(NetConfig::default())?;
        let dl = Downloader::new(net, DownloadOptions::default());
        let dir = std::env::temp_dir().join(format!("mh-dl-zero-{}", std::process::id()));
        let dest = dir.join("zero.mp4");
        let fmt = make_test_format(url, None);

        let res = dl.download_format(&fmt, &dest, "progressive", None).await;
        assert!(
            matches!(res, Err(PluginError::CorruptDownload { .. })),
            "got: {res:?}"
        );
        assert!(!dest.exists(), "0-byte file must never be committed");
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn resumes_single_stream_from_existing_part_file(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let payload = fake_mp4_payload(4096);
        let url = spawn_mock_http_server(payload.clone(), 4)?;
        let net = NetClient::new(NetConfig::default())?;
        let dl = Downloader::new(net, DownloadOptions::default());
        let dir = std::env::temp_dir().join(format!("mh-dl-resume-{}", std::process::id()));
        fs::create_dir_all(&dir).await?;
        let dest = dir.join("resumed.mp4");
        let part = make_part_path(&dest);
        fs::write(&part, &payload[..1024]).await?;

        let fmt = make_test_format(url, Some(payload.len() as u64));
        let saved = dl.download_format(&fmt, &dest, "video", None).await?;
        assert_eq!(saved, dest);
        let actual = fs::read(&dest).await?;
        assert_eq!(actual, payload);
        assert!(!part.exists());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn resumes_concurrent_ranges_from_part_meta() -> Result<(), Box<dyn std::error::Error>> {
        let payload = fake_mp4_payload(256 * 1024);
        let url = spawn_mock_http_server(payload.clone(), 6)?;
        let net = NetClient::new(NetConfig::default())?;
        let dl = Downloader::new(
            net,
            DownloadOptions {
                concurrency: 2,
                chunk_size_bytes: 64 * 1024,
                ..DownloadOptions::default()
            },
        );
        let dir = std::env::temp_dir().join(format!("mh-dl-ranged-resume-{}", std::process::id()));
        fs::create_dir_all(&dir).await?;
        let dest = dir.join("ranged.mp4");
        let part = make_part_path(&dest);
        let meta_path = make_meta_path(&part);

        let mut partial = vec![0u8; payload.len()];
        partial[..128 * 1024].copy_from_slice(&payload[..128 * 1024]);
        fs::write(&part, &partial).await?;
        let mut meta = PartMeta::new(payload.len() as u64, 64 * 1024);
        meta.completed[0] = true;
        meta.completed[1] = true;
        meta.save(&meta_path).await?;

        let fmt = make_test_format(url, Some(payload.len() as u64));
        let saved = dl.download_format(&fmt, &dest, "video", None).await?;
        assert_eq!(saved, dest);
        assert_eq!(fs::read(&dest).await?, payload);
        assert!(!part.exists());
        assert!(!meta_path.exists());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn rejects_mismatched_content_range_on_206() -> Result<(), Box<dyn std::error::Error>> {
        let payload = fake_mp4_payload(128 * 1024);
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let total = payload.len();
        thread::spawn(move || {
            for _ in 0..4 {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf);
                    // Deliberately return wrong start offset (bytes 10-65545 instead of 0-65535).
                    let slice = &payload[0..65536];
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 10-65545/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        slice.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(slice);
                }
            }
        });

        let net = NetClient::new(NetConfig::default())?;
        let dl = Downloader::new(
            net,
            DownloadOptions {
                concurrency: 1,
                chunk_size_bytes: 64 * 1024,
                ..DownloadOptions::default()
            },
        );
        let dir = std::env::temp_dir().join(format!("mh-dl-bad-cr-{}", std::process::id()));
        fs::create_dir_all(&dir).await?;
        let dest = dir.join("bad_cr.mp4");
        let fmt = make_test_format(format!("http://{addr}/video.mp4"), Some(total as u64));

        let res = dl.download_format(&fmt, &dest, "video", None).await;
        assert!(
            matches!(res, Err(PluginError::CorruptDownload { .. })),
            "got: {res:?}"
        );
        assert!(!dest.exists());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn preserves_part_and_meta_on_transient_range_error_and_retries_503(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let payload = fake_mp4_payload(128 * 1024);
        let total = payload.len();

        // Server 1: succeeds on chunk 0, fails with 503 on every attempt for chunk 1.
        let listener1 = TcpListener::bind("127.0.0.1:0")?;
        let addr1 = listener1.local_addr()?;
        let p1 = payload.clone();
        thread::spawn(move || {
            for _ in 0..8 {
                if let Ok((mut stream, _)) = listener1.accept() {
                    let mut buf = [0u8; 1024];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.contains("bytes=0-") {
                        let slice = &p1[0..65536];
                        let resp = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-65535/{total}\r\nContent-Length: 65536\r\nConnection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(slice);
                    } else {
                        let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        let _ = stream.write_all(resp.as_bytes());
                    }
                }
            }
        });

        let net = NetClient::new(NetConfig::default())?;
        let dl = Downloader::new(
            net,
            DownloadOptions {
                concurrency: 1,
                chunk_size_bytes: 64 * 1024,
                ..DownloadOptions::default()
            },
        );
        let dir = std::env::temp_dir().join(format!("mh-dl-preserve-{}", std::process::id()));
        fs::create_dir_all(&dir).await?;
        let dest = dir.join("preserve.mp4");
        let part = make_part_path(&dest);
        let meta_path = make_meta_path(&part);

        let fmt1 = make_test_format(format!("http://{addr1}/v.mp4"), Some(total as u64));
        let err = dl.download_format(&fmt1, &dest, "video", None).await;
        assert!(err.is_err());
        // Critical P0 guarantee: `.part` and `.part.meta` MUST still exist with chunk 0 completed.
        assert!(part.exists(), ".part must be preserved on transient error");
        assert!(
            meta_path.exists(),
            ".part.meta must be preserved on transient error"
        );
        let saved_meta = PartMeta::load(&meta_path)
            .await
            .ok_or("missing saved meta")?;
        assert_eq!(saved_meta.completed, vec![true, false]);

        // Server 2: returns 503 once on chunk 1, then succeeds on retry.
        let listener2 = TcpListener::bind("127.0.0.1:0")?;
        let addr2 = listener2.local_addr()?;
        let p2 = payload.clone();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        thread::spawn(move || {
            for _ in 0..4 {
                if let Ok((mut stream, _)) = listener2.accept() {
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf);
                    let attempt = hits_clone.fetch_add(1, Ordering::Relaxed);
                    if attempt == 0 {
                        let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        let _ = stream.write_all(resp.as_bytes());
                    } else {
                        let slice = &p2[65536..131072];
                        let resp = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 65536-131071/{total}\r\nContent-Length: 65536\r\nConnection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(slice);
                    }
                }
            }
        });

        let fmt2 = make_test_format(format!("http://{addr2}/v.mp4"), Some(total as u64));
        let final_path = dl.download_format(&fmt2, &dest, "video", None).await?;
        assert_eq!(final_path, dest);
        assert_eq!(fs::read(&dest).await?, payload);
        assert_eq!(hits.load(Ordering::Relaxed), 2);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn downloads_hls_media_playlist_and_cleans_up_fragments(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let seg0 = fake_ts_payload(512);
        let seg1 = fake_ts_payload(512);
        let mut expected = Vec::new();
        expected.extend_from_slice(&seg0);
        expected.extend_from_slice(&seg1);

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let s0 = seg0.clone();
        let s1 = seg1.clone();
        thread::spawn(move || {
            for _ in 0..4 {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 1024];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.starts_with("GET /index.m3u8") {
                        let body = "#EXTM3U\n#EXTINF:5.0,\nseg0.ts\n#EXTINF:5.0,\nseg1.ts\n#EXT-X-ENDLIST\n";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    } else if req.starts_with("GET /seg0.ts") {
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            s0.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(&s0);
                    } else if req.starts_with("GET /seg1.ts") {
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            s1.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(&s1);
                    }
                }
            }
        });

        let net = NetClient::new(NetConfig::default())?;
        let dl = Downloader::new(net, DownloadOptions::default());
        let dir = std::env::temp_dir().join(format!("mh-dl-hls-{}", std::process::id()));
        fs::create_dir_all(&dir).await?;
        let dest = dir.join("live.ts");
        let mut fmt = make_test_format(format!("http://{addr}/index.m3u8"), None);
        fmt.container = "ts".to_string();
        fmt.is_hls = true;

        let saved = dl.download_format(&fmt, &dest, "hls", None).await?;
        assert_eq!(saved, dest);
        assert_eq!(fs::read(&dest).await?, expected);
        assert!(!dir.join("live.ts.part.frag.0").exists());
        assert!(!dir.join("live.ts.part.frag.1").exists());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
