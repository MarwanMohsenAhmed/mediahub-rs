//! Unified Search, URL paste, and Channel/Playlist Browse view.

use mh_types::MediaCardKind;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState, Wrap};
use ratatui::Frame;

use crate::app::{AppState, FeedMode, InputMode, MouseAction};
use crate::bidi::shape_display;
use crate::theme::Theme;
use crate::thumbs;

pub fn draw(frame: &mut Frame, area: Rect, state: &mut AppState, theme: &Theme) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(1),
            Constraint::Min(5),
        ])
        .split(area);

    let input_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(20), Constraint::Length(30)])
        .split(chunks[0]);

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
    let ar = state.settings.arabic_shaping;
    let input_line = if state.search.input.is_empty() && !editing {
        Line::from(Span::styled(
            "Click here or press '/' to search or paste a URL...",
            theme.muted_style(),
        ))
    } else if editing {
        let chars: Vec<char> = state.search.input.chars().collect();
        let cur = state.search.cursor.min(chars.len());
        let before: String = chars[..cur].iter().collect();
        let (cur_ch, after): (String, String) = if cur < chars.len() {
            (chars[cur].to_string(), chars[cur + 1..].iter().collect())
        } else {
            (" ".to_string(), String::new())
        };
        Line::from(vec![
            Span::styled(before, Style::default().fg(theme.fg_primary)),
            Span::styled(
                cur_ch,
                Style::default()
                    .fg(theme.bg_selected)
                    .bg(theme.warning)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(after, Style::default().fg(theme.fg_primary)),
        ])
    } else {
        Line::from(Span::styled(
            shape_display(&state.search.input, ar),
            Style::default().fg(theme.fg_primary),
        ))
    };
    frame.render_widget(Paragraph::new(input_line).block(input_block), input_cols[0]);
    state
        .regions
        .push_button(input_cols[0], MouseAction::FocusSearchInput);

    let act_block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(border_color))
        .title(Span::styled(" Actions ", theme.muted_style()));
    let act_inner = act_block.inner(input_cols[1]);
    frame.render_widget(act_block, input_cols[1]);

    let mut ax = act_inner.x;
    let ay = act_inner.y;
    let mut act_spans: Vec<Span<'_>> = Vec::new();
    let act_defs: [(&str, MouseAction, bool, _); 4] = [
        (
            " Go ",
            MouseAction::SubmitSearch,
            !state.search.input.trim().is_empty(),
            theme.success,
        ),
        (
            "Undo",
            MouseAction::UndoSearchInput,
            state.search.can_undo(),
            theme.accent,
        ),
        (
            "Redo",
            MouseAction::RedoSearchInput,
            state.search.can_redo(),
            theme.accent,
        ),
        (
            "Clear",
            MouseAction::ClearSearchInput,
            !state.search.input.is_empty(),
            theme.danger,
        ),
    ];
    for (i, (label, action, enabled, color)) in act_defs.into_iter().enumerate() {
        let chip = format!("[{label}]");
        let w = chip.len() as u16;
        if ax + w <= act_inner.right() {
            state.regions.push_button(Rect::new(ax, ay, w, 1), action);
            let style = if enabled {
                Style::default().fg(color).add_modifier(Modifier::BOLD)
            } else {
                theme.muted_style()
            };
            act_spans.push(Span::styled(chip, style));
            ax = ax.saturating_add(w);
            if i < 3 && ax < act_inner.right() {
                act_spans.push(Span::raw(" "));
                ax = ax.saturating_add(1);
            }
        }
    }
    frame.render_widget(Paragraph::new(Line::from(act_spans)), act_inner);

    let mut x = chunks[1].x;
    let y = chunks[1].y;
    let mut filter_spans: Vec<Span<'_>> = Vec::new();

    // Navigation: Back & Forward
    let back_label = if state.search.back_stack.len() > 1 {
        format!(" [< Back ({})]", state.search.back_stack.len())
    } else {
        " [< Back]".to_string()
    };
    let back_w = back_label.len() as u16;
    state
        .regions
        .push_button(Rect::new(x, y, back_w, 1), MouseAction::SearchBack);
    filter_spans.push(Span::styled(
        back_label,
        if state.search.can_go_back() {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            theme.muted_style()
        },
    ));
    x = x.saturating_add(back_w);

    if state.search.can_go_forward() {
        let fwd_label = " [>]";
        let fwd_w = fwd_label.len() as u16;
        state
            .regions
            .push_button(Rect::new(x, y, fwd_w, 1), MouseAction::SearchForward);
        filter_spans.push(Span::styled(
            fwd_label,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
        x = x.saturating_add(fwd_w);
    }

    let mut add_chip = |label: String, value: &str, action: MouseAction, color| {
        let val_text = value.to_string();
        let chip_w = (label.len() + val_text.len()) as u16;
        state
            .regions
            .push_button(Rect::new(x, y, chip_w, 1), action);
        x = x.saturating_add(chip_w);
        filter_spans.push(Span::styled(label, theme.muted_style()));
        filter_spans.push(Span::styled(val_text, Style::default().fg(color)));
    };
    add_chip(
        "  [s]ort: ".to_string(),
        state.search.sort.label(),
        MouseAction::CycleSearchSort,
        theme.info,
    );
    add_chip(
        "  [u]p: ".to_string(),
        state.search.upload_date.label(),
        MouseAction::CycleSearchUploadDate,
        theme.info,
    );
    add_chip(
        "  [t]ype: ".to_string(),
        state.search.kind.label(),
        MouseAction::CycleSearchKind,
        theme.info,
    );
    add_chip(
        "  [l]en: ".to_string(),
        state.search.duration.label(),
        MouseAction::CycleSearchDuration,
        theme.info,
    );
    if state.search.has_non_default_filters() {
        let gap = "  ";
        let reset = "[r] Reset";
        filter_spans.push(Span::raw(gap));
        x = x.saturating_add(gap.len() as u16);
        state.regions.push_button(
            Rect::new(x, y, reset.len() as u16, 1),
            MouseAction::ResetSearchFilters,
        );
        x = x.saturating_add(reset.len() as u16);
        filter_spans.push(Span::styled(reset, Style::default().fg(theme.warning)));
    }
    if state.search.mode == FeedMode::Browse {
        if let Some(title) = &state.search.page_title {
            let prefix = "  | ";
            filter_spans.push(Span::styled(prefix, theme.muted_style()));
            filter_spans.push(Span::styled(
                title.as_str(),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ));
            x = x.saturating_add((prefix.len() + title.len()) as u16);
        }
    }
    if state.search.loading {
        filter_spans.push(Span::styled(
            format!("  {} Loading...", theme.spinner_frame(state.tick)),
            Style::default().fg(theme.warning),
        ));
    } else if !state.search.results.is_empty() {
        let gap = "  ";
        filter_spans.push(Span::raw(gap));
        x = x.saturating_add(gap.len() as u16);
        let sq_label = if !state.search.multi_selected.is_empty() {
            format!("[+SQ ({})]", state.search.multi_selected.len())
        } else {
            "[+SQ]".to_string()
        };
        state.regions.push_button(
            Rect::new(x, y, sq_label.len() as u16, 1),
            MouseAction::AddSearchToSq,
        );
        x = x.saturating_add(sq_label.len() as u16);
        filter_spans.push(Span::styled(
            sq_label,
            Style::default()
                .fg(theme.success)
                .add_modifier(Modifier::BOLD),
        ));
        let gap_a = " ";
        filter_spans.push(Span::raw(gap_a));
        x = x.saturating_add(gap_a.len() as u16);
        let all_btn = "[a]All";
        state.regions.push_button(
            Rect::new(x, y, all_btn.len() as u16, 1),
            MouseAction::SelectAllSearchResults,
        );
        x = x.saturating_add(all_btn.len() as u16);
        filter_spans.push(Span::styled(all_btn, Style::default().fg(theme.accent)));

        if !state.search.multi_selected.is_empty() {
            let gap2 = " ";
            filter_spans.push(Span::raw(gap2));
            x = x.saturating_add(gap2.len() as u16);
            let q_label = format!("[d]DL ({})", state.search.multi_selected.len());
            state.regions.push_button(
                Rect::new(x, y, q_label.len() as u16, 1),
                MouseAction::QueueSearchSelection,
            );
            x = x.saturating_add(q_label.len() as u16);
            filter_spans.push(Span::styled(q_label, Style::default().fg(theme.info)));
            let gap3 = " ";
            filter_spans.push(Span::raw(gap3));
            x = x.saturating_add(gap3.len() as u16);
            let clr = "[Unmark]";
            state.regions.push_button(
                Rect::new(x, y, clr.len() as u16, 1),
                MouseAction::ClearSearchMarks,
            );
            x = x.saturating_add(clr.len() as u16);
            filter_spans.push(Span::styled(clr, theme.muted_style()));
        }
        let gap_p = " ";
        let p_btn = if state.show_search_preview {
            "[p]Hide"
        } else {
            "[p]Thumb"
        };
        if x + gap_p.len() as u16 + p_btn.len() as u16 <= chunks[1].right() {
            filter_spans.push(Span::raw(gap_p));
            x = x.saturating_add(gap_p.len() as u16);
            state.regions.push_button(
                Rect::new(x, y, p_btn.len() as u16, 1),
                MouseAction::ToggleSearchPreview,
            );
            filter_spans.push(Span::styled(p_btn, theme.muted_style()));
        }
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
                Cell::from(shape_display(&card.title, ar)),
                Cell::from(shape_display(
                    card.channel_name.as_deref().unwrap_or(""),
                    ar,
                )),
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

    let has_more = state.search.continuation.is_some();
    let main_area = if state.show_search_preview && chunks[2].width >= 104 {
        let preview_w = if chunks[2].width >= 120 { 44 } else { 36 };
        let split = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(60), Constraint::Length(preview_w)])
            .split(chunks[2]);
        draw_preview_pane(frame, split[1], state, theme);
        split[0]
    } else {
        chunks[2]
    };

    let (table_area, more_area) = if has_more && main_area.height >= 6 {
        let v = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(4), Constraint::Length(1)])
            .split(main_area);
        (v[0], Some(v[1]))
    } else {
        (main_area, None)
    };

    let inner = Rect::new(
        table_area.x + 1,
        table_area.y + 2,
        table_area.width.saturating_sub(2),
        table_area.height.saturating_sub(3),
    );
    let mut table_state = TableState::default().with_selected(Some(state.search.selected));
    frame.render_stateful_widget(table, table_area, &mut table_state);
    state.regions.list_area = Some(inner);
    state.regions.list_row_height = 1;
    state.regions.list_offset = table_state.offset();

    if let Some(m_rect) = more_area {
        let label = format!(
            " [n] Load More Results (showing {}) ",
            state.search.results.len()
        );
        let style = Style::default()
            .fg(theme.bg_selected)
            .bg(theme.accent)
            .add_modifier(Modifier::BOLD);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(label, style))),
            m_rect,
        );
        state
            .regions
            .push_button(m_rect, MouseAction::LoadMoreResults);
    }
}

fn draw_preview_pane(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(theme.accent_dim))
        .title(Span::styled(" Preview ", theme.muted_style()));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let Some(card) = state.search.selected_card() else {
        frame.render_widget(
            Paragraph::new("Select a result").style(theme.muted_style()),
            inner,
        );
        return;
    };

    let thumb_h = inner.height.saturating_sub(5).clamp(5, 14);
    let parts = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(thumb_h), Constraint::Min(3)])
        .split(inner);

    if theme.ascii {
        frame.render_widget(
            Paragraph::new("[thumbnail]\n(disabled with --ascii)").style(theme.muted_style()),
            parts[0],
        );
    } else if let Some(url) = thumbs::pick_thumbnail_url(&card.thumbnails) {
        match state.thumbs.get(url) {
            Some(Some(cached)) => {
                let lines = cached.render_half_blocks(parts[0].width, parts[0].height);
                frame.render_widget(Paragraph::new(lines), parts[0]);
            }
            Some(None) => {
                frame.render_widget(
                    Paragraph::new("[thumbnail unavailable]").style(theme.muted_style()),
                    parts[0],
                );
            }
            None => {
                frame.render_widget(
                    Paragraph::new(format!(
                        "{} loading preview...",
                        theme.spinner_frame(state.tick)
                    ))
                    .style(theme.muted_style()),
                    parts[0],
                );
            }
        }
    } else {
        frame.render_widget(
            Paragraph::new("[no thumbnail]").style(theme.muted_style()),
            parts[0],
        );
    }

    let ar = state.settings.arabic_shaping;
    let meta = vec![
        Line::from(Span::styled(
            shape_display(&card.title, ar),
            Style::default()
                .fg(theme.fg_primary)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            shape_display(card.channel_name.as_deref().unwrap_or("—"), ar),
            Style::default().fg(theme.info),
        )),
        Line::from(Span::styled(
            format!(
                "{}  |  {}  |  {}",
                card.view_count_text.as_deref().unwrap_or("—"),
                card.duration_text.as_deref().unwrap_or("—"),
                card.subtitle.as_deref().unwrap_or("")
            ),
            theme.muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(meta).wrap(Wrap { trim: true }), parts[1]);
}
