//! CLI output formatting, JSON outcome serialization, and stderr tracing setup.

use mh_core::SelectedStream;
use mh_types::MediaFormat;
use serde_json::{json, Value};
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

pub struct SingleDownloadOutcome {
    pub id: String,
    pub title: String,
    pub status: &'static str,
    pub path: Option<PathBuf>,
    pub bytes: u64,
    pub format_ids: Vec<String>,
    pub subtitles: Vec<PathBuf>,
    pub embedded_subs: usize,
    pub embedded_chapters: usize,
    pub warnings: Vec<String>,
    pub error: Option<String>,
}

impl SingleDownloadOutcome {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "title": self.title,
            "status": self.status,
            "path": self.path.as_ref().map(|p| p.display().to_string()),
            "bytes": self.bytes,
            "format_ids": self.format_ids,
            "subtitles": self.subtitles.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "embedded_subs": self.embedded_subs,
            "embedded_chapters": self.embedded_chapters,
            "warnings": self.warnings,
            "error": self.error,
        })
    }
}

pub fn describe_selection(selected: &SelectedStream) -> (String, Vec<String>) {
    match selected {
        SelectedStream::Progressive(f) => (
            format!(
                "Selected progressive format {} ({}, {}p, via {}{})",
                f.format_id,
                f.container,
                f.height.unwrap_or(0),
                f.provenance.client_name,
                if f.is_hls { ", HLS" } else { "" }
            ),
            vec![f.format_id.clone()],
        ),
        SelectedStream::AudioOnly(f) => (
            format!(
                "Selected audio format {} ({}, via {}{})",
                f.format_id,
                f.container,
                f.provenance.client_name,
                if f.is_hls { ", HLS" } else { "" }
            ),
            vec![f.format_id.clone()],
        ),
        SelectedStream::VideoAndAudio { video, audio } => (
            format!(
                "Selected adaptive formats: video {} ({}p {}) + audio {} ({} via {}{})",
                video.format_id,
                video.height.unwrap_or(0),
                video.container,
                audio.format_id,
                audio.container,
                video.provenance.client_name,
                if video.is_hls || audio.is_hls {
                    ", HLS"
                } else {
                    ""
                }
            ),
            vec![video.format_id.clone(), audio.format_id.clone()],
        ),
    }
}

pub fn init_tracing(verbose: bool) {
    let filter = if verbose {
        EnvFilter::new("debug")
    } else {
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"))
    };
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

pub fn print_format_row(fmt: &MediaFormat) {
    let res = match (fmt.width, fmt.height) {
        (Some(w), Some(h)) => format!("{w}x{h}"),
        (None, Some(h)) => format!("{h}p"),
        _ => "-".to_string(),
    };
    let kind = if fmt.is_hls {
        if fmt.is_audio_only() {
            "hls-audio"
        } else if fmt.is_video_only() {
            "hls-video"
        } else {
            "hls"
        }
    } else if fmt.is_progressive() {
        "progressive"
    } else if fmt.is_video_only() {
        "video-only"
    } else if fmt.is_audio_only() {
        "audio-only"
    } else {
        "unknown"
    };
    let vcodec = truncate_str(fmt.video_codec.as_deref().unwrap_or("-"), 15);
    let acodec = truncate_str(fmt.audio_codec.as_deref().unwrap_or("-"), 13);
    let bitrate = match fmt.bitrate_bps {
        Some(bps) if bps >= 1_000_000 => format!("{:.1}M", bps as f64 / 1_000_000.0),
        Some(bps) if bps >= 1_000 => format!("{}k", bps / 1_000),
        Some(bps) => format!("{bps}b"),
        None => "-".to_string(),
    };
    let mut lang_label = fmt.language.clone().unwrap_or_else(|| "-".to_string());
    if fmt.is_default_audio && lang_label != "-" {
        lang_label.push('*');
    }
    if fmt.is_drc {
        if lang_label == "-" {
            lang_label = "drc".to_string();
        } else {
            lang_label.push_str("(drc)");
        }
    }
    println!(
        "{:<12} {:<6} {:<10} {:<12} {:<16} {:<14} {:<10} {:<12} {}",
        truncate_str(&fmt.format_id, 11),
        fmt.container,
        res,
        kind,
        vcodec,
        acodec,
        bitrate,
        truncate_str(&lang_label, 11),
        fmt.provenance.client_name
    );
}

pub fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('~');
        out
    }
}

pub fn format_duration(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_handles_multibyte_utf8_without_panicking() {
        assert_eq!(
            truncate_str("MediaHub — résumé 日本語 title", 10)
                .chars()
                .count(),
            10
        );
        assert_eq!(truncate_str("short", 10), "short");
    }
}
