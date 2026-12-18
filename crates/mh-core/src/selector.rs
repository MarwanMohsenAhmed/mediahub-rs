//! Format selection engine supporting best video+audio muxing, progressive streams,
//! audio-only extraction, maximum height constraints, explicit format IDs (`137+251`),
//! multi-audio default-language & non-DRC prioritization, and HLS fallback.

use mh_types::{MediaFormat, PluginError, PluginResult};

/// User-facing format selection presets and explicit format ID selectors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatPreset {
    /// Best adaptive video + best audio (falls back to best progressive if needed).
    Best,
    /// Best single-file progressive stream (video + audio already muxed).
    Progressive,
    /// Best audio-only stream (falls back to progressive if no audio-only exists).
    AudioOnly,
    /// Best video+audio capped at a maximum vertical resolution (e.g. `1080p`, `720p`, `360`).
    MaxHeight(u32),
    /// Explicit single format ID (e.g. `18`, `251`, `140-drc`, `251-0`).
    FormatId(String),
    /// Explicit adaptive video + audio format ID pair (e.g. `137+251`, `248+251-0`).
    FormatPair { video_id: String, audio_id: String },
}

impl FormatPreset {
    /// Parses CLI preset names (`"best"`, `"progressive"`, `"audio"`, `"1080p"`, `"720"`)
    /// or explicit format IDs (`"137"`, `"251-0"`, `"137+251"`).
    pub fn parse(input: &str) -> PluginResult<Self> {
        let trimmed = input.trim();
        let normalized = trimmed.to_ascii_lowercase();
        match normalized.as_str() {
            "" | "best" | "bestvideo+bestaudio" => Ok(Self::Best),
            "progressive" | "single" | "muxed" => Ok(Self::Progressive),
            "audio" | "bestaudio" | "audio-only" => Ok(Self::AudioOnly),
            other => {
                if let Some((v_raw, a_raw)) = other.split_once('+') {
                    let v = v_raw.trim();
                    let a = a_raw.trim();
                    if is_valid_format_id_spec(v) && is_valid_format_id_spec(a) {
                        return Ok(Self::FormatPair {
                            video_id: v.to_string(),
                            audio_id: a.to_string(),
                        });
                    }
                    return Err(PluginError::Other(format!(
                        "invalid format pair '{input}' (expected: <video_id>+<audio_id>, e.g. 137+251)"
                    )));
                }
                if let Some(digits) = other.strip_suffix('p') {
                    if let Ok(height) = digits.parse::<u32>() {
                        if height >= 144 {
                            return Ok(Self::MaxHeight(height));
                        }
                    }
                }
                if let Ok(num) = other.parse::<u32>() {
                    if matches!(num, 144 | 240 | 360 | 480 | 720 | 1080 | 1440 | 2160 | 4320) {
                        return Ok(Self::MaxHeight(num));
                    }
                }
                if is_valid_format_id_spec(other) {
                    return Ok(Self::FormatId(other.to_string()));
                }
                Err(PluginError::Other(format!(
                    "unknown format preset '{input}' (expected: best, progressive, audio, <height>p, <id>, or <vid>+<aid>)"
                )))
            }
        }
    }
}

fn is_valid_format_id_spec(spec: &str) -> bool {
    if spec.is_empty() {
        return false;
    }
    let starts_valid = spec.as_bytes()[0].is_ascii_digit() || spec.starts_with("hls-");
    starts_valid
        && spec
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Output of [`select_formats`]: either a single stream or a video+audio pair to mux.
#[derive(Debug, Clone, PartialEq)]
pub enum SelectedStream {
    /// Single-file (or single-playlist HLS) stream containing both video and audio.
    Progressive(MediaFormat),
    /// Separate video and audio streams to download and mux with `ffmpeg`.
    VideoAndAudio {
        video: Box<MediaFormat>,
        audio: Box<MediaFormat>,
    },
    /// Audio-only stream.
    AudioOnly(MediaFormat),
}

/// Selects the optimal format(s) from `formats` according to `preset`.
///
/// Explicit format IDs (`FormatId` / `FormatPair`) search across both direct and HLS
/// formats. For presets, direct HTTP streams are preferred over HLS when they satisfy
/// the preset; if no direct stream qualifies (e.g. live streams or HLS-only manifests),
/// expanded HLS formats are selected automatically.
pub fn select_formats(
    formats: &[MediaFormat],
    preset: FormatPreset,
) -> PluginResult<SelectedStream> {
    match &preset {
        FormatPreset::FormatId(id) => {
            let found = find_by_format_id(formats, id).ok_or_else(|| PluginError::Unavailable {
                reason: format!("format '{id}' not found in extracted streams"),
            })?;
            return if found.is_audio_only() {
                Ok(SelectedStream::AudioOnly(found.clone()))
            } else {
                Ok(SelectedStream::Progressive(found.clone()))
            };
        }
        FormatPreset::FormatPair { video_id, audio_id } => {
            let video =
                find_by_format_id(formats, video_id).ok_or_else(|| PluginError::Unavailable {
                    reason: format!("video format '{video_id}' not found in extracted streams"),
                })?;
            let audio =
                find_by_format_id(formats, audio_id).ok_or_else(|| PluginError::Unavailable {
                    reason: format!("audio format '{audio_id}' not found in extracted streams"),
                })?;
            return Ok(SelectedStream::VideoAndAudio {
                video: Box::new(video.clone()),
                audio: Box::new(audio.clone()),
            });
        }
        _ => {}
    }

    let direct: Vec<&MediaFormat> = formats.iter().filter(|f| !f.is_hls).collect();
    if !direct.is_empty() {
        if let Ok(selected) = select_from_pool(&direct, &preset) {
            return Ok(selected);
        }
    }

    // Prefer expanded HLS variants/audio tracks over an unparsed raw master entry (`format_id == "hls"`).
    let hls_expanded: Vec<&MediaFormat> = formats
        .iter()
        .filter(|f| f.is_hls && f.format_id != "hls")
        .collect();
    if !hls_expanded.is_empty() {
        if let Ok(selected) = select_from_pool(&hls_expanded, &preset) {
            return Ok(selected);
        }
    }

    // Last resort: raw unparsed HLS manifest if present.
    let hls_all: Vec<&MediaFormat> = formats.iter().filter(|f| f.is_hls).collect();
    if !hls_all.is_empty() {
        return select_from_pool(&hls_all, &preset);
    }

    Err(PluginError::Unavailable {
        reason: "no downloadable formats available".to_string(),
    })
}

fn find_by_format_id<'a>(formats: &'a [MediaFormat], id: &str) -> Option<&'a MediaFormat> {
    // Prefer exact match (direct before HLS), then case-insensitive exact match.
    formats
        .iter()
        .filter(|f| f.format_id == id)
        .min_by_key(|f| usize::from(f.is_hls))
        .or_else(|| {
            formats
                .iter()
                .filter(|f| f.format_id.eq_ignore_ascii_case(id))
                .min_by_key(|f| usize::from(f.is_hls))
        })
}

fn select_from_pool(pool: &[&MediaFormat], preset: &FormatPreset) -> PluginResult<SelectedStream> {
    match preset {
        FormatPreset::Progressive => pick_best_progressive(pool, None)
            .cloned()
            .map(SelectedStream::Progressive)
            .ok_or_else(|| PluginError::Unavailable {
                reason: "no progressive (video+audio) format available".to_string(),
            }),
        FormatPreset::AudioOnly => {
            if let Some(audio) = pick_best_audio(pool) {
                return Ok(SelectedStream::AudioOnly(audio.clone()));
            }
            pick_best_progressive(pool, None)
                .cloned()
                .map(SelectedStream::AudioOnly)
                .ok_or_else(|| PluginError::Unavailable {
                    reason: "no audio format available".to_string(),
                })
        }
        FormatPreset::Best => pick_best_video_and_audio(pool, None),
        FormatPreset::MaxHeight(max_h) => pick_best_video_and_audio(pool, Some(*max_h)),
        FormatPreset::FormatId(_) | FormatPreset::FormatPair { .. } => {
            Err(PluginError::Unavailable {
                reason: "format ID selection handled at top level".to_string(),
            })
        }
    }
}

fn pick_best_video_and_audio(
    formats: &[&MediaFormat],
    max_height: Option<u32>,
) -> PluginResult<SelectedStream> {
    let best_video = pick_best_video_only(formats, max_height);
    let best_audio = pick_best_audio(formats);
    let best_prog = pick_best_progressive(formats, max_height);
    match (best_video, best_audio) {
        (Some(video), Some(audio)) => {
            // If a progressive stream matches or exceeds the adaptive video's quality,
            // prefer progressive to avoid unnecessary ffmpeg muxing.
            if let Some(prog) = best_prog {
                if video_score(prog) >= video_score(video) {
                    return Ok(SelectedStream::Progressive(prog.clone()));
                }
            }
            Ok(SelectedStream::VideoAndAudio {
                video: Box::new(video.clone()),
                audio: Box::new(audio.clone()),
            })
        }
        _ => best_prog
            .cloned()
            .map(SelectedStream::Progressive)
            .ok_or_else(|| PluginError::Unavailable {
                reason: match max_height {
                    Some(h) => format!("no playable video format found at or below {h}p"),
                    None => "no playable video format found".to_string(),
                },
            }),
    }
}

fn pick_best_video_only<'a>(
    formats: &[&'a MediaFormat],
    max_height: Option<u32>,
) -> Option<&'a MediaFormat> {
    formats
        .iter()
        .copied()
        .filter(|f| f.is_video_only())
        .filter(|f| match (max_height, f.height) {
            (Some(limit), Some(h)) => h <= limit,
            (Some(_), None) => false,
            (None, _) => true,
        })
        .max_by_key(|f| video_score(f))
}

fn pick_best_progressive<'a>(
    formats: &[&'a MediaFormat],
    max_height: Option<u32>,
) -> Option<&'a MediaFormat> {
    formats
        .iter()
        .copied()
        .filter(|f| f.is_progressive())
        .filter(|f| match (max_height, f.height) {
            (Some(limit), Some(h)) => h <= limit,
            (Some(_), None) => true,
            (None, _) => true,
        })
        .max_by_key(|f| video_score(f))
}

fn pick_best_audio<'a>(formats: &[&'a MediaFormat]) -> Option<&'a MediaFormat> {
    formats
        .iter()
        .copied()
        .filter(|f| f.is_audio_only())
        .max_by_key(|f| audio_score(f))
}

/// Composite ranking tuple: `(height, fps_int, codec_rank, container_rank, bitrate)`.
fn video_score(fmt: &MediaFormat) -> (u32, u32, u8, u8, u64) {
    let height = fmt.height.unwrap_or(0);
    let fps = fmt.fps.map(|f| f.round() as u32).unwrap_or(0);
    // Prefer H.264/VP9 slightly over AV1 on weak PCs for smoother hardware decode
    // while keeping resolution strictly primary.
    let codec_rank = match fmt.video_codec.as_deref() {
        Some(c) if c.starts_with("avc1") => 3,
        Some(c) if c.starts_with("vp9") || c.starts_with("vp09") => 2,
        Some(c) if c.starts_with("av01") => 1,
        _ => 0,
    };
    let container_rank = match fmt.container.as_str() {
        "mp4" => 2,
        "webm" => 1,
        _ => 0,
    };
    let bitrate = fmt.bitrate_bps.unwrap_or(0);
    (height, fps, codec_rank, container_rank, bitrate)
}

/// Composite ranking tuple for audio:
/// `(default_language_rank, non_drc_rank, codec_rank, sample_rate, bitrate)`.
///
/// Always prefers the creator's default/original audio track over dubbed tracks,
/// and prefers standard dynamic range over DRC variants at equal codec/language.
fn audio_score(fmt: &MediaFormat) -> (u8, u8, u8, u32, u64) {
    let default_rank = if fmt.is_default_audio {
        2
    } else if fmt.audio_track_id.is_none() && fmt.language.is_none() {
        1
    } else {
        0
    };
    let non_drc_rank = u8::from(!fmt.is_drc);
    let codec_rank = match fmt.audio_codec.as_deref() {
        Some(c) if c.contains("opus") => 3,
        Some(c) if c.contains("mp4a") || c.contains("aac") => 2,
        _ => 1,
    };
    let sample_rate = fmt.audio_sample_rate.unwrap_or(0);
    let bitrate = fmt.bitrate_bps.unwrap_or(0);
    (default_rank, non_drc_rank, codec_rank, sample_rate, bitrate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mh_types::FormatProvenance;
    use std::collections::BTreeMap;

    fn mk_fmt(
        id: &str,
        container: &str,
        vcodec: Option<&str>,
        acodec: Option<&str>,
        height: Option<u32>,
        bitrate: u64,
    ) -> MediaFormat {
        MediaFormat {
            format_id: id.to_string(),
            url: format!("https://cdn.example.com/{id}"),
            container: container.to_string(),
            mime_type: None,
            video_codec: vcodec.map(str::to_string),
            audio_codec: acodec.map(str::to_string),
            width: height.map(|h| h * 16 / 9),
            height,
            fps: height.map(|_| 30.0),
            bitrate_bps: Some(bitrate),
            audio_sample_rate: acodec.map(|_| 48_000),
            audio_channels: acodec.map(|_| 2),
            content_length: Some(1_000_000),
            has_video: vcodec.is_some(),
            has_audio: acodec.is_some(),
            is_hls: false,
            language: None,
            audio_track_id: None,
            is_default_audio: false,
            is_drc: false,
            send_cookies: false,
            headers: BTreeMap::new(),
            provenance: FormatProvenance {
                client_name: "VISIONOS".to_string(),
                client_version: "1.02".to_string(),
                extracted_at_unix: 1_700_000_000,
                direct_url: true,
                note: None,
            },
        }
    }

    #[test]
    fn selects_best_adaptive_pair_and_presets() -> Result<(), Box<dyn std::error::Error>> {
        let formats = vec![
            mk_fmt(
                "18",
                "mp4",
                Some("avc1.42001E"),
                Some("mp4a.40.2"),
                Some(360),
                500_000,
            ),
            mk_fmt(
                "22",
                "mp4",
                Some("avc1.64001F"),
                Some("mp4a.40.2"),
                Some(720),
                1_500_000,
            ),
            mk_fmt(
                "137",
                "mp4",
                Some("avc1.640028"),
                None,
                Some(1080),
                4_000_000,
            ),
            mk_fmt("248", "webm", Some("vp9"), None, Some(1080), 3_200_000),
            mk_fmt("140", "m4a", None, Some("mp4a.40.2"), None, 128_000),
            mk_fmt("251", "webm", None, Some("opus"), None, 160_000),
        ];
        let best = select_formats(&formats, FormatPreset::Best)?;
        match best {
            SelectedStream::VideoAndAudio { video, audio } => {
                assert_eq!(video.format_id, "137");
                assert_eq!(audio.format_id, "251");
            }
            other => return Err(format!("expected VideoAndAudio, got {other:?}").into()),
        }
        let prog = select_formats(&formats, FormatPreset::Progressive)?;
        match prog {
            SelectedStream::Progressive(fmt) => assert_eq!(fmt.format_id, "22"),
            other => return Err(format!("expected Progressive, got {other:?}").into()),
        }
        let capped = select_formats(&formats, FormatPreset::MaxHeight(720))?;
        match capped {
            SelectedStream::Progressive(fmt) => assert_eq!(fmt.format_id, "22"),
            other => return Err(format!("expected Progressive at 720p, got {other:?}").into()),
        }
        let audio = select_formats(&formats, FormatPreset::AudioOnly)?;
        match audio {
            SelectedStream::AudioOnly(fmt) => assert_eq!(fmt.format_id, "251"),
            other => return Err(format!("expected AudioOnly, got {other:?}").into()),
        }
        Ok(())
    }

    #[test]
    fn falls_back_to_expanded_hls_when_no_direct_formats_exist(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut hls_vid = mk_fmt(
            "270",
            "mp4",
            Some("avc1.640028"),
            None,
            Some(1080),
            3_000_000,
        );
        hls_vid.is_hls = true;
        let mut hls_aud = mk_fmt("234", "m4a", None, Some("mp4a.40.2"), None, 128_000);
        hls_aud.is_hls = true;

        let selected = select_formats(&[hls_vid, hls_aud], FormatPreset::Best)?;
        match selected {
            SelectedStream::VideoAndAudio { video, audio } => {
                assert_eq!(video.format_id, "270");
                assert!(video.is_hls);
                assert_eq!(audio.format_id, "234");
                assert!(audio.is_hls);
            }
            other => return Err(format!("expected HLS VideoAndAudio, got {other:?}").into()),
        }
        Ok(())
    }

    #[test]
    fn prefers_default_audio_over_higher_bitrate_dub_and_non_drc(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut dub_es = mk_fmt("251-0", "webm", None, Some("opus"), None, 180_000);
        dub_es.language = Some("es".to_string());
        dub_es.audio_track_id = Some("es.4".to_string());
        dub_es.is_default_audio = false;

        let mut def_drc = mk_fmt("251-drc-1", "webm", None, Some("opus"), None, 170_000);
        def_drc.language = Some("en".to_string());
        def_drc.audio_track_id = Some("en.4".to_string());
        def_drc.is_default_audio = true;
        def_drc.is_drc = true;

        let mut def_orig = mk_fmt("251-1", "webm", None, Some("opus"), None, 160_000);
        def_orig.language = Some("en".to_string());
        def_orig.audio_track_id = Some("en.4".to_string());
        def_orig.is_default_audio = true;
        def_orig.is_drc = false;

        let selected = select_formats(&[dub_es, def_drc, def_orig], FormatPreset::AudioOnly)?;
        match selected {
            SelectedStream::AudioOnly(fmt) => assert_eq!(fmt.format_id, "251-1"),
            other => return Err(format!("expected default non-DRC audio, got {other:?}").into()),
        }
        Ok(())
    }

    #[test]
    fn selects_explicit_format_id_and_pair() -> Result<(), Box<dyn std::error::Error>> {
        let formats = vec![
            mk_fmt(
                "137",
                "mp4",
                Some("avc1.640028"),
                None,
                Some(1080),
                4_000_000,
            ),
            mk_fmt("251-1", "webm", None, Some("opus"), None, 160_000),
        ];
        let pair = select_formats(&formats, FormatPreset::parse("137+251-1")?)?;
        match pair {
            SelectedStream::VideoAndAudio { video, audio } => {
                assert_eq!(video.format_id, "137");
                assert_eq!(audio.format_id, "251-1");
            }
            other => return Err(format!("expected VideoAndAudio, got {other:?}").into()),
        }
        let single = select_formats(&formats, FormatPreset::parse("251-1")?)?;
        match single {
            SelectedStream::AudioOnly(fmt) => assert_eq!(fmt.format_id, "251-1"),
            other => return Err(format!("expected AudioOnly, got {other:?}").into()),
        }
        Ok(())
    }

    #[test]
    fn parses_preset_strings() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(FormatPreset::parse("best")?, FormatPreset::Best);
        assert_eq!(
            FormatPreset::parse("progressive")?,
            FormatPreset::Progressive
        );
        assert_eq!(FormatPreset::parse("audio")?, FormatPreset::AudioOnly);
        assert_eq!(FormatPreset::parse("1080p")?, FormatPreset::MaxHeight(1080));
        assert_eq!(FormatPreset::parse("720")?, FormatPreset::MaxHeight(720));
        assert_eq!(
            FormatPreset::parse("137")?,
            FormatPreset::FormatId("137".to_string())
        );
        assert_eq!(
            FormatPreset::parse("137+251-0")?,
            FormatPreset::FormatPair {
                video_id: "137".to_string(),
                audio_id: "251-0".to_string(),
            }
        );
        assert!(FormatPreset::parse("nonsense").is_err());
        Ok(())
    }
}
