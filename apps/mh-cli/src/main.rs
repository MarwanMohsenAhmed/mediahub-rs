//! Fast CLI frontend (`mh`) for MediaHub.
//!
//! Commands:
//! - `mh info <url>`
//! - `mh formats <url>`
//! - `mh search <query>`
//! - `mh browse <url>`
//! - `mh download <url> [preset]` (supports single videos, playlists, channels, and `--batch-file`)
//! - `mh update` (GitHub Releases check + remote YouTube client-matrix sync)
//! - `mh plugins list`

mod args;
mod cmd_download;
mod output;
mod playlist;
mod template;
mod update;

use args::{normalize_cli_args, Cli, Commands, PluginCommands};
use clap::Parser;
use cmd_download::{
    download_single_video, run_batch_download, run_batch_file_download, DownloadParams,
};
use mh_cache::DiskCache;
use mh_core::{AudioCodecPref, Dispatcher, FormatPreset, PluginRegistry, VideoCodecPref};
use mh_dl::{parse_download_section, AudioCodecChoice, DownloadOptions, Downloader, MergeFormat};
use mh_net::{CookieJar, NetClient, NetConfig, NetHost};
use mh_plugin_youtube::{
    clients::{ClientMatrix, LocaleConfig},
    po_token::{build_po_token_provider, PoTokenProvider},
    YouTubePlugin,
};
use mh_types::{HostServices, PluginError};
use output::{
    format_duration, init_tracing, print_format_row, FriendlyError, EXIT_GENERAL, EXIT_OK,
};
use playlist::{
    append_download_archive, archive_entry_key, is_playlist_or_channel_url, load_download_archive,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use update::run_update;

/// Weak-PC chunk buffer size (512 KiB) to bound peak RAM on low-memory PCs and Termux.
const WEAK_PC_CHUNK_BYTES: u64 = 512 * 1024;
/// Weak-PC maximum concurrent byte-range / fragment workers.
const WEAK_PC_MAX_CONCURRENCY: usize = 2;

#[cfg(unix)]
fn ignore_sigxfsz() {
    // Ignore SIGXFSZ so hitting RLIMIT_FSIZE returns a clean EFBIG io::Error
    // instead of abruptly killing the process with signal 25.
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
    }
}

/// Resolves a safe default cache directory across Termux/Android, Windows, Linux/macOS XDG,
/// and minimal environments, avoiding writes into read-only `/sdcard` or system directories.
pub(crate) fn resolve_default_cache_dir() -> PathBuf {
    resolve_default_cache_dir_from_env(
        std::env::var_os("TERMUX_VERSION").is_some(),
        std::env::var("PREFIX").ok().as_deref(),
        std::env::var("LOCALAPPDATA").ok().as_deref(),
        std::env::var("XDG_CACHE_HOME").ok().as_deref(),
        std::env::var("HOME").ok().as_deref(),
    )
}

pub(crate) fn resolve_default_cache_dir_from_env(
    has_termux_version: bool,
    prefix: Option<&str>,
    local_app_data: Option<&str>,
    xdg_cache_home: Option<&str>,
    home: Option<&str>,
) -> PathBuf {
    let is_termux = has_termux_version || prefix.map(|p| p.contains("com.termux")).unwrap_or(false);

    if is_termux {
        if let Some(xdg) = xdg_cache_home.map(str::trim).filter(|s| !s.is_empty()) {
            return PathBuf::from(xdg).join("mediahub");
        }
        if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
            return PathBuf::from(h).join(".cache").join("mediahub");
        }
        if let Some(p) = prefix.map(str::trim).filter(|s| !s.is_empty()) {
            return PathBuf::from(p).join("tmp").join("mediahub-cache");
        }
    }

    if let Some(local) = local_app_data.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(local).join("mediahub").join("cache");
    }
    if let Some(xdg) = xdg_cache_home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(xdg).join("mediahub");
    }
    if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(h).join(".cache").join("mediahub");
    }

    PathBuf::from(".mediahub-cache")
}

fn load_active_client_matrix(
    explicit_path: Option<&PathBuf>,
    cache_dir: &std::path::Path,
) -> Result<Arc<ClientMatrix>, PluginError> {
    if let Some(path) = explicit_path {
        let matrix = ClientMatrix::load_from_path(path)?;
        return Ok(Arc::new(matrix));
    }
    let (matrix, _source) = ClientMatrix::load_from_cache_or_builtin(cache_dir);
    Ok(Arc::new(matrix))
}

fn main() -> ExitCode {
    #[cfg(unix)]
    ignore_sigxfsz();

    let normalized = normalize_cli_args(std::env::args_os().collect());
    let cli = Cli::parse_from(normalized);
    let json_mode = cli.json;
    init_tracing(cli.verbose);

    // Fast path: `plugins list` requires zero network/runtime startup.
    if let Commands::Plugins {
        action: PluginCommands::List,
    } = &cli.command
    {
        let cache_dir = cli
            .cache_dir
            .clone()
            .unwrap_or_else(resolve_default_cache_dir);
        let client_matrix = match load_active_client_matrix(cli.client_matrix.as_ref(), &cache_dir)
        {
            Ok(m) => m,
            Err(err) => {
                return emit_friendly_error(&FriendlyError::from_plugin_error(&err), json_mode)
            }
        };
        let po_provider =
            build_po_token_provider(cli.po_token.as_deref(), cli.po_token_url.as_deref());
        let locale = LocaleConfig::new(Some(&cli.hl), cli.gl.as_deref());
        let registry = build_registry(po_provider, locale, client_matrix);
        if cli.json {
            let manifests = registry.list_manifests();
            match serde_json::to_string_pretty(&manifests) {
                Ok(out) => println!("{out}"),
                Err(err) => {
                    eprintln!("error: failed to serialize plugins: {err}");
                    return ExitCode::from(EXIT_GENERAL);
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
        return ExitCode::from(EXIT_OK);
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: failed to start async runtime: {err}");
            return ExitCode::from(EXIT_GENERAL);
        }
    };
    match runtime.block_on(run_async(cli)) {
        Ok(()) => ExitCode::from(EXIT_OK),
        Err(err) => {
            let friendly = FriendlyError::from_boxed_error(err.as_ref());
            emit_friendly_error(&friendly, json_mode)
        }
    }
}

fn emit_friendly_error(friendly: &FriendlyError, json_mode: bool) -> ExitCode {
    if json_mode {
        if let Ok(rendered) = serde_json::to_string_pretty(&friendly.to_json()) {
            eprintln!("{rendered}");
        } else {
            eprintln!("{}", friendly.render_text());
        }
    } else {
        eprintln!("{}", friendly.render_text());
    }
    ExitCode::from(friendly.exit_code)
}

async fn run_async(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let cookies = match (&cli.cookies, &cli.cookies_from_browser) {
        (_, Some(spec)) => mh_net::load_browser_cookies(spec)?,
        (Some(path), None) => CookieJar::from_netscape_file(path)?,
        (None, None) => CookieJar::empty(),
    };
    let cache_dir = cli.cache_dir.unwrap_or_else(resolve_default_cache_dir);
    let cache = Arc::new(DiskCache::new(cache_dir.clone())?);
    let mut net_config = NetConfig {
        cookies,
        proxy: cli.proxy.clone(),
        ..NetConfig::default()
    };
    if let Some(secs) = cli.socket_timeout {
        let dur = std::time::Duration::from_secs(secs.max(1));
        net_config.read_timeout = dur;
        net_config.connect_timeout = dur.min(net_config.connect_timeout);
    }
    if let Some(retries) = cli.retries {
        net_config.max_retries = retries;
    }
    let net_client = NetClient::new(net_config)?;
    let host = Arc::new(NetHost::new(net_client.clone(), Some(cache)));

    if let Commands::Update {
        check_only,
        apply,
        clients_only,
        sync_clients,
        matrix_url,
        allow_unsigned_clients,
        require_signed_clients,
    } = cli.command
    {
        run_update(
            host.as_ref(),
            &cache_dir,
            check_only,
            clients_only,
            sync_clients,
            matrix_url.as_deref(),
            apply,
            cli.json,
            allow_unsigned_clients,
            require_signed_clients,
        )
        .await?;
        return Ok(());
    }

    let client_matrix = load_active_client_matrix(cli.client_matrix.as_ref(), &cache_dir)?;
    let po_provider = build_po_token_provider(cli.po_token.as_deref(), cli.po_token_url.as_deref());
    let locale = LocaleConfig::new(Some(&cli.hl), cli.gl.as_deref());
    let registry = build_registry(
        Arc::clone(&po_provider),
        locale.clone(),
        Arc::clone(&client_matrix),
    );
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
            sort,
            upload_date,
            duration,
            kind,
            features,
        } => {
            let mut page = if plugin == "youtube" {
                let options = mh_plugin_youtube::search::SearchOptions {
                    sort: mh_plugin_youtube::search::SearchSort::parse(&sort)?,
                    filters: mh_plugin_youtube::search::SearchFilters {
                        upload_date: mh_plugin_youtube::search::UploadDateFilter::parse(
                            &upload_date,
                        )?,
                        duration: mh_plugin_youtube::search::DurationFilter::parse(&duration)?,
                        kind: mh_plugin_youtube::search::KindFilter::parse(&kind)?,
                        features: mh_plugin_youtube::search::SearchFeature::parse_list(&features)?,
                    },
                    limit: Some(limit),
                    continuation: continuation.clone(),
                };
                mh_plugin_youtube::search::search_youtube_with_options(
                    &query,
                    &options,
                    &locale,
                    host.as_ref(),
                )
                .await?
            } else {
                let mut page = dispatcher
                    .search(&plugin, &query, continuation.as_deref())
                    .await?;
                page.items.truncate(limit);
                page
            };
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
            batch_file,
            format,
            format_sort,
            audio_lang,
            merge_format,
            audio_codec,
            download_sections,
            weak_pc,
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
            print,
            simulate,
            write_info_json,
            restrict_filenames,
            windows_filenames,
            trim_filenames,
            write_thumbnail,
            write_description,
            limit_rate,
            sleep_interval,
            live_duration,
        } => {
            // Support both `mh download -a urls.txt 720p` and `mh download <url> 720p`.
            let (effective_url, effective_preset_str) =
                resolve_download_url_and_preset(url, preset, batch_file.is_some());

            if batch_file.is_none() && effective_url.is_none() {
                return Err(Box::new(PluginError::Other(
                    "missing URL or --batch-file <FILE> for `mh download`".to_string(),
                )));
            }

            let selector_str = format.as_deref().unwrap_or(effective_preset_str.as_str());
            let (parsed_preset, effective_format_selector, effective_format_sort) =
                resolve_format_selection(selector_str, format.is_some(), format_sort.as_deref())?;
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

            let (effective_concurrency, chunk_size_bytes, video_codec_pref) = if weak_pc {
                (
                    concurrency.clamp(1, WEAK_PC_MAX_CONCURRENCY),
                    WEAK_PC_CHUNK_BYTES,
                    VideoCodecPref::AvoidAv1,
                )
            } else {
                (
                    concurrency.max(1),
                    DownloadOptions::default().chunk_size_bytes,
                    VideoCodecPref::Auto,
                )
            };

            let rate_limit_bps = match limit_rate.as_deref() {
                Some(raw) => Some(parse_rate_bps(raw)?),
                None => None,
            };
            let downloader = Downloader::new(
                net_client,
                DownloadOptions {
                    concurrency: effective_concurrency,
                    chunk_size_bytes,
                    ffmpeg_bin: ffmpeg,
                    resume: !no_resume,
                    subtitle_sleep_ms: sleep_subtitles,
                    rate_limit_bps,
                    live_poll_interval_ms: None,
                    live_max_duration_secs: live_duration,
                    live_stall_timeout_secs: Some(120),
                },
            );
            let output_is_template = output.to_string_lossy().contains("%(");
            let (output_dir, output_template) = if output_is_template {
                (
                    PathBuf::from("."),
                    Some(output.to_string_lossy().into_owned()),
                )
            } else {
                (output, None)
            };
            let sanitize = template::SanitizeOptions {
                restrict_filenames,
                windows_filenames,
                trim_filenames,
            };
            let params = DownloadParams {
                preset: parsed_preset,
                format_selector: effective_format_selector,
                format_sort: effective_format_sort,
                audio_lang,
                merge_format: parsed_merge,
                audio_codec: parsed_audio_codec,
                audio_codec_pref: parsed_audio_pref,
                video_codec_pref,
                section: parsed_section,
                locale,
                client_matrix,
                output: output_dir,
                output_template,
                sanitize,
                print_template: print,
                simulate,
                write_info_json,
                write_thumbnail,
                write_description,
                sleep_interval_secs: sleep_interval,
                write_subs,
                write_auto_subs,
                sub_langs: parsed_sub_langs,
                sub_format,
                embed_subs,
                embed_chapters,
                json_mode: cli.json,
            };

            if let Some(batch_path) = batch_file.as_deref() {
                run_batch_file_download(
                    &dispatcher,
                    &downloader,
                    &host,
                    &po_provider,
                    batch_path,
                    effective_url.as_deref(),
                    &params,
                    playlist_items.as_deref(),
                    limit,
                    ignore_errors,
                    download_archive.as_deref(),
                )
                .await?;
            } else if let Some(target_url) = effective_url {
                let is_batch = is_playlist_or_channel_url(&target_url)
                    || playlist_items.is_some()
                    || limit.is_some();

                if is_batch {
                    run_batch_download(
                        &dispatcher,
                        &downloader,
                        &host,
                        &po_provider,
                        &target_url,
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
                        &target_url,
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
                    } else if outcome.status == "simulated" {
                        println!(
                            "Simulated: {} [{}] ({})",
                            outcome.title,
                            outcome.id,
                            outcome.format_ids.join("+")
                        );
                    } else {
                        if let Some(p) = &outcome.path {
                            println!("Saved: {}", p.display());
                        }
                        for s in &outcome.subtitles {
                            println!("Saved subtitle: {}", s.display());
                        }
                    }
                    if let Some(info) = &outcome.info_json {
                        if !cli.json {
                            println!("Saved metadata: {}", info.display());
                        }
                    }
                    if let Some(thumb) = &outcome.thumbnail {
                        if !cli.json {
                            println!("Saved thumbnail: {}", thumb.display());
                        }
                    }
                    if let Some(desc) = &outcome.description {
                        if !cli.json {
                            println!("Saved description: {}", desc.display());
                        }
                    }
                }
            }
        }
        Commands::Update { .. } | Commands::Plugins { .. } => {}
    }
    Ok(())
}

/// Parses a bandwidth limit such as `500K`, `2M`, `1.5G`, or a bare bytes-per-second value.
fn parse_rate_bps(raw: &str) -> Result<u64, PluginError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PluginError::Other(
            "invalid --limit-rate: empty value".to_string(),
        ));
    }
    let (digits, multiplier) = match trimmed.as_bytes().last().copied() {
        Some(b'k' | b'K') if trimmed.len() > 1 => (&trimmed[..trimmed.len() - 1], 1024f64),
        Some(b'm' | b'M') if trimmed.len() > 1 => (&trimmed[..trimmed.len() - 1], 1024f64 * 1024.0),
        Some(b'g' | b'G') if trimmed.len() > 1 => {
            (&trimmed[..trimmed.len() - 1], 1024f64 * 1024.0 * 1024.0)
        }
        _ => (trimmed, 1f64),
    };
    let value: f64 = digits.trim().parse().map_err(|_| {
        PluginError::Other(format!(
            "invalid --limit-rate '{raw}' (expected e.g. 500K, 2M, or bytes/sec)"
        ))
    })?;
    if !value.is_finite() || value <= 0.0 {
        return Err(PluginError::Other(format!(
            "--limit-rate must be a positive rate: '{raw}'"
        )));
    }
    let bps = (value * multiplier).round();
    if !bps.is_finite() || bps < 1.0 {
        return Err(PluginError::Other(format!(
            "--limit-rate is too small: '{raw}'"
        )));
    }
    if bps > (u64::MAX as f64) {
        return Err(PluginError::Other(format!(
            "--limit-rate is too large: '{raw}'"
        )));
    }
    Ok(bps as u64)
}

/// Resolves the CLI format selector into `(preset, optional yt-dlp expression, optional sort)`.
///
/// Presets and explicit ids keep their existing behavior unless the selector uses yt-dlp
/// expression syntax, `-f` is given with expression features, or `-S` is present (in which case
/// the preset is mapped onto an equivalent expression so sorting applies).
fn resolve_format_selection(
    selector_str: &str,
    explicit_format_flag: bool,
    format_sort: Option<&str>,
) -> Result<(FormatPreset, Option<String>, Option<String>), PluginError> {
    let lower = selector_str.to_ascii_lowercase();
    let expression_syntax = selector_str.contains('[')
        || selector_str.contains('/')
        || selector_str.contains('*')
        || lower.contains("bestvideo")
        || lower.contains("bestaudio")
        || lower.contains("worst")
        || lower == "all";
    match FormatPreset::parse(selector_str) {
        Ok(preset) => {
            if let Some(sort) = format_sort {
                let expr = preset_to_expression(&preset);
                mh_core::validate_selector(&expr, Some(sort))
                    .map_err(|err| PluginError::Other(format!("invalid format selector: {err}")))?;
                Ok((preset, Some(expr), Some(sort.to_string())))
            } else if explicit_format_flag && expression_syntax {
                mh_core::validate_selector(selector_str, None)
                    .map_err(|err| PluginError::Other(format!("invalid format selector: {err}")))?;
                Ok((preset, Some(selector_str.to_string()), None))
            } else {
                Ok((preset, None, None))
            }
        }
        Err(preset_err) => {
            if explicit_format_flag || expression_syntax || format_sort.is_some() {
                mh_core::validate_selector(selector_str, format_sort)
                    .map_err(|err| PluginError::Other(format!("invalid format selector: {err}")))?;
                Ok((
                    FormatPreset::Best,
                    Some(selector_str.to_string()),
                    format_sort.map(str::to_string),
                ))
            } else {
                Err(preset_err)
            }
        }
    }
}

/// Maps one of the built-in presets onto an equivalent yt-dlp selector expression (used when
/// `-S`/`--format-sort` needs an expression evaluation path).
fn preset_to_expression(preset: &FormatPreset) -> String {
    match preset {
        FormatPreset::Best => "bestvideo+bestaudio/best".to_string(),
        FormatPreset::Progressive => "best".to_string(),
        FormatPreset::AudioOnly => "bestaudio".to_string(),
        FormatPreset::MaxHeight(height) => {
            format!("bestvideo[height<={height}]+bestaudio/best[height<={height}]")
        }
        FormatPreset::FormatId(id) => id.clone(),
        FormatPreset::FormatPair { video_id, audio_id } => format!("{video_id}+{audio_id}"),
    }
}

/// Disambiguates positional `[url] [preset]` when `--batch-file` is passed so
/// `mh download -a urls.txt 720p` treats `720p` as the format preset instead of a URL.
fn resolve_download_url_and_preset(
    url: Option<String>,
    preset: Option<String>,
    has_batch_file: bool,
) -> (Option<String>, String) {
    if has_batch_file && preset.is_none() {
        if let Some(candidate) = url {
            if FormatPreset::parse(&candidate).is_ok() {
                return (None, candidate);
            }
            return (Some(candidate), "best".to_string());
        }
    }
    (url, preset.unwrap_or_else(|| "best".to_string()))
}

fn build_registry(
    provider: Arc<dyn PoTokenProvider>,
    locale: LocaleConfig,
    client_matrix: Arc<ClientMatrix>,
) -> PluginRegistry {
    let mut registry = PluginRegistry::new();
    registry.register(Arc::new(YouTubePlugin::with_full_config(
        provider,
        locale,
        client_matrix,
    )));
    registry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_termux_windows_xdg_and_fallback_cache_dirs() {
        let termux = resolve_default_cache_dir_from_env(
            true,
            Some("/data/data/com.termux/files/usr"),
            None,
            None,
            Some("/data/data/com.termux/files/home"),
        );
        assert_eq!(
            termux,
            PathBuf::from("/data/data/com.termux/files/home/.cache/mediahub")
        );

        let termux_prefix_only = resolve_default_cache_dir_from_env(
            false,
            Some("/data/data/com.termux/files/usr"),
            None,
            None,
            None,
        );
        assert_eq!(
            termux_prefix_only,
            PathBuf::from("/data/data/com.termux/files/usr/tmp/mediahub-cache")
        );

        let win = resolve_default_cache_dir_from_env(
            false,
            None,
            Some(r"C:\Users\Marwan\AppData\Local"),
            None,
            None,
        );
        assert_eq!(
            win,
            PathBuf::from(r"C:\Users\Marwan\AppData\Local")
                .join("mediahub")
                .join("cache")
        );

        let xdg = resolve_default_cache_dir_from_env(false, None, None, Some("/tmp/xdg"), None);
        assert_eq!(xdg, PathBuf::from("/tmp/xdg/mediahub"));

        let fallback = resolve_default_cache_dir_from_env(false, None, None, None, None);
        assert_eq!(fallback, PathBuf::from(".mediahub-cache"));
    }

    #[test]
    fn resolves_batch_file_positional_preset_cleanly() {
        let (u, p) = resolve_download_url_and_preset(Some("720p".to_string()), None, true);
        assert!(u.is_none());
        assert_eq!(p, "720p");

        let (u2, p2) = resolve_download_url_and_preset(Some("dQw4w9WgXcQ".to_string()), None, true);
        assert_eq!(u2.as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(p2, "best");
    }

    #[test]
    fn resolves_preset_vs_expression_formats() -> Result<(), Box<dyn std::error::Error>> {
        let (preset, expr, sort) = resolve_format_selection("720p", false, None)?;
        assert_eq!(preset, FormatPreset::MaxHeight(720));
        assert!(expr.is_none());
        assert!(sort.is_none());

        let (_, expr, sort) =
            resolve_format_selection("bestvideo[height<=720]+bestaudio/best", true, None)?;
        assert_eq!(
            expr.as_deref(),
            Some("bestvideo[height<=720]+bestaudio/best")
        );
        assert!(sort.is_none());

        let (preset, expr, sort) = resolve_format_selection("best", false, Some("res,fps"))?;
        assert_eq!(preset, FormatPreset::Best);
        assert_eq!(expr.as_deref(), Some("bestvideo+bestaudio/best"));
        assert_eq!(sort.as_deref(), Some("res,fps"));

        let (preset, expr, _) = resolve_format_selection("1080p", false, Some("+res"))?;
        assert_eq!(preset, FormatPreset::MaxHeight(1080));
        assert_eq!(
            expr.as_deref(),
            Some("bestvideo[height<=1080]+bestaudio/best[height<=1080]")
        );

        assert!(resolve_format_selection("not_a_preset", false, None).is_err());
        assert!(resolve_format_selection("best[", true, None).is_err());
        Ok(())
    }

    #[test]
    fn parses_rate_limits() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(parse_rate_bps("1024")?, 1024);
        assert_eq!(parse_rate_bps("500K")?, 500 * 1024);
        assert_eq!(parse_rate_bps("2M")?, 2 * 1024 * 1024);
        assert_eq!(parse_rate_bps("1.5M")?, 1024 * 1024 + 512 * 1024);
        assert!(parse_rate_bps("0").is_err());
        assert!(parse_rate_bps("-5K").is_err());
        assert!(parse_rate_bps("").is_err());
        assert!(parse_rate_bps("abc").is_err());
        Ok(())
    }
}
