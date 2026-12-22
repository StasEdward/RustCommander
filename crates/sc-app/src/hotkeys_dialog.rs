//! Help > Keyboard Shortcuts: a modal dialog with every hotkey of the main window in a
//! table (area, key, action), themed like the other dialogs.

use crate::darkmode::DarkMode;
use crate::dialog::{self, DialogColors};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, HBRUSH, HDC, HGDIOBJ, MapWindowPoints, SetBkColor, SetTextColor,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, w};

const ID_PLACEHOLDER: i32 = 200;

/// (area, key, what it does). The area is shown on the first row of its group only.
/// Keep in step with `Window::on_list_key` and the menus (`menu::MENUS`).
const HOTKEYS: &[(&str, &str, &str)] = &[
    (
        "Files",
        "F3",
        "View the file (on a folder: calculate its size)",
    ),
    (
        "",
        "F4",
        "Edit the file (built-in editor or the one set in Options)",
    ),
    ("", "Shift+F4", "Create a new file and edit it"),
    ("", "F5", "Copy to the other panel"),
    ("", "F6", "Move to the other panel"),
    ("", "Shift+F6", "Rename"),
    ("", "F7", "Create a folder"),
    ("", "F8 / Del", "Delete (to the Recycle Bin)"),
    ("", "Shift+F8 / Shift+Del", "Delete permanently"),
    ("", "Alt+F5", "Pack into an archive"),
    ("", "Alt+Enter", "Properties"),
    ("", "Alt+Shift+Enter", "Calculate the size of folders"),
    ("", "Ctrl+L", "Calculate occupied space"),
    ("", "Alt+F7", "Search for files"),
    ("", "Shift+F10 / Menu key", "Context menu of the item"),
    ("Clipboard", "Ctrl+C", "Copy files to the clipboard"),
    ("", "Ctrl+X", "Cut files to the clipboard"),
    ("", "Ctrl+V", "Paste files from the clipboard"),
    ("Marking", "Insert", "Mark the file and move down"),
    ("", "Space", "Mark or unmark the file"),
    ("", "Shift+Up / Shift+Down", "Mark while moving"),
    ("", "Num +", "Select a group by mask"),
    ("", "Num -", "Unselect a group by mask"),
    ("", "Num *", "Invert the selection"),
    ("", "Ctrl+A / Ctrl+Num +", "Select all"),
    ("", "Ctrl+Num -", "Unselect all"),
    ("", "Alt+Num +", "Select all with the same extension"),
    ("Navigation", "Tab", "Switch to the other panel"),
    (
        "",
        "Enter",
        "Open the folder or file (or run the command line)",
    ),
    ("", "Backspace / Ctrl+PgUp", "Go to the parent folder"),
    ("", "Ctrl+\\", "Go to the root folder"),
    ("", "Ctrl+PgDn", "Open the archive under the cursor"),
    (
        "",
        "Alt+Left / Alt+Right",
        "Back / forward in the folder history",
    ),
    (
        "",
        "Alt+F1 / Alt+F2",
        "Drive menu of the left / right panel",
    ),
    ("", "Ctrl+U", "Swap the panels"),
    ("", "Ctrl+R", "Refresh"),
    ("", "Ctrl+H", "Show or hide hidden files"),
    ("", "Ctrl+S", "Quick filter (a second press stops typing)"),
    ("", "Ctrl+Alt+letter", "Quick search by name"),
    ("Sorting", "Ctrl+F3", "Sort by name"),
    ("", "Ctrl+F4", "Sort by extension"),
    ("", "Ctrl+F5", "Sort by date/time"),
    ("", "Ctrl+F6", "Sort by size"),
    ("Tabs", "Ctrl+T", "New tab"),
    ("", "Ctrl+W", "Close tab"),
    ("", "Ctrl+Tab / Ctrl+Shift+Tab", "Next / previous tab"),
    ("Compare", "Shift+F2", "Compare folders"),
    ("", "Ctrl+Shift+F2", "Synchronize folders"),
    (
        "",
        "Ctrl+Shift+F3",
        "Compare files: two marked, or one marked and the cursor on the other; .hex/.mot/.bin by address",
    ),
    (
        "Command line",
        "Ctrl+Enter",
        "Put the file name into the command line",
    ),
    (
        "",
        "Ctrl+Shift+Enter",
        "Put the full path into the command line",
    ),
    ("", "Ctrl+Down", "Command line history"),
    ("", "Esc", "Clear the command line / cancel loading"),
    ("", "F11", "Open a command prompt window"),
    ("", "F12", "Open PowerShell"),
    ("Editor", "Ctrl+S", "Save"),
    (
        "",
        "Ctrl+F / Ctrl+H",
        "Find / replace (dialog: next, previous, replace all, count; regular expressions)",
    ),
    ("", "F3 / Shift+F3", "Find next / previous"),
    ("", "Ctrl+G", "Go to line"),
    ("", "Ctrl+D / Ctrl+L", "Duplicate / delete the line"),
    ("", "Ctrl+Shift+Up / Down", "Move the line up / down"),
    ("", "Ctrl+/ or Ctrl+Q", "Comment or uncomment the lines"),
    (
        "",
        "Ctrl+U / Ctrl+Shift+U",
        "lowercase / UPPERCASE the selection",
    ),
    (
        "",
        "Ctrl+Shift+W",
        "Show or hide spaces, tabs and line ends",
    ),
    ("", "Alt+Z", "Word wrap"),
    ("", "Ctrl+wheel / Ctrl+0", "Zoom / reset the zoom"),
    (
        "",
        "Right button",
        "Menu: line operations, view, line endings, trim spaces",
    ),
    ("", "Esc", "Close (asks when there are unsaved changes)"),
    (
        "Hex editor",
        "F3 / F4",
        "On .hex, .mot, .srec, .s19: the dump as memory; F4 on a binary file edits its bytes",
    ),
    (
        "",
        "Hex digits / characters",
        "Type over the byte (the hex pane, or the text pane after Tab)",
    ),
    ("", "Ctrl+Z / Ctrl+Y", "Undo / redo"),
    (
        "",
        "Ctrl+S / Ctrl+Shift+S",
        "Save / Save as (.bin, .hex, .mot set the format)",
    ),
    ("", "Ctrl+G", "Go to an address (hex)"),
    (
        "",
        "Ctrl+F, F3 / Shift+F3",
        "Find bytes (DE AD BE EF) or text (\"Boot\"), next / previous",
    ),
    (
        "",
        "Ctrl+C / Ctrl+Shift+C / Ctrl+V",
        "Copy as hex / as text / paste over",
    ),
    (
        "",
        "Shift+arrows, mouse",
        "Select (checksum of the selection in the status line)",
    ),
    ("Program", "Ctrl+,", "Options"),
    ("", "F1", "About"),
    ("", "Alt+F4", "Quit"),
];

struct State<'a> {
    dark: &'a DarkMode,
    colors: DialogColors,
    bg_brush: HBRUSH,
}

/// Shows the table of hotkeys and returns when it is closed.
pub fn show(owner: HWND, dark: &DarkMode, colors: DialogColors) {
    // SAFETY: CreateSolidBrush has no preconditions; the brush is deleted below.
    let bg_brush = unsafe { CreateSolidBrush(colors.bg) };
    let mut state = State {
        dark,
        colors,
        bg_brush,
    };
    let items: [dialog::TemplateItem; 2] = [
        (0, [7, 7, 346, 220], ID_PLACEHOLDER, dialog::STATIC),
        (
            (BS_DEFPUSHBUTTON as u32) | WS_TABSTOP.0,
            [303, 233, 50, 14],
            IDOK.0,
            dialog::BUTTON,
        ),
    ];
    let template = dialog::template("Keyboard Shortcuts", (360, 254), &items);
    // SAFETY: the template is a valid, DWORD-aligned DLGTEMPLATE that outlives the modal
    // call; `state` outlives it too and is only touched by dlg_proc on this thread.
    unsafe {
        DialogBoxIndirectParamW(
            None,
            template.as_ptr() as *const DLGTEMPLATE,
            Some(owner),
            Some(dlg_proc),
            LPARAM(&mut state as *mut State as isize),
        );
        let _ = DeleteObject(HGDIOBJ(bg_brush.0));
    }
}

unsafe extern "system" fn dlg_proc(dlg: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows (see `crash`).
    crate::crash::guard(0, || unsafe {
        dlg_proc_unguarded(dlg, msg, wparam, lparam)
    })
}

unsafe fn dlg_proc_unguarded(dlg: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    // SAFETY: GWLP_USERDATA holds the State pointer set in WM_INITDIALOG; the State lives
    // on the stack of `show` for the whole modal loop. Single-threaded access.
    unsafe {
        if msg == WM_INITDIALOG {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, lparam.0);
            crate::util::center_on_owner(dlg);
            let st = &*(lparam.0 as *const State);
            let use_dark = st.colors.dark && st.dark.undoc_active();
            let ok = dialog::item_hwnd(dlg, IDOK.0);
            dialog::set_item_text(dlg, IDOK.0, "Close");
            st.dark.allow_dark_for_window(ok, use_dark);
            if use_dark {
                let _ = SetWindowTheme(ok, w!("DarkMode_Explorer"), PCWSTR::null());
            }
            st.dark.apply_to_window(dlg, st.colors.dark);
            fill_table(dlg, st, use_dark);
            return 0; // focus set by fill_table
        }
        let ptr = GetWindowLongPtrW(dlg, GWLP_USERDATA) as *mut State;
        if ptr.is_null() {
            return 0;
        }
        let st = &*ptr;
        match msg {
            WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                let hdc = HDC(wparam.0 as _);
                SetTextColor(hdc, st.colors.text);
                SetBkColor(hdc, st.colors.bg);
                st.bg_brush.0 as isize
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                if id == IDOK.0 || id == IDCANCEL.0 {
                    let _ = EndDialog(dlg, 0);
                    1
                } else {
                    0
                }
            }
            _ => 0,
        }
    }
}

fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: callers pass plain values or pointers to locals that outlive this call.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))).0 }
}

/// Replaces the placeholder with a report-mode ListView and fills it with `HOTKEYS`.
///
/// # Safety
/// `dlg` is a live dialog of this thread, in WM_INITDIALOG.
unsafe fn fill_table(dlg: HWND, st: &State, use_dark: bool) {
    let placeholder = dialog::item_hwnd(dlg, ID_PLACEHOLDER);
    let mut rc = RECT::default();
    // SAFETY: valid HWNDs; out pointers are locals.
    let list = unsafe {
        let _ = GetWindowRect(placeholder, &mut rc);
        let mut corners = [
            POINT {
                x: rc.left,
                y: rc.top,
            },
            POINT {
                x: rc.right,
                y: rc.bottom,
            },
        ];
        MapWindowPoints(None, Some(dlg), &mut corners);
        let _ = DestroyWindow(placeholder);
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        CreateWindowExW(
            WS_EX_CLIENTEDGE,
            WC_LISTVIEWW,
            PCWSTR::null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | WINDOW_STYLE(LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS | LVS_NOSORTHEADER),
            corners[0].x,
            corners[0].y,
            corners[1].x - corners[0].x,
            corners[1].y - corners[0].y,
            Some(dlg),
            None,
            Some(hinstance.into()),
            None,
        )
    };
    let Ok(list) = list else {
        return;
    };
    // The dialog font (Segoe UI 9), which a control made in code does not get by itself.
    let font = send(dlg, WM_GETFONT, 0, 0);
    send(list, WM_SETFONT, font as usize, 1);
    let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
    send(list, LVM_SETEXTENDEDLISTVIEWSTYLE, ex as usize, ex as isize);

    let c = &st.colors;
    send(list, LVM_SETBKCOLOR, 0, c.edit_bg.0 as isize);
    send(list, LVM_SETTEXTBKCOLOR, 0, c.edit_bg.0 as isize);
    send(list, LVM_SETTEXTCOLOR, 0, c.text.0 as isize);
    let header = HWND(send(list, LVM_GETHEADER, 0, 0) as _);
    st.dark.allow_dark_for_window(list, use_dark);
    st.dark.allow_dark_for_window(header, use_dark);
    // SAFETY: valid HWNDs; static theme names.
    unsafe {
        if use_dark {
            let _ = SetWindowTheme(list, w!("DarkMode_Explorer"), PCWSTR::null());
            let _ = SetWindowTheme(header, w!("DarkMode_ItemsView"), PCWSTR::null());
        } else {
            let _ = SetWindowTheme(list, w!("Explorer"), PCWSTR::null());
        }
    }

    for (i, title) in ["Area", "Key", "Action"].into_iter().enumerate() {
        let mut text: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let col = LVCOLUMNW {
            mask: LVCF_TEXT | LVCF_WIDTH | LVCF_SUBITEM,
            cx: 100,
            pszText: PWSTR(text.as_mut_ptr()),
            iSubItem: i as i32,
            ..Default::default()
        };
        send(list, LVM_INSERTCOLUMNW, i, &col as *const _ as isize);
    }
    for (row, (area, key, action)) in HOTKEYS.iter().enumerate() {
        for (sub, text) in [area, key, action].into_iter().enumerate() {
            let mut w: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
            let item = LVITEMW {
                mask: LVIF_TEXT,
                iItem: row as i32,
                iSubItem: sub as i32,
                pszText: PWSTR(w.as_mut_ptr()),
                ..Default::default()
            };
            let msg = if sub == 0 {
                LVM_INSERTITEMW
            } else {
                LVM_SETITEMW
            };
            send(list, msg, 0, &item as *const _ as isize);
        }
    }
    for col in 0..3 {
        // Wide as the widest text, the last one as wide as the room that is left.
        let how = if col == 2 {
            LVSCW_AUTOSIZE_USEHEADER
        } else {
            LVSCW_AUTOSIZE
        };
        send(list, LVM_SETCOLUMNWIDTH, col, how as isize);
    }
    // SAFETY: valid HWND.
    unsafe {
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(list));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_starts_with_an_area_and_has_no_empty_cells() {
        assert!(!HOTKEYS[0].0.is_empty(), "the first row names its area");
        for (_, key, action) in HOTKEYS {
            assert!(!key.is_empty() && !action.is_empty());
        }
    }
}
