//! Top-level layout, header tabs, keybind bar, and modal overlays.

mod info;
mod queue;
mod search;
mod settings;
mod sq;

use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::app::{AppState, InputMode, Modal, MouseAction, Tab};
use crate::theme::Theme;

/// Renders the entire TUI frame and updates mouse hit-test regions in `state.regions`.
pub fn draw(frame: &mut Frame, state: &mut AppState, theme: &Theme) {
    state.regions.clear();

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(2),
        ])
        .split(frame.area());

    draw_header(frame, chunks[0], state, theme);

    match state.tab {
        Tab::Search => search::draw(frame, chunks[1], state, theme),
        Tab::Info => info::draw(frame, chunks[1], state, theme),
        Tab::Sq => sq::draw(frame, chunks[1], state, theme),
        Tab::Queue => queue::draw(frame, chunks[1], state, theme),
        Tab::Settings => settings::draw(frame, chunks[1], state, theme),
    }

    draw_footer(frame, chunks[2], state, theme);

    if let Some(modal) = state.modal.clone() {
        let modal_area = draw_modal(frame, &modal, theme);
        state.regions.modal_area = Some(modal_area);
    }
}

fn draw_header(frame: &mut Frame, area: Rect, state: &mut AppState, theme: &Theme) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(theme.accent_dim))
        .title(Span::styled(" MediaHub-RS TUI ", theme.title_style()));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let active_dl = state.active_download_count();
    let sq_count = state.sq.len();
    let mut x = inner.x;
    for tab in Tab::ALL {
        let label = if tab == Tab::Queue && active_dl > 0 {
            format!(" {} ({active_dl}) ", tab.label())
        } else if tab == Tab::Sq && sq_count > 0 {
            format!(" {} ({sq_count}) ", tab.label())
        } else {
            format!(" {} ", tab.label())
        };
        let width = (label.len() as u16).min(inner.right().saturating_sub(x));
        if width == 0 {
            break;
        }
        let rect = Rect::new(x, inner.y, width, 1);
        let style = if state.tab == tab {
            Style::default()
                .fg(theme.bg_selected)
                .bg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.fg_muted)
        };
        frame.render_widget(Paragraph::new(label).style(style), rect);
        state.regions.push_button(rect, MouseAction::SwitchTab(tab));
        x = x.saturating_add(width + 1);
    }

    let mode_text = match state.input_mode {
        InputMode::Editing => " INSERT ",
        InputMode::Normal => " NORMAL ",
    };
    let mode_w = mode_text.len() as u16;
    if inner.right() > x + mode_w {
        let mode_rect = Rect::new(inner.right() - mode_w, inner.y, mode_w, 1);
        let mode_style = match state.input_mode {
            InputMode::Editing => Style::default()
                .fg(theme.bg_selected)
                .bg(theme.warning)
                .add_modifier(Modifier::BOLD),
            InputMode::Normal => Style::default()
                .fg(theme.fg_primary)
                .bg(theme.bg_selected)
                .add_modifier(Modifier::BOLD),
        };
        frame.render_widget(Paragraph::new(mode_text).style(mode_style), mode_rect);
    }
}

fn draw_footer(frame: &mut Frame, area: Rect, state: &mut AppState, theme: &Theme) {
    let hint = match state.tab {
        Tab::Search => {
            if state.input_mode == InputMode::Editing {
                "Enter: Go  Ctrl-Z/Y: Undo/Redo  Ctrl-U: Clear  Ctrl-W: Del word  Up/Down: History  Esc: Normal"
            } else {
                "/: Input  a: All  S/Shift-D: +SQ  s/u/t/l: Filters  n: More  p: Preview  ?: Help  q: Quit"
            }
        }
        Tab::Info => {
            "Esc/Back: Search  Space: Pair V/A  b/7/3/a/d: Download  S/Shift-D: +SQ  ?: Help  q: Quit"
        }
        Tab::Sq => {
            "Enter/S: Start Queue  m: Mode  J/K: Reorder  +/-: Format  i: Info  x: Remove  ?: Help  q: Quit"
        }
        Tab::Queue => {
            "Dbl-click: Retry  R-click: Cancel/Remove  r: Retry  x: Cancel  c: Clear  ?: Help  q: Quit"
        }
        Tab::Settings => {
            if state.input_mode == InputMode::Editing {
                "Enter: Save  Esc: Cancel"
            } else {
                "Click/Dbl-click: Edit/Cycle  R-click: Prev  h/l or Space: Change  ?: Help  q: Quit"
            }
        }
    };

    let status_line = if let Some((toast, _)) = &state.toast {
        Line::from(vec![
            Span::styled(" ● ", Style::default().fg(theme.success)),
            Span::styled(toast.as_str(), Style::default().fg(theme.fg_primary)),
        ])
    } else {
        Line::from(Span::styled(
            format!(
                " Output: {}  |  weak-pc: {}  |  concurrency: {}",
                state.settings.output_dir,
                if state.settings.weak_pc { "on" } else { "off" },
                state.settings.concurrency
            ),
            theme.muted_style(),
        ))
    };

    let hint_text = format!(" {hint}");
    if let Some(pos) = hint_text.find("?: Help") {
        let rect = Rect::new(area.x + pos as u16, area.y + 1, "?: Help".len() as u16, 1);
        state.regions.push_button(rect, MouseAction::ToggleHelp);
    }
    if let Some(pos) = hint_text.find("q: Quit") {
        let rect = Rect::new(area.x + pos as u16, area.y + 1, "q: Quit".len() as u16, 1);
        state.regions.push_button(rect, MouseAction::Quit);
    }

    let lines = vec![
        status_line,
        Line::from(Span::styled(hint_text, theme.muted_style())),
    ];
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_modal(frame: &mut Frame, modal: &Modal, theme: &Theme) -> Rect {
    let area = centered_rect(72, 62, frame.area());
    frame.render_widget(Clear, area);

    match modal {
        Modal::Help => {
            let block = Block::default()
                .borders(Borders::ALL)
                .border_type(theme.border_type())
                .border_style(Style::default().fg(theme.accent))
                .title(Span::styled(" Help & Keybindings ", theme.title_style()));
            let lines = vec![
                Line::from(Span::styled("Global", Style::default().fg(theme.info).add_modifier(Modifier::BOLD))),
                Line::from("  1-5 / Tab / Shift-Tab   Switch tabs (mouse click supported)"),
                Line::from("  ?                       Toggle this help overlay"),
                Line::from("  q / Ctrl-C              Quit (press Esc to close overlays)"),
                Line::from(""),
                Line::from(Span::styled("Search / URL / Browse", Style::default().fg(theme.info).add_modifier(Modifier::BOLD))),
                Line::from("  /                       Focus input bar (search query, video URL/ID, or channel/playlist)"),
                Line::from("  Ctrl-Z / Ctrl-Y         Undo / redo search input edits (Ctrl-U clear, Ctrl-W delete word)"),
                Line::from("  Up / Down (editing)     Recall previous submitted search queries"),
                Line::from("  Backspace / Alt-Left    Navigate back in Search/Browse history (Alt-Right forward)"),
                Line::from("  s / u / t / l / r       Cycle sort, upload date, type, duration / reset filters"),
                Line::from("  Space / a / S / d / n   Mark / select all / add to SQ / queue now / load more"),
                Line::from("  p                       Toggle thumbnail preview side pane"),
                Line::from(""),
                Line::from(Span::styled("Info / Formats", Style::default().fg(theme.info).add_modifier(Modifier::BOLD))),
                Line::from("  Space                   Pair/unpair video or audio track"),
                Line::from("  b / 7 / 3 / a / d / S   Enqueue best / 720p / 360p / audio / pair / add to SQ"),
                Line::from(""),
                Line::from(Span::styled("Setup Queue (SQ / Chain Install)", Style::default().fg(theme.info).add_modifier(Modifier::BOLD))),
                Line::from("  Enter / S               Start all staged (video, format) jobs in Queue"),
                Line::from("  m / Shift-J / Shift-K   Toggle 1-by-1 vs parallel / reorder videos"),
                Line::from("  + / - / i / x / c       Add/remove format / inspect in Info / remove / clear"),
                Line::from(""),
                Line::from(Span::styled("Queue", Style::default().fg(theme.info).add_modifier(Modifier::BOLD))),
                Line::from("  r / x / c               Retry failed (resumes .part) / cancel or remove / clear done"),
                Line::from(""),
                Line::from(Span::styled("Mouse", Style::default().fg(theme.info).add_modifier(Modifier::BOLD))),
                Line::from("  Click                   Tabs, search box, filter chips, presets, queue buttons, footer"),
                Line::from("  Checkbox / Dbl-click    Mark search rows / open video / retry failed / edit setting"),
                Line::from("  Right-click             Quick-queue (Search) / pair (Info) / cancel (Queue) / prev (Settings)"),
                Line::from("  Scroll wheel            Move selection up / down"),
                Line::from(""),
                Line::from(Span::styled("Press Esc, ?, or click outside to close", theme.muted_style())),
            ];
            frame.render_widget(
                Paragraph::new(lines)
                    .block(block)
                    .wrap(Wrap { trim: false }),
                area,
            );
        }
        Modal::Error { title, message } => {
            let block = Block::default()
                .borders(Borders::ALL)
                .border_type(theme.border_type())
                .border_style(Style::default().fg(theme.danger))
                .title(Span::styled(
                    format!(" {title} "),
                    Style::default()
                        .fg(theme.danger)
                        .add_modifier(Modifier::BOLD),
                ));
            let lines = vec![
                Line::from(message.as_str()),
                Line::from(""),
                Line::from(Span::styled(
                    "Press Esc, Enter, or click outside to dismiss",
                    theme.muted_style(),
                )),
            ];
            frame.render_widget(
                Paragraph::new(lines)
                    .block(block)
                    .alignment(Alignment::Left)
                    .wrap(Wrap { trim: true }),
                area,
            );
        }
    }
    area
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vert[1])[1]
}
