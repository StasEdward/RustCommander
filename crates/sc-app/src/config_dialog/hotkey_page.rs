//! The Hotkeys page: the commands with their keys, a field that takes a key as it is pressed,
//! and what gives the key to a command or takes it away. The changes are in the frame's draft
//! until they are applied.

use super::Values;
use super::frame::{colors, draft};
use super::pages::{TOP, field_label, send};
use crate::commands;
use crate::copy_dialog::text_of;
use crate::dialog::{BUTTON, EDIT, LISTBOX, STATIC, TemplateItem, item_hwnd, set_item_text};
use crate::util::scale;
use sc_core::hotkeys::{Chord, Found, Hotkeys, Keymap};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DT_CALCRECT, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE,
    DT_VCENTER, DeleteObject, DrawTextW, FillRect, HGDIOBJ, InvalidateRect, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, EM_SETSEL, EM_UNDO, ODS_SELECTED};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, SetFocus, VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_ESCAPE,
    VK_F4, VK_MENU, VK_RETURN, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

pub(super) const ID_FIND: i32 = 780;
pub(super) const ID_COMMANDS: i32 = 781;
pub(super) const ID_KEY: i32 = 782;
pub(super) const ID_ASSIGN: i32 = 783;
pub(super) const ID_REMOVE: i32 = 784;
pub(super) const ID_DEFAULTS: i32 = 785;
const ID_STATUS: i32 = 786;
const ID_L_FIND: i32 = 787;
const ID_L_KEY: i32 = 788;

/// Height of a row of the list and the room at its ends, in 96-DPI pixels.
const ROW_HEIGHT: i32 = 17;
const ROW_PAD: i32 = 4;

pub(super) fn items() -> Vec<TemplateItem> {
    let field = ES_AUTOHSCROLL as u32 | WS_BORDER.0 | WS_TABSTOP.0;
    let list = (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_HASSTRINGS | LBS_OWNERDRAWFIXED) as u32
        | WS_BORDER.0
        | WS_VSCROLL.0
        | WS_TABSTOP.0;
    let tab = WS_TABSTOP.0;
    vec![
        field_label(TOP, ID_L_FIND),
        (field, [50, TOP, 213, 12], ID_FIND, EDIT),
        (list, [7, 23, 256, 76], ID_COMMANDS, LISTBOX),
        field_label(104, ID_L_KEY),
        (field, [50, 104, 90, 12], ID_KEY, EDIT),
        (tab, [146, 103, 56, 14], ID_ASSIGN, BUTTON),
        (tab, [207, 103, 56, 14], ID_REMOVE, BUTTON),
        (0, [50, 119, 213, 10], ID_STATUS, STATIC),
        (tab, [193, 135, 70, 14], ID_DEFAULTS, BUTTON),
    ]
}

pub(super) fn init(p: HWND) {
    for (id, text) in [
        (ID_L_FIND, "Find:"),
        (ID_L_KEY, "Key:"),
        (ID_ASSIGN, "Assign"),
        (ID_REMOVE, "Remove"),
        (ID_DEFAULTS, "Default keys"),
    ] {
        set_item_text(p, id, text);
    }
    // SAFETY: valid HWNDs of this thread; the subclass has no data and goes with the control.
    unsafe {
        let height = scale(ROW_HEIGHT, GetDpiForWindow(p));
        send(
            item_hwnd(p, ID_COMMANDS),
            LB_SETITEMHEIGHT,
            0,
            height as isize,
        );
        let _ = SetWindowSubclass(item_hwnd(p, ID_KEY), Some(key_field), 1, 0);
    }
}

pub(super) fn load(p: HWND, _: &Values) {
    refill(p); // from the draft, which has the same values
}

pub(super) fn store(p: HWND, v: &mut Values) {
    v.hotkeys = draft(p, |d| d.hotkeys.clone());
}

pub(super) fn message(p: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
    let id = (wparam.0 & 0xFFFF) as i32;
    match msg {
        WM_COMMAND => {
            match (id, (wparam.0 >> 16) as u32) {
                (ID_FIND, EN_CHANGE) => refill(p),
                (ID_COMMANDS, LBN_SELCHANGE) => show_first_key(p),
                (ID_KEY, EN_CHANGE) => refresh(p),
                (ID_ASSIGN, BN_CLICKED) => change(p, Hotkeys::assign),
                (ID_REMOVE, BN_CLICKED) => change(p, Hotkeys::remove),
                (ID_DEFAULTS, BN_CLICKED) => {
                    draft(p, |d| d.hotkeys = Hotkeys::default());
                    refill(p);
                    show_first_key(p);
                }
                _ => return None,
            }
            Some(1)
        }
        WM_DRAWITEM if id == ID_COMMANDS => {
            // SAFETY: for WM_DRAWITEM lparam points to a DRAWITEMSTRUCT for this call.
            draw(p, unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) });
            Some(1)
        }
        _ => None,
    }
}

/// The keys as they are on the page now: of each window, as a command's key may be another
/// command's in another window.
struct Maps {
    panels: Keymap,
    editor: Keymap,
    hex: Keymap,
}

impl Maps {
    fn new(own: &Hotkeys) -> Maps {
        let of = |name: &str| Keymap::new(commands::scope_defaults(name), own);
        Maps {
            panels: of("cm_"),
            editor: of("ed_"),
            hex: of("hx_"),
        }
    }

    /// The map of the window the command belongs to.
    fn of(&self, name: &str) -> &Keymap {
        match name.get(..3) {
            Some("ed_") => &self.editor,
            Some("hx_") => &self.hex,
            _ => &self.panels,
        }
    }

    fn keys_text(&self, name: &str) -> String {
        keys_text(self.of(name), name)
    }
}

fn keymap(p: HWND) -> Maps {
    let own = draft(p, |d| d.hotkeys.clone());
    Maps::new(&own)
}

fn keys_text(map: &Keymap, name: &str) -> String {
    let keys: Vec<String> = map.keys(name).iter().map(Chord::to_string).collect();
    keys.join(", ")
}

/// The commands to list: those with `find` in the label or the keys, in any case.
fn rows(map: &Maps, find: &str) -> Vec<&'static str> {
    let find = find.trim().to_lowercase();
    let has = |text: String| text.to_lowercase().contains(&find);
    let names = commands::all_defaults().iter().map(|d| d.0);
    names
        .filter(|name| has(commands::label(name)) || has(map.keys_text(name)))
        .collect()
}

/// What to say about the key in the field, and whether it can be assigned to the chosen
/// command and removed from it.
fn status(map: &Maps, chosen: &str, chord: Option<Chord>) -> (String, bool, bool) {
    let Some(chord) = chord else {
        return (String::new(), false, false);
    };
    if let Some(why) = chord.refusal() {
        return (why.to_string(), false, false);
    }
    match map.of(chosen).find(chord) {
        Found::Command(owner) if owner == chosen => (String::new(), false, true),
        Found::Command(owner) => (format!("Used by: {}", commands::label(owner)), true, false),
        Found::Freed | Found::None => ("Free".to_string(), true, false),
    }
}

/// The command of the chosen row: its place in the table is the row's data.
fn chosen(p: HWND) -> Option<&'static str> {
    let list = item_hwnd(p, ID_COMMANDS);
    let row = usize::try_from(send(list, LB_GETCURSEL, 0, 0)).ok()?;
    let at = usize::try_from(send(list, LB_GETITEMDATA, row, 0)).ok()?;
    commands::all_defaults().get(at).map(|d| d.0)
}

/// The key in the field.
fn chord_of(p: HWND) -> Option<Chord> {
    Chord::parse(&text_of(item_hwnd(p, ID_KEY)))
}

/// Lists the commands anew. The chosen one stays chosen, and the rows where they are; when it
/// is no longer listed, the first one is chosen.
fn refill(p: HWND) {
    let list = item_hwnd(p, ID_COMMANDS);
    let map = keymap(p);
    let before = chosen(p);
    let top = send(list, LB_GETTOPINDEX, 0, 0);
    let listed = rows(&map, &text_of(item_hwnd(p, ID_FIND)));
    send(list, WM_SETREDRAW, 0, 0);
    send(list, LB_RESETCONTENT, 0, 0);
    for name in &listed {
        let text = format!("{}\t{}", commands::label(name), map.keys_text(name));
        let text: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        let row = send(list, LB_ADDSTRING, 0, text.as_ptr() as isize);
        let at = commands::all_defaults().iter().position(|d| d.0 == *name);
        if let (Ok(row), Some(at)) = (usize::try_from(row), at) {
            send(list, LB_SETITEMDATA, row, at as isize);
        }
    }
    let row = before.and_then(|b| listed.iter().position(|name| *name == b));
    if !listed.is_empty() {
        send(list, LB_SETTOPINDEX, top.max(0) as usize, 0);
        // Scrolls to the row if it is not in sight.
        send(list, LB_SETCURSEL, row.unwrap_or(0), 0);
    }
    send(list, WM_SETREDRAW, 1, 0);
    // SAFETY: valid HWND.
    unsafe {
        let _ = InvalidateRect(Some(list), None, true);
    }
    if row.is_some() {
        refresh(p);
    } else {
        show_first_key(p);
    }
}

/// Puts the first key of the chosen command into the field.
fn show_first_key(p: HWND) {
    let map = keymap(p);
    let first = chosen(p).and_then(|name| map.of(name).keys(name).first().copied());
    let text = first.map(|k| k.to_string()).unwrap_or_default();
    set_item_text(p, ID_KEY, &text);
    refresh(p);
}

/// The line under the field and the buttons, for the chosen command and the key.
fn refresh(p: HWND) {
    let (text, assign, remove) = match chosen(p) {
        Some(name) => status(&keymap(p), name, chord_of(p)),
        None => (String::new(), false, false),
    };
    set_item_text(p, ID_STATUS, &text);
    for (id, on) in [(ID_ASSIGN, assign), (ID_REMOVE, remove)] {
        let button = item_hwnd(p, id);
        // SAFETY: valid HWNDs. A disabled button must not keep the focus: the keyboard
        // would be dead.
        unsafe {
            if !on && GetFocus() == button {
                let _ = SetFocus(Some(item_hwnd(p, ID_KEY)));
            }
            let _ = EnableWindow(button, on);
        }
    }
}

/// Gives the key in the field to the chosen command, or takes it away.
fn change(p: HWND, how: fn(&mut Hotkeys, &sc_core::hotkeys::Defaults, &str, Chord)) {
    if let (Some(name), Some(chord)) = (chosen(p), chord_of(p)) {
        draft(p, |d| {
            how(&mut d.hotkeys, commands::scope_defaults(name), name, chord)
        });
        refill(p);
    }
}

/// Paints a row: the command on the left, its keys on the right. Windows would paint the
/// chosen one white on white in the dark theme.
fn draw(p: HWND, d: &DRAWITEMSTRUCT) {
    let colors = colors(p);
    let (bg, fg) = if d.itemState.0 & ODS_SELECTED.0 != 0 {
        (colors.sel_bg, colors.sel_text)
    } else {
        (colors.edit_bg, colors.text)
    };
    let len = send(d.hwndItem, LB_GETTEXTLEN, d.itemID as usize, 0);
    let mut text = vec![0u16; usize::try_from(len).unwrap_or(0) + 1];
    if len > 0 {
        let to = text.as_mut_ptr() as isize;
        send(d.hwndItem, LB_GETTEXT, d.itemID as usize, to);
    }
    text.pop(); // the NUL
    let tab = text.iter().position(|&c| c == 9).unwrap_or(text.len());
    let (label, keys) = text.split_at_mut(tab);
    let keys = keys.get_mut(1..).unwrap_or_default();
    let mut rc = d.rcItem;
    let flags = DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX;
    // SAFETY: the DC is the list box's for this message; the brush is deleted here.
    unsafe {
        let back = CreateSolidBrush(bg);
        FillRect(d.hDC, &rc, back);
        let _ = DeleteObject(HGDIOBJ(back.0));
        SetBkMode(d.hDC, TRANSPARENT);
        SetTextColor(d.hDC, fg);
        let pad = scale(ROW_PAD, GetDpiForWindow(p));
        rc.left += pad;
        rc.right -= pad;
        if !keys.is_empty() {
            let mut need = rc;
            DrawTextW(d.hDC, keys, &mut need, flags | DT_CALCRECT);
            DrawTextW(d.hDC, keys, &mut rc, flags | DT_RIGHT);
            rc.right -= need.right - need.left + pad;
        }
        if !label.is_empty() {
            DrawTextW(d.hDC, label, &mut rc, flags | DT_LEFT | DT_END_ELLIPSIS);
        }
    }
}

/// Whether the field takes the key; the others work the dialog.
fn takes(chord: Chord) -> bool {
    let vk = VIRTUAL_KEY(chord.vk);
    let plain = !chord.ctrl && !chord.alt;
    let dialogs = plain && matches!(vk, VK_RETURN | VK_ESCAPE | VK_TAB);
    !dialogs && !(chord.alt && vk == VK_F4)
}

/// The key that goes down in a message, with the modifiers held.
fn pressed(msg: u32, wparam: WPARAM, lparam: LPARAM) -> Chord {
    // SAFETY: no preconditions.
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(k.0)) } < 0;
    Chord {
        ctrl: down(VK_CONTROL),
        // As in the panels: F10 comes as WM_SYSKEYDOWN without Alt, bit 29 is the message's own.
        alt: down(VK_MENU) || (msg == WM_SYSKEYDOWN && (lparam.0 >> 29) & 1 == 1),
        shift: down(VK_SHIFT),
        vk: wparam.0 as u16,
    }
}

/// The Key field: it shows the key that is pressed instead of typing.
unsafe extern "system" fn key_field(
    edit: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows, which would end the process (see `crash`).
    crate::crash::guard(LRESULT(0), || unsafe {
        key_field_unguarded(edit, msg, wparam, lparam, id)
    })
}

/// The body of `key_field`, run under its panic guard.
unsafe fn key_field_unguarded(
    edit: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
) -> LRESULT {
    // SAFETY: standard subclass procedure on the UI thread; for WM_GETDLGCODE lparam is null
    // or points to the message the dialog asks about, valid for this call.
    unsafe {
        match msg {
            WM_GETDLGCODE => {
                let own = DefSubclassProc(edit, msg, wparam, lparam);
                let asked = (lparam.0 as *const MSG).as_ref();
                let mine = asked.is_some_and(|m| {
                    !matches!(m.message, WM_KEYDOWN | WM_SYSKEYDOWN)
                        || takes(pressed(m.message, m.wParam, m.lParam))
                });
                let all = if mine { DLGC_WANTALLKEYS as isize } else { 0 };
                return LRESULT(own.0 | all);
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let chord = pressed(msg, wparam, lparam);
                if takes(chord) {
                    let backspace = !chord.ctrl && !chord.alt && !chord.shift;
                    let text = chord.to_string();
                    if backspace && chord.vk == VK_BACK.0 {
                        show(edit, "");
                    } else if Chord::parse(&text).is_some() {
                        show(edit, &text);
                    } // else a modifier on its own, or a key without a name
                    return LRESULT(0);
                }
            }
            // Alt let go after a key would put the focus into the window's menu.
            WM_SYSKEYUP if VIRTUAL_KEY(wparam.0 as u16) == VK_MENU => return LRESULT(0),
            // Nothing else changes the text.
            WM_CHAR | WM_SYSCHAR | WM_PASTE | WM_CUT | WM_CLEAR | WM_UNDO | EM_UNDO => {
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(edit, Some(key_field), id);
            }
            _ => {}
        }
        DefSubclassProc(edit, msg, wparam, lparam)
    }
}

/// The text of the field, with the caret after it.
fn show(edit: HWND, text: &str) {
    let text: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    send(edit, WM_SETTEXT, 0, text.as_ptr() as isize);
    send(edit, EM_SETSEL, text.len() - 1, text.len() as isize - 1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_core::hotkeys::Hotkeys;

    fn map() -> Maps {
        Maps::new(&Hotkeys::default())
    }

    fn chord(text: &str) -> Chord {
        Chord::parse(text).unwrap()
    }

    #[test]
    fn the_filter_looks_at_names_and_keys() {
        let map = map();
        assert!(rows(&map, "PACK").contains(&"cm_PackFiles"));
        assert_eq!(rows(&map, "alt+f5"), ["cm_PackFiles"]);
        let all: Vec<&str> = commands::all_defaults().iter().map(|d| d.0).collect();
        assert_eq!(rows(&map, ""), all);
        assert!(rows(&map, "no such command").is_empty());
    }

    #[test]
    fn the_line_says_what_the_key_is() {
        let map = map();
        let of = |key: &str| {
            let (text, assign, remove) = status(&map, "cm_PackFiles", Chord::parse(key));
            (text, assign, remove)
        };
        assert_eq!(of("F5"), ("Used by: Copy".to_string(), true, false));
        assert_eq!(of("F9"), ("Free".to_string(), true, false));
        assert_eq!(of("Alt+F5"), (String::new(), false, true));
        assert_eq!(of("Alt+F4"), ("Used by Windows".to_string(), false, false));
        assert_eq!(of(""), (String::new(), false, false));
    }

    #[test]
    fn the_field_leaves_the_dialog_its_keys() {
        for key in ["Enter", "Esc", "Tab", "Shift+Tab", "Alt+F4"] {
            assert!(!takes(chord(key)), "{key}");
        }
        for key in ["Ctrl+Enter", "Ctrl+Tab", "Backspace", "F10", "Alt+F5"] {
            assert!(takes(chord(key)), "{key}");
        }
    }
}
