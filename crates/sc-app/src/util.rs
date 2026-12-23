//! Small helpers shared by the UI modules.

use std::cell::Cell;
use windows::Win32::Foundation::{
    FILETIME, HINSTANCE, HWND, LPARAM, LRESULT, RECT, SYSTEMTIME, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetMonitorInfoW, HBITMAP,
    HDC, HGDIOBJ, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, SelectObject,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Controls::{LIM_LARGE, LIM_SMALL, LVITEMW, LoadIconMetric};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GW_OWNER, GetClassNameW, GetWindow, GetWindowRect, HCBT_ACTIVATE, HHOOK, HICON,
    IsIconic, MB_ICONERROR, MB_OK, MESSAGEBOX_RESULT, MESSAGEBOX_STYLE, MessageBoxW,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, SetWindowsHookExW, UnhookWindowsHookEx,
    WH_CBT,
};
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

/// Where a window of `size` goes to sit in the middle of `over`, `offset` pixels further
/// down and right, without leaving `area` (the work area of the monitor). A window larger
/// than the area keeps its top left corner in it, where the title bar is.
pub fn centered(over: RECT, size: (i32, i32), offset: i32, area: RECT) -> (i32, i32) {
    let along = |from: i32, to: i32, size: i32, lo: i32, hi: i32| {
        (from + (to - from - size) / 2 + offset)
            .min(hi - size)
            .max(lo)
    };
    (
        along(over.left, over.right, size.0, area.left, area.right),
        along(over.top, over.bottom, size.1, area.top, area.bottom),
    )
}

/// The work area (without the taskbar) of the monitor `hwnd` is on.
pub fn work_area(hwnd: HWND) -> RECT {
    let mut monitor = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: any HWND is accepted; the out structure lives for the call.
    unsafe {
        let _ = GetMonitorInfoW(
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        );
    }
    monitor.rcWork
}

/// Moves `hwnd` to the middle of `over`, shifted down and right by `offset` pixels and kept
/// on the monitor of `over`. A minimized `over` has no place to go by: `hwnd` stays.
pub fn center_over(hwnd: HWND, over: HWND, offset: i32) {
    let (mut a, mut b) = (RECT::default(), RECT::default());
    let mut monitor = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: valid HWNDs (or none: the calls fail and nothing moves) and out structures
    // that live for the calls.
    unsafe {
        if IsIconic(over).as_bool()
            || GetWindowRect(over, &mut a).is_err()
            || GetWindowRect(hwnd, &mut b).is_err()
            || !GetMonitorInfoW(
                MonitorFromWindow(over, MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            )
            .as_bool()
        {
            return;
        }
        let size = (b.right - b.left, b.bottom - b.top);
        let (x, y) = centered(a, size, offset, monitor.rcWork);
        let _ = SetWindowPos(
            hwnd,
            None,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Moves a dialog to the middle of the window that owns it: the place every dialog of the
/// app opens at. Called from WM_INITDIALOG. Without an owner it stays where Windows put it.
pub fn center_on_owner(dlg: HWND) {
    // SAFETY: valid HWND.
    if let Ok(owner) = unsafe { GetWindow(dlg, GW_OWNER) } {
        center_over(dlg, owner, 0);
    }
}

thread_local! {
    /// The hook of a message box that has not come up yet, and the window it is to be
    /// centred over.
    static BOX_TO_CENTER: Cell<Option<(isize, isize)>> = const { Cell::new(None) };
}

/// `MessageBoxW`, in the middle of `owner` instead of the middle of the screen, where
/// Windows puts it. Windows gives no way to say where a message box goes: a hook of this
/// thread moves it as it is activated for the first time, and is gone again then.
///
/// # Safety
/// As `MessageBoxW`: `text` and `caption` are NUL-terminated and live for the call.
pub unsafe fn message_box(
    owner: Option<HWND>,
    text: PCWSTR,
    caption: PCWSTR,
    style: MESSAGEBOX_STYLE,
) -> MESSAGEBOX_RESULT {
    forget_box_hook();
    // SAFETY: the hook is of this thread only and is taken off below at the latest; the
    // strings are the caller's, as for MessageBoxW.
    unsafe {
        if let Some(owner) = owner
            && let Ok(hook) = SetWindowsHookExW(WH_CBT, Some(box_hook), None, GetCurrentThreadId())
        {
            BOX_TO_CENTER.set(Some((hook.0 as isize, owner.0 as isize)));
        }
        let result = MessageBoxW(owner, text, caption, style);
        // The box did not come up (no memory, say): the hook is still there.
        forget_box_hook();
        result
    }
}

/// Takes the hook of `message_box` off, if it is on.
fn forget_box_hook() {
    if let Some((hook, _)) = BOX_TO_CENTER.take() {
        // SAFETY: the hook `message_box` set on this thread.
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(hook as _));
        }
    }
}

/// The hook of `message_box`: the first dialog of `owner` to be activated is its box.
unsafe extern "system" fn box_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    crate::crash::guard((), || {
        if code != HCBT_ACTIVATE as i32 {
            return;
        }
        let Some((_, owner)) = BOX_TO_CENTER.get() else {
            return;
        };
        let (hwnd, owner) = (HWND(wparam.0 as _), HWND(owner as _));
        let mut class = [0u16; 16];
        // SAFETY: the window being activated, valid for this call; the buffer is ours.
        let (len, owned) = unsafe {
            (
                GetClassNameW(hwnd, &mut class).max(0) as usize,
                GetWindow(hwnd, GW_OWNER).is_ok_and(|o| o == owner),
            )
        };
        // "#32770" is the class of dialogs, message boxes among them.
        if owned && class[..len] == [35, 51, 50, 55, 55, 48] {
            center_over(hwnd, owner, 0);
            forget_box_hook();
        }
    });
    // SAFETY: the arguments go on to the next hook as they came.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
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

/// How long after one costly re-layout (re-wrapping a document, reflowing a terminal) the
/// next waits while a window keeps being resized: a drag sends a size for every mouse move.
pub const RELAYOUT_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);

/// Whether a re-layout asked for now is done now (true), or left to a timer that fires once
/// the sizes stop coming: when the last one was done less than `RELAYOUT_PAUSE` ago. `last`
/// is when the last one was done.
pub fn relayout_now(last: Option<std::time::Instant>) -> bool {
    last.is_none_or(|t| t.elapsed() >= RELAYOUT_PAUSE)
}

/// The off-screen bitmap a window paints into before one copy to the screen, kept from one
/// paint to the next. Made anew for every paint it cost a bitmap the size of the window
/// (8 MB at 1920x1080, 33 MB at 4K) to be allocated and cleared each time; now only when
/// the window's size changes. It is freed when dropped (with the window's state).
#[derive(Default)]
pub struct BackBuffer {
    kept: std::cell::Cell<Option<Kept>>,
}

/// The memory DC, its bitmap, what was selected in it before, and the bitmap's size.
#[derive(Clone, Copy)]
struct Kept {
    mem: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    w: i32,
    h: i32,
}

impl BackBuffer {
    /// A memory DC of at least `w` x `h` pixels, compatible with `hdc`, its bitmap selected.
    /// What was painted into it before is still there. None when GDI cannot make one.
    pub fn dc(&self, hdc: HDC, w: i32, h: i32) -> Option<HDC> {
        let (w, h) = (w.max(1), h.max(1));
        if let Some(k) = self.kept.get()
            && k.w == w
            && k.h == h
        {
            return Some(k.mem);
        }
        self.free();
        // SAFETY: plain GDI object creation; what is made here is freed in `free`.
        unsafe {
            let mem = CreateCompatibleDC(Some(hdc));
            if mem.is_invalid() {
                return None;
            }
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            if bmp.is_invalid() {
                let _ = DeleteDC(mem);
                return None;
            }
            let old = SelectObject(mem, HGDIOBJ(bmp.0));
            self.kept.set(Some(Kept {
                mem,
                bmp,
                old,
                w,
                h,
            }));
            Some(mem)
        }
    }

    fn free(&self) {
        if let Some(k) = self.kept.take() {
            // SAFETY: made in `dc`; the bitmap is selected out before both are deleted.
            unsafe {
                SelectObject(k.mem, k.old);
                let _ = DeleteObject(HGDIOBJ(k.bmp.0));
                let _ = DeleteDC(k.mem);
            }
        }
    }
}

impl Drop for BackBuffer {
    fn drop(&mut self) {
        self.free();
    }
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
    // On the stack when it is short, as a cell's text is: no heap for every painted cell.
    let mut stack = [0u16; 64];
    if text.len() <= stack.len() {
        let mut n = 0;
        for unit in text.encode_utf16() {
            stack[n] = unit;
            n += 1;
        }
        copy_text(item, &stack[..n]);
    } else {
        let buf: Vec<u16> = text.encode_utf16().collect();
        copy_text(item, &buf);
    }
}

/// The text of a list cell, made on the stack. The list asks for every cell of a row each
/// time it paints it; a size, a date and attributes made as strings were ten allocations
/// a row.
pub struct CellText {
    units: [u16; 32],
    len: usize,
}

impl CellText {
    fn new() -> CellText {
        CellText {
            units: [0; 32],
            len: 0,
        }
    }

    fn push(&mut self, c: u8) {
        if self.len < self.units.len() {
            self.units[self.len] = u16::from(c);
            self.len += 1;
        }
    }

    /// `value` in decimal, with zeros in front up to `width` digits.
    fn number(&mut self, value: u32, width: usize) {
        let mut digits = [0u8; 10];
        let (mut v, mut n) = (value, 0);
        loop {
            digits[n] = b'0' + (v % 10) as u8;
            n += 1;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        for _ in n..width {
            self.push(b'0');
        }
        for i in (0..n).rev() {
            self.push(digits[i]);
        }
    }

    pub fn units(&self) -> &[u16] {
        &self.units[..self.len]
    }

    /// `1234567` as `1,234,567`: what `sc_core::format::group_thousands` gives.
    pub fn grouped(n: u64) -> CellText {
        let mut digits = [0u8; 20];
        let (mut v, mut count) = (n, 0);
        loop {
            digits[count] = b'0' + (v % 10) as u8;
            count += 1;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        let mut text = CellText::new();
        for i in (0..count).rev() {
            text.push(digits[i]);
            if i > 0 && i % 3 == 0 {
                text.push(b',');
            }
        }
        text
    }

    /// The attributes as `ra--` or `-ahs`: what `sc_core::format::attr_string` gives.
    pub fn attrs(attrs: u32) -> CellText {
        use sc_core::entry::{ATTR_ARCHIVE, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
        let mut text = CellText::new();
        for (bit, c) in [
            (ATTR_READONLY, b'r'),
            (ATTR_ARCHIVE, b'a'),
            (ATTR_HIDDEN, b'h'),
            (ATTR_SYSTEM, b's'),
        ] {
            text.push(if attrs & bit != 0 { c } else { b'-' });
        }
        text
    }

    /// FILETIME (UTC ticks) as local "YYYY-MM-DD HH:MM", using the DST rules of that date;
    /// empty for no date or one that cannot be converted.
    pub fn filetime(ticks: u64) -> CellText {
        let mut text = CellText::new();
        if ticks == 0 {
            return text;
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
            return text;
        }
        text.number(u32::from(local.wYear), 4);
        text.push(b'-');
        text.number(u32::from(local.wMonth), 2);
        text.push(b'-');
        text.number(u32::from(local.wDay), 2);
        text.push(b' ');
        text.number(u32::from(local.wHour), 2);
        text.push(b':');
        text.number(u32::from(local.wMinute), 2);
        text
    }
}

/// FILETIME (UTC ticks) -> local "YYYY-MM-DD HH:MM", using the DST rules of that date.
pub fn format_filetime(ticks: u64) -> String {
    String::from_utf16_lossy(CellText::filetime(ticks).units())
}

/// A FILETIME as local date and time; None for 0 or one Windows cannot tell.
pub fn stamp(ticks: u64) -> Option<sc_core::multirename::Stamp> {
    if ticks == 0 {
        return None;
    }
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: valid in/out pointers; None means the current time zone.
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(sc_core::multirename::Stamp {
        year: local.wYear,
        month: local.wMonth,
        day: local.wDay,
        hour: local.wHour,
        minute: local.wMinute,
        second: local.wSecond,
    })
}

/// `format_filetime` as it was first written, for the test that holds `CellText` to it.
#[cfg(test)]
fn format_filetime_reference(ticks: u64) -> String {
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
    fn a_resize_right_after_another_waits() {
        use std::time::{Duration, Instant};
        assert!(relayout_now(None), "the first is done at once");
        assert!(
            !relayout_now(Some(Instant::now())),
            "one right after it waits"
        );
        let long_ago = Instant::now() - RELAYOUT_PAUSE - Duration::from_millis(1);
        assert!(
            relayout_now(Some(long_ago)),
            "after a pause it is done at once again"
        );
    }

    #[test]
    fn cell_texts_are_the_strings_they_replace() {
        let text = |c: CellText| String::from_utf16_lossy(c.units());
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut numbers = vec![0, 1, 9, 10, 999, 1000, 1001, 999_999, 1_000_000, u64::MAX];
        for _ in 0..2000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            numbers.push(x >> (x % 64));
        }
        for n in numbers {
            assert_eq!(
                text(CellText::grouped(n)),
                sc_core::format::group_thousands(n)
            );
        }
        for attrs in 0..0x80u32 {
            assert_eq!(
                text(CellText::attrs(attrs)),
                sc_core::format::attr_string(attrs)
            );
        }
        // Dates from 1601 to past 9999, and none.
        let mut ticks = vec![0u64, 1, 116_444_736_000_000_000, 133_000_000_000_000_000];
        ticks.extend((0..400u64).map(|i| i * 7_000_000_000_000_000 + i * 600_000_000));
        for t in ticks {
            assert_eq!(format_filetime(t), format_filetime_reference(t), "{t}");
        }
        assert_eq!(format_filetime(0), "");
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
    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn a_dialog_goes_to_the_middle_of_its_owner() {
        let area = rect(0, 0, 1920, 1040);
        let owner = rect(100, 100, 1100, 700);
        assert_eq!(centered(owner, (400, 200), 0, area), (400, 300));
        // The copy windows of several jobs step down and right.
        assert_eq!(centered(owner, (400, 200), 24, area), (424, 324));
        // A monitor to the left has negative coordinates.
        let left = rect(-1920, 0, 0, 1040);
        let there = rect(-1500, 100, -500, 700);
        assert_eq!(centered(there, (400, 200), 0, left), (-1200, 300));
    }

    #[test]
    fn a_centred_dialog_stays_on_the_monitor() {
        let area = rect(0, 0, 1920, 1040);
        // The owner hangs off the right and the bottom, then off the left and the top.
        let low = rect(1700, 900, 2700, 1500);
        assert_eq!(centered(low, (400, 200), 0, area), (1520, 840));
        let high = rect(-900, -500, 100, 100);
        assert_eq!(centered(high, (400, 200), 0, area), (0, 0));
        // Larger than the monitor: its title bar is the part that stays.
        assert_eq!(centered(area, (3000, 2000), 0, area), (0, 0));
    }
}
