//! Fast CLI frontend (`mh`) for MediaHub.
//!
//! Commands:
//! - `mh info <url>`
//! - `mh formats <url>`
//! - `mh search <query>`
//! - `mh browse <url>`
//! - `mh download <url> [preset]`
//! - `mh plugins list`

use clap::{Parser, Subcommand};
use mh_cache::DiskCache;
use mh_core::{select_formats, Dispatcher, FormatPreset, PluginRegistry, SelectedStream};
use mh_dl::{DownloadOptions, DownloadPhase, DownloadProgress, Downloader};
use mh_net::{CookieJar, NetClient, NetConfig, NetHost};
use mh_plugin_youtube::YouTubePlugin;
use mh_types::MediaFormat;
use serde_json::json;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "mh",
    version,
    about = "MediaHub — fast, plugin-based Rust media extractor and downloader",
    long_about = "MediaHub (mh) is a fast, native Rust media extraction engine and CLI.\n\nAll machine-readable --json output is written cleanly to stdout;\nprogress bars, warnings, and debug logs are always written to stderr.",
    after_help = "EXAMPLES:\n  mh info \"https://www.youtube.com/watch?v=dQw4w9WgXcQ\"\n  mh info dQw4w9WgXcQ\n  mh formats \"https://www.youtube.com/watch?v=dQw4w9WgXcQ\"\n  mh search \"El Waili\" --limit 5\n  mh download \"https://www.youtube.com/watch?v=dQw4w9WgXcQ\" 1080p -o downloads\n  mh download dQw4w9WgXcQ -f 137+251 -o downloads\n  mh download \"https://www.youtube.com/watch?v=dQw4w9WgXcQ\" 720p --write-subs --sub-langs en,ar --sub-format srt"
)]
struct Cli {
    /// Path to a Netscape cookies.txt file (only sent to cookie-capable clients).
    #[arg(long, global = true, value_name = "PATH")]
    cookies: Option<PathBuf>,

    /// Directory for disk TTL cache (defaults to ./.mediahub-cache).
    #[arg(long, global = true, value_name = "DIR")]
    cache_dir: Option<PathBuf>,

    /// Emit machine-readable JSON output on stdout (logs/warnings stay on stderr).
    #[arg(long, global = true)]
    json: bool,

    /// Enable verbose debug logging on stderr.
    #[arg(short, long, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Fetch and display video metadata, formats count, subtitles, and chapters.
    #[command(
        after_help = "EXAMPLE:\n  mh info --json \"https://www.youtube.com/watch?v=dQw4w9WgXcQ\"\n  mh info dQw4w9WgXcQ"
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
        after_help = "EXAMPLES:\n  mh search \"الوايلي\" --limit 5\n  mh search \"lofi hip hop\" --limit 10 --json"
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
    /// Download media with automatic .part resume, HLS support, and optional subtitles.
    #[command(
        long_about = "Download a media URL using a format preset or explicit format IDs.\n\nPresets & Selectors:\n  best         Highest-resolution video + best default-language audio (ffmpeg -c copy mux)\n  progressive  Single pre-muxed video+audio stream (no ffmpeg required)\n  audio        Best default-language audio-only stream (Opus preferred over M4A)\n  <height>p    Cap resolution, e.g. 2160p, 1080p, 720p, 480p, 360p\n  <id>         Explicit single format ID from `mh formats` (e.g. 18, 251, 140-drc)\n  <vid>+<aid>  Explicit adaptive video+audio pair (e.g. 137+251, 248+251-0)\n\nInterrupted downloads preserve .part and .part.meta (1 MiB chunk bitmap)\nand resume automatically on rerun unless --no-resume is passed.",
        after_help = "EXAMPLES:\n  mh download \"https://www.youtube.com/watch?v=dQw4w9WgXcQ\" 1080p -o downloads\n  mh download dQw4w9WgXcQ -f 137+251 -o downloads\n  mh download \"https://www.youtube.com/watch?v=dQw4w9WgXcQ\" audio -o music\n  mh download \"https://www.youtube.com/watch?v=dQw4w9WgXcQ\" 720p --write-subs --write-auto-subs --sub-langs en,ar --sub-format srt"
    )]
    Download {
        /// Media URL, schemeless URL, or 11-character YouTube video ID.
        url: String,
        /// Format selection preset or explicit ID: best, progressive, audio, <height>p, <id>, or <vid>+<aid>.
        #[arg(default_value = "best")]
        preset: String,
        /// Explicit format selector (overrides positional preset; e.g. `-f 137+251` or `-f 251`).
        #[arg(short = 'f', long = "format", value_name = "SPEC")]
        format: Option<String>,
        /// Output directory (created automatically if missing; default: current directory).
        #[arg(short, long, default_value = ".", value_name = "DIR")]
        output: PathBuf,
        /// Concurrent 1 MiB byte-range or HLS fragment workers.
        #[arg(short = 'j', long, default_value_t = 4, value_name = "N")]
        concurrency: usize,
        /// Path or command name for ffmpeg (required for adaptive video+audio muxing).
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
        /// Subtitle output format: "vtt" (default) or "srt".
        #[arg(long, default_value = "vtt", value_name = "FMT")]
        sub_format: String,
    },
    /// Inspect registered site plugins and their capabilities (offline).
    Plugins {
        #[command(subcommand)]
        action: PluginCommands,
    },
}

#[derive(Debug, Subcommand)]
enum PluginCommands {
    /// List all registered site plugins, supported domains, and capability flags.
    List,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_tracing(cli.verbose);

    // Fast path: `plugins list` requires zero network/runtime startup.
    if let Commands::Plugins {
        action: PluginCommands::List,
    } = &cli.command
    {
        let registry = build_registry();
        if cli.json {
            let manifests = registry.list_manifests();
            match serde_json::to_string_pretty(&manifests) {
                Ok(out) => println!("{out}"),
                Err(err) => {
                    eprintln!("error: failed to serialize plugins: {err}");
                    return ExitCode::FAILURE;
                }
            }
        } else {
            println!(
                "{:<12} {:<10} {:<36} CAPABILITIES",
                "ID", "VERSION", "DOMAINS"
            );
            for m in registry.list_manifests() {
                let mut caps = Vec::new();
                if m.capabilities.extract_item {
                    caps.push("extract");
                }
                if m.capabilities.search {
                    caps.push("search");
                }
                if m.capabilities.browse_channel {
                    caps.push("channel");
                }
                if m.capabilities.browse_playlist {
                    caps.push("playlist");
                }
                if m.capabilities.live_streams {
                    caps.push("live");
                }
                println!(
                    "{:<12} {:<10} {:<36} {}",
                    m.id,
                    m.version,
                    m.domains.join(", "),
                    caps.join(",")
                );
            }
        }
        return ExitCode::SUCCESS;
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: failed to start async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run_async(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run_async(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let cookies = match &cli.cookies {
        Some(path) => CookieJar::from_netscape_file(path)?,
        None => CookieJar::empty(),
    };
    let cache_dir = cli
        .cache_dir
        .unwrap_or_else(|| PathBuf::from(".mediahub-cache"));
    let cache = Arc::new(DiskCache::new(cache_dir)?);
    let net_client = NetClient::new(NetConfig {
        cookies,
        ..NetConfig::default()
    })?;
    let host = Arc::new(NetHost::new(net_client.clone(), Some(cache)));
    let dispatcher = Dispatcher::new(build_registry(), host);

    match cli.command {
        Commands::Info { url } => {
            let result = dispatcher.extract(&url).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                let item = &result.item;
                println!("Title: {}", item.title);
                println!("ID: {} ({})", item.id, item.plugin_id);
                println!("URL: {}", item.url);
                if let Some(ch) = &item.channel_name {
                    println!("Channel: {ch}");
                }
                if let Some(dur) = item.duration_secs {
                    println!("Duration: {}", format_duration(dur));
                }
                if let Some(views) = item.view_count {
                    println!("Views: {views}");
                }
                if let Some(date) = &item.upload_date {
                    println!("Uploaded: {date}");
                }
                println!("Live: {}", item.is_live);
                println!("Formats: {}", item.formats.len());
                if !item.subtitles.is_empty() {
                    let manual = item.subtitles.iter().filter(|s| !s.is_auto).count();
                    let auto = item.subtitles.len().saturating_sub(manual);
                    println!("Subtitles: {manual} manual, {auto} auto");
                }
                if !item.chapters.is_empty() {
                    println!("Chapters: {}", item.chapters.len());
                }
                for w in &result.warnings {
                    eprintln!("warning: {w}");
                }
            }
        }
        Commands::Formats { url } => {
            let result = dispatcher.extract(&url).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&result.item.formats)?);
            } else {
                println!("{} ({})\n", result.item.title, result.item.id);
                println!(
                    "{:<12} {:<6} {:<10} {:<12} {:<16} {:<14} {:<10} {:<12} CLIENT",
                    "ID", "EXT", "RES", "TYPE", "VCODEC", "ACODEC", "BITRATE", "LANG"
                );
                for fmt in &result.item.formats {
                    print_format_row(fmt);
                }
                for w in &result.warnings {
                    eprintln!("\nwarning: {w}");
                }
            }
        }
        Commands::Search {
            query,
            plugin,
            continuation,
            limit,
        } => {
            let mut page = dispatcher
                .search(&plugin, &query, continuation.as_deref())
                .await?;
            page.items.truncate(limit);
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&page)?);
            } else {
                for (idx, card) in page.items.iter().enumerate() {
                    let dur = card.duration_text.as_deref().unwrap_or("-");
                    let ch = card.channel_name.as_deref().unwrap_or("-");
                    println!("{:>2}. [{}] {} ({})", idx + 1, dur, card.title, ch);
                    println!("   {}", card.url);
                }
                if let Some(tok) = page.continuation {
                    println!("\nNext page token: {tok}");
                }
            }
        }
        Commands::Browse {
            url,
            continuation,
            limit,
        } => {
            let mut page = dispatcher.browse(&url, continuation.as_deref()).await?;
            page.items.truncate(limit);
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&page)?);
            } else {
                if let Some(title) = &page.title {
                    println!("=== {title} ===\n");
                }
                for (idx, card) in page.items.iter().enumerate() {
                    let dur = card.duration_text.as_deref().unwrap_or("-");
                    println!("{:>2}. [{}] {}", idx + 1, dur, card.title);
                    println!("   {}", card.url);
                }
                if let Some(tok) = page.continuation {
                    println!("\nNext page token: {tok}");
                }
            }
        }
        Commands::Download {
            url,
            preset,
            format,
            output,
            concurrency,
            ffmpeg,
            no_resume,
            write_subs,
            write_auto_subs,
            sub_langs,
            sub_format,
        } => {
            let selector_str = format.as_deref().unwrap_or(&preset);
            let parsed_preset = FormatPreset::parse(selector_str)?;
            let result = dispatcher.extract(&url).await?;
            let selected = select_formats(&result.item.formats, parsed_preset)?;
            let (selected_summary, selected_ids) = describe_selection(&selected);
            if cli.json {
                eprintln!("{selected_summary}");
            } else {
                println!("{selected_summary}");
            }

            let (tx, mut rx) = mpsc::channel::<DownloadProgress>(64);
            let progress_task = tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    match ev.phase {
                        DownloadPhase::Starting => {
                            eprint!("\r[{}] starting...", ev.label);
                        }
                        DownloadPhase::Downloading => {
                            let speed_mib = ev.speed_bps / (1024.0 * 1024.0);
                            if let Some(pct) = ev.percent() {
                                eprint!(
                                    "\r[{}] {:>5.1}% ({:.1} MiB) @ {:.2} MiB/s ",
                                    ev.label,
                                    pct,
                                    ev.downloaded_bytes as f64 / (1024.0 * 1024.0),
                                    speed_mib
                                );
                            } else {
                                eprint!(
                                    "\r[{}] {:.1} MiB @ {:.2} MiB/s ",
                                    ev.label,
                                    ev.downloaded_bytes as f64 / (1024.0 * 1024.0),
                                    speed_mib
                                );
                            }
                        }
                        DownloadPhase::Muxing => {
                            eprintln!("\n[mux] merging video + audio with ffmpeg...");
                        }
                        DownloadPhase::Finished => {
                            eprintln!();
                        }
                    }
                    let _ = io::stderr().flush();
                }
            });

            let downloader = Downloader::new(
                net_client,
                DownloadOptions {
                    concurrency,
                    ffmpeg_bin: ffmpeg,
                    resume: !no_resume,
                    ..DownloadOptions::default()
                },
            );
            let base_name = format!("{} [{}]", result.item.title, result.item.id);
            let final_path = downloader
                .download_selected(&selected, &output, &base_name, Some(tx))
                .await?;
            let _ = progress_task.await;

            let sub_paths = if write_subs || write_auto_subs {
                let langs: Vec<String> = sub_langs
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
                downloader
                    .download_subtitles(
                        &result.item.subtitles,
                        &output,
                        &base_name,
                        write_subs,
                        write_auto_subs,
                        &langs,
                        &sub_format,
                    )
                    .await?
            } else {
                Vec::new()
            };

            if cli.json {
                let bytes = tokio::fs::metadata(&final_path)
                    .await
                    .map(|m| m.len())
                    .unwrap_or(0);
                let out_json = json!({
                    "id": result.item.id,
                    "title": result.item.title,
                    "path": final_path.display().to_string(),
                    "bytes": bytes,
                    "format_ids": selected_ids,
                    "subtitles": sub_paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
                    "warnings": result.warnings,
                });
                println!("{}", serde_json::to_string_pretty(&out_json)?);
            } else {
                println!("Saved: {}", final_path.display());
                for p in sub_paths {
                    println!("Saved subtitle: {}", p.display());
                }
            }
        }
        Commands::Plugins { .. } => {}
    }
    Ok(())
}

fn describe_selection(selected: &SelectedStream) -> (String, Vec<String>) {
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

fn build_registry() -> PluginRegistry {
    let mut registry = PluginRegistry::new();
    registry.register(Arc::new(YouTubePlugin::new()));
    registry
}

fn init_tracing(verbose: bool) {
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

fn print_format_row(fmt: &MediaFormat) {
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
    } else {
        "audio-only"
    };
    let vcodec = fmt.video_codec.as_deref().unwrap_or("-");
    let acodec = fmt.audio_codec.as_deref().unwrap_or("-");
    let kbps = fmt
        .bitrate_bps
        .map(|b| format!("{}k", b / 1000))
        .unwrap_or_else(|| "-".to_string());
    let lang = match (&fmt.language, fmt.is_default_audio, fmt.is_drc) {
        (Some(l), true, true) => format!("{l}*(drc)"),
        (Some(l), true, false) => format!("{l}*"),
        (Some(l), false, true) => format!("{l}(drc)"),
        (Some(l), false, false) => l.clone(),
        (None, _, true) => "drc".to_string(),
        (None, _, false) => "-".to_string(),
    };
    println!(
        "{:<12} {:<6} {:<10} {:<12} {:<16} {:<14} {:<10} {:<12} {}",
        truncate(&fmt.format_id, 12),
        fmt.container,
        res,
        kind,
        truncate(vcodec, 15),
        truncate(acodec, 13),
        kbps,
        truncate(&lang, 11),
        fmt.provenance.client_name
    );
}

/// UTF-8 safe character-boundary truncation.
fn truncate(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let char_count = s.chars().count();
    if char_count <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn format_duration(secs: u64) -> String {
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
        assert_eq!(truncate("avc1.640028", 15), "avc1.640028");
        assert_eq!(truncate("الوايلي - أغنية جديدة", 8), "الوايلي…");
        assert_eq!(truncate("🔥🚀🎵🎬", 3), "🔥🚀…");
        assert_eq!(truncate("abc", 0), "");
    }
}
