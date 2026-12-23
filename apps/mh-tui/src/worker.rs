//! Async Tokio workers bridging `mh-core` / `mh-dl` to the TUI event channel.

use std::sync::Arc;

use async_trait::async_trait;
use mh_core::{
    select_formats_with_prefs, select_with_expression, AudioCodecPref, Dispatcher, FormatPreset,
    FormatSelection, SelectedStream, VideoCodecPref,
};
use mh_dl::{
    DownloadOptions, DownloadProgress, Downloader, MuxExtras, RefreshedStream, UrlRefresher,
};
use mh_net::NetClient;
use mh_types::{PluginError, PluginResult, SearchQueryOptions};
use tokio::sync::{mpsc, Notify};

use crate::app::{DownloadSpec, SettingsSnapshot};
use crate::event::AppEvent;
use crate::thumbs;

/// Spawns a YouTube search request and forwards the result over `tx`.
pub fn spawn_search(
    dispatcher: Arc<Dispatcher>,
    tx: mpsc::Sender<AppEvent>,
    query: String,
    options: SearchQueryOptions,
    append: bool,
) {
    tokio::spawn(async move {
        let res = dispatcher
            .search_with_options("youtube", &query, &options)
            .await;
        match res {
            Ok(page) => {
                let _ = tx
                    .send(AppEvent::SearchDone {
                        query,
                        append,
                        page,
                    })
                    .await;
            }
            Err(err) => {
                let _ = tx
                    .send(AppEvent::TaskError {
                        title: "Search failed".to_string(),
                        message: err.to_string(),
                    })
                    .await;
            }
        }
    });
}

/// Spawns a channel/playlist browse request and forwards the result over `tx`.
pub fn spawn_browse(
    dispatcher: Arc<Dispatcher>,
    tx: mpsc::Sender<AppEvent>,
    target: String,
    continuation: Option<String>,
    append: bool,
) {
    tokio::spawn(async move {
        let res = dispatcher.browse(&target, continuation.as_deref()).await;
        match res {
            Ok(page) => {
                let _ = tx
                    .send(AppEvent::BrowseDone {
                        target,
                        append,
                        page,
                    })
                    .await;
            }
            Err(err) => {
                let _ = tx
                    .send(AppEvent::TaskError {
                        title: "Browse failed".to_string(),
                        message: err.to_string(),
                    })
                    .await;
            }
        }
    });
}

/// Spawns metadata/format extraction for a single video URL or ID.
pub fn spawn_extract(dispatcher: Arc<Dispatcher>, tx: mpsc::Sender<AppEvent>, target: String) {
    tokio::spawn(async move {
        match dispatcher.extract(&target).await {
            Ok(result) => {
                let _ = tx
                    .send(AppEvent::InfoDone {
                        result: Box::new(result),
                    })
                    .await;
            }
            Err(err) => {
                let _ = tx
                    .send(AppEvent::TaskError {
                        title: "Info extraction failed".to_string(),
                        message: err.to_string(),
                    })
                    .await;
            }
        }
    });
}

pub fn build_search_options(
    sort: Option<String>,
    upload_date: Option<String>,
    kind: Option<String>,
    duration: Option<String>,
    continuation: Option<String>,
) -> SearchQueryOptions {
    SearchQueryOptions {
        sort,
        upload_date,
        duration,
        kind,
        features: Vec::new(),
        // `None` fetches one full InnerTube page verbatim and preserves its continuation token
        // so `[n] Load More` never disappears after 20 items.
        limit: None,
        continuation,
    }
}

/// Spawns a background thumbnail fetch + decode request.
pub fn spawn_fetch_thumbnail(net: NetClient, url: String, tx: mpsc::Sender<AppEvent>) {
    tokio::spawn(async move {
        let thumb = thumbs::fetch_thumbnail(&net, &url).await;
        let _ = tx.send(AppEvent::ThumbLoaded { url, thumb }).await;
    });
}

struct DispatcherUrlRefresher {
    dispatcher: Arc<Dispatcher>,
    url: String,
}

#[async_trait]
impl UrlRefresher for DispatcherUrlRefresher {
    async fn refresh(&self, format_id: &str) -> PluginResult<RefreshedStream> {
        let mut refreshed = self.dispatcher.extract(&self.url).await?;
        if let Some(fmt) = refreshed
            .item
            .formats
            .iter()
            .find(|f| f.format_id == format_id)
        {
            return Ok(RefreshedStream {
                url: fmt.url.clone(),
                headers: fmt.headers.clone(),
                send_cookies: fmt.send_cookies,
            });
        }
        let _ = self
            .dispatcher
            .probe_secondary_formats(&mut refreshed)
            .await;
        refreshed
            .item
            .formats
            .into_iter()
            .find(|f| f.format_id == format_id)
            .map(|fmt| RefreshedStream {
                url: fmt.url,
                headers: fmt.headers,
                send_cookies: fmt.send_cookies,
            })
            .ok_or_else(|| PluginError::Unavailable {
                reason: format!("format '{format_id}' unavailable after URL refresh"),
            })
    }
}

/// Request parameters for a single cancellable download job.
pub struct DownloadJob {
    pub queue_id: u64,
    pub url: String,
    pub spec: DownloadSpec,
    pub settings: SettingsSnapshot,
    pub cancel: Arc<Notify>,
}

/// Spawns one cancellable download job (extract → select → optional subs → download/mux).
pub fn spawn_download(
    job: DownloadJob,
    dispatcher: Arc<Dispatcher>,
    net: NetClient,
    tx: mpsc::Sender<AppEvent>,
) {
    tokio::spawn(async move {
        let queue_id = job.queue_id;
        let cancel = job.cancel;
        let _ = tx.send(AppEvent::DownloadExtracting { queue_id }).await;
        let task = run_download_job(
            queue_id,
            &job.url,
            &job.spec,
            &job.settings,
            Arc::clone(&dispatcher),
            net,
            tx.clone(),
        );
        tokio::select! {
            res = task => {
                match res {
                    Ok((path, bytes, warnings)) => {
                        let _ = tx.send(AppEvent::DownloadDone { queue_id, path, bytes, warnings }).await;
                    }
                    Err(err) => {
                        let _ = tx.send(AppEvent::DownloadFailed {
                            queue_id,
                            message: err.to_string(),
                        }).await;
                    }
                }
            }
            _ = cancel.notified() => {
                let _ = tx.send(AppEvent::DownloadCancelled { queue_id }).await;
            }
        }
    });
}

async fn run_download_job(
    queue_id: u64,
    url: &str,
    spec: &DownloadSpec,
    settings: &SettingsSnapshot,
    dispatcher: Arc<Dispatcher>,
    net: NetClient,
    tx: mpsc::Sender<AppEvent>,
) -> PluginResult<(std::path::PathBuf, u64, Vec<String>)> {
    let mut result = dispatcher.extract(url).await?;
    let mut warnings = std::mem::take(&mut result.warnings);

    let video_pref = if settings.weak_pc {
        VideoCodecPref::AvoidAv1
    } else {
        VideoCodecPref::Auto
    };
    let audio_pref = AudioCodecPref::Auto;

    let selected = match FormatPreset::parse(&spec.selector) {
        Ok(preset) => {
            match select_formats_with_prefs(
                &result.item.formats,
                preset.clone(),
                settings.audio_lang.as_deref(),
                audio_pref,
                video_pref,
            ) {
                Ok(sel) => sel,
                Err(_) => {
                    let _ = dispatcher.probe_secondary_formats(&mut result).await;
                    select_formats_with_prefs(
                        &result.item.formats,
                        preset,
                        settings.audio_lang.as_deref(),
                        audio_pref,
                        video_pref,
                    )?
                }
            }
        }
        Err(_) => {
            let expr_sel = select_with_expression(
                &result.item.formats,
                &spec.selector,
                None,
                result.item.duration_secs.map(|d| d as f64),
            )
            .map_err(|err| PluginError::Unavailable {
                reason: err.to_string(),
            })?;
            match expr_sel {
                FormatSelection::Single(fmt) => {
                    if fmt.is_audio_only() {
                        SelectedStream::AudioOnly(*fmt)
                    } else {
                        SelectedStream::Progressive(*fmt)
                    }
                }
                FormatSelection::Merge { video, audio } => {
                    SelectedStream::VideoAndAudio { video, audio }
                }
                FormatSelection::Multiple(list) => {
                    let first =
                        list.into_iter()
                            .next()
                            .ok_or_else(|| PluginError::Unavailable {
                                reason: format!("selector '{}' matched no formats", spec.selector),
                            })?;
                    if first.is_audio_only() {
                        SelectedStream::AudioOnly(first)
                    } else {
                        SelectedStream::Progressive(first)
                    }
                }
            }
        }
    };

    let options = DownloadOptions {
        concurrency: settings.concurrency,
        chunk_size_bytes: if settings.weak_pc {
            512 * 1024
        } else {
            1024 * 1024
        },
        ffmpeg_bin: "ffmpeg".to_string(),
        resume: true,
        subtitle_sleep_ms: 400,
        rate_limit_bps: settings.rate_limit_bps,
        live_poll_interval_ms: None,
        live_max_duration_secs: None,
        live_stall_timeout_secs: Some(120),
    };
    let downloader = Downloader::new(net, options);

    let base_name = format!("{} [{}]", result.item.title, result.item.id);
    if settings.write_subs || settings.write_auto_subs {
        match downloader
            .download_subtitles_with_warnings(
                &result.item.subtitles,
                &settings.output_dir,
                &base_name,
                settings.write_subs,
                settings.write_auto_subs,
                &settings.sub_langs,
                &settings.sub_format,
            )
            .await
        {
            Ok(sub_res) => warnings.extend(sub_res.warnings),
            Err(err) => warnings.push(format!("subtitle download failed: {err}")),
        }
    }

    let (prog_tx, mut prog_rx) = mpsc::channel::<DownloadProgress>(64);
    let forward_tx = tx.clone();
    let forwarder = tokio::spawn(async move {
        while let Some(progress) = prog_rx.recv().await {
            let _ = forward_tx
                .send(AppEvent::DownloadProgress { queue_id, progress })
                .await;
        }
    });

    let extras = MuxExtras {
        merge_format: settings.merge_format,
        audio_codec: settings.audio_codec,
        ..MuxExtras::default()
    };
    let refresher: Arc<dyn UrlRefresher> = Arc::new(DispatcherUrlRefresher {
        dispatcher,
        url: url.to_string(),
    });
    let path = downloader
        .download_selected_with_refresher(
            &selected,
            &settings.output_dir,
            &base_name,
            &extras,
            result.item.duration_secs,
            Some(&refresher),
            Some(prog_tx),
        )
        .await?;
    let _ = forwarder.await;
    let bytes = tokio::fs::metadata(&path)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    Ok((path, bytes, warnings))
}
