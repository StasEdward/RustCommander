//! In-place rename box (Total Commander style): an EDIT control laid over a list row.
//!
//! The box only reports how editing ended: it posts `msg` to `notify` with wparam 1
//! (accept: Enter or focus lost) or 0 (cancel: Esc), lparam = the box. The owner reads the text, destroys
//! the box and does the rename. Posting, not calling, keeps the owner from destroying the
//! control inside its own window procedure.

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::Controls::{EM_SETMARGINS, EM_SETSEL};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w};

/// Characters Windows does not allow in a file name. A path separator is refused too:
/// rename never moves an item to another folder.
const INVALID: &[u16] = &[
    b'<' as u16,
    b'>' as u16,
    b':' as u16,
    b'"' as u16,
    b'/' as u16,
    b'\\' as u16,
    b'|' as u16,
    b'?' as u16,
    b'*' as u16,
];

/// Whether `name` can be a file name: the shared rules of `sc_core::filename` (no
/// character Windows refuses, no device name, no trailing dot or space, not `.`/`..`).
pub fn check_name(name: &str) -> std::result::Result<(), sc_core::filename::NameProblem> {
    sc_core::filename::check_name(&name.encode_utf16().collect::<Vec<u16>>())
}

/// Creates the box at `rc` (client coordinates of `parent`) with `text`, selects
/// `sel` (start, end in UTF-16 units) and gives it the focus.
pub fn create(
    parent: HWND,
    rc: RECT,
    text: &str,
    sel: (usize, usize),
    font: HFONT,
    notify: HWND,
    msg: u32,
) -> Result<HWND> {
    let text: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let style =
        WS_CHILD | WS_VISIBLE | WS_BORDER | WS_CLIPSIBLINGS | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
    // SAFETY: parent is a valid window of this thread; EDIT is a system class; text is a
    // NUL-terminated buffer that outlives the call.
    unsafe {
        let hinstance = GetWindowLongPtrW(parent, GWLP_HINSTANCE);
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("EDIT"),
            PCWSTR(text.as_ptr()),
            style,
            rc.left,
            rc.top,
            rc.right - rc.left,
            rc.bottom - rc.top,
            Some(parent),
            None,
            Some(windows::Win32::Foundation::HINSTANCE(hinstance as _)),
            None,
        )?;
        // Above the list views, which are siblings.
        let _ = SetWindowPos(edit, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        SendMessageW(
            edit,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
        // A little room between the border and the text, as in Explorer.
        let margin = 2usize;
        SendMessageW(
            edit,
            EM_SETMARGINS,
            Some(WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize)),
            Some(LPARAM((margin | (margin << 16)) as isize)),
        );
        let _ = SetWindowSubclass(edit, Some(subclass), msg as usize, notify.0 as usize);
        SendMessageW(
            edit,
            EM_SETSEL,
            Some(WPARAM(sel.0)),
            Some(LPARAM(sel.1 as isize)),
        );
        let _ = SetFocus(Some(edit));
        Ok(edit)
    }
}

/// Current text of the box.
pub fn text(edit: HWND) -> String {
    // SAFETY: valid HWND; the buffer is sized from the reported length plus the NUL.
    unsafe {
        let len = GetWindowTextLengthW(edit).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let n = GetWindowTextW(edit, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

/// `id` is the notification message, `refdata` the window to notify.
unsafe extern "system" fn subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    refdata: usize,
) -> LRESULT {
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows, which would end the process (see `crash`).
    crate::crash::guard(LRESULT(0), || unsafe {
        subclass_unguarded(hwnd, msg, wparam, lparam, id, refdata)
    })
}

/// The body of `subclass`, run under its panic guard.
unsafe fn subclass_unguarded(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    refdata: usize,
) -> LRESULT {
    let finish = |accept: bool| {
        // SAFETY: refdata is the owner window, alive while its child exists.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(refdata as _)),
                id as u32,
                WPARAM(usize::from(accept)),
                LPARAM(hwnd.0 as isize),
            );
        }
    };
    // SAFETY: standard subclass procedure on the UI thread.
    unsafe {
        match msg {
            WM_GETDLGCODE => return LRESULT((DLGC_WANTALLKEYS | DLGC_HASSETSEL) as isize),
            WM_KEYDOWN if wparam.0 == VK_RETURN.0 as usize => {
                finish(true);
                return LRESULT(0);
            }
            WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
                finish(false);
                return LRESULT(0);
            }
            // Enter and Esc already handled: no beep from the edit control.
            WM_CHAR if matches!(wparam.0, 0x09 | 0x0D | 0x1B) => return LRESULT(0),
            WM_CHAR if INVALID.contains(&(wparam.0 as u16)) => {
                let _ = MessageBeep(MB_OK);
                return LRESULT(0);
            }
            WM_KILLFOCUS => finish(true),
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(subclass), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}
