//! Own scroll bars for a report-mode list view, for the dark theme on a Windows that
//! cannot paint its scroll bars dark: before Windows 10 1903, or with the undocumented
//! dark mode turned off (`DarkMode::undoc_active`).
//!
//! The list keeps its native bars and lays itself out around them as ever; it is only
//! kept from painting them (its owner swallows WM_NCPAINT: a list without a border has
//! nothing else there). A bar here is a sibling window that lies exactly over a native
//! bar (`cover`), so what Windows still draws there directly is clipped away and the
//! mouse never reaches it. The bar asks the list where it stands and scrolls it with
//! LVM_SCROLL. Only documented calls are used.

use crate::listview;
use crate::util::scale;
use std::cell::Cell;
use std::sync::Once;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, ExcludeClipRect, FillRect, HGDIOBJ,
    InvalidateRect, MapWindowPoints, PAINTSTRUCT, ScreenToClient, SelectClipRgn,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    HDM_GETITEMCOUNT, HDM_GETITEMRECT, LVM_GETCOUNTPERPAGE, LVM_GETITEMCOUNT, LVM_SCROLL,
    WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w};

const CLASS: PCWSTR = w!("RustCommander.ListScroll");
/// Shortest thumb and the space beside it, at 96 DPI.
const MIN_THUMB: i32 = 24;
const THUMB_INSET: i32 = 3;
/// While the button is held on the track: pages go on after the first delay.
const TIMER_PAGE: usize = 1;
const PAGE_FIRST_MS: u32 = 350;
const PAGE_NEXT_MS: u32 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Colors {
    pub track: COLORREF,
    pub thumb: COLORREF,
    pub thumb_hot: COLORREF,
    pub thumb_pressed: COLORREF,
}

/// Where a list stands in one direction: `range` units in all (rows, or pixels of the
/// columns), `page` of them visible, the first visible one at `pos`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Info {
    pub range: i32,
    pub page: i32,
    pub pos: i32,
}

impl Info {
    /// Whether there is anything to scroll to: a bar is wanted.
    pub fn scrollable(&self) -> bool {
        self.page > 0 && self.range > self.page
    }

    fn max_pos(&self) -> i32 {
        (self.range - self.page).max(0)
    }
}

/// Start and length of the thumb on a track `track` pixels long. None: nothing to scroll.
fn thumb(info: Info, track: i32, min_len: i32) -> Option<(i32, i32)> {
    if !info.scrollable() || track <= 0 {
        return None;
    }
    let len = (i64::from(track) * i64::from(info.page) / i64::from(info.range)) as i32;
    let len = len.max(min_len).min(track);
    let room = i64::from(track - len);
    let max = i64::from(info.max_pos());
    let pos = i64::from(info.pos).clamp(0, max);
    Some(((room * pos / max.max(1)) as i32, len))
}

/// The position a thumb of `len` pixels dragged to `start` stands for.
fn pos_at(info: Info, track: i32, len: i32, start: i32) -> i32 {
    let room = i64::from(track - len);
    if room <= 0 {
        return 0;
    }
    let start = i64::from(start).clamp(0, room);
    ((start * i64::from(info.max_pos()) + room / 2) / room) as i32
}

fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: callers pass plain values or pointers to locals that outlive this call.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))).0 }
}

/// Where `list` stands: rows for the vertical direction, pixels for the horizontal one.
/// Asked of the list and its header, not of the hidden native bars.
pub fn info(list: HWND, vertical: bool) -> Info {
    if vertical {
        return Info {
            range: send(list, LVM_GETITEMCOUNT, 0, 0).max(0) as i32,
            page: send(list, LVM_GETCOUNTPERPAGE, 0, 0).max(0) as i32,
            pos: listview::top_index(list) as i32,
        };
    }
    let hdr = listview::header(list);
    let mut client = RECT::default();
    let mut origin = RECT::default();
    // SAFETY: valid HWNDs and out pointers.
    unsafe {
        let _ = GetClientRect(list, &mut client);
        let _ = GetWindowRect(hdr, &mut origin);
    }
    // The header is as wide as the columns and moves left as the list scrolls right.
    let mut at = POINT {
        x: origin.left,
        y: origin.top,
    };
    // SAFETY: valid HWND and POINT.
    let _ = unsafe { ScreenToClient(list, &mut at) };
    let count = send(hdr, HDM_GETITEMCOUNT, 0, 0).max(0) as usize;
    let range = (0..count)
        .filter_map(|i| {
            let mut rc = RECT::default();
            (send(hdr, HDM_GETITEMRECT, i, &mut rc as *mut _ as isize) != 0).then_some(rc.right)
        })
        .max()
        .unwrap_or(0);
    Info {
        range,
        page: client.right - client.left,
        pos: (-at.x).max(0),
    }
}

/// `SCROLLBARINFO::rgstate[0]` of a bar that does not show.
const STATE_INVISIBLE: u32 = 0x8000;

/// Where the native bar of `list` shows, in client coordinates of `parent`.
fn native_rect(list: HWND, parent: HWND, vertical: bool) -> Option<RECT> {
    let mut sbi = SCROLLBARINFO {
        cbSize: size_of::<SCROLLBARINFO>() as u32,
        ..Default::default()
    };
    let which = if vertical {
        OBJID_VSCROLL
    } else {
        OBJID_HSCROLL
    };
    // SAFETY: valid HWND; `sbi` has its size set.
    unsafe { GetScrollBarInfo(list, which, &mut sbi) }.ok()?;
    let rc = sbi.rcScrollBar;
    if sbi.rgstate[0] & STATE_INVISIBLE != 0 || rc.right <= rc.left || rc.bottom <= rc.top {
        return None;
    }
    let mut corners = [
        POINT {
            x: rc.left,
            y: rc.top,
        },
        POINT {
            x: rc.right,
            y: rc.bottom,
        },
    ];
    // SAFETY: valid HWND; the points are locals. From screen coordinates.
    unsafe { MapWindowPoints(None, Some(parent), &mut corners) };
    Some(RECT {
        left: corners[0].x,
        top: corners[0].y,
        right: corners[1].x,
        bottom: corners[1].y,
    })
}

/// Puts the two bars of a list (as `create` made them) over its native bars, wherever
/// those show now, and repaints a bar whose list stands elsewhere than when it was last
/// painted. With `on` false, or while the list is hidden, the bars are hidden.
///
/// To call whenever the native bars may have come, gone or moved: after the list was
/// moved or sized (WM_WINDOWPOSCHANGED, which also follows a bar's coming or going) and
/// after it painted.
pub fn cover(vbar: HWND, hbar: HWND, on: bool) {
    let (Some(v), Some(h)) = (state(vbar), state(hbar)) else {
        return;
    };
    let list = v.list;
    // SAFETY: valid HWNDs.
    let (parent, style) = unsafe {
        (
            GetParent(vbar).unwrap_or_default(),
            GetWindowLongPtrW(list, GWL_STYLE),
        )
    };
    // The list's own flag: its parent may not be on screen yet.
    let on = on && style & WS_VISIBLE.0 as isize != 0;
    let vrc = on.then(|| native_rect(list, parent, true)).flatten();
    let mut hrc = on.then(|| native_rect(list, parent, false)).flatten();
    // Where both show, the corner between them belongs to no bar: the horizontal one
    // takes it.
    let mut corner = 0;
    if let (Some(vrc), Some(hrc)) = (&vrc, &mut hrc) {
        corner = (vrc.right - hrc.right).max(0);
        hrc.right += corner;
    }
    place(vbar, v, vrc, 0);
    place(hbar, h, hrc, corner);
}

/// Shows `bar` at `rc` (client coordinates of its parent), above its siblings, or hides
/// it. `corner`: pixels at its far end that are not track.
fn place(bar: HWND, st: &State, rc: Option<RECT>, corner: i32) {
    if st.placed.get() == rc && st.corner.get() == corner {
        if rc.is_some() && st.shown.get() != info(st.list, st.vertical) {
            invalidate(bar);
        }
        return;
    }
    st.placed.set(rc);
    st.corner.set(corner);
    // SAFETY: valid child HWND.
    unsafe {
        match rc {
            Some(r) => {
                let _ = SetWindowPos(
                    bar,
                    Some(HWND_TOP),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                invalidate(bar);
            }
            None => {
                let _ = ShowWindow(bar, SW_HIDE);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Press {
    /// The thumb is dragged: where in the thumb it was taken.
    Thumb { grab: i32 },
    /// The track is held: pages towards the mouse.
    Page { forward: bool },
}

struct State {
    list: HWND,
    vertical: bool,
    colors: Cell<Colors>,
    /// Pixels at the far end that are not track: the corner both bars meet in.
    corner: Cell<i32>,
    /// Where the bar was last put (client coordinates of its parent); None: hidden.
    placed: Cell<Option<RECT>>,
    hot: Cell<bool>,
    press: Cell<Option<Press>>,
    /// What was last painted (`cover` repaints only for a change).
    shown: Cell<Info>,
    /// Last mouse position along the bar, for the paging timer.
    mouse: Cell<i32>,
}

impl State {
    /// Track length and the thumb on it.
    fn geometry(&self, hwnd: HWND) -> (i32, Option<(i32, i32)>) {
        let mut rc = RECT::default();
        // SAFETY: valid HWND and out RECT.
        unsafe {
            let _ = GetClientRect(hwnd, &mut rc);
        }
        let long = if self.vertical { rc.bottom } else { rc.right };
        let track = (long - self.corner.get()).max(0);
        // SAFETY: valid HWND.
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let info = info(self.list, self.vertical);
        (track, thumb(info, track, scale(MIN_THUMB, dpi)))
    }

    fn along(&self, lparam: LPARAM) -> i32 {
        let x = i32::from(lparam.0 as u16 as i16);
        let y = i32::from((lparam.0 >> 16) as u16 as i16);
        if self.vertical { y } else { x }
    }

    fn scroll_to(&self, pos: i32) {
        let now = info(self.list, self.vertical);
        let pos = pos.clamp(0, now.max_pos());
        if pos == now.pos {
            return;
        }
        // What the list's owner does before the rows move under a native bar (the main
        // window closes its rename box) it does for this message, which scrolls nothing.
        let msg = if self.vertical {
            WM_VSCROLL
        } else {
            WM_HSCROLL
        };
        send(self.list, msg, SB_ENDSCROLL.0 as usize, 0);
        if self.vertical {
            listview::scroll_to_top(self.list, pos as usize);
        } else {
            send(self.list, LVM_SCROLL, (pos - now.pos) as isize as usize, 0);
        }
    }

    /// One page towards the mouse; false once the thumb is under it.
    fn page(&self, hwnd: HWND, forward: bool) -> bool {
        let (_, Some((start, len))) = self.geometry(hwnd) else {
            return false;
        };
        let at = self.mouse.get();
        if (forward && at < start + len) || (!forward && at >= start) {
            return false;
        }
        let now = info(self.list, self.vertical);
        // A row (or a tenth of the width) of the last page stays in view.
        let step = if self.vertical {
            (now.page - 1).max(1)
        } else {
            (now.page - now.page / 10).max(1)
        };
        self.scroll_to(now.pos + if forward { step } else { -step });
        true
    }

    fn paint(&self, hwnd: HWND) {
        let mut ps = PAINTSTRUCT::default();
        let colors = self.colors.get();
        let (_, thumb) = self.geometry(hwnd);
        // SAFETY: BeginPaint/EndPaint pair on our own window; the brushes are deleted
        // before returning and are never selected into the DC.
        unsafe {
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let dpi = GetDpiForWindow(hwnd);
            let inset = scale(THUMB_INSET, dpi);
            let thumb_rc = thumb.map(|(start, len)| {
                if self.vertical {
                    RECT {
                        left: rc.left + inset,
                        top: start,
                        right: rc.right - inset,
                        bottom: start + len,
                    }
                } else {
                    RECT {
                        left: start,
                        top: rc.top + inset,
                        right: start + len,
                        bottom: rc.bottom - inset,
                    }
                }
            });
            // The track around the thumb, then the thumb: no pixel is painted twice.
            if let Some(t) = &thumb_rc {
                ExcludeClipRect(hdc, t.left, t.top, t.right, t.bottom);
            }
            let brush = CreateSolidBrush(colors.track);
            FillRect(hdc, &rc, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            if let Some(t) = &thumb_rc {
                SelectClipRgn(hdc, None);
                let color = match (self.press.get(), self.hot.get()) {
                    (Some(Press::Thumb { .. }), _) => colors.thumb_pressed,
                    (_, true) => colors.thumb_hot,
                    _ => colors.thumb,
                };
                let brush = CreateSolidBrush(color);
                FillRect(hdc, t, brush);
                let _ = DeleteObject(HGDIOBJ(brush.0));
            }
            let _ = EndPaint(hwnd, &ps);
        }
        self.shown.set(info(self.list, self.vertical));
    }
}

fn invalidate(hwnd: HWND) {
    // SAFETY: valid HWND. No erase: WM_PAINT covers the whole bar.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn state<'a>(hwnd: HWND) -> Option<&'a State> {
    // SAFETY: the pointer is set in WM_NCCREATE from a leaked Box and cleared in
    // WM_NCDESTROY, where the Box is taken back. Only shared references are made; all
    // calls happen on the UI thread.
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State).as_ref() }
}

fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: plain class registration with a static name and our window procedure.
        unsafe {
            let hinstance = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
    });
}

/// Creates a hidden bar for `list`, a child of `parent` as the list is (and made after
/// it: above it, so that a list with WS_CLIPSIBLINGS cannot paint where the bar is).
pub fn create(parent: HWND, hinstance: HINSTANCE, list: HWND, vertical: bool) -> Result<HWND> {
    register();
    let state = Box::new(State {
        list,
        vertical,
        colors: Cell::new(Colors::default()),
        corner: Cell::new(0),
        placed: Cell::new(None),
        hot: Cell::new(false),
        press: Cell::new(None),
        shown: Cell::new(Info::default()),
        mouse: Cell::new(0),
    });
    let ptr = Box::into_raw(state);
    // SAFETY: parent is a valid window of this thread; the class was registered above.
    // The state pointer is taken over in WM_NCCREATE.
    let created = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            PCWSTR::null(),
            WS_CHILD | WS_CLIPSIBLINGS,
            0,
            0,
            0,
            0,
            Some(parent),
            None,
            Some(hinstance),
            Some(ptr as *const _),
        )
    };
    let taken = TAKEN.with(|t| t.replace(false));
    if created.is_err() && !taken {
        // SAFETY: creation failed before WM_NCCREATE stored the pointer, so nothing else
        // owns it. (Once stored, WM_NCDESTROY frees it, also for a failed creation.)
        drop(unsafe { Box::from_raw(ptr) });
    }
    created
}

thread_local! {
    /// WM_NCCREATE took the state of the window being created.
    static TAKEN: Cell<bool> = const { Cell::new(false) };
}

pub fn set_colors(bar: HWND, colors: Colors) {
    if let Some(st) = state(bar) {
        st.colors.set(colors);
        invalidate(bar);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows.
    crate::crash::guard(LRESULT(0), || unsafe { handle(hwnd, msg, wparam, lparam) })
}

unsafe fn handle(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: plain Win32 calls on our own window, on the UI thread; lparam is what the
    // message documents (a CREATESTRUCTW for WM_NCCREATE).
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            TAKEN.with(|t| t.set(true));
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        if msg == WM_NCDESTROY {
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut State;
            if !ptr.is_null() {
                drop(Box::from_raw(ptr));
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let Some(st) = state(hwnd) else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                st.paint(hwnd);
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let at = st.along(lparam);
                st.mouse.set(at);
                let (_, Some((start, len))) = st.geometry(hwnd) else {
                    return LRESULT(0);
                };
                SetCapture(hwnd);
                if (start..start + len).contains(&at) {
                    st.press.set(Some(Press::Thumb { grab: at - start }));
                } else {
                    let forward = at >= start + len;
                    st.press.set(Some(Press::Page { forward }));
                    st.page(hwnd, forward);
                    SetTimer(Some(hwnd), TIMER_PAGE, PAGE_FIRST_MS, None);
                }
                invalidate(hwnd);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let at = st.along(lparam);
                st.mouse.set(at);
                if let Some(Press::Thumb { grab }) = st.press.get() {
                    if let (track, Some((_, len))) = st.geometry(hwnd) {
                        let now = info(st.list, st.vertical);
                        st.scroll_to(pos_at(now, track, len, at - grab));
                        invalidate(hwnd);
                    }
                } else if !st.hot.get() {
                    st.hot.set(true);
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        ..Default::default()
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    invalidate(hwnd);
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                st.hot.set(false);
                invalidate(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_PAGE => {
                match st.press.get() {
                    Some(Press::Page { forward }) if st.page(hwnd, forward) => {
                        SetTimer(Some(hwnd), TIMER_PAGE, PAGE_NEXT_MS, None);
                    }
                    _ => {
                        let _ = KillTimer(Some(hwnd), TIMER_PAGE);
                    }
                }
                LRESULT(0)
            }
            // The button went up, or the capture went elsewhere (which releasing it here
            // also reports: the press is over by then).
            WM_LBUTTONUP | WM_CAPTURECHANGED => {
                if st.press.take().is_some() {
                    let _ = KillTimer(Some(hwnd), TIMER_PAGE);
                    if msg == WM_LBUTTONUP {
                        let _ = ReleaseCapture();
                    }
                    invalidate(hwnd);
                }
                LRESULT(0)
            }
            // The wheel over a bar turns its list.
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                SendMessageW(st.list, msg, Some(wparam), Some(lparam))
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(range: i32, page: i32, pos: i32) -> Info {
        Info { range, page, pos }
    }

    #[test]
    fn a_list_that_fits_has_no_thumb() {
        assert!(!rows(10, 10, 0).scrollable());
        assert!(!rows(0, 20, 0).scrollable());
        assert!(!rows(10, 0, 0).scrollable(), "a list too low for a row");
        assert_eq!(thumb(rows(10, 20, 0), 200, 24), None);
        assert_eq!(thumb(rows(30, 20, 0), 0, 24), None, "no track");
    }

    #[test]
    fn the_thumb_is_the_visible_share_of_the_track() {
        assert_eq!(thumb(rows(100, 25, 0), 200, 24), Some((0, 50)));
        assert_eq!(
            thumb(rows(100, 25, 75), 200, 24),
            Some((150, 50)),
            "at the end"
        );
        assert_eq!(thumb(rows(100, 25, 30), 200, 24), Some((60, 50)));
        // A position past the end (a list just made shorter) stays on the track.
        assert_eq!(thumb(rows(100, 25, 90), 200, 24), Some((150, 50)));
    }

    #[test]
    fn a_long_list_keeps_a_thumb_to_take_hold_of() {
        assert_eq!(thumb(rows(100_000, 30, 0), 300, 24), Some((0, 24)));
        assert_eq!(
            thumb(rows(100_000, 30, 99_970), 300, 24),
            Some((276, 24)),
            "reaches the end"
        );
        // A track shorter than the shortest thumb is all thumb.
        assert_eq!(thumb(rows(100, 25, 0), 10, 24), Some((0, 10)));
    }

    #[test]
    fn a_dragged_thumb_reaches_both_ends() {
        let info = rows(100, 25, 0);
        let (_, len) = thumb(info, 200, 24).unwrap();
        assert_eq!(pos_at(info, 200, len, 0), 0);
        assert_eq!(pos_at(info, 200, len, 150), 75);
        assert_eq!(pos_at(info, 200, len, -40), 0, "dragged past the start");
        assert_eq!(pos_at(info, 200, len, 900), 75, "dragged past the end");
        assert_eq!(pos_at(info, 200, len, 60), 30);
        assert_eq!(pos_at(info, 10, 10, 0), 0, "no room to drag in");
    }

    /// A hidden window with a list in it at (10, 20), and the list's two bars.
    struct Fixture {
        parent: HWND,
        list: HWND,
        v: HWND,
        h: HWND,
        _theme: crate::theme::Theme,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            // SAFETY: our own window; its children go with it.
            unsafe {
                let _ = DestroyWindow(self.parent);
            }
        }
    }

    /// The columns of a panel are 408 pixels wide in all at 96 DPI.
    fn fixture(width: i32, height: i32, rows: usize) -> Fixture {
        use windows::Win32::UI::Controls::{
            ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx,
        };
        // SAFETY: plain window creation on the test's own thread.
        unsafe {
            let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            let _ = InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            });
            let parent = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                800,
                600,
                None,
                None,
                Some(hinstance),
                None,
            )
            .unwrap();
            let theme = crate::theme::Theme::new(true, 96);
            let list = listview::create(parent, 1, hinstance, &theme).unwrap();
            let _ = MoveWindow(list, 10, 20, width, height, false);
            listview::set_count(list, rows, false);
            let v = create(parent, hinstance, list, true).unwrap();
            let h = create(parent, hinstance, list, false).unwrap();
            Fixture {
                parent,
                list,
                v,
                h,
                _theme: theme,
            }
        }
    }

    fn placed(bar: HWND) -> Option<RECT> {
        let at = state(bar).unwrap().placed.get();
        // SAFETY: valid HWND.
        let shown = unsafe { GetWindowLongPtrW(bar, GWL_STYLE) } & WS_VISIBLE.0 as isize != 0;
        assert_eq!(
            at.is_some(),
            shown,
            "shown where it was put, hidden otherwise"
        );
        at
    }

    fn mouse(bar: HWND, msg: u32, x: i32, y: i32) {
        send(bar, msg, 1, ((y << 16) | (x & 0xFFFF)) as isize);
    }

    #[test]
    fn a_bar_lies_exactly_over_the_native_one() {
        let f = fixture(500, 200, 1000);
        cover(f.v, f.h, true);
        let v = placed(f.v).expect("a thousand rows need a vertical bar");
        // The right edge of the list, from its top to its bottom.
        assert_eq!((v.right, v.top, v.bottom), (510, 20, 220));
        assert!(v.left < v.right && v.right - v.left < 60, "{v:?}");
        assert_eq!(placed(f.h), None, "the columns fit");
        // The list still has its own bar under it: it lays itself out as ever.
        let mut client = RECT::default();
        // SAFETY: valid HWND and out RECT.
        unsafe { GetClientRect(f.list, &mut client) }.unwrap();
        assert_eq!(client.right, v.left - 10);
    }

    #[test]
    fn a_list_that_fits_has_no_bars() {
        let f = fixture(500, 200, 3);
        cover(f.v, f.h, true);
        assert_eq!((placed(f.v), placed(f.h)), (None, None));
    }

    #[test]
    fn the_horizontal_bar_takes_the_corner() {
        let f = fixture(300, 200, 1000);
        cover(f.v, f.h, true);
        let v = placed(f.v).expect("vertical");
        let h = placed(f.h).expect("the columns are wider than the list");
        assert_eq!((h.left, h.bottom), (10, 220));
        assert_eq!(h.right, v.right, "under the vertical bar too");
        assert_eq!(v.bottom, h.top);
        assert_eq!(state(f.h).unwrap().corner.get(), v.right - v.left);
    }

    #[test]
    fn the_bars_go_with_the_list_and_where_they_are_not_in_use() {
        let f = fixture(300, 200, 1000);
        cover(f.v, f.h, true);
        assert!(placed(f.v).is_some() && placed(f.h).is_some());
        cover(f.v, f.h, false);
        assert_eq!((placed(f.v), placed(f.h)), (None, None), "not in use");
        cover(f.v, f.h, true);
        assert!(placed(f.v).is_some() && placed(f.h).is_some());
        // SAFETY: valid HWND.
        let _ = unsafe { ShowWindow(f.list, SW_HIDE) };
        cover(f.v, f.h, true);
        assert_eq!((placed(f.v), placed(f.h)), (None, None), "a hidden list");
    }

    #[test]
    fn a_bar_follows_its_list_when_that_gets_shorter() {
        let f = fixture(500, 200, 1000);
        cover(f.v, f.h, true);
        assert!(placed(f.v).is_some());
        listview::set_count(f.list, 2, false);
        cover(f.v, f.h, true);
        assert_eq!(placed(f.v), None);
    }

    #[test]
    fn dragging_the_thumbs_scrolls_the_list() {
        let f = fixture(300, 200, 1000);
        cover(f.v, f.h, true);
        let rows = info(f.list, true);
        assert_eq!((rows.range, rows.pos), (1000, 0));
        assert!(rows.page > 0 && rows.page < 20, "{rows:?}");
        // The vertical thumb, taken at its top and dragged far past the end.
        mouse(f.v, WM_LBUTTONDOWN, 5, 3);
        mouse(f.v, WM_MOUSEMOVE, 5, 5000);
        mouse(f.v, WM_LBUTTONUP, 5, 5000);
        assert_eq!(info(f.list, true).pos, 1000 - rows.page, "the last page");
        // The thumb is at the end of its track, which ends where the other bar starts.
        let end = placed(f.v).unwrap();
        let grab = end.bottom - end.top - 4;
        mouse(f.v, WM_LBUTTONDOWN, 5, grab);
        mouse(f.v, WM_MOUSEMOVE, 5, -5000);
        mouse(f.v, WM_LBUTTONUP, 5, -5000);
        assert_eq!(info(f.list, true).pos, 0, "and back");

        let columns = info(f.list, false);
        assert_eq!((columns.range, columns.pos), (408, 0));
        assert!(columns.scrollable(), "{columns:?}");
        mouse(f.h, WM_LBUTTONDOWN, 3, 5);
        mouse(f.h, WM_MOUSEMOVE, 5000, 5);
        mouse(f.h, WM_LBUTTONUP, 5000, 5);
        let end = info(f.list, false);
        assert_eq!(
            end.pos,
            columns.range - columns.page,
            "the last column in view"
        );
    }

    #[test]
    fn a_click_on_the_track_turns_a_page() {
        let f = fixture(500, 200, 1000);
        cover(f.v, f.h, true);
        let page = info(f.list, true).page;
        mouse(f.v, WM_LBUTTONDOWN, 5, 190);
        mouse(f.v, WM_LBUTTONUP, 5, 190);
        assert_eq!(info(f.list, true).pos, page - 1, "a row of the page stays");
        mouse(f.v, WM_LBUTTONDOWN, 5, 0);
        mouse(f.v, WM_LBUTTONUP, 5, 0);
        assert_eq!(info(f.list, true).pos, 0);
    }

    #[test]
    fn where_the_thumb_is_dragged_to_is_where_it_is_shown() {
        let info = rows(1000, 40, 0);
        let (_, len) = thumb(info, 400, 24).unwrap();
        for pos in [0, 1, 17, 480, 959, 960] {
            let (start, _) = thumb(Info { pos, ..info }, 400, 24).unwrap();
            let back = pos_at(info, 400, len, start);
            assert!((back - pos).abs() <= 2, "{pos} -> {start} -> {back}");
        }
    }
}
