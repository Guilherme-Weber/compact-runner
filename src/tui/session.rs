//! Single lifecycle of the terminal session (Ratatui + panic hook + event reader + theme)
//! and primitives shared by the start menu and the run screen.

use std::cell::RefCell;
use std::io::{IsTerminal, Write};
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use futures::StreamExt;
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    crossterm::{
        event::{
            DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
            Event, EventStream, KeyCode,
        },
        execute, queue,
        terminal::{
            BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, SetTitle,
            enable_raw_mode,
        },
    },
    layout::{Constraint, Flex, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::theme::{self, Theme};
use super::widgets;
use crate::i18n::{tr, trf};
use crate::platform::is_classic_console;
use crate::terminal::TaskbarProgress;

/// Minimum terminal size supported by every TUI screen.
pub(super) const MIN_WIDTH: u16 = 50;
pub(super) const MIN_HEIGHT: u16 = 14;

type PanicHook = Arc<dyn Fn(&std::panic::PanicHookInfo<'_>) + Sync + Send + 'static>;

/// Restores the original panic hook when the session ends (without stacking wrappers).
struct PanicHookGuard(Option<PanicHook>);

impl Drop for PanicHookGuard {
    #[expect(
        clippy::disallowed_methods,
        reason = "gives the original panic hook back when TerminalSession ends"
    )]
    fn drop(&mut self) {
        if let Some(orig) = self.0.take() {
            std::panic::set_hook(Box::new(move |info| orig(info)));
        }
    }
}

/// Bytes of the frame being built, written to the console in one call by [`emit`].
type FrameBuf = Rc<RefCell<Vec<u8>>>;

/// `ratatui`'s writer. `Stdout` is a 1 KiB line writer, so one frame took dozens of console
/// writes, each parsed and maybe painted on its own; here `flush` does nothing and the whole
/// frame goes out at once.
struct FrameWriter(FrameBuf);

impl Write for FrameWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Adds to `frame` what `build` draws, between the marks of a synchronized update (DEC 2026): the
/// terminal paints the frame whole or not at all, and consoles without it ignore the marks. On an
/// error `frame` is emptied, so half a frame never goes out with the next one.
fn build_frame(
    frame: &FrameBuf,
    build: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    let built = queue!(FrameWriter(Rc::clone(frame)), BeginSynchronizedUpdate)
        .and_then(|()| build())
        .and_then(|()| queue!(FrameWriter(Rc::clone(frame)), EndSynchronizedUpdate));
    if built.is_err() {
        frame.borrow_mut().clear();
    }
    built
}

fn emit(frame: &FrameBuf) -> std::io::Result<()> {
    let mut bytes = frame.borrow_mut();
    if bytes.is_empty() {
        return Ok(());
    }
    let mut out = std::io::stdout().lock();
    let written = out.write_all(&bytes).and_then(|()| out.flush());
    bytes.clear();
    written
}

/// RAII terminal session shared by the start menu and the run screen.
pub struct TerminalSession {
    terminal: Terminal<CrosstermBackend<FrameWriter>>,
    frame: FrameBuf,
    progress: TaskbarProgress,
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
        reason = "TerminalSession is the only place that opens the terminal and swaps the panic hook"
    )]
    pub fn enter() -> Result<Self> {
        let theme = theme::init_from_env();

        if std::io::stdout().is_terminal() {
            let _ = execute!(std::io::stdout(), SetTitle("compact-runner"));
        }

        widgets::set_braille(!is_classic_console());

        // A panic on the UI thread leaves the alternate screen before the message is printed;
        // on any other thread the session goes on and the message would only corrupt the screen.
        let orig_hook: PanicHook = Arc::from(std::panic::take_hook());
        let hook_guard = PanicHookGuard(Some(Arc::clone(&orig_hook)));
        let ui_thread = std::thread::current().id();
        std::panic::set_hook(Box::new(move |info| {
            if std::thread::current().id() == ui_thread {
                end_output();
                write_terminal_modes(false, false);
                ratatui::restore();
                orig_hook(info);
            }
        }));

        let frame = FrameBuf::default();
        let opened = enable_raw_mode()
            .and_then(|()| execute!(std::io::stdout(), EnterAlternateScreen))
            .and_then(|()| Terminal::new(CrosstermBackend::new(FrameWriter(Rc::clone(&frame)))));
        let terminal = match opened {
            Ok(terminal) => terminal,
            Err(err) => {
                ratatui::restore();
                return Err(err.into());
            }
        };

        let input_stop = CancellationToken::new();
        let (input_rx, input_handle) = spawn_input_reader(input_stop.clone());

        Ok(Self {
            terminal,
            frame,
            progress: TaskbarProgress::Hidden,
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
        let terminal = &mut self.terminal;
        build_frame(&self.frame, || terminal.draw(|frame| f(frame, t)).map(drop))?;
        emit(&self.frame)
    }

    /// One centered line on an otherwise empty screen, for a short wait.
    pub fn show_notice(&mut self, text: &str) -> std::io::Result<()> {
        self.draw(|frame, t| {
            let [middle] = Layout::vertical([Constraint::Length(1)])
                .flex(Flex::Center)
                .areas(frame.area());
            let line = Line::from(Span::styled(text, Style::new().fg(t.accent)));
            frame.render_widget(Paragraph::new(line).centered(), middle);
        })
    }

    /// Progress on the taskbar button; goes out with the next frame.
    pub fn set_progress(&mut self, progress: TaskbarProgress) {
        if self.progress != progress {
            self.progress = progress;
            self.frame
                .borrow_mut()
                .extend_from_slice(progress.sequence().as_bytes());
        }
    }

    pub async fn next_event(&mut self) -> Option<Event> {
        self.input_rx.recv().await
    }

    /// Stops the event reader before restoring modes and leaving the alternate screen.
    pub async fn close(mut self) {
        self.input_stop.cancel();
        if let Some(handle) = self.input_handle.take() {
            let _ = handle.await;
        }
        self.restore_terminal();
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "terminal restore by TerminalSession itself"
    )]
    fn restore_terminal(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.input_stop.cancel();
        // A frame cut short by an error or a panic never reaches the screen.
        self.frame.borrow_mut().clear();
        end_output();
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

/// Ends a synchronized update that a failed write may have left open (the terminal would hold back
/// everything after it) and clears the taskbar progress.
fn end_output() {
    let mut out = std::io::stdout();
    let _ = queue!(out, EndSynchronizedUpdate);
    let _ = out.write_all(TaskbarProgress::Hidden.sequence().as_bytes());
    let _ = out.flush();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_frame_leaves_nothing_for_the_next_one() {
        let frame = FrameBuf::default();
        let write = |text: &'static [u8]| FrameWriter(Rc::clone(&frame)).write_all(text);
        let failed = build_frame(&frame, || {
            write(b"half")?;
            Err(std::io::Error::other("no size"))
        });
        assert!(failed.is_err());
        assert!(frame.borrow().is_empty());

        build_frame(&frame, || write(b"whole")).unwrap();
        assert_eq!(*frame.borrow(), b"\x1b[?2026hwhole\x1b[?2026l");
    }
}
