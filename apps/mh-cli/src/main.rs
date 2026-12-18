//! Fast CLI frontend (`mh`) for MediaHub.
//!
//! Commands:
//! - `mh info <url>`
//! - `mh formats <url>`
//! - `mh search <query>`
//! - `mh browse <url>`
//! - `mh download <url> [preset]` (supports single videos, playlists, and channels)
//! - `mh plugins list`

mod args;
mod cmd_download;
mod output;
mod playlist;

use args::{normalize_cli_args, Cli, Commands, PluginCommands};
use clap::Parser;
use cmd_download::{download_single_video, run_batch_download, DownloadParams};
use mh_cache::DiskCache;
use mh_core::{AudioCodecPref, Dispatcher, FormatPreset, PluginRegistry};
use mh_dl::{parse_download_section, AudioCodecChoice, DownloadOptions, Downloader, MergeFormat};
use mh_net::{CookieJar, NetClient, NetConfig, NetHost};
use mh_plugin_youtube::{
    clients::LocaleConfig,
    po_token::{build_po_token_provider, PoTokenProvider},
    YouTubePlugin,
};
use mh_types::HostServices;
use output::{format_duration, init_tracing, print_format_row};
use playlist::{
    append_download_archive, archive_entry_key, is_playlist_or_channel_url, load_download_archive,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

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

    let normalized = normalize_cli_args(std::env::args_os().collect());
    let cli = Cli::parse_from(normalized);
    init_tracing(cli.verbose);

    // Fast path: `plugins list` requires zero network/runtime startup.
    if let Commands::Plugins {
        action: PluginCommands::List,
    } = &cli.command
    {
        let po_provider =
            build_po_token_provider(cli.po_token.as_deref(), cli.po_token_url.as_deref());
        let locale = LocaleConfig::new(Some(&cli.hl), cli.gl.as_deref());
        let registry = build_registry(po_provider, locale);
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
    let po_provider = build_po_token_provider(cli.po_token.as_deref(), cli.po_token_url.as_deref());
    let locale = LocaleConfig::new(Some(&cli.hl), cli.gl.as_deref());
    let registry = build_registry(Arc::clone(&po_provider), locale.clone());
    let dispatcher = Arc::new(Dispatcher::new(
        registry,
        Arc::clone(&host) as Arc<dyn HostServices>,
    ));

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
            merge_format,
            audio_codec,
            download_sections,
            output,
            concurrency,
            ffmpeg,
            no_resume,
            write_subs,
            write_auto_subs,
            sub_langs,
            sub_format,
            sleep_subtitles,
            embed_subs,
            embed_chapters,
            playlist_items,
            limit,
            ignore_errors,
            download_archive,
        } => {
            let selector_str = format.as_deref().unwrap_or(&preset);
            let parsed_preset = FormatPreset::parse(selector_str)?;
            let parsed_merge = MergeFormat::parse(&merge_format)?;
            let parsed_audio_codec = AudioCodecChoice::parse(&audio_codec)?;
            let parsed_audio_pref = AudioCodecPref::parse(&audio_codec)?;
            let parsed_section = match download_sections.as_deref() {
                Some(spec) => Some(parse_download_section(spec)?),
                None => None,
            };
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
                    subtitle_sleep_ms: sleep_subtitles,
                    ..DownloadOptions::default()
                },
            );
            let params = DownloadParams {
                preset: parsed_preset,
                audio_lang,
                merge_format: parsed_merge,
                audio_codec: parsed_audio_codec,
                audio_codec_pref: parsed_audio_pref,
                section: parsed_section,
                locale,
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
                    &host,
                    &po_provider,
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
                let outcome = download_single_video(
                    &dispatcher,
                    &downloader,
                    &host,
                    &po_provider,
                    &url,
                    &params,
                    &archive,
                )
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

fn build_registry(provider: Arc<dyn PoTokenProvider>, locale: LocaleConfig) -> PluginRegistry {
    let mut registry = PluginRegistry::new();
    registry.register(Arc::new(YouTubePlugin::with_config(provider, locale)));
    registry
}
