//! Format selection engine supporting best video+audio muxing, progressive streams,
//! audio-only extraction, maximum height constraints, explicit format IDs (`137+251`),
//! `--audio-lang` selection, `--audio-codec` preference (Opus/AAC/MP3/FLAC),
//! multi-audio default-language & non-DRC prioritization, and HLS fallback.

use mh_types::{MediaFormat, PluginError, PluginResult};

mod expression;
pub use expression::{
    default_selector, select_with_expression, validate_selector, FormatSelection, SelectorError,
    SortKey, SortKeySpec, SortSpec, DEFAULT_SELECTOR,
};
use std::collections::BTreeSet;

/// User-facing audio codec preference used when ranking candidate audio streams.
///
/// Selecting [`AudioCodecPref::Aac`] prefers native `mp4a` (`m4a`) streams so
/// MP4 merges can stay lossless (`-c copy`) whenever possible. Choosing
/// [`AudioCodecPref::Mp3`] or [`AudioCodecPref::Flac`] selects the highest-quality
/// source audio track (Opus/AAC) for clean `ffmpeg` transcoding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AudioCodecPref {
    /// Default ranking (prefers Opus over AAC/M4A).
    #[default]
    Auto,
    /// Prefer Opus (`webm`) source audio streams.
    Opus,
    /// Prefer AAC (`mp4a` / `m4a`) source audio streams.
    Aac,
    /// Transcode target MP3 (picks highest-quality source audio).
    Mp3,
    /// Transcode target FLAC (picks highest-quality source audio).
    Flac,
}

impl AudioCodecPref {
    /// Parses a CLI audio codec specifier (`auto`, `copy`, `opus`, `aac`, `m4a`, `mp3`, `flac`).
    pub fn parse(input: &str) -> PluginResult<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "" | "auto" | "copy" => Ok(Self::Auto),
            "opus" => Ok(Self::Opus),
            "aac" | "m4a" | "mp4a" => Ok(Self::Aac),
            "mp3" => Ok(Self::Mp3),
            "flac" => Ok(Self::Flac),
            other => Err(PluginError::Other(format!(
                "unknown audio codec '{other}' (expected: copy, auto, opus, aac, m4a, mp3, flac)"
            ))),
        }
    }
}

/// Video codec preference used when ranking candidate video streams.
///
/// [`VideoCodecPref::AvoidAv1`] (enabled by `--weak-pc`) excludes software-decoded
/// AV1 (`av01`) streams whenever any hardware-friendly H.264 (`avc1`) or VP9 (`vp9`/`vp09`)
/// stream is available, protecting older iGPUs (e.g. Vega 11) and mobile ARM CPUs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VideoCodecPref {
    /// Default ranking (resolution primary; slight tie-breaker toward H.264/VP9).
    #[default]
    Auto,
    /// Exclude AV1 (`av01`) whenever non-AV1 video streams exist; fall back to AV1 only if needed.
    AvoidAv1,
}

fn is_av1_codec(fmt: &MediaFormat) -> bool {
    fmt.video_codec
        .as_deref()
        .map(|c| c.trim().to_ascii_lowercase().starts_with("av01"))
        .unwrap_or(false)
}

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
pub fn select_formats(
    formats: &[MediaFormat],
    preset: FormatPreset,
) -> PluginResult<SelectedStream> {
    select_formats_with_options(formats, preset, None, AudioCodecPref::Auto)
}

/// Selects the optimal format(s) from `formats` according to `preset` and an optional
/// preferred audio language (`--audio-lang`, e.g. `"en"`, `"es"`, `"ar"`, `"orig"`).
pub fn select_formats_with_lang(
    formats: &[MediaFormat],
    preset: FormatPreset,
    audio_lang: Option<&str>,
) -> PluginResult<SelectedStream> {
    select_formats_with_options(formats, preset, audio_lang, AudioCodecPref::Auto)
}

/// Selects the optimal format(s) from `formats` according to `preset`, optional
/// preferred audio language (`--audio-lang`), and audio codec preference (`--audio-codec`).
///
/// Explicit format IDs (`FormatId` / `FormatPair`) search across both direct and HLS
/// formats verbatim. For presets, direct HTTP streams are preferred over HLS when they
/// satisfy the preset and language constraint; if no direct stream qualifies, expanded
/// HLS formats are checked automatically.
pub fn select_formats_with_options(
    formats: &[MediaFormat],
    preset: FormatPreset,
    audio_lang: Option<&str>,
    audio_codec: AudioCodecPref,
) -> PluginResult<SelectedStream> {
    select_formats_with_prefs(
        formats,
        preset,
        audio_lang,
        audio_codec,
        VideoCodecPref::Auto,
    )
}

/// Selects the optimal format(s) from `formats` according to `preset`, optional
/// preferred audio language (`--audio-lang`), audio codec preference (`--audio-codec`),
/// and video codec preference (e.g. [`VideoCodecPref::AvoidAv1`] for `--weak-pc`).
pub fn select_formats_with_prefs(
    formats: &[MediaFormat],
    preset: FormatPreset,
    audio_lang: Option<&str>,
    audio_codec: AudioCodecPref,
    video_codec: VideoCodecPref,
) -> PluginResult<SelectedStream> {
    let lang = audio_lang.map(str::trim).filter(|s| !s.is_empty());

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
        if let Ok(selected) = select_from_pool(&direct, &preset, lang, audio_codec, video_codec) {
            return Ok(selected);
        }
    }

    // Prefer expanded HLS variants/audio tracks over an unparsed raw master entry (`format_id == "hls"`).
    let hls_expanded: Vec<&MediaFormat> = formats
        .iter()
        .filter(|f| f.is_hls && f.format_id != "hls")
        .collect();
    if !hls_expanded.is_empty() {
        if let Ok(selected) =
            select_from_pool(&hls_expanded, &preset, lang, audio_codec, video_codec)
        {
            return Ok(selected);
        }
    }

    // Last resort: raw unparsed HLS manifest if present (only when no specific audio language was requested).
    if lang.is_none() {
        let hls_all: Vec<&MediaFormat> = formats.iter().filter(|f| f.is_hls).collect();
        if !hls_all.is_empty() {
            return select_from_pool(&hls_all, &preset, None, audio_codec, video_codec);
        }
    }

    if let Some(req_lang) = lang {
        let available = collect_available_audio_langs(formats);
        let avail_str = if available.is_empty() {
            "none tagged".to_string()
        } else {
            available.join(", ")
        };
        return Err(PluginError::Unavailable {
            reason: format!(
                "no audio track matching language '{req_lang}' (available: {avail_str})"
            ),
        });
    }

    Err(PluginError::Unavailable {
        reason: "no downloadable formats available".to_string(),
    })
}

fn collect_available_audio_langs(formats: &[MediaFormat]) -> Vec<String> {
    let mut langs = BTreeSet::new();
    for f in formats {
        if f.has_audio {
            if let Some(l) = f
                .language
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                langs.insert(l.to_string());
            }
        }
    }
    langs.into_iter().collect()
}

fn format_matches_audio_lang(fmt: &MediaFormat, requested: &str) -> bool {
    let req = requested.trim().to_ascii_lowercase();
    if req.is_empty() || req == "any" || req == "*" {
        return true;
    }
    if req == "orig" || req == "original" || req == "default" {
        return fmt.is_default_audio;
    }
    let Some(lang) = fmt.language.as_deref() else {
        return false;
    };
    let lower = lang.trim().to_ascii_lowercase();
    lower == req || lower.starts_with(&format!("{req}-")) || lower.starts_with(&format!("{req}_"))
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

fn select_from_pool(
    pool: &[&MediaFormat],
    preset: &FormatPreset,
    audio_lang: Option<&str>,
    audio_codec: AudioCodecPref,
    video_codec: VideoCodecPref,
) -> PluginResult<SelectedStream> {
    match preset {
        FormatPreset::Progressive => pick_best_progressive(pool, None, audio_lang, video_codec)
            .cloned()
            .map(SelectedStream::Progressive)
            .ok_or_else(|| PluginError::Unavailable {
                reason: "no progressive (single-file video+audio) format available from JS-less clients; use 360p or best (requires ffmpeg)".to_string(),
            }),
        FormatPreset::AudioOnly => {
            if let Some(audio) = pick_best_audio(pool, audio_lang, audio_codec) {
                return Ok(SelectedStream::AudioOnly(audio.clone()));
            }
            pick_best_progressive(pool, None, audio_lang, video_codec)
                .cloned()
                .map(SelectedStream::AudioOnly)
                .ok_or_else(|| PluginError::Unavailable {
                    reason: "no audio format available".to_string(),
                })
        }
        FormatPreset::Best => {
            pick_best_video_and_audio(pool, None, audio_lang, audio_codec, video_codec)
        }
        FormatPreset::MaxHeight(max_h) => {
            pick_best_video_and_audio(pool, Some(*max_h), audio_lang, audio_codec, video_codec)
        }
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
    audio_lang: Option<&str>,
    audio_codec: AudioCodecPref,
    video_codec: VideoCodecPref,
) -> PluginResult<SelectedStream> {
    let best_video = pick_best_video_only(formats, max_height, video_codec);
    let best_audio = pick_best_audio(formats, audio_lang, audio_codec);
    let best_prog = pick_best_progressive(formats, max_height, audio_lang, video_codec);
    match (best_video, best_audio) {
        (Some(video), Some(audio)) => {
            // If a progressive stream matches or exceeds the adaptive video's quality
            // (and satisfies any requested audio language and default codec), prefer progressive.
            if audio_codec == AudioCodecPref::Auto {
                if let Some(prog) = best_prog {
                    if video_score(prog) >= video_score(video) {
                        return Ok(SelectedStream::Progressive(prog.clone()));
                    }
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
    video_codec: VideoCodecPref,
) -> Option<&'a MediaFormat> {
    let candidates: Vec<&'a MediaFormat> = formats
        .iter()
        .copied()
        .filter(|f| f.is_video_only())
        .filter(|f| match (max_height, f.height) {
            (Some(limit), Some(h)) => h <= limit,
            (Some(_), None) => false,
            (None, _) => true,
        })
        .collect();
    if video_codec == VideoCodecPref::AvoidAv1 {
        if let Some(best_non_av1) = candidates
            .iter()
            .copied()
            .filter(|f| !is_av1_codec(f))
            .max_by_key(|f| video_score(f))
        {
            return Some(best_non_av1);
        }
    }
    candidates.into_iter().max_by_key(|f| video_score(f))
}

fn pick_best_progressive<'a>(
    formats: &[&'a MediaFormat],
    max_height: Option<u32>,
    audio_lang: Option<&str>,
    video_codec: VideoCodecPref,
) -> Option<&'a MediaFormat> {
    // Prefer true single-file progressive (e.g. itag 18); HLS master/variants
    // also report video+audio but can be huge — only fall back to them.
    let non_hls: Vec<&MediaFormat> = formats.iter().copied().filter(|f| !f.is_hls).collect();
    let pool: &[&MediaFormat] = if non_hls.iter().any(|f| f.is_progressive()) {
        &non_hls
    } else {
        formats
    };
    let candidates: Vec<&'a MediaFormat> = pool
        .iter()
        .copied()
        .filter(|f| f.is_progressive())
        .filter(|f| f.format_id != "hls")
        .filter(|f| match audio_lang {
            Some(lang) => format_matches_audio_lang(f, lang),
            None => true,
        })
        .filter(|f| match (max_height, f.height) {
            (Some(limit), Some(h)) => h <= limit,
            (Some(_), None) => true,
            (None, _) => true,
        })
        .collect();
    if video_codec == VideoCodecPref::AvoidAv1 {
        if let Some(best_non_av1) = candidates
            .iter()
            .copied()
            .filter(|f| !is_av1_codec(f))
            .max_by_key(|f| video_score(f))
        {
            return Some(best_non_av1);
        }
    }
    candidates.into_iter().max_by_key(|f| video_score(f))
}

fn pick_best_audio<'a>(
    formats: &[&'a MediaFormat],
    audio_lang: Option<&str>,
    audio_codec: AudioCodecPref,
) -> Option<&'a MediaFormat> {
    formats
        .iter()
        .copied()
        .filter(|f| f.is_audio_only())
        .filter(|f| match audio_lang {
            Some(lang) => format_matches_audio_lang(f, lang),
            None => true,
        })
        .max_by_key(|f| audio_score(f, audio_codec))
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
/// `(is_default_audio, is_non_drc, codec_rank, bitrate, sample_rate)`.
///
/// Prioritizing `is_default_audio` ensures multi-audio dubbed videos always pick
/// the original/default language track rather than an arbitrary higher-bitrate dub,
/// and preferring `!is_drc` avoids dynamic-range-compressed tracks by default.
fn audio_score(fmt: &MediaFormat, pref: AudioCodecPref) -> (u8, u8, u8, u64, u32) {
    let default_rank = u8::from(fmt.is_default_audio);
    let non_drc_rank = u8::from(!fmt.is_drc);
    let codec = fmt.audio_codec.as_deref().unwrap_or("");
    let is_opus = codec.starts_with("opus");
    let is_aac = codec.starts_with("mp4a") || fmt.container.eq_ignore_ascii_case("m4a");
    let codec_rank = match pref {
        AudioCodecPref::Aac => {
            if is_aac {
                3
            } else if is_opus {
                2
            } else {
                1
            }
        }
        AudioCodecPref::Auto
        | AudioCodecPref::Opus
        | AudioCodecPref::Mp3
        | AudioCodecPref::Flac => {
            if is_opus {
                3
            } else if is_aac {
                2
            } else {
                1
            }
        }
    };
    let bitrate = fmt.bitrate_bps.unwrap_or(0);
    let sample_rate = fmt.audio_sample_rate.unwrap_or(0);
    (default_rank, non_drc_rank, codec_rank, bitrate, sample_rate)
}

#[cfg(test)]
#[allow(clippy::panic, clippy::assertions_on_constants)]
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
            url: format!("https://example.com/{id}.{container}"),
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
            dynamic_range: None,
            quality_label: None,
            has_video: vcodec.is_some(),
            has_audio: acodec.is_some(),
            is_hls: false,
            language: None,
            audio_track_id: None,
            is_default_audio: false,
            is_drc: false,
            send_cookies: false,
            resume_key: None,
            headers: BTreeMap::new(),
            provenance: FormatProvenance {
                client_name: "TEST".to_string(),
                client_version: "1.0".to_string(),
                extracted_at_unix: 1_700_000_000,
                direct_url: true,
                note: None,
            },
        }
    }

    #[test]
    fn selects_best_progressive_capped_and_audio() -> Result<(), Box<dyn std::error::Error>> {
        let formats = vec![
            mk_fmt("18", "mp4", Some("avc1"), Some("mp4a"), Some(360), 500_000),
            mk_fmt("136", "mp4", Some("avc1"), None, Some(720), 1_500_000),
            mk_fmt("137", "mp4", Some("avc1"), None, Some(1080), 3_000_000),
            mk_fmt("140", "m4a", None, Some("mp4a"), None, 128_000),
            mk_fmt("251", "webm", None, Some("opus"), None, 160_000),
        ];

        let best = select_formats(&formats, FormatPreset::Best)?;
        match best {
            SelectedStream::VideoAndAudio { video, audio } => {
                assert_eq!(video.format_id, "137");
                assert_eq!(audio.format_id, "251");
            }
            other => {
                assert!(false, "expected VideoAndAudio, got {other:?}");
                return Ok(());
            }
        }

        let prog = select_formats(&formats, FormatPreset::Progressive)?;
        assert!(matches!(prog, SelectedStream::Progressive(f) if f.format_id == "18"));

        let capped = select_formats(&formats, FormatPreset::MaxHeight(720))?;
        assert!(
            matches!(capped, SelectedStream::VideoAndAudio { video, .. } if video.format_id == "136")
        );

        let audio = select_formats(&formats, FormatPreset::AudioOnly)?;
        assert!(matches!(audio, SelectedStream::AudioOnly(f) if f.format_id == "251"));
        Ok(())
    }

    #[test]
    fn prefers_aac_audio_when_audio_codec_pref_is_aac() -> Result<(), Box<dyn std::error::Error>> {
        let formats = vec![
            mk_fmt("137", "mp4", Some("avc1"), None, Some(1080), 3_000_000),
            mk_fmt("140", "m4a", None, Some("mp4a.40.2"), None, 128_000),
            mk_fmt("251", "webm", None, Some("opus"), None, 160_000),
        ];

        let selected =
            select_formats_with_options(&formats, FormatPreset::Best, None, AudioCodecPref::Aac)?;
        match selected {
            SelectedStream::VideoAndAudio { video, audio } => {
                assert_eq!(video.format_id, "137");
                assert_eq!(audio.format_id, "140");
            }
            other => {
                assert!(false, "expected AAC VideoAndAudio, got {other:?}");
                return Ok(());
            }
        }

        let audio_only = select_formats_with_options(
            &formats,
            FormatPreset::AudioOnly,
            None,
            AudioCodecPref::Aac,
        )?;
        assert!(matches!(audio_only, SelectedStream::AudioOnly(f) if f.format_id == "140"));
        assert_eq!(AudioCodecPref::parse("m4a")?, AudioCodecPref::Aac);
        assert_eq!(AudioCodecPref::parse("mp3")?, AudioCodecPref::Mp3);
        assert_eq!(AudioCodecPref::parse("flac")?, AudioCodecPref::Flac);
        assert!(AudioCodecPref::parse("wav-invalid").is_err());
        Ok(())
    }

    #[test]
    fn falls_back_to_expanded_hls_when_no_direct_formats_exist(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut hls_vid = mk_fmt("299", "ts", Some("avc1"), None, Some(1080), 4_000_000);
        hls_vid.is_hls = true;
        let mut hls_aud = mk_fmt("234", "m4a", None, Some("mp4a"), None, 128_000);
        hls_aud.is_hls = true;

        let selected = select_formats(&[hls_vid, hls_aud], FormatPreset::Best)?;
        match selected {
            SelectedStream::VideoAndAudio { video, audio } => {
                assert_eq!(video.format_id, "299");
                assert_eq!(audio.format_id, "234");
                assert!(video.is_hls);
            }
            other => {
                assert!(false, "expected HLS VideoAndAudio, got {other:?}");
                return Ok(());
            }
        }
        Ok(())
    }

    #[test]
    fn prefers_default_audio_over_higher_bitrate_dub_and_non_drc(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut dub_es = mk_fmt("251-1", "webm", None, Some("opus"), None, 192_000);
        dub_es.language = Some("es".to_string());
        dub_es.is_default_audio = false;

        let mut def_drc = mk_fmt("251-drc", "webm", None, Some("opus"), None, 160_000);
        def_drc.language = Some("en".to_string());
        def_drc.is_default_audio = true;
        def_drc.is_drc = true;

        let mut def_orig = mk_fmt("251-0", "webm", None, Some("opus"), None, 128_000);
        def_orig.language = Some("en".to_string());
        def_orig.is_default_audio = true;
        def_orig.is_drc = false;

        let selected = select_formats(&[dub_es, def_drc, def_orig], FormatPreset::AudioOnly)?;
        assert!(
            matches!(selected, SelectedStream::AudioOnly(f) if f.format_id == "251-0"),
            "expected default non-DRC English audio 251-0"
        );
        Ok(())
    }

    #[test]
    fn selects_explicit_format_id_and_pair() -> Result<(), Box<dyn std::error::Error>> {
        let formats = vec![
            mk_fmt("137", "mp4", Some("avc1"), None, Some(1080), 3_000_000),
            mk_fmt("251-0", "webm", None, Some("opus"), None, 160_000),
            mk_fmt("251-1", "webm", None, Some("opus"), None, 128_000),
        ];
        let pair = select_formats(&formats, FormatPreset::parse("137+251-1")?)?;
        match pair {
            SelectedStream::VideoAndAudio { video, audio } => {
                assert_eq!(video.format_id, "137");
                assert_eq!(audio.format_id, "251-1");
            }
            other => {
                assert!(false, "expected VideoAndAudio pair, got {other:?}");
                return Ok(());
            }
        }
        let single = select_formats(&formats, FormatPreset::parse("251-1")?)?;
        assert!(matches!(single, SelectedStream::AudioOnly(f) if f.format_id == "251-1"));
        Ok(())
    }

    #[test]
    fn selects_requested_audio_language_and_prefers_non_drc(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let vid = mk_fmt("137", "mp4", Some("avc1"), None, Some(1080), 3_000_000);
        let mut en = mk_fmt("251-0", "webm", None, Some("opus"), None, 160_000);
        en.language = Some("en".to_string());
        en.is_default_audio = true;

        let mut es_drc = mk_fmt("251-1-drc", "webm", None, Some("opus"), None, 160_000);
        es_drc.language = Some("es-419".to_string());
        es_drc.is_drc = true;

        let mut es = mk_fmt("251-1", "webm", None, Some("opus"), None, 128_000);
        es.language = Some("es-419".to_string());
        es.is_drc = false;

        let selected =
            select_formats_with_lang(&[vid, en, es_drc, es], FormatPreset::Best, Some("es"))?;
        match selected {
            SelectedStream::VideoAndAudio { video, audio } => {
                assert_eq!(video.format_id, "137");
                assert_eq!(audio.format_id, "251-1");
            }
            other => {
                assert!(false, "expected Spanish VideoAndAudio, got {other:?}");
                return Ok(());
            }
        }
        Ok(())
    }

    #[test]
    fn selects_orig_default_audio_language() -> Result<(), Box<dyn std::error::Error>> {
        let mut dub_fr = mk_fmt("251-2", "webm", None, Some("opus"), None, 192_000);
        dub_fr.language = Some("fr".to_string());
        let mut orig_en = mk_fmt("251-0", "webm", None, Some("opus"), None, 128_000);
        orig_en.language = Some("en".to_string());
        orig_en.is_default_audio = true;

        let selected =
            select_formats_with_lang(&[dub_fr, orig_en], FormatPreset::AudioOnly, Some("orig"))?;
        assert!(matches!(selected, SelectedStream::AudioOnly(f) if f.format_id == "251-0"));
        Ok(())
    }

    #[test]
    fn errors_cleanly_when_requested_audio_language_is_unavailable() {
        let mut en = mk_fmt("251-0", "webm", None, Some("opus"), None, 160_000);
        en.language = Some("en".to_string());
        en.is_default_audio = true;

        let err = select_formats_with_lang(&[en], FormatPreset::AudioOnly, Some("ja"));
        match err {
            Err(PluginError::Unavailable { reason }) => {
                assert!(reason.contains("ja"), "reason: {reason}");
                assert!(reason.contains("en"), "reason: {reason}");
            }
            other => {
                assert!(
                    false,
                    "expected Unavailable listing available languages, got {other:?}"
                );
            }
        }
    }

    #[test]
    fn parses_presets_and_explicit_ids() -> Result<(), Box<dyn std::error::Error>> {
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

    #[test]
    fn weak_pc_avoid_av1_picks_h264_or_vp9_and_falls_back_when_av1_only(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let formats = vec![
            mk_fmt(
                "399",
                "mp4",
                Some("av01.0.08M.08"),
                None,
                Some(1080),
                4_000_000,
            ),
            mk_fmt(
                "136",
                "mp4",
                Some("avc1.64001f"),
                None,
                Some(720),
                1_800_000,
            ),
            mk_fmt("251", "webm", None, Some("opus"), None, 160_000),
        ];

        // Default Auto picks highest resolution (1080p AV1).
        let auto_sel = select_formats_with_prefs(
            &formats,
            FormatPreset::Best,
            None,
            AudioCodecPref::Auto,
            VideoCodecPref::Auto,
        )?;
        assert!(
            matches!(auto_sel, SelectedStream::VideoAndAudio { video, .. } if video.format_id == "399")
        );

        // AvoidAv1 skips 1080p AV1 and chooses 720p H.264 for hardware decode on Vega 11 / Termux.
        let weak_sel = select_formats_with_prefs(
            &formats,
            FormatPreset::Best,
            None,
            AudioCodecPref::Auto,
            VideoCodecPref::AvoidAv1,
        )?;
        assert!(
            matches!(weak_sel, SelectedStream::VideoAndAudio { video, .. } if video.format_id == "136")
        );

        // If only AV1 exists, AvoidAv1 falls back gracefully rather than failing.
        let av1_only = vec![
            mk_fmt(
                "399",
                "mp4",
                Some("av01.0.08M.08"),
                None,
                Some(1080),
                4_000_000,
            ),
            mk_fmt("251", "webm", None, Some("opus"), None, 160_000),
        ];
        let fallback_sel = select_formats_with_prefs(
            &av1_only,
            FormatPreset::Best,
            None,
            AudioCodecPref::Auto,
            VideoCodecPref::AvoidAv1,
        )?;
        assert!(
            matches!(fallback_sel, SelectedStream::VideoAndAudio { video, .. } if video.format_id == "399")
        );
        Ok(())
    }
}
