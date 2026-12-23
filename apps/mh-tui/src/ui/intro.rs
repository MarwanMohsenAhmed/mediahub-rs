//! Sleek skippable animated splash intro shown on launch (~1.6 s).

use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use crate::app::AppState;
use crate::theme::Theme;

/// Total ticks for the launch splash animation (`20 * 80 ms = 1.6 s`).
pub const INTRO_TOTAL_TICKS: usize = 20;

const LOGO_UNICODE: [&str; 5] = [
    "███╗   ███╗███████╗██████╗ ██╗ █████╗ ██╗  ██╗██╗   ██╗██████╗ ",
    "████╗ ████║██╔════╝██╔══██╗██║██╔══██╗██║  ██║██║   ██║██╔══██╗",
    "██╔████╔██║█████╗  ██║  ██║██║███████║███████║██║   ██║██████╔╝",
    "██║╚██╔╝██║██╔══╝  ██║  ██║██║██╔══██║██╔══██║██║   ██║██╔══██╗",
    "██║ ╚═╝ ██║███████╗██████╔╝██║██║  ██║██║  ██║╚██████╔╝██████╔╝",
];

const LOGO_ASCII: [&str; 5] = [
    " __  __ _____ ____ ___    _    _   _ _   _ ____  ",
    "|  \\/  | ____|  _ \\_ _|  / \\  | | | | | | | __ ) ",
    "| |\\/| |  _| | | | | |  / _ \\ | |_| | | | |  _ \\ ",
    "| |  | | |___| |_| | | / ___ \\|  _  | |_| | |_) |",
    "|_|  |_|_____|____/___/_/   \\_\\_| |_|\\___/|____/ ",
];

pub fn draw(frame: &mut Frame, state: &AppState, theme: &Theme) {
    let area = frame.area();
    frame.render_widget(Block::default().style(theme.canvas_style()), area);

    let card_w = 72u16.min(area.width.saturating_sub(2));
    let card_h = 15u16.min(area.height.saturating_sub(2));
    let card = center_fixed(card_w, card_h, area);

    let border_color = theme.pulse_color(state.tick);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(border_color))
        .style(theme.panel_style());
    let inner = block.inner(card);
    frame.render_widget(block, card);

    let elapsed = INTRO_TOTAL_TICKS.saturating_sub(state.intro_ticks_left);
    let pct = ((elapsed as f64 / INTRO_TOTAL_TICKS as f64) * 100.0).min(100.0);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(5),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .split(inner);

    let logo = if theme.ascii {
        &LOGO_ASCII
    } else {
        &LOGO_UNICODE
    };
    let logo_lines: Vec<Line<'static>> = logo
        .iter()
        .enumerate()
        .map(|(i, row)| theme.gradient_line(row, state.tick + i * 2, 0.08))
        .collect();
    frame.render_widget(
        Paragraph::new(logo_lines).alignment(Alignment::Center),
        rows[1],
    );

    let subtitle = Line::from(vec![
        Span::styled(
            "Fast Rust Media Engine",
            Style::default()
                .fg(theme.fg_primary)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  •  ", Style::default().fg(theme.fg_muted)),
        Span::styled("Search", Style::default().fg(theme.accent)),
        Span::styled("  •  ", Style::default().fg(theme.fg_muted)),
        Span::styled("Chain SQ", Style::default().fg(theme.accent_alt)),
        Span::styled("  •  ", Style::default().fg(theme.fg_muted)),
        Span::styled("Download", Style::default().fg(theme.success)),
    ]);
    frame.render_widget(
        Paragraph::new(subtitle).alignment(Alignment::Center),
        rows[2],
    );

    let bar_w = inner.width.saturating_sub(14).clamp(16, 48) as usize;
    let bar = theme.progress_bar(pct, bar_w, state.tick, true, None);
    frame.render_widget(Paragraph::new(bar).alignment(Alignment::Center), rows[4]);

    let status_text = if elapsed < 6 {
        "Initializing runtime & TLS..."
    } else if elapsed < 13 {
        "Loading InnerTube client matrix..."
    } else {
        "Pure-Rust muxer & TUI ready"
    };
    let status = Line::from(vec![
        Span::styled(
            format!("{} ", theme.spinner_frame(state.tick)),
            Style::default().fg(theme.accent),
        ),
        Span::styled(status_text, Style::default().fg(theme.fg_secondary)),
        Span::styled(
            format!("   ({pct:.0}%)"),
            Style::default().fg(theme.fg_muted),
        ),
    ]);
    frame.render_widget(Paragraph::new(status).alignment(Alignment::Center), rows[5]);

    if rows[6].height > 0 {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "Press any key or click to skip",
                theme.muted_style(),
            ))
            .alignment(Alignment::Center),
            rows[6],
        );
    }
}

fn center_fixed(w: u16, h: u16, area: Rect) -> Rect {
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}
