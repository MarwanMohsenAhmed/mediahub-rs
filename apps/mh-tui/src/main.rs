//! MediaHub-RS interactive Terminal UI (`mh-tui`) built on `ratatui` + `crossterm`.

mod app;
mod bidi;
mod event;
mod theme;
mod thumbs;
mod ui;
mod worker;

use std::collections::HashMap;
use std::io::{self, Stdout, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use futures_util::StreamExt;
use mh_cache::DiskCache;
use mh_core::{Dispatcher, PluginRegistry};
use mh_net::{load_browser_cookies, CookieJar, NetClient, NetConfig, NetHost};
use mh_plugin_youtube::clients::{ClientMatrix, LocaleConfig};
use mh_plugin_youtube::po_token::build_po_token_provider;
use mh_plugin_youtube::YouTubePlugin;
use mh_types::{MediaCardKind, PluginError, PluginResult};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::sync::{mpsc, Notify};

use app::{
    classify_input, rect_contains, AppState, DownloadSpec, FeedMode, InputIntent, InputMode, Modal,
    MouseAction, Tab,
};
use event::AppEvent;
use theme::Theme;

#[derive(Debug, Parser)]
#[command(
    name = "mh-tui",
    version,
    about = "Interactive terminal UI for MediaHub-RS (search, browse, inspect, download queue)"
)]
struct Cli {
    /// Default download output directory.
    #[arg(short, long, default_value = ".")]
    output: PathBuf,

    /// Optional Netscape cookies.txt file.
    #[arg(long)]
    cookies: Option<PathBuf>,

    /// Import cookies from a browser profile (chrome, edge, brave, firefox[:profile]).
    #[arg(long)]
    cookies_from_browser: Option<String>,

    /// Optional HTTP/HTTPS proxy URL.
    #[arg(long)]
    proxy: Option<String>,

    /// Enable weak-PC mode (caps concurrency, avoids AV1).
    #[arg(long)]
    weak_pc: bool,

    /// Chunk concurrency default (1..=16).
    #[arg(short = 'j', long, default_value_t = 4)]
    concurrency: usize,

    /// Use plain ASCII borders and glyphs (useful on basic terminals / Termux).
    #[arg(long)]
    ascii: bool,

    /// Skip the animated launch splash intro.
    #[arg(long)]
    no_intro: bool,

    /// Custom disk cache directory.
    #[arg(long)]
    cache_dir: Option<PathBuf>,

    /// YouTube interface language (`hl`), e.g. `en`, `ar`.
    #[arg(long, default_value = "en")]
    hl: String,

    /// Optional YouTube region code (`gl`), e.g. `EG`, `US`.
    #[arg(long)]
    gl: Option<String>,

    /// Optional static PO token override.
    #[arg(long)]
    po_token: Option<String>,

    /// Optional bgutil-compatible HTTP PO-token provider URL.
    #[arg(long)]
    po_token_url: Option<String>,
}

/// RAII guard restoring raw mode, mouse capture, and alternate screen on exit or panic.
struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(
            stdout,
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        )?;
        let backend = CrosstermBackend::new(stdout);
        let terminal = Terminal::new(backend)?;
        Ok(Self { terminal })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(
            self.terminal.backend_mut(),
            LeaveAlternateScreen,
            DisableMouseCapture,
            DisableBracketedPaste
        );
        let _ = self.terminal.show_cursor();
    }
}

fn default_cache_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("mediahub-rs");
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let trimmed = local.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("mediahub-rs").join("cache");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join(".cache").join("mediahub-rs");
        }
    }
    PathBuf::from(".mediahub-cache")
}

async fn load_cookies(cli: &Cli) -> PluginResult<CookieJar> {
    if let Some(spec) = cli.cookies_from_browser.clone() {
        return tokio::task::spawn_blocking(move || load_browser_cookies(&spec))
            .await
            .map_err(|err| PluginError::Other(format!("browser cookie task failed: {err}")))?;
    }
    if let Some(path) = cli.cookies.clone() {
        return tokio::task::spawn_blocking(move || CookieJar::from_netscape_file(&path))
            .await
            .map_err(|err| PluginError::Other(format!("cookie file task failed: {err}")))?;
    }
    Ok(CookieJar::empty())
}

fn build_runtime(
    cache_dir: &Path,
    cookies: CookieJar,
    cli: &Cli,
) -> PluginResult<(Arc<Dispatcher>, NetClient)> {
    let cache = Arc::new(DiskCache::new(cache_dir.to_path_buf())?);
    let net_config = NetConfig {
        cookies,
        proxy: cli.proxy.clone(),
        ..NetConfig::default()
    };
    let net = NetClient::new(net_config)?;
    let host = Arc::new(NetHost::new(net.clone(), Some(cache)));
    let (matrix, _) = ClientMatrix::load_from_cache_or_builtin(cache_dir);
    let po_provider = build_po_token_provider(cli.po_token.as_deref(), cli.po_token_url.as_deref());
    let locale = LocaleConfig {
        hl: cli.hl.clone(),
        gl: cli.gl.clone(),
    };
    let mut registry = PluginRegistry::new();
    registry.register(Arc::new(YouTubePlugin::with_full_config(
        po_provider,
        locale,
        Arc::new(matrix),
    )));
    Ok((Arc::new(Dispatcher::new(registry, host)), net))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let cache_dir = cli.cache_dir.clone().unwrap_or_else(default_cache_dir);
    let cookies = load_cookies(&cli).await?;
    let (dispatcher, net) = build_runtime(&cache_dir, cookies, &cli)?;

    // Ensure panics restore the terminal cleanly before printing backtrace.
    let orig_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(
            io::stdout(),
            LeaveAlternateScreen,
            DisableMouseCapture,
            DisableBracketedPaste
        );
        orig_hook(info);
    }));

    let mut guard = TerminalGuard::enter()?;
    let theme = Theme::new(cli.ascii);
    let mut state = AppState::new(cli.output.clone(), cli.weak_pc, cli.concurrency);
    if !cli.no_intro {
        state.intro_ticks_left = ui::intro::INTRO_TOTAL_TICKS;
    }
    let (tx, mut rx) = mpsc::channel::<AppEvent>(256);
    let mut cancel_tokens: HashMap<u64, Arc<Notify>> = HashMap::new();
    let mut term_events = EventStream::new();
    let mut ticker = tokio::time::interval(Duration::from_millis(80));
    let mut sixel = SixelPresenter::new();
    let mut prev_tab = state.tab;

    loop {
        if !cli.ascii && state.settings.thumb_mode != thumbs::ThumbMode::Off {
            maybe_prefetch_active_thumb(&mut state, &net, &tx);
        }
        let had_sixel = sixel.last.is_some();
        let wants_sixel = state.intro_ticks_left == 0
            && state.modal.is_none()
            && state.settings.thumb_mode.uses_sixel(cli.ascii);
        if had_sixel && (!wants_sixel || state.tab != prev_tab) {
            guard.terminal.clear()?;
            sixel.last = None;
        }
        prev_tab = state.tab;
        guard.terminal.draw(|frame| {
            ui::draw(frame, &mut state, &theme);
        })?;
        if let Err(err) = sixel.sync(&state, &theme) {
            tracing::debug!(error = %err, "sixel render skipped");
        }

        if state.should_quit {
            break;
        }

        tokio::select! {
            _ = ticker.tick() => {
                state.on_tick();
            }
            Some(evt) = rx.recv() => {
                handle_app_event(&mut state, &dispatcher, &net, &tx, &mut cancel_tokens, evt);
            }
            maybe_term = term_events.next() => {
                if let Some(Ok(ev)) = maybe_term {
                    match ev {
                        Event::Key(key) if key.kind == KeyEventKind::Press => {
                            handle_key(&mut state, &dispatcher, &net, &tx, &mut cancel_tokens, key);
                        }
                        Event::Mouse(mouse) => {
                            handle_mouse(&mut state, &dispatcher, &net, &tx, &mut cancel_tokens, mouse);
                        }
                        Event::Paste(text) => {
                            if state.modal.is_none() {
                                match state.tab {
                                    Tab::Search => {
                                        state.input_mode = InputMode::Editing;
                                        state.search.insert_str(&text);
                                    }
                                    Tab::Settings if state.input_mode == InputMode::Editing => {
                                        state.settings.edit_buffer.push_str(
                                            &text
                                                .chars()
                                                .filter(|c| *c != '\n' && *c != '\r')
                                                .collect::<String>(),
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Event::Resize(_, _) => {
                            sixel.refresh_cell_size();
                            sixel.last = None;
                            guard.terminal.clear()?;
                        }
                        _ => {}
                    }
                } else {
                    break;
                }
            }
        }
    }

    for token in cancel_tokens.values() {
        token.notify_waiters();
    }
    Ok(())
}

struct SixelPresenter {
    last: Option<(String, ratatui::layout::Rect)>,
    cache: HashMap<(String, u32, u32), String>,
    cell_px: (u32, u32),
}

impl SixelPresenter {
    fn new() -> Self {
        Self {
            last: None,
            cache: HashMap::new(),
            cell_px: thumbs::query_cell_pixels(),
        }
    }

    fn refresh_cell_size(&mut self) {
        self.cell_px = thumbs::query_cell_pixels();
    }

    fn sync(&mut self, state: &AppState, theme: &Theme) -> io::Result<()> {
        let Some((rect, url)) = state.regions.thumb_slot.clone() else {
            if let Some((_, old_rect)) = self.last.take() {
                erase_rect_cells(old_rect, theme)?;
            }
            return Ok(());
        };
        if self
            .last
            .as_ref()
            .is_some_and(|(prev_url, prev_rect)| prev_url == &url && *prev_rect == rect)
        {
            return Ok(());
        }
        if let Some((_, old_rect)) = self.last.take() {
            erase_rect_cells(old_rect, theme)?;
        }
        let Some(Some(thumb)) = state.thumbs.get(&url) else {
            return Ok(());
        };
        let px_w = (rect.width as u32).saturating_mul(self.cell_px.0);
        let px_h = (rect.height as u32).saturating_mul(self.cell_px.1);
        let key = (url.clone(), px_w, px_h);
        let encoded = if let Some(hit) = self.cache.get(&key) {
            hit.clone()
        } else {
            let Some(data) = thumb.render_sixel(px_w, px_h) else {
                return Ok(());
            };
            if self.cache.len() >= 32 {
                self.cache.clear();
            }
            self.cache.insert(key, data.clone());
            data
        };
        let mut stdout = io::stdout();
        // Save cursor, jump to thumbnail slot top-left (1-based), emit Sixel, restore cursor.
        write!(
            stdout,
            "\x1b7\x1b[{};{}H{}\x1b8",
            rect.y + 1,
            rect.x + 1,
            encoded
        )?;
        stdout.flush()?;
        self.last = Some((url, rect));
        Ok(())
    }
}

fn erase_rect_cells(rect: ratatui::layout::Rect, theme: &Theme) -> io::Result<()> {
    let mut stdout = io::stdout();
    let spaces = " ".repeat(rect.width as usize);
    let bg_seq = match theme.bg_panel {
        ratatui::style::Color::Rgb(r, g, b) => format!("\x1b[48;2;{r};{g};{b}m"),
        _ => "\x1b[0m".to_string(),
    };
    write!(stdout, "\x1b7{bg_seq}")?;
    for row in rect.y..rect.bottom() {
        write!(stdout, "\x1b[{};{}H{spaces}", row + 1, rect.x + 1)?;
    }
    write!(stdout, "\x1b[0m\x1b8")?;
    stdout.flush()
}

fn maybe_prefetch_active_thumb(state: &mut AppState, net: &NetClient, tx: &mpsc::Sender<AppEvent>) {
    let url = match state.tab {
        Tab::Search if state.show_search_preview => state
            .search
            .selected_card()
            .and_then(|c| thumbs::pick_thumbnail_url(&c.thumbnails))
            .map(str::to_string),
        Tab::Info => state
            .info
            .result
            .as_ref()
            .and_then(|r| thumbs::pick_thumbnail_url(&r.item.thumbnails))
            .map(str::to_string),
        _ => None,
    };
    let Some(url) = url else {
        return;
    };
    if state.thumbs.needs_fetch(&url) {
        state.thumbs.mark_in_flight(url.clone());
        worker::spawn_fetch_thumbnail(net.clone(), url, tx.clone());
    }
}

fn pump_queue(
    state: &mut AppState,
    dispatcher: &Arc<Dispatcher>,
    net: &NetClient,
    tx: &mpsc::Sender<AppEvent>,
    cancel_tokens: &mut HashMap<u64, Arc<Notify>>,
) {
    let limit = state.exec_mode.max_concurrent();
    while state.active_download_count() < limit {
        let next = state
            .queue
            .iter_mut()
            .find(|q| q.status == app::QueueStatus::Queued)
            .map(|q| {
                q.status = app::QueueStatus::Extracting;
                (
                    q.id,
                    q.url.clone(),
                    q.spec.clone(),
                    q.snapshot_settings.clone(),
                )
            });
        let Some((queue_id, url, spec, settings)) = next else {
            break;
        };
        let cancel = Arc::new(Notify::new());
        cancel_tokens.insert(queue_id, Arc::clone(&cancel));
        worker::spawn_download(
            worker::DownloadJob {
                queue_id,
                url,
                spec,
                settings,
                cancel,
            },
            Arc::clone(dispatcher),
            net.clone(),
            tx.clone(),
        );
    }
}

fn handle_app_event(
    state: &mut AppState,
    dispatcher: &Arc<Dispatcher>,
    net: &NetClient,
    tx: &mpsc::Sender<AppEvent>,
    cancel_tokens: &mut HashMap<u64, Arc<Notify>>,
    evt: AppEvent,
) {
    match evt {
        AppEvent::ThumbLoaded { url, thumb } => {
            state.thumbs.insert(url, thumb);
        }
        AppEvent::SearchDone {
            query,
            append,
            page,
        } => {
            state.apply_search_page(query.clone(), append, page);
            if state.search.raw_results.len() < state.search.fetch_target {
                if let Some(cont) = state.search.continuation.clone() {
                    state.search.loading = true;
                    let opts = worker::build_search_options(
                        state.search.sort.as_option(),
                        state.search.upload_date.as_option(),
                        state.search.kind.as_option(),
                        state.search.duration.as_option(),
                        Some(cont),
                    );
                    worker::spawn_search(Arc::clone(dispatcher), tx.clone(), query, opts, true);
                }
            }
        }
        AppEvent::BrowseDone {
            target,
            append,
            page,
        } => {
            state.apply_browse_page(target, append, page);
        }
        AppEvent::InfoDone { result } => {
            state.apply_info(*result);
        }
        AppEvent::TaskError { title, message } => {
            state.search.loading = false;
            state.info.loading = false;
            state.modal = Some(Modal::Error { title, message });
        }
        AppEvent::DownloadExtracting { queue_id } => {
            state.apply_download_extracting(queue_id);
        }
        AppEvent::DownloadProgress { queue_id, progress } => {
            state.apply_progress(queue_id, progress);
        }
        AppEvent::DownloadDone {
            queue_id,
            path,
            bytes,
            warnings,
        } => {
            cancel_tokens.remove(&queue_id);
            state.apply_download_done(queue_id, path, bytes, warnings);
            pump_queue(state, dispatcher, net, tx, cancel_tokens);
        }
        AppEvent::DownloadFailed { queue_id, message } => {
            cancel_tokens.remove(&queue_id);
            state.apply_download_failed(queue_id, message);
            pump_queue(state, dispatcher, net, tx, cancel_tokens);
        }
        AppEvent::DownloadCancelled { queue_id } => {
            cancel_tokens.remove(&queue_id);
            state.apply_download_cancelled(queue_id);
            pump_queue(state, dispatcher, net, tx, cancel_tokens);
        }
    }
}

fn submit_input(state: &mut AppState, dispatcher: &Arc<Dispatcher>, tx: &mpsc::Sender<AppEvent>) {
    let Some(intent) = classify_input(&state.search.input) else {
        return;
    };
    state.input_mode = InputMode::Normal;
    match intent {
        InputIntent::Search(query) => {
            state.search.loading = true;
            state.search.mode = FeedMode::Search;
            state.search.fetch_target = state.settings.initial_search_limit;
            let opts = worker::build_search_options(
                state.search.sort.as_option(),
                state.search.upload_date.as_option(),
                state.search.kind.as_option(),
                state.search.duration.as_option(),
                None,
            );
            worker::spawn_search(Arc::clone(dispatcher), tx.clone(), query, opts, false);
        }
        InputIntent::Browse(target) => {
            state.search.loading = true;
            state.search.mode = FeedMode::Browse;
            worker::spawn_browse(Arc::clone(dispatcher), tx.clone(), target, None, false);
        }
        InputIntent::ExtractVideo(target) => {
            state.info.loading = true;
            state.tab = Tab::Info;
            worker::spawn_extract(Arc::clone(dispatcher), tx.clone(), target);
        }
    }
}

struct EnqueueRequest {
    media_id: String,
    title: String,
    url: String,
    spec: DownloadSpec,
}

fn enqueue_and_spawn(
    state: &mut AppState,
    dispatcher: &Arc<Dispatcher>,
    net: &NetClient,
    tx: &mpsc::Sender<AppEvent>,
    cancel_tokens: &mut HashMap<u64, Arc<Notify>>,
    req: EnqueueRequest,
) {
    let item = state.enqueue(req.media_id, req.title, req.url.clone(), req.spec.clone());
    let cancel = Arc::new(Notify::new());
    cancel_tokens.insert(item.id, Arc::clone(&cancel));
    worker::spawn_download(
        worker::DownloadJob {
            queue_id: item.id,
            url: req.url,
            spec: req.spec,
            settings: item.snapshot_settings,
            cancel,
        },
        Arc::clone(dispatcher),
        net.clone(),
        tx.clone(),
    );
}

fn open_selected_search_card(
    state: &mut AppState,
    dispatcher: &Arc<Dispatcher>,
    tx: &mpsc::Sender<AppEvent>,
) {
    if let Some(card) = state.search.selected_card().cloned() {
        if AppState::is_downloadable_card(&card) {
            state.info.loading = true;
            state.tab = Tab::Info;
            worker::spawn_extract(Arc::clone(dispatcher), tx.clone(), card.url);
        } else if matches!(card.kind, MediaCardKind::Channel | MediaCardKind::Playlist) {
            state.search.loading = true;
            state.search.mode = FeedMode::Browse;
            worker::spawn_browse(Arc::clone(dispatcher), tx.clone(), card.url, None, false);
        }
    }
}

fn queue_search_targets(
    state: &mut AppState,
    dispatcher: &Arc<Dispatcher>,
    net: &NetClient,
    tx: &mpsc::Sender<AppEvent>,
    cancel_tokens: &mut HashMap<u64, Arc<Notify>>,
) {
    let targets: Vec<_> = if !state.search.multi_selected.is_empty() {
        state
            .search
            .multi_selected
            .iter()
            .filter_map(|&idx| state.search.results.get(idx).cloned())
            .filter(AppState::is_downloadable_card)
            .collect()
    } else {
        state
            .search
            .selected_card()
            .cloned()
            .filter(AppState::is_downloadable_card)
            .into_iter()
            .collect()
    };
    if targets.is_empty() {
        state.set_toast("Select a video/live item to queue");
    } else {
        state.search.multi_selected.clear();
        for card in targets {
            enqueue_and_spawn(
                state,
                dispatcher,
                net,
                tx,
                cancel_tokens,
                EnqueueRequest {
                    media_id: card.id,
                    title: card.title,
                    url: card.url,
                    spec: DownloadSpec {
                        selector: "best".to_string(),
                        label: "best".to_string(),
                    },
                },
            );
        }
    }
}

fn load_next_search_page(
    state: &mut AppState,
    dispatcher: &Arc<Dispatcher>,
    tx: &mpsc::Sender<AppEvent>,
) {
    if let (Some(target), Some(cont)) = (
        state.search.active_target.clone(),
        state.search.continuation.clone(),
    ) {
        if !state.search.loading {
            state.search.loading = true;
            match state.search.mode {
                FeedMode::Search => {
                    let opts = worker::build_search_options(
                        state.search.sort.as_option(),
                        state.search.upload_date.as_option(),
                        state.search.kind.as_option(),
                        state.search.duration.as_option(),
                        Some(cont),
                    );
                    worker::spawn_search(Arc::clone(dispatcher), tx.clone(), target, opts, true);
                }
                FeedMode::Browse => {
                    worker::spawn_browse(
                        Arc::clone(dispatcher),
                        tx.clone(),
                        target,
                        Some(cont),
                        true,
                    );
                }
            }
        }
    }
}

fn enqueue_info_preset(
    state: &mut AppState,
    dispatcher: &Arc<Dispatcher>,
    net: &NetClient,
    tx: &mpsc::Sender<AppEvent>,
    cancel_tokens: &mut HashMap<u64, Arc<Notify>>,
    preset: &str,
) {
    if let Some(res) = state.info.result.as_ref() {
        let spec = match preset {
            "best" | "720p" | "360p" | "audio" => DownloadSpec {
                selector: preset.to_string(),
                label: preset.to_string(),
            },
            _ => state.selected_download_spec(),
        };
        let (id, title, url) = (
            res.item.id.clone(),
            res.item.title.clone(),
            res.item.url.clone(),
        );
        enqueue_and_spawn(
            state,
            dispatcher,
            net,
            tx,
            cancel_tokens,
            EnqueueRequest {
                media_id: id,
                title,
                url,
                spec,
            },
        );
    }
}

fn cancel_or_remove_selected_queue_item(
    state: &mut AppState,
    cancel_tokens: &mut HashMap<u64, Arc<Notify>>,
) {
    if let Some(item) = state.queue.get(state.queue_selected) {
        let id = item.id;
        if let Some(token) = cancel_tokens.remove(&id) {
            token.notify_waiters();
        } else if item.status.is_finished() {
            state.queue.remove(state.queue_selected);
            if state.queue_selected >= state.queue.len() {
                state.queue_selected = state.queue.len().saturating_sub(1);
            }
        } else {
            state.apply_download_cancelled(id);
        }
    }
}

fn retry_selected_queue_item(
    state: &mut AppState,
    dispatcher: &Arc<Dispatcher>,
    net: &NetClient,
    tx: &mpsc::Sender<AppEvent>,
    cancel_tokens: &mut HashMap<u64, Arc<Notify>>,
) {
    let retry_data = state
        .queue
        .get(state.queue_selected)
        .filter(|i| {
            matches!(
                i.status,
                app::QueueStatus::Failed | app::QueueStatus::Cancelled
            )
        })
        .map(|i| {
            (
                i.media_id.clone(),
                i.title.clone(),
                i.url.clone(),
                i.spec.clone(),
            )
        });
    if let Some((media_id, title, url, spec)) = retry_data {
        enqueue_and_spawn(
            state,
            dispatcher,
            net,
            tx,
            cancel_tokens,
            EnqueueRequest {
                media_id,
                title,
                url,
                spec,
            },
        );
    }
}

fn add_search_selection_to_sq(state: &mut AppState) {
    let targets: Vec<_> = if !state.search.multi_selected.is_empty() {
        state
            .search
            .multi_selected
            .iter()
            .filter_map(|&idx| state.search.results.get(idx).cloned())
            .filter(AppState::is_downloadable_card)
            .collect()
    } else {
        state
            .search
            .selected_card()
            .cloned()
            .filter(AppState::is_downloadable_card)
            .into_iter()
            .collect()
    };
    if targets.is_empty() {
        state.set_toast("Select a video/live item to add to SQ");
        return;
    }
    let count = targets.len();
    state.search.multi_selected.clear();
    for card in targets {
        state.add_to_sq(
            card.id,
            card.title,
            card.url,
            card.duration_text,
            card.view_count_text,
            DownloadSpec {
                selector: "best".to_string(),
                label: "best".to_string(),
            },
        );
    }
    state.set_toast(format!(
        "Added {count} video(s) to SQ (total: {} staged)",
        state.sq.len()
    ));
}

fn add_info_selection_to_sq(state: &mut AppState, preset: &str) {
    let Some(res) = state.info.result.as_ref() else {
        return;
    };
    let spec = match preset {
        "best" | "1080p" | "720p" | "360p" | "audio" => DownloadSpec {
            selector: preset.to_string(),
            label: preset.to_string(),
        },
        _ => state.selected_download_spec(),
    };
    let (id, title, url, dur, views) = (
        res.item.id.clone(),
        res.item.title.clone(),
        res.item.url.clone(),
        res.item.duration_secs.map(app::format_duration),
        res.item.view_count.map(app::format_compact_count),
    );
    state.add_to_sq(id, title, url, dur, views, spec);
}

fn start_sq_queue(
    state: &mut AppState,
    dispatcher: &Arc<Dispatcher>,
    net: &NetClient,
    tx: &mpsc::Sender<AppEvent>,
    cancel_tokens: &mut HashMap<u64, Arc<Notify>>,
) {
    if state.drain_sq_to_queue() > 0 {
        state.tab = Tab::Queue;
        pump_queue(state, dispatcher, net, tx, cancel_tokens);
    } else {
        state.set_toast("SQ is empty — add videos from Search first");
    }
}

fn rerun_active_search(
    state: &mut AppState,
    dispatcher: &Arc<Dispatcher>,
    tx: &mpsc::Sender<AppEvent>,
) {
    if state.search.mode != FeedMode::Search || state.search.loading {
        return;
    }
    let Some(query) = state.search.active_target.clone() else {
        return;
    };
    state.search.loading = true;
    state.search.fetch_target = state.settings.initial_search_limit;
    let opts = worker::build_search_options(
        state.search.sort.as_option(),
        state.search.upload_date.as_option(),
        state.search.kind.as_option(),
        state.search.duration.as_option(),
        None,
    );
    worker::spawn_search(Arc::clone(dispatcher), tx.clone(), query, opts, false);
}

fn dispatch_mouse_action(
    state: &mut AppState,
    dispatcher: &Arc<Dispatcher>,
    net: &NetClient,
    tx: &mpsc::Sender<AppEvent>,
    cancel_tokens: &mut HashMap<u64, Arc<Notify>>,
    action: MouseAction,
) {
    match action {
        MouseAction::SwitchTab(tab) => {
            state.tab = tab;
            state.input_mode = InputMode::Normal;
        }
        MouseAction::FocusSearchInput => {
            state.tab = Tab::Search;
            state.input_mode = InputMode::Editing;
        }
        MouseAction::SubmitSearch => {
            submit_input(state, dispatcher, tx);
        }
        MouseAction::ClearSearchInput => {
            if state.search.clear_input() {
                state.set_toast("Cleared search box (Ctrl-Z / Undo to restore)");
            }
            state.input_mode = InputMode::Editing;
        }
        MouseAction::UndoSearchInput => {
            if state.search.undo_input() {
                state.set_toast("Undid search input edit");
            }
        }
        MouseAction::RedoSearchInput => {
            if state.search.redo_input() {
                state.set_toast("Redid search input edit");
            }
        }
        MouseAction::SearchBack => {
            if state.search.go_back() {
                state.set_toast("Back to previous results");
            } else {
                state.set_toast("No previous search history");
            }
            state.input_mode = InputMode::Normal;
        }
        MouseAction::SearchForward => {
            if state.search.go_forward() {
                state.set_toast("Forward to next results");
            }
            state.input_mode = InputMode::Normal;
        }
        MouseAction::CycleSearchSort => {
            state.search.sort = state.search.sort.cycle();
            state.search.apply_sort();
            state.input_mode = InputMode::Normal;
            state.set_toast(format!(
                "Sorted {} result(s) by {}",
                state.search.results.len(),
                state.search.sort.label()
            ));
        }
        MouseAction::CycleSearchUploadDate => {
            state.search.upload_date = state.search.upload_date.cycle();
            state.input_mode = InputMode::Normal;
            rerun_active_search(state, dispatcher, tx);
        }
        MouseAction::CycleSearchKind => {
            state.search.kind = state.search.kind.cycle();
            state.input_mode = InputMode::Normal;
            rerun_active_search(state, dispatcher, tx);
        }
        MouseAction::CycleSearchDuration => {
            state.search.duration = state.search.duration.cycle();
            state.input_mode = InputMode::Normal;
            rerun_active_search(state, dispatcher, tx);
        }
        MouseAction::ResetSearchFilters => {
            if state.search.reset_filters() {
                state.set_toast("Filters reset");
                rerun_active_search(state, dispatcher, tx);
            }
            state.input_mode = InputMode::Normal;
        }
        MouseAction::ToggleSearchPreview => {
            state.show_search_preview = !state.show_search_preview;
        }
        MouseAction::SelectAllSearchResults => {
            let n = state.search.toggle_select_all_downloadable();
            state.set_toast(if n > 0 {
                format!("Marked {n} video(s) — click [+SQ] or press Shift-D")
            } else {
                "Unmarked all results".to_string()
            });
        }
        MouseAction::LoadMoreResults => load_next_search_page(state, dispatcher, tx),
        MouseAction::AddSearchToSq => add_search_selection_to_sq(state),
        MouseAction::QueueSearchSelection => {
            queue_search_targets(state, dispatcher, net, tx, cancel_tokens);
        }
        MouseAction::ClearSearchMarks => {
            state.search.multi_selected.clear();
            state.set_toast("Cleared search selection");
        }
        MouseAction::BackToSearch => {
            state.tab = Tab::Search;
            state.input_mode = InputMode::Normal;
        }
        MouseAction::AddInfoToSq(preset) => add_info_selection_to_sq(state, preset),
        MouseAction::EnqueuePreset(preset) => {
            enqueue_info_preset(state, dispatcher, net, tx, cancel_tokens, preset);
        }
        MouseAction::SqAddFormat(preset) => {
            state.add_format_to_selected_sq(DownloadSpec {
                selector: preset.to_string(),
                label: preset.to_string(),
            });
        }
        MouseAction::SqRemoveLastFormat => state.remove_last_format_selected_sq(),
        MouseAction::SqApplyAll(preset) => state.apply_preset_to_all_sq(preset),
        MouseAction::SqToggleSubs => state.toggle_subs_selected_sq(),
        MouseAction::SqMoveUp => state.reorder_selected_sq(-1),
        MouseAction::SqMoveDown => state.reorder_selected_sq(1),
        MouseAction::SqInspectSelected => {
            if let Some(item) = state.sq.get(state.sq_selected).cloned() {
                state.info.loading = true;
                state.tab = Tab::Info;
                worker::spawn_extract(Arc::clone(dispatcher), tx.clone(), item.url);
            }
        }
        MouseAction::SqRemoveSelected => state.remove_selected_sq(),
        MouseAction::SqClear => state.clear_sq(),
        MouseAction::SqCycleMode => {
            state.exec_mode = state.exec_mode.cycle();
            state.set_toast(format!("Queue mode: {}", state.exec_mode.label()));
        }
        MouseAction::SqStartQueue => {
            start_sq_queue(state, dispatcher, net, tx, cancel_tokens);
        }
        MouseAction::QueueRetrySelected => {
            retry_selected_queue_item(state, dispatcher, net, tx, cancel_tokens);
        }
        MouseAction::QueueCancelOrRemoveSelected => {
            cancel_or_remove_selected_queue_item(state, cancel_tokens);
        }
        MouseAction::QueueClearFinished => state.clear_finished_queue(),
        MouseAction::ToggleHelp => {
            state.modal = Some(Modal::Help);
        }
        MouseAction::Quit => {
            state.should_quit = true;
        }
    }
}

fn handle_key(
    state: &mut AppState,
    dispatcher: &Arc<Dispatcher>,
    net: &NetClient,
    tx: &mpsc::Sender<AppEvent>,
    cancel_tokens: &mut HashMap<u64, Arc<Notify>>,
    key: KeyEvent,
) {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        state.should_quit = true;
        return;
    }

    if state.intro_ticks_left > 0 {
        state.intro_ticks_left = 0;
        return;
    }

    if state.modal.is_some() {
        if matches!(
            key.code,
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?') | KeyCode::Char('q')
        ) {
            state.modal = None;
        }
        return;
    }

    if state.input_mode == InputMode::Editing {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match state.tab {
            Tab::Search => match key.code {
                KeyCode::Esc => state.input_mode = InputMode::Normal,
                KeyCode::Tab => {
                    state.input_mode = InputMode::Normal;
                    state.tab = state.tab.next();
                }
                KeyCode::Enter => submit_input(state, dispatcher, tx),
                KeyCode::Char('z') if ctrl => {
                    if state.search.undo_input() {
                        state.set_toast("Undid search input edit");
                    }
                }
                KeyCode::Char('y') if ctrl => {
                    if state.search.redo_input() {
                        state.set_toast("Redid search input edit");
                    }
                }
                KeyCode::Char('u') if ctrl => {
                    if state.search.clear_input() {
                        state.set_toast("Cleared search box (Ctrl-Z to undo)");
                    }
                }
                KeyCode::Char('w') if ctrl => state.search.delete_prev_word(),
                KeyCode::Left => state.search.move_cursor_left(),
                KeyCode::Right => state.search.move_cursor_right(),
                KeyCode::Home => state.search.move_cursor_home(),
                KeyCode::End => state.search.move_cursor_end(),
                KeyCode::Up => {
                    state.search.history_prev();
                }
                KeyCode::Down => {
                    state.search.history_next();
                }
                KeyCode::Backspace => state.search.backspace(),
                KeyCode::Delete => state.search.delete_char(),
                KeyCode::Char(c) if !ctrl => state.search.insert_char(c),
                _ => {}
            },
            Tab::Settings => match key.code {
                KeyCode::Esc => {
                    state.settings.edit_buffer.clear();
                    state.input_mode = InputMode::Normal;
                }
                KeyCode::Enter => {
                    state.settings.commit_edit_text();
                    state.input_mode = InputMode::Normal;
                }
                KeyCode::Backspace => {
                    state.settings.edit_buffer.pop();
                }
                KeyCode::Char(c) => state.settings.edit_buffer.push(c),
                _ => {}
            },
            _ => state.input_mode = InputMode::Normal,
        }
        return;
    }

    // Global Normal-mode keys.
    match key.code {
        KeyCode::Char('q') => {
            state.should_quit = true;
            return;
        }
        KeyCode::Char('?') => {
            state.modal = Some(Modal::Help);
            return;
        }
        KeyCode::Tab => {
            state.tab = state.tab.next();
            return;
        }
        KeyCode::BackTab => {
            state.tab = state.tab.prev();
            return;
        }
        KeyCode::Char('1') => {
            state.tab = Tab::Search;
            return;
        }
        KeyCode::Char('2') => {
            state.tab = Tab::Info;
            return;
        }
        KeyCode::Char('3') => {
            state.tab = Tab::Sq;
            return;
        }
        KeyCode::Char('4') => {
            state.tab = Tab::Queue;
            return;
        }
        KeyCode::Char('5') => {
            state.tab = Tab::Settings;
            return;
        }
        _ => {}
    }

    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    match state.tab {
        Tab::Search => match key.code {
            KeyCode::Char('/') => state.input_mode = InputMode::Editing,
            KeyCode::Char('z') if ctrl => {
                if state.search.undo_input() {
                    state.set_toast("Undid search input edit");
                }
            }
            KeyCode::Char('y') if ctrl => {
                if state.search.redo_input() {
                    state.set_toast("Redid search input edit");
                }
            }
            KeyCode::Backspace => {
                if state.search.go_back() {
                    state.set_toast("Back to previous results");
                }
            }
            KeyCode::Left if alt => {
                if state.search.go_back() {
                    state.set_toast("Back to previous results");
                }
            }
            KeyCode::Right if alt => {
                if state.search.go_forward() {
                    state.set_toast("Forward to next results");
                }
            }
            KeyCode::Down | KeyCode::Char('j') => state.search.move_selection(1),
            KeyCode::Up | KeyCode::Char('k') => state.search.move_selection(-1),
            KeyCode::Char(' ') => state.search.toggle_multi_select(),
            KeyCode::Char('a') => {
                let n = state.search.toggle_select_all_downloadable();
                state.set_toast(if n > 0 {
                    format!("Marked {n} video(s) — press S/Shift-D to add to SQ")
                } else {
                    "Unmarked all results".to_string()
                });
            }
            KeyCode::Char('s') => {
                state.search.sort = state.search.sort.cycle();
                state.search.apply_sort();
                state.set_toast(format!(
                    "Sorted {} result(s) by {}",
                    state.search.results.len(),
                    state.search.sort.label()
                ));
            }
            KeyCode::Char('u') => {
                state.search.upload_date = state.search.upload_date.cycle();
                rerun_active_search(state, dispatcher, tx);
            }
            KeyCode::Char('t') => {
                state.search.kind = state.search.kind.cycle();
                rerun_active_search(state, dispatcher, tx);
            }
            KeyCode::Char('l') => {
                state.search.duration = state.search.duration.cycle();
                rerun_active_search(state, dispatcher, tx);
            }
            KeyCode::Char('r') => {
                if state.search.reset_filters() {
                    state.set_toast("Filters reset");
                    rerun_active_search(state, dispatcher, tx);
                }
            }
            KeyCode::Char('p') => {
                state.show_search_preview = !state.show_search_preview;
            }
            KeyCode::Char('S') | KeyCode::Char('D') => add_search_selection_to_sq(state),
            KeyCode::Enter => open_selected_search_card(state, dispatcher, tx),
            KeyCode::Char('d') => queue_search_targets(state, dispatcher, net, tx, cancel_tokens),
            KeyCode::Char('n') => load_next_search_page(state, dispatcher, tx),
            _ => {}
        },
        Tab::Info => match key.code {
            KeyCode::Esc | KeyCode::Backspace => state.tab = Tab::Search,
            KeyCode::Left if alt => state.tab = Tab::Search,
            KeyCode::Down | KeyCode::Char('j') => state.info.move_selection(1),
            KeyCode::Up | KeyCode::Char('k') => state.info.move_selection(-1),
            KeyCode::Char(' ') => {
                if let Some(msg) = state.info.toggle_pair_selected() {
                    state.set_toast(msg);
                }
            }
            KeyCode::Char('b') => {
                enqueue_info_preset(state, dispatcher, net, tx, cancel_tokens, "best");
            }
            KeyCode::Char('7') => {
                enqueue_info_preset(state, dispatcher, net, tx, cancel_tokens, "720p");
            }
            KeyCode::Char('3') => {
                enqueue_info_preset(state, dispatcher, net, tx, cancel_tokens, "360p");
            }
            KeyCode::Char('a') => {
                enqueue_info_preset(state, dispatcher, net, tx, cancel_tokens, "audio");
            }
            KeyCode::Char('d') => {
                enqueue_info_preset(state, dispatcher, net, tx, cancel_tokens, "selected");
            }
            KeyCode::Char('S') | KeyCode::Char('D') => add_info_selection_to_sq(state, "selected"),
            _ => {}
        },
        Tab::Sq => match key.code {
            KeyCode::Down | KeyCode::Char('j') => state.move_sq_selection(1),
            KeyCode::Up | KeyCode::Char('k') => state.move_sq_selection(-1),
            KeyCode::Char('J') => state.reorder_selected_sq(1),
            KeyCode::Char('K') => state.reorder_selected_sq(-1),
            KeyCode::Char('+') | KeyCode::Char('=') => {
                state.add_format_to_selected_sq(DownloadSpec {
                    selector: "audio".to_string(),
                    label: "audio".to_string(),
                });
            }
            KeyCode::Char('-') => state.remove_last_format_selected_sq(),
            KeyCode::Char('s') => state.toggle_subs_selected_sq(),
            KeyCode::Char('m') => {
                state.exec_mode = state.exec_mode.cycle();
                state.set_toast(format!("Queue mode: {}", state.exec_mode.label()));
            }
            KeyCode::Char('i') => {
                if let Some(item) = state.sq.get(state.sq_selected).cloned() {
                    state.info.loading = true;
                    state.tab = Tab::Info;
                    worker::spawn_extract(Arc::clone(dispatcher), tx.clone(), item.url);
                }
            }
            KeyCode::Char('x') => state.remove_selected_sq(),
            KeyCode::Char('c') => state.clear_sq(),
            KeyCode::Enter | KeyCode::Char('S') => {
                start_sq_queue(state, dispatcher, net, tx, cancel_tokens);
            }
            _ => {}
        },
        Tab::Queue => match key.code {
            KeyCode::Down | KeyCode::Char('j') => state.move_queue_selection(1),
            KeyCode::Up | KeyCode::Char('k') => state.move_queue_selection(-1),
            KeyCode::Char('c') => state.clear_finished_queue(),
            KeyCode::Char('x') => cancel_or_remove_selected_queue_item(state, cancel_tokens),
            KeyCode::Char('r') => {
                retry_selected_queue_item(state, dispatcher, net, tx, cancel_tokens);
            }
            _ => {}
        },
        Tab::Settings => match key.code {
            KeyCode::Down | KeyCode::Char('j') => state.settings.move_selection(1),
            KeyCode::Up | KeyCode::Char('k') => state.settings.move_selection(-1),
            KeyCode::Left | KeyCode::Char('h') => state.settings.adjust_selected(-1),
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' ') => {
                state.settings.adjust_selected(1);
            }
            KeyCode::Enter => {
                if state.settings.begin_edit_text() {
                    state.input_mode = InputMode::Editing;
                } else {
                    state.settings.adjust_selected(1);
                }
            }
            _ => {}
        },
    }
}

fn list_row_at(state: &AppState, col: u16, row: u16) -> Option<usize> {
    let area = state.regions.list_area?;
    if !rect_contains(area, col, row) {
        return None;
    }
    let row_h = state.regions.list_row_height.max(1);
    Some(state.regions.list_offset + ((row - area.y) / row_h) as usize)
}

fn handle_mouse(
    state: &mut AppState,
    dispatcher: &Arc<Dispatcher>,
    net: &NetClient,
    tx: &mpsc::Sender<AppEvent>,
    cancel_tokens: &mut HashMap<u64, Arc<Notify>>,
    mouse: MouseEvent,
) {
    let (col, row) = (mouse.column, mouse.row);
    if state.intro_ticks_left > 0 {
        if matches!(mouse.kind, MouseEventKind::Down(_)) {
            state.intro_ticks_left = 0;
        }
        return;
    }
    if state.modal.is_some() {
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            && !state
                .regions
                .modal_area
                .is_some_and(|area| rect_contains(area, col, row))
        {
            state.modal = None;
        }
        return;
    }

    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if let Some(action) = state.regions.button_at(col, row) {
                dispatch_mouse_action(state, dispatcher, net, tx, cancel_tokens, action);
                return;
            }
            let Some(area) = state.regions.list_area else {
                if state.input_mode == InputMode::Editing {
                    state.input_mode = InputMode::Normal;
                }
                return;
            };
            let Some(idx) = list_row_at(state, col, row) else {
                if state.input_mode == InputMode::Editing {
                    state.input_mode = InputMode::Normal;
                }
                return;
            };
            let is_double = state.register_list_click(state.tab, idx);
            match state.tab {
                Tab::Search if idx < state.search.results.len() => {
                    state.search.selected = idx;
                    state.input_mode = InputMode::Normal;
                    if col < area.x.saturating_add(6) {
                        state.search.toggle_multi_select();
                    } else if is_double {
                        open_selected_search_card(state, dispatcher, tx);
                    }
                }
                Tab::Info => {
                    if let Some(r) = &state.info.result {
                        if idx < r.item.formats.len() {
                            state.info.selected_format = idx;
                            if col < area.x.saturating_add(6) || is_double {
                                if let Some(msg) = state.info.toggle_pair_selected() {
                                    state.set_toast(msg);
                                }
                            }
                        }
                    }
                }
                Tab::Sq if idx < state.sq.len() => {
                    state.sq_selected = idx;
                    if is_double {
                        if let Some(item) = state.sq.get(idx).cloned() {
                            state.info.loading = true;
                            state.tab = Tab::Info;
                            worker::spawn_extract(Arc::clone(dispatcher), tx.clone(), item.url);
                        }
                    }
                }
                Tab::Queue if idx < state.queue.len() => {
                    state.queue_selected = idx;
                    if is_double {
                        retry_selected_queue_item(state, dispatcher, net, tx, cancel_tokens);
                    }
                }
                Tab::Settings if idx < app::SettingField::ALL.len() => {
                    let was_selected = state.settings.selected == idx;
                    state.settings.selected = idx;
                    if is_double || was_selected {
                        if state.settings.begin_edit_text() {
                            state.input_mode = InputMode::Editing;
                        } else {
                            state.settings.adjust_selected(1);
                        }
                    }
                }
                _ => {}
            }
        }
        MouseEventKind::Down(MouseButton::Right) => {
            let Some(idx) = list_row_at(state, col, row) else {
                return;
            };
            match state.tab {
                Tab::Search if idx < state.search.results.len() => {
                    state.search.selected = idx;
                    state.input_mode = InputMode::Normal;
                    if let Some(card) = state.search.results.get(idx).cloned() {
                        if AppState::is_downloadable_card(&card) {
                            enqueue_and_spawn(
                                state,
                                dispatcher,
                                net,
                                tx,
                                cancel_tokens,
                                EnqueueRequest {
                                    media_id: card.id,
                                    title: card.title,
                                    url: card.url,
                                    spec: DownloadSpec {
                                        selector: "best".to_string(),
                                        label: "best".to_string(),
                                    },
                                },
                            );
                        } else {
                            open_selected_search_card(state, dispatcher, tx);
                        }
                    }
                }
                Tab::Info => {
                    if let Some(r) = &state.info.result {
                        if idx < r.item.formats.len() {
                            state.info.selected_format = idx;
                            if let Some(msg) = state.info.toggle_pair_selected() {
                                state.set_toast(msg);
                            }
                        }
                    }
                }
                Tab::Sq if idx < state.sq.len() => {
                    state.sq_selected = idx;
                    state.remove_selected_sq();
                }
                Tab::Queue if idx < state.queue.len() => {
                    state.queue_selected = idx;
                    cancel_or_remove_selected_queue_item(state, cancel_tokens);
                }
                Tab::Settings if idx < app::SettingField::ALL.len() => {
                    state.settings.selected = idx;
                    state.settings.adjust_selected(-1);
                }
                _ => {}
            }
        }
        MouseEventKind::ScrollDown => match state.tab {
            Tab::Search => state.search.move_selection(1),
            Tab::Info => state.info.move_selection(1),
            Tab::Sq => state.move_sq_selection(1),
            Tab::Queue => state.move_queue_selection(1),
            Tab::Settings => state.settings.move_selection(1),
        },
        MouseEventKind::ScrollUp => match state.tab {
            Tab::Search => state.search.move_selection(-1),
            Tab::Info => state.info.move_selection(-1),
            Tab::Sq => state.move_sq_selection(-1),
            Tab::Queue => state.move_queue_selection(-1),
            Tab::Settings => state.settings.move_selection(-1),
        },
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mh_types::{FeedPage, MediaCard};
    use ratatui::backend::TestBackend;

    #[test]
    fn renders_all_tabs_cleanly_with_test_backend() -> Result<(), Box<dyn std::error::Error>> {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend)?;
        let theme = Theme::new(false);
        let mut state = AppState::new(PathBuf::from("downloads"), false, 4);
        state.apply_search_page(
            "rust".to_string(),
            false,
            FeedPage {
                title: None,
                items: vec![MediaCard {
                    id: "jNQXAC9IVRw".to_string(),
                    plugin_id: "youtube".to_string(),
                    kind: MediaCardKind::Video,
                    url: "https://www.youtube.com/watch?v=jNQXAC9IVRw".to_string(),
                    title: "Me at the zoo".to_string(),
                    subtitle: None,
                    channel_name: Some("jawed".to_string()),
                    duration_text: Some("0:19".to_string()),
                    view_count_text: Some("350M views".to_string()),
                    thumbnails: Vec::new(),
                }],
                continuation: None,
            },
        );
        state.enqueue(
            "jNQXAC9IVRw".to_string(),
            "Me at the zoo".to_string(),
            "https://www.youtube.com/watch?v=jNQXAC9IVRw".to_string(),
            DownloadSpec {
                selector: "best".to_string(),
                label: "best".to_string(),
            },
        );
        for tab in Tab::ALL {
            state.tab = tab;
            terminal.draw(|frame| ui::draw(frame, &mut state, &theme))?;
        }
        let buf = terminal.backend().buffer();
        let text: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("MediaHub"));
        assert!(text.contains("Settings"));
        Ok(())
    }

    #[test]
    fn intro_splash_renders_unicode_and_ascii() -> Result<(), Box<dyn std::error::Error>> {
        for ascii in [false, true] {
            let backend = TestBackend::new(90, 26);
            let mut terminal = Terminal::new(backend)?;
            let theme = Theme::new(ascii);
            let mut state = AppState::new(PathBuf::from("."), ascii, 4);
            state.intro_ticks_left = 10;
            state.tick = 10;
            terminal.draw(|frame| ui::draw(frame, &mut state, &theme))?;
            let text: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect();
            assert!(text.contains("Fast Rust Media Engine"));
            assert!(text.contains("Press any key or click to skip"));
        }
        Ok(())
    }

    #[test]
    fn ascii_theme_renders_help_modal() -> Result<(), Box<dyn std::error::Error>> {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend)?;
        let theme = Theme::new(true);
        let mut state = AppState::new(PathBuf::from("."), true, 2);
        state.modal = Some(Modal::Help);
        terminal.draw(|frame| ui::draw(frame, &mut state, &theme))?;
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("Help & Controls"));
        Ok(())
    }

    #[test]
    fn mouse_hit_regions_and_double_click_work() -> Result<(), Box<dyn std::error::Error>> {
        let backend = TestBackend::new(110, 30);
        let mut terminal = Terminal::new(backend)?;
        let theme = Theme::new(false);
        let mut state = AppState::new(PathBuf::from("downloads"), false, 4);
        state.input_mode = InputMode::Normal;
        state.tab = Tab::Search;
        terminal.draw(|frame| ui::draw(frame, &mut state, &theme))?;
        let actions: Vec<MouseAction> = state.regions.buttons.iter().map(|(_, a)| *a).collect();
        assert!(actions.contains(&MouseAction::SwitchTab(Tab::Sq)));
        assert!(actions.contains(&MouseAction::SwitchTab(Tab::Queue)));
        assert!(actions.contains(&MouseAction::FocusSearchInput));
        assert!(actions.contains(&MouseAction::SubmitSearch));
        assert!(actions.contains(&MouseAction::UndoSearchInput));
        assert!(actions.contains(&MouseAction::RedoSearchInput));
        assert!(actions.contains(&MouseAction::ClearSearchInput));
        assert!(actions.contains(&MouseAction::SearchBack));
        assert!(actions.contains(&MouseAction::CycleSearchSort));
        assert!(actions.contains(&MouseAction::CycleSearchUploadDate));
        assert!(actions.contains(&MouseAction::CycleSearchKind));
        assert!(actions.contains(&MouseAction::CycleSearchDuration));
        assert!(actions.contains(&MouseAction::ToggleHelp));
        assert!(actions.contains(&MouseAction::Quit));

        state.tab = Tab::Sq;
        terminal.draw(|frame| ui::draw(frame, &mut state, &theme))?;
        let sq_actions: Vec<MouseAction> = state.regions.buttons.iter().map(|(_, a)| *a).collect();
        assert!(sq_actions.contains(&MouseAction::SqStartQueue));
        assert!(sq_actions.contains(&MouseAction::SqCycleMode));
        assert!(sq_actions.contains(&MouseAction::SqClear));

        state.enqueue(
            "jNQXAC9IVRw".to_string(),
            "Me at the zoo".to_string(),
            "https://www.youtube.com/watch?v=jNQXAC9IVRw".to_string(),
            DownloadSpec {
                selector: "best".to_string(),
                label: "best".to_string(),
            },
        );
        state.tab = Tab::Queue;
        terminal.draw(|frame| ui::draw(frame, &mut state, &theme))?;
        let q_actions: Vec<MouseAction> = state.regions.buttons.iter().map(|(_, a)| *a).collect();
        assert!(q_actions.contains(&MouseAction::QueueRetrySelected));
        assert!(q_actions.contains(&MouseAction::QueueCancelOrRemoveSelected));
        assert!(q_actions.contains(&MouseAction::QueueClearFinished));

        assert!(!state.register_list_click(Tab::Queue, 0));
        assert!(state.register_list_click(Tab::Queue, 0));
        assert!(!state.register_list_click(Tab::Queue, 0));
        Ok(())
    }
}
