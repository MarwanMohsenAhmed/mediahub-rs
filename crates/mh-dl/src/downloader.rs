//! HTTP media downloader with `.part` resume, concurrent byte-range support,
//! progress reporting, and automatic `ffmpeg` muxing for adaptive streams.
//!
//! Reconstructed during Phase 0 assembly: the Neon PDF delivery corrupted this
//! file beyond line-level repair, so it was rewritten preserving the designed
//! public API (`Downloader`, `DownloadOptions`, `sanitize_filename`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use futures_util::StreamExt;
use mh_core::SelectedStream;
use mh_net::NetClient;
use mh_types::{MediaFormat, PluginError, PluginResult};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT_RANGES, COOKIE, RANGE};
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;
use tracing::debug;

use crate::mux::{choose_mux_extension, mux_video_audio};
use crate::progress::{DownloadPhase, DownloadProgress};

/// Configuration controlling concurrency, chunk sizing, resume, and muxing.
#[derive(Debug, Clone)]
pub struct DownloadOptions {
    /// Maximum concurrent range or fragment requests (default: `4`).
    pub concurrency: usize,
    /// Byte size per range chunk (default: 4 MiB).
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
            chunk_size_bytes: 4 * 1024 * 1024,
            ffmpeg_bin: "ffmpeg".to_string(),
            resume: true,
        }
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
                let dest = output_dir.join(format!("{safe_stem}.{}", fmt.container));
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
                let dest = output_dir.join(format!("{safe_stem}.{}", fmt.container));
                self.download_format(fmt, &dest, "audio", progress_tx.clone())
                    .await?;
                emit_phase(&progress_tx, "audio", DownloadPhase::Finished, 0, None);
                Ok(dest)
            }
            SelectedStream::VideoAndAudio { video, audio } => {
                let video_tmp = output_dir.join(format!("{safe_stem}.video.{}", video.container));
                let audio_tmp = output_dir.join(format!("{safe_stem}.audio.{}", audio.container));
                let final_ext = choose_mux_extension(&video.container, &audio.container);
                let final_path = output_dir.join(format!("{safe_stem}.{final_ext}"));
                self.download_format(video, &video_tmp, "video", progress_tx.clone())
                    .await?;
                self.download_format(audio, &audio_tmp, "audio", progress_tx.clone())
                    .await?;
                emit_phase(&progress_tx, "mux", DownloadPhase::Muxing, 0, None);
                mux_video_audio(
                    &self.options.ffmpeg_bin,
                    &video_tmp,
                    &audio_tmp,
                    &final_path,
                )
                .await?;
                let _ = fs::remove_file(&video_tmp).await;
                let _ = fs::remove_file(&audio_tmp).await;
                emit_phase(&progress_tx, "mux", DownloadPhase::Finished, 0, None);
                Ok(final_path)
            }
        }
    }

    /// Downloads a single [`MediaFormat`] to `dest_path` via a `.part` file.
    pub async fn download_format(
        &self,
        format: &MediaFormat,
        dest_path: &Path,
        label: &str,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<PathBuf> {
        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent).await?;
        }
        let part_path = make_part_path(dest_path);
        let existing_len = if self.options.resume {
            fs::metadata(&part_path).await.map(|m| m.len()).unwrap_or(0)
        } else {
            0
        };
        emit_phase(
            &progress_tx,
            label,
            DownloadPhase::Starting,
            existing_len,
            format.content_length,
        );
        let headers = self.build_headers(&format.url, &format.headers)?;
        // Prefer byte-range requests whenever the total size is known: several
        // CDNs (googlevideo included) throttle unbounded single-stream GETs
        // hard, while ranged requests run at line speed. Fall back to a plain
        // stream if the server rejects ranges.
        if existing_len == 0 {
            let probed = match format.content_length {
                Some(total) if total > 0 => Some(total),
                _ => self.probe_range_support(&format.url, &headers).await,
            };
            if let Some(total_len) = probed {
                debug!(
                    url = %format.url,
                    total_len,
                    concurrency = self.options.concurrency,
                    "using byte-range download"
                );
                match self
                    .download_concurrent_ranges(
                        &format.url,
                        &headers,
                        &part_path,
                        total_len,
                        label,
                        progress_tx.clone(),
                    )
                    .await
                {
                    Ok(()) => {
                        commit_part_file(&part_path, dest_path).await?;
                        return Ok(dest_path.to_path_buf());
                    }
                    Err(err) => {
                        debug!(error = %err, "byte-range download failed; falling back to single stream");
                    }
                }
            }
        }
        self.download_single_stream(
            &format.url,
            &headers,
            &part_path,
            existing_len,
            format.content_length,
            label,
            progress_tx,
        )
        .await?;
        commit_part_file(&part_path, dest_path).await?;
        Ok(dest_path.to_path_buf())
    }

    /// Downloads ordered fragment URLs concurrently and concatenates them.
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
            let frag_path = PathBuf::from(format!("{}.frag.{idx}", part_path.display()));
            let counter = Arc::clone(&downloaded_total);
            join_set.spawn(async move {
                let _permit = permit;
                let resp = client
                    .get(&url)
                    .headers(headers)
                    .send()
                    .await
                    .map_err(|err| PluginError::Network {
                        message: format!("fragment {idx} request failed: {err}"),
                        status: err.status().map(|s| s.as_u16()),
                        retryable: true,
                    })?;
                if !resp.status().is_success() {
                    return Err(PluginError::Network {
                        message: format!("fragment {idx} returned HTTP {}", resp.status()),
                        status: Some(resp.status().as_u16()),
                        retryable: resp.status().as_u16() >= 500,
                    });
                }
                let bytes = resp.bytes().await.map_err(|err| PluginError::Network {
                    message: format!("fragment {idx} body failed: {err}"),
                    status: None,
                    retryable: true,
                })?;
                counter.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                fs::write(&frag_path, &bytes).await?;
                Ok::<(usize, PathBuf), PluginError>((idx, frag_path))
            });
        }
        let mut parts: Vec<(usize, PathBuf)> = Vec::new();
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
        let mut out = fs::File::create(&part_path).await?;
        for (_, frag) in &parts {
            let data = fs::read(frag).await?;
            out.write_all(&data).await?;
            let _ = fs::remove_file(frag).await;
        }
        out.flush().await?;
        commit_part_file(&part_path, dest_path).await?;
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
        resp.content_length()
    }

    async fn download_concurrent_ranges(
        &self,
        url: &str,
        headers: &HeaderMap,
        part_path: &Path,
        total_len: u64,
        label: &str,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<()> {
        let chunk = self
            .options
            .chunk_size_bytes
            .min((total_len / self.options.concurrency.max(1) as u64).max(256 * 1024))
            .max(64 * 1024);
        let semaphore = Arc::new(Semaphore::new(self.options.concurrency.max(1)));
        let downloaded_total = Arc::new(AtomicU64::new(0));
        let started_at = Instant::now();
        let mut join_set = JoinSet::new();
        let mut start = 0u64;
        let mut idx = 0usize;
        while start < total_len {
            let end = (start + chunk).min(total_len) - 1;
            let permit = semaphore
                .clone()
                .acquire_owned()
                .await
                .map_err(|err| PluginError::Other(format!("semaphore closed: {err}")))?;
            let client = self.net.reqwest_client().clone();
            let mut req_headers = headers.clone();
            req_headers.insert(
                RANGE,
                HeaderValue::from_str(&format!("bytes={start}-{end}"))
                    .map_err(|err| PluginError::Other(format!("invalid Range header: {err}")))?,
            );
            let url = url.to_string();
            let chunk_path = PathBuf::from(format!("{}.chunk.{idx}", part_path.display()));
            let counter = Arc::clone(&downloaded_total);
            join_set.spawn(async move {
                let _permit = permit;
                let resp = client
                    .get(&url)
                    .headers(req_headers)
                    .send()
                    .await
                    .map_err(|err| PluginError::Network {
                        message: format!("range chunk {idx} request failed: {err}"),
                        status: err.status().map(|s| s.as_u16()),
                        retryable: true,
                    })?;
                let status = resp.status().as_u16();
                if status != 206 {
                    return Err(PluginError::Network {
                        message: format!("range chunk {idx} returned HTTP {status}"),
                        status: Some(status),
                        retryable: status >= 500,
                    });
                }
                let bytes = resp.bytes().await.map_err(|err| PluginError::Network {
                    message: format!("range chunk {idx} body failed: {err}"),
                    status: None,
                    retryable: true,
                })?;
                counter.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                fs::write(&chunk_path, &bytes).await?;
                Ok::<(usize, PathBuf), PluginError>((idx, chunk_path))
            });
            start = end + 1;
            idx += 1;
        }
        let mut parts: Vec<(usize, PathBuf)> = Vec::new();
        while let Some(joined) = join_set.join_next().await {
            let item =
                joined.map_err(|err| PluginError::Other(format!("chunk task panicked: {err}")))?;
            parts.push(item?);
            emit_progress(
                &progress_tx,
                label,
                downloaded_total.load(Ordering::Relaxed),
                Some(total_len),
                started_at,
            );
        }
        parts.sort_by_key(|(i, _)| *i);
        let mut out = fs::File::create(part_path).await?;
        for (_, chunk_path) in &parts {
            let data = fs::read(chunk_path).await?;
            out.write_all(&data).await?;
            let _ = fs::remove_file(chunk_path).await;
        }
        out.flush().await?;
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
    ) -> PluginResult<()> {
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
            debug!(part = %part_path.display(), existing_len, "server returned 416; treating part as complete");
            return Ok(());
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
        let total = resp
            .content_length()
            .map(|len| if append { len + existing_len } else { len })
            .or(total_hint);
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
            file.write_all(&chunk).await?;
            downloaded += chunk.len() as u64;
            emit_progress(&progress_tx, label, downloaded, total, started_at);
        }
        file.flush().await?;
        Ok(())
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

fn make_part_path(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

async fn commit_part_file(part_path: &Path, dest_path: &Path) -> PluginResult<()> {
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
    let mut out = String::with_capacity(input.len().min(120));
    for ch in input.chars() {
        let forbidden = matches!(
            ch,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'..='\x1f'
        );
        if forbidden {
            out.push('_');
        } else {
            out.push(ch);
        }
        if out.len() >= 120 {
            break;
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

    #[test]
    fn sanitizes_windows_unsafe_names() {
        assert_eq!(sanitize_filename("a/b:c*d?e"), "a_b_c_d_e");
        assert_eq!(sanitize_filename(""), "mediahub_download");
        assert_eq!(sanitize_filename("El Waili - track"), "El Waili - track");
    }
}
