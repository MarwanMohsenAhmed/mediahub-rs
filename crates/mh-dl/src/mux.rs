//! `ffmpeg` invocation for atomic lossless (`-c copy`) or audio-transcoded video + audio
//! muxing, explicit container choice (`--merge-format mp4|mkv|webm`), audio codec choice
//! (`--audio-codec copy|opus|aac|mp3|flac`), clip section trimming (`--download-sections`),
//! and optional subtitle and chapter metadata embedding.

use mh_types::{classify_io_error, Chapter, PluginError, PluginResult};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::fs;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tracing::{debug, warn};

use crate::downloader::io::replace_file_atomic;

static MUX_SEQ: AtomicU64 = AtomicU64::new(0);

const MAX_FFMPEG_STDERR_BYTES: usize = 64 * 1024;
const DEFAULT_FFMPEG_TIMEOUT_SECS: u64 = 3600;

struct TempFilesGuard {
    paths: Vec<PathBuf>,
    disarmed: bool,
}

impl TempFilesGuard {
    fn new(paths: Vec<PathBuf>) -> Self {
        Self {
            paths,
            disarmed: false,
        }
    }
    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for TempFilesGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            for p in &self.paths {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

fn sanitize_ffmpeg_input_path(path: &Path) -> String {
    let raw = path.display().to_string();
    if raw.starts_with('-') {
        format!("./{raw}")
    } else {
        raw
    }
}

/// Target output container requested via `--merge-format`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MergeFormat {
    /// Automatically pick `.mp4` for MP4+M4A/MP4 pairs and `.mkv` otherwise.
    #[default]
    Auto,
    /// Force `.mp4` container (`+faststart`, `mov_text` subtitles).
    Mp4,
    /// Force `.mkv` (Matroska) container.
    Mkv,
    /// Force `.webm` container.
    Webm,
}

impl MergeFormat {
    /// Parses a CLI `--merge-format` value (`auto`, `mp4`, `mkv`, `webm`).
    pub fn parse(input: &str) -> PluginResult<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Self::Auto),
            "mp4" => Ok(Self::Mp4),
            "mkv" | "matroska" => Ok(Self::Mkv),
            "webm" => Ok(Self::Webm),
            other => Err(PluginError::Other(format!(
                "unknown merge format '{other}' (expected: auto, mp4, mkv, webm)"
            ))),
        }
    }

    /// Returns the explicit file extension, or `None` when [`Self::Auto`].
    pub fn extension(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Mp4 => Some("mp4"),
            Self::Mkv => Some("mkv"),
            Self::Webm => Some("webm"),
        }
    }
}

/// Target audio codec requested via `--audio-codec`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AudioCodecChoice {
    /// Lossless stream copy (`-c:a copy`).
    #[default]
    Copy,
    /// Encode or copy Opus (`libopus` @ 160k).
    Opus,
    /// Encode AAC (`aac` @ 192k, broadly compatible with MP4 players).
    Aac,
    /// Encode MP3 (`libmp3lame` VBR `-q:a 2`).
    Mp3,
    /// Encode lossless FLAC (`flac`).
    Flac,
}

impl AudioCodecChoice {
    /// Parses a CLI `--audio-codec` value (`copy`, `auto`, `opus`, `aac`, `m4a`, `mp3`, `flac`).
    pub fn parse(input: &str) -> PluginResult<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "" | "copy" | "auto" => Ok(Self::Copy),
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

/// A single time-range clip section (`--download-sections "*START-END"`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeSection {
    /// Optional start offset in seconds (`None` means start of media `0.0`).
    pub start_secs: Option<f64>,
    /// Optional end offset in seconds (`None` means end of media / `inf`).
    pub end_secs: Option<f64>,
}

/// Parses a `yt-dlp`-compatible section specification such as:
/// - `"*00:10-00:45"` or `"00:10-00:45"`
/// - `"*1:02:03.5-1:05:00"`
/// - `"*10-45"`
/// - `"*-00:30"` (from 0 to 30 seconds)
/// - `"*01:00-inf"` (from 60 seconds to end of stream)
pub fn parse_download_section(spec: &str) -> PluginResult<TimeSection> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(PluginError::Other(
            "empty --download-sections specification (expected e.g. '*00:10-00:45')".to_string(),
        ));
    }
    let body = trimmed.strip_prefix('*').unwrap_or(trimmed).trim();
    let (start_raw, end_raw) = body.split_once('-').ok_or_else(|| {
        PluginError::Other(format!(
            "invalid --download-sections '{spec}' (expected '*START-END', e.g. '*00:10-00:45')"
        ))
    })?;

    let start_s = start_raw.trim();
    let end_s = end_raw.trim();

    let start_secs = if start_s.is_empty() {
        None
    } else {
        Some(parse_section_timestamp(start_s).ok_or_else(|| {
            PluginError::Other(format!(
                "invalid section start timestamp '{start_s}' in '{spec}'"
            ))
        })?)
    };

    let end_secs = if end_s.is_empty() || end_s.eq_ignore_ascii_case("inf") {
        None
    } else {
        Some(parse_section_timestamp(end_s).ok_or_else(|| {
            PluginError::Other(format!(
                "invalid section end timestamp '{end_s}' in '{spec}'"
            ))
        })?)
    };

    if start_secs.is_none() && end_secs.is_none() {
        return Err(PluginError::Other(format!(
            "section '{spec}' must specify at least a start or end timestamp"
        )));
    }
    if let (Some(s), Some(e)) = (start_secs, end_secs) {
        if e <= s {
            return Err(PluginError::Other(format!(
                "section end ({e}s) must be greater than start ({s}s) in '{spec}'"
            )));
        }
    }

    Ok(TimeSection {
        start_secs,
        end_secs,
    })
}

fn parse_section_timestamp(raw: &str) -> Option<f64> {
    let parts: Vec<&str> = raw.split(':').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let secs = match parts.as_slice() {
        [s] => s.parse::<f64>().ok()?,
        [m, s] => {
            let mins = m.parse::<u64>().ok()? as f64;
            let sec = s.parse::<f64>().ok()?;
            mins * 60.0 + sec
        }
        [h, m, s] => {
            let hrs = h.parse::<u64>().ok()? as f64;
            let mins = m.parse::<u64>().ok()? as f64;
            let sec = s.parse::<f64>().ok()?;
            hrs * 3600.0 + mins * 60.0 + sec
        }
        _ => return None,
    };
    if secs.is_finite() && secs >= 0.0 {
        Some(secs)
    } else {
        None
    }
}

/// Formats a floating-point second offset cleanly for `ffmpeg -ss` / `-to`.
pub fn format_ffmpeg_time(secs: f64) -> String {
    let clamped = if secs.is_finite() && secs >= 0.0 {
        secs
    } else {
        0.0
    };
    format!("{clamped:.3}")
}

/// A downloaded subtitle file to embed into the output container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbedSubtitle {
    pub path: PathBuf,
    pub lang: String,
    pub title: Option<String>,
}

/// Optional metadata, subtitle streams, container/codec overrides, and clip section
/// applied during atomic `ffmpeg` muxing or remuxing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MuxExtras {
    pub chapters: Vec<Chapter>,
    pub subtitles: Vec<EmbedSubtitle>,
    pub merge_format: MergeFormat,
    pub audio_codec: AudioCodecChoice,
    pub section: Option<TimeSection>,
}

impl MuxExtras {
    /// Returns `true` when there are no chapters, subtitles, codec overrides, container
    /// overrides, or clip sections requiring an `ffmpeg` remux pass.
    pub fn is_empty(&self) -> bool {
        self.chapters.is_empty()
            && self.subtitles.is_empty()
            && self.merge_format == MergeFormat::Auto
            && self.audio_codec == AudioCodecChoice::Copy
            && self.section.is_none()
    }
}

/// Selects a compatible output container extension for lossless muxing.
///
/// Uses `.mp4` when both tracks are MP4/M4A compatible; otherwise falls back to
/// `.mkv` which cleanly supports VP9/AV1/TS + Opus without re-encoding.
pub fn choose_mux_extension(video_container: &str, audio_container: &str) -> &'static str {
    choose_mux_extension_with_pref(video_container, audio_container, MergeFormat::Auto)
}

/// Selects the output container extension honoring an explicit [`MergeFormat`] override.
pub fn choose_mux_extension_with_pref(
    video_container: &str,
    audio_container: &str,
    merge_format: MergeFormat,
) -> &'static str {
    if let Some(ext) = merge_format.extension() {
        return ext;
    }
    let v = video_container.to_ascii_lowercase();
    let a = audio_container.to_ascii_lowercase();
    if v == "mp4" && (a == "m4a" || a == "mp4") {
        "mp4"
    } else if v == "webm" && a == "webm" {
        "webm"
    } else {
        "mkv"
    }
}

#[derive(Debug, Clone, Copy)]
enum NativeMuxKind {
    Webm,
    Mp4,
}

fn native_mux_kind(
    video_path: &Path,
    audio_path: &Path,
    output_path: &Path,
    extras: &MuxExtras,
) -> Option<NativeMuxKind> {
    let ext = |p: &Path| {
        p.extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
    };
    if !extras.chapters.is_empty()
        || !extras.subtitles.is_empty()
        || extras.audio_codec != AudioCodecChoice::Copy
        || extras.section.is_some()
    {
        return None;
    }
    let out = ext(output_path)?;
    let video = ext(video_path)?;
    let audio = ext(audio_path)?;
    if out == "webm" && video == "webm" && audio == "webm" {
        Some(NativeMuxKind::Webm)
    } else if out == "mp4"
        && (video == "mp4" || video == "m4v")
        && (audio == "m4a" || audio == "mp4" || audio == "m4v")
    {
        Some(NativeMuxKind::Mp4)
    } else {
        None
    }
}

/// Returns the target file extension for an audio-only download given `source_ext`
/// and the user's [`AudioCodecChoice`].
pub fn audio_output_extension(source_ext: &str, audio_codec: AudioCodecChoice) -> &str {
    match audio_codec {
        AudioCodecChoice::Copy => source_ext,
        AudioCodecChoice::Opus => "opus",
        AudioCodecChoice::Aac => "m4a",
        AudioCodecChoice::Mp3 => "mp3",
        AudioCodecChoice::Flac => "flac",
    }
}

/// Muxes separate `video_path` and `audio_path` files into `output_path` atomically.
pub async fn mux_video_audio(
    ffmpeg_bin: &str,
    video_path: &Path,
    audio_path: &Path,
    output_path: &Path,
) -> PluginResult<()> {
    mux_video_audio_with_extras(
        ffmpeg_bin,
        video_path,
        audio_path,
        output_path,
        &MuxExtras::default(),
        None,
    )
    .await
}

/// Muxes separate `video_path` and `audio_path` files into `output_path` atomically,
/// optionally embedding chapters/subtitles, overriding container/audio codec, or trimming a section.
pub async fn mux_video_audio_with_extras(
    ffmpeg_bin: &str,
    video_path: &Path,
    audio_path: &Path,
    output_path: &Path,
    extras: &MuxExtras,
    duration_secs: Option<u64>,
) -> PluginResult<()> {
    if let Some(kind) = native_mux_kind(video_path, audio_path, output_path, extras) {
        let native_tmp = make_atomic_mux_tmp_path(output_path);
        let mut native_guard = TempFilesGuard::new(vec![native_tmp.clone()]);
        let video = video_path.to_path_buf();
        let audio = audio_path.to_path_buf();
        let tmp = native_tmp.clone();
        let res = tokio::task::spawn_blocking(move || match kind {
            NativeMuxKind::Webm => mh_mux::merge_webm(&video, &audio, &tmp),
            NativeMuxKind::Mp4 => mh_mux::merge_mp4(&video, &audio, &tmp),
        })
        .await
        .map_err(|err| PluginError::Other(format!("native mux task failed: {err}")))?;
        match res {
            Ok(()) => {
                if let Err(err) = replace_file_atomic(&native_tmp, output_path).await {
                    let _ = fs::remove_file(&native_tmp).await;
                    return Err(PluginError::Other(format!(
                        "failed committing native-muxed output {} to {}: {err}",
                        native_tmp.display(),
                        output_path.display()
                    )));
                }
                native_guard.disarm();
                return Ok(());
            }
            Err(err) => {
                // Drop native_guard immediately so the failed temp file is deleted before ffmpeg runs.
                drop(native_guard);
                warn!(
                    error = %err,
                    kind = ?kind,
                    "native copy-merge unavailable for these inputs; falling back to ffmpeg"
                );
            }
        }
    }
    let tmp_path = make_atomic_mux_tmp_path(output_path);
    let effective_chapters = clip_chapters_for_section(&extras.chapters, extras.section);
    let ffmeta_path =
        write_chapters_ffmeta(output_path, &effective_chapters, duration_secs).await?;
    let mut tmp_guard = TempFilesGuard::new(vec![tmp_path.clone()]);
    let meta_guard = TempFilesGuard::new(ffmeta_path.iter().cloned().collect());
    let args = build_ffmpeg_args(
        &[video_path, audio_path],
        &extras.subtitles,
        ffmeta_path.as_deref(),
        extras.audio_codec,
        extras.section,
        false,
        &tmp_path,
        output_path,
    );

    let res = run_ffmpeg_and_commit(ffmpeg_bin, &args, &tmp_path, output_path).await;
    if res.is_ok() {
        tmp_guard.disarm();
    }
    drop(meta_guard);
    res
}

/// Remuxes or transcodes a single media file (progressive or audio-only) atomically
/// to embed chapters/subtitles, switch container/audio codec, or trim a clip section.
pub async fn remux_single_with_extras(
    ffmpeg_bin: &str,
    input_path: &Path,
    output_path: &Path,
    extras: &MuxExtras,
    duration_secs: Option<u64>,
) -> PluginResult<()> {
    if extras.is_empty() && input_path == output_path {
        return Ok(());
    }
    let tmp_path = make_atomic_mux_tmp_path(output_path);
    let effective_chapters = clip_chapters_for_section(&extras.chapters, extras.section);
    let ffmeta_path =
        write_chapters_ffmeta(output_path, &effective_chapters, duration_secs).await?;
    let mut tmp_guard = TempFilesGuard::new(vec![tmp_path.clone()]);
    let meta_guard = TempFilesGuard::new(ffmeta_path.iter().cloned().collect());
    let is_audio_only_ext = output_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("mp3")
                || ext.eq_ignore_ascii_case("flac")
                || ext.eq_ignore_ascii_case("opus")
                || ext.eq_ignore_ascii_case("m4a")
        });
    let args = build_ffmpeg_args(
        &[input_path],
        &extras.subtitles,
        ffmeta_path.as_deref(),
        extras.audio_codec,
        extras.section,
        is_audio_only_ext,
        &tmp_path,
        output_path,
    );

    let res = run_ffmpeg_and_commit(ffmpeg_bin, &args, &tmp_path, output_path).await;
    if res.is_ok() {
        tmp_guard.disarm();
    }
    drop(meta_guard);
    res
}

fn clip_chapters_for_section(chapters: &[Chapter], section: Option<TimeSection>) -> Vec<Chapter> {
    let Some(sec) = section else {
        return chapters.to_vec();
    };
    let start_offset = sec.start_secs.unwrap_or(0.0).floor() as u64;
    let end_limit = sec.end_secs.map(|e| e.ceil() as u64);
    let mut out = Vec::new();
    for ch in chapters {
        let ch_end = ch.end_secs.unwrap_or(u64::MAX);
        if ch_end <= start_offset {
            continue;
        }
        if let Some(limit) = end_limit {
            if ch.start_secs >= limit {
                continue;
            }
        }
        let shifted_start = ch.start_secs.saturating_sub(start_offset);
        let shifted_end = ch.end_secs.map(|e| {
            let capped = end_limit.map_or(e, |lim| e.min(lim));
            capped.saturating_sub(start_offset)
        });
        out.push(Chapter {
            title: ch.title.clone(),
            start_secs: shifted_start,
            end_secs: shifted_end,
        });
    }
    out
}

async fn write_chapters_ffmeta(
    output_path: &Path,
    chapters: &[Chapter],
    duration_secs: Option<u64>,
) -> PluginResult<Option<PathBuf>> {
    if chapters.is_empty() {
        return Ok(None);
    }
    let content = build_ffmetadata_chapters(chapters, duration_secs);
    let seq = MUX_SEQ.fetch_add(1, Ordering::Relaxed);
    let meta_name = format!(
        "{}.chapters.{}.{}.ffmeta",
        output_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("mh"),
        std::process::id(),
        seq
    );
    let meta_path = match output_path.parent() {
        Some(p) => p.join(meta_name),
        None => PathBuf::from(meta_name),
    };
    fs::write(&meta_path, content.as_bytes())
        .await
        .map_err(classify_io_error)?;
    Ok(Some(meta_path))
}

/// Builds an `FFMETADATA1` chapter metadata file string for `ffmpeg -i <file> -map_metadata <idx>`.
pub fn build_ffmetadata_chapters(chapters: &[Chapter], total_duration_secs: Option<u64>) -> String {
    let mut out = String::from(";FFMETADATA1\n");
    for (idx, ch) in chapters.iter().enumerate() {
        let start_ms = ch.start_secs.saturating_mul(1000);
        let end_secs = ch
            .end_secs
            .or_else(|| chapters.get(idx + 1).map(|next| next.start_secs))
            .or(total_duration_secs)
            .unwrap_or_else(|| ch.start_secs.saturating_add(1));
        let end_ms =
            (end_secs.max(ch.start_secs).saturating_mul(1000)).max(start_ms.saturating_add(1));
        out.push_str("[CHAPTER]\nTIMEBASE=1/1000\n");
        use std::fmt::Write as _;
        let _ = writeln!(&mut out, "START={start_ms}");
        let _ = writeln!(&mut out, "END={end_ms}");
        let _ = writeln!(&mut out, "title={}", escape_ffmeta_value(&ch.title));
    }
    out
}

fn escape_ffmeta_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' | '=' | ';' | '#' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' => out.push_str("\\\n"),
            '\r' => {}
            other => out.push(other),
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn build_ffmpeg_args(
    media_inputs: &[&Path],
    subtitles: &[EmbedSubtitle],
    ffmeta_path: Option<&Path>,
    audio_codec: AudioCodecChoice,
    section: Option<TimeSection>,
    audio_only_output: bool,
    tmp_path: &Path,
    output_path: &Path,
) -> Vec<String> {
    let mut args = vec![
        "-nostdin".to_string(),
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-protocol_whitelist".to_string(),
        "file,pipe".to_string(),
        "-y".to_string(),
    ];

    let start_ss = section.and_then(|sec| sec.start_secs);
    for input in media_inputs {
        if let Some(start) = start_ss {
            args.push("-ss".to_string());
            args.push(format_ffmpeg_time(start));
        }
        args.push("-i".to_string());
        args.push(sanitize_ffmpeg_input_path(input));
    }

    let first_sub_idx = media_inputs.len();
    for sub in subtitles {
        args.push("-i".to_string());
        args.push(sanitize_ffmpeg_input_path(&sub.path));
    }

    let ffmeta_idx = ffmeta_path.map(|meta| {
        let idx = first_sub_idx + subtitles.len();
        args.push("-i".to_string());
        args.push(sanitize_ffmpeg_input_path(meta));
        idx
    });

    // Map primary media streams explicitly when extras are present so ffmpeg includes all tracks.
    if !subtitles.is_empty() || ffmeta_idx.is_some() {
        if media_inputs.len() == 2 {
            args.push("-map".to_string());
            args.push("0:v?".to_string());
            args.push("-map".to_string());
            args.push("1:a?".to_string());
        } else {
            if !audio_only_output {
                args.push("-map".to_string());
                args.push("0:v?".to_string());
            }
            args.push("-map".to_string());
            args.push("0:a?".to_string());
        }
        for (i, _) in subtitles.iter().enumerate() {
            args.push("-map".to_string());
            args.push(format!("{}:0", first_sub_idx + i));
        }
        if let Some(meta_idx) = ffmeta_idx {
            args.push("-map_metadata".to_string());
            args.push(meta_idx.to_string());
            args.push("-map_chapters".to_string());
            args.push(meta_idx.to_string());
        }
    }

    if audio_only_output {
        args.push("-vn".to_string());
    }

    let is_mp4 = output_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("mp4")
                || ext.eq_ignore_ascii_case("m4v")
                || ext.eq_ignore_ascii_case("mov")
                || ext.eq_ignore_ascii_case("m4a")
        });
    let is_webm = output_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("webm"));

    if subtitles.is_empty()
        && audio_codec == AudioCodecChoice::Copy
        && !audio_only_output
        && section.is_none()
    {
        args.push("-c".to_string());
        args.push("copy".to_string());
    } else {
        if !audio_only_output {
            args.push("-c:v".to_string());
            if section.is_some() {
                if is_webm {
                    args.push("libvpx-vp9".to_string());
                    args.push("-crf".to_string());
                    args.push("30".to_string());
                    args.push("-b:v".to_string());
                    args.push("0".to_string());
                } else {
                    args.push("libx264".to_string());
                    args.push("-preset".to_string());
                    args.push("veryfast".to_string());
                    args.push("-crf".to_string());
                    args.push("18".to_string());
                }
            } else {
                args.push("copy".to_string());
            }
        }
        match audio_codec {
            AudioCodecChoice::Copy => {
                args.push("-c:a".to_string());
                args.push("copy".to_string());
            }
            AudioCodecChoice::Aac => {
                args.push("-c:a".to_string());
                args.push("aac".to_string());
                args.push("-b:a".to_string());
                args.push("192k".to_string());
            }
            AudioCodecChoice::Opus => {
                args.push("-c:a".to_string());
                args.push("libopus".to_string());
                args.push("-b:a".to_string());
                args.push("160k".to_string());
            }
            AudioCodecChoice::Mp3 => {
                args.push("-c:a".to_string());
                args.push("libmp3lame".to_string());
                args.push("-q:a".to_string());
                args.push("2".to_string());
            }
            AudioCodecChoice::Flac => {
                args.push("-c:a".to_string());
                args.push("flac".to_string());
            }
        }
        if !subtitles.is_empty() {
            args.push("-c:s".to_string());
            if is_mp4 {
                args.push("mov_text".to_string());
            } else if is_webm {
                args.push("webvtt".to_string());
            } else {
                args.push("copy".to_string());
            }
            for (i, sub) in subtitles.iter().enumerate() {
                let lang_code = normalize_ffmpeg_lang(&sub.lang);
                args.push(format!("-metadata:s:s:{i}"));
                args.push(format!("language={lang_code}"));
                if let Some(title) = sub.title.as_deref().filter(|t| !t.trim().is_empty()) {
                    args.push(format!("-metadata:s:s:{i}"));
                    args.push(format!("title={title}"));
                }
            }
        }
    }

    if let Some(sec) = section {
        if let Some(end) = sec.end_secs {
            let dur = (end - sec.start_secs.unwrap_or(0.0)).max(0.0);
            args.push("-t".to_string());
            args.push(format_ffmpeg_time(dur));
        }
        args.push("-avoid_negative_ts".to_string());
        args.push("make_zero".to_string());
    }

    if is_mp4 {
        args.push("-movflags".to_string());
        args.push("+faststart".to_string());
    }

    args.push(sanitize_ffmpeg_input_path(tmp_path));
    args
}

/// Maps common BCP-47 / ISO-639-1 subtitle codes to ISO-639-2 three-letter codes expected by MP4/MKV muxers.
pub fn normalize_ffmpeg_lang(raw: &str) -> String {
    let base = raw
        .trim()
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match base.as_str() {
        "en" => "eng".to_string(),
        "ar" => "ara".to_string(),
        "es" => "spa".to_string(),
        "fr" => "fra".to_string(),
        "de" => "deu".to_string(),
        "it" => "ita".to_string(),
        "pt" => "por".to_string(),
        "ru" => "rus".to_string(),
        "ja" => "jpn".to_string(),
        "ko" => "kor".to_string(),
        "zh" => "zho".to_string(),
        "hi" => "hin".to_string(),
        "tr" => "tur".to_string(),
        "nl" => "nld".to_string(),
        "pl" => "pol".to_string(),
        "uk" => "ukr".to_string(),
        "vi" => "vie".to_string(),
        "id" => "ind".to_string(),
        "fa" => "fas".to_string(),
        "he" | "iw" => "heb".to_string(),
        other if other.len() == 3 && other.bytes().all(|b| b.is_ascii_alphabetic()) => {
            other.to_string()
        }
        _ => "und".to_string(),
    }
}

fn ffmpeg_timeout() -> Duration {
    let secs = std::env::var("MEDIAHUB_FFMPEG_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_FFMPEG_TIMEOUT_SECS);
    Duration::from_secs(secs)
}

async fn run_ffmpeg_and_commit(
    ffmpeg_bin: &str,
    args: &[String],
    tmp_path: &Path,
    output_path: &Path,
) -> PluginResult<()> {
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    debug!(
        ffmpeg_bin,
        tmp = %tmp_path.display(),
        output = %output_path.display(),
        "invoking ffmpeg for atomic stream muxing"
    );

    let mut child = cmd.spawn().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            PluginError::Other(format!(
                "ffmpeg executable '{ffmpeg_bin}' not found in PATH; install ffmpeg or set --ffmpeg"
            ))
        } else {
            classify_io_error(err)
        }
    })?;

    let stderr_handle = child.stderr.take().map(|mut stderr_pipe| {
        tokio::spawn(async move {
            // Keep the trailing MAX_FFMPEG_STDERR_BYTES so fatal errors at the end are preserved.
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            while let Ok(n) = stderr_pipe.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > MAX_FFMPEG_STDERR_BYTES {
                    let excess = buf.len() - MAX_FFMPEG_STDERR_BYTES;
                    buf.drain(..excess);
                }
            }
            buf
        })
    });

    let timeout_dur = ffmpeg_timeout();
    let status = match tokio::time::timeout(timeout_dur, child.wait()).await {
        Ok(res) => res.map_err(classify_io_error)?,
        Err(_) => {
            let _ = child.kill().await;
            let _ = fs::remove_file(tmp_path).await;
            return Err(PluginError::Other(format!(
                "ffmpeg mux timed out after {}s",
                timeout_dur.as_secs()
            )));
        }
    };

    let stderr_bytes = match stderr_handle {
        Some(h) => h.await.unwrap_or_default(),
        None => Vec::new(),
    };

    if !status.success() {
        let _ = fs::remove_file(tmp_path).await;
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        let lower = stderr.to_ascii_lowercase();
        if lower.contains("no space left")
            || lower.contains("file too large")
            || lower.contains("disk quota")
            || lower.contains("not enough space")
        {
            return Err(PluginError::DiskLimit {
                reason: format!("ffmpeg mux hit disk/file-size limit: {}", stderr.trim()),
            });
        }
        return Err(PluginError::Other(format!(
            "ffmpeg mux failed (exit {:?}): {}",
            status.code(),
            stderr.trim()
        )));
    }

    if let Err(err) = replace_file_atomic(tmp_path, output_path).await {
        let _ = fs::remove_file(tmp_path).await;
        return Err(PluginError::Other(format!(
            "failed committing muxed output {} to {}: {err}",
            tmp_path.display(),
            output_path.display()
        )));
    }
    Ok(())
}

/// Builds a unique sibling temporary filename that preserves `output_path`'s extension
/// so `ffmpeg` auto-selects the exact target muxer format.
fn make_atomic_mux_tmp_path(output_path: &Path) -> PathBuf {
    let seq = MUX_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let stem = output_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("mux");
    let ext = output_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mkv");
    let file_name = format!("{stem}.mux.{pid}.{seq}.{ext}");
    match output_path.parent() {
        Some(parent) => parent.join(file_name),
        None => PathBuf::from(file_name),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn atomic_mux_tmp_preserves_extension_and_directory() {
        let out = Path::new("/tmp/videos/my_clip.mp4");
        let tmp = make_atomic_mux_tmp_path(out);
        assert_eq!(tmp.parent(), Some(Path::new("/tmp/videos")));
        assert_eq!(tmp.extension().and_then(|e| e.to_str()), Some("mp4"));
        assert_ne!(tmp, out);
    }

    #[test]
    fn builds_valid_ffmetadata_chapters_with_escaping() {
        let chapters = vec![
            Chapter {
                title: "Intro = Part #1; \\Start".to_string(),
                start_secs: 0,
                end_secs: Some(65),
            },
            Chapter {
                title: "Finale".to_string(),
                start_secs: 65,
                end_secs: None,
            },
        ];
        let meta = build_ffmetadata_chapters(&chapters, Some(120));
        assert!(meta.starts_with(";FFMETADATA1\n"));
        assert!(meta.contains("START=0\nEND=65000\ntitle=Intro \\= Part \\#1\\; \\\\Start\n"));
        assert!(meta.contains("START=65000\nEND=120000\ntitle=Finale\n"));
    }

    #[test]
    fn builds_ffmpeg_args_for_mkv_and_mp4_subtitle_and_chapter_embedding() {
        let subs = vec![EmbedSubtitle {
            path: PathBuf::from("/tmp/clip.en.srt"),
            lang: "en-US".to_string(),
            title: Some("English".to_string()),
        }];
        let mp4_args = build_ffmpeg_args(
            &[Path::new("/tmp/v.mp4"), Path::new("/tmp/a.m4a")],
            &subs,
            Some(Path::new("/tmp/chapters.ffmeta")),
            AudioCodecChoice::Copy,
            None,
            false,
            Path::new("/tmp/out.mux.mp4"),
            Path::new("/tmp/out.mp4"),
        );
        assert!(mp4_args.contains(&"mov_text".to_string()));
        assert!(mp4_args.contains(&"language=eng".to_string()));
        assert!(mp4_args.contains(&"-map_chapters".to_string()));
        assert!(mp4_args.contains(&"+faststart".to_string()));

        let mkv_args = build_ffmpeg_args(
            &[Path::new("/tmp/v.webm"), Path::new("/tmp/a.webm")],
            &subs,
            Some(Path::new("/tmp/chapters.ffmeta")),
            AudioCodecChoice::Copy,
            None,
            false,
            Path::new("/tmp/out.mux.mkv"),
            Path::new("/tmp/out.mkv"),
        );
        assert!(!mkv_args.contains(&"mov_text".to_string()));
        assert!(mkv_args.contains(&"-c:s".to_string()));
        assert!(mkv_args.contains(&"language=eng".to_string()));
    }

    #[test]
    fn builds_ffmpeg_args_for_audio_codec_and_download_sections(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let sec = parse_download_section("*00:10-00:45.5")?;
        assert_eq!(sec.start_secs, Some(10.0));
        assert_eq!(sec.end_secs, Some(45.5));

        let args = build_ffmpeg_args(
            &[Path::new("/tmp/v.mp4"), Path::new("/tmp/a.webm")],
            &[],
            None,
            AudioCodecChoice::Aac,
            Some(sec),
            false,
            Path::new("/tmp/out.mux.mp4"),
            Path::new("/tmp/out.mp4"),
        );
        assert!(args.contains(&"-ss".to_string()));
        assert!(args.contains(&"10.000".to_string()));
        assert!(args.contains(&"-t".to_string()));
        assert!(args.contains(&"35.500".to_string()));
        assert!(args.contains(&"aac".to_string()));
        assert!(args.contains(&"-avoid_negative_ts".to_string()));
        assert!(args.contains(&"+faststart".to_string()));

        let mp3_args = build_ffmpeg_args(
            &[Path::new("/tmp/a.webm")],
            &[],
            None,
            AudioCodecChoice::Mp3,
            None,
            true,
            Path::new("/tmp/out.mux.mp3"),
            Path::new("/tmp/out.mp3"),
        );
        assert!(mp3_args.contains(&"-vn".to_string()));
        assert!(mp3_args.contains(&"libmp3lame".to_string()));
        Ok(())
    }

    #[test]
    fn parses_merge_format_audio_codec_and_section_edge_cases(
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(MergeFormat::parse("mp4")?, MergeFormat::Mp4);
        assert_eq!(MergeFormat::parse("mkv")?, MergeFormat::Mkv);
        assert_eq!(MergeFormat::parse("webm")?, MergeFormat::Webm);
        assert_eq!(MergeFormat::parse("auto")?, MergeFormat::Auto);
        assert!(MergeFormat::parse("avi").is_err());

        assert_eq!(
            choose_mux_extension_with_pref("webm", "webm", MergeFormat::Mp4),
            "mp4"
        );
        assert_eq!(
            choose_mux_extension_with_pref("webm", "webm", MergeFormat::Auto),
            "webm"
        );
        assert_eq!(
            choose_mux_extension_with_pref("mp4", "m4a", MergeFormat::Mkv),
            "mkv"
        );
        assert_eq!(audio_output_extension("webm", AudioCodecChoice::Mp3), "mp3");
        assert_eq!(
            audio_output_extension("webm", AudioCodecChoice::Flac),
            "flac"
        );
        assert_eq!(audio_output_extension("webm", AudioCodecChoice::Aac), "m4a");

        let open_end = parse_download_section("*01:00-inf")?;
        assert_eq!(open_end.start_secs, Some(60.0));
        assert_eq!(open_end.end_secs, None);

        let open_start = parse_download_section("*-00:30")?;
        assert_eq!(open_start.start_secs, None);
        assert_eq!(open_start.end_secs, Some(30.0));

        assert!(parse_download_section("*00:45-00:10").is_err());
        assert!(parse_download_section("*-inf").is_err());
        Ok(())
    }

    #[test]
    fn normalizes_subtitle_language_codes_for_ffmpeg_metadata() {
        assert_eq!(normalize_ffmpeg_lang("en"), "eng");
        assert_eq!(normalize_ffmpeg_lang("en-US"), "eng");
        assert_eq!(normalize_ffmpeg_lang("ar"), "ara");
        assert_eq!(normalize_ffmpeg_lang("es-419"), "spa");
        assert_eq!(normalize_ffmpeg_lang("fra"), "fra");
        assert_eq!(normalize_ffmpeg_lang("xx-unknown"), "und");
    }

    #[test]
    fn mux_args_hardening_and_webm_compat() {
        let args = build_ffmpeg_args(
            &[Path::new("-leading-dash.mp4")],
            &[EmbedSubtitle {
                path: Path::new("-sub.srt").to_path_buf(),
                lang: "en".to_string(),
                title: None,
            }],
            None,
            AudioCodecChoice::Opus,
            Some(TimeSection {
                start_secs: Some(90.0),
                end_secs: Some(120.0),
            }),
            false,
            Path::new("out.tmp.webm"),
            Path::new("out.webm"),
        );
        assert!(args.iter().any(|a| a == "-nostdin"));
        assert!(args.iter().any(|a| a == "-protocol_whitelist"));
        assert!(args.iter().any(|a| a == "./-leading-dash.mp4"));
        assert!(args.iter().any(|a| a == "./-sub.srt"));
        let ss_pos = args.iter().position(|a| a == "-ss").unwrap();
        let i_pos = args.iter().position(|a| a == "-i").unwrap();
        assert!(ss_pos < i_pos, "-ss must precede -i for fast input seeking");
        assert!(args.iter().any(|a| a == "libvpx-vp9"));
        assert!(args.iter().any(|a| a == "webvtt"));
    }

    #[tokio::test]
    async fn native_mp4_copy_merge_runs_without_ffmpeg() -> Result<(), Box<dyn std::error::Error>> {
        let available = |bin: &str| {
            std::process::Command::new(bin)
                .arg("-version")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        };
        if !available("ffmpeg") || !available("ffprobe") {
            return Ok(());
        }
        let unique = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let dir = std::env::temp_dir().join(format!("mh-native-mp4-{unique}"));
        std::fs::create_dir_all(&dir)?;
        let video = dir.join("video.mp4");
        let audio = dir.join("audio.m4a");
        let out = dir.join("out.mp4");
        let gen = |args: &[&str]| -> Result<(), Box<dyn std::error::Error>> {
            let status = std::process::Command::new("ffmpeg")
                .args(["-hide_banner", "-loglevel", "error", "-y"])
                .args(args)
                .status()?;
            if !status.success() {
                return Err(format!("ffmpeg failed: {args:?}").into());
            }
            Ok(())
        };
        gen(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=160x120:rate=10:duration=1",
            "-c:v",
            "mpeg4",
            "-pix_fmt",
            "yuv420p",
            video.to_str().unwrap(),
        ])?;
        gen(&[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=1",
            "-c:a",
            "aac",
            "-b:a",
            "64k",
            audio.to_str().unwrap(),
        ])?;

        mux_video_audio_with_extras(
            "mh-nonexistent-ffmpeg-binary",
            &video,
            &audio,
            &out,
            &MuxExtras::default(),
            None,
        )
        .await?;

        let probe = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_type,codec_name",
                "-of",
                "csv=p=0",
            ])
            .arg(&out)
            .output()?;
        assert!(
            probe.status.success(),
            "ffprobe failed: {}",
            String::from_utf8_lossy(&probe.stderr)
        );
        let stdout = String::from_utf8_lossy(&probe.stdout);
        assert!(stdout.contains("mpeg4,video"), "ffprobe: {stdout}");
        assert!(stdout.contains("aac,audio"), "ffprobe: {stdout}");
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn ffmetadata_handles_extreme_chapter_timestamps_without_overflow() {
        let ch = vec![Chapter {
            title: "End".to_string(),
            start_secs: u64::MAX,
            end_secs: None,
        }];
        let meta = build_ffmetadata_chapters(&ch, None);
        assert!(meta.contains("START="));
        assert!(meta.contains("END="));
    }
}
