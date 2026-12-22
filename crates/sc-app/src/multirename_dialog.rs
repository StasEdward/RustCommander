//! The Multi-Rename window (Ctrl+M): masks, find and replace, case and counter on top, below
//! them the list of old and new names, made again with every key. It renames on a
//! thread, shows what became of each item and can take it back until it is closed; for an
//! archive it only gives back the new names.

use crate::copy_dialog::{add_string, text_of, theme_control};
use crate::darkmode::DarkMode;
use crate::dialog::{
    BUTTON, COMBO, EDIT, STATIC, TemplateItem, item_hwnd, set_item_text, template_of,
};
use crate::listview::{self, Column};
use crate::theme::Theme;
use crate::util::{copy_str, copy_text};
use crate::window::hresult_text;
use sc_core::multirename::run::{Fate, Pair, run};
use sc_core::multirename::{Case, Neighbours, Rules, Source, Status, preview};
use sc_core::path::WPath;
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    HDC, RDW_ALLCHILDREN, RDW_INVALIDATE, RedrawWindow, SetBkColor, SetTextColor,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const ID_NAME: i32 = 700;
const ID_EXT: i32 = 701;
const ID_FIND: i32 = 702;
const ID_REPLACE: i32 = 703;
const ID_CASE: i32 = 704;
const ID_START: i32 = 705;
const ID_STEP: i32 = 706;
const ID_DIGITS: i32 = 707;
const ID_LIST: i32 = 708;
const ID_SUMMARY: i32 = 709;
const ID_UNDO: i32 = 710;
const ID_HINT: i32 = 711;
/// The label of a field is the field + 20.
const LABEL: i32 = 20;

const TIMER: usize = 1;
const SS_NOPREFIX: u32 = 0x0080;
const SS_ENDELLIPSIS: u32 = 0x4000;

const FIELDS: [(i32, &str); 8] = [
    (ID_NAME, "Name:"),
    (ID_EXT, "Extension:"),
    (ID_FIND, "Find:"),
    (ID_REPLACE, "Replace with:"),
    (ID_CASE, "Case:"),
    (ID_START, "Counter: start"),
    (ID_STEP, "step"),
    (ID_DIGITS, "digits"),
];
const CASES: [(Case, &str); 4] = [
    (Case::Keep, "Unchanged"),
    (Case::Upper, "UPPER CASE"),
    (Case::Lower, "lower case"),
    (Case::First, "First letter"),
];
const COLUMNS: [Column; 3] = [
    ("Old name", 250, false),
    ("New name", 0, false),
    ("Status", 220, false),
];
/// The same once something was tried: the reasons need the room.
const RESULT_COLUMNS: [Column; 3] = [
    ("Old name", 160, false),
    ("New name", 160, false),
    ("Status", 0, false),
];
/// First and smallest client size in dialog units.
const SIZE: (i16, i16) = (440, 260);
const MIN: (i32, i32) = (380, 160);

pub struct Init {
    /// None for an archive: the caller renames there.
    pub folder: Option<WPath>,
    pub sources: Vec<Source>,
    pub all: Neighbours,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Edit,
    /// Renaming, or taking it back.
    Running {
        undo: bool,
    },
    Done,
}

struct Row {
    old: Vec<u16>,
    new: Vec<u16>,
    status: String,
    /// In the error color.
    bad: bool,
}

/// A run on its thread.
struct Work {
    /// The places of the pairs in the sources.
    at: Vec<usize>,
    pairs: Vec<Pair>,
    done: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
    end: Receiver<Vec<Fate>>,
}

/// Shared references only: the dialog procedure is re-entered by the messages it sends.
struct State<'a> {
    dark: &'a DarkMode,
    theme: &'a Theme,
    init: &'a Init,
    list: Cell<HWND>,
    /// The fields are filled: from now on a change counts.
    ready: Cell<bool>,
    phase: Cell<Phase>,
    rows: RefCell<Vec<Row>>,
    /// The rows are what came of a run, not a preview.
    results: Cell<bool>,
    /// What each source is called now.
    names: RefCell<Vec<Vec<u16>>>,
    work: RefCell<Option<Work>>,
    /// Something was renamed or tried.
    ran: Cell<bool>,
    /// To be renamed in the archive.
    chosen: RefCell<Option<Vec<Pair>>>,
}

/// The window over `owner`; returns when it is closed. None when nothing was tried, else
/// what is called otherwise than before, after any Undo; for an archive what to rename.
pub fn show(owner: HWND, dark: &DarkMode, theme: &Theme, init: &Init) -> Option<Vec<Pair>> {
    let state = State {
        dark,
        theme,
        init,
        list: Cell::new(HWND::default()),
        ready: Cell::new(false),
        phase: Cell::new(Phase::Edit),
        rows: RefCell::new(Vec::new()),
        results: Cell::new(false),
        names: RefCell::new(init.sources.iter().map(|s| s.name.clone()).collect()),
        work: RefCell::new(None),
        ran: Cell::new(false),
        chosen: RefCell::new(None),
    };
    let template = build_template();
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
    let chosen = state.chosen.take();
    chosen.or_else(|| state.ran.get().then(|| state.standing()))
}

/// The controls; `layout` places them. Their order is the tab order.
fn build_template() -> Vec<u32> {
    let tab = WS_TABSTOP.0;
    let edit = ES_AUTOHSCROLL as u32 | WS_BORDER.0 | tab;
    let mut items: Vec<TemplateItem> = Vec::new();
    for (id, _) in FIELDS {
        items.push((SS_NOPREFIX, [0; 4], id + LABEL, STATIC));
        items.push(if id == ID_CASE {
            let combo = CBS_DROPDOWNLIST as u32 | tab | WS_VSCROLL.0;
            (combo, [0, 0, 80, 80], id, COMBO)
        } else {
            (edit, [0; 4], id, EDIT)
        });
    }
    let line = SS_NOPREFIX | SS_ENDELLIPSIS;
    items.extend([
        (line, [0; 4], ID_HINT, STATIC),
        (line, [0; 4], ID_SUMMARY, STATIC),
        (BS_DEFPUSHBUTTON as u32 | tab, [0; 4], IDOK.0, BUTTON),
        (tab, [0; 4], ID_UNDO, BUTTON),
        (tab, [0; 4], IDCANCEL.0, BUTTON),
    ]);
    let style = (WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_MAXIMIZEBOX).0
        | WS_CLIPCHILDREN.0
        | (DS_SETFONT | DS_CENTER) as u32;
    template_of(style, "Multi-Rename", SIZE, &items)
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
    // the stack of `show` for the whole modal loop, on this thread, and only shared
    // references to it are made.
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
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT
        | WM_CTLCOLORLISTBOX => {
            let p = &st.theme.palette;
            let field = matches!(msg, WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX);
            let hdc = HDC(wparam.0 as _);
            // SAFETY: the DC of a control about to be painted.
            unsafe {
                SetTextColor(hdc, p.text);
                SetBkColor(hdc, if field { p.panel_bg } else { p.status_bg });
            }
            let brushes = &st.theme.brushes;
            let brush = if field {
                brushes.panel_bg
            } else {
                brushes.status_bg
            };
            brush.0 as isize
        }
        WM_COMMAND => {
            let (id, code) = ((wparam.0 & 0xFFFF) as i32, (wparam.0 >> 16 & 0xFFFF) as u32);
            command(dlg, st, id, code)
        }
        WM_NOTIFY => notify(dlg, st, lparam),
        WM_TIMER if wparam.0 == TIMER => {
            on_timer(dlg, st);
            1
        }
        WM_SIZE => {
            layout(dlg, st);
            0
        }
        WM_GETMINMAXINFO => {
            // SAFETY: lparam is a MINMAXINFO for the call.
            unsafe { (*(lparam.0 as *mut MINMAXINFO)).ptMinTrackSize = smallest(dlg) };
            0
        }
        _ => 0,
    }
}

fn init_dialog(dlg: HWND, st: &State) {
    let start = Rules::default();
    for (id, label) in FIELDS {
        set_item_text(dlg, id + LABEL, label);
    }
    for (id, text) in [
        (ID_NAME, start.name.as_str()),
        (ID_EXT, start.ext.as_str()),
        (ID_START, "1"),
        (ID_STEP, "1"),
        (ID_DIGITS, "1"),
        (
            ID_HINT,
            "[N] name   [N2-5] part of it   [E] extension   [C] counter   [YMD] [hms] date and time",
        ),
        (IDOK.0, "Rename"),
        (ID_UNDO, "Undo"),
        (IDCANCEL.0, "Close"),
    ] {
        set_item_text(dlg, id, text);
    }
    let case = item_hwnd(dlg, ID_CASE);
    for (_, name) in CASES {
        add_string(case, name);
    }
    send(case, CB_SETCURSEL, 0, 0);
    // SAFETY: no preconditions.
    let hinstance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
    let id = ID_LIST as usize;
    if let Ok(list) = listview::create_with(dlg, id, hinstance.into(), st.theme, &COLUMNS) {
        listview::apply_theme(list, st.theme, st.dark);
        // The dialog's font, which follows its own DPI.
        send(list, WM_SETFONT, send(dlg, WM_GETFONT, 0, 0) as usize, 1);
        st.list.set(list);
        // SAFETY: valid HWND; the list goes with the dialog, before the State does.
        unsafe {
            let _ = SetWindowSubclass(list, Some(list_proc), 1, st as *const State as usize);
        }
        // Between the fields and the buttons for Tab.
        // SAFETY: valid HWNDs of this dialog.
        unsafe {
            let after = Some(item_hwnd(dlg, ID_SUMMARY));
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            let _ = SetWindowPos(list, after, 0, 0, 0, 0, flags);
        }
    }
    let use_dark = st.theme.is_dark && st.dark.undoc_active();
    for id in [IDOK.0, ID_UNDO, IDCANCEL.0] {
        let button = item_hwnd(dlg, id);
        theme_control(st.dark, button, use_dark, w!("DarkMode_Explorer"));
    }
    for (id, _) in FIELDS {
        let field = item_hwnd(dlg, id);
        theme_control(st.dark, field, use_dark, w!("DarkMode_CFD"));
    }
    st.dark.apply_to_window(dlg, st.theme.is_dark);
    crate::util::center_on_owner(dlg);
    layout(dlg, st);
    st.ready.set(true);
    show_preview(dlg, st);
    if st.init.folder.is_none() {
        // SAFETY: valid HWND.
        unsafe {
            let _ = ShowWindow(item_hwnd(dlg, ID_UNDO), SW_HIDE);
        }
    }
    focus_name(dlg);
}

fn focus_name(dlg: HWND) {
    let name = item_hwnd(dlg, ID_NAME);
    send(name, EM_SETSEL, 0, -1);
    focus(name);
}

fn focus(h: HWND) {
    // SAFETY: valid HWND.
    unsafe {
        let _ = SetFocus(Some(h));
    }
}

/// Pixels of 4 by 8 dialog units.
fn units(dlg: HWND) -> (i32, i32) {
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

fn smallest(dlg: HWND) -> POINT {
    let (ux, uy) = units(dlg);
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: MIN.0 * ux / 4,
        bottom: MIN.1 * uy / 8,
    };
    // SAFETY: valid HWND; the frame's size from its styles and DPI.
    unsafe {
        let style = WINDOW_STYLE(GetWindowLongW(dlg, GWL_STYLE) as u32);
        let ex = WINDOW_EX_STYLE(GetWindowLongW(dlg, GWL_EXSTYLE) as u32);
        let _ = AdjustWindowRectExForDpi(&mut rc, style, false, ex, GetDpiForWindow(dlg));
    }
    POINT {
        x: rc.right - rc.left,
        y: rc.bottom - rc.top,
    }
}

fn layout(dlg: HWND, st: &State) {
    let mut rc = RECT::default();
    // SAFETY: valid HWND.
    unsafe {
        let _ = GetClientRect(dlg, &mut rc);
    }
    let (ux, uy) = units(dlg);
    let (width, height) = (rc.right * 4 / ux, rc.bottom * 8 / uy);
    let place = |h: HWND, x: i32, y: i32, w: i32, high: i32| {
        // SAFETY: valid child HWND.
        unsafe {
            let _ = SetWindowPos(
                h,
                None,
                x * ux / 4,
                y * uy / 8,
                (w * ux / 4).max(0),
                (high * uy / 8).max(0),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    };
    // A field with its label, which sits lower to line the texts up.
    let field = |id: i32, x: i32, y: i32, label: i32, w: i32| {
        place(item_hwnd(dlg, id + LABEL), x, y + 2, label, 10);
        let high = if id == ID_CASE { 80 } else { 12 };
        place(item_hwnd(dlg, id), x + label, y, w, high);
    };
    let (m, right) = (7, width - 7);
    let middle = width / 2 + 4;
    let half = middle - m - 36 - 8;
    field(ID_NAME, m, 7, 36, half);
    field(ID_EXT, middle, 7, 52, right - middle - 52);
    field(ID_FIND, m, 23, 36, half);
    field(ID_REPLACE, middle, 23, 52, right - middle - 52);
    field(ID_CASE, m, 39, 36, 80);
    field(ID_START, middle, 39, 52, 30);
    field(ID_STEP, middle + 87, 39, 19, 24);
    field(ID_DIGITS, middle + 135, 39, 23, 16);
    place(item_hwnd(dlg, ID_HINT), m, 57, right - m, 10);
    let buttons = height - 21;
    place(st.list.get(), m, 70, right - m, buttons - 6 - 70);
    place(item_hwnd(dlg, IDCANCEL.0), right - 54, buttons, 54, 14);
    place(item_hwnd(dlg, ID_UNDO), right - 112, buttons, 54, 14);
    place(item_hwnd(dlg, IDOK.0), right - 170, buttons, 54, 14);
    place(
        item_hwnd(dlg, ID_SUMMARY),
        m,
        buttons + 3,
        right - 176 - m,
        10,
    );
    fit_columns(st);
    // SAFETY: valid HWND. Labels whose background moved are painted again.
    unsafe {
        let _ = RedrawWindow(Some(dlg), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
    }
}

fn fit_columns(st: &State) {
    let columns = if st.results.get() {
        &RESULT_COLUMNS
    } else {
        &COLUMNS
    };
    if !st.list.get().is_invalid() {
        listview::fit_columns_with(st.list.get(), st.theme.dpi, columns);
    }
}

fn send(h: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: a valid HWND and plain values.
    unsafe { SendMessageW(h, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))).0 }
}

fn enable(dlg: HWND, id: i32, on: bool) {
    // SAFETY: valid HWND.
    unsafe {
        let _ = EnableWindow(item_hwnd(dlg, id), on);
    }
}

fn number(what: &str, text: &str) -> Result<i64, String> {
    let text = text.trim();
    text.parse()
        .map_err(|_| format!("{what}: \"{text}\" is not a number"))
}

fn digits(text: &str) -> Result<u8, String> {
    match text.trim().parse() {
        Ok(d @ 1..=9) => Ok(d),
        _ => Err("Digits: 1 to 9".into()),
    }
}

/// The rules in the fields, or what is wrong with them.
fn read_rules(dlg: HWND) -> Result<Rules, String> {
    let text = |id: i32| text_of(item_hwnd(dlg, id));
    let case = send(item_hwnd(dlg, ID_CASE), CB_GETCURSEL, 0, 0);
    let case = usize::try_from(case).ok().and_then(|c| CASES.get(c));
    Ok(Rules {
        name: text(ID_NAME),
        ext: text(ID_EXT),
        find: text(ID_FIND),
        replace: text(ID_REPLACE),
        case: case.map_or(Case::Keep, |c| c.0),
        start: number("Start", &text(ID_START))?,
        step: number("Step", &text(ID_STEP))?,
        digits: digits(&text(ID_DIGITS))?,
    })
}

fn status_text(status: Status) -> String {
    match status {
        Status::Rename => String::new(),
        Status::Unchanged => "unchanged".into(),
        Status::Bad(problem) => problem.to_string(),
        Status::Twice => "same new name twice".into(),
        Status::Taken => "the name is taken".into(),
    }
}

fn planned(changes: usize, problems: usize) -> String {
    let mut text = match changes {
        0 => "Nothing to rename".to_string(),
        n => format!("{n} will be renamed"),
    };
    match problems {
        0 => {}
        1 => text.push_str(", 1 problem"),
        n => text.push_str(&format!(", {n} problems")),
    }
    text
}

fn summary(fates: &[Fate], undo: bool) -> String {
    let count = |f: fn(&Fate) -> bool| fates.iter().filter(|x| f(x)).count();
    let back = if undo { " back" } else { "" };
    let mut text = format!("{} renamed{back}", count(|f| *f == Fate::Done));
    for (n, what) in [
        (
            count(|f| matches!(f, Fate::Failed(_) | Fate::Left { .. })),
            "failed",
        ),
        (count(|f| *f == Fate::Skipped), "skipped"),
    ] {
        if n > 0 {
            text.push_str(&format!(", {n} {what}"));
        }
    }
    text
}

/// The places of `fates` with the failures first.
fn result_order(fates: &[Fate]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..fates.len()).collect();
    order.sort_by_key(|&i| matches!(fates[i], Fate::Done | Fate::Skipped));
    order
}

/// Puts what `fates` made of `pairs` into `names`; `at` tells where each belongs.
fn apply(names: &mut [Vec<u16>], at: &[usize], pairs: &[Pair], fates: &[Fate]) {
    for ((&i, p), f) in at.iter().zip(pairs).zip(fates) {
        match f {
            Fate::Done => names[i].clone_from(&p.new),
            Fate::Left { temp, .. } => names[i].clone_from(temp),
            Fate::Failed(_) | Fate::Skipped => {}
        }
    }
}

/// What is not called as `before`.
fn standing(before: &[Vec<u16>], now: &[Vec<u16>]) -> Vec<Pair> {
    before
        .iter()
        .zip(now)
        .filter(|(b, n)| b != n)
        .map(|(b, n)| Pair {
            old: b.clone(),
            new: n.clone(),
        })
        .collect()
}

/// What gives everything its name of `before` again, and where each belongs.
fn taking_back(before: &[Vec<u16>], now: &[Vec<u16>]) -> (Vec<usize>, Vec<Pair>) {
    (0..now.len())
        .filter(|&i| now[i] != before[i])
        .map(|i| {
            let (old, new) = (now[i].clone(), before[i].clone());
            (i, Pair { old, new })
        })
        .unzip()
}

impl State<'_> {
    /// What this window has renamed and not taken back.
    fn standing(&self) -> Vec<Pair> {
        standing(&self.before(), &self.names.borrow())
    }

    fn before(&self) -> Vec<Vec<u16>> {
        self.init.sources.iter().map(|s| s.name.clone()).collect()
    }
}

/// The list, the summary and the Rename button for the rules in the fields.
fn show_preview(dlg: HWND, st: &State) {
    let made = read_rules(dlg)
        .and_then(|r| preview(&st.init.sources, &r, &st.init.all).map_err(|e| e.to_string()));
    let row = |s: &Source, new: Vec<u16>, status: Status| Row {
        old: s.name.clone(),
        new,
        status: status_text(status),
        bad: !matches!(status, Status::Rename | Status::Unchanged),
    };
    let (rows, text, ready) = match made {
        Ok(p) => {
            let (text, ready) = (planned(p.changes, p.problems), p.ready());
            let rows = st.init.sources.iter().zip(p.items);
            (rows.map(|(s, (n, k))| row(s, n, k)).collect(), text, ready)
        }
        // The old names, and what is wrong below them.
        Err(text) => {
            let old = st.init.sources.iter();
            let rows = old.map(|s| row(s, Vec::new(), Status::Rename)).collect();
            (rows, text, false)
        }
    };
    set_rows(st, rows, false);
    set_item_text(dlg, ID_SUMMARY, &text);
    enable(dlg, IDOK.0, ready);
    enable(dlg, ID_UNDO, false);
}

fn set_rows(st: &State, rows: Vec<Row>, results: bool) {
    if st.results.replace(results) != results {
        fit_columns(st);
    }
    let count = rows.len();
    // The borrow ends before the list asks for its rows.
    let same = st.rows.replace(rows).len() == count;
    if same {
        listview::invalidate(st.list.get());
    } else {
        listview::set_count(st.list.get(), count, false);
    }
}

fn command(dlg: HWND, st: &State, id: i32, code: u32) -> isize {
    let changed = code == EN_CHANGE || (id == ID_CASE && code == CBN_SELCHANGE);
    if FIELDS.iter().any(|f| f.0 == id) {
        if changed && st.ready.get() && st.phase.get() == Phase::Edit {
            show_preview(dlg, st);
        }
        return 1;
    }
    if code != BN_CLICKED {
        return 0;
    }
    match id {
        _ if id == IDOK.0 && st.phase.get() == Phase::Edit => rename(dlg, st),
        ID_UNDO if st.phase.get() == Phase::Done => {
            let (at, pairs) = taking_back(&st.before(), &st.names.borrow());
            if let Some(folder) = &st.init.folder {
                start(dlg, st, folder, at, pairs, true);
            }
        }
        _ if id == IDCANCEL.0 => {
            if let Some(work) = &*st.work.borrow() {
                // Closed only when the thread is done; this makes it stop.
                work.cancel.store(true, Ordering::Relaxed);
                return 1;
            }
            end(dlg);
        }
        _ => return 0,
    }
    1
}

fn end(dlg: HWND) {
    // SAFETY: valid dialog HWND.
    unsafe {
        let _ = EndDialog(dlg, 0);
    }
}

fn rename(dlg: HWND, st: &State) {
    // From the fields, not from the list: the same names, and never those of a preview that
    // was refused.
    let made = read_rules(dlg).ok();
    let made = made.and_then(|r| preview(&st.init.sources, &r, &st.init.all).ok());
    let Some(made) = made.filter(|p| p.ready()) else {
        return;
    };
    let (at, pairs): (Vec<usize>, Vec<Pair>) = st
        .init
        .sources
        .iter()
        .zip(made.items)
        .enumerate()
        .filter(|(_, (_, (_, status)))| *status == Status::Rename)
        .map(|(i, (s, (new, _)))| {
            let old = s.name.clone();
            (i, Pair { old, new })
        })
        .unzip();
    match &st.init.folder {
        Some(folder) => start(dlg, st, folder, at, pairs, false),
        None => {
            st.chosen.replace(Some(pairs));
            end(dlg);
        }
    }
}

/// Renames `pairs` on a thread; `on_timer` follows it.
fn start(dlg: HWND, st: &State, folder: &WPath, at: Vec<usize>, pairs: Vec<Pair>, undo: bool) {
    let (tx, end) = channel();
    let work = Work {
        at,
        pairs,
        done: Arc::default(),
        cancel: Arc::default(),
        end,
    };
    let (folder, pairs) = (folder.clone(), work.pairs.clone());
    let (done, cancel) = (work.done.clone(), work.cancel.clone());
    let thread = std::thread::Builder::new()
        .name("sc-multirename".into())
        .spawn(move || {
            let progress = |n| done.store(n, Ordering::Relaxed);
            let _ = tx.send(run(&folder, &pairs, &cancel, &progress));
        });
    if thread.is_err() {
        set_item_text(dlg, ID_SUMMARY, "Not enough memory to rename");
        return;
    }
    st.ran.set(true);
    st.phase.set(Phase::Running { undo });
    st.work.replace(Some(work));
    // Not on Cancel, which is Close a moment later: a key held down would press it.
    focus(st.list.get());
    set_item_text(dlg, IDCANCEL.0, "Cancel");
    enable_fields(dlg, false);
    enable(dlg, IDOK.0, false);
    enable(dlg, ID_UNDO, false);
    // SAFETY: valid HWND; the timer goes with the window or in `on_timer`.
    unsafe {
        SetTimer(Some(dlg), TIMER, 50, None);
    }
    on_timer(dlg, st);
}

fn enable_fields(dlg: HWND, on: bool) {
    for (id, _) in FIELDS {
        enable(dlg, id, on);
    }
}

/// Shows how far the thread is, and what came of it once it is done.
fn on_timer(dlg: HWND, st: &State) {
    let Phase::Running { undo } = st.phase.get() else {
        return;
    };
    let (progress, end) = match &*st.work.borrow() {
        Some(w) => {
            let done = w.done.load(Ordering::Relaxed);
            let text = format!("Renaming {done} of {}", w.pairs.len());
            (text, w.end.try_recv())
        }
        None => return,
    };
    if end == Err(TryRecvError::Empty) {
        set_item_text(dlg, ID_SUMMARY, &progress);
        return;
    }
    let work = st.work.take();
    // SAFETY: valid HWND.
    unsafe {
        let _ = KillTimer(Some(dlg), TIMER);
    }
    st.phase.set(Phase::Done);
    set_item_text(dlg, IDCANCEL.0, "Close");
    let (Some(work), Ok(fates)) = (work, end) else {
        // The thread died: nothing is known, so nothing is offered.
        set_item_text(dlg, ID_SUMMARY, "The renaming stopped unexpectedly");
        return;
    };
    apply(&mut st.names.borrow_mut(), &work.at, &work.pairs, &fates);
    let left = st.standing().len();
    if undo && left == 0 {
        st.phase.set(Phase::Edit);
        enable_fields(dlg, true);
        show_preview(dlg, st);
        set_item_text(dlg, ID_SUMMARY, &summary(&fates, true));
        focus_name(dlg);
        return;
    }
    let rows = result_order(&fates)
        .into_iter()
        .map(|i| {
            let (status, bad) = match &fates[i] {
                Fate::Done if undo => ("renamed back".to_string(), false),
                Fate::Done => ("renamed".to_string(), false),
                Fate::Skipped => ("skipped".to_string(), false),
                Fate::Failed(hr) => (hresult_text(*hr), true),
                Fate::Left { hr, temp } => {
                    let temp = String::from_utf16_lossy(temp);
                    (format!("now called {temp}: {}", hresult_text(*hr)), true)
                }
            };
            Row {
                old: work.pairs[i].old.clone(),
                new: work.pairs[i].new.clone(),
                status,
                bad,
            }
        })
        .collect();
    set_rows(st, rows, true);
    set_item_text(dlg, ID_SUMMARY, &summary(&fates, undo));
    enable(dlg, ID_UNDO, left > 0);
    if left == 0 {
        // Nothing was renamed: the rules stay to be changed or tried again. The next change
        // shows a preview in place of the reasons.
        st.phase.set(Phase::Edit);
        enable_fields(dlg, true);
        enable(dlg, IDOK.0, true);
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
        if msg == WM_NOTIFY
            && (*(lparam.0 as *const NMHDR)).hwndFrom == listview::header(list)
            && (*(lparam.0 as *const NMHDR)).code == NM_CUSTOMDRAW
            && let Some(answer) = draw_header(
                &*(state as *const State),
                &*(lparam.0 as *const NMCUSTOMDRAW),
            )
        {
            return answer;
        }
        DefSubclassProc(list, msg, wparam, lparam)
    })
}

/// The dark header theme of Windows leaves black text; without one all is painted here.
fn draw_header(st: &State, cd: &NMCUSTOMDRAW) -> Option<LRESULT> {
    if !st.theme.is_dark {
        return None;
    }
    if !st.dark.undoc_active() {
        return Some(listview::header_own_draw(cd, st.theme, false));
    }
    match cd.dwDrawStage {
        CDDS_PREPAINT => Some(LRESULT(CDRF_NOTIFYITEMDRAW as isize)),
        CDDS_ITEMPREPAINT => {
            // SAFETY: the header's paint DC for this item.
            unsafe { SetTextColor(cd.hdc, st.theme.palette.text) };
            Some(LRESULT(CDRF_DODEFAULT as isize))
        }
        _ => None,
    }
}

fn notify(dlg: HWND, st: &State, lparam: LPARAM) -> isize {
    // SAFETY: the lparam of WM_NOTIFY is an NMHDR, and each code below names the larger
    // struct it begins, all valid for the call.
    let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
    let list = st.list.get();
    let p = &st.theme.palette;
    let answer = |value: u32| {
        // SAFETY: valid dialog HWND; DWLP_MSGRESULT carries the answer.
        unsafe {
            let at = WINDOW_LONG_PTR_INDEX(DWLP_MSGRESULT as i32);
            SetWindowLongPtrW(dlg, at, value as isize);
        }
        1
    };
    if hdr.hwndFrom != list {
        return 0;
    }
    match hdr.code {
        LVN_GETDISPINFOW => {
            // SAFETY: as above.
            let item = unsafe { &mut (*(lparam.0 as *mut NMLVDISPINFOW)).item };
            let rows = st.rows.borrow();
            let row = usize::try_from(item.iItem).ok().and_then(|i| rows.get(i));
            if let Some(row) = row.filter(|_| item.mask.contains(LVIF_TEXT)) {
                match item.iSubItem {
                    0 => copy_text(item, &row.old),
                    1 => copy_text(item, &row.new),
                    _ => copy_str(item, &row.status),
                }
            }
            0
        }
        NM_CUSTOMDRAW => {
            // SAFETY: as above.
            let cd = unsafe { &mut *(lparam.0 as *mut NMLVCUSTOMDRAW) };
            if cd.nmcd.dwDrawStage == CDDS_PREPAINT {
                return answer(CDRF_NOTIFYITEMDRAW);
            }
            let bad = st
                .rows
                .borrow()
                .get(cd.nmcd.dwItemSpec)
                .is_some_and(|r| r.bad);
            if cd.nmcd.dwDrawStage == CDDS_ITEMPREPAINT && bad {
                cd.clrText = p.error;
            }
            answer(CDRF_DODEFAULT)
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_core::filename::NameProblem;

    #[test]
    fn undo_takes_back_what_is_called_otherwise_now() {
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let before = [w("a"), w("b"), w("c"), w("d")];
        // `b` failed, `c` was left under a temporary name.
        let now = [w("x"), w("b"), w("c.rc-ren-1-1"), w("a")];
        let (at, pairs) = taking_back(&before, &now);
        assert_eq!(at, [0, 2, 3]);
        let pair = |old: &str, new: &str| Pair {
            old: w(old),
            new: w(new),
        };
        assert_eq!(
            pairs,
            [pair("x", "a"), pair("c.rc-ren-1-1", "c"), pair("a", "d")]
        );
    }

    #[test]
    fn stamps_are_local_times() {
        assert_eq!(crate::util::stamp(0), None);
        for ticks in [133_000_000_000_000_000, 133_170_000_000_000_000] {
            let s = crate::util::stamp(ticks).unwrap();
            let text = format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                s.year, s.month, s.day, s.hour, s.minute
            );
            assert_eq!(text, crate::util::format_filetime(ticks));
            assert_eq!(u64::from(s.second), ticks / 10_000_000 % 60);
        }
    }

    #[test]
    fn numbers() {
        assert_eq!(number("Start", " -5 "), Ok(-5));
        for bad in ["", "x", "1.5"] {
            let e = number("Start", bad).unwrap_err();
            assert_eq!(e, format!("Start: \"{bad}\" is not a number"));
        }
        assert_eq!(digits("9"), Ok(9));
        for bad in ["0", "10", ""] {
            assert_eq!(digits(bad).unwrap_err(), "Digits: 1 to 9");
        }
    }

    #[test]
    fn summaries() {
        assert_eq!(planned(2, 0), "2 will be renamed");
        assert_eq!(planned(2, 1), "2 will be renamed, 1 problem");
        assert_eq!(planned(0, 3), "Nothing to rename, 3 problems");
        assert_eq!(planned(0, 0), "Nothing to rename");
        let left = Fate::Left {
            hr: 5,
            temp: vec![0x74],
        };
        let fates = [Fate::Done, Fate::Failed(5), Fate::Skipped, left, Fate::Done];
        assert_eq!(summary(&fates, false), "2 renamed, 2 failed, 1 skipped");
        assert_eq!(summary(&fates[..1], false), "1 renamed");
        assert_eq!(summary(&fates[..2], true), "1 renamed back, 1 failed");
    }

    #[test]
    fn failures_come_first() {
        let fates = [Fate::Done, Fate::Failed(5), Fate::Skipped, Fate::Failed(5)];
        assert_eq!(result_order(&fates), [1, 3, 0, 2]);
    }

    #[test]
    fn status_texts() {
        assert_eq!(status_text(Status::Rename), "");
        assert_eq!(status_text(Status::Unchanged), "unchanged");
        assert_eq!(status_text(Status::Twice), "same new name twice");
        assert_eq!(status_text(Status::Taken), "the name is taken");
        assert_eq!(
            status_text(Status::Bad(NameProblem::Empty)),
            "the name is empty"
        );
    }

    #[test]
    fn names_after_a_run() {
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let mut now = vec![w("a"), w("b"), w("c"), w("d")];
        let pair = |a: &str, b: &str| Pair {
            old: w(a),
            new: w(b),
        };
        let pairs = [pair("a", "x"), pair("c", "y"), pair("d", "z")];
        let left = Fate::Left {
            hr: 5,
            temp: w("d.tmp"),
        };
        apply(
            &mut now,
            &[0, 2, 3],
            &pairs,
            &[Fate::Done, Fate::Failed(5), left],
        );
        assert_eq!(now, [w("x"), w("b"), w("c"), w("d.tmp")]);
        let before = [w("a"), w("b"), w("c"), w("d")];
        assert_eq!(
            standing(&before, &now),
            [pair("a", "x"), pair("d", "d.tmp")]
        );
    }

    #[test]
    #[ignore = "a measurement: run it in a release build"]
    fn preview_speed() {
        let sources: Vec<Source> = (0..10_000)
            .map(|i| Source {
                name: format!("IMG_{i:05} a longer name.JPG")
                    .encode_utf16()
                    .collect(),
                is_dir: false,
                time: crate::util::stamp(133_000_000_000_000_000),
            })
            .collect();
        let all = Neighbours::new(sources.iter().map(|s| &s.name[..]));
        let rules = Rules {
            name: "[YMD]_[N1-9]_[C]".into(),
            find: "img".into(),
            replace: "Photo".into(),
            digits: 5,
            ..Rules::default()
        };
        let started = std::time::Instant::now();
        let p = preview(&sources, &rules, &all).unwrap();
        println!("{} items in {:?}", p.changes, started.elapsed());
        assert!(p.ready());
    }
}
