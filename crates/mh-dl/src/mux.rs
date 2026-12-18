//! `ffmpeg` invocation for lossless (`-c copy`) video + audio muxing.
use mh_types::{PluginError, PluginResult};
use std::path::Path;
use tokio::process::Command;
use tracing::debug;
/// Selects a compatible output container extension for lossless muxing.
///
/// Uses `.mp4` when both tracks are MP4/M4A compatible; otherwise falls back to
/// `.mkv` which cleanly supports VP9/AV1 + Opus without re-encoding.
pub fn choose_mux_extension(video_container: &str, audio_container: &str) -> &'static str {
    let v = video_container.to_ascii_lowercase();
    let a = audio_container.to_ascii_lowercase();
    if v == "mp4" && (a == "m4a" || a == "mp4") {
        "mp4"
    } else {
        "mkv"
    }
}
/// Muxes separate `video_path` and `audio_path` files into `output_path` using `f
pub async fn mux_video_audio(
    ffmpeg_bin: &str,
    video_path: &Path,
    audio_path: &Path,
    output_path: &Path,
) -> PluginResult<()> {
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
    cmd.arg(output_path);
    debug!(
    ffmpeg_bin,
    video = %video_path.display(),
    audio = %audio_path.display(),
    output = %output_path.display(),
    "invoking ffmpeg for stream muxing"
    );
    let output = cmd.output().await.map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            PluginError::Other(format!(
"ffmpeg executable '{ffmpeg_bin}' not found in PATH; install ffmpeg or set --ffmpeg-bin"
))
        } else {
            PluginError::Io(err)
        }
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(PluginError::Other(format!(
            "ffmpeg mux failed (exit {:?}): {}",
            output.status.code(),
            stderr.trim()
        )));
    }
    Ok(())
}
