//! Single-video and playlist/channel batch download orchestration, archive
//! persistence, lazy secondary progressive probing, and subtitle warning surfacing.

use mh_core::{select_formats_with_lang, Dispatcher, FormatPreset};
use mh_dl::{DownloadPhase, DownloadProgress, Downloader, EmbedSubtitle, MuxExtras};
use mh_net::NetHost;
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
    append_download_archive, archive_entry_key, compute_max_browse_items, load_download_archive,
    parse_playlist_items,
};

pub struct DownloadParams {
    pub preset: FormatPreset,
    pub audio_lang: Option<String>,
    pub output: PathBuf,
    pub write_subs: bool,
    pub write_auto_subs: bool,
    pub sub_langs: Vec<String>,
    pub sub_format: String,
    pub embed_subs: bool,
    pub embed_chapters: bool,
    pub json_mode: bool,
}

pub async fn download_single_video(
    dispatcher: &Dispatcher,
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
        });
    }

    let selected = match select_formats_with_lang(
        &result.item.formats,
        params.preset.clone(),
        params.audio_lang.as_deref(),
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
                mh_plugin_youtube::player::probe_secondary_formats(
                    &result.item.id,
                    &tried,
                    host.as_ref(),
                    Some(po_provider.as_ref()),
                )
                .await;
            result.warnings.append(&mut probe_warnings);
            if !extra_formats.is_empty() {
                result.item.formats.extend(extra_formats);
                mh_plugin_youtube::player::disambiguate_format_ids(&mut result.item.formats);
                select_formats_with_lang(
                    &result.item.formats,
                    params.preset.clone(),
                    params.audio_lang.as_deref(),
                )?
            } else {
                return Err(first_err);
            }
        }
        Err(err) => return Err(err),
    };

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
        let mut sub_res = downloader
            .download_subtitles_with_warnings(
                &result.item.subtitles,
                &params.output,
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

#[allow(clippy::too_many_arguments)]
pub async fn run_batch_download(
    dispatcher: &Dispatcher,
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
