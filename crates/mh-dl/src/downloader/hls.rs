//! HLS master/media playlist resolution and concurrent fragment streaming with
//! demuxed `#EXT-X-MEDIA:TYPE=AUDIO` muxing, fMP4 init segment support, RAII
//! temp-file cleanup on cancellation, incremental disk reclamation, and retries.

use crate::downloader::io::atomic_write_file;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use mh_core::{parse_m3u8, HlsKey, HlsPlaylist, HlsVariant, MediaPlaylist};
use mh_net::RedactedUrl;
use mh_types::{MediaFormat, PluginError, PluginResult};
use reqwest::header::HeaderMap;
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;
use tracing::warn;

use crate::mux::{mux_video_audio_with_extras, MuxExtras};
use crate::progress::{DownloadPhase, DownloadProgress};

use super::io::{make_meta_path, make_part_path, validate_and_commit_part};
use super::range::{chunk_backoff, is_retryable_chunk_error};
use super::{
    emit_phase, emit_progress, Downloader, RateLimiter, UrlRefresher, MAX_CHUNK_RETRIES,
    MAX_URL_REFRESHES,
};

/// Upper bound for buffering an encrypted fragment in memory before AES-128 decryption.
const MAX_ENCRYPTED_FRAGMENT_BYTES: usize = 128 * 1024 * 1024;

/// Persisted metadata for resumable HLS fragment staging.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
struct HlsFragMeta {
    fingerprint: String,
    total: usize,
    completed: Vec<usize>,
}

fn hls_staging_dir(part_path: &Path) -> PathBuf {
    let mut os = part_path.as_os_str().to_os_string();
    os.push(".hls_frags");
    PathBuf::from(os)
}

fn hls_playlist_fingerprint(urls: &[String], byte_ranges: &[Option<(u64, u64)>]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (idx, raw) in urls.iter().enumerate() {
        let mut key = url::Url::parse(raw)
            .ok()
            .map(|parsed| {
                let mut k = parsed.path().to_string();
                if let Some(q) = parsed.query() {
                    k.push('?');
                    k.push_str(q);
                }
                k
            })
            .unwrap_or_else(|| raw.clone());
        if let Some(Some((offset, len))) = byte_ranges.get(idx) {
            key.push_str(&format!("@{offset}+{len}"));
        }
        for b in key.bytes().chain(std::iter::once(b'|')) {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{hash:016x}:{}", urls.len())
}

/// Validates that a response to an explicit `Range: bytes=<offset>-<end>` request
/// returned HTTP 206 Partial Content and, if `Content-Range` is present, that it matches
/// the requested `[offset, offset + len - 1]` window.
fn validate_byte_range_response(
    status: u16,
    content_range: Option<&str>,
    expected: (u64, u64),
    context: &str,
) -> PluginResult<()> {
    let (offset, len) = expected;
    if len == 0 {
        return Ok(());
    }
    if status != 206 {
        return Err(PluginError::CorruptDownload {
            reason: format!(
                "{context}: server ignored Range header (returned HTTP {status} instead of 206 Partial Content)"
            ),
        });
    }
    let expected_end = offset.saturating_add(len - 1);
    if let Some(raw) = content_range {
        let trimmed = raw.trim();
        let rest = trimmed
            .strip_prefix("bytes ")
            .or_else(|| trimmed.strip_prefix("BYTES "))
            .ok_or_else(|| PluginError::CorruptDownload {
                reason: format!("{context}: invalid Content-Range header '{raw}'"),
            })?;
        let range_part = rest.split('/').next().unwrap_or("");
        let (start_s, end_s) =
            range_part
                .split_once('-')
                .ok_or_else(|| PluginError::CorruptDownload {
                    reason: format!("{context}: invalid Content-Range range '{raw}'"),
                })?;
        let got_start: u64 = start_s
            .trim()
            .parse()
            .map_err(|_| PluginError::CorruptDownload {
                reason: format!("{context}: invalid Content-Range start in '{raw}'"),
            })?;
        let got_end: u64 = end_s
            .trim()
            .parse()
            .map_err(|_| PluginError::CorruptDownload {
                reason: format!("{context}: invalid Content-Range end in '{raw}'"),
            })?;
        if got_start != offset || got_end != expected_end {
            return Err(PluginError::CorruptDownload {
                reason: format!(
                    "{context}: Content-Range mismatch (expected bytes {offset}-{expected_end}, got {got_start}-{got_end})"
                ),
            });
        }
    }
    Ok(())
}

async fn save_hls_frag_meta(meta_path: &Path, meta: &HlsFragMeta) -> PluginResult<()> {
    let bytes = serde_json::to_vec(meta).map_err(|err| {
        PluginError::Other(format!("failed to serialize HLS fragment meta: {err}"))
    })?;
    atomic_write_file(meta_path, &bytes).await
}

#[path = "hls_crypto.rs"]
mod hls_crypto;
#[cfg(test)]
#[path = "hls_tests.rs"]
mod hls_tests;

/// RAII cleanup guard ensuring temporary `.frag.*` and intermediate video/audio
/// HLS files are removed even when the download future is canceled/dropped.
struct FragFilesGuard {
    paths: Vec<PathBuf>,
}

impl FragFilesGuard {
    fn new(paths: Vec<PathBuf>) -> Self {
        Self { paths }
    }
}

impl Drop for FragFilesGuard {
    fn drop(&mut self) {
        for p in &self.paths {
            let _ = std::fs::remove_file(p);
        }
    }
}

impl Downloader {
    async fn fetch_hls_playlist(
        &self,
        playlist_url: &str,
        hdrs: &HeaderMap,
        send_cookies: bool,
    ) -> PluginResult<HlsPlaylist> {
        let net = self.net.clone();
        let mut attempt: u32 = 0;
        loop {
            let res: PluginResult<HlsPlaylist> = async {
                let resp = net
                    .stream_get(playlist_url, hdrs, send_cookies)?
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
                let body = mh_net::read_body_bounded(resp, net.max_response_bytes()).await?;
                let text = String::from_utf8_lossy(&body).into_owned();
                parse_m3u8(&text, &final_url)
            }
            .await;
            match res {
                Ok(pl) => return Ok(pl),
                Err(err) if is_retryable_chunk_error(&err) && attempt < MAX_CHUNK_RETRIES => {
                    let delay = chunk_backoff(attempt);
                    warn!(
                        url = %RedactedUrl(playlist_url),
                        attempt,
                        delay_ms = delay.as_millis() as u64,
                        error = %err,
                        "HLS playlist fetch failed transiently; retrying"
                    );
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
                Err(err) => return Err(err),
            }
        }
    }

    pub(crate) async fn download_hls_format(
        &self,
        format: &MediaFormat,
        dest_path: &Path,
        label: &str,
        refresher: Option<&Arc<dyn UrlRefresher>>,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<PathBuf> {
        emit_phase(&progress_tx, label, DownloadPhase::Starting, 0, None);
        let send_cookies = format.send_cookies;
        let headers = Self::build_headers(&format.headers)?;

        let (media, media_playlist_url, demuxed_audio_playlist, _audio_playlist_url): (
            MediaPlaylist,
            String,
            Option<MediaPlaylist>,
            Option<String>,
        ) = match self
            .fetch_hls_playlist(&format.url, &headers, send_cookies)
            .await?
        {
            HlsPlaylist::Media(m) => (m, format.url.clone(), None, None),
            HlsPlaylist::Master(master) => {
                let best = select_master_variant(&master.variants, format).ok_or_else(|| {
                    PluginError::Unavailable {
                        reason: "HLS master playlist contained no selectable variants".to_string(),
                    }
                })?;
                let video_url = best.url.clone();

                let video_media = match self
                    .fetch_hls_playlist(&video_url, &headers, send_cookies)
                    .await?
                {
                    HlsPlaylist::Media(m) => m,
                    HlsPlaylist::Master(_) => {
                        return Err(PluginError::Parse {
                            context: "resolve HLS variant".to_string(),
                            message: "nested master playlist is not supported".to_string(),
                        });
                    }
                };

                // Resolve demuxed #EXT-X-MEDIA:TYPE=AUDIO track if referenced by variant.
                let audio = if let Some(ref group_id) = best.audio_group {
                    let audio_track = master
                        .media_tracks
                        .iter()
                        .filter(|t| {
                            t.media_type.eq_ignore_ascii_case("AUDIO")
                                && t.group_id == *group_id
                                && t.url.is_some()
                        })
                        .max_by_key(|t| (t.is_default, t.channels.unwrap_or(0)));
                    let Some(track) = audio_track else {
                        return Err(PluginError::Unavailable {
                            reason: format!(
                                "HLS variant references audio group '{group_id}' but no downloadable AUDIO rendition was found"
                            ),
                        });
                    };
                    let audio_url = track.url.clone().ok_or_else(|| PluginError::Unavailable {
                        reason: format!("HLS audio group '{group_id}' missing URI"),
                    })?;
                    let audio_media = match self
                        .fetch_hls_playlist(&audio_url, &headers, send_cookies)
                        .await?
                    {
                        HlsPlaylist::Media(m) => m,
                        HlsPlaylist::Master(_) => {
                            return Err(PluginError::Parse {
                                context: "resolve HLS audio rendition".to_string(),
                                message:
                                    "nested master playlist in audio rendition is not supported"
                                        .to_string(),
                            });
                        }
                    };
                    Some((audio_media, audio_url))
                } else {
                    None
                };
                let (audio_media, audio_url) = match audio {
                    Some((m, u)) => (Some(m), Some(u)),
                    None => (None, None),
                };

                (video_media, video_url, audio_media, audio_url)
            }
        };

        if let Some(audio_pl) = demuxed_audio_playlist {
            if !media.is_endlist || !audio_pl.is_endlist {
                return Err(PluginError::Unavailable {
                    reason: "live HLS streams with demuxed audio playlists are not supported yet"
                        .to_string(),
                });
            }
            let pid = std::process::id();
            let video_tmp = PathBuf::from(format!("{}.hlsvid.{pid}.mp4", dest_path.display()));
            let audio_tmp = PathBuf::from(format!("{}.hlsaud.{pid}.m4a", dest_path.display()));
            let _guard = FragFilesGuard::new(vec![video_tmp.clone(), audio_tmp.clone()]);

            self.download_media_playlist(
                media,
                &format.headers,
                send_cookies,
                &video_tmp,
                &format!("{label} (video)"),
                progress_tx.clone(),
            )
            .await?;
            self.download_media_playlist(
                audio_pl,
                &format.headers,
                send_cookies,
                &audio_tmp,
                &format!("{label} (audio)"),
                progress_tx.clone(),
            )
            .await?;

            emit_phase(&progress_tx, label, DownloadPhase::Muxing, 0, None);
            mux_video_audio_with_extras(
                &self.options.ffmpeg_bin,
                &video_tmp,
                &audio_tmp,
                dest_path,
                &MuxExtras::default(),
                None,
            )
            .await?;
            return Ok(dest_path.to_path_buf());
        }

        if !media.is_endlist {
            return self
                .download_live_media_playlist(
                    &format.format_id,
                    media_playlist_url,
                    media,
                    &format.headers,
                    send_cookies,
                    dest_path,
                    label,
                    refresher,
                    progress_tx,
                )
                .await;
        }

        self.download_media_playlist(
            media,
            &format.headers,
            send_cookies,
            dest_path,
            label,
            progress_tx,
        )
        .await
    }

    /// Records a live HLS media playlist by polling it for newly published segments,
    /// appending each new (and decrypted, when AES-128) fragment in sequence order to
    /// `.part`, and finalizing when `#EXT-X-ENDLIST` appears, Ctrl-C is received, or
    /// `live_max_duration_secs` elapses.
    #[allow(clippy::too_many_arguments)]
    async fn download_live_media_playlist(
        &self,
        format_id: &str,
        mut playlist_url: String,
        initial_media: MediaPlaylist,
        extra_headers: &BTreeMap<String, String>,
        mut send_cookies: bool,
        dest_path: &Path,
        label: &str,
        refresher: Option<&Arc<dyn UrlRefresher>>,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<PathBuf> {
        if let Some(parent) = dest_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).await?;
            }
        }
        let part_path = make_part_path(dest_path);
        let meta_path = make_meta_path(&part_path);
        let _ = fs::remove_file(&part_path).await;
        let mut out = fs::File::create(&part_path).await?;
        let mut request_headers = Self::build_headers(extra_headers)?;
        let mut key_cache: HashMap<String, [u8; 16]> = HashMap::new();
        let rate_limiter: Option<Arc<RateLimiter>> = self
            .options
            .rate_limit_bps
            .map(|bps| Arc::new(RateLimiter::new(bps)));
        let started_at = Instant::now();
        let mut last_progress_at = Instant::now();
        let mut refreshes_used: u32 = 0;
        let mut total_written: u64 = 0;
        let mut last_sequence: Option<u64> = None;
        let mut init_written = false;
        let mut media = initial_media;
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_task = {
            let cancel = Arc::clone(&cancel);
            tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                cancel.store(true, Ordering::Relaxed);
            })
        };

        let result: PluginResult<()> = async {
            loop {
                if !init_written {
                    if let Some(init_url) = media.init_segment_url.clone() {
                        let crypto = match media.init_segment_key.as_ref() {
                            Some(key) if key.method.eq_ignore_ascii_case("AES-128") => {
                                let key_bytes = self
                                    .fetch_hls_key(
                                        key,
                                        &request_headers,
                                        send_cookies,
                                        &mut key_cache,
                                    )
                                    .await?;
                                let iv = key
                                    .iv
                                    .unwrap_or_else(|| hls_crypto::media_sequence_iv(media.media_sequence));
                                Some(hls_crypto::FragmentCrypto { key: key_bytes, iv })
                            }
                            Some(key) => {
                                return Err(PluginError::Unavailable {
                                    reason: format!(
                                        "encrypted live HLS init section (#EXT-X-KEY:METHOD={}) is not supported (only AES-128 is supported)",
                                        key.method
                                    ),
                                });
                            }
                            None => None,
                        };
                        let init_range = media
                            .init_segment_byte_range
                            .map(|br| (br.offset, br.length));
                        let bytes = self
                            .fetch_live_fragment(
                                &init_url,
                                init_range,
                                crypto,
                                &request_headers,
                                send_cookies,
                                rate_limiter.as_deref(),
                                label,
                            )
                            .await?;
                        out.write_all(&bytes).await?;
                        total_written += bytes.len() as u64;
                        out.flush().await?;
                    }
                    init_written = true;
                }

                for seg in media.segments.clone() {
                    if last_sequence.is_some_and(|last| seg.sequence <= last) {
                        continue;
                    }
                    let crypto = match seg.key.as_ref() {
                        Some(key) if key.method.eq_ignore_ascii_case("AES-128") => {
                            let key_bytes = self
                                .fetch_hls_key(
                                    key,
                                    &request_headers,
                                    send_cookies,
                                    &mut key_cache,
                                )
                                .await?;
                            let iv = key
                                .iv
                                .unwrap_or_else(|| hls_crypto::media_sequence_iv(seg.sequence));
                            Some(hls_crypto::FragmentCrypto {
                                key: key_bytes,
                                iv,
                            })
                        }
                        Some(key) => {
                            return Err(PluginError::Unavailable {
                                reason: format!(
                                    "encrypted live HLS stream (#EXT-X-KEY:METHOD={}) is not supported (only AES-128 is supported)",
                                    key.method
                                ),
                            });
                        }
                        None => None,
                    };
                    let seg_range = seg.byte_range.map(|br| (br.offset, br.length));
                    let bytes = self
                        .fetch_live_fragment(
                            &seg.url,
                            seg_range,
                            crypto,
                            &request_headers,
                            send_cookies,
                            rate_limiter.as_deref(),
                            label,
                        )
                        .await?;
                    out.write_all(&bytes).await?;
                    total_written += bytes.len() as u64;
                    last_sequence = Some(seg.sequence);
                    last_progress_at = Instant::now();
                    emit_progress(&progress_tx, label, total_written, None, started_at);
                }
                out.flush().await?;

                if media.is_endlist
                    || cancel.load(Ordering::Relaxed)
                    || self.options.live_max_duration_secs.is_some_and(|secs| {
                        started_at.elapsed() >= Duration::from_secs(secs)
                    })
                {
                    break;
                }
                if self.options.live_stall_timeout_secs.is_some_and(|secs| {
                    last_progress_at.elapsed() >= Duration::from_secs(secs)
                }) {
                    if total_written > 0 {
                        warn!(
                            url = %RedactedUrl(&playlist_url),
                            "Live HLS playlist stalled with no new segments; finalizing recording"
                        );
                        break;
                    }
                    return Err(PluginError::Network {
                        message: "live HLS playlist stalled before any segments were received"
                            .to_string(),
                        status: None,
                        retryable: true,
                    });
                }

                let poll = self.options.live_poll_interval_ms.map(Duration::from_millis).unwrap_or_else(|| {
                    Duration::from_secs_f64(media.target_duration.unwrap_or(6.0).clamp(1.0, 15.0))
                });
                let cancelled = tokio::select! {
                    _ = tokio::time::sleep(poll) => cancel.load(Ordering::Relaxed),
                    _ = tokio::signal::ctrl_c() => {
                        cancel.store(true, Ordering::Relaxed);
                        true
                    }
                };
                if cancelled {
                    break;
                }
                match self
                    .fetch_hls_playlist(&playlist_url, &request_headers, send_cookies)
                    .await
                {
                    Ok(HlsPlaylist::Media(next)) => {
                        // Reset sequence tracking only when an encoder restart rolls the entire
                        // playlist window strictly behind the last recorded segment.
                        if let (Some(prev), Some(last_new)) =
                            (last_sequence, next.segments.last().map(|s| s.sequence))
                        {
                            if last_new < prev {
                                last_sequence = None;
                            }
                        }
                        media = next;
                    }
                    Ok(HlsPlaylist::Master(_)) => {
                        return Err(PluginError::Parse {
                            context: "live HLS playlist refresh".to_string(),
                            message: "live playlist became a master playlist".to_string(),
                        });
                    }
                    Err(PluginError::Network {
                        status: Some(status @ (403 | 410)),
                        ..
                    }) if refresher.is_some() && refreshes_used < MAX_URL_REFRESHES => {
                        if let Some(r) = refresher {
                            refreshes_used += 1;
                            warn!(
                                format_id = %format_id,
                                status,
                                attempt = refreshes_used,
                                "Live HLS playlist returned HTTP {status}; refreshing signed URL"
                            );
                            let refreshed = r.refresh(format_id).await?;
                            playlist_url = refreshed.url;
                            request_headers = Self::build_headers(&refreshed.headers)?;
                            send_cookies = refreshed.send_cookies;
                        }
                    }
                    Err(err) if is_retryable_chunk_error(&err) => {
                        warn!(
                            url = %RedactedUrl(&playlist_url),
                            error = %err,
                            "Live HLS playlist refresh failed transiently; continuing to poll"
                        );
                    }
                    Err(err) => return Err(err),
                }
            }
            Ok(())
        }
        .await;

        cancel_task.abort();
        result?;
        out.flush().await?;
        drop(out);

        let container = if media.init_segment_url.is_some() {
            "mp4"
        } else {
            "hls"
        };
        validate_and_commit_part(
            &part_path,
            &meta_path,
            dest_path,
            Some(total_written),
            container,
        )
        .await?;
        Ok(dest_path.to_path_buf())
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_live_fragment(
        &self,
        url: &str,
        byte_range: Option<(u64, u64)>,
        crypto: Option<hls_crypto::FragmentCrypto>,
        headers: &HeaderMap,
        send_cookies: bool,
        rate_limiter: Option<&RateLimiter>,
        label: &str,
    ) -> PluginResult<Vec<u8>> {
        let mut req_headers = headers.clone();
        if let Some((offset, len)) = byte_range {
            if len > 0 {
                let end = offset.saturating_add(len - 1);
                if let Ok(val) =
                    reqwest::header::HeaderValue::from_str(&format!("bytes={offset}-{end}"))
                {
                    req_headers.insert(reqwest::header::RANGE, val);
                }
            }
        }
        let mut attempt: u32 = 0;
        loop {
            let res: PluginResult<Vec<u8>> = async {
                let resp = self
                    .net
                    .stream_get(url, &req_headers, send_cookies)?
                    .send()
                    .await
                    .map_err(|err| PluginError::Network {
                        message: format!("live HLS fragment request failed: {err}"),
                        status: err.status().map(|s| s.as_u16()),
                        retryable: true,
                    })?;
                let status = resp.status().as_u16();
                if !resp.status().is_success() {
                    return Err(PluginError::Network {
                        message: format!("live HLS fragment returned HTTP {status}"),
                        status: Some(status),
                        retryable: status >= 500 || status == 429,
                    });
                }
                if let Some(expected) = byte_range {
                    let cr = resp
                        .headers()
                        .get(reqwest::header::CONTENT_RANGE)
                        .and_then(|v| v.to_str().ok());
                    validate_byte_range_response(status, cr, expected, "live HLS fragment")?;
                }
                let bytes = mh_net::read_body_bounded(resp, MAX_ENCRYPTED_FRAGMENT_BYTES).await?;
                if let Some((_, expected_len)) = byte_range {
                    if expected_len > 0 && bytes.len() as u64 != expected_len {
                        return Err(PluginError::CorruptDownload {
                            reason: format!(
                                "live HLS byte-range fragment length mismatch (expected {expected_len} bytes, got {})",
                                bytes.len()
                            ),
                        });
                    }
                }
                match crypto.as_ref() {
                    Some(crypto) => hls_crypto::decrypt_aes128_cbc(&bytes, &crypto.key, &crypto.iv)
                        .map_err(|reason| PluginError::CorruptDownload {
                            reason: format!(
                                "live HLS fragment decryption failed ({label}): {reason}"
                            ),
                        }),
                    None => Ok(bytes),
                }
            }
            .await;
            match res {
                Ok(bytes) => {
                    if let Some(limiter) = rate_limiter {
                        limiter.consume(bytes.len() as u64).await;
                    }
                    return Ok(bytes);
                }
                Err(err) if is_retryable_chunk_error(&err) && attempt < MAX_CHUNK_RETRIES => {
                    let delay = chunk_backoff(attempt);
                    warn!(
                        url = %RedactedUrl(url),
                        attempt,
                        delay_ms = delay.as_millis() as u64,
                        error = %err,
                        "Live HLS fragment fetch failed transiently; retrying"
                    );
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
                Err(err) => return Err(err),
            }
        }
    }

    async fn fetch_hls_key(
        &self,
        key: &HlsKey,
        headers: &HeaderMap,
        send_cookies: bool,
        cache: &mut HashMap<String, [u8; 16]>,
    ) -> PluginResult<[u8; 16]> {
        let uri = key.uri.as_deref().ok_or_else(|| PluginError::Unavailable {
            reason: "#EXT-X-KEY METHOD=AES-128 is missing its URI attribute".to_string(),
        })?;
        if let Some(cached) = cache.get(uri) {
            return Ok(*cached);
        }
        let resp = self
            .net
            .stream_get(uri, headers, send_cookies)?
            .send()
            .await
            .map_err(|err| PluginError::Network {
                message: format!("HLS AES-128 key request failed: {err}"),
                status: err.status().map(|s| s.as_u16()),
                retryable: true,
            })?;
        if !resp.status().is_success() {
            return Err(PluginError::Network {
                message: format!("HLS AES-128 key returned HTTP {}", resp.status()),
                status: Some(resp.status().as_u16()),
                retryable: false,
            });
        }
        let body = mh_net::read_body_bounded(resp, 1024).await?;
        if body.len() != 16 {
            return Err(PluginError::CorruptDownload {
                reason: format!("HLS AES-128 key must be 16 bytes, got {}", body.len()),
            });
        }
        let mut key_bytes = [0u8; 16];
        key_bytes.copy_from_slice(&body);
        cache.insert(uri.to_string(), key_bytes);
        Ok(key_bytes)
    }

    async fn download_media_playlist(
        &self,
        media: MediaPlaylist,
        extra_headers: &BTreeMap<String, String>,
        send_cookies: bool,
        dest_path: &Path,
        label: &str,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<PathBuf> {
        let request_headers = Self::build_headers(extra_headers)?;
        let is_fmp4 = media.init_segment_url.is_some();
        let mut fragment_urls = Vec::with_capacity(media.segments.len() + usize::from(is_fmp4));
        let mut byte_ranges: Vec<Option<(u64, u64)>> =
            Vec::with_capacity(media.segments.len() + usize::from(is_fmp4));
        let mut decrypt_plan: Vec<Option<hls_crypto::FragmentCrypto>> =
            Vec::with_capacity(media.segments.len() + usize::from(is_fmp4));
        let mut key_cache: HashMap<String, [u8; 16]> = HashMap::new();

        if let Some(init_url) = media.init_segment_url.clone() {
            let plan = match media.init_segment_key.as_ref() {
                Some(key) if key.method.eq_ignore_ascii_case("AES-128") => {
                    let key_bytes = self
                        .fetch_hls_key(key, &request_headers, send_cookies, &mut key_cache)
                        .await?;
                    let iv = key
                        .iv
                        .unwrap_or_else(|| hls_crypto::media_sequence_iv(media.media_sequence));
                    Some(hls_crypto::FragmentCrypto { key: key_bytes, iv })
                }
                Some(key) => {
                    return Err(PluginError::Unavailable {
                        reason: format!(
                            "encrypted HLS init section (#EXT-X-KEY:METHOD={}) is not supported (only AES-128 is supported)",
                            key.method
                        ),
                    });
                }
                None => None,
            };
            fragment_urls.push(init_url);
            byte_ranges.push(
                media
                    .init_segment_byte_range
                    .map(|br| (br.offset, br.length)),
            );
            decrypt_plan.push(plan);
        }

        for seg in &media.segments {
            let plan = match seg.key.as_ref() {
                Some(key) if key.method.eq_ignore_ascii_case("AES-128") => {
                    let key_bytes = self
                        .fetch_hls_key(key, &request_headers, send_cookies, &mut key_cache)
                        .await?;
                    let iv = key
                        .iv
                        .unwrap_or_else(|| hls_crypto::media_sequence_iv(seg.sequence));
                    Some(hls_crypto::FragmentCrypto { key: key_bytes, iv })
                }
                Some(key) => {
                    return Err(PluginError::Unavailable {
                        reason: format!(
                            "encrypted HLS stream (#EXT-X-KEY:METHOD={}) is not supported (only AES-128 is supported)",
                            key.method
                        ),
                    });
                }
                None => None,
            };
            fragment_urls.push(seg.url.clone());
            byte_ranges.push(seg.byte_range.map(|br| (br.offset, br.length)));
            decrypt_plan.push(plan);
        }

        let container_check = if is_fmp4 { "mp4" } else { "hls" };
        let has_any_decrypt = decrypt_plan.iter().any(Option::is_some);
        let has_any_range = byte_ranges.iter().any(Option::is_some);
        let resume_fingerprint = if self.options.resume {
            Some(hls_playlist_fingerprint(&fragment_urls, &byte_ranges))
        } else {
            None
        };
        self.download_fragments_with_options(
            &fragment_urls,
            if has_any_range {
                Some(byte_ranges.as_slice())
            } else {
                None
            },
            extra_headers,
            send_cookies,
            Some(container_check),
            if has_any_decrypt {
                Some(decrypt_plan.as_slice())
            } else {
                None
            },
            resume_fingerprint.as_deref(),
            dest_path,
            label,
            progress_tx,
        )
        .await
    }

    /// Downloads ordered fragment URLs concurrently with per-fragment retries,
    /// streaming directly to disk and concatenating without full-fragment RAM buffering.
    /// Cleans up all temporary `.frag.*` files on success, failure, and task cancellation.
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
            None,
            extra_headers,
            false,
            None,
            None,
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
        byte_ranges: Option<&[Option<(u64, u64)>]>,
        extra_headers: &BTreeMap<String, String>,
        send_cookies: bool,
        container_override: Option<&str>,
        decrypt_plan: Option<&[Option<hls_crypto::FragmentCrypto>]>,
        resume_fingerprint: Option<&str>,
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
        let staging_dir = resume_fingerprint.map(|_| hls_staging_dir(&part_path));
        let frag_paths: Vec<PathBuf> = match &staging_dir {
            Some(dir) => (0..fragment_urls.len())
                .map(|idx| dir.join(format!("frag_{idx}.bin")))
                .collect(),
            None => (0..fragment_urls.len())
                .map(|idx| PathBuf::from(format!("{}.frag.{pid}.{idx}", part_path.display())))
                .collect(),
        };

        // RAII guard removes `.frag.*` scratch files on failure/cancellation for non-resumable
        // downloads; resumable staging intentionally survives failures until commit succeeds.
        let _frag_guard = staging_dir
            .is_none()
            .then(|| FragFilesGuard::new(frag_paths.clone()));

        self.run_fragments_inner(
            fragment_urls,
            byte_ranges,
            &frag_paths,
            extra_headers,
            send_cookies,
            container_override,
            decrypt_plan,
            staging_dir.as_deref(),
            resume_fingerprint,
            &part_path,
            &meta_path,
            dest_path,
            label,
            progress_tx,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_fragments_inner(
        &self,
        fragment_urls: &[String],
        byte_ranges: Option<&[Option<(u64, u64)>]>,
        frag_paths: &[PathBuf],
        extra_headers: &BTreeMap<String, String>,
        send_cookies: bool,
        container_override: Option<&str>,
        decrypt_plan: Option<&[Option<hls_crypto::FragmentCrypto>]>,
        staging_dir: Option<&Path>,
        resume_fingerprint: Option<&str>,
        part_path: &Path,
        meta_path: &Path,
        dest_path: &Path,
        label: &str,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<PathBuf> {
        let decrypt_plan: Option<Vec<Option<hls_crypto::FragmentCrypto>>> =
            decrypt_plan.map(<[Option<hls_crypto::FragmentCrypto>]>::to_vec);
        let byte_ranges: Option<Vec<Option<(u64, u64)>>> =
            byte_ranges.map(<[Option<(u64, u64)>]>::to_vec);
        let semaphore = Arc::new(Semaphore::new(self.options.concurrency.max(1)));
        let downloaded_total = Arc::new(AtomicU64::new(0));
        let started_at = Instant::now();
        let mut join_set = JoinSet::new();
        let request_headers = Self::build_headers(extra_headers)?;
        let net = self.net.clone();

        // Resume state: load or initialize staging metadata, verify previously completed
        // fragment files still exist and are non-empty, and pre-count their bytes.
        let mut resumed: Vec<bool> = vec![false; fragment_urls.len()];
        let mut resume_meta: Option<(PathBuf, Arc<tokio::sync::Mutex<HlsFragMeta>>)> = None;
        if let (Some(dir), Some(fingerprint)) = (staging_dir, resume_fingerprint) {
            fs::create_dir_all(dir).await?;
            let frag_meta_path = dir.join("meta.json");
            let existing = fs::read_to_string(&frag_meta_path)
                .await
                .ok()
                .and_then(|raw| serde_json::from_str::<HlsFragMeta>(&raw).ok());
            let mut meta = match existing {
                Some(meta)
                    if meta.fingerprint == fingerprint && meta.total == fragment_urls.len() =>
                {
                    meta
                }
                _ => {
                    let _ = fs::remove_dir_all(dir).await;
                    fs::create_dir_all(dir).await?;
                    HlsFragMeta {
                        fingerprint: fingerprint.to_string(),
                        total: fragment_urls.len(),
                        completed: Vec::new(),
                    }
                }
            };
            let mut verified = Vec::new();
            let mut preloaded_bytes = 0u64;
            for idx in meta.completed {
                if idx >= frag_paths.len() {
                    continue;
                }
                if let Ok(md) = fs::metadata(&frag_paths[idx]).await {
                    if md.is_file() && md.len() > 0 {
                        preloaded_bytes = preloaded_bytes.saturating_add(md.len());
                        verified.push(idx);
                    }
                }
            }
            verified.sort_unstable();
            verified.dedup();
            meta.completed = verified;
            for idx in &meta.completed {
                resumed[*idx] = true;
            }
            downloaded_total.store(preloaded_bytes, Ordering::Relaxed);
            save_hls_frag_meta(&frag_meta_path, &meta).await?;
            let meta_arc = Arc::new(tokio::sync::Mutex::new(meta));
            resume_meta = Some((frag_meta_path, meta_arc));
        }
        let mut parts: Vec<(usize, PathBuf)> = Vec::with_capacity(fragment_urls.len());
        let rate_limiter: Option<Arc<RateLimiter>> = self
            .options
            .rate_limit_bps
            .map(|bps| Arc::new(RateLimiter::new(bps)));

        for (idx, url) in fragment_urls.iter().enumerate() {
            if resumed[idx] {
                parts.push((idx, frag_paths[idx].clone()));
                continue;
            }
            let permit = semaphore
                .clone()
                .acquire_owned()
                .await
                .map_err(|err| PluginError::Other(format!("semaphore closed: {err}")))?;
            let net = net.clone();
            let mut headers = request_headers.clone();
            let expected_range = byte_ranges
                .as_ref()
                .and_then(|r| r.get(idx).copied())
                .flatten();
            if let Some((offset, len)) = expected_range {
                if len > 0 {
                    let end = offset.saturating_add(len - 1);
                    if let Ok(val) =
                        reqwest::header::HeaderValue::from_str(&format!("bytes={offset}-{end}"))
                    {
                        headers.insert(reqwest::header::RANGE, val);
                    }
                }
            }
            let url = url.clone();
            let frag_path = frag_paths[idx].clone();
            let counter = Arc::clone(&downloaded_total);
            let rate_limiter = rate_limiter.clone();
            let decrypt = decrypt_plan
                .as_ref()
                .and_then(|plan| plan.get(idx).copied())
                .flatten();
            join_set.spawn(async move {
                let _permit = permit;
                let mut attempt: u32 = 0;
                loop {
                    let mut written = 0u64;
                    let attempt_res: PluginResult<()> = async {
                        let resp = net
                            .stream_get(&url, &headers, send_cookies)?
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
                        if let Some(expected) = expected_range {
                            let cr = resp
                                .headers()
                                .get(reqwest::header::CONTENT_RANGE)
                                .and_then(|v| v.to_str().ok());
                            validate_byte_range_response(
                                status,
                                cr,
                                expected,
                                &format!("fragment {idx}"),
                            )?;
                        }
                        if let Some(crypto) = decrypt {
                            let mut ciphertext: Vec<u8> = Vec::new();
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
                                if ciphertext.len().saturating_add(chunk.len())
                                    > MAX_ENCRYPTED_FRAGMENT_BYTES
                                {
                                    return Err(PluginError::CorruptDownload {
                                        reason: format!(
                                            "encrypted fragment {idx} exceeded {MAX_ENCRYPTED_FRAGMENT_BYTES} bytes"
                                        ),
                                    });
                                }
                                ciphertext.extend_from_slice(&chunk);
                                if let Some(rate) = &rate_limiter {
                                    rate.consume(chunk.len() as u64).await;
                                }
                            }
                            if ciphertext.is_empty() {
                                return Err(PluginError::CorruptDownload {
                                    reason: format!("fragment {idx} returned 0 bytes"),
                                });
                            }
                            if let Some((_, expected_len)) = expected_range {
                                if expected_len > 0 && ciphertext.len() as u64 != expected_len {
                                    return Err(PluginError::CorruptDownload {
                                        reason: format!(
                                            "fragment {idx} byte-range length mismatch (expected {expected_len} bytes, got {})",
                                            ciphertext.len()
                                        ),
                                    });
                                }
                            }
                            let plaintext = hls_crypto::decrypt_aes128_cbc(
                                &ciphertext,
                                &crypto.key,
                                &crypto.iv,
                            )
                            .map_err(|reason| PluginError::CorruptDownload {
                                reason: format!(
                                    "fragment {idx} AES-128-CBC decryption failed: {reason}"
                                ),
                            })?;
                            let mut file = fs::File::create(&frag_path)
                                .await
                                .map_err(mh_types::classify_io_error)?;
                            file.write_all(&plaintext)
                                .await
                                .map_err(mh_types::classify_io_error)?;
                            file.sync_data()
                                .await
                                .map_err(mh_types::classify_io_error)?;
                            file.flush().await?;
                            written = plaintext.len() as u64;
                            counter.fetch_add(written, Ordering::Relaxed);
                        } else {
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
                                if let Some(rate) = &rate_limiter {
                                    rate.consume(n).await;
                                }
                                written += n;
                                counter.fetch_add(n, Ordering::Relaxed);
                            }
                            file.flush().await?;
                            if written == 0 {
                                return Err(PluginError::CorruptDownload {
                                    reason: format!("fragment {idx} returned 0 bytes"),
                                });
                            }
                            if let Some((_, expected_len)) = expected_range {
                                if expected_len > 0 && written != expected_len {
                                    return Err(PluginError::CorruptDownload {
                                        reason: format!(
                                            "fragment {idx} byte-range length mismatch (expected {expected_len} bytes, got {written})"
                                        ),
                                    });
                                }
                            }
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

        while let Some(joined) = join_set.join_next().await {
            let item = joined
                .map_err(|err| PluginError::Other(format!("fragment task panicked: {err}")))?;
            let (got_idx, got_path) = item?;
            if let Some((frag_meta_path, meta_arc)) = &resume_meta {
                let mut meta = meta_arc.lock().await;
                if !meta.completed.contains(&got_idx) {
                    meta.completed.push(got_idx);
                    meta.completed.sort_unstable();
                    save_hls_frag_meta(frag_meta_path, &meta).await?;
                }
            }
            parts.push((got_idx, got_path));
            emit_progress(
                &progress_tx,
                label,
                downloaded_total.load(Ordering::Relaxed),
                None,
                started_at,
            );
        }
        parts.sort_by_key(|(idx, _)| *idx);

        // Stream fragments sequentially into `.part` and delete each `.frag.*` immediately
        // after copy to avoid 2x peak disk space usage on weak PCs/phones.
        let mut out = fs::File::create(part_path).await?;
        let mut total_written = 0u64;
        for (_, frag) in &parts {
            let mut reader = fs::File::open(frag).await?;
            let copied = tokio::io::copy(&mut reader, &mut out).await?;
            drop(reader);
            let _ = fs::remove_file(frag).await;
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
        if let Some(dir) = staging_dir {
            let _ = fs::remove_dir_all(dir).await;
        }
        Ok(dest_path.to_path_buf())
    }
}

/// Selects the best HLS master variant honoring the requested target height
/// (when present on `format`) and avoiding AV1 when the format is non-AV1.
fn select_master_variant<'a>(
    variants: &'a [HlsVariant],
    format: &MediaFormat,
) -> Option<&'a HlsVariant> {
    if variants.is_empty() {
        return None;
    }
    let want_av1 = format
        .video_codec
        .as_deref()
        .is_some_and(|c| c.to_ascii_lowercase().starts_with("av01"));
    let target_h = format.height;

    variants.iter().max_by_key(|v| {
        let h = v.height.unwrap_or(0);
        let is_av1 = v
            .codecs
            .as_deref()
            .is_some_and(|c| c.to_ascii_lowercase().contains("av01"));
        let codec_ok = want_av1 || !is_av1;
        let within_target = target_h.map(|th| h <= th).unwrap_or(true);
        (within_target, codec_ok, h, v.bandwidth)
    })
}
