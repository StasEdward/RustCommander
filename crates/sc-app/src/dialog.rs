//! Small modal text-input dialog (target path for F5/F6, new name, new folder name),
//! built from an in-memory template and themed like the main window.

use crate::darkmode::DarkMode;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, HBRUSH, HDC, HGDIOBJ, SetBkColor, SetTextColor,
};
use windows::Win32::UI::Controls::{
    BST_CHECKED, BST_INDETERMINATE, BST_UNCHECKED, CheckDlgButton, EM_SETSEL, IsDlgButtonChecked,
    SetWindowTheme,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const ID_EDIT: i32 = 100;
const ID_PROMPT: i32 = 101;

#[derive(Clone, Copy)]
pub struct DialogColors {
    pub dark: bool,
    pub bg: COLORREF,
    pub text: COLORREF,
    pub edit_bg: COLORREF,
}

struct State<'a> {
    dark: &'a DarkMode,
    colors: DialogColors,
    title: Vec<u16>,
    prompt: Vec<u16>,
    initial: Vec<u16>,
    /// Selection in the edit box (UTF-16 units), like TC selecting the name without ext.
    select: (usize, usize),
    bg_brush: HBRUSH,
    edit_brush: HBRUSH,
    result: Option<String>,
    /// A password box: the text is masked and wiped from the control when read.
    masked: bool,
}

/// Shows the dialog and returns the entered text, or None if cancelled.
pub fn input(
    owner: HWND,
    dark: &DarkMode,
    colors: DialogColors,
    title: &str,
    prompt: &str,
    initial: &str,
    select: Option<(usize, usize)>,
) -> Option<String> {
    input_impl(owner, dark, colors, title, prompt, initial, select, false)
}

/// Asks for the password of `archive_name` (masked). `wrong`: the last one was wrong.
pub fn password(
    owner: HWND,
    dark: &DarkMode,
    colors: DialogColors,
    archive_name: &str,
    wrong: bool,
) -> Option<sc_core::archive::Password> {
    let prompt = if wrong {
        format!("Wrong password, try again. Password for {archive_name}:")
    } else {
        format!("Password for {archive_name}:")
    };
    let mut text = input_impl(owner, dark, colors, "Password", &prompt, "", None, true)?;
    let password = sc_core::archive::Password::new(&text);
    zeroize::Zeroize::zeroize(&mut text);
    Some(password)
}

/// Asks for something secret (masked), with no window of ours behind it: in front of all.
pub fn secret(dark: &DarkMode, colors: DialogColors, title: &str, prompt: &str) -> Option<String> {
    let none = HWND::default();
    input_impl(none, dark, colors, title, prompt, "", None, true)
}

#[allow(clippy::too_many_arguments)]
fn input_impl(
    owner: HWND,
    dark: &DarkMode,
    colors: DialogColors,
    title: &str,
    prompt: &str,
    initial: &str,
    select: Option<(usize, usize)>,
    masked: bool,
) -> Option<String> {
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let initial_w = wide(initial);
    let len = initial_w.len() - 1;
    // SAFETY: CreateSolidBrush has no preconditions; brushes are deleted below.
    let (bg_brush, edit_brush) = unsafe {
        (
            CreateSolidBrush(colors.bg),
            CreateSolidBrush(colors.edit_bg),
        )
    };
    let mut state = State {
        dark,
        colors,
        title: wide(title),
        prompt: wide(prompt),
        initial: initial_w,
        select: select.unwrap_or((0, len)),
        bg_brush,
        edit_brush,
        result: None,
        masked,
    };
    let template = build_template(masked);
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
        let _ = DeleteObject(HGDIOBJ(edit_brush.0));
    }
    state.result
}

/// In-memory dialog template: prompt, edit box, OK and Cancel. Units are dialog units,
/// so the layout follows the font and the monitor DPI.
fn build_template(masked: bool) -> Vec<u32> {
    let mut t: Vec<u16> = Vec::new();
    let push_u32 = |t: &mut Vec<u16>, v: u32| {
        t.push(v as u16);
        t.push((v >> 16) as u16);
    };
    let push_str = |t: &mut Vec<u16>, s: &str| {
        t.extend(s.encode_utf16());
        t.push(0);
    };
    let align = |t: &mut Vec<u16>| {
        if t.len() % 2 == 1 {
            t.push(0);
        }
    };
    let style =
        (WS_POPUP | WS_CAPTION | WS_SYSMENU).0 | (DS_MODALFRAME | DS_SETFONT | DS_CENTER) as u32;
    push_u32(&mut t, style);
    push_u32(&mut t, 0); // ex style
    t.push(4); // item count
    for v in [0i16, 0, 280, 66] {
        t.push(v as u16);
    }
    t.push(0); // no menu
    t.push(0); // default class
    push_str(&mut t, ""); // title set in WM_INITDIALOG
    t.push(9); // font size
    push_str(&mut t, "Segoe UI");

    let item = |t: &mut Vec<u16>, style: u32, rect: [i16; 4], id: i32, class: u16| {
        align(t);
        push_u32(t, style | (WS_CHILD | WS_VISIBLE).0);
        push_u32(t, 0);
        for v in rect {
            t.push(v as u16);
        }
        t.push(id as u16);
        t.push(0xFFFF);
        t.push(class);
        t.push(0); // empty text
        t.push(0); // no creation data
    };
    item(&mut t, 0, [7, 7, 266, 10], ID_PROMPT, 0x0082);
    let password = if masked { ES_PASSWORD as u32 } else { 0 };
    item(
        &mut t,
        (ES_AUTOHSCROLL as u32) | password | WS_BORDER.0 | WS_TABSTOP.0,
        [7, 20, 266, 14],
        ID_EDIT,
        0x0081,
    );
    item(
        &mut t,
        (BS_DEFPUSHBUTTON as u32) | WS_TABSTOP.0,
        [169, 44, 50, 14],
        IDOK.0,
        0x0080,
    );
    item(&mut t, WS_TABSTOP.0, [223, 44, 50, 14], IDCANCEL.0, 0x0080);
    align(&mut t);
    // Copy into u32 storage so the template start is DWORD-aligned.
    t.chunks(2)
        .map(|c| c[0] as u32 | (c.get(1).copied().unwrap_or(0) as u32) << 16)
        .collect()
}

pub(crate) fn item_hwnd(dlg: HWND, id: i32) -> HWND {
    // SAFETY: valid dialog HWND.
    unsafe { GetDlgItem(Some(dlg), id) }.unwrap_or_default()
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
    // SAFETY: GWLP_USERDATA holds the State pointer set in WM_INITDIALOG; the State lives
    // on the stack of `input` for the whole modal loop. Single-threaded access.
    unsafe {
        if msg == WM_INITDIALOG {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, lparam.0);
            let st = &*(lparam.0 as *const State);
            let _ = SetWindowTextW(dlg, PCWSTR(st.title.as_ptr()));
            let _ = SetWindowTextW(item_hwnd(dlg, ID_PROMPT), PCWSTR(st.prompt.as_ptr()));
            let edit = item_hwnd(dlg, ID_EDIT);
            let _ = SetWindowTextW(edit, PCWSTR(st.initial.as_ptr()));
            let _ = SetWindowTextW(item_hwnd(dlg, IDOK.0), w!("OK"));
            let _ = SetWindowTextW(item_hwnd(dlg, IDCANCEL.0), w!("Cancel"));
            let use_dark = st.colors.dark && st.dark.undoc_active();
            for id in [IDOK.0, IDCANCEL.0] {
                let h = item_hwnd(dlg, id);
                st.dark.allow_dark_for_window(h, use_dark);
                if use_dark {
                    let _ = SetWindowTheme(h, w!("DarkMode_Explorer"), PCWSTR::null());
                }
            }
            if use_dark {
                st.dark.allow_dark_for_window(edit, true);
                let _ = SetWindowTheme(edit, w!("DarkMode_CFD"), PCWSTR::null());
            }
            st.dark.apply_to_window(dlg, st.colors.dark);
            let _ = SendMessageW(
                edit,
                EM_SETSEL,
                Some(WPARAM(st.select.0)),
                Some(LPARAM(st.select.1 as isize)),
            );
            if GetWindow(dlg, GW_OWNER).is_err() {
                let flags = SWP_NOMOVE | SWP_NOSIZE;
                let _ = SetWindowPos(dlg, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
                let _ = SetForegroundWindow(dlg);
            }
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(edit));
            return 0; // focus set ourselves
        }
        let ptr = GetWindowLongPtrW(dlg, GWLP_USERDATA) as *mut State;
        if ptr.is_null() {
            return 0;
        }
        let st = &mut *ptr;
        match msg {
            WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                let hdc = HDC(wparam.0 as _);
                SetTextColor(hdc, st.colors.text);
                SetBkColor(hdc, st.colors.bg);
                st.bg_brush.0 as isize
            }
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wparam.0 as _);
                SetTextColor(hdc, st.colors.text);
                SetBkColor(hdc, st.colors.edit_bg);
                st.edit_brush.0 as isize
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                if id == IDOK.0 {
                    let edit = item_hwnd(dlg, ID_EDIT);
                    let len = GetWindowTextLengthW(edit).max(0) as usize;
                    let mut buf = vec![0u16; len + 1];
                    let n = GetWindowTextW(edit, &mut buf).max(0) as usize;
                    st.result = Some(String::from_utf16_lossy(&buf[..n]));
                    if st.masked {
                        // Leave no copy of a password in the control or our buffer.
                        wipe_edit(edit, n);
                        zeroize::Zeroize::zeroize(&mut buf);
                    }
                    let _ = EndDialog(dlg, 1);
                    1
                } else if id == IDCANCEL.0 {
                    if st.masked {
                        let edit = item_hwnd(dlg, ID_EDIT);
                        let len = GetWindowTextLengthW(edit).max(0) as usize;
                        wipe_edit(edit, len);
                    }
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

/// Empties the password box `edit`, which holds `len` characters. Emptying alone frees
/// the control's buffer with the password still in it; text of the same length is set
/// first, which the control writes into that same buffer.
///
/// # Safety
/// `edit` is a live edit control of this thread.
unsafe fn wipe_edit(edit: HWND, len: usize) {
    let filler: Vec<u16> = std::iter::repeat_n(u16::from(b'*'), len)
        .chain(Some(0))
        .collect();
    // SAFETY: valid HWND (caller); NUL-terminated strings.
    unsafe {
        let _ = SetWindowTextW(edit, PCWSTR(filler.as_ptr()));
        let _ = SetWindowTextW(edit, w!(""));
    }
}

// ----- Settings dialog -------------------------------------------------------------------

const ID_THEME: i32 = 200;
const ID_UNDOC: i32 = 201;
const ID_EDITOR: i32 = 202;
const ID_L_THEME: i32 = 210;
const ID_L_UNDOC: i32 = 211;
const ID_L_EDITOR: i32 = 212;
const ID_L_NOTE: i32 = 213;
const ID_HIDDEN: i32 = 203;
const ID_SYSTEM: i32 = 204;
const ID_SPECIAL: i32 = 205;
const ID_L_PANELS: i32 = 214;
const ID_L_HIDDEN: i32 = 215;
const ID_L_SYSTEM: i32 = 216;
const ID_L_SPECIAL: i32 = 217;
const ID_UPDATES: i32 = 206;
const ID_L_UPDATES: i32 = 218;
const ID_EXT_AFTER: i32 = 207;
const ID_L_EXT_AFTER: i32 = 219;
/// Check boxes of the settings dialog, each with its clickable label.
const CHECKS: [(i32, i32); 6] = [
    (ID_UNDOC, ID_L_UNDOC),
    (ID_HIDDEN, ID_L_HIDDEN),
    (ID_SYSTEM, ID_L_SYSTEM),
    (ID_SPECIAL, ID_L_SPECIAL),
    (ID_EXT_AFTER, ID_L_EXT_AFTER),
    (ID_UPDATES, ID_L_UPDATES),
];

/// Values edited in the settings dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsValues {
    pub theme_mode: sc_core::settings::ThemeMode,
    pub undocumented_dark_mode: bool,
    pub editor: String,
    pub show_hidden: bool,
    pub show_system: bool,
    pub special_folder_icons: bool,
    pub ext_after_name: bool,
    pub check_updates: bool,
}

struct SettingsState<'a> {
    dark: &'a DarkMode,
    colors: DialogColors,
    values: SettingsValues,
    bg_brush: HBRUSH,
    edit_brush: HBRUSH,
    result: Option<SettingsValues>,
}

/// Modal settings dialog. Returns the new values, or None if cancelled.
pub fn settings(
    owner: HWND,
    dark: &DarkMode,
    colors: DialogColors,
    values: SettingsValues,
) -> Option<SettingsValues> {
    // SAFETY: CreateSolidBrush has no preconditions; brushes are deleted below.
    let (bg_brush, edit_brush) = unsafe {
        (
            CreateSolidBrush(colors.bg),
            CreateSolidBrush(colors.edit_bg),
        )
    };
    let mut state = SettingsState {
        dark,
        colors,
        values,
        bg_brush,
        edit_brush,
        result: None,
    };
    let template = settings_template();
    // SAFETY: valid DWORD-aligned template; `state` outlives the modal loop.
    unsafe {
        DialogBoxIndirectParamW(
            None,
            template.as_ptr() as *const DLGTEMPLATE,
            Some(owner),
            Some(settings_proc),
            LPARAM(&mut state as *mut SettingsState as isize),
        );
        let _ = DeleteObject(HGDIOBJ(bg_brush.0));
        let _ = DeleteObject(HGDIOBJ(edit_brush.0));
    }
    state.result
}

/// One control of an in-memory dialog template: style (WS_CHILD | WS_VISIBLE are added),
/// rectangle in dialog units, id, and predefined class atom.
pub(crate) type TemplateItem = (u32, [i16; 4], i32, u16);
pub(crate) const BUTTON: u16 = 0x0080;
pub(crate) const EDIT: u16 = 0x0081;
pub(crate) const STATIC: u16 = 0x0082;
pub(crate) const COMBO: u16 = 0x0085;
pub(crate) const SS_NOTIFY: u32 = 0x0100;

/// In-memory modal dialog template (centered, Segoe UI 9, caption and close box). Units are
/// dialog units, so the layout follows the font and the monitor DPI. The result is u32
/// storage, so the template start is DWORD-aligned as DialogBoxIndirectParamW requires.
pub(crate) fn template(title: &str, size: (i16, i16), items: &[TemplateItem]) -> Vec<u32> {
    let mut t: Vec<u16> = Vec::new();
    let push_u32 = |t: &mut Vec<u16>, v: u32| {
        t.push(v as u16);
        t.push((v >> 16) as u16);
    };
    let push_str = |t: &mut Vec<u16>, s: &str| {
        t.extend(s.encode_utf16());
        t.push(0);
    };
    let style =
        (WS_POPUP | WS_CAPTION | WS_SYSMENU).0 | (DS_MODALFRAME | DS_SETFONT | DS_CENTER) as u32;
    push_u32(&mut t, style);
    push_u32(&mut t, 0);
    t.push(items.len() as u16);
    for v in [0i16, 0, size.0, size.1] {
        t.push(v as u16);
    }
    t.push(0);
    t.push(0);
    push_str(&mut t, title);
    t.push(9);
    push_str(&mut t, "Segoe UI");
    for &(style, rect, id, class) in items {
        if t.len() % 2 == 1 {
            t.push(0);
        }
        push_u32(&mut t, style | (WS_CHILD | WS_VISIBLE).0);
        push_u32(&mut t, 0);
        t.extend(rect.map(|v| v as u16));
        t.push(id as u16);
        t.push(0xFFFF);
        t.push(class);
        t.push(0);
        t.push(0);
    }
    if t.len() % 2 == 1 {
        t.push(0);
    }
    t.chunks(2)
        .map(|c| c[0] as u32 | (c.get(1).copied().unwrap_or(0) as u32) << 16)
        .collect()
}

fn settings_template() -> Vec<u32> {
    let items: &[TemplateItem] = &[
        (0, [7, 9, 60, 10], ID_L_THEME, STATIC),
        (
            (CBS_DROPDOWNLIST as u32) | WS_TABSTOP.0 | WS_VSCROLL.0,
            [70, 7, 90, 60],
            ID_THEME,
            COMBO,
        ),
        (
            (BS_AUTOCHECKBOX as u32) | WS_TABSTOP.0,
            [70, 26, 10, 10],
            ID_UNDOC,
            BUTTON,
        ),
        (SS_NOTIFY, [82, 27, 190, 10], ID_L_UNDOC, STATIC),
        (0, [7, 46, 60, 10], ID_L_EDITOR, STATIC),
        (
            (ES_AUTOHSCROLL as u32) | WS_BORDER.0 | WS_TABSTOP.0,
            [70, 44, 203, 12],
            ID_EDITOR,
            EDIT,
        ),
        (0, [7, 63, 60, 10], ID_L_PANELS, STATIC),
        (
            (BS_AUTOCHECKBOX as u32) | WS_TABSTOP.0,
            [70, 62, 10, 10],
            ID_HIDDEN,
            BUTTON,
        ),
        (SS_NOTIFY, [82, 63, 190, 10], ID_L_HIDDEN, STATIC),
        (
            (BS_AUTOCHECKBOX as u32) | WS_TABSTOP.0,
            [70, 76, 10, 10],
            ID_SYSTEM,
            BUTTON,
        ),
        (SS_NOTIFY, [82, 77, 190, 10], ID_L_SYSTEM, STATIC),
        (
            (BS_AUTOCHECKBOX as u32) | WS_TABSTOP.0,
            [70, 90, 10, 10],
            ID_SPECIAL,
            BUTTON,
        ),
        (SS_NOTIFY, [82, 91, 190, 10], ID_L_SPECIAL, STATIC),
        (
            (BS_AUTOCHECKBOX as u32) | WS_TABSTOP.0,
            [70, 104, 10, 10],
            ID_EXT_AFTER,
            BUTTON,
        ),
        (SS_NOTIFY, [82, 105, 190, 10], ID_L_EXT_AFTER, STATIC),
        (
            (BS_AUTOCHECKBOX as u32) | WS_TABSTOP.0,
            [70, 118, 10, 10],
            ID_UPDATES,
            BUTTON,
        ),
        (SS_NOTIFY, [82, 119, 190, 10], ID_L_UPDATES, STATIC),
        (0, [7, 136, 266, 18], ID_L_NOTE, STATIC),
        (
            (BS_DEFPUSHBUTTON as u32) | WS_TABSTOP.0,
            [169, 160, 50, 14],
            IDOK.0,
            BUTTON,
        ),
        (WS_TABSTOP.0, [223, 160, 50, 14], IDCANCEL.0, BUTTON),
    ];
    template("Settings", (280, 181), items)
}

pub(crate) fn set_item_text(dlg: HWND, id: i32, text: &str) {
    let w: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    // SAFETY: NUL-terminated text for the duration of the call.
    unsafe {
        let _ = SetWindowTextW(item_hwnd(dlg, id), PCWSTR(w.as_ptr()));
    }
}

unsafe extern "system" fn settings_proc(
    dlg: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows, which would end the process (see `crash`).
    crate::crash::guard(0, || unsafe {
        settings_proc_unguarded(dlg, msg, wparam, lparam)
    })
}

/// The body of `settings_proc`, run under its panic guard.
unsafe fn settings_proc_unguarded(dlg: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    use sc_core::settings::ThemeMode;
    const MODES: [(ThemeMode, &str); 3] = [
        (ThemeMode::System, "Same as Windows"),
        (ThemeMode::Light, "Light"),
        (ThemeMode::Dark, "Dark"),
    ];
    // SAFETY: GWLP_USERDATA holds the SettingsState pointer set in WM_INITDIALOG; it lives
    // on the stack of `settings` for the whole modal loop. Single-threaded access.
    unsafe {
        if msg == WM_INITDIALOG {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, lparam.0);
            let st = &*(lparam.0 as *const SettingsState);
            set_item_text(dlg, ID_L_THEME, "Theme:");
            set_item_text(
                dlg,
                ID_L_UNDOC,
                "Dark menus and scroll bars (undocumented API)",
            );
            set_item_text(dlg, ID_L_EDITOR, "F4 editor:");
            set_item_text(dlg, ID_L_PANELS, "Panels:");
            set_item_text(dlg, ID_L_HIDDEN, "Show hidden files");
            set_item_text(dlg, ID_L_SYSTEM, "Show system files");
            set_item_text(
                dlg,
                ID_L_SPECIAL,
                "Show icons for special folders: normal file system",
            );
            set_item_text(
                dlg,
                ID_L_EXT_AFTER,
                "Show file extensions directly after the file name",
            );
            set_item_text(dlg, ID_L_UPDATES, "Check for updates at startup");
            set_item_text(
                dlg,
                ID_L_NOTE,
                "The dark menus option takes effect after a restart. The editor gets the file path in quotes.",
            );
            set_item_text(dlg, IDOK.0, "OK");
            set_item_text(dlg, IDCANCEL.0, "Cancel");
            let combo = item_hwnd(dlg, ID_THEME);
            for (i, (mode, name)) in MODES.iter().enumerate() {
                let w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
                SendMessageW(
                    combo,
                    CB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(w.as_ptr() as isize)),
                );
                if *mode == st.values.theme_mode {
                    SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(i)), None);
                }
            }
            let v = &st.values;
            for (id, on) in [
                (ID_UNDOC, v.undocumented_dark_mode),
                (ID_HIDDEN, v.show_hidden),
                (ID_SYSTEM, v.show_system),
                (ID_SPECIAL, v.special_folder_icons),
                (ID_EXT_AFTER, v.ext_after_name),
                (ID_UPDATES, v.check_updates),
            ] {
                let _ = CheckDlgButton(dlg, id, if on { BST_CHECKED } else { BST_UNCHECKED });
            }
            set_item_text(dlg, ID_EDITOR, &st.values.editor);
            let use_dark = st.colors.dark && st.dark.undoc_active();
            for (id, theme) in [
                (IDOK.0, w!("DarkMode_Explorer")),
                (IDCANCEL.0, w!("DarkMode_Explorer")),
                (ID_UNDOC, w!("DarkMode_Explorer")),
                (ID_HIDDEN, w!("DarkMode_Explorer")),
                (ID_SYSTEM, w!("DarkMode_Explorer")),
                (ID_SPECIAL, w!("DarkMode_Explorer")),
                (ID_EXT_AFTER, w!("DarkMode_Explorer")),
                (ID_UPDATES, w!("DarkMode_Explorer")),
                (ID_THEME, w!("DarkMode_CFD")),
                (ID_EDITOR, w!("DarkMode_CFD")),
            ] {
                let h = item_hwnd(dlg, id);
                st.dark.allow_dark_for_window(h, use_dark);
                if use_dark {
                    let _ = SetWindowTheme(h, theme, PCWSTR::null());
                }
            }
            st.dark.apply_to_window(dlg, st.colors.dark);
            return 1; // default focus
        }
        let ptr = GetWindowLongPtrW(dlg, GWLP_USERDATA) as *mut SettingsState;
        if ptr.is_null() {
            return 0;
        }
        let st = &mut *ptr;
        match msg {
            WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                let hdc = HDC(wparam.0 as _);
                SetTextColor(hdc, st.colors.text);
                SetBkColor(hdc, st.colors.bg);
                st.bg_brush.0 as isize
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                let hdc = HDC(wparam.0 as _);
                SetTextColor(hdc, st.colors.text);
                SetBkColor(hdc, st.colors.edit_bg);
                st.edit_brush.0 as isize
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                let checked = |id| IsDlgButtonChecked(dlg, id) == BST_CHECKED.0;
                if let Some(&(check, _)) = CHECKS.iter().find(|c| c.1 == id) {
                    let on = checked(check);
                    let _ =
                        CheckDlgButton(dlg, check, if on { BST_UNCHECKED } else { BST_CHECKED });
                    1
                } else if id == IDOK.0 {
                    let sel = SendMessageW(item_hwnd(dlg, ID_THEME), CB_GETCURSEL, None, None).0;
                    let theme_mode = MODES
                        .get(sel.max(0) as usize)
                        .map_or(st.values.theme_mode, |m| m.0);
                    let edit = item_hwnd(dlg, ID_EDITOR);
                    let len = GetWindowTextLengthW(edit).max(0) as usize;
                    let mut buf = vec![0u16; len + 1];
                    let n = GetWindowTextW(edit, &mut buf).max(0) as usize;
                    let editor = String::from_utf16_lossy(&buf[..n]).trim().to_string();
                    st.result = Some(SettingsValues {
                        theme_mode,
                        undocumented_dark_mode: checked(ID_UNDOC),
                        editor: if editor.is_empty() {
                            sc_core::settings::DEFAULT_EDITOR.to_string()
                        } else {
                            editor
                        },
                        show_hidden: checked(ID_HIDDEN),
                        show_system: checked(ID_SYSTEM),
                        special_folder_icons: checked(ID_SPECIAL),
                        ext_after_name: checked(ID_EXT_AFTER),
                        check_updates: checked(ID_UPDATES),
                    });
                    let _ = EndDialog(dlg, 1);
                    1
                } else if id == IDCANCEL.0 {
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

// ----- Change attributes ---------------------------------------------------------------

const ID_ATTR_INFO: i32 = 300;
const ID_ATTR_BOX: i32 = 310; // + 0..4: check boxes
const ID_ATTR_LABEL: i32 = 320; // + 0..4: their labels (clickable)

/// Attribute names in dialog order, with their FILE_ATTRIBUTE_* bits.
pub const ATTRS: [(&str, u32); 4] = [
    ("Read-only", 0x1),
    ("Hidden", 0x2),
    ("System", 0x4),
    ("Archive", 0x20),
];

struct AttrState<'a> {
    dark: &'a DarkMode,
    colors: DialogColors,
    info: String,
    /// Some(true/false): set/clear; None: mixed, leave unchanged.
    values: [Option<bool>; 4],
    bg_brush: HBRUSH,
    edit_brush: HBRUSH,
    result: Option<[Option<bool>; 4]>,
}

/// Modal "Change attributes" dialog with three-state check boxes. Returns the new
/// states (None = leave as is), or None if cancelled.
pub fn attributes(
    owner: HWND,
    dark: &DarkMode,
    colors: DialogColors,
    info: &str,
    values: [Option<bool>; 4],
) -> Option<[Option<bool>; 4]> {
    // SAFETY: CreateSolidBrush has no preconditions; brushes are deleted below.
    let (bg_brush, edit_brush) = unsafe {
        (
            CreateSolidBrush(colors.bg),
            CreateSolidBrush(colors.edit_bg),
        )
    };
    let mut state = AttrState {
        dark,
        colors,
        info: info.to_string(),
        values,
        bg_brush,
        edit_brush,
        result: None,
    };
    let template = attr_template();
    // SAFETY: valid DWORD-aligned template; `state` outlives the modal loop.
    unsafe {
        DialogBoxIndirectParamW(
            None,
            template.as_ptr() as *const DLGTEMPLATE,
            Some(owner),
            Some(attr_proc),
            LPARAM(&mut state as *mut AttrState as isize),
        );
        let _ = DeleteObject(HGDIOBJ(bg_brush.0));
        let _ = DeleteObject(HGDIOBJ(edit_brush.0));
    }
    state.result
}

fn attr_template() -> Vec<u32> {
    let mut items: Vec<TemplateItem> = vec![(0, [7, 7, 186, 18], ID_ATTR_INFO, STATIC)];
    for i in 0..4i16 {
        let y = 30 + i * 14;
        items.push((
            (BS_AUTO3STATE as u32) | WS_TABSTOP.0,
            [12, y, 10, 10],
            ID_ATTR_BOX + i32::from(i),
            BUTTON,
        ));
        items.push((
            SS_NOTIFY,
            [24, y + 1, 120, 10],
            ID_ATTR_LABEL + i32::from(i),
            STATIC,
        ));
    }
    items.push((
        (BS_DEFPUSHBUTTON as u32) | WS_TABSTOP.0,
        [89, 92, 50, 14],
        IDOK.0,
        BUTTON,
    ));
    items.push((WS_TABSTOP.0, [143, 92, 50, 14], IDCANCEL.0, BUTTON));
    template("Change Attributes", (200, 113), &items)
}

unsafe extern "system" fn attr_proc(dlg: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows, which would end the process (see `crash`).
    crate::crash::guard(0, || unsafe {
        attr_proc_unguarded(dlg, msg, wparam, lparam)
    })
}

/// The body of `attr_proc`, run under its panic guard.
unsafe fn attr_proc_unguarded(dlg: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    // SAFETY: GWLP_USERDATA holds the AttrState pointer set in WM_INITDIALOG; it lives on
    // the stack of `attributes` for the whole modal loop. Single-threaded access.
    unsafe {
        if msg == WM_INITDIALOG {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, lparam.0);
            let st = &*(lparam.0 as *const AttrState);
            set_item_text(dlg, ID_ATTR_INFO, &st.info);
            for (i, (name, _)) in ATTRS.iter().enumerate() {
                set_item_text(dlg, ID_ATTR_LABEL + i as i32, name);
                let state = match st.values[i] {
                    Some(true) => BST_CHECKED,
                    Some(false) => BST_UNCHECKED,
                    None => BST_INDETERMINATE,
                };
                let _ = CheckDlgButton(dlg, ID_ATTR_BOX + i as i32, state);
            }
            set_item_text(dlg, IDOK.0, "OK");
            set_item_text(dlg, IDCANCEL.0, "Cancel");
            let use_dark = st.colors.dark && st.dark.undoc_active();
            let ids = [
                IDOK.0,
                IDCANCEL.0,
                ID_ATTR_BOX,
                ID_ATTR_BOX + 1,
                ID_ATTR_BOX + 2,
                ID_ATTR_BOX + 3,
            ];
            for id in ids {
                let h = item_hwnd(dlg, id);
                st.dark.allow_dark_for_window(h, use_dark);
                if use_dark {
                    let _ = SetWindowTheme(h, w!("DarkMode_Explorer"), PCWSTR::null());
                }
            }
            st.dark.apply_to_window(dlg, st.colors.dark);
            return 1;
        }
        let ptr = GetWindowLongPtrW(dlg, GWLP_USERDATA) as *mut AttrState;
        if ptr.is_null() {
            return 0;
        }
        let st = &mut *ptr;
        match msg {
            WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                let hdc = HDC(wparam.0 as _);
                SetTextColor(hdc, st.colors.text);
                SetBkColor(hdc, st.colors.bg);
                st.bg_brush.0 as isize
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                let hdc = HDC(wparam.0 as _);
                SetTextColor(hdc, st.colors.text);
                SetBkColor(hdc, st.colors.edit_bg);
                st.edit_brush.0 as isize
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                if (ID_ATTR_LABEL..ID_ATTR_LABEL + 4).contains(&id) {
                    // Clicking the label cycles the box like clicking the box itself.
                    let b = item_hwnd(dlg, id - ID_ATTR_LABEL + ID_ATTR_BOX);
                    SendMessageW(b, BM_CLICK, None, None);
                    1
                } else if id == IDOK.0 {
                    let mut out = [None; 4];
                    for (i, v) in out.iter_mut().enumerate() {
                        let s = IsDlgButtonChecked(dlg, ID_ATTR_BOX + i as i32);
                        *v = if s == BST_CHECKED.0 {
                            Some(true)
                        } else if s == BST_UNCHECKED.0 {
                            Some(false)
                        } else {
                            None
                        };
                    }
                    st.result = Some(out);
                    let _ = EndDialog(dlg, 1);
                    1
                } else if id == IDCANCEL.0 {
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
