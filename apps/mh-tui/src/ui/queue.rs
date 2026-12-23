//! Live download queue view with per-item progress gauges, speed, and status.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Gauge, Paragraph};
use ratatui::Frame;

use crate::app::{format_bytes, AppState, MouseAction, QueueStatus};
use crate::bidi::shape_display;
use crate::theme::Theme;

pub fn draw(frame: &mut Frame, area: Rect, state: &mut AppState, theme: &Theme) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(theme.accent_dim))
        .title(Span::styled(
            format!(" Download Queue ({}) ", state.queue.len()),
            theme.title_style(),
        ));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if state.queue.is_empty() {
        frame.render_widget(
            Paragraph::new(
                " Queue is empty. Press 'd' on a search result or 'b'/'7'/'3'/'a' on Info.",
            )
            .style(theme.muted_style()),
            inner,
        );
        return;
    }

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(3)])
        .split(inner);

    let bar_y = sections[0].y;
    let mut bar_x = sections[0].x;
    let mut bar_spans = vec![Span::styled(" Actions: ", theme.muted_style())];
    bar_x = bar_x.saturating_add(" Actions: ".len() as u16);
    let btns: [(&str, &str, MouseAction, _); 3] = [
        (
            "[r]",
            " Retry   ",
            MouseAction::QueueRetrySelected,
            theme.accent,
        ),
        (
            "[x]",
            " Cancel/Remove   ",
            MouseAction::QueueCancelOrRemoveSelected,
            theme.danger,
        ),
        (
            "[c]",
            " Clear finished",
            MouseAction::QueueClearFinished,
            theme.info,
        ),
    ];
    for (key, desc, action, color) in btns {
        let w = (key.len() + desc.trim_end().len()) as u16;
        state
            .regions
            .push_button(Rect::new(bar_x, bar_y, w, 1), action);
        bar_x = bar_x.saturating_add((key.len() + desc.len()) as u16);
        bar_spans.push(Span::styled(
            key,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ));
        bar_spans.push(Span::raw(desc));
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

    for (slot, idx) in (offset..slice_end).enumerate() {
        let item = &state.queue[idx];
        let is_selected = idx == selected;
        let row_rect = rows[slot];
        let item_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .split(row_rect);

        let badge_color = match item.status {
            QueueStatus::Queued => theme.fg_muted,
            QueueStatus::Extracting | QueueStatus::Muxing => theme.warning,
            QueueStatus::Downloading => theme.info,
            QueueStatus::Done => theme.success,
            QueueStatus::Failed => theme.danger,
            QueueStatus::Cancelled => theme.fg_muted,
        };
        let speed = item.combined_speed_bps();
        let right_meta = if speed > 0.0 {
            format!(" @ {}/s", format_bytes(speed as u64))
        } else if let Some(b) = item.bytes {
            format!(" ({})", format_bytes(b))
        } else {
            String::new()
        };
        let header_style = if is_selected {
            theme.selected_style()
        } else {
            Style::default().fg(theme.fg_primary)
        };
        let prefix = if is_selected {
            theme.highlight_symbol()
        } else {
            "  "
        };
        let title_line = Line::from(vec![
            Span::styled(prefix, header_style),
            Span::styled(
                format!("[{}] ", item.status.label()),
                Style::default()
                    .fg(badge_color)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    "{} ",
                    shape_display(&item.title, state.settings.arabic_shaping)
                ),
                header_style,
            ),
            Span::styled(
                format!("[{}]{right_meta}", item.spec.label),
                theme.muted_style(),
            ),
        ]);
        frame.render_widget(Paragraph::new(title_line), item_chunks[0]);

        let pct = item.overall_percent();
        let gauge_label = match item.status {
            QueueStatus::Done => "100% done".to_string(),
            QueueStatus::Muxing => "merging streams...".to_string(),
            QueueStatus::Extracting => "extracting...".to_string(),
            QueueStatus::Failed => "failed".to_string(),
            QueueStatus::Cancelled => "cancelled".to_string(),
            _ => format!("{pct:.1}%"),
        };
        let gauge = Gauge::default()
            .percent(pct.round().clamp(0.0, 100.0) as u16)
            .gauge_style(Style::default().fg(badge_color).bg(theme.bg_selected))
            .label(gauge_label);
        frame.render_widget(gauge, item_chunks[1]);

        if let Some(err) = item
            .error
            .as_deref()
            .filter(|_| item.status == QueueStatus::Failed)
        {
            frame.render_widget(
                Paragraph::new(format!("   error: {err}")).style(Style::default().fg(theme.danger)),
                item_chunks[2],
            );
        } else if let Some(path) = &item.output_path {
            frame.render_widget(
                Paragraph::new(format!("   saved: {}", path.display())).style(theme.muted_style()),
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
                .join("  |  ");
            frame.render_widget(
                Paragraph::new(format!("   {summary}")).style(theme.muted_style()),
                item_chunks[2],
            );
        }
    }
}
