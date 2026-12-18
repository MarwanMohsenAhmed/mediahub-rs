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
    about = "MediaHub — fast, plugin-based media extractor and downloader"
)]
struct Cli {
    /// Path to a Netscape cookies.txt file.
    #[arg(long, global = true)]
    cookies: Option<PathBuf>,

    /// Directory for disk TTL cache (defaults to ./.mediahub-cache).
    #[arg(long, global = true)]
    cache_dir: Option<PathBuf>,

    /// Emit machine-readable JSON output where supported.
    #[arg(long, global = true)]
    json: bool,

    /// Enable verbose debug logging.
    #[arg(short, long, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Fetch and display media metadata for a URL.
    Info {
        /// Media URL to inspect.
        url: String,
    },
    /// List all extracted stream formats and provenance for a URL.
    Formats {
        /// Media URL to inspect.
        url: String,
    },
    /// Search a plugin (default: youtube) for videos, channels, and playlists.
    Search {
        /// Search query text.
        query: String,
        /// Plugin ID to search.
        #[arg(long, default_value = "youtube")]
        plugin: String,
        /// Optional pagination continuation token from a previous search.
        #[arg(long)]
        continuation: Option<String>,
        /// Maximum number of cards to return.
        #[arg(long, default_value_t = 15)]
        limit: usize,
    },
    /// Browse a channel or playlist URL with optional continuation pagination.
    Browse {
        /// Channel or playlist URL (or browse ID).
        url: String,
        /// Optional continuation token.
        #[arg(long)]
        continuation: Option<String>,
        /// Maximum number of cards to return.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Download a media URL using a format preset (best, progressive, audio, 1080p, 720p, 360p).
    Download {
        /// Media URL to download.
        url: String,
        /// Format selection preset (default: best).
        #[arg(default_value = "best")]
        preset: String,
        /// Output directory (default: current working directory).
        #[arg(short, long, default_value = ".")]
        output: PathBuf,
        /// Concurrent range connections for large downloads.
        #[arg(short = 'j', long, default_value_t = 4)]
        concurrency: usize,
        /// Path or command name for ffmpeg.
        #[arg(long, default_value = "ffmpeg")]
        ffmpeg: String,
        /// Disable resuming existing .part files.
        #[arg(long)]
        no_resume: bool,
    },
    /// Inspect registered site plugins.
    Plugins {
        #[command(subcommand)]
        action: PluginCommands,
    },
}

#[derive(Debug, Subcommand)]
enum PluginCommands {
    /// List all registered site plugins, domains, and capabilities.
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
                    "{:<6} {:<6} {:<10} {:<12} {:<16} {:<14} {:<10} CLIENT",
                    "ID", "EXT", "RES", "TYPE", "VCODEC", "ACODEC", "BITRATE"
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
            // Honor `--limit` uniformly in both `--json` and text output modes.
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
            // Honor `--limit` uniformly in both `--json` and text output modes.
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
            output,
            concurrency,
            ffmpeg,
            no_resume,
        } => {
            let parsed_preset = FormatPreset::parse(&preset)?;
            let result = dispatcher.extract(&url).await?;
            let selected = select_formats(&result.item.formats, parsed_preset)?;
            match &selected {
                SelectedStream::Progressive(f) => {
                    println!(
                        "Selected progressive format {} ({}, {}p, via {})",
                        f.format_id,
                        f.container,
                        f.height.unwrap_or(0),
                        f.provenance.client_name
                    );
                }
                SelectedStream::AudioOnly(f) => {
                    println!(
                        "Selected audio format {} ({}, via {})",
                        f.format_id, f.container, f.provenance.client_name
                    );
                }
                SelectedStream::VideoAndAudio { video, audio } => {
                    println!(
                        "Selected adaptive formats: video {} ({}p {}) + audio {} ({} via {})",
                        video.format_id,
                        video.height.unwrap_or(0),
                        video.container,
                        audio.format_id,
                        audio.container,
                        video.provenance.client_name
                    );
                }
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
            println!("Saved: {}", final_path.display());
        }
        Commands::Plugins { .. } => {}
    }
    Ok(())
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
        "hls"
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
    println!(
        "{:<6} {:<6} {:<10} {:<12} {:<16} {:<14} {:<10} {}",
        fmt.format_id,
        fmt.container,
        res,
        kind,
        truncate(vcodec, 15),
        truncate(acodec, 13),
        kbps,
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
