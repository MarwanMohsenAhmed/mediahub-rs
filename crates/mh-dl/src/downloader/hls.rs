//! HLS master/media playlist resolution and concurrent fragment streaming with
//! fMP4 init segment support and per-fragment retries.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use futures_util::StreamExt;
use mh_core::{parse_m3u8, HlsPlaylist};
use mh_types::{MediaFormat, PluginError, PluginResult};
use reqwest::header::HeaderMap;
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;
use tracing::warn;

use crate::progress::{DownloadPhase, DownloadProgress};

use super::io::{make_meta_path, make_part_path, validate_and_commit_part};
use super::range::{chunk_backoff, is_retryable_chunk_error};
use super::{emit_phase, emit_progress, Downloader, MAX_CHUNK_RETRIES};

impl Downloader {
    pub(crate) async fn download_hls_format(
        &self,
        format: &MediaFormat,
        dest_path: &Path,
        label: &str,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<PathBuf> {
        emit_phase(&progress_tx, label, DownloadPhase::Starting, 0, None);
        let send_cookies = format.send_cookies;
        let headers = self.build_headers(&format.url, &format.headers, send_cookies)?;
        let client = self.client_for(send_cookies).clone();

        let fetch_playlist = |playlist_url: String, hdrs: HeaderMap| {
            let client = client.clone();
            async move {
                let resp = client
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
            }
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

        if let Some(method) = media.encrypted_method.as_deref() {
            return Err(PluginError::Unavailable {
                reason: format!(
                    "encrypted HLS stream (#EXT-X-KEY:METHOD={method}) is not supported yet"
                ),
            });
        }

        let is_fmp4 = media.init_segment_url.is_some();
        let mut fragment_urls = Vec::with_capacity(media.segments.len() + usize::from(is_fmp4));
        if let Some(init_url) = media.init_segment_url {
            fragment_urls.push(init_url);
        }
        for seg in media.segments {
            fragment_urls.push(seg.url);
        }

        let container_check = if is_fmp4 { "mp4" } else { "hls" };
        self.download_fragments_with_options(
            &fragment_urls,
            &format.headers,
            send_cookies,
            Some(container_check),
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
        self.download_fragments_with_options(
            fragment_urls,
            extra_headers,
            false,
            None,
            dest_path,
            label,
            progress_tx,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_fragments_with_options(
        &self,
        fragment_urls: &[String],
        extra_headers: &BTreeMap<String, String>,
        send_cookies: bool,
        container_override: Option<&str>,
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
        let pid = std::process::id();
        let frag_paths: Vec<PathBuf> = (0..fragment_urls.len())
            .map(|idx| PathBuf::from(format!("{}.frag.{pid}.{idx}", part_path.display())))
            .collect();

        let result = self
            .run_fragments_inner(
                fragment_urls,
                &frag_paths,
                extra_headers,
                send_cookies,
                container_override,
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
        send_cookies: bool,
        container_override: Option<&str>,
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
            let client = self.client_for(send_cookies).clone();
            let headers = self.build_headers(url, extra_headers, send_cookies)?;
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

        let container = container_override.unwrap_or_else(|| {
            dest_path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("bin")
        });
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
}
