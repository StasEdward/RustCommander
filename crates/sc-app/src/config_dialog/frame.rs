//! The frame of the configuration window: the li~~ of sections on the left, the title strip
//! and the page of the chosen section on the right, OK / Cancel / Apply below. The pages are
//! child dialogs (`pages`); the frame shows one, asks all of them for their values and never
//! looks at their controls.

use super::pages::{Kind, PAGE_SIZE, PAGES, toggle};
use super::{Applied, SECTIONS, Section, Values};
use crate::copy_dialog::theme_control;
use crate::darkmode::DarkMode;
use crate::dialog::{
    BUTTON, DialogColors, LISTBOX, STATIC, TemplateItem, child_template, item_hwnd, set_item_text,
    template,
};
use crate::util::scale;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteObject, DrawTextW, FillRect, HBRUSH, HDC, HGDIOBJ, MapWindowPoints, RDW_ALLCHILDREN,
    RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow, SetBkColor, SetBkMode, SetTextColor,
    TRANSPARENT,
};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_SELECTED, SetWindowTheme};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

const ID_LIST: i32 = 700;
const ID_TITLE: i32 = 701;
/// An invisible static that marks where the pages go.
const ID_AREA: i32 = 702;
const ID_APPLY: i32 = 703;

/// Height of a row of the list, in 96-DPI pixels.
const ROW_HEIGHT: i32 = 18;
/// Where the text of a row starts, and how much further for each level, in 96-DPI pixels.
const ROW_LEFT: i32 = 4;
const ROW_INDENT: i32 = 12;

/// Static styles: the text in the middle, across and down.
const SS_CENTER: u32 = 0x0001;
const SS_CENTERIMAGE: u32 = 0x0200;

/// A page to the frame: something on it may have changed.
const WM_CHANGED: u32 = WM_APP + 1;

struct State<'a> {
    dark: &'a DarkMode,
    colors: DialogColors,
    bg_brush: HBRUSH,
    edit_brush: HBRUSH,
    applied: Applied,
    /// The values the pages were last loaded with, and in it what the user has changed
    /// since of those that are on no control (see [`draft`]).
    draft: Values,
    /// Tells the main window to apply values; gives back the colours to show in from then on.
    apply: *mut (dyn FnMut(&Values) -> DialogColors + 'a),
    /// The pages' windows, in the order of `PAGES`.
    pages: [HWND; PAGES.len()],
    /// The row of the list that is chosen.
    section: Section,
    /// The controls are being filled in by us, not changed by the user.
    filling: bool,
}

/// The modal window. `apply` is called for Apply, and for OK when something differs from
/// what is applied; it returns the colours to show in from then on. Returns the section the
/// window was closed on.
pub fn show(
    owner: HWND,
    dark: &DarkMode,
    colors: DialogColors,
    values: Values,
    start: Section,
    apply: &mut dyn FnMut(&Values) -> DialogColors,
) -> Section {
    let mut state = State {
        dark,
        colors,
        bg_brush: brush(colors.bg),
        edit_brush: brush(colors.edit_bg),
        draft: values.clone(),
        applied: Applied(values),
        apply,
        pages: [HWND::default(); PAGES.len()],
        section: start,
        filling: true,
    };
    let template = frame_template();
    // SAFETY: the template is a valid DWORD-aligned DLGTEMPLATE; `state` outlives the modal
    // loop, which runs on this thread only. The brushes are the state's last ones: a theme
    // change replaces them.
    unsafe {
        DialogBoxIndirectParamW(
            None,
            template.as_ptr() as *const DLGTEMPLATE,
            Some(owner),
            Some(frame_proc),
            LPARAM(&raw mut state as isize),
        );
        for b in [state.bg_brush, state.edit_brush] {
            let _ = DeleteObject(HGDIOBJ(b.0));
        }
    }
    state.section
}

fn brush(color: windows::Win32::Foundation::COLORREF) -> HBRUSH {
    // SAFETY: no preconditions; the caller deletes the brush.
    unsafe { CreateSolidBrush(color) }
}

fn frame_template() -> Vec<u32> {
    let tab = WS_TABSTOP.0;
    let list = (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_HASSTRINGS | LBS_OWNERDRAWFIXED) as u32
        | WS_BORDER.0
        | tab;
    let title = SS_CENTER | SS_CENTERIMAGE | WS_BORDER.0;
    let (page_w, page_h) = PAGE_SIZE;
    let items: [TemplateItem; 6] = [
        (list, [7, 7, 90, 170], ID_LIST, LISTBOX),
        (title, [103, 7, page_w, 12], ID_TITLE, STATIC),
        (0, [103, 23, page_w, page_h], ID_AREA, STATIC),
        (
            BS_DEFPUSHBUTTON as u32 | tab,
            [209, 184, 50, 14],
            IDOK.0,
            BUTTON,
        ),
        (tab, [263, 184, 50, 14], IDCANCEL.0, BUTTON),
        (tab, [317, 184, 50, 14], ID_APPLY, BUTTON),
    ];
    template("Configuration", (380, 205), &items)
}

fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: plain values, or pointers to locals that outlive the call.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))).0 }
}

/// Runs `f` on the state of the frame. `f` makes no calls that send the dialog messages or
/// run the apply callback: no reference to the state is alive across those.
fn with<'a, R>(frame: HWND, f: impl FnOnce(&mut State<'a>) -> R) -> R {
    // SAFETY: the pointer set in WM_INITDIALOG, to the State on the stack of `show`, which
    // lives for the whole modal loop (so what `f` gives back out of it does too); callers
    // have checked that it is set. No other reference exists while `f` runs.
    unsafe { f(&mut *(GetWindowLongPtrW(frame, GWLP_USERDATA) as *mut State<'a>)) }
}

/// The frame of a page.
fn frame_of(page: HWND) -> HWND {
    // SAFETY: valid HWND of a page, a child of the frame.
    unsafe { GetParent(page) }.unwrap_or_default()
}

/// Values that are on no control: a page reads and changes them here in its `init`, `load`,
/// `store` and `message`. `f` makes no calls that send messages.
pub(super) fn draft<R>(page: HWND, f: impl FnOnce(&mut Values) -> R) -> R {
    with(frame_of(page), |st| f(&mut st.draft))
}

/// The colours the window is shown in now.
pub(super) fn colors(page: HWND) -> DialogColors {
    with(frame_of(page), |st| st.colors)
}

fn has_state(frame: HWND) -> bool {
    // SAFETY: valid HWND, or none: then there is no state.
    unsafe { GetWindowLongPtrW(frame, GWLP_USERDATA) != 0 }
}

unsafe extern "system" fn frame_proc(dlg: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows, which would end the process (see `crash`).
    crate::crash::guard(0, || unsafe {
        frame_proc_unguarded(dlg, msg, wparam, lparam)
    })
}

/// The body of `frame_proc`, run under its panic guard.
unsafe fn frame_proc_unguarded(dlg: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        // SAFETY: valid HWND; lparam is the State pointer `show` passed.
        unsafe { SetWindowLongPtrW(dlg, GWLP_USERDATA, lparam.0) };
        crate::util::center_on_owner(dlg);
        init(dlg);
        return 0; // focus set ourselves
    }
    if !has_state(dlg) {
        return 0;
    }
    match msg {
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT
        | WM_CTLCOLORLISTBOX => color_reply(dlg, msg, wparam),
        WM_DRAWITEM if wparam.0 == ID_LIST as usize => {
            // SAFETY: for WM_DRAWITEM lparam points to a DRAWITEMSTRUCT for this call.
            draw_row(dlg, unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) });
            1
        }
        WM_CHANGED => {
            refresh_apply(dlg);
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

unsafe extern "system" fn page_proc(page: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    // SAFETY: as in `frame_proc`.
    crate::crash::guard(0, || unsafe {
        page_proc_unguarded(page, msg, wparam, lparam)
    })
}

/// The body of `page_proc`, the one procedure of all pages, run under its panic guard.
unsafe fn page_proc_unguarded(page: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        // The place of the page in `PAGES`, plus one: zero is "not set yet".
        // SAFETY: valid HWND; lparam is the index `init` passed.
        unsafe { SetWindowLongPtrW(page, GWLP_USERDATA, lparam.0 + 1) };
        return 0; // the focus stays where the frame put it
    }
    // SAFETY: valid HWND.
    let at = unsafe { GetWindowLongPtrW(page, GWLP_USERDATA) };
    let frame = frame_of(page);
    let Some(entry) = usize::try_from(at - 1).ok().and_then(|at| PAGES.get(at)) else {
        return 0;
    };
    if !has_state(frame) {
        return 0;
    }
    if let Some(answer) = entry.message.and_then(|f| f(page, msg, wparam, lparam)) {
        if msg == WM_COMMAND {
            // SAFETY: valid HWND.
            unsafe { SendMessageW(frame, WM_CHANGED, None, None) };
        }
        return answer;
    }
    match msg {
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT
        | WM_CTLCOLORLISTBOX => color_reply(frame, msg, wparam),
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            if id == IDOK.0 || id == IDCANCEL.0 {
                // Enter or Esc that reached the page: they are the frame's.
                // SAFETY: valid HWND; the message goes on as it came.
                unsafe { SendMessageW(frame, msg, Some(wparam), Some(lparam)) };
                return 1;
            }
            // A click on the text of a check box is a click on the box.
            let label = entry.checks.iter().find(|c| c.1 == id);
            if let Some(&(check, _)) = label {
                toggle(page, check);
            }
            // Whatever it was, a value may be another now.
            // SAFETY: valid HWND.
            unsafe { SendMessageW(frame, WM_CHANGED, None, None) };
            label.is_some() as isize
        }
        _ => 0,
    }
}

/// The colours of the dialog for a control that asks, from the frame's state.
fn color_reply(frame: HWND, msg: u32, wparam: WPARAM) -> isize {
    let (colors, bg, edit) = with(frame, |st| (st.colors, st.bg_brush, st.edit_brush));
    let hdc = HDC(wparam.0 as _);
    let (back, brush) = match msg {
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => (colors.edit_bg, edit),
        _ => (colors.bg, bg),
    };
    // SAFETY: the DC of the control, valid for this message.
    unsafe {
        SetTextColor(hdc, colors.text);
        SetBkColor(hdc, back);
    }
    brush.0 as isize
}

fn init(dlg: HWND) {
    for (id, text) in [(IDOK.0, "OK"), (IDCANCEL.0, "Cancel"), (ID_APPLY, "Apply")] {
        set_item_text(dlg, id, text);
    }
    // The pages go where the marker is, and after it in the order of the controls, so that
    // Tab goes list, page, buttons.
    let area = item_hwnd(dlg, ID_AREA);
    let mut rc = RECT::default();
    // SAFETY: valid HWNDs; a RECT is two POINTs, as MapWindowPoints takes it.
    unsafe {
        let _ = GetClientRect(area, &mut rc);
        let corners = std::slice::from_raw_parts_mut((&raw mut rc).cast::<POINT>(), 2);
        MapWindowPoints(Some(area), Some(dlg), corners);
        let _ = ShowWindow(area, SW_HIDE);
    }
    let values = with(dlg, |st| st.applied.0.clone());
    let mut pages = [HWND::default(); PAGES.len()];
    for (at, (page, hwnd)) in PAGES.iter().zip(&mut pages).enumerate() {
        let template = child_template(PAGE_SIZE, &(page.items)());
        // SAFETY: the template is a valid DWORD-aligned DLGTEMPLATE; the page is a child of
        // the frame and is destroyed with it.
        unsafe {
            *hwnd = CreateDialogIndirectParamW(
                None,
                template.as_ptr() as *const DLGTEMPLATE,
                Some(dlg),
                Some(page_proc),
                LPARAM(at as isize),
            )
            .unwrap_or_default();
            let _ = SetWindowPos(
                *hwnd,
                Some(area),
                rc.left,
                rc.top,
                rc.right - rc.left,
                rc.bottom - rc.top,
                SWP_NOACTIVATE,
            );
        }
        (page.init)(*hwnd);
        (page.load)(*hwnd, &values);
    }
    if !all_made(&pages) {
        // SAFETY: valid dialog HWND; ending it here is allowed, it closes once this returns.
        unsafe {
            let _ = EndDialog(dlg, 0);
        }
        return;
    }
    let start = with(dlg, |st| {
        st.pages = pages;
        st.section
    });
    let list = item_hwnd(dlg, ID_LIST);
    // SAFETY: valid HWND.
    let dpi = unsafe { GetDpiForWindow(dlg) };
    send(list, LB_SETITEMHEIGHT, 0, scale(ROW_HEIGHT, dpi) as isize);
    for section in SECTIONS {
        let w: Vec<u16> = section.title().encode_utf16().chain(Some(0)).collect();
        send(list, LB_ADDSTRING, 0, w.as_ptr() as isize);
    }
    let row = SECTIONS.iter().position(|s| *s == start).unwrap_or(0);
    send(list, LB_SETCURSEL, row, 0);
    theme_all(dlg, false);
    select(dlg, start);
    with(dlg, |st| st.filling = false);
    // SAFETY: valid HWNDs.
    unsafe {
        let _ = EnableWindow(item_hwnd(dlg, ID_APPLY), false);
        let _ = SetFocus(Some(list));
    }
}

/// Whether every page was made. A page that was not would read as "every box unchecked, no
/// editor", and OK would take that over into the settings: such a window is not shown.
fn all_made(pages: &[HWND]) -> bool {
    pages.iter().all(|page| !page.is_invalid())
}

/// Gives every control its theme for the colours in the state. `again`: the window was in
/// another theme before, so a control that leaves the dark theme has to be told.
fn theme_all(dlg: HWND, again: bool) {
    let (dark, colors, pages) = with(dlg, |st| (st.dark, st.colors, st.pages));
    let use_dark = colors.dark && dark.undoc_active();
    let own = [ID_LIST, IDOK.0, IDCANCEL.0, ID_APPLY].map(|id| (item_hwnd(dlg, id), Kind::Button));
    let on_pages = PAGES.iter().zip(pages).flat_map(|(page, hwnd)| {
        page.themed
            .iter()
            .map(move |&(id, kind)| (item_hwnd(hwnd, id), kind))
    });
    for (control, kind) in own.into_iter().chain(on_pages) {
        theme_control(dark, control, use_dark, kind.dark_theme());
        if again && !use_dark {
            // SAFETY: valid HWND; no theme name is the control's own look again.
            unsafe {
                let _ = SetWindowTheme(control, PCWSTR::null(), PCWSTR::null());
            }
        }
    }
    dark.apply_to_window(dlg, colors.dark);
}

/// Chooses a section: its row keeps the highlight, its page (for a heading, that of its
/// first sub-section) is the one shown, and the title strip names that page.
fn select(dlg: HWND, section: Section) {
    let pages = with(dlg, |st| {
        st.section = section;
        st.pages
    });
    let shown = section.page();
    for (page, hwnd) in PAGES.iter().zip(pages) {
        let cmd = if page.section == shown {
            SW_SHOW
        } else {
            SW_HIDE
        };
        // SAFETY: valid HWND.
        unsafe {
            let _ = ShowWindow(hwnd, cmd);
        }
    }
    set_item_text(dlg, ID_TITLE, shown.title());
}

/// Paints a row of the list: Windows would paint the selected one white on white in the
/// dark theme, and has no indent.
fn draw_row(dlg: HWND, d: &DRAWITEMSTRUCT) {
    let colors = with(dlg, |st| st.colors);
    let (bg, fg) = if d.itemState.0 & ODS_SELECTED.0 != 0 {
        (colors.sel_bg, colors.sel_text)
    } else {
        (colors.edit_bg, colors.text)
    };
    let section = SECTIONS.get(d.itemID as usize);
    let mut rc = d.rcItem;
    // SAFETY: the DC is the list box's for this message; the brush is deleted here.
    unsafe {
        let back = CreateSolidBrush(bg);
        FillRect(d.hDC, &rc, back);
        let _ = DeleteObject(HGDIOBJ(back.0));
        let Some(section) = section else {
            return;
        };
        let mut text: Vec<u16> = section.title().encode_utf16().collect();
        SetBkMode(d.hDC, TRANSPARENT);
        SetTextColor(d.hDC, fg);
        let dpi = GetDpiForWindow(dlg);
        rc.left += scale(ROW_LEFT + ROW_INDENT * section.indent(), dpi);
        DrawTextW(
            d.hDC,
            &mut text,
            &mut rc,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
    }
}

fn command(dlg: HWND, id: i32, code: u32) -> bool {
    match id {
        ID_LIST if code == LBN_SELCHANGE => {
            let row = send(item_hwnd(dlg, ID_LIST), LB_GETCURSEL, 0, 0);
            if let Some(&section) = usize::try_from(row).ok().and_then(|r| SECTIONS.get(r)) {
                select(dlg, section);
            }
            true
        }
        ID_APPLY if code == BN_CLICKED => {
            apply_now(dlg, false);
            true
        }
        _ if id == IDOK.0 => {
            apply_now(dlg, true);
            // SAFETY: valid dialog HWND.
            unsafe {
                let _ = EndDialog(dlg, 1);
            }
            true
        }
        _ if id == IDCANCEL.0 => {
            // SAFETY: valid dialog HWND.
            unsafe {
                let _ = EndDialog(dlg, 0);
            }
            true
        }
        _ => false,
    }
}

/// What the pages say now.
fn current(dlg: HWND) -> Values {
    let (mut values, pages) = with(dlg, |st| (st.applied.0.clone(), st.pages));
    for (page, hwnd) in PAGES.iter().zip(pages) {
        (page.store)(hwnd, &mut values);
    }
    values
}

/// Apply can be pressed when the pages say something else than what is applied.
fn refresh_apply(dlg: HWND) {
    if with(dlg, |st| st.filling) {
        return;
    }
    let now = current(dlg);
    let differs = with(dlg, |st| st.applied.0 != now);
    let apply = item_hwnd(dlg, ID_APPLY);
    // SAFETY: valid HWNDs. A disabled button must not keep the focus: the keyboard would
    // be dead.
    unsafe {
        if !differs && GetFocus() == apply {
            let _ = SetFocus(Some(item_hwnd(dlg, ID_LIST)));
        }
        let _ = EnableWindow(apply, differs);
    }
}

/// Has the main window apply what the pages say, if that is new. `closing`: the window is
/// about to go, so it is not brought up to date.
fn apply_now(dlg: HWND, closing: bool) {
    let now = current(dlg);
    let Some(values) = with(dlg, |st| st.applied.take(now)) else {
        return;
    };
    let apply = with(dlg, |st| st.apply);
    // SAFETY: the callback `show` was given, which outlives the modal loop. No reference
    // to the state is alive: the main window repaints and may send this dialog messages.
    let colors = unsafe { (*apply)(&values) };
    if closing {
        return;
    }
    // The controls show what was applied (an emptied editor field: the default editor).
    let pages = with(dlg, |st| {
        st.filling = true;
        st.draft = values.clone();
        st.pages
    });
    for (page, hwnd) in PAGES.iter().zip(pages) {
        (page.load)(hwnd, &values);
    }
    let old = with(dlg, |st| {
        st.filling = false;
        st.colors
    });
    refresh_apply(dlg);
    if colors != old {
        retheme(dlg, colors);
    }
}

/// The window in other colours: the main window has changed its theme.
fn retheme(dlg: HWND, colors: DialogColors) {
    let fresh = (brush(colors.bg), brush(colors.edit_bg));
    let old = with(dlg, |st| {
        let old = [st.bg_brush, st.edit_brush];
        st.colors = colors;
        (st.bg_brush, st.edit_brush) = fresh;
        old
    });
    theme_all(dlg, true);
    // SAFETY: valid HWND. The old brushes are no longer in the state, so nothing is handed
    // them again: a control asks for its brush each time it paints, and the repaint asked
    // for here gets the new ones.
    unsafe {
        let _ = RedrawWindow(
            Some(dlg),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
        );
        for b in old {
            let _ = DeleteObject(HGDIOBJ(b.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_with_a_page_missing_is_not_shown() {
        // A page that was not made would read as "every box unchecked, no editor", and OK
        // would take that over into the settings.
        let made = HWND(std::ptr::without_provenance_mut(1));
        assert!(all_made(&[made; PAGES.len()]));
        let mut pages = [made; PAGES.len()];
        pages[3] = HWND::default();
        assert!(!all_made(&pages));
    }
}
