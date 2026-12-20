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
    let options = SearchOptions {
        continuation: continuation.map(str::to_string),
        ..SearchOptions::default()
    };
    search_youtube_with_options(query, &options, locale, host).await
}

/// Sort order for search results (maps to the InnerTube `params` sort field).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchSort {
    /// Relevance (default; no sort bytes emitted).
    #[default]
    Relevance,
    /// Newest uploads first.
    UploadDate,
    /// Most viewed first.
    ViewCount,
    /// Highest rated first.
    Rating,
}

impl SearchSort {
    /// Parses a CLI/API sort name.
    pub fn parse(input: &str) -> PluginResult<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "" | "relevance" | "relevance-based" => Ok(Self::Relevance),
            "date" | "upload_date" | "upload-date" | "newest" => Ok(Self::UploadDate),
            "views" | "view_count" | "view-count" => Ok(Self::ViewCount),
            "rating" => Ok(Self::Rating),
            other => Err(PluginError::Other(format!(
                "invalid search sort '{other}' (expected: relevance, date, views, rating)"
            ))),
        }
    }
}

/// Upload-date filter for search results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UploadDateFilter {
    #[default]
    Any,
    LastHour,
    Today,
    ThisWeek,
    ThisMonth,
    ThisYear,
}

impl UploadDateFilter {
    /// Parses a CLI/API upload-date filter name.
    pub fn parse(input: &str) -> PluginResult<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "" | "any" => Ok(Self::Any),
            "hour" | "last-hour" | "last_hour" => Ok(Self::LastHour),
            "today" | "day" => Ok(Self::Today),
            "week" | "this-week" | "this_week" => Ok(Self::ThisWeek),
            "month" | "this-month" | "this_month" => Ok(Self::ThisMonth),
            "year" | "this-year" | "this_year" => Ok(Self::ThisYear),
            other => Err(PluginError::Other(format!(
                "invalid upload-date filter '{other}' (expected: any, hour, today, week, month, year)"
            ))),
        }
    }
}

/// Duration filter for search results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DurationFilter {
    #[default]
    Any,
    /// Under 4 minutes.
    Short,
    /// 4 to 20 minutes.
    Medium,
    /// Over 20 minutes.
    Long,
}

impl DurationFilter {
    /// Parses a CLI/API duration filter name.
    pub fn parse(input: &str) -> PluginResult<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "" | "any" => Ok(Self::Any),
            "short" => Ok(Self::Short),
            "medium" | "mid" => Ok(Self::Medium),
            "long" => Ok(Self::Long),
            other => Err(PluginError::Other(format!(
                "invalid duration filter '{other}' (expected: any, short, medium, long)"
            ))),
        }
    }
}

/// Result kind filter for search results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KindFilter {
    #[default]
    Any,
    Video,
    Channel,
    Playlist,
    Movie,
}

impl KindFilter {
    /// Parses a CLI/API type filter name.
    pub fn parse(input: &str) -> PluginResult<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "" | "any" => Ok(Self::Any),
            "video" | "videos" => Ok(Self::Video),
            "channel" | "channels" => Ok(Self::Channel),
            "playlist" | "playlists" => Ok(Self::Playlist),
            "movie" | "movies" => Ok(Self::Movie),
            other => Err(PluginError::Other(format!(
                "invalid search type '{other}' (expected: any, video, channel, playlist, movie)"
            ))),
        }
    }
}

/// Optional feature filters (protobuf field numbers inside the filter submessage).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchFeature {
    Hd,
    Subtitles,
    CreativeCommons,
    Live,
    Purchased,
    FourK,
    Video360,
    Vr180,
    ThreeD,
    Hdr,
    Location,
}

impl SearchFeature {
    /// Parses a comma-separated feature list.
    pub fn parse_list(input: &str) -> PluginResult<Vec<Self>> {
        let mut out = Vec::new();
        for token in input.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let feature = match token.to_ascii_lowercase().as_str() {
                "hd" => Self::Hd,
                "subtitles" | "cc" => Self::Subtitles,
                "creative-commons" | "creative_commons" | "creativecommons" => {
                    Self::CreativeCommons
                }
                "live" => Self::Live,
                "purchased" => Self::Purchased,
                "4k" => Self::FourK,
                "360" => Self::Video360,
                "vr180" | "vr" => Self::Vr180,
                "3d" => Self::ThreeD,
                "hdr" => Self::Hdr,
                "location" => Self::Location,
                other => {
                    return Err(PluginError::Other(format!(
                        "invalid search feature '{other}' (expected: hd, subtitles, cc, live, purchased, 4k, 360, vr180, 3d, hdr, location)"
                    )))
                }
            };
            if !out.contains(&feature) {
                out.push(feature);
            }
        }
        Ok(out)
    }

    fn proto_field(self) -> u32 {
        match self {
            Self::Hd => 4,
            Self::Subtitles => 5,
            Self::CreativeCommons => 6,
            Self::Video360 => 7,
            Self::Vr180 => 8,
            Self::ThreeD => 9,
            Self::Hdr => 10,
            Self::Location => 11,
            Self::Purchased => 12,
            Self::FourK => 14,
            Self::Live => 15,
        }
    }
}

/// Combined search filters and sort order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchFilters {
    pub upload_date: UploadDateFilter,
    pub duration: DurationFilter,
    pub kind: KindFilter,
    pub features: Vec<SearchFeature>,
}

impl SearchFilters {
    /// Returns `true` when no filters are active.
    pub fn is_empty(&self) -> bool {
        self.upload_date == UploadDateFilter::Any
            && self.duration == DurationFilter::Any
            && self.kind == KindFilter::Any
            && self.features.is_empty()
    }
}

/// Options for [`search_youtube_with_options`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchOptions {
    pub sort: SearchSort,
    pub filters: SearchFilters,
    /// Maximum number of deduplicated cards to return. `None` returns a single page.
    pub limit: Option<usize>,
    /// Continuation token from a previous page to start from.
    pub continuation: Option<String>,
}

/// Encodes sort + filters into the InnerTube `params` value (URL-encoded base64 protobuf).
///
/// Layout (matches YouTube's `sp`/`params` protobuf):
/// - field 1 (varint): sort (`1` rating, `2` upload date, `3` view count)
/// - field 2 (length-delimited submessage):
///   - field 1: upload date (`1` hour, `2` today, `3` week, `4` month, `5` year)
///   - field 2: kind (`1` video, `2` channel, `3` playlist, `4` movie)
///   - field 3: duration (`1` short, `2` long, `3` medium)
///   - fields 4..15: feature flags (HD=4, subtitles=5, CC=6, 360=7, VR180=8, 3D=9,
///     HDR=10, location=11, purchased=12, 4K=14, live=15)
pub fn encode_search_params(sort: SearchSort, filters: &SearchFilters) -> Option<String> {
    let mut out = Vec::new();
    let sort_val = match sort {
        SearchSort::Relevance => None,
        SearchSort::Rating => Some(1u64),
        SearchSort::UploadDate => Some(2u64),
        SearchSort::ViewCount => Some(3u64),
    };
    if let Some(v) = sort_val {
        out.push(0x08);
        out.push(v as u8);
    }
    let mut inner = Vec::new();
    let upload_val = match filters.upload_date {
        UploadDateFilter::Any => None,
        UploadDateFilter::LastHour => Some(1u64),
        UploadDateFilter::Today => Some(2u64),
        UploadDateFilter::ThisWeek => Some(3u64),
        UploadDateFilter::ThisMonth => Some(4u64),
        UploadDateFilter::ThisYear => Some(5u64),
    };
    if let Some(v) = upload_val {
        inner.push(0x08);
        inner.push(v as u8);
    }
    let kind_val = match filters.kind {
        KindFilter::Any => None,
        KindFilter::Video => Some(1u64),
        KindFilter::Channel => Some(2u64),
        KindFilter::Playlist => Some(3u64),
        KindFilter::Movie => Some(4u64),
    };
    if let Some(v) = kind_val {
        inner.push(0x10);
        inner.push(v as u8);
    }
    let duration_val = match filters.duration {
        DurationFilter::Any => None,
        DurationFilter::Short => Some(1u64),
        DurationFilter::Medium => Some(3u64),
        DurationFilter::Long => Some(2u64),
    };
    if let Some(v) = duration_val {
        inner.push(0x18);
        inner.push(v as u8);
    }
    let mut fields: Vec<u32> = filters.features.iter().map(|f| f.proto_field()).collect();
    fields.sort_unstable();
    fields.dedup();
    for field in fields {
        let tag = (field << 3) as u8;
        inner.push(tag);
        inner.push(0x01);
    }
    if !inner.is_empty() {
        out.push(0x12);
        if inner.len() < 0x80 {
            out.push(inner.len() as u8);
        } else {
            // Lengths >127 are not expected for this small filter message.
            out.push((inner.len() & 0x7f) as u8 | 0x80);
            out.push((inner.len() >> 7) as u8);
        }
        out.extend_from_slice(&inner);
    }
    if out.is_empty() {
        return None;
    }
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(out.len().div_ceil(3) * 4);
    for chunk in out.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        encoded.push(B64[((n >> 18) & 0x3f) as usize] as char);
        encoded.push(B64[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            encoded.push(B64[((n >> 6) & 0x3f) as usize] as char);
        } else {
            encoded.push('=');
        }
        if chunk.len() > 2 {
            encoded.push(B64[(n & 0x3f) as usize] as char);
        } else {
            encoded.push('=');
        }
    }
    // URL-encode the base64 padding/characters the same way YouTube's `params` field is sent.
    let mut url_encoded = String::with_capacity(encoded.len());
    for b in encoded.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                url_encoded.push(b as char);
            }
            other => {
                url_encoded.push('%');
                url_encoded.push(
                    char::from_digit((other >> 4) as u32, 16)
                        .unwrap_or('0')
                        .to_ascii_uppercase(),
                );
                url_encoded.push(
                    char::from_digit((other & 0x0f) as u32, 16)
                        .unwrap_or('0')
                        .to_ascii_uppercase(),
                );
            }
        }
    }
    Some(url_encoded)
}

/// Searches YouTube with filters, sort order, and automatic continuation pagination.
///
/// When `options.limit` is `None`, a single InnerTube page is fetched (previous behavior).
/// When `options.limit` is `Some(n)`, continuations are followed until `n` deduplicated cards
/// are collected (or no continuation remains, max 30 pages).
pub async fn search_youtube_with_options(
    query: &str,
    options: &SearchOptions,
    locale: &LocaleConfig,
    host: &dyn HostServices,
) -> PluginResult<FeedPage> {
    let params = encode_search_params(options.sort, &options.filters);
    let Some(limit) = options.limit else {
        let page = fetch_search_page(
            query,
            options.continuation.as_deref(),
            params.as_deref(),
            locale,
            host,
        )
        .await?;
        return Ok(page);
    };
    if limit == 0 {
        return Ok(FeedPage {
            title: Some(query.to_string()),
            items: Vec::new(),
            continuation: options.continuation.clone(),
        });
    }
    const MAX_PAGES: usize = 30;
    let mut items: Vec<MediaCard> = Vec::new();
    let mut seen: std::collections::HashSet<(u8, String)> = std::collections::HashSet::new();
    let mut next_token = options.continuation.clone();
    let mut first_request = true;
    let mut pages = 0usize;
    let mut return_continuation = None;
    while pages < MAX_PAGES {
        let page = fetch_search_page(
            query,
            next_token.as_deref(),
            if first_request {
                params.as_deref()
            } else {
                None
            },
            locale,
            host,
        )
        .await?;
        pages += 1;
        first_request = false;
        let page_continuation = page.continuation;
        for card in page.items {
            let key = (card_kind_key(&card.kind), card.id.clone());
            if seen.insert(key) {
                items.push(card);
            }
        }
        if items.len() >= limit {
            if items.len() > limit {
                items.truncate(limit);
                return_continuation = None;
            } else {
                return_continuation = page_continuation;
            }
            break;
        }
        if page_continuation.is_none() {
            return_continuation = None;
            break;
        }
        next_token = page_continuation;
        return_continuation = next_token.clone();
    }
    Ok(FeedPage {
        title: Some(query.to_string()),
        items,
        continuation: return_continuation,
    })
}

fn card_kind_key(kind: &MediaCardKind) -> u8 {
    match kind {
        MediaCardKind::Video => 0,
        MediaCardKind::Channel => 1,
        MediaCardKind::Playlist => 2,
        MediaCardKind::Live => 3,
    }
}

async fn fetch_search_page(
    query: &str,
    continuation: Option<&str>,
    params: Option<&str>,
    locale: &LocaleConfig,
    host: &dyn HostServices,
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
        if let Some(params) = params {
            payload["params"] = json!(params);
        }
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
                } else if next_continuation.is_none() {
                    if let Some(tok) = extract_continuation_token(entry) {
                        *next_continuation = Some(tok);
                    }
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
        let is_explicit_video = content_type == "LOCKUP_CONTENT_TYPE_VIDEO";
        let is_playlist = matches!(
            content_type,
            "LOCKUP_CONTENT_TYPE_PLAYLIST" | "LOCKUP_CONTENT_TYPE_PODCAST"
        ) || has_collection_thumb
            || (!is_explicit_video
                && (id.starts_with("PL") || id.starts_with("OLAK") || id.starts_with("RD")));
        let is_channel = content_type == "LOCKUP_CONTENT_TYPE_CHANNEL"
            || (!is_explicit_video && id.starts_with("UC") && id.len() >= 20);

        let (channel_name, subtitle, duration_text, view_count_text, is_live) =
            parse_lockup_metadata(l);
        let effective_kind = if is_live {
            MediaCardKind::Live
        } else {
            MediaCardKind::Video
        };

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
                effective_kind,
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
            subtitle,
            channel_name: if is_channel { None } else { channel_name },
            duration_text: if is_channel || is_playlist {
                None
            } else {
                duration_text
            },
            view_count_text: if is_channel || is_playlist {
                None
            } else {
                view_count_text
            },
            thumbnails,
        });
    }
    if let Some(shorts) = entry.get("shortsLockupViewModel") {
        let id = find_first_string(shorts, "videoId")
            .or_else(|| find_first_string(shorts, "contentId"))?;
        let title = walk(shorts, &["overlayMetadata", "primaryText"])
            .and_then(extract_lockup_text)
            .unwrap_or_else(|| id.clone());
        let view_count_text =
            walk(shorts, &["overlayMetadata", "secondaryText"]).and_then(extract_lockup_text);
        return Some(MediaCard {
            url: format!("https://www.youtube.com/shorts/{id}"),
            id,
            plugin_id: "youtube".to_string(),
            kind: MediaCardKind::Video,
            title,
            subtitle: None,
            channel_name: None,
            duration_text: None,
            view_count_text,
            thumbnails: Vec::new(),
        });
    }
    if let Some(reel) = entry.get("reelItemRenderer") {
        let id = walk_str(reel, &["videoId"])?.to_string();
        let title = walk_text(reel, &["headline"]).unwrap_or_else(|| id.clone());
        let view_count_text = walk_text(reel, &["viewCountText"]);
        return Some(MediaCard {
            url: format!("https://www.youtube.com/shorts/{id}"),
            id,
            plugin_id: "youtube".to_string(),
            kind: MediaCardKind::Video,
            title,
            subtitle: None,
            channel_name: None,
            duration_text: None,
            view_count_text,
            thumbnails: Vec::new(),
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

/// Extracts text from both classic YouTube text objects and modern lockup `{ content }` objects.
fn extract_lockup_text(val: &Value) -> Option<String> {
    if let Some(text) = crate::json_walk::extract_text(val) {
        return Some(text);
    }
    if let Some(content) = val.get("content").and_then(Value::as_str) {
        let trimmed = content.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn is_duration_text(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty() && t.contains(':') && t.chars().all(|c| c.is_ascii_digit() || c == ':')
}

fn is_time_text(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("ago")
        || lower.contains("streamed")
        || lower.contains("premiered")
        || lower.contains("scheduled")
        || lower.contains("waiting")
}

fn collect_badge_texts(v: &Value, out: &mut Vec<(String, Option<String>)>, depth: usize) {
    if depth > 12 {
        return;
    }
    match v {
        Value::Object(map) => {
            if let Some(overlay) = map.get("thumbnailOverlayTimeStatusRenderer") {
                let text = walk_text(overlay, &["text"]);
                let style = overlay
                    .get("style")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(text) = text {
                    out.push((text, style));
                }
            }
            if let Some(badge) = map.get("thumbnailBadgeViewModel") {
                let text = walk_text(badge, &["text"]);
                let style = badge
                    .get("badgeStyle")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| {
                        badge
                            .get("style")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    });
                if let Some(text) = text {
                    out.push((text, style));
                }
            }
            for child in map.values() {
                collect_badge_texts(child, out, depth + 1);
            }
        }
        Value::Array(arr) => {
            for child in arr {
                collect_badge_texts(child, out, depth + 1);
            }
        }
        _ => {}
    }
}

fn find_first_string(v: &Value, key: &str) -> Option<String> {
    find_first_string_bounded(v, key, 16)
}

fn find_first_string_bounded(v: &Value, key: &str, depth_left: usize) -> Option<String> {
    if depth_left == 0 {
        return None;
    }
    match v {
        Value::Object(map) => {
            if let Some(found) = map.get(key).and_then(Value::as_str) {
                if !found.trim().is_empty() {
                    return Some(found.trim().to_string());
                }
            }
            map.values()
                .find_map(|child| find_first_string_bounded(child, key, depth_left - 1))
        }
        Value::Array(arr) => arr
            .iter()
            .find_map(|child| find_first_string_bounded(child, key, depth_left - 1)),
        _ => None,
    }
}

#[allow(clippy::type_complexity)]
fn parse_lockup_metadata(
    l: &Value,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
) {
    let mut parts: Vec<String> = Vec::new();
    if let Some(rows) = walk_array(
        l,
        &[
            "metadata",
            "lockupMetadataViewModel",
            "metadata",
            "contentMetadataViewModel",
            "metadataRows",
        ],
    ) {
        for row in rows {
            if let Some(row_parts) = row.get("metadataParts").and_then(Value::as_array) {
                for part in row_parts {
                    if let Some(part_text) = part.get("text").and_then(extract_lockup_text) {
                        let trimmed = part_text.trim();
                        if !trimmed.is_empty() && trimmed != "•" && trimmed != "·" {
                            parts.push(trimmed.to_string());
                        }
                    }
                }
            }
        }
    }
    let mut badges = Vec::new();
    collect_badge_texts(l, &mut badges, 0);
    let mut duration_text = None;
    let mut is_live = false;
    for (text, style) in &badges {
        if text.to_ascii_uppercase().contains("LIVE")
            || style
                .as_deref()
                .map(|s| s.eq_ignore_ascii_case("LIVE"))
                .unwrap_or(false)
        {
            is_live = true;
        } else if is_duration_text(text) {
            duration_text = Some(text.clone());
        }
    }
    let view_count_text = parts
        .iter()
        .find(|p| {
            let lower = p.to_ascii_lowercase();
            lower.contains("view") || lower.contains("watching")
        })
        .cloned();
    if let Some(text) = &view_count_text {
        if text.to_ascii_lowercase().contains("watching") {
            is_live = true;
        }
    }
    let subtitle = parts.iter().find(|p| is_time_text(p)).cloned().or_else(|| {
        let others: Vec<&String> = parts
            .iter()
            .filter(|p| Some(*p) != view_count_text.as_ref())
            .collect();
        if others.len() > 1 {
            Some(
                others[1..]
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(" · "),
            )
        } else {
            None
        }
    });
    let channel_name = parts
        .iter()
        .find(|p| {
            Some(*p) != view_count_text.as_ref()
                && Some(*p) != subtitle.as_ref()
                && !is_time_text(p)
        })
        .cloned();
    (
        channel_name,
        subtitle,
        duration_text,
        view_count_text,
        is_live,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use mh_types::{HttpRequest, HttpResponse};
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    #[test]
    fn encode_params_matches_known_youtube_values() {
        let empty = SearchFilters::default();
        assert_eq!(encode_search_params(SearchSort::Relevance, &empty), None);
        assert_eq!(
            encode_search_params(SearchSort::UploadDate, &empty).as_deref(),
            Some("CAI%3D")
        );
        assert_eq!(
            encode_search_params(SearchSort::ViewCount, &empty).as_deref(),
            Some("CAM%3D")
        );
        assert_eq!(
            encode_search_params(SearchSort::Rating, &empty).as_deref(),
            Some("CAE%3D")
        );
        let video = SearchFilters {
            kind: KindFilter::Video,
            ..SearchFilters::default()
        };
        assert_eq!(
            encode_search_params(SearchSort::Relevance, &video).as_deref(),
            Some("EgIQAQ%3D%3D")
        );
        let today = SearchFilters {
            upload_date: UploadDateFilter::Today,
            ..SearchFilters::default()
        };
        assert_eq!(
            encode_search_params(SearchSort::Relevance, &today).as_deref(),
            Some("EgIIAg%3D%3D")
        );
        let short = SearchFilters {
            duration: DurationFilter::Short,
            ..SearchFilters::default()
        };
        assert_eq!(
            encode_search_params(SearchSort::Relevance, &short).as_deref(),
            Some("EgIYAQ%3D%3D")
        );
        let hd = SearchFilters {
            features: vec![SearchFeature::Hd],
            ..SearchFilters::default()
        };
        assert_eq!(
            encode_search_params(SearchSort::Relevance, &hd).as_deref(),
            Some("EgIgAQ%3D%3D")
        );
        let cc = SearchFilters {
            features: vec![SearchFeature::CreativeCommons],
            ..SearchFilters::default()
        };
        assert_eq!(
            encode_search_params(SearchSort::Relevance, &cc).as_deref(),
            Some("EgIwAQ%3D%3D")
        );
    }

    #[test]
    fn encode_multiple_features_sets_repeated_inner_fields() {
        let filters = SearchFilters {
            kind: KindFilter::Video,
            features: vec![
                SearchFeature::Hd,
                SearchFeature::Subtitles,
                SearchFeature::FourK,
                SearchFeature::Live,
            ],
            ..SearchFilters::default()
        };
        let params = encode_search_params(SearchSort::UploadDate, &filters).expect("params");
        // Decode the base64 payload and verify protobuf fields structurally.
        let decoded = percent_decode(&params);
        let raw = base64_decode(&decoded);
        assert_eq!(raw[0], 0x08);
        assert_eq!(raw[1], 0x02, "sort=upload date");
        assert_eq!(raw[2], 0x12);
        let len = raw[3] as usize;
        let mut inner = &raw[4..4 + len];
        let mut fields = Vec::new();
        while !inner.is_empty() {
            let tag = inner[0];
            let val = inner[1];
            assert_eq!(val, 1);
            fields.push(tag >> 3);
            inner = &inner[2..];
        }
        assert_eq!(fields, vec![2, 4, 5, 14, 15]);
    }

    fn percent_decode(s: &str) -> String {
        let bytes = s.as_bytes();
        let mut out = String::new();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
                let v = u8::from_str_radix(hex, 16).unwrap();
                out.push(v as char);
                i += 3;
            } else {
                out.push(bytes[i] as char);
                i += 1;
            }
        }
        out
    }

    fn base64_decode(s: &str) -> Vec<u8> {
        fn val(c: u8) -> u8 {
            match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => 0,
            }
        }
        let bytes: Vec<u8> = s.bytes().filter(|&b| b != b'=').collect();
        let mut out = Vec::new();
        for chunk in bytes.chunks(4) {
            let mut vals = [0u8; 4];
            for (i, &b) in chunk.iter().enumerate() {
                vals[i] = val(b);
            }
            let n = ((vals[0] as u32) << 18)
                | ((vals[1] as u32) << 12)
                | ((vals[2] as u32) << 6)
                | vals[3] as u32;
            out.push((n >> 16) as u8);
            if chunk.len() > 2 {
                out.push((n >> 8) as u8);
            }
            if chunk.len() > 3 {
                out.push(n as u8);
            }
        }
        out
    }

    struct SearchMockHost {
        pages: Mutex<Vec<Value>>,
        requests: Mutex<Vec<Value>>,
    }

    impl SearchMockHost {
        fn new(pages: Vec<Value>) -> Self {
            Self {
                pages: Mutex::new(pages),
                requests: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait::async_trait]
    impl HostServices for SearchMockHost {
        async fn http(&self, req: HttpRequest) -> PluginResult<HttpResponse> {
            let body = req
                .body
                .as_deref()
                .and_then(|b| serde_json::from_slice::<Value>(b).ok())
                .unwrap_or(Value::Null);
            self.requests.lock().unwrap().push(body);
            let page = {
                let mut pages = self.pages.lock().unwrap();
                if pages.len() > 1 {
                    pages.remove(0)
                } else {
                    pages.first().cloned().unwrap_or(Value::Null)
                }
            };
            Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                multi_headers: BTreeMap::new(),
                body: serde_json::to_vec(&page).unwrap(),
                final_url: "https://www.youtube.com/youtubei/v1/search".to_string(),
            })
        }

        async fn cache_get(&self, _key: &str) -> PluginResult<Option<Vec<u8>>> {
            Ok(None)
        }

        async fn cache_set(&self, _key: &str, _value: &[u8], _ttl: u64) -> PluginResult<()> {
            Ok(())
        }
    }

    fn lockup_page(ids: &[(&str, &str)], continuation: Option<&str>) -> Value {
        let mut contents: Vec<Value> = ids
            .iter()
            .map(|(id, title)| {
                json!({
                    "lockupViewModel": {
                        "contentId": id,
                        "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                        "metadata": {
                            "lockupMetadataViewModel": {
                                "title": { "content": title },
                                "metadata": {
                                    "contentMetadataViewModel": {
                                        "metadataRows": [
                                            { "metadataParts": [
                                                { "text": { "content": "Test Channel" } }
                                            ]},
                                            { "metadataParts": [
                                                { "text": { "content": "1.2M views" } },
                                                { "text": { "content": "•" } },
                                                { "text": { "content": "3 days ago" } }
                                            ]}
                                        ]
                                    }
                                }
                            }
                        },
                        "contentImage": {
                            "thumbnailViewModel": {
                                "overlays": [{
                                    "thumbnailOverlayBadgeViewModel": {
                                        "thumbnailBadges": [{
                                            "thumbnailBadgeViewModel": {
                                                "text": "04:12",
                                                "badgeStyle": "BADGE_STYLE_TYPE_DEFAULT"
                                            }
                                        }]
                                    }
                                }]
                            }
                        }
                    }
                })
            })
            .collect();
        if let Some(token) = continuation {
            contents.push(json!({
                "continuationItemRenderer": {
                    "continuationEndpoint": {
                        "continuationCommand": { "token": token }
                    }
                }
            }));
        }
        json!({
            "contents": {
                "twoColumnSearchResultsRenderer": {
                    "primaryContents": {
                        "sectionListRenderer": {
                            "contents": [{ "itemSectionRenderer": { "contents": contents } }]
                        }
                    }
                }
            }
        })
    }

    fn continuation_page(ids: &[(&str, &str)], continuation: Option<&str>) -> Value {
        let mut contents: Vec<Value> = ids
            .iter()
            .map(|(id, title)| {
                json!({
                    "lockupViewModel": {
                        "contentId": id,
                        "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                        "metadata": {"lockupMetadataViewModel": {"title": {"content": title}}}
                    }
                })
            })
            .collect();
        if let Some(token) = continuation {
            contents.push(json!({
                "continuationItemRenderer": {
                    "continuationEndpoint": {"continuationCommand": {"token": token}}
                }
            }));
        }
        json!({
            "onResponseReceivedCommands": [{
                "appendContinuationItemsAction": {
                    "continuationItems": contents
                }
            }]
        })
    }

    #[tokio::test]
    async fn paginates_across_continuation_until_limit() {
        let host = SearchMockHost::new(vec![
            lockup_page(
                &[("aaaaaaaaaa1", "One"), ("aaaaaaaaaa2", "Two")],
                Some("TOKEN2"),
            ),
            continuation_page(
                &[("aaaaaaaaaa3", "Three"), ("aaaaaaaaaa4", "Four")],
                Some("TOKEN3"),
            ),
        ]);
        let options = SearchOptions {
            limit: Some(3),
            ..SearchOptions::default()
        };
        let page = search_youtube_with_options("rust", &options, &LocaleConfig::default(), &host)
            .await
            .expect("search");
        assert_eq!(page.items.len(), 3);
        assert_eq!(page.items[0].id, "aaaaaaaaaa1");
        assert_eq!(page.items[2].id, "aaaaaaaaaa3");
        // Truncated mid-page: no continuation is returned (a token would skip the
        // unconsumed remainder of the page).
        assert!(page.continuation.is_none());
        let requests = host.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0]["query"], "rust");
        assert_eq!(requests[1]["continuation"], "TOKEN2");
        assert!(requests[1].get("query").is_none());
    }

    #[tokio::test]
    async fn returns_page_continuation_when_limit_lands_on_page_boundary() {
        let host = SearchMockHost::new(vec![
            lockup_page(
                &[("aaaaaaaaaa1", "One"), ("aaaaaaaaaa2", "Two")],
                Some("TOKEN2"),
            ),
            continuation_page(&[("aaaaaaaaaa3", "Three")], None),
        ]);
        let options = SearchOptions {
            limit: Some(2),
            ..SearchOptions::default()
        };
        let page = search_youtube_with_options("rust", &options, &LocaleConfig::default(), &host)
            .await
            .expect("search");
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.continuation.as_deref(), Some("TOKEN2"));
        assert_eq!(host.requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn sends_encoded_params_and_limits_single_page_when_unlimited() {
        let host =
            SearchMockHost::new(vec![lockup_page(&[("aaaaaaaaaa1", "One")], Some("TOKEN2"))]);
        let options = SearchOptions {
            sort: SearchSort::UploadDate,
            filters: SearchFilters {
                kind: KindFilter::Video,
                ..SearchFilters::default()
            },
            limit: None,
            continuation: None,
        };
        let page = search_youtube_with_options("rust", &options, &LocaleConfig::default(), &host)
            .await
            .expect("search");
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.continuation.as_deref(), Some("TOKEN2"));
        let requests = host.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0]["params"]
            .as_str()
            .unwrap_or("")
            .starts_with("CAIS"));
    }

    #[test]
    fn enriches_lockup_card_metadata() {
        let page = lockup_page(&[("aaaaaaaaaa1", "Video Title")], None);
        let entry = &page["contents"]["twoColumnSearchResultsRenderer"]["primaryContents"]
            ["sectionListRenderer"]["contents"][0]["itemSectionRenderer"]["contents"][0];
        let card = parse_renderer_card(entry).expect("card");
        assert_eq!(card.id, "aaaaaaaaaa1");
        assert_eq!(card.title, "Video Title");
        assert_eq!(card.channel_name.as_deref(), Some("Test Channel"));
        assert_eq!(card.view_count_text.as_deref(), Some("1.2M views"));
        assert_eq!(card.duration_text.as_deref(), Some("04:12"));
        assert_eq!(card.subtitle.as_deref(), Some("3 days ago"));
        assert_eq!(card.kind, MediaCardKind::Video);
    }

    #[test]
    fn parses_shorts_lockup_cards() {
        let shorts = json!({
            "shortsLockupViewModel": {
                "onTap": { "endpoint": { "reelWatchEndpoint": { "videoId": "SHORT123456" } } },
                "overlayMetadata": {
                    "primaryText": { "content": "Quick Short" },
                    "secondaryText": { "content": "2M views" }
                }
            }
        });
        let card = parse_renderer_card(&shorts).expect("shorts card");
        assert_eq!(card.id, "SHORT123456");
        assert_eq!(card.url, "https://www.youtube.com/shorts/SHORT123456");
        assert_eq!(card.view_count_text.as_deref(), Some("2M views"));
    }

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
