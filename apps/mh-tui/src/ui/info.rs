//! Video metadata summary and interactive format picker view.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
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
        .border_style(Style::default().fg(theme.accent_dim))
        .title(Span::styled(" Video Info & Formats ", theme.title_style()));

    if state.info.loading {
        frame.render_widget(
            Paragraph::new(format!(
                " {} Extracting video metadata and streams...",
                theme.spinner_frame(state.tick)
            ))
            .style(Style::default().fg(theme.warning))
            .block(block),
            area,
        );
        return;
    }

    let Some(result) = &state.info.result else {
        frame.render_widget(
            Paragraph::new(
                " No video loaded yet. Open a video from Search or paste a URL / ID and press Enter.",
            )
            .style(theme.muted_style())
            .block(block),
            area,
        );
        return;
    };

    let show_thumb = !theme.ascii && area.width >= 88 && !result.item.thumbnails.is_empty();
    let header_h = if show_thumb { 7 } else { 5 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_h),
            Constraint::Length(1),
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
            Span::styled(format!("[{}]", item.id), theme.muted_style()),
        ]),
        Line::from(vec![
            Span::styled(" Channel: ", theme.muted_style()),
            Span::styled(
                shape_display(item.channel_name.as_deref().unwrap_or("—"), ar),
                Style::default().fg(theme.info),
            ),
            Span::styled("   Duration: ", theme.muted_style()),
            Span::styled(dur_text, Style::default().fg(theme.fg_primary)),
            Span::styled("   Date: ", theme.muted_style()),
            Span::styled(
                item.upload_date.as_deref().unwrap_or("—"),
                Style::default().fg(theme.fg_primary),
            ),
        ]),
        Line::from(vec![
            Span::styled(" Views: ", theme.muted_style()),
            Span::styled(views_text, Style::default().fg(theme.info)),
            Span::styled("   Likes: ", theme.muted_style()),
            Span::styled(likes_text, Style::default().fg(theme.success)),
            Span::styled("   Subs: ", theme.muted_style()),
            Span::styled(
                item.subtitles.len().to_string(),
                Style::default().fg(theme.fg_primary),
            ),
            Span::styled("   Chapters: ", theme.muted_style()),
            Span::styled(
                item.chapters.len().to_string(),
                Style::default().fg(theme.fg_primary),
            ),
        ]),
        Line::from(vec![
            Span::styled(" Warnings: ", theme.muted_style()),
            Span::styled(
                if result.warnings.is_empty() {
                    "none".to_string()
                } else {
                    format!("{} warning(s)", result.warnings.len())
                },
                if result.warnings.is_empty() {
                    Style::default().fg(theme.success)
                } else {
                    Style::default().fg(theme.warning)
                },
            ),
            Span::styled("   Selected: ", theme.muted_style()),
            Span::styled(
                pair_desc,
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
    ];
    let header_inner = block.inner(chunks[0]);
    frame.render_widget(block, chunks[0]);
    if show_thumb {
        let hsplit = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(40), Constraint::Length(22)])
            .split(header_inner);
        frame.render_widget(
            Paragraph::new(meta_lines).wrap(Wrap { trim: true }),
            hsplit[0],
        );
        if let Some(url) = thumbs::pick_thumbnail_url(&item.thumbnails) {
            match state.thumbs.get(url) {
                Some(Some(cached)) => {
                    let lines = cached.render_half_blocks(hsplit[1].width, hsplit[1].height);
                    frame.render_widget(Paragraph::new(lines), hsplit[1]);
                }
                Some(None) => {
                    frame.render_widget(
                        Paragraph::new("[no preview]").style(theme.muted_style()),
                        hsplit[1],
                    );
                }
                None => {
                    frame.render_widget(
                        Paragraph::new("loading thumb...").style(theme.muted_style()),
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

    let back_label = "[< Back]";
    let gap = "  |  ";
    let lead = " Quick: ";
    let mut x = chunks[1].x + 1;
    let y = chunks[1].y;
    let mut preset_spans = vec![Span::raw(" ")];
    state.regions.push_button(
        Rect::new(x, y, back_label.len() as u16, 1),
        MouseAction::BackToSearch,
    );
    x = x.saturating_add((back_label.len() + gap.len() + lead.len()) as u16);
    preset_spans.push(Span::styled(
        back_label,
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    ));
    preset_spans.push(Span::styled(gap, theme.muted_style()));
    preset_spans.push(Span::styled(lead, theme.muted_style()));
    let items: [(&str, &str, &str, bool); 5] = [
        ("[b]", " best  ", "best", false),
        ("[7]", " 720p  ", "720p", false),
        ("[3]", " 360p  ", "360p", false),
        ("[a]", " audio  ", "audio", false),
        ("[d]", " pair  ", "selected", true),
    ];
    for (key, desc, preset, is_primary) in items {
        let w = (key.len() + desc.trim_end().len()) as u16;
        state
            .regions
            .push_button(Rect::new(x, y, w, 1), MouseAction::EnqueuePreset(preset));
        x = x.saturating_add((key.len() + desc.len()) as u16);
        preset_spans.push(Span::styled(
            key,
            Style::default()
                .fg(if is_primary {
                    theme.success
                } else {
                    theme.accent
                })
                .add_modifier(Modifier::BOLD),
        ));
        preset_spans.push(Span::raw(desc));
    }
    let sq_btn = "[S] +SQ";
    state.regions.push_button(
        Rect::new(x, y, sq_btn.len() as u16, 1),
        MouseAction::AddInfoToSq("selected"),
    );
    preset_spans.push(Span::styled(
        sq_btn,
        Style::default()
            .fg(theme.warning)
            .add_modifier(Modifier::BOLD),
    ));
    frame.render_widget(Paragraph::new(Line::from(preset_spans)), chunks[1]);

    let table_block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border_type())
        .border_style(Style::default().fg(theme.accent_dim))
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
        .map(|f| {
            let mark = if state.info.paired_video_id.as_deref() == Some(&f.format_id) {
                "[V]"
            } else if state.info.paired_audio_id.as_deref() == Some(&f.format_id) {
                "[A]"
            } else {
                "   "
            };
            let kind = if f.is_hls {
                if f.has_video && !f.has_audio {
                    "hls-v"
                } else if f.has_audio && !f.has_video {
                    "hls-a"
                } else {
                    "hls"
                }
            } else if f.is_progressive() {
                "prog"
            } else if f.is_video_only() {
                "video"
            } else {
                "audio"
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
                Cell::from(mark).style(Style::default().fg(theme.success)),
                Cell::from(f.format_id.as_str()),
                Cell::from(kind),
                Cell::from(f.container.as_str()),
                Cell::from(res),
                Cell::from(fps),
                Cell::from(codec),
                Cell::from(size),
                Cell::from(f.provenance.client_name.as_str()).style(theme.muted_style()),
            ])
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
