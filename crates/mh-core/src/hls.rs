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

/// Byte range (`#EXT-X-BYTERANGE:<length>[@<offset>]`) for a single HLS segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HlsByteRange {
    pub length: u64,
    pub offset: u64,
}

/// Parsed `#EXT-X-KEY` descriptor applying to media segments / init sections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsKey {
    /// Encryption method (`AES-128`, `SAMPLE-AES`, ...).
    pub method: String,
    /// Resolved key URI (`URI` attribute).
    pub uri: Option<String>,
    /// Explicit initialization vector (`IV=0x...`), when present.
    pub iv: Option<[u8; 16]>,
}

/// Concrete media segment playlist (`#EXTINF` + optional `#EXT-X-MAP` + `#EXT-X-KEY`).
#[derive(Debug, Clone, PartialEq)]
pub struct MediaPlaylist {
    pub target_duration: Option<f64>,
    pub media_sequence: u64,
    pub is_endlist: bool,
    pub init_segment_url: Option<String>,
    /// Key active when `#EXT-X-MAP` was declared (init sections are usually unencrypted,
    /// but RFC 8216 allows encryption when a key precedes the map).
    /// Optional byte range from `#EXT-X-MAP:BYTERANGE="..."`.
    pub init_segment_byte_range: Option<HlsByteRange>,
    pub init_segment_key: Option<HlsKey>,
    /// Non-`NONE` `#EXT-X-KEY` encryption method (e.g. `"AES-128"`, `"SAMPLE-AES"`), if any
    /// segment in this playlist is encrypted.
    pub encrypted_method: Option<String>,
    pub segments: Vec<HlsSegment>,
}

/// A single media segment inside a [`MediaPlaylist`].
#[derive(Debug, Clone, PartialEq)]
pub struct HlsSegment {
    pub url: String,
    pub duration_secs: f64,
    pub sequence: u64,
    pub byte_range: Option<HlsByteRange>,
    pub encrypted_method: Option<String>,
    /// Full key descriptor active for this segment (method, URI, optional explicit IV).
    pub key: Option<HlsKey>,
}

/// Parses an M3U8 playlist string and resolves all relative URIs against `base_url`.
pub fn parse_m3u8(content: &str, base_url: &str) -> PluginResult<HlsPlaylist> {
    let base = Url::parse(base_url).map_err(|err| PluginError::Parse {
        context: "parse HLS base URL".to_string(),
        message: format!("{base_url}: {err}"),
    })?;
    ensure_http_scheme(&base, "parse HLS base URL")?;

    let mut is_master = false;
    let mut variants = Vec::new();
    let mut media_tracks = Vec::new();

    let mut target_duration: Option<f64> = None;
    let mut media_sequence: u64 = 0;
    let mut next_sequence: u64 = 0;
    let mut is_endlist = false;
    let mut init_segment_url: Option<String> = None;
    let mut init_segment_byte_range: Option<HlsByteRange> = None;
    let mut init_segment_key: Option<HlsKey> = None;
    let mut current_key_method: Option<String> = None;
    let mut current_key: Option<HlsKey> = None;
    let mut any_encrypted_method: Option<String> = None;
    let mut segments = Vec::new();

    let mut pending_stream_inf: Option<BTreeMap<String, String>> = None;
    let mut pending_extinf: Option<f64> = None;
    let mut pending_byte_range: Option<HlsByteRange> = None;
    let mut last_byte_range_end: u64 = 0;

    for raw_line in content.lines() {
        let line = raw_line.trim_start_matches('\u{feff}').trim();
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
            target_duration = rest
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|d| d.is_finite() && *d >= 0.0);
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
                    init_segment_byte_range = attrs
                        .get("BYTERANGE")
                        .and_then(|br| parse_byte_range(br.trim(), 0));
                    init_segment_key = current_key.clone();
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            let attrs = parse_attr_list(rest);
            if let Some(method) = attrs.get("METHOD") {
                let trimmed = method.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("NONE") {
                    current_key = None;
                    current_key_method = None;
                } else {
                    let uri = attrs.get("URI").and_then(|u| resolve_uri(&base, u).ok());
                    let iv = attrs.get("IV").and_then(|v| parse_iv_hex(v));
                    current_key = Some(HlsKey {
                        method: trimmed.to_string(),
                        uri,
                        iv,
                    });
                    current_key_method = Some(trimmed.to_string());
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            if let Some(br) = parse_byte_range(rest.trim(), last_byte_range_end) {
                last_byte_range_end = br.offset.saturating_add(br.length);
                pending_byte_range = Some(br);
            }
            continue;
        }
        if line == "#EXT-X-ENDLIST" {
            is_endlist = true;
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let dur_str = rest.split(',').next().unwrap_or("").trim();
            let parsed_dur = dur_str
                .parse::<f64>()
                .ok()
                .filter(|d| d.is_finite() && *d >= 0.0)
                .unwrap_or(0.0);
            pending_extinf = Some(parsed_dur);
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
            let frame_rate = attrs
                .get("FRAME-RATE")
                .and_then(|v| v.parse::<f32>().ok())
                .filter(|f| f.is_finite() && *f > 0.0);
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
            let seg_key = current_key_method.clone();
            if any_encrypted_method.is_none() {
                if let Some(ref k) = seg_key {
                    any_encrypted_method = Some(k.clone());
                }
            }
            let byte_range = pending_byte_range.take();
            let key = current_key.clone();
            segments.push(HlsSegment {
                url: resolved,
                duration_secs: dur,
                sequence: next_sequence,
                byte_range,
                encrypted_method: seg_key,
                key,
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
            init_segment_byte_range,
            init_segment_key,
            encrypted_method: any_encrypted_method,
            segments,
        }))
    }
}

fn ensure_http_scheme(url: &Url, context: &str) -> PluginResult<()> {
    let scheme = url.scheme();
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(PluginError::Parse {
            context: context.to_string(),
            message: format!("unsupported HLS URI scheme '{scheme}'"),
        });
    }
    Ok(())
}

fn resolve_uri(base: &Url, raw: &str) -> PluginResult<String> {
    let resolved = if let Ok(abs) = Url::parse(raw) {
        abs
    } else {
        base.join(raw).map_err(|err| PluginError::Parse {
            context: "resolve HLS URI".to_string(),
            message: format!("cannot resolve '{raw}' against '{base}': {err}"),
        })?
    };
    ensure_http_scheme(&resolved, "resolve HLS URI")?;
    Ok(resolved.to_string())
}

fn parse_byte_range(raw: &str, default_offset: u64) -> Option<HlsByteRange> {
    let (len_str, offset) = match raw.split_once('@') {
        Some((l, o)) => (l.trim(), o.trim().parse::<u64>().ok()?),
        None => (raw.trim(), default_offset),
    };
    let length = len_str.parse::<u64>().ok()?;
    if length == 0 {
        return None;
    }
    Some(HlsByteRange { length, offset })
}

fn parse_resolution(raw: &str) -> Option<(u32, u32)> {
    let (w, h) = raw.split_once('x').or_else(|| raw.split_once('X'))?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

/// Parses a 128-bit HLS `IV` hex string (e.g. `0x000102...0f` or short `0x1`, left-padded per RFC 8216).
fn parse_iv_hex(raw: &str) -> Option<[u8; 16]> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))?;
    if hex.is_empty() || hex.len() > 32 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let padded = format!("{hex:0>32}");
    let mut out = [0u8; 16];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&padded[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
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
#[allow(clippy::unwrap_used, clippy::expect_used)]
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
    fn handles_key_reset_byterange_invalid_duration_and_bad_schemes(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let m3u8 = "\
#EXTM3U
#EXT-X-KEY:METHOD=AES-128,URI=\"https://cdn.example.com/key.bin\"
#EXT-X-BYTERANGE:1000@0
#EXTINF:5.0,
seg.ts
#EXT-X-KEY:METHOD=NONE
#EXT-X-BYTERANGE:500
#EXTINF:NaN,
seg.ts
#EXT-X-ENDLIST
";
        let parsed = parse_m3u8(m3u8, "https://cdn.example.com/hls/index.m3u8")?;
        match parsed {
            HlsPlaylist::Media(media) => {
                assert_eq!(media.encrypted_method.as_deref(), Some("AES-128"));
                assert_eq!(
                    media.segments[0].encrypted_method.as_deref(),
                    Some("AES-128")
                );
                assert_eq!(
                    media.segments[0].byte_range,
                    Some(HlsByteRange {
                        length: 1000,
                        offset: 0
                    })
                );
                assert_eq!(media.segments[1].encrypted_method, None);
                assert_eq!(
                    media.segments[1].byte_range,
                    Some(HlsByteRange {
                        length: 500,
                        offset: 1000
                    })
                );
                assert_eq!(media.segments[1].duration_secs, 0.0);
            }
            HlsPlaylist::Master(_) => return Err("expected Media playlist".into()),
        }

        let bad_scheme = "#EXTM3U\n#EXTINF:5.0,\nfile:///etc/passwd\n#EXT-X-ENDLIST\n";
        assert!(parse_m3u8(bad_scheme, "https://cdn.example.com/index.m3u8").is_err());
        Ok(())
    }

    #[test]
    fn parses_key_uri_explicit_iv_and_init_segment_key() -> Result<(), Box<dyn std::error::Error>> {
        let m3u8 = "#EXTM3U\n\
#EXT-X-MEDIA-SEQUENCE:4\n\
#EXT-X-MAP:URI=\"init.mp4\"\n\
#EXT-X-KEY:METHOD=AES-128,URI=\"keys/key.bin\",IV=0x000102030405060708090a0b0c0d0e0f\n\
#EXTINF:5.0,\n\
seg4.m4s\n\
#EXT-X-KEY:METHOD=NONE\n\
#EXTINF:5.0,\n\
seg5.m4s\n\
#EXT-X-ENDLIST\n";
        let parsed = parse_m3u8(m3u8, "https://cdn.example.com/hls/index.m3u8")?;
        match parsed {
            HlsPlaylist::Media(media) => {
                assert_eq!(
                    media.init_segment_url.as_deref(),
                    Some("https://cdn.example.com/hls/init.mp4")
                );
                assert_eq!(media.init_segment_key, None);
                let key = media.segments[0].key.clone().ok_or("missing segment key")?;
                assert_eq!(key.method, "AES-128");
                assert_eq!(
                    key.uri.as_deref(),
                    Some("https://cdn.example.com/hls/keys/key.bin")
                );
                assert_eq!(
                    key.iv,
                    Some([
                        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b,
                        0x0c, 0x0d, 0x0e, 0x0f
                    ])
                );
                assert_eq!(media.segments[1].key, None);
                assert_eq!(media.encrypted_method.as_deref(), Some("AES-128"));
            }
            HlsPlaylist::Master(_) => return Err("expected Media playlist".into()),
        }
        Ok(())
    }
}
