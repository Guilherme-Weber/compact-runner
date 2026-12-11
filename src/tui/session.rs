//! Ciclo de vida único da sessão de terminal (Ratatui + panic hook + leitor de eventos + tema)
//! e primitivos compartilhados entre o menu inicial e a tela de execução.

use std::io::IsTerminal;
use std::sync::Arc;

use anyhow::Result;
use futures::StreamExt;
use ratatui::{
    DefaultTerminal, Frame,
    crossterm::{
        event::{
            DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
            Event, EventStream, KeyCode,
        },
        execute,
        terminal::SetTitle,
    },
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::theme::{self, Theme};
use crate::i18n::{tr, trf};

/// Dimensões mínimas de terminal suportadas por todas as telas da TUI.
pub(super) const MIN_WIDTH: u16 = 50;
pub(super) const MIN_HEIGHT: u16 = 14;

type PanicHook = Arc<dyn Fn(&std::panic::PanicHookInfo<'_>) + Sync + Send + 'static>;

/// Restaura o panic hook original ao sair da sessão (sem empilhar wrappers).
struct PanicHookGuard(Option<PanicHook>);

impl Drop for PanicHookGuard {
    #[expect(
        clippy::disallowed_methods,
        reason = "devolve o panic hook original ao sair da TerminalSession"
    )]
    fn drop(&mut self) {
        if let Some(orig) = self.0.take() {
            std::panic::set_hook(Box::new(move |info| orig(info)));
        }
    }
}

/// Sessão RAII de terminal compartilhada entre o menu inicial e a tela de execução.
pub struct TerminalSession {
    terminal: DefaultTerminal,
    theme: Theme,
    mouse_enabled: bool,
    bracketed_paste: bool,
    input_rx: mpsc::UnboundedReceiver<Event>,
    input_stop: CancellationToken,
    input_handle: Option<JoinHandle<()>>,
    _hook_guard: PanicHookGuard,
    closed: bool,
}

impl TerminalSession {
    #[expect(
        clippy::disallowed_methods,
        reason = "a TerminalSession é o único ponto que abre o terminal e troca o panic hook"
    )]
    pub fn enter() -> Result<Self> {
        let theme = theme::init_from_env();

        if std::io::stdout().is_terminal() {
            let _ = execute!(std::io::stdout(), SetTitle("compact-runner"));
        }

        // Guarda o hook original e isola o hook do ratatui para a thread da UI.
        let orig_hook: PanicHook = Arc::from(std::panic::take_hook());
        let orig_for_ratatui = Arc::clone(&orig_hook);
        std::panic::set_hook(Box::new(move |info| orig_for_ratatui(info)));
        let hook_guard = PanicHookGuard(Some(orig_hook));

        let terminal = ratatui::try_init()?;
        let ratatui_hook = std::panic::take_hook();
        let ui_thread = std::thread::current().id();
        std::panic::set_hook(Box::new(move |info| {
            if std::thread::current().id() == ui_thread {
                write_terminal_modes(false, false);
                ratatui_hook(info);
            }
        }));

        let input_stop = CancellationToken::new();
        let (input_rx, input_handle) = spawn_input_reader(input_stop.clone());

        Ok(Self {
            terminal,
            theme,
            mouse_enabled: false,
            bracketed_paste: false,
            input_rx,
            input_stop,
            input_handle: Some(input_handle),
            _hook_guard: hook_guard,
            closed: false,
        })
    }

    pub fn cycle_theme(&mut self) -> Theme {
        self.theme = theme::next_theme(self.theme);
        self.theme
    }

    pub fn set_mouse(&mut self, on: bool) {
        if self.mouse_enabled != on {
            write_mouse_mode(on);
            self.mouse_enabled = on;
        }
    }

    pub fn set_bracketed_paste(&mut self, on: bool) {
        if self.bracketed_paste != on {
            write_paste_mode(on);
            self.bracketed_paste = on;
        }
    }

    pub fn draw(&mut self, f: impl FnOnce(&mut Frame<'_>, Theme)) -> std::io::Result<()> {
        let t = self.theme;
        self.terminal.draw(|frame| f(frame, t)).map(|_| ())
    }

    pub async fn next_event(&mut self) -> Option<Event> {
        self.input_rx.recv().await
    }

    /// Encerra o leitor de eventos antes de restaurar modos e sair da alternate screen.
    pub async fn close(mut self) {
        self.input_stop.cancel();
        if let Some(handle) = self.input_handle.take() {
            let _ = handle.await;
        }
        self.restore_terminal();
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "restauração do terminal pela própria TerminalSession"
    )]
    fn restore_terminal(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.input_stop.cancel();
        write_terminal_modes(false, false);
        self.mouse_enabled = false;
        self.bracketed_paste = false;
        ratatui::restore();
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.restore_terminal();
    }
}

fn write_mouse_mode(on: bool) {
    let mut out = std::io::stdout();
    let _ = if on {
        execute!(out, EnableMouseCapture)
    } else {
        execute!(out, DisableMouseCapture)
    };
}

fn write_paste_mode(on: bool) {
    let mut out = std::io::stdout();
    let _ = if on {
        execute!(out, EnableBracketedPaste)
    } else {
        execute!(out, DisableBracketedPaste)
    };
}

fn write_terminal_modes(mouse: bool, paste: bool) {
    write_paste_mode(paste);
    write_mouse_mode(mouse);
}

fn spawn_input_reader(stop: CancellationToken) -> (mpsc::UnboundedReceiver<Event>, JoinHandle<()>) {
    let (tx, rx) = mpsc::unbounded_channel::<Event>();
    let handle = tokio::spawn(async move {
        let mut events = EventStream::new();
        loop {
            tokio::select! {
                _ = stop.cancelled() => break,
                next = events.next() => match next {
                    Some(Ok(ev)) => {
                        if tx.send(ev).is_err() {
                            break;
                        }
                    }
                    _ => break,
                },
            }
        }
    });
    (rx, handle)
}

pub(super) const fn lower_code(code: KeyCode) -> KeyCode {
    match code {
        KeyCode::Char(c) => KeyCode::Char(c.to_ascii_lowercase()),
        other => other,
    }
}

pub(super) const fn spinner_char(tick: usize) -> &'static str {
    const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    FRAMES[tick % FRAMES.len()]
}

pub(super) fn hit_test(rects: &[(usize, Rect)], col: u16, row: u16) -> Option<usize> {
    rects
        .iter()
        .find(|(_, r)| col >= r.x && col < r.right() && row >= r.y && row < r.bottom())
        .map(|(idx, _)| *idx)
}

pub(super) fn admin_badge(elevated: bool, t: Theme) -> Span<'static> {
    if elevated {
        Span::styled("ADMIN", Style::new().fg(t.ok).add_modifier(Modifier::BOLD))
    } else {
        Span::styled("USER", Style::new().fg(t.warn).add_modifier(Modifier::BOLD))
    }
}

pub(super) fn render_too_small(
    frame: &mut Frame<'_>,
    area: Rect,
    t: Theme,
    extra_hint: Option<&str>,
) {
    let mut msg = vec![
        Line::from(Span::styled(
            tr("terminal too small"),
            Style::new().fg(t.title).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            trf!(
                "minimum: {0}x{1}  |  current: {2}x{3}",
                MIN_WIDTH,
                MIN_HEIGHT,
                area.width,
                area.height
            ),
            Style::new().fg(t.label),
        )),
    ];
    if let Some(hint) = extra_hint {
        msg.push(Line::from(Span::styled(hint, Style::new().fg(t.label))));
    }
    let h = (msg.len() as u16).min(area.height);
    let r = Rect::new(
        area.x,
        area.y + area.height.saturating_sub(h) / 2,
        area.width,
        h,
    );
    frame.render_widget(Paragraph::new(msg).centered(), r);
}
