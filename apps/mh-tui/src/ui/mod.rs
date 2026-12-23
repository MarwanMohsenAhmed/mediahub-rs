//! Top-level layout, header tabs, keybind bar, and modal overlays.

mod info;
mod queue;
mod search;
mod settings;

use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::app::{AppState, InputMode, Modal, Tab};
use crate::theme::Theme;

/// Renders the entire TUI frame and updates mouse hit-test regions in `state.regions`.
pub fn draw(frame: &mut Frame, state: &mut AppState, theme: &Theme) {
    state.regions.tab_rects.clear();
    state.regions.list_area = None;
    state.regions.list_row_height = 1;
    state.regions.list_offset = 0;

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
        Tab::Queue => queue::draw(frame, chunks[1], state, theme),
        Tab::Settings => settings::draw(frame, chunks[1], state, theme),
    }

    draw_footer(frame, chunks[2], state, theme);

    if let Some(modal) = &state.modal {
        draw_modal(frame, modal, theme);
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
    let mut x = inner.x;
    for tab in Tab::ALL {
        let label = if tab == Tab::Queue && active_dl > 0 {
            format!(" {} ({active_dl}) ", tab.label())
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
        state.regions.tab_rects.push((tab, rect));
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

fn draw_footer(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    let hint = match state.tab {
        Tab::Search => {
            if state.input_mode == InputMode::Editing {
                "Enter: Search/Open URL/Browse  Esc: Normal  Tab: Switch tab"
            } else {
                "/: Input  j/k: Move  Enter: Open  Space: Mark  d: Queue  n: More  s/t/l: Filters  ?: Help  q: Quit"
            }
        }
        Tab::Info => {
            "j/k: Move  Space: Pair V/A  b: Best  7: 720p  3: 360p  a: Audio  d: Download  ?: Help  q: Quit"
        }
        Tab::Queue => "j/k: Move  r: Retry  x: Cancel/Remove  c: Clear finished  ?: Help  q: Quit",
        Tab::Settings => {
            if state.input_mode == InputMode::Editing {
                "Enter: Save  Esc: Cancel"
            } else {
                "j/k: Move  h/l or Space: Change  Enter: Edit text  ?: Help  q: Quit"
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

    let lines = vec![
        status_line,
        Line::from(Span::styled(format!(" {hint}"), theme.muted_style())),
    ];
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_modal(frame: &mut Frame, modal: &Modal, theme: &Theme) {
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
                Line::from("  1-4 / Tab / Shift-Tab   Switch tabs (mouse click supported)"),
                Line::from("  ?                       Toggle this help overlay"),
                Line::from("  q / Ctrl-C              Quit (press Esc to close overlays)"),
                Line::from(""),
                Line::from(Span::styled("Search / URL / Browse", Style::default().fg(theme.info).add_modifier(Modifier::BOLD))),
                Line::from("  /                       Focus input bar (search query, video URL/ID, or channel/playlist)"),
                Line::from("  s / t / l               Cycle sort, type, duration filters"),
                Line::from("  Space / d / n           Mark items / queue marked (or selected) / load next page"),
                Line::from(""),
                Line::from(Span::styled("Info / Formats", Style::default().fg(theme.info).add_modifier(Modifier::BOLD))),
                Line::from("  Space                   Pair/unpair video or audio track"),
                Line::from("  b / 7 / 3 / a / d       Enqueue best / 720p / 360p / audio / paired selection"),
                Line::from(""),
                Line::from(Span::styled("Queue", Style::default().fg(theme.info).add_modifier(Modifier::BOLD))),
                Line::from("  r / x / c               Retry failed (resumes .part) / cancel or remove / clear done"),
                Line::from(""),
                Line::from(Span::styled("Press Esc or ? to close", theme.muted_style())),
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
                    "Press Esc or Enter to dismiss",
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
