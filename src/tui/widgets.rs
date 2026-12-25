//! Drawing pieces shared by the start menu and the run screen: panels, the gradient meter, the
//! spinner and the shortcut line.

use std::sync::atomic::{AtomicBool, Ordering};

use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType},
};

use super::theme::Theme;

/// The classic console draws braille as boxes with most of its fonts: blocks there.
static BRAILLE: AtomicBool = AtomicBool::new(true);

pub(super) fn set_braille(on: bool) {
    BRAILLE.store(on, Ordering::Relaxed);
}

fn braille() -> bool {
    BRAILLE.load(Ordering::Relaxed)
}

pub(super) fn spinner_char(tick: usize) -> &'static str {
    const BRAILLE_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    const ASCII_FRAMES: [&str; 4] = ["|", "/", "-", "\\"];
    if braille() {
        BRAILLE_FRAMES[tick % BRAILLE_FRAMES.len()]
    } else {
        ASCII_FRAMES[tick % ASCII_FRAMES.len()]
    }
}

/// Rounded panel. The focused one takes the accent color, and a thick border in the monochrome
/// theme, where color cannot tell it apart.
pub(super) fn panel<'a>(t: Theme, focused: bool) -> Block<'a> {
    let (kind, color) = match (focused, t.is_mono()) {
        (true, true) => (BorderType::Thick, t.border_focus),
        (true, false) => (BorderType::Rounded, t.border_focus),
        (false, _) => (BorderType::Rounded, t.border),
    };
    Block::bordered()
        .border_type(kind)
        .border_style(Style::new().fg(color))
}

pub(super) fn bold(color: Color) -> Style {
    Style::new().fg(color).add_modifier(Modifier::BOLD)
}

/// Highlighted row or tab: a background tint, or reversed video without colors.
pub(super) fn selected(t: Theme) -> Style {
    if t.is_mono() {
        Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED)
    } else {
        bold(t.accent).bg(t.selected)
    }
}

/// Horizontal meter of `width` cells: the filled part follows the theme's gradient by position,
/// two steps per cell, over a dim track. Any progress above zero lights at least half a cell.
pub(super) fn meter(ratio: f64, width: usize, t: Theme) -> Vec<Span<'static>> {
    let ratio = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let steps = if ratio > 0.0 && width > 0 {
        ((ratio * (width * 2) as f64).round() as usize).clamp(1, width * 2)
    } else {
        0
    };
    let (half, full, empty) = match (braille(), t.is_mono()) {
        (true, true) => ("⡇", "⣿", "⣀"),
        (true, false) => ("⡇", "⣿", "⣿"),
        (false, _) => ("▌", "█", "░"),
    };
    let lit = steps.div_ceil(2);
    let last = width.saturating_sub(1).max(1) as f64;
    let mut spans: Vec<Span<'static>> = (0..lit)
        .map(|i| {
            let symbol = if steps >= (i + 1) * 2 { full } else { half };
            Span::styled(symbol, Style::new().fg(gradient(i as f64 / last, t)))
        })
        .collect();
    if lit < width {
        spans.push(Span::styled(
            empty.repeat(width - lit),
            Style::new().fg(t.dim),
        ));
    }
    spans
}

/// Color at `pos` (0..=1) of the theme's low, mid and high stops.
fn gradient(pos: f64, t: Theme) -> Color {
    let (from, to, along) = if pos < 0.5 {
        (t.low, t.mid, pos * 2.0)
    } else {
        (t.mid, t.high, pos * 2.0 - 1.0)
    };
    let (Color::Rgb(r0, g0, b0), Color::Rgb(r1, g1, b1)) = (from, to) else {
        return from;
    };
    let mix = |a: u8, b: u8| {
        (f64::from(a) + (f64::from(b) - f64::from(a)) * along.clamp(0.0, 1.0)).round() as u8
    };
    Color::Rgb(mix(r0, r1), mix(g0, g1), mix(b0, b1))
}

/// Shortcut line: `[key] label  [key] label` with the keys bright and the labels dim. Text
/// without a leading `[` is shown dim as it is.
pub(super) fn key_hints(text: &str, t: Theme) -> Line<'_> {
    let label = Style::new().fg(t.label);
    let mut spans = Vec::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('[') {
        let Some((key, tail)) = after.split_once(']') else {
            break;
        };
        spans.push(Span::styled(before, label));
        spans.push(Span::styled(key, bold(t.title)));
        rest = tail;
    }
    spans.push(Span::styled(rest, label));
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::theme::{DEFAULT, MONO};

    fn text(spans: &[Span<'_>]) -> String {
        spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn meter_fills_by_half_cells_and_keeps_its_width() {
        assert_eq!(text(&meter(0.0, 4, MONO)), "⣀⣀⣀⣀");
        assert_eq!(text(&meter(0.001, 4, MONO)), "⡇⣀⣀⣀");
        assert_eq!(text(&meter(0.5, 4, MONO)), "⣿⣿⣀⣀");
        assert_eq!(text(&meter(7.0, 4, MONO)), "⣿⣿⣿⣿");
        assert_eq!(text(&meter(f64::NAN, 4, MONO)), "⣀⣀⣀⣀");
        assert_eq!(meter(1.0, 4, DEFAULT)[3].style.fg, Some(DEFAULT.high));
        assert_eq!(meter(1.0, 4, DEFAULT)[0].style.fg, Some(DEFAULT.low));
        assert!(meter(0.5, 0, DEFAULT).is_empty());
    }

    #[test]
    fn key_hints_split_keys_from_labels() {
        let line = key_hints(" [↑/↓] Scroll  [q] Quit ", DEFAULT);
        assert_eq!(text(&line.spans), " ↑/↓ Scroll  q Quit ");
        assert_eq!(line.spans[1].style.fg, Some(DEFAULT.title));
        assert_eq!(text(&key_hints("no keys", DEFAULT).spans), "no keys");
        assert_eq!(text(&key_hints("odd [x", DEFAULT).spans), "odd [x");
    }
}
