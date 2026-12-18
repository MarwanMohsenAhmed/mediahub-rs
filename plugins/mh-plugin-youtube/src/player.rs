//! InnerTube `/youtubei/v1/player` extraction, `visitorData` session bootstrap &
//! re-bootstrap, playability classification with error precedence, parallel
//! HLS expansion + `/youtubei/v1/next` chapter extraction, translatable ASR
//! subtitles (~155+ languages), multi-audio & DRC format disambiguation, and
//! 2026 client-matrix fallback.

use mh_core::{parse_m3u8, HlsPlaylist};
use mh_types::{
    Chapter, ExtractResult, FormatProvenance, HostServices, HttpRequest, MediaFormat, MediaItem,
    PluginError, PluginResult, SubtitleTrack,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{debug, warn};
use url::Url;

use crate::clients::{InnerTubeClient, PLAYER_CLIENT_MATRIX, WEB};
use crate::json_walk::{
    extract_thumbnails, walk, walk_array, walk_bool, walk_f32, walk_str, walk_text, walk_u64,
};
use crate::po_token::{append_pot_param, PoTokenProvider};

/// Cache key storing the anonymous YouTube `visitorData` session token.
const VISITOR_DATA_CACHE_KEY: &str = "yt:visitor_data:v1";
/// TTL for cached `visitorData` (6 hours).
const VISITOR_DATA_TTL_SECS: u64 = 6 * 60 * 60;

/// Standard YouTube timedtext `tlang` translation languages (used when native
/// clients like `VISIONOS`/`IOS_PRODUCER` omit `translationLanguages` on
/// `isTranslatable: true` caption tracks).
const YOUTUBE_TRANSLATION_LANGUAGES: &[(&str, &str)] = &[
    ("ab", "Abkhazian"),
    ("aa", "Afar"),
    ("af", "Afrikaans"),
    ("ak", "Akan"),
    ("sq", "Albanian"),
    ("am", "Amharic"),
    ("ar", "Arabic"),
    ("hy", "Armenian"),
    ("as", "Assamese"),
    ("ay", "Aymara"),
    ("az", "Azerbaijani"),
    ("bn", "Bangla"),
    ("ba", "Bashkir"),
    ("eu", "Basque"),
    ("be", "Belarusian"),
    ("bho", "Bhojpuri"),
    ("bs", "Bosnian"),
    ("br", "Breton"),
    ("bg", "Bulgarian"),
    ("my", "Burmese"),
    ("ca", "Catalan"),
    ("ceb", "Cebuano"),
    ("zh-Hans", "Chinese (Simplified)"),
    ("zh-Hant", "Chinese (Traditional)"),
    ("co", "Corsican"),
    ("hr", "Croatian"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("dv", "Divehi"),
    ("nl", "Dutch"),
    ("dz", "Dzongkha"),
    ("en", "English"),
    ("eo", "Esperanto"),
    ("et", "Estonian"),
    ("ee", "Ewe"),
    ("fo", "Faroese"),
    ("fj", "Fijian"),
    ("fil", "Filipino"),
    ("fi", "Finnish"),
    ("fr", "French"),
    ("gaa", "Ga"),
    ("gl", "Galician"),
    ("lg", "Ganda"),
    ("ka", "Georgian"),
    ("de", "German"),
    ("el", "Greek"),
    ("gn", "Guarani"),
    ("gu", "Gujarati"),
    ("ht", "Haitian Creole"),
    ("ha", "Hausa"),
    ("haw", "Hawaiian"),
    ("iw", "Hebrew"),
    ("hi", "Hindi"),
    ("hmn", "Hmong"),
    ("hu", "Hungarian"),
    ("is", "Icelandic"),
    ("ig", "Igbo"),
    ("id", "Indonesian"),
    ("iu", "Inuktitut"),
    ("ga", "Irish"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("jv", "Javanese"),
    ("kl", "Kalaallisut"),
    ("kn", "Kannada"),
    ("kk", "Kazakh"),
    ("kha", "Khasi"),
    ("km", "Khmer"),
    ("rw", "Kinyarwanda"),
    ("ko", "Korean"),
    ("kri", "Krio"),
    ("ku", "Kurdish"),
    ("ky", "Kyrgyz"),
    ("lo", "Lao"),
    ("la", "Latin"),
    ("lv", "Latvian"),
    ("ln", "Lingala"),
    ("lt", "Lithuanian"),
    ("lua", "Luba-Lulua"),
    ("luo", "Luo"),
    ("lb", "Luxembourgish"),
    ("mk", "Macedonian"),
    ("mg", "Malagasy"),
    ("ms", "Malay"),
    ("ml", "Malayalam"),
    ("mt", "Maltese"),
    ("gv", "Manx"),
    ("mi", "Māori"),
    ("mr", "Marathi"),
    ("mn", "Mongolian"),
    ("mfe", "Morisyen"),
    ("ne", "Nepali"),
    ("new", "Newari"),
    ("nso", "Northern Sotho"),
    ("no", "Norwegian"),
    ("ny", "Nyanja"),
    ("oc", "Occitan"),
    ("or", "Odia"),
    ("om", "Oromo"),
    ("os", "Ossetic"),
    ("pam", "Pampanga"),
    ("ps", "Pashto"),
    ("fa", "Persian"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("pt-PT", "Portuguese (Portugal)"),
    ("pa", "Punjabi"),
    ("qu", "Quechua"),
    ("ro", "Romanian"),
    ("rn", "Rundi"),
    ("ru", "Russian"),
    ("sm", "Samoan"),
    ("sg", "Sango"),
    ("sa", "Sanskrit"),
    ("gd", "Scottish Gaelic"),
    ("sr", "Serbian"),
    ("crs", "Seselwa Creole French"),
    ("sn", "Shona"),
    ("sd", "Sindhi"),
    ("si", "Sinhala"),
    ("sk", "Slovak"),
    ("sl", "Slovenian"),
    ("so", "Somali"),
    ("st", "Southern Sotho"),
    ("es", "Spanish"),
    ("su", "Sundanese"),
    ("sw", "Swahili"),
    ("ss", "Swati"),
    ("sv", "Swedish"),
    ("tg", "Tajik"),
    ("ta", "Tamil"),
    ("tt", "Tatar"),
    ("te", "Telugu"),
    ("th", "Thai"),
    ("bo", "Tibetan"),
    ("ti", "Tigrinya"),
    ("to", "Tongan"),
    ("ts", "Tsonga"),
    ("tn", "Tswana"),
    ("tum", "Tumbuka"),
    ("tr", "Turkish"),
    ("tk", "Turkmen"),
    ("uk", "Ukrainian"),
    ("ur", "Urdu"),
    ("ug", "Uyghur"),
    ("uz", "Uzbek"),
    ("ve", "Venda"),
    ("vi", "Vietnamese"),
    ("war", "Waray"),
    ("cy", "Welsh"),
    ("fy", "Western Frisian"),
    ("wo", "Wolof"),
    ("xh", "Xhosa"),
    ("yi", "Yiddish"),
    ("yo", "Yoruba"),
    ("zu", "Zulu"),
];

/// Extracts a YouTube video's metadata, playable formats (including expanded HLS
/// variants), subtitles, and chapters by walking the InnerTube client matrix.
pub async fn extract_video(raw_url: &str, host: &dyn HostServices) -> PluginResult<ExtractResult> {
    extract_video_with_po_token(raw_url, host, None).await
}

/// Extracts a YouTube video's metadata, formats, subtitles, and chapters with an optional
/// Proof-of-Origin ([`PoTokenProvider`]) wired into `/youtubei/v1/player` and GVS playback URLs.
pub async fn extract_video_with_po_token(
    raw_url: &str,
    host: &dyn HostServices,
    po_provider: Option<&dyn PoTokenProvider>,
) -> PluginResult<ExtractResult> {
    let video_id = parse_video_id(raw_url)?;
    let mut visitor_data = load_or_bootstrap_visitor_data(host).await;
    let po_token = match po_provider {
        Some(provider) => {
            provider
                .get_po_token(&video_id, visitor_data.as_deref(), host)
                .await
        }
        None => None,
    };
    let mut rebootstrapped = false;
    let mut warnings = Vec::new();
    let mut failure_reasons = Vec::new();
    let mut best_error: Option<PluginError> = None;

    for client in PLAYER_CLIENT_MATRIX {
        debug!(
            video_id = %video_id,
            client = client.name,
            has_visitor_data = visitor_data.is_some(),
            has_po_token = po_token.is_some(),
            "attempting player extraction"
        );
        match fetch_with_client(
            &video_id,
            client,
            visitor_data.as_deref(),
            po_token.as_deref(),
            host,
        )
        .await
        {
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

fn build_player_payload(
    video_id: &str,
    client: &InnerTubeClient,
    visitor_data: Option<&str>,
    po_token: Option<&str>,
) -> Value {
    let mut payload = json!({
        "context": client.build_context_with_visitor(visitor_data),
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
    });
    if let Some(pot) = po_token.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert(
                "serviceIntegrityDimensions".to_string(),
                json!({ "poToken": pot }),
            );
        }
    }
    payload
}

async fn fetch_with_client(
    video_id: &str,
    client: &InnerTubeClient,
    visitor_data: Option<&str>,
    po_token: Option<&str>,
    host: &dyn HostServices,
) -> PluginResult<(MediaItem, Vec<String>, Option<String>)> {
    let payload = build_player_payload(video_id, client, visitor_data, po_token);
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
    if let Some(pot) = po_token.map(str::trim).filter(|s| !s.is_empty()) {
        for fmt in &mut formats {
            if !fmt.is_hls {
                fmt.url = append_pot_param(&fmt.url, pot);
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

    let effective_vd = visitor_data.or(resp_visitor_data.as_deref());

    // Run HLS manifest expansion and `/youtubei/v1/next` chapter extraction concurrently
    // so full chapter coverage (including auto-chapters & non-description chapters) adds
    // ~0 ms wall time on top of HLS expansion.
    let hls_fut = async {
        match hls_manifest_url.as_deref() {
            Some(hls_url) => Some(expand_hls_manifest(hls_url, client, extracted_at, host).await),
            None => None,
        }
    };
    let next_chapters_fut = async {
        if is_live {
            Vec::new()
        } else {
            fetch_next_chapters(video_id, effective_vd, duration_secs, host)
                .await
                .unwrap_or_default()
        }
    };
    let (hls_res, next_chapters) = tokio::join!(hls_fut, next_chapters_fut);

    if let Some(res) = hls_res {
        match res {
            Ok(expanded) if !expanded.is_empty() => {
                formats.retain(|f| !(f.is_hls && f.format_id == "hls"));
                // Deduplicate preserving distinct multi-audio HLS dubs (keyed by id + language + note + is_hls).
                let mut existing_keys: HashSet<(String, Option<String>, Option<String>, bool)> =
                    formats
                        .iter()
                        .map(|f| {
                            (
                                f.format_id.clone(),
                                f.language.clone(),
                                f.provenance.note.clone(),
                                f.is_hls,
                            )
                        })
                        .collect();
                for fmt in expanded {
                    let key = (
                        fmt.format_id.clone(),
                        fmt.language.clone(),
                        fmt.provenance.note.clone(),
                        fmt.is_hls,
                    );
                    if existing_keys.insert(key) {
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

    // Disambiguate colliding `format_id`s (e.g. multi-audio dubbed tracks sharing an itag)
    // using yt-dlp's `-0`, `-1`, ... convention so every stream has a unique selectable ID.
    disambiguate_format_ids(&mut formats);

    let chapters = if !next_chapters.is_empty() {
        next_chapters
    } else {
        description
            .as_deref()
            .map(|desc| parse_chapters_from_description(desc, duration_secs))
            .unwrap_or_default()
    };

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

/// Fetches chapter markers from InnerTube `/youtubei/v1/next` (`macroMarkersListRenderer`
/// engagement panels and player-bar `chapterRenderer` markers).
async fn fetch_next_chapters(
    video_id: &str,
    visitor_data: Option<&str>,
    duration_secs: Option<u64>,
    host: &dyn HostServices,
) -> Option<Vec<Chapter>> {
    let payload = json!({
        "context": WEB.build_context_with_visitor(visitor_data),
        "videoId": video_id,
    });
    let req = WEB
        .post_request_with_visitor("next", &payload, visitor_data)
        .ok()?
        .with_cookies(false)
        .with_timeout_secs(10);
    let resp = host.http(req).await.ok()?;
    if !(200..300).contains(&resp.status) {
        return None;
    }
    let root: Value = resp.json().ok()?;
    let chapters = parse_chapters_from_next(&root, duration_secs);
    if chapters.is_empty() {
        None
    } else {
        Some(chapters)
    }
}

/// Parses chapter markers from a `/youtubei/v1/next` JSON payload.
///
/// Checks both `engagementPanels -> ... -> macroMarkersListRenderer -> contents`
/// (creator chapters and YouTube auto-chapters) and `playerOverlays -> ... -> markersMap`.
pub fn parse_chapters_from_next(root: &Value, duration_secs: Option<u64>) -> Vec<Chapter> {
    // 1. Engagement panels (`macroMarkersListRenderer`).
    if let Some(panels) = walk_array(root, &["engagementPanels"]) {
        for panel in panels {
            let Some(contents) = walk_array(
                panel,
                &[
                    "engagementPanelSectionListRenderer",
                    "content",
                    "macroMarkersListRenderer",
                    "contents",
                ],
            ) else {
                continue;
            };
            let mut raw: Vec<(u64, String)> = Vec::new();
            for entry in contents {
                let Some(item) = entry.get("macroMarkersListItemRenderer") else {
                    continue;
                };
                let title = match walk_text(item, &["title"]) {
                    Some(t) if !t.trim().is_empty() => t.trim().to_string(),
                    _ => continue,
                };
                let start = walk_u64(item, &["onTap", "watchEndpoint", "startTimeSeconds"])
                    .or_else(|| {
                        walk_text(item, &["timeDescription"])
                            .and_then(|s| parse_timestamp_secs(s.trim()))
                    });
                if let Some(secs) = start {
                    raw.push((secs, title));
                }
            }
            let built = finalize_chapters(raw, duration_secs);
            if !built.is_empty() {
                return built;
            }
        }
    }

    // 2. Fallback: player bar `markersMap` (`chapterRenderer`).
    if let Some(markers_map) = walk_array(
        root,
        &[
            "playerOverlays",
            "playerOverlayRenderer",
            "decoratedPlayerBarRenderer",
            "decoratedPlayerBarRenderer",
            "playerBar",
            "multiMarkersPlayerBarRenderer",
            "markersMap",
        ],
    ) {
        for entry in markers_map {
            let Some(chapters_arr) = walk_array(entry, &["value", "chapters"]) else {
                continue;
            };
            let mut raw: Vec<(u64, String)> = Vec::new();
            for ch in chapters_arr {
                let Some(cr) = ch.get("chapterRenderer") else {
                    continue;
                };
                let title = match walk_text(cr, &["title"]) {
                    Some(t) if !t.trim().is_empty() => t.trim().to_string(),
                    _ => continue,
                };
                if let Some(ms) = walk_u64(cr, &["timeRangeStartMillis"]) {
                    raw.push((ms / 1000, title));
                }
            }
            let built = finalize_chapters(raw, duration_secs);
            if !built.is_empty() {
                return built;
            }
        }
    }

    Vec::new()
}

fn finalize_chapters(raw: Vec<(u64, String)>, duration_secs: Option<u64>) -> Vec<Chapter> {
    let mut deduped: Vec<(u64, String)> = Vec::new();
    for (secs, title) in raw {
        if let Some(dur) = duration_secs {
            if secs >= dur {
                continue;
            }
        }
        if let Some((last_secs, _)) = deduped.last() {
            if secs <= *last_secs {
                continue;
            }
        }
        deduped.push((secs, title));
    }
    if deduped.is_empty() {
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
        let is_drc = track.group_id.to_ascii_lowercase().contains("drc")
            || track.name.to_ascii_lowercase().contains("drc")
            || track_url.contains("/drc/1");
        let base_id =
            extract_itag_from_url(track_url).unwrap_or_else(|| format!("hls-audio-{idx}"));
        let format_id = if is_drc && !base_id.ends_with("-drc") {
            format!("{base_id}-drc")
        } else {
            base_id.clone()
        };
        let audio_codec = infer_hls_audio_codec(&base_id);
        let note = if track.name.is_empty() {
            "hls_audio".to_string()
        } else {
            format!("hls_audio:{}", track.name)
        };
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
            language: track.language.clone(),
            audio_track_id: if track.group_id.is_empty() {
                None
            } else {
                Some(track.group_id.clone())
            },
            is_default_audio: track.is_default,
            is_drc,
            send_cookies: client.supports_cookies,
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
            language: None,
            audio_track_id: None,
            is_default_audio: false,
            is_drc: false,
            send_cookies: client.supports_cookies,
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

/// Extracts manual, auto-generated (ASR), and auto-translated (`tlang`) subtitle tracks
/// from `captions.playerCaptionsTracklistRenderer`.
pub fn parse_subtitles(root: &Value) -> Vec<SubtitleTrack> {
    let Some(renderer) = walk(root, &["captions", "playerCaptionsTracklistRenderer"]) else {
        return Vec::new();
    };
    let Some(tracks) = walk_array(renderer, &["captionTracks"]) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut seen_auto_langs: HashSet<String> = HashSet::new();
    let mut translatable_asr_url: Option<String> = None;
    let mut translatable_manual_url: Option<String> = None;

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
        let is_translatable = walk_bool(track, &["isTranslatable"]).unwrap_or(false);

        if is_auto {
            seen_auto_langs.insert(lang.to_ascii_lowercase());
            if is_translatable && translatable_asr_url.is_none() {
                translatable_asr_url = Some(url.clone());
            }
        } else if is_translatable && translatable_manual_url.is_none() {
            translatable_manual_url = Some(url.clone());
        }

        out.push(SubtitleTrack {
            lang: lang.to_string(),
            name,
            url,
            is_auto,
            ext: "vtt".to_string(),
        });
    }

    // Expand translatable caption tracks into auto-translated (`&tlang=<code>`) entries.
    // Native clients (VISIONOS / IOS_PRODUCER) omit `translationLanguages`, so fall back to
    // YouTube's standard timedtext translation table when `isTranslatable: true`.
    if let Some(source_url) = translatable_asr_url.or(translatable_manual_url) {
        let mut translation_langs: Vec<(String, String)> = Vec::new();
        if let Some(tlangs) = walk_array(renderer, &["translationLanguages"]) {
            for tl in tlangs {
                if let Some(code) = walk_str(tl, &["languageCode"]) {
                    let label =
                        walk_text(tl, &["languageName"]).unwrap_or_else(|| code.to_string());
                    translation_langs.push((code.to_string(), label));
                }
            }
        }
        if translation_langs.is_empty() {
            translation_langs = YOUTUBE_TRANSLATION_LANGUAGES
                .iter()
                .map(|(c, n)| ((*c).to_string(), (*n).to_string()))
                .collect();
        }
        for (code, label) in translation_langs {
            let key = code.to_ascii_lowercase();
            if seen_auto_langs.insert(key) {
                out.push(SubtitleTrack {
                    lang: code.clone(),
                    name: format!("{label} (auto-translated)"),
                    url: append_query_param(&source_url, "tlang", &code),
                    is_auto: true,
                    ext: "vtt".to_string(),
                });
            }
        }
    }

    out
}

fn append_query_param(raw_url: &str, key: &str, value: &str) -> String {
    if raw_url.contains('?') {
        format!("{raw_url}&{key}={value}")
    } else {
        format!("{raw_url}?{key}={value}")
    }
}

/// Parses timed chapter markers from a YouTube video description.
///
/// Recognizes lines with `MM:SS` or `H:MM:SS` timestamps (including leading emojis,
/// bullets, or parentheses such as `⌨️ (0:00:00) Introduction` and `01:23 - Verse 1`)
/// in ascending order.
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

    if raw_chapters.len() < 2 {
        return Vec::new();
    }
    if raw_chapters[0].0 > 300 {
        return Vec::new();
    }
    let chapters = finalize_chapters(raw_chapters, duration_secs);
    if chapters.len() < 2 {
        Vec::new()
    } else {
        chapters
    }
}

fn parse_chapter_line(line: &str) -> Option<(u64, String)> {
    // Scan past leading bullets, brackets, emojis, and non-alphanumeric prefixes
    // to locate the first ASCII digit starting a timestamp token (e.g. `⌨️ (0:00:00) Intro`).
    let digit_pos = line.char_indices().find_map(|(idx, ch)| {
        if ch.is_ascii_digit() {
            Some(idx)
        } else if ch.is_ascii_alphabetic() {
            // Stop scanning if normal words precede any timestamp.
            None
        } else {
            None
        }
    });
    // Reject lines starting with regular ASCII words before the timestamp unless
    // only punctuation/symbols/emojis/whitespace precede the first digit.
    let start_idx = digit_pos?;
    let prefix = &line[..start_idx];
    if prefix.chars().any(|c| c.is_ascii_alphanumeric()) {
        return None;
    }

    let from_digit = &line[start_idx..];
    let token = from_digit
        .split(|c: char| {
            c.is_whitespace() || c == ')' || c == ']' || c == '-' || c == '–' || c == '—'
        })
        .next()?;
    let secs = parse_timestamp_secs(token)?;
    let rest = from_digit.get(token.len()..)?.trim();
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
            language: None,
            audio_track_id: None,
            is_default_audio: false,
            is_drc: false,
            send_cookies: client.supports_cookies,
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
    let has_video = !is_audio_mime && (video_codec.is_some() || height.is_some());
    let has_audio = is_audio_mime
        || audio_codec.is_some()
        || audio_channels.is_some()
        || audio_sample_rate.is_some();
    let mut headers = BTreeMap::new();
    headers.insert("user-agent".to_string(), client.user_agent.to_string());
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
        has_video,
        has_audio,
        is_hls: false,
        language,
        audio_track_id,
        is_default_audio,
        is_drc,
        send_cookies: client.supports_cookies,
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

        let picked2 = pick_higher_precedence_error(Some(bot2), auth);
        assert!(matches!(picked2, PluginError::PoTokenRequired { .. }));
    }

    #[test]
    fn extracts_manual_asr_and_synthesized_tlang_subtitles() {
        let payload = json!({
            "captions": {
                "playerCaptionsTracklistRenderer": {
                    "captionTracks": [
                        {
                            "baseUrl": "https://www.youtube.com/api/timedtext?v=abc&lang=en",
                            "name": { "simpleText": "English" },
                            "vssId": ".en",
                            "languageCode": "en",
                            "isTranslatable": true
                        },
                        {
                            "baseUrl": "https://www.youtube.com/api/timedtext?v=abc&lang=en&kind=asr",
                            "name": { "runs": [{ "text": "English (auto-generated)" }] },
                            "vssId": "a.en",
                            "languageCode": "en",
                            "kind": "asr",
                            "isTranslatable": true
                        }
                    ]
                }
            }
        });
        let subs = parse_subtitles(&payload);
        assert!(
            subs.len() > 150,
            "expected ~155+ tracks, got {}",
            subs.len()
        );
        assert_eq!(subs[0].lang, "en");
        assert!(!subs[0].is_auto);
        let ar_trans = subs.iter().find(|s| s.lang == "ar" && s.is_auto);
        assert!(ar_trans.is_some());
        if let Some(ar) = ar_trans {
            assert!(ar.url.contains("&tlang=ar"));
        }
    }

    #[test]
    fn extracts_chapters_from_description_including_emoji_prefixes() {
        let desc = "Learn Python!\n⌨️ (0:00:00) Introduction\n⭐️ (0:01:45) Installing Python\n(0:05:10) Variables\n";
        let chapters = parse_chapters_from_description(desc, Some(600));
        assert_eq!(chapters.len(), 3);
        assert_eq!(chapters[0].title, "Introduction");
        assert_eq!(chapters[0].start_secs, 0);
        assert_eq!(chapters[0].end_secs, Some(105));
        assert_eq!(chapters[1].title, "Installing Python");
        assert_eq!(chapters[1].start_secs, 105);
        assert_eq!(chapters[2].title, "Variables");
        assert_eq!(chapters[2].start_secs, 310);
        assert_eq!(chapters[2].end_secs, Some(600));
    }

    #[test]
    fn parses_next_macro_markers_chapters() {
        let next_payload = json!({
            "engagementPanels": [
                {
                    "engagementPanelSectionListRenderer": {
                        "content": {
                            "macroMarkersListRenderer": {
                                "contents": [
                                    {
                                        "macroMarkersListItemRenderer": {
                                            "title": { "simpleText": "Intro" },
                                            "timeDescription": { "simpleText": "0:00" },
                                            "onTap": { "watchEndpoint": { "startTimeSeconds": 0 } }
                                        }
                                    },
                                    {
                                        "macroMarkersListItemRenderer": {
                                            "title": { "simpleText": "Main Challenge" },
                                            "timeDescription": { "simpleText": "2:15" }
                                        }
                                    }
                                ]
                            }
                        }
                    }
                }
            ]
        });
        let chapters = parse_chapters_from_next(&next_payload, Some(300));
        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters[0].title, "Intro");
        assert_eq!(chapters[0].start_secs, 0);
        assert_eq!(chapters[0].end_secs, Some(135));
        assert_eq!(chapters[1].title, "Main Challenge");
        assert_eq!(chapters[1].start_secs, 135);
        assert_eq!(chapters[1].end_secs, Some(300));
    }

    #[test]
    fn disambiguates_multi_audio_and_drc_format_ids() -> Result<(), Box<dyn std::error::Error>> {
        let payload = json!({
            "playabilityStatus": { "status": "OK" },
            "streamingData": {
                "adaptiveFormats": [
                    {
                        "itag": 251,
                        "url": "https://cdn.example.com/en",
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "bitrate": 160000,
                        "audioTrack": { "id": "en.4", "audioIsDefault": true }
                    },
                    {
                        "itag": 251,
                        "url": "https://cdn.example.com/es",
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "bitrate": 160000,
                        "audioTrack": { "id": "es-US.4", "audioIsDefault": false }
                    },
                    {
                        "itag": 251,
                        "url": "https://cdn.example.com/en-drc",
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "bitrate": 160000,
                        "isDrc": true,
                        "audioTrack": { "id": "en.4", "audioIsDefault": true }
                    }
                ]
            }
        });
        let (mut formats, _, _) = parse_formats(&payload, &VISIONOS, 1_700_000_000)?;
        disambiguate_format_ids(&mut formats);
        assert_eq!(formats.len(), 3);
        assert_eq!(formats[0].format_id, "251-0");
        assert_eq!(formats[0].language.as_deref(), Some("en"));
        assert!(formats[0].is_default_audio);
        assert!(!formats[0].send_cookies);
        assert_eq!(formats[1].format_id, "251-1");
        assert_eq!(formats[1].language.as_deref(), Some("es-US"));
        assert!(!formats[1].is_default_audio);
        assert_eq!(formats[2].format_id, "251-drc");
        assert!(formats[2].is_drc);
        Ok(())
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

    #[test]
    fn builds_player_payload_with_service_integrity_po_token() {
        let with_pot = build_player_payload("dQw4w9WgXcQ", &WEB, Some("vd_1"), Some("pot_xyz"));
        assert_eq!(
            walk_str(&with_pot, &["serviceIntegrityDimensions", "poToken"]),
            Some("pot_xyz")
        );
        let without_pot = build_player_payload("dQw4w9WgXcQ", &WEB, None, None);
        assert!(without_pot.get("serviceIntegrityDimensions").is_none());
    }
}
