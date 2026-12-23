//! Modern live download queue view with animated gradient progress bars and status pills.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use crate::app::{format_bytes, AppState, MouseAction, QueueStatus};
use crate::bidi::shape_display;
use crate::theme::Theme;

pub fn draw(frame: &mut Frame, area: Rect, state: &mut AppState, theme: &Theme) {
    let active = state.active_download_count();
    let title_str = if active > 0 {
        format!(
            " {} Download Queue ({} total • {active} active) ",
            theme.spinner_frame(state.tick),
            state.queue.len()
        )
    } else {
        format!(" Download Queue ({}) ", state.queue.len())
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(if active > 0 {
            theme.pulse_color(state.tick)
        } else {
            theme.border_idle
        }))
        .style(theme.panel_style())
        .title(Span::styled(title_str, theme.title_style()));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if state.queue.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(""),
                Line::from(Span::styled(
                    "   No active or queued downloads yet.",
                    Style::default()
                        .fg(theme.fg_secondary)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    "   Stage videos in SQ (Shift-D) or press 'd' on Search / 'b'/'7'/'a' on Info.",
                    theme.muted_style(),
                )),
            ]),
            inner,
        );
        return;
    }

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Min(3)])
        .split(inner);

    // Sleek pill action bar.
    let bar_y = sections[0].y;
    let mut bar_x = sections[0].x + 1;
    let mut bar_spans: Vec<Span<'_>> = vec![Span::raw(" ")];
    let btns: [(&str, MouseAction, Color, Color); 3] = [
        (
            " r Retry ",
            MouseAction::QueueRetrySelected,
            theme.accent,
            theme.bg_elevated,
        ),
        (
            " x Cancel/Remove ",
            MouseAction::QueueCancelOrRemoveSelected,
            theme.danger,
            theme.bg_elevated,
        ),
        (
            " c Clear finished ",
            MouseAction::QueueClearFinished,
            theme.info,
            theme.bg_elevated,
        ),
    ];
    for (label, action, fg, bg) in btns {
        let w = label.len() as u16;
        state
            .regions
            .push_button(Rect::new(bar_x, bar_y, w, 1), action);
        bar_spans.push(Span::styled(label, theme.pill(fg, bg, true)));
        bar_spans.push(Span::raw(" "));
        bar_x = bar_x.saturating_add(w + 1);
    }
    let mode_chip = format!(" {} ", state.exec_mode.label().to_uppercase());
    if bar_x + mode_chip.len() as u16 <= sections[0].right() {
        bar_spans.push(Span::styled(
            mode_chip,
            theme.pill(theme.accent_alt, theme.bg_elevated, true),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(bar_spans)), sections[0]);

    let list_area = sections[1];
    let row_height: u16 = 3;
    let visible = (list_area.height / row_height).max(1) as usize;
    let selected = state
        .queue_selected
        .min(state.queue.len().saturating_sub(1));
    let offset = if selected >= visible {
        selected + 1 - visible
    } else {
        0
    };

    state.regions.list_area = Some(list_area);
    state.regions.list_row_height = row_height;
    state.regions.list_offset = offset;

    let slice_end = (offset + visible).min(state.queue.len());
    let mut constraints = Vec::with_capacity(slice_end - offset + 1);
    for _ in offset..slice_end {
        constraints.push(Constraint::Length(row_height));
    }
    constraints.push(Constraint::Min(0));
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(list_area);

    let ar = state.settings.arabic_shaping;
    for (slot, idx) in (offset..slice_end).enumerate() {
        let item = &state.queue[idx];
        let is_selected = idx == selected;
        let row_rect = rows[slot];
        let row_bg = if is_selected {
            theme.bg_selected
        } else {
            theme.row_bg(idx)
        };
        frame.render_widget(
            Block::default().style(Style::default().bg(row_bg)),
            row_rect,
        );

        let item_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .split(row_rect);

        let (badge_fg, badge_bg) = match item.status {
            QueueStatus::Queued => (theme.fg_secondary, theme.bg_elevated),
            QueueStatus::Extracting | QueueStatus::Muxing => (theme.warning, theme.bg_elevated),
            QueueStatus::Downloading => (theme.accent, theme.bg_elevated),
            QueueStatus::Done => (
                if theme.ascii {
                    Color::Black
                } else {
                    theme.bg_canvas
                },
                theme.success,
            ),
            QueueStatus::Failed => (theme.fg_primary, theme.danger),
            QueueStatus::Cancelled => (theme.fg_muted, theme.bg_elevated),
        };
        let badge_icon = if item.status.is_active() {
            theme.spinner_frame(state.tick)
        } else if item.status == QueueStatus::Done {
            if theme.ascii {
                "OK"
            } else {
                "✓"
            }
        } else {
            theme.brand_emblem()
        };
        let speed = item.combined_speed_bps();
        let right_meta = if speed > 0.0 {
            format!(" {}/s", format_bytes(speed as u64))
        } else if let Some(b) = item.bytes {
            format!(" {}", format_bytes(b))
        } else {
            String::new()
        };
        let prefix = if is_selected {
            theme.highlight_symbol()
        } else {
            "  "
        };
        let title_line = Line::from(vec![
            Span::styled(prefix, Style::default().fg(theme.accent).bg(row_bg)),
            Span::styled(
                format!(" {badge_icon} {} ", item.status.label()),
                theme.pill(badge_fg, badge_bg, true),
            ),
            Span::raw(" "),
            Span::styled(
                shape_display(&item.title, ar),
                Style::default()
                    .fg(theme.fg_primary)
                    .bg(row_bg)
                    .add_modifier(if is_selected {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    }),
            ),
            Span::raw(" "),
            Span::styled(
                format!(" {} ", item.spec.label),
                theme.pill(theme.info, theme.bg_elevated, false),
            ),
            Span::styled(right_meta, Style::default().fg(theme.accent).bg(row_bg)),
        ]);
        frame.render_widget(Paragraph::new(title_line), item_chunks[0]);

        // Line 1: Smooth animated gradient meter bar.
        let pct = item.overall_percent();
        let status_lbl = match item.status {
            QueueStatus::Done => "100% done".to_string(),
            QueueStatus::Muxing => format!("{} merging...", theme.spinner_frame(state.tick)),
            QueueStatus::Extracting => format!("{} extracting...", theme.spinner_frame(state.tick)),
            QueueStatus::Failed => "failed".to_string(),
            QueueStatus::Cancelled => "cancelled".to_string(),
            QueueStatus::Queued => "waiting...".to_string(),
            QueueStatus::Downloading => format!("{pct:5.1}%"),
        };
        let bar_w = item_chunks[1]
            .width
            .saturating_sub(status_lbl.len() as u16 + 6) as usize;
        let tint = match item.status {
            QueueStatus::Failed => Some(theme.danger),
            QueueStatus::Cancelled | QueueStatus::Queued => Some(theme.fg_muted),
            QueueStatus::Done => Some(theme.success),
            _ => None,
        };
        let mut bar_line = theme.progress_bar(
            pct,
            bar_w,
            state.tick,
            item.status == QueueStatus::Downloading || item.status == QueueStatus::Muxing,
            tint,
        );
        bar_line
            .spans
            .insert(0, Span::styled("   ", Style::default().bg(row_bg)));
        bar_line.spans.push(Span::styled(
            format!("  {status_lbl}"),
            Style::default()
                .fg(if item.status == QueueStatus::Failed {
                    theme.danger
                } else {
                    theme.fg_secondary
                })
                .bg(row_bg),
        ));
        frame.render_widget(Paragraph::new(bar_line), item_chunks[1]);

        // Line 2: Clean detail line (error / saved path / per-stream split).
        if let Some(err) = item
            .error
            .as_deref()
            .filter(|_| item.status == QueueStatus::Failed)
        {
            frame.render_widget(
                Paragraph::new(format!("   error: {err}"))
                    .style(Style::default().fg(theme.danger).bg(row_bg)),
                item_chunks[2],
            );
        } else if let Some(path) = &item.output_path {
            frame.render_widget(
                Paragraph::new(format!("   saved: {}", path.display()))
                    .style(Style::default().fg(theme.success).bg(row_bg)),
                item_chunks[2],
            );
        } else if !item.streams.is_empty() {
            let summary = item
                .streams
                .iter()
                .map(|(k, v)| {
                    let p = v
                        .percent()
                        .map(|x| format!("{x:.0}%"))
                        .unwrap_or_else(|| format_bytes(v.downloaded_bytes));
                    format!("{k}: {p}")
                })
                .collect::<Vec<_>>()
                .join("  •  ");
            frame.render_widget(
                Paragraph::new(format!("   {summary}"))
                    .style(Style::default().fg(theme.fg_muted).bg(row_bg)),
                item_chunks[2],
            );
        }
    }
}
