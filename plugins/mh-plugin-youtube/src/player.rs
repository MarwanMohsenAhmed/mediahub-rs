//! InnerTube `/youtubei/v1/player` extraction, `visitorData` session bootstrap &
//! re-bootstrap, playability classification with error precedence, subtitle &
//! chapter extraction, HLS master playlist format expansion, and 2026 client-matrix fallback.

use mh_core::{parse_m3u8, HlsPlaylist};
use mh_types::{
    Chapter, ExtractResult, FormatProvenance, HostServices, HttpRequest, MediaFormat, MediaItem,
    PluginError, PluginResult, SubtitleTrack,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{debug, warn};
use url::Url;

use crate::clients::{InnerTubeClient, PLAYER_CLIENT_MATRIX, WEB};
use crate::json_walk::{
    extract_thumbnails, walk, walk_array, walk_bool, walk_f32, walk_str, walk_text, walk_u64,
};

/// Cache key storing the anonymous YouTube `visitorData` session token.
const VISITOR_DATA_CACHE_KEY: &str = "yt:visitor_data:v1";
/// TTL for cached `visitorData` (6 hours).
const VISITOR_DATA_TTL_SECS: u64 = 6 * 60 * 60;

/// Extracts a YouTube video's metadata, playable formats (including expanded HLS
/// variants), subtitles, and chapters by walking the InnerTube client matrix.
pub async fn extract_video(raw_url: &str, host: &dyn HostServices) -> PluginResult<ExtractResult> {
    let video_id = parse_video_id(raw_url)?;
    let mut visitor_data = load_or_bootstrap_visitor_data(host).await;
    let mut rebootstrapped = false;
    let mut warnings = Vec::new();
    let mut failure_reasons = Vec::new();
    let mut best_error: Option<PluginError> = None;

    for client in PLAYER_CLIENT_MATRIX {
        debug!(
            video_id = %video_id,
            client = client.name,
            has_visitor_data = visitor_data.is_some(),
            "attempting player extraction"
        );
        match fetch_with_client(&video_id, client, visitor_data.as_deref(), host).await {
            Ok((item, mut client_warnings, resp_visitor_data)) => {
                if visitor_data.is_none() {
                    if let Some(vd) = resp_visitor_data {
                        let _ = host
                            .cache_set(VISITOR_DATA_CACHE_KEY, vd.as_bytes(), VISITOR_DATA_TTL_SECS)
                            .await;
                    }
                }
                warnings.append(&mut client_warnings);
                return Ok(ExtractResult { item, warnings });
            }
            Err(err) => {
                // If bot/PO enforcement hit our cached session, invalidate and immediately
                // re-bootstrap a fresh anonymous visitorData once so remaining clients
                // do not run with a stale or missing session.
                if matches!(err, PluginError::PoTokenRequired { .. }) && !rebootstrapped {
                    let _ = host.cache_set(VISITOR_DATA_CACHE_KEY, b"", 0).await;
                    visitor_data = bootstrap_visitor_data(host).await;
                    rebootstrapped = true;
                }
                let msg = format!("{}: {err}", client.name);
                warn!(
                    video_id = %video_id,
                    client = client.name,
                    error = %err,
                    "client extraction failed"
                );
                if !err.should_try_next_client() {
                    return Err(err);
                }
                warnings.push(format!("fallback after {msg}"));
                failure_reasons.push(msg);
                best_error = Some(pick_higher_precedence_error(best_error, err));
            }
        }
    }

    if let Some(err) = best_error {
        if error_precedence(&err) >= 3 {
            return Err(err);
        }
    }
    Err(PluginError::AllClientsFailed(failure_reasons))
}

async fn load_or_bootstrap_visitor_data(host: &dyn HostServices) -> Option<String> {
    if let Ok(Some(bytes)) = host.cache_get(VISITOR_DATA_CACHE_KEY).await {
        if let Ok(s) = String::from_utf8(bytes) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    bootstrap_visitor_data(host).await
}

async fn bootstrap_visitor_data(host: &dyn HostServices) -> Option<String> {
    let payload = json!({
        "context": WEB.build_context(),
    });
    let req = WEB
        .post_request("visitor_id", &payload)
        .ok()?
        .with_cookies(false);
    let resp = host.http(req).await.ok()?;
    if !(200..300).contains(&resp.status) {
        return None;
    }
    let root: Value = resp.json().ok()?;
    let vd = walk_str(&root, &["responseContext", "visitorData"])?
        .trim()
        .to_string();
    if vd.is_empty() {
        return None;
    }
    let _ = host
        .cache_set(VISITOR_DATA_CACHE_KEY, vd.as_bytes(), VISITOR_DATA_TTL_SECS)
        .await;
    debug!("bootstrapped and cached anonymous YouTube visitorData");
    Some(vd)
}

async fn fetch_with_client(
    video_id: &str,
    client: &InnerTubeClient,
    visitor_data: Option<&str>,
    host: &dyn HostServices,
) -> PluginResult<(MediaItem, Vec<String>, Option<String>)> {
    let payload = json!({
        "context": client.build_context_with_visitor(visitor_data),
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
    });
    let req = client.post_request_with_visitor("player", &payload, visitor_data)?;
    let resp = host.http(req).await?;
    if !(200..300).contains(&resp.status) {
        return Err(PluginError::Network {
            message: format!("InnerTube player returned HTTP {}", resp.status),
            status: Some(resp.status),
            retryable: resp.status >= 500 || resp.status == 429,
        });
    }
    let root: Value = resp.json()?;
    let resp_visitor_data = walk_str(&root, &["responseContext", "visitorData"])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    // Guard against YouTube silently returning a different video's player response
    // (happens occasionally on soft-blocked IPs).
    if let Some(returned_id) = walk_str(&root, &["videoDetails", "videoId"]) {
        if !returned_id.is_empty() && returned_id != video_id {
            return Err(PluginError::Unavailable {
                reason: format!(
                    "client {} returned mismatched videoId '{}' (expected '{video_id}')",
                    client.name, returned_id
                ),
            });
        }
    }

    classify_playability(&root, client)?;
    let extracted_at = current_unix_secs();
    let (mut formats, mut warnings, hls_manifest_url) = parse_formats(&root, client, extracted_at)?;

    // Expand `hlsManifestUrl` into individual selectable HLS formats (video + audio tracks).
    if let Some(hls_url) = hls_manifest_url {
        match expand_hls_manifest(&hls_url, client, extracted_at, host).await {
            Ok(expanded) if !expanded.is_empty() => {
                // Remove raw placeholder "hls" entry and merge expanded HLS formats without duplicates.
                formats.retain(|f| !(f.is_hls && f.format_id == "hls"));
                let mut existing_ids: HashSet<(String, bool)> = formats
                    .iter()
                    .map(|f| (f.format_id.clone(), f.is_hls))
                    .collect();
                for fmt in expanded {
                    if existing_ids.insert((fmt.format_id.clone(), fmt.is_hls)) {
                        formats.push(fmt);
                    }
                }
            }
            Ok(_) => {}
            Err(err) => {
                warnings.push(format!(
                    "failed to expand HLS manifest for {}: {err}",
                    client.name
                ));
            }
        }
    }

    let title = walk_str(&root, &["videoDetails", "title"])
        .unwrap_or("Untitled YouTube Video")
        .to_string();
    let description = walk_str(&root, &["videoDetails", "shortDescription"]).map(str::to_string);
    let channel_name = walk_str(&root, &["videoDetails", "author"]).map(str::to_string);
    let channel_id = walk_str(&root, &["videoDetails", "channelId"]).map(str::to_string);
    let duration_secs = walk_u64(&root, &["videoDetails", "lengthSeconds"]);
    let view_count = walk_u64(&root, &["videoDetails", "viewCount"]);
    let is_live = walk_bool(&root, &["videoDetails", "isLive"]).unwrap_or(false);
    let upload_date = walk_str(
        &root,
        &["microformat", "playerMicroformatRenderer", "uploadDate"],
    )
    .or_else(|| {
        walk_str(
            &root,
            &["microformat", "playerMicroformatRenderer", "publishDate"],
        )
    })
    .map(str::to_string);
    let thumbnails = walk(&root, &["videoDetails", "thumbnail"])
        .map(extract_thumbnails)
        .unwrap_or_default();
    let subtitles = parse_subtitles(&root);
    let chapters = description
        .as_deref()
        .map(|desc| parse_chapters_from_description(desc, duration_secs))
        .unwrap_or_default();

    let item = MediaItem {
        id: video_id.to_string(),
        plugin_id: "youtube".to_string(),
        url: format!("https://www.youtube.com/watch?v={video_id}"),
        title,
        description,
        channel_name,
        channel_id,
        duration_secs,
        view_count,
        upload_date,
        is_live,
        thumbnails,
        formats,
        subtitles,
        chapters,
    };
    Ok((item, warnings, resp_visitor_data))
}

/// Fetches and parses a YouTube `hlsManifestUrl` into individual selectable [`MediaFormat`]s.
async fn expand_hls_manifest(
    hls_url: &str,
    client: &InnerTubeClient,
    extracted_at: u64,
    host: &dyn HostServices,
) -> PluginResult<Vec<MediaFormat>> {
    let req = HttpRequest::get(hls_url)
        .with_cookies(client.supports_cookies)
        .with_header("user-agent", client.user_agent);
    let resp = host.http(req).await?;
    if !(200..300).contains(&resp.status) {
        return Err(PluginError::Network {
            message: format!("HLS manifest returned HTTP {}", resp.status),
            status: Some(resp.status),
            retryable: resp.status >= 500 || resp.status == 429,
        });
    }
    let body = resp.text()?;
    let parsed = parse_m3u8(&body, &resp.final_url)?;
    let HlsPlaylist::Master(master) = parsed else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    let mut headers = BTreeMap::new();
    headers.insert("user-agent".to_string(), client.user_agent.to_string());

    for (idx, track) in master.media_tracks.iter().enumerate() {
        if !track.media_type.eq_ignore_ascii_case("AUDIO") {
            continue;
        }
        let Some(track_url) = &track.url else {
            continue;
        };
        let format_id =
            extract_itag_from_url(track_url).unwrap_or_else(|| format!("hls-audio-{idx}"));
        let audio_codec = infer_hls_audio_codec(&format_id);
        out.push(MediaFormat {
            format_id,
            url: track_url.clone(),
            container: "m4a".to_string(),
            mime_type: Some("application/x-mpegURL".to_string()),
            video_codec: None,
            audio_codec: Some(audio_codec),
            width: None,
            height: None,
            fps: None,
            bitrate_bps: None,
            audio_sample_rate: Some(44_100),
            audio_channels: track.channels.or(Some(2)),
            content_length: None,
            has_video: false,
            has_audio: true,
            is_hls: true,
            headers: headers.clone(),
            provenance: FormatProvenance {
                client_name: client.name.to_string(),
                client_version: client.version.to_string(),
                extracted_at_unix: extracted_at,
                direct_url: true,
                note: Some("hls_audio".to_string()),
            },
        });
    }

    for (idx, variant) in master.variants.iter().enumerate() {
        let format_id =
            extract_itag_from_url(&variant.url).unwrap_or_else(|| format!("hls-video-{idx}"));
        let (video_codec, audio_codec) = split_hls_codecs(variant.codecs.as_deref());
        let has_audio = variant.audio_group.is_none() && audio_codec.is_some();
        let has_video = video_codec.is_some() || variant.height.is_some() || !has_audio;
        out.push(MediaFormat {
            format_id,
            url: variant.url.clone(),
            container: "ts".to_string(),
            mime_type: Some("application/x-mpegURL".to_string()),
            video_codec,
            audio_codec: if has_audio { audio_codec } else { None },
            width: variant.width,
            height: variant.height,
            fps: variant.frame_rate,
            bitrate_bps: variant.average_bandwidth.or(Some(variant.bandwidth)),
            audio_sample_rate: None,
            audio_channels: None,
            content_length: None,
            has_video,
            has_audio,
            is_hls: true,
            headers: headers.clone(),
            provenance: FormatProvenance {
                client_name: client.name.to_string(),
                client_version: client.version.to_string(),
                extracted_at_unix: extracted_at,
                direct_url: true,
                note: Some("hls_variant".to_string()),
            },
        });
    }

    Ok(out)
}

/// Extracts a numeric YouTube `itag` from an HLS playlist URL (e.g. `.../itag/270/...` or `?itag=270`).
fn extract_itag_from_url(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    for (k, v) in parsed.query_pairs() {
        if k == "itag" && !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()) {
            return Some(v.into_owned());
        }
    }
    let segs: Vec<&str> = parsed.path_segments()?.collect();
    for pair in segs.windows(2) {
        if pair[0] == "itag" && !pair[1].is_empty() && pair[1].chars().all(|c| c.is_ascii_digit()) {
            return Some(pair[1].to_string());
        }
    }
    None
}

fn infer_hls_audio_codec(format_id: &str) -> String {
    match format_id {
        "233" | "234" | "256" | "258" => "mp4a.40.2".to_string(),
        "600" | "249" | "250" | "251" => "opus".to_string(),
        _ => "mp4a.40.2".to_string(),
    }
}

fn split_hls_codecs(codecs: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(raw) = codecs else {
        return (None, None);
    };
    let mut video = None;
    let mut audio = None;
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let lower = part.to_ascii_lowercase();
        if lower.starts_with("mp4a")
            || lower.starts_with("opus")
            || lower.starts_with("ec-3")
            || lower.starts_with("ac-3")
        {
            audio = Some(part.to_string());
        } else if video.is_none() {
            video = Some(part.to_string());
        }
    }
    (video, audio)
}

/// Extracts manual and auto-generated (ASR) subtitle tracks from
/// `captions.playerCaptionsTracklistRenderer.captionTracks`.
pub fn parse_subtitles(root: &Value) -> Vec<SubtitleTrack> {
    let Some(tracks) = walk_array(
        root,
        &[
            "captions",
            "playerCaptionsTracklistRenderer",
            "captionTracks",
        ],
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for track in tracks {
        let Some(lang) = walk_str(track, &["languageCode"]) else {
            continue;
        };
        let Some(raw_url) = walk_str(track, &["baseUrl"]) else {
            continue;
        };
        let url = if raw_url.starts_with("//") {
            format!("https:{raw_url}")
        } else {
            raw_url.to_string()
        };
        let name = walk_text(track, &["name"]).unwrap_or_else(|| lang.to_string());
        let is_auto = walk_str(track, &["kind"]) == Some("asr")
            || walk_str(track, &["vssId"]).is_some_and(|v| v.starts_with("a."));
        out.push(SubtitleTrack {
            lang: lang.to_string(),
            name,
            url,
            is_auto,
            ext: "vtt".to_string(),
        });
    }
    out
}

/// Parses timed chapter markers from a YouTube video description.
///
/// Recognizes lines with `MM:SS` or `H:MM:SS` timestamps (e.g. `0:00 Intro`,
/// `01:23 - Verse 1`, `(02:45) Chorus`) in ascending order.
pub fn parse_chapters_from_description(
    description: &str,
    duration_secs: Option<u64>,
) -> Vec<Chapter> {
    let mut raw_chapters: Vec<(u64, String)> = Vec::new();
    for line in description.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((secs, title)) = parse_chapter_line(trimmed) {
            if let Some(dur) = duration_secs {
                if secs >= dur {
                    continue;
                }
            }
            raw_chapters.push((secs, title));
        }
    }

    // Require at least 2 timestamps in non-decreasing order with the first near 0:00.
    if raw_chapters.len() < 2 {
        return Vec::new();
    }
    if raw_chapters[0].0 > 15 {
        return Vec::new();
    }
    let mut deduped: Vec<(u64, String)> = Vec::new();
    for (secs, title) in raw_chapters {
        if let Some((last_secs, _)) = deduped.last() {
            if secs <= *last_secs {
                continue;
            }
        }
        deduped.push((secs, title));
    }
    if deduped.len() < 2 {
        return Vec::new();
    }

    let mut chapters = Vec::with_capacity(deduped.len());
    for i in 0..deduped.len() {
        let (start_secs, ref title) = deduped[i];
        let end_secs = if i + 1 < deduped.len() {
            Some(deduped[i + 1].0)
        } else {
            duration_secs
        };
        chapters.push(Chapter {
            title: title.clone(),
            start_secs,
            end_secs,
        });
    }
    chapters
}

fn parse_chapter_line(line: &str) -> Option<(u64, String)> {
    let trimmed = line.trim_start_matches(['(', '[', '•', '-', '*', ' ']);
    let token = trimmed
        .split(|c: char| c.is_whitespace() || c == ')' || c == ']')
        .next()?;
    let secs = parse_timestamp_secs(token)?;
    let rest = trimmed.get(token.len()..)?.trim();
    let rest = rest.trim_start_matches([')', ']', '-', '–', '—', ':', '|', '•', ' ']);
    let title = rest.trim();
    if title.is_empty() {
        return None;
    }
    Some((secs, title.to_string()))
}

fn parse_timestamp_secs(token: &str) -> Option<u64> {
    let parts: Vec<&str> = token.split(':').collect();
    match parts.as_slice() {
        [m, s] if (1..=2).contains(&m.len()) && s.len() == 2 => {
            let mins: u64 = m.parse().ok()?;
            let secs: u64 = s.parse().ok()?;
            if secs < 60 {
                Some(mins * 60 + secs)
            } else {
                None
            }
        }
        [h, m, s] if (1..=2).contains(&h.len()) && m.len() == 2 && s.len() == 2 => {
            let hrs: u64 = h.parse().ok()?;
            let mins: u64 = m.parse().ok()?;
            let secs: u64 = s.parse().ok()?;
            if mins < 60 && secs < 60 {
                Some(hrs * 3600 + mins * 60 + secs)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Classifies `playabilityStatus` into structured [`PluginError`] variants.
///
/// Precedence rules mirror `yt-dlp`:
/// 1. Age-gate checks run BEFORE bot/PO checks (`"confirm your age"` must never
///    be misclassified as a bot check).
/// 2. `UNPLAYABLE` is treated as client-scoped (`Unavailable`, retryable across
///    clients) because `VISIONOS`/`ANDROID_VR` return `"This video is not available"`
///    for Made-for-Kids videos and some Shorts.
/// 3. Only `ERROR` (or explicit removal/non-existence) maps to terminal `NotFound`.
pub fn classify_playability(root: &Value, client: &InnerTubeClient) -> PluginResult<()> {
    let status = walk_str(root, &["playabilityStatus", "status"]).unwrap_or("UNKNOWN");
    if status == "OK" {
        return Ok(());
    }

    let reason = walk_str(root, &["playabilityStatus", "reason"])
        .map(str::to_string)
        .or_else(|| {
            walk_text(
                root,
                &[
                    "playabilityStatus",
                    "errorScreen",
                    "playerErrorMessageRenderer",
                    "reason",
                ],
            )
        })
        .or_else(|| {
            walk_text(
                root,
                &[
                    "playabilityStatus",
                    "errorScreen",
                    "playerErrorMessageRenderer",
                    "subreason",
                ],
            )
        })
        .unwrap_or_else(|| "unknown upstream playability error".to_string());

    let lower = reason.to_ascii_lowercase();
    let has_legacy_age_gate =
        walk(root, &["playabilityStatus", "desktopLegacyAgeGateReason"]).is_some();

    // 1. Age-gate check FIRST (never shadow with bot-check substrings).
    if has_legacy_age_gate
        || matches!(status, "AGE_CHECK_REQUIRED" | "AGE_VERIFICATION_REQUIRED")
        || is_age_gate_reason(&lower)
    {
        return Err(PluginError::AgeRestricted(reason));
    }

    match status {
        "LIVE_STREAM_OFFLINE" => Err(PluginError::LiveStreamOffline(reason)),
        "LOGIN_REQUIRED" => {
            if is_bot_check_reason(&lower) {
                Err(PluginError::PoTokenRequired {
                    client: client.name.to_string(),
                    detail: reason,
                })
            } else {
                Err(PluginError::AuthRequired(reason))
            }
        }
        "UNPLAYABLE" => {
            if lower.contains("country") || lower.contains("region") {
                Err(PluginError::GeoRestricted(reason))
            } else if lower.contains("private") || lower.contains("members-only") {
                Err(PluginError::AuthRequired(reason))
            } else if lower.contains("has been removed") || lower.contains("terminated") {
                Err(PluginError::NotFound(reason))
            } else {
                // Client-scoped unplayable (e.g. Made-for-Kids or Short on VISIONOS/ANDROID_VR):
                // return retryable Unavailable so the fallback matrix tries IOS_PRODUCER / TV.
                Err(PluginError::Unavailable { reason })
            }
        }
        "ERROR" => {
            if lower.contains("country") || lower.contains("region") {
                Err(PluginError::GeoRestricted(reason))
            } else if lower.contains("private") {
                Err(PluginError::AuthRequired(reason))
            } else if lower.contains("removed")
                || lower.contains("unavailable")
                || lower.contains("not available")
            {
                Err(PluginError::NotFound(reason))
            } else {
                Err(PluginError::Unavailable { reason })
            }
        }
        other => Err(PluginError::Unavailable {
            reason: format!("{other}: {reason}"),
        }),
    }
}

fn is_age_gate_reason(lower: &str) -> bool {
    lower.contains("confirm your age")
        || lower.contains("age-restricted")
        || lower.contains("age restricted")
        || lower.contains("inappropriate for some users")
}

fn is_bot_check_reason(lower: &str) -> bool {
    lower.contains("not a bot")
        || lower.contains("confirm you're not")
        || lower.contains("confirm you\u{2019}re not")
}

fn error_precedence(err: &PluginError) -> u8 {
    match err {
        PluginError::AgeRestricted(_)
        | PluginError::GeoRestricted(_)
        | PluginError::LiveStreamOffline(_) => 6,
        PluginError::PoTokenRequired { .. }
        | PluginError::DecipherRequired { .. }
        | PluginError::SabrRequired { .. } => 5,
        PluginError::AuthRequired(_) => 4,
        PluginError::NotFound(_) => 3,
        PluginError::RateLimited { .. } => 2,
        PluginError::Unavailable { .. } => 1,
        _ => 0,
    }
}

fn pick_higher_precedence_error(
    current: Option<PluginError>,
    candidate: PluginError,
) -> PluginError {
    match current {
        None => candidate,
        Some(prev) => {
            if error_precedence(&candidate) > error_precedence(&prev) {
                candidate
            } else {
                prev
            }
        }
    }
}

fn parse_formats(
    root: &Value,
    client: &InnerTubeClient,
    extracted_at: u64,
) -> PluginResult<(Vec<MediaFormat>, Vec<String>, Option<String>)> {
    let mut formats = Vec::new();
    let mut warnings = Vec::new();
    let mut saw_cipher = false;

    let streaming = match walk(root, &["streamingData"]) {
        Some(s) => s,
        None => {
            return Err(PluginError::Unavailable {
                reason: format!("client {} returned no streamingData", client.name),
            });
        }
    };
    let has_sabr = walk_str(streaming, &["serverAbrStreamingUrl"]).is_some();
    for (array_key, note) in [("formats", "progressive"), ("adaptiveFormats", "adaptive")] {
        if let Some(entries) = walk_array(streaming, &[array_key]) {
            for entry in entries {
                if let Some(url) = walk_str(entry, &["url"]) {
                    if let Some(fmt) = build_format(entry, url, client, extracted_at, Some(note)) {
                        formats.push(fmt);
                    }
                } else if walk_str(entry, &["signatureCipher"]).is_some()
                    || walk_str(entry, &["cipher"]).is_some()
                {
                    saw_cipher = true;
                }
            }
        }
    }
    let hls_manifest_url = walk_str(streaming, &["hlsManifestUrl"]).map(str::to_string);
    if let Some(hls_url) = &hls_manifest_url {
        let mut headers = BTreeMap::new();
        headers.insert("user-agent".to_string(), client.user_agent.to_string());
        formats.push(MediaFormat {
            format_id: "hls".to_string(),
            url: hls_url.clone(),
            container: "m3u8".to_string(),
            mime_type: Some("application/x-mpegURL".to_string()),
            video_codec: None,
            audio_codec: None,
            width: None,
            height: None,
            fps: None,
            bitrate_bps: None,
            audio_sample_rate: None,
            audio_channels: None,
            content_length: None,
            has_video: true,
            has_audio: true,
            is_hls: true,
            headers,
            provenance: FormatProvenance {
                client_name: client.name.to_string(),
                client_version: client.version.to_string(),
                extracted_at_unix: extracted_at,
                direct_url: true,
                note: Some("hls_manifest".to_string()),
            },
        });
    }
    if formats.is_empty() {
        if saw_cipher {
            return Err(PluginError::DecipherRequired {
                client: client.name.to_string(),
                detail: "only signatureCipher formats were returned".to_string(),
            });
        }
        if has_sabr {
            return Err(PluginError::SabrRequired {
                client: client.name.to_string(),
                detail: "only serverAbrStreamingUrl was returned".to_string(),
            });
        }
        return Err(PluginError::Unavailable {
            reason: format!("client {} returned zero playable formats", client.name),
        });
    }
    if saw_cipher {
        warnings.push(format!(
            "client {} returned some signatureCipher formats that were skipped",
            client.name
        ));
    }
    Ok((formats, warnings, hls_manifest_url))
}

fn build_format(
    entry: &Value,
    url: &str,
    client: &InnerTubeClient,
    extracted_at: u64,
    note: Option<&str>,
) -> Option<MediaFormat> {
    let itag = walk_u64(entry, &["itag"])?;
    let mime_raw = walk_str(entry, &["mimeType"]).map(str::to_string);
    let (container, is_audio_mime, video_codec, audio_codec) =
        parse_mime_and_codecs(mime_raw.as_deref());
    let width = walk_u64(entry, &["width"]).map(|v| v as u32);
    let height = walk_u64(entry, &["height"]).map(|v| v as u32);
    let fps = walk_f32(entry, &["fps"]);
    let bitrate_bps =
        walk_u64(entry, &["averageBitrate"]).or_else(|| walk_u64(entry, &["bitrate"]));
    let audio_sample_rate = walk_u64(entry, &["audioSampleRate"]).map(|v| v as u32);
    let audio_channels = walk_u64(entry, &["audioChannels"]).map(|v| v as u8);
    let content_length = walk_u64(entry, &["contentLength"]);
    let has_video = !is_audio_mime && (video_codec.is_some() || height.is_some());
    let has_audio = is_audio_mime
        || audio_codec.is_some()
        || audio_channels.is_some()
        || audio_sample_rate.is_some();
    let mut headers = BTreeMap::new();
    headers.insert("user-agent".to_string(), client.user_agent.to_string());
    Some(MediaFormat {
        format_id: itag.to_string(),
        url: url.to_string(),
        container,
        mime_type: mime_raw,
        video_codec,
        audio_codec,
        width,
        height,
        fps,
        bitrate_bps,
        audio_sample_rate,
        audio_channels,
        content_length,
        has_video,
        has_audio,
        is_hls: false,
        headers,
        provenance: FormatProvenance {
            client_name: client.name.to_string(),
            client_version: client.version.to_string(),
            extracted_at_unix: extracted_at,
            direct_url: true,
            note: note.map(str::to_string),
        },
    })
}

/// Parses a YouTube MIME string such as `video/mp4; codecs="avc1.640028, mp4a.40.2"`.
fn parse_mime_and_codecs(mime: Option<&str>) -> (String, bool, Option<String>, Option<String>) {
    let Some(raw) = mime else {
        return ("mp4".to_string(), false, None, None);
    };
    let mut parts = raw.split(';');
    let media_type = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let is_audio = media_type.starts_with("audio/");
    let subtype = media_type.split('/').nth(1).unwrap_or("mp4");
    let container = match (is_audio, subtype) {
        (true, "mp4") => "m4a".to_string(),
        (_, other) => other.to_string(),
    };
    let mut video_codec = None;
    let mut audio_codec = None;
    for param in parts {
        let trimmed = param.trim();
        if let Some(rest) = trimmed.strip_prefix("codecs=") {
            let unquoted = rest.trim_matches('"').trim_matches('\'');
            let codecs: Vec<&str> = unquoted
                .split(',')
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .collect();
            if is_audio {
                audio_codec = codecs.first().map(|s| (*s).to_string());
            } else if codecs.len() >= 2 {
                video_codec = Some(codecs[0].to_string());
                audio_codec = Some(codecs[1].to_string());
            } else if codecs.len() == 1 {
                video_codec = Some(codecs[0].to_string());
            }
        }
    }
    (container, is_audio, video_codec, audio_codec)
}

/// Extracts an 11-character YouTube video ID from common YouTube URL formats.
pub fn parse_video_id(raw_url: &str) -> PluginResult<String> {
    let trimmed = raw_url.trim();
    if is_valid_video_id(trimmed) {
        return Ok(trimmed.to_string());
    }
    let parsed =
        Url::parse(trimmed).map_err(|err| PluginError::InvalidUrl(format!("{trimmed}: {err}")))?;
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if host == "youtu.be" {
        if let Some(seg) = parsed.path_segments().and_then(|mut s| s.next()) {
            if is_valid_video_id(seg) {
                return Ok(seg.to_string());
            }
        }
    }
    for (k, v) in parsed.query_pairs() {
        if k == "v" && is_valid_video_id(&v) {
            return Ok(v.into_owned());
        }
    }
    if let Some(segments) = parsed.path_segments() {
        let segs: Vec<&str> = segments.filter(|s| !s.is_empty()).collect();
        if segs.len() >= 2
            && matches!(segs[0], "shorts" | "embed" | "live" | "v")
            && is_valid_video_id(segs[1])
        {
            return Ok(segs[1].to_string());
        }
    }
    Err(PluginError::InvalidUrl(format!(
        "could not extract YouTube video ID from '{raw_url}'"
    )))
}

fn is_valid_video_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clients::{ANDROID_VR, VISIONOS};

    #[test]
    fn parses_various_youtube_urls() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            parse_video_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42s")?,
            "dQw4w9WgXcQ"
        );
        assert_eq!(
            parse_video_id("https://youtu.be/dQw4w9WgXcQ")?,
            "dQw4w9WgXcQ"
        );
        assert_eq!(
            parse_video_id("https://www.youtube.com/shorts/dQw4w9WgXcQ")?,
            "dQw4w9WgXcQ"
        );
        assert_eq!(
            parse_video_id("https://music.youtube.com/watch?v=dQw4w9WgXcQ")?,
            "dQw4w9WgXcQ"
        );
        assert!(parse_video_id("https://www.youtube.com/watch?v=short").is_err());
        Ok(())
    }

    #[test]
    fn classifies_sabr_and_decipher_errors() {
        let cipher_only = json!({
            "playabilityStatus": { "status": "OK" },
            "streamingData": {
                "adaptiveFormats": [
                    { "itag": 137, "signatureCipher": "s=abc&url=https://example.com" }
                ]
            }
        });
        let err = parse_formats(&cipher_only, &ANDROID_VR, 1_700_000_000);
        assert!(matches!(err, Err(PluginError::DecipherRequired { .. })));

        let sabr_only = json!({
            "playabilityStatus": { "status": "OK" },
            "streamingData": {
                "serverAbrStreamingUrl": "https://rr1.googlevideo.com/videoplayback"
            }
        });
        let err2 = parse_formats(&sabr_only, &ANDROID_VR, 1_700_000_000);
        assert!(matches!(err2, Err(PluginError::SabrRequired { .. })));
    }

    #[test]
    fn classifies_age_bot_and_unplayable_distinctly() {
        let age = json!({
            "playabilityStatus": {
                "status": "LOGIN_REQUIRED",
                "reason": "Sign in to confirm your age"
            }
        });
        assert!(matches!(
            classify_playability(&age, &WEB),
            Err(PluginError::AgeRestricted(_))
        ));

        let bot = json!({
            "playabilityStatus": {
                "status": "LOGIN_REQUIRED",
                "reason": "Sign in to confirm you\u{2019}re not a bot"
            }
        });
        assert!(matches!(
            classify_playability(&bot, &WEB),
            Err(PluginError::PoTokenRequired { .. })
        ));

        let kids_unplayable = json!({
            "playabilityStatus": {
                "status": "UNPLAYABLE",
                "reason": "This video is not available"
            }
        });
        let err = classify_playability(&kids_unplayable, &VISIONOS);
        assert!(matches!(err, Err(PluginError::Unavailable { .. })));
        if let Err(e) = err {
            assert!(e.should_try_next_client());
        }

        let missing = json!({
            "playabilityStatus": {
                "status": "ERROR",
                "reason": "Video unavailable"
            }
        });
        assert!(matches!(
            classify_playability(&missing, &VISIONOS),
            Err(PluginError::NotFound(_))
        ));
    }

    #[test]
    fn error_precedence_ranks_age_over_po_token_over_auth() {
        let age = PluginError::AgeRestricted("Sign in to confirm your age".to_string());
        let bot = PluginError::PoTokenRequired {
            client: "VISIONOS".to_string(),
            detail: "Sign in to confirm you're not a bot".to_string(),
        };
        let auth = PluginError::AuthRequired("Sign in".to_string());

        let bot2 = PluginError::PoTokenRequired {
            client: "VISIONOS".to_string(),
            detail: "Sign in to confirm you're not a bot".to_string(),
        };
        let picked1 = pick_higher_precedence_error(Some(age), bot);
        assert!(matches!(picked1, PluginError::AgeRestricted(_)));

        // PoTokenRequired MUST outrank generic AuthRequired.
        let picked2 = pick_higher_precedence_error(Some(bot2), auth);
        assert!(matches!(picked2, PluginError::PoTokenRequired { .. }));
    }

    #[test]
    fn extracts_manual_and_asr_subtitles() {
        let payload = json!({
            "captions": {
                "playerCaptionsTracklistRenderer": {
                    "captionTracks": [
                        {
                            "baseUrl": "https://www.youtube.com/api/timedtext?v=abc&lang=en",
                            "name": { "simpleText": "English" },
                            "vssId": ".en",
                            "languageCode": "en"
                        },
                        {
                            "baseUrl": "https://www.youtube.com/api/timedtext?v=abc&lang=ar&kind=asr",
                            "name": { "runs": [{ "text": "Arabic (auto-generated)" }] },
                            "vssId": "a.ar",
                            "languageCode": "ar",
                            "kind": "asr"
                        }
                    ]
                }
            }
        });
        let subs = parse_subtitles(&payload);
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0].lang, "en");
        assert!(!subs[0].is_auto);
        assert_eq!(subs[1].lang, "ar");
        assert!(subs[1].is_auto);
    }

    #[test]
    fn extracts_chapters_from_description() {
        let desc = "Check out this song!\n0:00 Intro\n01:15 - Verse 1\n(02:30) Chorus\n";
        let chapters = parse_chapters_from_description(desc, Some(210));
        assert_eq!(chapters.len(), 3);
        assert_eq!(chapters[0].title, "Intro");
        assert_eq!(chapters[0].start_secs, 0);
        assert_eq!(chapters[0].end_secs, Some(75));
        assert_eq!(chapters[1].title, "Verse 1");
        assert_eq!(chapters[1].start_secs, 75);
        assert_eq!(chapters[1].end_secs, Some(150));
        assert_eq!(chapters[2].title, "Chorus");
        assert_eq!(chapters[2].start_secs, 150);
        assert_eq!(chapters[2].end_secs, Some(210));
    }

    #[test]
    fn extracts_itag_from_hls_urls() {
        assert_eq!(
            extract_itag_from_url(
                "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/270/index.m3u8"
            )
            .as_deref(),
            Some("270")
        );
        assert_eq!(
            extract_itag_from_url("https://example.com/stream.m3u8?itag=234").as_deref(),
            Some("234")
        );
    }
}
