//! Modern Setup Queue (SQ / Chain Install) tab with pill controls and multi-format badges.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState};
use ratatui::Frame;

use crate::app::{AppState, MouseAction};
use crate::bidi::shape_display;
use crate::theme::Theme;

pub fn draw(frame: &mut Frame, area: Rect, state: &mut AppState, theme: &Theme) {
    let total_jobs = state.sq_total_jobs();
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(if total_jobs > 0 {
            theme.accent_alt
        } else {
            theme.border_idle
        }))
        .style(theme.panel_style())
        .title(Span::styled(
            format!(
                " Setup Queue / Chain Install  •  {} video(s) / {total_jobs} job(s) ",
                state.sq.len()
            ),
            theme.title_style(),
        ));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(4),
        ])
        .split(inner);

    // Row 0: Hero start button + execution mode + bulk preset pills.
    let mut x = chunks[0].x + 1;
    let y = chunks[0].y;
    let mut top_spans: Vec<Span<'_>> = vec![Span::raw(" ")];
    let start_label = format!(" > Start ({total_jobs}) ");
    let start_style = if total_jobs > 0 {
        theme.pill(
            if theme.ascii {
                Color::Black
            } else {
                theme.bg_canvas
            },
            theme.success,
            true,
        )
    } else {
        theme.pill(theme.fg_muted, theme.bg_elevated, false)
    };
    state.regions.push_button(
        Rect::new(x, y, start_label.len() as u16, 1),
        MouseAction::SqStartQueue,
    );
    x = x.saturating_add(start_label.len() as u16 + 1);
    top_spans.push(Span::styled(start_label, start_style));
    top_spans.push(Span::raw(" "));

    let mode_label = format!(" Mode: {} ", state.exec_mode.label());
    state.regions.push_button(
        Rect::new(x, y, mode_label.len() as u16, 1),
        MouseAction::SqCycleMode,
    );
    x = x.saturating_add(mode_label.len() as u16 + 2);
    top_spans.push(Span::styled(
        mode_label,
        theme.pill(theme.accent_alt, theme.bg_elevated, true),
    ));
    top_spans.push(Span::styled("  All: ", theme.muted_style()));
    x = x.saturating_add("All: ".len() as u16);

    for preset in ["best", "1080p", "720p", "audio"] {
        let chip = format!(" {preset} ");
        let w = chip.len() as u16;
        if x + w <= chunks[0].right() {
            state
                .regions
                .push_button(Rect::new(x, y, w, 1), MouseAction::SqApplyAll(preset));
            top_spans.push(Span::styled(
                chip,
                theme.pill(theme.info, theme.bg_elevated, false),
            ));
            top_spans.push(Span::raw(" "));
            x = x.saturating_add(w + 1);
        }
    }
    let clr = " Clear SQ ";
    if x + clr.len() as u16 <= chunks[0].right() {
        state
            .regions
            .push_button(Rect::new(x, y, clr.len() as u16, 1), MouseAction::SqClear);
        top_spans.push(Span::styled(
            clr,
            theme.pill(theme.danger, theme.bg_elevated, false),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(top_spans)), chunks[0]);

    // Row 1: Selected-item multi-format & reorder pills.
    let mut ix = chunks[1].x + 1;
    let iy = chunks[1].y;
    let mut item_spans: Vec<Span<'_>> = vec![Span::styled(" Item: ", theme.muted_style())];
    ix = ix.saturating_add("Item: ".len() as u16);
    let item_btns: [(&str, MouseAction, Color); 10] = [
        (" +1080p ", MouseAction::SqAddFormat("1080p"), theme.accent),
        (" +720p ", MouseAction::SqAddFormat("720p"), theme.accent),
        (" +360p ", MouseAction::SqAddFormat("360p"), theme.accent),
        (" +audio ", MouseAction::SqAddFormat("audio"), theme.info),
        (" -last ", MouseAction::SqRemoveLastFormat, theme.warning),
        (" Subs ", MouseAction::SqToggleSubs, theme.success),
        (" Info ", MouseAction::SqInspectSelected, theme.accent_alt),
        (" Up ", MouseAction::SqMoveUp, theme.fg_primary),
        (" Dn ", MouseAction::SqMoveDown, theme.fg_primary),
        (" Remove ", MouseAction::SqRemoveSelected, theme.danger),
    ];
    for (label, action, fg) in item_btns {
        let w = label.len() as u16;
        if ix + w <= chunks[1].right() {
            state.regions.push_button(Rect::new(ix, iy, w, 1), action);
            item_spans.push(Span::styled(label, theme.pill(fg, theme.bg_elevated, true)));
            item_spans.push(Span::raw(" "));
            ix = ix.saturating_add(w + 1);
        }
    }
    frame.render_widget(Paragraph::new(Line::from(item_spans)), chunks[1]);

    if state.sq.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(""),
                Line::from(Span::styled(
                    "   Setup Queue is empty.",
                    Style::default()
                        .fg(theme.fg_secondary)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    "   In Search, mark videos (Space / click checkbox / 'a' all) and click [+SQ] or press Shift-D.",
                    theme.muted_style(),
                )),
                Line::from(Span::styled(
                    "   In Info, press Shift-D or click [S +SQ] to stack multiple formats onto one video.",
                    theme.muted_style(),
                )),
            ]),
            chunks[3],
        );
        return;
    }

    let ar = state.settings.arabic_shaping;
    let header = Row::new(["#", "Title", "Time", "Views", "Formats", "Subs"]).style(
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    );
    let rows: Vec<Row> = state
        .sq
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let fmts = item
                .formats
                .iter()
                .map(|f| format!("[{}]", f.label))
                .collect::<Vec<_>>()
                .join(" ");
            Row::new([
                Cell::from(format!("{}", idx + 1)).style(Style::default().fg(theme.fg_muted)),
                Cell::from(shape_display(&item.title, ar)),
                Cell::from(item.duration_text.as_deref().unwrap_or("—"))
                    .style(Style::default().fg(theme.fg_secondary)),
                Cell::from(item.view_count_text.as_deref().unwrap_or("—"))
                    .style(Style::default().fg(theme.accent)),
                Cell::from(fmts).style(Style::default().fg(theme.info)),
                Cell::from(if item.write_subs { " yes " } else { " no " }).style(
                    if item.write_subs {
                        theme.pill(
                            if theme.ascii {
                                Color::Black
                            } else {
                                theme.bg_canvas
                            },
                            theme.success,
                            true,
                        )
                    } else {
                        theme.muted_style()
                    },
                ),
            ])
            .style(Style::default().bg(theme.row_bg(idx)))
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(3),
            Constraint::Percentage(40),
            Constraint::Length(8),
            Constraint::Length(12),
            Constraint::Percentage(33),
            Constraint::Length(6),
        ],
    )
    .header(header)
    .row_highlight_style(theme.selected_style())
    .highlight_symbol(theme.highlight_symbol());

    let table_inner = Rect::new(
        chunks[3].x,
        chunks[3].y + 1,
        chunks[3].width,
        chunks[3].height.saturating_sub(1),
    );
    let mut table_state = TableState::default().with_selected(Some(state.sq_selected));
    frame.render_stateful_widget(table, chunks[3], &mut table_state);
    state.regions.list_area = Some(table_inner);
    state.regions.list_row_height = 1;
    state.regions.list_offset = table_state.offset();
}
