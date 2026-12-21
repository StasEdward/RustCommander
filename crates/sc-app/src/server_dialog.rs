//! The list of the user's SSH servers: names on the left, the fields of the selected one on
//! the right. What is typed goes into the selected server at once.

use crate::copy_dialog::{text_of, theme_control};
use crate::darkmode::DarkMode;
use crate::dialog::{
    BUTTON, DialogColors, EDIT, LISTBOX, STATIC, TemplateItem, item_hwnd, set_item_text, template,
};
use crate::theme::{DARK, LIGHT};
use crate::util::scale;
use sc_core::remote::{MAX_SERVERS, Server};
use sc_shell::pick::{self, Pick};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteObject, DrawTextW, FillRect, HBRUSH, HDC, HGDIOBJ, SetBkColor, SetBkMode, SetTextColor,
    TRANSPARENT,
};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_SELECTED};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const ID_LIST: i32 = 600;
const ID_ADD: i32 = 601;
const ID_DELETE: i32 = 602;
const ID_NAME: i32 = 610;
const ID_HOST: i32 = 611;
const ID_USER: i32 = 612;
const ID_PORT: i32 = 613;
const ID_KEY: i32 = 614;
const ID_PICK_KEY: i32 = 620;
/// Labels: `ID_LABEL` + the row.
const ID_LABEL: i32 = 630;
const ID_HINT: i32 = 640;

/// Height of a row of the list, in 96-DPI pixels.
const ROW_HEIGHT: i32 = 18;

const FIELDS: [(i32, &str); 5] = [
    (ID_NAME, "Name:"),
    (ID_HOST, "Address:"),
    (ID_USER, "User:"),
    (ID_PORT, "Port:"),
    (ID_KEY, "Key file:"),
];

const HINT: &str = "Only the address is needed. Passwords are not kept: ssh asks for them. \
     The hosts of your .ssh\\config are in the menu anyway.";

struct State<'a> {
    dark: &'a DarkMode,
    colors: DialogColors,
    servers: Vec<Server>,
    /// The port as typed, per server: it may not be a number.
    ports: Vec<String>,
    selected: usize,
    /// The fields are being filled in by us, not typed into.
    filling: bool,
    bg_brush: HBRUSH,
    edit_brush: HBRUSH,
    done: bool,
}

/// The servers as they are after editing, or None if cancelled.
pub fn show(
    owner: HWND,
    dark: &DarkMode,
    colors: DialogColors,
    servers: &[Server],
) -> Option<Vec<Server>> {
    // SAFETY: CreateSolidBrush has no preconditions; the brushes are deleted below.
    let (bg_brush, edit_brush) = unsafe {
        (
            CreateSolidBrush(colors.bg),
            CreateSolidBrush(colors.edit_bg),
        )
    };
    let port = |s: &Server| s.port.map(|p| p.to_string()).unwrap_or_default();
    let mut state = State {
        dark,
        colors,
        ports: servers.iter().map(port).collect(),
        servers: servers.to_vec(),
        selected: 0,
        filling: false,
        bg_brush,
        edit_brush,
        done: false,
    };
    if state.servers.is_empty() {
        state.servers.push(Server::default());
        state.ports.push(String::new());
    }
    let template = build_template();
    // SAFETY: the template is a valid DWORD-aligned DLGTEMPLATE; `state` outlives the modal
    // loop, which runs on this thread only.
    unsafe {
        DialogBoxIndirectParamW(
            None,
            template.as_ptr() as *const DLGTEMPLATE,
            Some(owner),
            Some(dlg_proc),
            LPARAM(&raw mut state as isize),
        );
        for b in [bg_brush, edit_brush] {
            let _ = DeleteObject(HGDIOBJ(b.0));
        }
    }
    // One added and left empty is none.
    state.done.then(|| {
        state
            .servers
            .into_iter()
            .filter(|s| s.problem().is_none())
            .collect()
    })
}

fn build_template() -> Vec<u32> {
    let tab = WS_TABSTOP.0;
    let list = (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_HASSTRINGS | LBS_OWNERDRAWFIXED) as u32
        | WS_BORDER.0
        | WS_VSCROLL.0
        | tab;
    let edit = ES_AUTOHSCROLL as u32 | WS_BORDER.0 | tab;
    let mut items: Vec<TemplateItem> = vec![
        (list, [7, 7, 92, 84], ID_LIST, LISTBOX),
        (tab, [7, 95, 44, 14], ID_ADD, BUTTON),
        (tab, [55, 95, 44, 14], ID_DELETE, BUTTON),
    ];
    for (row, (id, _)) in FIELDS.iter().enumerate() {
        let y = 8 + row as i16 * 17;
        items.push((0, [107, y + 2, 42, 10], ID_LABEL + row as i32, STATIC));
        let width = match *id {
            ID_PORT => 40,
            ID_KEY => 121,
            _ => 144,
        };
        items.push((edit, [150, y, width, 12], *id, EDIT));
        if *id == ID_KEY {
            items.push((tab, [274, y - 1, 20, 14], ID_PICK_KEY, BUTTON));
        }
    }
    items.extend([
        (0x0080, [107, 95, 187, 26], ID_HINT, STATIC), // SS_NOPREFIX
        (
            BS_DEFPUSHBUTTON as u32 | tab,
            [190, 128, 50, 14],
            IDOK.0,
            BUTTON,
        ),
        (tab, [244, 128, 50, 14], IDCANCEL.0, BUTTON),
    ]);
    template("SSH Servers", (301, 149), &items)
}

fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: plain values, or pointers to locals that outlive the call.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))).0 }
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
    // the stack of `show` for the whole modal loop and is used on this thread only. Handlers
    // keep no reference over a call that sends the dialog messages (see `with`).
    unsafe {
        if msg == WM_INITDIALOG {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, lparam.0);
            crate::util::center_on_owner(dlg);
            let st = &*(lparam.0 as *const State);
            init(dlg, st.dark, st.colors.dark);
            return 0; // focus set ourselves
        }
        let ptr = GetWindowLongPtrW(dlg, GWLP_USERDATA) as *const State;
        if ptr.is_null() {
            return 0;
        }
        match msg {
            WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                let st = &*ptr;
                let hdc = HDC(wparam.0 as _);
                SetTextColor(hdc, st.colors.text);
                SetBkColor(hdc, st.colors.bg);
                st.bg_brush.0 as isize
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                let st = &*ptr;
                let hdc = HDC(wparam.0 as _);
                SetTextColor(hdc, st.colors.text);
                SetBkColor(hdc, st.colors.edit_bg);
                st.edit_brush.0 as isize
            }
            WM_DRAWITEM if wparam.0 == ID_LIST as usize => {
                (*ptr).draw_item(&*(lparam.0 as *const DRAWITEMSTRUCT));
                1
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                let code = (wparam.0 >> 16) as u32 & 0xFFFF;
                command(dlg, id, code) as isize
            }
            _ => 0,
        }
    }
}

/// Runs `f` on the dialog's state. `f` makes no calls that send the dialog messages.
fn with<R>(dlg: HWND, f: impl FnOnce(&mut State<'_>) -> R) -> R {
    // SAFETY: the pointer set in WM_INITDIALOG, valid while the dialog lives; no other
    // reference exists while `f` runs.
    unsafe { f(&mut *(GetWindowLongPtrW(dlg, GWLP_USERDATA) as *mut State<'_>)) }
}

fn init(dlg: HWND, dark: &DarkMode, is_dark: bool) {
    for (id, text) in [
        (ID_ADD, "&Add"),
        (ID_DELETE, "&Delete"),
        (ID_PICK_KEY, ">>"),
        (ID_HINT, HINT),
        (IDOK.0, "OK"),
        (IDCANCEL.0, "Cancel"),
    ] {
        set_item_text(dlg, id, text);
    }
    for (row, (_, label)) in FIELDS.iter().enumerate() {
        set_item_text(dlg, ID_LABEL + row as i32, label);
    }
    let use_dark = is_dark && dark.undoc_active();
    let plain = [ID_LIST, ID_ADD, ID_DELETE, ID_PICK_KEY, IDOK.0, IDCANCEL.0]
        .map(|id| (id, w!("DarkMode_Explorer")));
    let edits = FIELDS.map(|(id, _)| (id, w!("DarkMode_CFD")));
    for (id, theme) in plain.into_iter().chain(edits) {
        theme_control(dark, item_hwnd(dlg, id), use_dark, theme);
    }
    dark.apply_to_window(dlg, is_dark);
    // SAFETY: valid HWND.
    let dpi = unsafe { GetDpiForWindow(dlg) };
    let height = scale(ROW_HEIGHT, dpi) as isize;
    send(item_hwnd(dlg, ID_LIST), LB_SETITEMHEIGHT, 0, height);
    fill_list(dlg, 0);
    // SAFETY: valid HWND.
    unsafe {
        let _ = SetFocus(Some(item_hwnd(dlg, ID_NAME)));
    }
}

impl State<'_> {
    /// Paints a row of the list: Windows would paint the selected one white on white in the
    /// dark theme.
    fn draw_item(&self, d: &DRAWITEMSTRUCT) {
        let palette = if self.colors.dark { DARK } else { LIGHT };
        let (bg, fg) = if d.itemState.0 & ODS_SELECTED.0 != 0 {
            (palette.active_bg, palette.active_text)
        } else {
            (self.colors.edit_bg, self.colors.text)
        };
        let mut rc = d.rcItem;
        let text = self.servers.get(d.itemID as usize).map(caption);
        let mut text: Vec<u16> = text.unwrap_or_default().encode_utf16().collect();
        // SAFETY: the DC is the list box's for this message; the brush is deleted here.
        unsafe {
            let brush = CreateSolidBrush(bg);
            FillRect(d.hDC, &rc, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            if text.is_empty() {
                return;
            }
            SetBkMode(d.hDC, TRANSPARENT);
            SetTextColor(d.hDC, fg);
            rc.left += 4;
            DrawTextW(
                d.hDC,
                &mut text,
                &mut rc,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
        }
    }
}

fn caption(s: &Server) -> String {
    match s.label() {
        "" => "(new)".to_string(),
        l => l.to_string(),
    }
}

/// Fills the list anew and selects server `select`.
fn fill_list(dlg: HWND, select: usize) {
    let (captions, selected) = with(dlg, |st| {
        st.selected = select.min(st.servers.len().saturating_sub(1));
        let captions: Vec<String> = st.servers.iter().map(caption).collect();
        (captions, st.selected)
    });
    let list = item_hwnd(dlg, ID_LIST);
    send(list, LB_RESETCONTENT, 0, 0);
    for c in &captions {
        let text: Vec<u16> = c.encode_utf16().chain(Some(0)).collect();
        send(list, LB_ADDSTRING, 0, text.as_ptr() as isize);
    }
    send(list, LB_SETCURSEL, selected, 0);
    fill_fields(dlg);
}

/// The caption of the selected server changed.
fn refresh_caption(dlg: HWND) {
    let (caption, at) = with(dlg, |st| {
        (st.servers.get(st.selected).map(caption), st.selected)
    });
    let Some(caption) = caption else {
        return;
    };
    let list = item_hwnd(dlg, ID_LIST);
    let text: Vec<u16> = caption.encode_utf16().chain(Some(0)).collect();
    send(list, WM_SETREDRAW, 0, 0);
    send(list, LB_DELETESTRING, at, 0);
    send(list, LB_INSERTSTRING, at, text.as_ptr() as isize);
    send(list, LB_SETCURSEL, at, 0);
    send(list, WM_SETREDRAW, 1, 0);
    // SAFETY: valid HWND.
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(list), None, true);
    }
}

fn fill_fields(dlg: HWND) {
    let (server, port, count) = with(dlg, |st| {
        st.filling = true;
        (
            st.servers.get(st.selected).cloned(),
            st.ports.get(st.selected).cloned().unwrap_or_default(),
            st.servers.len(),
        )
    });
    let on = server.is_some();
    let s = server.unwrap_or_default();
    for (id, text) in [
        (ID_NAME, &s.name),
        (ID_HOST, &s.host),
        (ID_USER, &s.user),
        (ID_PORT, &port),
        (ID_KEY, &s.key),
    ] {
        set_item_text(dlg, id, text);
        enable(dlg, id, on);
    }
    enable(dlg, ID_PICK_KEY, on);
    enable(dlg, ID_DELETE, on);
    enable(dlg, ID_ADD, count < MAX_SERVERS);
    with(dlg, |st| st.filling = false);
}

fn enable(dlg: HWND, id: i32, on: bool) {
    let h = item_hwnd(dlg, id);
    // SAFETY: valid HWNDs. A control that has the focus passes it on before it is disabled,
    // or the keyboard would be dead.
    unsafe {
        if !on && GetFocus() == h {
            let _ = SetFocus(Some(item_hwnd(dlg, ID_ADD)));
        }
        let _ = EnableWindow(h, on);
    }
}

/// Why the list cannot be taken as it is: the server and the field to look at, and the
/// reason. One left wholly empty is fine: it is dropped.
fn problem(servers: &[Server], ports: &[String]) -> Option<(usize, i32, &'static str)> {
    servers
        .iter()
        .zip(ports)
        .enumerate()
        .find_map(|(i, (s, port))| {
            let empty = [&s.name, &s.host, &s.user, &s.key, port]
                .iter()
                .all(|t| t.trim().is_empty());
            if empty {
                return None;
            }
            if let Some(why) = s.problem() {
                let field = if s.host.trim().is_empty() || !why.contains("user") {
                    ID_HOST
                } else {
                    ID_USER
                };
                return Some((i, field, why));
            }
            let port = port.trim();
            if !port.is_empty() && !port.parse::<u16>().is_ok_and(|p| p != 0) {
                return Some((i, ID_PORT, "The port is a number from 1 to 65535"));
            }
            None
        })
}

/// WM_COMMAND. True: handled.
fn command(dlg: HWND, id: i32, code: u32) -> bool {
    match id {
        ID_LIST if code == LBN_SELCHANGE => {
            let sel = send(item_hwnd(dlg, ID_LIST), LB_GETCURSEL, 0, 0);
            if let Ok(sel) = usize::try_from(sel) {
                with(dlg, |st| st.selected = sel);
                fill_fields(dlg);
            }
        }
        ID_ADD => {
            let at = with(dlg, |st| {
                st.servers.push(Server::default());
                st.ports.push(String::new());
                st.servers.len() - 1
            });
            fill_list(dlg, at);
            // SAFETY: valid HWND.
            unsafe {
                let _ = SetFocus(Some(item_hwnd(dlg, ID_NAME)));
            }
        }
        ID_DELETE => {
            let at = with(dlg, |st| {
                if st.selected < st.servers.len() {
                    st.servers.remove(st.selected);
                    st.ports.remove(st.selected);
                }
                st.selected
            });
            fill_list(dlg, at);
        }
        ID_NAME | ID_HOST | ID_USER | ID_PORT | ID_KEY if code == EN_CHANGE => {
            let text = text_of(item_hwnd(dlg, id)).trim().to_string();
            let typed = with(dlg, |st| {
                let at = st.selected;
                if st.filling || at >= st.servers.len() {
                    return false;
                }
                let s = &mut st.servers[at];
                match id {
                    ID_NAME => s.name = text,
                    ID_HOST => s.host = text,
                    ID_USER => s.user = text,
                    ID_KEY => s.key = text,
                    _ => {
                        s.port = text.parse().ok().filter(|p| *p != 0);
                        st.ports[at] = text;
                    }
                }
                true
            });
            if typed && matches!(id, ID_NAME | ID_HOST) {
                refresh_caption(dlg);
            }
        }
        ID_PICK_KEY => {
            let start = std::env::var("USERPROFILE")
                .ok()
                .map(|h| format!(r"{h}\.ssh"));
            if let Some(file) = pick::path(dlg, Pick::File, "Private key", start.as_deref()) {
                set_item_text(dlg, ID_KEY, &file);
            }
        }
        _ if id == IDOK.0 => {
            let wrong = with(dlg, |st| problem(&st.servers, &st.ports));
            if let Some((at, field, why)) = wrong {
                fill_list(dlg, at);
                let why: Vec<u16> = why.encode_utf16().chain(Some(0)).collect();
                // SAFETY: valid HWNDs and NUL-terminated text.
                unsafe {
                    crate::util::message_box(
                        Some(dlg),
                        PCWSTR(why.as_ptr()),
                        w!("SSH Servers"),
                        MB_OK | MB_ICONWARNING,
                    );
                    let _ = SetFocus(Some(item_hwnd(dlg, field)));
                }
                return true;
            }
            with(dlg, |st| st.done = true);
            // SAFETY: valid dialog HWND.
            unsafe {
                let _ = EndDialog(dlg, 1);
            }
        }
        _ if id == IDCANCEL.0 => {
            // SAFETY: valid dialog HWND.
            unsafe {
                let _ = EndDialog(dlg, 0);
            }
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_keeps_ok_from_closing() {
        let s = |host: &str, user: &str| Server {
            host: host.into(),
            user: user.into(),
            ..Server::default()
        };
        let one = |s: Server, port: &str| problem(&[s], &[port.to_string()]).map(|p| p.1);
        assert_eq!(one(s("nas", "me"), "22"), None);
        assert_eq!(one(s("nas", ""), ""), None);
        assert_eq!(one(s("", ""), ""), None, "empty: dropped");
        assert_eq!(one(s("", "me"), ""), Some(ID_HOST));
        assert_eq!(one(s("a b", ""), ""), Some(ID_HOST));
        assert_eq!(one(s("nas", "a b"), ""), Some(ID_USER));
        for port in ["x", "0", "70000", "-1"] {
            assert_eq!(one(s("nas", ""), port), Some(ID_PORT), "{port}");
        }
    }
}
