//! Format extraction, MIME/codec parsing, HLS master manifest expansion, and
//! multi-audio/DRC format ID disambiguation.

use mh_core::{parse_m3u8, HlsPlaylist};
use mh_types::{
    FormatProvenance, HostServices, HttpRequest, MediaFormat, PluginError, PluginResult,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use url::Url;

use crate::clients::InnerTubeClient;
use crate::json_walk::{walk, walk_array, walk_bool, walk_f32, walk_str, walk_u64};

/// Disambiguates duplicate `format_id`s (e.g. multiple dubbed audio tracks with the
/// same numeric `itag`) in-place by appending `-0`, `-1`, ... to colliding groups.
pub fn disambiguate_format_ids(formats: &mut [MediaFormat]) {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for fmt in formats.iter() {
        *counts.entry(fmt.format_id.clone()).or_insert(0) += 1;
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    for fmt in formats.iter_mut() {
        let total = counts.get(&fmt.format_id).copied().unwrap_or(0);
        if total > 1 {
            let idx = seen.entry(fmt.format_id.clone()).or_insert(0);
            let suffix = *idx;
            *idx += 1;
            fmt.format_id = format!("{}-{suffix}", fmt.format_id);
        }
    }
}

/// Fetches and parses a YouTube `hlsManifestUrl` into individual selectable [`MediaFormat`]s.
pub(crate) async fn expand_hls_manifest(
    hls_url: &str,
    client: &InnerTubeClient,
    extracted_at: u64,
    host: &dyn HostServices,
    video_id: &str,
) -> PluginResult<Vec<MediaFormat>> {
    let req = HttpRequest::get(hls_url)
        .with_cookies(client.supports_cookies)
        .with_header("user-agent", client.user_agent.as_ref());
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
        let is_drc = track.group_id.to_ascii_lowercase().contains("drc")
            || track.name.to_ascii_lowercase().contains("drc")
            || track_url.contains("/drc/1/")
            || track_url.ends_with("/drc/1")
            || track_url.contains("/drc/1?");
        let base_id =
            extract_itag_from_url(track_url).unwrap_or_else(|| format!("hls-audio-{idx}"));
        let format_id = if is_drc && !base_id.ends_with("-drc") {
            format!("{base_id}-drc")
        } else {
            base_id.clone()
        };
        let audio_codec = infer_hls_audio_codec(&base_id);
        let container = hls_audio_container(&audio_codec).to_string();
        let note = if track.name.is_empty() {
            "hls_audio".to_string()
        } else {
            format!("hls_audio:{}", track.name)
        };
        out.push(MediaFormat {
            format_id,
            url: track_url.clone(),
            container,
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
            dynamic_range: None,
            quality_label: None,
            has_video: false,
            has_audio: true,
            is_hls: true,
            language: track.language.clone(),
            audio_track_id: if track.group_id.is_empty() {
                None
            } else {
                Some(track.group_id.clone())
            },
            is_default_audio: track.is_default,
            is_drc,
            send_cookies: client.supports_cookies,
            resume_key: Some(format!(
                "yt-hls:{video_id}:audio:{base_id}:group={}:lang={}:drc={is_drc}",
                track.group_id,
                track.language.as_deref().unwrap_or("-"),
            )),
            headers: headers.clone(),
            provenance: FormatProvenance {
                client_name: client.name.to_string(),
                client_version: client.version.to_string(),
                extracted_at_unix: extracted_at,
                direct_url: true,
                note: Some(note),
            },
        });
    }

    for (idx, variant) in master.variants.iter().enumerate() {
        let format_id =
            extract_itag_from_url(&variant.url).unwrap_or_else(|| format!("hls-video-{idx}"));
        let (video_codec, audio_codec) = split_hls_codecs(variant.codecs.as_deref());
        let has_audio = variant.audio_group.is_none() && audio_codec.is_some();
        let has_video = video_codec.is_some() || variant.height.is_some() || !has_audio;
        let resume_key = format!(
            "yt-hls:{video_id}:video:{format_id}:group={}:codecs={}:height={}:bw={}",
            variant.audio_group.as_deref().unwrap_or("-"),
            variant.codecs.as_deref().unwrap_or("-"),
            variant.height.unwrap_or(0),
            variant.bandwidth,
        );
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
            dynamic_range: None,
            quality_label: None,
            has_video,
            has_audio,
            is_hls: true,
            language: None,
            audio_track_id: None,
            is_default_audio: false,
            is_drc: false,
            send_cookies: client.supports_cookies,
            resume_key: Some(resume_key),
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
pub(crate) fn extract_itag_from_url(raw_url: &str) -> Option<String> {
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

/// Maps an inferred HLS audio codec onto the container that actually carries it.
fn hls_audio_container(audio_codec: &str) -> &'static str {
    // Opus is carried in WebM; AAC/MP4 audio (and unknown codecs) keep the MP4 audio container.
    if audio_codec.to_ascii_lowercase().starts_with("opus") {
        "webm"
    } else {
        "m4a"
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

#[cfg(test)]
pub(crate) fn parse_formats(
    root: &Value,
    client: &InnerTubeClient,
    extracted_at: u64,
    video_id: &str,
) -> PluginResult<(Vec<MediaFormat>, Vec<String>, Option<String>)> {
    parse_formats_inner(root, client, extracted_at, video_id, None)
}

pub(crate) fn parse_formats_with_solver(
    root: &Value,
    client: &InnerTubeClient,
    extracted_at: u64,
    video_id: &str,
    solver: Option<&super::decipher::DecipherSolver>,
) -> PluginResult<(Vec<MediaFormat>, Vec<String>, Option<String>)> {
    parse_formats_inner(root, client, extracted_at, video_id, solver)
}

/// Returns `true` when any streaming format is cipher-only (no direct URL).
#[cfg(feature = "js-decipher")]
pub(crate) fn has_cipher_formats(root: &Value) -> bool {
    let Some(streaming) = walk(root, &["streamingData"]) else {
        return false;
    };
    for array_key in ["formats", "adaptiveFormats"] {
        if let Some(entries) = walk_array(streaming, &[array_key]) {
            for entry in entries {
                let direct = walk_str(entry, &["url"]).is_some();
                let cipher = walk_str(entry, &["signatureCipher"]).is_some()
                    || walk_str(entry, &["cipher"]).is_some();
                if !direct && cipher {
                    return true;
                }
            }
        }
    }
    false
}

/// Resolves the player JS URL from the InnerTube player response (`assets.js`),
/// restricting absolute URLs to HTTPS on trusted YouTube/Google static hosts.
#[cfg(any(feature = "js-decipher", test))]
pub(crate) fn player_js_url_from_response(root: &Value) -> Option<String> {
    let js = walk_str(root, &["assets", "js"])?.trim();
    let candidate = if js.starts_with("//") {
        format!("https:{js}")
    } else if js.starts_with('/') {
        format!("https://www.youtube.com{js}")
    } else if js.starts_with("https://") {
        js.to_string()
    } else {
        return None;
    };
    let parsed = url::Url::parse(&candidate).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    let host = parsed
        .host_str()?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let allowed = host == "youtube.com"
        || host.ends_with(".youtube.com")
        || host == "ytimg.com"
        || host.ends_with(".ytimg.com")
        || host == "googlevideo.com"
        || host.ends_with(".googlevideo.com");
    if allowed {
        Some(parsed.to_string())
    } else {
        None
    }
}

fn parse_formats_inner(
    root: &Value,
    client: &InnerTubeClient,
    extracted_at: u64,
    video_id: &str,
    solver: Option<&super::decipher::DecipherSolver>,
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
    let mut seen_keys: HashSet<(String, Option<String>)> = HashSet::new();
    for (array_key, note) in [("formats", "progressive"), ("adaptiveFormats", "adaptive")] {
        if let Some(entries) = walk_array(streaming, &[array_key]) {
            for entry in entries {
                if let Some(url) = walk_str(entry, &["url"]) {
                    if let Some(fmt) =
                        build_format(entry, url, client, extracted_at, video_id, Some(note))
                    {
                        let key = (fmt.format_id.clone(), fmt.audio_track_id.clone());
                        if seen_keys.insert(key) {
                            formats.push(fmt);
                        }
                    }
                } else if let Some(cipher_raw) =
                    walk_str(entry, &["signatureCipher"]).or_else(|| walk_str(entry, &["cipher"]))
                {
                    let solved = solver.and_then(|s| {
                        super::decipher::SignatureCipher::parse(cipher_raw)
                            .ok()
                            .and_then(|cipher| s.decipher_url(&cipher).ok())
                    });
                    if let Some(solved_url) = solved {
                        if let Some(fmt) = build_format(
                            entry,
                            &solved_url,
                            client,
                            extracted_at,
                            video_id,
                            Some(note),
                        ) {
                            let key = (fmt.format_id.clone(), fmt.audio_track_id.clone());
                            if seen_keys.insert(key) {
                                formats.push(fmt);
                            }
                        }
                    } else {
                        saw_cipher = true;
                    }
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
            dynamic_range: None,
            quality_label: None,
            has_video: true,
            has_audio: true,
            is_hls: true,
            language: None,
            audio_track_id: None,
            is_default_audio: false,
            is_drc: false,
            send_cookies: client.supports_cookies,
            resume_key: None,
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
    video_id: &str,
    note: Option<&str>,
) -> Option<MediaFormat> {
    let itag = walk_u64(entry, &["itag"])?;
    let is_drc = walk_bool(entry, &["isDrc"]).unwrap_or(false);
    let format_id = if is_drc {
        format!("{itag}-drc")
    } else {
        itag.to_string()
    };
    let audio_track_id = walk_str(entry, &["audioTrack", "id"]).map(str::to_string);
    let language = audio_track_id
        .as_deref()
        .and_then(|id| id.split('.').next())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let is_default_audio = walk_bool(entry, &["audioTrack", "audioIsDefault"]).unwrap_or(false);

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
    let quality_label = walk_str(entry, &["qualityLabel"])
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let dynamic_range = walk_str(entry, &["hdrType"])
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            quality_label
                .as_deref()
                .filter(|q| q.to_ascii_uppercase().contains("HDR"))
                .map(|_| "HDR".to_string())
        });
    let has_video = !is_audio_mime && (video_codec.is_some() || height.is_some());
    let has_audio = is_audio_mime
        || audio_codec.is_some()
        || audio_channels.is_some()
        || audio_sample_rate.is_some();
    let mut headers = BTreeMap::new();
    headers.insert("user-agent".to_string(), client.user_agent.to_string());
    let resume_key = build_resume_key(
        video_id,
        itag,
        is_drc,
        audio_track_id.as_deref(),
        mime_raw.as_deref(),
    );
    Some(MediaFormat {
        format_id,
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
        dynamic_range,
        quality_label,
        has_video,
        has_audio,
        is_hls: false,
        language,
        audio_track_id,
        is_default_audio,
        is_drc,
        send_cookies: client.supports_cookies,
        resume_key: Some(resume_key),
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

/// Builds a URL-independent resume identity for a YouTube format from stable
/// upstream content fields (video ID, itag, DRC flag, audio track, MIME/codecs).
fn build_resume_key(
    video_id: &str,
    itag: u64,
    is_drc: bool,
    audio_track_id: Option<&str>,
    mime: Option<&str>,
) -> String {
    fn clean(s: &str) -> String {
        s.replace(['\r', '\n'], " ")
    }
    format!(
        "yt:{}:itag={}:drc={}:track={}:mime={}",
        clean(video_id),
        itag,
        is_drc,
        clean(audio_track_id.unwrap_or("-")),
        clean(mime.unwrap_or("-")),
    )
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
