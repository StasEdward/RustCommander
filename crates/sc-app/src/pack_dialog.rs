//! Alt+F5 dialog: the archive to pack into, its format, the compression, whether to encrypt
//! and whether to move, then OK / F2 Queue / Cancel. Built like the F5 dialog
//! (`copy_dialog`), whose target history it shares.

use crate::copy_dialog::{text_of, theme_control};
use crate::darkmode::DarkMode;
use crate::dialog::{
    BUTTON, COMBO, DialogColors, SS_NOTIFY, STATIC, TemplateItem, item_hwnd, set_item_text,
    template,
};
use sc_core::archive::pack::{Level, PackFormat, with_extension};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, HBRUSH, HDC, HGDIOBJ, SetBkColor, SetTextColor,
};
use windows::Win32::UI::Controls::{
    BST_CHECKED, BST_UNCHECKED, CheckDlgButton, IsDlgButtonChecked,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const ID_PROMPT: i32 = 450;
const ID_TARGET: i32 = 451;
const ID_L_FORMAT: i32 = 452;
/// The format radios: `ID_FORMAT` + the place in `PackFormat::ALL`; their labels + 10.
const ID_FORMAT: i32 = 460;
const ID_L_LEVEL: i32 = 453;
const ID_LEVEL: i32 = 454;
const ID_ENCRYPT: i32 = 455;
const ID_L_ENCRYPT: i32 = 456;
const ID_MOVE: i32 = 457;
const ID_L_MOVE: i32 = 458;
const ID_QUEUE: i32 = 459;
const LABEL: i32 = 10;

const SS_NOPREFIX: u32 = 0x0080;
const SS_ENDELLIPSIS: u32 = 0x4000;

/// What the dialog starts with, and what it gives back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackChoice {
    /// The archive as typed, trimmed.
    pub target: String,
    pub format: PackFormat,
    pub level: Level,
    pub encrypt: bool,
    pub moving: bool,
    /// F2 Queue instead of OK.
    pub queue: bool,
}

/// "Pack "a.txt" to the archive:" / "Pack 3 files, 1 folder to the archive:"
pub fn prompt(single: Option<&str>, files: usize, folders: usize) -> String {
    let text = crate::copy_dialog::prompt_text("Pack", single, files, folders);
    match text.strip_suffix(" to:") {
        Some(start) => format!("{start} to the archive:"),
        None => text,
    }
}

/// The archive offered: in `folder` (with its trailing `\`), named after the one item
/// packed (a file without its extension) or else after the folder the items are in.
pub fn default_target(
    folder: &str,
    single: Option<(&str, bool)>,
    base_name: &str,
    f: PackFormat,
) -> String {
    let name = match single {
        Some((one, true)) => one,
        Some((one, false)) => match one.rfind('.') {
            Some(dot) if dot > 0 => &one[..dot],
            _ => one,
        },
        None if base_name.is_empty() => "archive",
        None => base_name,
    };
    with_extension(&format!("{folder}{name}"), f)
}

struct State<'a> {
    dark: &'a DarkMode,
    colors: DialogColors,
    prompt: &'a str,
    history: &'a [String],
    start: &'a PackChoice,
    bg_brush: HBRUSH,
    edit_brush: HBRUSH,
    result: Option<PackChoice>,
}

/// Shows the dialog modal to `owner`, starting from `start`. None if cancelled.
pub fn show(
    owner: HWND,
    dark: &DarkMode,
    colors: DialogColors,
    prompt: &str,
    history: &[String],
    start: &PackChoice,
) -> Option<PackChoice> {
    // SAFETY: CreateSolidBrush has no preconditions; the brushes are deleted below.
    let (bg_brush, edit_brush) = unsafe {
        (
            CreateSolidBrush(colors.bg),
            CreateSolidBrush(colors.edit_bg),
        )
    };
    let mut state = State {
        dark,
        colors,
        prompt,
        history,
        start,
        bg_brush,
        edit_brush,
        result: None,
    };
    let template = build_template();
    let hook = crate::copy_dialog::f2_queue_hook();
    // SAFETY: a valid DWORD-aligned template; `state` outlives the modal loop, which runs
    // on this thread only.
    unsafe {
        DialogBoxIndirectParamW(
            None,
            template.as_ptr() as *const DLGTEMPLATE,
            Some(owner),
            Some(dlg_proc),
            LPARAM(&raw mut state as isize),
        );
        crate::copy_dialog::f2_queue_off(hook);
        for b in [bg_brush, edit_brush] {
            let _ = DeleteObject(HGDIOBJ(b.0));
        }
    }
    state.result
}

fn build_template() -> Vec<u32> {
    let tab = WS_TABSTOP.0;
    let combo_edit = (CBS_DROPDOWN | CBS_AUTOHSCROLL) as u32 | tab | WS_VSCROLL.0;
    let combo_list = CBS_DROPDOWNLIST as u32 | tab | WS_VSCROLL.0;
    // Turned over by `command`, for a click on the box or on its label, in one place.
    let check = BS_CHECKBOX as u32 | tab;
    let mut items: Vec<TemplateItem> = vec![
        (
            SS_NOPREFIX | SS_ENDELLIPSIS,
            [7, 7, 306, 10],
            ID_PROMPT,
            STATIC,
        ),
        (combo_edit, [7, 19, 306, 120], ID_TARGET, COMBO),
        (0, [7, 41, 40, 10], ID_L_FORMAT, STATIC),
    ];
    // Six radios with labels of their own: a themed radio's text cannot take our colour.
    for (at, x) in (0i32..).zip([50i16, 92, 130, 166, 214, 264]) {
        let group = if at == 0 { WS_GROUP.0 | tab } else { 0 };
        items.push((
            BS_AUTORADIOBUTTON as u32 | group,
            [x, 40, 10, 10],
            ID_FORMAT + at,
            BUTTON,
        ));
        items.push((
            SS_NOTIFY,
            [x + 12, 41, 34, 10],
            ID_FORMAT + LABEL + at,
            STATIC,
        ));
    }
    items.extend([
        (WS_GROUP.0, [7, 58, 48, 10], ID_L_LEVEL, STATIC),
        (combo_list | WS_GROUP.0, [56, 56, 90, 80], ID_LEVEL, COMBO),
        (check, [7, 74, 10, 10], ID_ENCRYPT, BUTTON),
        (SS_NOTIFY, [19, 75, 290, 10], ID_L_ENCRYPT, STATIC),
        (check, [7, 88, 10, 10], ID_MOVE, BUTTON),
        (SS_NOTIFY, [19, 89, 290, 10], ID_L_MOVE, STATIC),
        (
            BS_DEFPUSHBUTTON as u32 | tab | WS_GROUP.0,
            [155, 108, 50, 14],
            IDOK.0,
            BUTTON,
        ),
        (tab, [209, 108, 50, 14], ID_QUEUE, BUTTON),
        (tab, [263, 108, 50, 14], IDCANCEL.0, BUTTON),
    ]);
    template("Pack files", (320, 129), &items)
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
    // SAFETY: GWLP_USERDATA holds the State pointer set in WM_INITDIALOG; it lives on the
    // stack of `show` for the whole modal loop, on this thread only.
    unsafe {
        if msg == WM_INITDIALOG {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, lparam.0);
            crate::copy_dialog::f2_queue_on(dlg, ID_QUEUE);
            crate::util::center_on_owner(dlg);
            init(dlg, &*(lparam.0 as *const State));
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
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                let hdc = HDC(wparam.0 as _);
                SetTextColor(hdc, st.colors.text);
                SetBkColor(hdc, st.colors.edit_bg);
                st.edit_brush.0 as isize
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                // A click (BN_CLICKED, STN_CLICKED); a label also tells when it is enabled or
                // disabled (STN_ENABLE, STN_DISABLE), which is no click.
                let click = wparam.0 >> 16 & 0xFFFF == 0;
                (click && command(dlg, st, id)) as isize
            }
            _ => 0,
        }
    }
}

fn init(dlg: HWND, st: &State) {
    let s = st.start;
    set_item_text(dlg, ID_PROMPT, st.prompt);
    for (id, text) in [
        (ID_L_FORMAT, "Format:"),
        (ID_L_LEVEL, "Compression:"),
        (ID_L_ENCRYPT, "Encrypt with a password (zip and 7z)"),
        (
            ID_L_MOVE,
            "Move to the archive (delete the originals afterwards)",
        ),
        (IDOK.0, "OK"),
        (ID_QUEUE, "F2 Queue"),
        (IDCANCEL.0, "Cancel"),
    ] {
        set_item_text(dlg, id, text);
    }
    for (at, f) in (0..).zip(PackFormat::ALL) {
        set_item_text(dlg, ID_FORMAT + LABEL + at, f.name());
    }
    let target = item_hwnd(dlg, ID_TARGET);
    for h in st.history {
        add_string(target, h);
    }
    set_item_text(dlg, ID_TARGET, &s.target);
    let level = item_hwnd(dlg, ID_LEVEL);
    for l in Level::ALL {
        add_string(level, l.name());
    }
    send(level, CB_SETCURSEL, s.level as usize, 0);
    set_format(dlg, s.format);
    check(dlg, ID_ENCRYPT, s.encrypt && s.format.encrypts());
    check(dlg, ID_MOVE, s.moving);
    let use_dark = st.colors.dark && st.dark.undoc_active();
    let buttons = [IDOK.0, ID_QUEUE, IDCANCEL.0, ID_ENCRYPT, ID_MOVE]
        .into_iter()
        .chain((0..6).map(|at| ID_FORMAT + at));
    for id in buttons {
        theme_control(
            st.dark,
            item_hwnd(dlg, id),
            use_dark,
            w!("DarkMode_Explorer"),
        );
    }
    for id in [ID_TARGET, ID_LEVEL] {
        theme_control(st.dark, item_hwnd(dlg, id), use_dark, w!("DarkMode_CFD"));
    }
    st.dark.apply_to_window(dlg, st.colors.dark);
    send(target, CB_SETEDITSEL, 0, 0xFFFF_0000_u32 as isize);
    // SAFETY: valid HWND.
    unsafe {
        let _ = SetFocus(Some(target));
    }
}

fn command(dlg: HWND, st: &mut State, id: i32) -> bool {
    match id {
        _ if (ID_FORMAT..ID_FORMAT + 6).contains(&id) => on_format(dlg, id - ID_FORMAT),
        _ if (ID_FORMAT + LABEL..ID_FORMAT + LABEL + 6).contains(&id) => {
            on_format(dlg, id - ID_FORMAT - LABEL)
        }
        ID_ENCRYPT | ID_L_ENCRYPT => toggle(dlg, ID_ENCRYPT),
        ID_MOVE | ID_L_MOVE => toggle(dlg, ID_MOVE),
        _ if id == IDOK.0 || id == ID_QUEUE => {
            let format = current_format(dlg);
            let level = send(item_hwnd(dlg, ID_LEVEL), CB_GETCURSEL, 0, 0);
            st.result = Some(PackChoice {
                target: text_of(item_hwnd(dlg, ID_TARGET)).trim().to_string(),
                format,
                level: usize::try_from(level)
                    .ok()
                    .and_then(|l| Level::ALL.get(l).copied())
                    .unwrap_or_default(),
                encrypt: format.encrypts() && checked(dlg, ID_ENCRYPT),
                moving: checked(dlg, ID_MOVE),
                queue: id == ID_QUEUE,
            });
            end(dlg, 1);
        }
        _ if id == IDCANCEL.0 => end(dlg, 0),
        _ => return false,
    }
    true
}

/// Another format: its extension in the typed name, and what it allows.
fn on_format(dlg: HWND, at: i32) {
    let Some(&format) = usize::try_from(at)
        .ok()
        .and_then(|a| PackFormat::ALL.get(a))
    else {
        return;
    };
    set_format(dlg, format);
    let typed = text_of(item_hwnd(dlg, ID_TARGET));
    if !typed.trim().is_empty() {
        set_item_text(dlg, ID_TARGET, &with_extension(typed.trim(), format));
    }
}

fn set_format(dlg: HWND, format: PackFormat) {
    for (at, f) in (0..).zip(PackFormat::ALL) {
        check(dlg, ID_FORMAT + at, f == format);
    }
    // SAFETY: valid HWNDs.
    unsafe {
        let _ = EnableWindow(item_hwnd(dlg, ID_LEVEL), format.compresses());
        for id in [ID_ENCRYPT, ID_L_ENCRYPT] {
            let _ = EnableWindow(item_hwnd(dlg, id), format.encrypts());
        }
    }
    if !format.encrypts() {
        check(dlg, ID_ENCRYPT, false);
    }
}

fn current_format(dlg: HWND) -> PackFormat {
    (0..6)
        .zip(PackFormat::ALL)
        .find(|(at, _)| checked(dlg, ID_FORMAT + at))
        .map_or_else(PackFormat::default, |(_, f)| f)
}

fn toggle(dlg: HWND, id: i32) {
    // A label of a disabled box (Encrypt, for a tar) does nothing.
    // SAFETY: valid HWND.
    if !unsafe { IsWindowEnabled(item_hwnd(dlg, id)) }.as_bool() {
        return;
    }
    check(dlg, id, !checked(dlg, id));
}

fn check(dlg: HWND, id: i32, on: bool) {
    // SAFETY: valid dialog HWND.
    unsafe {
        let _ = CheckDlgButton(dlg, id, if on { BST_CHECKED } else { BST_UNCHECKED });
    }
}

fn checked(dlg: HWND, id: i32) -> bool {
    // SAFETY: valid dialog HWND.
    unsafe { IsDlgButtonChecked(dlg, id) == BST_CHECKED.0 }
}

fn end(dlg: HWND, code: isize) {
    // SAFETY: valid dialog HWND.
    unsafe {
        let _ = EndDialog(dlg, code);
    }
}

fn add_string(combo: HWND, text: &str) {
    let w: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    send(combo, CB_ADDSTRING, 0, w.as_ptr() as isize);
}

fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: plain values, or pointers to locals that outlive the call.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))).0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_says_where_to() {
        assert_eq!(
            prompt(Some("a.txt"), 1, 0),
            "Pack \"a.txt\" to the archive:"
        );
        assert_eq!(prompt(None, 3, 1), "Pack 3 files, 1 folder to the archive:");
    }

    #[test]
    fn the_archive_offered_is_named_after_what_is_packed() {
        let f = |single, base, format| default_target(r"D:\Backup\", single, base, format);
        assert_eq!(
            f(Some(("Photos", true)), "x", PackFormat::Zip),
            r"D:\Backup\Photos.zip"
        );
        assert_eq!(
            f(Some(("report.pdf", false)), "x", PackFormat::SevenZ),
            r"D:\Backup\report.7z"
        );
        assert_eq!(
            f(Some((".config", false)), "x", PackFormat::Tar),
            r"D:\Backup\.config.tar"
        );
        assert_eq!(
            f(Some(("my.photos", true)), "x", PackFormat::Zip),
            r"D:\Backup\my.photos.zip"
        );
        assert_eq!(f(None, "Work", PackFormat::TarGz), r"D:\Backup\Work.tar.gz");
        assert_eq!(f(None, "", PackFormat::Zip), r"D:\Backup\archive.zip");
    }
}
