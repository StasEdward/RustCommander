//! Bottom bar: command line (prompt + combo box with history) and the F-key button row.
//!
//! The combo box is a real control (editing, IME, clipboard, history dropdown for free);
//! the prompt and the buttons are painted by the main window so they follow the theme.

use crate::commands::{self, Internal};
use crate::darkmode::DarkMode;
use crate::theme::Theme;
use sc_core::hotkeys::Keymap;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DrawTextW, FillRect, HDC, SetTextColor,
};
use windows::Win32::UI::Controls::{COMBOBOXINFO, GetComboBoxInfo, SetWindowTheme};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w};

/// Command line row and button row heights in 96-DPI pixels.
pub const CMD_ROW_HEIGHT: i32 = 28;
pub const BUTTON_ROW_HEIGHT: i32 = 26;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarAction {
    View,
    Edit,
    Copy,
    Move,
    NewFolder,
    Delete,
    Cmd,
    PowerShell,
    Exit,
}

/// The captions and actions of the buttons. The key before a caption is in `labels`.
pub const BUTTONS: [(&str, BarAction); 9] = [
    ("View", BarAction::View),
    ("Edit", BarAction::Edit),
    ("Copy", BarAction::Copy),
    ("Move", BarAction::Move),
    ("NewFolder", BarAction::NewFolder),
    ("Delete", BarAction::Delete),
    ("CMD", BarAction::Cmd),
    ("PowerShell", BarAction::PowerShell),
    ("Exit", BarAction::Exit),
];

/// The texts of the buttons: the first key of the command, if it has one, and the caption.
/// Alt+F4 is Windows' own and always there.
pub fn labels(map: &Keymap) -> [String; BUTTONS.len()] {
    BUTTONS.map(|(caption, action)| {
        let key = match action {
            BarAction::Exit => Some("Alt+F4".to_string()),
            _ => {
                let name = commands::name_of(Internal::Key(action));
                map.keys(name).first().map(|k| k.to_string())
            }
        };
        match key {
            Some(key) => format!("{key} {caption}"),
            None => caption.to_string(),
        }
    })
}

fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: callers pass plain values or pointers to locals that outlive this call.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))).0 }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

pub fn create_combo(parent: HWND, id: usize, hinstance: HINSTANCE) -> Result<HWND> {
    let style = WS_CHILD
        | WS_VISIBLE
        | WS_TABSTOP
        | WS_VSCROLL
        | WS_CLIPSIBLINGS
        | WINDOW_STYLE((CBS_DROPDOWN | CBS_AUTOHSCROLL) as u32);
    // SAFETY: parent is a valid window of this thread; COMBOBOX is a system class.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("COMBOBOX"),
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

fn info(combo: HWND) -> Option<COMBOBOXINFO> {
    let mut cbi = COMBOBOXINFO {
        cbSize: size_of::<COMBOBOXINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: cbi is sized correctly; combo is a combo box of this thread.
    unsafe { GetComboBoxInfo(combo, &mut cbi) }.ok()?;
    Some(cbi)
}

/// The edit control inside the combo box.
pub fn edit_of(combo: HWND) -> Option<HWND> {
    info(combo).map(|i| i.hwndItem).filter(|h| !h.is_invalid())
}

pub fn apply_theme(combo: HWND, theme: &Theme, dark: &DarkMode) {
    let use_dark = theme.is_dark && dark.undoc_active();
    let font = theme.font;
    send(combo, WM_SETFONT, font.0 as usize, 1);
    // SAFETY: valid HWNDs; theme names are static. Failure keeps the light look,
    // which is the documented fallback.
    unsafe {
        dark.allow_dark_for_window(combo, use_dark);
        let name = if use_dark {
            w!("DarkMode_CFD")
        } else {
            PCWSTR::null()
        };
        let _ = SetWindowTheme(combo, name, PCWSTR::null());
        if let Some(i) = info(combo)
            && !i.hwndList.is_invalid()
        {
            dark.allow_dark_for_window(i.hwndList, use_dark);
            let name = if use_dark {
                w!("DarkMode_Explorer")
            } else {
                w!("Explorer")
            };
            let _ = SetWindowTheme(i.hwndList, name, PCWSTR::null());
        }
    }
}

/// Replaces the dropdown items; also clears the edit text.
pub fn set_items(combo: HWND, items: &[String]) {
    send(combo, CB_RESETCONTENT, 0, 0);
    for it in items {
        let t = wide(it);
        send(combo, CB_ADDSTRING, 0, t.as_ptr() as isize);
    }
}

pub fn text(combo: HWND) -> String {
    let len = send(combo, WM_GETTEXTLENGTH, 0, 0).max(0) as usize;
    let mut buf = vec![0u16; len + 1];
    let n = send(combo, WM_GETTEXT, buf.len(), buf.as_mut_ptr() as isize).max(0) as usize;
    String::from_utf16_lossy(&buf[..n.min(len)])
}

/// Sets the text and puts the caret at its end.
pub fn set_text(combo: HWND, text: &str) {
    let t = wide(text);
    send(combo, WM_SETTEXT, 0, t.as_ptr() as isize);
    // CB_SETEDITSEL packs start (low word) and end (high word) into lparam.
    let end = (text.encode_utf16().count() as isize).min(0x7FFF);
    send(combo, CB_SETEDITSEL, 0, (end << 16) | end);
}

pub fn is_dropped(combo: HWND) -> bool {
    send(combo, CB_GETDROPPEDSTATE, 0, 0) != 0
}

pub fn show_dropdown(combo: HWND) {
    send(combo, CB_SHOWDROPDOWN, 1, 0);
}

pub fn close_dropdown(combo: HWND) {
    send(combo, CB_SHOWDROPDOWN, 0, 0);
}

/// Height of the closed combo box (font dependent).
pub fn height(combo: HWND) -> i32 {
    let mut rc = RECT::default();
    // SAFETY: valid HWND and out pointer.
    if unsafe { GetWindowRect(combo, &mut rc) }.is_err() {
        return 0;
    }
    rc.bottom - rc.top
}

/// Equal-width button cells across `row`; the last one takes the rounding remainder.
pub fn button_rects(row: RECT) -> [RECT; BUTTONS.len()] {
    let n = BUTTONS.len() as i32;
    let w = (row.right - row.left).max(0);
    let mut out = [RECT::default(); BUTTONS.len()];
    for (i, r) in out.iter_mut().enumerate() {
        let i = i as i32;
        *r = RECT {
            left: row.left + w * i / n,
            right: row.left + w * (i + 1) / n,
            ..row
        };
    }
    out
}

/// Paints the button row. `hot` is the button under the mouse, `pressed` the one held
/// down. The caller has selected the UI font and set a transparent background mode.
pub fn paint_buttons(
    hdc: HDC,
    row: RECT,
    labels: &[String; BUTTONS.len()],
    theme: &Theme,
    hot: Option<usize>,
    pressed: Option<usize>,
) {
    let b = &theme.brushes;
    let pal = &theme.palette;
    // SAFETY: hdc is a valid paint DC; brushes belong to the theme and outlive the call.
    unsafe {
        FillRect(hdc, &row, b.status_bg);
        // Thin line separating the bar from the panels above.
        let top = RECT {
            bottom: row.top + 1,
            ..row
        };
        FillRect(hdc, &top, b.splitter);
        for (i, rc) in button_rects(row).iter().enumerate() {
            let mut cell = RECT {
                top: rc.top + 1,
                ..*rc
            };
            let (bg, fg) = if pressed == Some(i) {
                (Some(b.active_bg), pal.active_text)
            } else if hot == Some(i) && pressed.is_none() {
                (Some(b.splitter), pal.text)
            } else {
                (None, pal.text)
            };
            if let Some(bg) = bg {
                FillRect(hdc, &cell, bg);
            }
            if i > 0 {
                let sep = RECT {
                    left: rc.left,
                    right: rc.left + 1,
                    top: rc.top + 4,
                    bottom: rc.bottom - 4,
                };
                FillRect(hdc, &sep, b.splitter);
            }
            SetTextColor(hdc, fg);
            let mut label: Vec<u16> = labels[i].encode_utf16().collect();
            DrawTextW(
                hdc,
                &mut label,
                &mut cell,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_core::hotkeys::{Chord, Hotkeys};

    #[test]
    fn labels_name_the_first_key() {
        let chord = |s| Chord::parse(s).unwrap();
        let mut own = Hotkeys::default();
        let map = |own: &Hotkeys| Keymap::new(commands::defaults(), own);
        assert_eq!(
            labels(&map(&own)),
            [
                "F3 View",
                "F4 Edit",
                "F5 Copy",
                "F6 Move",
                "F7 NewFolder",
                "F8 Delete",
                "F11 CMD",
                "F12 PowerShell",
                "Alt+F4 Exit",
            ]
        );
        own.remove(commands::defaults(), "cm_Copy", chord("F5"));
        own.assign(commands::defaults(), "cm_Exit", chord("F9"));
        let labels = labels(&map(&own));
        assert_eq!(labels[2], "Copy");
        assert_eq!(labels[8], "Alt+F4 Exit");
    }

    #[test]
    fn rects_cover_row_without_gaps() {
        let row = RECT {
            left: 10,
            top: 0,
            right: 1013,
            bottom: 20,
        };
        let r = button_rects(row);
        assert_eq!(r[0].left, 10);
        assert_eq!(r[BUTTONS.len() - 1].right, 1013);
        for w in r.windows(2) {
            assert_eq!(w[0].right, w[1].left);
        }
    }
}
