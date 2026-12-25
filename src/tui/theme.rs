//! Color palettes (neutral btop-style borders, switched with the `t` key,
//! `NO_COLOR` honored automatically).

use ratatui::style::Color;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub name: &'static str,
    pub border: Color,
    pub border_focus: Color,
    pub title: Color,
    pub text: Color,
    pub label: Color,
    pub accent: Color,
    pub ok: Color,
    pub warn: Color,
    pub fail: Color,
    /// Empty track of the meters.
    pub dim: Color,
    /// Background of the highlighted row.
    pub selected: Color,
    /// Gradient of the meters, left to right.
    pub low: Color,
    pub mid: Color,
    pub high: Color,
}

impl Theme {
    pub fn is_mono(self) -> bool {
        self.accent == Color::Reset
    }
}

const fn rgb(hex: u32) -> Color {
    Color::Rgb(
        ((hex >> 16) & 0xFF) as u8,
        ((hex >> 8) & 0xFF) as u8,
        (hex & 0xFF) as u8,
    )
}

/// Default palette (high-contrast neutral tones).
pub const DEFAULT: Theme = Theme {
    name: "default",
    border: Color::Rgb(75, 82, 99),
    border_focus: rgb(0x93C5FD),
    title: Color::Rgb(220, 224, 232),
    text: Color::Rgb(200, 204, 212),
    label: Color::Rgb(127, 133, 148),
    accent: rgb(0x93C5FD),
    ok: rgb(0x34D399),
    warn: rgb(0xFBBF24),
    fail: Color::Rgb(235, 80, 80),
    dim: Color::Rgb(42, 44, 54),
    selected: Color::Rgb(48, 54, 70),
    low: rgb(0x4338CA),
    mid: rgb(0x7E57C2),
    high: rgb(0xFF8A65),
};

const NORD: Theme = Theme {
    name: "nord",
    border: rgb(0x4c566a),
    border_focus: rgb(0x88c0d0),
    title: rgb(0xeceff4),
    text: rgb(0xd8dee9),
    label: rgb(0x81a1c1),
    accent: rgb(0x88c0d0),
    ok: rgb(0xa3be8c),
    warn: rgb(0xebcb8b),
    fail: rgb(0xbf616a),
    dim: rgb(0x3b4252),
    selected: rgb(0x3b4252),
    low: rgb(0x5e81ac),
    mid: rgb(0x88c0d0),
    high: rgb(0xa3be8c),
};

const GRUVBOX: Theme = Theme {
    name: "gruvbox",
    border: rgb(0x504945),
    border_focus: rgb(0x83a598),
    title: rgb(0xfbf1c7),
    text: rgb(0xebdbb2),
    label: rgb(0xa89984),
    accent: rgb(0x83a598),
    ok: rgb(0xb8bb26),
    warn: rgb(0xfabd2f),
    fail: rgb(0xfb4934),
    dim: rgb(0x3c3836),
    selected: rgb(0x3c3836),
    low: rgb(0x458588),
    mid: rgb(0x8ec07c),
    high: rgb(0xfabd2f),
};

const DRACULA: Theme = Theme {
    name: "dracula",
    border: rgb(0x44475a),
    border_focus: rgb(0x8be9fd),
    title: rgb(0xf8f8f2),
    text: rgb(0xe2e2dc),
    label: rgb(0x8b95c9),
    accent: rgb(0x8be9fd),
    ok: rgb(0x50fa7b),
    warn: rgb(0xf1fa8c),
    fail: rgb(0xff5555),
    dim: rgb(0x343746),
    selected: rgb(0x44475a),
    low: rgb(0x6272a4),
    mid: rgb(0xbd93f9),
    high: rgb(0xff79c6),
};

/// For terminals with a light background.
const LIGHT: Theme = Theme {
    name: "light",
    border: rgb(0xa8afbd),
    border_focus: rgb(0x1d4ed8),
    title: rgb(0x111827),
    text: rgb(0x1f2937),
    label: rgb(0x5b6475),
    accent: rgb(0x1d4ed8),
    ok: rgb(0x047857),
    warn: rgb(0xb45309),
    fail: rgb(0xb91c1c),
    dim: rgb(0xd5d9e2),
    selected: rgb(0xdbe4f8),
    low: rgb(0x4338ca),
    mid: rgb(0x7e57c2),
    high: rgb(0xe2603a),
};

/// Monochrome palette used when `NO_COLOR` is set (or chosen with `t`).
pub const MONO: Theme = Theme {
    name: "mono",
    border: Color::Reset,
    border_focus: Color::Reset,
    title: Color::Reset,
    text: Color::Reset,
    label: Color::Reset,
    accent: Color::Reset,
    ok: Color::Reset,
    warn: Color::Reset,
    fail: Color::Reset,
    dim: Color::Reset,
    selected: Color::Reset,
    low: Color::Reset,
    mid: Color::Reset,
    high: Color::Reset,
};

const ALL: &[Theme] = &[DEFAULT, NORD, GRUVBOX, DRACULA, LIGHT, MONO];

pub fn no_color_env() -> bool {
    std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
}

pub fn init_from_env() -> Theme {
    if no_color_env() { MONO } else { DEFAULT }
}

pub fn next_theme(current: Theme) -> Theme {
    let idx = ALL.iter().position(|t| t.name == current.name).unwrap_or(0);
    ALL[(idx + 1) % ALL.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_cycles_through_all_palettes_and_wraps() {
        let mut cur = DEFAULT;
        let mut seen = vec![cur.name];
        for _ in 0..ALL.len() {
            cur = next_theme(cur);
            seen.push(cur.name);
        }
        assert_eq!(seen.first(), seen.last());
        assert!(seen.contains(&"nord"));
        assert!(seen.contains(&"gruvbox"));
        assert!(seen.contains(&"dracula"));
        assert!(seen.contains(&"light"));
        assert!(seen.contains(&"mono"));
    }
}
