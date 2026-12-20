//! Single-video, playlist/channel, and `--batch-file` download orchestration,
//! archive persistence, HTTP 403 mid-download URL refresher, lazy secondary progressive
//! probing, container/audio-codec/video-codec/section wiring, and subtitle warning surfacing.

use async_trait::async_trait;
use mh_core::{
    select_formats_with_prefs, AudioCodecPref, Dispatcher, FormatPreset, SelectedStream,
    VideoCodecPref,
};
use mh_dl::{
    AudioCodecChoice, DownloadPhase, DownloadProgress, Downloader, EmbedSubtitle, MergeFormat,
    MuxExtras, RefreshedStream, TimeSection, UrlRefresher,
};
use mh_net::NetHost;
use mh_plugin_youtube::clients::{ClientMatrix, LocaleConfig};
use mh_plugin_youtube::po_token::PoTokenProvider;
use mh_types::{MediaCardKind, PluginError, PluginResult};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc;

use crate::output::{describe_selection, SingleDownloadOutcome};
use crate::playlist::{
    append_download_archive, archive_entry_key, compute_max_browse_items,
    is_playlist_or_channel_url, load_batch_file, load_download_archive, parse_playlist_items,
};
use crate::template::{
    render_template, resolve_output_template, sanitize_base_name, SanitizeOptions, TemplateContext,
};

pub struct DownloadParams {
    pub preset: FormatPreset,
    /// Optional yt-dlp-compatible format selector expression (`-f`).
    pub format_selector: Option<String>,
    /// Optional yt-dlp-compatible sort spec (`-S`).
    pub format_sort: Option<String>,
    pub audio_lang: Option<String>,
    pub merge_format: MergeFormat,
    pub audio_codec: AudioCodecChoice,
    pub audio_codec_pref: AudioCodecPref,
    pub video_codec_pref: VideoCodecPref,
    pub section: Option<TimeSection>,
    pub locale: LocaleConfig,
    pub client_matrix: Arc<ClientMatrix>,
    pub output: PathBuf,
    /// Optional yt-dlp-style output filename template (when `--output` contains `%(`).
    pub output_template: Option<String>,
    /// Filename sanitization options (`--restrict-filenames`, `--windows-filenames`, `--trim-filenames`).
    pub sanitize: SanitizeOptions,
    /// Optional `--print` template rendered after extraction/selection.
    pub print_template: Option<String>,
    /// `--simulate` / `--skip-download`: extract and select formats without downloading.
    pub simulate: bool,
    /// `--write-info-json`: write `<output>.info.json` sidecar.
    pub write_info_json: bool,
    /// `--write-thumbnail`: download the best thumbnail alongside the media.
    pub write_thumbnail: bool,
    /// `--write-description`: write `<output>.description` sidecar.
    pub write_description: bool,
    /// Seconds to sleep before downloading this item (`--sleep-interval`).
    pub sleep_interval_secs: f64,
    pub write_subs: bool,
    pub write_auto_subs: bool,
    pub sub_langs: Vec<String>,
    pub sub_format: String,
    pub embed_subs: bool,
    pub embed_chapters: bool,
    pub json_mode: bool,
}

/// Converts a yt-dlp-style [`mh_core::FormatSelection`] into the downloader's stream plan.
fn selection_into_stream(selection: mh_core::FormatSelection) -> PluginResult<SelectedStream> {
    match selection {
        mh_core::FormatSelection::Single(fmt) => {
            let fmt = *fmt;
            if !fmt.has_video && fmt.has_audio {
                Ok(SelectedStream::AudioOnly(fmt))
            } else {
                Ok(SelectedStream::Progressive(fmt))
            }
        }
        mh_core::FormatSelection::Merge { video, audio } => {
            Ok(SelectedStream::VideoAndAudio { video, audio })
        }
        mh_core::FormatSelection::Multiple(_) => Err(PluginError::Other(
            "format selector 'all' returns multiple formats; pick a single format for download"
                .to_string(),
        )),
    }
}

/// Re-extracts a YouTube video via [`Dispatcher`] whenever `mh-dl` hits HTTP 403
/// mid-download so expired signed `googlevideo.com` URLs resume seamlessly from `.part`.
struct DispatcherUrlRefresher {
    dispatcher: Arc<Dispatcher>,
    host: Arc<NetHost>,
    po_provider: Arc<dyn PoTokenProvider>,
    locale: LocaleConfig,
    client_matrix: Arc<ClientMatrix>,
    url: String,
}

#[async_trait]
impl UrlRefresher for DispatcherUrlRefresher {
    async fn refresh(&self, format_id: &str) -> PluginResult<RefreshedStream> {
        let mut fresh = self.dispatcher.extract(&self.url).await?;
        if let Some(found) = fresh
            .item
            .formats
            .iter()
            .find(|f| f.format_id.eq_ignore_ascii_case(format_id))
        {
            return Ok(RefreshedStream {
                url: found.url.clone(),
                headers: found.headers.clone(),
                send_cookies: found.send_cookies,
            });
        }

        // If the format originally came from a lazy secondary probe (e.g. progressive itag 18),
        // re-probe secondary clients to refresh that exact format ID as well.
        if fresh.item.plugin_id == "youtube" {
            let tried: Vec<String> = fresh
                .item
                .formats
                .iter()
                .map(|f| f.provenance.client_name.clone())
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            let (extra_formats, _) =
                mh_plugin_youtube::player::probe_secondary_formats_with_matrix(
                    &fresh.item.id,
                    &tried,
                    self.host.as_ref(),
                    Some(self.po_provider.as_ref()),
                    &self.locale,
                    &self.client_matrix,
                )
                .await;
            fresh.item.formats.extend(extra_formats);
            mh_plugin_youtube::player::disambiguate_format_ids(&mut fresh.item.formats);
            if let Some(found) = fresh
                .item
                .formats
                .iter()
                .find(|f| f.format_id.eq_ignore_ascii_case(format_id))
            {
                return Ok(RefreshedStream {
                    url: found.url.clone(),
                    headers: found.headers.clone(),
                    send_cookies: found.send_cookies,
                });
            }
        }

        Err(PluginError::Unavailable {
            reason: format!(
                "refreshed extraction for '{}' did not contain format_id '{format_id}'",
                self.url
            ),
        })
    }
}

pub async fn download_single_video(
    dispatcher: &Arc<Dispatcher>,
    downloader: &Downloader,
    host: &Arc<NetHost>,
    po_provider: &Arc<dyn PoTokenProvider>,
    url: &str,
    params: &DownloadParams,
    archive: &HashSet<String>,
) -> PluginResult<SingleDownloadOutcome> {
    let mut result = dispatcher.extract(url).await?;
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
            info_json: None,
            thumbnail: None,
            description: None,
        });
    }

    // When `--merge-format mp4` is requested with `--audio-codec copy`, prefer AAC/M4A audio
    // natively so the MP4 merge stays lossless without forcing Opus-in-MP4 or transcoding.
    let effective_audio_pref = if params.audio_codec_pref == AudioCodecPref::Auto
        && params.merge_format == MergeFormat::Mp4
    {
        AudioCodecPref::Aac
    } else {
        params.audio_codec_pref
    };

    let selected = if let Some(expr) = params.format_selector.as_deref() {
        let selection = mh_core::select_with_expression(
            &result.item.formats,
            expr,
            params.format_sort.as_deref(),
            result.item.duration_secs.map(|d| d as f64),
        )
        .map_err(|err| PluginError::Other(format!("format selection failed: {err}")))?;
        selection_into_stream(selection)?
    } else {
        match select_formats_with_prefs(
            &result.item.formats,
            params.preset.clone(),
            params.audio_lang.as_deref(),
            effective_audio_pref,
            params.video_codec_pref,
        ) {
            Ok(sel) => sel,
            Err(first_err)
                if should_probe_secondary_formats(
                    &result.item.plugin_id,
                    &params.preset,
                    &first_err,
                ) =>
            {
                let tried: Vec<String> = result
                    .item
                    .formats
                    .iter()
                    .map(|f| f.provenance.client_name.clone())
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect();
                let (extra_formats, mut probe_warnings) =
                    mh_plugin_youtube::player::probe_secondary_formats_with_matrix(
                        &result.item.id,
                        &tried,
                        host.as_ref(),
                        Some(po_provider.as_ref()),
                        &params.locale,
                        &params.client_matrix,
                    )
                    .await;
                result.warnings.append(&mut probe_warnings);
                if !extra_formats.is_empty() {
                    result.item.formats.extend(extra_formats);
                    mh_plugin_youtube::player::disambiguate_format_ids(&mut result.item.formats);
                    select_formats_with_prefs(
                        &result.item.formats,
                        params.preset.clone(),
                        params.audio_lang.as_deref(),
                        effective_audio_pref,
                        params.video_codec_pref,
                    )?
                } else {
                    return Err(first_err);
                }
            }
            Err(err) => return Err(err),
        }
    };

    let (selected_summary, selected_ids) = describe_selection(&selected);
    if params.json_mode {
        eprintln!("{selected_summary}");
    } else {
        println!("{selected_summary}");
    }

    let (ext_hint, format_id_hint) = selected_format_hint(&selected, params.merge_format);
    let mut template_ctx = TemplateContext::from_result(&result);
    template_ctx.ext = ext_hint.clone();
    template_ctx.format_id = format_id_hint;
    match &selected {
        SelectedStream::Progressive(fmt) | SelectedStream::AudioOnly(fmt) => {
            template_ctx.width = fmt.width;
            template_ctx.height = fmt.height;
            template_ctx.fps = fmt.fps;
        }
        SelectedStream::VideoAndAudio { video, .. } => {
            template_ctx.width = video.width;
            template_ctx.height = video.height;
            template_ctx.fps = video.fps;
        }
    }

    let (effective_output_dir, base_name) = if let Some(template) =
        params.output_template.as_deref()
    {
        let (parent, stem) =
            resolve_output_template(template, &template_ctx, &params.sanitize, &ext_hint).map_err(
                |reason| PluginError::Other(format!("invalid output template: {reason}")),
            )?;
        (params.output.join(parent), stem)
    } else {
        let raw = format!("{} [{}]", result.item.title, result.item.id);
        (
            params.output.clone(),
            sanitize_base_name(&raw, &params.sanitize),
        )
    };

    if let Some(print_tpl) = params.print_template.as_deref() {
        let rendered = render_template(print_tpl, &template_ctx);
        if params.json_mode {
            eprintln!("{rendered}");
        } else {
            println!("{rendered}");
        }
    }

    if params.simulate {
        return Ok(SingleDownloadOutcome {
            id: result.item.id,
            title: result.item.title,
            status: "simulated",
            path: None,
            bytes: 0,
            format_ids: selected_ids,
            subtitles: Vec::new(),
            embedded_subs: 0,
            embedded_chapters: 0,
            warnings: result.warnings,
            error: None,
            info_json: None,
            thumbnail: None,
            description: None,
        });
    }

    if params.sleep_interval_secs.is_finite() && params.sleep_interval_secs > 0.0 {
        let secs = params.sleep_interval_secs.min(86_400.0);
        tokio::time::sleep(std::time::Duration::from_secs_f64(secs)).await;
    }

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
        let mut sub_res = downloader
            .download_subtitles_with_warnings(
                &result.item.subtitles,
                &effective_output_dir,
                &base_name,
                effective_write_subs,
                params.write_auto_subs,
                &params.sub_langs,
                effective_sub_format,
            )
            .await?;
        if !params.json_mode {
            for w in &sub_res.warnings {
                eprintln!("warning: {w}");
            }
        }
        result.warnings.append(&mut sub_res.warnings);
        sub_res.saved
    } else {
        Vec::new()
    };

    let mut extras = MuxExtras {
        merge_format: params.merge_format,
        audio_codec: params.audio_codec,
        section: params.section,
        ..MuxExtras::default()
    };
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
        use std::collections::HashMap;
        let mut last: HashMap<String, DownloadProgress> = HashMap::new();
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(1));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                ev = rx.recv() => {
                    let Some(ev) = ev else { break };
                    match ev.phase {
                        DownloadPhase::Starting => eprintln!("[{}] starting...", ev.label),
                        DownloadPhase::Downloading => { last.insert(ev.label.clone(), ev); }
                        DownloadPhase::Muxing => eprintln!("[mux] merging streams/metadata with ffmpeg..."),
                        DownloadPhase::Finished => { last.remove(&ev.label); eprintln!("[{}] finished", ev.label); }
                    }
                }
                _ = ticker.tick() => {
                    // One log line per second per active stream: percent, speed, ETA.
                    for ev in last.values() {
                        let speed_mib = ev.speed_bps / (1024.0 * 1024.0);
                        let done_mib = ev.downloaded_bytes as f64 / (1024.0 * 1024.0);
                        match (ev.percent(), ev.total_bytes) {
                            (Some(pct), Some(total)) => {
                                let eta = if ev.speed_bps > 1.0 {
                                    let secs = ((total.saturating_sub(ev.downloaded_bytes)) as f64 / ev.speed_bps) as u64;
                                    format!("{:02}:{:02}", secs / 60, secs % 60)
                                } else { "--:--".to_string() };
                                eprintln!("[{}] {:>5.1}% ({:.1}/{:.1} MiB) @ {:.2} MiB/s ETA {}", ev.label, pct, done_mib, total as f64 / (1024.0*1024.0), speed_mib, eta);
                            }
                            _ => eprintln!("[{}] {:.1} MiB @ {:.2} MiB/s ETA --:--", ev.label, done_mib, speed_mib),
                        }
                    }
                    let _ = io::stderr().flush();
                }
            }
        }
    });

    let refresher: Arc<dyn UrlRefresher> = Arc::new(DispatcherUrlRefresher {
        dispatcher: Arc::clone(dispatcher),
        host: Arc::clone(host),
        po_provider: Arc::clone(po_provider),
        locale: params.locale.clone(),
        client_matrix: Arc::clone(&params.client_matrix),
        url: result.item.url.clone(),
    });

    let final_path = downloader
        .download_selected_with_refresher(
            &selected,
            &effective_output_dir,
            &base_name,
            &extras,
            result.item.duration_secs,
            Some(&refresher),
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

    let info_json = if params.write_info_json {
        Some(write_info_json_sidecar(&final_path, &result).await?)
    } else {
        None
    };
    let description = if params.write_description {
        if let Some(desc) = result.item.description.as_deref() {
            let path = final_path.with_extension("description");
            write_text_sidecar(&path, desc.as_bytes()).await?;
            Some(path)
        } else {
            None
        }
    } else {
        None
    };
    let thumbnail = if params.write_thumbnail {
        let best_thumb = result
            .item
            .thumbnails
            .iter()
            .max_by_key(|t| u64::from(t.width.unwrap_or(0)) * u64::from(t.height.unwrap_or(0)));
        if let Some(thumb) = best_thumb {
            let ext = thumbnail_ext_from_url(&thumb.url);
            let dest = final_path.with_extension(format!("thumb.{ext}"));
            match downloader.download_sidecar(&thumb.url, &dest).await {
                Ok(()) => Some(dest),
                Err(err) => {
                    result
                        .warnings
                        .push(format!("thumbnail download failed: {err}"));
                    None
                }
            }
        } else {
            None
        }
    } else {
        None
    };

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
        info_json,
        thumbnail,
        description,
    })
}

fn thumbnail_ext_from_url(url: &str) -> &'static str {
    let lower = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    if lower.ends_with(".webp") {
        "webp"
    } else if lower.ends_with(".png") {
        "png"
    } else {
        "jpg"
    }
}

/// Atomically writes a small text sidecar via a temp file + rename.
async fn write_text_sidecar(path: &Path, bytes: &[u8]) -> PluginResult<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut os = path.as_os_str().to_os_string();
    os.push(format!(".tmp.{}", std::process::id()));
    let tmp = PathBuf::from(os);
    tokio::fs::write(&tmp, bytes).await?;
    tokio::fs::rename(&tmp, path).await?;
    Ok(())
}

/// Returns `(extension_hint, format_id_label)` for the selected stream plan.
fn selected_format_hint(selected: &SelectedStream, merge_format: MergeFormat) -> (String, String) {
    match selected {
        SelectedStream::Progressive(fmt) | SelectedStream::AudioOnly(fmt) => {
            (fmt.container.clone(), fmt.format_id.clone())
        }
        SelectedStream::VideoAndAudio { video, audio } => {
            let ext = merge_format.extension().unwrap_or("mkv").to_string();
            (ext, format!("{}+{}", video.format_id, audio.format_id))
        }
    }
}

/// Writes pretty-printed extraction metadata next to the downloaded media file.
async fn write_info_json_sidecar(
    media_path: &Path,
    result: &mh_types::ExtractResult,
) -> PluginResult<PathBuf> {
    let sidecar = media_path.with_extension("info.json");
    let json = serde_json::to_vec_pretty(result)
        .map_err(|err| PluginError::Other(format!("failed to serialize info JSON: {err}")))?;
    if let Some(parent) = sidecar.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let tmp = sidecar.with_extension(format!("info.json.tmp.{}", std::process::id()));
    tokio::fs::write(&tmp, &json).await?;
    tokio::fs::rename(&tmp, &sidecar).await?;
    Ok(sidecar)
}

fn should_probe_secondary_formats(
    plugin_id: &str,
    preset: &FormatPreset,
    err: &PluginError,
) -> bool {
    plugin_id == "youtube"
        && matches!(err, PluginError::Unavailable { .. })
        && matches!(
            preset,
            FormatPreset::Progressive | FormatPreset::FormatId(_) | FormatPreset::FormatPair { .. }
        )
}

/// Downloads a queue of URLs / bare YouTube IDs / playlist URLs read from `--batch-file`
/// (or `-` for stdin), honoring `--limit`, `--ignore-errors`, `--download-archive`, and `--json`.
#[allow(clippy::too_many_arguments)]
pub async fn run_batch_file_download(
    dispatcher: &Arc<Dispatcher>,
    downloader: &Downloader,
    host: &Arc<NetHost>,
    po_provider: &Arc<dyn PoTokenProvider>,
    batch_path: &Path,
    extra_url: Option<&str>,
    params: &DownloadParams,
    playlist_items: Option<&str>,
    limit: Option<usize>,
    ignore_errors: bool,
    archive_path: Option<&Path>,
) -> PluginResult<()> {
    let mut entries = load_batch_file(batch_path).await?;
    if let Some(u) = extra_url.map(str::trim).filter(|s| !s.is_empty()) {
        entries.insert(0, u.to_string());
    }
    if let Some(lim) = limit {
        entries.truncate(lim);
    }
    if entries.is_empty() {
        return Err(PluginError::Other(format!(
            "batch file '{}' contains no downloadable URLs",
            batch_path.display()
        )));
    }

    let mut archive = match archive_path {
        Some(p) => load_download_archive(p).await?,
        None => HashSet::new(),
    };

    let total = entries.len();
    let mut succeeded = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let mut item_outcomes: Vec<Value> = Vec::with_capacity(total);

    for (pos, entry) in entries.iter().enumerate() {
        eprintln!("[{}/{}] Processing {}", pos + 1, total, entry);
        if is_playlist_or_channel_url(entry) {
            match run_batch_download(
                dispatcher,
                downloader,
                host,
                po_provider,
                entry,
                params,
                playlist_items,
                None,
                ignore_errors,
                archive_path,
            )
            .await
            {
                Ok(()) => {
                    succeeded += 1;
                    // Reload archive so subsequent single-video entries see newly recorded IDs.
                    if let Some(arch_p) = archive_path {
                        if let Ok(updated) = load_download_archive(arch_p).await {
                            archive = updated;
                        }
                    }
                    item_outcomes.push(json!({
                        "index": pos + 1,
                        "input": entry,
                        "kind": "playlist_or_channel",
                        "status": "succeeded",
                    }));
                }
                Err(err) => {
                    failed += 1;
                    let err_msg = err.to_string();
                    eprintln!("error on batch line {} ({entry}): {err_msg}", pos + 1);
                    item_outcomes.push(json!({
                        "index": pos + 1,
                        "input": entry,
                        "kind": "playlist_or_channel",
                        "status": "failed",
                        "error": err_msg,
                    }));
                    if !ignore_errors || matches!(err, PluginError::DiskLimit { .. }) {
                        emit_batch_file_json_if_needed(
                            params.json_mode,
                            batch_path,
                            total,
                            succeeded,
                            skipped,
                            failed,
                            &item_outcomes,
                        );
                        return Err(err);
                    }
                }
            }
            continue;
        }

        match download_single_video(
            dispatcher,
            downloader,
            host,
            po_provider,
            entry,
            params,
            &archive,
        )
        .await
        {
            Ok(outcome) => {
                if outcome.status == "skipped" {
                    skipped += 1;
                    if !params.json_mode {
                        println!(
                            "[{}/{}] Skipped (archive): {} ({})",
                            pos + 1,
                            total,
                            outcome.title,
                            outcome.id
                        );
                    }
                } else if outcome.status == "succeeded" {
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
                } else {
                    skipped += 1;
                }
                let mut val = outcome.to_json();
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("index".to_string(), json!(pos + 1));
                    obj.insert("input".to_string(), json!(entry));
                }
                item_outcomes.push(val);
            }
            Err(err) => {
                failed += 1;
                let err_msg = err.to_string();
                eprintln!("error on batch line {} ({entry}): {err_msg}", pos + 1);
                item_outcomes.push(json!({
                    "index": pos + 1,
                    "input": entry,
                    "status": "failed",
                    "error": err_msg,
                }));
                if !ignore_errors || matches!(err, PluginError::DiskLimit { .. }) {
                    emit_batch_file_json_if_needed(
                        params.json_mode,
                        batch_path,
                        total,
                        succeeded,
                        skipped,
                        failed,
                        &item_outcomes,
                    );
                    return Err(err);
                }
            }
        }
    }

    if params.json_mode {
        emit_batch_file_json_if_needed(
            true,
            batch_path,
            total,
            succeeded,
            skipped,
            failed,
            &item_outcomes,
        );
    } else {
        println!(
            "Batch file complete: {succeeded} succeeded, {skipped} skipped, {failed} failed (of {total})"
        );
    }

    if failed > 0 && succeeded == 0 && skipped == 0 {
        return Err(PluginError::Other(format!(
            "all {failed} batch-file item(s) failed to download"
        )));
    }
    Ok(())
}

fn emit_batch_file_json_if_needed(
    json_mode: bool,
    batch_path: &Path,
    total: usize,
    succeeded: usize,
    skipped: usize,
    failed: usize,
    items: &[Value],
) {
    if !json_mode {
        return;
    }
    let summary = json!({
        "batch_file": batch_path.display().to_string(),
        "total": total,
        "succeeded": succeeded,
        "skipped": skipped,
        "failed": failed,
        "items": items,
    });
    if let Ok(rendered) = serde_json::to_string_pretty(&summary) {
        println!("{rendered}");
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run_batch_download(
    dispatcher: &Arc<Dispatcher>,
    downloader: &Downloader,
    host: &Arc<NetHost>,
    po_provider: &Arc<dyn PoTokenProvider>,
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
        match download_single_video(
            dispatcher,
            downloader,
            host,
            po_provider,
            &card.url,
            params,
            &archive,
        )
        .await
        {
            Ok(outcome) => {
                if outcome.status == "skipped" {
                    skipped += 1;
                } else if outcome.status == "succeeded" {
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
                } else {
                    skipped += 1;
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

#[cfg(test)]
mod tests {
    use super::*;
    use mh_core::PluginRegistry;
    use mh_dl::DownloadOptions;
    use mh_net::{NetClient, NetConfig};
    struct EmptyPoTokenProvider;

    #[async_trait]
    impl PoTokenProvider for EmptyPoTokenProvider {
        async fn get_po_token(
            &self,
            _video_id: &str,
            _visitor_data: Option<&str>,
            _host: &dyn HostServices,
        ) -> Option<String> {
            None
        }
    }
    use mh_types::{
        Capabilities, ExtractResult, FeedPage, FormatProvenance, HostServices, MediaCard,
        MediaFormat, MediaItem, PluginManifest, SitePlugin,
    };
    use std::collections::{BTreeMap, HashMap};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    static TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "mh-cmd-dl-test-{label}-{}-{seq}",
            std::process::id()
        ))
    }

    fn test_params(output: PathBuf) -> DownloadParams {
        DownloadParams {
            preset: FormatPreset::Progressive,
            format_selector: None,
            format_sort: None,
            output_template: None,
            sanitize: SanitizeOptions::default(),
            print_template: None,
            simulate: false,
            write_info_json: false,
            write_thumbnail: false,
            write_description: false,
            sleep_interval_secs: 0.0,
            audio_lang: None,
            merge_format: MergeFormat::Auto,
            audio_codec: AudioCodecChoice::Copy,
            audio_codec_pref: AudioCodecPref::Auto,
            video_codec_pref: VideoCodecPref::Auto,
            section: None,
            locale: LocaleConfig::default(),
            client_matrix: Arc::new(ClientMatrix::default()),
            output,
            write_subs: false,
            write_auto_subs: false,
            sub_langs: Vec::new(),
            sub_format: "vtt".to_string(),
            embed_subs: false,
            embed_chapters: false,
            json_mode: true,
        }
    }

    fn sample_format(id: &str, url: String) -> MediaFormat {
        MediaFormat {
            format_id: id.to_string(),
            url,
            container: "mp4".to_string(),
            mime_type: Some("video/mp4".to_string()),
            video_codec: Some("avc1".to_string()),
            audio_codec: Some("mp4a.40.2".to_string()),
            width: Some(640),
            height: Some(360),
            fps: Some(30.0),
            bitrate_bps: Some(500_000),
            audio_sample_rate: Some(44_100),
            audio_channels: Some(2),
            content_length: None,
            dynamic_range: None,
            quality_label: None,
            has_video: true,
            has_audio: true,
            is_hls: false,
            language: None,
            audio_track_id: None,
            is_default_audio: true,
            is_drc: false,
            send_cookies: false,
            resume_key: None,
            headers: BTreeMap::new(),
            provenance: FormatProvenance {
                client_name: "STUB".to_string(),
                client_version: "1.0".to_string(),
                extracted_at_unix: 0,
                direct_url: true,
                note: None,
            },
        }
    }

    fn sample_item(id: &str, media_url: String) -> MediaItem {
        MediaItem {
            id: id.to_string(),
            plugin_id: "stub".to_string(),
            url: format!("https://stub.test/watch?v={id}"),
            title: format!("Video {id}"),
            description: None,
            channel_name: None,
            channel_id: None,
            duration_secs: Some(10),
            view_count: None,
            upload_date: None,
            is_live: false,
            thumbnails: Vec::new(),
            formats: vec![sample_format("18", media_url)],
            subtitles: Vec::new(),
            chapters: Vec::new(),
        }
    }

    fn sample_card(id: &str, kind: MediaCardKind) -> MediaCard {
        MediaCard {
            id: id.to_string(),
            plugin_id: "stub".to_string(),
            kind,
            url: format!("https://stub.test/watch?v={id}"),
            title: format!("Card {id}"),
            subtitle: None,
            channel_name: None,
            duration_text: None,
            view_count_text: None,
            thumbnails: Vec::new(),
        }
    }

    #[derive(Clone)]
    enum StubExtract {
        Ok(Box<ExtractResult>),
        Unavailable(&'static str),
        DiskLimit(&'static str),
    }

    struct StubPlugin {
        manifest: PluginManifest,
        items: HashMap<String, StubExtract>,
        pages: Mutex<HashMap<String, FeedPage>>,
        browse_calls: AtomicUsize,
    }

    impl StubPlugin {
        fn new(items: HashMap<String, StubExtract>, pages: HashMap<String, FeedPage>) -> Self {
            Self {
                manifest: PluginManifest {
                    id: "stub".to_string(),
                    name: "Stub".to_string(),
                    version: "0.1.0".to_string(),
                    domains: vec!["stub.test".to_string()],
                    capabilities: Capabilities::default(),
                    description: "Stub plugin".to_string(),
                },
                items,
                pages: Mutex::new(pages),
                browse_calls: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl SitePlugin for StubPlugin {
        fn manifest(&self) -> &PluginManifest {
            &self.manifest
        }

        fn can_handle(&self, url: &str) -> bool {
            url.contains("stub.test")
        }

        async fn extract(
            &self,
            url: &str,
            _host: &dyn HostServices,
        ) -> PluginResult<ExtractResult> {
            match self.items.get(url) {
                Some(StubExtract::Ok(res)) => Ok((**res).clone()),
                Some(StubExtract::Unavailable(reason)) => Err(PluginError::Unavailable {
                    reason: (*reason).to_string(),
                }),
                Some(StubExtract::DiskLimit(reason)) => Err(PluginError::DiskLimit {
                    reason: (*reason).to_string(),
                }),
                None => Err(PluginError::NotFound(format!("missing stub item: {url}"))),
            }
        }

        async fn search(
            &self,
            _query: &str,
            _continuation: Option<&str>,
            _host: &dyn HostServices,
        ) -> PluginResult<FeedPage> {
            Ok(FeedPage {
                title: None,
                items: Vec::new(),
                continuation: None,
            })
        }

        async fn browse(
            &self,
            _url_or_id: &str,
            continuation: Option<&str>,
            _host: &dyn HostServices,
        ) -> PluginResult<FeedPage> {
            self.browse_calls.fetch_add(1, Ordering::Relaxed);
            let key = continuation.unwrap_or("").to_string();
            let guard = self
                .pages
                .lock()
                .map_err(|_| PluginError::Other("mutex poisoned".into()))?;
            Ok(guard.get(&key).cloned().unwrap_or(FeedPage {
                title: None,
                items: Vec::new(),
                continuation: None,
            }))
        }
    }

    type TestHarness = (
        Arc<Dispatcher>,
        Downloader,
        Arc<NetHost>,
        Arc<dyn PoTokenProvider>,
    );

    fn make_harness(plugin: Arc<StubPlugin>) -> PluginResult<TestHarness> {
        let net = NetClient::new(NetConfig {
            block_private_ips: false,
            ..NetConfig::default()
        })?;
        let host = Arc::new(NetHost::new(net.clone(), None));
        let mut registry = PluginRegistry::new();
        registry.register(plugin);
        let dispatcher = Arc::new(Dispatcher::new(
            registry,
            Arc::clone(&host) as Arc<dyn HostServices>,
        ));
        let downloader = Downloader::new(net, DownloadOptions::default());
        let po_provider: Arc<dyn PoTokenProvider> = Arc::new(EmptyPoTokenProvider);
        Ok((dispatcher, downloader, host, po_provider))
    }

    /// Spawns a tiny local HTTP/1.1 server serving `payload` for valid MP4 downloads.
    async fn spawn_media_server(
        payload: Vec<u8>,
    ) -> std::io::Result<(String, tokio::task::JoinHandle<()>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let url = format!("http://{addr}/video.mp4");
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let body = payload.clone();
                tokio::spawn(async move {
                    let mut req_buf = [0u8; 2048];
                    let _ = stream.read(&mut req_buf).await;
                    let headers = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(headers.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                });
            }
        });
        Ok((url, handle))
    }

    /// Minimal bytes passing the MP4 magic-byte integrity check (`ftypisom`).
    fn fake_mp4_bytes() -> Vec<u8> {
        let mut data = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2mp41".to_vec();
        data.resize(256, 0u8);
        data
    }

    #[test]
    fn should_probe_secondary_formats_matches_expected_cases() {
        let unavailable = PluginError::Unavailable {
            reason: "no progressive".into(),
        };
        assert!(should_probe_secondary_formats(
            "youtube",
            &FormatPreset::Progressive,
            &unavailable
        ));
        assert!(should_probe_secondary_formats(
            "youtube",
            &FormatPreset::FormatId("18".into()),
            &unavailable
        ));
        assert!(should_probe_secondary_formats(
            "youtube",
            &FormatPreset::FormatPair {
                video_id: "137".into(),
                audio_id: "140".into(),
            },
            &unavailable
        ));

        assert!(!should_probe_secondary_formats(
            "stub",
            &FormatPreset::Progressive,
            &unavailable
        ));
        assert!(!should_probe_secondary_formats(
            "youtube",
            &FormatPreset::Best,
            &unavailable
        ));
        assert!(!should_probe_secondary_formats(
            "youtube",
            &FormatPreset::AudioOnly,
            &unavailable
        ));
        assert!(!should_probe_secondary_formats(
            "youtube",
            &FormatPreset::MaxHeight(720),
            &unavailable
        ));
        assert!(!should_probe_secondary_formats(
            "youtube",
            &FormatPreset::Progressive,
            &PluginError::NotFound("missing".into())
        ));
    }

    #[test]
    fn infer_lang_from_sub_filename_handles_common_patterns() {
        assert_eq!(
            infer_lang_from_sub_filename(Path::new("video [id].en.srt")),
            "en"
        );
        assert_eq!(
            infer_lang_from_sub_filename(Path::new("video [id].ar.auto.vtt")),
            "ar"
        );
        assert_eq!(
            infer_lang_from_sub_filename(Path::new("video [id].pt-BR.auto.srt")),
            "pt-BR"
        );
        assert_eq!(
            infer_lang_from_sub_filename(Path::new("verylongnamewithoutdot.srt")),
            "und"
        );
        assert_eq!(infer_lang_from_sub_filename(Path::new("")), "und");
    }

    #[tokio::test]
    async fn dispatcher_url_refresher_finds_format_or_errors() -> PluginResult<()> {
        let mut items = HashMap::new();
        let url = "https://stub.test/watch?v=vid1".to_string();
        items.insert(
            url.clone(),
            StubExtract::Ok(Box::new(ExtractResult {
                item: sample_item("vid1", "http://127.0.0.1:9/v.mp4".into()),
                warnings: Vec::new(),
            })),
        );
        let plugin = Arc::new(StubPlugin::new(items, HashMap::new()));
        let (dispatcher, _downloader, host, po_provider) = make_harness(plugin)?;
        let refresher = DispatcherUrlRefresher {
            dispatcher,
            host,
            po_provider,
            locale: LocaleConfig::default(),
            client_matrix: Arc::new(ClientMatrix::default()),
            url,
        };

        let found = refresher.refresh("18").await?;
        assert_eq!(found.url, "http://127.0.0.1:9/v.mp4");

        let missing = refresher.refresh("999").await;
        assert!(matches!(missing, Err(PluginError::Unavailable { .. })));
        Ok(())
    }

    #[tokio::test]
    async fn download_single_video_skips_archived_and_downloads_progressive(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("single");
        tokio::fs::create_dir_all(&dir).await?;
        let payload = fake_mp4_bytes();
        let (media_url, server) = spawn_media_server(payload.clone()).await?;

        let video_url = "https://stub.test/watch?v=abc12345678".to_string();
        let mut items = HashMap::new();
        items.insert(
            video_url.clone(),
            StubExtract::Ok(Box::new(ExtractResult {
                item: sample_item("abc12345678", media_url),
                warnings: vec!["w1".to_string()],
            })),
        );
        let plugin = Arc::new(StubPlugin::new(items, HashMap::new()));
        let (dispatcher, downloader, host, po_provider) = make_harness(plugin)?;
        let params = test_params(dir.clone());

        // Archived entry is skipped immediately without writing files.
        let mut archive = HashSet::new();
        archive.insert(archive_entry_key("stub", "abc12345678"));
        let skipped = download_single_video(
            &dispatcher,
            &downloader,
            &host,
            &po_provider,
            &video_url,
            &params,
            &archive,
        )
        .await?;
        assert_eq!(skipped.status, "skipped");
        assert!(skipped.path.is_none());
        assert_eq!(skipped.bytes, 0);

        // Non-archived entry downloads from loopback server and succeeds.
        let ok = download_single_video(
            &dispatcher,
            &downloader,
            &host,
            &po_provider,
            &video_url,
            &params,
            &HashSet::new(),
        )
        .await?;
        assert_eq!(ok.status, "succeeded");
        assert_eq!(ok.bytes, payload.len() as u64);
        assert_eq!(ok.format_ids, vec!["18"]);
        assert!(ok.path.as_ref().is_some_and(|p| p.exists()));

        server.abort();
        let _ = tokio::fs::remove_dir_all(&dir).await;
        Ok(())
    }

    #[tokio::test]
    async fn simulate_template_and_info_json_workflow() -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("sim-tpl");
        tokio::fs::create_dir_all(&dir).await?;
        let payload = fake_mp4_bytes();
        let (media_url, server) = spawn_media_server(payload.clone()).await?;
        let video_url = "https://stub.test/watch?v=abc12345678".to_string();
        let mut items = HashMap::new();
        items.insert(
            video_url.clone(),
            StubExtract::Ok(Box::new(ExtractResult {
                item: {
                    let mut item = sample_item("abc12345678", media_url.clone());
                    item.description = Some("Test description".to_string());
                    item.thumbnails = vec![mh_types::Thumbnail {
                        url: media_url,
                        width: Some(1280),
                        height: Some(720),
                    }];
                    item
                },
                warnings: Vec::new(),
            })),
        );
        let plugin = Arc::new(StubPlugin::new(items, HashMap::new()));
        let (dispatcher, downloader, host, po_provider) = make_harness(plugin)?;

        // --simulate / --print: no files written.
        let mut sim = test_params(dir.clone());
        sim.simulate = true;
        sim.print_template = Some("%(id)s".to_string());
        let outcome = download_single_video(
            &dispatcher,
            &downloader,
            &host,
            &po_provider,
            &video_url,
            &sim,
            &HashSet::new(),
        )
        .await?;
        assert_eq!(outcome.status, "simulated");
        assert!(outcome.path.is_none());
        assert!(tokio::fs::read_dir(&dir)
            .await?
            .next_entry()
            .await?
            .is_none());

        // -o template + --write-info-json.
        let mut params = test_params(dir.clone());
        let outdir = dir.join("outdir");
        params.output = outdir.clone();
        params.output_template = Some("sub/%(title)s [%(id)s].%(ext)s".to_string());
        params.write_info_json = true;
        params.write_description = true;
        params.write_thumbnail = true;
        let outcome = download_single_video(
            &dispatcher,
            &downloader,
            &host,
            &po_provider,
            &video_url,
            &params,
            &HashSet::new(),
        )
        .await?;
        assert_eq!(outcome.status, "succeeded");
        let path = outcome.path.ok_or("missing path")?;
        assert!(path.exists(), "path missing: {path:?}");
        assert!(
            path.starts_with(outdir.join("sub")),
            "unexpected path: {path:?}"
        );
        assert_eq!(
            path.file_stem().and_then(|s| s.to_str()),
            Some("Video abc12345678 [abc12345678]")
        );
        let info = outcome.info_json.ok_or("missing info_json path")?;
        assert!(info.exists());
        let parsed: serde_json::Value = serde_json::from_slice(&tokio::fs::read(&info).await?)?;
        assert_eq!(parsed["item"]["id"], "abc12345678");
        let desc = outcome.description.ok_or("missing description sidecar")?;
        assert_eq!(tokio::fs::read_to_string(&desc).await?, "Test description");
        let thumb = outcome.thumbnail.ok_or("missing thumbnail sidecar")?;
        assert!(thumb.exists(), "thumbnail sidecar missing: {thumb:?}");
        assert_eq!(
            tokio::fs::metadata(&thumb).await?.len(),
            payload.len() as u64
        );

        server.abort();
        let _ = tokio::fs::remove_dir_all(&dir).await;
        Ok(())
    }

    #[tokio::test]
    async fn run_batch_download_handles_empty_filtering_pagination_and_errors(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("batch");
        tokio::fs::create_dir_all(&dir).await?;
        let (media_url, server) = spawn_media_server(fake_mp4_bytes()).await?;
        let playlist_url = "https://stub.test/playlist?list=PL1";
        let params = test_params(dir.clone());

        // Empty playlist -> NotFound.
        let empty_plugin = Arc::new(StubPlugin::new(HashMap::new(), HashMap::new()));
        let (d, dl, h, po) = make_harness(empty_plugin)?;
        let res = run_batch_download(
            &d,
            &dl,
            &h,
            &po,
            playlist_url,
            &params,
            None,
            None,
            false,
            None,
        )
        .await;
        assert!(matches!(res, Err(PluginError::NotFound(_))));

        // Multi-page playlist with non-Video card, archived card, good card, and failing card.
        let mut items = HashMap::new();
        items.insert(
            "https://stub.test/watch?v=good1".to_string(),
            StubExtract::Ok(Box::new(ExtractResult {
                item: sample_item("good1", media_url.clone()),
                warnings: Vec::new(),
            })),
        );
        items.insert(
            "https://stub.test/watch?v=fail1".to_string(),
            StubExtract::Unavailable("boom"),
        );
        let mut pages = HashMap::new();
        pages.insert(
            "".to_string(),
            FeedPage {
                title: Some("PL1".into()),
                items: vec![
                    sample_card("chan1", MediaCardKind::Channel),
                    sample_card("good1", MediaCardKind::Video),
                ],
                continuation: Some("p2".into()),
            },
        );
        pages.insert(
            "p2".to_string(),
            FeedPage {
                title: None,
                items: vec![sample_card("fail1", MediaCardKind::Video)],
                continuation: None,
            },
        );
        let plugin = Arc::new(StubPlugin::new(items, pages));
        let (d, dl, h, po) = make_harness(Arc::clone(&plugin))?;
        let archive_path = dir.join("archive.txt");

        // ignore_errors=false stops on fail1.
        let err = run_batch_download(
            &d,
            &dl,
            &h,
            &po,
            playlist_url,
            &params,
            None,
            None,
            false,
            Some(&archive_path),
        )
        .await;
        assert!(matches!(err, Err(PluginError::Unavailable { .. })));
        assert_eq!(plugin.browse_calls.load(Ordering::Relaxed), 2);
        let arch = load_download_archive(&archive_path).await?;
        assert!(arch.contains("youtube good1"));

        // ignore_errors=true succeeds because good1 is skipped (archived) and only fail1 fails.
        let ok = run_batch_download(
            &d,
            &dl,
            &h,
            &po,
            playlist_url,
            &params,
            None,
            None,
            true,
            Some(&archive_path),
        )
        .await;
        assert!(ok.is_ok());

        // DiskLimit must abort even with ignore_errors=true.
        let mut disk_items = HashMap::new();
        disk_items.insert(
            "https://stub.test/watch?v=disk1".to_string(),
            StubExtract::DiskLimit("full"),
        );
        let mut disk_pages = HashMap::new();
        disk_pages.insert(
            "".to_string(),
            FeedPage {
                title: None,
                items: vec![sample_card("disk1", MediaCardKind::Video)],
                continuation: None,
            },
        );
        let disk_plugin = Arc::new(StubPlugin::new(disk_items, disk_pages));
        let (d, dl, h, po) = make_harness(disk_plugin)?;
        let disk_err = run_batch_download(
            &d,
            &dl,
            &h,
            &po,
            playlist_url,
            &params,
            None,
            None,
            true,
            None,
        )
        .await;
        assert!(matches!(disk_err, Err(PluginError::DiskLimit { .. })));

        server.abort();
        let _ = tokio::fs::remove_dir_all(&dir).await;
        Ok(())
    }

    #[tokio::test]
    async fn run_batch_file_download_covers_empty_extra_url_ignore_errors_and_disk_limit(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("batch-file");
        tokio::fs::create_dir_all(&dir).await?;
        let (media_url, server) = spawn_media_server(fake_mp4_bytes()).await?;
        let params = test_params(dir.clone());

        // Empty batch file -> Other error.
        let empty_file = dir.join("empty.txt");
        tokio::fs::write(&empty_file, "# only comments\n\n").await?;
        let (d, dl, h, po) =
            make_harness(Arc::new(StubPlugin::new(HashMap::new(), HashMap::new())))?;
        let empty_err = run_batch_file_download(
            &d,
            &dl,
            &h,
            &po,
            &empty_file,
            None,
            &params,
            None,
            None,
            false,
            None,
        )
        .await;
        assert!(matches!(empty_err, Err(PluginError::Other(_))));

        // Mixed batch file with extra_url prepended and limit=2.
        let batch_file = dir.join("urls.txt");
        tokio::fs::write(
            &batch_file,
            "https://stub.test/watch?v=fail1\nhttps://stub.test/watch?v=ignored\n",
        )
        .await?;
        let mut items = HashMap::new();
        items.insert(
            "https://stub.test/watch?v=extra1".to_string(),
            StubExtract::Ok(Box::new(ExtractResult {
                item: sample_item("extra1", media_url),
                warnings: Vec::new(),
            })),
        );
        items.insert(
            "https://stub.test/watch?v=fail1".to_string(),
            StubExtract::Unavailable("nope"),
        );
        let (d, dl, h, po) = make_harness(Arc::new(StubPlugin::new(items, HashMap::new())))?;
        let archive_path = dir.join("batch-archive.txt");

        let ok = run_batch_file_download(
            &d,
            &dl,
            &h,
            &po,
            &batch_file,
            Some("https://stub.test/watch?v=extra1"),
            &params,
            None,
            Some(2),
            true,
            Some(&archive_path),
        )
        .await;
        assert!(ok.is_ok());
        let arch = load_download_archive(&archive_path).await?;
        assert!(arch.contains("youtube extra1"));

        // All failing with ignore_errors=true -> Other error.
        let all_fail_file = dir.join("all-fail.txt");
        tokio::fs::write(&all_fail_file, "https://stub.test/watch?v=fail1\n").await?;
        let all_fail = run_batch_file_download(
            &d,
            &dl,
            &h,
            &po,
            &all_fail_file,
            None,
            &params,
            None,
            None,
            true,
            None,
        )
        .await;
        assert!(matches!(all_fail, Err(PluginError::Other(_))));

        // DiskLimit aborts even with ignore_errors=true.
        let mut disk_items = HashMap::new();
        disk_items.insert(
            "https://stub.test/watch?v=disk1".to_string(),
            StubExtract::DiskLimit("quota"),
        );
        let disk_file = dir.join("disk.txt");
        tokio::fs::write(&disk_file, "https://stub.test/watch?v=disk1\n").await?;
        let (d, dl, h, po) = make_harness(Arc::new(StubPlugin::new(disk_items, HashMap::new())))?;
        let disk_err = run_batch_file_download(
            &d, &dl, &h, &po, &disk_file, None, &params, None, None, true, None,
        )
        .await;
        assert!(matches!(disk_err, Err(PluginError::DiskLimit { .. })));

        server.abort();
        let _ = tokio::fs::remove_dir_all(&dir).await;
        Ok(())
    }
}
