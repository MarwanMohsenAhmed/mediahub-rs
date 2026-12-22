//! CLI argument definitions (`clap`) and pre-parse normalization for dash-leading
//! bare YouTube video IDs (e.g. `-H0R6mmfA80`).

use clap::{Parser, Subcommand};
use std::ffi::OsString;
use std::path::PathBuf;

/// Default inter-track delay (ms) between subtitle downloads to avoid timedtext HTTP 429s.
pub const DEFAULT_SLEEP_SUBTITLES_MS: u64 = 1_200;

#[derive(Debug, Parser)]
#[command(
    name = "mh",
    version,
    about = "MediaHub — fast, plugin-based Rust media extractor and downloader",
    long_about = "MediaHub (mh) is a fast, native Rust media extraction engine and CLI.\n\nAll machine-readable --json output is written cleanly to stdout;\nprogress bars, warnings, and debug logs are always written to stderr.",
    after_help = "EXAMPLES:\n  mh info \"https://www.youtube.com/watch?v=dQw4w9WgXcQ\"\n  mh info dQw4w9WgXcQ\n  mh info -H0R6mmfA80\n  mh --hl ar --gl EG search \"El Waili\" --limit 5\n  mh download dQw4w9WgXcQ 1080p --merge-format mp4 --audio-codec aac -o downloads\n  mh download dQw4w9WgXcQ 720p --weak-pc -o downloads\n  mh download --batch-file urls.txt 720p --ignore-errors --download-archive done.txt -o downloads\n  mh update --sync-clients"
)]
pub struct Cli {
    /// Path to a Netscape cookies.txt file (only sent to cookie-capable clients).
    #[arg(long, global = true, value_name = "PATH")]
    pub cookies: Option<PathBuf>,

    /// Import cookies directly from an installed browser profile (e.g. "chrome", "chrome:Profile 1", "firefox", "edge", "brave"). Supported: chrome, chromium, edge, brave, opera, vivaldi, firefox.
    #[arg(
        long = "cookies-from-browser",
        global = true,
        value_name = "SPEC",
        conflicts_with = "cookies"
    )]
    pub cookies_from_browser: Option<String>,

    /// HTTP/HTTPS proxy URL for all network requests (e.g. "http://127.0.0.1:8080").
    #[arg(long, global = true, value_name = "URL")]
    pub proxy: Option<String>,

    /// Socket read/connect timeout in seconds (default: 30 read / 10 connect).
    #[arg(long, global = true, value_name = "SECS")]
    pub socket_timeout: Option<u64>,

    /// Number of retries for transient HTTP/network failures (default: 3).
    #[arg(long, global = true, value_name = "N")]
    pub retries: Option<u32>,

    /// Directory for disk TTL cache (defaults to OS/Termux-safe user cache directory).
    #[arg(long, global = true, value_name = "DIR")]
    pub cache_dir: Option<PathBuf>,

    /// Path to a local JSON InnerTube client matrix override (bypasses cached/built-in matrix).
    #[arg(long, global = true, value_name = "PATH")]
    pub client_matrix: Option<PathBuf>,

    /// Static YouTube Proof-of-Origin (PO) token (overrides MH_PO_TOKEN env var).
    #[arg(long, global = true, value_name = "TOKEN")]
    pub po_token: Option<String>,

    /// Base URL of a bgutil-compatible HTTP PO-token provider (overrides MH_PO_TOKEN_URL, e.g. http://127.0.0.1:4416).
    #[arg(long, global = true, value_name = "URL")]
    pub po_token_url: Option<String>,

    /// YouTube InnerTube UI language (`hl`, e.g. "en", "ar", "ar-EG"; default: "en").
    #[arg(long, global = true, default_value = "en", value_name = "LANG")]
    pub hl: String,

    /// Optional YouTube InnerTube region/country code (`gl`, e.g. "EG", "SA", "US").
    #[arg(long, global = true, value_name = "REGION")]
    pub gl: Option<String>,

    /// Emit machine-readable JSON output on stdout (logs/warnings stay on stderr).
    #[arg(long, global = true)]
    pub json: bool,

    /// Enable verbose debug logging on stderr.
    #[arg(short, long, global = true)]
    pub verbose: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
#[allow(clippy::large_enum_variant)]
pub enum Commands {
    /// Fetch and display video metadata, formats count, subtitles, and chapters.
    #[command(
        after_help = "EXAMPLE:\n  mh info --json \"https://www.youtube.com/watch?v=dQw4w9WgXcQ\"\n  mh info dQw4w9WgXcQ\n  mh info -H0R6mmfA80"
    )]
    Info {
        /// Video URL, schemeless URL, or 11-character YouTube video ID.
        url: String,
    },
    /// List all extracted stream formats (direct + expanded HLS) with client provenance.
    #[command(
        after_help = "EXAMPLE:\n  mh formats \"https://www.youtube.com/watch?v=dQw4w9WgXcQ\""
    )]
    Formats {
        /// Video URL, schemeless URL, or 11-character YouTube video ID.
        url: String,
    },
    /// Search a plugin (default: youtube) for videos, channels, and playlists.
    #[command(
        after_help = "EXAMPLES:\n  mh search \"El Waili\" --limit 5\n  mh --hl ar --gl EG search \"lofi hip hop\" --limit 10 --json"
    )]
    Search {
        /// Search query text (supports Arabic, Franco, English, and typos).
        query: String,
        /// Plugin ID to search.
        #[arg(long, default_value = "youtube")]
        plugin: String,
        /// Optional pagination continuation token from a previous search.
        #[arg(long, value_name = "TOKEN")]
        continuation: Option<String>,
        /// Maximum number of cards to return (honored in both text and --json modes).
        #[arg(long, default_value_t = 15)]
        limit: usize,
        /// Sort results: relevance (default), date, views, or rating.
        #[arg(long, default_value = "relevance", value_name = "SORT")]
        sort: String,
        /// Filter by upload date: any, hour, today, week, month, or year.
        #[arg(long, default_value = "any", value_name = "FILTER")]
        upload_date: String,
        /// Filter by duration: any, short (<4 min), medium (4-20 min), or long (>20 min).
        #[arg(long, default_value = "any", value_name = "FILTER")]
        duration: String,
        /// Filter by result type: any, video, channel, playlist, or movie.
        #[arg(long = "type", default_value = "any", value_name = "TYPE")]
        kind: String,
        /// Comma-separated feature filters: hd, subtitles, cc, live, purchased, 4k, 360, vr180, 3d, hdr, location.
        #[arg(long, default_value = "", value_name = "LIST")]
        features: String,
    },
    /// Browse a channel or playlist URL with optional continuation pagination.
    #[command(
        after_help = "EXAMPLE:\n  mh browse \"https://www.youtube.com/@BlenderFoundation\" --limit 10"
    )]
    Browse {
        /// Channel URL, playlist URL, or browse ID.
        url: String,
        /// Optional pagination continuation token from a previous browse call.
        #[arg(long, value_name = "TOKEN")]
        continuation: Option<String>,
        /// Maximum number of cards to return (honored in both text and --json modes).
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Download a video, playlist, channel, or --batch-file queue with .part resume, 403 refresh, HLS, clips, subtitles, and muxing.
    #[command(
        long_about = "Download a media URL, playlist, channel, or --batch-file queue using a format preset or explicit format IDs.\n\nPresets & Selectors:\n  best         Highest-resolution video + best audio (ffmpeg -c copy mux)\n  progressive  Single pre-muxed video+audio stream (no ffmpeg required)\n  audio        Best audio-only stream (Opus preferred over M4A)\n  <height>p    Cap resolution, e.g. 2160p, 1080p, 720p, 480p, 360p\n  <id>         Explicit single format ID from `mh formats` (e.g. 18, 251, 140-drc)\n  <vid>+<aid>  Explicit adaptive video+audio pair (e.g. 137+251, 248+251-0)\n\nInterrupted downloads preserve .part and .part.meta (dynamic chunk bitmap)\nand resume automatically on rerun unless --no-resume is passed.",
        after_help = "EXAMPLES:\n  mh download \"https://www.youtube.com/watch?v=dQw4w9WgXcQ\" 1080p --merge-format mp4 -o downloads\n  mh download -H0R6mmfA80 480p --download-sections \"*00:10-00:45\" -o downloads\n  mh download dQw4w9WgXcQ 1080p --weak-pc -o downloads\n  mh download -a urls.txt 720p --ignore-errors --download-archive done.txt -o downloads\n  mh download \"https://www.youtube.com/playlist?list=PL...\" 720p --playlist-items 1-5 --ignore-errors -o downloads"
    )]
    Download {
        /// Video, playlist, or channel URL, schemeless URL, or 11-character YouTube video ID (optional when --batch-file is provided).
        url: Option<String>,
        /// Format selection preset or explicit ID: best, progressive, audio, <height>p, <id>, or <vid>+<aid>.
        preset: Option<String>,
        /// Read newline-separated URLs or video IDs from FILE (use '-' for stdin; ignores blank lines and '#' comments).
        #[arg(short = 'a', long = "batch-file", value_name = "FILE")]
        batch_file: Option<PathBuf>,
        /// Explicit format selector (overrides positional preset; supports yt-dlp expressions like `bestvideo[height<=720]+bestaudio/best` and `-f 137+251`).
        #[arg(short = 'f', long = "format", value_name = "SPEC")]
        format: Option<String>,
        /// Format sort order (yt-dlp `-S` syntax, e.g. `res,fps` or `+res`) applied to expression/preset selection.
        #[arg(short = 'S', long = "format-sort", value_name = "SPEC")]
        format_sort: Option<String>,
        /// Preferred audio language code for multi-audio videos (e.g. "en", "es", "ar", "orig").
        #[arg(long, value_name = "LANG")]
        audio_lang: Option<String>,
        /// Target output container for merged/remuxed files: auto (default), mp4, mkv, or webm.
        #[arg(long, default_value = "auto", value_name = "FMT")]
        merge_format: String,
        /// Target audio codec: copy (default), opus, aac (or m4a), mp3, or flac.
        #[arg(long, default_value = "copy", value_name = "CODEC")]
        audio_codec: String,
        /// Trim download to a time section (e.g. "*00:10-00:45", "*1:00-inf", "*-00:30").
        #[arg(long, value_name = "SPEC")]
        download_sections: Option<String>,
        /// Low-resource preset for weak PCs (e.g. Vega 11) and Termux/Android: caps concurrency to 2, uses 512 KiB chunks, and avoids software AV1.
        #[arg(long)]
        weak_pc: bool,
        /// Output directory (created automatically if missing; default: current directory).
        #[arg(short, long, default_value = ".", value_name = "DIR")]
        output: PathBuf,
        /// Concurrent dynamic byte-range or HLS fragment workers.
        #[arg(short = 'j', long, default_value_t = 4, value_name = "N")]
        concurrency: usize,
        /// Path or command name for ffmpeg (required for adaptive muxing, clipping, and transcoding).
        #[arg(long, default_value = "ffmpeg", value_name = "BIN")]
        ffmpeg: String,
        /// Discard any existing .part/.part.meta files and download from scratch.
        #[arg(long)]
        no_resume: bool,
        /// Download manual (creator-uploaded) subtitle tracks alongside the media.
        #[arg(long)]
        write_subs: bool,
        /// Download auto-generated (ASR / auto-translated) subtitle tracks alongside the media.
        #[arg(long)]
        write_auto_subs: bool,
        /// Comma-separated subtitle language codes (e.g. "en,ar" or "all"; default: "en").
        #[arg(long, default_value = "en", value_name = "LANGS")]
        sub_langs: String,
        /// Subtitle output format: "vtt" (default), "srt", or "json3".
        #[arg(long, default_value = "vtt", value_name = "FMT")]
        sub_format: String,
        /// Inter-track pacing delay in milliseconds between subtitle requests (0 disables).
        #[arg(long, default_value_t = DEFAULT_SLEEP_SUBTITLES_MS, value_name = "MS")]
        sleep_subtitles: u64,
        /// Embed downloaded subtitles into the output .mkv/.mp4 container via ffmpeg.
        #[arg(long)]
        embed_subs: bool,
        /// Embed extracted chapter markers into the output .mkv/.mp4 container via ffmpeg.
        #[arg(long)]
        embed_chapters: bool,
        /// 1-indexed playlist/channel item selection (e.g. "1-5", "1,3,5", "2-").
        #[arg(long, value_name = "SPEC")]
        playlist_items: Option<String>,
        /// Maximum number of playlist/channel/batch items to download.
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        /// Continue downloading remaining playlist/channel/batch items when an individual item fails.
        #[arg(short = 'i', long)]
        ignore_errors: bool,
        /// Record and skip already-downloaded video IDs in this archive file.
        #[arg(long, value_name = "FILE")]
        download_archive: Option<PathBuf>,
        /// Print a rendered template (yt-dlp syntax, e.g. "%(title)s %(id)s") after extraction.
        #[arg(long, value_name = "TEMPLATE")]
        print: Option<String>,
        /// Extract and select formats without downloading (alias: --skip-download).
        #[arg(long, alias = "skip-download")]
        simulate: bool,
        /// Write extracted metadata JSON to "<output>.info.json" alongside the media.
        #[arg(long)]
        write_info_json: bool,
        /// Restrict output filenames to ASCII [A-Za-z0-9._-] and replace spaces with '_'.
        #[arg(long)]
        restrict_filenames: bool,
        /// Force Windows-safe filenames on every platform.
        #[arg(long)]
        windows_filenames: bool,
        /// Truncate output filename base to N characters (preserving the extension).
        #[arg(long, value_name = "N")]
        trim_filenames: Option<usize>,
        /// Download the best available thumbnail alongside the media.
        #[arg(long)]
        write_thumbnail: bool,
        /// Write the video description to a "<output>.description" sidecar file.
        #[arg(long)]
        write_description: bool,
        /// Limit download bandwidth in bytes per second (suffixes K/M/G = KiB/MiB/GiB per second, e.g. "500K").
        #[arg(long, value_name = "RATE")]
        limit_rate: Option<String>,
        /// Seconds to sleep before each download (pacing; decimals allowed, e.g. "2.5"; default 0).
        #[arg(long, default_value_t = 0.0, value_name = "SECS")]
        sleep_interval: f64,
        /// Maximum seconds to record a live HLS stream before finalizing (default: record until stream ends or Ctrl-C).
        #[arg(long, value_name = "SECS")]
        live_duration: Option<u64>,
    },
    /// Check GitHub Releases for newer MediaHub versions and/or sync the remote YouTube client matrix.
    #[command(
        after_help = "EXAMPLES:\n  mh update\n  mh update --json\n  mh update --clients-only\n  mh update --sync-clients --matrix-url https://example.com/clients_matrix.json"
    )]
    Update {
        /// Check for updates without writing any files to disk.
        #[arg(long)]
        check_only: bool,
        /// Download the matching release asset, verify SHA256SUMS, and replace this binary (keeps .old backup).
        #[arg(long, conflicts_with = "check_only")]
        apply: bool,
        /// Only refresh the remote YouTube InnerTube client matrix into the cache directory.
        #[arg(long)]
        clients_only: bool,
        /// Also refresh the remote YouTube InnerTube client matrix alongside the release check.
        #[arg(long)]
        sync_clients: bool,
        /// Custom URL for the remote clients_matrix.json file (implies client matrix sync unless --check-only).
        #[arg(long, value_name = "URL")]
        matrix_url: Option<String>,
        /// Allow syncing an unsigned custom --matrix-url when <url>.sig is missing (404).
        #[arg(long)]
        allow_unsigned_clients: bool,
        /// Fail closed if the detached Ed25519 signature (<url>.sig) is missing (even for the default GitHub URL).
        #[arg(long)]
        require_signed_clients: bool,
    },
    /// Inspect registered site plugins and their capabilities (offline).
    Plugins {
        #[command(subcommand)]
        action: PluginCommands,
    },
}

#[derive(Debug, Subcommand)]
pub enum PluginCommands {
    /// List all registered site plugins, supported domains, and capability flags.
    List,
}

/// Normalizes CLI arguments before `clap` parses them so bare 11-character YouTube video
/// IDs beginning with `-` (e.g. `-H0R6mmfA80`) are accepted on `info`, `formats`, and
/// `download` without breaking flags before or after the positional target.
pub fn normalize_cli_args(raw_args: Vec<OsString>) -> Vec<OsString> {
    let mut out = Vec::with_capacity(raw_args.len());
    let mut subcmd: Option<&'static str> = None;
    let mut expecting_value = false;
    let mut after_double_dash = false;
    let mut positional_seen = false;

    for (idx, arg) in raw_args.into_iter().enumerate() {
        if idx == 0 || after_double_dash {
            out.push(arg);
            continue;
        }
        let Some(s) = arg.to_str() else {
            expecting_value = false;
            out.push(arg);
            continue;
        };
        if expecting_value {
            expecting_value = false;
            out.push(arg);
            continue;
        }
        if s == "--" {
            after_double_dash = true;
            out.push(arg);
            continue;
        }
        if is_value_taking_option(s) {
            expecting_value = true;
            out.push(arg);
            continue;
        }
        if subcmd.is_none() {
            match s {
                "info" => subcmd = Some("info"),
                "formats" => subcmd = Some("formats"),
                "download" => subcmd = Some("download"),
                "search" => subcmd = Some("search"),
                "browse" => subcmd = Some("browse"),
                "update" => subcmd = Some("update"),
                "plugins" => subcmd = Some("plugins"),
                _ => {}
            }
            out.push(arg);
            continue;
        }

        let target_accepts_video_id = matches!(subcmd, Some("info" | "formats" | "download"));
        if target_accepts_video_id && !positional_seen {
            if is_dash_leading_youtube_id(s) {
                positional_seen = true;
                out.push(OsString::from(format!(
                    "https://www.youtube.com/watch?v={s}"
                )));
                continue;
            }
            if !s.starts_with('-') {
                positional_seen = true;
            }
        }
        out.push(arg);
    }
    out
}

fn is_value_taking_option(flag: &str) -> bool {
    matches!(
        flag,
        "--cookies"
            | "--cookies-from-browser"
            | "--proxy"
            | "--socket-timeout"
            | "--retries"
            | "--cache-dir"
            | "--client-matrix"
            | "--po-token"
            | "--po-token-url"
            | "--hl"
            | "--gl"
            | "-a"
            | "--batch-file"
            | "-f"
            | "--format"
            | "-S"
            | "--format-sort"
            | "--audio-lang"
            | "--merge-format"
            | "--audio-codec"
            | "--download-sections"
            | "-o"
            | "--output"
            | "--print"
            | "--trim-filenames"
            | "-j"
            | "--concurrency"
            | "--ffmpeg"
            | "--sub-langs"
            | "--sub-format"
            | "--sleep-subtitles"
            | "--limit-rate"
            | "--sleep-interval"
            | "--live-duration"
            | "--playlist-items"
            | "--limit"
            | "--download-archive"
            | "--plugin"
            | "--continuation"
            | "--sort"
            | "--upload-date"
            | "--duration"
            | "--type"
            | "--features"
            | "--matrix-url"
    )
}

fn is_dash_leading_youtube_id(s: &str) -> bool {
    s.len() == 11
        && s.starts_with('-')
        && !s.starts_with("--")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn norm(args: &[&str]) -> Vec<String> {
        normalize_cli_args(args.iter().map(OsString::from).collect())
            .into_iter()
            .map(|o| o.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn rewrites_dash_leading_video_id_preserving_surrounding_flags(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let cli = Cli::try_parse_from(norm(&[
            "mh",
            "--hl",
            "ar",
            "--gl",
            "EG",
            "download",
            "-H0R6mmfA80",
            "480p",
            "--merge-format",
            "mp4",
            "--audio-codec",
            "aac",
            "--download-sections",
            "*00:10-00:45",
            "--weak-pc",
            "-o",
            "downloads",
        ]))?;
        assert_eq!(cli.hl, "ar");
        assert_eq!(cli.gl.as_deref(), Some("EG"));
        match cli.command {
            Commands::Download {
                url,
                preset,
                merge_format,
                audio_codec,
                download_sections,
                weak_pc,
                output,
                ..
            } => {
                assert_eq!(
                    url.as_deref(),
                    Some("https://www.youtube.com/watch?v=-H0R6mmfA80")
                );
                assert_eq!(preset.as_deref(), Some("480p"));
                assert_eq!(merge_format, "mp4");
                assert_eq!(audio_codec, "aac");
                assert_eq!(download_sections.as_deref(), Some("*00:10-00:45"));
                assert!(weak_pc);
                assert_eq!(output, PathBuf::from("downloads"));
            }
            _ => return Err("expected Download command".into()),
        }
        Ok(())
    }

    #[test]
    fn parses_batch_file_and_update_subcommand() -> Result<(), Box<dyn std::error::Error>> {
        let batch_cli = Cli::try_parse_from(norm(&[
            "mh",
            "download",
            "-a",
            "urls.txt",
            "720p",
            "--ignore-errors",
        ]))?;
        match batch_cli.command {
            Commands::Download {
                url,
                batch_file,
                ignore_errors,
                ..
            } => {
                assert_eq!(batch_file, Some(PathBuf::from("urls.txt")));
                assert_eq!(url.as_deref(), Some("720p"));
                assert!(ignore_errors);
            }
            _ => return Err("expected Download command".into()),
        }

        let update_cli = Cli::try_parse_from(norm(&[
            "mh",
            "--json",
            "update",
            "--clients-only",
            "--matrix-url",
            "https://example.com/clients_matrix.json",
        ]))?;
        assert!(update_cli.json);
        match update_cli.command {
            Commands::Update {
                clients_only,
                matrix_url,
                ..
            } => {
                assert!(clients_only);
                assert_eq!(
                    matrix_url.as_deref(),
                    Some("https://example.com/clients_matrix.json")
                );
            }
            _ => return Err("expected Update command".into()),
        }
        Ok(())
    }

    #[test]
    fn handles_global_flags_before_dash_leading_id() -> Result<(), Box<dyn std::error::Error>> {
        let cli = Cli::try_parse_from(norm(&["mh", "info", "--json", "-H0R6mmfA80"]))?;
        assert!(cli.json);
        match cli.command {
            Commands::Info { url } => {
                assert_eq!(url, "https://www.youtube.com/watch?v=-H0R6mmfA80");
            }
            _ => return Err("expected Info command".into()),
        }
        Ok(())
    }

    #[test]
    fn does_not_rewrite_option_values_or_double_dash_or_help() {
        let out = norm(&["mh", "download", "-o", "-H0R6mmfA80", "dQw4w9WgXcQ"]);
        assert_eq!(out[3], "-H0R6mmfA80");
        assert_eq!(out[4], "dQw4w9WgXcQ");

        let dd = norm(&["mh", "download", "--", "-H0R6mmfA80"]);
        assert_eq!(dd[3], "-H0R6mmfA80");

        let help = norm(&["mh", "info", "--help"]);
        assert_eq!(help[2], "--help");
    }

    #[test]
    fn value_taking_options_stay_in_sync_with_clap_command() {
        use clap::CommandFactory;
        fn check_cmd(cmd: &clap::Command) {
            for arg in cmd.get_arguments() {
                if arg.is_positional() {
                    continue;
                }
                let takes_value = arg
                    .get_num_args()
                    .map(|r| r.max_values() > 0)
                    .unwrap_or(false)
                    && !matches!(
                        arg.get_action(),
                        clap::ArgAction::SetTrue
                            | clap::ArgAction::SetFalse
                            | clap::ArgAction::Count
                            | clap::ArgAction::Help
                            | clap::ArgAction::Version
                    );
                if !takes_value {
                    continue;
                }
                if let Some(long) = arg.get_long() {
                    let flag = format!("--{long}");
                    assert!(
                        is_value_taking_option(&flag),
                        "missing value-taking long flag {flag} in is_value_taking_option"
                    );
                }
                if let Some(short) = arg.get_short() {
                    let flag = format!("-{short}");
                    assert!(
                        is_value_taking_option(&flag),
                        "missing value-taking short flag {flag} in is_value_taking_option"
                    );
                }
            }
            for sub in cmd.get_subcommands() {
                check_cmd(sub);
            }
        }
        check_cmd(&Cli::command());
    }
}
