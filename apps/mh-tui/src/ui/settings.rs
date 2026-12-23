//! Interactive Settings view (output dir, container, codecs, subs, weak-pc, concurrency, rate).

use ratatui::layout::{Constraint, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Borders, Cell, Row, Table, TableState};
use ratatui::Frame;

use crate::app::{AppState, InputMode, SettingField};
use crate::theme::Theme;

pub fn draw(frame: &mut Frame, area: Rect, state: &mut AppState, theme: &Theme) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(theme.accent_dim))
        .title(settings_title(theme));

    let editing = state.input_mode == InputMode::Editing;
    let rows: Vec<Row> = SettingField::ALL
        .iter()
        .enumerate()
        .map(|(idx, field)| {
            let is_editing_row = editing && idx == state.settings.selected;
            let value = if is_editing_row {
                format!("{}_", state.settings.edit_buffer)
            } else {
                match field {
                    SettingField::OutputDir => state.settings.output_dir.clone(),
                    SettingField::MergeFormat => {
                        format!("{:?}", state.settings.merge_format).to_ascii_lowercase()
                    }
                    SettingField::AudioCodec => {
                        format!("{:?}", state.settings.audio_codec).to_ascii_lowercase()
                    }
                    SettingField::AudioLang => {
                        if state.settings.audio_lang.is_empty() {
                            "(default)".to_string()
                        } else {
                            state.settings.audio_lang.clone()
                        }
                    }
                    SettingField::WriteSubs => on_off(state.settings.write_subs).to_string(),
                    SettingField::WriteAutoSubs => {
                        on_off(state.settings.write_auto_subs).to_string()
                    }
                    SettingField::SubLangs => state.settings.sub_langs.clone(),
                    SettingField::SubFormat => state.settings.sub_format.clone(),
                    SettingField::WeakPc => on_off(state.settings.weak_pc).to_string(),
                    SettingField::Concurrency => state.settings.concurrency.to_string(),
                    SettingField::RateLimitMbps => {
                        if state.settings.rate_limit_mib_s == 0 {
                            "unlimited".to_string()
                        } else {
                            format!("{} MiB/s", state.settings.rate_limit_mib_s)
                        }
                    }
                    SettingField::InitialSearchLimit => {
                        format!("{} videos", state.settings.initial_search_limit)
                    }
                    SettingField::ArabicShaping => {
                        on_off(state.settings.arabic_shaping).to_string()
                    }
                }
            };
            let val_style = if is_editing_row {
                Style::default()
                    .fg(theme.warning)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.info)
            };
            Row::new([
                Cell::from(field.label()),
                Cell::from(value).style(val_style),
                Cell::from(match field {
                    SettingField::AudioLang => "Enter (blank=auto, e.g. en)",
                    SettingField::InitialSearchLimit => "h/l or Space (20..100)",
                    SettingField::ArabicShaping => "On for Windows/conhost",
                    _ if field.is_text() => "Enter to edit",
                    _ => "h/l or Space",
                })
                .style(theme.muted_style()),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(26),
            Constraint::Percentage(42),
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

fn settings_title(theme: &Theme) -> ratatui::text::Span<'static> {
    ratatui::text::Span::styled(
        " Settings (applies to newly queued jobs) ",
        theme.title_style(),
    )
}

fn on_off(v: bool) -> &'static str {
    if v {
        "on"
    } else {
        "off"
    }
}
