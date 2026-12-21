//! F5/F6 dialog, Total Commander style: target with history, file mask, overwrite mode,
//! and OK / F2 Queue / Cancel. Built from an in-memory template and themed like the other
//! dialogs in `dialog.rs`.

use crate::darkmode::DarkMode;
use crate::dialog::{
    BUTTON, COMBO, DialogColors, EDIT, STATIC, TemplateItem, item_hwnd, set_item_text, template,
};
use sc_core::copy::{OverwriteMode, Target};
use sc_core::path::WPath;
use sc_core::sort::starts_with_ignore_case;
use std::cell::Cell;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, HBRUSH, HDC, HGDIOBJ, SetBkColor, SetTextColor,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Controls::{COMBOBOXINFO, GetComboBoxInfo, SetWindowTheme};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_F2};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const ID_PROMPT: i32 = 400;
const ID_TARGET: i32 = 401;
const ID_L_MASK: i32 = 402;
const ID_MASK: i32 = 403;
const ID_L_MODE: i32 = 404;
const ID_MODE: i32 = 405;
const ID_QUEUE: i32 = 406;

const SS_NOPREFIX: u32 = 0x0080;
const SS_ENDELLIPSIS: u32 = 0x4000;

/// Default "Only files of this type" mask.
pub const DEFAULT_MASK: &str = "*.*";

/// Overwrite modes in dialog order (the `OverwriteMode` order) with their labels.
const MODES: [(OverwriteMode, &str); 5] = [
    (OverwriteMode::Ask, "Ask"),
    (OverwriteMode::OverwriteAll, "Overwrite all"),
    (OverwriteMode::SkipAll, "Skip all"),
    (OverwriteMode::OverwriteOlder, "Overwrite older"),
    (OverwriteMode::RenameAll, "Rename automatically"),
];

pub struct CopyDialogInit<'a> {
    pub title: &'a str,
    pub prompt: &'a str,
    pub target: &'a str,
    /// Earlier targets, most recent first.
    pub history: &'a [String],
    pub mask: &'a str,
    pub mode: OverwriteMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyDialogResult {
    /// Target as typed, trimmed.
    pub target: String,
    /// File mask, trimmed; `*.*` when left empty.
    pub mask: String,
    pub mode: OverwriteMode,
    /// F2 Queue instead of OK.
    pub queue: bool,
}

/// Prompt line: `Copy "name" to:` for one item, else `Copy 3 files, 1 folder to:`.
pub fn prompt_text(verb: &str, single: Option<&str>, files: usize, folders: usize) -> String {
    if let Some(name) = single {
        return format!("{verb} \"{name}\" to:");
    }
    let count =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let parts: Vec<String> = [
        (files > 0).then(|| count(files, "file", "files")),
        (folders > 0).then(|| count(folders, "folder", "folders")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        format!("{verb} to:")
    } else {
        format!("{verb} {} to:", parts.join(", "))
    }
}

/// A folder as F5/F6 shows it: with a trailing `\`, which means "into this folder".
pub fn folder_text(path: &str) -> String {
    // A folder of a server: `nas:/home`.
    let sep = if path.find(":/").is_some_and(|at| at > 1) {
        '/'
    } else {
        '\\'
    };
    if path.ends_with(sep) {
        path.to_string()
    } else {
        format!("{path}{sep}")
    }
}

/// The target as the user meant it, where text could not carry it. The dialog edits text,
/// and a path holding unpaired UTF-16 surrogates (legal in NTFS names) comes back with
/// U+FFFD in their place: copying there would create a new folder next to the one shown.
/// An untouched default target (`typed` is `default` as the dialog showed it) is the
/// folder itself; any other target that holds U+FFFD is refused.
pub fn exact_target(
    target: Target,
    typed: &str,
    default: Option<&WPath>,
) -> Result<Target, String> {
    if let (Some(shown), Target::Into(_)) = (default, &target)
        && typed.trim() == folder_text(&shown.to_string())
    {
        return Ok(Target::Into(shown.clone()));
    }
    let path = match &target {
        Target::Into(p) | Target::As(p) => p,
        Target::Mirror { to, .. } => to,
    };
    if path.as_wide().contains(&0xFFFD) {
        return Err("the target path holds characters that cannot be typed \
                    (unpaired UTF-16 surrogates); pick the folder in the other panel"
            .to_string());
    }
    Ok(target)
}

/// Makes a relative target that contains a separator absolute against `base` (the source
/// folder): `sub\x` and `sub\` go under `base`, `\x` goes under its root, `.` and `..` work
/// too. Full paths, plain names (handled by `resolve_target`) and anything else are returned
/// trimmed but otherwise unchanged. A trailing separator is kept: it means "into a folder".
pub fn absolutize(input: &str, base: &WPath) -> String {
    let t = input.trim();
    let is_sep = |c: char| c == '\\' || c == '/';
    if t.is_empty() || WPath::parse(t).is_some() || t.contains(':') {
        return t.to_string();
    }
    let mut chars = t.chars();
    let (first, second) = (chars.next(), chars.next());
    if first.is_some_and(is_sep) {
        if second.is_some_and(is_sep) {
            return t.to_string(); // an incomplete UNC path: let resolve_target refuse it
        }
        let root = base.root().to_string_lossy();
        return format!("{}\\{}", root.trim_end_matches('\\'), &t[1..]);
    }
    if t.contains(is_sep) || t == "." || t == ".." {
        let base = base.to_string_lossy();
        return format!("{}\\{t}", base.trim_end_matches('\\'));
    }
    t.to_string()
}

/// For one item: a plain-name target that differs from its name only in case is a rename
/// (`Some(new name)`); everything else is `None`.
pub fn case_only_rename(target: &str, names: &[Vec<u16>]) -> Option<Vec<u16>> {
    let [name] = names else {
        return None;
    };
    let t = target.trim();
    if t.is_empty() || t.contains(['\\', '/', ':']) {
        return None;
    }
    let new: Vec<u16> = t.encode_utf16().collect();
    (new != *name && new.len() == name.len() && starts_with_ignore_case(&new, name)).then_some(new)
}

struct State<'a> {
    dark: &'a DarkMode,
    colors: DialogColors,
    init: &'a CopyDialogInit<'a>,
    bg_brush: HBRUSH,
    edit_brush: HBRUSH,
    result: Option<CopyDialogResult>,
}

thread_local! {
    /// The open copy or pack dialog and the id of its Queue button (for the F2 hook); a
    /// null dialog when none is open.
    static OPEN_DIALOG: Cell<(isize, i32)> = const { Cell::new((0, 0)) };
}

/// Shows the dialog modal to `owner`. Returns None if cancelled.
pub fn show(
    owner: HWND,
    dark: &DarkMode,
    colors: DialogColors,
    init: &CopyDialogInit,
) -> Option<CopyDialogResult> {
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
        init,
        bg_brush,
        edit_brush,
        result: None,
    };
    let template = build_template(init.title);
    // SAFETY: the hook is thread-local and removed before returning; the template is a
    // valid DWORD-aligned DLGTEMPLATE and `state` outlives the modal loop, which runs on
    // this thread only.
    unsafe {
        let hook = f2_queue_hook();
        DialogBoxIndirectParamW(
            None,
            template.as_ptr() as *const DLGTEMPLATE,
            Some(owner),
            Some(dlg_proc),
            LPARAM(&mut state as *mut State as isize),
        );
        f2_queue_off(hook);
        let _ = DeleteObject(HGDIOBJ(bg_brush.0));
        let _ = DeleteObject(HGDIOBJ(edit_brush.0));
    }
    state.result
}

fn build_template(title: &str) -> Vec<u32> {
    let combo_edit = (CBS_DROPDOWN | CBS_AUTOHSCROLL) as u32 | WS_TABSTOP.0 | WS_VSCROLL.0;
    let combo_list = CBS_DROPDOWNLIST as u32 | WS_TABSTOP.0 | WS_VSCROLL.0;
    let edit = ES_AUTOHSCROLL as u32 | WS_BORDER.0 | WS_TABSTOP.0;
    let items: &[TemplateItem] = &[
        // The prompt holds a file name: no '&' mnemonics, and an ellipsis when too long.
        (
            SS_NOPREFIX | SS_ENDELLIPSIS,
            [7, 7, 286, 10],
            ID_PROMPT,
            STATIC,
        ),
        (combo_edit, [7, 19, 286, 120], ID_TARGET, COMBO),
        (0, [7, 41, 90, 10], ID_L_MASK, STATIC),
        (edit, [100, 39, 193, 12], ID_MASK, EDIT),
        (0, [7, 58, 90, 10], ID_L_MODE, STATIC),
        (combo_list, [100, 56, 193, 90], ID_MODE, COMBO),
        (
            BS_DEFPUSHBUTTON as u32 | WS_TABSTOP.0,
            [135, 78, 50, 14],
            IDOK.0,
            BUTTON,
        ),
        (WS_TABSTOP.0, [189, 78, 50, 14], ID_QUEUE, BUTTON),
        (WS_TABSTOP.0, [243, 78, 50, 14], IDCANCEL.0, BUTTON),
    ];
    template(title, (300, 99), items)
}

/// Installs the F2 hook of this thread for a dialog about to run (`f2_queue_on` names it).
pub(crate) fn f2_queue_hook() -> Option<HHOOK> {
    // SAFETY: a hook of this thread only, taken off by `f2_queue_off`.
    unsafe { SetWindowsHookExW(WH_MSGFILTER, Some(f2_hook), None, GetCurrentThreadId()).ok() }
}

/// F2 in `dlg` presses its button `queue`. Called from its WM_INITDIALOG.
pub(crate) fn f2_queue_on(dlg: HWND, queue: i32) {
    OPEN_DIALOG.with(|d| d.set((dlg.0 as isize, queue)));
}

/// Takes the hook off once the dialog has ended.
pub(crate) fn f2_queue_off(hook: Option<HHOOK>) {
    OPEN_DIALOG.with(|d| d.set((0, 0)));
    if let Some(h) = hook {
        // SAFETY: the hook `f2_queue_hook` set on this thread.
        unsafe {
            let _ = UnhookWindowsHookEx(h);
        }
    }
}

/// F2 anywhere in the dialog (whatever control has focus) means Queue. A message filter
/// hook sees every message of the dialog's modal loop before the focused control does.
unsafe extern "system" fn f2_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows, which would end the process (see `crash`).
    crate::crash::guard(LRESULT(0), || unsafe {
        f2_hook_unguarded(code, wparam, lparam)
    })
}

/// The body of `f2_hook`, run under its panic guard.
unsafe fn f2_hook_unguarded(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: for WH_MSGFILTER, lparam points to the MSG being dispatched (valid for the
    // call); the dialog HWND was stored by dlg_proc on this thread.
    unsafe {
        if code == MSGF_DIALOGBOX as i32 && lparam.0 != 0 {
            let msg = &*(lparam.0 as *const MSG);
            let (dlg, queue) = OPEN_DIALOG.with(Cell::get);
            let dlg = HWND(dlg as _);
            if msg.message == WM_KEYDOWN
                && msg.wParam.0 == usize::from(VK_F2.0)
                && !dlg.is_invalid()
                && (msg.hwnd == dlg || IsChild(dlg, msg.hwnd).as_bool())
            {
                let _ = PostMessageW(Some(dlg), WM_COMMAND, WPARAM(queue as usize), LPARAM(0));
                return LRESULT(1);
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}

pub(crate) fn text_of(h: HWND) -> String {
    // SAFETY: valid HWND; the buffer is sized from the reported length.
    unsafe {
        let len = GetWindowTextLengthW(h).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let n = GetWindowTextW(h, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n.min(len)])
    }
}

/// Dark or light theme for one control; for a combo box its dropdown list too.
pub(crate) fn theme_control(dark: &DarkMode, h: HWND, use_dark: bool, dark_theme: PCWSTR) {
    // SAFETY: valid HWNDs; theme names are static. Failure keeps the light look, which is
    // the documented fallback.
    unsafe {
        dark.allow_dark_for_window(h, use_dark);
        if use_dark {
            let _ = SetWindowTheme(h, dark_theme, PCWSTR::null());
        }
        let mut cbi = COMBOBOXINFO {
            cbSize: size_of::<COMBOBOXINFO>() as u32,
            ..Default::default()
        };
        if GetComboBoxInfo(h, &mut cbi).is_ok() && !cbi.hwndList.is_invalid() {
            dark.allow_dark_for_window(cbi.hwndList, use_dark);
            if use_dark {
                let _ = SetWindowTheme(cbi.hwndList, w!("DarkMode_Explorer"), PCWSTR::null());
            }
        }
    }
}

pub(crate) fn add_string(combo: HWND, s: &str) {
    let w: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
    // SAFETY: NUL-terminated text for the duration of the call.
    unsafe {
        SendMessageW(
            combo,
            CB_ADDSTRING,
            Some(WPARAM(0)),
            Some(LPARAM(w.as_ptr() as isize)),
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
    // SAFETY: GWLP_USERDATA holds the State pointer set in WM_INITDIALOG; it lives on the
    // stack of `show` for the whole modal loop. Single-threaded access.
    unsafe {
        if msg == WM_INITDIALOG {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, lparam.0);
            crate::util::center_on_owner(dlg);
            f2_queue_on(dlg, ID_QUEUE);
            let st = &*(lparam.0 as *const State);
            let init = st.init;
            set_item_text(dlg, ID_PROMPT, init.prompt);
            set_item_text(dlg, ID_L_MASK, "Only files of this type:");
            set_item_text(dlg, ID_L_MODE, "If the file exists:");
            set_item_text(dlg, IDOK.0, "OK");
            set_item_text(dlg, ID_QUEUE, "F2 Queue");
            set_item_text(dlg, IDCANCEL.0, "Cancel");
            let target = item_hwnd(dlg, ID_TARGET);
            for h in init.history {
                add_string(target, h);
            }
            set_item_text(dlg, ID_TARGET, init.target);
            set_item_text(dlg, ID_MASK, init.mask);
            let mode = item_hwnd(dlg, ID_MODE);
            for (i, (m, label)) in MODES.iter().enumerate() {
                add_string(mode, label);
                if *m == init.mode {
                    SendMessageW(mode, CB_SETCURSEL, Some(WPARAM(i)), None);
                }
            }
            let use_dark = st.colors.dark && st.dark.undoc_active();
            for (id, theme) in [
                (IDOK.0, w!("DarkMode_Explorer")),
                (ID_QUEUE, w!("DarkMode_Explorer")),
                (IDCANCEL.0, w!("DarkMode_Explorer")),
                (ID_TARGET, w!("DarkMode_CFD")),
                (ID_MASK, w!("DarkMode_CFD")),
                (ID_MODE, w!("DarkMode_CFD")),
            ] {
                theme_control(st.dark, item_hwnd(dlg, id), use_dark, theme);
            }
            st.dark.apply_to_window(dlg, st.colors.dark);
            // Whole target selected, so typing replaces it (like the old input box).
            SendMessageW(
                target,
                CB_SETEDITSEL,
                Some(WPARAM(0)),
                Some(LPARAM(0xFFFF_0000)),
            );
            let _ = SetFocus(Some(target));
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
                if id == IDOK.0 || id == ID_QUEUE {
                    let sel = SendMessageW(item_hwnd(dlg, ID_MODE), CB_GETCURSEL, None, None).0;
                    let mask = text_of(item_hwnd(dlg, ID_MASK)).trim().to_string();
                    st.result = Some(CopyDialogResult {
                        target: text_of(item_hwnd(dlg, ID_TARGET)).trim().to_string(),
                        mask: if mask.is_empty() {
                            DEFAULT_MASK.to_string()
                        } else {
                            mask
                        },
                        mode: MODES.get(sel.max(0) as usize).map_or(st.init.mode, |m| m.0),
                        queue: id == ID_QUEUE,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn wp(s: &str) -> WPath {
        WPath::parse(s).unwrap()
    }

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    /// `C:\x\ab` with an unpaired surrogate between `a` and `b`: a legal NTFS name that
    /// text cannot carry.
    fn odd_folder() -> WPath {
        wp(r"C:\x").join(&[u16::from(b'a'), 0xD800, u16::from(b'b')])
    }

    #[test]
    fn untouched_default_target_is_the_folder_shown() {
        let shown = odd_folder();
        let text = folder_text(&shown.to_string());
        let lossy = WPath::parse(text.trim_end_matches('\\')).unwrap();
        let got = exact_target(Target::Into(lossy), &text, Some(&shown));
        assert_eq!(got, Ok(Target::Into(shown)));
    }

    #[test]
    fn edited_target_that_lost_characters_is_refused() {
        let shown = odd_folder();
        let typed = format!("{}\\sub\\", shown);
        let lossy = WPath::parse(typed.trim_end_matches('\\')).unwrap();
        assert!(exact_target(Target::Into(lossy.clone()), &typed, Some(&shown)).is_err());
        assert!(exact_target(Target::As(lossy), &typed, None).is_err());
    }

    #[test]
    fn ordinary_targets_pass_unchanged() {
        let t = Target::Into(wp(r"D:\dest"));
        assert_eq!(exact_target(t.clone(), r"D:\dest\", None), Ok(t.clone()));
        let shown = wp(r"D:\dest");
        assert_eq!(exact_target(t.clone(), r"D:\dest\", Some(&shown)), Ok(t));
        let renamed = Target::As(wp(r"C:\x\new.txt"));
        assert_eq!(
            exact_target(renamed.clone(), "new.txt", Some(&shown)),
            Ok(renamed)
        );
    }

    #[test]
    fn prompt_counts_and_plurals() {
        assert_eq!(
            prompt_text("Copy", None, 3, 1),
            "Copy 3 files, 1 folder to:"
        );
        assert_eq!(
            prompt_text("Move", None, 1, 2),
            "Move 1 file, 2 folders to:"
        );
        assert_eq!(prompt_text("Copy", None, 2, 0), "Copy 2 files to:");
        assert_eq!(prompt_text("Copy", None, 0, 2), "Copy 2 folders to:");
        assert_eq!(
            prompt_text("Copy", Some("a b.txt"), 1, 0),
            "Copy \"a b.txt\" to:"
        );
    }

    #[test]
    fn modes_follow_overwrite_mode_order() {
        let order: Vec<OverwriteMode> = MODES.iter().map(|m| m.0).collect();
        assert_eq!(
            order,
            [
                OverwriteMode::Ask,
                OverwriteMode::OverwriteAll,
                OverwriteMode::SkipAll,
                OverwriteMode::OverwriteOlder,
                OverwriteMode::RenameAll,
            ]
        );
        assert_eq!(MODES[0].0, OverwriteMode::default());
    }

    #[test]
    fn absolutize_relative_targets() {
        let base = wp(r"C:\src\dir");
        assert_eq!(absolutize(r"sub\x", &base), r"C:\src\dir\sub\x");
        assert_eq!(absolutize(r" sub\ ", &base), r"C:\src\dir\sub\");
        assert_eq!(absolutize("sub/x", &base), r"C:\src\dir\sub/x");
        assert_eq!(absolutize(r"..\other", &base), r"C:\src\dir\..\other");
        assert_eq!(absolutize("..", &base), r"C:\src\dir\..");
        assert_eq!(absolutize(r"\top", &base), r"C:\top");
        assert_eq!(absolutize(r"sub\x", &wp(r"D:\")), r"D:\sub\x");
        // Unchanged: full paths, plain names, drive-relative and broken input.
        assert_eq!(absolutize(r"D:\Backup\", &base), r"D:\Backup\");
        assert_eq!(absolutize(r"\\srv\share\x", &base), r"\\srv\share\x");
        assert_eq!(absolutize("name.txt", &base), "name.txt");
        assert_eq!(absolutize(r"C:foo\x", &base), r"C:foo\x");
        assert_eq!(absolutize(r"\\srv", &base), r"\\srv");
        // The joined result parses back to the expected folder.
        assert_eq!(
            WPath::parse(&absolutize(r"..\other", &base)),
            Some(wp(r"C:\src\other"))
        );
    }

    #[test]
    fn case_only_rename_rules() {
        let one = vec![w("Readme.txt")];
        assert_eq!(case_only_rename("README.TXT", &one), Some(w("README.TXT")));
        assert_eq!(case_only_rename("Readme.txt", &one), None); // identical
        assert_eq!(case_only_rename("Other.txt", &one), None);
        assert_eq!(case_only_rename(r"x\README.TXT", &one), None);
        let two = vec![w("a"), w("b")];
        assert_eq!(case_only_rename("A", &two), None);
    }
}
