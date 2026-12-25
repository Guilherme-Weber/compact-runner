//! WinHTTP transport for the auto-updater: one HTTPS GET per call, redirects disabled (the
//! redirect loop, URL validation and size limits policy live in `update`). Windows-only FFI
//! adapter: together with `platform`, the only module allowed to use `unsafe`.

use std::time::Duration;

use windows::{
    Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION,
        WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
        WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
    },
    core::PCWSTR,
};

pub(crate) struct HttpResponse {
    pub(crate) status: u32,
    pub(crate) location: Option<String>,
    pub(crate) body: Vec<u8>,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct WinHttpHandle(*mut core::ffi::c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Handle opened by WinHTTP and closed exactly once.
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

pub(crate) fn get_once(
    host: &str,
    path: &str,
    max_bytes: usize,
    timeout: Duration,
    github_api_headers: bool,
) -> Result<HttpResponse, String> {
    let ms = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
    let agent = wide(concat!("compact-runner/", env!("CARGO_PKG_VERSION")));
    let (h, p, get) = (wide(host), wide(path), wide("GET"));

    // SAFETY: Null-terminated UTF-16 agent; returned handle is owned by WinHttpHandle.
    let session = WinHttpHandle(unsafe {
        WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    });
    if session.0.is_null() {
        return Err(format!(
            "WinHttpOpen: {}",
            windows::core::Error::from_thread()
        ));
    }

    // SAFETY: `session.0` is a valid WinHTTP session handle.
    unsafe { WinHttpSetTimeouts(session.0, ms, ms, ms, ms) }.map_err(|e| e.to_string())?;

    // SAFETY: `session.0` is valid and `h` is null-terminated UTF-16.
    let conn = WinHttpHandle(unsafe { WinHttpConnect(session.0, PCWSTR(h.as_ptr()), 443, 0) });
    if conn.0.is_null() {
        return Err(format!("{host}: {}", windows::core::Error::from_thread()));
    }

    // SAFETY: `conn.0` is valid and strings are null-terminated UTF-16.
    let req = WinHttpHandle(unsafe {
        WinHttpOpenRequest(
            conn.0,
            PCWSTR(get.as_ptr()),
            PCWSTR(p.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    });
    if req.0.is_null() {
        return Err(format!(
            "https://{host}{path}: {}",
            windows::core::Error::from_thread()
        ));
    }

    let disable_redirects = WINHTTP_DISABLE_REDIRECTS.to_le_bytes();
    // SAFETY: `req.0` is valid and buffer length matches DWORD option size.
    unsafe {
        WinHttpSetOption(
            Some(req.0),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&disable_redirects),
        )
    }
    .map_err(|e| e.to_string())?;

    let extra_headers = if github_api_headers {
        Some(wide(
            "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n",
        ))
    } else {
        None
    };

    // SAFETY: `req.0` is valid; header slice (when present) excludes trailing null via slice len.
    unsafe {
        WinHttpSendRequest(
            req.0,
            extra_headers.as_deref().map(|v| &v[..v.len() - 1]),
            None,
            0,
            0,
            0,
        )
    }
    .map_err(|e| format!("{host}: {e}"))?;

    // SAFETY: `req.0` has been sent.
    unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) }
        .map_err(|e| format!("{host}: {e}"))?;

    let mut status = 0u32;
    let mut len = 4u32;
    // SAFETY: `req.0` has received headers; local u32 buffer matches NUMBER flag.
    unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast()),
            &raw mut len,
            std::ptr::null_mut(),
        )
    }
    .map_err(|e| e.to_string())?;

    if (300..400).contains(&status) {
        let mut buf = vec![0u16; 2048];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: `req.0` is valid and `buf` byte length is passed in `bytes`.
        let location = if unsafe {
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_LOCATION,
                PCWSTR::null(),
                Some(buf.as_mut_ptr().cast()),
                &raw mut bytes,
                std::ptr::null_mut(),
            )
        }
        .is_ok()
        {
            Some(String::from_utf16_lossy(
                &buf[..(bytes as usize / 2).min(buf.len())],
            ))
        } else {
            None
        };
        return Ok(HttpResponse {
            status,
            location,
            body: Vec::new(),
        });
    }

    if status != 200 {
        return Ok(HttpResponse {
            status,
            location: None,
            body: Vec::new(),
        });
    }

    let mut body = Vec::new();
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        let mut read = 0u32;
        // SAFETY: `req.0` is valid and `chunk` length matches `chunk.len() as u32`.
        unsafe {
            WinHttpReadData(
                req.0,
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &raw mut read,
            )
        }
        .map_err(|e| format!("{host}: {e}"))?;
        if read == 0 {
            break;
        }
        if body.len().saturating_add(read as usize) > max_bytes {
            return Err(crate::i18n::trf!(
                "response exceeded the {0}-byte limit",
                max_bytes
            ));
        }
        body.extend_from_slice(&chunk[..read as usize]);
    }

    Ok(HttpResponse {
        status,
        location: None,
        body,
    })
}
