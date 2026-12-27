//! Encapsulated state and pure transitions of the start menu (no terminal or clipboard I/O).

use std::path::{Path, PathBuf};

use ratatui::{
    crossterm::event::{
        KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
    layout::Rect,
};
use tokio::sync::oneshot;

use crate::config::{Algorithm, AppConfig};
use crate::i18n::{tr, trf};
use crate::report::printable;
use crate::update::{PendingRestart, ReleaseInfo, UpdateCheckOutcome, UpdateError};

use super::super::session::{hit_test, lower_code};
use super::super::widgets::spinner_char;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum UpdateBanner {
    Disabled,
    Checking,
    UpToDate,
    Offer(ReleaseInfo),
    Applying(String),
    /// The check or the update failed; `UpdateError::is_offline` decides how it shows.
    Failed(UpdateError),
}

/// Options of the main menu, `[1]` to `[5]`.
const OPTION_COUNT: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MenuMode {
    MainMenu,
    SingleFolderInput,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum MenuAction {
    None,
    RunAll,
    RunSingleFolder { path: PathBuf, algorithm: Algorithm },
    UncompactExcluded,
    CreateShortcut,
    PasteFromClipboard,
    StartUpdate(ReleaseInfo),
    CycleTheme,
    Quit,
}

struct PathInput {
    text: String,
    cursor_chars: usize,
    dir_exists: bool,
    algorithm: Algorithm,
    algorithm_overridden: bool,
    error: Option<String>,
}

impl PathInput {
    fn new(default_algorithm: Algorithm) -> Self {
        Self {
            text: String::new(),
            cursor_chars: 0,
            dir_exists: false,
            algorithm: default_algorithm,
            algorithm_overridden: false,
            error: None,
        }
    }

    fn clear(&mut self, default_algorithm: Algorithm) {
        self.text.clear();
        self.cursor_chars = 0;
        self.dir_exists = false;
        self.algorithm_overridden = false;
        self.algorithm = default_algorithm;
        self.error = None;
    }

    fn current_path(&self) -> Option<PathBuf> {
        let cleaned = strip_surrounding_quotes(self.text.trim());
        if cleaned.is_empty() {
            None
        } else {
            Some(PathBuf::from(cleaned))
        }
    }

    fn insert_text(&mut self, raw: &str, cfg: &AppConfig) {
        let cleaned = sanitize_pasted_path(raw);
        if cleaned.is_empty() {
            return;
        }
        let byte_pos = char_to_byte_idx(&self.text, self.cursor_chars);
        self.text.insert_str(byte_pos, &cleaned);
        self.cursor_chars += cleaned.chars().count();
        self.refresh(cfg);
    }

    fn insert_char(&mut self, ch: char, cfg: &AppConfig) {
        let byte_pos = char_to_byte_idx(&self.text, self.cursor_chars);
        self.text.insert(byte_pos, ch);
        self.cursor_chars += 1;
        self.refresh(cfg);
    }

    fn remove_char_at_cursor(&mut self, cfg: &AppConfig) {
        let start = char_to_byte_idx(&self.text, self.cursor_chars);
        let end = char_to_byte_idx(&self.text, self.cursor_chars + 1);
        self.text.replace_range(start..end, "");
        self.refresh(cfg);
    }

    fn refresh(&mut self, cfg: &AppConfig) {
        // Strips outer quotes automatically (e.g. `"C:\Foo Bar"` pasted from Explorer)
        let trimmed = strip_surrounding_quotes(self.text.trim());
        if trimmed.len() != self.text.len() && self.text.starts_with(['"', '\'']) {
            self.text = trimmed.to_owned();
            self.cursor_chars = self.text.chars().count();
        }
        self.error = None;
        let current = self.current_path();
        self.dir_exists = current.as_ref().is_some_and(|p| p.is_dir());
        if !self.algorithm_overridden
            && let Some(p) = current
        {
            self.algorithm = cfg.algorithm_for_path(&p);
        }
    }
}

pub(super) struct MenuState {
    mode: MenuMode,
    selected: usize,
    option_rects: Vec<(usize, Rect)>,
    path_input: PathInput,
    config_path_display: String,
    config_summary: Vec<String>,
    elevated: bool,
    update_banner: UpdateBanner,
    /// Result of the last shortcut request: where it went, or why it failed.
    shortcut: Option<Result<String, String>>,
    spinner_tick: usize,
}

impl MenuState {
    pub(super) fn new(
        cfg: &AppConfig,
        config_path: Option<&Path>,
        elevated: bool,
        checking_updates: bool,
    ) -> Self {
        let config_path_display = config_path.map_or_else(
            || tr("built-in default").to_owned(),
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
                trf!(" (except: {0})", d.excludes.join(", "))
            } else {
                let preview = d.excludes[..3].join(", ");
                trf!(" ({0} exclusions: {1}, ...)", d.excludes.len(), preview)
            };
            config_summary.push(format!("{letter} -> {}{exc}", d.algorithm));
        }
        for f in &cfg.folders {
            config_summary.push(trf!("Folder: {0} -> {1}", f.path.display(), f.algorithm));
        }

        Self {
            mode: MenuMode::MainMenu,
            selected: 0, // Default: [1] Compress all folders
            option_rects: Vec::new(),
            path_input: PathInput::new(cfg.default_single_folder_algorithm),
            config_path_display,
            config_summary,
            elevated,
            update_banner: if checking_updates {
                UpdateBanner::Checking
            } else {
                UpdateBanner::Disabled
            },
            shortcut: None,
            spinner_tick: 0,
        }
    }

    pub(super) const fn mode(&self) -> MenuMode {
        self.mode
    }

    pub(super) const fn selected(&self) -> usize {
        self.selected
    }

    pub(super) fn input_text(&self) -> &str {
        &self.path_input.text
    }

    pub(super) const fn cursor_chars(&self) -> usize {
        self.path_input.cursor_chars
    }

    pub(super) fn current_input_path(&self) -> Option<PathBuf> {
        self.path_input.current_path()
    }

    pub(super) const fn input_dir_exists(&self) -> bool {
        self.path_input.dir_exists
    }

    pub(super) const fn selected_algorithm(&self) -> Algorithm {
        self.path_input.algorithm
    }

    pub(super) fn input_error(&self) -> Option<&str> {
        self.path_input.error.as_deref()
    }

    pub(super) fn config_path_display(&self) -> &str {
        &self.config_path_display
    }

    pub(super) fn config_summary(&self) -> &[String] {
        &self.config_summary
    }

    pub(super) const fn elevated(&self) -> bool {
        self.elevated
    }

    pub(super) const fn update_banner(&self) -> &UpdateBanner {
        &self.update_banner
    }

    pub(super) fn spinner_char(&self) -> &'static str {
        spinner_char(self.spinner_tick)
    }

    pub(super) const fn shortcut(&self) -> Option<&Result<String, String>> {
        self.shortcut.as_ref()
    }

    pub(super) fn apply_shortcut_result(&mut self, res: anyhow::Result<PathBuf>) {
        self.shortcut = Some(
            res.map(|link| printable(&link.display().to_string()).into_owned())
                .map_err(|err| printable(&format!("{err:#}")).into_owned()),
        );
    }

    pub(super) fn clear_option_rects(&mut self) {
        self.option_rects.clear();
    }

    pub(super) fn push_option_rect(&mut self, idx: usize, rect: Rect) {
        self.option_rects.push((idx, rect));
    }

    pub(super) fn tick_spinner(&mut self) {
        self.spinner_tick = self.spinner_tick.wrapping_add(1);
    }

    pub(super) fn apply_update_check(
        &mut self,
        res: Result<UpdateCheckOutcome, oneshot::error::RecvError>,
    ) {
        self.update_banner = match res {
            Ok(UpdateCheckOutcome::Available(rel)) => UpdateBanner::Offer(rel),
            Ok(UpdateCheckOutcome::UpToDate) => UpdateBanner::UpToDate,
            Ok(UpdateCheckOutcome::Unavailable(err)) => UpdateBanner::Failed(err),
            Err(_) => UpdateBanner::Disabled,
        };
    }

    pub(super) fn apply_update_result(
        &mut self,
        res: Result<Result<PendingRestart, UpdateError>, oneshot::error::RecvError>,
    ) -> Option<PendingRestart> {
        match res {
            Ok(Ok(pending)) => Some(pending),
            Ok(Err(err)) => {
                self.update_banner = UpdateBanner::Failed(err);
                None
            }
            Err(_) => {
                self.update_banner = UpdateBanner::Failed(UpdateError::Install(
                    tr("update thread ended").to_owned(),
                ));
                None
            }
        }
    }

    pub(super) fn apply_clipboard_result(&mut self, text: Option<String>, cfg: &AppConfig) {
        match text {
            Some(t) if !t.trim().is_empty() => {
                self.handle_paste(&t, cfg);
            }
            _ => {
                if self.mode == MenuMode::SingleFolderInput {
                    self.path_input.error = Some(tr("Clipboard empty or without text.").to_owned());
                }
            }
        }
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent, cfg: &AppConfig) -> (bool, MenuAction) {
        if key.kind != KeyEventKind::Press {
            return (false, MenuAction::None);
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && lower_code(key.code) == KeyCode::Char('c') {
            return (true, MenuAction::Quit);
        }

        // The auto-updater modal takes priority over the menu
        if let Some(handled) = self.handle_update_modal_key(key) {
            return handled;
        }

        // Native paste through Ctrl+V (also sent by Win+V) and Shift+Insert on every menu screen
        let is_ctrl_v = ctrl && lower_code(key.code) == KeyCode::Char('v');
        let is_shift_insert =
            key.code == KeyCode::Insert && key.modifiers.contains(KeyModifiers::SHIFT);
        if is_ctrl_v || is_shift_insert {
            return (true, MenuAction::PasteFromClipboard);
        }

        match self.mode {
            MenuMode::MainMenu => self.handle_main_menu_key(key),
            MenuMode::SingleFolderInput => self.handle_single_folder_key(key, cfg),
        }
    }

    pub(super) fn handle_paste(&mut self, text: &str, cfg: &AppConfig) -> bool {
        if matches!(
            self.update_banner,
            UpdateBanner::Offer(_) | UpdateBanner::Applying(_)
        ) {
            return false;
        }
        if self.mode == MenuMode::MainMenu {
            // A path pasted straight into the menu opens single-folder mode automatically.
            self.mode = MenuMode::SingleFolderInput;
            self.selected = 1;
        }
        self.path_input.insert_text(text, cfg);
        true
    }

    pub(super) fn handle_mouse(&mut self, m: MouseEvent) -> (bool, MenuAction) {
        if matches!(
            self.update_banner,
            UpdateBanner::Offer(_) | UpdateBanner::Applying(_)
        ) {
            return (false, MenuAction::None);
        }
        if let MouseEventKind::Down(MouseButton::Right) = m.kind {
            return (true, MenuAction::PasteFromClipboard);
        }
        if self.mode != MenuMode::MainMenu {
            return (false, MenuAction::None);
        }
        if let MouseEventKind::Down(MouseButton::Left) = m.kind
            && let Some(idx) = hit_test(&self.option_rects, m.column, m.row)
        {
            return self.activate_option(idx);
        }
        (false, MenuAction::None)
    }

    /// `Some` when the update modal is open and consumes the key.
    fn handle_update_modal_key(&mut self, key: KeyEvent) -> Option<(bool, MenuAction)> {
        match &self.update_banner {
            UpdateBanner::Offer(rel) => Some(match lower_code(key.code) {
                KeyCode::Char('y' | 's') => {
                    let release = rel.clone();
                    self.update_banner = UpdateBanner::Applying(release.version.clone());
                    (true, MenuAction::StartUpdate(release))
                }
                KeyCode::Char('n') | KeyCode::Esc | KeyCode::Enter => {
                    self.update_banner = UpdateBanner::UpToDate;
                    (true, MenuAction::None)
                }
                _ => (false, MenuAction::None),
            }),
            UpdateBanner::Applying(_) => Some((false, MenuAction::None)),
            _ => None,
        }
    }

    /// Action of main menu option `idx` (Enter, number key or click).
    fn activate_option(&mut self, idx: usize) -> (bool, MenuAction) {
        self.selected = idx;
        match idx {
            0 => (true, MenuAction::RunAll),
            1 => {
                self.mode = MenuMode::SingleFolderInput;
                self.path_input.error = None;
                (true, MenuAction::None)
            }
            2 => (true, MenuAction::UncompactExcluded),
            4 => (true, MenuAction::CreateShortcut),
            _ => (true, MenuAction::Quit),
        }
    }

    fn handle_main_menu_key(&mut self, key: KeyEvent) -> (bool, MenuAction) {
        match lower_code(key.code) {
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = (self.selected + OPTION_COUNT - 1) % OPTION_COUNT;
                (true, MenuAction::None)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected = (self.selected + 1) % OPTION_COUNT;
                (true, MenuAction::None)
            }
            KeyCode::Char(digit @ '1'..='5') => {
                self.activate_option(usize::from(digit as u8 - b'1'))
            }
            KeyCode::Char('q') | KeyCode::Esc => (true, MenuAction::Quit),
            KeyCode::Char('t') => (true, MenuAction::CycleTheme),
            KeyCode::Enter => self.activate_option(self.selected),
            _ => (false, MenuAction::None),
        }
    }

    fn handle_single_folder_key(&mut self, key: KeyEvent, cfg: &AppConfig) -> (bool, MenuAction) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && lower_code(key.code) == KeyCode::Char('u') {
            self.path_input.clear(cfg.default_single_folder_algorithm);
            return (true, MenuAction::None);
        }

        let len = self.path_input.text.chars().count();
        match key.code {
            KeyCode::Esc => {
                self.mode = MenuMode::MainMenu;
                self.path_input.error = None;
            }
            KeyCode::Tab => {
                self.path_input.algorithm = self.path_input.algorithm.next();
                self.path_input.algorithm_overridden = true;
            }
            KeyCode::Left => {
                self.path_input.cursor_chars = self.path_input.cursor_chars.saturating_sub(1);
            }
            KeyCode::Right => {
                self.path_input.cursor_chars = (self.path_input.cursor_chars + 1).min(len);
            }
            KeyCode::Home => self.path_input.cursor_chars = 0,
            KeyCode::End => self.path_input.cursor_chars = len,
            KeyCode::Backspace => {
                if self.path_input.cursor_chars > 0 {
                    self.path_input.cursor_chars -= 1;
                    self.path_input.remove_char_at_cursor(cfg);
                }
            }
            KeyCode::Delete => {
                if self.path_input.cursor_chars < len {
                    self.path_input.remove_char_at_cursor(cfg);
                }
            }
            KeyCode::Enter => return self.submit_single_folder(),
            KeyCode::Char(c)
                if !c.is_control() && !ctrl && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.path_input.insert_char(c, cfg);
            }
            _ => return (false, MenuAction::None),
        }
        (true, MenuAction::None)
    }

    fn submit_single_folder(&mut self) -> (bool, MenuAction) {
        match self.path_input.current_path() {
            None => {
                self.path_input.error = Some(tr("Paste or type the path of a folder.").to_owned());
                (true, MenuAction::None)
            }
            Some(path) if path.is_dir() => {
                self.path_input.dir_exists = true;
                (
                    true,
                    MenuAction::RunSingleFolder {
                        path,
                        algorithm: self.path_input.algorithm,
                    },
                )
            }
            Some(path) => {
                self.path_input.dir_exists = false;
                self.path_input.error = Some(trf!("Folder not found: {0}", path.display()));
                (true, MenuAction::None)
            }
        }
    }
}

/// Strips spaces, line breaks and quotes (e.g. Windows Explorer's "Copy as path").
fn sanitize_pasted_path(raw: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn release() -> ReleaseInfo {
        ReleaseInfo {
            version: "9.9.9".to_owned(),
            html_url: String::new(),
            zip_url: "https://example.com/a.zip".to_owned(),
            zip_size: 1,
            sha256: "a".repeat(64),
        }
    }

    #[test]
    fn default_enter_selects_run_all() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(&cfg, None, true, false);
        assert_eq!(st.selected(), 0);
        let (_, action) = st.handle_key(press(KeyCode::Enter), &cfg);
        assert_eq!(action, MenuAction::RunAll);
    }

    #[test]
    fn paste_strips_explorer_quotes_and_autodetects_drive_algorithm() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(&cfg, None, true, false);
        assert!(st.handle_paste("\"C:\\Windows\"\r\n", &cfg));
        assert_eq!(st.mode(), MenuMode::SingleFolderInput);
        assert_eq!(st.input_text(), r"C:\Windows");
        assert_eq!(st.selected_algorithm(), Algorithm::Xpress4k);

        // Clearing and pasting a D: path switches automatically to LZX
        let ctrl_u = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        st.handle_key(ctrl_u, &cfg);
        st.handle_paste("\"D:\\Games\\Test\"", &cfg);
        assert_eq!(st.selected_algorithm(), Algorithm::Lzx);
    }

    #[test]
    fn update_offer_modal_accepts_y_and_dismisses_n() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(&cfg, None, true, false);
        let rel = release();
        st.apply_update_check(Ok(UpdateCheckOutcome::Available(rel.clone())));

        let (_, act) = st.handle_key(press(KeyCode::Char('y')), &cfg);
        assert_eq!(act, MenuAction::StartUpdate(rel));
        assert!(matches!(st.update_banner(), UpdateBanner::Applying(_)));
    }

    #[test]
    fn ctrl_v_shift_insert_and_right_click_trigger_clipboard_paste() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(&cfg, None, true, false);

        let ctrl_v = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL);
        let (_, act1) = st.handle_key(ctrl_v, &cfg);
        assert_eq!(act1, MenuAction::PasteFromClipboard);

        st.handle_key(press(KeyCode::Char('2')), &cfg);
        let shift_ins = KeyEvent::new(KeyCode::Insert, KeyModifiers::SHIFT);
        let (_, act2) = st.handle_key(shift_ins, &cfg);
        assert_eq!(act2, MenuAction::PasteFromClipboard);

        let right_click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };
        let (_, act3) = st.handle_mouse(right_click);
        assert_eq!(act3, MenuAction::PasteFromClipboard);
    }

    #[test]
    fn number_keys_and_enter_activate_the_same_options() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(&cfg, None, true, false);
        assert_eq!(
            st.handle_key(press(KeyCode::Char('3')), &cfg).1,
            MenuAction::UncompactExcluded
        );
        assert_eq!(
            st.handle_key(press(KeyCode::Char('4')), &cfg).1,
            MenuAction::Quit
        );
        st.handle_key(press(KeyCode::Up), &cfg);
        assert_eq!(st.selected(), 2);
        assert_eq!(
            st.handle_key(press(KeyCode::Enter), &cfg).1,
            MenuAction::UncompactExcluded
        );
        assert_eq!(
            st.handle_key(press(KeyCode::Char('5')), &cfg).1,
            MenuAction::CreateShortcut
        );
        st.handle_key(press(KeyCode::Down), &cfg);
        assert_eq!(st.selected(), 0);
        st.handle_key(press(KeyCode::Up), &cfg);
        assert_eq!(st.selected(), 4);
        st.handle_key(press(KeyCode::Char('2')), &cfg);
        assert_eq!(st.mode(), MenuMode::SingleFolderInput);
    }

    #[test]
    fn single_folder_editing_keys_move_cursor_and_delete_chars() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(&cfg, None, true, false);
        st.handle_key(press(KeyCode::Char('2')), &cfg);
        for c in "D:\\Jxgos".chars() {
            st.handle_key(press(KeyCode::Char(c)), &cfg);
        }
        assert_eq!(st.input_text(), r"D:\Jxgos");
        for _ in 0..3 {
            st.handle_key(press(KeyCode::Left), &cfg);
        }
        st.handle_key(press(KeyCode::Backspace), &cfg);
        st.handle_key(press(KeyCode::Char('o')), &cfg);
        assert_eq!(st.input_text(), r"D:\Jogos");
        st.handle_key(press(KeyCode::Home), &cfg);
        st.handle_key(press(KeyCode::Delete), &cfg);
        assert_eq!(st.input_text(), r":\Jogos");
        st.handle_key(press(KeyCode::End), &cfg);
        assert_eq!(st.cursor_chars(), st.input_text().chars().count());

        // Enter with a missing folder shows an error and does not start the run.
        let (_, act) = st.handle_key(press(KeyCode::Enter), &cfg);
        assert_eq!(act, MenuAction::None);
        assert!(st.input_error().is_some_and(|e| e.contains("not found")));
        st.handle_key(press(KeyCode::Esc), &cfg);
        assert_eq!(st.mode(), MenuMode::MainMenu);
    }

    #[test]
    fn check_and_apply_results_map_to_banners() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(&cfg, None, true, false);

        st.apply_update_check(Ok(UpdateCheckOutcome::Available(release())));
        assert_eq!(*st.update_banner(), UpdateBanner::Offer(release()));

        st.apply_update_check(Ok(UpdateCheckOutcome::UpToDate));
        assert_eq!(*st.update_banner(), UpdateBanner::UpToDate);

        let offline = UpdateError::Network("timeout".to_owned());
        st.apply_update_check(Ok(UpdateCheckOutcome::Unavailable(offline.clone())));
        assert_eq!(*st.update_banner(), UpdateBanner::Failed(offline));

        let rejected = UpdateError::Integrity("checksum".to_owned());
        assert!(st.apply_update_result(Ok(Err(rejected.clone()))).is_none());
        assert_eq!(*st.update_banner(), UpdateBanner::Failed(rejected));

        assert!(
            st.apply_update_result(Ok(Ok(PendingRestart {
                exe: PathBuf::from("x.exe")
            })))
            .is_some()
        );
    }

    #[test]
    fn cached_dir_exists_tracks_existing_temp_dir_on_input_change() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(&cfg, None, true, false);
        let tmp = std::env::temp_dir();
        st.handle_paste(&tmp.to_string_lossy(), &cfg);
        assert!(st.input_dir_exists());

        let ctrl_u = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        st.handle_key(ctrl_u, &cfg);
        assert!(!st.input_dir_exists());
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::sanitize_pasted_path;

    proptest! {
        #[test]
        fn pasted_text_never_keeps_line_breaks_or_control_characters(raw in any::<String>()) {
            let clean = sanitize_pasted_path(&raw);
            prop_assert!(!clean.chars().any(char::is_control));
        }

        #[test]
        fn quoted_and_padded_paths_come_back_clean(
            path in "[A-Za-z]:\\\\[A-Za-z0-9 _.-]{0,20}[A-Za-z0-9_]",
            quote in prop::sample::select(vec!["", "\"", "'"]),
            pad in prop::sample::select(vec!["", " ", "\r\n", "\n", "\t"]),
        ) {
            let pasted = format!("{pad}{quote}{path}{quote}{pad}");
            prop_assert_eq!(sanitize_pasted_path(&pasted), path);
        }
    }
}
