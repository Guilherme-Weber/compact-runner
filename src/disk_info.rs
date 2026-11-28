use std::path::Path;

use serde::{Deserialize, Serialize};

#[cfg(windows)]
use windows::{Win32::Storage::FileSystem::GetDiskFreeSpaceExW, core::HSTRING};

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

pub fn drive_root(letter: char) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("{letter}:\\"))
}
