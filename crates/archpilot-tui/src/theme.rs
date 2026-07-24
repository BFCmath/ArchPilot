use ratatui::style::Color;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SidebarMode {
    #[default]
    Auto,
    Hidden,
    Visible,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TuiPreferences {
    pub theme: String,
    pub mouse: bool,
    pub copy_on_select: bool,
    pub scrollbar: bool,
    pub sidebar: SidebarMode,
    pub scroll_speed: u16,
}

impl Default for TuiPreferences {
    fn default() -> Self {
        Self {
            theme: "archpilot".to_owned(),
            mouse: true,
            copy_on_select: true,
            scrollbar: false,
            sidebar: SidebarMode::Auto,
            scroll_speed: 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub background: Color,
    pub panel: Color,
    pub elevated: Color,
    pub text: Color,
    pub muted: Color,
    pub accent: Color,
    pub secondary: Color,
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    pub selection: Color,
    pub border: Color,
}

impl Theme {
    #[must_use]
    pub fn named(name: &str) -> Self {
        match name {
            "light" => Self {
                background: Color::Rgb(248, 248, 246),
                panel: Color::Rgb(232, 232, 228),
                elevated: Color::Rgb(218, 218, 214),
                text: Color::Rgb(35, 36, 38),
                muted: Color::Rgb(100, 102, 106),
                accent: Color::Rgb(0, 120, 140),
                secondary: Color::Rgb(105, 70, 180),
                success: Color::Rgb(30, 135, 80),
                warning: Color::Rgb(180, 115, 20),
                error: Color::Rgb(190, 55, 65),
                selection: Color::Rgb(175, 215, 225),
                border: Color::Rgb(185, 185, 180),
            },
            _ => Self {
                background: Color::Rgb(20, 22, 27),
                panel: Color::Rgb(30, 33, 40),
                elevated: Color::Rgb(42, 46, 56),
                text: Color::Rgb(224, 226, 231),
                muted: Color::Rgb(139, 145, 158),
                accent: Color::Rgb(72, 190, 205),
                secondary: Color::Rgb(180, 130, 255),
                success: Color::Rgb(95, 210, 145),
                warning: Color::Rgb(240, 180, 75),
                error: Color::Rgb(245, 105, 115),
                selection: Color::Rgb(58, 82, 105),
                border: Color::Rgb(65, 70, 82),
            },
        }
    }
}
