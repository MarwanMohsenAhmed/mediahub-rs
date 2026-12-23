//! Unified Search, URL paste, and Channel/Playlist Browse view.

use mh_types::MediaCardKind;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState};
use ratatui::Frame;

use crate::app::{AppState, FeedMode, InputMode};
use crate::theme::Theme;

pub fn draw(frame: &mut Frame, area: Rect, state: &mut AppState, theme: &Theme) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(1),
            Constraint::Min(5),
        ])
        .split(area);

    let editing = state.input_mode == InputMode::Editing;
    let border_color = if editing {
        theme.warning
    } else {
        theme.accent_dim
    };
    let input_block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(border_color))
        .title(Span::styled(
            " Search query, YouTube URL / ID, or @channel / playlist ",
            if editing {
                Style::default()
                    .fg(theme.warning)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme.muted_style()
            },
        ));
    let cursor_suffix = if editing { "_" } else { "" };
    let input_text = if state.search.input.is_empty() && !editing {
        Span::styled("Press '/' to search or paste a URL...", theme.muted_style())
    } else {
        Span::styled(
            format!("{}{cursor_suffix}", state.search.input),
            Style::default().fg(theme.fg_primary),
        )
    };
    frame.render_widget(
        Paragraph::new(Line::from(input_text)).block(input_block),
        chunks[0],
    );

    let mut filter_spans = vec![
        Span::styled(" [s]ort: ", theme.muted_style()),
        Span::styled(state.search.sort.label(), Style::default().fg(theme.info)),
        Span::styled("   [t]ype: ", theme.muted_style()),
        Span::styled(state.search.kind.label(), Style::default().fg(theme.info)),
        Span::styled("   [l]ength: ", theme.muted_style()),
        Span::styled(
            state.search.duration.label(),
            Style::default().fg(theme.info),
        ),
    ];
    if state.search.mode == FeedMode::Browse {
        if let Some(title) = &state.search.page_title {
            filter_spans.push(Span::styled("   |  Browse: ", theme.muted_style()));
            filter_spans.push(Span::styled(
                title.as_str(),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ));
        }
    }
    if state.search.loading {
        filter_spans.push(Span::styled(
            format!("   {} Loading...", theme.spinner_frame(state.tick)),
            Style::default().fg(theme.warning),
        ));
    } else if !state.search.multi_selected.is_empty() {
        filter_spans.push(Span::styled(
            format!("   ({} marked)", state.search.multi_selected.len()),
            Style::default().fg(theme.success),
        ));
    } else if state.search.continuation.is_some() {
        filter_spans.push(Span::styled("   [n] more pages", theme.muted_style()));
    }
    frame.render_widget(Paragraph::new(Line::from(filter_spans)), chunks[1]);

    let title = match state.search.mode {
        FeedMode::Search => format!(" Results ({}) ", state.search.results.len()),
        FeedMode::Browse => format!(" Browse Items ({}) ", state.search.results.len()),
    };
    let table_block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(theme.accent_dim))
        .title(Span::styled(title, theme.title_style()));

    if state.search.results.is_empty() {
        let msg = if state.search.loading {
            "Fetching results from YouTube..."
        } else {
            "No results yet. Type a query, video URL/ID, or @channel and press Enter."
        };
        frame.render_widget(
            Paragraph::new(msg)
                .style(theme.muted_style())
                .block(table_block),
            chunks[2],
        );
        return;
    }

    let header = Row::new(["", "Type", "Title", "Channel", "Time", "Views"])
        .style(
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )
        .bottom_margin(0);

    let rows: Vec<Row> = state
        .search
        .results
        .iter()
        .enumerate()
        .map(|(idx, card)| {
            let mark = if state.search.multi_selected.contains(&idx) {
                theme.checked_glyph()
            } else {
                theme.unchecked_glyph()
            };
            let (kind_str, kind_color) = match card.kind {
                MediaCardKind::Video => ("VID", theme.info),
                MediaCardKind::Live => ("LIVE", theme.danger),
                MediaCardKind::Channel => ("CH", theme.warning),
                MediaCardKind::Playlist => ("PL", theme.success),
            };
            Row::new([
                Cell::from(mark),
                Cell::from(kind_str).style(Style::default().fg(kind_color)),
                Cell::from(card.title.as_str()),
                Cell::from(card.channel_name.as_deref().unwrap_or("")),
                Cell::from(card.duration_text.as_deref().unwrap_or("")),
                Cell::from(card.view_count_text.as_deref().unwrap_or("")),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(3),
            Constraint::Length(4),
            Constraint::Percentage(52),
            Constraint::Percentage(22),
            Constraint::Length(8),
            Constraint::Length(12),
        ],
    )
    .header(header)
    .block(table_block)
    .row_highlight_style(theme.selected_style())
    .highlight_symbol(theme.highlight_symbol());

    let inner = Rect::new(
        chunks[2].x + 1,
        chunks[2].y + 2,
        chunks[2].width.saturating_sub(2),
        chunks[2].height.saturating_sub(3),
    );
    let mut table_state = TableState::default().with_selected(Some(state.search.selected));
    frame.render_stateful_widget(table, chunks[2], &mut table_state);
    state.regions.list_area = Some(inner);
    state.regions.list_row_height = 1;
    state.regions.list_offset = table_state.offset();
}
