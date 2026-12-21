//! Thin helpers around a virtual (LVS_OWNERDATA) report-mode ListView.
//!
//! The control never stores items: it asks for text through LVN_GETDISPINFOW, and the
//! native "selected" item is used only as the cursor. Marks live in the panel model and
//! are shown through custom draw.

use crate::darkmode::DarkMode;
use crate::theme::Theme;
use crate::util::scale;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNTEXT, CreateSolidBrush, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject,
    DrawTextW, FillRect, GetSysColor, HDC, HGDIOBJ, InvalidateRect, RestoreDC, SaveDC,
    ScreenToClient, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, Result, w};

pub const COL_NAME: usize = 0;
pub const COL_EXT: usize = 1;
pub const COL_SIZE: usize = 2;
pub const COL_DATE: usize = 3;
pub const COL_ATTR: usize = 4;

/// Column title, fixed width at 96 DPI (0 = takes the remaining width), right-aligned.
pub type Column = (&'static str, i32, bool);

/// Panel columns. The Name column takes the remaining width.
pub const COLUMNS: [Column; 5] = [
    ("Name", 0, false),
    ("Ext", 56, false),
    ("Size", 96, true),
    ("Date", 128, false),
    ("Attr", 48, false),
];
const NAME_MIN_WIDTH: i32 = 80;
/// Width at 96 DPI of the "Ext" part of the Name header (see `draw_ext_zone`).
const EXT_ZONE_WIDTH: i32 = 36;
/// Space at 96 DPI between a header item's left edge and its title.
const HEADER_TEXT_MARGIN: i32 = 6;

fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: callers pass messages whose wparam/lparam are plain values or pointers to
    // locals that outlive this synchronous call.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))).0 }
}

pub fn create(parent: HWND, id: usize, hinstance: HINSTANCE, theme: &Theme) -> Result<HWND> {
    create_with(parent, id, hinstance, theme, &COLUMNS)
}

pub fn create_with(
    parent: HWND,
    id: usize,
    hinstance: HINSTANCE,
    theme: &Theme,
    columns: &[Column],
) -> Result<HWND> {
    let style = WS_CHILD
        | WS_VISIBLE
        | WS_TABSTOP
        | WS_CLIPSIBLINGS
        | WINDOW_STYLE(
            LVS_REPORT | LVS_OWNERDATA | LVS_SINGLESEL | LVS_SHOWSELALWAYS | LVS_SHAREIMAGELISTS,
        );
    // SAFETY: parent is a valid window of this thread; the class is registered by
    // InitCommonControlsEx. The control id is passed through the HMENU parameter.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            WC_LISTVIEWW,
            PCWSTR::null(),
            style,
            0,
            0,
            0,
            0,
            Some(parent),
            Some(HMENU(id as _)),
            Some(hinstance),
            None,
        )
    }?;
    let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
    send(hwnd, LVM_SETEXTENDEDLISTVIEWSTYLE, ex as usize, ex as isize);
    // Hide the dotted focus rectangle; the cursor row is already highlighted.
    send(
        hwnd,
        WM_CHANGEUISTATE,
        ((UISF_HIDEFOCUS << 16) | UIS_SET) as usize,
        0,
    );
    // Colors before the first paint: no white flash in dark mode.
    set_colors(hwnd, theme);
    insert_columns(hwnd, theme.dpi, columns);
    Ok(hwnd)
}

fn insert_columns(hwnd: HWND, dpi: u32, columns: &[Column]) {
    for (i, (title, width, right)) in columns.iter().enumerate() {
        let mut text: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let col = LVCOLUMNW {
            mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT | LVCF_SUBITEM,
            fmt: if *right { LVCFMT_RIGHT } else { LVCFMT_LEFT },
            cx: scale(if *width == 0 { NAME_MIN_WIDTH } else { *width }, dpi),
            pszText: PWSTR(text.as_mut_ptr()),
            iSubItem: i as i32,
            ..Default::default()
        };
        send(hwnd, LVM_INSERTCOLUMNW, i, &col as *const _ as isize);
    }
}

/// Fixed columns follow the DPI; Name fills what is left of the client width. With
/// `ext_after_name` the Name column shows whole names, so the Ext column is hidden (it stays
/// in the list with no width: the column numbers do not change). Its title stays, drawn
/// into the right end of the Name header (`draw_ext_zone`).
pub fn fit_columns(hwnd: HWND, dpi: u32, ext_after_name: bool) {
    fit_columns_hiding(hwnd, dpi, &COLUMNS, ext_after_name.then_some(COL_EXT));
}

/// Fixed columns follow the DPI; the column with width 0 fills the rest.
pub fn fit_columns_with(hwnd: HWND, dpi: u32, columns: &[Column]) {
    fit_columns_hiding(hwnd, dpi, columns, None);
}

fn fit_columns_hiding(hwnd: HWND, dpi: u32, columns: &[Column], hidden: Option<usize>) {
    let mut rc = Default::default();
    // SAFETY: valid HWND and out RECT.
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
        return;
    }
    // A width is set only when it differs: this runs for every step of a resize or a
    // splitter drag, where the fixed columns stay as they are and setting one again makes
    // the list lay its header out and repaint.
    let set = |i: usize, w: i32| {
        if send(hwnd, LVM_GETCOLUMNWIDTH, i, 0) != w as isize {
            send(hwnd, LVM_SETCOLUMNWIDTH, i, w as isize);
        }
    };
    let mut fixed = 0;
    let mut fill = None;
    for (i, (_, width, _)) in columns.iter().enumerate() {
        if hidden == Some(i) {
            set(i, 0);
            continue;
        }
        if *width == 0 {
            fill = Some(i);
            continue;
        }
        let w = scale(*width, dpi);
        fixed += w;
        set(i, w);
    }
    if let Some(i) = fill {
        let w = (rc.right - rc.left - fixed).max(scale(NAME_MIN_WIDTH, dpi));
        set(i, w);
    }
}

/// Makes the list ask for the "cut" state of its rows (LVN_GETDISPINFOW with LVIF_STATE):
/// a row with LVIS_CUT gets its icon dimmed, as Explorer shows hidden files.
pub fn ask_for_cut_state(hwnd: HWND) {
    send(hwnd, LVM_SETCALLBACKMASK, LVIS_CUT.0 as usize, 0);
}

/// Client rectangle of a row's icon.
pub fn icon_rect(hwnd: HWND, row: usize) -> Option<RECT> {
    // LVM_GETITEMRECT: left = portion code on input.
    let mut rc = RECT {
        left: LVIR_ICON as i32,
        ..Default::default()
    };
    (send(hwnd, LVM_GETITEMRECT, row, &mut rc as *mut _ as isize) != 0).then_some(rc)
}

/// The bar and the dot of the "!" drawn in the middle of `icon`: Total Commander marks
/// hidden and system entries with one. Sizes follow the icon: at 16 pixels the mark is
/// 2 wide and 9 high.
fn hidden_mark_rects(icon: RECT) -> [RECT; 2] {
    let u = ((icon.bottom - icon.top) / 16).max(1);
    let (width, height) = (2 * u, 9 * u);
    let left = icon.left + (icon.right - icon.left - width) / 2;
    let top = icon.top + (icon.bottom - icon.top - height) / 2;
    let bar = RECT {
        left,
        top,
        right: left + width,
        bottom: top + 6 * u,
    };
    let dot = RECT {
        top: bar.bottom + u,
        bottom: top + height,
        ..bar
    };
    [bar, dot]
}

/// Draws the "!" of a hidden or system entry over its painted icon: `color` with an
/// `outline` one unit wide around it, so that it also shows on an icon of its own color.
pub fn draw_hidden_mark(hdc: HDC, icon: RECT, color: COLORREF, outline: COLORREF) {
    let u = ((icon.bottom - icon.top) / 16).max(1);
    let parts = hidden_mark_rects(icon);
    // SAFETY: `hdc` is the list's paint DC, given to its custom draw; the brushes are
    // deleted before returning and the rectangles are locals.
    unsafe {
        let outline = CreateSolidBrush(outline);
        let fill = CreateSolidBrush(color);
        for r in &parts {
            let around = RECT {
                left: r.left - u,
                top: r.top - u,
                right: r.right + u,
                bottom: r.bottom + u,
            };
            FillRect(hdc, &around, outline);
        }
        for r in &parts {
            FillRect(hdc, r, fill);
        }
        let _ = DeleteObject(HGDIOBJ(outline.0));
        let _ = DeleteObject(HGDIOBJ(fill.0));
    }
}

pub fn header(hwnd: HWND) -> HWND {
    HWND(send(hwnd, LVM_GETHEADER, 0, 0) as _)
}

/// The right end of the Name header item (header client coordinates): while extensions
/// follow the name it stands for the hidden Ext column, as in Total Commander. Names run
/// on below it; the title and a click there are those of Ext.
fn ext_zone(hdr: HWND, dpi: u32) -> Option<RECT> {
    let mut rc = RECT::default();
    if send(hdr, HDM_GETITEMRECT, COL_NAME, &mut rc as *mut _ as isize) == 0 {
        return None;
    }
    let left = rc.right - scale(EXT_ZONE_WIDTH, dpi);
    (left > rc.left).then_some(RECT { left, ..rc })
}

/// Whether the mouse message being handled (a click on the Name header) was on its
/// "Ext" part.
pub fn ext_zone_clicked(list: HWND, dpi: u32) -> bool {
    let hdr = header(list);
    let Some(zone) = ext_zone(hdr, dpi) else {
        return false;
    };
    // SAFETY: no preconditions.
    let pos = unsafe { GetMessagePos() };
    // Screen coordinates are signed: a monitor left of or above the primary one.
    let mut pt = POINT {
        x: i32::from(pos as u16 as i16),
        y: i32::from((pos >> 16) as u16 as i16),
    };
    // SAFETY: valid HWND and POINT.
    let _ = unsafe { ScreenToClient(hdr, &mut pt) };
    (zone.left..zone.right).contains(&pt.x)
}

/// Draws the "Ext" part over the painted Name header item: the divider before it, the
/// title and, when the list is sorted by extension, the sort arrow (the hidden Ext item
/// carries the arrow flags, see `set_sort_arrow`). `state` is the item's custom draw
/// state; `text` is the title color, None for the theme's own.
pub fn draw_ext_zone(
    hdr: HWND,
    hdc: HDC,
    state: NMCUSTOMDRAW_DRAW_STATE_FLAGS,
    dpi: u32,
    text: Option<COLORREF>,
) {
    let Some(zone) = ext_zone(hdr, dpi) else {
        return;
    };
    let mut ext = HDITEMW {
        mask: HDI_FORMAT,
        ..Default::default()
    };
    send(hdr, HDM_GETITEMW, COL_EXT, &mut ext as *mut _ as isize);
    let arrow = if ext.fmt.0 & HDF_SORTUP.0 != 0 {
        Some(HSAS_SORTEDUP)
    } else if ext.fmt.0 & HDF_SORTDOWN.0 != 0 {
        Some(HSAS_SORTEDDOWN)
    } else {
        None
    };
    let item_state = if state.0 & CDIS_SELECTED.0 != 0 {
        HIS_PRESSED
    } else if state.0 & CDIS_HOT.0 != 0 {
        HIS_HOT
    } else {
        HIS_NORMAL
    };
    let mut title: Vec<u16> = COLUMNS[COL_EXT].0.encode_utf16().collect();
    // SAFETY: `hdc` is the header's paint DC for the Name item, given to its custom draw;
    // its state is saved and restored around the drawing. The theme handle is closed
    // before returning; rectangles and the text buffer are locals.
    unsafe {
        let saved = SaveDC(hdc);
        let theme = OpenThemeData(Some(hdr), w!("Header"));
        let mut color = text;
        if !theme.is_invalid() {
            // A header item ends in its divider: one that would end where the zone
            // starts, cut down to that last column of pixels.
            let item = RECT {
                left: zone.left - scale(EXT_ZONE_WIDTH, dpi),
                right: zone.left,
                ..zone
            };
            let clip = RECT {
                left: zone.left - 1,
                ..item
            };
            let _ = DrawThemeBackground(
                theme,
                hdc,
                HP_HEADERITEM.0,
                item_state.0,
                &item,
                Some(&clip),
            );
            if let Some(arrow) = arrow
                && let Ok(size) = GetThemePartSize(
                    theme,
                    Some(hdc),
                    HP_HEADERSORTARROW.0,
                    arrow.0,
                    None,
                    TS_TRUE,
                )
            {
                // Where the header draws its own: centered at the top of the item.
                let left = zone.left + (zone.right - zone.left - size.cx) / 2;
                let rc = RECT {
                    left,
                    top: zone.top,
                    right: left + size.cx,
                    bottom: zone.top + size.cy,
                };
                let _ = DrawThemeBackground(theme, hdc, HP_HEADERSORTARROW.0, arrow.0, &rc, None);
            }
            if color.is_none() {
                color = GetThemeColor(theme, HP_HEADERITEM.0, HIS_NORMAL.0, TMT_TEXTCOLOR).ok();
            }
            let _ = CloseThemeData(theme);
        }
        let font = send(hdr, WM_GETFONT, 0, 0);
        if font != 0 {
            SelectObject(hdc, HGDIOBJ(font as _));
        }
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(
            hdc,
            color.unwrap_or_else(|| COLORREF(GetSysColor(COLOR_BTNTEXT))),
        );
        let mut rc = RECT {
            left: zone.left + scale(HEADER_TEXT_MARGIN, dpi),
            ..zone
        };
        DrawTextW(
            hdc,
            &mut title,
            &mut rc,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
        );
        let _ = RestoreDC(hdc, saved);
    }
}

fn set_colors(hwnd: HWND, theme: &Theme) {
    let p = &theme.palette;
    send(hwnd, LVM_SETBKCOLOR, 0, p.list_bg.0 as isize);
    send(hwnd, LVM_SETTEXTBKCOLOR, 0, p.list_bg.0 as isize);
    send(hwnd, LVM_SETTEXTCOLOR, 0, p.list_text.0 as isize);
}

/// Applies colors, visual theme (dark scrollbars and header where available) and font.
pub fn apply_theme(hwnd: HWND, theme: &Theme, dark: &DarkMode) {
    set_colors(hwnd, theme);
    let hdr = header(hwnd);
    let use_dark = theme.is_dark && dark.undoc_active();
    dark.allow_dark_for_window(hwnd, use_dark);
    dark.allow_dark_for_window(hdr, use_dark);
    // SAFETY: valid HWNDs; theme names are static strings. Failures leave the default
    // (light) theme, which is the documented fallback.
    unsafe {
        if use_dark {
            let _ = SetWindowTheme(hwnd, w!("DarkMode_Explorer"), PCWSTR::null());
            let _ = SetWindowTheme(hdr, w!("DarkMode_ItemsView"), PCWSTR::null());
        } else {
            let _ = SetWindowTheme(hwnd, w!("Explorer"), PCWSTR::null());
            let _ = SetWindowTheme(hdr, PCWSTR::null(), PCWSTR::null());
        }
    }
    send(hwnd, WM_SETFONT, theme.font.0 as usize, 1);
    // SAFETY: valid HWNDs.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
        let _ = InvalidateRect(Some(hdr), None, true);
    }
}

pub fn set_image_list(hwnd: HWND, himl: HIMAGELIST) {
    send(hwnd, LVM_SETIMAGELIST, LVSIL_SMALL as usize, himl.0);
}

/// Sets the virtual item count. `keep_scroll` keeps the scroll position (used while a
/// listing streams in); otherwise the list scrolls back to the top.
pub fn set_count(hwnd: HWND, count: usize, keep_scroll: bool) {
    let flags = if keep_scroll {
        LVSICF_NOSCROLL | LVSICF_NOINVALIDATEALL
    } else {
        0
    };
    send(hwnd, LVM_SETITEMCOUNT, count, flags as isize);
    invalidate(hwnd);
}

pub fn invalidate(hwnd: HWND) {
    // SAFETY: valid HWND. No erase: the double-buffered list paints every pixel.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Repaints the column header of a list.
pub fn invalidate_header(hwnd: HWND) {
    // SAFETY: valid HWND.
    unsafe {
        let _ = InvalidateRect(Some(header(hwnd)), None, true);
    }
}

pub fn redraw_row(hwnd: HWND, row: usize) {
    send(hwnd, LVM_REDRAWITEMS, row, row as isize);
}

/// Marks rows `first..=last` for repainting.
pub fn redraw_rows(hwnd: HWND, first: usize, last: usize) {
    send(hwnd, LVM_REDRAWITEMS, first, last as isize);
}

pub fn cursor(hwnd: HWND) -> Option<usize> {
    let r = send(hwnd, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize);
    (r >= 0).then_some(r as usize)
}

/// Moves the cursor (focused + selected item) to `row` and scrolls it into view.
pub fn set_cursor(hwnd: HWND, row: usize) {
    let state = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_FOCUSED.0 | LVIS_SELECTED.0);
    let item = LVITEMW {
        stateMask: state,
        state,
        ..Default::default()
    };
    send(hwnd, LVM_SETITEMSTATE, row, &item as *const _ as isize);
    send(hwnd, LVM_ENSUREVISIBLE, row, 0);
}

/// Shows the sort arrow on `column` (and clears it elsewhere).
pub fn set_sort_arrow(hwnd: HWND, column: usize, descending: bool) {
    let hdr = header(hwnd);
    let count = send(hdr, HDM_GETITEMCOUNT, 0, 0).max(0) as usize;
    for i in 0..count {
        let mut item = HDITEMW {
            mask: HDI_FORMAT,
            ..Default::default()
        };
        send(hdr, HDM_GETITEMW, i, &mut item as *mut _ as isize);
        let mut fmt = item.fmt.0 & !(HDF_SORTUP.0 | HDF_SORTDOWN.0);
        if i == column {
            fmt |= if descending {
                HDF_SORTDOWN.0
            } else {
                HDF_SORTUP.0
            };
        }
        item.fmt = HEADER_CONTROL_FORMAT_FLAGS(fmt);
        send(hdr, HDM_SETITEMW, i, &item as *const _ as isize);
    }
    // The arrow of a hidden Ext column is drawn in the Name item (`draw_ext_zone`), which
    // the header does not repaint for a change of another item.
    // SAFETY: valid HWND.
    unsafe {
        let _ = InvalidateRect(Some(hdr), None, false);
    }
}

/// Screen point at the left-bottom area of `row` (used to open a context menu from the
/// keyboard). Falls back to the list's top-left corner.
pub fn row_screen_point(hwnd: HWND, row: usize) -> windows::Win32::Foundation::POINT {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    // LVM_GETITEMRECT: rect.left carries the portion code on input (LVIR_BOUNDS = 0).
    let mut rc = RECT::default();
    let ok = send(hwnd, LVM_GETITEMRECT, row, &mut rc as *mut _ as isize) != 0;
    let mut pt = if ok {
        POINT {
            x: rc.left + (rc.bottom - rc.top),
            y: rc.bottom,
        }
    } else {
        POINT::default()
    };
    // SAFETY: valid HWND and out point.
    unsafe {
        let _ = ClientToScreen(hwnd, &mut pt);
    }
    pt
}

pub fn top_index(hwnd: HWND) -> usize {
    send(hwnd, LVM_GETTOPINDEX, 0, 0).max(0) as usize
}

/// Scrolls so that `top` becomes the first visible row (as far as possible).
pub fn scroll_to_top(hwnd: HWND, top: usize) {
    use windows::Win32::Foundation::RECT;
    let current = top_index(hwnd);
    if current == top {
        return;
    }
    let mut rc = RECT::default();
    if send(hwnd, LVM_GETITEMRECT, current, &mut rc as *mut _ as isize) == 0 {
        return;
    }
    let row_h = (rc.bottom - rc.top).max(1) as isize;
    let dy = (top as isize - current as isize) * row_h;
    send(hwnd, LVM_SCROLL, 0, dy);
}

/// Scrolls by `rows` rows (negative: up).
pub fn scroll_rows(hwnd: HWND, rows: i32) {
    let mut rc = windows::Win32::Foundation::RECT::default();
    let h = if send(
        hwnd,
        LVM_GETITEMRECT,
        top_index(hwnd),
        &mut rc as *mut _ as isize,
    ) != 0
    {
        rc.bottom - rc.top
    } else {
        0
    };
    if h > 0 {
        send(hwnd, LVM_SCROLL, 0, (rows * h) as isize);
    }
}

/// Row and column under `pt` (client coordinates), if the point is on a row.
pub fn hit_test(hwnd: HWND, pt: windows::Win32::Foundation::POINT) -> Option<(usize, usize)> {
    let mut info = LVHITTESTINFO {
        pt,
        ..Default::default()
    };
    let r = send(hwnd, LVM_SUBITEMHITTEST, 0, &mut info as *mut _ as isize);
    (r >= 0
        && info.iItem >= 0
        && (info.flags.0 & (LVHT_ONITEMICON.0 | LVHT_ONITEMLABEL.0 | LVHT_ONITEMSTATEICON.0)) != 0)
        .then_some((info.iItem as usize, info.iSubItem.max(0) as usize))
}

/// Row for a drag that may leave the list: the row under `y` (client coordinates), the
/// row just above the first visible one when above the list, just below the last visible
/// one when below it. None when the list is empty or `y` is past the last row.
pub fn row_for_drag(hwnd: HWND, y: i32) -> Option<usize> {
    use windows::Win32::Foundation::{POINT, RECT};
    let count = send(hwnd, LVM_GETITEMCOUNT, 0, 0).max(0) as usize;
    if count == 0 {
        return None;
    }
    let top = top_index(hwnd);
    let mut client = RECT::default();
    // SAFETY: valid HWND and out RECT.
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let mut first = RECT::default();
    let header_bottom = if send(hwnd, LVM_GETITEMRECT, top, &mut first as *mut _ as isize) != 0 {
        first.top
    } else {
        0
    };
    if y < header_bottom {
        return Some(top.saturating_sub(1));
    }
    if y >= client.bottom {
        let per_page = send(hwnd, LVM_GETCOUNTPERPAGE, 0, 0).max(1) as usize;
        return Some((top + per_page).min(count - 1));
    }
    hit_test(
        hwnd,
        POINT {
            x: first.left.max(0) + 1,
            y,
        },
    )
    .map(|(row, _)| row)
}

/// Client rectangle of a cell: `label` excludes the icon of column 0.
pub fn cell_rect(
    hwnd: HWND,
    row: usize,
    column: usize,
    label: bool,
) -> Option<windows::Win32::Foundation::RECT> {
    // LVM_GETSUBITEMRECT: top = column, left = portion code on input.
    let mut rc = windows::Win32::Foundation::RECT {
        top: column as i32,
        left: if label { LVIR_LABEL } else { LVIR_BOUNDS } as i32,
        ..Default::default()
    };
    (send(hwnd, LVM_GETSUBITEMRECT, row, &mut rc as *mut _ as isize) != 0).then_some(rc)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn icon(size: i32) -> RECT {
        RECT {
            left: 100,
            top: 40,
            right: 100 + size,
            bottom: 40 + size,
        }
    }

    #[test]
    fn the_hidden_mark_is_in_the_middle_of_the_icon_and_follows_its_size() {
        for size in [16, 20, 24, 32, 48] {
            let icon = icon(size);
            let u = (size / 16).max(1);
            let [bar, dot] = hidden_mark_rects(icon);
            // In the middle both ways, to the pixel a whole number of them allows.
            assert_eq!(bar.left, dot.left);
            let (left, right) = (bar.left - icon.left, icon.right - bar.right);
            let (above, below) = (bar.top - icon.top, icon.bottom - dot.bottom);
            assert!((left - right).abs() <= 1, "size {size}");
            assert!((above - below).abs() <= 1, "size {size}");
            // The outline stays inside the icon too.
            assert!(above >= u && left >= u, "size {size}");
            // A bar over a square dot, one unit apart.
            assert_eq!(bar.right - bar.left, 2 * u);
            assert_eq!((dot.right - dot.left, dot.bottom - dot.top), (2 * u, 2 * u));
            assert_eq!(bar.bottom - bar.top, 6 * u);
            assert_eq!(dot.top - bar.bottom, u);
        }
    }
}
