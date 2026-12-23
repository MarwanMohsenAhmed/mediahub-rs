//! Color palette and Unicode/ASCII glyph sets for MediaHub-RS TUI.

use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::BorderType;

/// Theme configuration derived from `--ascii`.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub ascii: bool,
    pub accent: Color,
    pub accent_dim: Color,
    pub bg_selected: Color,
    pub fg_primary: Color,
    pub fg_muted: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub info: Color,
}

impl Theme {
    pub fn new(ascii: bool) -> Self {
        Self {
            ascii,
            accent: Color::Cyan,
            accent_dim: Color::Rgb(56, 139, 178),
            bg_selected: Color::Rgb(30, 41, 59),
            fg_primary: Color::Rgb(241, 245, 249),
            fg_muted: Color::Rgb(148, 163, 184),
            success: Color::Rgb(34, 197, 94),
            warning: Color::Rgb(245, 158, 11),
            danger: Color::Rgb(239, 68, 68),
            info: Color::Rgb(56, 189, 248),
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

    pub fn muted_style(&self) -> Style {
        Style::default().fg(self.fg_muted)
    }

    pub fn selected_style(&self) -> Style {
        Style::default()
            .bg(self.bg_selected)
            .fg(self.fg_primary)
            .add_modifier(Modifier::BOLD)
    }

    pub fn highlight_symbol(&self) -> &'static str {
        if self.ascii {
            "> "
        } else {
            "▸ "
        }
    }

    pub fn checked_glyph(&self) -> &'static str {
        if self.ascii {
            "[x]"
        } else {
            "[✓]"
        }
    }

    pub fn unchecked_glyph(&self) -> &'static str {
        "[ ]"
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
}
