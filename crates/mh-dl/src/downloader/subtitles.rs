//! Hardened subtitle downloading (VTT/SRT/JSON3) with adaptive inter-track pacing,
//! `Retry-After` + HTTP 429 exponential backoff, `fmt=json3` automatic fallback,
//! HTML entity decoding, rolling ASR line deduplication, and surfaced warnings.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use mh_net::read_body_bounded;
use mh_types::{PluginError, PluginResult, SubtitleTrack};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use serde_json::Value;
use tokio::fs;
use tracing::warn;

use super::io::{atomic_write_file, sanitize_filename};
use super::{Downloader, META_TMP_SEQ};

/// Maximum retry attempts for subtitle requests (tuned for YouTube `/api/timedtext` HTTP 429).
pub(crate) const MAX_SUBTITLE_RETRIES: u32 = 4;

/// Base backoff for HTTP 429 rate limits on timedtext endpoints (2s -> 4s -> 8s -> 16s).
const SUBTITLE_429_BASE_MS: u64 = 2_000;

/// Base backoff for transient 5xx/network subtitle errors.
const SUBTITLE_TRANSIENT_BASE_MS: u64 = 500;

/// Maximum `Retry-After` sleep honored per attempt (seconds).
const MAX_RETRY_AFTER_SECS: u64 = 30;

/// Maximum adaptive inter-track cooldown after repeated HTTP 429 hits (milliseconds).
const MAX_ADAPTIVE_SLEEP_MS: u64 = 10_000;

/// Outcome of [`Downloader::download_subtitles_with_warnings`]: saved sidecar paths plus
/// any non-fatal warnings for tracks that failed (e.g. HTTP 429) or produced empty output.
#[derive(Debug, Clone, Default)]
pub struct SubtitleDownloadResult {
    /// Successfully written `.vtt` / `.srt` / `.json3` sidecar file paths.
    pub saved: Vec<PathBuf>,
    /// Human-readable warnings for skipped or failed subtitle tracks.
    pub warnings: Vec<String>,
}

/// Internal fetch result carrying whether a rate-limit (HTTP 429) was observed so
/// multi-track batches can adaptively slow down subsequent requests.
struct FetchOutcome {
    body: String,
    saw_429: bool,
}

impl Downloader {
    /// Downloads matching manual and/or auto-generated subtitle tracks as VTT, SRT, or JSON3 files.
    ///
    /// Thin wrapper over [`Self::download_subtitles_with_warnings`] retained for API compatibility.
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
        let res = self
            .download_subtitles_with_warnings(
                tracks,
                output_dir,
                base_name,
                write_subs,
                write_auto_subs,
                sub_langs,
                sub_format,
            )
            .await?;
        Ok(res.saved)
    }

    /// Downloads matching manual and/or auto-generated subtitle tracks with adaptive inter-track
    /// pacing, `Retry-After` / HTTP 429 backoff, automatic `fmt=json3` fallback when WebVTT is
    /// empty/malformed, and explicit per-track failure warnings.
    #[allow(clippy::too_many_arguments)]
    pub async fn download_subtitles_with_warnings(
        &self,
        tracks: &[SubtitleTrack],
        output_dir: &Path,
        base_name: &str,
        write_subs: bool,
        write_auto_subs: bool,
        sub_langs: &[String],
        sub_format: &str,
    ) -> PluginResult<SubtitleDownloadResult> {
        if !write_subs && !write_auto_subs {
            return Ok(SubtitleDownloadResult::default());
        }
        fs::create_dir_all(output_dir).await?;
        let safe_stem = sanitize_filename(base_name);
        let target_fmt = if sub_format.eq_ignore_ascii_case("srt") {
            "srt"
        } else if sub_format.eq_ignore_ascii_case("json3") {
            "json3"
        } else {
            "vtt"
        };

        let mut out = SubtitleDownloadResult::default();
        let mut seen_keys: HashSet<(String, bool)> = HashSet::new();
        let manual_langs: HashSet<String> = tracks
            .iter()
            .filter(|t| !t.is_auto)
            .map(|t| t.lang.to_ascii_lowercase())
            .collect();

        let mut attempted_requests: usize = 0;
        let base_sleep_ms = self.options.subtitle_sleep_ms;
        let mut effective_sleep_ms = base_sleep_ms;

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
            // When selecting wildcard (`all` / `*` / empty), skip synthetic `&tlang=` auto-translated
            // tracks so `--sub-langs all` does not trigger a 157-request HTTP 429 storm. Explicit
            // language requests (e.g. `--sub-langs ar`) still download translated tracks normally.
            let is_wildcard = sub_langs.is_empty()
                || sub_langs
                    .iter()
                    .any(|l| l.eq_ignore_ascii_case("all") || l.trim() == "*");
            let is_synthetic_tlang =
                track.name.ends_with("(auto-translated)") || track.url.contains("tlang=");
            if is_wildcard && is_synthetic_tlang {
                continue;
            }
            let lang_key = track.lang.to_ascii_lowercase();
            if !seen_keys.insert((lang_key.clone(), track.is_auto)) {
                continue;
            }

            // Pace back-to-back timedtext requests adaptively to avoid YouTube HTTP 429 bursts.
            if attempted_requests > 0 && effective_sleep_ms > 0 {
                tokio::time::sleep(Duration::from_millis(effective_sleep_ms)).await;
            }
            attempted_requests += 1;

            let kind_label = if track.is_auto { "auto" } else { "manual" };

            if target_fmt == "json3" {
                let json3_url = ensure_fmt_query(&track.url, "json3");
                match self
                    .fetch_subtitle_text(&track.lang, &json3_url, track.send_cookies)
                    .await
                {
                    Ok(outcome) => {
                        adjust_adaptive_sleep(
                            &mut effective_sleep_ms,
                            base_sleep_ms,
                            outcome.saw_429,
                        );
                        if outcome.body.trim().is_empty() {
                            let msg = format!(
                                "subtitle '{}' ({kind_label}): empty json3 response body; skipped",
                                track.lang
                            );
                            warn!(lang = %track.lang, kind = kind_label, "{msg}");
                            out.warnings.push(msg);
                            continue;
                        }
                        let dest = build_sub_path(
                            output_dir,
                            &safe_stem,
                            &track.lang,
                            track.is_auto,
                            write_subs,
                            &manual_langs,
                            &lang_key,
                            "json3",
                        );
                        atomic_write_file(&dest, outcome.body.as_bytes()).await?;
                        out.saved.push(dest);
                    }
                    Err((reason, saw_429)) => {
                        adjust_adaptive_sleep(&mut effective_sleep_ms, base_sleep_ms, saw_429);
                        let msg = format!(
                            "subtitle '{}' ({kind_label}): {reason}; skipped",
                            track.lang
                        );
                        warn!(lang = %track.lang, kind = kind_label, "{msg}");
                        out.warnings.push(msg);
                    }
                }
                continue;
            }

            let fetch_url = ensure_vtt_query(&track.url);
            let mut vtt_body = match self
                .fetch_subtitle_text(&track.lang, &fetch_url, track.send_cookies)
                .await
            {
                Ok(outcome) => {
                    adjust_adaptive_sleep(&mut effective_sleep_ms, base_sleep_ms, outcome.saw_429);
                    outcome.body
                }
                Err((reason, saw_429)) => {
                    adjust_adaptive_sleep(&mut effective_sleep_ms, base_sleep_ms, saw_429);
                    let msg = format!(
                        "subtitle '{}' ({kind_label}): {reason}; skipped",
                        track.lang
                    );
                    warn!(lang = %track.lang, kind = kind_label, "{msg}");
                    out.warnings.push(msg);
                    continue;
                }
            };

            // If VTT returned empty or non-WebVTT content (e.g. XML/JSON quirk), fall back to `fmt=json3`.
            if vtt_body.trim().is_empty() || !looks_like_webvtt(&vtt_body) {
                let json3_url = ensure_fmt_query(&track.url, "json3");
                if let Ok(json3_outcome) = self
                    .fetch_subtitle_text(&track.lang, &json3_url, track.send_cookies)
                    .await
                {
                    adjust_adaptive_sleep(
                        &mut effective_sleep_ms,
                        base_sleep_ms,
                        json3_outcome.saw_429,
                    );
                    if let Some(converted) = json3_to_vtt(&json3_outcome.body) {
                        vtt_body = converted;
                    }
                }
            }

            if vtt_body.trim().is_empty() {
                let msg = format!(
                    "subtitle '{}' ({kind_label}): empty response body; skipped",
                    track.lang
                );
                warn!(lang = %track.lang, kind = kind_label, "{msg}");
                out.warnings.push(msg);
                continue;
            }

            let content = if target_fmt == "srt" {
                vtt_to_srt(&vtt_body)
            } else {
                vtt_body
            };
            if content.trim().is_empty() {
                let msg = format!(
                    "subtitle '{}' ({kind_label}): conversion to {target_fmt} produced empty output; skipped",
                    track.lang
                );
                warn!(lang = %track.lang, format = target_fmt, "{msg}");
                out.warnings.push(msg);
                continue;
            }

            let dest = build_sub_path(
                output_dir,
                &safe_stem,
                &track.lang,
                track.is_auto,
                write_subs,
                &manual_langs,
                &lang_key,
                target_fmt,
            );
            atomic_write_file(&dest, content.as_bytes()).await?;
            out.saved.push(dest);
        }

        Ok(out)
    }

    async fn fetch_subtitle_text(
        &self,
        lang: &str,
        url: &str,
        send_cookies: bool,
    ) -> Result<FetchOutcome, (String, bool)> {
        let mut saw_429 = false;
        let headers = HeaderMap::new();
        for attempt in 0..=MAX_SUBTITLE_RETRIES {
            // Central streaming policy: validates the URL (SSRF) and applies the
            // caller-selected cookie policy (cookie-free client profiles never leak
            // browser cookies to timedtext endpoints).
            let builder = match self.net.stream_get(url, &headers, send_cookies) {
                Ok(builder) => builder,
                Err(err) => return Err((err.to_string(), saw_429)),
            };
            match builder.send().await {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    if resp.status().is_success() {
                        match read_body_bounded(resp, self.net.max_response_bytes()).await {
                            Ok(bytes) => {
                                return Ok(FetchOutcome {
                                    body: String::from_utf8_lossy(&bytes).into_owned(),
                                    saw_429,
                                });
                            }
                            Err(err) => {
                                let retryable = matches!(
                                    err,
                                    PluginError::Network {
                                        retryable: true,
                                        ..
                                    }
                                );
                                if retryable && attempt < MAX_SUBTITLE_RETRIES {
                                    let delay = subtitle_backoff(attempt, false, None);
                                    warn!(
                                        lang,
                                        attempt,
                                        delay_ms = delay.as_millis() as u64,
                                        error = %err,
                                        "subtitle body read failed transiently; retrying"
                                    );
                                    tokio::time::sleep(delay).await;
                                    continue;
                                }
                                return Err((format!("body read failed: {err}"), saw_429));
                            }
                        }
                    }
                    let is_rate_limited = status == 429;
                    if is_rate_limited {
                        saw_429 = true;
                    }
                    let retryable = is_rate_limited || status >= 500;
                    if retryable && attempt < MAX_SUBTITLE_RETRIES {
                        let retry_after = parse_retry_after_secs(resp.headers());
                        let delay = subtitle_backoff(attempt, is_rate_limited, retry_after);
                        warn!(
                            lang,
                            status,
                            attempt,
                            delay_ms = delay.as_millis() as u64,
                            "subtitle download returned transient HTTP status; retrying"
                        );
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                    return Err((format!("HTTP {status} after {attempt} retries"), saw_429));
                }
                Err(err) => {
                    if attempt < MAX_SUBTITLE_RETRIES {
                        let delay = subtitle_backoff(attempt, false, None);
                        warn!(
                            lang,
                            attempt,
                            delay_ms = delay.as_millis() as u64,
                            error = %err,
                            "subtitle request failed transiently; retrying"
                        );
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                    return Err((format!("request failed: {err}"), saw_429));
                }
            }
        }
        Err(("exhausted subtitle retries".to_string(), saw_429))
    }
}

#[allow(clippy::too_many_arguments)]
fn build_sub_path(
    output_dir: &Path,
    safe_stem: &str,
    track_lang: &str,
    is_auto: bool,
    write_subs: bool,
    manual_langs: &HashSet<String>,
    lang_key: &str,
    target_fmt: &str,
) -> PathBuf {
    let safe_lang = sanitize_filename(track_lang);
    let suffix = if is_auto && write_subs && manual_langs.contains(lang_key) {
        format!(".{safe_lang}.auto.{target_fmt}")
    } else {
        format!(".{safe_lang}.{target_fmt}")
    };
    let max_stem_bytes = 240usize.saturating_sub(suffix.len());
    let mut stem = safe_stem;
    if stem.len() > max_stem_bytes {
        let mut cut = max_stem_bytes;
        while cut > 0 && !stem.is_char_boundary(cut) {
            cut -= 1;
        }
        stem = &stem[..cut];
    }
    output_dir.join(format!("{stem}{suffix}"))
}

fn adjust_adaptive_sleep(effective_sleep_ms: &mut u64, base_sleep_ms: u64, saw_429: bool) {
    if base_sleep_ms == 0 {
        return;
    }
    if saw_429 {
        *effective_sleep_ms = effective_sleep_ms
            .saturating_mul(2)
            .clamp(base_sleep_ms, MAX_ADAPTIVE_SLEEP_MS);
    } else if *effective_sleep_ms > base_sleep_ms {
        *effective_sleep_ms = (*effective_sleep_ms / 2).max(base_sleep_ms);
    }
}

fn looks_like_webvtt(body: &str) -> bool {
    let trimmed = body.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with("WEBVTT") {
        return true;
    }
    // Require a real timing line (`<ts> --> <ts>`) rather than matching HTML comments (`<!-- -->`).
    trimmed.lines().any(|line| {
        let Some((lhs, rhs)) = line.split_once("-->") else {
            return false;
        };
        lhs.contains(':') && rhs.contains(':') && !lhs.contains("<!--") && !rhs.contains("-->")
    })
}

/// Parses a numeric `Retry-After` header in seconds, clamped to `1..=30` seconds.
pub(crate) fn parse_retry_after_secs(headers: &HeaderMap) -> Option<u64> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    let secs: u64 = raw.parse().ok()?;
    Some(secs.clamp(1, MAX_RETRY_AFTER_SECS))
}

fn subtitle_backoff(attempt: u32, is_429: bool, retry_after_secs: Option<u64>) -> Duration {
    if let Some(secs) = retry_after_secs {
        return Duration::from_secs(secs);
    }
    let base_unit = if is_429 {
        SUBTITLE_429_BASE_MS
    } else {
        SUBTITLE_TRANSIENT_BASE_MS
    };
    let shift = attempt.min(4);
    let base_ms = base_unit.saturating_mul(1u64 << shift);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let seq = META_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let jitter_cap = (base_ms / 4).max(100);
    let jitter_ms = nanos.wrapping_add(seq.wrapping_mul(37)) % jitter_cap;
    Duration::from_millis(base_ms.saturating_add(jitter_ms))
}

/// Ensures the timedtext URL requests `fmt=vtt`, replacing any pre-existing `fmt=` value
/// (such as `fmt=srv3` or `fmt=json3`) so WebVTT parsing and SRT conversion never receive XML/JSON.
pub(crate) fn ensure_vtt_query(raw_url: &str) -> String {
    ensure_fmt_query(raw_url, "vtt")
}

/// Replaces or appends `fmt=<target>` on a YouTube timedtext URL cleanly while preserving
/// existing signed query parameter encoding and `#fragment`.
pub(crate) fn ensure_fmt_query(raw_url: &str, target_fmt: &str) -> String {
    let (before_frag, frag_suffix) = match raw_url.split_once('#') {
        Some((head, frag)) => (head, format!("#{frag}")),
        None => (raw_url, String::new()),
    };
    let encoded_fmt: String = url::form_urlencoded::byte_serialize(target_fmt.as_bytes()).collect();
    if let Some((base, raw_query)) = before_frag.split_once('?') {
        let mut kept: Vec<&str> = raw_query
            .split('&')
            .filter(|pair| {
                if pair.is_empty() {
                    return false;
                }
                let key = pair.split_once('=').map(|(k, _)| k).unwrap_or(pair);
                !key.eq_ignore_ascii_case("fmt")
            })
            .collect();
        let fmt_pair = format!("fmt={encoded_fmt}");
        kept.push(&fmt_pair);
        format!("{base}?{}{frag_suffix}", kept.join("&"))
    } else {
        format!("{before_frag}?fmt={encoded_fmt}{frag_suffix}")
    }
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

/// Converts a YouTube `json3` timedtext payload into a valid WebVTT document.
///
/// Returns `None` if the input is not valid JSON or contains no textual subtitle events.
pub fn json3_to_vtt(raw_json: &str) -> Option<String> {
    let root: Value = serde_json::from_str(raw_json).ok()?;
    let events = root.get("events")?.as_array()?;
    let mut out = String::from("WEBVTT\n\n");
    let mut count = 0usize;

    for ev in events {
        let Some(start_ms) = ev.get("tStartMs").and_then(Value::as_u64) else {
            continue;
        };
        let dur_ms = ev
            .get("dDurationMs")
            .and_then(Value::as_u64)
            .unwrap_or(2_000)
            .max(100);
        let Some(segs) = ev.get("segs").and_then(Value::as_array) else {
            continue;
        };
        let mut text = String::new();
        for seg in segs {
            if let Some(piece) = seg.get("utf8").and_then(Value::as_str) {
                text.push_str(piece);
            }
        }
        let cleaned = decode_html_entities(text.trim());
        if cleaned.is_empty() {
            continue;
        }
        let start_ts = format_vtt_ms(start_ms);
        let end_ts = format_vtt_ms(start_ms.saturating_add(dur_ms));
        use std::fmt::Write as _;
        let _ = writeln!(&mut out, "{start_ts} --> {end_ts}");
        let _ = writeln!(&mut out, "{cleaned}\n");
        count += 1;
    }

    if count == 0 {
        None
    } else {
        Some(out)
    }
}

fn format_vtt_ms(total_ms: u64) -> String {
    let ms = total_ms % 1000;
    let total_secs = total_ms / 1000;
    let secs = total_secs % 60;
    let total_mins = total_secs / 60;
    let mins = total_mins % 60;
    let hrs = total_mins / 60;
    format!("{hrs:02}:{mins:02}:{secs:02}.{ms:03}")
}

/// Converts a WebVTT subtitle document into standard SubRip (`.srt`) format,
/// decoding common HTML entities and deduplicating consecutive rolling ASR cue lines.
pub fn vtt_to_srt(vtt: &str) -> String {
    let normalized = vtt
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut out = String::new();
    let mut cue_idx: u64 = 1;
    let mut prev_emitted_line: Option<String> = None;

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

        let mut text_lines: Vec<String> = lines[time_pos + 1..]
            .iter()
            .map(|l| decode_html_entities(&strip_vtt_tags(l)))
            .filter(|l| !l.is_empty())
            .collect();

        // Deduplicate rolling ASR captions where line 0 repeats the previous cue's final line.
        if text_lines.len() >= 2 {
            if let Some(prev) = &prev_emitted_line {
                if text_lines[0] == *prev {
                    text_lines.remove(0);
                }
            }
        } else if text_lines.len() == 1 {
            if let Some(prev) = &prev_emitted_line {
                if text_lines[0] == *prev {
                    continue;
                }
            }
        }

        if text_lines.is_empty() {
            continue;
        }
        prev_emitted_line = text_lines.last().cloned();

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
    let mut rest = line;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(close) = after_open.find('>') {
            let inner = &after_open[..close];
            if !inner.contains('<') && !inner.is_empty() && !inner.starts_with(char::is_whitespace)
            {
                rest = &after_open[close + 1..];
                continue;
            }
        }
        out.push('<');
        rest = after_open;
    }
    out.push_str(rest);
    out.trim().to_string()
}

fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let token = &after[..semi];
            let decoded_char: Option<char> = if let Some(hex) = token
                .strip_prefix("#x")
                .or_else(|| token.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(dec) = token.strip_prefix('#') {
                dec.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                match token {
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    "amp" => Some('&'),
                    _ => None,
                }
            };
            if let Some(ch) = decoded_char {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod entity_and_vtt_tests {
    use super::*;

    #[test]
    fn preserves_literal_less_than_and_decodes_single_pass_entities() {
        assert_eq!(
            strip_vtt_tags("2 < 3 and <c>hello</c> <3"),
            "2 < 3 and hello <3"
        );
        assert_eq!(
            decode_html_entities("&amp;lt; &#34;hi&#34; &#x27;ok&#x27;"),
            "&lt; \"hi\" 'ok'"
        );
    }
}
