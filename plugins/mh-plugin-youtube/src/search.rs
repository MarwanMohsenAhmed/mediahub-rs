//! InnerTube `/youtubei/v1/search` implementation with continuation support.

use crate::clients::{LocaleConfig, WEB};
use crate::json_walk::{
    extract_continuation_token, extract_thumbnails, walk, walk_array, walk_str, walk_text,
};
use mh_types::{FeedPage, HostServices, MediaCard, MediaCardKind, PluginError, PluginResult};
use serde_json::{json, Value};

const VISITOR_DATA_CACHE_KEY: &str = "yt:visitor_data:v1";

/// Searches YouTube via InnerTube using default locale (`hl = "en"`) and returns a paginated [`FeedPage`].
pub async fn search_youtube(
    query: &str,
    continuation: Option<&str>,
    host: &dyn HostServices,
) -> PluginResult<FeedPage> {
    search_youtube_with_locale(query, continuation, host, &LocaleConfig::default()).await
}

/// Searches YouTube via InnerTube with explicit [`LocaleConfig`] (`hl`/`gl`).
pub async fn search_youtube_with_locale(
    query: &str,
    continuation: Option<&str>,
    host: &dyn HostServices,
    locale: &LocaleConfig,
) -> PluginResult<FeedPage> {
    let visitor_data = host
        .cache_get(VISITOR_DATA_CACHE_KEY)
        .await
        .ok()
        .flatten()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut payload = json!({
        "context": WEB.build_context_with_locale(visitor_data.as_deref(), locale),
    });
    if let Some(token) = continuation {
        payload["continuation"] = json!(token);
    } else {
        payload["query"] = json!(query);
    }
    let req = WEB.post_request_with_locale("search", &payload, visitor_data.as_deref(), locale)?;
    let resp = host.http(req).await?;
    if !(200..300).contains(&resp.status) {
        return Err(PluginError::Network {
            message: format!("InnerTube search returned HTTP {}", resp.status),
            status: Some(resp.status),
            retryable: resp.status >= 500 || resp.status == 429,
        });
    }
    let root: Value = resp.json()?;
    Ok(parse_search_response(&root, Some(query.to_string())))
}

/// Parses an InnerTube search JSON payload into a [`FeedPage`].
pub fn parse_search_response(root: &Value, title: Option<String>) -> FeedPage {
    let mut items = Vec::new();
    let mut next_continuation = None;
    // Initial search page path
    if let Some(sections) = walk_array(
        root,
        &[
            "contents",
            "twoColumnSearchResultsRenderer",
            "primaryContents",
            "sectionListRenderer",
            "contents",
        ],
    ) {
        collect_section_items(sections, &mut items, &mut next_continuation);
    }
    // Continuation page path
    if let Some(commands) = walk_array(root, &["onResponseReceivedCommands"]) {
        for cmd in commands {
            if let Some(cont_items) =
                walk_array(cmd, &["appendContinuationItemsAction", "continuationItems"])
            {
                collect_section_items(cont_items, &mut items, &mut next_continuation);
            }
        }
    }
    FeedPage {
        title,
        items,
        continuation: next_continuation,
    }
}

fn collect_section_items(
    sections: &[Value],
    out: &mut Vec<MediaCard>,
    next_continuation: &mut Option<String>,
) {
    for section in sections {
        if next_continuation.is_none() {
            if let Some(tok) = extract_continuation_token(section) {
                *next_continuation = Some(tok);
            }
        }
        if let Some(contents) = walk_array(section, &["itemSectionRenderer", "contents"]) {
            for entry in contents {
                if let Some(card) = parse_renderer_card(entry) {
                    out.push(card);
                }
            }
        } else if let Some(card) = parse_renderer_card(section) {
            out.push(card);
        }
    }
}

/// Defensively converts a `lockupViewModel`, `videoRenderer`, `channelRenderer`, or `playlistRenderer`.
pub fn parse_renderer_card(entry: &Value) -> Option<MediaCard> {
    // Modern lockupViewModel (videos, playlists, podcasts, or channels in 2025+ InnerTube).
    if let Some(l) = entry.get("lockupViewModel") {
        let id = walk_str(l, &["contentId"])?.to_string();
        let title = walk_str(
            l,
            &["metadata", "lockupMetadataViewModel", "title", "content"],
        )
        .unwrap_or(&id)
        .to_string();
        let content_type = walk_str(l, &["contentType"]).unwrap_or("");
        let has_collection_thumb =
            walk(l, &["contentImage", "collectionThumbnailViewModel"]).is_some();
        let is_playlist = matches!(
            content_type,
            "LOCKUP_CONTENT_TYPE_PLAYLIST" | "LOCKUP_CONTENT_TYPE_PODCAST"
        ) || has_collection_thumb
            || id.starts_with("PL")
            || id.starts_with("OLAK")
            || id.starts_with("RD");
        let is_channel = content_type == "LOCKUP_CONTENT_TYPE_CHANNEL"
            || (id.starts_with("UC") && id.len() >= 20);

        let (kind, url) = if is_channel {
            (
                MediaCardKind::Channel,
                format!("https://www.youtube.com/channel/{id}"),
            )
        } else if is_playlist {
            (
                MediaCardKind::Playlist,
                format!("https://www.youtube.com/playlist?list={id}"),
            )
        } else {
            (
                MediaCardKind::Video,
                format!("https://www.youtube.com/watch?v={id}"),
            )
        };

        let thumbnails = walk(
            l,
            &["contentImage", "thumbnailViewModel", "image", "sources"],
        )
        .or_else(|| {
            walk(
                l,
                &[
                    "contentImage",
                    "collectionThumbnailViewModel",
                    "primaryThumbnail",
                    "thumbnailViewModel",
                    "image",
                    "sources",
                ],
            )
        })
        .and_then(|sources| sources.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|src| {
                    Some(mh_types::Thumbnail {
                        url: src.get("url")?.as_str()?.to_string(),
                        width: src.get("width").and_then(Value::as_u64).map(|n| n as u32),
                        height: src.get("height").and_then(Value::as_u64).map(|n| n as u32),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
        return Some(MediaCard {
            url,
            id,
            plugin_id: "youtube".to_string(),
            kind,
            title,
            subtitle: None,
            channel_name: None,
            duration_text: None,
            view_count_text: None,
            thumbnails,
        });
    }
    if let Some(v) = entry.get("videoRenderer") {
        let id = walk_str(v, &["videoId"])?.to_string();
        let title = walk_text(v, &["title"]).unwrap_or_else(|| id.clone());
        let channel_name =
            walk_text(v, &["ownerText"]).or_else(|| walk_text(v, &["longBylineText"]));
        let duration_text = walk_text(v, &["lengthText"]);
        let view_count_text =
            walk_text(v, &["shortViewCountText"]).or_else(|| walk_text(v, &["viewCountText"]));
        let subtitle = walk_text(v, &["publishedTimeText"]);
        let thumbnails = walk(v, &["thumbnail"])
            .map(extract_thumbnails)
            .unwrap_or_default();
        let is_live = duration_text.is_none()
            && walk_array(v, &["badges"]).unwrap_or(&[]).iter().any(|b| {
                walk_str(b, &["metadataBadgeRenderer", "style"])
                    == Some("BADGE_STYLE_TYPE_LIVE_NOW")
            });
        return Some(MediaCard {
            url: format!("https://www.youtube.com/watch?v={id}"),
            id,
            plugin_id: "youtube".to_string(),
            kind: if is_live {
                MediaCardKind::Live
            } else {
                MediaCardKind::Video
            },
            title,
            subtitle,
            channel_name,
            duration_text,
            view_count_text,
            thumbnails,
        });
    }
    if let Some(c) = entry.get("channelRenderer") {
        let id = walk_str(c, &["channelId"])?.to_string();
        let title = walk_text(c, &["title"]).unwrap_or_else(|| id.clone());
        let subtitle =
            walk_text(c, &["subscriberCountText"]).or_else(|| walk_text(c, &["videoCountText"]));
        let thumbnails = walk(c, &["thumbnail"])
            .map(extract_thumbnails)
            .unwrap_or_default();
        return Some(MediaCard {
            url: format!("https://www.youtube.com/channel/{id}"),
            id,
            plugin_id: "youtube".to_string(),
            kind: MediaCardKind::Channel,
            title,
            subtitle,
            channel_name: None,
            duration_text: None,
            view_count_text: None,
            thumbnails,
        });
    }

    if let Some(p) = entry.get("playlistRenderer") {
        let id = walk_str(p, &["playlistId"])?.to_string();
        let title = walk_text(p, &["title"]).unwrap_or_else(|| id.clone());
        let channel_name =
            walk_text(p, &["shortBylineText"]).or_else(|| walk_text(p, &["longBylineText"]));
        let subtitle = walk_str(p, &["videoCount"]).map(|c| format!("{c} videos"));
        let thumbnails = walk(p, &["thumbnails", "0"])
            .map(extract_thumbnails)
            .unwrap_or_default();
        return Some(MediaCard {
            url: format!("https://www.youtube.com/playlist?list={id}"),
            id,
            plugin_id: "youtube".to_string(),
            kind: MediaCardKind::Playlist,
            title,
            subtitle,
            channel_name,
            duration_text: None,
            view_count_text: None,
            thumbnails,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_lockup_view_model_playlist_channel_and_video() {
        let pl = json!({
            "lockupViewModel": {
                "contentId": "PL1234567890abcdef",
                "contentType": "LOCKUP_CONTENT_TYPE_PLAYLIST",
                "metadata": { "lockupMetadataViewModel": { "title": { "content": "My Mix" } } }
            }
        });
        let card = parse_renderer_card(&pl);
        assert!(card.is_some());
        if let Some(c) = card {
            assert_eq!(c.kind, MediaCardKind::Playlist);
            assert_eq!(
                c.url,
                "https://www.youtube.com/playlist?list=PL1234567890abcdef"
            );
        }

        let ch = json!({
            "lockupViewModel": {
                "contentId": "UC1234567890123456789012",
                "contentType": "LOCKUP_CONTENT_TYPE_CHANNEL",
                "metadata": { "lockupMetadataViewModel": { "title": { "content": "Creator" } } }
            }
        });
        let card2 = parse_renderer_card(&ch);
        assert!(card2.is_some());
        if let Some(c) = card2 {
            assert_eq!(c.kind, MediaCardKind::Channel);
            assert_eq!(
                c.url,
                "https://www.youtube.com/channel/UC1234567890123456789012"
            );
        }
    }
}
