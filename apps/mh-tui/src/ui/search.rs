//! Modern unified Search, URL paste, Browse, and live Thumbnail Preview view.

use mh_types::MediaCardKind;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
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
        .constraints([Constraint::Min(20), Constraint::Length(32)])
        .split(chunks[0]);

    let editing = state.input_mode == InputMode::Editing;
    let border_color = if editing {
        theme.pulse_color(state.tick)
    } else {
        theme.border_idle
    };
    let input_block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(border_color))
        .style(theme.panel_style())
        .title(Span::styled(
            " Search query, YouTube URL / ID, or @channel / playlist ",
            if editing {
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme.muted_style()
            },
        ));
    let ar = state.settings.arabic_shaping;
    let has_arabic = ar && crate::bidi::contains_arabic(&state.search.input);
    let input_line = if state.search.input.is_empty() && !editing {
        Line::from(Span::styled(
            "Click here or press '/' to search or paste a URL...",
            theme.muted_style(),
        ))
    } else if editing && has_arabic {
        // Shape & reorder Arabic live while typing so RTL input is readable immediately.
        let shaped = shape_display(&state.search.input, true);
        let cursor_style = Style::default()
            .fg(if theme.ascii {
                Color::Black
            } else {
                theme.bg_canvas
            })
            .bg(theme.accent)
            .add_modifier(Modifier::BOLD);
        Line::from(vec![
            Span::styled(" ", cursor_style),
            Span::styled(shaped, Style::default().fg(theme.fg_primary)),
        ])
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
                    .fg(if theme.ascii {
                        Color::Black
                    } else {
                        theme.bg_canvas
                    })
                    .bg(theme.accent)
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
        .style(theme.panel_style())
        .title(Span::styled(" Actions ", theme.muted_style()));
    let act_inner = act_block.inner(input_cols[1]);
    frame.render_widget(act_block, input_cols[1]);

    let mut ax = act_inner.x;
    let ay = act_inner.y;
    let mut act_spans: Vec<Span<'_>> = Vec::new();
    let has_text = !state.search.input.trim().is_empty();
    let act_defs: [(&str, MouseAction, bool, Color, Color); 4] = [
        (
            "  Go  ",
            MouseAction::SubmitSearch,
            has_text,
            if has_text {
                if theme.ascii {
                    Color::Black
                } else {
                    theme.bg_canvas
                }
            } else {
                theme.fg_muted
            },
            if has_text {
                theme.success
            } else {
                theme.bg_elevated
            },
        ),
        (
            " Undo ",
            MouseAction::UndoSearchInput,
            state.search.can_undo(),
            if state.search.can_undo() {
                theme.accent
            } else {
                theme.fg_muted
            },
            theme.bg_elevated,
        ),
        (
            " Redo ",
            MouseAction::RedoSearchInput,
            state.search.can_redo(),
            if state.search.can_redo() {
                theme.accent
            } else {
                theme.fg_muted
            },
            theme.bg_elevated,
        ),
        (
            " Clear ",
            MouseAction::ClearSearchInput,
            !state.search.input.is_empty(),
            if !state.search.input.is_empty() {
                theme.danger
            } else {
                theme.fg_muted
            },
            theme.bg_elevated,
        ),
    ];
    for (i, (label, action, enabled, fg, bg)) in act_defs.into_iter().enumerate() {
        let w = label.len() as u16;
        if ax + w <= act_inner.right() {
            state.regions.push_button(Rect::new(ax, ay, w, 1), action);
            act_spans.push(Span::styled(label, theme.pill(fg, bg, enabled)));
            ax = ax.saturating_add(w);
            if i < 3 && ax < act_inner.right() {
                act_spans.push(Span::raw(" "));
                ax = ax.saturating_add(1);
            }
        }
    }
    frame.render_widget(Paragraph::new(Line::from(act_spans)), act_inner);

    // Sleek pill navigation & filter strip.
    let mut x = chunks[1].x + 1;
    let y = chunks[1].y;
    let mut filter_spans: Vec<Span<'_>> = vec![Span::raw(" ")];

    let back_label = if state.search.back_stack.len() > 1 {
        format!(" < Back ({}) ", state.search.back_stack.len())
    } else {
        " < Back ".to_string()
    };
    let back_w = back_label.len() as u16;
    state
        .regions
        .push_button(Rect::new(x, y, back_w, 1), MouseAction::SearchBack);
    filter_spans.push(Span::styled(
        back_label,
        theme.pill(
            if state.search.can_go_back() {
                theme.accent
            } else {
                theme.fg_muted
            },
            theme.bg_elevated,
            state.search.can_go_back(),
        ),
    ));
    x = x.saturating_add(back_w + 1);
    filter_spans.push(Span::raw(" "));

    if state.search.can_go_forward() {
        let fwd_label = " > ";
        let fwd_w = fwd_label.len() as u16;
        state
            .regions
            .push_button(Rect::new(x, y, fwd_w, 1), MouseAction::SearchForward);
        filter_spans.push(Span::styled(
            fwd_label,
            theme.pill(theme.accent, theme.bg_elevated, true),
        ));
        filter_spans.push(Span::raw(" "));
        x = x.saturating_add(fwd_w + 1);
    }

    let mut add_chip = |label: String, value: &str, action: MouseAction, active: bool| {
        let chip = format!(" {label}:{value} ");
        let chip_w = chip.len() as u16;
        if x + chip_w <= chunks[1].right() {
            state
                .regions
                .push_button(Rect::new(x, y, chip_w, 1), action);
            x = x.saturating_add(chip_w + 1);
            filter_spans.push(Span::styled(
                chip,
                theme.pill(
                    if active {
                        theme.accent
                    } else {
                        theme.fg_secondary
                    },
                    if active {
                        theme.bg_selected
                    } else {
                        theme.bg_elevated
                    },
                    active,
                ),
            ));
            filter_spans.push(Span::raw(" "));
        }
    };
    add_chip(
        "s".to_string(),
        state.search.sort.label(),
        MouseAction::CycleSearchSort,
        state.search.sort != crate::app::SortFilter::Relevance,
    );
    add_chip(
        "u".to_string(),
        state.search.upload_date.label(),
        MouseAction::CycleSearchUploadDate,
        state.search.upload_date != crate::app::UploadDateFilter::Any,
    );
    add_chip(
        "t".to_string(),
        state.search.kind.label(),
        MouseAction::CycleSearchKind,
        state.search.kind != crate::app::TypeFilter::All,
    );
    add_chip(
        "l".to_string(),
        state.search.duration.label(),
        MouseAction::CycleSearchDuration,
        state.search.duration != crate::app::DurationFilter::Any,
    );
    if state.search.has_non_default_filters() {
        let reset = " r Reset ";
        let w = reset.len() as u16;
        if x + w <= chunks[1].right() {
            state
                .regions
                .push_button(Rect::new(x, y, w, 1), MouseAction::ResetSearchFilters);
            x = x.saturating_add(w + 1);
            filter_spans.push(Span::styled(
                reset,
                theme.pill(theme.warning, theme.bg_elevated, true),
            ));
            filter_spans.push(Span::raw(" "));
        }
    }
    if state.search.loading {
        filter_spans.push(Span::styled(
            format!(" {} Loading... ", theme.spinner_frame(state.tick)),
            theme.pill(theme.warning, theme.bg_panel, true),
        ));
    } else if !state.search.results.is_empty() {
        let sq_label = if !state.search.multi_selected.is_empty() {
            format!(" +SQ ({}) ", state.search.multi_selected.len())
        } else {
            " +SQ ".to_string()
        };
        let sw = sq_label.len() as u16;
        if x + sw <= chunks[1].right() {
            state
                .regions
                .push_button(Rect::new(x, y, sw, 1), MouseAction::AddSearchToSq);
            x = x.saturating_add(sw + 1);
            filter_spans.push(Span::styled(
                sq_label,
                theme.pill(
                    if theme.ascii {
                        Color::Black
                    } else {
                        theme.bg_canvas
                    },
                    theme.success,
                    true,
                ),
            ));
            filter_spans.push(Span::raw(" "));
        }
        let all_btn = " a All ";
        let aw = all_btn.len() as u16;
        if x + aw <= chunks[1].right() {
            state
                .regions
                .push_button(Rect::new(x, y, aw, 1), MouseAction::SelectAllSearchResults);
            x = x.saturating_add(aw + 1);
            filter_spans.push(Span::styled(
                all_btn,
                theme.pill(theme.info, theme.bg_elevated, false),
            ));
            filter_spans.push(Span::raw(" "));
        }
        if !state.search.multi_selected.is_empty() {
            let q_label = format!(" d DL ({}) ", state.search.multi_selected.len());
            let qw = q_label.len() as u16;
            if x + qw <= chunks[1].right() {
                state
                    .regions
                    .push_button(Rect::new(x, y, qw, 1), MouseAction::QueueSearchSelection);
                x = x.saturating_add(qw + 1);
                filter_spans.push(Span::styled(
                    q_label,
                    theme.pill(theme.accent, theme.bg_elevated, true),
                ));
                filter_spans.push(Span::raw(" "));
            }
            let clr = " Unmark ";
            let cw = clr.len() as u16;
            if x + cw <= chunks[1].right() {
                state
                    .regions
                    .push_button(Rect::new(x, y, cw, 1), MouseAction::ClearSearchMarks);
                x = x.saturating_add(cw + 1);
                filter_spans.push(Span::styled(
                    clr,
                    theme.pill(theme.fg_muted, theme.bg_elevated, false),
                ));
                filter_spans.push(Span::raw(" "));
            }
        }
        let p_btn = if state.show_search_preview {
            " p Hide "
        } else {
            " p Thumb "
        };
        let pw = p_btn.len() as u16;
        if x + pw <= chunks[1].right() {
            state
                .regions
                .push_button(Rect::new(x, y, pw, 1), MouseAction::ToggleSearchPreview);
            filter_spans.push(Span::styled(
                p_btn,
                theme.pill(theme.fg_secondary, theme.bg_elevated, false),
            ));
        }
    }
    frame.render_widget(Paragraph::new(Line::from(filter_spans)), chunks[1]);

    let title = match state.search.mode {
        FeedMode::Search => format!(" Results ({}) ", state.search.results.len()),
        FeedMode::Browse => {
            if let Some(t) = &state.search.page_title {
                format!(
                    " {} ({}) ",
                    shape_display(t, ar),
                    state.search.results.len()
                )
            } else {
                format!(" Browse ({}) ", state.search.results.len())
            }
        }
    };
    let table_block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(theme.border_idle))
        .style(theme.panel_style())
        .title(Span::styled(title, theme.title_style()));

    if state.search.results.is_empty() {
        let msg = if state.search.loading {
            Line::from(vec![
                Span::styled(
                    format!("\n   {} ", theme.spinner_frame(state.tick)),
                    Style::default().fg(theme.accent),
                ),
                Span::styled(
                    "Fetching results from YouTube...",
                    Style::default().fg(theme.fg_primary),
                ),
            ])
        } else {
            Line::from(Span::styled(
                "   Type a query, paste a YouTube URL/ID, or enter @channel and press Enter.",
                theme.muted_style(),
            ))
        };
        frame.render_widget(
            Paragraph::new(vec![Line::from(""), msg]).block(table_block),
            chunks[2],
        );
        return;
    }

    let header = Row::new(["", "Type", "Title", "Channel", "Time", "Views"]).style(
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    );

    let rows: Vec<Row> = state
        .search
        .results
        .iter()
        .enumerate()
        .map(|(idx, card)| {
            let marked = state.search.multi_selected.contains(&idx);
            let mark = if marked {
                theme.checked_glyph()
            } else {
                theme.unchecked_glyph()
            };
            let (kind_str, kind_fg) = match card.kind {
                MediaCardKind::Video => (" VID ", theme.accent),
                MediaCardKind::Live => (" LIVE", theme.danger),
                MediaCardKind::Channel => (" CH  ", theme.warning),
                MediaCardKind::Playlist => (" PL  ", theme.success),
            };
            Row::new([
                Cell::from(mark).style(Style::default().fg(if marked {
                    theme.success
                } else {
                    theme.fg_muted
                })),
                Cell::from(kind_str).style(theme.pill(kind_fg, theme.bg_elevated, true)),
                Cell::from(shape_display(&card.title, ar)),
                Cell::from(shape_display(
                    card.channel_name.as_deref().unwrap_or(""),
                    ar,
                ))
                .style(Style::default().fg(theme.info)),
                Cell::from(card.duration_text.as_deref().unwrap_or(""))
                    .style(Style::default().fg(theme.fg_secondary)),
                Cell::from(card.view_count_text.as_deref().unwrap_or(""))
                    .style(Style::default().fg(theme.accent)),
            ])
            .style(Style::default().bg(theme.row_bg(idx)))
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(3),
            Constraint::Length(5),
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
    let preview_area = if state.show_search_preview && chunks[2].width >= 104 {
        let preview_w = if chunks[2].width >= 120 { 44 } else { 36 };
        let split = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(60), Constraint::Length(preview_w)])
            .split(chunks[2]);
        Some((split[0], split[1]))
    } else {
        None
    };
    let main_area = preview_area.map(|(m, _)| m).unwrap_or(chunks[2]);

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

    if let Some((_, p_area)) = preview_area {
        draw_preview_pane(frame, p_area, state, theme);
    }

    if let Some(m_rect) = more_area {
        let label = format!(
            "  {}  [n] Load More Results (showing {}) ",
            theme.brand_emblem(),
            state.search.results.len()
        );
        let style = theme.pill(
            if theme.ascii {
                Color::Black
            } else {
                theme.bg_canvas
            },
            theme.accent,
            true,
        );
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(label, style))).style(style),
            m_rect,
        );
        state
            .regions
            .push_button(m_rect, MouseAction::LoadMoreResults);
    }
}

fn draw_preview_pane(frame: &mut Frame, area: Rect, state: &mut AppState, theme: &Theme) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(theme.border_idle))
        .style(theme.panel_style())
        .title(Span::styled(" Preview ", theme.title_style()));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let Some(card) = state.search.selected_card() else {
        frame.render_widget(
            Paragraph::new("Select a result").style(theme.muted_style()),
            inner,
        );
        return;
    };

    let thumb_h = inner.height.saturating_sub(6).clamp(5, 14);
    let parts = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(thumb_h),
            Constraint::Length(1),
            Constraint::Min(3),
        ])
        .split(inner);

    if state.settings.thumb_mode == thumbs::ThumbMode::Off {
        frame.render_widget(
            Paragraph::new("[thumbnails off]").style(theme.muted_style()),
            parts[0],
        );
    } else if theme.ascii {
        frame.render_widget(
            Paragraph::new("[thumbnail]\n(disabled with --ascii)").style(theme.muted_style()),
            parts[0],
        );
    } else if let Some(url) = thumbs::pick_thumbnail_url(&card.thumbnails) {
        let use_sixel = state.settings.thumb_mode.uses_sixel(theme.ascii) && state.modal.is_none();
        match state.thumbs.get(url) {
            Some(Some(cached)) => {
                if use_sixel {
                    state.regions.thumb_slot = Some((parts[0], url.to_string()));
                } else {
                    let lines = cached.render_half_blocks(parts[0].width, parts[0].height);
                    frame.render_widget(Paragraph::new(lines), parts[0]);
                }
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
        Line::from(""),
        Line::from(vec![Span::styled(
            format!(
                " {} ",
                shape_display(card.channel_name.as_deref().unwrap_or("—"), ar)
            ),
            theme.pill(theme.info, theme.bg_elevated, true),
        )]),
        Line::from(vec![
            Span::styled(
                format!(" {} ", card.view_count_text.as_deref().unwrap_or("—")),
                theme.pill(theme.accent, theme.bg_elevated, false),
            ),
            Span::raw(" "),
            Span::styled(
                format!(" {} ", card.duration_text.as_deref().unwrap_or("—")),
                theme.pill(theme.fg_secondary, theme.bg_elevated, false),
            ),
        ]),
    ];
    frame.render_widget(Paragraph::new(meta).wrap(Wrap { trim: true }), parts[2]);
}
