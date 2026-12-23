//! Modern video hero metadata card, stat pills, thumbnail preview, and format picker.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState, Wrap};
use ratatui::Frame;

use crate::app::{format_bytes, format_compact_count, format_duration, AppState, MouseAction};
use crate::bidi::shape_display;
use crate::theme::Theme;
use crate::thumbs;

pub fn draw(frame: &mut Frame, area: Rect, state: &mut AppState, theme: &Theme) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(theme.border_idle))
        .style(theme.panel_style())
        .title(Span::styled(" Video Info & Formats ", theme.title_style()));

    if state.info.loading {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(""),
                Line::from(vec![
                    Span::styled(
                        format!("   {} ", theme.spinner_frame(state.tick)),
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled(
                        "Extracting video metadata, likes, chapters & streams...",
                        Style::default().fg(theme.fg_primary),
                    ),
                ]),
            ])
            .block(block),
            area,
        );
        return;
    }

    let Some(result) = &state.info.result else {
        frame.render_widget(
            Paragraph::new(
                "\n   No video loaded yet.\n   Open a video from Search (Enter / double-click) or paste a URL / ID.",
            )
            .style(theme.muted_style())
            .block(block),
            area,
        );
        return;
    };

    let show_thumb = !theme.ascii
        && state.settings.thumb_mode != thumbs::ThumbMode::Off
        && area.width >= 88
        && !result.item.thumbnails.is_empty();
    let header_h = if show_thumb { 8 } else { 6 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_h),
            Constraint::Length(2),
            Constraint::Min(5),
        ])
        .split(area);

    let item = &result.item;
    let pair_desc = state.selected_download_spec().label;
    let dur_text = item.duration_secs.map(format_duration).unwrap_or_else(|| {
        if item.is_live {
            "LIVE".to_string()
        } else {
            "—".to_string()
        }
    });
    let views_text = item
        .view_count
        .map(format_compact_count)
        .unwrap_or_else(|| "—".to_string());
    let likes_text = item
        .like_count
        .map(format_compact_count)
        .unwrap_or_else(|| "—".to_string());
    let ar = state.settings.arabic_shaping;

    let meta_lines = vec![
        Line::from(vec![
            Span::styled(
                format!(" {} ", shape_display(&item.title, ar)),
                Style::default()
                    .fg(theme.fg_primary)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {} ", item.id),
                theme.pill(theme.fg_secondary, theme.bg_elevated, false),
            ),
        ]),
        Line::from(vec![
            Span::styled("  ", Style::default()),
            Span::styled(
                format!(
                    " {} ",
                    shape_display(item.channel_name.as_deref().unwrap_or("—"), ar)
                ),
                theme.pill(theme.info, theme.bg_elevated, true),
            ),
            Span::raw("  "),
            Span::styled(
                format!(" {dur_text} "),
                theme.pill(theme.fg_primary, theme.bg_elevated, false),
            ),
            Span::raw("  "),
            Span::styled(
                format!(" {} ", item.upload_date.as_deref().unwrap_or("—")),
                theme.pill(theme.fg_secondary, theme.bg_elevated, false),
            ),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                format!(" {views_text} views "),
                theme.pill(theme.accent, theme.bg_elevated, true),
            ),
            Span::raw(" "),
            Span::styled(
                format!(" {likes_text} likes "),
                theme.pill(theme.success, theme.bg_elevated, true),
            ),
            Span::raw(" "),
            Span::styled(
                format!(" {} subs ", item.subtitles.len()),
                theme.pill(theme.fg_secondary, theme.bg_elevated, false),
            ),
            Span::raw(" "),
            Span::styled(
                format!(" {} ch ", item.chapters.len()),
                theme.pill(theme.fg_secondary, theme.bg_elevated, false),
            ),
            Span::raw(" "),
            Span::styled(
                format!(" SEL: {pair_desc} "),
                theme.pill(
                    if theme.ascii {
                        Color::Black
                    } else {
                        theme.bg_canvas
                    },
                    theme.accent_alt,
                    true,
                ),
            ),
        ]),
        Line::from(vec![
            Span::styled("  Warnings: ", theme.muted_style()),
            Span::styled(
                if result.warnings.is_empty() {
                    "none".to_string()
                } else {
                    format!("{} warning(s)", result.warnings.len())
                },
                Style::default().fg(if result.warnings.is_empty() {
                    theme.success
                } else {
                    theme.warning
                }),
            ),
        ]),
    ];

    let header_inner = block.inner(chunks[0]);
    frame.render_widget(block, chunks[0]);
    if show_thumb {
        let hsplit = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(40), Constraint::Length(24)])
            .split(header_inner);
        frame.render_widget(
            Paragraph::new(meta_lines).wrap(Wrap { trim: true }),
            hsplit[0],
        );
        if let Some(url) = thumbs::pick_thumbnail_url(&item.thumbnails) {
            let use_sixel =
                state.settings.thumb_mode.uses_sixel(theme.ascii) && state.modal.is_none();
            match state.thumbs.get(url) {
                Some(Some(cached)) => {
                    if use_sixel {
                        state.regions.thumb_slot = Some((hsplit[1], url.to_string()));
                    } else {
                        let lines = cached.render_half_blocks(hsplit[1].width, hsplit[1].height);
                        frame.render_widget(Paragraph::new(lines), hsplit[1]);
                    }
                }
                Some(None) => {
                    frame.render_widget(
                        Paragraph::new("[no preview]").style(theme.muted_style()),
                        hsplit[1],
                    );
                }
                None => {
                    frame.render_widget(
                        Paragraph::new(format!("{} loading...", theme.spinner_frame(state.tick)))
                            .style(theme.muted_style()),
                        hsplit[1],
                    );
                }
            }
        }
    } else {
        frame.render_widget(
            Paragraph::new(meta_lines).wrap(Wrap { trim: true }),
            header_inner,
        );
    }

    // Modern pill quick-enqueue strip.
    let mut x = chunks[1].x + 1;
    let y = chunks[1].y;
    let mut preset_spans = vec![Span::raw(" ")];
    let back_chip = " < Back ";
    state.regions.push_button(
        Rect::new(x, y, back_chip.len() as u16, 1),
        MouseAction::BackToSearch,
    );
    preset_spans.push(Span::styled(
        back_chip,
        theme.pill(theme.fg_primary, theme.bg_elevated, true),
    ));
    preset_spans.push(Span::raw("  "));
    x = x.saturating_add(back_chip.len() as u16 + 2);

    let items: [(&str, &str, Color, Color); 5] = [
        (" b best ", "best", theme.accent, theme.bg_elevated),
        (" 7 720p ", "720p", theme.accent, theme.bg_elevated),
        (" 3 360p ", "360p", theme.accent, theme.bg_elevated),
        (" a audio ", "audio", theme.info, theme.bg_elevated),
        (
            " d pair ",
            "selected",
            if theme.ascii {
                Color::Black
            } else {
                theme.bg_canvas
            },
            theme.success,
        ),
    ];
    for (chip, preset, fg, bg) in items {
        let w = chip.len() as u16;
        state
            .regions
            .push_button(Rect::new(x, y, w, 1), MouseAction::EnqueuePreset(preset));
        preset_spans.push(Span::styled(chip, theme.pill(fg, bg, true)));
        preset_spans.push(Span::raw(" "));
        x = x.saturating_add(w + 1);
    }
    let sq_btn = " S +SQ ";
    state.regions.push_button(
        Rect::new(x, y, sq_btn.len() as u16, 1),
        MouseAction::AddInfoToSq("selected"),
    );
    preset_spans.push(Span::styled(
        sq_btn,
        theme.pill(
            if theme.ascii {
                Color::Black
            } else {
                theme.bg_canvas
            },
            theme.warning,
            true,
        ),
    ));
    frame.render_widget(Paragraph::new(Line::from(preset_spans)), chunks[1]);

    let table_block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(theme.border_idle))
        .style(theme.panel_style())
        .title(Span::styled(
            format!(" Formats ({}) ", item.formats.len()),
            theme.title_style(),
        ));

    let header = Row::new([
        "", "ID", "Type", "Ext", "Res", "FPS", "Codec", "Size", "Client",
    ])
    .style(
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    );

    let rows: Vec<Row> = item
        .formats
        .iter()
        .enumerate()
        .map(|(idx, f)| {
            let (mark, mark_color) = if state.info.paired_video_id.as_deref() == Some(&f.format_id)
            {
                ("[V]", theme.success)
            } else if state.info.paired_audio_id.as_deref() == Some(&f.format_id) {
                ("[A]", theme.accent)
            } else {
                ("   ", theme.fg_muted)
            };
            let (kind, kind_color) = if f.is_hls {
                if f.has_video && !f.has_audio {
                    ("hls-v", theme.warning)
                } else if f.has_audio && !f.has_video {
                    ("hls-a", theme.warning)
                } else {
                    ("hls", theme.warning)
                }
            } else if f.is_progressive() {
                ("prog", theme.success)
            } else if f.is_video_only() {
                ("video", theme.info)
            } else {
                ("audio", theme.accent_alt)
            };
            let res = match (f.width, f.height) {
                (Some(w), Some(h)) => format!("{w}x{h}"),
                _ => "—".to_string(),
            };
            let fps = f
                .fps
                .map(|v| format!("{v:.0}"))
                .unwrap_or_else(|| "—".to_string());
            let mut codec = match (f.video_codec.as_deref(), f.audio_codec.as_deref()) {
                (Some(v), Some(a)) => format!("{v}+{a}"),
                (Some(v), None) => v.to_string(),
                (None, Some(a)) => a.to_string(),
                _ => "—".to_string(),
            };
            if f.is_drc {
                codec.push_str(" drc");
            }
            if let Some(lang) = &f.language {
                codec.push_str(&format!(" ({lang})"));
            }
            let size = f
                .content_length
                .map(format_bytes)
                .unwrap_or_else(|| "—".to_string());
            Row::new([
                Cell::from(mark)
                    .style(Style::default().fg(mark_color).add_modifier(Modifier::BOLD)),
                Cell::from(f.format_id.as_str()).style(Style::default().fg(theme.fg_primary)),
                Cell::from(kind).style(Style::default().fg(kind_color)),
                Cell::from(f.container.as_str()).style(Style::default().fg(theme.fg_secondary)),
                Cell::from(res).style(Style::default().fg(theme.fg_primary)),
                Cell::from(fps).style(Style::default().fg(theme.fg_secondary)),
                Cell::from(codec).style(Style::default().fg(theme.fg_secondary)),
                Cell::from(size).style(Style::default().fg(theme.accent)),
                Cell::from(f.provenance.client_name.as_str()).style(theme.muted_style()),
            ])
            .style(Style::default().bg(theme.row_bg(idx)))
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(3),
            Constraint::Length(9),
            Constraint::Length(6),
            Constraint::Length(5),
            Constraint::Length(10),
            Constraint::Length(4),
            Constraint::Percentage(34),
            Constraint::Length(10),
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
    let mut table_state = TableState::default().with_selected(Some(state.info.selected_format));
    frame.render_stateful_widget(table, chunks[2], &mut table_state);
    state.regions.list_area = Some(inner);
    state.regions.list_row_height = 1;
    state.regions.list_offset = table_state.offset();
}
