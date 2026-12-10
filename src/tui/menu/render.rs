//! Desenho puro do menu inicial (zero I/O de sistema de arquivos): cabeçalho com a config e
//! o estado do auto-updater, opções, campo de pasta específica e modais de atualização.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap},
};

use crate::report::printable;
use crate::update::{self, ReleaseInfo};

use super::super::session::{MIN_HEIGHT, MIN_WIDTH, admin_badge, render_too_small};
use super::super::theme::Theme;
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
        MenuMode::MainMenu => {
            " [Enter] Confirmar  [↑/↓ ou 1-4] Escolher  [Ctrl+V] Colar pasta direto  [t] Tema  [q/Esc] Sair "
        }
        MenuMode::SingleFolderInput => {
            " [Enter] Iniciar compactação  [Tab] Trocar algoritmo  [Ctrl+V] Colar caminho  [Ctrl+U] Limpar  [Esc] Voltar "
        }
    };
    frame.render_widget(
        Paragraph::new(footer_text).style(Style::new().fg(t.label)),
        footer_area,
    );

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
            format!(" {} verificando updates... ", st.spinner_char()),
            Style::new().fg(t.accent),
        ),
        UpdateBanner::UpToDate => Span::styled(
            format!(" ✓ v{} (atualizada) ", update::current_version()),
            Style::new().fg(t.ok),
        ),
        UpdateBanner::Offer(rel) => Span::styled(
            format!(" ! nova versão v{} ", rel.version),
            Style::new().fg(t.warn).add_modifier(Modifier::BOLD),
        ),
        UpdateBanner::Applying(ver) => Span::styled(
            format!(" {} atualizando para v{ver}... ", st.spinner_char()),
            Style::new().fg(t.accent).add_modifier(Modifier::BOLD),
        ),
        UpdateBanner::Failed(err) if err.is_offline() => Span::styled(
            format!(" v{} (offline / sem release) ", update::current_version()),
            Style::new().fg(t.label),
        ),
        UpdateBanner::Failed(err) => Span::styled(
            format!(" ✗ atualização falhou: {} ", printable(&err.to_string())),
            Style::new().fg(t.fail).add_modifier(Modifier::BOLD),
        ),
    };

    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(t.border))
        .title(Line::from(vec![
            Span::styled(
                " compact-runner ",
                Style::new().fg(t.title).add_modifier(Modifier::BOLD),
            ),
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
    let block = Block::bordered()
        .border_type(BorderType::Thick)
        .border_style(Style::new().fg(t.border_focus))
        .title(Span::styled(
            " O que você deseja fazer? ",
            Style::new().fg(t.accent).add_modifier(Modifier::BOLD),
        ));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    let options = [
        (
            "[1] Compactar todas as pastas (padrão)",
            "Executa todos os discos e regras do compact-runner.toml em paralelo (1 compact por disco).",
        ),
        (
            "[2] Compactar uma pasta específica",
            "Cole (Ctrl+V / Win+V / botão direito) ou digite o caminho de uma pasta.",
        ),
        (
            "[3] Descompactar pastas excluídas (seguir config)",
            "Roda compact /U /S /A /I /EXE em todas as pastas de excludes (Windows, etc.) em paralelo por disco.",
        ),
        ("[4] Sair", "Encerra o compact-runner."),
    ];

    let mut y = inner.y.saturating_add(1);
    for (idx, (title, subtitle)) in options.iter().enumerate() {
        if y + 2 > inner.bottom() {
            break;
        }
        let opt_rect = Rect::new(inner.x, y, inner.width, 2);
        st.push_option_rect(idx, opt_rect);

        let selected = idx == st.selected();
        let prefix = if selected { " ▸ " } else { "   " };
        let title_style = if selected {
            Style::new()
                .fg(t.accent)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            Style::new().fg(t.title).add_modifier(Modifier::BOLD)
        };

        let lines = vec![
            Line::from(vec![
                Span::styled(
                    prefix,
                    Style::new().fg(t.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" {title} "), title_style),
            ]),
            Line::from(Span::styled(
                format!("     {subtitle}"),
                Style::new().fg(t.label),
            )),
        ];
        frame.render_widget(Paragraph::new(lines), opt_rect);
        y = y.saturating_add(3);
    }
}

fn render_single_folder_box(frame: &mut Frame<'_>, area: Rect, st: &MenuState, t: Theme) {
    let block = Block::bordered()
        .border_type(BorderType::Thick)
        .border_style(Style::new().fg(t.border_focus))
        .title(Span::styled(
            " Compactar uma pasta específica ",
            Style::new().fg(t.accent).add_modifier(Modifier::BOLD),
        ));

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
            "Cole (Ctrl+V / Win+V / botão direito / Shift+Ins) ou digite o caminho da pasta e pressione Enter:",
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
            Span::styled(
                prompt,
                Style::new().fg(t.accent).add_modifier(Modifier::BOLD),
            ),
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
        Line::from(Span::styled(
            format!("! {err}"),
            Style::new().fg(t.fail).add_modifier(Modifier::BOLD),
        ))
    } else if let Some(path) = st.current_input_path() {
        if st.input_dir_exists() {
            Line::from(Span::styled(
                format!("✓ Pasta encontrada: {}", path.display()),
                Style::new().fg(t.ok).add_modifier(Modifier::BOLD),
            ))
        } else {
            Line::from(Span::styled(
                "! Pasta ainda não encontrada (verifique o caminho)",
                Style::new().fg(t.warn),
            ))
        }
    } else {
        Line::from(Span::styled(
            "Exemplo: D:\\Games\\Cyberpunk 2077  ou  \"C:\\Users\\SeuUsuario\\Downloads\"",
            Style::new().fg(t.label),
        ))
    };
    frame.render_widget(Paragraph::new(status_line), status_area);

    let alg_line = Line::from(vec![
        Span::styled("Algoritmo: ", Style::new().fg(t.label)),
        Span::styled(
            format!(" {} ", st.selected_algorithm()),
            Style::new()
                .fg(t.accent)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED),
        ),
        Span::styled(
            "  (pressione Tab para alternar entre XPRESS4K / XPRESS8K / XPRESS16K / LZX)",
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
            Span::styled("Nova versão disponível: ", Style::new().fg(t.text)),
            Span::styled(
                format!("v{}", rel.version),
                Style::new().fg(t.ok).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  (atual: v{})", update::current_version()),
                Style::new().fg(t.label),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "O pacote será baixado do GitHub, verificado via SHA-256 e seu compact-runner.toml será preservado.",
            Style::new().fg(t.label),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                "  [Y / S] ",
                Style::new().fg(t.ok).add_modifier(Modifier::BOLD),
            ),
            Span::styled("Atualizar agora e reiniciar    ", Style::new().fg(t.text)),
            Span::styled(
                "[N / Esc] ",
                Style::new().fg(t.label).add_modifier(Modifier::BOLD),
            ),
            Span::styled("Continuar sem atualizar", Style::new().fg(t.label)),
        ]),
    ];

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Thick)
        .border_style(Style::new().fg(t.warn))
        .title(Span::styled(
            " Auto-Updater — Nova Release ",
            Style::new().fg(t.warn).add_modifier(Modifier::BOLD),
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
            format!(
                " {spinner} Baixando v{version}, verificando SHA-256 e substituindo executável..."
            ),
            Style::new().fg(t.accent).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            "   Aguarde — o programa será reiniciado automaticamente.",
            Style::new().fg(t.label),
        )),
    ];

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Thick)
        .border_style(Style::new().fg(t.accent))
        .title(Span::styled(
            " Atualizando compact-runner ",
            Style::new().fg(t.accent).add_modifier(Modifier::BOLD),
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
        assert!(header(&mut st).contains("offline / sem release"));

        st.apply_update_check(Ok(UpdateCheckOutcome::Unavailable(UpdateError::Integrity(
            "checksum SHA-256 do pacote não confere com a release".to_owned(),
        ))));
        let text = header(&mut st);
        assert!(text.contains("pacote rejeitado"), "{text}");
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
        crate::tui::shots::write_shot("menu", terminal.backend().buffer());
    }
}
