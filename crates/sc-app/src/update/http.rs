//! A small HTTPS client on WinHTTP (part of Windows), for GitHub only: run it on a worker
//! thread, never on the UI thread.
//!
//! Only addresses `sc_core::update::allowed_url` accepts are opened. Redirects are not
//! followed automatically. Each redirect is checked before connecting.

use sc_core::update::allowed_url;
use std::ffi::c_void;
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE,
    WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::core::{PCWSTR, w};

const MAX_REDIRECTS: usize = 5;
/// Milliseconds to resolve and connect, and without data once connected.
const CONNECT_MS: i32 = 15_000;
const DATA_MS: i32 = 60_000;
const CHUNK: usize = 64 * 1024;

/// A WinHTTP handle, closed when dropped.
struct Handle(*mut c_void);

impl Handle {
    fn new(h: *mut c_void) -> Result<Self, String> {
        if h.is_null() {
            Err(last_error())
        } else {
            Ok(Handle(h))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: a handle WinHTTP gave us, closed once.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Text for a WinHTTP / Win32 error code.
fn error_text(code: u32) -> String {
    match code {
        12002 => "The connection timed out.".into(),
        12007 => "The server name could not be resolved (no network?).".into(),
        12029 | 12030 => "The connection to GitHub failed.".into(),
        12175 | 12157 | 12045 | 12038 | 12037 => "The secure connection failed.".into(),
        _ => format!("Network error {code}."),
    }
}

fn last_error() -> String {
    error_text(std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32)
}

fn win_err(e: windows::core::Error) -> String {
    error_text((e.code().0 as u32) & 0xFFFF)
}

/// Host and path of an allowed `https://` address.
fn split(url: &str) -> (String, String) {
    let rest = url.strip_prefix("https://").unwrap_or(url);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, path) = rest.split_at(end);
    let path = match path {
        "" => "/".to_string(),
        p if p.starts_with('/') => p.to_string(),
        p => format!("/{p}"),
    };
    (host.to_string(), path)
}

fn query_number(req: &Handle, what: u32) -> Option<u32> {
    let mut v: u32 = 0;
    let mut len = size_of::<u32>() as u32;
    // SAFETY: a request handle with a received response; the buffer is a u32 of the size
    // passed.
    unsafe {
        WinHttpQueryHeaders(
            req.0,
            what | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut v as *mut u32 as *mut c_void),
            &mut len,
            std::ptr::null_mut(),
        )
    }
    .ok()
    .map(|()| v)
}

fn query_text(req: &Handle, what: u32) -> Option<String> {
    let mut len: u32 = 0;
    // SAFETY: asks for the size only (no buffer); fails with ERROR_INSUFFICIENT_BUFFER.
    let _ = unsafe {
        WinHttpQueryHeaders(
            req.0,
            what,
            PCWSTR::null(),
            None,
            &mut len,
            std::ptr::null_mut(),
        )
    };
    if len == 0 || len > 16 * 1024 {
        return None;
    }
    let mut buf = vec![0u16; len as usize / 2 + 1];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: the buffer holds `len` bytes.
    unsafe {
        WinHttpQueryHeaders(
            req.0,
            what,
            PCWSTR::null(),
            Some(buf.as_mut_ptr() as *mut c_void),
            &mut len,
            std::ptr::null_mut(),
        )
    }
    .ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize / 2]))
}

pub fn get(url: &str, max: u64) -> Result<Vec<u8>, String> {
    if !allowed_url(url) {
        return Err(format!("The address {url} is not allowed."));
    }
    let agent = wide(&format!("RustCommander/{}", super::current_version()));
    // SAFETY: NUL-terminated user agent; no proxy strings (automatic proxy).
    let session = Handle::new(unsafe {
        WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    })?;
    // SAFETY: a valid session handle.
    unsafe { WinHttpSetTimeouts(session.0, CONNECT_MS, CONNECT_MS, DATA_MS, DATA_MS) }
        .map_err(win_err)?;
    let mut url = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        if !allowed_url(&url) {
            return Err(format!("The address {url} is not allowed."));
        }
        let (host, path) = split(&url);
        let host_w = wide(&host);
        let path_w = wide(&path);
        // SAFETY: valid session; NUL-terminated host.
        let connect =
            Handle::new(unsafe { WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), 443, 0) })?;
        // SAFETY: valid connection; NUL-terminated verb and path; no referrer, no accept
        // types (null array).
        let req = Handle::new(unsafe {
            WinHttpOpenRequest(
                connect.0,
                w!("GET"),
                PCWSTR(path_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        })?;
        let no_redirects = WINHTTP_DISABLE_REDIRECTS.to_ne_bytes();
        // SAFETY: valid request handle; the option takes a DWORD.
        unsafe {
            WinHttpSetOption(
                Some(req.0),
                WINHTTP_OPTION_DISABLE_FEATURE,
                Some(&no_redirects),
            )
        }
        .map_err(win_err)?;
        // SAFETY: valid request handle; no extra headers or body.
        unsafe { WinHttpSendRequest(req.0, None, None, 0, 0, 0) }.map_err(win_err)?;
        // SAFETY: valid request handle that was sent.
        unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) }.map_err(win_err)?;
        let status = query_number(&req, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location = query_text(&req, WINHTTP_QUERY_LOCATION)
                .ok_or_else(|| "GitHub sent a redirect without a target.".to_string())?;
            url = if location.starts_with('/') {
                format!("https://{host}{location}")
            } else {
                location
            };
            continue;
        }
        if status != 200 {
            return Err(format!("GitHub answered {status}."));
        }
        let total = query_number(&req, WINHTTP_QUERY_CONTENT_LENGTH).map(u64::from);
        if total.is_some_and(|t| t > max) {
            return Err("The response is too large.".into());
        }
        let mut buf = vec![0u8; CHUNK];
        let mut body = Vec::new();
        let mut done: u64 = 0;
        loop {
            let mut n: u32 = 0;
            // SAFETY: valid request handle; the buffer holds CHUNK bytes.
            unsafe {
                WinHttpReadData(req.0, buf.as_mut_ptr() as *mut c_void, CHUNK as u32, &mut n)
            }
            .map_err(win_err)?;
            if n == 0 {
                break;
            }
            done += u64::from(n);
            if done > max {
                return Err("The response is too large.".into());
            }
            body.extend_from_slice(&buf[..n as usize]);
        }
        if total.is_some_and(|t| t != done) {
            return Err("The response was cut off.".into());
        }
        return Ok(body);
    }
    Err("GitHub sent too many redirects.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_outside_github_are_refused_before_connecting() {
        let e = get("https://example.com/", 10).unwrap_err();
        assert!(e.contains("not allowed"), "{e}");
        let e = get("http://github.com/", 10).unwrap_err();
        assert!(e.contains("not allowed"), "{e}");
    }

    #[test]
    #[ignore = "network"]
    fn the_real_api_answers() {
        let body = get(
            &sc_core::update::releases_url(),
            sc_core::update::MAX_ANSWER as u64,
        )
        .unwrap();
        let text = std::str::from_utf8(&body).unwrap();
        assert!(!sc_core::update::parse_releases(text).unwrap().is_empty());
    }
}
