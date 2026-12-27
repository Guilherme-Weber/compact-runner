use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::i18n::{tr, trf};

#[cfg(windows)]
use windows::{
    Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation},
    Win32::{
        Foundation::{CloseHandle, HANDLE, HGLOBAL, HWND, LPARAM},
        Globalization::GetUserDefaultUILanguage,
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        Storage::FileSystem::GetDiskFreeSpaceExW,
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree, CoUninitialize, IPersistFile,
            },
            Console::{
                CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, GetConsoleWindow,
                SetConsoleCtrlHandler,
            },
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
            SystemInformation::GetSystemDirectoryW,
            Threading::{
                GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
                QueryFullProcessImageNameW,
            },
        },
        UI::{
            Shell::{
                FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellLink,
            },
            WindowsAndMessaging::{
                DeleteMenu, EnumWindows, GetClassNameW, GetSystemMenu, GetWindowThreadProcessId,
                IsWindowVisible, MF_BYCOMMAND,
            },
        },
    },
    core::{BOOL, HSTRING, Interface, PWSTR},
};

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct DiskSpaceSnapshot {
    pub total_bytes: u64,
    pub free_bytes: u64,
}

#[cfg(windows)]
pub fn query_disk_space(path: &Path) -> Option<DiskSpaceSnapshot> {
    let wide = HSTRING::from(path.as_os_str());
    let mut free_available = 0u64;
    let mut total_bytes = 0u64;
    let mut total_free = 0u64;

    // SAFETY: `wide` is null-terminated UTF-16 and all output pointers are valid local u64s.
    unsafe {
        GetDiskFreeSpaceExW(
            &wide,
            Some(&raw mut free_available),
            Some(&raw mut total_bytes),
            Some(&raw mut total_free),
        )
        .ok()?;
    }

    Some(DiskSpaceSnapshot {
        total_bytes,
        free_bytes: total_free,
    })
}

#[cfg(not(windows))]
pub fn query_disk_space(_path: &Path) -> Option<DiskSpaceSnapshot> {
    None
}

/// Global stop flag triggered by Windows console control events (Ctrl+Break, window close).
static CONSOLE_STOP: AtomicBool = AtomicBool::new(false);
static CONSOLE_STOP_NOTIFY: Notify = Notify::const_new();

pub fn reset_console_stop() {
    CONSOLE_STOP.store(false, Ordering::SeqCst);
}

pub async fn wait_console_stop() {
    loop {
        let notified = CONSOLE_STOP_NOTIFY.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if CONSOLE_STOP.swap(false, Ordering::SeqCst) {
            return;
        }
        notified.await;
    }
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

/// Absolute path of a program in the Windows system directory (`GetSystemDirectoryW`).
///
/// A bare `Command::new("compact.exe")` searches the directory of `compact-runner.exe` before
/// `System32`, so a planted `compact.exe` next to the binary would run elevated. Spawning by
/// absolute path removes that search.
#[cfg(windows)]
pub fn system_program_path(file_name: &str) -> std::io::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;

    const MAX_PATH: usize = 260;
    let mut buf = [0u16; MAX_PATH];
    // SAFETY: `buf` is a valid, writable UTF-16 buffer; the API writes at most `buf.len()` units.
    let len = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if len == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // On a buffer too small the return value is the required size, including the terminator.
    let dir = buf
        .get(..len)
        .filter(|_| len < buf.len())
        .ok_or_else(|| std::io::Error::other(tr("the system folder path exceeds MAX_PATH")))?;
    Ok(PathBuf::from(std::ffi::OsString::from_wide(dir)).join(file_name))
}

#[cfg(not(windows))]
pub fn system_program_path(file_name: &str) -> std::io::Result<PathBuf> {
    Ok(PathBuf::from(file_name))
}

/// True when the Windows display language (`GetUserDefaultUILanguage`) is Portuguese.
#[cfg(windows)]
pub fn windows_ui_is_portuguese() -> bool {
    const LANG_PORTUGUESE: u16 = 0x16;
    // SAFETY: takes no arguments and only returns the user's UI language ID.
    let lang_id = unsafe { GetUserDefaultUILanguage() };
    lang_id & 0x3ff == LANG_PORTUGUESE
}

#[cfg(not(windows))]
pub fn windows_ui_is_portuguese() -> bool {
    false
}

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
            CONSOLE_STOP_NOTIFY.notify_waiters();
            return BOOL(1);
        }
        BOOL(0)
    }

    // SAFETY: `handler` has extern "system" ABI and only performs an atomic store and waiter wakeup.
    let _ = unsafe { SetConsoleCtrlHandler(Some(handler), true) };
}

#[cfg(not(windows))]
pub fn install_console_ctrl_handler() {}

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

/// Creates (or replaces) the Start Menu shortcut to this executable and returns its path. It goes
/// to the profile of the account that runs the program, the one that accepted the UAC prompt.
pub async fn create_start_menu_shortcut() -> Result<PathBuf> {
    tokio::task::spawn_blocking(|| {
        let link = start_menu_programs_dir()?.join("compact-runner.lnk");
        write_shortcut(&std::env::current_exe()?, &link)?;
        Ok(link)
    })
    .await?
}

/// `Start Menu\Programs` of the current user.
#[cfg(windows)]
fn start_menu_programs_dir() -> Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;

    // SAFETY: valid folder ID and no token (current user); on success the returned string is
    // null-terminated, is read once and then freed as the API requires.
    unsafe {
        let raw = SHGetKnownFolderPath(&FOLDERID_Programs, KF_FLAG_DEFAULT, None)?;
        let dir = PathBuf::from(std::ffi::OsString::from_wide(raw.as_wide()));
        CoTaskMemFree(Some(raw.as_ptr().cast()));
        Ok(dir)
    }
}

#[cfg(not(windows))]
fn start_menu_programs_dir() -> Result<PathBuf> {
    bail!("Windows only")
}

/// Writes the shortcut file `link` to `target`, started in the folder of `target`.
#[cfg(windows)]
fn write_shortcut(target: &Path, link: &Path) -> Result<()> {
    struct ComGuard;
    impl Drop for ComGuard {
        fn drop(&mut self) {
            // SAFETY: matches the successful `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() };
        }
    }

    // SAFETY: COM is initialized on this thread before the object is created and, by drop order,
    // uninitialized after both interfaces are released; the strings outlive each call.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _com = ComGuard;
        let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        shell_link.SetPath(&HSTRING::from(target))?;
        if let Some(dir) = target.parent() {
            shell_link.SetWorkingDirectory(&HSTRING::from(dir))?;
        }
        let file: IPersistFile = shell_link.cast()?;
        file.Save(&HSTRING::from(link), true)?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn write_shortcut(_target: &Path, _link: &Path) -> Result<()> {
    bail!("Windows only")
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

/// Class name of a window, or an empty string.
#[cfg(windows)]
fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    // SAFETY: local buffer passed with its length; a stale handle returns 0.
    let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..len.min(buf.len())])
}

/// `true` when the console is a `conhost` window. Windows Terminal and other pseudoconsole hosts
/// give a hidden window, on some Windows versions with the same class.
#[cfg(windows)]
pub fn is_classic_console() -> bool {
    // SAFETY: no preconditions; a null window means no console, and `IsWindowVisible` takes any
    // handle.
    let (hwnd, visible) = unsafe {
        let hwnd = GetConsoleWindow();
        (hwnd, IsWindowVisible(hwnd).as_bool())
    };
    visible && window_class(hwnd) == "ConsoleWindowClass"
}

#[cfg(not(windows))]
pub fn is_classic_console() -> bool {
    false
}

/// Parent of this process.
#[cfg(windows)]
fn parent_pid() -> Option<u32> {
    /// `PROCESS_BASIC_INFORMATION` (x64), with the parent PID under its real name.
    #[repr(C)]
    #[derive(Default)]
    struct BasicInfo {
        exit_status: isize,
        peb: usize,
        affinity: usize,
        priority: isize,
        pid: usize,
        parent_pid: usize,
    }
    let mut info = BasicInfo::default();
    let mut written = 0u32;
    // SAFETY: pseudo-handle of this process; `info` has the documented layout and its size is given.
    let status = unsafe {
        NtQueryInformationProcess(
            GetCurrentProcess(),
            ProcessBasicInformation,
            (&raw mut info).cast(),
            std::mem::size_of::<BasicInfo>() as u32,
            &raw mut written,
        )
    };
    if status.is_err() {
        return None;
    }
    u32::try_from(info.parent_pid).ok().filter(|&pid| pid != 0)
}

/// Executable path of a process.
#[cfg(windows)]
fn process_image(pid: u32) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;

    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    // SAFETY: minimal rights; the handle is closed once; `buf` is writable for `len` units.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let queried = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &raw mut len,
        );
        let _ = CloseHandle(process);
        queried.ok()?;
    }
    Some(PathBuf::from(std::ffi::OsString::from_wide(
        buf.get(..len as usize)?,
    )))
}

/// When this process was started by the Windows Terminal at `terminal_exe`, removes the
/// `Settings` item from its window's system menu and returns `true`. Any other host is left alone.
#[cfg(windows)]
pub fn harden_host_window(terminal_exe: &Path) -> bool {
    /// Command ID Windows Terminal 1.25 gives the item.
    const SC_WT_SETTINGS: u32 = 0x1000;

    unsafe extern "system" fn harden(hwnd: HWND, host: LPARAM) -> BOOL {
        let mut pid = 0u32;
        // SAFETY: `hwnd` comes from `EnumWindows`; `pid` is a local.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
        if pid as isize == host.0 && window_class(hwnd) == "CASCADIA_HOSTING_WINDOW_CLASS" {
            // SAFETY: a window without that menu or item only makes the call fail.
            unsafe {
                let menu = GetSystemMenu(hwnd, false);
                if !menu.is_invalid() {
                    let _ = DeleteMenu(menu, SC_WT_SETTINGS, MF_BYCOMMAND);
                }
            }
        }
        BOOL(1)
    }

    let same_file = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    let Some(host) = parent_pid() else {
        return false;
    };
    if !process_image(host).is_some_and(|image| same_file(&image, terminal_exe)) {
        return false;
    }
    // SAFETY: the callback only reads the PID it is given.
    let _ = unsafe { EnumWindows(Some(harden), LPARAM(host as isize)) };
    true
}

#[cfg(not(windows))]
pub fn harden_host_window(_terminal_exe: &Path) -> bool {
    false
}

/// Validates elevation requirements before starting compression.
pub fn ensure_elevated(allow_non_admin: bool, dry_run: bool) -> Result<bool> {
    let elevated = is_elevated();
    if !elevated && !allow_non_admin && !dry_run {
        bail!(
            "{}",
            tr(
                "This program must run as Administrator to compress system folders (e.g. C:\\Windows).\nOpen the terminal as Administrator or run the .exe directly (UAC). For tests without elevation, use --allow-non-admin."
            )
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
            let handle = CreateJobObjectW(None, None)
                .context(tr("Could not create the Windows Job Object"))?;

            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            if let Err(err) = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) {
                let _ = CloseHandle(handle);
                return Err(err).context(tr("Could not set KILL_ON_JOB_CLOSE on the Job Object"));
            }

            Ok(Self { handle })
        }
    }

    pub fn assign_pid(&self, pid: u32) -> Result<()> {
        // SAFETY: Opens child handle with minimal rights, assigns to valid job handle, and closes process handle.
        unsafe {
            let proc_handle = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid)
                .with_context(|| trf!("Could not open child process PID {0}", pid))?;

            let assign_res = AssignProcessToJobObject(self.handle, proc_handle);
            let _ = CloseHandle(proc_handle);
            assign_res
                .with_context(|| trf!("Could not assign PID {0} to the Windows Job Object", pid))?;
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

#[cfg(all(test, windows))]
mod tests {
    use windows::Win32::System::Com::STGM_READ;

    use super::*;

    /// Target and working folder stored in a shortcut file.
    fn read_shortcut(link: &Path) -> (String, String) {
        // SAFETY: test-only COM calls on this thread, with local buffers; the thread ends with the
        // test, so COM stays initialized until then.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            let shell_link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            let file: IPersistFile = shell_link.cast().unwrap();
            file.Load(&HSTRING::from(link), STGM_READ).unwrap();
            let (mut target, mut dir) = ([0u16; 1024], [0u16; 1024]);
            shell_link
                .GetPath(&mut target, std::ptr::null_mut(), 0)
                .unwrap();
            shell_link.GetWorkingDirectory(&mut dir).unwrap();
            let text = |buf: &[u16]| {
                String::from_utf16_lossy(buf.split(|&unit| unit == 0).next().unwrap_or_default())
            };
            (text(&target), text(&dir))
        }
    }

    #[test]
    fn shortcut_points_to_the_program_and_is_replaced() {
        // As in the program: COM must work with DLLs restricted to System32.
        harden_dll_search();
        let dir = std::env::temp_dir().join(format!("compact-runner-lnk-{}", std::process::id()));
        let moved = dir.join("Pasta nova ção");
        std::fs::create_dir_all(&moved).unwrap();
        let link = dir.join("compact-runner.lnk");
        for folder in [&dir, &moved] {
            let exe = folder.join("compact-runner.exe");
            std::fs::write(&exe, b"MZ").unwrap();
            write_shortcut(&exe, &link).unwrap();
            let (target, start_in) = read_shortcut(&link);
            // The shell expands 8.3 names in the temporary folder, so compare the real paths.
            assert_eq!(
                std::fs::canonicalize(target).unwrap(),
                std::fs::canonicalize(&exe).unwrap()
            );
            assert_eq!(
                std::fs::canonicalize(start_in).unwrap(),
                std::fs::canonicalize(folder).unwrap()
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn start_menu_folder_exists() {
        let dir = start_menu_programs_dir().unwrap();
        assert!(dir.is_dir(), "{}", dir.display());
    }

    #[test]
    fn parent_process_has_an_image_path() {
        let image = process_image(parent_pid().unwrap()).unwrap();
        assert!(image.is_absolute(), "{}", image.display());
    }

    #[test]
    fn system_program_path_is_absolute_and_inside_system32() {
        let path = system_program_path("compact.exe").expect("GetSystemDirectoryW");
        assert!(path.is_absolute(), "{}", path.display());
        assert!(path.is_file(), "{} deveria existir", path.display());
        let dir = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str());
        assert!(
            dir.is_some_and(|d| d.eq_ignore_ascii_case("System32")),
            "{}",
            path.display()
        );
    }
}
