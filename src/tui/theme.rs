//! Paletas de cor (bordas neutras estilo btop, troca com tecla `t`
//! e respeito automático a `NO_COLOR`).

use std::cell::Cell;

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
    pub dim: Color,
}

const fn rgb(hex: u32) -> Color {
    Color::Rgb(
        ((hex >> 16) & 0xFF) as u8,
        ((hex >> 8) & 0xFF) as u8,
        (hex & 0xFF) as u8,
    )
}

/// Paleta padrão (tons neutros de alto contraste).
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
    dim: Color::Rgb(62, 66, 80),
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
    dim: rgb(0x4c566a),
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
    dim: rgb(0x665c54),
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
    dim: rgb(0x6272a4),
};

/// Paleta monocromática usada quando `NO_COLOR` está definido (ou selecionada via `t`).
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
};

const ALL: &[Theme] = &[DEFAULT, NORD, GRUVBOX, DRACULA, MONO];

thread_local! {
    static CURRENT: Cell<Theme> = const { Cell::new(DEFAULT) };
}

pub fn th() -> Theme {
    CURRENT.with(Cell::get)
}

pub fn set(theme: Theme) {
    CURRENT.with(|c| c.set(theme));
}

pub fn no_color_env() -> bool {
    std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
}

pub fn init_from_env() -> &'static str {
    let chosen = if no_color_env() { MONO } else { DEFAULT };
    set(chosen);
    chosen.name
}

pub fn next_theme(current: &str) -> Theme {
    let idx = ALL.iter().position(|t| t.name == current).unwrap_or(0);
    ALL[(idx + 1) % ALL.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_cycles_through_all_palettes_and_wraps() {
        let mut name = DEFAULT.name;
        let mut seen = vec![name];
        for _ in 0..ALL.len() {
            let next = next_theme(name);
            name = next.name;
            seen.push(name);
        }
        assert_eq!(seen.first(), seen.last());
        assert!(seen.contains(&"nord"));
        assert!(seen.contains(&"gruvbox"));
        assert!(seen.contains(&"dracula"));
        assert!(seen.contains(&"mono"));
    }
}
