//! Core RFC 8216 HLS (M3U8) master and media playlist parser.
//!
//! Reusable across site plugins and downloaders for expanding `hlsManifestUrl`
//! streams into selectable [`mh_types::MediaFormat`] variants and resolving
//! segment URLs for VOD and live playlists.

use mh_types::{PluginError, PluginResult};
use std::collections::BTreeMap;
use url::Url;

/// Parsed HLS playlist: either a master multivariant playlist or a media segment playlist.
#[derive(Debug, Clone, PartialEq)]
pub enum HlsPlaylist {
    Master(MasterPlaylist),
    Media(MediaPlaylist),
}

/// Multivariant HLS master playlist (`#EXT-X-STREAM-INF` + `#EXT-X-MEDIA`).
#[derive(Debug, Clone, PartialEq)]
pub struct MasterPlaylist {
    pub variants: Vec<HlsVariant>,
    pub media_tracks: Vec<HlsMediaTrack>,
}

/// A single video or muxed variant from `#EXT-X-STREAM-INF`.
#[derive(Debug, Clone, PartialEq)]
pub struct HlsVariant {
    pub url: String,
    pub bandwidth: u64,
    pub average_bandwidth: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frame_rate: Option<f32>,
    pub codecs: Option<String>,
    pub audio_group: Option<String>,
}

/// An alternate rendition declared by `#EXT-X-MEDIA` (typically audio or subtitles).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsMediaTrack {
    pub media_type: String,
    pub group_id: String,
    pub name: String,
    pub language: Option<String>,
    pub url: Option<String>,
    pub channels: Option<u8>,
    pub is_default: bool,
}

/// Concrete media segment playlist (`#EXTINF` + optional `#EXT-X-MAP` + `#EXT-X-KEY`).
#[derive(Debug, Clone, PartialEq)]
pub struct MediaPlaylist {
    pub target_duration: Option<f64>,
    pub media_sequence: u64,
    pub is_endlist: bool,
    pub init_segment_url: Option<String>,
    /// Non-`NONE` `#EXT-X-KEY` encryption method (e.g. `"AES-128"`, `"SAMPLE-AES"`), if any.
    pub encrypted_method: Option<String>,
    pub segments: Vec<HlsSegment>,
}

/// A single media segment inside a [`MediaPlaylist`].
#[derive(Debug, Clone, PartialEq)]
pub struct HlsSegment {
    pub url: String,
    pub duration_secs: f64,
    pub sequence: u64,
}

/// Parses an M3U8 playlist string and resolves all relative URIs against `base_url`.
pub fn parse_m3u8(content: &str, base_url: &str) -> PluginResult<HlsPlaylist> {
    let base = Url::parse(base_url).map_err(|err| PluginError::Parse {
        context: "parse HLS base URL".to_string(),
        message: format!("{base_url}: {err}"),
    })?;

    let mut is_master = false;
    let mut variants = Vec::new();
    let mut media_tracks = Vec::new();

    let mut target_duration: Option<f64> = None;
    let mut media_sequence: u64 = 0;
    let mut next_sequence: u64 = 0;
    let mut is_endlist = false;
    let mut init_segment_url: Option<String> = None;
    let mut encrypted_method: Option<String> = None;
    let mut segments = Vec::new();

    let mut pending_stream_inf: Option<BTreeMap<String, String>> = None;
    let mut pending_extinf: Option<f64> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA:") {
            is_master = true;
            let attrs = parse_attr_list(rest);
            let media_type = attrs.get("TYPE").cloned().unwrap_or_default();
            let group_id = attrs.get("GROUP-ID").cloned().unwrap_or_default();
            let name = attrs.get("NAME").cloned().unwrap_or_default();
            let language = attrs.get("LANGUAGE").cloned();
            let url = attrs
                .get("URI")
                .and_then(|uri| resolve_uri(&base, uri).ok());
            let channels = attrs
                .get("CHANNELS")
                .and_then(|c| c.split('/').next())
                .and_then(|n| n.parse::<u8>().ok());
            let is_default = attrs
                .get("DEFAULT")
                .is_some_and(|v| v.eq_ignore_ascii_case("YES"));
            media_tracks.push(HlsMediaTrack {
                media_type,
                group_id,
                name,
                language,
                url,
                channels,
                is_default,
            });
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            is_master = true;
            pending_stream_inf = Some(parse_attr_list(rest));
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            target_duration = rest.trim().parse::<f64>().ok();
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            if let Ok(seq) = rest.trim().parse::<u64>() {
                media_sequence = seq;
                next_sequence = seq;
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            let attrs = parse_attr_list(rest);
            if let Some(uri) = attrs.get("URI") {
                if let Ok(resolved) = resolve_uri(&base, uri) {
                    init_segment_url = Some(resolved);
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            let attrs = parse_attr_list(rest);
            if let Some(method) = attrs.get("METHOD") {
                let trimmed = method.trim();
                if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("NONE") {
                    encrypted_method = Some(trimmed.to_string());
                }
            }
            continue;
        }
        if line == "#EXT-X-ENDLIST" {
            is_endlist = true;
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let dur_str = rest.split(',').next().unwrap_or("").trim();
            pending_extinf = dur_str.parse::<f64>().ok().or(Some(0.0));
            continue;
        }
        if line.starts_with('#') {
            continue;
        }

        // Non-comment URI line.
        let resolved = resolve_uri(&base, line)?;
        if let Some(attrs) = pending_stream_inf.take() {
            let bandwidth = attrs
                .get("BANDWIDTH")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let average_bandwidth = attrs
                .get("AVERAGE-BANDWIDTH")
                .and_then(|v| v.parse::<u64>().ok());
            let (width, height) = attrs
                .get("RESOLUTION")
                .and_then(|r| parse_resolution(r))
                .map(|(w, h)| (Some(w), Some(h)))
                .unwrap_or((None, None));
            let frame_rate = attrs.get("FRAME-RATE").and_then(|v| v.parse::<f32>().ok());
            let codecs = attrs.get("CODECS").cloned();
            let audio_group = attrs.get("AUDIO").cloned();
            variants.push(HlsVariant {
                url: resolved,
                bandwidth,
                average_bandwidth,
                width,
                height,
                frame_rate,
                codecs,
                audio_group,
            });
        } else if let Some(dur) = pending_extinf.take() {
            segments.push(HlsSegment {
                url: resolved,
                duration_secs: dur,
                sequence: next_sequence,
            });
            next_sequence = next_sequence.saturating_add(1);
        }
    }

    if is_master {
        if variants.is_empty() && media_tracks.is_empty() {
            return Err(PluginError::Parse {
                context: "parse HLS master playlist".to_string(),
                message: "master playlist contained no variants or media tracks".to_string(),
            });
        }
        Ok(HlsPlaylist::Master(MasterPlaylist {
            variants,
            media_tracks,
        }))
    } else {
        if segments.is_empty() {
            return Err(PluginError::Parse {
                context: "parse HLS media playlist".to_string(),
                message: "media playlist contained zero segments".to_string(),
            });
        }
        Ok(HlsPlaylist::Media(MediaPlaylist {
            target_duration,
            media_sequence,
            is_endlist,
            init_segment_url,
            encrypted_method,
            segments,
        }))
    }
}

fn resolve_uri(base: &Url, raw: &str) -> PluginResult<String> {
    if let Ok(abs) = Url::parse(raw) {
        return Ok(abs.to_string());
    }
    base.join(raw)
        .map(|u| u.to_string())
        .map_err(|err| PluginError::Parse {
            context: "resolve HLS URI".to_string(),
            message: format!("cannot resolve '{raw}' against '{base}': {err}"),
        })
}

fn parse_resolution(raw: &str) -> Option<(u32, u32)> {
    let (w, h) = raw.split_once('x').or_else(|| raw.split_once('X'))?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

/// Parses an RFC 8216 attribute list (`KEY=VALUE,KEY2="QUOTED,VALUE"`).
fn parse_attr_list(input: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        while i < len && (bytes[i] == b',' || bytes[i].is_ascii_whitespace()) {
            i += 1;
        }
        if i >= len {
            break;
        }
        let key_start = i;
        while i < len && bytes[i] != b'=' && bytes[i] != b',' {
            i += 1;
        }
        if i >= len || bytes[i] != b'=' {
            while i < len && bytes[i] != b',' {
                i += 1;
            }
            continue;
        }
        let key = input[key_start..i].trim().to_ascii_uppercase();
        i += 1; // skip '='

        let val = if i < len && bytes[i] == b'"' {
            i += 1; // skip opening quote
            let val_start = i;
            while i < len && bytes[i] != b'"' {
                i += 1;
            }
            let slice = input[val_start..i].to_string();
            if i < len && bytes[i] == b'"' {
                i += 1;
            }
            slice
        } else {
            let val_start = i;
            while i < len && bytes[i] != b',' {
                i += 1;
            }
            input[val_start..i].trim().to_string()
        };

        if !key.is_empty() {
            map.insert(key, val);
        }
    }

    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_master_playlist_with_variants_and_audio_tracks(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let m3u8 = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"234\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,CHANNELS=\"2\",URI=\"https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/234/index.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=2500000,AVERAGE-BANDWIDTH=2100000,RESOLUTION=1920x1080,FRAME-RATE=30.000,CODECS=\"avc1.640028\",AUDIO=\"234\"
/api/manifest/hls_playlist/itag/270/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,CODECS=\"avc1.4d401e,mp4a.40.2\"
variant_360.m3u8
";
        let parsed = parse_m3u8(
            m3u8,
            "https://manifest.googlevideo.com/api/manifest/hls_variant/master.m3u8",
        )?;
        match parsed {
            HlsPlaylist::Master(master) => {
                assert_eq!(master.media_tracks.len(), 1);
                assert_eq!(master.media_tracks[0].media_type, "AUDIO");
                assert_eq!(master.media_tracks[0].channels, Some(2));
                assert!(master.media_tracks[0].is_default);
                assert_eq!(master.variants.len(), 2);
                assert_eq!(master.variants[0].width, Some(1920));
                assert_eq!(master.variants[0].height, Some(1080));
                assert_eq!(master.variants[0].audio_group.as_deref(), Some("234"));
                assert_eq!(
                    master.variants[0].url,
                    "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/270/index.m3u8"
                );
                assert_eq!(
                    master.variants[1].url,
                    "https://manifest.googlevideo.com/api/manifest/hls_variant/variant_360.m3u8"
                );
            }
            HlsPlaylist::Media(_) => return Err("expected Master playlist".into()),
        }
        Ok(())
    }

    #[test]
    fn parses_media_playlist_with_init_map_and_segments() -> Result<(), Box<dyn std::error::Error>>
    {
        let m3u8 = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:6
#EXT-X-MEDIA-SEQUENCE:10
#EXT-X-MAP:URI=\"init.mp4\"
#EXTINF:5.005,
seg_10.m4s
#EXTINF:4.995,
https://cdn.example.com/seg_11.m4s
#EXT-X-ENDLIST
";
        let parsed = parse_m3u8(m3u8, "https://cdn.example.com/hls/live/index.m3u8")?;
        match parsed {
            HlsPlaylist::Media(media) => {
                assert!(media.is_endlist);
                assert_eq!(media.media_sequence, 10);
                assert_eq!(media.encrypted_method, None);
                assert_eq!(
                    media.init_segment_url.as_deref(),
                    Some("https://cdn.example.com/hls/live/init.mp4")
                );
                assert_eq!(media.segments.len(), 2);
                assert_eq!(
                    media.segments[0].url,
                    "https://cdn.example.com/hls/live/seg_10.m4s"
                );
                assert_eq!(media.segments[0].sequence, 10);
                assert_eq!(media.segments[1].url, "https://cdn.example.com/seg_11.m4s");
                assert_eq!(media.segments[1].sequence, 11);
            }
            HlsPlaylist::Master(_) => return Err("expected Media playlist".into()),
        }
        Ok(())
    }

    #[test]
    fn detects_encrypted_hls_key_method() -> Result<(), Box<dyn std::error::Error>> {
        let m3u8 = "\
#EXTM3U
#EXT-X-VERSION:3
#EXT-X-KEY:METHOD=AES-128,URI=\"https://cdn.example.com/key.bin\"
#EXTINF:5.0,
seg_0.ts
#EXT-X-ENDLIST
";
        let parsed = parse_m3u8(m3u8, "https://cdn.example.com/hls/enc/index.m3u8")?;
        match parsed {
            HlsPlaylist::Media(media) => {
                assert_eq!(media.encrypted_method.as_deref(), Some("AES-128"));
            }
            HlsPlaylist::Master(_) => return Err("expected Media playlist".into()),
        }

        let clear = "\
#EXTM3U
#EXT-X-KEY:METHOD=NONE
#EXTINF:5.0,
seg_0.ts
#EXT-X-ENDLIST
";
        let parsed_clear = parse_m3u8(clear, "https://cdn.example.com/hls/clear/index.m3u8")?;
        match parsed_clear {
            HlsPlaylist::Media(media) => {
                assert_eq!(media.encrypted_method, None);
            }
            HlsPlaylist::Master(_) => return Err("expected Media playlist".into()),
        }
        Ok(())
    }
}
