//! MediaHub-RS interactive Terminal UI (`mh-tui`) built on `ratatui` + `crossterm`.

mod app;
mod event;
mod theme;
mod ui;
mod worker;

use std::collections::HashMap;
use std::io::{self, Stdout};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event, EventStream, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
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

use app::{classify_input, AppState, DownloadSpec, FeedMode, InputIntent, InputMode, Modal, Tab};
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
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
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
            DisableMouseCapture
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
        let _ = execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture);
        orig_hook(info);
    }));

    let mut guard = TerminalGuard::enter()?;
    let theme = Theme::new(cli.ascii);
    let mut state = AppState::new(cli.output.clone(), cli.weak_pc, cli.concurrency);
    let (tx, mut rx) = mpsc::channel::<AppEvent>(256);
    let mut cancel_tokens: HashMap<u64, Arc<Notify>> = HashMap::new();
    let mut term_events = EventStream::new();
    let mut ticker = tokio::time::interval(Duration::from_millis(120));

    loop {
        guard.terminal.draw(|frame| {
            ui::draw(frame, &mut state, &theme);
        })?;

        if state.should_quit {
            break;
        }

        tokio::select! {
            _ = ticker.tick() => {
                state.on_tick();
            }
            Some(evt) = rx.recv() => {
                handle_app_event(&mut state, &mut cancel_tokens, evt);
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
                        Event::Resize(_, _) => {}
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

fn handle_app_event(
    state: &mut AppState,
    cancel_tokens: &mut HashMap<u64, Arc<Notify>>,
    evt: AppEvent,
) {
    match evt {
        AppEvent::SearchDone {
            query,
            append,
            page,
        } => {
            state.apply_search_page(query, append, page);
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
        }
        AppEvent::DownloadFailed { queue_id, message } => {
            cancel_tokens.remove(&queue_id);
            state.apply_download_failed(queue_id, message);
        }
        AppEvent::DownloadCancelled { queue_id } => {
            cancel_tokens.remove(&queue_id);
            state.apply_download_cancelled(queue_id);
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
            let opts = worker::build_search_options(
                state.search.sort.as_option(),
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
        match state.tab {
            Tab::Search => match key.code {
                KeyCode::Esc => state.input_mode = InputMode::Normal,
                KeyCode::Tab => {
                    state.input_mode = InputMode::Normal;
                    state.tab = state.tab.next();
                }
                KeyCode::Enter => submit_input(state, dispatcher, tx),
                KeyCode::Backspace => {
                    state.search.input.pop();
                }
                KeyCode::Char(c) => state.search.input.push(c),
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
            state.tab = Tab::Queue;
            return;
        }
        KeyCode::Char('4') => {
            state.tab = Tab::Settings;
            return;
        }
        _ => {}
    }

    match state.tab {
        Tab::Search => match key.code {
            KeyCode::Char('/') => state.input_mode = InputMode::Editing,
            KeyCode::Down | KeyCode::Char('j') => state.search.move_selection(1),
            KeyCode::Up | KeyCode::Char('k') => state.search.move_selection(-1),
            KeyCode::Char(' ') => state.search.toggle_multi_select(),
            KeyCode::Char('s') => state.search.sort = state.search.sort.cycle(),
            KeyCode::Char('t') => state.search.kind = state.search.kind.cycle(),
            KeyCode::Char('l') => state.search.duration = state.search.duration.cycle(),
            KeyCode::Enter => {
                if let Some(card) = state.search.selected_card().cloned() {
                    if AppState::is_downloadable_card(&card) {
                        state.info.loading = true;
                        state.tab = Tab::Info;
                        worker::spawn_extract(Arc::clone(dispatcher), tx.clone(), card.url);
                    } else if matches!(card.kind, MediaCardKind::Channel | MediaCardKind::Playlist)
                    {
                        state.search.loading = true;
                        state.search.mode = FeedMode::Browse;
                        worker::spawn_browse(
                            Arc::clone(dispatcher),
                            tx.clone(),
                            card.url,
                            None,
                            false,
                        );
                    }
                }
            }
            KeyCode::Char('d') => {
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
            KeyCode::Char('n') => {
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
                                    state.search.kind.as_option(),
                                    state.search.duration.as_option(),
                                    Some(cont),
                                );
                                worker::spawn_search(
                                    Arc::clone(dispatcher),
                                    tx.clone(),
                                    target,
                                    opts,
                                    true,
                                );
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
            _ => {}
        },
        Tab::Info => match key.code {
            KeyCode::Down | KeyCode::Char('j') => state.info.move_selection(1),
            KeyCode::Up | KeyCode::Char('k') => state.info.move_selection(-1),
            KeyCode::Char(' ') => {
                if let Some(msg) = state.info.toggle_pair_selected() {
                    state.set_toast(msg);
                }
            }
            KeyCode::Char('b')
            | KeyCode::Char('7')
            | KeyCode::Char('3')
            | KeyCode::Char('a')
            | KeyCode::Char('d') => {
                if let Some(res) = state.info.result.as_ref() {
                    let spec = match key.code {
                        KeyCode::Char('b') => DownloadSpec {
                            selector: "best".to_string(),
                            label: "best".to_string(),
                        },
                        KeyCode::Char('7') => DownloadSpec {
                            selector: "720p".to_string(),
                            label: "720p".to_string(),
                        },
                        KeyCode::Char('3') => DownloadSpec {
                            selector: "360p".to_string(),
                            label: "360p".to_string(),
                        },
                        KeyCode::Char('a') => DownloadSpec {
                            selector: "audio".to_string(),
                            label: "audio".to_string(),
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
            _ => {}
        },
        Tab::Queue => match key.code {
            KeyCode::Down | KeyCode::Char('j') => state.move_queue_selection(1),
            KeyCode::Up | KeyCode::Char('k') => state.move_queue_selection(-1),
            KeyCode::Char('c') => state.clear_finished_queue(),
            KeyCode::Char('x') => {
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
            KeyCode::Char('r') => {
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

fn handle_mouse(
    state: &mut AppState,
    _dispatcher: &Arc<Dispatcher>,
    _net: &NetClient,
    _tx: &mpsc::Sender<AppEvent>,
    _cancel_tokens: &mut HashMap<u64, Arc<Notify>>,
    mouse: MouseEvent,
) {
    if state.modal.is_some() {
        return;
    }
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            let (col, row) = (mouse.column, mouse.row);
            for (tab, rect) in &state.regions.tab_rects {
                if col >= rect.x && col < rect.right() && row >= rect.y && row < rect.bottom() {
                    state.tab = *tab;
                    state.input_mode = InputMode::Normal;
                    return;
                }
            }
            if let Some(area) = state.regions.list_area {
                if col >= area.x && col < area.right() && row >= area.y && row < area.bottom() {
                    let row_h = state.regions.list_row_height.max(1);
                    let idx = state.regions.list_offset + ((row - area.y) / row_h) as usize;
                    match state.tab {
                        Tab::Search if idx < state.search.results.len() => {
                            state.search.selected = idx;
                            state.input_mode = InputMode::Normal;
                        }
                        Tab::Info => {
                            if let Some(r) = &state.info.result {
                                if idx < r.item.formats.len() {
                                    state.info.selected_format = idx;
                                }
                            }
                        }
                        Tab::Queue if idx < state.queue.len() => {
                            state.queue_selected = idx;
                        }
                        Tab::Settings if idx < app::SettingField::ALL.len() => {
                            state.settings.selected = idx;
                        }
                        _ => {}
                    }
                }
            }
        }
        MouseEventKind::ScrollDown => match state.tab {
            Tab::Search => state.search.move_selection(1),
            Tab::Info => state.info.move_selection(1),
            Tab::Queue => state.move_queue_selection(1),
            Tab::Settings => state.settings.move_selection(1),
        },
        MouseEventKind::ScrollUp => match state.tab {
            Tab::Search => state.search.move_selection(-1),
            Tab::Info => state.info.move_selection(-1),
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
        assert!(text.contains("MediaHub-RS TUI"));
        assert!(text.contains("Settings"));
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
        assert!(text.contains("Help & Keybindings"));
        Ok(())
    }
}
