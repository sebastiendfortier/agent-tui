use crate::config::ThemePreset;
use ratatui::style::Color;
use std::sync::atomic::{AtomicU8, Ordering};

static ACTIVE_PRESET: AtomicU8 = AtomicU8::new(0);

pub fn set_theme_preset(preset: ThemePreset) {
    let idx = match preset {
        ThemePreset::CursorDark => 0,
        ThemePreset::AntigravityMidnight => 1,
        ThemePreset::TokyoNight => 2,
        ThemePreset::GruvboxDark => 3,
    };
    ACTIVE_PRESET.store(idx, Ordering::Relaxed);
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub bg: Color,
    pub sidebar_bg: Color,
    pub card_bg: Color,
    pub composer_bg: Color,
    pub code_bg: Color,
    pub selection_bg: Color,
    pub pill_bg: Color,
    pub border: Color,
    pub border_active: Color,
    pub text: Color,
    pub text_soft: Color,
    pub muted: Color,
    pub dim: Color,
    pub accent: Color,
    pub accent_cyan: Color,
    pub green: Color,
    pub amber: Color,
    pub red: Color,
    pub purple: Color,
    pub diff_add_bg: Color,
    pub diff_del_bg: Color,
}

pub fn palette() -> Palette {
    match ACTIVE_PRESET.load(Ordering::Relaxed) {
        1 => Palette {
            // Antigravity Midnight (deep obsidian + electric violet-blue)
            bg: Color::Rgb(10, 12, 18),
            sidebar_bg: Color::Rgb(14, 17, 26),
            card_bg: Color::Rgb(20, 24, 36),
            composer_bg: Color::Rgb(18, 22, 33),
            code_bg: Color::Rgb(13, 16, 24),
            selection_bg: Color::Rgb(36, 42, 74),
            pill_bg: Color::Rgb(28, 33, 52),
            border: Color::Rgb(44, 50, 72),
            border_active: Color::Rgb(138, 124, 255),
            text: Color::Rgb(236, 240, 250),
            text_soft: Color::Rgb(188, 196, 218),
            muted: Color::Rgb(126, 136, 164),
            dim: Color::Rgb(84, 92, 118),
            accent: Color::Rgb(138, 124, 255),
            accent_cyan: Color::Rgb(92, 214, 232),
            green: Color::Rgb(74, 212, 132),
            amber: Color::Rgb(235, 176, 62),
            red: Color::Rgb(248, 92, 108),
            purple: Color::Rgb(192, 132, 252),
            diff_add_bg: Color::Rgb(16, 44, 32),
            diff_del_bg: Color::Rgb(56, 20, 28),
        },
        2 => Palette {
            // Tokyo Night
            bg: Color::Rgb(26, 27, 38),
            sidebar_bg: Color::Rgb(22, 22, 30),
            card_bg: Color::Rgb(31, 35, 53),
            composer_bg: Color::Rgb(30, 32, 48),
            code_bg: Color::Rgb(20, 21, 30),
            selection_bg: Color::Rgb(47, 56, 86),
            pill_bg: Color::Rgb(41, 46, 66),
            border: Color::Rgb(59, 66, 97),
            border_active: Color::Rgb(122, 162, 247),
            text: Color::Rgb(192, 202, 245),
            text_soft: Color::Rgb(169, 177, 214),
            muted: Color::Rgb(115, 122, 162),
            dim: Color::Rgb(86, 95, 137),
            accent: Color::Rgb(122, 162, 247),
            accent_cyan: Color::Rgb(125, 207, 255),
            green: Color::Rgb(158, 206, 106),
            amber: Color::Rgb(224, 175, 104),
            red: Color::Rgb(247, 118, 142),
            purple: Color::Rgb(187, 154, 247),
            diff_add_bg: Color::Rgb(32, 48, 43),
            diff_del_bg: Color::Rgb(55, 34, 44),
        },
        3 => Palette {
            // Gruvbox Dark
            bg: Color::Rgb(29, 32, 33),
            sidebar_bg: Color::Rgb(40, 40, 40),
            card_bg: Color::Rgb(50, 48, 47),
            composer_bg: Color::Rgb(45, 43, 42),
            code_bg: Color::Rgb(24, 26, 27),
            selection_bg: Color::Rgb(69, 71, 66),
            pill_bg: Color::Rgb(60, 56, 54),
            border: Color::Rgb(80, 73, 69),
            border_active: Color::Rgb(250, 189, 47),
            text: Color::Rgb(235, 219, 178),
            text_soft: Color::Rgb(213, 196, 161),
            muted: Color::Rgb(168, 153, 132),
            dim: Color::Rgb(124, 111, 100),
            accent: Color::Rgb(250, 189, 47),
            accent_cyan: Color::Rgb(131, 165, 152),
            green: Color::Rgb(184, 187, 38),
            amber: Color::Rgb(254, 128, 25),
            red: Color::Rgb(251, 73, 52),
            purple: Color::Rgb(211, 134, 155),
            diff_add_bg: Color::Rgb(42, 52, 32),
            diff_del_bg: Color::Rgb(62, 32, 30),
        },
        _ => Palette {
            // Cursor Dark (default)
            bg: Color::Rgb(13, 17, 23),
            sidebar_bg: Color::Rgb(17, 21, 28),
            card_bg: Color::Rgb(22, 27, 34),
            composer_bg: Color::Rgb(20, 25, 33),
            code_bg: Color::Rgb(16, 20, 27),
            selection_bg: Color::Rgb(33, 44, 66),
            pill_bg: Color::Rgb(30, 36, 48),
            border: Color::Rgb(42, 49, 60),
            border_active: Color::Rgb(110, 139, 255),
            text: Color::Rgb(230, 237, 243),
            text_soft: Color::Rgb(186, 196, 208),
            muted: Color::Rgb(125, 136, 150),
            dim: Color::Rgb(84, 93, 106),
            accent: Color::Rgb(110, 139, 255),
            accent_cyan: Color::Rgb(88, 196, 220),
            green: Color::Rgb(63, 185, 80),
            amber: Color::Rgb(210, 153, 34),
            red: Color::Rgb(248, 81, 73),
            purple: Color::Rgb(163, 113, 247),
            diff_add_bg: Color::Rgb(18, 43, 29),
            diff_del_bg: Color::Rgb(54, 22, 25),
        },
    }
}

/// Backward-compatible accessor methods delegating to the active theme palette.
pub struct Theme;

impl Theme {
    pub fn bg() -> Color {
        palette().bg
    }
    pub fn sidebar_bg() -> Color {
        palette().sidebar_bg
    }
    pub fn card_bg() -> Color {
        palette().card_bg
    }
    pub fn composer_bg() -> Color {
        palette().composer_bg
    }
    pub fn code_bg() -> Color {
        palette().code_bg
    }
    pub fn selection_bg() -> Color {
        palette().selection_bg
    }
    pub fn pill_bg() -> Color {
        palette().pill_bg
    }
    pub fn border() -> Color {
        palette().border
    }
    pub fn border_active() -> Color {
        palette().border_active
    }
    pub fn text() -> Color {
        palette().text
    }
    pub fn text_soft() -> Color {
        palette().text_soft
    }
    pub fn muted() -> Color {
        palette().muted
    }
    pub fn dim() -> Color {
        palette().dim
    }
    pub fn accent() -> Color {
        palette().accent
    }
    pub fn accent_cyan() -> Color {
        palette().accent_cyan
    }
    pub fn green() -> Color {
        palette().green
    }
    pub fn amber() -> Color {
        palette().amber
    }
    pub fn red() -> Color {
        palette().red
    }
    pub fn purple() -> Color {
        palette().purple
    }
    pub fn diff_add_bg() -> Color {
        palette().diff_add_bg
    }
    pub fn diff_del_bg() -> Color {
        palette().diff_del_bg
    }
}
