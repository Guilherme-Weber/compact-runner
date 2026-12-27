//! Pure drawing of the start menu (no file system I/O): header with the config and the
//! auto-updater state, options, single-folder field and update modals.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Clear, Paragraph, Wrap},
};

use crate::i18n::{tr, trf};
use crate::report::printable;
use crate::update::{self, ReleaseInfo};

use super::super::session::{MIN_HEIGHT, MIN_WIDTH, admin_badge, render_too_small};
use super::super::theme::Theme;
use super::super::widgets::{bold, key_hints, panel, selected};
use super::state::{MenuMode, MenuState, UpdateBanner};

pub(super) fn render_menu(frame: &mut Frame<'_>, st: &mut MenuState, t: Theme) {
    st.clear_option_rects();
    let area = frame.area();

    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        render_too_small(frame, area, t, None);
        return;
    }

    let cfg_box_height = (st.config_summary().len() as u16 + 4).clamp(6, 10);
    let [header_area, body_area, footer_area] = Layout::vertical([
        Constraint::Length(cfg_box_height),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(area);

    render_config_header(frame, header_area, st, t);

    match st.mode() {
        MenuMode::MainMenu => render_main_menu_box(frame, body_area, st, t),
        MenuMode::SingleFolderInput => render_single_folder_box(frame, body_area, st, t),
    }

    let footer_text = match st.mode() {
        MenuMode::MainMenu => tr(
            " [Enter] Confirm  [↑/↓ or 1-5] Choose  [Ctrl+V] Paste folder  [t] Theme  [q/Esc] Quit ",
        ),
        MenuMode::SingleFolderInput => tr(
            " [Enter] Start compression  [Tab] Change algorithm  [Ctrl+V] Paste path  [Ctrl+U] Clear  [Esc] Back ",
        ),
    };
    frame.render_widget(Paragraph::new(key_hints(footer_text, t)), footer_area);

    match st.update_banner() {
        UpdateBanner::Offer(rel) => render_update_offer_modal(frame, area, rel, t),
        UpdateBanner::Applying(ver) => {
            render_update_applying_modal(frame, area, ver, st.spinner_char(), t);
        }
        _ => {}
    }
}

fn render_config_header(frame: &mut Frame<'_>, area: Rect, st: &MenuState, t: Theme) {
    let admin_span = admin_badge(st.elevated(), t);

    let update_span = match st.update_banner() {
        UpdateBanner::Disabled => Span::styled(
            format!(" v{} ", update::current_version()),
            Style::new().fg(t.label),
        ),
        UpdateBanner::Checking => Span::styled(
            trf!(" {0} checking for updates... ", st.spinner_char()),
            Style::new().fg(t.accent),
        ),
        UpdateBanner::UpToDate => Span::styled(
            trf!(" ✓ v{0} (up to date) ", update::current_version()),
            Style::new().fg(t.ok),
        ),
        UpdateBanner::Offer(rel) => {
            Span::styled(trf!(" ! new version v{0} ", rel.version), bold(t.warn))
        }
        UpdateBanner::Applying(ver) => Span::styled(
            trf!(" {0} updating to v{1}... ", st.spinner_char(), ver),
            bold(t.accent),
        ),
        UpdateBanner::Failed(err) if err.is_offline() => Span::styled(
            trf!(" v{0} (offline / no release) ", update::current_version()),
            Style::new().fg(t.label),
        ),
        UpdateBanner::Failed(err) => Span::styled(
            trf!(" ✗ update failed: {0} ", printable(&err.to_string())),
            bold(t.fail),
        ),
    };

    let block = panel(t, false)
        .title(Line::from(vec![
            Span::styled(" compact-runner ", bold(t.title)),
            Span::styled("│ ", Style::new().fg(t.border)),
            admin_span,
            Span::raw(" "),
        ]))
        .title_top(Line::from(update_span).right_aligned());

    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = Vec::with_capacity(st.config_summary().len() + 2);
    lines.push(Line::from(vec![
        Span::styled("Config: ", Style::new().fg(t.label)),
        Span::styled(st.config_path_display(), Style::new().fg(t.accent)),
    ]));
    for item in st.config_summary() {
        lines.push(Line::from(vec![
            Span::styled("  • ", Style::new().fg(t.label)),
            Span::styled(item.as_str(), Style::new().fg(t.text)),
        ]));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_main_menu_box(frame: &mut Frame<'_>, area: Rect, st: &mut MenuState, t: Theme) {
    let block = panel(t, true).title(Span::styled(
        tr(" What do you want to do? "),
        bold(t.accent),
    ));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    let options = [
        (
            tr("[1] Compress all folders (default)"),
            tr(
                "Runs every drive and rule of compact-runner.toml in parallel (1 compact per drive).",
            ),
        ),
        (
            tr("[2] Compress one folder"),
            tr("Paste (Ctrl+V / Win+V / right click) or type the path of a folder."),
        ),
        (
            tr("[3] Uncompress excluded folders (follow config)"),
            tr(
                "Runs compact /U /S /A /I /EXE on every folder in excludes (Windows, etc.) in parallel per drive.",
            ),
        ),
        (tr("[4] Quit"), tr("Closes compact-runner.")),
        (
            tr("[5] Create a Start Menu shortcut"),
            tr("Finds compact-runner in Windows search; pick it again if you move the program."),
        ),
    ];

    // Blank lines between the options only when all of them fit that way.
    let step = if usize::from(inner.height) >= options.len() * 3 {
        3
    } else {
        2
    };
    let mut y = inner.y.saturating_add(step - 2);
    for (idx, (title, subtitle)) in options.iter().enumerate() {
        if y + 2 > inner.bottom() {
            break;
        }
        let opt_rect = Rect::new(inner.x, y, inner.width, 2);
        st.push_option_rect(idx, opt_rect);

        let is_selected = idx == st.selected();
        let prefix = if is_selected { " ▸ " } else { "   " };
        let title_style = if is_selected {
            selected(t)
        } else {
            bold(t.title)
        };

        let (subtitle, subtitle_color) = match st.shortcut() {
            Some(Ok(link)) if idx == 4 => (trf!("✓ Shortcut created: {0}", link), t.ok),
            Some(Err(err)) if idx == 4 => (trf!("✗ Shortcut not created: {0}", err), t.fail),
            _ => ((*subtitle).to_owned(), t.label),
        };
        let lines = vec![
            Line::from(vec![
                Span::styled(prefix, bold(t.accent)),
                Span::styled(format!(" {title} "), title_style),
            ]),
            Line::from(Span::styled(
                format!("     {subtitle}"),
                Style::new().fg(subtitle_color),
            )),
        ];
        frame.render_widget(Paragraph::new(lines), opt_rect);
        y = y.saturating_add(step);
    }
}

fn render_single_folder_box(frame: &mut Frame<'_>, area: Rect, st: &MenuState, t: Theme) {
    let block = panel(t, true).title(Span::styled(tr(" Compress one folder "), bold(t.accent)));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 6 || inner.width < 10 {
        return;
    }

    // Single border depth: no nested inner box around the input field.
    let [hint_area, input_area, rule_area, status_area, alg_area] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Fill(1),
    ])
    .areas(inner);

    frame.render_widget(
        Paragraph::new(
            tr("Paste (Ctrl+V / Win+V / right click / Shift+Ins) or type the folder path and press Enter:"),
        )
        .style(Style::new().fg(t.label))
        .wrap(Wrap { trim: true }),
        hint_area,
    );

    // Horizontal cell-width scrolling so long pasted paths stay visible around the cursor
    let prompt = " ▸ ";
    let prompt_w = Span::raw(prompt).width() as u16;
    let avail_w = input_area.width.saturating_sub(prompt_w).max(1) as usize;
    let (visible_text, cursor_col) =
        visible_input_window(st.input_text(), st.cursor_chars(), avail_w);

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(prompt, bold(t.accent)),
            Span::styled(visible_text, Style::new().fg(t.text)),
        ])),
        input_area,
    );
    frame.render_widget(
        Paragraph::new("─".repeat(usize::from(rule_area.width))).style(Style::new().fg(t.border)),
        rule_area,
    );

    let cursor_x = input_area
        .x
        .saturating_add(prompt_w)
        .saturating_add(cursor_col)
        .min(input_area.right().saturating_sub(1));
    frame.set_cursor_position((cursor_x, input_area.y));

    let status_line = if let Some(err) = st.input_error() {
        Line::from(Span::styled(format!("! {err}"), bold(t.fail)))
    } else if let Some(path) = st.current_input_path() {
        if st.input_dir_exists() {
            Line::from(Span::styled(
                trf!("✓ Folder found: {0}", path.display()),
                bold(t.ok),
            ))
        } else {
            Line::from(Span::styled(
                tr("! Folder not found yet (check the path)"),
                Style::new().fg(t.warn),
            ))
        }
    } else {
        Line::from(Span::styled(
            tr("Example: D:\\Games\\Cyberpunk 2077  or  \"C:\\Users\\YourUser\\Downloads\""),
            Style::new().fg(t.label),
        ))
    };
    frame.render_widget(Paragraph::new(status_line), status_area);

    let alg_line = Line::from(vec![
        Span::styled(tr("Algorithm: "), Style::new().fg(t.label)),
        Span::styled(format!(" {} ", st.selected_algorithm()), selected(t)),
        Span::styled(
            tr("  (press Tab to switch between XPRESS4K / XPRESS8K / XPRESS16K / LZX)"),
            Style::new().fg(t.label),
        ),
    ]);
    frame.render_widget(Paragraph::new(alg_line), alg_area);
}

/// Slices `input` into a horizontal window of at most `max_cells` terminal cells so the cursor
/// always remains visible even when pasting very long paths into narrow terminals.
fn visible_input_window(input: &str, cursor_chars: usize, max_cells: usize) -> (String, u16) {
    let chars: Vec<char> = input.chars().collect();
    let cursor = cursor_chars.min(chars.len());
    let mut widths: Vec<usize> = Vec::with_capacity(chars.len());
    for &c in &chars {
        let mut buf = [0u8; 4];
        let s: &str = c.encode_utf8(&mut buf);
        widths.push(Span::raw(s).width());
    }

    // Reserve 1 cell for the terminal cursor when at the end of the text
    let budget = max_cells.saturating_sub(1).max(1);
    let mut start = 0usize;
    let mut cursor_w: usize = widths[..cursor].iter().sum();
    while cursor_w > budget && start < cursor {
        cursor_w = cursor_w.saturating_sub(widths[start]);
        start += 1;
    }

    let mut acc = 0usize;
    let mut out = String::new();
    for i in start..chars.len() {
        if acc + widths[i] > max_cells {
            break;
        }
        acc += widths[i];
        out.push(chars[i]);
    }

    (out, cursor_w as u16)
}

fn render_update_offer_modal(frame: &mut Frame<'_>, area: Rect, rel: &ReleaseInfo, t: Theme) {
    let popup = area.centered(Constraint::Percentage(68), Constraint::Length(9));
    frame.render_widget(Clear, popup);

    let lines = vec![
        Line::from(vec![
            Span::styled(tr("New version available: "), Style::new().fg(t.text)),
            Span::styled(format!("v{}", rel.version), bold(t.ok)),
            Span::styled(
                trf!("  (current: v{0})", update::current_version()),
                Style::new().fg(t.label),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            tr(
                "The package will be downloaded from GitHub, checked with SHA-256, and your compact-runner.toml will be kept.",
            ),
            Style::new().fg(t.label),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled("  [Y / S] ", bold(t.ok)),
            Span::styled(tr("Update now and restart    "), Style::new().fg(t.text)),
            Span::styled("[N / Esc] ", bold(t.label)),
            Span::styled(tr("Continue without updating"), Style::new().fg(t.label)),
        ]),
    ];

    let block = panel(t, true)
        .border_style(Style::new().fg(t.warn))
        .title(Span::styled(
            tr(" Auto-Updater — New Release "),
            bold(t.warn),
        ));

    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: true }).block(block),
        popup,
    );
}

fn render_update_applying_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    version: &str,
    spinner: &str,
    t: Theme,
) {
    let popup = area.centered(Constraint::Percentage(62), Constraint::Length(5));
    frame.render_widget(Clear, popup);

    let lines = vec![
        Line::from(Span::styled(
            trf!(
                " {0} Downloading v{1}, checking SHA-256 and replacing the executable...",
                spinner,
                version
            ),
            bold(t.accent),
        )),
        Line::from(Span::styled(
            tr("   Please wait — the program will restart automatically."),
            Style::new().fg(t.label),
        )),
    ];

    let block = panel(t, true)
        .border_style(Style::new().fg(t.accent))
        .title(Span::styled(
            tr(" Updating compact-runner "),
            bold(t.accent),
        ));

    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::config::AppConfig;
    use crate::tui::theme::DEFAULT as TEST_THEME;
    use crate::update::{UpdateCheckOutcome, UpdateError};

    #[test]
    fn renders_startup_menu_and_single_folder_prompt_cleanly() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(
            &cfg,
            Some(Path::new(r"C:\app\compact-runner.toml")),
            true,
            true,
        );
        let backend = TestBackend::new(110, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| render_menu(f, &mut st, TEST_THEME))
            .unwrap();

        st.handle_paste(r"D:\Games\Demo", &cfg);
        terminal
            .draw(|f| render_menu(f, &mut st, TEST_THEME))
            .unwrap();
    }

    #[test]
    fn every_option_fits_the_usual_window_and_the_shortcut_result_shows() {
        let mut st = MenuState::new(&AppConfig::default(), None, true, false);
        let screen = |st: &mut MenuState, height| {
            let mut terminal = Terminal::new(TestBackend::new(110, height)).unwrap();
            terminal.draw(|f| render_menu(f, st, TEST_THEME)).unwrap();
            let buf = terminal.backend().buffer();
            buf.content()
                .iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
        };
        for height in [24, 30, 40] {
            let text = screen(&mut st, height);
            assert!(text.contains("[1]") && text.contains("[5]"), "{height}");
        }
        st.apply_shortcut_result(Ok(r"C:\Menu\compact-runner.lnk".into()));
        assert!(screen(&mut st, 30).contains(r"✓ Shortcut created: C:\Menu\compact-runner.lnk"));
        st.apply_shortcut_result(Err(anyhow::anyhow!("access denied")));
        assert!(screen(&mut st, 30).contains("✗ Shortcut not created: access denied"));
    }

    #[test]
    fn update_banner_shows_rejected_package_instead_of_offline() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(&cfg, None, true, false);
        let mut terminal = Terminal::new(TestBackend::new(140, 32)).unwrap();
        let mut header = |st: &mut MenuState| {
            terminal.draw(|f| render_menu(f, st, TEST_THEME)).unwrap();
            let buf = terminal.backend().buffer();
            (0..buf.area.width)
                .map(|x| buf[(x, 0)].symbol().to_owned())
                .collect::<String>()
        };

        st.apply_update_check(Ok(UpdateCheckOutcome::Unavailable(UpdateError::Network(
            "timeout".to_owned(),
        ))));
        assert!(header(&mut st).contains("offline / no release"));

        st.apply_update_check(Ok(UpdateCheckOutcome::Unavailable(UpdateError::Integrity(
            "package SHA-256 checksum does not match the release".to_owned(),
        ))));
        let text = header(&mut st);
        assert!(text.contains("package rejected"), "{text}");
        assert!(!text.contains("offline"));
    }

    #[test]
    fn visible_input_window_scrolls_long_paths_keeping_cursor_visible() {
        let long = r"D:\Games\SteamLibrary\steamapps\common\VeryLongGameFolderName\Binaries\Win64";
        let (vis, col) = visible_input_window(long, long.chars().count(), 24);
        assert!(Span::raw(&vis).width() <= 24);
        assert!(usize::from(col) < 24);
        assert!(vis.ends_with("Win64"));

        // Cursor near the start stays anchored at offset 0
        let (vis_start, col_start) = visible_input_window(long, 3, 24);
        assert!(vis_start.starts_with(r"D:\Games"));
        assert_eq!(col_start, 3);
    }

    /// Documentation screenshot of the start menu (`scripts/screenshots.ps1`).
    #[test]
    #[ignore = "writes docs/images HTML (scripts/screenshots.ps1)"]
    fn documentation_screenshot_menu() {
        use crate::i18n::{Lang, with_language};
        with_language(Lang::En, || menu_shot("menu"));
        with_language(Lang::PtBr, || menu_shot("menu.pt-BR"));
    }

    /// Draws the screenshot fixture in the current language (state built after the switch).
    fn menu_shot(name: &str) {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(
            &cfg,
            Some(Path::new(r"C:\Tools\compact-runner\compact-runner.toml")),
            true,
            true,
        );
        let mut terminal = Terminal::new(TestBackend::new(110, 32)).unwrap();
        terminal
            .draw(|f| render_menu(f, &mut st, TEST_THEME))
            .unwrap();
        crate::tui::shots::write_shot(name, terminal.backend().buffer());
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;
    use ratatui::text::Span;

    use super::visible_input_window;

    proptest! {
        #[test]
        fn input_window_fits_and_keeps_the_cursor_visible(
            input in "[a-zA-Z0-9 :\\\\.\u{4e00}-\u{4e20}\u{e9}]{0,80}",
            cursor in 0usize..100,
            max_cells in 1usize..60,
        ) {
            let (shown, cursor_col) = visible_input_window(&input, cursor, max_cells);
            prop_assert!(Span::raw(shown.as_str()).width() <= max_cells);
            prop_assert!(usize::from(cursor_col) <= max_cells.saturating_sub(1).max(1));
            prop_assert!(input.contains(shown.as_str()));
        }
    }
}
