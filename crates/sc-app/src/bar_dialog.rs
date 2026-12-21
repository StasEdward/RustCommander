//! The button bar's editor: the buttons as a strip, and the fields of the one selected, as
//! in Total Commander. What is typed goes into the selected button at once; OK gives the
//! whole bar back, Cancel nothing.

use crate::bar_icons::{self, Loaded, OwnedIcon};
use crate::copy_dialog::{add_string, text_of, theme_control};
use crate::darkmode::DarkMode;
use crate::dialog::{
    BUTTON, COMBO, DialogColors, EDIT, STATIC, TemplateItem, item_hwnd, set_item_text, template,
};
use crate::drivebar::IconCache;
use crate::menu;
use crate::util::{scale, wide};
use sc_core::buttonbar::{BarButton, MAX_BUTTONS, ShowMode};
use sc_shell::pick::{self, Pick};
use std::sync::mpsc::{Receiver, Sender, channel};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_GRAYTEXT, CreateSolidBrush, DeleteObject, FillRect, GetSysColorBrush, HBRUSH, HDC,
    HGDIOBJ, InvalidateRect, SetBkColor, SetTextColor,
};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_SELECTED};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const ID_LIST: i32 = 500;
const ID_ADD: i32 = 501;
const ID_SEPARATOR: i32 = 502;
const ID_DELETE: i32 = 503;
const ID_LEFT: i32 = 504;
const ID_RIGHT: i32 = 505;
const ID_COMMAND: i32 = 510;
const ID_PARAMS: i32 = 511;
const ID_DIR: i32 = 512;
const ID_ICON: i32 = 513;
const ID_TIP: i32 = 514;
const ID_SHOW: i32 = 515;
const ID_PICK_COMMAND: i32 = 520;
const ID_PICK_DIR: i32 = 521;
const ID_PICK_ICON: i32 = 522;
/// Labels: `ID_LABEL` + the row.
const ID_LABEL: i32 = 530;
const ID_HINT: i32 = 540;

const LISTBOX: u16 = 0x0083;

/// An icon has been read (posted to the dialog).
const WM_ICON: u32 = WM_APP + 1;

/// Sizes in 96-DPI pixels: a button in the strip, and its picture.
const CELL_WIDTH: i32 = 34;
const PICTURE: i32 = 24;

const SHOW_MODES: [(ShowMode, &str); 3] = [
    (ShowMode::Normal, "Normal window"),
    (ShowMode::Minimized, "Minimized"),
    (ShowMode::Maximized, "Maximized"),
];

/// The fields typed into, with their labels.
const FIELDS: [(i32, &str); 5] = [
    (ID_COMMAND, "Command:"),
    (ID_PARAMS, "Parameters:"),
    (ID_DIR, "Start path:"),
    (ID_ICON, "Icon file:"),
    (ID_TIP, "Tooltip:"),
];

const HINT: &str = "Command: a program, \"cd <folder>\" or a command of Rust Commander. \
     In parameters %P %T are the source and target folder, %N %M the file under the cursor \
     there, %S the marked files.";

#[derive(Clone, Copy)]
pub struct Colors {
    pub dialog: DialogColors,
    /// The selected button of the strip.
    pub highlight: COLORREF,
    pub highlight_text: COLORREF,
}

/// What the editor opens with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// This button selected.
    Edit(usize),
    /// A new button in front of this one.
    Add(usize),
}

/// A button being edited. A new one has no command yet, so whether an entry is a
/// separator is kept apart.
struct Entry {
    id: u64,
    button: BarButton,
    separator: bool,
    icon: Option<OwnedIcon>,
}

struct State<'a> {
    dark: &'a DarkMode,
    colors: Colors,
    stock: &'a IconCache,
    entries: Vec<Entry>,
    start: Start,
    selected: usize,
    next_id: u64,
    /// The fields are being filled in by us, not typed into.
    filling: bool,
    dpi: u32,
    icon_tx: Sender<Loaded>,
    icon_rx: Receiver<Loaded>,
    bg_brush: HBRUSH,
    edit_brush: HBRUSH,
    highlight_brush: HBRUSH,
    result: Option<Vec<BarButton>>,
}

/// The buttons as they are after editing, or None if cancelled.
pub fn show(
    owner: HWND,
    dark: &DarkMode,
    colors: Colors,
    stock: &IconCache,
    buttons: &[BarButton],
    start: Start,
) -> Option<Vec<BarButton>> {
    // SAFETY: CreateSolidBrush has no preconditions; the brushes are deleted below.
    let (bg_brush, edit_brush, highlight_brush) = unsafe {
        (
            CreateSolidBrush(colors.dialog.bg),
            CreateSolidBrush(colors.dialog.edit_bg),
            CreateSolidBrush(colors.highlight),
        )
    };
    let (icon_tx, icon_rx) = channel();
    let mut state = State {
        dark,
        colors,
        stock,
        entries: Vec::new(),
        start,
        selected: 0,
        next_id: 0,
        filling: false,
        dpi: 96,
        icon_tx,
        icon_rx,
        bg_brush,
        edit_brush,
        highlight_brush,
        result: None,
    };
    for b in buttons {
        let separator = b.is_separator();
        let e = state.entry(b.clone(), separator);
        state.entries.push(e);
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
        for b in [bg_brush, edit_brush, highlight_brush] {
            let _ = DeleteObject(HGDIOBJ(b.0));
        }
    }
    state.result
}

fn build_template() -> Vec<u32> {
    let tab = WS_TABSTOP.0;
    let strip = (LBS_NOTIFY
        | LBS_OWNERDRAWFIXED
        | LBS_MULTICOLUMN
        | LBS_NOINTEGRALHEIGHT
        | LBS_DISABLENOSCROLL) as u32
        | WS_BORDER.0
        | WS_HSCROLL.0
        | tab;
    let edit = ES_AUTOHSCROLL as u32 | WS_BORDER.0 | tab;
    let mut items: Vec<TemplateItem> = vec![
        (strip, [7, 7, 252, 36], ID_LIST, LISTBOX),
        (tab, [265, 7, 60, 14], ID_ADD, BUTTON),
        (tab, [265, 24, 60, 14], ID_SEPARATOR, BUTTON),
        (tab, [265, 41, 60, 14], ID_DELETE, BUTTON),
        (tab, [7, 46, 60, 14], ID_LEFT, BUTTON),
        (tab, [71, 46, 60, 14], ID_RIGHT, BUTTON),
    ];
    for (row, (id, _)) in FIELDS.iter().enumerate() {
        let y = 70 + row as i16 * 17;
        let pick = match *id {
            ID_COMMAND => Some(ID_PICK_COMMAND),
            ID_DIR => Some(ID_PICK_DIR),
            ID_ICON => Some(ID_PICK_ICON),
            _ => None,
        };
        items.push((0, [7, y + 2, 52, 10], ID_LABEL + row as i32, STATIC));
        let width = if pick.is_some() { 242 } else { 265 };
        items.push((edit, [60, y, width, 12], *id, EDIT));
        if let Some(pick) = pick {
            items.push((tab, [305, y - 1, 20, 14], pick, BUTTON));
        }
    }
    let y = 70 + FIELDS.len() as i16 * 17;
    let combo = CBS_DROPDOWNLIST as u32 | tab | WS_VSCROLL.0;
    items.extend([
        (
            0,
            [7, y + 2, 52, 10],
            ID_LABEL + FIELDS.len() as i32,
            STATIC,
        ),
        (combo, [60, y, 100, 60], ID_SHOW, COMBO),
        (0x0080, [7, y + 22, 318, 26], ID_HINT, STATIC), // SS_NOPREFIX
        (
            BS_DEFPUSHBUTTON as u32 | tab,
            [221, y + 54, 50, 14],
            IDOK.0,
            BUTTON,
        ),
        (tab, [275, y + 54, 50, 14], IDCANCEL.0, BUTTON),
    ]);
    template("Button Bar", (332, y + 75), &items)
}

/// Sends a list box or button message.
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
    // SAFETY: GWLP_USERDATA holds the State pointer set in WM_INITDIALOG; the State lives
    // on the stack of `show` for the whole modal loop and is used on this thread only.
    // Messages that arrive while a handler runs (EN_CHANGE, WM_DRAWITEM, and everything a
    // menu or picker dispatches) make a reference of their own, so handlers keep none over
    // such a call: they go through `state(dlg)` again.
    unsafe {
        if msg == WM_INITDIALOG {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, lparam.0);
            crate::util::center_on_owner(dlg);
            init(dlg);
            return 0; // focus set ourselves
        }
        let ptr = GetWindowLongPtrW(dlg, GWLP_USERDATA) as *mut State;
        if ptr.is_null() {
            return 0;
        }
        match msg {
            WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                let st = &*ptr;
                let hdc = HDC(wparam.0 as _);
                SetTextColor(hdc, st.colors.dialog.text);
                SetBkColor(hdc, st.colors.dialog.bg);
                st.bg_brush.0 as isize
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                let st = &*ptr;
                let hdc = HDC(wparam.0 as _);
                SetTextColor(hdc, st.colors.dialog.text);
                SetBkColor(hdc, st.colors.dialog.edit_bg);
                st.edit_brush.0 as isize
            }
            WM_DRAWITEM if wparam.0 == ID_LIST as usize => {
                (*ptr).draw_item(&*(lparam.0 as *const DRAWITEMSTRUCT));
                1
            }
            WM_ICON => {
                (*ptr).take_icons();
                redraw(dlg);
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
    // reference exists while `f` runs (see `dlg_proc_unguarded`).
    unsafe { f(&mut *(GetWindowLongPtrW(dlg, GWLP_USERDATA) as *mut State<'_>)) }
}

fn redraw(dlg: HWND) {
    // SAFETY: valid HWND.
    unsafe {
        let _ = InvalidateRect(Some(item_hwnd(dlg, ID_LIST)), None, false);
    }
}

impl State<'_> {
    fn entry(&mut self, button: BarButton, separator: bool) -> Entry {
        self.next_id += 1;
        Entry {
            id: self.next_id,
            button,
            separator,
            icon: None,
        }
    }

    fn take_icons(&mut self) {
        while let Ok(l) = self.icon_rx.try_recv() {
            if let Some(e) = self.entries.iter_mut().find(|e| e.id == l.id) {
                e.icon = Some(l.icon);
            }
        }
    }

    /// Reads the icons of `entries` (by index) on a worker.
    fn load_icons(&self, dlg: HWND, entries: &[usize]) {
        let items = entries
            .iter()
            .filter_map(|i| self.entries.get(*i))
            .map(|e| (e.id, e.button.clone()))
            .collect();
        bar_icons::spawn(
            items,
            scale(PICTURE, self.dpi),
            self.icon_tx.clone(),
            dlg,
            WM_ICON,
        );
    }

    /// The icon of the selected entry may be another one now. It gets a new id, so an icon
    /// still being read for the old command is dropped.
    fn reload_icon(&mut self, dlg: HWND) {
        self.next_id += 1;
        let id = self.next_id;
        if let Some(e) = self.entries.get_mut(self.selected) {
            e.id = id;
            e.icon = None;
            self.load_icons(dlg, &[self.selected]);
        }
    }

    fn draw_item(&self, d: &DRAWITEMSTRUCT) {
        let selected = d.itemState.0 & ODS_SELECTED.0 != 0;
        let (brush, text) = if selected {
            (self.highlight_brush, self.colors.highlight_text)
        } else {
            (self.edit_brush, self.colors.dialog.text)
        };
        let rc = d.rcItem;
        // SAFETY: the DC is the list box's for this message.
        unsafe {
            FillRect(d.hDC, &rc, brush);
        }
        let Some(e) = self.entries.get(d.itemID as usize) else {
            return;
        };
        if e.separator {
            let x = (rc.left + rc.right) / 2;
            let inset = (rc.bottom - rc.top) / 4;
            let line = RECT {
                left: x,
                right: x + 1,
                top: rc.top + inset,
                bottom: rc.bottom - inset,
            };
            // SAFETY: as above; system brushes are not deleted.
            unsafe {
                FillRect(d.hDC, &line, GetSysColorBrush(COLOR_GRAYTEXT));
            }
            return;
        }
        bar_icons::draw(
            d.hDC,
            &rc,
            &e.button,
            e.icon.as_ref(),
            scale(PICTURE, self.dpi),
            text,
            self.stock,
        );
    }

    /// The buttons to keep: a new one left without a command is no button.
    fn buttons(&self) -> Vec<BarButton> {
        self.entries
            .iter()
            .filter(|e| e.separator || !e.button.is_separator())
            .map(|e| {
                if e.separator {
                    BarButton::default()
                } else {
                    e.button.clone()
                }
            })
            .collect()
    }
}

fn init(dlg: HWND) {
    for (id, text) in [
        (ID_ADD, "&Add"),
        (ID_SEPARATOR, "&Separator"),
        (ID_DELETE, "&Delete"),
        (ID_LEFT, "\u{25C4} Move &left"),
        (ID_RIGHT, "Move &right \u{25BA}"),
        (ID_PICK_COMMAND, ">>"),
        (ID_PICK_DIR, ">>"),
        (ID_PICK_ICON, ">>"),
        (ID_LABEL + FIELDS.len() as i32, "Run:"),
        (ID_HINT, HINT),
        (IDOK.0, "OK"),
        (IDCANCEL.0, "Cancel"),
    ] {
        set_item_text(dlg, id, text);
    }
    for (row, (_, label)) in FIELDS.iter().enumerate() {
        set_item_text(dlg, ID_LABEL + row as i32, label);
    }
    for (_, label) in SHOW_MODES {
        add_string(item_hwnd(dlg, ID_SHOW), label);
    }
    // SAFETY: valid HWND.
    let dpi = unsafe { GetDpiForWindow(dlg) };
    let (dark, is_dark, start) = with(dlg, |st| {
        st.dpi = dpi;
        let all: Vec<usize> = (0..st.entries.len()).collect();
        st.load_icons(dlg, &all);
        (&raw const *st.dark, st.colors.dialog.dark, st.start)
    });
    // SAFETY: the dark mode outlives the dialog. Not used inside `with`: theming sends
    // messages that reach `dlg_proc`.
    let dark = unsafe { &*dark };
    let use_dark = is_dark && dark.undoc_active();
    let buttons = [
        ID_LIST,
        ID_ADD,
        ID_SEPARATOR,
        ID_DELETE,
        ID_LEFT,
        ID_RIGHT,
        ID_PICK_COMMAND,
        ID_PICK_DIR,
        ID_PICK_ICON,
        IDOK.0,
        IDCANCEL.0,
    ]
    .map(|id| (id, w!("DarkMode_Explorer")));
    let edits = FIELDS.map(|(id, _)| (id, w!("DarkMode_CFD")));
    let combo = [(ID_SHOW, w!("DarkMode_CFD"))];
    for (id, theme) in buttons.into_iter().chain(edits).chain(combo) {
        theme_control(dark, item_hwnd(dlg, id), use_dark, theme);
    }
    dark.apply_to_window(dlg, is_dark);
    // One row as high as the strip.
    let list = item_hwnd(dlg, ID_LIST);
    let mut rc = RECT::default();
    // SAFETY: valid HWND and out pointer.
    unsafe {
        let _ = GetClientRect(list, &mut rc);
    }
    // LB_SETITEMHEIGHT takes at most 255.
    let height = (rc.bottom - rc.top).clamp(8, 255);
    send(list, LB_SETITEMHEIGHT, 0, height as isize);
    let width = scale(CELL_WIDTH, dpi).max(1) as usize;
    send(list, LB_SETCOLUMNWIDTH, width, 0);
    match start {
        Start::Edit(i) => {
            fill_list(dlg, i);
            // SAFETY: valid HWND.
            unsafe {
                let _ = SetFocus(Some(list));
            }
        }
        Start::Add(i) => add(dlg, i, false),
    }
}

/// Fills the strip anew and selects entry `select`.
fn fill_list(dlg: HWND, select: usize) {
    let (count, selected) = with(dlg, |st| {
        let count = st.entries.len();
        st.selected = select.min(count.saturating_sub(1));
        (count, st.selected)
    });
    let list = item_hwnd(dlg, ID_LIST);
    send(list, WM_SETREDRAW, 0, 0);
    send(list, LB_RESETCONTENT, 0, 0);
    for _ in 0..count {
        send(list, LB_ADDSTRING, 0, 0);
    }
    send(list, LB_SETCURSEL, selected, 0);
    send(list, WM_SETREDRAW, 1, 0);
    redraw(dlg);
    fill_fields(dlg);
}

/// Shows the selected button in the fields.
fn fill_fields(dlg: HWND) {
    let (button, editable, count, selected) = with(dlg, |st| {
        st.filling = true;
        let e = st.entries.get(st.selected);
        (
            e.map(|e| e.button.clone()).unwrap_or_default(),
            e.is_some_and(|e| !e.separator),
            st.entries.len(),
            st.selected,
        )
    });
    for (id, text) in [
        (ID_COMMAND, &button.command),
        (ID_PARAMS, &button.params),
        (ID_DIR, &button.start_dir),
        (ID_ICON, &button.icon),
        (ID_TIP, &button.tooltip),
    ] {
        set_item_text(dlg, id, text);
    }
    let mode = SHOW_MODES
        .iter()
        .position(|(m, _)| *m == button.show)
        .unwrap_or(0);
    send(item_hwnd(dlg, ID_SHOW), CB_SETCURSEL, mode, 0);
    let fields = FIELDS.map(|(id, _)| id);
    let picks = [ID_SHOW, ID_PICK_COMMAND, ID_PICK_DIR, ID_PICK_ICON];
    for id in fields.into_iter().chain(picks) {
        enable(dlg, id, editable);
    }
    enable(dlg, ID_DELETE, count > 0);
    enable(dlg, ID_LEFT, selected > 0);
    enable(dlg, ID_RIGHT, selected + 1 < count);
    enable(dlg, ID_ADD, count < MAX_BUTTONS);
    enable(dlg, ID_SEPARATOR, count < MAX_BUTTONS);
    with(dlg, |st| st.filling = false);
}

fn enable(dlg: HWND, id: i32, on: bool) {
    let h = item_hwnd(dlg, id);
    // SAFETY: valid HWNDs. A control that has the focus passes it on before it is disabled,
    // or the keyboard would be dead.
    unsafe {
        if !on && windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() == h {
            let _ = SetFocus(Some(item_hwnd(dlg, ID_LIST)));
        }
        let _ = EnableWindow(h, on);
    }
}

/// Adds a button or a separator in front of entry `at`.
fn add(dlg: HWND, at: usize, separator: bool) {
    let at = with(dlg, |st| {
        let at = at.min(st.entries.len());
        if st.entries.len() < MAX_BUTTONS {
            let e = st.entry(BarButton::default(), separator);
            st.entries.insert(at, e);
        }
        at
    });
    fill_list(dlg, at);
    if !separator {
        // SAFETY: valid HWND.
        unsafe {
            let _ = SetFocus(Some(item_hwnd(dlg, ID_COMMAND)));
        }
    }
}

/// WM_COMMAND. True: handled.
fn command(dlg: HWND, id: i32, code: u32) -> bool {
    let selected = with(dlg, |st| st.selected);
    match id {
        ID_LIST if code == LBN_SELCHANGE => {
            let sel = send(item_hwnd(dlg, ID_LIST), LB_GETCURSEL, 0, 0);
            if let Ok(sel) = usize::try_from(sel) {
                with(dlg, |st| st.selected = sel);
                fill_fields(dlg);
            }
        }
        ID_ADD | ID_SEPARATOR => {
            let at = with(dlg, |st| (st.selected + 1).min(st.entries.len()));
            add(dlg, at, id == ID_SEPARATOR);
        }
        ID_DELETE => {
            with(dlg, |st| {
                if st.selected < st.entries.len() {
                    st.entries.remove(st.selected);
                }
            });
            fill_list(dlg, selected);
        }
        ID_LEFT | ID_RIGHT => {
            let to = with(dlg, |st| {
                let to = if id == ID_LEFT {
                    selected.checked_sub(1)
                } else {
                    Some(selected + 1)
                };
                let to = to.filter(|t| *t < st.entries.len())?;
                st.entries.swap(selected, to);
                Some(to)
            });
            if let Some(to) = to {
                fill_list(dlg, to);
            }
        }
        ID_COMMAND | ID_PARAMS | ID_DIR | ID_ICON | ID_TIP if code == EN_CHANGE => {
            let text = text_of(item_hwnd(dlg, id));
            with(dlg, |st| {
                if st.filling {
                    return;
                }
                let Some(e) = st.entries.get_mut(st.selected) else {
                    return;
                };
                let text = text.trim().to_string();
                match id {
                    ID_COMMAND => e.button.command = text,
                    ID_PARAMS => e.button.params = text,
                    ID_DIR => e.button.start_dir = text,
                    ID_ICON => e.button.icon = text,
                    _ => e.button.tooltip = text,
                }
            });
        }
        ID_COMMAND | ID_ICON if code == EN_KILLFOCUS => {
            with(dlg, |st| st.reload_icon(dlg));
            redraw(dlg);
        }
        ID_SHOW if code == CBN_SELCHANGE => {
            let sel = send(item_hwnd(dlg, ID_SHOW), CB_GETCURSEL, 0, 0);
            with(dlg, |st| {
                if let (Some((mode, _)), Some(e)) = (
                    usize::try_from(sel).ok().and_then(|s| SHOW_MODES.get(s)),
                    st.entries.get_mut(st.selected),
                ) {
                    e.button.show = *mode;
                }
            });
        }
        ID_PICK_COMMAND => pick_command(dlg),
        ID_PICK_DIR => {
            let start = text_of(item_hwnd(dlg, ID_DIR));
            if let Some(dir) = pick::path(dlg, Pick::Folder, "Start path", Some(&start)) {
                set_item_text(dlg, ID_DIR, &dir);
            }
        }
        ID_PICK_ICON => pick_icon(dlg),
        _ if id == IDOK.0 => {
            with(dlg, |st| st.result = Some(st.buttons()));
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

/// `>>` next to the command: a program, a folder or a command of ours.
fn pick_command(dlg: HWND) {
    const FILE: usize = 1;
    const FOLDER: usize = 2;
    const FIRST: usize = 10;
    let groups = menu::choices();
    let mut rc = RECT::default();
    // SAFETY: the menu is created, shown and destroyed here (the submenus with it); it
    // copies the labels.
    let picked = unsafe {
        let _ = GetWindowRect(item_hwnd(dlg, ID_PICK_COMMAND), &mut rc);
        let at = POINT {
            x: rc.left,
            y: rc.bottom,
        };
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let append = |m: HMENU, id: usize, text: &str| {
            let text = wide(&text.replace('&', "&&"));
            let _ = AppendMenuW(m, MF_STRING, id, PCWSTR(text.as_ptr()));
        };
        append(menu, FILE, "Program or file...");
        append(menu, FOLDER, "Folder...");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let mut id = FIRST;
        for (title, cmds) in &groups {
            let Ok(sub) = CreatePopupMenu() else {
                continue;
            };
            for (_, label) in cmds {
                append(sub, id, label);
                id += 1;
            }
            let title = wide(title);
            let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, PCWSTR(title.as_ptr()));
        }
        let picked = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN,
            at.x,
            at.y,
            None,
            dlg,
            None,
        );
        let _ = DestroyMenu(menu);
        picked.0 as usize
    };
    let old = with(dlg, |st| {
        st.entries.get(st.selected).map(|e| e.button.clone())
    })
    .unwrap_or_default();
    // What a new command brings along; a start path or tooltip of the old one is not its.
    let mut new = match picked {
        FILE => {
            let Some(p) = pick::path(dlg, Pick::File, "Program or file", None) else {
                return;
            };
            BarButton::for_path(&p, false)
        }
        FOLDER => {
            let Some(p) = pick::path(dlg, Pick::Folder, "Folder", old.folder()) else {
                return;
            };
            BarButton::for_path(&p, true)
        }
        n if n >= FIRST => {
            let Some((name, label)) = groups.into_iter().flat_map(|g| g.1).nth(n - FIRST) else {
                return;
            };
            BarButton {
                command: name.to_string(),
                tooltip: label,
                ..BarButton::default()
            }
        }
        _ => return,
    };
    new.show = old.show;
    with(dlg, |st| {
        if let Some(e) = st.entries.get_mut(st.selected) {
            e.button = new;
        }
        st.reload_icon(dlg);
    });
    fill_fields(dlg);
    redraw(dlg);
}

/// `>>` next to the icon: Windows' icon picker, on the icon file or the program.
fn pick_icon(dlg: HWND) {
    let button = with(dlg, |st| {
        st.entries.get(st.selected).map(|e| e.button.clone())
    })
    .unwrap_or_default();
    let (file, index) = button.icon_spec().unwrap_or_else(|| {
        let program = button.command.trim().trim_matches('"');
        let own = program.to_ascii_lowercase().ends_with(".exe");
        let file = if own {
            program
        } else {
            r"%SystemRoot%\System32\shell32.dll"
        };
        (file.to_string(), 0)
    });
    if let Some((file, index)) = pick::icon(dlg, &file, index) {
        set_item_text(dlg, ID_ICON, &format!("{file},{index}"));
        with(dlg, |st| st.reload_icon(dlg));
        redraw(dlg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_button_left_empty_is_not_kept() {
        let (icon_tx, icon_rx) = channel();
        let dark = DarkMode::new(false);
        let stock = IconCache::default();
        let color = COLORREF(0);
        let mut st = State {
            dark: &dark,
            colors: Colors {
                dialog: DialogColors {
                    dark: false,
                    bg: color,
                    text: color,
                    edit_bg: color,
                    sel_bg: color,
                    sel_text: color,
                },
                highlight: color,
                highlight_text: color,
            },
            stock: &stock,
            entries: Vec::new(),
            start: Start::Edit(0),
            selected: 0,
            next_id: 0,
            filling: false,
            dpi: 96,
            icon_tx,
            icon_rx,
            bg_brush: HBRUSH::default(),
            edit_brush: HBRUSH::default(),
            highlight_brush: HBRUSH::default(),
            result: None,
        };
        let notepad = BarButton {
            command: "notepad.exe".into(),
            ..BarButton::default()
        };
        for (button, separator) in [
            (notepad.clone(), false),
            (BarButton::default(), true),
            (BarButton::default(), false),
        ] {
            let e = st.entry(button, separator);
            st.entries.push(e);
        }
        assert_eq!(st.buttons(), vec![notepad, BarButton::default()]);
        assert!(st.entries.iter().all(|e| e.id > 0));
    }
}
