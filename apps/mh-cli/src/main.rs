//! Fast CLI frontend (`mh`) for MediaHub.
//!
//! Commands:
//! - `mh info <url>`
//! - `mh formats <url>`
//! - `mh search <query>`
//! - `mh browse <url>`
//! - `mh download <url> [preset]` (supports single videos, playlists, and channels)
//! - `mh plugins list`

use clap::{Parser, Subcommand};
use mh_cache::DiskCache;
use mh_core::{select_formats_with_lang, Dispatcher, FormatPreset, PluginRegistry, SelectedStream};
use mh_dl::{
    DownloadOptions, DownloadPhase, DownloadProgress, Downloader, EmbedSubtitle, MuxExtras,
};
use mh_net::{CookieJar, NetClient, NetConfig, NetHost};
use mh_plugin_youtube::{po_token::build_po_token_provider, YouTubePlugin};
use mh_types::{MediaCardKind, MediaFormat, PluginError, PluginResult};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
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
    after_help = "EXAMPLES:\n  mh info \"https://www.youtube.com/watch?v=dQw4w9WgXcQ\"\n  mh info dQw4w9WgXcQ\n  mh formats \"https://www.youtube.com/watch?v=dQw4w9WgXcQ\"\n  mh search \"El Waili\" --limit 5\n  mh download \"https://www.youtube.com/watch?v=dQw4w9WgXcQ\" 1080p --embed-subs --embed-chapters -o downloads\n  mh download \"https://www.youtube.com/watch?v=0e3GPea1Tyg\" 1080p --audio-lang es -o downloads\n  mh download \"https://www.youtube.com/playlist?list=PL...\" 720p --playlist-items 1-5 --ignore-errors --download-archive archive.txt -o downloads"
)]
struct Cli {
    /// Path to a Netscape cookies.txt file (only sent to cookie-capable clients).
    #[arg(long, global = true, value_name = "PATH")]
    cookies: Option<PathBuf>,

    /// Directory for disk TTL cache (defaults to ./.mediahub-cache).
    #[arg(long, global = true, value_name = "DIR")]
    cache_dir: Option<PathBuf>,

    /// Static YouTube Proof-of-Origin (PO) token (overrides MH_PO_TOKEN env var).
    #[arg(long, global = true, value_name = "TOKEN")]
    po_token: Option<String>,

    /// Base URL of a bgutil-compatible HTTP PO-token provider (overrides MH_PO_TOKEN_URL, e.g. http://127.0.0.1:4416).
    #[arg(long, global = true, value_name = "URL")]
    po_token_url: Option<String>,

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
#[allow(clippy::large_enum_variant)]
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
    /// Download a video, playlist, or channel with .part resume, HLS, subtitles, and metadata embedding.
    #[command(
        long_about = "Download a media URL, playlist, or channel using a format preset or explicit format IDs.\n\nPresets & Selectors:\n  best         Highest-resolution video + best audio (ffmpeg -c copy mux)\n  progressive  Single pre-muxed video+audio stream (no ffmpeg required)\n  audio        Best audio-only stream (Opus preferred over M4A)\n  <height>p    Cap resolution, e.g. 2160p, 1080p, 720p, 480p, 360p\n  <id>         Explicit single format ID from `mh formats` (e.g. 18, 251, 140-drc)\n  <vid>+<aid>  Explicit adaptive video+audio pair (e.g. 137+251, 248+251-0)\n\nInterrupted downloads preserve .part and .part.meta (1 MiB chunk bitmap)\nand resume automatically on rerun unless --no-resume is passed.",
        after_help = "EXAMPLES:\n  mh download \"https://www.youtube.com/watch?v=dQw4w9WgXcQ\" 1080p -o downloads\n  mh download dQw4w9WgXcQ -f 137+251 -o downloads\n  mh download \"https://www.youtube.com/watch?v=0e3GPea1Tyg\" 720p --audio-lang es -o downloads\n  mh download \"https://www.youtube.com/watch?v=aircAruvnKk\" 720p --embed-subs --embed-chapters -o downloads\n  mh download \"https://www.youtube.com/playlist?list=PL...\" 720p --playlist-items 1-5 --ignore-errors --download-archive done.txt -o downloads"
    )]
    Download {
        /// Video, playlist, or channel URL, schemeless URL, or 11-character YouTube video ID.
        url: String,
        /// Format selection preset or explicit ID: best, progressive, audio, <height>p, <id>, or <vid>+<aid>.
        #[arg(default_value = "best")]
        preset: String,
        /// Explicit format selector (overrides positional preset; e.g. `-f 137+251` or `-f 251`).
        #[arg(short = 'f', long = "format", value_name = "SPEC")]
        format: Option<String>,
        /// Preferred audio language code for multi-audio videos (e.g. "en", "es", "ar", "orig").
        #[arg(long, value_name = "LANG")]
        audio_lang: Option<String>,
        /// Output directory (created automatically if missing; default: current directory).
        #[arg(short, long, default_value = ".", value_name = "DIR")]
        output: PathBuf,
        /// Concurrent 1 MiB byte-range or HLS fragment workers.
        #[arg(short = 'j', long, default_value_t = 4, value_name = "N")]
        concurrency: usize,
        /// Path or command name for ffmpeg (required for adaptive muxing and embedding).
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
        /// Embed downloaded subtitles into the output .mkv/.mp4 container via ffmpeg.
        #[arg(long)]
        embed_subs: bool,
        /// Embed extracted chapter markers into the output .mkv/.mp4 container via ffmpeg.
        #[arg(long)]
        embed_chapters: bool,
        /// 1-indexed playlist/channel item selection (e.g. "1-5", "1,3,5", "2-").
        #[arg(long, value_name = "SPEC")]
        playlist_items: Option<String>,
        /// Maximum number of playlist/channel items to download.
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        /// Continue downloading remaining playlist/channel items when an individual item fails.
        #[arg(short = 'i', long)]
        ignore_errors: bool,
        /// Record and skip already-downloaded video IDs in this archive file.
        #[arg(long, value_name = "FILE")]
        download_archive: Option<PathBuf>,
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

#[cfg(unix)]
fn ignore_sigxfsz() {
    // Ignore SIGXFSZ so hitting RLIMIT_FSIZE returns a clean EFBIG io::Error
    // instead of abruptly killing the process with signal 25.
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
    }
}

fn main() -> ExitCode {
    #[cfg(unix)]
    ignore_sigxfsz();

    let cli = Cli::parse();
    init_tracing(cli.verbose);

    // Fast path: `plugins list` requires zero network/runtime startup.
    if let Commands::Plugins {
        action: PluginCommands::List,
    } = &cli.command
    {
        let registry = build_registry(cli.po_token.as_deref(), cli.po_token_url.as_deref());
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

struct DownloadParams {
    preset: FormatPreset,
    audio_lang: Option<String>,
    output: PathBuf,
    write_subs: bool,
    write_auto_subs: bool,
    sub_langs: Vec<String>,
    sub_format: String,
    embed_subs: bool,
    embed_chapters: bool,
    json_mode: bool,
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
    let registry = build_registry(cli.po_token.as_deref(), cli.po_token_url.as_deref());
    let dispatcher = Dispatcher::new(registry, host);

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
            audio_lang,
            output,
            concurrency,
            ffmpeg,
            no_resume,
            write_subs,
            write_auto_subs,
            sub_langs,
            sub_format,
            embed_subs,
            embed_chapters,
            playlist_items,
            limit,
            ignore_errors,
            download_archive,
        } => {
            let selector_str = format.as_deref().unwrap_or(&preset);
            let parsed_preset = FormatPreset::parse(selector_str)?;
            let parsed_sub_langs: Vec<String> = sub_langs
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();

            let downloader = Downloader::new(
                net_client,
                DownloadOptions {
                    concurrency,
                    ffmpeg_bin: ffmpeg,
                    resume: !no_resume,
                    ..DownloadOptions::default()
                },
            );
            let params = DownloadParams {
                preset: parsed_preset,
                audio_lang,
                output,
                write_subs,
                write_auto_subs,
                sub_langs: parsed_sub_langs,
                sub_format,
                embed_subs,
                embed_chapters,
                json_mode: cli.json,
            };

            let is_batch =
                is_playlist_or_channel_url(&url) || playlist_items.is_some() || limit.is_some();

            if is_batch {
                run_batch_download(
                    &dispatcher,
                    &downloader,
                    &url,
                    &params,
                    playlist_items.as_deref(),
                    limit,
                    ignore_errors,
                    download_archive.as_deref(),
                )
                .await?;
            } else {
                let mut archive = match download_archive.as_deref() {
                    Some(p) => load_download_archive(p).await?,
                    None => HashSet::new(),
                };
                let outcome =
                    download_single_video(&dispatcher, &downloader, &url, &params, &archive)
                        .await?;
                if outcome.status == "succeeded" {
                    if let Some(archive_path) = download_archive.as_deref() {
                        let key = archive_entry_key("youtube", &outcome.id);
                        if archive.insert(key.clone()) {
                            append_download_archive(archive_path, &key).await?;
                        }
                    }
                }
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&outcome.to_json())?);
                } else if outcome.status == "skipped" {
                    println!("Skipped (already in archive): {}", outcome.id);
                } else {
                    if let Some(p) = &outcome.path {
                        println!("Saved: {}", p.display());
                    }
                    for s in &outcome.subtitles {
                        println!("Saved subtitle: {}", s.display());
                    }
                }
            }
        }
        Commands::Plugins { .. } => {}
    }
    Ok(())
}

struct SingleDownloadOutcome {
    id: String,
    title: String,
    status: &'static str,
    path: Option<PathBuf>,
    bytes: u64,
    format_ids: Vec<String>,
    subtitles: Vec<PathBuf>,
    embedded_subs: usize,
    embedded_chapters: usize,
    warnings: Vec<String>,
    error: Option<String>,
}

impl SingleDownloadOutcome {
    fn to_json(&self) -> Value {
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

async fn download_single_video(
    dispatcher: &Dispatcher,
    downloader: &Downloader,
    url: &str,
    params: &DownloadParams,
    archive: &HashSet<String>,
) -> PluginResult<SingleDownloadOutcome> {
    let result = dispatcher.extract(url).await?;
    let archive_key = archive_entry_key(&result.item.plugin_id, &result.item.id);
    if archive.contains(&archive_key) {
        return Ok(SingleDownloadOutcome {
            id: result.item.id,
            title: result.item.title,
            status: "skipped",
            path: None,
            bytes: 0,
            format_ids: Vec::new(),
            subtitles: Vec::new(),
            embedded_subs: 0,
            embedded_chapters: 0,
            warnings: result.warnings,
            error: None,
        });
    }

    let selected = select_formats_with_lang(
        &result.item.formats,
        params.preset.clone(),
        params.audio_lang.as_deref(),
    )?;
    let (selected_summary, selected_ids) = describe_selection(&selected);
    if params.json_mode {
        eprintln!("{selected_summary}");
    } else {
        println!("{selected_summary}");
    }

    let base_name = format!("{} [{}]", result.item.title, result.item.id);

    // Download subtitles first if requested (or when `--embed-subs` is active) so they can
    // be embedded in a single atomic ffmpeg mux pass.
    let need_subs = params.write_subs || params.write_auto_subs || params.embed_subs;
    let effective_write_subs = params.write_subs || (params.embed_subs && !params.write_auto_subs);
    let effective_sub_format = if params.embed_subs && params.sub_format.eq_ignore_ascii_case("vtt")
    {
        "srt"
    } else {
        params.sub_format.as_str()
    };

    let sub_paths = if need_subs {
        downloader
            .download_subtitles(
                &result.item.subtitles,
                &params.output,
                &base_name,
                effective_write_subs,
                params.write_auto_subs,
                &params.sub_langs,
                effective_sub_format,
            )
            .await?
    } else {
        Vec::new()
    };

    let mut extras = MuxExtras::default();
    if params.embed_chapters {
        extras.chapters = result.item.chapters.clone();
    }
    if params.embed_subs {
        for path in &sub_paths {
            let lang = infer_lang_from_sub_filename(path);
            extras.subtitles.push(EmbedSubtitle {
                path: path.clone(),
                lang,
                title: None,
            });
        }
    }
    let embedded_subs = extras.subtitles.len();
    let embedded_chapters = extras.chapters.len();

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
                    eprintln!("\n[mux] merging streams/metadata with ffmpeg...");
                }
                DownloadPhase::Finished => {
                    eprintln!();
                }
            }
            let _ = io::stderr().flush();
        }
    });

    let final_path = downloader
        .download_selected_with_extras(
            &selected,
            &params.output,
            &base_name,
            &extras,
            result.item.duration_secs,
            Some(tx),
        )
        .await?;
    let _ = progress_task.await;

    // If `--embed-subs` was requested without `--write-subs`/`--write-auto-subs`, remove
    // temporary sidecar subtitle files after successful embedding.
    let kept_subs = if params.embed_subs && !params.write_subs && !params.write_auto_subs {
        for p in &sub_paths {
            let _ = tokio::fs::remove_file(p).await;
        }
        Vec::new()
    } else {
        sub_paths
    };

    let bytes = tokio::fs::metadata(&final_path)
        .await
        .map(|m| m.len())
        .unwrap_or(0);

    Ok(SingleDownloadOutcome {
        id: result.item.id,
        title: result.item.title,
        status: "succeeded",
        path: Some(final_path),
        bytes,
        format_ids: selected_ids,
        subtitles: kept_subs,
        embedded_subs,
        embedded_chapters,
        warnings: result.warnings,
        error: None,
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_batch_download(
    dispatcher: &Dispatcher,
    downloader: &Downloader,
    playlist_url: &str,
    params: &DownloadParams,
    playlist_items: Option<&str>,
    limit: Option<usize>,
    ignore_errors: bool,
    archive_path: Option<&Path>,
) -> PluginResult<()> {
    let mut archive = match archive_path {
        Some(p) => load_download_archive(p).await?,
        None => HashSet::new(),
    };

    // Paginate browse results up to what is needed for `--limit` / `--playlist-items`.
    let max_needed = compute_max_browse_items(playlist_items, limit);
    let mut cards = Vec::new();
    let mut continuation: Option<String> = None;
    let mut pages_fetched = 0usize;
    loop {
        let page = dispatcher
            .browse(playlist_url, continuation.as_deref())
            .await?;
        for card in page.items {
            if card.kind == MediaCardKind::Video {
                cards.push(card);
            }
        }
        pages_fetched += 1;
        if let Some(cap) = max_needed {
            if cards.len() >= cap {
                break;
            }
        }
        if pages_fetched >= 20 {
            break;
        }
        match page.continuation {
            Some(tok) if !tok.is_empty() => continuation = Some(tok),
            _ => break,
        }
    }

    if cards.is_empty() {
        return Err(PluginError::NotFound(format!(
            "no video items found in playlist/channel '{playlist_url}'"
        )));
    }

    let mut selected_indices: Vec<usize> = match playlist_items {
        Some(spec) => parse_playlist_items(spec, cards.len())?,
        None => (0..cards.len()).collect(),
    };
    if let Some(lim) = limit {
        selected_indices.truncate(lim);
    }

    let mut succeeded = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let mut item_outcomes: Vec<Value> = Vec::with_capacity(selected_indices.len());

    for (pos, idx) in selected_indices.iter().enumerate() {
        let card = &cards[*idx];
        let arch_key = archive_entry_key("youtube", &card.id);
        if archive.contains(&arch_key) {
            skipped += 1;
            if !params.json_mode {
                println!(
                    "[{}/{}] Skipped (archive): {} ({})",
                    pos + 1,
                    selected_indices.len(),
                    card.title,
                    card.id
                );
            }
            item_outcomes.push(json!({
                "index": idx + 1,
                "id": card.id,
                "title": card.title,
                "status": "skipped",
            }));
            continue;
        }

        eprintln!(
            "[{}/{}] Downloading {} ({})",
            pos + 1,
            selected_indices.len(),
            card.title,
            card.id
        );
        match download_single_video(dispatcher, downloader, &card.url, params, &archive).await {
            Ok(outcome) => {
                if outcome.status == "skipped" {
                    skipped += 1;
                } else {
                    succeeded += 1;
                    if let Some(arch_p) = archive_path {
                        let key = archive_entry_key("youtube", &outcome.id);
                        if archive.insert(key.clone()) {
                            append_download_archive(arch_p, &key).await?;
                        }
                    }
                    if !params.json_mode {
                        if let Some(p) = &outcome.path {
                            println!("Saved: {}", p.display());
                        }
                    }
                }
                let mut val = outcome.to_json();
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("index".to_string(), json!(idx + 1));
                }
                item_outcomes.push(val);
            }
            Err(err) => {
                failed += 1;
                let err_msg = err.to_string();
                eprintln!("error on item {} ({}): {err_msg}", idx + 1, card.id);
                item_outcomes.push(json!({
                    "index": idx + 1,
                    "id": card.id,
                    "title": card.title,
                    "status": "failed",
                    "error": err_msg,
                }));
                if !ignore_errors || matches!(err, PluginError::DiskLimit { .. }) {
                    if params.json_mode {
                        let summary = json!({
                            "playlist_url": playlist_url,
                            "total": selected_indices.len(),
                            "succeeded": succeeded,
                            "skipped": skipped,
                            "failed": failed,
                            "items": item_outcomes,
                        });
                        if let Ok(s) = serde_json::to_string_pretty(&summary) {
                            println!("{s}");
                        }
                    }
                    return Err(err);
                }
            }
        }
    }

    if params.json_mode {
        let summary = json!({
            "playlist_url": playlist_url,
            "total": selected_indices.len(),
            "succeeded": succeeded,
            "skipped": skipped,
            "failed": failed,
            "items": item_outcomes,
        });
        let rendered = serde_json::to_string_pretty(&summary)
            .map_err(|e| PluginError::Other(format!("failed serializing batch summary: {e}")))?;
        println!("{rendered}");
    } else {
        println!(
            "Batch complete: {} succeeded, {} skipped, {} failed (of {})",
            succeeded,
            skipped,
            failed,
            selected_indices.len()
        );
    }

    if failed > 0 && succeeded == 0 && skipped == 0 {
        return Err(PluginError::Other(format!(
            "all {failed} playlist item(s) failed to download"
        )));
    }
    Ok(())
}

fn is_playlist_or_channel_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("/playlist?")
        || lower.contains("/@")
        || lower.contains("/channel/")
        || lower.contains("/c/")
        || lower.contains("/user/")
    {
        return true;
    }
    // Bare YouTube playlist / channel IDs.
    if !trimmed.contains('/')
        && !trimmed.contains(' ')
        && (trimmed.starts_with("PL")
            || trimmed.starts_with("UU")
            || trimmed.starts_with("OLAK5uy_")
            || trimmed.starts_with("UC"))
        && trimmed.len() >= 16
    {
        return true;
    }
    false
}

fn compute_max_browse_items(playlist_items: Option<&str>, limit: Option<usize>) -> Option<usize> {
    if let Some(spec) = playlist_items {
        let mut max_idx = 0usize;
        for part in spec.split(',') {
            let p = part.trim();
            if p.is_empty() {
                continue;
            }
            if let Some((a, b)) = p.split_once('-') {
                let start: usize = a.trim().parse().unwrap_or(1);
                if b.trim().is_empty() {
                    return limit;
                }
                let end: usize = b.trim().parse().unwrap_or(start);
                max_idx = max_idx.max(start).max(end);
            } else if let Ok(n) = p.parse::<usize>() {
                max_idx = max_idx.max(n);
            }
        }
        if max_idx > 0 {
            return Some(max_idx);
        }
    }
    limit
}

/// Parses a 1-indexed `--playlist-items` spec (e.g. `"1-3,5,7-"`) into deduplicated 0-indexed positions.
fn parse_playlist_items(spec: &str, total: usize) -> PluginResult<Vec<usize>> {
    if total == 0 {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw_part in spec.split(',') {
        let part = raw_part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((start_s, end_s)) = part.split_once('-') {
            let start: usize = if start_s.trim().is_empty() {
                1
            } else {
                start_s.trim().parse().map_err(|_| {
                    PluginError::Other(format!("invalid --playlist-items range '{part}'"))
                })?
            };
            let end: usize = if end_s.trim().is_empty() {
                total
            } else {
                end_s.trim().parse().map_err(|_| {
                    PluginError::Other(format!("invalid --playlist-items range '{part}'"))
                })?
            };
            if start == 0 || end < start {
                return Err(PluginError::Other(format!(
                    "invalid --playlist-items range '{part}' (indices are 1-based)"
                )));
            }
            for one_based in start..=end.min(total) {
                let zero = one_based - 1;
                if seen.insert(zero) {
                    out.push(zero);
                }
            }
        } else {
            let one_based: usize = part.parse().map_err(|_| {
                PluginError::Other(format!("invalid --playlist-items index '{part}'"))
            })?;
            if one_based == 0 {
                return Err(PluginError::Other(
                    "invalid --playlist-items index '0' (indices are 1-based)".to_string(),
                ));
            }
            if one_based <= total {
                let zero = one_based - 1;
                if seen.insert(zero) {
                    out.push(zero);
                }
            }
        }
    }
    Ok(out)
}

fn archive_entry_key(plugin_id: &str, item_id: &str) -> String {
    format!(
        "{} {}",
        plugin_id.trim().to_ascii_lowercase(),
        item_id.trim()
    )
}

async fn load_download_archive(path: &Path) -> PluginResult<HashSet<String>> {
    match tokio::fs::read_to_string(path).await {
        Ok(raw) => Ok(raw
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_string)
            .collect()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(HashSet::new()),
        Err(err) => Err(mh_types::classify_io_error(err)),
    }
}

async fn append_download_archive(path: &Path, entry: &str) -> PluginResult<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(mh_types::classify_io_error)?;
    }
    use tokio::io::AsyncWriteExt;
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await
        .map_err(mh_types::classify_io_error)?;
    file.write_all(format!("{entry}\n").as_bytes())
        .await
        .map_err(mh_types::classify_io_error)?;
    file.flush().await.map_err(mh_types::classify_io_error)?;
    Ok(())
}

fn infer_lang_from_sub_filename(path: &Path) -> String {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return "und".to_string();
    };
    let stem = stem.strip_suffix(".auto").unwrap_or(stem);
    stem.rsplit('.')
        .next()
        .filter(|s| !s.is_empty() && s.len() <= 12)
        .unwrap_or("und")
        .to_string()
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

fn build_registry(po_token: Option<&str>, po_token_url: Option<&str>) -> PluginRegistry {
    let mut registry = PluginRegistry::new();
    let provider = build_po_token_provider(po_token, po_token_url);
    registry.register(Arc::new(YouTubePlugin::with_po_token_provider(provider)));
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

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('~');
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
    fn parses_playlist_items_ranges_and_indices() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(parse_playlist_items("1-3,5", 10)?, vec![0, 1, 2, 4]);
        assert_eq!(parse_playlist_items("8-", 10)?, vec![7, 8, 9]);
        assert_eq!(parse_playlist_items("2,2,1-2", 5)?, vec![1, 0]);
        assert!(parse_playlist_items("0-2", 5).is_err());
        assert!(parse_playlist_items("5-2", 5).is_err());
        Ok(())
    }

    #[test]
    fn detects_playlist_and_channel_batch_urls() {
        assert!(is_playlist_or_channel_url(
            "https://www.youtube.com/playlist?list=PL1234567890abcdef"
        ));
        assert!(is_playlist_or_channel_url(
            "https://www.youtube.com/@BlenderFoundation"
        ));
        assert!(is_playlist_or_channel_url("PL1234567890abcdef"));
        assert!(!is_playlist_or_channel_url(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        ));
        assert!(!is_playlist_or_channel_url("dQw4w9WgXcQ"));
    }

    #[tokio::test]
    async fn download_archive_roundtrip_and_skip() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("mh-cli-archive-{}", std::process::id()));
        let archive_path = dir.join("archive.txt");
        let _ = tokio::fs::remove_dir_all(&dir).await;

        let empty = load_download_archive(&archive_path).await?;
        assert!(empty.is_empty());

        let key = archive_entry_key("youtube", "dQw4w9WgXcQ");
        append_download_archive(&archive_path, &key).await?;
        let loaded = load_download_archive(&archive_path).await?;
        assert!(loaded.contains("youtube dQw4w9WgXcQ"));

        let _ = tokio::fs::remove_dir_all(&dir).await;
        Ok(())
    }

    #[test]
    fn truncate_handles_multibyte_utf8_without_panicking() {
        assert_eq!(
            truncate_str("الوايلي - تراك طويل جدا", 10).chars().count(),
            10
        );
        assert_eq!(truncate_str("short", 10), "short");
    }
}
