//! Teclado, mouse e colagem do menu inicial: traduzem eventos em mudanças de `MenuState` e em
//! uma `MenuAction` para o loop de `super::run_startup_menu`.

use std::path::PathBuf;

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

use crate::config::{Algorithm, AppConfig};
use crate::elevation::read_clipboard_text_async;
use crate::update::ReleaseInfo;

use super::{MenuMode, MenuState, UpdateBanner};

/// Remove espaços, quebras de linha e aspas (ex.: "Copiar como caminho" do Windows Explorer).
pub fn sanitize_pasted_path(raw: &str) -> String {
    let single_line: String = raw
        .chars()
        .filter(|&c| c != '\r' && c != '\n')
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    strip_surrounding_quotes(single_line.trim()).to_owned()
}

pub(super) fn strip_surrounding_quotes(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .or_else(|| {
            s.strip_prefix('\'')
                .and_then(|rest| rest.strip_suffix('\''))
        })
        .unwrap_or(s)
}

pub(super) fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map_or(s.len(), |(byte_idx, _)| byte_idx)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum MenuAction {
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

pub(super) fn handle_menu_key(
    st: &mut MenuState,
    key: KeyEvent,
    cfg: &AppConfig,
) -> (bool, MenuAction) {
    if key.kind != KeyEventKind::Press {
        return (false, MenuAction::None);
    }

    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if ctrl && lower_code(key.code) == KeyCode::Char('c') {
        return (true, MenuAction::Quit);
    }

    // Modal do auto-updater tem prioridade sobre o menu
    if let Some(handled) = handle_update_modal_key(st, key) {
        return handled;
    }

    // Suporte nativo a colar via Ctrl+V (também disparado pelo Win+V) e Shift+Insert em qualquer tela do menu
    let is_ctrl_v = ctrl && lower_code(key.code) == KeyCode::Char('v');
    let is_shift_insert =
        key.code == KeyCode::Insert && key.modifiers.contains(KeyModifiers::SHIFT);
    if is_ctrl_v || is_shift_insert {
        return (true, MenuAction::PasteFromClipboard);
    }

    match st.mode {
        MenuMode::MainMenu => handle_main_menu_key(st, key),
        MenuMode::SingleFolderInput => handle_single_folder_key(st, key, cfg),
    }
}

/// `Some` quando o modal de atualização está aberto e consome a tecla.
fn handle_update_modal_key(st: &mut MenuState, key: KeyEvent) -> Option<(bool, MenuAction)> {
    match &st.update_banner {
        UpdateBanner::Offer(rel) => Some(match lower_code(key.code) {
            KeyCode::Char('y' | 's') => {
                let release = rel.clone();
                st.update_banner = UpdateBanner::Applying(release.version.clone());
                (true, MenuAction::StartUpdate(release))
            }
            KeyCode::Char('n') | KeyCode::Esc | KeyCode::Enter => {
                st.update_banner = UpdateBanner::UpToDate;
                (true, MenuAction::None)
            }
            _ => (false, MenuAction::None),
        }),
        UpdateBanner::Applying(_) => Some((false, MenuAction::None)),
        _ => None,
    }
}

/// Ação da opção `idx` do menu principal (Enter, tecla numérica ou clique).
pub(super) fn activate_option(st: &mut MenuState, idx: usize) -> (bool, MenuAction) {
    st.selected = idx;
    match idx {
        0 => (true, MenuAction::RunAll),
        1 => {
            st.mode = MenuMode::SingleFolderInput;
            st.input_error = None;
            (true, MenuAction::None)
        }
        2 => (true, MenuAction::UncompactExcluded),
        _ => (true, MenuAction::Quit),
    }
}

fn handle_main_menu_key(st: &mut MenuState, key: KeyEvent) -> (bool, MenuAction) {
    match lower_code(key.code) {
        KeyCode::Up | KeyCode::Char('k') => {
            st.selected = if st.selected == 0 { 3 } else { st.selected - 1 };
            (true, MenuAction::None)
        }
        KeyCode::Down | KeyCode::Char('j') => {
            st.selected = (st.selected + 1) % 4;
            (true, MenuAction::None)
        }
        KeyCode::Char(digit @ '1'..='4') => activate_option(st, usize::from(digit as u8 - b'1')),
        KeyCode::Char('q') | KeyCode::Esc => (true, MenuAction::Quit),
        KeyCode::Char('t') => (true, MenuAction::CycleTheme),
        KeyCode::Enter => activate_option(st, st.selected),
        _ => (false, MenuAction::None),
    }
}

fn handle_single_folder_key(
    st: &mut MenuState,
    key: KeyEvent,
    cfg: &AppConfig,
) -> (bool, MenuAction) {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if ctrl && lower_code(key.code) == KeyCode::Char('u') {
        st.input.clear();
        st.cursor_chars = 0;
        st.algorithm_overridden = false;
        st.selected_algorithm = cfg.default_single_folder_algorithm;
        st.input_error = None;
        return (true, MenuAction::None);
    }

    let len = st.input.chars().count();
    match key.code {
        KeyCode::Esc => {
            st.mode = MenuMode::MainMenu;
            st.input_error = None;
        }
        KeyCode::Tab => {
            st.selected_algorithm = st.selected_algorithm.next();
            st.algorithm_overridden = true;
        }
        KeyCode::Left => st.cursor_chars = st.cursor_chars.saturating_sub(1),
        KeyCode::Right => st.cursor_chars = (st.cursor_chars + 1).min(len),
        KeyCode::Home => st.cursor_chars = 0,
        KeyCode::End => st.cursor_chars = len,
        KeyCode::Backspace => {
            if st.cursor_chars > 0 {
                st.cursor_chars -= 1;
                remove_char_at_cursor(st, cfg);
            }
        }
        KeyCode::Delete => {
            if st.cursor_chars < len {
                remove_char_at_cursor(st, cfg);
            }
        }
        KeyCode::Enter => return submit_single_folder(st),
        KeyCode::Char(c)
            if !c.is_control() && !ctrl && !key.modifiers.contains(KeyModifiers::ALT) =>
        {
            let byte_pos = char_to_byte_idx(&st.input, st.cursor_chars);
            st.input.insert(byte_pos, c);
            st.cursor_chars += 1;
            st.refresh_input_state(cfg);
        }
        _ => return (false, MenuAction::None),
    }
    (true, MenuAction::None)
}

fn remove_char_at_cursor(st: &mut MenuState, cfg: &AppConfig) {
    let start = char_to_byte_idx(&st.input, st.cursor_chars);
    let end = char_to_byte_idx(&st.input, st.cursor_chars + 1);
    st.input.replace_range(start..end, "");
    st.refresh_input_state(cfg);
}

fn submit_single_folder(st: &mut MenuState) -> (bool, MenuAction) {
    match st.current_input_path() {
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
    }
}

pub(super) fn handle_menu_paste(st: &mut MenuState, text: &str, cfg: &AppConfig) -> bool {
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

pub(super) fn handle_menu_mouse(st: &mut MenuState, m: MouseEvent) -> (bool, MenuAction) {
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
        let idx = *idx;
        return activate_option(st, idx);
    }
    (false, MenuAction::None)
}

pub(super) async fn paste_clipboard_into_menu(st: &mut MenuState, cfg: &AppConfig) {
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

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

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
    fn number_keys_and_enter_activate_the_same_options() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(&cfg, None, true, "default", false);
        assert_eq!(
            handle_menu_key(&mut st, press(KeyCode::Char('3')), &cfg).1,
            MenuAction::UncompactExcluded
        );
        assert_eq!(
            handle_menu_key(&mut st, press(KeyCode::Char('4')), &cfg).1,
            MenuAction::Quit
        );
        handle_menu_key(&mut st, press(KeyCode::Up), &cfg);
        assert_eq!(st.selected, 2);
        assert_eq!(
            handle_menu_key(&mut st, press(KeyCode::Enter), &cfg).1,
            MenuAction::UncompactExcluded
        );
        handle_menu_key(&mut st, press(KeyCode::Char('2')), &cfg);
        assert_eq!(st.mode, MenuMode::SingleFolderInput);
    }

    #[test]
    fn single_folder_editing_keys_move_cursor_and_delete_chars() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(&cfg, None, true, "default", false);
        st.mode = MenuMode::SingleFolderInput;
        for c in "D:\\Jxgos".chars() {
            handle_menu_key(&mut st, press(KeyCode::Char(c)), &cfg);
        }
        assert_eq!(st.input, r"D:\Jxgos");
        for _ in 0..3 {
            handle_menu_key(&mut st, press(KeyCode::Left), &cfg);
        }
        handle_menu_key(&mut st, press(KeyCode::Backspace), &cfg);
        handle_menu_key(&mut st, press(KeyCode::Char('o')), &cfg);
        assert_eq!(st.input, r"D:\Jogos");
        handle_menu_key(&mut st, press(KeyCode::Home), &cfg);
        handle_menu_key(&mut st, press(KeyCode::Delete), &cfg);
        assert_eq!(st.input, r":\Jogos");
        handle_menu_key(&mut st, press(KeyCode::End), &cfg);
        assert_eq!(st.cursor_chars, st.input.chars().count());

        // Enter com pasta inexistente mostra erro e não dispara a run.
        let (_, act) = handle_menu_key(&mut st, press(KeyCode::Enter), &cfg);
        assert_eq!(act, MenuAction::None);
        assert!(
            st.input_error
                .as_deref()
                .is_some_and(|e| e.contains("não encontrada"))
        );
        handle_menu_key(&mut st, press(KeyCode::Esc), &cfg);
        assert_eq!(st.mode, MenuMode::MainMenu);
    }
}
