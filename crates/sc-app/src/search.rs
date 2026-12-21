//! Search window (Alt+F7): a modeless dialog with the query fields on top and a
//! streaming, sortable virtual result list below.
//!
//! The dialog talks to the main window only through two synchronous messages:
//! `WM_APP_SEARCH_GOTO` (the file to show, `take_goto`) and `WM_APP_SEARCH_FEED` (the
//! results for a panel, `take_feed`); the messages themselves carry nothing.
//! State follows the main window's rule: shared references only, `Cell`/`RefCell`
//! inside, and no borrow is held across a call that can re-enter the dialog procedure.

use crate::darkmode::DarkMode;
use crate::icons::Icons;
use crate::listview::{self, Column};
use crate::theme::Theme;
use crate::util::{copy_str, copy_text, format_filetime, wide};
use sc_core::entry::Entry;
use sc_core::format::group_thousands;
use sc_core::mask::MaskSet;
use sc_core::path::WPath;
use sc_core::search::{self, Hit, SearchEvent, SearchHandle, SearchQuery, SearchStats};
use sc_core::sort::cmp_ignore_case;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::sync::atomic::{AtomicIsize, Ordering as AtomicOrdering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    COLORREF, FILETIME, HWND, LPARAM, POINT, RECT, SYSTEMTIME, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, HBRUSH, HDC, HGDIOBJ, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME,
    RDW_INVALIDATE, RedrawWindow, SetBkColor, SetTextColor,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime,
};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

/// Sent to the main window: show this file (lparam = `*const WPath`).
pub const WM_APP_SEARCH_GOTO: u32 = WM_APP + 20;
/// Sent to the main window: open these results in a tab (lparam = `*mut Option<Feed>`).
pub const WM_APP_SEARCH_FEED: u32 = WM_APP + 21;
/// Posted to the dialog by the search threads.
const WM_APP_SEARCH_EVENT: u32 = WM_APP + 30;

const ID_ROOT: i32 = 1001;
const ID_MASK: i32 = 1002;
const ID_TEXT: i32 = 1003;
const ID_CASE: i32 = 1004;
const ID_SMIN: i32 = 1005;
const ID_SMAX: i32 = 1006;
const ID_DMIN: i32 = 1007;
const ID_DMAX: i32 = 1008;
const ID_DEPTH: i32 = 1009;
const ID_HIDDEN: i32 = 1010;
const ID_DIRS: i32 = 1011;
const ID_STOP: i32 = 1012;
const ID_GOTO: i32 = 1013;
const ID_FEED: i32 = 1014;
const ID_LIST: i32 = 1015;
const ID_STATUS: i32 = 1016;
// Labels. The checkbox labels toggle their checkbox when clicked.
const ID_L_ROOT: i32 = 1101;
const ID_L_MASK: i32 = 1102;
const ID_L_TEXT: i32 = 1103;
const ID_L_CASE: i32 = 1104;
const ID_L_SMIN: i32 = 1105;
const ID_L_SMAX: i32 = 1106;
const ID_L_DMIN: i32 = 1107;
const ID_L_DMAX: i32 = 1108;
const ID_L_DEPTH: i32 = 1109;
const ID_L_HIDDEN: i32 = 1110;
const ID_L_DIRS: i32 = 1111;

const SS_NOTIFY_STYLE: u32 = 0x0100;
const SS_NOPREFIX_STYLE: u32 = 0x0080;
const SS_ENDELLIPSIS_STYLE: u32 = 0x4000;

const COLUMNS: [Column; 4] = [
    ("Name", 220, false),
    ("Folder", 0, false),
    ("Size", 96, true),
    ("Modified", 128, false),
];

/// Results above this count are put in order at most once a second while streaming (new
/// ones are sorted on their own and merged in, see `settle`).
const RESORT_EVERY_BATCH_BELOW: usize = 50_000;
/// Hard cap so a "*" search over a full disk cannot eat all memory.
const MAX_HITS: u64 = 2_000_000;

/// Search results handed to a panel tab: names are relative to `root`.
pub struct Feed {
    pub root: WPath,
    pub title: String,
    pub entries: Vec<Entry>,
}

static DIALOG: AtomicIsize = AtomicIsize::new(0);

/// What the dialog hands to the main window with `WM_APP_SEARCH_GOTO` and
/// `WM_APP_SEARCH_FEED`. The messages carry nothing: any program can post a message to our
/// window, and a pointer in its lparam would be read as ours. Only what the dialog put here
/// is taken.
static GOTO: std::sync::Mutex<Option<WPath>> = std::sync::Mutex::new(None);
static FEED: std::sync::Mutex<Option<Feed>> = std::sync::Mutex::new(None);

fn hand_goto(path: WPath) {
    *GOTO
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(path);
}

/// The file the dialog asked to show, once.
pub fn take_goto() -> Option<WPath> {
    GOTO.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
}

fn hand_feed(feed: Feed) {
    *FEED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(feed);
}

/// The results the dialog asked to show in a panel, once.
pub fn take_feed() -> Option<Feed> {
    FEED.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
}

#[derive(Clone, Copy, Default)]
struct Colors {
    dark: bool,
    bg: COLORREF,
    text: COLORREF,
    edit_bg: COLORREF,
}

struct State {
    main: HWND,
    initial_root: Vec<u16>,
    list: Cell<HWND>,
    colors: Cell<Colors>,
    bg_brush: Cell<HBRUSH>,
    edit_brush: Cell<HBRUSH>,
    tx: Sender<SearchEvent>,
    rx: Receiver<SearchEvent>,
    handle: RefCell<Option<SearchHandle>>,
    id: Cell<u64>,
    running: Cell<bool>,
    root: RefCell<Option<WPath>>,
    title: RefCell<String>,
    hits: RefCell<Vec<Hit>>,
    /// How many of `hits` (from the start) are in `sort` order; newer ones follow unsorted
    /// until they are merged in (`order_new_hits`).
    sorted: Cell<usize>,
    sort: Cell<Option<(usize, bool)>>,
    last_sort: Cell<Instant>,
    icons: RefCell<Option<Icons>>,
}

/// The open search dialog, if any.
pub fn current() -> Option<HWND> {
    let h = DIALOG.load(AtomicOrdering::Relaxed);
    (h != 0).then_some(HWND(h as _))
}

/// Lets the dialog handle Tab, Enter and Esc. Call from the message loop.
pub fn is_dialog_message(msg: &MSG) -> bool {
    match current() {
        // SAFETY: the HWND is our live dialog (cleared in WM_DESTROY); msg is valid.
        Some(dlg) => unsafe { IsDialogMessageW(dlg, msg).as_bool() },
        None => false,
    }
}

/// Opens the search window (or brings the existing one forward). `root` prefills
/// "Search in" unless a search is running.
pub fn open(main: HWND, root: &WPath, theme: &Theme, dark: &DarkMode) {
    if let Some(dlg) = current() {
        if let Some(st) = state(dlg)
            && !st.running.get()
        {
            set_text(dlg, ID_ROOT, &root.to_string());
        }
        // SAFETY: valid HWNDs.
        unsafe {
            if IsIconic(dlg).as_bool() {
                let _ = ShowWindow(dlg, SW_RESTORE);
            }
            let _ = SetForegroundWindow(dlg);
            let _ = SetFocus(Some(item(dlg, ID_MASK)));
        }
        return;
    }
    let (tx, rx) = channel();
    let st = Box::new(State {
        main,
        initial_root: wide(&root.to_string()),
        list: Cell::new(HWND::default()),
        colors: Cell::new(Colors::default()),
        bg_brush: Cell::new(HBRUSH::default()),
        edit_brush: Cell::new(HBRUSH::default()),
        tx,
        rx,
        handle: RefCell::new(None),
        id: Cell::new(0),
        running: Cell::new(false),
        root: RefCell::new(None),
        title: RefCell::new(String::new()),
        hits: RefCell::new(Vec::new()),
        sorted: Cell::new(0),
        sort: Cell::new(None),
        last_sort: Cell::new(Instant::now()),
        icons: RefCell::new(None),
    });
    let template = build_template();
    let ptr = Box::into_raw(st);
    // SAFETY: the template is a valid DWORD-aligned DLGTEMPLATE used only during the
    // call; `ptr` is handed to the dialog, which frees it in WM_NCDESTROY.
    let dlg = unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        CreateDialogIndirectParamW(
            Some(hinstance.into()),
            template.as_ptr() as *const DLGTEMPLATE,
            Some(main),
            Some(dlg_proc),
            LPARAM(ptr as isize),
        )
    };
    let dlg = match dlg {
        Ok(d) => d,
        // If WM_INITDIALOG ran, WM_NCDESTROY has freed the state. If creation failed
        // before that, the small State leaks; that only happens when out of resources.
        Err(_) => return,
    };
    crate::util::center_on_owner(dlg);
    apply_theme(theme, dark);
    // SAFETY: valid HWND.
    unsafe {
        let _ = ShowWindow(dlg, SW_SHOW);
    }
}

/// Re-themes the open dialog (called on creation and when the app theme changes).
pub fn apply_theme(theme: &Theme, dark: &DarkMode) {
    let Some(dlg) = current() else {
        return;
    };
    let Some(st) = state(dlg) else {
        return;
    };
    let p = &theme.palette;
    let colors = Colors {
        dark: theme.is_dark,
        bg: p.status_bg,
        text: p.text,
        edit_bg: p.panel_bg,
    };
    st.colors.set(colors);
    // SAFETY: CreateSolidBrush has no preconditions; old brushes are no longer selected
    // anywhere once replaced (controls ask again on their next paint).
    unsafe {
        let old_bg = st.bg_brush.replace(CreateSolidBrush(colors.bg));
        let old_edit = st.edit_brush.replace(CreateSolidBrush(colors.edit_bg));
        for b in [old_bg, old_edit] {
            if !b.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(b.0));
            }
        }
    }
    let use_dark = colors.dark && dark.undoc_active();
    let buttons = [
        IDOK.0, ID_STOP, ID_GOTO, ID_FEED, ID_CASE, ID_HIDDEN, ID_DIRS,
    ];
    let edits = [
        ID_ROOT, ID_MASK, ID_TEXT, ID_SMIN, ID_SMAX, ID_DMIN, ID_DMAX, ID_DEPTH,
    ];
    // SAFETY: valid child HWNDs; theme names are static strings. Failure keeps the
    // light theme, which is the documented fallback.
    unsafe {
        for id in buttons {
            let h = item(dlg, id);
            dark.allow_dark_for_window(h, use_dark);
            let name = if use_dark {
                w!("DarkMode_Explorer")
            } else {
                w!("Explorer")
            };
            let _ = SetWindowTheme(h, name, PCWSTR::null());
        }
        for id in edits {
            let h = item(dlg, id);
            dark.allow_dark_for_window(h, use_dark);
            let name = if use_dark {
                w!("DarkMode_CFD")
            } else {
                PCWSTR::null()
            };
            let _ = SetWindowTheme(h, name, PCWSTR::null());
        }
    }
    let list = st.list.get();
    if !list.is_invalid() {
        listview::apply_theme(list, theme, dark);
        // The dialog font follows the dialog's own DPI; use it for the list too.
        // SAFETY: valid HWNDs.
        unsafe {
            let font = SendMessageW(dlg, WM_GETFONT, None, None);
            SendMessageW(
                list,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }
    dark.apply_to_window(dlg, colors.dark);
    // SAFETY: valid HWND.
    unsafe {
        let _ = RedrawWindow(
            Some(dlg),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
        );
    }
}

fn state<'a>(dlg: HWND) -> Option<&'a State> {
    // SAFETY: GWLP_USERDATA holds the State pointer from WM_INITDIALOG until
    // WM_NCDESTROY, which clears it before freeing. Only shared references are made.
    unsafe {
        let p = GetWindowLongPtrW(dlg, GWLP_USERDATA) as *const State;
        p.as_ref()
    }
}

fn item(dlg: HWND, id: i32) -> HWND {
    // SAFETY: valid dialog HWND.
    unsafe { GetDlgItem(Some(dlg), id) }.unwrap_or_default()
}

fn set_text(dlg: HWND, id: i32, text: &str) {
    let t = wide(text);
    // SAFETY: NUL-terminated text that outlives the call.
    unsafe {
        let _ = SetWindowTextW(item(dlg, id), PCWSTR(t.as_ptr()));
    }
}

fn get_text(dlg: HWND, id: i32) -> String {
    let h = item(dlg, id);
    // SAFETY: valid HWND; buffer sized from GetWindowTextLengthW.
    unsafe {
        let len = GetWindowTextLengthW(h).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let n = GetWindowTextW(h, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

fn checked(dlg: HWND, id: i32) -> bool {
    // SAFETY: valid HWND.
    unsafe { IsDlgButtonChecked(dlg, id) == BST_CHECKED.0 }
}

fn set_checked(dlg: HWND, id: i32, on: bool) {
    // SAFETY: valid HWND.
    unsafe {
        let _ = CheckDlgButton(dlg, id, if on { BST_CHECKED } else { BST_UNCHECKED });
    }
}

fn enable(dlg: HWND, id: i32, on: bool) {
    // SAFETY: valid HWND.
    unsafe {
        let _ = EnableWindow(item(dlg, id), on);
    }
}

/// In-memory template. Control rectangles are placeholders; `layout` positions them.
fn build_template() -> Vec<u32> {
    let mut t: Vec<u16> = Vec::new();
    let push_u32 = |t: &mut Vec<u16>, v: u32| {
        t.push(v as u16);
        t.push((v >> 16) as u16);
    };
    let push_str = |t: &mut Vec<u16>, s: &str| {
        t.extend(s.encode_utf16());
        t.push(0);
    };
    const BUTTON: u16 = 0x0080;
    const EDIT: u16 = 0x0081;
    const STATIC: u16 = 0x0082;
    let edit = (ES_AUTOHSCROLL as u32) | WS_BORDER.0 | WS_TABSTOP.0;
    let check = (BS_AUTOCHECKBOX as u32) | WS_TABSTOP.0;
    let label = SS_NOPREFIX_STYLE;
    let click_label = SS_NOPREFIX_STYLE | SS_NOTIFY_STYLE;
    let button = WS_TABSTOP.0;
    // Order = tab order.
    let items: &[(u32, i32, u16)] = &[
        (label, ID_L_ROOT, STATIC),
        (edit, ID_ROOT, EDIT),
        (label, ID_L_MASK, STATIC),
        (edit, ID_MASK, EDIT),
        (label, ID_L_TEXT, STATIC),
        (edit, ID_TEXT, EDIT),
        (check, ID_CASE, BUTTON),
        (click_label, ID_L_CASE, STATIC),
        (label, ID_L_SMIN, STATIC),
        (edit, ID_SMIN, EDIT),
        (label, ID_L_SMAX, STATIC),
        (edit, ID_SMAX, EDIT),
        (label, ID_L_DMIN, STATIC),
        (edit, ID_DMIN, EDIT),
        (label, ID_L_DMAX, STATIC),
        (edit, ID_DMAX, EDIT),
        (label, ID_L_DEPTH, STATIC),
        (edit, ID_DEPTH, EDIT),
        (check, ID_HIDDEN, BUTTON),
        (click_label, ID_L_HIDDEN, STATIC),
        (check, ID_DIRS, BUTTON),
        (click_label, ID_L_DIRS, STATIC),
        ((BS_DEFPUSHBUTTON as u32) | WS_TABSTOP.0, IDOK.0, BUTTON),
        (button, ID_STOP, BUTTON),
        (button, ID_GOTO, BUTTON),
        (button, ID_FEED, BUTTON),
        (SS_NOPREFIX_STYLE | SS_ENDELLIPSIS_STYLE, ID_STATUS, STATIC),
    ];
    let style =
        (WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX).0
            | (DS_SETFONT | DS_CENTER) as u32
            | WS_CLIPCHILDREN.0;
    push_u32(&mut t, style);
    push_u32(&mut t, 0);
    t.push(items.len() as u16);
    for v in [0i16, 0, 480, 300] {
        t.push(v as u16);
    }
    t.push(0); // no menu
    t.push(0); // default class
    push_str(&mut t, "Find files");
    t.push(9);
    push_str(&mut t, "Segoe UI");
    for &(style, id, class) in items {
        if t.len() % 2 == 1 {
            t.push(0);
        }
        push_u32(&mut t, style | (WS_CHILD | WS_VISIBLE).0);
        push_u32(&mut t, 0);
        t.extend_from_slice(&[0; 4]); // x, y, cx, cy: set by `layout`
        t.push(id as u16);
        t.push(0xFFFF);
        t.push(class);
        t.push(0); // text set in WM_INITDIALOG
        t.push(0); // no creation data
    }
    if t.len() % 2 == 1 {
        t.push(0);
    }
    t.chunks(2)
        .map(|c| c[0] as u32 | (c.get(1).copied().unwrap_or(0) as u32) << 16)
        .collect()
}

/// Minimum client size in dialog units.
const MIN_DU: (i32, i32) = (470, 220);

fn base_units(dlg: HWND) -> (i32, i32) {
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 4,
        bottom: 8,
    };
    // SAFETY: valid dialog HWND and RECT.
    unsafe {
        let _ = MapDialogRect(dlg, &mut rc);
    }
    (rc.right.max(1), rc.bottom.max(1))
}

fn layout(dlg: HWND) {
    let Some(st) = state(dlg) else {
        return;
    };
    let mut rc = RECT::default();
    // SAFETY: valid HWND.
    unsafe {
        let _ = GetClientRect(dlg, &mut rc);
    }
    let (bx, by) = base_units(dlg);
    let wdu = (rc.right * 4 / bx).max(MIN_DU.0);
    let hdu = (rc.bottom * 8 / by).max(MIN_DU.1);
    let place = |id: i32, x: i32, y: i32, w: i32, h: i32| {
        let h_ = if id == ID_LIST {
            st.list.get()
        } else {
            item(dlg, id)
        };
        // SAFETY: valid child HWND.
        unsafe {
            let _ = SetWindowPos(
                h_,
                None,
                x * bx / 4,
                y * by / 8,
                (w * bx / 4).max(0),
                (h * by / 8).max(0),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    };
    let m = 7;
    let lx = m;
    let lw = 58;
    let ex = lx + lw + 2;
    let right = wdu - m;
    let mut y = m;
    // Labels sit 2 du lower than their 12 du edits to line up the text baseline.
    place(ID_L_ROOT, lx, y + 2, lw, 10);
    place(ID_ROOT, ex, y, right - ex, 12);
    y += 16;
    place(ID_L_MASK, lx, y + 2, lw, 10);
    place(ID_MASK, ex, y, right - ex, 12);
    y += 16;
    place(ID_L_TEXT, lx, y + 2, lw, 10);
    place(ID_TEXT, ex, y, right - ex - 70, 12);
    place(ID_CASE, right - 64, y + 1, 10, 10);
    place(ID_L_CASE, right - 52, y + 2, 52, 10);
    y += 16;
    place(ID_L_SMIN, lx, y + 2, lw, 10);
    place(ID_SMIN, ex, y, 46, 12);
    place(ID_L_SMAX, ex + 50, y + 2, 10, 10);
    place(ID_SMAX, ex + 62, y, 46, 12);
    let dx = ex + 120;
    place(ID_L_DMIN, dx, y + 2, 52, 10);
    place(ID_DMIN, dx + 54, y, 52, 12);
    place(ID_L_DMAX, dx + 110, y + 2, 10, 10);
    place(ID_DMAX, dx + 122, y, 52, 12);
    place(ID_L_DEPTH, dx + 184, y + 2, 26, 10);
    place(ID_DEPTH, dx + 212, y, 24, 12);
    y += 18;
    place(ID_HIDDEN, ex, y + 2, 10, 10);
    place(ID_L_HIDDEN, ex + 12, y + 3, 76, 10);
    place(ID_DIRS, ex + 94, y + 2, 10, 10);
    place(ID_L_DIRS, ex + 106, y + 3, 60, 10);
    let bw = 54;
    let mut bx_ = right - bw;
    for id in [ID_FEED, ID_GOTO, ID_STOP, IDOK.0] {
        place(id, bx_, y, bw, 14);
        bx_ -= bw + 4;
    }
    y += 20;
    let status_h = 10;
    let list_h = hdu - m - status_h - 4 - y;
    place(ID_LIST, m, y, wdu - 2 * m, list_h);
    place(ID_STATUS, m, hdu - m - status_h, wdu - 2 * m, status_h);
    let list = st.list.get();
    if !list.is_invalid() {
        // SAFETY: valid HWND.
        let dpi = unsafe { GetDpiForWindow(dlg) };
        listview::fit_columns_with(list, dpi, &COLUMNS);
    }
    // SAFETY: valid HWND. Repaint labels whose background moved.
    unsafe {
        let _ = RedrawWindow(Some(dlg), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
    }
}

fn init(dlg: HWND, st: &State) {
    for (id, text) in [
        (ID_L_ROOT, "Search in:"),
        (ID_L_MASK, "File names:"),
        (ID_L_TEXT, "Containing text:"),
        (ID_L_CASE, "Match case"),
        (ID_L_SMIN, "Size from:"),
        (ID_L_SMAX, "to"),
        (ID_L_DMIN, "Modified from:"),
        (ID_L_DMAX, "to"),
        (ID_L_DEPTH, "Depth:"),
        (ID_L_HIDDEN, "Skip hidden/system"),
        (ID_L_DIRS, "Include folders"),
        (IDOK.0, "Start"),
        (ID_STOP, "Stop"),
        (ID_GOTO, "Go to file"),
        (ID_FEED, "Feed to panel"),
        (
            ID_STATUS,
            "Masks: *.rs;*.toml | target*   Size: 10K, 2M, 1G   Dates: YYYY-MM-DD",
        ),
    ] {
        set_text(dlg, id, text);
    }
    // SAFETY: valid HWND; initial_root is NUL-terminated.
    unsafe {
        let _ = SetWindowTextW(item(dlg, ID_ROOT), PCWSTR(st.initial_root.as_ptr()));
    }
    set_checked(dlg, ID_DIRS, true);
    // Cue banners (grey hints in empty edits).
    for (id, cue) in [
        (ID_MASK, "* (all names)"),
        (ID_SMIN, "0"),
        (ID_SMAX, "any"),
        (ID_DMIN, "YYYY-MM-DD"),
        (ID_DMAX, "YYYY-MM-DD"),
        (ID_DEPTH, "all"),
    ] {
        let c = wide(cue);
        // SAFETY: valid HWND; the string outlives the synchronous call.
        unsafe {
            SendMessageW(
                item(dlg, id),
                EM_SETCUEBANNER,
                Some(WPARAM(0)),
                Some(LPARAM(c.as_ptr() as isize)),
            );
        }
    }
    // The list: same virtual list as the panels, with search columns.
    // SAFETY: no preconditions.
    let hinstance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
    // SAFETY: valid HWND.
    let dpi = unsafe { GetDpiForWindow(dlg) };
    let theme = Theme::new(false, dpi);
    if let Ok(list) =
        listview::create_with(dlg, ID_LIST as usize, hinstance.into(), &theme, &COLUMNS)
    {
        let icons = Icons::new();
        listview::set_image_list(list, icons.image_list);
        *st.icons.borrow_mut() = Some(icons);
        st.list.set(list);
    }
    update_buttons(dlg, st);
    // Enforce a sensible minimum size and lay out.
    layout(dlg);
}

fn update_buttons(dlg: HWND, st: &State) {
    let running = st.running.get();
    let has_hits = !st.hits.borrow().is_empty();
    enable(dlg, IDOK.0, !running);
    enable(dlg, ID_STOP, running);
    enable(dlg, ID_GOTO, has_hits);
    enable(dlg, ID_FEED, has_hits && !running);
}

fn set_status(dlg: HWND, text: &str) {
    set_text(dlg, ID_STATUS, text);
}

/// FILETIME of local midnight for a "YYYY-MM-DD" string.
fn local_date(text: &str) -> Option<u64> {
    let utc_midnight = search::parse_date(text)?;
    let ft = FILETIME {
        dwLowDateTime: utc_midnight as u32,
        dwHighDateTime: (utc_midnight >> 32) as u32,
    };
    let mut local = SYSTEMTIME::default();
    let mut utc = SYSTEMTIME::default();
    let mut out = FILETIME::default();
    // SAFETY: valid in/out pointers; None = current time zone.
    let ok = unsafe {
        FileTimeToSystemTime(&ft, &mut local).is_ok()
            && TzSpecificLocalTimeToSystemTime(None, &local, &mut utc).is_ok()
            && SystemTimeToFileTime(&utc, &mut out).is_ok()
    };
    ok.then(|| (u64::from(out.dwHighDateTime) << 32) | u64::from(out.dwLowDateTime))
}

const DAY: u64 = 86_400 * 10_000_000;

/// Reads the fields into a query, or returns a message for the status line.
fn read_query(dlg: HWND) -> Result<(SearchQuery, String), String> {
    let root_text = get_text(dlg, ID_ROOT);
    let root = WPath::parse(&root_text).ok_or_else(|| {
        format!("\"{root_text}\" is not a full path (like C:\\ or \\\\server\\share).")
    })?;
    let opt = |id: i32| {
        let s = get_text(dlg, id);
        let s = s.trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    let size = |id: i32, what: &str| -> Result<Option<u64>, String> {
        match opt(id) {
            None => Ok(None),
            Some(s) => search::parse_size(&s).map(Some).ok_or_else(|| {
                format!("{what}: \"{s}\" is not a size (examples: 500, 10K, 2.5M, 1G).")
            }),
        }
    };
    let date = |id: i32, what: &str| -> Result<Option<u64>, String> {
        match opt(id) {
            None => Ok(None),
            Some(s) => local_date(&s)
                .map(Some)
                .ok_or_else(|| format!("{what}: \"{s}\" is not a date (YYYY-MM-DD).")),
        }
    };
    let max_depth = match opt(ID_DEPTH) {
        None => None,
        Some(s) => Some(
            s.parse::<u32>()
                .map_err(|_| format!("Depth: \"{s}\" is not a number (0 = only this folder)."))?,
        ),
    };
    let masks_text = get_text(dlg, ID_MASK);
    let text = opt(ID_TEXT);
    let title = match (&text, masks_text.trim()) {
        (Some(t), "") => format!("Search: \"{t}\""),
        (Some(t), m) => format!("Search: {m} \"{t}\""),
        (None, "") => "Search: *".to_string(),
        (None, m) => format!("Search: {m}"),
    };
    let query = SearchQuery {
        roots: vec![root],
        masks: MaskSet::parse(&masks_text),
        min_size: size(ID_SMIN, "Size from")?,
        max_size: size(ID_SMAX, "Size to")?,
        newer_than: date(ID_DMIN, "Modified from")?,
        // "to" is inclusive: everything before the next midnight.
        older_than: date(ID_DMAX, "Modified to")?.map(|t| t + DAY),
        content: text,
        case_sensitive: checked(dlg, ID_CASE),
        max_content_size: None,
        max_depth,
        skip_hidden: checked(dlg, ID_HIDDEN),
        include_dirs: checked(dlg, ID_DIRS),
        max_hits: Some(MAX_HITS),
        threads: 0,
    };
    Ok((query, title))
}

fn start(dlg: HWND, st: &State) {
    if st.running.get() {
        return;
    }
    let (query, title) = match read_query(dlg) {
        Ok(q) => q,
        Err(msg) => {
            set_status(dlg, &msg);
            return;
        }
    };
    *st.root.borrow_mut() = query.roots.first().cloned();
    *st.title.borrow_mut() = title;
    st.hits.borrow_mut().clear();
    st.sorted.set(0);
    let list = st.list.get();
    listview::set_count(list, 0, false);
    let id = st.id.get() + 1;
    st.id.set(id);
    let raw = dlg.0 as isize;
    let handle = search::start(id, query, st.tx.clone(), move || {
        // SAFETY: posting to a window that may be gone just fails.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(raw as _)),
                WM_APP_SEARCH_EVENT,
                WPARAM(0),
                LPARAM(0),
            );
        }
    });
    *st.handle.borrow_mut() = Some(handle);
    st.running.set(true);
    set_status(dlg, "Searching...");
    update_buttons(dlg, st);
    // SAFETY: valid HWND. Keep the keyboard usable: Esc stops, arrows browse results.
    unsafe {
        let _ = SetFocus(Some(list));
    }
}

fn stop(st: &State) {
    if let Some(h) = st.handle.borrow().as_ref() {
        h.cancel();
    }
}

fn status_line(stats: &SearchStats, running: bool) -> String {
    format!(
        "{}{} found; {} folders, {} files scanned{}",
        if running { "Searching... " } else { "" },
        group_thousands(stats.hits),
        group_thousands(stats.dirs),
        group_thousands(stats.files),
        if stats.errors > 0 {
            format!("; {} not readable", group_thousands(stats.errors))
        } else {
            String::new()
        }
    )
}

fn compare(a: &Hit, b: &Hit, col: usize) -> Ordering {
    match col {
        1 => cmp_ignore_case(a.dir.as_wide(), b.dir.as_wide())
            .then_with(|| cmp_ignore_case(&a.entry.name, &b.entry.name)),
        2 => a.entry.size.cmp(&b.entry.size),
        3 => a.entry.mtime.cmp(&b.entry.mtime),
        _ => cmp_ignore_case(&a.entry.name, &b.entry.name),
    }
}

/// Brings `items` into order when its first `sorted` items already are: only the newer
/// tail is sorted, then merged in. The result is what a stable sort of all of `items` gives,
/// at the cost of sorting the tail and one pass of moves (not a sort of everything).
fn settle<T>(items: &mut Vec<T>, sorted: usize, cmp: &dyn Fn(&T, &T) -> Ordering) {
    let mut tail = items.split_off(sorted.min(items.len()));
    if tail.is_empty() {
        return;
    }
    tail.sort_by(|a, b| cmp(a, b));
    if items.is_empty() {
        *items = tail;
        return;
    }
    // Where each new item goes: after the items in order that are not greater (stable).
    // The tail is in order, so each search starts where the last one ended.
    let mut cuts = Vec::with_capacity(tail.len());
    let mut at = 0;
    for t in &tail {
        at += items[at..].partition_point(|h| cmp(h, t) != Ordering::Greater);
        cuts.push(at);
    }
    let mut head = std::mem::take(items).into_iter();
    let mut out = Vec::with_capacity(head.len() + tail.len());
    let mut taken = 0;
    for (t, cut) in tail.into_iter().zip(cuts) {
        out.extend(head.by_ref().take(cut - taken));
        taken = cut;
        out.push(t);
    }
    out.extend(head);
    *items = out;
}

/// While streaming, results are put in order after every batch while there are few, and
/// at most once a second when there are many (each merge moves all of them).
fn order_due(len: usize, done: bool, since_last: Duration) -> bool {
    done || len < RESORT_EVERY_BATCH_BELOW || since_last >= Duration::from_secs(1)
}

/// Sorts all results (the sort order changed).
fn sort_hits(st: &State) {
    st.sorted.set(0);
    order_new_hits(st);
}

/// Merges the results that arrived since the last time into the sorted ones.
fn order_new_hits(st: &State) {
    let Some((col, desc)) = st.sort.get() else {
        return;
    };
    let mut hits = st.hits.borrow_mut();
    let cmp = |a: &Hit, b: &Hit| {
        let o = compare(a, b, col);
        if desc { o.reverse() } else { o }
    };
    settle(&mut hits, st.sorted.get(), &cmp);
    st.sorted.set(hits.len());
    st.last_sort.set(Instant::now());
}

fn on_events(dlg: HWND, st: &State) {
    let mut appended = false;
    let mut done = None;
    let mut last_stats = None;
    while let Ok(ev) = st.rx.try_recv() {
        if ev.id() != st.id.get() {
            continue;
        }
        match ev {
            SearchEvent::Batch { hits, stats, .. } => {
                if !hits.is_empty() {
                    st.hits.borrow_mut().extend(hits);
                    appended = true;
                }
                last_stats = Some(stats);
            }
            SearchEvent::Done {
                stats,
                cancelled,
                limited,
                errors,
                elapsed,
                ..
            } => {
                done = Some((stats, cancelled, limited, errors, elapsed));
            }
        }
    }
    let list = st.list.get();
    if appended || done.is_some() {
        let len = st.hits.borrow().len();
        let resort = order_due(len, done.is_some(), st.last_sort.get().elapsed());
        if resort {
            order_new_hits(st);
        }
        listview::set_count(list, len, true);
        if resort && st.sort.get().is_some() {
            listview::invalidate(list);
        }
        if listview::cursor(list).is_none() && len > 0 {
            listview::set_cursor(list, 0);
        }
    }
    if let Some((stats, cancelled, limited, errors, elapsed)) = done {
        st.running.set(false);
        st.handle.borrow_mut().take();
        let mut text = format!(
            "{} in {:.1} s{}",
            status_line(&stats, false),
            elapsed.as_secs_f64(),
            if cancelled {
                " (stopped)"
            } else if limited {
                " (result limit reached)"
            } else {
                ""
            }
        );
        if let Some(e) = errors.first() {
            let msg =
                windows::core::Error::from_hresult(windows::core::HRESULT(e.hresult)).message();
            text.push_str(&format!(". First: {}: {}", e.path, msg.trim_end()));
        }
        set_status(dlg, &text);
        update_buttons(dlg, st);
    } else if let Some(stats) = last_stats {
        set_status(dlg, &status_line(&stats, true));
        if appended {
            update_buttons(dlg, st);
        }
    }
}

fn selected_hit(st: &State) -> Option<Hit> {
    let row = listview::cursor(st.list.get())?;
    st.hits.borrow().get(row).cloned()
}

fn goto(st: &State) {
    let Some(hit) = selected_hit(st) else {
        return;
    };
    hand_goto(hit.path());
    // SAFETY: valid HWND; the message carries no pointer. No borrow of `st` is held.
    unsafe {
        SendMessageW(
            st.main,
            WM_APP_SEARCH_GOTO,
            Some(WPARAM(0)),
            Some(LPARAM(0)),
        );
    }
}

/// Relative name of `hit` under `root` ("sub\file.txt"), or None if it is not below it.
fn relative_name(root: &WPath, hit: &Hit) -> Option<Vec<u16>> {
    let r = root.as_wide();
    let d = hit.dir.as_wide();
    if d.len() < r.len() || !d[..r.len()].eq_ignore_ascii_case_u16(r) {
        return None;
    }
    let bs = b'\\' as u16;
    let mut rest = &d[r.len()..];
    if r.last() != Some(&bs) && !rest.is_empty() {
        // "C:\Data" must not match "C:\Database".
        if rest[0] != bs {
            return None;
        }
        rest = &rest[1..];
    }
    let mut name = rest.to_vec();
    if !name.is_empty() {
        name.push(b'\\' as u16);
    }
    name.extend_from_slice(&hit.entry.name);
    Some(name)
}

trait EqIgnoreCase {
    fn eq_ignore_ascii_case_u16(&self, other: &[u16]) -> bool;
}

impl EqIgnoreCase for [u16] {
    fn eq_ignore_ascii_case_u16(&self, other: &[u16]) -> bool {
        self.len() == other.len() && cmp_ignore_case(self, other) == Ordering::Equal
    }
}

fn feed(st: &State) {
    let Some(root) = st.root.borrow().clone() else {
        return;
    };
    let entries: Vec<Entry> = st
        .hits
        .borrow()
        .iter()
        .filter_map(|h| {
            let name = relative_name(&root, h)?;
            Some(Entry::new(
                &name,
                h.entry.size,
                h.entry.mtime,
                h.entry.attrs,
            ))
        })
        .collect();
    hand_feed(Feed {
        root,
        title: st.title.borrow().clone(),
        entries,
    });
    // SAFETY: valid HWND; the message carries no pointer.
    unsafe {
        SendMessageW(
            st.main,
            WM_APP_SEARCH_FEED,
            Some(WPARAM(0)),
            Some(LPARAM(0)),
        );
    }
}

fn get_disp_info(st: &State, item: &mut LVITEMW) {
    let Ok(hits) = st.hits.try_borrow() else {
        copy_text(item, &[]);
        return;
    };
    let Some(hit) = hits.get(item.iItem.max(0) as usize) else {
        return;
    };
    let e = &hit.entry;
    if item.mask.contains(LVIF_IMAGE)
        && let Ok(mut icons) = st.icons.try_borrow_mut()
        && let Some(icons) = icons.as_mut()
    {
        item.iImage = if e.is_dir() {
            icons.folder
        } else {
            icons.for_ext(e.ext())
        };
    }
    if !item.mask.contains(LVIF_TEXT) {
        return;
    }
    match item.iSubItem {
        0 => copy_text(item, &e.name),
        1 => copy_text(item, hit.dir.as_wide()),
        2 if e.is_dir() => copy_str(item, "<DIR>"),
        2 => copy_str(item, &group_thousands(e.size)),
        3 => copy_str(item, &format_filetime(e.mtime)),
        _ => copy_text(item, &[]),
    }
}

fn header_custom_draw(st: &State, lparam: LPARAM) -> Option<isize> {
    let colors = st.colors.get();
    if !colors.dark {
        return None;
    }
    // SAFETY: NM_CUSTOMDRAW from a header carries an NMCUSTOMDRAW.
    let cd = unsafe { &*(lparam.0 as *const NMCUSTOMDRAW) };
    if cd.dwDrawStage == CDDS_PREPAINT {
        return Some(CDRF_NOTIFYITEMDRAW as isize);
    }
    if cd.dwDrawStage == CDDS_ITEMPREPAINT {
        // SAFETY: hdc is the header's paint DC for this item.
        unsafe {
            SetTextColor(cd.hdc, colors.text);
        }
        return Some(0);
    }
    None
}

fn on_notify(dlg: HWND, st: &State, lparam: LPARAM) -> Option<isize> {
    // SAFETY: WM_NOTIFY lparam points to an NMHDR valid for the call.
    let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
    let list = st.list.get();
    if hdr.hwndFrom == listview::header(list) && hdr.code == NM_CUSTOMDRAW {
        return header_custom_draw(st, lparam);
    }
    if hdr.hwndFrom != list {
        return None;
    }
    match hdr.code {
        LVN_GETDISPINFOW => {
            // SAFETY: code identifies an NMLVDISPINFOW.
            let info = unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) };
            get_disp_info(st, &mut info.item);
        }
        LVN_COLUMNCLICK => {
            // SAFETY: code identifies an NMLISTVIEW.
            let nm = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
            let col = nm.iSubItem.max(0) as usize;
            let desc = match st.sort.get() {
                Some((c, d)) if c == col => !d,
                _ => col >= 2, // size and date: biggest/newest first
            };
            let keep = selected_hit(st).map(|h| (h.dir.clone(), h.entry.name.clone()));
            st.sort.set(Some((col, desc)));
            sort_hits(st);
            listview::set_sort_arrow(list, col, desc);
            listview::invalidate(list);
            if let Some((dir, name)) = keep {
                let row = st
                    .hits
                    .borrow()
                    .iter()
                    .position(|h| h.dir == dir && h.entry.name == name);
                if let Some(row) = row {
                    listview::set_cursor(list, row);
                }
            }
        }
        NM_DBLCLK => goto(st),
        LVN_ITEMCHANGED => {}
        _ => {}
    }
    let _ = dlg;
    Some(0)
}

/// Minimum outer window size for WM_GETMINMAXINFO.
fn min_track_size(dlg: HWND) -> POINT {
    let (bx, by) = base_units(dlg);
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: MIN_DU.0 * bx / 4,
        bottom: MIN_DU.1 * by / 8,
    };
    // SAFETY: valid HWND; frame size from the actual styles and DPI.
    unsafe {
        let style = WINDOW_STYLE(GetWindowLongW(dlg, GWL_STYLE) as u32);
        let ex = WINDOW_EX_STYLE(GetWindowLongW(dlg, GWL_EXSTYLE) as u32);
        let dpi = GetDpiForWindow(dlg);
        let _ = windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi(&mut rc, style, false, ex, dpi);
    }
    POINT {
        x: rc.right - rc.left,
        y: rc.bottom - rc.top,
    }
}

fn result(dlg: HWND, value: isize) -> isize {
    // SAFETY: valid dialog HWND; DWLP_MSGRESULT carries the notification result.
    unsafe {
        SetWindowLongPtrW(dlg, WINDOW_LONG_PTR_INDEX(DWLP_MSGRESULT as i32), value);
    }
    1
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
    if msg == WM_INITDIALOG {
        // SAFETY: lparam is the Box<State> pointer from `open`; ownership moves to the
        // dialog and is released in WM_NCDESTROY.
        unsafe {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, lparam.0);
        }
        DIALOG.store(dlg.0 as isize, AtomicOrdering::Relaxed);
        if let Some(st) = state(dlg) {
            init(dlg, st);
        }
        // SAFETY: valid HWND.
        unsafe {
            let _ = SetFocus(Some(item(dlg, ID_MASK)));
        }
        return 0;
    }
    if msg == WM_NCDESTROY {
        // SAFETY: we own the State; clear the pointer first so nothing can reach it.
        unsafe {
            let p = SetWindowLongPtrW(dlg, GWLP_USERDATA, 0) as *mut State;
            if !p.is_null() {
                let st = Box::from_raw(p);
                for b in [st.bg_brush.get(), st.edit_brush.get()] {
                    if !b.is_invalid() {
                        let _ = DeleteObject(HGDIOBJ(b.0));
                    }
                }
            }
        }
        return 0;
    }
    let Some(st) = state(dlg) else {
        return 0;
    };
    match msg {
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let c = st.colors.get();
            let hdc = HDC(wparam.0 as _);
            // SAFETY: hdc is the control's paint DC for this message.
            unsafe {
                SetTextColor(hdc, c.text);
                SetBkColor(hdc, c.bg);
            }
            st.bg_brush.get().0 as isize
        }
        WM_CTLCOLOREDIT => {
            let c = st.colors.get();
            let hdc = HDC(wparam.0 as _);
            // SAFETY: as above.
            unsafe {
                SetTextColor(hdc, c.text);
                SetBkColor(hdc, c.edit_bg);
            }
            st.edit_brush.get().0 as isize
        }
        WM_SIZE => {
            layout(dlg);
            0
        }
        WM_GETMINMAXINFO => {
            // SAFETY: lparam points to a MINMAXINFO for this message.
            let mmi = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            mmi.ptMinTrackSize = min_track_size(dlg);
            0
        }
        WM_APP_SEARCH_EVENT => {
            on_events(dlg, st);
            1
        }
        WM_NOTIFY => match on_notify(dlg, st, lparam) {
            Some(v) => result(dlg, v),
            None => 0,
        },
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            match id {
                _ if id == IDOK.0 => {
                    // Enter in the result list opens the file's folder instead.
                    // SAFETY: no preconditions.
                    let focus = unsafe { GetFocus() };
                    if focus == st.list.get() {
                        goto(st);
                    } else {
                        start(dlg, st);
                    }
                }
                _ if id == IDCANCEL.0 => {
                    if st.running.get() {
                        stop(st);
                    } else {
                        // SAFETY: valid HWND.
                        unsafe {
                            let _ = DestroyWindow(dlg);
                        }
                    }
                }
                ID_STOP => stop(st),
                ID_GOTO => goto(st),
                ID_FEED => feed(st),
                ID_L_CASE | ID_L_HIDDEN | ID_L_DIRS if code == STN_CLICKED => {
                    let check = match id {
                        ID_L_CASE => ID_CASE,
                        ID_L_HIDDEN => ID_HIDDEN,
                        _ => ID_DIRS,
                    };
                    set_checked(dlg, check, !checked(dlg, check));
                }
                _ => return 0,
            }
            1
        }
        WM_CLOSE => {
            stop(st);
            // SAFETY: valid HWND.
            unsafe {
                let _ = DestroyWindow(dlg);
            }
            1
        }
        WM_DESTROY => {
            stop(st);
            DIALOG.store(0, AtomicOrdering::Relaxed);
            // Give the keyboard back to the main window.
            // SAFETY: valid HWND (or a no-op if the main window is going away too).
            unsafe {
                let _ = SetForegroundWindow(st.main);
            }
            0
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn the_main_window_takes_only_what_the_dialog_handed_over() {
        // A message from anyone else finds nothing to take.
        assert!(take_goto().is_none());
        let p = WPath::parse(r"C:\x\a.txt").unwrap();
        hand_goto(p.clone());
        assert_eq!(take_goto(), Some(p));
        assert!(take_goto().is_none(), "taken once");
        assert!(take_feed().is_none());
    }

    fn hit(dir: &str, name: &str) -> Hit {
        let n: Vec<u16> = name.encode_utf16().collect();
        Hit {
            dir: Arc::new(WPath::parse(dir).unwrap()),
            entry: Entry::new(&n, 1, 1, 0x20),
        }
    }

    fn rel(root: &str, h: &Hit) -> Option<String> {
        relative_name(&WPath::parse(root).unwrap(), h).map(|v| String::from_utf16_lossy(&v))
    }

    /// (key, arrival number): the key is compared, the number shows stability.
    fn settled(items: &[(u32, u32)], sorted: usize, desc: bool) -> Vec<(u32, u32)> {
        let mut v = items.to_vec();
        let cmp = |a: &(u32, u32), b: &(u32, u32)| {
            let o = a.0.cmp(&b.0);
            if desc { o.reverse() } else { o }
        };
        settle(&mut v, sorted, &cmp);
        v
    }

    #[test]
    fn settling_merges_the_new_tail_like_a_stable_sort() {
        let mut seed = 1u32;
        let items: Vec<(u32, u32)> = (0..500)
            .map(|i| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                ((seed >> 16) % 40, i)
            })
            .collect();
        for desc in [false, true] {
            for sorted in [0, 1, 37, 250, 499, 500] {
                // The head is in order already, as after an earlier merge.
                let mut v = items.clone();
                v[..sorted].sort_by(|a, b| {
                    let o = a.0.cmp(&b.0);
                    if desc { o.reverse() } else { o }
                });
                let mut want = v.clone();
                want.sort_by(|a, b| {
                    let o = a.0.cmp(&b.0);
                    if desc { o.reverse() } else { o }
                });
                assert_eq!(
                    settled(&v, sorted, desc),
                    want,
                    "sorted {sorted}, desc {desc}"
                );
            }
        }
        assert!(settled(&[], 0, false).is_empty());
    }

    #[test]
    fn many_results_are_ordered_at_most_once_a_second() {
        let soon = Duration::from_millis(200);
        let later = Duration::from_secs(1);
        assert!(order_due(10, false, soon), "few: after every batch");
        assert!(!order_due(RESORT_EVERY_BATCH_BELOW, false, soon));
        assert!(order_due(RESORT_EVERY_BATCH_BELOW, false, later));
        assert!(order_due(1_000_000, true, soon), "always at the end");
    }

    #[test]
    fn relative_names() {
        assert_eq!(rel(r"C:\", &hit(r"C:\", "a.txt")).as_deref(), Some("a.txt"));
        assert_eq!(
            rel(r"C:\", &hit(r"C:\Windows\System32", "x.dll")).as_deref(),
            Some(r"Windows\System32\x.dll")
        );
        assert_eq!(
            rel(r"c:\data", &hit(r"C:\Data\sub", "f")).as_deref(),
            Some(r"sub\f")
        );
        assert_eq!(rel(r"D:\x", &hit(r"C:\x", "f")), None);
        assert_eq!(rel(r"C:\Data", &hit(r"C:\Database", "f")), None);
    }
}
