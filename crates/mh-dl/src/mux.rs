//! `ffmpeg` invocation for atomic lossless (`-c copy`) video + audio muxing,
//! plus optional subtitle and chapter metadata embedding for `.mkv` and `.mp4`.

use mh_types::{classify_io_error, Chapter, PluginError, PluginResult};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::fs;
use tokio::process::Command;
use tracing::debug;

static MUX_SEQ: AtomicU64 = AtomicU64::new(0);

/// A downloaded subtitle file to embed into the output container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbedSubtitle {
    pub path: PathBuf,
    pub lang: String,
    pub title: Option<String>,
}

/// Optional metadata and subtitle streams to embed during muxing or remuxing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MuxExtras {
    pub chapters: Vec<Chapter>,
    pub subtitles: Vec<EmbedSubtitle>,
}

impl MuxExtras {
    /// Returns `true` when there are neither chapters nor subtitles to embed.
    pub fn is_empty(&self) -> bool {
        self.chapters.is_empty() && self.subtitles.is_empty()
    }
}

/// Selects a compatible output container extension for lossless muxing.
///
/// Uses `.mp4` when both tracks are MP4/M4A compatible; otherwise falls back to
/// `.mkv` which cleanly supports VP9/AV1/TS + Opus without re-encoding.
pub fn choose_mux_extension(video_container: &str, audio_container: &str) -> &'static str {
    let v = video_container.to_ascii_lowercase();
    let a = audio_container.to_ascii_lowercase();
    if v == "mp4" && (a == "m4a" || a == "mp4") {
        "mp4"
    } else {
        "mkv"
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
/// optionally embedding chapter markers and subtitle tracks into `.mkv` or `.mp4`.
pub async fn mux_video_audio_with_extras(
    ffmpeg_bin: &str,
    video_path: &Path,
    audio_path: &Path,
    output_path: &Path,
    extras: &MuxExtras,
    duration_secs: Option<u64>,
) -> PluginResult<()> {
    let tmp_path = make_atomic_mux_tmp_path(output_path);
    let ffmeta_path = write_chapters_ffmeta(output_path, &extras.chapters, duration_secs).await?;
    let args = build_ffmpeg_args(
        &[video_path, audio_path],
        &extras.subtitles,
        ffmeta_path.as_deref(),
        &tmp_path,
        output_path,
    );

    let res = run_ffmpeg_and_commit(ffmpeg_bin, &args, &tmp_path, output_path).await;
    if let Some(meta) = ffmeta_path {
        let _ = fs::remove_file(meta).await;
    }
    res
}

/// Remuxes a single media file (progressive or audio-only) atomically in place to embed
/// chapter markers and/or subtitle tracks without re-encoding video or audio.
pub async fn remux_single_with_extras(
    ffmpeg_bin: &str,
    input_path: &Path,
    output_path: &Path,
    extras: &MuxExtras,
    duration_secs: Option<u64>,
) -> PluginResult<()> {
    if extras.is_empty() {
        return Ok(());
    }
    let tmp_path = make_atomic_mux_tmp_path(output_path);
    let ffmeta_path = write_chapters_ffmeta(output_path, &extras.chapters, duration_secs).await?;
    let args = build_ffmpeg_args(
        &[input_path],
        &extras.subtitles,
        ffmeta_path.as_deref(),
        &tmp_path,
        output_path,
    );

    let res = run_ffmpeg_and_commit(ffmpeg_bin, &args, &tmp_path, output_path).await;
    if let Some(meta) = ffmeta_path {
        let _ = fs::remove_file(meta).await;
    }
    res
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
            .unwrap_or(ch.start_secs + 1);
        let end_ms = (end_secs.max(ch.start_secs).saturating_mul(1000)).max(start_ms + 1);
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

fn build_ffmpeg_args(
    media_inputs: &[&Path],
    subtitles: &[EmbedSubtitle],
    ffmeta_path: Option<&Path>,
    tmp_path: &Path,
    output_path: &Path,
) -> Vec<String> {
    let mut args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-y".to_string(),
    ];

    for input in media_inputs {
        args.push("-i".to_string());
        args.push(input.display().to_string());
    }

    let first_sub_idx = media_inputs.len();
    for sub in subtitles {
        args.push("-i".to_string());
        args.push(sub.path.display().to_string());
    }

    let ffmeta_idx = ffmeta_path.map(|meta| {
        let idx = first_sub_idx + subtitles.len();
        args.push("-i".to_string());
        args.push(meta.display().to_string());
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
            args.push("-map".to_string());
            args.push("0:v?".to_string());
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

    let is_mp4 = output_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("mp4")
                || ext.eq_ignore_ascii_case("m4v")
                || ext.eq_ignore_ascii_case("mov")
        });

    if subtitles.is_empty() {
        args.push("-c".to_string());
        args.push("copy".to_string());
    } else {
        args.push("-c:v".to_string());
        args.push("copy".to_string());
        args.push("-c:a".to_string());
        args.push("copy".to_string());
        args.push("-c:s".to_string());
        if is_mp4 {
            args.push("mov_text".to_string());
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

    if is_mp4 {
        args.push("-movflags".to_string());
        args.push("+faststart".to_string());
    }

    args.push(tmp_path.display().to_string());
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

async fn run_ffmpeg_and_commit(
    ffmpeg_bin: &str,
    args: &[String],
    tmp_path: &Path,
    output_path: &Path,
) -> PluginResult<()> {
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args(args);

    debug!(
        ffmpeg_bin,
        tmp = %tmp_path.display(),
        output = %output_path.display(),
        "invoking ffmpeg for atomic stream muxing"
    );

    let output = cmd.output().await.map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            PluginError::Other(format!(
                "ffmpeg executable '{ffmpeg_bin}' not found in PATH; install ffmpeg or set --ffmpeg"
            ))
        } else {
            classify_io_error(err)
        }
    })?;

    if !output.status.success() {
        let _ = fs::remove_file(tmp_path).await;
        let stderr = String::from_utf8_lossy(&output.stderr);
        let lower = stderr.to_ascii_lowercase();
        if lower.contains("no space left")
            || lower.contains("file too large")
            || lower.contains("disk quota")
        {
            return Err(PluginError::DiskLimit {
                reason: format!("ffmpeg mux hit disk/file-size limit: {}", stderr.trim()),
            });
        }
        return Err(PluginError::Other(format!(
            "ffmpeg mux failed (exit {:?}): {}",
            output.status.code(),
            stderr.trim()
        )));
    }

    // Atomically commit temp mux file to final destination (with Windows overwrite fallback).
    if let Err(first_err) = fs::rename(tmp_path, output_path).await {
        let _ = fs::remove_file(output_path).await;
        if let Err(second_err) = fs::rename(tmp_path, output_path).await {
            let _ = fs::remove_file(tmp_path).await;
            return Err(PluginError::Other(format!(
                "failed committing muxed output {} to {} ({first_err}; retry: {second_err})",
                tmp_path.display(),
                output_path.display()
            )));
        }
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
            Path::new("/tmp/out.mux.mkv"),
            Path::new("/tmp/out.mkv"),
        );
        assert!(!mkv_args.contains(&"mov_text".to_string()));
        assert!(mkv_args.contains(&"-c:s".to_string()));
        assert!(mkv_args.contains(&"language=eng".to_string()));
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
}
