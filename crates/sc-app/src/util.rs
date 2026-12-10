//! Small helpers shared by the UI modules.

use windows::Win32::Foundation::{FILETIME, HINSTANCE, SYSTEMTIME};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Controls::{LIM_LARGE, LIM_SMALL, LVITEMW, LoadIconMetric};
use windows::Win32::UI::WindowsAndMessaging::{HICON, MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::{PCWSTR, w};

/// UTF-16, NUL-terminated copy of `s` for Win32 calls.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Scales a value given at 96 DPI to `dpi`, rounding like MulDiv.
pub fn scale(value: i32, dpi: u32) -> i32 {
    ((value as i64 * dpi as i64 + 48) / 96) as i32
}

/// Asks Windows not to run this process in EcoQoS ("efficiency mode"). Windows 11 may
/// otherwise slow down the threads of a window that is not in the foreground, for
/// example a long search left running in a minimized window. Older systems ignore it.
pub fn opt_out_of_power_throttling() {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
        ProcessPowerThrottling, SetProcessInformation,
    };
    // Control the execution-speed policy and turn it off (state bit clear).
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    // SAFETY: the pseudo handle needs no closing; state is a valid struct of that size.
    unsafe {
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &state as *const _ as *const _,
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

/// The application icon (resource 1 in app.rc) at the system's large and small icon sizes,
/// for a window class's hIcon / hIconSm. The icons live for the whole process.
pub fn app_icons(hinstance: HINSTANCE) -> (HICON, HICON) {
    let load = |lim| {
        // SAFETY: resource ID 1 is an ICON in our own module (see resources/app.rc).
        unsafe { LoadIconMetric(Some(hinstance), PCWSTR(1 as _), lim) }.unwrap_or_default()
    };
    (load(LIM_LARGE), load(LIM_SMALL))
}

pub fn loword(v: usize) -> u32 {
    (v & 0xFFFF) as u32
}

pub fn hiword(v: usize) -> u32 {
    ((v >> 16) & 0xFFFF) as u32
}

pub fn fatal_error(text: &str) {
    let text = wide(text);
    // SAFETY: both strings are valid NUL-terminated UTF-16 for the duration of the call.
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            w!("Rust Commander"),
            MB_OK | MB_ICONERROR,
        )
    };
}

/// Copies `text` into the list view's buffer, truncated and NUL-terminated.
pub fn copy_text(item: &mut LVITEMW, text: &[u16]) {
    if item.pszText.is_null() || item.cchTextMax <= 0 {
        return;
    }
    let n = text.len().min(item.cchTextMax as usize - 1);
    // SAFETY: pszText points to a buffer of cchTextMax UTF-16 units owned by the control.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), item.pszText.0, n);
        *item.pszText.0.add(n) = 0;
    }
}

pub fn copy_str(item: &mut LVITEMW, text: &str) {
    let buf: Vec<u16> = text.encode_utf16().collect();
    copy_text(item, &buf);
}

/// FILETIME (UTC ticks) -> local "YYYY-MM-DD HH:MM", using the DST rules of that date.
pub fn format_filetime(ticks: u64) -> String {
    if ticks == 0 {
        return String::new();
    }
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: valid in/out pointers; None means the current time zone.
    let ok = unsafe {
        FileTimeToSystemTime(&ft, &mut utc).is_ok()
            && SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_ok()
    };
    if !ok {
        return String::new();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute
    )
}

/// Puts `text` on the clipboard as Unicode text. Returns false if the clipboard is busy.
pub fn set_clipboard_text(owner: windows::Win32::Foundation::HWND, text: &str) -> bool {
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    let data = wide(text);
    let bytes = data.len() * 2;
    // SAFETY: standard clipboard sequence; the memory is either owned by the clipboard
    // after SetClipboardData succeeds or freed here.
    unsafe {
        if OpenClipboard(Some(owner)).is_err() {
            return false;
        }
        let ok = (|| {
            EmptyClipboard().ok()?;
            let mem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, bytes).ok()?;
            let p = GlobalLock(mem) as *mut u16;
            if p.is_null() {
                let _ = GlobalFree(Some(mem));
                return None;
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            let _ = GlobalUnlock(mem);
            if SetClipboardData(CF_UNICODETEXT, Some(HANDLE(mem.0))).is_err() {
                let _ = GlobalFree(Some(mem));
                return None;
            }
            Some(())
        })()
        .is_some();
        let _ = CloseClipboard();
        ok
    }
}

/// The text on the clipboard, if there is any.
pub fn clipboard_text(owner: windows::Win32::Foundation::HWND) -> Option<String> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    // SAFETY: standard clipboard sequence; the data stays the clipboard's and is read only
    // while it is locked, up to its size.
    unsafe {
        OpenClipboard(Some(owner)).ok()?;
        let text = (|| {
            let mem = HGLOBAL(GetClipboardData(CF_UNICODETEXT).ok()?.0);
            let p = GlobalLock(mem) as *const u16;
            if p.is_null() {
                return None;
            }
            let units = std::slice::from_raw_parts(p, GlobalSize(mem) / 2);
            let len = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            let text = String::from_utf16_lossy(&units[..len]);
            let _ = GlobalUnlock(mem);
            Some(text)
        })();
        let _ = CloseClipboard();
        text
    }
}

/// Why the shell would misread `path` (a display path), if it would: it takes plain paths,
/// which Windows normalizes (a trailing dot or space dropped, `con` a device) and limits
/// to 260 characters, while the panels list such files through `\\?\`. None when fine.
pub fn shell_path_problem(path: &[u16]) -> Option<String> {
    const MAX_PATH: usize = 260;
    if path.len() >= MAX_PATH {
        return Some(format!(
            "{} is longer than {MAX_PATH} characters, which Windows Explorer cannot handle",
            String::from_utf16_lossy(path)
        ));
    }
    let wpath = sc_core::path::WPath::parse(&String::from_utf16_lossy(path))?;
    sc_core::filename::check_path(&wpath)
        .err()
        .map(|(name, problem)| {
            format!("\"{name}\": {problem}; Windows Explorer would act on another item")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn paths_the_shell_would_misread_are_named() {
        assert_eq!(shell_path_problem(&w(r"C:\work\report.txt")), None);
        let dot = shell_path_problem(&w(r"C:\work\report.")).unwrap();
        assert!(dot.contains("report."), "{dot}");
        assert!(shell_path_problem(&w(r"C:\work\con")).is_some());
        let long = format!(r"C:\{}\x.txt", "d".repeat(260));
        assert!(shell_path_problem(&w(&long)).unwrap().contains("260"));
        assert_eq!(shell_path_problem(&w(r"\\srv\share\a.txt")), None);
    }
}
