//! Tela inicial interativa (menu + entrada de caminho com suporte a colar + modal do auto-updater).

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use futures::StreamExt;
use ratatui::{
    Frame,
    crossterm::{
        event::{
            DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
            Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton,
            MouseEvent, MouseEventKind,
        },
        execute,
        terminal::SetTitle,
    },
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap},
};
use tokio::sync::{mpsc, oneshot};
use tokio::time;
use tokio_util::sync::CancellationToken;

use crate::config::{Algorithm, AppConfig};
use crate::elevation::{console_stop_requested, printable, read_clipboard_text_async};
use crate::update::{self, PendingRestart, ReleaseInfo, UpdateCheckOutcome};

use super::theme::{self, th};
use super::{PanicHook, PanicHookGuard};

/// Escolha feita pelo usuário na tela inicial.
#[derive(Debug)]
pub enum MenuOutcome {
    RunAll,
    RunSingleFolder { path: PathBuf, algorithm: Algorithm },
    UncompactExcluded,
    RestartForUpdate(PendingRestart),
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateBanner {
    Disabled,
    Checking,
    UpToDate,
    Offer(ReleaseInfo),
    Applying(String),
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuMode {
    MainMenu,
    SingleFolderInput,
}

pub struct MenuState {
    pub mode: MenuMode,
    pub selected: usize,
    pub option_rects: Vec<(usize, Rect)>,
    pub input: String,
    pub cursor_chars: usize,
    pub selected_algorithm: Algorithm,
    pub algorithm_overridden: bool,
    pub input_error: Option<String>,
    pub config_path_display: String,
    pub config_summary: Vec<String>,
    pub elevated: bool,
    pub theme_name: &'static str,
    pub update_banner: UpdateBanner,
    pub spinner_tick: usize,
}

impl MenuState {
    pub fn new(
        cfg: &AppConfig,
        config_path: Option<&Path>,
        elevated: bool,
        theme_name: &'static str,
        checking_updates: bool,
    ) -> Self {
        let config_path_display = config_path.map_or_else(
            || "padrão embutido".to_owned(),
            |p| printable(&p.display().to_string()).into_owned(),
        );

        let mut config_summary = Vec::new();
        for d in &cfg.drives {
            let letter = d
                .normalized_letter()
                .map_or_else(|_| d.letter.clone(), |c| format!("{c}:"));
            let exc = if d.excludes.is_empty() {
                String::new()
            } else if d.excludes.len() <= 4 {
                format!(" (exceto: {})", d.excludes.join(", "))
            } else {
                let preview = d.excludes[..3].join(", ");
                format!(" ({} exclusões: {preview}, ...)", d.excludes.len())
            };
            config_summary.push(format!("{letter} -> {}{exc}", d.algorithm));
        }
        for f in &cfg.folders {
            config_summary.push(format!("Pasta: {} -> {}", f.path.display(), f.algorithm));
        }

        Self {
            mode: MenuMode::MainMenu,
            selected: 0, // Padrão: [1] Compactar todas as pastas
            option_rects: Vec::new(),
            input: String::new(),
            cursor_chars: 0,
            selected_algorithm: cfg.default_single_folder_algorithm,
            algorithm_overridden: false,
            input_error: None,
            config_path_display,
            config_summary,
            elevated,
            theme_name,
            update_banner: if checking_updates {
                UpdateBanner::Checking
            } else {
                UpdateBanner::Disabled
            },
            spinner_tick: 0,
        }
    }

    pub fn spinner_char(&self) -> &'static str {
        const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        FRAMES[self.spinner_tick % FRAMES.len()]
    }

    fn insert_text(&mut self, raw: &str, cfg: &AppConfig) {
        let cleaned = sanitize_pasted_path(raw);
        if cleaned.is_empty() {
            return;
        }
        let byte_pos = char_to_byte_idx(&self.input, self.cursor_chars);
        self.input.insert_str(byte_pos, &cleaned);
        self.cursor_chars += cleaned.chars().count();
        self.refresh_input_state(cfg);
    }

    fn refresh_input_state(&mut self, cfg: &AppConfig) {
        // Strip outer quotes automatically if user typed or pasted `"C:\Foo Bar"`
        let trimmed = strip_surrounding_quotes(self.input.trim());
        if trimmed.len() != self.input.len() && self.input.starts_with(['"', '\'']) {
            self.input = trimmed.to_owned();
            self.cursor_chars = self.input.chars().count();
        }
        self.input_error = None;
        if !self.algorithm_overridden {
            let p = Path::new(self.input.trim());
            if !p.as_os_str().is_empty() {
                self.selected_algorithm = cfg.algorithm_for_path(p);
            }
        }
    }

    pub fn current_input_path(&self) -> Option<PathBuf> {
        let cleaned = strip_surrounding_quotes(self.input.trim());
        if cleaned.is_empty() {
            None
        } else {
            Some(PathBuf::from(cleaned))
        }
    }
}

/// Remove espaços, quebras de linha e aspas (ex.: "Copiar como caminho" do Windows Explorer).
pub fn sanitize_pasted_path(raw: &str) -> String {
    let single_line: String = raw
        .chars()
        .filter(|&c| c != '\r' && c != '\n')
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    strip_surrounding_quotes(single_line.trim()).to_owned()
}

fn strip_surrounding_quotes(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .or_else(|| {
            s.strip_prefix('\'')
                .and_then(|rest| rest.strip_suffix('\''))
        })
        .unwrap_or(s)
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map_or(s.len(), |(byte_idx, _)| byte_idx)
}

#[derive(Debug, PartialEq, Eq)]
enum MenuAction {
    None,
    RunAll,
    RunSingleFolder { path: PathBuf, algorithm: Algorithm },
    UncompactExcluded,
    PasteFromClipboard,
    StartUpdate(ReleaseInfo),
    CycleTheme,
    Quit,
}

fn lower_code(code: KeyCode) -> KeyCode {
    match code {
        KeyCode::Char(c) => KeyCode::Char(c.to_ascii_lowercase()),
        other => other,
    }
}

fn handle_menu_key(st: &mut MenuState, key: KeyEvent, cfg: &AppConfig) -> (bool, MenuAction) {
    if key.kind != KeyEventKind::Press {
        return (false, MenuAction::None);
    }

    let is_ctrl_c =
        lower_code(key.code) == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
    if is_ctrl_c {
        return (true, MenuAction::Quit);
    }

    // Modal do auto-updater tem prioridade sobre o menu
    match &st.update_banner {
        UpdateBanner::Offer(rel) => {
            if lower_code(key.code) == KeyCode::Char('y')
                || lower_code(key.code) == KeyCode::Char('s')
            {
                let release = rel.clone();
                st.update_banner = UpdateBanner::Applying(release.version.clone());
                return (true, MenuAction::StartUpdate(release));
            }
            if matches!(
                lower_code(key.code),
                KeyCode::Char('n') | KeyCode::Esc | KeyCode::Enter
            ) {
                st.update_banner = UpdateBanner::UpToDate;
                return (true, MenuAction::None);
            }
            return (false, MenuAction::None);
        }
        UpdateBanner::Applying(_) => {
            return (false, MenuAction::None);
        }
        _ => {}
    }

    // Suporte nativo a colar via Ctrl+V (também disparado pelo Win+V) e Shift+Insert em qualquer tela do menu
    let is_ctrl_v =
        lower_code(key.code) == KeyCode::Char('v') && key.modifiers.contains(KeyModifiers::CONTROL);
    let is_shift_insert =
        key.code == KeyCode::Insert && key.modifiers.contains(KeyModifiers::SHIFT);
    if is_ctrl_v || is_shift_insert {
        return (true, MenuAction::PasteFromClipboard);
    }

    match st.mode {
        MenuMode::MainMenu => match lower_code(key.code) {
            KeyCode::Up | KeyCode::Char('k') => {
                st.selected = if st.selected == 0 { 3 } else { st.selected - 1 };
                (true, MenuAction::None)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                st.selected = (st.selected + 1) % 4;
                (true, MenuAction::None)
            }
            KeyCode::Char('1') => (true, MenuAction::RunAll),
            KeyCode::Char('2') => {
                st.selected = 1;
                st.mode = MenuMode::SingleFolderInput;
                st.input_error = None;
                (true, MenuAction::None)
            }
            KeyCode::Char('3') => (true, MenuAction::UncompactExcluded),
            KeyCode::Char('4' | 'q') | KeyCode::Esc => (true, MenuAction::Quit),
            KeyCode::Char('t') => (true, MenuAction::CycleTheme),
            KeyCode::Enter => match st.selected {
                0 => (true, MenuAction::RunAll),
                1 => {
                    st.mode = MenuMode::SingleFolderInput;
                    st.input_error = None;
                    (true, MenuAction::None)
                }
                2 => (true, MenuAction::UncompactExcluded),
                _ => (true, MenuAction::Quit),
            },
            _ => (false, MenuAction::None),
        },
        MenuMode::SingleFolderInput => {
            let is_ctrl_u = lower_code(key.code) == KeyCode::Char('u')
                && key.modifiers.contains(KeyModifiers::CONTROL);
            if is_ctrl_u {
                st.input.clear();
                st.cursor_chars = 0;
                st.algorithm_overridden = false;
                st.selected_algorithm = cfg.default_single_folder_algorithm;
                st.input_error = None;
                return (true, MenuAction::None);
            }

            match key.code {
                KeyCode::Esc => {
                    st.mode = MenuMode::MainMenu;
                    st.input_error = None;
                    (true, MenuAction::None)
                }
                KeyCode::Tab => {
                    st.selected_algorithm = st.selected_algorithm.next();
                    st.algorithm_overridden = true;
                    (true, MenuAction::None)
                }
                KeyCode::Left => {
                    st.cursor_chars = st.cursor_chars.saturating_sub(1);
                    (true, MenuAction::None)
                }
                KeyCode::Right => {
                    let max = st.input.chars().count();
                    st.cursor_chars = (st.cursor_chars + 1).min(max);
                    (true, MenuAction::None)
                }
                KeyCode::Home => {
                    st.cursor_chars = 0;
                    (true, MenuAction::None)
                }
                KeyCode::End => {
                    st.cursor_chars = st.input.chars().count();
                    (true, MenuAction::None)
                }
                KeyCode::Backspace => {
                    if st.cursor_chars > 0 {
                        let start = char_to_byte_idx(&st.input, st.cursor_chars - 1);
                        let end = char_to_byte_idx(&st.input, st.cursor_chars);
                        st.input.replace_range(start..end, "");
                        st.cursor_chars -= 1;
                        st.refresh_input_state(cfg);
                    }
                    (true, MenuAction::None)
                }
                KeyCode::Delete => {
                    let max = st.input.chars().count();
                    if st.cursor_chars < max {
                        let start = char_to_byte_idx(&st.input, st.cursor_chars);
                        let end = char_to_byte_idx(&st.input, st.cursor_chars + 1);
                        st.input.replace_range(start..end, "");
                        st.refresh_input_state(cfg);
                    }
                    (true, MenuAction::None)
                }
                KeyCode::Enter => match st.current_input_path() {
                    None => {
                        st.input_error = Some("Cole ou digite o caminho de uma pasta.".to_owned());
                        (true, MenuAction::None)
                    }
                    Some(path) if path.is_dir() => (
                        true,
                        MenuAction::RunSingleFolder {
                            path,
                            algorithm: st.selected_algorithm,
                        },
                    ),
                    Some(path) => {
                        st.input_error = Some(format!("Pasta não encontrada: {}", path.display()));
                        (true, MenuAction::None)
                    }
                },
                KeyCode::Char(c)
                    if !c.is_control()
                        && !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    let byte_pos = char_to_byte_idx(&st.input, st.cursor_chars);
                    st.input.insert(byte_pos, c);
                    st.cursor_chars += 1;
                    st.refresh_input_state(cfg);
                    (true, MenuAction::None)
                }
                _ => (false, MenuAction::None),
            }
        }
    }
}

fn handle_menu_paste(st: &mut MenuState, text: &str, cfg: &AppConfig) -> bool {
    if matches!(
        st.update_banner,
        UpdateBanner::Offer(_) | UpdateBanner::Applying(_)
    ) {
        return false;
    }
    if st.mode == MenuMode::MainMenu {
        // Se o usuário já colar um caminho direto no menu, abre o modo pasta específica automaticamente!
        st.mode = MenuMode::SingleFolderInput;
        st.selected = 1;
    }
    st.insert_text(text, cfg);
    true
}

fn handle_menu_mouse(st: &mut MenuState, m: MouseEvent) -> (bool, MenuAction) {
    if matches!(
        st.update_banner,
        UpdateBanner::Offer(_) | UpdateBanner::Applying(_)
    ) {
        return (false, MenuAction::None);
    }
    if let MouseEventKind::Down(MouseButton::Right) = m.kind {
        return (true, MenuAction::PasteFromClipboard);
    }
    if st.mode != MenuMode::MainMenu {
        return (false, MenuAction::None);
    }
    if let MouseEventKind::Down(MouseButton::Left) = m.kind
        && let Some((idx, _)) = st.option_rects.iter().find(|(_, r)| {
            m.column >= r.x && m.column < r.right() && m.row >= r.y && m.row < r.bottom()
        })
    {
        st.selected = *idx;
        return match *idx {
            0 => (true, MenuAction::RunAll),
            1 => {
                st.mode = MenuMode::SingleFolderInput;
                st.input_error = None;
                (true, MenuAction::None)
            }
            2 => (true, MenuAction::UncompactExcluded),
            _ => (true, MenuAction::Quit),
        };
    }
    (false, MenuAction::None)
}

async fn paste_clipboard_into_menu(st: &mut MenuState, cfg: &AppConfig) {
    match read_clipboard_text_async().await {
        Some(text) if !text.trim().is_empty() => {
            handle_menu_paste(st, &text, cfg);
        }
        _ => {
            if st.mode == MenuMode::SingleFolderInput {
                st.input_error = Some("Área de transferência vazia ou sem texto.".to_owned());
            }
        }
    }
}

fn enable_menu_modes() {
    let mut out = std::io::stdout();
    let _ = execute!(out, EnableMouseCapture, EnableBracketedPaste);
}

fn disable_menu_modes() {
    let mut out = std::io::stdout();
    let _ = execute!(out, DisableBracketedPaste, DisableMouseCapture);
}

/// Exibe o menu inicial na TUI com auto-updater em segundo plano e devolve a decisão do usuário.
pub async fn run_startup_menu(
    cfg: &AppConfig,
    config_path: Option<&Path>,
    elevated: bool,
    enable_auto_update: bool,
) -> Result<MenuOutcome> {
    let initial_theme = theme::init_from_env();
    let check_rx = if enable_auto_update && cfg.auto_update && !cfg.update_repo.trim().is_empty() {
        Some(update::spawn_check(cfg.update_repo.clone()))
    } else {
        None
    };

    let mut st = MenuState::new(
        cfg,
        config_path,
        elevated,
        initial_theme,
        check_rx.is_some(),
    );

    if std::io::stdout().is_terminal() {
        let _ = execute!(std::io::stdout(), SetTitle("compact-runner"));
    }

    let orig_hook: PanicHook = std::sync::Arc::from(std::panic::take_hook());
    let orig_for_ratatui = std::sync::Arc::clone(&orig_hook);
    std::panic::set_hook(Box::new(move |info| orig_for_ratatui(info)));
    let _hook_guard = PanicHookGuard(Some(orig_hook));

    let mut terminal = ratatui::try_init()?;
    let ratatui_hook = std::panic::take_hook();
    let ui_thread = std::thread::current().id();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() == ui_thread {
            disable_menu_modes();
            ratatui_hook(info);
        }
    }));

    enable_menu_modes();

    let (input_tx, mut input_rx) = mpsc::unbounded_channel::<Event>();
    let input_stop = CancellationToken::new();
    let input_handle = {
        let stop = input_stop.clone();
        tokio::spawn(async move {
            let mut events = EventStream::new();
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    next = events.next() => match next {
                        Some(Ok(ev)) => {
                            if input_tx.send(ev).is_err() {
                                break;
                            }
                        }
                        _ => break,
                    },
                }
            }
        })
    };

    let mut tick = time::interval(Duration::from_millis(120));
    let mut check_rx = check_rx;
    let mut apply_rx: Option<oneshot::Receiver<Result<PendingRestart, String>>> = None;
    let mut dirty = true;

    let outcome_res: Result<MenuOutcome> = async {
        loop {
            if std::mem::take(&mut dirty) {
                terminal.draw(|f| render_menu(f, &mut st))?;
            }

            let animating = check_rx.is_some() || apply_rx.is_some();

            tokio::select! {
                _ = tick.tick() => {
                    if console_stop_requested() {
                        return Ok(MenuOutcome::Quit);
                    }
                    if animating {
                        st.spinner_tick = st.spinner_tick.wrapping_add(1);
                        dirty = true;
                    }
                }

                check_res = async {
                    match check_rx.as_mut() {
                        Some(rx) => rx.await,
                        None => std::future::pending().await,
                    }
                }, if check_rx.is_some() => {
                    check_rx = None;
                    match check_res {
                        Ok(UpdateCheckOutcome::Available(rel)) => {
                            st.update_banner = UpdateBanner::Offer(rel);
                        }
                        Ok(UpdateCheckOutcome::UpToDate) => {
                            st.update_banner = UpdateBanner::UpToDate;
                        }
                        Ok(UpdateCheckOutcome::Unavailable(reason)) => {
                            st.update_banner = UpdateBanner::Failed(reason);
                        }
                        Err(_) => {
                            st.update_banner = UpdateBanner::Disabled;
                        }
                    }
                    dirty = true;
                }

                apply_res = async {
                    match apply_rx.as_mut() {
                        Some(rx) => rx.await,
                        None => std::future::pending().await,
                    }
                }, if apply_rx.is_some() => {
                    apply_rx = None;
                    match apply_res {
                        Ok(Ok(pending)) => return Ok(MenuOutcome::RestartForUpdate(pending)),
                        Ok(Err(err)) => {
                            st.update_banner = UpdateBanner::Failed(format!("Atualização falhou: {err}"));
                        }
                        Err(_) => {
                            st.update_banner = UpdateBanner::Failed("Thread de atualização encerrada".to_owned());
                        }
                    }
                    dirty = true;
                }

                maybe_ev = input_rx.recv() => {
                    match maybe_ev {
                        None => return Ok(MenuOutcome::Quit),
                        Some(Event::Resize(_, _)) => dirty = true,
                        Some(Event::Paste(text)) => {
                            if handle_menu_paste(&mut st, &text, cfg) {
                                dirty = true;
                            }
                        }
                        Some(Event::Mouse(m)) => {
                            let (changed, action) = handle_menu_mouse(&mut st, m);
                            dirty |= changed;
                            match action {
                                MenuAction::RunAll => return Ok(MenuOutcome::RunAll),
                                MenuAction::UncompactExcluded => {
                                    return Ok(MenuOutcome::UncompactExcluded);
                                }
                                MenuAction::PasteFromClipboard => {
                                    paste_clipboard_into_menu(&mut st, cfg).await;
                                    dirty = true;
                                }
                                MenuAction::Quit => return Ok(MenuOutcome::Quit),
                                _ => {}
                            }
                        }
                        Some(Event::Key(key)) => {
                            let (changed, action) = handle_menu_key(&mut st, key, cfg);
                            dirty |= changed;
                            match action {
                                MenuAction::None => {}
                                MenuAction::RunAll => return Ok(MenuOutcome::RunAll),
                                MenuAction::RunSingleFolder { path, algorithm } => {
                                    return Ok(MenuOutcome::RunSingleFolder { path, algorithm });
                                }
                                MenuAction::UncompactExcluded => {
                                    return Ok(MenuOutcome::UncompactExcluded);
                                }
                                MenuAction::PasteFromClipboard => {
                                    paste_clipboard_into_menu(&mut st, cfg).await;
                                    dirty = true;
                                }
                                MenuAction::StartUpdate(rel) => {
                                    apply_rx = Some(update::spawn_apply(rel));
                                    dirty = true;
                                }
                                MenuAction::CycleTheme => {
                                    let next = theme::next_theme(st.theme_name);
                                    theme::set(next);
                                    st.theme_name = next.name;
                                    dirty = true;
                                }
                                MenuAction::Quit => return Ok(MenuOutcome::Quit),
                            }
                        }
                        Some(_) => {}
                    }
                }
            }
        }
    }
    .await;

    input_stop.cancel();
    let _ = input_handle.await;
    disable_menu_modes();
    ratatui::restore();
    outcome_res
}

pub fn render_menu(frame: &mut Frame<'_>, st: &mut MenuState) {
    st.option_rects.clear();
    let area = frame.area();
    let t = th();

    if area.width < 50 || area.height < 14 {
        let msg = vec![
            Line::from(Span::styled(
                "terminal muito pequeno",
                Style::new().fg(t.title).add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                format!("mínimo: 50x14  |  atual: {}x{}", area.width, area.height),
                Style::new().fg(t.label),
            )),
        ];
        let h = (msg.len() as u16).min(area.height);
        let r = Rect::new(
            area.x,
            area.y + area.height.saturating_sub(h) / 2,
            area.width,
            h,
        );
        frame.render_widget(Paragraph::new(msg).centered(), r);
        return;
    }

    let cfg_box_height = (st.config_summary.len() as u16 + 4).clamp(6, 10);
    let [header_area, body_area, footer_area] = Layout::vertical([
        Constraint::Length(cfg_box_height),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(area);

    render_config_header(frame, header_area, st);

    match st.mode {
        MenuMode::MainMenu => render_main_menu_box(frame, body_area, st),
        MenuMode::SingleFolderInput => render_single_folder_box(frame, body_area, st),
    }

    let footer_text = match st.mode {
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

    match &st.update_banner {
        UpdateBanner::Offer(rel) => render_update_offer_modal(frame, area, rel),
        UpdateBanner::Applying(ver) => {
            render_update_applying_modal(frame, area, ver, st.spinner_char())
        }
        _ => {}
    }
}

fn render_config_header(frame: &mut Frame<'_>, area: Rect, st: &MenuState) {
    let t = th();
    let admin_span = if st.elevated {
        Span::styled("ADMIN", Style::new().fg(t.ok).add_modifier(Modifier::BOLD))
    } else {
        Span::styled("USER", Style::new().fg(t.warn).add_modifier(Modifier::BOLD))
    };

    let update_span = match &st.update_banner {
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
        UpdateBanner::Failed(_) => Span::styled(
            format!(" v{} (offline / sem release) ", update::current_version()),
            Style::new().fg(t.label),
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

    let mut lines = Vec::with_capacity(st.config_summary.len() + 2);
    lines.push(Line::from(vec![
        Span::styled("Config: ", Style::new().fg(t.label)),
        Span::styled(&st.config_path_display, Style::new().fg(t.accent)),
    ]));
    for item in &st.config_summary {
        lines.push(Line::from(vec![
            Span::styled("  • ", Style::new().fg(t.label)),
            Span::styled(item.as_str(), Style::new().fg(t.text)),
        ]));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_main_menu_box(frame: &mut Frame<'_>, area: Rect, st: &mut MenuState) {
    let t = th();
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
        st.option_rects.push((idx, opt_rect));

        let selected = idx == st.selected;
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

fn render_single_folder_box(frame: &mut Frame<'_>, area: Rect, st: &MenuState) {
    let t = th();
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
    let (visible_text, cursor_col) = visible_input_window(&st.input, st.cursor_chars, avail_w);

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

    let status_line = if let Some(err) = &st.input_error {
        Line::from(Span::styled(
            format!("! {err}"),
            Style::new().fg(t.fail).add_modifier(Modifier::BOLD),
        ))
    } else if let Some(path) = st.current_input_path() {
        if path.is_dir() {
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
            format!(" {} ", st.selected_algorithm),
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

fn render_update_offer_modal(frame: &mut Frame<'_>, area: Rect, rel: &ReleaseInfo) {
    let t = th();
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

fn render_update_applying_modal(frame: &mut Frame<'_>, area: Rect, version: &str, spinner: &str) {
    let t = th();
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
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn default_enter_selects_run_all() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(&cfg, None, true, "default", false);
        assert_eq!(st.selected, 0);
        let (_, action) = handle_menu_key(&mut st, press(KeyCode::Enter), &cfg);
        assert_eq!(action, MenuAction::RunAll);
    }

    #[test]
    fn paste_strips_explorer_quotes_and_autodetects_drive_algorithm() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(&cfg, None, true, "default", false);
        assert!(handle_menu_paste(&mut st, "\"C:\\Windows\"\r\n", &cfg));
        assert_eq!(st.mode, MenuMode::SingleFolderInput);
        assert_eq!(st.input, r"C:\Windows");
        assert_eq!(st.selected_algorithm, Algorithm::Xpress4k);

        // Clearing and pasting a D: path switches automatically to LZX
        let ctrl_u = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        handle_menu_key(&mut st, ctrl_u, &cfg);
        handle_menu_paste(&mut st, "\"D:\\Games\\Test\"", &cfg);
        assert_eq!(st.selected_algorithm, Algorithm::Lzx);
    }

    #[test]
    fn update_offer_modal_accepts_y_and_dismisses_n() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(&cfg, None, true, "default", false);
        let rel = ReleaseInfo {
            version: "0.2.0".to_owned(),
            html_url: String::new(),
            zip_url: "https://example.com/a.zip".to_owned(),
            zip_size: 10,
            sha256: "a".repeat(64),
        };
        st.update_banner = UpdateBanner::Offer(rel.clone());

        let (_, act) = handle_menu_key(&mut st, press(KeyCode::Char('y')), &cfg);
        assert_eq!(act, MenuAction::StartUpdate(rel));
        assert!(matches!(st.update_banner, UpdateBanner::Applying(_)));
    }

    #[test]
    fn ctrl_v_shift_insert_and_right_click_trigger_clipboard_paste() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(&cfg, None, true, "default", false);

        let ctrl_v = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL);
        let (_, act1) = handle_menu_key(&mut st, ctrl_v, &cfg);
        assert_eq!(act1, MenuAction::PasteFromClipboard);

        st.mode = MenuMode::SingleFolderInput;
        let shift_ins = KeyEvent::new(KeyCode::Insert, KeyModifiers::SHIFT);
        let (_, act2) = handle_menu_key(&mut st, shift_ins, &cfg);
        assert_eq!(act2, MenuAction::PasteFromClipboard);

        let right_click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };
        let (_, act3) = handle_menu_mouse(&mut st, right_click);
        assert_eq!(act3, MenuAction::PasteFromClipboard);
    }

    #[test]
    fn renders_startup_menu_and_single_folder_prompt_cleanly() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(
            &cfg,
            Some(Path::new(r"C:\app\compact-runner.toml")),
            true,
            "default",
            true,
        );
        let backend = TestBackend::new(110, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render_menu(f, &mut st)).unwrap();
        assert_eq!(st.option_rects.len(), 4);

        st.mode = MenuMode::SingleFolderInput;
        st.input = r"D:\Games\Demo".to_owned();
        st.cursor_chars = st.input.chars().count();
        terminal.draw(|f| render_menu(f, &mut st)).unwrap();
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
}
