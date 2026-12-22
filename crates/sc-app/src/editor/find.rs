//! Find and replace of the editor: the options, the search itself (next, previous, replace,
//! replace all, count) and the dialog that asks for them. The dialog is not modal: it stays
//! on the window while the text is edited, like in the editors that people know.

use super::*;
use crate::dialog::{BUTTON, EDIT, STATIC, TemplateItem, item_hwnd, set_item_text};
use windows::Win32::Graphics::Gdi::{HBRUSH, HDC, SetBkColor};
use windows::Win32::UI::Controls::{
    BST_CHECKED, BST_UNCHECKED, CheckDlgButton, IsDlgButtonChecked,
};

const SCFIND_WHOLEWORD: usize = 0x2;
const SCFIND_MATCHCASE: usize = 0x4;
const SCFIND_REGEXP: usize = 0x0020_0000;
const SCFIND_POSIX: usize = 0x0040_0000;

/// What a search is asked to match.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct FindOptions {
    pub case: bool,
    pub word: bool,
    pub regex: bool,
    /// Go on from the other end when the end is reached.
    pub wrap: bool,
}

impl Default for FindOptions {
    fn default() -> Self {
        Self {
            case: false,
            word: false,
            regex: false,
            wrap: true,
        }
    }
}

impl FindOptions {
    /// The flags of `SCI_SETSEARCHFLAGS`. A regular expression has its groups in plain
    /// parentheses (`(a|b)`, `\1`) as in the editors that people know.
    pub fn flags(self) -> usize {
        let mut f = 0;
        if self.case {
            f |= SCFIND_MATCHCASE;
        }
        if self.word {
            f |= SCFIND_WHOLEWORD;
        }
        if self.regex {
            f |= SCFIND_REGEXP | SCFIND_POSIX;
        }
        f
    }
}

impl Editor {
    /// Searches for `search` once in `from..to` (backwards when `to` is before `from`):
    /// where it is, and how long.
    fn search_in(&self, from: isize, to: isize) -> Option<(isize, isize)> {
        let text = self.search.borrow();
        self.send(msg::SCI_SETTARGETSTART, from as usize, 0);
        self.send(msg::SCI_SETTARGETEND, to as usize, 0);
        let at = self.send(msg::SCI_SEARCHINTARGET, text.len(), text.as_ptr() as isize);
        (at >= 0).then(|| (at, self.send(msg::SCI_GETTARGETEND, 0, 0)))
    }

    /// Finds the text again from the caret, round the end of the file when that is on.
    /// True: found.
    pub(super) fn find(&self, forward: bool) -> bool {
        if self.search.borrow().is_empty() {
            self.open_find(false);
            return false;
        }
        let o = self.opts.get();
        let (sel_start, sel_end) = (
            self.send(msg::SCI_GETSELECTIONSTART, 0, 0),
            self.send(msg::SCI_GETSELECTIONEND, 0, 0),
        );
        let len = self.length();
        self.send(msg::SCI_SETSEARCHFLAGS, o.flags(), 0);
        let (first, second) = if forward {
            ((sel_end, len), (0, sel_start.max(sel_end)))
        } else {
            ((sel_start, 0), (len, sel_end))
        };
        let (found, wrapped) = match self.search_in(first.0, first.1) {
            Some(f) => (Some(f), false),
            None if o.wrap => (self.search_in(second.0, second.1), true),
            None => (None, false),
        };
        match found {
            Some((at, end)) => {
                self.send(msg::SCI_SETSEL, at as usize, end);
                self.send(msg::SCI_SCROLLCARET, 0, 0);
                self.set_note(if wrapped { "Wrapped around" } else { "" });
                true
            }
            None => {
                let text = self.search.borrow().clone();
                self.set_note(&format!("Not found: {text}"));
                false
            }
        }
    }

    /// Puts `with` in place of the target (the groups of a regular expression in it).
    fn replace_target(&self, with: &str, regex: bool) {
        let m = if regex {
            msg::SCI_REPLACETARGETRE
        } else {
            msg::SCI_REPLACETARGET
        };
        self.send(m, with.len(), with.as_ptr() as isize);
    }

    /// Replace: the selection when it is a match, then the next match.
    pub(super) fn replace_one(&self) -> bool {
        if self.read_only || self.search.borrow().is_empty() {
            return false;
        }
        let o = self.opts.get();
        let with = self.replace.borrow().clone();
        let (a, b) = (
            self.send(msg::SCI_GETSELECTIONSTART, 0, 0),
            self.send(msg::SCI_GETSELECTIONEND, 0, 0),
        );
        self.send(msg::SCI_SETSEARCHFLAGS, o.flags(), 0);
        if a != b && self.search_in(a, b) == Some((a, b)) {
            self.replace_target(&with, o.regex);
            let end = self.send(msg::SCI_GETTARGETEND, 0, 0);
            self.send(msg::SCI_SETSEL, end as usize, end);
        }
        self.find(true)
    }

    /// Replaces every match; says how many.
    pub(super) fn replace_all(&self) -> usize {
        if self.read_only || self.search.borrow().is_empty() {
            return 0;
        }
        let o = self.opts.get();
        let with = self.replace.borrow().clone();
        self.send(msg::SCI_SETSEARCHFLAGS, o.flags(), 0);
        self.send(msg::SCI_BEGINUNDOACTION, 0, 0);
        let (mut at, mut count) = (0isize, 0usize);
        while at <= self.length() {
            let Some((found, end)) = self.search_in(at, self.length()) else {
                break;
            };
            self.replace_target(&with, o.regex);
            count += 1;
            let new_end = self.send(msg::SCI_GETTARGETEND, 0, 0);
            at = if end == found {
                // An empty match (`^`, `x*`) cannot move on by itself.
                if new_end >= self.length() {
                    break;
                }
                self.send(msg::SCI_POSITIONAFTER, new_end as usize, 0)
            } else {
                new_end
            };
        }
        self.send(msg::SCI_ENDUNDOACTION, 0, 0);
        count
    }

    /// How many matches there are in the whole text.
    pub(super) fn count_matches(&self) -> usize {
        if self.search.borrow().is_empty() {
            return 0;
        }
        self.send(msg::SCI_SETSEARCHFLAGS, self.opts.get().flags(), 0);
        let (mut at, mut count) = (0isize, 0usize);
        while at <= self.length() {
            let Some((found, end)) = self.search_in(at, self.length()) else {
                break;
            };
            count += 1;
            at = if end == found {
                self.send(msg::SCI_POSITIONAFTER, end as usize, 0)
            } else {
                end
            };
            if end == found && end >= self.length() {
                break;
            }
        }
        count
    }

    /// "Replace all" and "Count" as the status line says them.
    pub(super) fn replace_all_note(&self) {
        let n = self.replace_all();
        self.set_note(&match n {
            0 => format!("Not found: {}", self.search.borrow()),
            1 => "1 replaced".to_string(),
            n => format!("{n} replaced"),
        });
    }

    pub(super) fn count_note(&self) {
        let n = self.count_matches();
        self.set_note(&match n {
            0 => format!("Not found: {}", self.search.borrow()),
            1 => "1 match".to_string(),
            n => format!("{n} matches"),
        });
    }

    // ----- the dialog --------------------------------------------------------------------

    /// Shows the dialog (or brings it forward), with the selected text to find; `replace`
    /// puts the cursor in the replacement.
    pub(super) fn open_find(&self, replace: bool) {
        let initial = {
            let sel = self.selected_text();
            if sel.is_empty() {
                self.search.borrow().clone()
            } else {
                sel
            }
        };
        *self.search.borrow_mut() = initial.clone();
        let existing = self.find_dlg.get();
        // SAFETY: valid HWNDs of this thread; the template and the state outlive the calls
        // (the state is taken over by the dialog and freed in WM_NCDESTROY).
        unsafe {
            let dlg = if existing.is_invalid() || !IsWindow(Some(existing)).as_bool() {
                let owner = self.window();
                let template = dialog::template("Find and replace", (300, 112), &ITEMS);
                let state = Box::into_raw(Box::new(FindDlg {
                    editor: owner,
                    bg: CreateSolidBrush(self.dialog.bg),
                    edit_bg: CreateSolidBrush(self.dialog.edit_bg),
                }));
                let hinstance = GetModuleHandleW(None).unwrap_or_default();
                match CreateDialogIndirectParamW(
                    Some(hinstance.into()),
                    template.as_ptr() as *const DLGTEMPLATE,
                    Some(owner),
                    Some(find_proc),
                    LPARAM(state as isize),
                ) {
                    Ok(h) => h,
                    Err(_) => {
                        drop(Box::from_raw(state));
                        return;
                    }
                }
            } else {
                existing
            };
            self.find_dlg.set(dlg);
            set_item_text(dlg, ID_WHAT, &initial);
            set_item_text(dlg, ID_WITH, &self.replace.borrow());
            let _ = ShowWindow(dlg, SW_SHOW);
            let _ = SetForegroundWindow(dlg);
            let field = item_hwnd(
                dlg,
                if replace && !self.read_only {
                    ID_WITH
                } else {
                    ID_WHAT
                },
            );
            let _ = SetFocus(Some(field));
            let _ = SendMessageW(field, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    }
}

const ID_WHAT: i32 = 100;
const ID_WITH: i32 = 101;
const ID_L_WHAT: i32 = 102;
const ID_L_WITH: i32 = 103;
const ID_CASE: i32 = 110;
const ID_WORD: i32 = 111;
const ID_REGEX: i32 = 112;
const ID_WRAP: i32 = 113;
const ID_PREV: i32 = 121;
const ID_REPLACE: i32 = 122;
const ID_ALL: i32 = 123;
const ID_COUNT: i32 = 124;
const ID_STATUS: i32 = 130;

const BS_PUSH: u32 = 0;
const BS_DEFAULT: u32 = 1;
const BS_CHECK: u32 = 3;

const ITEMS: [TemplateItem; 15] = [
    (0, [7, 9, 48, 10], ID_L_WHAT, STATIC),
    (
        (ES_AUTOHSCROLL as u32) | WS_BORDER.0 | WS_TABSTOP.0,
        [58, 7, 157, 14],
        ID_WHAT,
        EDIT,
    ),
    (0, [7, 27, 48, 10], ID_L_WITH, STATIC),
    (
        (ES_AUTOHSCROLL as u32) | WS_BORDER.0 | WS_TABSTOP.0,
        [58, 25, 157, 14],
        ID_WITH,
        EDIT,
    ),
    (BS_CHECK | WS_TABSTOP.0, [58, 46, 76, 10], ID_CASE, BUTTON),
    (BS_CHECK | WS_TABSTOP.0, [58, 58, 76, 10], ID_WORD, BUTTON),
    (BS_CHECK | WS_TABSTOP.0, [138, 46, 80, 10], ID_REGEX, BUTTON),
    (BS_CHECK | WS_TABSTOP.0, [138, 58, 80, 10], ID_WRAP, BUTTON),
    (BS_DEFAULT | WS_TABSTOP.0, [224, 7, 70, 14], 1, BUTTON),
    (BS_PUSH | WS_TABSTOP.0, [224, 24, 70, 14], ID_PREV, BUTTON),
    (
        BS_PUSH | WS_TABSTOP.0,
        [224, 41, 70, 14],
        ID_REPLACE,
        BUTTON,
    ),
    (BS_PUSH | WS_TABSTOP.0, [224, 58, 70, 14], ID_ALL, BUTTON),
    (BS_PUSH | WS_TABSTOP.0, [224, 75, 70, 14], ID_COUNT, BUTTON),
    (BS_PUSH | WS_TABSTOP.0, [224, 92, 70, 14], 2, BUTTON),
    (0, [7, 82, 210, 22], ID_STATUS, STATIC),
];

struct FindDlg {
    editor: HWND,
    bg: HBRUSH,
    edit_bg: HBRUSH,
}

thread_local! {
    /// The open find dialogs, for the message loop (`is_dialog_message`).
    static DIALOGS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

/// Lets the find dialogs handle Tab, Enter and Esc. Call from the message loop.
pub fn is_dialog_message(msg: &MSG) -> bool {
    let list = DIALOGS.with(|d| d.borrow().clone());
    list.into_iter().any(|h| {
        // SAFETY: a live dialog of this thread (removed in WM_DESTROY); msg is valid.
        unsafe { IsDialogMessageW(HWND(h as _), msg).as_bool() }
    })
}

fn text_of(dlg: HWND, id: i32) -> String {
    let edit = item_hwnd(dlg, id);
    // SAFETY: valid HWND; the buffer is as long as the text asked for.
    unsafe {
        let len = GetWindowTextLengthW(edit).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let n = GetWindowTextW(edit, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

fn checked(dlg: HWND, id: i32) -> bool {
    // SAFETY: valid dialog HWND.
    unsafe { IsDlgButtonChecked(dlg, id) == BST_CHECKED.0 }
}

unsafe extern "system" fn find_proc(dlg: HWND, m: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    // SAFETY: the arguments go on as Windows gave them; the guard keeps a panic from
    // unwinding into Windows (see `crash`).
    crate::crash::guard(0, || unsafe { find_proc_unguarded(dlg, m, wparam, lparam) })
}

unsafe fn find_proc_unguarded(dlg: HWND, m: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    // SAFETY: GWLP_USERDATA holds the FindDlg set in WM_INITDIALOG, valid until
    // WM_NCDESTROY; UI thread only.
    unsafe {
        if m == WM_INITDIALOG {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, lparam.0);
            let st = &*(lparam.0 as *const FindDlg);
            DIALOGS.with(|d| d.borrow_mut().push(dlg.0 as isize));
            let Some(ed) = state(st.editor) else {
                return 0;
            };
            for (id, text) in [
                (ID_L_WHAT, "Find what:"),
                (ID_L_WITH, "Replace with:"),
                (ID_CASE, "Match case"),
                (ID_WORD, "Whole word"),
                (ID_REGEX, "Regular expression"),
                (ID_WRAP, "Wrap around"),
                (1, "Find Next"),
                (ID_PREV, "Find Previous"),
                (ID_REPLACE, "Replace"),
                (ID_ALL, "Replace All"),
                (ID_COUNT, "Count"),
                (2, "Close"),
            ] {
                set_item_text(dlg, id, text);
            }
            let o = ed.opts.get();
            for (id, on) in [
                (ID_CASE, o.case),
                (ID_WORD, o.word),
                (ID_REGEX, o.regex),
                (ID_WRAP, o.wrap),
            ] {
                let _ = CheckDlgButton(dlg, id, if on { BST_CHECKED } else { BST_UNCHECKED });
            }
            if ed.read_only {
                for id in [ID_WITH, ID_REPLACE, ID_ALL] {
                    let _ = EnableWindow(item_hwnd(dlg, id), false);
                }
            }
            let dark = ed.dialog.dark && ed.dark.undoc_active();
            for id in [
                1, 2, ID_PREV, ID_REPLACE, ID_ALL, ID_COUNT, ID_CASE, ID_WORD, ID_REGEX, ID_WRAP,
            ] {
                let h = item_hwnd(dlg, id);
                ed.dark.allow_dark_for_window(h, dark);
                if dark {
                    let _ = SetWindowTheme(h, w!("DarkMode_Explorer"), PCWSTR::null());
                }
            }
            if dark {
                for id in [ID_WHAT, ID_WITH] {
                    let h = item_hwnd(dlg, id);
                    ed.dark.allow_dark_for_window(h, true);
                    let _ = SetWindowTheme(h, w!("DarkMode_CFD"), PCWSTR::null());
                }
            }
            ed.dark.apply_to_window(dlg, ed.dialog.dark);
            // At the top right of the window, out of the way of the text.
            let (mut er, mut dr) = (RECT::default(), RECT::default());
            let _ = GetWindowRect(st.editor, &mut er);
            let _ = GetWindowRect(dlg, &mut dr);
            let dpi = GetDpiForWindow(dlg);
            let x = (er.right - (dr.right - dr.left) - scale(28, dpi)).max(er.left);
            let y = er.top + scale(64, dpi);
            let _ = SetWindowPos(
                dlg,
                None,
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            return 0;
        }
        let ptr = GetWindowLongPtrW(dlg, GWLP_USERDATA) as *const FindDlg;
        let Some(st) = ptr.as_ref() else {
            return 0;
        };
        match m {
            WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                let Some(ed) = state(st.editor) else {
                    return 0;
                };
                let hdc = HDC(wparam.0 as _);
                SetTextColor(hdc, ed.dialog.text);
                SetBkColor(hdc, ed.dialog.bg);
                st.bg.0 as isize
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                let Some(ed) = state(st.editor) else {
                    return 0;
                };
                let hdc = HDC(wparam.0 as _);
                SetTextColor(hdc, ed.dialog.text);
                SetBkColor(hdc, ed.dialog.edit_bg);
                st.edit_bg.0 as isize
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                let Some(ed) = state(st.editor) else {
                    return 0;
                };
                if id == 2 {
                    let _ = DestroyWindow(dlg);
                    let _ = SetFocus(Some(ed.sci.get()));
                    return 1;
                }
                if !matches!(id, 1 | ID_PREV | ID_REPLACE | ID_ALL | ID_COUNT) {
                    return 0;
                }
                *ed.search.borrow_mut() = text_of(dlg, ID_WHAT);
                *ed.replace.borrow_mut() = text_of(dlg, ID_WITH);
                ed.opts.set(FindOptions {
                    case: checked(dlg, ID_CASE),
                    word: checked(dlg, ID_WORD),
                    regex: checked(dlg, ID_REGEX),
                    wrap: checked(dlg, ID_WRAP),
                });
                if ed.search.borrow().is_empty() {
                    set_item_text(dlg, ID_STATUS, "Type what to find.");
                    return 1;
                }
                ed.set_note("");
                match id {
                    1 => {
                        ed.find(true);
                    }
                    ID_PREV => {
                        ed.find(false);
                    }
                    ID_REPLACE => {
                        ed.replace_one();
                    }
                    ID_ALL => ed.replace_all_note(),
                    _ => ed.count_note(),
                }
                let note = ed.note.borrow().clone();
                set_item_text(dlg, ID_STATUS, &note);
                1
            }
            WM_DESTROY => {
                DIALOGS.with(|d| d.borrow_mut().retain(|h| *h != dlg.0 as isize));
                if let Some(ed) = state(st.editor)
                    && ed.find_dlg.get() == dlg
                {
                    ed.find_dlg.set(HWND::default());
                }
                0
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(dlg, GWLP_USERDATA, 0);
                let st = Box::from_raw(ptr as *mut FindDlg);
                let _ = DeleteObject(HGDIOBJ(st.bg.0));
                let _ = DeleteObject(HGDIOBJ(st.edit_bg.0));
                0
            }
            _ => 0,
        }
    }
}
