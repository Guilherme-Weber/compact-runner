//! Documentation screenshots (`docs/images/*.png`): writes the HTML of a rendered ratatui buffer
//! to `COMPACT_RUNNER_SHOTS_DIR`; `scripts/screenshots.ps1` turns it into a PNG with a headless
//! browser at 2x DPI. Fixtures only: nothing from the local machine reaches the images.

use std::fmt::Write as _;

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

const FONT_PX: f64 = 14.0;
const LINE: f64 = 1.162_109_375;
const CHAR_W: f64 = 0.585_937_5;
const PAD: f64 = 14.0;
const BG: &str = "#11121a";
const FG: &str = "#c8ccd4";

fn hex(c: Color, fallback: &str) -> String {
    match c {
        Color::Reset => fallback.to_owned(),
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Black => "#15161e".to_owned(),
        Color::Red | Color::LightRed => "#f7768e".to_owned(),
        Color::Green | Color::LightGreen => "#9ece6a".to_owned(),
        Color::Yellow | Color::LightYellow => "#e0af68".to_owned(),
        Color::Blue | Color::LightBlue => "#7aa2f7".to_owned(),
        Color::Magenta | Color::LightMagenta => "#bb9af7".to_owned(),
        Color::Cyan | Color::LightCyan => "#7dcfff".to_owned(),
        Color::Gray | Color::White => FG.to_owned(),
        Color::DarkGray => "#565f89".to_owned(),
        Color::Indexed(_) => fallback.to_owned(),
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Writes `<name>.html` and `<name>.size` (CSS window size for the browser).
pub(crate) fn write_shot(name: &str, buf: &Buffer) {
    let dir = std::path::PathBuf::from(
        std::env::var("COMPACT_RUNNER_SHOTS_DIR")
            .expect("COMPACT_RUNNER_SHOTS_DIR with the output folder"),
    );
    std::fs::create_dir_all(&dir).expect("screenshot folder");
    let (w, h) = (buf.area.width, buf.area.height);

    let mut body = String::new();
    for y in 0..h {
        let (mut run_style, mut run) = (String::new(), String::new());
        let mut cover = 0;
        for x in 0..w {
            // A wide symbol (2 columns) covers the next cell.
            if cover > 0 {
                cover -= 1;
                continue;
            }
            let c = &buf[(x, y)];
            cover = ratatui::text::Span::raw(c.symbol())
                .width()
                .saturating_sub(1);
            let (mut fg, mut bg) = (hex(c.fg, FG), hex(c.bg, BG));
            if c.modifier.contains(Modifier::REVERSED) {
                std::mem::swap(&mut fg, &mut bg);
            }
            let mut style = format!("color:{fg};");
            if bg != BG {
                let _ = write!(style, "background:{bg};");
            }
            if c.modifier.contains(Modifier::BOLD) {
                style.push_str("font-weight:700;");
            }
            if c.modifier.contains(Modifier::DIM) {
                style.push_str("opacity:.6;");
            }
            if c.modifier.contains(Modifier::ITALIC) {
                style.push_str("font-style:italic;");
            }
            if style != run_style && !run.is_empty() {
                let _ = write!(body, "<span style=\"{run_style}\">{}</span>", esc(&run));
                run.clear();
            }
            run_style = style;
            run.push_str(c.symbol());
        }
        if !run.is_empty() {
            let _ = write!(body, "<span style=\"{run_style}\">{}</span>", esc(&run));
        }
        body.push('\n');
    }

    let width = (f64::from(w) * FONT_PX * CHAR_W + 2.0 * PAD).ceil();
    let height = (f64::from(h) * FONT_PX * LINE + 2.0 * PAD).ceil();
    let html = format!(
        "<!doctype html><meta charset=\"utf-8\"><style>html,body{{margin:0;background:{BG}}}\
         pre{{margin:0;padding:{PAD}px;font:{FONT_PX}px/{LINE} 'Cascadia Mono',Consolas,monospace;\
         color:{FG};white-space:pre}}</style><pre>{body}</pre>"
    );
    std::fs::write(dir.join(format!("{name}.html")), html).expect("screenshot html");
    std::fs::write(
        dir.join(format!("{name}.size")),
        format!("{width},{height}"),
    )
    .expect("screenshot size");
}
