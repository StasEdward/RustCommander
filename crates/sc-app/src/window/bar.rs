//! The button bar: a child window over the full width under the menu, with the quick-access
//! buttons of the settings. A click runs a button, dragging one moves it, and whatever is
//! dropped on the bar becomes a new one.
//!
//! The buttons themselves are in `Settings::buttons`; what they mean is in
//! `sc_core::buttonbar`.

use super::*;
use crate::bar_icons::{self, ICON_SIZE, Loaded, OwnedIcon};
use crate::menu::Internal;
use sc_core::buttonbar::{
    self, Action, BarButton, MAX_BUTTONS, Params, ShowMode, expand, expand_env, move_button,
    program_and_args,
};
use sc_shell::dnd::{self as shell_dnd, AsyncDrop, DragFiles, DropHandler, DropRegistration};
use sc_shell::link;
use sc_shell::pick::{self, Pick};
use windows::Win32::Graphics::Gdi::CreateSolidBrush;
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE};
use windows::Win32::UI::Controls::{
    NMTTDISPINFOW, SetWindowTheme, TOOLTIPS_CLASSW, TTF_SUBCLASS, TTM_ADDTOOLW, TTM_DELTOOLW,
    TTM_POP, TTM_SETMAXTIPWIDTH, TTN_GETDISPINFOW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::core::PWSTR;

const BAR_CLASS: PCWSTR = w!("RustCommander.ButtonBar");

/// An icon has been read / buttons made from dropped files are ready (posted to the bar).
const WM_BAR_ICON: u32 = WM_APP + 1;
const WM_BAR_ADD: u32 = WM_APP + 2;

/// Sizes in 96-DPI pixels.
const BAR_HEIGHT: i32 = 28;
const BUTTON_SIZE: i32 = 24;
const SEPARATOR_WIDTH: i32 = 9;
const MORE_WIDTH: i32 = 20;
const EDGE: i32 = 4;
/// A button dragged this far above or below the bar is still over it.
const DRAG_SLACK: i32 = 24;

const EMPTY_HINT: &str =
    "Drop files, folders or programs here to add buttons, or right-click for more";

/// Where the buttons are in the bar.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct BarLayout {
    /// Buttons that fit, by their index.
    cells: Vec<(usize, RECT)>,
    /// The `>>` button, when some do not fit.
    more: Option<RECT>,
}

/// Places `widths` (one per button) in a bar `width` by `height`.
fn place(widths: &[i32], width: i32, height: i32, dpi: u32) -> BarLayout {
    let s = |v: i32| scale(v, dpi);
    let top = (height - s(BUTTON_SIZE)) / 2;
    let cell = |left: i32, w: i32| RECT {
        left,
        top,
        right: left + w,
        bottom: top + s(BUTTON_SIZE),
    };
    let total: i32 = widths.iter().sum();
    let fits = 2 * s(EDGE) + total <= width;
    let more = (!fits).then(|| {
        let left = (width - s(EDGE) - s(MORE_WIDTH)).max(0);
        cell(left, s(MORE_WIDTH))
    });
    let end = more.map_or(width, |m| m.left);
    let mut x = s(EDGE);
    let mut cells = Vec::new();
    for (i, w) in widths.iter().enumerate() {
        if x + w > end {
            break;
        }
        cells.push((i, cell(x, *w)));
        x += w;
    }
    BarLayout { cells, more }
}

impl BarLayout {
    fn hit(&self, pt: POINT) -> Option<BarHit> {
        if self.more.is_some_and(|m| contains(&m, pt)) {
            return Some(BarHit::More);
        }
        self.cells
            .iter()
            .find(|(_, rc)| contains(rc, pt))
            .map(|(i, _)| BarHit::Button(*i))
    }

    /// Index a button dropped at `x` goes to: in front of the first one whose middle is to
    /// the right of it, else after the last one that shows.
    fn insert_index(&self, x: i32) -> usize {
        self.cells
            .iter()
            .find(|(_, rc)| x < (rc.left + rc.right) / 2)
            .map(|(i, _)| *i)
            .or(self.cells.last().map(|(i, _)| i + 1))
            .unwrap_or(0)
    }

    /// Where the insertion mark for `index` goes.
    fn mark_x(&self, index: usize, dpi: u32) -> i32 {
        self.cells
            .iter()
            .find(|(i, _)| *i == index)
            .map(|(_, rc)| rc.left)
            .or(self.cells.last().map(|(_, rc)| rc.right))
            .unwrap_or(scale(EDGE, dpi))
    }
}

/// Where Total Commander keeps its settings.
struct TcFiles {
    bar: Option<String>,
    dir: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarHit {
    Button(usize),
    More,
}

/// The left button held down on the bar.
#[derive(Clone, Copy)]
struct Press {
    hit: BarHit,
    at: POINT,
    /// The button is being dragged along the bar.
    moving: bool,
}

/// The bar's window state (the buttons are in the settings).
pub(super) struct ButtonBar {
    hwnd: Cell<HWND>,
    tip: Cell<HWND>,
    /// Ids of the tools the tooltip has now, and the text it shows (which must outlive the
    /// message asking for it).
    tools: Cell<usize>,
    tip_text: RefCell<Vec<u16>>,
    /// Icon per button. Ids are never used again, so an icon read for an earlier set of
    /// buttons matches nothing.
    icons: RefCell<Vec<Option<OwnedIcon>>>,
    first_id: Cell<u64>,
    icon_tx: Sender<Loaded>,
    icon_rx: Receiver<Loaded>,
    /// Buttons made from dropped files, and where they go.
    add_tx: Sender<(usize, Vec<BarButton>)>,
    add_rx: Receiver<(usize, Vec<BarButton>)>,
    hot: Cell<Option<BarHit>>,
    press: Cell<Option<Press>>,
    /// Insertion mark: the index a dragged button or dropped file would get.
    mark: Cell<Option<usize>>,
    tracking: Cell<bool>,
    drop_reg: RefCell<Option<DropRegistration>>,
    /// The width, height and DPI the bar was last placed for (`layout_bar`).
    placed: Cell<(i32, i32, u32)>,
}

impl ButtonBar {
    pub(super) fn new() -> Self {
        let (icon_tx, icon_rx) = channel();
        let (add_tx, add_rx) = channel();
        Self {
            hwnd: Cell::new(HWND::default()),
            tip: Cell::new(HWND::default()),
            tools: Cell::new(0),
            tip_text: RefCell::new(Vec::new()),
            icons: RefCell::new(Vec::new()),
            first_id: Cell::new(0),
            icon_tx,
            icon_rx,
            add_tx,
            add_rx,
            hot: Cell::new(None),
            press: Cell::new(None),
            mark: Cell::new(None),
            tracking: Cell::new(false),
            drop_reg: RefCell::new(None),
            placed: Cell::new((0, 0, 0)),
        }
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// "1 button", "3 buttons".
fn buttons_text(n: usize) -> String {
    if n == 1 {
        "1 button".to_string()
    } else {
        format!("{n} buttons")
    }
}

extern "system" fn bar_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // The guard keeps a panic from unwinding into Windows (see `crash`).
    crate::crash::guard(LRESULT(0), || bar_proc_unguarded(hwnd, msg, wparam, lparam))
}

/// The body of `bar_proc`, run under its panic guard.
fn bar_proc_unguarded(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: as in `wndproc`: GWLP_USERDATA is 0 or the MainWindow, which outlives this
    // child window; shared references only, UI thread only.
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let app = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const MainWindow;
        if app.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        if msg == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        (*app)
            .bar_message(hwnd, msg, lparam)
            .unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam))
    }
}

impl MainWindow {
    /// Creates the bar's window (hidden until the first layout). A failure only loses the
    /// bar.
    pub(super) fn create_bar(&self, hinstance: HINSTANCE) -> Result<()> {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(bar_proc),
            hInstance: hinstance,
            // SAFETY: loading a predefined system cursor.
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }?,
            lpszClassName: BAR_CLASS,
            ..Default::default()
        };
        // SAFETY: wc is fully initialized; the MainWindow pointer outlives the windows made
        // here (children of the main window).
        let hwnd = unsafe {
            if RegisterClassExW(&wc) == 0 {
                return Err(windows::core::Error::from_thread());
            }
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                BAR_CLASS,
                PCWSTR::null(),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                0,
                0,
                Some(self.hwnd()),
                None,
                Some(hinstance),
                Some(self as *const Self as *const _),
            )
        }?;
        self.bar.hwnd.set(hwnd);
        // SAFETY: the tooltip is owned by the bar's top-level window and destroyed with it.
        let tip = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST,
                TOOLTIPS_CLASSW,
                PCWSTR::null(),
                WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
                0,
                0,
                0,
                0,
                Some(hwnd),
                None,
                Some(hinstance),
                None,
            )
        };
        if let Ok(tip) = tip {
            self.bar.tip.set(tip);
            // SAFETY: valid HWND. A width makes the tooltip show line breaks.
            unsafe {
                SendMessageW(tip, TTM_SETMAXTIPWIDTH, None, Some(LPARAM(600)));
            }
        }
        let handler = BarDropTarget {
            app: self as *const Self,
            paths: RefCell::new(Vec::new()),
        };
        // A failure only loses drops on the bar.
        if let Ok(reg) = shell_dnd::register_drop_target(hwnd, Box::new(handler)) {
            let old = self.bar.drop_reg.replace(Some(reg));
            drop(old);
        }
        self.theme_bar();
        self.load_bar_icons();
        Ok(())
    }

    /// Height of the bar in the main window: 0 while it is hidden.
    pub(super) fn bar_height(&self) -> i32 {
        let shown = self.settings.try_borrow().is_ok_and(|s| s.show_button_bar);
        if shown && !self.bar.hwnd.get().is_invalid() {
            scale(BAR_HEIGHT, self.dpi())
        } else {
            0
        }
    }

    /// Puts the bar at the top of the window (part of `layout`).
    pub(super) fn layout_bar(&self, width: i32) {
        let hwnd = self.bar.hwnd.get();
        if hwnd.is_invalid() {
            return;
        }
        let height = self.bar_height();
        // The window is laid out again for every step of a splitter drag, which changes
        // nothing here: the bar is moved, its tooltip told the buttons' places and all of
        // it repainted only when its own size or scale changed. (New buttons go through
        // `bar_changed`.)
        let place = (width, height, self.dpi());
        if self.bar.placed.replace(place) == place {
            return;
        }
        // SAFETY: valid child HWND.
        unsafe {
            if height > 0 {
                let _ = MoveWindow(hwnd, 0, 0, width, height, false);
            }
            let _ = ShowWindow(hwnd, if height > 0 { SW_SHOWNA } else { SW_HIDE });
        }
        self.update_bar_tips();
        invalidate(hwnd);
    }

    /// The theme changed: the tooltip follows.
    pub(super) fn theme_bar(&self) {
        let tip = self.bar.tip.get();
        if tip.is_invalid() {
            return;
        }
        let dark = self.dark.undoc_active() && self.theme.try_borrow().is_ok_and(|t| t.is_dark);
        self.dark.allow_dark_for_window(tip, dark);
        let name = if dark {
            w!("DarkMode_Explorer")
        } else {
            w!("Explorer")
        };
        // SAFETY: valid HWND; static theme names.
        unsafe {
            let _ = SetWindowTheme(tip, name, PCWSTR::null());
        }
    }

    fn bar_layout(&self) -> BarLayout {
        let dpi = self.dpi();
        let widths: Vec<i32> = match self.settings.try_borrow() {
            Ok(s) => s
                .buttons
                .iter()
                .map(|b| {
                    let w = if b.is_separator() {
                        SEPARATOR_WIDTH
                    } else {
                        BUTTON_SIZE
                    };
                    scale(w, dpi)
                })
                .collect(),
            Err(_) => return BarLayout::default(),
        };
        let mut rc = RECT::default();
        // SAFETY: valid HWND and out pointer.
        unsafe {
            let _ = GetClientRect(self.bar.hwnd.get(), &mut rc);
        }
        place(&widths, rc.right, scale(BAR_HEIGHT, dpi), dpi)
    }

    /// Button `index` of the settings.
    fn bar_button(&self, index: usize) -> Option<BarButton> {
        self.settings.try_borrow().ok()?.buttons.get(index).cloned()
    }

    /// The buttons changed: icons read again, repainted, saved.
    fn bar_changed(&self) {
        self.bar.hot.set(None);
        self.load_bar_icons();
        self.update_bar_tips();
        invalidate(self.bar.hwnd.get());
        self.save_settings_soon(); // a failure is shown when it is known
    }

    /// Reads the icons of all buttons (again: the buttons or the DPI changed).
    pub(super) fn load_bar_icons(&self) {
        let hwnd = self.bar.hwnd.get();
        if hwnd.is_invalid() {
            return;
        }
        let buttons = self.settings.borrow().buttons.clone();
        let old = self
            .bar
            .icons
            .replace(buttons.iter().map(|_| None).collect());
        let first = self.bar.first_id.get() + old.len() as u64;
        self.bar.first_id.set(first);
        let items = buttons
            .into_iter()
            .enumerate()
            .map(|(i, b)| (first + i as u64, b))
            .collect();
        bar_icons::spawn(
            items,
            scale(ICON_SIZE, self.dpi()),
            self.bar.icon_tx.clone(),
            hwnd,
            WM_BAR_ICON,
        );
    }

    /// Gives the tooltip the buttons' places.
    fn update_bar_tips(&self) {
        let tip = self.bar.tip.get();
        if tip.is_invalid() {
            return;
        }
        let tool = |id: usize| TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_SUBCLASS,
            hwnd: self.bar.hwnd.get(),
            uId: id,
            lpszText: PWSTR(-1isize as _), // LPSTR_TEXTCALLBACK
            ..Default::default()
        };
        let cells = self.bar_layout().cells;
        for id in 0..self.bar.tools.replace(cells.len()) {
            let t = tool(id);
            // SAFETY: valid HWND; `t` outlives the call.
            unsafe {
                SendMessageW(tip, TTM_DELTOOLW, None, Some(LPARAM(&raw const t as isize)));
            }
        }
        for (id, rc) in cells {
            let t = TTTOOLINFOW {
                rect: rc,
                ..tool(id)
            };
            // SAFETY: as above.
            unsafe {
                SendMessageW(tip, TTM_ADDTOOLW, None, Some(LPARAM(&raw const t as isize)));
            }
        }
    }

    /// The tooltip asks for a button's text: its name, and below it what it does.
    fn bar_tip_text(&self, info: &mut NMTTDISPINFOW) {
        let Some(b) = self.bar_button(info.hdr.idFrom) else {
            return;
        };
        if b.is_separator() {
            return;
        }
        let mut text = b.label();
        let what = format!("{} {}", b.command.trim(), b.params.trim());
        if !what.trim().eq_ignore_ascii_case(&text) && b.folder() != Some(text.as_str()) {
            text = format!("{text}\r\n{}", what.trim());
        }
        let mut buf = self.bar.tip_text.borrow_mut();
        *buf = wide(&text);
        info.lpszText = PWSTR(buf.as_mut_ptr());
    }

    /// One message of the bar's window. None: the default handling.
    fn bar_message(&self, hwnd: HWND, msg: u32, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_PAINT => self.paint_bar(hwnd),
            WM_MOUSEMOVE => self.bar_mouse_move(point_from_lparam(lparam)),
            WM_MOUSELEAVE => {
                self.bar.tracking.set(false);
                self.set_bar_hot(None);
            }
            WM_LBUTTONDOWN => {
                let at = point_from_lparam(lparam);
                if let Some(hit) = self.bar_layout().hit(at) {
                    // SAFETY: valid HWND; released at the button's release.
                    unsafe {
                        SetCapture(hwnd);
                    }
                    self.bar.press.set(Some(Press {
                        hit,
                        at,
                        moving: false,
                    }));
                    invalidate(hwnd);
                }
            }
            WM_LBUTTONUP => self.bar_mouse_up(point_from_lparam(lparam)),
            WM_CAPTURECHANGED => {
                self.bar.press.set(None);
                self.bar.mark.set(None);
                invalidate(hwnd);
            }
            WM_RBUTTONUP => self.bar_menu(point_from_lparam(lparam)),
            WM_NOTIFY => {
                // SAFETY: for WM_NOTIFY lparam points to an NMHDR; for TTN_GETDISPINFOW,
                // sent by our tooltip, to the NMTTDISPINFOW it starts.
                unsafe {
                    let hdr = &*(lparam.0 as *const NMHDR);
                    if hdr.hwndFrom != self.bar.tip.get() || hdr.code != TTN_GETDISPINFOW {
                        return None;
                    }
                    self.bar_tip_text(&mut *(lparam.0 as *mut NMTTDISPINFOW));
                }
            }
            WM_BAR_ICON => {
                let loaded: Vec<Loaded> = self.bar.icon_rx.try_iter().collect();
                let mut icons = self.bar.icons.borrow_mut();
                for l in loaded {
                    let slot =
                        l.id.checked_sub(self.bar.first_id.get())
                            .and_then(|i| icons.get_mut(i as usize));
                    if let Some(slot) = slot {
                        *slot = Some(l.icon);
                    }
                }
                drop(icons);
                invalidate(hwnd);
            }
            WM_BAR_ADD => {
                let added: Vec<_> = self.bar.add_rx.try_iter().collect();
                for (at, buttons) in added {
                    self.add_bar_buttons(at, buttons);
                }
            }
            WM_DESTROY => {
                let reg = self.bar.drop_reg.borrow_mut().take();
                if let Some(reg) = reg {
                    reg.revoke();
                }
                return None;
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn add_bar_buttons(&self, at: usize, buttons: Vec<BarButton>) {
        {
            let mut s = self.settings.borrow_mut();
            let room = MAX_BUTTONS.saturating_sub(s.buttons.len());
            let at = at.min(s.buttons.len());
            s.buttons.splice(at..at, buttons.into_iter().take(room));
        }
        self.bar_changed();
    }

    fn set_bar_hot(&self, hot: Option<BarHit>) {
        if self.bar.hot.replace(hot) != hot {
            invalidate(self.bar.hwnd.get());
        }
    }

    /// Moves the insertion mark.
    fn set_bar_mark(&self, mark: Option<usize>) {
        if self.bar.mark.replace(mark) != mark {
            invalidate(self.bar.hwnd.get());
        }
    }

    fn bar_mouse_move(&self, pt: POINT) {
        if let Some(press) = self.bar.press.get() {
            self.drag_bar_button(press, pt);
            return;
        }
        let hit = self.bar_layout().hit(pt).filter(|h| match h {
            BarHit::Button(i) => self.bar_button(*i).is_some_and(|b| !b.is_separator()),
            BarHit::More => true,
        });
        self.set_bar_hot(hit);
        if !self.bar.tracking.get() {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.bar.hwnd.get(),
                dwHoverTime: 0,
            };
            // SAFETY: tme is fully initialized for our window.
            if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
                self.bar.tracking.set(true);
            }
        }
    }

    /// The mouse moved to `pt` with the button of `press` held down.
    fn drag_bar_button(&self, press: Press, pt: POINT) {
        // SAFETY: no preconditions.
        let (dx, dy) = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
        let moved = (pt.x - press.at.x).abs() > dx || (pt.y - press.at.y).abs() > dy;
        if !matches!(press.hit, BarHit::Button(_)) || !(press.moving || moved) {
            return;
        }
        if !press.moving {
            self.bar.press.set(Some(Press {
                moving: true,
                ..press
            }));
            // SAFETY: a valid HWND, or null, which fails.
            unsafe {
                SendMessageW(self.bar.tip.get(), TTM_POP, None, None);
            }
        }
        let mut rc = RECT::default();
        // SAFETY: valid HWND and out pointer.
        unsafe {
            let _ = GetClientRect(self.bar.hwnd.get(), &mut rc);
        }
        let slack = scale(DRAG_SLACK, self.dpi());
        rc.top -= slack;
        rc.bottom += slack;
        let over = contains(&rc, pt);
        self.set_bar_mark(over.then(|| self.bar_layout().insert_index(pt.x)));
        // SAFETY: loading and setting a predefined system cursor.
        unsafe {
            if let Ok(c) = LoadCursorW(None, if over { IDC_SIZEWE } else { IDC_NO }) {
                SetCursor(Some(c));
            }
        }
    }

    fn bar_mouse_up(&self, pt: POINT) {
        // Taken before the capture goes: WM_CAPTURECHANGED clears them.
        let press = self.bar.press.take();
        let mark = self.bar.mark.take();
        // SAFETY: releasing our own capture (a no-op if we do not have it).
        unsafe {
            let _ = ReleaseCapture();
        }
        invalidate(self.bar.hwnd.get());
        let Some(press) = press else {
            return;
        };
        match press.hit {
            BarHit::Button(from) if press.moving => {
                let Some(before) = mark else {
                    return;
                };
                let moved = {
                    let mut s = self.settings.borrow_mut();
                    move_button(&mut s.buttons, from, before) != from
                };
                if moved {
                    self.bar_changed();
                }
            }
            hit if self.bar_layout().hit(pt) == Some(hit) => match hit {
                BarHit::Button(i) => self.run_bar_button(i),
                BarHit::More => self.bar_more_menu(),
            },
            _ => {}
        }
    }

    // ----- what a button does ----------------------------------------------------------

    /// Runs button `index` on the active panel.
    fn run_bar_button(&self, index: usize) {
        let Some(button) = self.bar_button(index) else {
            return;
        };
        let idx = self.active.get();
        let command = match button.action() {
            Action::Separator => return,
            Action::Internal(name) => {
                match menu::internal(name) {
                    Some(Internal::Menu(cmd)) => {
                        // The action works on the panel, so the panel has the focus.
                        self.activate(idx);
                        self.on_menu(cmd);
                    }
                    Some(Internal::Key(action)) => self.bar_action(action),
                    None => self.set_error(idx, format!("Unknown command: {name}")),
                }
                return;
            }
            Action::Command(c) => expand_env(c, &env),
        };
        self.activate(idx);
        match command::parse(&command, &self.folder_or_home(idx)) {
            Command::Nothing => {}
            Command::ChangeDir(path) => self.go(idx, path),
            Command::BadDir(target) => {
                self.set_error(idx, format!("cd: not a valid path: {target}"));
            }
            Command::Run { .. } => {
                let params = expand(&button.params, &self.bar_params(idx), &env);
                let own = expand_env(&button.start_dir, &env);
                // Inside an archive, on the network or on a server there is no folder to start in.
                let dir = WPath::parse(own.trim().trim_matches('"'))
                    .or_else(|| self.panels[idx].st().disk_folder())
                    .filter(|d| d.net_level().is_none() && !d.is_remote())
                    .or_else(|| env("USERPROFILE").and_then(|p| WPath::parse(&p)));
                if let Some(dir) = dir {
                    start_program(command, params, dir, button.show);
                }
            }
        }
    }

    /// What the placeholders of a button's parameters stand for now.
    fn bar_params(&self, idx: usize) -> Params {
        let folder = |i: usize| {
            let dir = self.panels[i].st().disk_folder();
            dir.map_or(String::new(), |d| {
                format!("{}\\", d.to_string().trim_end_matches('\\'))
            })
        };
        // No program here can open a file on a server, and its bare name could be that of
        // another file here.
        let on_server = |i: usize| self.remote_place(i).is_some();
        let name = |i: usize| {
            self.cursor_entry(i)
                .filter(|_| !on_server(i))
                .map_or(String::new(), |(_, _, n)| String::from_utf16_lossy(&n))
        };
        Params {
            source: folder(idx),
            target: folder(1 - idx),
            name: name(idx),
            target_name: name(1 - idx),
            selected: self
                .selection(idx)
                .filter(|_| !on_server(idx))
                .map_or(Vec::new(), |(_, names)| {
                    names.iter().map(|n| String::from_utf16_lossy(n)).collect()
                }),
        }
    }

    // ----- menus -----------------------------------------------------------------------

    /// A menu at `pt` (bar coordinates): the id picked, or 0. An item with id 0 is a
    /// separator.
    fn bar_popup(&self, items: &[(usize, String)], pt: POINT) -> usize {
        let mut pt = pt;
        // SAFETY: the menu is created, shown and destroyed here; it copies the labels.
        // TrackPopupMenu re-enters wndproc: no borrow is held.
        unsafe {
            let _ = ClientToScreen(self.bar.hwnd.get(), &mut pt);
            let Ok(menu) = CreatePopupMenu() else {
                return 0;
            };
            for (id, label) in items {
                let _ = if *id == 0 {
                    AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null())
                } else {
                    let label = wide(label);
                    AppendMenuW(menu, MF_STRING, *id, PCWSTR(label.as_ptr()))
                };
            }
            let picked = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                None,
                self.hwnd(),
                None,
            );
            let _ = DestroyMenu(menu);
            picked.0 as usize
        }
    }

    /// `>>`: the buttons that do not fit.
    fn bar_more_menu(&self) {
        let layout = self.bar_layout();
        let Some(more) = layout.more else {
            return;
        };
        let items: Vec<(usize, String)> = self
            .settings
            .borrow()
            .buttons
            .iter()
            .enumerate()
            .skip(layout.cells.len())
            .map(|(i, b)| {
                if b.is_separator() {
                    (0, String::new())
                } else {
                    (i + 1, b.label().replace('&', "&&"))
                }
            })
            .collect();
        let at = POINT {
            x: more.left,
            y: more.bottom,
        };
        let picked = self.bar_popup(&items, at);
        if picked > 0 {
            self.run_bar_button(picked - 1);
        }
    }

    /// The right-click menu of the bar.
    fn bar_menu(&self, pt: POINT) {
        const EDIT: usize = 1;
        const DELETE: usize = 2;
        const ADD: usize = 3;
        const ADD_SEPARATOR: usize = 4;
        const EDIT_BAR: usize = 5;
        const IMPORT: usize = 6;
        const HIDE: usize = 7;
        let layout = self.bar_layout();
        let on = match layout.hit(pt) {
            Some(BarHit::Button(i)) => Some(i),
            _ => None,
        };
        let mut items: Vec<(usize, &str)> = Vec::new();
        if let Some(i) = on {
            if self.bar_button(i).is_some_and(|b| !b.is_separator()) {
                items.push((EDIT, "&Edit..."));
            }
            items.extend([(DELETE, "&Delete"), (0, "")]);
        }
        items.extend([
            (ADD, "&Add Button..."),
            (ADD_SEPARATOR, "Add &Separator"),
            (0, ""),
            (EDIT_BAR, "Edit &Button Bar..."),
            (IMPORT, "&Import from Total Commander..."),
            (0, ""),
            (HIDE, "&Hide Button Bar"),
        ]);
        let items: Vec<(usize, String)> =
            items.iter().map(|(id, t)| (*id, t.to_string())).collect();
        // New ones go after the button clicked, else where the click was.
        let at = on.map_or_else(|| layout.insert_index(pt.x), |i| i + 1);
        match self.bar_popup(&items, pt) {
            EDIT => self.edit_bar(bar_dialog::Start::Edit(on.unwrap_or(0))),
            DELETE => {
                let removed = on.is_some_and(|i| {
                    let mut s = self.settings.borrow_mut();
                    let there = i < s.buttons.len();
                    if there {
                        s.buttons.remove(i);
                    }
                    there
                });
                if removed {
                    self.bar_changed();
                }
            }
            ADD => self.edit_bar(bar_dialog::Start::Add(at)),
            ADD_SEPARATOR => self.add_bar_buttons(at, vec![BarButton::default()]),
            EDIT_BAR => self.edit_bar(bar_dialog::Start::Edit(0)),
            IMPORT => self.import_bar(),
            HIDE => self.toggle_bar(),
            _ => {}
        }
    }

    /// Shows or hides the bar.
    pub(super) fn toggle_bar(&self) {
        let shown = self.settings.borrow().show_button_bar;
        self.set_bar_shown(!shown);
        self.save_settings_soon(); // a failure is shown when it is known
    }

    /// Shows the bar or hides it, and lays the window out for that.
    pub(super) fn set_bar_shown(&self, shown: bool) {
        self.settings.borrow_mut().show_button_bar = shown;
        self.layout();
    }

    /// The button editor.
    pub(super) fn edit_bar(&self, start: bar_dialog::Start) {
        let dialog = self.dialog_colors();
        let colors = {
            let t = self.theme.borrow();
            bar_dialog::Colors {
                dialog,
                highlight: t.palette.active_bg,
                highlight_text: t.palette.active_text,
            }
        };
        let buttons = self.settings.borrow().buttons.clone();
        // No borrow is held: the dialog's modal loop re-enters our window procedure.
        let edited = bar_dialog::show(
            self.hwnd(),
            &self.dark,
            colors,
            &self.drive_icons,
            &buttons,
            start,
        );
        if let Some(edited) = edited
            && edited != buttons
        {
            self.settings.borrow_mut().buttons = edited;
            self.bar_changed();
        }
    }

    /// Appends the buttons of Total Commander's bar, after asking.
    pub(super) fn import_bar(&self) {
        let tc = tc_files();
        let ask = || {
            let title = "Total Commander button bar (*.bar)";
            pick::path(self.hwnd(), Pick::File, title, None)
        };
        let Some(file) = tc.bar.or_else(ask) else {
            return;
        };
        let text = match std::fs::read(&file) {
            Ok(bytes) => decode(&bytes),
            Err(e) => {
                self.bar_note(&format!("Cannot read {file}:\n{e}"), MB_OK | MB_ICONERROR);
                return;
            }
        };
        let known = |c: &str| menu::internal(c).is_some();
        let import =
            buttonbar::import_tc(&text, tc.dir.as_deref(), &programs::is_file_path, &known);
        let found = import.buttons.len();
        let mut new = import.buttons;
        {
            let s = self.settings.borrow();
            new.retain(|b| b.is_separator() || !s.buttons.contains(b));
        }
        let already = found - new.len();
        buttonbar::tidy(&mut new);
        let count = new.iter().filter(|b| !b.is_separator()).count();
        let mut note = String::new();
        if import.skipped > 0 {
            note.push_str(&format!(
                "\n\nLeft out, as Rust Commander has no such command: {}.",
                buttons_text(import.skipped)
            ));
        }
        if already > 0 {
            note.push_str(&format!(
                "\n\nAlready in the bar: {}.",
                buttons_text(already)
            ));
        }
        if count == 0 {
            self.bar_note(
                &format!("No buttons to import in\n{file}{note}"),
                MB_OK | MB_ICONINFORMATION,
            );
            return;
        }
        let question = format!(
            "Add {} from Total Commander?\n\n{file}{note}",
            buttons_text(count)
        );
        if self.bar_note(&question, MB_OKCANCEL | MB_ICONQUESTION) != IDOK {
            return;
        }
        {
            let mut s = self.settings.borrow_mut();
            s.show_button_bar = true;
            if s.buttons.last().is_some_and(|b| !b.is_separator()) {
                s.buttons.push(BarButton::default());
            }
        }
        self.add_bar_buttons(usize::MAX, new);
        self.layout();
    }

    fn bar_note(&self, text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
        let text = wide(text);
        // SAFETY: valid owner and NUL-terminated strings. No borrow is held over the modal
        // loop.
        unsafe {
            crate::util::message_box(Some(self.hwnd()), PCWSTR(text.as_ptr()), APP_TITLE, style)
        }
    }

    // ----- painting --------------------------------------------------------------------

    fn paint_bar(&self, hwnd: HWND) {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: BeginPaint/EndPaint pair on the bar.
        unsafe {
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            if let (Ok(theme), Ok(settings)) = (self.theme.try_borrow(), self.settings.try_borrow())
            {
                self.draw_bar(hdc, rc, &theme, &settings.buttons);
            }
            let _ = EndPaint(hwnd, &ps);
        }
    }

    fn draw_bar(&self, hdc: HDC, rc: RECT, theme: &Theme, buttons: &[BarButton]) {
        let s = |v: i32| scale(v, theme.dpi);
        let pal = &theme.palette;
        let b = &theme.brushes;
        let layout = self.bar_layout();
        let icons = self.bar.icons.borrow();
        let press = self.bar.press.get();
        // SAFETY: valid paint DC; all GDI objects created here are selected out and deleted.
        unsafe {
            // Double buffer: no flicker while the mark moves.
            let mem = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, rc.right.max(1), rc.bottom.max(1));
            let old_bmp = SelectObject(mem, HGDIOBJ(bmp.0));
            let old_font = SelectObject(mem, HGDIOBJ(theme.font.0));
            SetBkMode(mem, TRANSPARENT);
            FillRect(mem, &rc, b.status_bg);
            let line = RECT {
                top: rc.bottom - 1,
                ..rc
            };
            FillRect(mem, &line, b.splitter);
            // The button held down, or under the mouse while none is.
            let background = |hit: BarHit| -> Option<HBRUSH> {
                match press {
                    Some(p) => (p.hit == hit).then_some(b.active_bg),
                    None => (self.bar.hot.get() == Some(hit)).then_some(b.splitter),
                }
            };
            for (i, cell) in &layout.cells {
                let Some(button) = buttons.get(*i) else {
                    continue;
                };
                if let Some(bg) = background(BarHit::Button(*i)) {
                    FillRect(mem, cell, bg);
                }
                if button.is_separator() {
                    let x = (cell.left + cell.right) / 2;
                    let bar = RECT {
                        left: x,
                        right: x + 1,
                        top: cell.top + s(3),
                        bottom: cell.bottom - s(3),
                    };
                    FillRect(mem, &bar, b.splitter);
                } else {
                    bar_icons::draw(
                        mem,
                        cell,
                        button,
                        icons.get(*i).and_then(Option::as_ref),
                        s(ICON_SIZE),
                        pal.text,
                        &self.drive_icons,
                    );
                }
            }
            if let Some(more) = layout.more {
                if let Some(bg) = background(BarHit::More) {
                    FillRect(mem, &more, bg);
                }
                let mut cell = more;
                SetTextColor(mem, pal.text);
                draw_text(
                    mem,
                    "\u{00BB}",
                    &mut cell,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
            if buttons.is_empty() {
                let mut text = RECT {
                    left: rc.left + s(TEXT_PADDING),
                    ..rc
                };
                SetTextColor(mem, pal.text_dim);
                draw_text(
                    mem,
                    EMPTY_HINT,
                    &mut text,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
            }
            if let Some(mark) = self.bar.mark.get() {
                let x = layout.mark_x(mark, theme.dpi);
                let half = s(1).max(1);
                let rect = RECT {
                    left: x - half,
                    right: x + half,
                    top: rc.top + s(1),
                    bottom: rc.bottom - s(1),
                };
                let brush = CreateSolidBrush(pal.cmp_only);
                FillRect(mem, &rect, brush);
                let _ = DeleteObject(HGDIOBJ(brush.0));
            }
            let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old_font);
            SelectObject(mem, old_bmp);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(mem);
        }
    }
}

/// Starts a button's program on a separate thread (ShellExecute can block). It is found
/// the way the command line finds one (see `launch`), but never retried in cmd.exe.
fn start_program(command: String, params: String, dir: WPath, show: ShowMode) {
    const CANCELLED: u32 = 0x8007_04C7; // ERROR_CANCELLED (UAC prompt refused)
    let _ = std::thread::Builder::new()
        .name("sc-bar-run".into())
        .spawn(move || {
            let _com = ComApartment::init_sta();
            let (program, args) = program_and_args(&command, &programs::is_file_path);
            let args = format!("{args} {params}");
            // A protocol (`https:`, `ms-settings:`) is the shell's to open.
            let found = programs::locate(&program, Some(&dir))
                .or_else(|| program.contains(':').then(|| program.clone()));
            let Some(found) = found else {
                error_box(&format!("Cannot find {program}."));
                return;
            };
            let show = match show {
                ShowMode::Normal => SW_SHOWNORMAL,
                ShowMode::Minimized => SW_SHOWMINNOACTIVE,
                ShowMode::Maximized => SW_SHOWMAXIMIZED,
            };
            if let Err(e) = shell_execute_as(&found, args.trim(), Some(&dir), false, show)
                && e.code().0 as u32 != CANCELLED
            {
                error_box(&format!("Cannot start {found}:\n{}", e.message()));
            }
        });
}

/// Where Total Commander's default button bar is, and the folder it is installed in.
fn tc_files() -> TcFiles {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
    };
    let value = |name: &str| -> Option<String> {
        let name = wide(name);
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            let mut buf = vec![0u16; 1024];
            let mut size = (buf.len() * 2) as u32;
            // SAFETY: NUL-terminated strings; buf is writable for `size` bytes.
            let rc = unsafe {
                RegGetValueW(
                    root,
                    w!(r"Software\Ghisler\Total Commander"),
                    PCWSTR(name.as_ptr()),
                    RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                    None,
                    Some(buf.as_mut_ptr().cast()),
                    Some(&mut size),
                )
            };
            if rc == ERROR_SUCCESS {
                let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
                return Some(expand_env(&String::from_utf16_lossy(&buf[..len]), &env));
            }
        }
        None
    };
    let ini = value("IniFileName")
        .filter(|f| programs::is_file_path(f))
        .or_else(|| env("APPDATA").map(|a| format!(r"{a}\GHISLER\wincmd.ini")));
    let bar = ini
        .as_deref()
        .and_then(|f| f.rsplit_once('\\'))
        .map(|(dir, _)| format!(r"{dir}\default.bar"))
        .filter(|f| programs::is_file_path(f));
    TcFiles {
        bar,
        dir: value("InstallDir"),
    }
}

/// The text of a `.bar` file: Unicode with a mark, UTF-8, or the system's code page.
fn decode(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{
        CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar,
    };
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    let mut out = vec![0u16; bytes.len()];
    // SAFETY: plain conversion between slices; it never gives more units than bytes.
    let n = unsafe {
        MultiByteToWideChar(
            CP_ACP,
            MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
            bytes,
            Some(&mut out),
        )
    };
    String::from_utf16_lossy(&out[..n.max(0) as usize])
}

// ----- drops on the bar --------------------------------------------------------------------

/// The buttons for dropped paths. Reads the disk: for a worker thread.
fn buttons_for(paths: &[String]) -> Vec<BarButton> {
    let _com = ComApartment::init_sta();
    let is_dir = |p: &str| WPath::parse(p).is_some_and(|w| wpath_is_dir(&w));
    paths
        .iter()
        .map(|path| {
            let plain = BarButton::for_path(path, is_dir(path));
            if !path.to_ascii_lowercase().ends_with(".lnk") {
                return plain;
            }
            // A shortcut becomes a button for what it starts, under the shortcut's name.
            let Some(l) = link::resolve(path) else {
                return plain;
            };
            let target = BarButton::for_path(&l.target, is_dir(&l.target));
            BarButton {
                tooltip: plain.tooltip,
                params: l.args,
                start_dir: if l.dir.is_empty() {
                    target.start_dir
                } else {
                    l.dir
                },
                icon: l.icon.map_or(String::new(), |(f, i)| format!("{f},{i}")),
                ..target
            }
        })
        .collect()
}

/// The bar as a drop target. `app` outlives the bar: the registration is revoked when the
/// bar is destroyed.
struct BarDropTarget {
    app: *const MainWindow,
    /// What the drag over the bar offers; empty: nothing we take.
    paths: RefCell<Vec<String>>,
}

impl BarDropTarget {
    fn app(&self) -> &MainWindow {
        // SAFETY: see the struct comment; all calls arrive on the UI thread.
        unsafe { &*self.app }
    }

    /// A link is what a button is; a source that allows none is told "copy". Never "move":
    /// the source would delete its files.
    fn effect(&self, allowed: DROPEFFECT) -> DROPEFFECT {
        let empty = self.paths.try_borrow().map_or(true, |p| p.is_empty());
        if empty || self.app().drops_blocked() {
            DROPEFFECT_NONE
        } else if allowed.0 & DROPEFFECT_LINK.0 != 0 {
            DROPEFFECT_LINK
        } else {
            DROPEFFECT(allowed.0 & DROPEFFECT_COPY.0)
        }
    }

    fn index_at(&self, pt: POINT) -> usize {
        let mut pt = pt;
        // SAFETY: valid HWND and a writable point.
        unsafe {
            let _ = ScreenToClient(self.app().bar.hwnd.get(), &mut pt);
        }
        self.app().bar_layout().insert_index(pt.x)
    }

    /// Shows the insertion mark, under the hidden drag image.
    fn mark(&self, mark: Option<usize>) {
        let app = self.app();
        if app.bar.mark.get() == mark {
            return;
        }
        shell_dnd::show_drag_image(false);
        app.set_bar_mark(mark);
        // SAFETY: valid HWND; paints now, while the image is hidden.
        unsafe {
            let _ = UpdateWindow(app.bar.hwnd.get());
        }
        shell_dnd::show_drag_image(true);
    }

    fn hover(&self, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
        let effect = self.effect(allowed);
        self.mark((effect != DROPEFFECT_NONE).then(|| self.index_at(pt)));
        effect
    }

    fn on_enter(&self, files: &DragFiles, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
        // A drag out of one of our archive panels has no files, so it is refused too.
        *self.paths.borrow_mut() = match files {
            DragFiles::Paths(paths) => paths
                .iter()
                .filter_map(|p| WPath::parse_wide(p))
                .map(|p| p.to_string())
                // A name that is not text cannot be kept in the settings.
                .filter(|p| !p.contains(char::REPLACEMENT_CHARACTER))
                .collect(),
            _ => Vec::new(),
        };
        self.hover(pt, allowed)
    }

    fn on_leave(&self) {
        self.app().set_bar_mark(None);
        self.paths.borrow_mut().clear();
    }

    fn on_dropped(&self, hold: Option<AsyncDrop>, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
        let app = self.app();
        let effect = self.effect(allowed);
        let at = self.index_at(pt);
        app.set_bar_mark(None);
        let paths = self.paths.take();
        // Files kept for us only until the drop is done (an archiver's) are no use later.
        if effect == DROPEFFECT_NONE || hold.is_some() {
            return DROPEFFECT_NONE;
        }
        let tx = app.bar.add_tx.clone();
        let hwnd = app.bar.hwnd.get().0 as isize;
        let spawned = std::thread::Builder::new()
            .name("sc-bar-drop".into())
            .spawn(move || {
                if tx.send((at, buttons_for(&paths))).is_ok() {
                    post(hwnd, WM_BAR_ADD, 0, 0);
                }
            });
        if spawned.is_ok() {
            effect
        } else {
            DROPEFFECT_NONE
        }
    }
}

/// COM callbacks: each runs under the panic guard (see `drag`).
impl DropHandler for BarDropTarget {
    fn enter(&self, files: &DragFiles, _keys: u32, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
        crate::crash::guard(DROPEFFECT_NONE, || self.on_enter(files, pt, allowed))
    }

    fn over(&self, _keys: u32, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
        crate::crash::guard(DROPEFFECT_NONE, || self.hover(pt, allowed))
    }

    fn leave(&self) {
        crate::crash::guard((), || self.on_leave());
    }

    fn dropped(
        &self,
        _files: DragFiles,
        hold: Option<AsyncDrop>,
        _keys: u32,
        pt: POINT,
        allowed: DROPEFFECT,
    ) -> DROPEFFECT {
        // The paths are those that entered: `_files` may be our short-lived links to them.
        crate::crash::guard(DROPEFFECT_NONE, || self.on_dropped(hold, pt, allowed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: i32) -> POINT {
        POINT { x, y: 14 }
    }

    #[test]
    fn buttons_are_placed_left_to_right() {
        // Two buttons, a separator, a button.
        let l = place(&[24, 24, 9, 24], 800, 28, 96);
        assert_eq!(l.more, None);
        let lefts: Vec<i32> = l.cells.iter().map(|(_, r)| r.left).collect();
        assert_eq!(lefts, [4, 28, 52, 61]);
        assert_eq!(l.hit(at(5)), Some(BarHit::Button(0)));
        assert_eq!(l.hit(at(60)), Some(BarHit::Button(2)));
        assert_eq!(l.hit(at(300)), None);
        assert_eq!(l.hit(POINT { x: 5, y: 0 }), None);
        assert_eq!(place(&[], 800, 28, 96), BarLayout::default());
    }

    #[test]
    fn what_does_not_fit_goes_behind_the_more_button() {
        let l = place(&[24; 10], 130, 28, 96);
        let more = l.more.expect("a more button");
        assert!(more.right <= 130);
        assert_eq!(l.cells.len(), 4);
        assert!(l.cells.iter().all(|(_, r)| r.right <= more.left));
        assert_eq!(l.hit(at(more.left)), Some(BarHit::More));
        // Just enough room: no button for nothing.
        assert_eq!(place(&[24; 10], 248, 28, 96).more, None);
        // No room at all.
        let none = place(&[24; 10], 10, 28, 96);
        assert!(none.cells.is_empty() && none.more.is_some());
    }

    #[test]
    fn a_drop_goes_to_the_nearest_gap() {
        let l = place(&[24, 24, 24], 800, 28, 96);
        for (x, want) in [
            (0, 0),
            (10, 0),
            (20, 1),
            (30, 1),
            (45, 2),
            (70, 3),
            (500, 3),
        ] {
            assert_eq!(l.insert_index(x), want, "x = {x}");
        }
        assert_eq!(l.mark_x(0, 96), 4);
        assert_eq!(l.mark_x(2, 96), 52);
        assert_eq!(l.mark_x(3, 96), 76);
        let empty = BarLayout::default();
        assert_eq!((empty.insert_index(50), empty.mark_x(0, 96)), (0, 4));
        // Behind a more button: after the last one that shows.
        assert_eq!(place(&[24; 10], 130, 28, 96).insert_index(129), 4);
    }

    #[test]
    fn dropped_files_folders_and_shortcuts_become_buttons() {
        let dir = std::env::temp_dir().join(format!("sc-bar-drop-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Folder One")).unwrap();
        std::fs::write(dir.join("note file.txt"), "hi").unwrap();
        // Not a shortcut inside: kept as it is.
        std::fs::write(dir.join("broken.lnk"), "junk").unwrap();
        let path = |name: &str| format!("{}\\{name}", dir.display());
        let got = buttons_for(&[
            path("Folder One"),
            path("note file.txt"),
            path("broken.lnk"),
        ]);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].command, format!("cd {}", path("Folder One")));
        assert_eq!(got[0].tooltip, "Folder One");
        assert_eq!(got[1].command, path("note file.txt"));
        assert_eq!(got[1].start_dir, path(""));
        assert_eq!(got[2].command, path("broken.lnk"));
        assert_eq!(got[2].tooltip, "broken");
    }

    #[test]
    fn bar_files_in_any_encoding() {
        assert_eq!(decode(b"abc"), "abc");
        assert_eq!(decode("папка".as_bytes()), "папка");
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("папка".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(decode(&utf16), "папка");
        assert!(decode(b"abc \xEF\xF0").starts_with("abc "));
        assert_eq!(decode(b""), "");
    }
}
