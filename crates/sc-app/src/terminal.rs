//! The embedded console: a child window that runs a program (a shell, ssh) in a pseudo
//! console and shows its screen. `alacritty_terminal` keeps the screen and understands the
//! escape sequences; the window paints it and sends it keys.
//!
//! What a program writes is not trusted: it may be a server's. It can change the screen and
//! the title, and ask what any terminal answers; it cannot reach the clipboard (OSC 52 is
//! off).
//!
//! The window tells the main window what happens by `WM_APP_TERMINAL`: a [`Note`] and its
//! own handle.

pub mod conpty;
mod keys;

use crate::darkmode::DarkMode;
use crate::theme::{Theme, rgb};
use crate::util::{clipboard_text, scale, set_clipboard_text, wide};
use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::{Cell as TermCell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::{
    Config, Osc52, Term, TermDamage, TermMode, point_to_viewport, viewport_to_point,
};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb};
use conpty::{Pty, Spec};
use keys::{Mods, Mouse};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Once;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{SetScrollInfo, SetWindowTheme};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

/// Posted to the main window: wparam a [`Note`], lparam the console's window.
pub const WM_APP_TERMINAL: u32 = WM_APP + 40;

/// What a console tells the main window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum Note {
    /// It got the keyboard focus.
    Focus = 1,
    /// Its title changed, or its program ended or started again.
    Title,
    /// Ctrl+Tab, Ctrl+Shift+Tab, Ctrl+`.
    NextTab,
    PrevTab,
    OtherPanel,
    /// Ctrl+Shift+W, or Close Tab in its menu.
    CloseTab,
}

impl Note {
    pub fn from_wparam(w: usize) -> Option<Note> {
        [
            Note::Focus,
            Note::Title,
            Note::NextTab,
            Note::PrevTab,
            Note::OtherPanel,
            Note::CloseTab,
        ]
        .into_iter()
        .find(|n| *n as usize == w)
    }
}

const CLASS: PCWSTR = w!("RustCommander.Terminal");
/// Posted by the threads of the pseudo console: there is output.
const WM_OUTPUT: u32 = WM_APP + 1;
/// The program holds back what it shows until it is complete ("synchronized output"), but
/// no longer than this.
const TIMER_SYNC: usize = 1;
const SYNC_MS: u32 = 150;
/// Scrolls while the mouse is held outside, selecting on.
const TIMER_SCROLL: usize = 2;
const SCROLL_MS: u32 = 50;
/// What a program writes is put on the screen at most once in this time. A build log or a
/// `dir /s` wakes the window thousands of times a second; a scroll bar update and a repaint
/// for each kept the thread of the panels busy with frames nobody could see.
const TIMER_FRAME: usize = 3;
/// The window stopped being resized: the screen gets its new number of cells (`fit_soon`).
const TIMER_FIT: usize = 4;
const FRAME: Duration = Duration::from_millis(16);

/// How long output waits to be shown when the screen was last brought up to date
/// `since_last` ago: not at all (None) after a frame's time, or when nothing was shown yet.
fn frame_wait(since_last: Option<Duration>) -> Option<Duration> {
    match since_last {
        Some(d) if d < FRAME => Some(FRAME - d),
        _ => None,
    }
}

const HISTORY: usize = 10_000;
/// Space left of the text, in 96-DPI pixels.
const PAD: i32 = 4;
/// Rows a wheel notch scrolls.
const WHEEL_ROWS: i32 = 3;

const ENDED: &str = "[Ended. Enter starts it again, Ctrl+Shift+W closes the tab.]";

/// Size of the screen in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// Collects what the terminal reports while it reads the output.
#[derive(Clone, Default)]
struct Events(Rc<RefCell<Vec<Event>>>);

impl EventListener for Events {
    fn send_event(&self, event: Event) {
        self.0.borrow_mut().push(event);
    }
}

/// The colors of a theme.
#[derive(Clone, Copy)]
struct Scheme {
    bg: COLORREF,
    fg: COLORREF,
    sel_bg: COLORREF,
    sel_fg: COLORREF,
    /// The sixteen colors programs name.
    ansi: [COLORREF; 16],
}

/// Windows Terminal's colors, on a dark background.
const ANSI_DARK: [COLORREF; 16] = [
    rgb(0x0C, 0x0C, 0x0C),
    rgb(0xE7, 0x48, 0x56),
    rgb(0x13, 0xA1, 0x0E),
    rgb(0xC1, 0x9C, 0x00),
    rgb(0x3B, 0x78, 0xFF),
    rgb(0xB4, 0x00, 0x9E),
    rgb(0x3A, 0x96, 0xDD),
    rgb(0xCC, 0xCC, 0xCC),
    rgb(0x76, 0x76, 0x76),
    rgb(0xFF, 0x6E, 0x7A),
    rgb(0x16, 0xC6, 0x0C),
    rgb(0xF9, 0xF1, 0xA5),
    rgb(0x6C, 0x9C, 0xFF),
    rgb(0xD6, 0x4E, 0xC4),
    rgb(0x61, 0xD6, 0xD6),
    rgb(0xF2, 0xF2, 0xF2),
];

/// Colors that can be read on white.
const ANSI_LIGHT: [COLORREF; 16] = [
    rgb(0x38, 0x3A, 0x42),
    rgb(0xC8, 0x2A, 0x20),
    rgb(0x2F, 0x7D, 0x2E),
    rgb(0x9A, 0x6A, 0x00),
    rgb(0x01, 0x5C, 0xC4),
    rgb(0x9A, 0x22, 0x98),
    rgb(0x09, 0x79, 0x93),
    rgb(0x8A, 0x8A, 0x8A),
    rgb(0x4F, 0x52, 0x5D),
    rgb(0xD8, 0x3B, 0x31),
    rgb(0x3F, 0x93, 0x3E),
    rgb(0xB0, 0x7B, 0x00),
    rgb(0x2A, 0x78, 0xDC),
    rgb(0xB0, 0x3A, 0xAE),
    rgb(0x0A, 0x8C, 0xAA),
    rgb(0x50, 0x50, 0x50),
];

impl Scheme {
    fn of(theme: &Theme) -> Scheme {
        let p = &theme.palette;
        Scheme {
            bg: p.list_bg,
            fg: p.list_text,
            sel_bg: p.active_bg,
            sel_fg: p.active_text,
            ansi: if theme.is_dark { ANSI_DARK } else { ANSI_LIGHT },
        }
    }

    /// Color `i` of the 256: the sixteen, the cube, the grays.
    fn indexed(&self, i: u8) -> COLORREF {
        match i {
            0..=15 => self.ansi[usize::from(i)],
            16..=231 => {
                let i = i - 16;
                let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                rgb(level(i / 36), level(i / 6 % 6), level(i % 6))
            }
            _ => {
                let v = 8 + (i - 232) * 10;
                rgb(v, v, v)
            }
        }
    }

    /// The color `c` means, with those the program has changed.
    fn color(&self, c: Color, changed: &Colors) -> COLORREF {
        let spec = |c: Rgb| rgb(c.r, c.g, c.b);
        match c {
            Color::Spec(c) => spec(c),
            Color::Indexed(i) => changed[usize::from(i)].map_or_else(|| self.indexed(i), spec),
            Color::Named(n) => changed[n].map_or_else(|| self.named(n), spec),
        }
    }

    fn named(&self, n: NamedColor) -> COLORREF {
        use NamedColor as N;
        match n {
            N::Background => self.bg,
            N::Foreground | N::Cursor | N::BrightForeground => self.fg,
            N::DimForeground => dim(self.fg, self.bg),
            N::DimBlack => dim(self.ansi[0], self.bg),
            N::DimRed => dim(self.ansi[1], self.bg),
            N::DimGreen => dim(self.ansi[2], self.bg),
            N::DimYellow => dim(self.ansi[3], self.bg),
            N::DimBlue => dim(self.ansi[4], self.bg),
            N::DimMagenta => dim(self.ansi[5], self.bg),
            N::DimCyan => dim(self.ansi[6], self.bg),
            N::DimWhite => dim(self.ansi[7], self.bg),
            n => self.ansi[(n as usize).min(15)],
        }
    }

    /// Text and background of `cell`.
    fn cell(&self, cell: &TermCell, changed: &Colors) -> (COLORREF, COLORREF) {
        let mut fg = self.color(cell.fg, changed);
        let mut bg = self.color(cell.bg, changed);
        if cell.flags.contains(Flags::DIM) {
            fg = dim(fg, bg);
        }
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if cell.flags.contains(Flags::HIDDEN) {
            fg = bg;
        }
        (fg, bg)
    }
}

/// `c` a third of the way to `bg`.
fn dim(c: COLORREF, bg: COLORREF) -> COLORREF {
    let mix = |shift: u32| {
        let part = |v: u32| (v >> shift) & 0xFF;
        ((part(c.0) * 2 + part(bg.0)) / 3) << shift
    };
    COLORREF(mix(0) | mix(8) | mix(16))
}

/// Cells of one row painted together: they look the same.
#[derive(Debug, PartialEq)]
struct Run {
    col: usize,
    cols: usize,
    fg: COLORREF,
    bg: COLORREF,
    bold: bool,
    underline: bool,
    strike: bool,
    text: Vec<u16>,
    /// Width of each unit of `text`, in cells: 0 for the second half of a pair and for
    /// marks on the character before.
    widths: Vec<u8>,
}

struct View {
    /// Null once the window is gone.
    hwnd: Cell<HWND>,
    main: HWND,
    spec: Spec,
    /// What it is called while the program gives no title.
    name: String,
    title: RefCell<String>,
    pty: RefCell<Option<Pty>>,
    term: RefCell<Term<Events>>,
    parser: RefCell<Processor>,
    events: Events,
    size: Cell<Size>,
    scheme: Cell<Scheme>,
    dpi: Cell<u32>,
    /// Normal and bold.
    fonts: Cell<[HFONT; 2]>,
    cell: Cell<(i32, i32)>,
    focused: Cell<bool>,
    /// The left button is held down: selecting, or reported to the program.
    selecting: Cell<bool>,
    reported: Cell<Option<u8>>,
    last_cell: Cell<(usize, usize)>,
    /// Last double click, for the triple one.
    double: Cell<Option<(Instant, (i32, i32))>>,
    wheel: Cell<i32>,
    /// The character of a key already handled is dropped.
    swallow: Cell<bool>,
    high: Cell<Option<u16>>,
    /// When output was last put on the screen (see `FRAME`).
    /// What `paint` draws into, kept between paints.
    back: crate::util::BackBuffer,
    /// When the screen was last fitted to the window (`fit_soon`).
    fitted_at: Cell<Option<Instant>>,
    shown_at: Cell<Option<Instant>>,
    /// Output waits for `TIMER_FRAME` to be shown.
    frame_due: Cell<bool>,
}

/// A console in a tab. Dropping it closes its window and ends its program.
pub struct Terminal {
    view: Rc<View>,
}

impl Terminal {
    /// Opens a console, not shown yet, in `rect` of the window `main`, and starts `spec`.
    pub fn open(
        main: HWND,
        rect: RECT,
        spec: Spec,
        name: &str,
        theme: &Theme,
        dark: &DarkMode,
    ) -> Result<Terminal, String> {
        register();
        let size = Size { cols: 80, rows: 25 };
        let events = Events::default();
        let view = Rc::new(View {
            hwnd: Cell::new(HWND::default()),
            main,
            spec,
            name: name.to_string(),
            title: RefCell::new(String::new()),
            pty: RefCell::new(None),
            term: RefCell::new(new_term(size, events.clone())),
            parser: RefCell::new(Processor::new()),
            events,
            size: Cell::new(size),
            scheme: Cell::new(Scheme::of(theme)),
            dpi: Cell::new(theme.dpi),
            fonts: Cell::new([HFONT::default(); 2]),
            cell: Cell::new((8, 16)),
            focused: Cell::new(false),
            selecting: Cell::new(false),
            reported: Cell::new(None),
            last_cell: Cell::new((0, 0)),
            double: Cell::new(None),
            wheel: Cell::new(0),
            swallow: Cell::new(false),
            high: Cell::new(None),
            back: Default::default(),
            fitted_at: Cell::new(None),
            shown_at: Cell::new(None),
            frame_due: Cell::new(false),
        });
        view.make_fonts();
        let param = Rc::into_raw(view.clone());
        // SAFETY: the class is registered; the window takes over the reference in `param`
        // (WM_NCCREATE) and lets it go in WM_NCDESTROY.
        let hwnd = unsafe {
            let hinstance = GetModuleHandleW(None).unwrap_or_default();
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS,
                PCWSTR::null(),
                WS_CHILD | WS_CLIPSIBLINGS | WS_VSCROLL,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                Some(main),
                None,
                Some(hinstance.into()),
                Some(param.cast()),
            )
        };
        if let Err(e) = hwnd {
            if view.hwnd.get().is_invalid() && Rc::strong_count(&view) > 1 {
                // SAFETY: WM_NCCREATE never came, so the window did not take the reference.
                drop(unsafe { Rc::from_raw(param) });
            }
            return Err(e.message().trim_end().to_string());
        }
        let terminal = Terminal { view };
        terminal.apply_theme(theme, dark);
        terminal.view.start()?;
        Ok(terminal)
    }

    pub fn hwnd(&self) -> HWND {
        self.view.hwnd.get()
    }

    /// The tab's caption.
    pub fn title(&self) -> String {
        let name = &self.view.name;
        if self.running() {
            name.clone()
        } else {
            format!("{name} (ended)")
        }
    }

    /// What the path bar shows: the program's own title, if it gives one.
    pub fn caption(&self) -> String {
        let title = self.view.title.borrow();
        if title.is_empty() {
            self.view.name.clone()
        } else {
            format!("{}: {title}", self.view.name)
        }
    }

    /// The program has not ended.
    pub fn running(&self) -> bool {
        self.view.pty.borrow().is_some()
    }

    pub fn apply_theme(&self, theme: &Theme, dark: &DarkMode) {
        let v = &self.view;
        v.scheme.set(Scheme::of(theme));
        if v.dpi.replace(theme.dpi) != theme.dpi {
            v.make_fonts();
            v.fit();
        }
        let hwnd = v.hwnd.get();
        let on = theme.is_dark && dark.undoc_active();
        dark.allow_dark_for_window(hwnd, on);
        let name = if on {
            w!("DarkMode_Explorer")
        } else {
            w!("Explorer")
        };
        // SAFETY: valid HWND, static theme names: dark or light scroll bars.
        unsafe {
            let _ = SetWindowTheme(hwnd, name, PCWSTR::null());
        }
        v.redraw();
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // The program first: the window's messages may then run without it.
        let pty = self.view.pty.borrow_mut().take();
        drop(pty);
        let hwnd = self.view.hwnd.get();
        if !hwnd.is_invalid() {
            // SAFETY: our window, not destroyed yet (the handle is cleared when it is).
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

fn new_term(size: Size, events: Events) -> Term<Events> {
    let config = Config {
        scrolling_history: HISTORY,
        osc52: Osc52::Disabled,
        ..Config::default()
    };
    Term::new(config, &size, events)
}

fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: plain class registration with a static name and our window procedure.
        unsafe {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(wnd_proc),
                hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
                hCursor: LoadCursorW(None, IDC_IBEAM).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
    });
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows, which would end the process (see `crash`).
    crate::crash::guard(LRESULT(0), || unsafe {
        wnd_proc_unguarded(hwnd, msg, wparam, lparam)
    })
}

/// The body of `wnd_proc`, run under its panic guard.
unsafe fn wnd_proc_unguarded(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: GWLP_USERDATA holds one reference to the View from WM_NCCREATE to
    // WM_NCDESTROY. Each message takes one of its own, so the View outlives the message even
    // if the window is destroyed in it. UI thread only.
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            (*(cs.lpCreateParams as *const View)).hwnd.set(hwnd);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const View;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        if msg == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let view = Rc::from_raw(ptr);
            view.hwnd.set(HWND::default());
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        Rc::increment_strong_count(ptr);
        let view = Rc::from_raw(ptr);
        view.message(msg, wparam, lparam)
            .unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam))
    }
}

fn down(k: VIRTUAL_KEY) -> bool {
    // SAFETY: no preconditions.
    unsafe { GetKeyState(i32::from(k.0)) < 0 }
}

fn mods() -> Mods {
    Mods {
        shift: down(VK_SHIFT),
        alt: down(VK_MENU),
        ctrl: down(VK_CONTROL),
    }
}

/// The point of a mouse message.
fn point(lparam: LPARAM) -> POINT {
    POINT {
        x: i32::from(lparam.0 as u16 as i16),
        y: i32::from((lparam.0 >> 16) as u16 as i16),
    }
}

impl View {
    /// Starts the program.
    fn start(&self) -> Result<(), String> {
        let hwnd = self.hwnd.get().0 as isize;
        let Size { cols, rows } = self.size.get();
        let pty = Pty::start(&self.spec, cols, rows, move || {
            // SAFETY: plain post; a window that is gone makes it fail.
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as _)), WM_OUTPUT, WPARAM(0), LPARAM(0));
            }
        })?;
        *self.pty.borrow_mut() = Some(pty);
        Ok(())
    }

    fn tell(&self, note: Note) {
        // SAFETY: plain post to the main window, which outlives its children.
        unsafe {
            let _ = PostMessageW(
                Some(self.main),
                WM_APP_TERMINAL,
                WPARAM(note as usize),
                LPARAM(self.hwnd.get().0 as isize),
            );
        }
    }

    fn redraw(&self) {
        let hwnd = self.hwnd.get();
        if !hwnd.is_invalid() {
            // SAFETY: valid HWND.
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    fn mode(&self) -> TermMode {
        *self.term.borrow().mode()
    }

    /// Sends `bytes` to the program as typed: the view goes back to the end.
    fn type_in(&self, bytes: Vec<u8>) {
        {
            let mut term = self.term.borrow_mut();
            term.selection = None;
            term.scroll_display(Scroll::Bottom);
        }
        if let Some(pty) = &*self.pty.borrow() {
            pty.write(bytes);
        }
        self.update_scrollbar();
        self.redraw();
    }

    // ----- output ------------------------------------------------------------------------

    /// The program wrote something, or ended.
    fn on_output(&self) {
        let Some((bytes, exit)) = self.pty.borrow().as_ref().map(Pty::take) else {
            return;
        };
        self.show(&bytes);
        if exit.is_some() {
            // Dropped after the borrow has ended.
            let pty = self.pty.borrow_mut().take();
            drop(pty);
            self.show(format!("\x1b[0m\r\n{ENDED}\r\n").as_bytes());
            self.tell(Note::Title);
        }
    }

    /// Puts `bytes` on the screen.
    fn show(&self, bytes: &[u8]) {
        let pending = {
            let mut parser = self.parser.borrow_mut();
            parser.advance(&mut *self.term.borrow_mut(), bytes);
            parser.sync_bytes_count() > 0
        };
        // SAFETY: valid HWND (or null once the window is gone, which fails).
        unsafe {
            if pending {
                SetTimer(Some(self.hwnd.get()), TIMER_SYNC, SYNC_MS, None);
            }
        }
        self.after_output();
    }

    fn end_sync(&self) {
        // SAFETY: valid HWND; our own timer.
        unsafe {
            let _ = KillTimer(Some(self.hwnd.get()), TIMER_SYNC);
        }
        self.parser
            .borrow_mut()
            .stop_sync(&mut *self.term.borrow_mut());
        self.after_output();
    }

    /// Answers what the program asked, and shows what changed.
    fn after_output(&self) {
        let events = std::mem::take(&mut *self.events.0.borrow_mut());
        for e in events {
            match e {
                Event::PtyWrite(text) => {
                    if let Some(pty) = &*self.pty.borrow() {
                        pty.write(text.into_bytes());
                    }
                }
                Event::Title(t) => {
                    let t: String = t.chars().filter(|c| !c.is_control()).take(200).collect();
                    *self.title.borrow_mut() = t;
                    self.tell(Note::Title);
                }
                Event::ResetTitle => {
                    self.title.borrow_mut().clear();
                    self.tell(Note::Title);
                }
                // The rest asks for nothing, or for what a program may not have.
                _ => {}
            }
        }
        self.present_soon();
    }

    /// Shows what the output changed: now, or together with what else comes before the
    /// frame is over. While output pours this is called for every piece of it, so the
    /// screen is brought up to date from here each time a frame's time has passed; the
    /// timer only shows the last pieces, after which nothing more comes.
    fn present_soon(&self) {
        let hwnd = self.hwnd.get();
        match frame_wait(self.shown_at.get().map(|t| t.elapsed())) {
            Some(wait) if !hwnd.is_invalid() => {
                if !self.frame_due.replace(true) {
                    let ms = (wait.as_millis() as u32).max(1);
                    // SAFETY: valid HWND; our own timer, killed in `present`.
                    unsafe {
                        SetTimer(Some(hwnd), TIMER_FRAME, ms, None);
                    }
                }
            }
            _ => self.present(),
        }
    }

    /// Brings the scroll bar and the screen up to date with the terminal.
    fn present(&self) {
        if self.frame_due.replace(false) {
            // SAFETY: valid HWND (or null once the window is gone, which fails); our timer.
            unsafe {
                let _ = KillTimer(Some(self.hwnd.get()), TIMER_FRAME);
            }
        }
        self.shown_at.set(Some(Instant::now()));
        self.update_scrollbar();
        // Only the rows the output changed, where the terminal can tell: a line of output
        // at the bottom of a full screen is then one row painted, not the whole window.
        // At the end of the scrollback (nothing scrolled back) and with no selection: in
        // those cases rows move or light up without the terminal counting them as changed.
        let rows = {
            let mut term = self.term.borrow_mut();
            let at_end = term.grid().display_offset() == 0 && term.selection.is_none();
            let rows = match term.damage() {
                TermDamage::Partial(lines) if at_end => {
                    Some(lines.map(|d| d.line).collect::<Vec<usize>>())
                }
                _ => None,
            };
            term.reset_damage();
            rows
        };
        match rows {
            Some(rows) => self.redraw_rows(rows.as_slice()),
            None => self.redraw(),
        }
    }

    /// Repaints rows `rows` of the screen.
    fn redraw_rows(&self, rows: &[usize]) {
        let hwnd = self.hwnd.get();
        if hwnd.is_invalid() {
            return;
        }
        let (_, ch) = self.cell.get();
        let width = self.client().right;
        for &row in rows {
            let r = RECT {
                left: 0,
                top: row as i32 * ch,
                right: width,
                bottom: (row as i32 + 1) * ch,
            };
            // SAFETY: valid HWND; client coordinates.
            unsafe {
                let _ = InvalidateRect(Some(hwnd), Some(&r), false);
            }
        }
    }

    // ----- size and scrolling --------------------------------------------------------------

    fn make_fonts(&self) {
        let height = -scale(13, self.dpi.get());
        let make = |weight: i32| {
            // SAFETY: plain font creation; deleted when replaced or in Drop.
            unsafe {
                CreateFontW(
                    height,
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    FIXED_PITCH.0 as u32 | FF_MODERN.0 as u32,
                    w!("Consolas"),
                )
            }
        };
        let fonts = [make(FW_NORMAL.0 as i32), make(FW_BOLD.0 as i32)];
        self.delete_fonts();
        self.fonts.set(fonts);
        // SAFETY: the screen DC, released here with its font put back.
        unsafe {
            let hdc = GetDC(None);
            let old = SelectObject(hdc, HGDIOBJ(fonts[0].0));
            let mut tm = TEXTMETRICW::default();
            let _ = GetTextMetricsW(hdc, &mut tm);
            SelectObject(hdc, old);
            ReleaseDC(None, hdc);
            self.cell
                .set((tm.tmAveCharWidth.max(1), tm.tmHeight.max(1)));
        }
    }

    fn delete_fonts(&self) {
        for f in self.fonts.replace([HFONT::default(); 2]) {
            if !f.is_invalid() {
                // SAFETY: our font, selected into no DC outside of a paint.
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
            }
        }
    }

    fn client(&self) -> RECT {
        let mut rc = RECT::default();
        // SAFETY: valid HWND (or null, which fails) and out pointer.
        unsafe {
            let _ = GetClientRect(self.hwnd.get(), &mut rc);
        }
        rc
    }

    fn pad(&self) -> i32 {
        scale(PAD, self.dpi.get())
    }

    /// The screen gets as many cells as the window has room for.
    /// `fit`, now or (while the window keeps being resized) once the sizes stop coming:
    /// each new number of cells reflows the whole scrollback and resizes the console.
    fn fit_soon(&self) {
        if crate::util::relayout_now(self.fitted_at.get()) {
            self.fit();
            return;
        }
        let ms = crate::util::RELAYOUT_PAUSE.as_millis() as u32;
        // SAFETY: valid HWND; our own timer, killed when it fires. Setting it again
        // restarts it.
        unsafe {
            SetTimer(Some(self.hwnd.get()), TIMER_FIT, ms, None);
        }
        // Meanwhile the old screen is painted at the new size.
        self.redraw();
    }

    fn fit(&self) {
        self.fitted_at.set(Some(Instant::now()));
        let rc = self.client();
        let (cw, ch) = self.cell.get();
        if rc.right <= 0 || rc.bottom <= 0 {
            return; // not shown yet
        }
        let size = Size {
            cols: ((rc.right - self.pad()) / cw).max(2) as usize,
            rows: (rc.bottom / ch).max(1) as usize,
        };
        if self.size.replace(size) != size {
            self.term.borrow_mut().resize(size);
            if let Some(pty) = &*self.pty.borrow() {
                pty.resize(size.cols, size.rows);
            }
        }
        self.update_scrollbar();
        self.redraw();
    }

    fn update_scrollbar(&self) {
        let hwnd = self.hwnd.get();
        if hwnd.is_invalid() {
            return;
        }
        let (history, offset, rows) = {
            let term = self.term.borrow();
            let g = term.grid();
            (g.history_size(), g.display_offset(), g.screen_lines())
        };
        let si = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_DISABLENOSCROLL,
            nMin: 0,
            nMax: (history + rows) as i32 - 1,
            nPage: rows as u32,
            nPos: (history - offset) as i32,
            nTrackPos: 0,
        };
        // SAFETY: valid HWND and SCROLLINFO.
        unsafe {
            SetScrollInfo(hwnd, SB_VERT, &si, true);
        }
    }

    fn scroll(&self, how: Scroll) {
        self.term.borrow_mut().scroll_display(how);
        self.update_scrollbar();
        self.redraw();
    }

    fn on_vscroll(&self, code: i32) {
        let how = match SCROLLBAR_COMMAND(code) {
            SB_LINEUP => Scroll::Delta(1),
            SB_LINEDOWN => Scroll::Delta(-1),
            SB_PAGEUP => Scroll::PageUp,
            SB_PAGEDOWN => Scroll::PageDown,
            SB_TOP => Scroll::Top,
            SB_BOTTOM => Scroll::Bottom,
            SB_THUMBTRACK | SB_THUMBPOSITION => {
                let mut si = SCROLLINFO {
                    cbSize: size_of::<SCROLLINFO>() as u32,
                    fMask: SIF_TRACKPOS,
                    ..Default::default()
                };
                // SAFETY: valid HWND and SCROLLINFO.
                unsafe {
                    let _ = GetScrollInfo(self.hwnd.get(), SB_VERT, &mut si);
                }
                let (history, offset) = {
                    let term = self.term.borrow();
                    (term.grid().history_size(), term.grid().display_offset())
                };
                Scroll::Delta(history as i32 - si.nTrackPos - offset as i32)
            }
            _ => return,
        };
        self.scroll(how);
    }

    // ----- mouse -------------------------------------------------------------------------

    /// The cell at `pt` (outside: the nearest), and the half of it.
    fn cell_at(&self, pt: POINT) -> (usize, usize, Side) {
        let (cw, ch) = self.cell.get();
        let Size { cols, rows } = self.size.get();
        let x = (pt.x - self.pad()).max(0);
        let col = (x / cw) as usize;
        let side = if col >= cols || x % cw >= cw / 2 {
            Side::Right
        } else {
            Side::Left
        };
        let row = (pt.y.max(0) / ch) as usize;
        (col.min(cols - 1), row.min(rows - 1), side)
    }

    fn term_point(&self, col: usize, row: usize) -> Point {
        let offset = self.term.borrow().grid().display_offset();
        viewport_to_point(offset, Point::new(row, Column(col)))
    }

    /// Reports a mouse event to the program. False: it does not want it, or Shift is held,
    /// which keeps the mouse for us.
    fn report(&self, event: Mouse, pt: POINT) -> bool {
        let m = mods();
        if m.shift {
            return false;
        }
        let (col, row, _) = self.cell_at(pt);
        self.last_cell.set((col, row));
        let Some(bytes) = keys::mouse(event, col, row, m, self.mode()) else {
            return false;
        };
        if let Some(pty) = &*self.pty.borrow() {
            pty.write(bytes);
        }
        true
    }

    fn capture(&self) {
        // SAFETY: valid HWND; let go of at the button's release.
        unsafe {
            SetCapture(self.hwnd.get());
        }
    }

    fn on_button_down(&self, button: u8, pt: POINT) {
        // SAFETY: valid HWND.
        unsafe {
            let _ = SetFocus(Some(self.hwnd.get()));
        }
        if self.report(Mouse::Down(button), pt) {
            self.reported.set(Some(button));
            self.capture();
            return;
        }
        if button != 0 {
            return;
        }
        // A click soon after a double click, in the same place, selects the line.
        // SAFETY: no preconditions.
        let (soon, near) = unsafe { (GetDoubleClickTime(), GetSystemMetrics(SM_CXDOUBLECLK)) };
        let triple = self.double.take().is_some_and(|(at, (x, y))| {
            at.elapsed().as_millis() < u128::from(soon)
                && (x - pt.x).abs() <= near
                && (y - pt.y).abs() <= near
        });
        self.begin_selection(
            pt,
            if triple {
                SelectionType::Lines
            } else {
                SelectionType::Simple
            },
        );
    }

    fn begin_selection(&self, pt: POINT, ty: SelectionType) {
        let (col, row, side) = self.cell_at(pt);
        let at = self.term_point(col, row);
        self.term.borrow_mut().selection = Some(Selection::new(ty, at, side));
        self.selecting.set(true);
        self.capture();
        // SAFETY: valid HWND.
        unsafe {
            SetTimer(Some(self.hwnd.get()), TIMER_SCROLL, SCROLL_MS, None);
        }
        self.redraw();
    }

    fn on_mouse_move(&self, pt: POINT) {
        if let Some(button) = self.reported.get() {
            let (col, row, _) = self.cell_at(pt);
            if self.last_cell.get() != (col, row) {
                self.report(Mouse::Drag(button), pt);
            }
        } else if self.selecting.get() {
            let (col, row, side) = self.cell_at(pt);
            let at = self.term_point(col, row);
            if let Some(s) = &mut self.term.borrow_mut().selection {
                s.update(at, side);
            }
            self.redraw();
        }
    }

    fn on_button_up(&self, button: u8, pt: POINT) {
        if self.reported.get() == Some(button) {
            self.reported.set(None);
            self.report(Mouse::Up(button), pt);
        } else if button != 0 {
            return;
        }
        self.end_selecting();
        // SAFETY: releasing our own capture (a no-op if we do not have it).
        unsafe {
            let _ = ReleaseCapture();
        }
    }

    fn end_selecting(&self) {
        if self.selecting.replace(false) {
            // SAFETY: valid HWND; our own timer.
            unsafe {
                let _ = KillTimer(Some(self.hwnd.get()), TIMER_SCROLL);
            }
            // A click alone selects nothing.
            let mut term = self.term.borrow_mut();
            if term.selection.as_ref().is_some_and(Selection::is_empty) {
                term.selection = None;
            }
        }
    }

    /// While the button is held down above or below the text, it scrolls that way.
    fn scroll_select(&self) {
        let mut pt = POINT::default();
        // SAFETY: valid HWND and out pointer.
        unsafe {
            if GetCursorPos(&mut pt).is_err() {
                return;
            }
            let _ = ScreenToClient(self.hwnd.get(), &mut pt);
        }
        let bottom = self.client().bottom;
        if pt.y < 0 {
            self.scroll(Scroll::Delta(1));
        } else if pt.y >= bottom {
            self.scroll(Scroll::Delta(-1));
        } else {
            return;
        }
        self.on_mouse_move(pt);
    }

    fn on_wheel(&self, delta: i32, screen: POINT) {
        const NOTCH: i32 = 120;
        let total = self.wheel.get() + delta;
        let notches = total / NOTCH;
        self.wheel.set(total % NOTCH);
        let mut pt = screen;
        // SAFETY: valid HWND and a writable point.
        unsafe {
            let _ = ScreenToClient(self.hwnd.get(), &mut pt);
        }
        for _ in 0..notches.abs() {
            let event = if notches > 0 {
                Mouse::WheelUp
            } else {
                Mouse::WheelDown
            };
            if self.report(event, pt) {
                continue;
            }
            let mode = self.mode();
            if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
                // A full-screen program (less, man) has no history: it scrolls itself.
                let vk = if notches > 0 { VK_UP } else { VK_DOWN };
                if let (Some(bytes), Some(pty)) =
                    (keys::key(vk, Mods::default(), mode), &*self.pty.borrow())
                {
                    pty.write(bytes.repeat(WHEEL_ROWS as usize));
                }
            } else {
                self.scroll(Scroll::Delta(notches.signum() * WHEEL_ROWS));
            }
        }
    }

    // ----- clipboard -----------------------------------------------------------------------

    fn copy(&self) {
        let text = self.term.borrow().selection_to_string();
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            let _ = set_clipboard_text(self.hwnd.get(), &text.replace('\n', "\r\n"));
        }
    }

    fn paste(&self) {
        let Some(text) = clipboard_text(self.hwnd.get()) else {
            return;
        };
        if keys::paste_runs(&text, self.mode()) {
            let lines = text.trim_end().lines().count();
            let question = wide(&format!(
                "Paste {lines} line(s)? The console may run them at once."
            ));
            // SAFETY: valid owner and NUL-terminated strings. No borrow is held over the
            // modal loop.
            let answer = unsafe {
                crate::util::message_box(
                    Some(self.main),
                    PCWSTR(question.as_ptr()),
                    w!("Rust Commander"),
                    MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2,
                )
            };
            if answer != IDOK {
                return;
            }
        }
        let bytes = keys::paste(&text, self.mode());
        if self.pty.borrow().is_some() {
            self.type_in(bytes);
        }
    }

    /// The right-click menu at `pt` (client; None: from the keyboard).
    fn menu(&self, pt: POINT) {
        const COPY: usize = 1;
        const PASTE: usize = 2;
        const CLOSE: usize = 3;
        let selected = self.term.borrow().selection_to_string().is_some();
        let mut pt = pt;
        // SAFETY: the menu is created, shown and destroyed here. It re-enters the window
        // procedures: no borrow is held.
        let picked = unsafe {
            let _ = ClientToScreen(self.hwnd.get(), &mut pt);
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let flags = if selected {
                MF_STRING
            } else {
                MF_STRING | MF_GRAYED
            };
            let _ = AppendMenuW(menu, flags, COPY, w!("&Copy\tCtrl+Shift+C"));
            let _ = AppendMenuW(menu, MF_STRING, PASTE, w!("&Paste\tCtrl+Shift+V"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CLOSE, w!("Close &Tab\tCtrl+Shift+W"));
            let picked = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                None,
                self.hwnd.get(),
                None,
            );
            let _ = DestroyMenu(menu);
            picked.0 as usize
        };
        match picked {
            COPY => self.copy(),
            PASTE => self.paste(),
            CLOSE => self.tell(Note::CloseTab),
            _ => {}
        }
    }

    // ----- keyboard ------------------------------------------------------------------------

    /// A key went down. False: the default handling.
    fn on_key(&self, vk: VIRTUAL_KEY, alt: bool) -> bool {
        self.swallow.set(false);
        let m = Mods { alt, ..mods() };
        let letter = |c: u8| vk.0 == u16::from(c);
        // Ours, whatever runs.
        let ours = match vk {
            VK_TAB if m.ctrl && !m.alt => {
                self.tell(if m.shift {
                    Note::PrevTab
                } else {
                    Note::NextTab
                });
                true
            }
            VK_OEM_3 if m.ctrl && !m.alt => {
                self.tell(Note::OtherPanel);
                true
            }
            VK_INSERT if m.ctrl && !m.shift && !m.alt => {
                self.copy();
                true
            }
            VK_INSERT if m.shift && !m.ctrl && !m.alt => {
                self.paste();
                true
            }
            VK_PRIOR if m.shift && !m.ctrl && !m.alt => {
                self.scroll(Scroll::PageUp);
                true
            }
            VK_NEXT if m.shift && !m.ctrl && !m.alt => {
                self.scroll(Scroll::PageDown);
                true
            }
            _ if m.ctrl && m.shift && !m.alt && letter(b'C') => {
                self.copy();
                true
            }
            _ if m.ctrl && m.shift && !m.alt && letter(b'V') => {
                self.paste();
                true
            }
            _ if m.ctrl && m.shift && !m.alt && letter(b'W') => {
                self.tell(Note::CloseTab);
                true
            }
            // Alt+F4 and Alt+Space are the window's.
            VK_F4 | VK_SPACE if m.alt => return false,
            _ => false,
        };
        if ours {
            // Only these may be followed by a character of their own.
            self.swallow
                .set(vk == VK_OEM_3 || letter(b'C') || letter(b'V') || letter(b'W'));
            return true;
        }
        match keys::key(vk, m, self.mode()) {
            Some(bytes) => {
                self.type_in(bytes);
                true
            }
            None => false,
        }
    }

    fn on_char(&self, unit: u16, alt: bool) {
        if self.swallow.replace(false) {
            return;
        }
        let c = match (self.high.take(), unit) {
            (_, 0xD800..=0xDBFF) => {
                self.high.set(Some(unit));
                return;
            }
            (Some(high), 0xDC00..=0xDFFF) => {
                char::decode_utf16([high, unit]).next().and_then(Result::ok)
            }
            (_, u) => char::from_u32(u32::from(u)),
        };
        let Some(c) = c else {
            return;
        };
        if self.pty.borrow().is_none() {
            // Ended: Enter starts it again.
            if c == '\r' {
                self.restart();
            }
            return;
        }
        self.type_in(keys::character(c, Mods { alt, ..mods() }));
    }

    fn restart(&self) {
        // A fresh screen state (modes a dead program left on), the old text kept above.
        self.show(b"\x1bc\x1b[0m");
        match self.start() {
            Ok(()) => self.tell(Note::Title),
            Err(e) => self.show(format!("{e}\r\n{ENDED}\r\n").as_bytes()),
        }
    }

    fn on_focus(&self, focused: bool) {
        self.focused.set(focused);
        if self.mode().contains(TermMode::FOCUS_IN_OUT)
            && let Some(pty) = &*self.pty.borrow()
        {
            pty.write(if focused { b"\x1b[I" } else { b"\x1b[O" }.to_vec());
        }
        if focused {
            self.tell(Note::Focus);
        }
        self.redraw();
    }

    // ----- messages ------------------------------------------------------------------------

    /// One message. None: the default handling.
    fn message(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        let high = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
        match msg {
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_PAINT => self.paint(),
            WM_SIZE => self.fit_soon(),
            WM_TIMER if wparam.0 == TIMER_FIT => {
                // SAFETY: valid HWND; our own timer.
                unsafe {
                    let _ = KillTimer(Some(self.hwnd.get()), TIMER_FIT);
                }
                self.fit();
            }
            WM_OUTPUT => self.on_output(),
            WM_TIMER if wparam.0 == TIMER_SYNC => self.end_sync(),
            WM_TIMER if wparam.0 == TIMER_FRAME => self.present(),
            WM_TIMER if wparam.0 == TIMER_SCROLL => {
                if self.selecting.get() {
                    self.scroll_select();
                }
            }
            WM_SETFOCUS => self.on_focus(true),
            WM_KILLFOCUS => self.on_focus(false),
            WM_VSCROLL => self.on_vscroll((wparam.0 & 0xFFFF) as i32),
            WM_KEYDOWN => {
                if !self.on_key(VIRTUAL_KEY(wparam.0 as u16), false) {
                    return None;
                }
            }
            WM_SYSKEYDOWN => {
                let alt = down(VK_MENU) || (lparam.0 >> 29) & 1 == 1;
                if !self.on_key(VIRTUAL_KEY(wparam.0 as u16), alt) {
                    return None;
                }
            }
            // Alt or F10 alone would open the menu bar; here they are the program's.
            WM_SYSKEYUP if matches!(VIRTUAL_KEY(wparam.0 as u16), VK_MENU | VK_F10) => {}
            WM_CHAR => self.on_char(wparam.0 as u16, false),
            // Alt+Space: the window's menu.
            WM_SYSCHAR if wparam.0 == 0x20 => return None,
            WM_SYSCHAR => self.on_char(wparam.0 as u16, true),
            WM_LBUTTONDOWN => self.on_button_down(0, point(lparam)),
            WM_LBUTTONDBLCLK => {
                let pt = point(lparam);
                if self.report(Mouse::Down(0), pt) {
                    self.reported.set(Some(0));
                    self.capture();
                } else {
                    self.double.set(Some((Instant::now(), (pt.x, pt.y))));
                    self.begin_selection(pt, SelectionType::Semantic);
                }
            }
            WM_MBUTTONDOWN => self.on_button_down(1, point(lparam)),
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => self.on_button_down(2, point(lparam)),
            WM_MOUSEMOVE => self.on_mouse_move(point(lparam)),
            WM_LBUTTONUP => self.on_button_up(0, point(lparam)),
            WM_MBUTTONUP => self.on_button_up(1, point(lparam)),
            WM_RBUTTONUP => {
                let pt = point(lparam);
                let reported = self.reported.get() == Some(2);
                self.on_button_up(2, pt);
                if !reported {
                    self.menu(pt);
                }
            }
            WM_CAPTURECHANGED => {
                self.reported.set(None);
                self.end_selecting();
            }
            WM_MOUSEWHEEL => self.on_wheel(i32::from(high), point(lparam)),
            _ => return None,
        }
        Some(LRESULT(0))
    }

    // ----- painting --------------------------------------------------------------------------

    /// The rows of the screen as runs of cells that look the same.
    fn runs(&self) -> Vec<Vec<Run>> {
        let scheme = self.scheme.get();
        let term = self.term.borrow();
        let content = term.renderable_content();
        let mut rows: Vec<Vec<Run>> = (0..self.size.get().rows).map(|_| Vec::new()).collect();
        for c in content.display_iter {
            let Some(at) = point_to_viewport(content.display_offset, c.point) else {
                continue;
            };
            let Some(row) = rows.get_mut(at.line) else {
                continue;
            };
            let cell = c.cell;
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                // The second half of the character before, or a gap at the end of a row.
                continue;
            }
            let wide = cell.flags.contains(Flags::WIDE_CHAR);
            let selected = content.selection.is_some_and(|s| s.contains(c.point));
            let (fg, bg) = if selected {
                (scheme.sel_fg, scheme.sel_bg)
            } else {
                scheme.cell(cell, content.colors)
            };
            let run = Run {
                col: at.column.0,
                cols: if wide { 2 } else { 1 },
                fg,
                bg,
                bold: cell.flags.contains(Flags::BOLD),
                underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
                strike: cell.flags.contains(Flags::STRIKEOUT),
                text: Vec::new(),
                widths: Vec::new(),
            };
            let joins = row.last().is_some_and(|r| {
                r.col + r.cols == run.col
                    && (r.fg, r.bg, r.bold, r.underline, r.strike)
                        == (run.fg, run.bg, run.bold, run.underline, run.strike)
            });
            if joins {
                if let Some(r) = row.last_mut() {
                    r.cols += run.cols;
                }
            } else {
                row.push(run);
            }
            let Some(r) = row.last_mut() else {
                continue;
            };
            let c = if cell.c.is_control() { ' ' } else { cell.c };
            let mut width = if wide { 2 } else { 1 };
            for c in std::iter::once(c).chain(cell.zerowidth().unwrap_or_default().iter().copied())
            {
                for u in c.encode_utf16(&mut [0; 2]) {
                    r.text.push(*u);
                    r.widths.push(std::mem::take(&mut width));
                }
            }
        }
        rows
    }

    /// The cursor's shape and place on the screen, if it shows.
    fn cursor(&self) -> Option<(CursorShape, usize, usize)> {
        let term = self.term.borrow();
        let content = term.renderable_content();
        if content.cursor.shape == CursorShape::Hidden || self.pty.borrow().is_none() {
            return None;
        }
        let at = point_to_viewport(content.display_offset, content.cursor.point)?;
        (at.line < self.size.get().rows).then_some((content.cursor.shape, at.line, at.column.0))
    }

    fn paint(&self) {
        let hwnd = self.hwnd.get();
        let rows = self.runs();
        let cursor = self.cursor();
        let scheme = self.scheme.get();
        let (cw, ch) = self.cell.get();
        let pad = self.pad();
        let rc = self.client();
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: BeginPaint/EndPaint pair; the fonts are ours and live on, the back buffer
        // is the window's (`View::back`).
        unsafe {
            let hdc = BeginPaint(hwnd, &mut ps);
            let Some(mem) = self.back.dc(hdc, rc.right, rc.bottom) else {
                let _ = EndPaint(hwnd, &ps);
                return;
            };
            // Only what is to be painted: the rest of the kept buffer is right as it is
            // (output repaints the rows it changed, see `present`).
            let dirty = ps.rcPaint;
            let fonts = self.fonts.get();
            let old_font = SelectObject(mem, HGDIOBJ(fonts[0].0));
            fill(mem, &dirty, scheme.bg);
            for (y, row) in rows.iter().enumerate() {
                let top = y as i32 * ch;
                if top >= dirty.bottom || top + ch <= dirty.top {
                    continue;
                }
                for run in row {
                    let left = pad + run.col as i32 * cw;
                    let cell = RECT {
                        left,
                        top,
                        right: left + run.cols as i32 * cw,
                        bottom: top + ch,
                    };
                    SelectObject(mem, HGDIOBJ(fonts[usize::from(run.bold)].0));
                    draw(mem, &cell, run, cw);
                }
            }
            if let Some((shape, line, col)) = cursor {
                let left = pad + col as i32 * cw;
                let cell = RECT {
                    left,
                    top: line as i32 * ch,
                    right: left + cw,
                    bottom: (line as i32 + 1) * ch,
                };
                let under = rows
                    .get(line)
                    .and_then(|r| r.iter().find(|r| (r.col..r.col + r.cols).contains(&col)));
                self.draw_cursor(mem, cell, shape, under, scheme);
            }
            let (w, h) = (dirty.right - dirty.left, dirty.bottom - dirty.top);
            let _ = BitBlt(
                hdc,
                dirty.left,
                dirty.top,
                w,
                h,
                Some(mem),
                dirty.left,
                dirty.top,
                SRCCOPY,
            );
            SelectObject(mem, old_font);
            let _ = EndPaint(hwnd, &ps);
        }
    }

    /// Paints the cursor in `cell`, over the run `under` it.
    fn draw_cursor(
        &self,
        hdc: HDC,
        cell: RECT,
        shape: CursorShape,
        under: Option<&Run>,
        scheme: Scheme,
    ) {
        let thin = scale(2, self.dpi.get()).max(1);
        if !self.focused.get() {
            // SAFETY: valid DC; the brush is deleted here.
            unsafe {
                let brush = CreateSolidBrush(scheme.fg);
                FrameRect(hdc, &cell, brush);
                let _ = DeleteObject(HGDIOBJ(brush.0));
            }
            return;
        }
        match shape {
            CursorShape::Beam => fill(
                hdc,
                &RECT {
                    right: cell.left + thin,
                    ..cell
                },
                scheme.fg,
            ),
            CursorShape::Underline => fill(
                hdc,
                &RECT {
                    top: cell.bottom - thin,
                    ..cell
                },
                scheme.fg,
            ),
            _ => {
                let Some(run) = under else {
                    fill(hdc, &cell, scheme.fg);
                    return;
                };
                let (cw, _) = self.cell.get();
                let whole = RECT {
                    left: self.pad() + run.col as i32 * cw,
                    ..cell
                };
                let fonts = self.fonts.get();
                // The run once more in the cursor's colors, clipped to its cell.
                // SAFETY: valid DC; clipping is undone; the fonts live on.
                unsafe {
                    SelectObject(hdc, HGDIOBJ(fonts[usize::from(run.bold)].0));
                    let saved = SaveDC(hdc);
                    IntersectClipRect(hdc, cell.left, cell.top, cell.right, cell.bottom);
                    let turned = Run {
                        fg: scheme.bg,
                        bg: scheme.fg,
                        text: run.text.clone(),
                        widths: run.widths.clone(),
                        ..*run
                    };
                    let rc = RECT {
                        right: whole.left + run.cols as i32 * cw,
                        ..whole
                    };
                    draw(hdc, &rc, &turned, cw);
                    let _ = RestoreDC(hdc, saved);
                }
            }
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.delete_fonts();
    }
}

fn fill(hdc: HDC, rc: &RECT, color: COLORREF) {
    // SAFETY: valid DC; the brush is deleted here.
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(hdc, rc, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

/// Paints `run` into `rc` with the font selected.
fn draw(hdc: HDC, rc: &RECT, run: &Run, cw: i32) {
    let dx: Vec<i32> = run.widths.iter().map(|w| i32::from(*w) * cw).collect();
    // SAFETY: valid DC; text and widths are as long as said.
    unsafe {
        SetTextColor(hdc, run.fg);
        SetBkColor(hdc, run.bg);
        let _ = ExtTextOutW(
            hdc,
            rc.left,
            rc.top,
            ETO_OPAQUE | ETO_CLIPPED,
            Some(rc),
            PCWSTR(run.text.as_ptr()),
            run.text.len() as u32,
            Some(dx.as_ptr()),
        );
    }
    let line = |top: i32| {
        fill(
            hdc,
            &RECT {
                top,
                bottom: top + 1,
                ..*rc
            },
            run.fg,
        );
    };
    if run.underline {
        line(rc.bottom - 2);
    }
    if run.strike {
        line((rc.top + rc.bottom) / 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scheme() -> Scheme {
        Scheme {
            bg: rgb(0, 0, 0),
            fg: rgb(200, 200, 200),
            sel_bg: rgb(0, 0, 90),
            sel_fg: rgb(255, 255, 255),
            ansi: ANSI_DARK,
        }
    }

    fn view(cols: usize, rows: usize) -> View {
        let size = Size { cols, rows };
        let events = Events::default();
        View {
            hwnd: Cell::new(HWND::default()),
            main: HWND::default(),
            spec: Spec {
                command_line: String::new(),
                dir: None,
                env: Vec::new(),
            },
            name: "test".into(),
            title: RefCell::new(String::new()),
            pty: RefCell::new(None),
            term: RefCell::new(new_term(size, events.clone())),
            parser: RefCell::new(Processor::new()),
            events,
            size: Cell::new(size),
            scheme: Cell::new(scheme()),
            dpi: Cell::new(96),
            fonts: Cell::new([HFONT::default(); 2]),
            cell: Cell::new((8, 16)),
            focused: Cell::new(false),
            selecting: Cell::new(false),
            reported: Cell::new(None),
            last_cell: Cell::new((0, 0)),
            double: Cell::new(None),
            wheel: Cell::new(0),
            swallow: Cell::new(false),
            high: Cell::new(None),
            back: Default::default(),
            fitted_at: Cell::new(None),
            shown_at: Cell::new(None),
            frame_due: Cell::new(false),
        }
    }

    fn feed(v: &View, text: &str) {
        v.parser
            .borrow_mut()
            .advance(&mut *v.term.borrow_mut(), text.as_bytes());
    }

    fn text(run: &Run) -> String {
        String::from_utf16(&run.text).unwrap()
    }

    #[test]
    fn output_is_shown_once_a_frame() {
        let ms = Duration::from_millis;
        assert_eq!(frame_wait(None), None, "the first output shows at once");
        assert_eq!(frame_wait(Some(ms(16))), None);
        assert_eq!(
            frame_wait(Some(ms(500))),
            None,
            "so does output after a pause"
        );
        assert_eq!(frame_wait(Some(ms(0))), Some(ms(16)));
        assert_eq!(
            frame_wait(Some(ms(10))),
            Some(ms(6)),
            "the rest of the frame"
        );
        // Without a window nothing can wait for a timer: output is shown as it comes.
        let v = view(80, 25);
        v.show(b"one");
        v.show(b" two");
        assert!(!v.frame_due.get());
        assert!(v.shown_at.get().is_some());
    }

    #[test]
    fn colors_of_the_256() {
        let s = scheme();
        assert_eq!(s.indexed(1), ANSI_DARK[1]);
        assert_eq!(s.indexed(16), rgb(0, 0, 0));
        assert_eq!(s.indexed(196), rgb(255, 0, 0));
        assert_eq!(s.indexed(231), rgb(255, 255, 255));
        assert_eq!(s.indexed(232), rgb(8, 8, 8));
        assert_eq!(s.indexed(255), rgb(238, 238, 238));
    }

    #[test]
    fn a_row_is_split_where_the_look_changes() {
        let v = view(20, 2);
        feed(&v, "ab\x1b[1;31mcd\x1b[0m\x1b[7mef\x1b[0m");
        let rows = v.runs();
        let row = &rows[0];
        assert_eq!(text(&row[0]), "ab");
        assert_eq!((text(&row[1]).as_str(), row[1].bold), ("cd", true));
        assert_eq!(row[1].fg, ANSI_DARK[1]);
        assert_eq!(
            (text(&row[2]), row[2].fg, row[2].bg),
            ("ef".into(), rgb(0, 0, 0), rgb(200, 200, 200))
        );
        assert_eq!(row.iter().map(|r| r.cols).sum::<usize>(), 20, "to the edge");
    }

    #[test]
    fn wide_and_combined_characters_keep_their_columns() {
        let v = view(10, 1);
        feed(&v, "a\u{6F22}e\u{301}\u{1F600}z");
        let rows = v.runs();
        let r = &rows[0][0];
        // a, the wide one, e with its accent, the emoji (wide, a pair), z.
        assert_eq!(r.widths[..7], [1, 2, 1, 0, 2, 0, 1]);
        assert_eq!(r.cols, 10);
    }

    #[test]
    fn the_window_gets_what_the_program_reports() {
        let v = view(20, 2);
        feed(&v, "\x1b]0;my title\x07\x1b[6n");
        v.after_output();
        assert_eq!(*v.title.borrow(), "my title");
        // Writing the clipboard is not for programs.
        feed(&v, "\x1b]52;c;aGk=\x07");
        assert!(
            !v.events
                .0
                .borrow()
                .iter()
                .any(|e| matches!(e, Event::ClipboardStore(..)))
        );
    }

    #[test]
    fn a_mouse_point_is_a_cell() {
        let v = view(10, 5);
        let at = |x, y| v.cell_at(POINT { x, y });
        assert_eq!(at(4, 0), (0, 0, Side::Left));
        assert_eq!(at(4 + 8 + 5, 16), (1, 1, Side::Right));
        assert_eq!(at(-50, -50), (0, 0, Side::Left));
        assert_eq!(at(9999, 9999), (9, 4, Side::Right));
    }

    #[test]
    fn notes_round_trip() {
        for n in [Note::Focus, Note::Title, Note::OtherPanel] {
            assert_eq!(Note::from_wparam(n as usize), Some(n));
        }
        assert_eq!(Note::from_wparam(0), None);
        assert_eq!(Note::from_wparam(99), None);
    }

    #[test]
    fn dimmed_colors() {
        assert_eq!(dim(rgb(90, 90, 90), rgb(0, 0, 0)), rgb(60, 60, 60));
        assert_eq!(dim(rgb(0, 0, 0), rgb(255, 255, 255)), rgb(85, 85, 85));
    }
}
