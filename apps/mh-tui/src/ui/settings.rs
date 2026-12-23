//! Modern interactive Settings view with toggle pills and inline editing.

use ratatui::layout::{Constraint, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Block, Borders, Cell, Row, Table, TableState};
use ratatui::Frame;

use crate::app::{AppState, InputMode, SettingField};
use crate::theme::Theme;

pub fn draw(frame: &mut Frame, area: Rect, state: &mut AppState, theme: &Theme) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(theme.border_idle))
        .style(theme.panel_style())
        .title(Span::styled(
            " Settings  •  applies to newly queued jobs ",
            theme.title_style(),
        ));

    let editing = state.input_mode == InputMode::Editing;
    let rows: Vec<Row> = SettingField::ALL
        .iter()
        .enumerate()
        .map(|(idx, field)| {
            let is_editing_row = editing && idx == state.settings.selected;
            let val_cell = if is_editing_row {
                Cell::from(format!(" {}_ ", state.settings.edit_buffer)).style(theme.pill(
                    if theme.ascii {
                        Color::Black
                    } else {
                        theme.bg_canvas
                    },
                    theme.warning,
                    true,
                ))
            } else {
                match field {
                    SettingField::OutputDir => {
                        Cell::from(format!(" {} ", state.settings.output_dir))
                            .style(Style::default().fg(theme.info))
                    }
                    SettingField::MergeFormat => Cell::from(format!(
                        " {} ",
                        format!("{:?}", state.settings.merge_format).to_ascii_lowercase()
                    ))
                    .style(theme.pill(theme.accent, theme.bg_elevated, true)),
                    SettingField::AudioCodec => Cell::from(format!(
                        " {} ",
                        format!("{:?}", state.settings.audio_codec).to_ascii_lowercase()
                    ))
                    .style(theme.pill(
                        theme.accent_alt,
                        theme.bg_elevated,
                        true,
                    )),
                    SettingField::AudioLang => {
                        Cell::from(if state.settings.audio_lang.is_empty() {
                            " (default / auto) ".to_string()
                        } else {
                            format!(" {} ", state.settings.audio_lang)
                        })
                        .style(Style::default().fg(theme.info))
                    }
                    SettingField::WriteSubs => toggle_cell(state.settings.write_subs, theme),
                    SettingField::WriteAutoSubs => {
                        toggle_cell(state.settings.write_auto_subs, theme)
                    }
                    SettingField::SubLangs => Cell::from(format!(" {} ", state.settings.sub_langs))
                        .style(Style::default().fg(theme.info)),
                    SettingField::SubFormat => Cell::from(format!(
                        " {} ",
                        state.settings.sub_format
                    ))
                    .style(theme.pill(theme.accent, theme.bg_elevated, true)),
                    SettingField::WeakPc => toggle_cell(state.settings.weak_pc, theme),
                    SettingField::Concurrency => Cell::from(format!(
                        " {}x ",
                        state.settings.concurrency
                    ))
                    .style(theme.pill(theme.info, theme.bg_elevated, true)),
                    SettingField::RateLimitMbps => {
                        if state.settings.rate_limit_mib_s == 0 {
                            Cell::from(" unlimited ").style(theme.muted_style())
                        } else {
                            Cell::from(format!(" {} MiB/s ", state.settings.rate_limit_mib_s))
                                .style(theme.pill(theme.warning, theme.bg_elevated, true))
                        }
                    }
                    SettingField::InitialSearchLimit => {
                        Cell::from(format!(" {} videos ", state.settings.initial_search_limit))
                            .style(theme.pill(theme.accent, theme.bg_elevated, true))
                    }
                    SettingField::ArabicShaping => {
                        toggle_cell(state.settings.arabic_shaping, theme)
                    }
                    SettingField::ThumbMode => {
                        Cell::from(format!(" {} ", state.settings.thumb_mode.label()))
                            .style(theme.pill(theme.accent, theme.bg_elevated, true))
                    }
                }
            };
            let hint = match field {
                SettingField::AudioLang => "Enter (blank=auto, e.g. en)",
                SettingField::InitialSearchLimit => "h/l or Space (20..100)",
                SettingField::ArabicShaping => "On for Windows/conhost",
                SettingField::ThumbMode => "auto = HD Sixel if supported",
                _ if field.is_text() => "Enter to edit",
                _ => "h/l or Space",
            };
            Row::new([
                Cell::from(format!(" {}", field.label())).style(
                    Style::default().fg(theme.fg_primary).add_modifier(
                        if idx == state.settings.selected {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        },
                    ),
                ),
                val_cell,
                Cell::from(hint).style(theme.muted_style()),
            ])
            .style(Style::default().bg(theme.row_bg(idx)))
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(28),
            Constraint::Percentage(40),
            Constraint::Length(28),
        ],
    )
    .block(block)
    .row_highlight_style(theme.selected_style())
    .highlight_symbol(theme.highlight_symbol());

    let inner = Rect::new(
        area.x + 1,
        area.y + 1,
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    );
    let mut table_state = TableState::default().with_selected(Some(state.settings.selected));
    frame.render_stateful_widget(table, area, &mut table_state);
    state.regions.list_area = Some(inner);
    state.regions.list_row_height = 1;
    state.regions.list_offset = table_state.offset();
}

fn toggle_cell(enabled: bool, theme: &Theme) -> Cell<'static> {
    if enabled {
        let label = if theme.ascii { " ON " } else { " ● ON " };
        Cell::from(label).style(theme.pill(
            if theme.ascii {
                Color::Black
            } else {
                theme.bg_canvas
            },
            theme.success,
            true,
        ))
    } else {
        let label = if theme.ascii { " OFF " } else { " ○ OFF " };
        Cell::from(label).style(theme.pill(theme.fg_muted, theme.bg_elevated, false))
    }
}
