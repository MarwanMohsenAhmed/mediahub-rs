//! Modern layered dark theme, smooth RGB gradients, and animation primitives for `mh-tui`.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::BorderType;

/// Visual palette and glyph helpers supporting both rich truecolor and `--ascii` fallback.
#[derive(Debug, Clone)]
pub struct Theme {
    pub ascii: bool,
    pub bg_canvas: Color,
    pub bg_panel: Color,
    pub bg_elevated: Color,
    pub bg_selected: Color,
    pub border_idle: Color,
    pub accent: Color,
    pub accent_alt: Color,
    pub accent_dim: Color,
    pub fg_primary: Color,
    pub fg_secondary: Color,
    pub fg_muted: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub info: Color,
}

impl Theme {
    pub fn new(ascii: bool) -> Self {
        if ascii {
            Self {
                ascii: true,
                bg_canvas: Color::Reset,
                bg_panel: Color::Reset,
                bg_elevated: Color::DarkGray,
                bg_selected: Color::DarkGray,
                border_idle: Color::DarkGray,
                accent: Color::Cyan,
                accent_alt: Color::Magenta,
                accent_dim: Color::DarkGray,
                fg_primary: Color::White,
                fg_secondary: Color::Gray,
                fg_muted: Color::DarkGray,
                success: Color::Green,
                warning: Color::Yellow,
                danger: Color::Red,
                info: Color::Cyan,
            }
        } else {
            Self {
                ascii: false,
                bg_canvas: Color::Rgb(11, 15, 25),
                bg_panel: Color::Rgb(19, 25, 38),
                bg_elevated: Color::Rgb(30, 41, 59),
                bg_selected: Color::Rgb(28, 56, 92),
                border_idle: Color::Rgb(45, 55, 72),
                accent: Color::Rgb(34, 211, 238),
                accent_alt: Color::Rgb(167, 139, 250),
                accent_dim: Color::Rgb(51, 65, 85),
                fg_primary: Color::Rgb(236, 242, 248),
                fg_secondary: Color::Rgb(156, 163, 175),
                fg_muted: Color::Rgb(100, 116, 139),
                success: Color::Rgb(52, 211, 153),
                warning: Color::Rgb(251, 191, 36),
                danger: Color::Rgb(251, 113, 133),
                info: Color::Rgb(96, 165, 250),
            }
        }
    }

    pub fn border_type(&self) -> BorderType {
        if self.ascii {
            BorderType::Plain
        } else {
            BorderType::Rounded
        }
    }

    pub fn title_style(&self) -> Style {
        Style::default()
            .fg(self.accent)
            .add_modifier(Modifier::BOLD)
    }

    pub fn selected_style(&self) -> Style {
        Style::default()
            .bg(self.bg_selected)
            .fg(self.fg_primary)
            .add_modifier(Modifier::BOLD)
    }

    pub fn muted_style(&self) -> Style {
        Style::default().fg(self.fg_muted)
    }

    pub fn panel_style(&self) -> Style {
        Style::default().bg(self.bg_panel).fg(self.fg_primary)
    }

    pub fn canvas_style(&self) -> Style {
        Style::default().bg(self.bg_canvas).fg(self.fg_primary)
    }

    pub fn row_bg(&self, idx: usize) -> Color {
        if self.ascii {
            Color::Reset
        } else if idx % 2 == 0 {
            self.bg_canvas
        } else {
            Color::Rgb(15, 20, 31)
        }
    }

    /// Filled pill badge style (used for tabs, buttons, status tags, and stat chips).
    pub fn pill(&self, fg: Color, bg: Color, bold: bool) -> Style {
        let s = Style::default().fg(fg).bg(bg);
        if bold {
            s.add_modifier(Modifier::BOLD)
        } else {
            s
        }
    }

    pub fn highlight_symbol(&self) -> &'static str {
        if self.ascii {
            "> "
        } else {
            "▌ "
        }
    }

    pub fn spinner_frame(&self, tick: usize) -> &'static str {
        if self.ascii {
            const FRAMES: [&str; 4] = ["|", "/", "-", "\\"];
            FRAMES[tick % FRAMES.len()]
        } else {
            const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
            FRAMES[tick % FRAMES.len()]
        }
    }

    pub fn pulse_dot(&self, tick: usize) -> &'static str {
        if self.ascii {
            if (tick / 4) % 2 == 0 {
                "*"
            } else {
                "o"
            }
        } else {
            const DOTS: [&str; 4] = ["●", "◉", "○", "◉"];
            DOTS[(tick / 2) % DOTS.len()]
        }
    }

    pub fn checked_glyph(&self) -> &'static str {
        if self.ascii {
            "[x]"
        } else {
            "■"
        }
    }

    pub fn unchecked_glyph(&self) -> &'static str {
        if self.ascii {
            "[ ]"
        } else {
            "□"
        }
    }

    pub fn brand_emblem(&self) -> &'static str {
        if self.ascii {
            "*"
        } else {
            "◆"
        }
    }

    /// Smoothly oscillates between cyan and violet for subtle breathing borders/indicators.
    pub fn pulse_color(&self, tick: usize) -> Color {
        if self.ascii {
            return self.accent;
        }
        let phase = (tick as f32 * 0.14).sin() * 0.5 + 0.5;
        lerp_rgb((34, 211, 238), (167, 139, 250), phase)
    }

    /// Samples a cyan → sky → violet → emerald gradient for `t` in `0.0..=1.0`.
    pub fn gradient(&self, t: f32) -> Color {
        if self.ascii {
            return self.accent;
        }
        let t = t.clamp(0.0, 1.0);
        if t < 0.5 {
            lerp_rgb((34, 211, 238), (139, 92, 246), t * 2.0)
        } else {
            lerp_rgb((139, 92, 246), (52, 211, 153), (t - 0.5) * 2.0)
        }
    }

    /// Builds a gradient-colored line sweeping horizontally over time (`tick`).
    pub fn gradient_line(&self, text: &str, tick: usize, shift_speed: f32) -> Line<'static> {
        if self.ascii {
            return Line::from(Span::styled(
                text.to_string(),
                Style::default()
                    .fg(self.accent)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        let len = text.chars().count().max(1) as f32;
        let offset = tick as f32 * shift_speed;
        let spans: Vec<Span<'static>> = text
            .chars()
            .enumerate()
            .map(|(i, ch)| {
                let phase = (((i as f32 / len) + offset).sin() * 0.5) + 0.5;
                let color = self.gradient(phase);
                Span::styled(
                    ch.to_string(),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                )
            })
            .collect();
        Line::from(spans)
    }

    /// Renders a modern gradient progress bar with an animated shimmer sweep while active.
    pub fn progress_bar(
        &self,
        percent: f64,
        width: usize,
        tick: usize,
        active: bool,
        tint_override: Option<Color>,
    ) -> Line<'static> {
        let width = width.max(6);
        let pct = percent.clamp(0.0, 100.0);
        let filled = ((pct / 100.0) * width as f64).round() as usize;
        let filled = filled.min(width);
        let (full_ch, empty_ch) = if self.ascii {
            ("#", "-")
        } else {
            ("━", "─")
        };

        let mut spans = Vec::with_capacity(width);
        let shimmer_pos = if active {
            (tick % (width + 6)) as isize - 3
        } else {
            -10
        };
        for i in 0..width {
            if i < filled {
                let mut color = tint_override.unwrap_or_else(|| {
                    if self.ascii {
                        self.accent
                    } else {
                        self.gradient(i as f32 / width.max(1) as f32)
                    }
                });
                if !self.ascii && active && (i as isize - shimmer_pos).abs() <= 1 {
                    color = Color::Rgb(240, 249, 255);
                }
                spans.push(Span::styled(full_ch, Style::default().fg(color)));
            } else {
                spans.push(Span::styled(empty_ch, Style::default().fg(self.accent_dim)));
            }
        }
        Line::from(spans)
    }
}

fn lerp_rgb(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 { (x as f32 + (y as f32 - x as f32) * t).round() as u8 };
    Color::Rgb(mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}
