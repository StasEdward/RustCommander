//! The title bar and borders of a window, painted by the app: for the dark theme on a
//! Windows that cannot make its own title bar dark (before Windows 10 1809).
//!
//! The window keeps its standard frame. Where the title bar, the borders and the menu bar
//! are, moving and sizing, the system menu and its keys all stay with Windows; only the
//! painting is taken over. For that the desktop compositor is told to leave the frame to
//! the window (DWMWA_NCRENDERING_POLICY), and of what Windows would then paint there
//! itself only the menu bar is let through (`paint_menu_bar`). The three buttons are
//! tracked here: Windows, tracking them, would paint its own.
//!
//! Without the compositor's frame the sizing borders, which it leaves invisible, show:
//! the window gets a border as thick as they are, in the color of the title bar.

use crate::theme::{Theme, rgb};
use crate::util::scale;
use std::cell::Cell;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMNCRP_DISABLED, DWMNCRP_USEWINDOWSTYLE, DWMWA_NCRENDERING_POLICY, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CombineRgn, CreateFontIndirectW, CreateRectRgn, CreateSolidBrush,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW,
    ExcludeClipRect, FillRect, GetWindowDC, HBRUSH, HDC, HGDIOBJ, HRGN, NULLREGION, RDW_FRAME,
    RDW_INVALIDATE, RDW_NOCHILDREN, RGN_AND, RedrawWindow, ReleaseDC, RestoreDC, SaveDC,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, GetSystemMetricsForDpi, SystemParametersInfoForDpi,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetActiveWindow, ReleaseCapture, SetCapture, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT,
    TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Undocumented: Windows paints the title bar / the frame, outside of WM_NCPAINT.
const WM_NCUAHDRAWCAPTION: u32 = 0x00AE;
const WM_NCUAHDRAWFRAME: u32 = 0x00AF;
/// The mouse left the frame (TME_NONCLIENT).
const WM_NCMOUSELEAVE: u32 = 0x02A2;

/// At 96 DPI: width of a button, size of its sign, space around icon and title.
const BUTTON_WIDTH: i32 = 46;
const SIGN: i32 = 10;
const GAP: i32 = 6;

const CLOSE_HOT: COLORREF = rgb(0xE8, 0x11, 0x23);
const CLOSE_PRESSED: COLORREF = rgb(0xF1, 0x70, 0x7A);
const CLOSE_SIGN: COLORREF = rgb(0xFF, 0xFF, 0xFF);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Minimize,
    Maximize,
    Close,
}

const BUTTONS: [Button; 3] = [Button::Minimize, Button::Maximize, Button::Close];

impl Button {
    /// The button a hit-test code stands for.
    fn of_hit(code: usize) -> Option<Button> {
        match code as u32 {
            HTMINBUTTON => Some(Button::Minimize),
            HTMAXBUTTON => Some(Button::Maximize),
            HTCLOSE => Some(Button::Close),
            _ => None,
        }
    }

    fn hit(self) -> u32 {
        match self {
            Button::Minimize => HTMINBUTTON,
            Button::Maximize => HTMAXBUTTON,
            Button::Close => HTCLOSE,
        }
    }
}

/// What a window with its own title bar remembers between messages.
#[derive(Default)]
pub struct State {
    /// The title bar is painted here (`apply`).
    on: Cell<bool>,
    /// The window is the active one (WM_NCACTIVATE).
    active: Cell<bool>,
    /// The button under the mouse.
    hot: Cell<Option<Button>>,
    /// The button the mouse went down on, and whether the mouse is still on it.
    press: Cell<Option<Button>>,
    press_in: Cell<bool>,
    /// WM_NCMOUSELEAVE was asked for.
    tracking: Cell<bool>,
}

impl State {
    pub fn is_on(&self) -> bool {
        self.on.get()
    }
}

/// Where the parts of the frame are, in window coordinates (from the window's top left
/// corner).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    size: (i32, i32),
    client: RECT,
    menu: Option<RECT>,
    /// The title bar: between the top border and the menu bar (or the client area).
    caption: RECT,
    icon: RECT,
    title: RECT,
    /// Minimize, maximize, close.
    buttons: [RECT; 3],
}

fn contains(r: &RECT, p: POINT) -> bool {
    (r.left..r.right).contains(&p.x) && (r.top..r.bottom).contains(&p.y)
}

/// The layout of a window `size` large whose client area and menu bar are at `client` and
/// `menu`. The borders are as thick as the client area is in from the left edge.
fn layout_of(
    size: (i32, i32),
    client: RECT,
    menu: Option<RECT>,
    dpi: u32,
    icon_size: i32,
) -> Option<Layout> {
    let frame = client.left.max(0);
    let caption = RECT {
        left: frame,
        top: frame,
        right: size.0 - frame,
        bottom: menu.map_or(client.top, |m| m.top),
    };
    let (width, height) = (caption.right - caption.left, caption.bottom - caption.top);
    if width <= 0 || height <= 0 {
        return None;
    }
    let gap = scale(GAP, dpi);
    let button = scale(BUTTON_WIDTH, dpi).min(width / 4);
    let buttons = [3, 2, 1].map(|n| RECT {
        left: caption.right - n * button,
        right: caption.right - (n - 1) * button,
        ..caption
    });
    let icon_size = icon_size.min(height);
    let icon_top = caption.top + (height - icon_size) / 2;
    let icon = RECT {
        left: caption.left + gap / 2,
        top: icon_top,
        right: caption.left + gap / 2 + icon_size,
        bottom: icon_top + icon_size,
    };
    let title = RECT {
        left: icon.right + gap,
        right: (buttons[0].left - gap).max(icon.right + gap),
        ..caption
    };
    Some(Layout {
        size,
        client,
        menu,
        caption,
        icon,
        title,
        buttons,
    })
}

/// The layout of `hwnd` as it is now. None for a minimized window.
fn layout(hwnd: HWND) -> Option<Layout> {
    let mut window = RECT::default();
    let mut client = RECT::default();
    let mut origin = POINT::default();
    let mut mbi = MENUBARINFO {
        cbSize: size_of::<MENUBARINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: valid HWND and out pointers.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            return None;
        }
        GetWindowRect(hwnd, &mut window).ok()?;
        GetClientRect(hwnd, &mut client).ok()?;
        let _ = ClientToScreen(hwnd, &mut origin);
        let to_window = |r: RECT| RECT {
            left: r.left - window.left,
            top: r.top - window.top,
            right: r.right - window.left,
            bottom: r.bottom - window.top,
        };
        let client = to_window(RECT {
            left: origin.x,
            top: origin.y,
            right: origin.x + client.right,
            bottom: origin.y + client.bottom,
        });
        let menu = (!GetMenu(hwnd).is_invalid()
            && GetMenuBarInfo(hwnd, OBJID_MENU, 0, &mut mbi).is_ok()
            && mbi.rcBar.bottom > mbi.rcBar.top)
            .then(|| to_window(mbi.rcBar));
        let dpi = GetDpiForWindow(hwnd);
        layout_of(
            (window.right - window.left, window.bottom - window.top),
            client,
            menu,
            dpi,
            GetSystemMetricsForDpi(SM_CXSMICON, dpi),
        )
    }
}

/// What a click at `pt` (window coordinates) in the title bar is on.
fn hit(l: &Layout, pt: POINT) -> u32 {
    for (b, rc) in BUTTONS.iter().zip(&l.buttons) {
        if contains(rc, pt) {
            return b.hit();
        }
    }
    if contains(&l.icon, pt) {
        HTSYSMENU
    } else {
        HTCAPTION
    }
}

/// How the frame looks right now.
struct Look<'a> {
    active: bool,
    maximized: bool,
    hot: Option<Button>,
    pressed: Option<Button>,
    title: &'a [u16],
    icon: HICON,
    dpi: u32,
}

fn fill(hdc: HDC, rc: RECT, brush: HBRUSH) {
    // SAFETY: a DC and a brush of the caller.
    unsafe {
        FillRect(hdc, &rc, brush);
    }
}

/// The outline of `rc`, `t` pixels thick.
fn outline(hdc: HDC, rc: RECT, t: i32, brush: HBRUSH) {
    fill(
        hdc,
        RECT {
            bottom: rc.top + t,
            ..rc
        },
        brush,
    );
    fill(
        hdc,
        RECT {
            top: rc.bottom - t,
            ..rc
        },
        brush,
    );
    fill(
        hdc,
        RECT {
            right: rc.left + t,
            ..rc
        },
        brush,
    );
    fill(
        hdc,
        RECT {
            left: rc.right - t,
            ..rc
        },
        brush,
    );
}

/// One button: its background for the state it is in, and its sign.
fn paint_button(hdc: HDC, b: Button, rc: RECT, look: &Look, theme: &Theme) {
    let pal = &theme.palette;
    let hot = look.hot == Some(b);
    let pressed = look.pressed == Some(b);
    let background = match (b, pressed, hot) {
        (Button::Close, true, _) => CLOSE_PRESSED,
        (Button::Close, _, true) => CLOSE_HOT,
        (_, true, _) => pal.scroll_thumb,
        (_, _, true) => pal.splitter,
        _ => pal.status_bg,
    };
    let sign = if b == Button::Close && (hot || pressed) {
        CLOSE_SIGN
    } else if look.active {
        pal.text
    } else {
        pal.text_dim
    };
    let size = scale(SIGN, look.dpi);
    let t = scale(1, look.dpi).max(1);
    let left = rc.left + (rc.right - rc.left - size) / 2;
    let top = rc.top + (rc.bottom - rc.top - size) / 2;
    let square = |dx: i32, dy: i32, side: i32| RECT {
        left: left + dx,
        top: top + dy,
        right: left + dx + side,
        bottom: top + dy + side,
    };
    // SAFETY: a DC of the caller; the brushes are deleted before returning.
    unsafe {
        let back = CreateSolidBrush(background);
        let pen = CreateSolidBrush(sign);
        fill(hdc, rc, back);
        match b {
            Button::Minimize => {
                let y = top + size / 2;
                fill(
                    hdc,
                    RECT {
                        left,
                        top: y,
                        right: left + size,
                        bottom: y + t,
                    },
                    pen,
                );
            }
            Button::Maximize if look.maximized => {
                // Two windows, the front one down and to the left.
                let step = 2 * t;
                outline(hdc, square(step, 0, size - step), t, pen);
                fill(hdc, square(0, step, size - step), back);
                outline(hdc, square(0, step, size - step), t, pen);
            }
            Button::Maximize => outline(hdc, square(0, 0, size), t, pen),
            Button::Close => {
                for i in 0..size - t + 1 {
                    fill(hdc, square(i, i, t), pen);
                    fill(hdc, square(size - t - i, i, t), pen);
                }
            }
        }
        let _ = DeleteObject(HGDIOBJ(back.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
}

/// Everything of the frame but the menu bar: borders, title bar, icon, title, buttons.
/// The caller keeps the client area and the menu bar out of what `hdc` paints on.
fn paint_frame(hdc: HDC, l: &Layout, look: &Look, theme: &Theme) {
    let pal = &theme.palette;
    let whole = RECT {
        left: 0,
        top: 0,
        right: l.size.0,
        bottom: l.size.1,
    };
    fill(hdc, whole, theme.brushes.status_bg);
    if !look.maximized {
        outline(hdc, whole, 1, theme.brushes.splitter);
    }
    // SAFETY: a DC of the caller, whose state is saved and restored around the text; the
    // font is deleted once it is no longer selected.
    unsafe {
        if !look.icon.is_invalid() {
            let side = l.icon.right - l.icon.left;
            let _ = DrawIconEx(
                hdc,
                l.icon.left,
                l.icon.top,
                look.icon,
                side,
                side,
                0,
                None,
                DI_NORMAL,
            );
        }
        if l.title.right > l.title.left && !look.title.is_empty() {
            let saved = SaveDC(hdc);
            let font = caption_font(look.dpi);
            if let Some(f) = font {
                SelectObject(hdc, HGDIOBJ(f.0));
            }
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, if look.active { pal.text } else { pal.text_dim });
            let mut text = look.title.to_vec();
            let mut rc = l.title;
            DrawTextW(
                hdc,
                &mut text,
                &mut rc,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            let _ = RestoreDC(hdc, saved);
            if let Some(f) = font {
                let _ = DeleteObject(HGDIOBJ(f.0));
            }
        }
    }
    for (b, rc) in BUTTONS.iter().zip(l.buttons) {
        paint_button(hdc, *b, rc, look, theme);
    }
}

/// The font of title bars at `dpi`.
fn caption_font(dpi: u32) -> Option<windows::Win32::Graphics::Gdi::HFONT> {
    let mut ncm = NONCLIENTMETRICSW {
        cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    // SAFETY: ncm is a properly sized NONCLIENTMETRICSW with cbSize set.
    unsafe {
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            ncm.cbSize,
            Some(&mut ncm as *mut _ as *mut _),
            0,
            dpi,
        )
        .ok()?;
        let font = CreateFontIndirectW(&ncm.lfCaptionFont);
        (!font.is_invalid()).then_some(font)
    }
}

/// The small icon of `hwnd`: its own, or its class's.
fn window_icon(hwnd: HWND) -> HICON {
    // SAFETY: valid HWND; plain queries.
    unsafe {
        for kind in [ICON_SMALL2, ICON_SMALL] {
            let icon = SendMessageW(hwnd, WM_GETICON, Some(WPARAM(kind as usize)), None).0;
            if icon != 0 {
                return HICON(icon as _);
            }
        }
        for index in [GCLP_HICONSM, GCLP_HICON] {
            let icon = GetClassLongPtrW(hwnd, index);
            if icon != 0 {
                return HICON(icon as _);
            }
        }
    }
    HICON::default()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    All,
    Buttons,
}

/// Paints the frame of `hwnd`, or only its buttons (a button changed its state).
fn paint(hwnd: HWND, st: &State, theme: &Theme, part: Part) {
    let Some(l) = layout(hwnd) else { return };
    let mut title = [0u16; 256];
    // SAFETY: valid HWND; the window DC is released below, and its state is restored
    // before that. The buffer outlives the call.
    unsafe {
        let len = GetWindowTextW(hwnd, &mut title).max(0) as usize;
        let look = Look {
            active: st.active.get(),
            maximized: IsZoomed(hwnd).as_bool(),
            hot: st.hot.get(),
            pressed: st.press.get().filter(|_| st.press_in.get()),
            title: &title[..len],
            icon: window_icon(hwnd),
            dpi: GetDpiForWindow(hwnd),
        };
        let hdc = GetWindowDC(Some(hwnd));
        if hdc.is_invalid() {
            return;
        }
        let saved = SaveDC(hdc);
        if part == Part::Buttons {
            for (b, rc) in BUTTONS.iter().zip(l.buttons) {
                paint_button(hdc, *b, rc, &look, theme);
            }
        } else {
            // The window DC reaches over the client area and the menu bar too.
            let c = l.client;
            ExcludeClipRect(hdc, c.left, c.top, c.right, c.bottom);
            if let Some(m) = l.menu {
                ExcludeClipRect(hdc, m.left, m.top, m.right, m.bottom);
            }
            paint_frame(hdc, &l, &look, theme);
        }
        let _ = RestoreDC(hdc, saved);
        ReleaseDC(Some(hwnd), hdc);
    }
}

/// Lets Windows paint the menu bar of `hwnd` and nothing else of its frame: WM_NCPAINT
/// goes on with a region that is the menu bar only. `update`: the region of the
/// WM_NCPAINT being answered (1: the whole frame).
fn paint_menu_bar(hwnd: HWND, update: WPARAM) {
    let Some(menu) = layout(hwnd).and_then(|l| l.menu) else {
        return;
    };
    let mut window = RECT::default();
    // SAFETY: valid HWND. The region is ours and deleted once Windows has painted with
    // it; `update`, when it is a region, is only read.
    unsafe {
        if GetWindowRect(hwnd, &mut window).is_err() {
            return;
        }
        // Regions of WM_NCPAINT are in screen coordinates.
        let region = CreateRectRgn(
            window.left + menu.left,
            window.top + menu.top,
            window.left + menu.right,
            window.top + menu.bottom,
        );
        if region.is_invalid() {
            return;
        }
        let wanted = update.0 <= 1
            || CombineRgn(
                Some(region),
                Some(region),
                Some(HRGN(update.0 as _)),
                RGN_AND,
            ) != NULLREGION;
        if wanted {
            DefWindowProcW(hwnd, WM_NCPAINT, WPARAM(region.0 as usize), LPARAM(0));
        }
        let _ = DeleteObject(HGDIOBJ(region.0));
    }
}

/// Turns the own title bar of `hwnd` on or off, and repaints its frame: also after the
/// colors changed.
pub fn apply(st: &State, hwnd: HWND, on: bool) {
    let was = st.on.replace(on);
    // SAFETY: valid HWND; the attribute is an i32 of the size passed.
    unsafe {
        if was != on {
            let policy = if on {
                DWMNCRP_DISABLED
            } else {
                DWMNCRP_USEWINDOWSTYLE
            };
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_NCRENDERING_POLICY,
                &policy as *const _ as *const _,
                size_of_val(&policy) as u32,
            );
            st.active.set(GetActiveWindow() == hwnd);
            st.hot.set(None);
            st.press.set(None);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        if was || on {
            let _ = RedrawWindow(
                Some(hwnd),
                None,
                None,
                RDW_FRAME | RDW_INVALIDATE | RDW_NOCHILDREN,
            );
        }
    }
}

/// Window coordinates of the point a mouse message of the client area names.
fn client_point(l: &Layout, lparam: LPARAM) -> POINT {
    POINT {
        x: l.client.left + i32::from(lparam.0 as u16 as i16),
        y: l.client.top + i32::from((lparam.0 >> 16) as u16 as i16),
    }
}

/// `DefWindowProcW` without the title bar Windows would paint on the way (for a new
/// title or icon it paints one at once): the window is not "visible" meanwhile.
fn default_unpainted(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: valid HWND; the style is put back as it was.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let visible = WS_VISIBLE.0 as isize;
        if style & visible != 0 {
            SetWindowLongPtrW(hwnd, GWL_STYLE, style & !visible);
        }
        let r = DefWindowProcW(hwnd, msg, wparam, lparam);
        if style & visible != 0 {
            let now = GetWindowLongPtrW(hwnd, GWL_STYLE);
            SetWindowLongPtrW(hwnd, GWL_STYLE, now | visible);
        }
        r
    }
}

/// Handles what the own title bar of `hwnd` needs of a message. None: the message is
/// not about it (or the title bar is off) and goes on as usual.
pub fn handle(
    st: &State,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    theme: &Theme,
) -> Option<LRESULT> {
    if !st.on.get() {
        return None;
    }
    // SAFETY: plain Win32 calls on a valid window of this thread.
    unsafe {
        match msg {
            WM_NCPAINT => {
                paint_menu_bar(hwnd, wparam);
                paint(hwnd, st, theme, Part::All);
                Some(LRESULT(0))
            }
            WM_NCACTIVATE => {
                st.active.set(wparam.0 != 0);
                // -1: Windows takes note of the change and paints no title bar.
                let r = DefWindowProcW(hwnd, msg, wparam, LPARAM(-1));
                paint_menu_bar(hwnd, WPARAM(1));
                paint(hwnd, st, theme, Part::All);
                Some(r)
            }
            WM_NCUAHDRAWCAPTION | WM_NCUAHDRAWFRAME => Some(LRESULT(0)),
            WM_SETTEXT | WM_SETICON => {
                let r = default_unpainted(hwnd, msg, wparam, lparam);
                paint(hwnd, st, theme, Part::All);
                Some(r)
            }
            WM_NCHITTEST => {
                let r = DefWindowProcW(hwnd, msg, wparam, lparam);
                // Windows has its own idea of where the buttons are.
                let in_bar = matches!(
                    r.0 as u32,
                    HTCAPTION | HTSYSMENU | HTMINBUTTON | HTMAXBUTTON | HTCLOSE | HTHELP
                );
                let mut window = RECT::default();
                if in_bar
                    && let Some(l) = layout(hwnd)
                    && GetWindowRect(hwnd, &mut window).is_ok()
                {
                    let pt = POINT {
                        x: i32::from(lparam.0 as u16 as i16) - window.left,
                        y: i32::from((lparam.0 >> 16) as u16 as i16) - window.top,
                    };
                    return Some(LRESULT(hit(&l, pt) as isize));
                }
                Some(r)
            }
            // Not passed on: Windows would light up buttons of its own.
            WM_NCMOUSEMOVE => {
                let hot = Button::of_hit(wparam.0);
                if st.hot.replace(hot) != hot {
                    paint(hwnd, st, theme, Part::Buttons);
                }
                if !st.tracking.replace(true) {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE | TME_NONCLIENT,
                        hwndTrack: hwnd,
                        ..Default::default()
                    };
                    let _ = TrackMouseEvent(&mut tme);
                }
                Some(LRESULT(0))
            }
            WM_NCMOUSELEAVE => {
                st.tracking.set(false);
                if st.hot.take().is_some() {
                    paint(hwnd, st, theme, Part::Buttons);
                }
                Some(LRESULT(0))
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if Button::of_hit(wparam.0).is_some() => {
                st.press.set(Button::of_hit(wparam.0));
                st.press_in.set(true);
                SetCapture(hwnd);
                paint(hwnd, st, theme, Part::Buttons);
                Some(LRESULT(0))
            }
            WM_NCLBUTTONUP if Button::of_hit(wparam.0).is_some() => Some(LRESULT(0)),
            // The mouse is captured while a button is held: its messages are those of
            // the client area.
            WM_MOUSEMOVE if st.press.get().is_some() => {
                let on_it = pressed_under(st, hwnd, lparam);
                if st.press_in.replace(on_it) != on_it {
                    paint(hwnd, st, theme, Part::Buttons);
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if st.press.get().is_some() => {
                let on_it = pressed_under(st, hwnd, lparam);
                let button = st.press.take();
                st.hot.set(None);
                let _ = ReleaseCapture();
                paint(hwnd, st, theme, Part::Buttons);
                if let (true, Some(b)) = (on_it, button) {
                    let command = match b {
                        Button::Minimize => SC_MINIMIZE,
                        Button::Maximize if IsZoomed(hwnd).as_bool() => SC_RESTORE,
                        Button::Maximize => SC_MAXIMIZE,
                        Button::Close => SC_CLOSE,
                    };
                    // Posted: what the command leads to (a question before closing, a
                    // new size) happens outside of this message.
                    let _ = PostMessageW(
                        Some(hwnd),
                        WM_SYSCOMMAND,
                        WPARAM(command as usize),
                        LPARAM(0),
                    );
                }
                Some(LRESULT(0))
            }
            WM_CAPTURECHANGED => {
                if st.press.take().is_some() {
                    paint(hwnd, st, theme, Part::Buttons);
                }
                None
            }
            _ => None,
        }
    }
}

/// Whether the mouse (a message of the client area) is on the button being held.
fn pressed_under(st: &State, hwnd: HWND, lparam: LPARAM) -> bool {
    let (Some(l), Some(b)) = (layout(hwnd), st.press.get()) else {
        return false;
    };
    let rc = BUTTONS.iter().zip(&l.buttons).find(|(x, _)| **x == b);
    rc.is_some_and(|(_, rc)| contains(rc, client_point(&l, lparam)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, GetDC, GetPixel,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::core::w;

    /// A window 600 wide with borders of 8, a title bar of 23 and a menu bar of 20.
    fn sample(dpi: u32) -> Layout {
        let client = RECT {
            left: 8,
            top: 51,
            right: 592,
            bottom: 392,
        };
        let menu = RECT {
            left: 8,
            top: 31,
            right: 592,
            bottom: 51,
        };
        layout_of((600, 400), client, Some(menu), dpi, 16).unwrap()
    }

    #[test]
    fn the_title_bar_is_between_the_top_border_and_the_menu_bar() {
        let l = sample(96);
        assert_eq!(
            l.caption,
            RECT {
                left: 8,
                top: 8,
                right: 592,
                bottom: 31
            }
        );
        // Without a menu bar it reaches down to the client area.
        let client = l.client;
        let plain = layout_of((600, 400), client, None, 96, 16).unwrap();
        assert_eq!(plain.caption.bottom, client.top);
        // No room for a title bar: nothing to paint.
        let none = RECT { top: 8, ..client };
        assert_eq!(layout_of((600, 400), none, None, 96, 16), None);
    }

    #[test]
    fn the_buttons_are_at_the_right_end_in_their_order() {
        let l = sample(96);
        let [min, max, close] = l.buttons;
        assert_eq!(close.right, l.caption.right);
        assert_eq!((min.right, max.right), (max.left, close.left));
        for b in l.buttons {
            assert_eq!(b.right - b.left, 46);
            assert_eq!((b.top, b.bottom), (l.caption.top, l.caption.bottom));
        }
        assert!(l.icon.left >= l.caption.left && l.icon.right < l.title.left);
        assert!(l.title.right < min.left);
        // A window too narrow for them gives each a quarter of the bar.
        let narrow = layout_of(
            (136, 400),
            RECT {
                left: 8,
                top: 31,
                right: 128,
                bottom: 392,
            },
            None,
            96,
            16,
        )
        .unwrap();
        assert_eq!(narrow.buttons[0].right - narrow.buttons[0].left, 30);
        assert!(narrow.title.right >= narrow.title.left);
    }

    #[test]
    fn a_click_is_on_what_is_painted_there() {
        let l = sample(96);
        let middle = |r: RECT| POINT {
            x: (r.left + r.right) / 2,
            y: (r.top + r.bottom) / 2,
        };
        assert_eq!(hit(&l, middle(l.buttons[0])), HTMINBUTTON);
        assert_eq!(hit(&l, middle(l.buttons[1])), HTMAXBUTTON);
        assert_eq!(hit(&l, middle(l.buttons[2])), HTCLOSE);
        assert_eq!(hit(&l, middle(l.icon)), HTSYSMENU);
        assert_eq!(hit(&l, middle(l.title)), HTCAPTION);
    }

    // ----- a real window ---------------------------------------------------------------

    thread_local! {
        static STATE: State = State::default();
        static COMMANDS: Cell<Option<usize>> = const { Cell::new(None) };
    }

    unsafe extern "system" fn test_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let theme = Theme::new(true, 96);
        if let Some(r) = STATE.with(|st| handle(st, hwnd, msg, wparam, lparam, &theme)) {
            return r;
        }
        if msg == WM_SYSCOMMAND {
            COMMANDS.set(Some(wparam.0));
            return LRESULT(0);
        }
        // SAFETY: plain forwarding.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// A hidden window with a menu bar and its own title bar.
    fn window() -> HWND {
        static CLASS: std::sync::Once = std::sync::Once::new();
        let class = w!("RustCommander.TestCaption");
        // SAFETY: plain window creation on the test's own thread.
        unsafe {
            let hinstance = GetModuleHandleW(None).unwrap().into();
            CLASS.call_once(|| {
                RegisterClassExW(&WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(test_proc),
                    hInstance: hinstance,
                    lpszClassName: class,
                    ..Default::default()
                });
            });
            let menu = CreateMenu().unwrap();
            AppendMenuW(menu, MF_STRING, 1, w!("File")).unwrap();
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                w!("A title"),
                WS_OVERLAPPEDWINDOW,
                100,
                100,
                600,
                400,
                None,
                Some(menu),
                Some(hinstance),
                None,
            )
            .unwrap();
            STATE.with(|st| apply(st, hwnd, true));
            hwnd
        }
    }

    fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
        // SAFETY: plain values.
        unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))).0 }
    }

    fn point(x: i32, y: i32) -> isize {
        ((y << 16) | (x & 0xFFFF)) as isize
    }

    /// The WM_SYSCOMMAND posted to `hwnd`, if any.
    fn posted(hwnd: HWND) -> Option<usize> {
        let mut msg = MSG::default();
        // SAFETY: valid HWND and out MSG.
        unsafe {
            while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
        COMMANDS.take()
    }

    #[test]
    fn a_real_window_keeps_its_frame_and_gets_its_buttons_where_they_are_painted() {
        let hwnd = window();
        let l = layout(hwnd).expect("a window that is not minimized");
        let menu = l.menu.expect("the menu bar");
        // The frame Windows laid out: borders, then title bar, menu bar, client area.
        assert!(l.client.left > 0 && l.caption.top == l.client.left);
        assert_eq!(l.caption.bottom, menu.top);
        assert!(menu.bottom <= l.client.top);
        assert!(l.caption.bottom - l.caption.top >= 16, "{l:?}");

        let screen = |r: RECT| point(100 + (r.left + r.right) / 2, 100 + (r.top + r.bottom) / 2);
        let hit_at = |r: RECT| send(hwnd, WM_NCHITTEST, 0, screen(r)) as u32;
        assert_eq!(hit_at(l.buttons[0]), HTMINBUTTON);
        assert_eq!(hit_at(l.buttons[1]), HTMAXBUTTON);
        assert_eq!(hit_at(l.buttons[2]), HTCLOSE);
        assert_eq!(hit_at(l.icon), HTSYSMENU);
        assert_eq!(hit_at(l.title), HTCAPTION);
        // What is not the title bar stays as Windows has it.
        assert_eq!(hit_at(l.client), HTCLIENT);
        assert_eq!(hit_at(menu), HTMENU);
        // SAFETY: our own window.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn a_button_acts_when_the_mouse_is_let_go_on_it() {
        let hwnd = window();
        let l = layout(hwnd).unwrap();
        // Mouse messages of a captured mouse: relative to the client area.
        let client = |r: RECT| {
            point(
                (r.left + r.right) / 2 - l.client.left,
                (r.top + r.bottom) / 2 - l.client.top,
            )
        };
        let press = |b: Button| {
            send(hwnd, WM_NCLBUTTONDOWN, b.hit() as usize, 0);
        };
        for (b, command) in [
            (Button::Close, SC_CLOSE),
            (Button::Minimize, SC_MINIMIZE),
            (Button::Maximize, SC_MAXIMIZE),
        ] {
            let rc = l.buttons[BUTTONS.iter().position(|x| *x == b).unwrap()];
            press(b);
            send(hwnd, WM_MOUSEMOVE, 1, client(rc));
            send(hwnd, WM_LBUTTONUP, 0, client(rc));
            assert_eq!(posted(hwnd), Some(command as usize), "{b:?}");
        }
        // Dragged off the button before letting go: nothing happens.
        press(Button::Close);
        send(hwnd, WM_MOUSEMOVE, 1, client(l.title));
        send(hwnd, WM_LBUTTONUP, 0, client(l.title));
        assert_eq!(posted(hwnd), None);
        // Let go on another button than the one pressed: nothing either.
        press(Button::Close);
        send(hwnd, WM_LBUTTONUP, 0, client(l.buttons[0]));
        assert_eq!(posted(hwnd), None);
        // A click in the client area is not the title bar's.
        send(hwnd, WM_LBUTTONUP, 0, point(50, 50));
        assert_eq!(posted(hwnd), None);
        // SAFETY: our own window.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    /// Shows a window with its own title bar for a moment and looks at what is on the
    /// screen where it is: that the compositor leaves the frame to the window, and that
    /// of Windows' own painting only the menu bar comes through. Not run with the other
    /// tests, as it needs a desktop and puts a window on it:
    /// `cargo test -p sc-app on_the_screen -- --ignored`. With `RC_CAPTION_SHOT` set to a
    /// path, what was on the screen is saved there as a .bmp.
    #[test]
    #[ignore = "puts a window on the screen"]
    fn on_the_screen_the_frame_is_the_one_painted_here() {
        use windows::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, DIB_RGB_COLORS, GetDIBits, SRCCOPY,
        };
        let hwnd = window();
        let theme = Theme::new(true, 96);
        let bar = theme.palette.status_bg.0;
        let pump = |ms: u64| {
            let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            let mut msg = MSG::default();
            while std::time::Instant::now() < until {
                // SAFETY: valid out MSG.
                unsafe {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        // SAFETY: our own window and plain GDI; everything made here is deleted.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                200,
                200,
                600,
                400,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            pump(700);
            let l = layout(hwnd).unwrap();
            // The mouse on the close button, as Windows would report it. No messages
            // are taken after it: the mouse is not really there, and the "mouse left"
            // that follows would put the light out again.
            send(hwnd, WM_NCMOUSEMOVE, HTCLOSE as usize, 0);
            std::thread::sleep(std::time::Duration::from_millis(300));

            let (w, h) = l.size;
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, w, h);
            let old = SelectObject(dc, HGDIOBJ(bitmap.0));
            BitBlt(dc, 0, 0, w, h, Some(screen), 200, 200, SRCCOPY).unwrap();
            let at = |x: i32, y: i32| GetPixel(dc, x, y).0;
            let menu = l.menu.unwrap();
            let seen = [
                ("left border", at(3, h / 2)),
                ("bottom border", at(w / 2, h - 4)),
                ("top border", at(w / 2, 3)),
                ("title bar", at(l.title.right - 3, l.caption.bottom - 3)),
                (
                    "close button",
                    at(l.buttons[2].left + 2, l.buttons[2].top + 2),
                ),
                (
                    "menu bar",
                    at(menu.right - 20, (menu.top + menu.bottom) / 2),
                ),
            ];
            if let Ok(path) = std::env::var("RC_CAPTION_SHOT") {
                SelectObject(dc, old);
                let mut info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: w,
                        biHeight: h,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = vec![0u8; (w * h * 4) as usize];
                GetDIBits(
                    dc,
                    bitmap,
                    0,
                    h as u32,
                    Some(bits.as_mut_ptr() as *mut _),
                    &mut info,
                    DIB_RGB_COLORS,
                );
                let mut file = Vec::with_capacity(54 + bits.len());
                file.extend_from_slice(b"BM");
                file.extend_from_slice(&(54 + bits.len() as u32).to_le_bytes());
                file.extend_from_slice(&[0; 4]);
                file.extend_from_slice(&54u32.to_le_bytes());
                file.extend_from_slice(&40u32.to_le_bytes());
                file.extend_from_slice(&w.to_le_bytes());
                file.extend_from_slice(&h.to_le_bytes());
                file.extend_from_slice(&1u16.to_le_bytes());
                file.extend_from_slice(&32u16.to_le_bytes());
                file.extend_from_slice(&[0; 24]);
                file.extend_from_slice(&bits);
                std::fs::write(path, file).unwrap();
                SelectObject(dc, HGDIOBJ(bitmap.0));
            }
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
            let _ = DestroyWindow(hwnd);

            let find = |name: &str| seen.iter().find(|(n, _)| *n == name).unwrap().1;
            for part in ["left border", "bottom border", "top border", "title bar"] {
                assert_eq!(find(part), bar, "{part}: {seen:06x?}");
            }
            assert_eq!(find("close button"), CLOSE_HOT.0, "{seen:06x?}");
            // The test's window does not paint its menu bar dark: Windows painted it.
            assert_ne!(find("menu bar"), bar, "{seen:06x?}");
        }
    }

    #[test]
    fn the_frame_is_painted_dark_around_the_menu_bar_and_the_client_area() {
        const MARK: u32 = 0x00FF_00FF;
        let l = sample(96);
        let theme = Theme::new(true, 96);
        let title: Vec<u16> = "A title".encode_utf16().collect();
        let look = Look {
            active: true,
            maximized: false,
            hot: Some(Button::Close),
            pressed: None,
            title: &title,
            icon: HICON::default(),
            dpi: 96,
        };
        // SAFETY: plain GDI on a memory DC; everything made here is deleted.
        unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, l.size.0, l.size.1);
            ReleaseDC(None, screen);
            let old = SelectObject(dc, HGDIOBJ(bitmap.0));
            let mark = CreateSolidBrush(COLORREF(MARK));
            fill(
                dc,
                RECT {
                    left: 0,
                    top: 0,
                    right: l.size.0,
                    bottom: l.size.1,
                },
                mark,
            );
            let saved = SaveDC(dc);
            let (c, m) = (l.client, l.menu.unwrap());
            ExcludeClipRect(dc, c.left, c.top, c.right, c.bottom);
            ExcludeClipRect(dc, m.left, m.top, m.right, m.bottom);
            paint_frame(dc, &l, &look, &theme);
            let _ = RestoreDC(dc, saved);

            let at = |x: i32, y: i32| GetPixel(dc, x, y).0;
            let bar = theme.palette.status_bg.0;
            // Left, right and bottom borders, and the title bar where nothing is on it.
            assert_eq!(at(3, 200), bar);
            assert_eq!(at(596, 200), bar);
            assert_eq!(at(300, 396), bar);
            assert_eq!(at(l.title.right - 2, l.caption.bottom - 2), bar);
            assert_eq!(at(0, 200), theme.palette.splitter.0, "the outline");
            // The menu bar and the client area are not this module's.
            assert_eq!(at(300, 40), MARK);
            assert_eq!(at(300, 200), MARK);
            // The title is there, in the color of text.
            let text = theme.palette.text.0;
            let (t, y) = (l.title, (l.caption.top + l.caption.bottom) / 2);
            assert!(
                (t.left..t.left + 60).any(|x| (y - 6..y + 6).any(|y| at(x, y) != bar)),
                "no title"
            );
            // The button under the mouse is lit, with its sign in the middle; the
            // others are not.
            let [min, max, close] = l.buttons;
            assert_eq!(at(close.left + 2, close.top + 2), CLOSE_HOT.0);
            assert_eq!(
                at(
                    (close.left + close.right) / 2,
                    (close.top + close.bottom) / 2
                ),
                CLOSE_SIGN.0
            );
            assert_eq!(at(min.left + 2, min.top + 2), bar);
            let frame = (max.left + (46 - 10) / 2, max.top + (23 - 10) / 2);
            assert_eq!(
                at(frame.0, frame.1),
                text,
                "the corner of the maximize sign"
            );
            assert_eq!(at(frame.0 + 4, frame.1 + 4), bar, "which is hollow");

            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(mark.0));
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(dc);
        }
    }
}
