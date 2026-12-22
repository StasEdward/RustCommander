//! Help > Hotkeys: a table of the keys as they are now, those the user chose included, and
//! of the ones that are fixed. Esc closes it.

use crate::commands;
use crate::darkmode::DarkMode;
use crate::dialog::{BUTTON, TemplateItem, item_hwnd, set_item_text, template_of};
use crate::listview::{self, Column};
use crate::theme::Theme;
use crate::util::copy_str;
use sc_core::hotkeys::{Chord, Found, Keymap};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HDC;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const ID_LIST: usize = 700;
/// Client size and the places of the list and the button, in dialog units.
const SIZE: (i16, i16) = (330, 280);
const LIST: [i32; 4] = [7, 7, 316, 246];
const CLOSE: [i16; 4] = [269, 259, 54, 14];

const COLUMNS: [Column; 3] = [
    ("Area", 110, false),
    ("Action", 0, false),
    ("Keys", 210, false),
];

/// An area: its title, the first of its commands (they go on to the next area in the order
/// of the table of commands) and its fixed keys.
type Area = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);

const AREAS: [Area; 8] = [
    ("Files", "cm_List", &[]),
    (
        "Marking",
        "cm_SpreadSelection",
        &[
            ("Mark / Unmark", "Space"),
            ("Mark / Unmark and Move Down", "Insert"),
            ("Mark While Moving", "Shift+Up, Shift+Down"),
        ],
    ),
    (
        "Navigation",
        "cm_SearchFor",
        &[
            ("Other Panel", "Tab"),
            ("Open Folder or File", "Enter"),
            ("Parent Folder (empty command line)", "Backspace"),
            ("Quick Search by Name", "Ctrl+Alt+letters"),
        ],
    ),
    ("Tabs", "cm_OpenNewTab", &[]),
    (
        "Command line",
        "cm_ExecuteDOS",
        &[
            ("Run", "Enter"),
            ("Run in a Console That Stays Open", "Shift+Enter"),
            ("Clear, or Cancel Loading", "Esc"),
        ],
    ),
    ("Panels", "cm_Exchange", &[]),
    ("View", "cm_SrcByName", &[]),
    ("Program", "cm_Config", &[]),
];

/// Windows of their own, with keys that are all fixed.
const WINDOWS: [(&str, &[(&str, &str)]); 2] = [
    (
        "In a console",
        &[
            ("Next / Previous Tab", "Ctrl+Tab, Ctrl+Shift+Tab"),
            ("Other Panel", "Ctrl+`"),
            ("Close the Console", "Ctrl+Shift+W"),
            ("Copy the Selected Text", "Ctrl+Shift+C, Ctrl+Insert"),
            ("Paste", "Ctrl+Shift+V, Shift+Insert"),
            ("Scroll Through the History", "Shift+PgUp, Shift+PgDn"),
            ("Start an Ended Program Again", "Enter"),
        ],
    ),
    (
        "In the viewer",
        &[
            ("Text / Hex", "Tab, H"),
            ("Markdown Rendered / Raw", "M"),
            ("Select", "Shift+arrows, PgUp, PgDn, Home, End"),
            ("Select All", "Ctrl+A"),
            ("Copy the Selected Text", "Ctrl+C, Ctrl+Insert"),
            ("Close", "Esc, F3"),
        ],
    ),
];

#[derive(Debug, PartialEq, Eq)]
struct Row {
    /// On the first row of its area only.
    area: &'static str,
    action: String,
    keys: String,
}

/// The table for the keys in `map`. Commands without a key are not in it.
fn rows(map: &Keymap) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    let mut put = |area: &'static str, lines: Vec<(String, String)>| {
        for (at, (action, keys)) in lines.into_iter().enumerate() {
            let area = if at == 0 { area } else { "" };
            out.push(Row { area, action, keys });
        }
    };
    let fixed = |keys: &[(&str, &str)]| -> Vec<(String, String)> {
        let own = keys.iter();
        own.map(|k| (k.0.to_string(), k.1.to_string())).collect()
    };
    let names: Vec<&str> = commands::defaults().iter().map(|d| d.0).collect();
    let start = |area: usize| {
        let first = AREAS.get(area).map(|a| a.1);
        let at = names.iter().position(|n| Some(*n) == first);
        at.unwrap_or(names.len()) // every one is there: tested
    };
    for (at, (title, _, own)) in AREAS.iter().enumerate() {
        let mut lines = Vec::new();
        for name in &names[start(at)..start(at + 1)] {
            let mut keys: Vec<String> = map.keys(name).iter().map(Chord::to_string).collect();
            if *name == "cm_Exit" {
                keys.push("Alt+F4".into()); // Windows' own
            }
            if !keys.is_empty() {
                lines.push((commands::label(name), keys.join(", ")));
            }
        }
        lines.extend(fixed(own));
        if at + 1 == AREAS.len() {
            lines.push(("Menu Bar".into(), menu_keys(map).into()));
        }
        put(title, lines);
    }
    for (title, own) in WINDOWS {
        put(title, fixed(own));
    }
    out
}

/// F10 is Windows' key for the menu bar until a command gets it.
fn menu_keys(map: &Keymap) -> &'static str {
    match Chord::parse("F10").map(|key| map.find(key)) {
        Some(Found::Command(_)) => "Alt",
        _ => "F10, Alt",
    }
}

struct State<'a> {
    dark: &'a DarkMode,
    theme: &'a Theme,
    rows: Vec<Row>,
}

/// Shows the window over `owner`; returns when it is closed.
pub fn show(owner: HWND, dark: &DarkMode, theme: &Theme, map: &Keymap) {
    let state = State {
        dark,
        theme,
        rows: rows(map),
    };
    let tab = WS_TABSTOP.0;
    let close: TemplateItem = (BS_DEFPUSHBUTTON as u32 | tab, CLOSE, IDCANCEL.0, BUTTON);
    let style = (WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN).0
        | (DS_SETFONT | DS_CENTER | DS_MODALFRAME) as u32;
    let template = template_of(style, "Hotkeys", SIZE, &[close]);
    // SAFETY: a valid DWORD-aligned template; `state` outlives the modal loop, which runs
    // on this thread only.
    unsafe {
        DialogBoxIndirectParamW(
            None,
            template.as_ptr() as *const DLGTEMPLATE,
            Some(owner),
            Some(dlg_proc),
            LPARAM(&raw const state as isize),
        );
    }
}

unsafe extern "system" fn dlg_proc(dlg: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows, which would end the process (see `crash`).
    crate::crash::guard(0, || unsafe {
        dlg_proc_unguarded(dlg, msg, wparam, lparam)
    })
}

/// The body of `dlg_proc`, run under its panic guard.
unsafe fn dlg_proc_unguarded(dlg: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    // SAFETY: GWLP_USERDATA holds the State pointer set in WM_INITDIALOG; the State lives on
    // the stack of `show` for the whole modal loop, on this thread, and is only read.
    let st = unsafe {
        if msg == WM_INITDIALOG {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, lparam.0);
        }
        match (GetWindowLongPtrW(dlg, GWLP_USERDATA) as *const State).as_ref() {
            Some(st) => st,
            None => return 0,
        }
    };
    match msg {
        WM_INITDIALOG => {
            init_dialog(dlg, st);
            0 // focus set ourselves
        }
        WM_CTLCOLORDLG | WM_CTLCOLORBTN => {
            // SAFETY: the DC of a control about to be painted.
            unsafe {
                windows::Win32::Graphics::Gdi::SetBkColor(
                    HDC(wparam.0 as _),
                    st.theme.palette.status_bg,
                );
            }
            st.theme.brushes.status_bg.0 as isize
        }
        // The button, Enter, Esc and the × of the caption.
        WM_COMMAND if (wparam.0 & 0xFFFF) as i32 == IDCANCEL.0 => {
            // SAFETY: valid dialog HWND.
            unsafe {
                let _ = EndDialog(dlg, 0);
            }
            1
        }
        WM_NOTIFY => {
            // SAFETY: the lparam of WM_NOTIFY is an NMHDR, and of this code an NMLVDISPINFOW,
            // valid for the call.
            unsafe {
                let hdr = &*(lparam.0 as *const NMHDR);
                if hdr.idFrom == ID_LIST && hdr.code == LVN_GETDISPINFOW {
                    fill(st, &mut (*(lparam.0 as *mut NMLVDISPINFOW)).item);
                }
            }
            0
        }
        _ => 0,
    }
}

fn fill(st: &State, item: &mut LVITEMW) {
    let row = usize::try_from(item.iItem).ok();
    if let Some(row) = row.and_then(|i| st.rows.get(i))
        && item.mask.contains(LVIF_TEXT)
    {
        match item.iSubItem {
            0 => copy_str(item, row.area),
            1 => copy_str(item, &row.action),
            _ => copy_str(item, &row.keys),
        }
    }
}

fn init_dialog(dlg: HWND, st: &State) {
    set_item_text(dlg, IDCANCEL.0, "Close");
    let close = item_hwnd(dlg, IDCANCEL.0);
    let use_dark = st.theme.is_dark && st.dark.undoc_active();
    crate::copy_dialog::theme_control(st.dark, close, use_dark, w!("DarkMode_Explorer"));
    st.dark.apply_to_window(dlg, st.theme.is_dark);
    crate::util::center_on_owner(dlg);
    // SAFETY: no preconditions.
    let hinstance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
    let Ok(list) = listview::create_with(dlg, ID_LIST, hinstance.into(), st.theme, &COLUMNS) else {
        return;
    };
    listview::apply_theme(list, st.theme, st.dark);
    let [x, y, w, h] = LIST;
    let mut rc = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    // SAFETY: valid HWNDs of this dialog; the subclass goes with the list, before the State
    // does. The list takes the dialog's font, which follows its own DPI, and comes before
    // the button for Tab.
    unsafe {
        let font = SendMessageW(dlg, WM_GETFONT, None, None);
        SendMessageW(list, WM_SETFONT, Some(WPARAM(font.0 as usize)), None);
        let _ = SetWindowSubclass(list, Some(list_proc), 1, st as *const State as usize);
        let _ = MapDialogRect(dlg, &mut rc);
        let _ = SetWindowPos(
            list,
            Some(HWND_TOP),
            rc.left,
            rc.top,
            rc.right - rc.left,
            rc.bottom - rc.top,
            SWP_NOACTIVATE,
        );
    }
    listview::set_count(list, st.rows.len(), false);
    // After the rows: the scroll bar they bring takes room from the columns.
    listview::fit_columns_with(list, st.theme.dpi, &COLUMNS);
    listview::set_cursor(list, 0);
    // SAFETY: valid HWND.
    unsafe {
        let _ = SetFocus(Some(list));
    }
}

/// The list's own window procedure sees what its header asks; the dialog does not.
unsafe extern "system" fn list_proc(
    list: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    state: usize,
) -> LRESULT {
    // SAFETY: `state` is the State of `show`, which outlives the list; the rest goes on as
    // Windows gave it. The guard is for the same reason as in `dlg_proc`.
    crate::crash::guard(LRESULT(0), || unsafe {
        let st = &*(state as *const State);
        if msg == WM_NOTIFY
            && let Some(answer) = listview::dialog_header_draw(list, lparam, st.theme, st.dark)
        {
            return answer;
        }
        DefSubclassProc(list, msg, wparam, lparam)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_core::hotkeys::Hotkeys;

    fn with(own: &Hotkeys) -> Vec<Row> {
        rows(&Keymap::new(commands::defaults(), own))
    }

    fn keys<'a>(rows: &'a [Row], action: &str) -> Option<&'a str> {
        rows.iter()
            .find(|r| r.action == action)
            .map(|r| &r.keys[..])
    }

    #[test]
    fn every_command_with_a_key_is_in_the_table() {
        let rows = with(&Hotkeys::default());
        for (name, default) in commands::defaults() {
            if !default.is_empty() {
                let shown = default.replace(" | ", ", ");
                let label = commands::label(name);
                assert!(
                    rows.iter().any(|r| r.action == label && r.keys == shown),
                    "{name}"
                );
            }
        }
        assert_eq!(keys(&rows, "Quit"), Some("Alt+F4"));
        assert_eq!(keys(&rows, "Target = Source"), None, "it has no key");
        assert_eq!(keys(&rows, "Mark / Unmark"), Some("Space"));
        assert!(
            rows.iter()
                .all(|r| !r.action.is_empty() && !r.keys.is_empty())
        );
    }

    #[test]
    fn the_areas_are_in_order_and_named_once() {
        let names: Vec<&str> = commands::defaults().iter().map(|d| d.0).collect();
        let starts: Vec<usize> = AREAS
            .iter()
            .map(|a| names.iter().position(|n| *n == a.1).expect(a.1))
            .collect();
        assert_eq!(starts[0], 0);
        assert!(starts.is_sorted_by(|a, b| a < b), "{starts:?}");
        let rows = with(&Hotkeys::default());
        let shown: Vec<&str> = rows
            .iter()
            .map(|r| r.area)
            .filter(|a| !a.is_empty())
            .collect();
        let titles = AREAS.iter().map(|a| a.0).chain(WINDOWS.iter().map(|w| w.0));
        assert_eq!(shown, titles.collect::<Vec<_>>());
    }

    #[test]
    fn the_keys_are_the_ones_the_user_chose() {
        let mut own = Hotkeys::default();
        let key = |text| Chord::parse(text).unwrap();
        assert_eq!(keys(&with(&own), "Menu Bar"), Some("F10, Alt"));
        own.assign(commands::defaults(), "cm_PackFiles", key("F5"));
        own.assign(commands::defaults(), "cm_MatchSrc", key("F10"));
        let rows = with(&own);
        assert_eq!(keys(&rows, "Pack"), Some("Alt+F5, F5"));
        assert_eq!(keys(&rows, "Copy"), None, "its key was taken");
        assert_eq!(keys(&rows, "Target = Source"), Some("F10"));
        assert_eq!(keys(&rows, "Menu Bar"), Some("Alt"));
    }
}
