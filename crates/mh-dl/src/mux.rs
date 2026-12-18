//! `ffmpeg` invocation for atomic lossless (`-c copy`) video + audio muxing.

use mh_types::{PluginError, PluginResult};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::fs;
use tokio::process::Command;
use tracing::debug;

static MUX_SEQ: AtomicU64 = AtomicU64::new(0);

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

/// Muxes separate `video_path` and `audio_path` files into `output_path` atomically:
/// `ffmpeg` writes to a sibling temporary file (preserving the target extension),
/// and the temp file is renamed onto `output_path` only after `ffmpeg` exits cleanly.
pub async fn mux_video_audio(
    ffmpeg_bin: &str,
    video_path: &Path,
    audio_path: &Path,
    output_path: &Path,
) -> PluginResult<()> {
    let tmp_path = make_atomic_mux_tmp_path(output_path);
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y")
        .arg("-i")
        .arg(video_path)
        .arg("-i")
        .arg(audio_path)
        .arg("-c")
        .arg("copy");
    if output_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
    {
        cmd.arg("-movflags").arg("+faststart");
    }
    cmd.arg(&tmp_path);

    debug!(
        ffmpeg_bin,
        video = %video_path.display(),
        audio = %audio_path.display(),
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
            PluginError::Io(err)
        }
    })?;

    if !output.status.success() {
        let _ = fs::remove_file(&tmp_path).await;
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(PluginError::Other(format!(
            "ffmpeg mux failed (exit {:?}): {}",
            output.status.code(),
            stderr.trim()
        )));
    }

    // Atomically commit temp mux file to final destination (with Windows overwrite fallback).
    if let Err(first_err) = fs::rename(&tmp_path, output_path).await {
        let _ = fs::remove_file(output_path).await;
        if let Err(second_err) = fs::rename(&tmp_path, output_path).await {
            let _ = fs::remove_file(&tmp_path).await;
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
}
