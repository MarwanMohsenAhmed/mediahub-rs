//! Setup Queue (SQ / Chain Install) tab for staging multiple videos and multiple formats
//! before running downloads sequentially (1-by-1) or in small parallel batches.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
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
        .border_style(Style::default().fg(theme.accent_dim))
        .title(Span::styled(
            format!(
                " Setup Queue / Chain Install ({} video(s), {total_jobs} job(s)) ",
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
            Constraint::Min(4),
        ])
        .split(inner);

    // Row 0: Chain execution & bulk preset actions.
    let mut x = chunks[0].x;
    let y = chunks[0].y;
    let mut top_spans: Vec<Span<'_>> = Vec::new();
    let start_label = format!(" [> Start ({total_jobs})]");
    let start_style = if total_jobs > 0 {
        Style::default()
            .fg(theme.success)
            .add_modifier(Modifier::BOLD)
    } else {
        theme.muted_style()
    };
    state.regions.push_button(
        Rect::new(x, y, start_label.len() as u16, 1),
        MouseAction::SqStartQueue,
    );
    x = x.saturating_add(start_label.len() as u16);
    top_spans.push(Span::styled(start_label, start_style));

    let mode_label = format!("  [Mode: {}]", state.exec_mode.label());
    state.regions.push_button(
        Rect::new(x, y, mode_label.len() as u16, 1),
        MouseAction::SqCycleMode,
    );
    x = x.saturating_add(mode_label.len() as u16);
    top_spans.push(Span::styled(mode_label, Style::default().fg(theme.warning)));

    let sep = "  | All: ";
    top_spans.push(Span::styled(sep, theme.muted_style()));
    x = x.saturating_add(sep.len() as u16);
    for preset in ["best", "1080p", "720p", "audio"] {
        let chip = format!("[{preset}]");
        let w = chip.len() as u16;
        if x + w <= chunks[0].right() {
            state
                .regions
                .push_button(Rect::new(x, y, w, 1), MouseAction::SqApplyAll(preset));
            top_spans.push(Span::styled(chip, Style::default().fg(theme.info)));
            x = x.saturating_add(w);
            if x < chunks[0].right() {
                top_spans.push(Span::raw(" "));
                x = x.saturating_add(1);
            }
        }
    }
    let clr = " [Clear SQ]";
    if x + clr.len() as u16 <= chunks[0].right() {
        state
            .regions
            .push_button(Rect::new(x, y, clr.len() as u16, 1), MouseAction::SqClear);
        top_spans.push(Span::styled(clr, Style::default().fg(theme.danger)));
    }
    frame.render_widget(Paragraph::new(Line::from(top_spans)), chunks[0]);

    // Row 1: Selected-item multi-format & reorder actions.
    let mut ix = chunks[1].x;
    let iy = chunks[1].y;
    let mut item_spans: Vec<Span<'_>> = vec![Span::styled(" Item: ", theme.muted_style())];
    ix = ix.saturating_add(" Item: ".len() as u16);
    let item_btns: [(&str, MouseAction, _); 9] = [
        ("[+1080p]", MouseAction::SqAddFormat("1080p"), theme.accent),
        ("[+720p]", MouseAction::SqAddFormat("720p"), theme.accent),
        ("[+360p]", MouseAction::SqAddFormat("360p"), theme.accent),
        ("[+audio]", MouseAction::SqAddFormat("audio"), theme.accent),
        ("[-last]", MouseAction::SqRemoveLastFormat, theme.warning),
        ("[Subs]", MouseAction::SqToggleSubs, theme.info),
        ("[Info]", MouseAction::SqInspectSelected, theme.success),
        ("[Up]", MouseAction::SqMoveUp, theme.fg_primary),
        ("[Dn]", MouseAction::SqMoveDown, theme.fg_primary),
    ];
    for (label, action, color) in item_btns {
        let w = label.len() as u16;
        if ix + w <= chunks[1].right() {
            state.regions.push_button(Rect::new(ix, iy, w, 1), action);
            item_spans.push(Span::styled(label, Style::default().fg(color)));
            ix = ix.saturating_add(w);
            if ix < chunks[1].right() {
                item_spans.push(Span::raw(" "));
                ix = ix.saturating_add(1);
            }
        }
    }
    let rm = "[x]";
    if ix + rm.len() as u16 <= chunks[1].right() {
        state.regions.push_button(
            Rect::new(ix, iy, rm.len() as u16, 1),
            MouseAction::SqRemoveSelected,
        );
        item_spans.push(Span::styled(rm, Style::default().fg(theme.danger)));
    }
    frame.render_widget(Paragraph::new(Line::from(item_spans)), chunks[1]);

    if state.sq.is_empty() {
        frame.render_widget(
            Paragraph::new(
                " Setup Queue is empty.\n In Search, mark videos (Space / click checkbox / 'a' all) and click [+SQ] or press Shift-D.\n In Info, press Shift-D or click [+SQ] to stack multiple formats per video.",
            )
            .style(theme.muted_style()),
            chunks[2],
        );
        return;
    }

    let header = Row::new(["#", "Title", "Time", "Views", "Formats", "Subs"]).style(
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    );
    let ar = state.settings.arabic_shaping;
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
                Cell::from(format!("{}", idx + 1)),
                Cell::from(shape_display(&item.title, ar)),
                Cell::from(item.duration_text.as_deref().unwrap_or("—")),
                Cell::from(item.view_count_text.as_deref().unwrap_or("—")),
                Cell::from(fmts).style(Style::default().fg(theme.info)),
                Cell::from(if item.write_subs { "yes" } else { "no" }).style(if item.write_subs {
                    Style::default().fg(theme.success)
                } else {
                    theme.muted_style()
                }),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(3),
            Constraint::Percentage(40),
            Constraint::Length(8),
            Constraint::Length(12),
            Constraint::Percentage(34),
            Constraint::Length(5),
        ],
    )
    .header(header)
    .row_highlight_style(theme.selected_style())
    .highlight_symbol(theme.highlight_symbol());

    let table_inner = Rect::new(
        chunks[2].x,
        chunks[2].y + 1,
        chunks[2].width,
        chunks[2].height.saturating_sub(1),
    );
    let mut table_state = TableState::default().with_selected(Some(state.sq_selected));
    frame.render_stateful_widget(table, chunks[2], &mut table_state);
    state.regions.list_area = Some(table_inner);
    state.regions.list_row_height = 1;
    state.regions.list_offset = table_state.offset();
}
