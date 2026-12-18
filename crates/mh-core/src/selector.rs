//! Format selection engine supporting best video+audio muxing, progressive stream
//! audio-only extraction, and maximum height constraints.
use mh_types::{MediaFormat, PluginError, PluginResult};
/// User-facing format selection presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatPreset {
    /// Best adaptive video + best audio (falls back to best progressive if needed
    Best,
    /// Best single-file progressive stream (video + audio already muxed).
    Progressive,
    /// Best audio-only stream (falls back to progressive if no audio-only exists)
    AudioOnly,
    /// Best video+audio capped at a maximum vertical resolution (e.g. `1080`, `72
    MaxHeight(u32),
}
impl FormatPreset {
    /// Parses CLI preset names such as `"best"`, `"progressive"`, `"audio"`, `"10
    pub fn parse(input: &str) -> PluginResult<Self> {
        let normalized = input.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "" | "best" | "bestvideo+bestaudio" => Ok(Self::Best),
            "progressive" | "single" | "muxed" => Ok(Self::Progressive),
            "audio" | "bestaudio" | "audio-only" => Ok(Self::AudioOnly),
            other => {
                let digits = other.trim_end_matches('p');
                if let Ok(height) = digits.parse::<u32>() {
                    if height >= 144 {
                        return Ok(Self::MaxHeight(height));
                    }
                }
                Err(PluginError::Other(format!(
"unknown format preset '{input}' (expected: best, progressive, audio, or <height>p)"
)))
            }
        }
    }
}
/// Output of [`select_formats`]: either a single stream or a video+audio pair to
#[derive(Debug, Clone, PartialEq)]
pub enum SelectedStream {
    /// Single-file stream containing both video and audio (no muxing needed).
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
/// HLS playlists are skipped when direct downloadable streams are available.
pub fn select_formats(
    formats: &[MediaFormat],
    preset: FormatPreset,
) -> PluginResult<SelectedStream> {
    let direct: Vec<&MediaFormat> = formats.iter().filter(|f| !f.is_hls).collect();
    if direct.is_empty() {
        return Err(PluginError::Unavailable {
            reason: "no direct downloadable formats available".to_string(),
        });
    }
    match preset {
        FormatPreset::Progressive => pick_best_progressive(&direct, None)
            .cloned()
            .map(SelectedStream::Progressive)
            .ok_or_else(|| PluginError::Unavailable {
                reason: "no progressive (video+audio) format available".to_string(),
            }),
        FormatPreset::AudioOnly => {
            if let Some(audio) = pick_best_audio(&direct) {
                return Ok(SelectedStream::AudioOnly(audio.clone()));
            }
            pick_best_progressive(&direct, None)
                .cloned()
                .map(SelectedStream::AudioOnly)
                .ok_or_else(|| PluginError::Unavailable {
                    reason: "no audio format available".to_string(),
                })
        }
        FormatPreset::Best => pick_best_video_and_audio(&direct, None),
        FormatPreset::MaxHeight(max_h) => pick_best_video_and_audio(&direct, Some(max_h)),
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
            // If a progressive stream matches or exceeds the adaptive video's qua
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
/// Composite ranking tuple: `(height, fps_int, codec_rank, container_rank, bitrat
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
/// Composite ranking tuple for audio: `(codec_rank, sample_rate, bitrate)`.
fn audio_score(fmt: &MediaFormat) -> (u8, u32, u64) {
    let codec_rank = match fmt.audio_codec.as_deref() {
        Some(c) if c.contains("opus") => 3,

        Some(c) if c.contains("mp4a") || c.contains("aac") => 2,
        _ => 1,
    };
    let sample_rate = fmt.audio_sample_rate.unwrap_or(0);
    let bitrate = fmt.bitrate_bps.unwrap_or(0);
    (codec_rank, sample_rate, bitrate)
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
            headers: BTreeMap::new(),
            provenance: FormatProvenance {
                client_name: "ANDROID_VR".to_string(),
                client_version: "1.60.19".to_string(),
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
        // Best picks 1080p H.264 + Opus audio.
        let best = select_formats(&formats, FormatPreset::Best)?;
        match best {
            SelectedStream::VideoAndAudio { video, audio } => {
                assert_eq!(video.format_id, "137");
                assert_eq!(audio.format_id, "251");
            }
            other => return Err(format!("expected VideoAndAudio, got {other:?}").into()),
        }
        // Progressive picks 720p single stream.
        let prog = select_formats(&formats, FormatPreset::Progressive)?;
        match prog {
            SelectedStream::Progressive(fmt) => assert_eq!(fmt.format_id, "22"),
            other => return Err(format!("expected Progressive, got {other:?}").into()),
        }
        // MaxHeight(720) picks progressive 720p directly instead of muxing.
        let capped = select_formats(&formats, FormatPreset::MaxHeight(720))?;
        match capped {
            SelectedStream::Progressive(fmt) => assert_eq!(fmt.format_id, "22"),
            other => return Err(format!("expected Progressive at 720p, got {other:?}").into()),
        }
        // AudioOnly picks Opus 251.
        let audio = select_formats(&formats, FormatPreset::AudioOnly)?;
        match audio {
            SelectedStream::AudioOnly(fmt) => assert_eq!(fmt.format_id, "251"),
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
        assert!(FormatPreset::parse("nonsense").is_err());
        Ok(())
    }
}
