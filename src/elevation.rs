use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};

#[cfg(windows)]
use windows::Win32::{
    Foundation::{BOOL, CloseHandle, HANDLE, HGLOBAL},
    Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
    System::{
        Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, SetConsoleCtrlHandler},
        DataExchange::{
            CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        },
        LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories},
        Memory::{GlobalLock, GlobalUnlock},
        Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        },
    },
};

/// Global stop flag triggered by Windows console control events (Ctrl+Break, window close).
static CONSOLE_STOP: AtomicBool = AtomicBool::new(false);

pub fn console_stop_requested() -> bool {
    CONSOLE_STOP.load(Ordering::SeqCst)
}

pub fn reset_console_stop() {
    CONSOLE_STOP.store(false, Ordering::SeqCst);
}

/// Hardens DLL resolution for elevated processes.
/// Calls `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)` so runtime loads never probe CWD.
#[cfg(windows)]
pub fn harden_dll_search() {
    // SAFETY: Win32 process-global setting with no preconditions; affects subsequent DLL loads.
    let _ = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
}

#[cfg(not(windows))]
pub fn harden_dll_search() {}

/// Installs a Windows console control handler so Ctrl+Break or closing the window triggers
/// graceful teardown (stopping child `compact.exe` processes and restoring the terminal).
#[cfg(windows)]
pub fn install_console_ctrl_handler() {
    unsafe extern "system" fn handler(ctrl_type: u32) -> BOOL {
        if matches!(
            ctrl_type,
            CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT
        ) {
            CONSOLE_STOP.store(true, Ordering::SeqCst);
            return BOOL(1);
        }
        BOOL(0)
    }

    // SAFETY: `handler` has extern "system" ABI and only performs an atomic store.
    let _ = unsafe { SetConsoleCtrlHandler(Some(handler), true) };
}

#[cfg(not(windows))]
pub fn install_console_ctrl_handler() {}

/// Replaces control characters from external output (`compact.exe`, file names) with `?`
/// so rogue escape sequences or carriage returns can never corrupt the TUI screen.
/// Uses `Cow` to avoid allocating when the input already contains no control characters.
pub fn printable(s: &str) -> Cow<'_, str> {
    if !s.chars().any(char::is_control) {
        return Cow::Borrowed(s);
    }
    Cow::Owned(
        s.chars()
            .map(|c| if c.is_control() { '?' } else { c })
            .collect(),
    )
}

/// Non-blocking single attempt to read `CF_UNICODETEXT` from the Windows clipboard.
#[cfg(windows)]
fn try_read_clipboard_text() -> Option<String> {
    const CF_UNICODETEXT: u32 = 13;
    const MAX_UTF16_UNITS: usize = 4096;

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            // SAFETY: Matches a successful `OpenClipboard` call on this thread.
            let _ = unsafe { CloseClipboard() };
        }
    }

    // SAFETY: Querying clipboard availability has no preconditions.
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.is_err() {
        return None;
    }

    // SAFETY: Passing `None` associates the open clipboard with the current task.
    if unsafe { OpenClipboard(None) }.is_err() {
        return None;
    }
    let _guard = ClipboardGuard;

    // SAFETY: Clipboard is open on this thread and `CF_UNICODETEXT` is available.
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) }.ok()?;
    let hglobal = HGLOBAL(handle.0);
    // SAFETY: `hglobal` is a valid global memory handle owned by the clipboard while open.
    let ptr = unsafe { GlobalLock(hglobal) }.cast::<u16>();
    if ptr.is_null() {
        return None;
    }

    let mut len = 0usize;
    while len < MAX_UTF16_UNITS {
        // SAFETY: `ptr` points to a null-terminated UTF-16 buffer locked via `GlobalLock`.
        if unsafe { *ptr.add(len) } == 0 {
            break;
        }
        len += 1;
    }
    // SAFETY: `ptr` is valid for `len` u16 elements while locked.
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    let text = String::from_utf16_lossy(slice);

    // SAFETY: Matches the successful `GlobalLock(hglobal)` above.
    let _ = unsafe { GlobalUnlock(hglobal) };
    Some(text)
}

#[cfg(not(windows))]
fn try_read_clipboard_text() -> Option<String> {
    None
}

/// Reads plain Unicode text from the Windows clipboard without blocking Tokio worker threads.
/// Uses async `tokio::time::sleep` retries because `Win+V` may hold the clipboard lock briefly.
pub async fn read_clipboard_text_async() -> Option<String> {
    for attempt in 0..5 {
        if let Some(text) = try_read_clipboard_text() {
            return Some(text);
        }
        if attempt < 4 {
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
    }
    None
}

/// Returns `true` if the current process is running with elevated Administrator privileges.
#[cfg(windows)]
pub fn is_elevated() -> bool {
    // SAFETY: Win32 token query using local stack structs; token handle is always closed.
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }

        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();

        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    false
}

/// Validates elevation requirements before starting compression.
pub fn ensure_elevated(allow_non_admin: bool, dry_run: bool) -> Result<bool> {
    let elevated = is_elevated();
    if !elevated && !allow_non_admin && !dry_run {
        bail!(
            "Este programa precisa ser executado como Administrador para compactar pastas do sistema (ex.: C:\\Windows).\n\
             Abra o terminal como Administrador ou execute o .exe diretamente (UAC). Para testes sem elevação, use --allow-non-admin."
        );
    }
    Ok(elevated)
}

/// A Windows Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
///
/// Any child `compact.exe` process assigned to this job is guaranteed to be terminated
/// automatically by Windows when this struct is dropped or if the parent process exits/crashes.
#[cfg(windows)]
pub struct ChildJobObject {
    handle: HANDLE,
}

#[cfg(windows)]
// SAFETY: Win32 kernel Job Object handles are safe to share across threads.
unsafe impl Send for ChildJobObject {}
#[cfg(windows)]
// SAFETY: Win32 kernel Job Object handles are safe to share across threads.
unsafe impl Sync for ChildJobObject {}

#[cfg(windows)]
impl ChildJobObject {
    pub fn new() -> Result<Self> {
        // SAFETY: Creates an anonymous Job Object and configures KILL_ON_JOB_CLOSE using valid pointer/size.
        unsafe {
            let handle =
                CreateJobObjectW(None, None).context("Falha ao criar Windows Job Object")?;

            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            if let Err(err) = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) {
                let _ = CloseHandle(handle);
                return Err(err).context("Falha ao configurar KILL_ON_JOB_CLOSE no Job Object");
            }

            Ok(Self { handle })
        }
    }

    pub fn assign_pid(&self, pid: u32) -> Result<()> {
        // SAFETY: Opens child handle with minimal rights, assigns to valid job handle, and closes process handle.
        unsafe {
            let proc_handle = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid)
                .with_context(|| format!("Falha ao abrir processo filho PID {pid}"))?;

            let assign_res = AssignProcessToJobObject(self.handle, proc_handle);
            let _ = CloseHandle(proc_handle);
            assign_res
                .with_context(|| format!("Falha ao associar PID {pid} ao Windows Job Object"))?;
            Ok(())
        }
    }
}

#[cfg(windows)]
impl Drop for ChildJobObject {
    fn drop(&mut self) {
        // SAFETY: Closes owned Job Object handle exactly once; triggers KILL_ON_JOB_CLOSE for children.
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

#[cfg(not(windows))]
pub struct ChildJobObject;

#[cfg(not(windows))]
impl ChildJobObject {
    pub fn new() -> Result<Self> {
        Ok(Self)
    }

    pub fn assign_pid(&self, _pid: u32) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printable_strips_escape_and_control_chars() {
        assert_eq!(printable("normal.txt"), "normal.txt");
        assert_eq!(printable("\x1b[31mred\r\n"), "?[31mred??");
        assert_eq!(printable("Ação 100%"), "Ação 100%");
    }
}
