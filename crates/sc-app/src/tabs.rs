//! Thin helpers around the native Tab Control used as a per-panel tab strip.
//!
//! The control provides layout, hit-testing, selection and the scroll arrows; painting
//! is done by the main window (subclass WM_PAINT) so the strip follows the dark theme.

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, Result};

fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: callers pass plain values or pointers to locals that outlive this call.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))).0 }
}

pub fn create(parent: HWND, id: usize, hinstance: HINSTANCE) -> Result<HWND> {
    let style = WS_CHILD
        | WS_VISIBLE
        | WS_CLIPSIBLINGS
        | WINDOW_STYLE(TCS_FOCUSNEVER | TCS_SINGLELINE | TCS_TOOLTIPS);
    // SAFETY: parent is a valid window of this thread; the class is registered by
    // InitCommonControlsEx (ICC_TAB_CLASSES).
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            WC_TABCONTROLW,
            PCWSTR::null(),
            style,
            0,
            0,
            0,
            0,
            Some(parent),
            Some(HMENU(id as _)),
            Some(hinstance),
            None,
        )
    }
}

fn item(text: &mut Vec<u16>) -> TCITEMW {
    TCITEMW {
        mask: TCIF_TEXT,
        pszText: PWSTR(text.as_mut_ptr()),
        ..Default::default()
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

pub fn insert(hwnd: HWND, index: usize, text: &str) {
    let mut t = wide(text);
    let it = item(&mut t);
    send(hwnd, TCM_INSERTITEMW, index, &it as *const _ as isize);
}

pub fn set_text(hwnd: HWND, index: usize, text: &str) {
    let mut t = wide(text);
    let it = item(&mut t);
    send(hwnd, TCM_SETITEMW, index, &it as *const _ as isize);
}

pub fn delete(hwnd: HWND, index: usize) {
    send(hwnd, TCM_DELETEITEM, index, 0);
}

pub fn set_current(hwnd: HWND, index: usize) {
    send(hwnd, TCM_SETCURSEL, index, 0);
}

pub fn current(hwnd: HWND) -> Option<usize> {
    let r = send(hwnd, TCM_GETCURSEL, 0, 0);
    (r >= 0).then_some(r as usize)
}

pub fn item_rect(hwnd: HWND, index: usize) -> Option<RECT> {
    let mut rc = RECT::default();
    (send(hwnd, TCM_GETITEMRECT, index, &mut rc as *mut _ as isize) != 0).then_some(rc)
}

/// What follows the title of a tab with a × in the control: room for the ×.
pub const CLOSE_ROOM: &str = "       ";

/// The × of a tab: `tab` is the tab's rectangle, `size` the side of the square.
pub fn close_rect(tab: RECT, size: i32) -> RECT {
    let top = tab.top + (tab.bottom - tab.top - size) / 2;
    let right = tab.right - size / 4;
    RECT {
        left: right - size,
        top,
        right,
        bottom: top + size,
    }
}

/// Tab under a point in client coordinates.
pub fn hit_test(hwnd: HWND, pt: POINT) -> Option<usize> {
    let mut info = TCHITTESTINFO {
        pt,
        ..Default::default()
    };
    let r = send(hwnd, TCM_HITTEST, 0, &mut info as *mut _ as isize);
    (r >= 0).then_some(r as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_close_button_is_inside_its_tab() {
        let tab = RECT {
            left: 100,
            top: 0,
            right: 180,
            bottom: 25,
        };
        let x = close_rect(tab, 16);
        assert_eq!((x.right - x.left, x.bottom - x.top), (16, 16));
        assert!(x.left > tab.left && x.right < tab.right);
        assert!(x.top >= tab.top && x.bottom <= tab.bottom);
    }
}
