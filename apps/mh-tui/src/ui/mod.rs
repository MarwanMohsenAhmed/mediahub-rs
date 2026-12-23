//! Top-level layout, modern pill navigation header, keycap footer, and elevated modals.

mod info;
pub mod intro;
mod queue;
mod search;
mod settings;
mod sq;

use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::app::{AppState, InputMode, Modal, MouseAction, Tab};
use crate::theme::Theme;

/// Renders the entire TUI frame and updates mouse hit-test regions in `state.regions`.
pub fn draw(frame: &mut Frame, state: &mut AppState, theme: &Theme) {
    state.regions.clear();

    if state.intro_ticks_left > 0 {
        intro::draw(frame, state, theme);
        return;
    }

    let area = frame.area();
    frame.render_widget(Block::default().style(theme.canvas_style()), area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(3),
        ])
        .split(area);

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
        let modal_area = draw_modal(frame, &modal, theme, state.tick);
        state.regions.modal_area = Some(modal_area);
    }
}

fn draw_header(frame: &mut Frame, area: Rect, state: &mut AppState, theme: &Theme) {
    let block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::default().fg(theme.border_idle))
        .style(theme.panel_style());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 {
        return;
    }
    let y = if inner.height >= 2 {
        inner.y + 1
    } else {
        inner.y
    };
    let mut x = inner.x + 1;

    // Brand emblem with subtle animated gradient color.
    let brand = format!(" {} MediaHub ", theme.brand_emblem());
    let brand_w = brand.chars().count() as u16;
    if x + brand_w < inner.right() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                brand,
                Style::default()
                    .fg(theme.pulse_color(state.tick))
                    .bg(theme.bg_panel)
                    .add_modifier(Modifier::BOLD),
            )),
            Rect::new(x, y, brand_w, 1),
        );
        x = x.saturating_add(brand_w + 1);
    }

    // Pill tabs with live count badges.
    let active_dl = state.active_download_count();
    let sq_count = state.sq.len();
    for tab in Tab::ALL {
        let text = if tab == Tab::Queue && active_dl > 0 {
            format!(
                " {} {} ({active_dl}) ",
                theme.pulse_dot(state.tick),
                tab.label()
            )
        } else if tab == Tab::Sq && sq_count > 0 {
            format!(" {} ({sq_count}) ", tab.label())
        } else {
            format!(" {} ", tab.label())
        };
        let width = (text.chars().count() as u16).min(inner.right().saturating_sub(x));
        if width == 0 {
            break;
        }
        let rect = Rect::new(x, y, width, 1);
        let style = if state.tab == tab {
            theme.pill(
                if theme.ascii {
                    Color::Black
                } else {
                    theme.bg_canvas
                },
                theme.accent,
                true,
            )
        } else {
            theme.pill(theme.fg_secondary, theme.bg_elevated, false)
        };
        frame.render_widget(Paragraph::new(text).style(style), rect);
        state.regions.push_button(rect, MouseAction::SwitchTab(tab));
        x = x.saturating_add(width + 1);
    }

    // Right-side animated mode badge.
    let (mode_text, mode_fg, mode_bg) = match state.input_mode {
        InputMode::Editing => (
            format!(" {} EDIT ", theme.pulse_dot(state.tick)),
            if theme.ascii {
                Color::Black
            } else {
                theme.bg_canvas
            },
            theme.warning,
        ),
        InputMode::Normal => (
            format!(" {} NAV ", theme.brand_emblem()),
            theme.fg_primary,
            theme.bg_elevated,
        ),
    };
    let mode_w = mode_text.chars().count() as u16;
    if inner.right() > x + mode_w + 1 {
        let mode_rect = Rect::new(inner.right() - mode_w - 1, y, mode_w, 1);
        frame.render_widget(
            Paragraph::new(mode_text).style(theme.pill(mode_fg, mode_bg, true)),
            mode_rect,
        );
    }
}

fn draw_footer(frame: &mut Frame, area: Rect, state: &mut AppState, theme: &Theme) {
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(theme.border_idle))
        .style(theme.panel_style());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 {
        return;
    }

    // Line 0: Toast or compact live status pills.
    let status_line = if let Some((toast, _)) = &state.toast {
        Line::from(vec![
            Span::styled(
                format!(" {} ", theme.pulse_dot(state.tick)),
                Style::default().fg(theme.success),
            ),
            Span::styled(
                toast.as_str(),
                Style::default()
                    .fg(theme.fg_primary)
                    .add_modifier(Modifier::BOLD),
            ),
        ])
    } else {
        Line::from(vec![
            Span::raw(" "),
            Span::styled(
                format!(" OUT {} ", state.settings.output_dir),
                theme.pill(theme.fg_secondary, theme.bg_elevated, false),
            ),
            Span::raw(" "),
            Span::styled(
                if state.settings.weak_pc {
                    " WEAK-PC ON "
                } else {
                    " WEAK-PC OFF "
                },
                theme.pill(
                    if state.settings.weak_pc {
                        theme.warning
                    } else {
                        theme.fg_muted
                    },
                    theme.bg_elevated,
                    state.settings.weak_pc,
                ),
            ),
            Span::raw(" "),
            Span::styled(
                format!(" {}x CONN ", state.settings.concurrency),
                theme.pill(theme.info, theme.bg_elevated, false),
            ),
            Span::raw(" "),
            Span::styled(
                format!(" MODE {} ", state.exec_mode.label().to_uppercase()),
                theme.pill(theme.accent_alt, theme.bg_elevated, false),
            ),
        ])
    };
    frame.render_widget(
        Paragraph::new(status_line),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );

    if inner.height < 2 {
        return;
    }
    let y = inner.y + 1;
    let hints: &[(&str, &str)] = match state.tab {
        Tab::Search => {
            if state.input_mode == InputMode::Editing {
                &[
                    ("Enter", "Go"),
                    ("Ctrl-Z/Y", "Undo/Redo"),
                    ("Ctrl-U", "Clear"),
                    ("Up/Down", "History"),
                    ("Esc", "Done"),
                ]
            } else {
                &[
                    ("/", "Input"),
                    ("Space", "Mark"),
                    ("a", "All"),
                    ("S", "+SQ"),
                    ("n", "More"),
                    ("p", "Thumb"),
                    ("?", "Help"),
                    ("q", "Quit"),
                ]
            }
        }
        Tab::Info => &[
            ("Esc", "Back"),
            ("Space", "Pair"),
            ("b/7/3/a", "Download"),
            ("S", "+SQ"),
            ("?", "Help"),
            ("q", "Quit"),
        ],
        Tab::Sq => &[
            ("Enter/S", "Start"),
            ("m", "Mode"),
            ("J/K", "Move"),
            ("+/-", "Fmt"),
            ("i", "Info"),
            ("x", "Remove"),
            ("?", "Help"),
            ("q", "Quit"),
        ],
        Tab::Queue => &[
            ("r", "Retry"),
            ("x", "Cancel"),
            ("c", "Clear"),
            ("?", "Help"),
            ("q", "Quit"),
        ],
        Tab::Settings => {
            if state.input_mode == InputMode::Editing {
                &[("Enter", "Save"), ("Esc", "Cancel")]
            } else {
                &[
                    ("h/l/Space", "Change"),
                    ("Enter", "Edit"),
                    ("?", "Help"),
                    ("q", "Quit"),
                ]
            }
        }
    };

    let mut x = inner.x + 1;
    let mut spans: Vec<Span<'_>> = vec![Span::raw(" ")];
    for (key, desc) in hints {
        let key_chip = format!(" {key} ");
        let desc_txt = format!(" {desc}  ");
        let total_w = (key_chip.len() + desc_txt.len()) as u16;
        if x + total_w > inner.right() {
            break;
        }
        let rect = Rect::new(x, y, total_w.saturating_sub(1), 1);
        if *key == "?" {
            state.regions.push_button(rect, MouseAction::ToggleHelp);
        } else if *key == "q" {
            state.regions.push_button(rect, MouseAction::Quit);
        }
        spans.push(Span::styled(
            key_chip,
            theme.pill(theme.accent, theme.bg_elevated, true),
        ));
        spans.push(Span::styled(desc_txt, theme.muted_style()));
        x = x.saturating_add(total_w);
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)),
        Rect::new(inner.x, y, inner.width, 1),
    );
}

fn draw_modal(frame: &mut Frame, modal: &Modal, theme: &Theme, tick: usize) -> Rect {
    let area = centered_rect(72, 68, frame.area());
    frame.render_widget(Clear, area);

    match modal {
        Modal::Help => {
            let block = Block::default()
                .borders(Borders::ALL)
                .border_type(theme.border_type())
                .border_style(Style::default().fg(theme.pulse_color(tick)))
                .style(theme.panel_style())
                .title(Span::styled(" Help & Controls ", theme.title_style()));
            let lines = vec![
                Line::from(Span::styled(
                    " ▌ Global",
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from("   1-5 / Tab / Shift-Tab   Switch tabs (click pill tabs anytime)"),
                Line::from("   ? / q / Ctrl-C          Toggle help / quit"),
                Line::from(""),
                Line::from(Span::styled(
                    " ▌ Search / URL / Browse",
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from("   /                       Focus input box (query, URL/ID, @channel)"),
                Line::from(
                    "   Ctrl-Z / Ctrl-Y         Undo / redo edits (Ctrl-U clear, Ctrl-W word)",
                ),
                Line::from("   Up / Down (editing)     Recall previous search queries"),
                Line::from("   Backspace / Alt-Left    Back in search history (Alt-Right forward)"),
                Line::from(
                    "   s / u / t / l / r       Client sort, upload date, type, len / reset",
                ),
                Line::from("   Space / a / S / d / n   Mark / all / +SQ / download / load more"),
                Line::from("   p                       Toggle thumbnail preview pane"),
                Line::from(""),
                Line::from(Span::styled(
                    " ▌ Setup Queue (SQ / Chain Install)",
                    Style::default()
                        .fg(theme.accent_alt)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from("   Enter / S               Start all staged jobs (1-by-1 default)"),
                Line::from("   m / J / K / + / - / i   Mode / reorder / add-rm format / inspect"),
                Line::from(""),
                Line::from(Span::styled(
                    " ▌ Mouse",
                    Style::default()
                        .fg(theme.success)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from("   Click                   Tabs, chips, checkboxes, presets, buttons"),
                Line::from("   Dbl-click / Right-click Open, retry, quick-queue, pair, or remove"),
                Line::from(""),
                Line::from(Span::styled(
                    " Press Esc, ?, or click outside to close",
                    theme.muted_style(),
                )),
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
                .style(theme.panel_style())
                .title(Span::styled(
                    format!(" {title} "),
                    Style::default()
                        .fg(theme.danger)
                        .add_modifier(Modifier::BOLD),
                ));
            let lines = vec![
                Line::from(""),
                Line::from(Span::styled(
                    format!("  {message}"),
                    Style::default().fg(theme.fg_primary),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "  Press Esc, Enter, or click outside to dismiss",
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
