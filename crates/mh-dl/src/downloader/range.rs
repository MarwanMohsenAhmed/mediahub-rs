//! Dynamic byte-range downloader with adaptive chunk sizing, bounded worker pool,
//! IDM-style dynamic work splitting, `.part.meta` bitmap resume, HTTP 403 URL-expiry
//! signaling, strict HTTP 206 `Content-Range` validation, and single-stream fallback.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use mh_types::{classify_io_error, PluginError, PluginResult};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT_RANGES, CONTENT_RANGE, RANGE, RETRY_AFTER};
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, Mutex, Notify};
use tokio::task::JoinSet;
use tracing::{debug, warn};

use crate::progress::DownloadProgress;

use super::part_meta::PartMeta;
use super::{emit_progress, Downloader, CHUNK_RETRY_BASE_MS, MAX_CHUNK_RETRIES, META_TMP_SEQ};

/// Minimum byte span required before a pending chunk is dynamically subdivided
/// for an idle worker (256 KiB floor per resulting sub-range).
const MIN_SPLIT_SUBRANGE_BYTES: u64 = 256 * 1024;

/// Default base chunk size threshold used to recognize whether the caller left
/// `DownloadOptions::chunk_size_bytes` at its default 1 MiB value.
const DEFAULT_BASE_CHUNK_BYTES: u64 = 1024 * 1024;

/// Internal error classification for byte-range chunk execution.
pub(crate) enum RangeRunError {
    /// Server ignored `Range` (returned HTTP 200) before any chunks completed;
    /// safe to fall back to single-stream download.
    ServerIgnoredRange,
    /// Upstream returned HTTP 403 Forbidden (likely expired signed URL);
    /// caller should refresh the stream URL and resume from `.part` + `.part.meta`.
    UrlExpired { status: u16 },
    /// Transient or terminal error; caller must preserve `.part` and `.part.meta`.
    Fatal(PluginError),
}

/// A single disjoint byte-range job belonging to a `PartMeta` chunk slot `chunk_idx`.
///
/// Multiple `ChunkJob`s may share the same `chunk_idx` after dynamic splitting;
/// each writes to its own non-overlapping `[start..=end]` span and decrements
/// `remaining_by_chunk[chunk_idx]` upon completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ChunkJob {
    chunk_idx: usize,
    start: u64,
    end: u64,
}

impl ChunkJob {
    fn len(self) -> u64 {
        (self.end - self.start) + 1
    }

    /// Splits this job into two disjoint halves if its length is at least
    /// `2 * MIN_SPLIT_SUBRANGE_BYTES`, returning `(left_half, right_half)`.
    fn try_split(self) -> Option<(Self, Self)> {
        let len = self.len();
        if len < MIN_SPLIT_SUBRANGE_BYTES * 2 {
            return None;
        }
        let mid = self.start + (len / 2) - 1;
        let left = Self {
            chunk_idx: self.chunk_idx,
            start: self.start,
            end: mid,
        };
        let right = Self {
            chunk_idx: self.chunk_idx,
            start: mid + 1,
            end: self.end,
        };
        Some((left, right))
    }
}

/// Computes an adaptive chunk size for a fresh download based on `total_len`.
///
/// - Preserves custom caller-configured chunk sizes (e.g. unit tests with 64 KiB).
/// - For default 1 MiB configs, scales cleanly across file sizes:
///   - `<= 4 MiB`: `256 KiB` (fast parallel completion on short clips)
///   - `<= 64 MiB`: `1 MiB` (fine-grained resume)
///   - `<= 256 MiB`: `2 MiB` (fewer range round-trips)
///   - `> 256 MiB`: `4 MiB` (high throughput + low `.part.meta` churn)
pub(crate) fn choose_dynamic_chunk_size(total_len: u64, configured_base: u64) -> u64 {
    let base = if configured_base == DEFAULT_BASE_CHUNK_BYTES {
        if total_len <= 4 * 1024 * 1024 {
            256 * 1024
        } else if total_len <= 64 * 1024 * 1024 {
            1024 * 1024
        } else if total_len <= 256 * 1024 * 1024 {
            2 * 1024 * 1024
        } else {
            4 * 1024 * 1024
        }
    } else {
        configured_base
    };
    base.min(total_len).max(64 * 1024)
}

/// AIMD concurrency limiter for byte-range requests.
///
/// googlevideo resets mid-body streams when too many range connections hit it
/// at once (observed on Windows: 4 chunks x video+audio = 8 connections, all
/// failing with "error decoding response body" in lockstep). This limiter
/// starts conservative for small files, halves its limit on every transient
/// chunk failure (floor 1 = sequential), imposes a short cooldown so sibling
/// chunks do not retry in a thundering herd, and slowly re-opens after a
/// streak of successes.
pub(crate) struct AdaptiveLimiter {
    state: StdMutex<LimiterState>,
    notify: Notify,
}

struct LimiterState {
    limit: usize,
    max_limit: usize,
    inflight: usize,
    success_streak: usize,
    failures: usize,
    cooldown_until: Option<Instant>,
}

pub(crate) struct AdaptivePermit<'a> {
    limiter: &'a AdaptiveLimiter,
}

impl Drop for AdaptivePermit<'_> {
    fn drop(&mut self) {
        if let Ok(mut st) = self.limiter.state.lock() {
            st.inflight = st.inflight.saturating_sub(1);
        }
        self.limiter.notify.notify_waiters();
    }
}

impl AdaptiveLimiter {
    pub(crate) fn new(initial_limit: usize, max_limit: usize) -> Self {
        let max_limit = max_limit.max(1);
        Self {
            state: StdMutex::new(LimiterState {
                limit: initial_limit.clamp(1, max_limit),
                max_limit,
                inflight: 0,
                success_streak: 0,
                failures: 0,
                cooldown_until: None,
            }),
            notify: Notify::new(),
        }
    }

    /// Conservative starting parallelism: small files gain nothing from many
    /// connections and are exactly where googlevideo throttling bites.
    pub(crate) fn initial_limit_for(total_len: u64, configured: usize) -> usize {
        let configured = configured.max(1);
        if total_len <= 8 * 1024 * 1024 {
            1
        } else if total_len <= 32 * 1024 * 1024 {
            configured.min(2)
        } else {
            configured
        }
    }

    pub(crate) async fn acquire(&self) -> AdaptivePermit<'_> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            // Register interest before checking state so a notify between
            // the check and the await is not lost.
            let _ = notified.as_mut().enable();
            let wait = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(until) = st.cooldown_until {
                    let now = Instant::now();
                    if until > now {
                        Some(until - now)
                    } else {
                        st.cooldown_until = None;
                        None
                    }
                } else {
                    None
                }
                .or_else(|| {
                    if st.inflight < st.limit {
                        st.inflight += 1;
                        // Sentinel: zero wait means "permit granted".
                        Some(Duration::ZERO)
                    } else {
                        None
                    }
                })
            };
            match wait {
                Some(Duration::ZERO) => return AdaptivePermit { limiter: self },
                Some(cooldown) => tokio::time::sleep(cooldown).await,
                None => notified.await,
            }
        }
    }

    /// Records a transient failure: halves the limit, starts a cooldown,
    /// and returns the running failure count (for warn-log dedupe).
    pub(crate) fn on_failure(&self) -> usize {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.failures += 1;
        st.success_streak = 0;
        st.limit = (st.limit / 2).max(1);
        let cooldown_ms = (250u64 * st.failures as u64).min(2_000);
        st.cooldown_until = Some(Instant::now() + Duration::from_millis(cooldown_ms));
        let failures = st.failures;
        drop(st);
        self.notify.notify_waiters();
        failures
    }

    pub(crate) fn on_success(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.success_streak += 1;
        if st.limit < st.max_limit && st.success_streak >= st.limit * 2 {
            st.limit += 1;
            st.success_streak = 0;
            drop(st);
            self.notify.notify_waiters();
        }
    }

    pub(crate) fn failures(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .failures
    }

    #[cfg(test)]
    pub(crate) fn current_limit(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).limit
    }
}

/// Pops the next job from `queue`, dynamically subdividing large jobs when the queue
/// has fewer pending items than active workers so no worker sits idle on the tail.
fn pop_or_split_job(queue: &mut VecDeque<ChunkJob>, target_workers: usize) -> Option<ChunkJob> {
    let job = queue.pop_front()?;
    if queue.len() < target_workers {
        if let Some((left, right)) = job.try_split() {
            queue.push_front(right);
            return Some(left);
        }
    }
    Some(job)
}

impl Downloader {
    pub(crate) async fn probe_range_support(
        &self,
        url: &str,
        headers: &HeaderMap,
        send_cookies: bool,
    ) -> Option<u64> {
        let resp = self
            .net
            .stream_head(url, headers, send_cookies)
            .ok()?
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
    pub(crate) async fn download_concurrent_ranges(
        &self,
        url: &str,
        headers: &HeaderMap,
        send_cookies: bool,
        part_path: &Path,
        meta_path: &Path,
        total_len: u64,
        existing_meta: Option<PartMeta>,
        resume_key: Option<&str>,
        label: &str,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> Result<(), RangeRunError> {
        if total_len == 0 {
            return Err(RangeRunError::Fatal(PluginError::CorruptDownload {
                reason: "upstream reported 0-byte content length".to_string(),
            }));
        }

        let dynamic_chunk = choose_dynamic_chunk_size(total_len, self.options.chunk_size_bytes);

        // Resume identity comes from the format's content key, never from the (signed,
        // rotating) URL, so a 403 refresh to a different CDN host preserves the bitmap.
        let meta = match existing_meta {
            Some(m)
                if m.matches_resume(total_len, resume_key)
                    && fs::metadata(part_path).await.is_ok() =>
            {
                m
            }
            _ => {
                PartMeta::with_resume_key(total_len, dynamic_chunk, resume_key.map(str::to_string))
            }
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
            .map_err(|e| RangeRunError::Fatal(classify_io_error(e)))?;
        let current_file_len = prealloc
            .metadata()
            .await
            .map_err(|e| RangeRunError::Fatal(classify_io_error(e)))?
            .len();
        if current_file_len != total_len {
            if let Err(err) = prealloc.set_len(total_len).await {
                let kind = err.kind();
                if kind == std::io::ErrorKind::Unsupported
                    || kind == std::io::ErrorKind::InvalidInput
                {
                    debug!(error = %err, "filesystem does not support set_len preallocation; continuing lazily");
                } else {
                    drop(prealloc);
                    let classified = classify_io_error(err);
                    if matches!(classified, PluginError::DiskLimit { .. }) {
                        let _ = fs::remove_file(part_path).await;
                        let _ = fs::remove_file(meta_path).await;
                    }
                    return Err(RangeRunError::Fatal(classified));
                }
            }
        }
        let shared_part_file = Arc::new(prealloc.into_std().await);
        meta.save(meta_path).await.map_err(RangeRunError::Fatal)?;

        let initial_done = meta.completed_bytes();
        let num_chunks = total_len.div_ceil(chunk_size) as usize;

        // Build the initial work queue and per-chunk remaining-byte counters so
        // dynamically split sub-ranges commit `meta.completed[idx] = true` only
        // once every byte of chunk `idx` has landed on disk.
        let mut initial_jobs = VecDeque::new();
        let mut remaining_by_chunk = Vec::with_capacity(num_chunks);
        for idx in 0..num_chunks {
            let start = (idx as u64) * chunk_size;
            let end = (start + chunk_size).min(total_len) - 1;
            let len = (end - start) + 1;
            let already_done = meta.completed.get(idx).copied().unwrap_or(false);
            if already_done {
                remaining_by_chunk.push(AtomicU64::new(0));
            } else {
                remaining_by_chunk.push(AtomicU64::new(len));
                initial_jobs.push_back(ChunkJob {
                    chunk_idx: idx,
                    start,
                    end,
                });
            }
        }

        if initial_jobs.is_empty() {
            return Ok(());
        }

        let worker_count = self.options.concurrency.max(1);
        let queue = Arc::new(StdMutex::new(initial_jobs));
        let remaining_arc = Arc::new(remaining_by_chunk);
        let meta_state = Arc::new(Mutex::new(meta));
        let downloaded_total = Arc::new(AtomicU64::new(initial_done));
        let limiter = Arc::new(AdaptiveLimiter::new(
            AdaptiveLimiter::initial_limit_for(total_len, worker_count),
            worker_count,
        ));
        let rate_limiter: Option<Arc<super::RateLimiter>> = self
            .options
            .rate_limit_bps
            .map(|bps| Arc::new(super::RateLimiter::new(bps)));
        let started_at = Instant::now();
        let mut join_set = JoinSet::new();

        for _ in 0..worker_count {
            let net = self.net.clone();
            let base_headers = headers.clone();
            let url = url.to_string();
            let shared_file = Arc::clone(&shared_part_file);
            let meta_path = meta_path.to_path_buf();
            let queue_arc = Arc::clone(&queue);
            let remaining_ref = Arc::clone(&remaining_arc);
            let counter = Arc::clone(&downloaded_total);
            let meta_arc = Arc::clone(&meta_state);
            let limiter_arc = Arc::clone(&limiter);
            let rate_limiter = rate_limiter.clone();
            let gate_arc = Arc::clone(&self.range_gate);
            let tx_clone = progress_tx.clone();
            let label_owned = label.to_string();

            join_set.spawn(async move {
                loop {
                    let next_job = {
                        let mut q = queue_arc.lock().unwrap_or_else(|e| e.into_inner());
                        pop_or_split_job(&mut q, worker_count)
                    };
                    let Some(job) = next_job else {
                        return Ok(());
                    };

                    let idx = job.chunk_idx;
                    let start = job.start;
                    let end = job.end;
                    let expected_job_len = job.len();

                    // `written` is the contiguous byte count already on disk for
                    // this job. On a mid-body reset we retry only the remaining
                    // sub-range (start+written..=end) instead of restarting the
                    // chunk, so progress is monotonic and no bytes are re-fetched
                    // or double-counted.
                    let mut written = 0u64;
                    let mut attempt: u32 = 0;
                    loop {
                        if written == expected_job_len {
                            // Flush the just-written bytes to stable storage before the
                            // bitmap can mark this chunk complete: meta must never claim
                            // progress that a power loss could roll back.
                            sync_data_async(Arc::clone(&shared_file))
                                .await
                                .map_err(|e| RangeRunError::Fatal(classify_io_error(e)))?;
                            let prev_rem = remaining_ref[idx]
                                .fetch_sub(expected_job_len, Ordering::AcqRel);
                            if prev_rem <= expected_job_len {
                                let mut guard = meta_arc.lock().await;
                                if let Some(slot) = guard.completed.get_mut(idx) {
                                    *slot = true;
                                }
                                guard.save(&meta_path).await.map_err(RangeRunError::Fatal)?;
                            }
                            limiter_arc.on_success();
                            break;
                        }

                        // Global gate first (caps video+audio combined), then the
                        // per-format adaptive limiter. Both permits are released
                        // before any backoff sleep.
                        let _gate_permit = gate_arc.acquire().await.map_err(|err| {
                            RangeRunError::Fatal(PluginError::Other(format!(
                                "range gate closed: {err}"
                            )))
                        })?;
                        let _permit = limiter_arc.acquire().await;

                        let req_start = start + written;
                        let mut retry_after: Option<Duration> = None;
                        let attempt_res: Result<(), RangeRunError> = async {
                            let mut req_headers = base_headers.clone();
                            req_headers.insert(
                                RANGE,
                                HeaderValue::from_str(&format!("bytes={req_start}-{end}"))
                                    .map_err(|err| {
                                        RangeRunError::Fatal(PluginError::Other(format!(
                                            "invalid Range header: {err}"
                                        )))
                                    })?,
                            );
                            let resp = net
                                .stream_get(&url, &req_headers, send_cookies)
                                .map_err(RangeRunError::Fatal)?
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
                            if status == 403 || status == 410 {
                                return Err(RangeRunError::UrlExpired { status });
                            }
                            if status != 206 {
                                if let Some(secs) = resp
                                    .headers()
                                    .get(RETRY_AFTER)
                                    .and_then(|v| v.to_str().ok())
                                    .and_then(|v| v.trim().parse::<u64>().ok())
                                {
                                    retry_after = Some(Duration::from_secs(secs.clamp(1, 30)));
                                }
                                return Err(RangeRunError::Fatal(PluginError::Network {
                                    message: format!("range chunk {idx} returned HTTP {status}"),
                                    status: Some(status),
                                    retryable: status >= 500 || status == 429,
                                }));
                            }

                            // Strictly verify Content-Range bounds before writing any bytes into `.part`.
                            validate_content_range(resp.headers(), req_start, end, total_len)
                                .map_err(RangeRunError::Fatal)?;

                            // Stream directly into `.part` via positioned writes on the shared handle
                            // (avoids thousands of open/close syscalls on Windows Defender / Android FUSE).
                            let mut attempt_written = 0u64;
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
                                if written + (buf.len() as u64) > expected_job_len {
                                    return Err(RangeRunError::Fatal(
                                        PluginError::CorruptDownload {
                                            reason: format!(
                                                "range chunk {idx} exceeded expected length ({expected_job_len} bytes)"
                                            ),
                                        },
                                    ));
                                }
                                let write_offset = req_start.saturating_add(attempt_written);
                                let n = buf.len() as u64;
                                write_all_at_async(Arc::clone(&shared_file), write_offset, buf)
                                    .await
                                    .map_err(|e| RangeRunError::Fatal(classify_io_error(e)))?;
                                if let Some(rate) = &rate_limiter {
                                    rate.consume(n).await;
                                }
                                attempt_written += n;
                                written += n;
                                let total_so_far = counter.fetch_add(n, Ordering::Relaxed) + n;
                                emit_progress(
                                    &tx_clone,
                                    &label_owned,
                                    total_so_far.min(total_len),
                                    Some(total_len),
                                    started_at,
                                );
                            }


                            if written != expected_job_len {
                                return Err(RangeRunError::Fatal(PluginError::CorruptDownload {
                                    reason: format!(
                                        "range chunk {idx} truncated: got {written} bytes, expected {expected_job_len}"
                                    ),
                                }));
                            }
                            Ok(())
                        }
                        .await;
                        drop(_permit);
                        drop(_gate_permit);

                        match attempt_res {
                            Ok(()) => continue,
                            Err(RangeRunError::UrlExpired { status }) => {
                                return Err(RangeRunError::UrlExpired { status });
                            }
                            Err(RangeRunError::ServerIgnoredRange) => {
                                if written == 0 {
                                    return Err(RangeRunError::ServerIgnoredRange);
                                }
                                // Mid-chunk HTTP 200: preserve .part/.part.meta
                                // for a later resume instead of discarding bytes.
                                return Err(RangeRunError::Fatal(PluginError::Network {
                                    message: format!(
                                        "server returned HTTP 200 mid-chunk {idx} after {written} bytes"
                                    ),
                                    status: Some(200),
                                    retryable: true,
                                }));
                            }
                            Err(RangeRunError::Fatal(err)) => {
                                if is_retryable_chunk_error(&err) && attempt < MAX_CHUNK_RETRIES {
                                    let failures = limiter_arc.on_failure();
                                    let delay =
                                        chunk_backoff(attempt).max(retry_after.unwrap_or_default());
                                    if failures == 1 {
                                        warn!(
                                            label = %label_owned,
                                            error = %err,
                                            "range download hit transient errors; reducing concurrency and retrying from byte offset (further failures suppressed)"
                                        );
                                    } else {
                                        debug!(
                                            chunk = idx,
                                            attempt,
                                            failures,
                                            delay_ms = delay.as_millis() as u64,
                                            error = %err,
                                            "range chunk failed transiently; retrying remaining sub-range"
                                        );
                                    }
                                    tokio::time::sleep(delay).await;
                                    attempt += 1;
                                    continue;
                                }
                                return Err(RangeRunError::Fatal(err));
                            }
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
        // Release the shared file handle before returning so callers on Windows can remove/truncate
        // `.part` immediately on ServerIgnoredRange.
        drop(shared_part_file);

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

        if limiter.failures() > 0 {
            warn!(
                label,
                failures = limiter.failures(),
                "range download recovered after transient failures"
            );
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
    pub(crate) async fn download_single_stream(
        &self,
        url: &str,
        headers: &HeaderMap,
        send_cookies: bool,
        part_path: &Path,
        existing_len: u64,
        total_hint: Option<u64>,
        label: &str,
        progress_tx: Option<mpsc::Sender<DownloadProgress>>,
    ) -> PluginResult<Option<u64>> {
        let mut attempt: u32 = 0;
        loop {
            // Resume from whatever is already on disk: on the first attempt this is the
            // caller-provided length; on retries it includes bytes persisted before a
            // transient mid-stream failure, so completed bytes are never re-fetched.
            let current_len = if attempt == 0 {
                existing_len
            } else {
                fs::metadata(part_path).await.map(|m| m.len()).unwrap_or(0)
            };
            match self
                .try_single_stream_once(
                    url,
                    headers,
                    send_cookies,
                    part_path,
                    current_len,
                    total_hint,
                    label,
                    progress_tx.clone(),
                )
                .await
            {
                Ok(total) => return Ok(total),
                Err(err) => {
                    if is_retryable_chunk_error(&err) && attempt < MAX_CHUNK_RETRIES {
                        let delay = chunk_backoff(attempt);
                        debug!(
                            label,
                            attempt,
                            delay_ms = delay.as_millis() as u64,
                            error = %err,
                            "single-stream download failed transiently; retrying from current byte offset"
                        );
                        tokio::time::sleep(delay).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(err);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn try_single_stream_once(
        &self,
        url: &str,
        headers: &HeaderMap,
        send_cookies: bool,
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
            .stream_get(url, &req_headers, send_cookies)?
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
        let validated_range_total = if append {
            validate_single_stream_content_range(resp.headers(), existing_len, total_hint)?
        } else {
            None
        };
        if existing_len > 0 && status == 200 {
            debug!("server ignored Range header (HTTP 200); restarting download from scratch");
        }
        let expected_total = validated_range_total
            .or_else(|| {
                resp.content_length().filter(|&len| len > 0).map(|len| {
                    if append {
                        len.saturating_add(existing_len)
                    } else {
                        len
                    }
                })
            })
            .or(total_hint.filter(|&len| len > 0));

        let mut file = if append {
            OpenOptions::new().append(true).open(part_path).await?
        } else {
            fs::File::create(part_path).await?
        };
        let mut downloaded = if append { existing_len } else { 0 };
        let rate_limiter = self.options.rate_limit_bps.map(super::RateLimiter::new);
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
            if let Err(err) = file.write_all(&chunk).await {
                let classified = classify_io_error(err);
                if matches!(classified, PluginError::DiskLimit { .. }) {
                    let _ = fs::remove_file(part_path).await;
                }
                return Err(classified);
            }
            if let Some(rate) = &rate_limiter {
                rate.consume(chunk.len() as u64).await;
            }
            downloaded += chunk.len() as u64;
            emit_progress(&progress_tx, label, downloaded, expected_total, started_at);
        }
        if let Err(err) = file.flush().await {
            let classified = classify_io_error(err);
            if matches!(classified, PluginError::DiskLimit { .. }) {
                let _ = fs::remove_file(part_path).await;
            }
            return Err(classified);
        }

        if downloaded == 0 {
            return Err(PluginError::CorruptDownload {
                reason: "upstream returned HTTP 200 with 0 bytes".to_string(),
            });
        }
        if let Some(exp) = expected_total {
            if downloaded != exp {
                return Err(PluginError::CorruptDownload {
                    reason: format!(
                        "truncated download: received {downloaded} bytes, expected {exp} bytes"
                    ),
                });
            }
        }
        Ok(expected_total)
    }
}

pub(crate) fn is_retryable_chunk_error(err: &PluginError) -> bool {
    match err {
        PluginError::Network {
            retryable: true, ..
        } => true,
        PluginError::CorruptDownload { reason } => {
            reason.contains("truncated") || reason.contains("returned 0 bytes")
        }
        _ => false,
    }
}

pub(crate) fn chunk_backoff(attempt: u32) -> Duration {
    let shift = attempt.min(3);
    let base_ms = CHUNK_RETRY_BASE_MS.saturating_mul(1u64 << shift);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let seq = META_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let jitter_cap = (base_ms / 2).max(50);
    let jitter_ms = nanos.wrapping_add(seq.wrapping_mul(37)) % jitter_cap;
    Duration::from_millis(base_ms.saturating_add(jitter_ms))
}

/// Validates that an HTTP `206 Partial Content` response carries a `Content-Range`
/// header matching the requested byte span `bytes <start>-<end>/<total_len|*>`.
pub(crate) fn validate_content_range(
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

async fn sync_data_async(file: Arc<std::fs::File>) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || file.sync_data())
        .await
        .map_err(|err| std::io::Error::other(err.to_string()))?
}

async fn write_all_at_async(
    file: Arc<std::fs::File>,
    offset: u64,
    buf: impl AsRef<[u8]> + Send + 'static,
) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || write_all_at_blocking(&file, offset, buf.as_ref()))
        .await
        .map_err(|err| std::io::Error::other(err.to_string()))?
}

#[cfg(unix)]
fn write_all_at_blocking(file: &std::fs::File, offset: u64, buf: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, offset)
}

#[cfg(windows)]
fn write_all_at_blocking(
    file: &std::fs::File,
    mut offset: u64,
    mut buf: &[u8],
) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let written = file.seek_write(buf, offset)?;
        if written == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write whole buffer at offset",
            ));
        }
        offset = offset.saturating_add(written as u64);
        buf = &buf[written..];
    }
    Ok(())
}

/// Strictly validates an HTTP `206 Partial Content` `Content-Range` header for
/// single-stream append resume so mismatched offsets never corrupt `.part`.
pub(crate) fn validate_single_stream_content_range(
    headers: &HeaderMap,
    expected_start: u64,
    total_hint: Option<u64>,
) -> PluginResult<Option<u64>> {
    let raw = headers
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| PluginError::CorruptDownload {
            reason: format!(
                "single-stream HTTP 206 missing Content-Range header (expected start {expected_start})"
            ),
        })?;
    let spec = raw
        .trim()
        .strip_prefix("bytes ")
        .or_else(|| raw.trim().strip_prefix("BYTES "))
        .ok_or_else(|| PluginError::CorruptDownload {
            reason: format!("malformed single-stream Content-Range header '{raw}'"),
        })?;
    let (range_part, total_part) =
        spec.split_once('/')
            .ok_or_else(|| PluginError::CorruptDownload {
                reason: format!("malformed single-stream Content-Range header '{raw}'"),
            })?;
    let (start_s, end_s) =
        range_part
            .split_once('-')
            .ok_or_else(|| PluginError::CorruptDownload {
                reason: format!("malformed single-stream Content-Range range '{raw}'"),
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
    if got_start != expected_start || got_end < got_start {
        return Err(PluginError::CorruptDownload {
            reason: format!(
                "single-stream Content-Range mismatch: got bytes {got_start}-{got_end}, expected start {expected_start}"
            ),
        });
    }
    let total_trimmed = total_part.trim();
    if total_trimmed == "*" {
        return Ok(None);
    }
    let got_total: u64 = total_trimmed
        .parse()
        .map_err(|_| PluginError::CorruptDownload {
            reason: format!("invalid Content-Range total in '{raw}'"),
        })?;
    if got_end >= got_total {
        return Err(PluginError::CorruptDownload {
            reason: format!(
                "single-stream Content-Range end out of bounds: got bytes {got_start}-{got_end}/{got_total}"
            ),
        });
    }
    if let Some(hint) = total_hint.filter(|&h| h > 0) {
        if got_total != hint {
            return Err(PluginError::CorruptDownload {
                reason: format!(
                    "single-stream Content-Range total mismatch: got {got_total}, expected {hint}"
                ),
            });
        }
    }
    Ok(Some(got_total))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod single_stream_range_tests {
    use super::*;
    use reqwest::header::HeaderValue;

    #[test]
    fn rejects_missing_or_mismatched_single_stream_content_range() {
        let empty = HeaderMap::new();
        assert!(validate_single_stream_content_range(&empty, 500, Some(1000)).is_err());

        let mut wrong_start = HeaderMap::new();
        wrong_start.insert(CONTENT_RANGE, HeaderValue::from_static("bytes 0-999/1000"));
        assert!(validate_single_stream_content_range(&wrong_start, 500, Some(1000)).is_err());

        let mut wrong_total = HeaderMap::new();
        wrong_total.insert(
            CONTENT_RANGE,
            HeaderValue::from_static("bytes 500-999/2000"),
        );
        assert!(validate_single_stream_content_range(&wrong_total, 500, Some(1000)).is_err());

        let mut ok = HeaderMap::new();
        ok.insert(
            CONTENT_RANGE,
            HeaderValue::from_static("bytes 500-999/1000"),
        );
        assert_eq!(
            validate_single_stream_content_range(&ok, 500, Some(1000)).unwrap(),
            Some(1000)
        );
    }
}
