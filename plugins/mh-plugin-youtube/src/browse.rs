//! InnerTube `/youtubei/v1/browse` support for channels and playlists with
//! continuation pagination.
//!
//! Reconstructed during Phase 0 assembly from the Neon design after PDF
//! extraction interleaved this file with neighbouring code blocks.

use mh_types::{FeedPage, HostServices, MediaCard, MediaCardKind, PluginError, PluginResult};
use serde_json::{json, Value};
use url::Url;

use crate::clients::{LocaleConfig, WEB};
use crate::json_walk::{
    extract_continuation_token, extract_thumbnails, walk, walk_array, walk_str, walk_text,
};
use crate::search::parse_renderer_card;

/// Browses a YouTube channel or playlist URL/ID using default locale (`hl = "en"`).
pub async fn browse_youtube(
    url_or_id: &str,
    continuation: Option<&str>,
    host: &dyn HostServices,
) -> PluginResult<FeedPage> {
    browse_youtube_with_locale(url_or_id, continuation, host, &LocaleConfig::default()).await
}

/// Browses a YouTube channel or playlist URL/ID with explicit [`LocaleConfig`] (`hl`/`gl`).
pub async fn browse_youtube_with_locale(
    url_or_id: &str,
    continuation: Option<&str>,
    host: &dyn HostServices,
    locale: &LocaleConfig,
) -> PluginResult<FeedPage> {
    let payload = if let Some(token) = continuation {
        json!({
            "context": WEB.build_context_with_locale(None, locale),
            "continuation": token,
        })
    } else {
        let (browse_id, params) = resolve_browse_target(url_or_id, host).await?;
        let mut body = json!({
            "context": WEB.build_context_with_locale(None, locale),
            "browseId": browse_id,
        });
        if let Some(p) = params {
            body["params"] = json!(p);
        }
        body
    };
    let req = WEB.post_request_with_locale("browse", &payload, None, locale)?;
    let resp = host.http(req).await?;
    if !(200..300).contains(&resp.status) {
        return Err(PluginError::Network {
            message: format!("InnerTube browse returned HTTP {}", resp.status),
            status: Some(resp.status),
            retryable: resp.status >= 500 || resp.status == 429,
        });
    }
    let root: Value = resp.json()?;
    Ok(parse_browse_response(&root))
}

async fn resolve_browse_target(
    url_or_id: &str,
    host: &dyn HostServices,
) -> PluginResult<(String, Option<String>)> {
    let trimmed = url_or_id.trim();
    if trimmed.starts_with("UC") && !trimmed.contains('/') {
        return Ok((trimmed.to_string(), None));
    }
    if trimmed.starts_with("VL") && !trimmed.contains('/') {
        return Ok((trimmed.to_string(), None));
    }
    if (trimmed.starts_with("PL") || trimmed.starts_with("UU") || trimmed.starts_with("OL"))
        && !trimmed.contains('/')
    {
        return Ok((format!("VL{trimmed}"), None));
    }
    let parsed =
        Url::parse(trimmed).map_err(|err| PluginError::InvalidUrl(format!("{trimmed}: {err}")))?;
    for (k, v) in parsed.query_pairs() {
        if k == "list" && !v.is_empty() {
            let browse_id = if v.starts_with("VL") {
                v.into_owned()
            } else {
                format!("VL{v}")
            };
            return Ok((browse_id, None));
        }
    }
    if let Some(segments) = parsed.path_segments() {
        let segs: Vec<&str> = segments.filter(|s| !s.is_empty()).collect();
        if segs.len() >= 2 && segs[0] == "channel" {
            return Ok((segs[1].to_string(), None));
        }
    }
    // Fallback for /@handle, /c/..., /user/... via navigation/resolve_url.
    let resolve_payload = json!({
        "context": WEB.build_context(),
        "url": trimmed,
    });
    let req = WEB.post_request("navigation/resolve_url", &resolve_payload)?;
    let resp = host.http(req).await?;
    if !(200..300).contains(&resp.status) {
        return Err(PluginError::Network {
            message: format!("InnerTube resolve_url returned HTTP {}", resp.status),
            status: Some(resp.status),
            retryable: resp.status >= 500 || resp.status == 429,
        });
    }
    let root: Value = resp.json()?;
    let browse_id = walk_str(&root, &["endpoint", "browseEndpoint", "browseId"])
        .ok_or_else(|| {
            PluginError::NotFound(format!(
                "could not resolve YouTube browse target: {trimmed}"
            ))
        })?
        .to_string();
    let params = walk_str(&root, &["endpoint", "browseEndpoint", "params"]).map(str::to_string);
    Ok((browse_id, params))
}

/// Defensively extracts video cards and continuation tokens from a browse response.
pub fn parse_browse_response(root: &Value) -> FeedPage {
    let title = walk_str(root, &["metadata", "channelMetadataRenderer", "title"])
        .or_else(|| walk_str(root, &["metadata", "playlistMetadataRenderer", "title"]))
        .map(str::to_string);
    let mut items = Vec::new();
    let mut continuation = None;

    // 1. Continuation responses.
    if let Some(actions) = walk_array(root, &["onResponseReceivedActions"]) {
        for action in actions {
            if let Some(cont_items) = walk_array(
                action,
                &["appendContinuationItemsAction", "continuationItems"],
            ) {
                collect_browse_items(cont_items, &mut items, &mut continuation);
            }
        }
    }

    // 2. Tabs (channels and playlists).
    if let Some(tabs) = walk_array(
        root,
        &["contents", "twoColumnBrowseResultsRenderer", "tabs"],
    ) {
        for tab in tabs {
            let Some(tab_content) = walk(tab, &["tabRenderer", "content"]) else {
                continue;
            };
            if let Some(grid_items) = walk_array(tab_content, &["richGridRenderer", "contents"]) {
                collect_browse_items(grid_items, &mut items, &mut continuation);
            }
            if let Some(sections) = walk_array(tab_content, &["sectionListRenderer", "contents"]) {
                for section in sections {
                    if let Some(section_items) =
                        walk_array(section, &["itemSectionRenderer", "contents"])
                    {
                        for sub in section_items {
                            if let Some(pl_videos) =
                                walk_array(sub, &["playlistVideoListRenderer", "contents"])
                            {
                                collect_browse_items(pl_videos, &mut items, &mut continuation);
                            }
                            if let Some(grid_items) = walk_array(sub, &["gridRenderer", "items"]) {
                                collect_browse_items(grid_items, &mut items, &mut continuation);
                            }
                            if let Some(card) = parse_renderer_card(sub) {
                                items.push(card);
                            }
                        }
                    }
                }
            }
        }
    }

    FeedPage {
        title,
        items,
        continuation,
    }
}

fn collect_browse_items(
    entries: &[Value],
    out: &mut Vec<MediaCard>,
    continuation: &mut Option<String>,
) {
    for entry in entries {
        if continuation.is_none() {
            if let Some(tok) = extract_continuation_token(entry) {
                *continuation = Some(tok);
            }
        }
        if let Some(content) = walk(entry, &["richItemRenderer", "content"]) {
            if let Some(card) = parse_renderer_card(content) {
                out.push(card);
                continue;
            }
        }
        if let Some(pv) = entry.get("playlistVideoRenderer") {
            if let Some(card) = parse_playlist_video(pv) {
                out.push(card);
                continue;
            }
        }
        if let Some(gv) = entry.get("gridVideoRenderer") {
            if let Some(card) = parse_grid_video(gv) {
                out.push(card);
                continue;
            }
        }
        if let Some(card) = parse_renderer_card(entry) {
            out.push(card);
        }
    }
}

fn parse_playlist_video(pv: &Value) -> Option<MediaCard> {
    let id = walk_str(pv, &["videoId"])?.to_string();
    let title = walk_text(pv, &["title"]).unwrap_or_else(|| id.clone());
    let channel_name = walk_text(pv, &["shortBylineText"]);
    let duration_text = walk_text(pv, &["lengthText"]);
    let thumbnails = walk(pv, &["thumbnail"])
        .map(extract_thumbnails)
        .unwrap_or_default();
    Some(MediaCard {
        url: format!("https://www.youtube.com/watch?v={id}"),
        id,
        plugin_id: "youtube".to_string(),
        kind: MediaCardKind::Video,
        title,
        subtitle: None,
        channel_name,
        duration_text,
        view_count_text: None,
        thumbnails,
    })
}

fn parse_grid_video(gv: &Value) -> Option<MediaCard> {
    let id = walk_str(gv, &["videoId"])?.to_string();
    let title = walk_text(gv, &["title"]).unwrap_or_else(|| id.clone());
    let view_count_text = walk_text(gv, &["shortViewCountText"]);
    let subtitle = walk_text(gv, &["publishedTimeText"]);
    let thumbnails = walk(gv, &["thumbnail"])
        .map(extract_thumbnails)
        .unwrap_or_default();
    Some(MediaCard {
        url: format!("https://www.youtube.com/watch?v={id}"),
        id,
        plugin_id: "youtube".to_string(),
        kind: MediaCardKind::Video,
        title,
        subtitle,
        channel_name: None,
        duration_text: None,
        view_count_text,
        thumbnails,
    })
}
