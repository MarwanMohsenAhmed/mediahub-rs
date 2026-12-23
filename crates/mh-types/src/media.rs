//! Core media metadata, format provenance, subtitles, chapters, and paginated feed models.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Image thumbnail associated with a media item or feed card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thumbnail {
    pub url: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// A manual or auto-generated (ASR) subtitle/caption track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleTrack {
    /// BCP-47 language code (e.g. `"en"`, `"ar"`, `"en-US"`).
    pub lang: String,
    /// Human-readable display label (e.g. `"English"`, `"Arabic (auto-generated)"`).
    pub name: String,
    /// Upstream caption track URL.
    pub url: String,
    /// `true` for automatic speech recognition (ASR) or auto-translated captions; `false` for manual tracks.
    pub is_auto: bool,
    /// Default file extension/format (e.g. `"vtt"`).
    pub ext: String,
    /// Whether `mh-dl` may send cookies when fetching this caption track.
    ///
    /// Set from the extracting client profile's `supports_cookies` flag so cookie-free
    /// clients never leak browser cookies to timedtext endpoints either.
    #[serde(default)]
    pub send_cookies: bool,
}

/// A timed chapter marker within a media item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chapter {
    /// Chapter title.
    pub title: String,
    /// Chapter start time in whole seconds.
    pub start_secs: u64,
    /// Optional chapter end time in whole seconds.
    pub end_secs: Option<u64>,
}

/// Records exactly which client profile and timestamp produced a [`MediaFormat`].
///
/// Provenance makes debugging upstream breakage trivial when multiple client
/// profiles (e.g. `VISIONOS`, `IOS_PRODUCER`, `TVHTML5`, `ANDROID_VR`, `WEB`)
/// are tried in sequence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatProvenance {
    /// Client profile identifier that produced this URL (e.g. `"VISIONOS"`).
    pub client_name: String,
    /// Client version string sent to the upstream API.
    pub client_version: String,
    /// Unix timestamp (seconds) when the format was extracted.
    pub extracted_at_unix: u64,
    /// `true` when the URL was returned directly without JS deciphering.
    pub direct_url: bool,
    /// Optional diagnostic note (e.g. `"hls_variant"` or `"adaptive"`).
    pub note: Option<String>,
}

/// A single downloadable or playable stream variant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaFormat {
    /// Upstream format identifier (e.g. YouTube `itag` like `"251"`, `"137"`, `"140-drc"`, or `"251-0"`).
    pub format_id: String,
    /// Direct stream or manifest URL.
    pub url: String,
    /// File extension / container name (e.g. `"mp4"`, `"webm"`, `"m4a"`, `"ts"`).
    pub container: String,
    /// Raw MIME type header if reported by upstream.
    pub mime_type: Option<String>,
    /// Video codec string (e.g. `"avc1.640028"`, `"vp9"`, `"av01"`).
    pub video_codec: Option<String>,
    /// Audio codec string (e.g. `"mp4a.40.2"`, `"opus"`).
    pub audio_codec: Option<String>,
    /// Video width in pixels.
    pub width: Option<u32>,
    /// Video height in pixels.
    pub height: Option<u32>,
    /// Video frame rate.
    pub fps: Option<f32>,
    /// Total or average bitrate in bits per second.
    pub bitrate_bps: Option<u64>,
    /// Audio sample rate in Hz (e.g. `44100`, `48000`).
    pub audio_sample_rate: Option<u32>,
    /// Number of audio channels (e.g. `2` for stereo).
    pub audio_channels: Option<u8>,
    /// Exact byte length if known ahead of time.
    pub content_length: Option<u64>,
    /// Dynamic range label reported by upstream (e.g. `"HDR10+"`, `"HDR"`), or `None` for SDR.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_range: Option<String>,
    /// Upstream quality label (e.g. `"1080p60"`, `"240p"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_label: Option<String>,
    /// Whether this stream contains a video track.
    pub has_video: bool,
    /// Whether this stream contains an audio track.
    pub has_audio: bool,
    /// Whether `url` points to an HLS playlist (`.m3u8`) rather than a single media file.
    pub is_hls: bool,
    /// BCP-47 language code for multi-audio/dubbed tracks (e.g. `"en"`, `"es-US"`).
    #[serde(default)]
    pub language: Option<String>,
    /// Upstream multi-audio track identifier (e.g. `"en.4"`).
    #[serde(default)]
    pub audio_track_id: Option<String>,
    /// `true` when upstream marks this audio track as the default/original language track.
    #[serde(default)]
    pub is_default_audio: bool,
    /// `true` when upstream marks this audio stream as Dynamic Range Compression (`isDrc`).
    #[serde(default)]
    pub is_drc: bool,
    /// Whether `mh-dl` may send browser/session cookies when downloading this format.
    ///
    /// Formats extracted by cookieless native clients (`VISIONOS`, `IOS_PRODUCER`, `ANDROID_VR`)
    /// set this to `false` to preserve client-scoped cookie isolation during download.
    #[serde(default)]
    pub send_cookies: bool,
    /// Stable, URL-independent content identity used to validate `.part` resume state.
    ///
    /// Plugins derive this from upstream content fields (e.g. YouTube video ID +
    /// itag + audio track + MIME/codecs) so it survives signed-URL refreshes and
    /// CDN host rotation. `None` falls back to byte-length-only resume validation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_key: Option<String>,
    /// Required HTTP headers to send when downloading this format.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Extraction metadata identifying how this format was obtained.
    pub provenance: FormatProvenance,
}

impl MediaFormat {
    /// Returns `true` if this format contains both video and audio in a single stream.
    pub fn is_progressive(&self) -> bool {
        self.has_video && self.has_audio
    }

    /// Returns `true` if this format contains video only (requires muxing with audio).
    pub fn is_video_only(&self) -> bool {
        self.has_video && !self.has_audio
    }

    /// Returns `true` if this format contains audio only.
    pub fn is_audio_only(&self) -> bool {
        !self.has_video && self.has_audio
    }
}

/// Complete metadata and available formats for a single media item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaItem {
    /// Site-specific canonical identifier (e.g. 11-character YouTube video ID).
    pub id: String,
    /// Plugin ID that produced this item.
    pub plugin_id: String,
    /// Canonical watch/view URL.
    pub url: String,
    /// Media title.
    pub title: String,
    /// Full description text if available.
    pub description: Option<String>,
    /// Creator or channel display name.
    pub channel_name: Option<String>,
    /// Creator or channel identifier.
    pub channel_id: Option<String>,
    /// Duration in seconds (`None` for live streams or unknown length).
    pub duration_secs: Option<u64>,
    /// View count if reported.
    pub view_count: Option<u64>,
    /// Like count if reported (e.g. from InnerTube `/youtubei/v1/next`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub like_count: Option<u64>,
    /// Upload/publish date string (usually `YYYY-MM-DD` or `YYYYMMDD`).
    pub upload_date: Option<String>,
    /// Whether the item is currently a live broadcast.
    pub is_live: bool,
    /// Available thumbnails sorted from smallest to largest when known.
    pub thumbnails: Vec<Thumbnail>,
    /// Extracted stream formats with provenance.
    pub formats: Vec<MediaFormat>,
    /// Extracted manual and auto-generated (ASR) subtitle tracks.
    #[serde(default)]
    pub subtitles: Vec<SubtitleTrack>,
    /// Extracted timed chapter markers.
    #[serde(default)]
    pub chapters: Vec<Chapter>,
}

/// Result returned by [`crate::SitePlugin::extract`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtractResult {
    /// Extracted item metadata and stream formats.
    pub item: MediaItem,
    /// Non-fatal diagnostic warnings (e.g. fallback client used, skipped ciphered formats).
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Kind of entity represented by a lightweight [`MediaCard`] in search or browse results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaCardKind {
    Video,
    Channel,
    Playlist,
    Live,
}

/// Lightweight summary card returned by search, channel, and playlist endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaCard {
    /// Upstream entity ID.
    pub id: String,
    /// Plugin ID that produced this card.
    pub plugin_id: String,
    /// Entity classification.
    pub kind: MediaCardKind,
    /// Canonical URL to open or extract this entity.
    pub url: String,
    /// Primary display title.
    pub title: String,
    /// Secondary line (e.g. published time, video count, or handle).
    pub subtitle: Option<String>,
    /// Author or channel name if applicable.
    pub channel_name: Option<String>,
    /// Human-formatted duration (e.g. `"12:34"`).
    pub duration_text: Option<String>,
    /// Human-formatted view count (e.g. `"1.2M views"`).
    pub view_count_text: Option<String>,
    /// Preview thumbnails.
    pub thumbnails: Vec<Thumbnail>,
}

/// A single page of search or browse results, with an optional continuation token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedPage {
    /// Optional page title (e.g. channel name or playlist title).
    pub title: Option<String>,
    /// Cards on this page.
    pub items: Vec<MediaCard>,
    /// Opaque pagination token to fetch the next page, if any.
    pub continuation: Option<String>,
}
