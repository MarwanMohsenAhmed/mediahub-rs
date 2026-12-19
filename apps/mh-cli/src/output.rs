//! CLI output formatting, JSON outcome serialization, human-friendly error mapping
//! with stable exit codes, and stderr tracing setup.

use mh_core::SelectedStream;
use mh_types::{MediaFormat, PluginError};
use serde_json::{json, Value};
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

/// Exit code: command completed successfully.
pub const EXIT_OK: u8 = 0;
/// Exit code: general/unexpected failure.
pub const EXIT_GENERAL: u8 = 1;
/// Exit code: invalid URL, unsupported domain, or invalid CLI argument/selector.
pub const EXIT_INVALID_INPUT: u8 = 2;
/// Exit code: network error, upstream timeout, or HTTP 429 rate limiting.
pub const EXIT_NETWORK: u8 = 3;
/// Exit code: authentication, age/geo restriction, unavailable video, or PO-token/SABR block.
pub const EXIT_ACCESS: u8 = 4;
/// Exit code: disk full, file-size limit (`RLIMIT_FSIZE`/`EFBIG`), or quota exhausted.
pub const EXIT_DISK: u8 = 5;
/// Exit code: required external dependency (such as `ffmpeg`) is missing.
pub const EXIT_MISSING_DEP: u8 = 6;

/// Structured, human-friendly error presentation with machine-readable code,
/// actionable remediation hint, and stable process exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FriendlyError {
    pub code: &'static str,
    pub message: String,
    pub hint: Option<String>,
    pub exit_code: u8,
}

impl FriendlyError {
    /// Converts a typed [`PluginError`] into a [`FriendlyError`] with actionable remediation.
    pub fn from_plugin_error(err: &PluginError) -> Self {
        match err {
            PluginError::InvalidUrl(detail) => Self {
                code: "INVALID_URL",
                message: format!("Invalid YouTube URL or video ID: {detail}"),
                hint: Some(
                    "Pass a full URL (e.g. https://www.youtube.com/watch?v=dQw4w9WgXcQ) or an 11-character video ID."
                        .to_string(),
                ),
                exit_code: EXIT_INVALID_INPUT,
            },
            PluginError::UnsupportedDomain(domain) => Self {
                code: "UNSUPPORTED_DOMAIN",
                message: format!("Unsupported site or domain: {domain}"),
                hint: Some(
                    "MediaHub currently targets YouTube URLs (youtube.com, youtu.be, music.youtube.com). Run `mh plugins list` to see active plugins."
                        .to_string(),
                ),
                exit_code: EXIT_INVALID_INPUT,
            },
            PluginError::RateLimited { retry_after_secs } => {
                let wait = retry_after_secs
                    .map(|s| format!(" Wait at least {s}s before retrying."))
                    .unwrap_or_default();
                Self {
                    code: "RATE_LIMITED",
                    message: format!("YouTube rate-limited this request (HTTP 429).{wait}"),
                    hint: Some(
                        "Lower concurrency with `--weak-pc` or `-j 2`, increase `--sleep-subtitles 2500`, or retry after a short pause."
                            .to_string(),
                    ),
                    exit_code: EXIT_NETWORK,
                }
            }
            PluginError::Network {
                message,
                status,
                retryable,
            } => {
                let hint = if message.contains("GitHub") {
                    "GitHub API may be rate-limiting this IP (unauthenticated limit). Wait a few minutes and rerun `mh update --check-only`, or check https://github.com/MarwanMohsenAhmed/mediahub-rs/releases manually."
                } else if *status == Some(403) {
                    "YouTube returned HTTP 403 Forbidden. Try refreshing the client matrix (`mh update --clients-only`), passing `--cookies cookies.txt`, or using `--po-token-url http://127.0.0.1:4416`."
                } else if *status == Some(429) {
                    "YouTube rate-limited the connection. Retry with `--weak-pc` or `-j 2`."
                } else if *retryable {
                    "Check your internet connection or proxy settings and rerun; `.part` files resume automatically."
                } else {
                    "Verify the URL is reachable and check your network/firewall/DNS settings."
                };
                Self {
                    code: "NETWORK_ERROR",
                    message: format!("Network request failed: {message}"),
                    hint: Some(hint.to_string()),
                    exit_code: EXIT_NETWORK,
                }
            }
            PluginError::AuthRequired(detail) => Self {
                code: "AUTH_REQUIRED",
                message: format!("Sign-in or session cookies required: {detail}"),
                hint: Some(
                    "Export a Netscape `cookies.txt` from a signed-in browser and pass `--cookies cookies.txt`."
                        .to_string(),
                ),
                exit_code: EXIT_ACCESS,
            },
            PluginError::AgeRestricted(detail) => Self {
                code: "AGE_RESTRICTED",
                message: format!("This video is age-restricted: {detail}"),
                hint: Some(
                    "Pass `--cookies cookies.txt` from an age-verified YouTube account."
                        .to_string(),
                ),
                exit_code: EXIT_ACCESS,
            },
            PluginError::GeoRestricted(detail) => Self {
                code: "GEO_RESTRICTED",
                message: format!("This video is blocked in your region: {detail}"),
                hint: Some(
                    "Try a VPN/proxy in an allowed region, or verify `--gl` matches your network region."
                        .to_string(),
                ),
                exit_code: EXIT_ACCESS,
            },
            PluginError::LiveStreamOffline(detail) => Self {
                code: "LIVE_OFFLINE",
                message: format!("Live stream is offline or has not started yet: {detail}"),
                hint: Some(
                    "Wait until the premiere/stream goes live or check back after the VOD finishes processing."
                        .to_string(),
                ),
                exit_code: EXIT_ACCESS,
            },
            PluginError::NotFound(detail) => Self {
                code: "NOT_FOUND",
                message: format!("Requested media or playlist was not found: {detail}"),
                hint: Some(
                    "Double-check the video/playlist ID and ensure it is public (not deleted or private)."
                        .to_string(),
                ),
                exit_code: EXIT_ACCESS,
            },
            PluginError::Unavailable { reason } => Self {
                code: "UNAVAILABLE",
                message: format!("Media unavailable: {reason}"),
                hint: Some(
                    "Run `mh formats <url>` to inspect available streams, or try `mh update --clients-only` if YouTube changed a client version."
                        .to_string(),
                ),
                exit_code: EXIT_ACCESS,
            },
            PluginError::PoTokenRequired { client, detail } => Self {
                code: "PO_TOKEN_REQUIRED",
                message: format!("YouTube requested a Proof-of-Origin (PO) token on {client}: {detail}"),
                hint: Some(
                    "Run a local bgutil PO-token provider and pass `--po-token-url http://127.0.0.1:4416` (or `--po-token <TOKEN>`)."
                        .to_string(),
                ),
                exit_code: EXIT_ACCESS,
            },
            PluginError::DecipherRequired { client, detail } => Self {
                code: "DECIPHER_REQUIRED",
                message: format!("Client {client} returned ciphered stream URLs: {detail}"),
                hint: Some(
                    "Refresh the JS-less client matrix with `mh update --clients-only`, or pass `--cookies cookies.txt`."
                        .to_string(),
                ),
                exit_code: EXIT_ACCESS,
            },
            PluginError::SabrRequired { client, detail } => Self {
                code: "SABR_REQUIRED",
                message: format!("Client {client} only offered SABR-restricted streams: {detail}"),
                hint: Some(
                    "Refresh the client matrix (`mh update --clients-only`) or supply a PO token (`--po-token-url http://127.0.0.1:4416`)."
                        .to_string(),
                ),
                exit_code: EXIT_ACCESS,
            },
            PluginError::AllClientsFailed(reasons) => Self {
                code: "ALL_CLIENTS_FAILED",
                message: format!(
                    "All YouTube extraction clients failed ({} attempted).",
                    reasons.len()
                ),
                hint: Some(
                    "Run `mh update --clients-only` to refresh YouTube client versions, or retry with `--cookies cookies.txt` / `--po-token-url`. Use `-v` for per-client details."
                        .to_string(),
                ),
                exit_code: EXIT_NETWORK,
            },
            PluginError::CorruptDownload { reason } => Self {
                code: "CORRUPT_DOWNLOAD",
                message: format!("Downloaded stream failed integrity verification: {reason}"),
                hint: Some(
                    "Corrupt `.part` files were cleaned automatically. Rerun the command to fetch a clean copy (add `--no-resume` if needed)."
                        .to_string(),
                ),
                exit_code: EXIT_NETWORK,
            },
            PluginError::DiskLimit { reason } => Self {
                code: "DISK_LIMIT",
                message: format!("Disk space or file-size limit exceeded: {reason}"),
                hint: Some(
                    "Free up storage space, switch to a lower resolution (e.g. `720p` or `480p`), or target a filesystem supporting files > 4 GiB (exFAT/NTFS instead of FAT32)."
                        .to_string(),
                ),
                exit_code: EXIT_DISK,
            },
            PluginError::Parse { context, message } => Self {
                code: "PARSE_ERROR",
                message: format!("Failed to parse {context}: {message}"),
                hint: Some(
                    "If YouTube changed its response schema, check for updates with `mh update`."
                        .to_string(),
                ),
                exit_code: EXIT_GENERAL,
            },
            PluginError::Cache(detail) => Self {
                code: "CACHE_ERROR",
                message: format!("Cache directory error: {detail}"),
                hint: Some(
                    "Check permissions or specify a writable directory with `--cache-dir <DIR>`."
                        .to_string(),
                ),
                exit_code: EXIT_GENERAL,
            },
            PluginError::Io(io_err) => Self {
                code: "IO_ERROR",
                message: format!("Filesystem I/O error: {io_err}"),
                hint: Some(
                    "Verify the output directory (`-o`) exists and is writable. On Termux, run `termux-setup-storage` before writing to `/sdcard`."
                        .to_string(),
                ),
                exit_code: EXIT_GENERAL,
            },
            PluginError::Other(msg) => classify_other_message(msg),
        }
    }

    /// Converts any boxed error (downcasting to [`PluginError`] first) into a [`FriendlyError`].
    pub fn from_boxed_error(err: &(dyn std::error::Error + 'static)) -> Self {
        if let Some(pe) = err.downcast_ref::<PluginError>() {
            return Self::from_plugin_error(pe);
        }
        classify_other_message(&err.to_string())
    }

    /// Formats the error as a clean, multi-line stderr string.
    pub fn render_text(&self) -> String {
        match &self.hint {
            Some(hint) => format!("error [{}]: {}\nhint: {}", self.code, self.message, hint),
            None => format!("error [{}]: {}", self.code, self.message),
        }
    }

    /// Formats the error as a structured JSON object for `--json` mode.
    pub fn to_json(&self) -> Value {
        json!({
            "error": {
                "code": self.code,
                "message": self.message,
                "hint": self.hint,
                "exit_code": self.exit_code,
            }
        })
    }
}

fn classify_other_message(msg: &str) -> FriendlyError {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("failed to spawn ffmpeg")
        || (lower.contains("ffmpeg")
            && (lower.contains("not found")
                || lower.contains("no such file")
                || lower.contains("cannot find the file")))
    {
        return FriendlyError {
            code: "MISSING_FFMPEG",
            message: format!("ffmpeg is required for this operation: {msg}"),
            hint: Some(ffmpeg_install_hint().to_string()),
            exit_code: EXIT_MISSING_DEP,
        };
    }
    if lower.contains("unknown format preset")
        || lower.contains("invalid format pair")
        || lower.contains("unknown audio codec")
        || lower.contains("unknown merge format")
        || lower.contains("invalid --download-sections")
        || lower.contains("invalid --playlist-items")
        || lower.contains("missing url")
    {
        return FriendlyError {
            code: "CLI_INVALID_ARGUMENT",
            message: msg.to_string(),
            hint: Some("Run `mh download --help` to see valid presets and flags.".to_string()),
            exit_code: EXIT_INVALID_INPUT,
        };
    }
    FriendlyError {
        code: "GENERAL_ERROR",
        message: msg.to_string(),
        hint: None,
        exit_code: EXIT_GENERAL,
    }
}

fn ffmpeg_install_hint() -> &'static str {
    if cfg!(target_os = "windows") {
        "Install ffmpeg via `winget install Gyan.FFmpeg` (then reopen your terminal) or pass `--ffmpeg <path\\to\\ffmpeg.exe>`, or use the `progressive` preset."
    } else if std::env::var_os("TERMUX_VERSION").is_some() {
        "Install ffmpeg in Termux with `pkg install ffmpeg`, or use the `progressive` preset."
    } else if cfg!(target_os = "macos") {
        "Install ffmpeg via `brew install ffmpeg`, pass `--ffmpeg <path>`, or use the `progressive` preset."
    } else {
        "Install ffmpeg (e.g. `sudo apt install ffmpeg` or `pkg install ffmpeg`), pass `--ffmpeg <path>`, or use the `progressive` preset."
    }
}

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
    pub info_json: Option<PathBuf>,
    pub thumbnail: Option<PathBuf>,
    pub description: Option<PathBuf>,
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
            "info_json": self.info_json.as_ref().map(|p| p.display().to_string()),
            "thumbnail": self.thumbnail.as_ref().map(|p| p.display().to_string()),
            "description": self.description.as_ref().map(|p| p.display().to_string()),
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

    #[test]
    fn friendly_error_maps_variants_to_stable_codes_hints_and_exit_codes() {
        let rate = FriendlyError::from_plugin_error(&PluginError::RateLimited {
            retry_after_secs: Some(30),
        });
        assert_eq!(rate.code, "RATE_LIMITED");
        assert_eq!(rate.exit_code, EXIT_NETWORK);
        assert!(rate.hint.as_deref().unwrap_or("").contains("--weak-pc"));

        let disk = FriendlyError::from_plugin_error(&PluginError::DiskLimit {
            reason: "no space left on device".to_string(),
        });
        assert_eq!(disk.code, "DISK_LIMIT");
        assert_eq!(disk.exit_code, EXIT_DISK);

        let pot = FriendlyError::from_plugin_error(&PluginError::PoTokenRequired {
            client: "WEB".to_string(),
            detail: "bot check".to_string(),
        });
        assert_eq!(pot.code, "PO_TOKEN_REQUIRED");
        assert_eq!(pot.exit_code, EXIT_ACCESS);
        assert!(pot.hint.as_deref().unwrap_or("").contains("bgutil"));

        let ffmpeg_err = PluginError::Other(
            "failed to spawn ffmpeg ('ffmpeg'): No such file or directory".to_string(),
        );
        let mapped = FriendlyError::from_plugin_error(&ffmpeg_err);
        assert_eq!(mapped.code, "MISSING_FFMPEG");
        assert_eq!(mapped.exit_code, EXIT_MISSING_DEP);
        assert!(mapped.hint.is_some());

        let invalid = FriendlyError::from_plugin_error(&PluginError::InvalidUrl("bad".to_string()));
        assert_eq!(invalid.code, "INVALID_URL");
        assert_eq!(invalid.exit_code, EXIT_INVALID_INPUT);
    }
}
