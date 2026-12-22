//! Thin helpers around a virtual (LVS_OWNERDATA) report-mode ListView.
//!
//! The control never stores items: it asks for text through LVN_GETDISPINFOW, and the
//! native "selected" item is used only as the cursor. Marks live in the panel model and
//! are shown through custom draw.

use crate::darkmode::DarkMode;
use crate::theme::Theme;
use crate::util::scale;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BitBlt, COLOR_BTNTEXT, CreateSolidBrush, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT,
    DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, ExcludeClipRect, FillRect, GetSysColor,
    HBRUSH, HDC, HGDIOBJ, InvalidateRect, MapWindowPoints, RestoreDC, SRCCOPY, SaveDC,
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
/// The width of the Ext part of the Name header at `dpi` (the lists' column DPI).
fn ext_zone_width(dpi: u32) -> i32 {
    scale(EXT_ZONE_WIDTH, dpi)
}

fn ext_zone(hdr: HWND, dpi: u32) -> Option<RECT> {
    let mut rc = RECT::default();
    if send(hdr, HDM_GETITEMRECT, COL_NAME, &mut rc as *mut _ as isize) == 0 {
        return None;
    }
    let left = rc.right - ext_zone_width(dpi);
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
                left: zone.left - ext_zone_width(dpi),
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

/// Answers the header's NM_CUSTOMDRAW by painting the whole header in the colors of
/// `theme`: for the dark theme on a Windows that has no dark header (before Windows 10
/// 1903, or with the undocumented dark mode off). With `ext_zone` the Name item also gets
/// its "Ext" part, as `draw_ext_zone` draws it over a header Windows painted.
pub fn header_own_draw(cd: &NMCUSTOMDRAW, theme: &Theme, ext_zone: bool) -> LRESULT {
    let hdr = cd.hdr.hwndFrom;
    if cd.dwDrawStage == CDDS_PREPAINT {
        // Right of the last column the header paints its (light) background without
        // asking. That part is painted here and taken out of what the header may paint
        // on; should a header paint there all the same, CDDS_POSTPAINT covers it again.
        fill_header_rest(hdr, cd.hdc, theme, true);
        return LRESULT((CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT) as isize);
    }
    if cd.dwDrawStage == CDDS_ITEMPREPAINT {
        draw_header_item(hdr, cd, theme, ext_zone);
        return LRESULT(CDRF_SKIPDEFAULT as isize);
    }
    if cd.dwDrawStage == CDDS_POSTPAINT {
        fill_header_rest(hdr, cd.hdc, theme, false);
    }
    LRESULT(0)
}

/// Answers the custom draw of the header of a list in a dialog, from the WM_NOTIFY that the
/// list gets. The dark header theme of Windows leaves black text; without one all is painted
/// here. None: the header draws itself, or it is another message.
///
/// # Safety
/// `lparam` is that of a WM_NOTIFY being handled.
pub unsafe fn dialog_header_draw(
    list: HWND,
    lparam: LPARAM,
    theme: &Theme,
    dark: &DarkMode,
) -> Option<LRESULT> {
    // SAFETY: an NMHDR, by the contract; with this code it begins an NMCUSTOMDRAW.
    let cd = unsafe {
        let hdr = &*(lparam.0 as *const NMHDR);
        if hdr.hwndFrom != header(list) || hdr.code != NM_CUSTOMDRAW {
            return None;
        }
        &*(lparam.0 as *const NMCUSTOMDRAW)
    };
    if !theme.is_dark {
        return None;
    }
    if !dark.undoc_active() {
        return Some(header_own_draw(cd, theme, false));
    }
    match cd.dwDrawStage {
        CDDS_PREPAINT => Some(LRESULT(CDRF_NOTIFYITEMDRAW as isize)),
        CDDS_ITEMPREPAINT => {
            // SAFETY: the header's paint DC for this item.
            unsafe { SetTextColor(cd.hdc, theme.palette.text) };
            Some(LRESULT(CDRF_DODEFAULT as isize))
        }
        _ => None,
    }
}

/// The part of the header right of its last item (client coordinates), if any.
fn header_rest(hdr: HWND) -> Option<RECT> {
    let mut client = RECT::default();
    // SAFETY: valid HWND and out RECT.
    unsafe { GetClientRect(hdr, &mut client) }.ok()?;
    let count = send(hdr, HDM_GETITEMCOUNT, 0, 0).max(0) as usize;
    let right = (0..count)
        .filter_map(|i| {
            let mut rc = RECT::default();
            (send(hdr, HDM_GETITEMRECT, i, &mut rc as *mut _ as isize) != 0).then_some(rc.right)
        })
        .max()
        .unwrap_or(0)
        .max(client.left);
    (right < client.right).then_some(RECT {
        left: right,
        ..client
    })
}

fn fill_header_rest(hdr: HWND, hdc: HDC, theme: &Theme, exclude: bool) {
    let Some(rest) = header_rest(hdr) else { return };
    // SAFETY: `hdc` is the header's paint DC, given to its custom draw; the brush belongs
    // to the theme, which outlives this call.
    unsafe {
        FillRect(hdc, &rest, theme.brushes.window_bg);
        if exclude {
            ExcludeClipRect(hdc, rest.left, rest.top, rest.right, rest.bottom);
        }
    }
}

/// Up (ascending) or down arrow of a header item with these format flags.
fn sort_arrow(fmt: HEADER_CONTROL_FORMAT_FLAGS) -> Option<bool> {
    if fmt.0 & HDF_SORTUP.0 != 0 {
        Some(true)
    } else if fmt.0 & HDF_SORTDOWN.0 != 0 {
        Some(false)
    } else {
        None
    }
}

/// The pixel rows of a sort arrow at the top of `area`, in its middle: where the header
/// of Windows 10 has its own.
fn sort_arrow_rows(area: RECT, up: bool, dpi: u32) -> Vec<RECT> {
    let height = scale(4, dpi).max(2);
    let middle = (area.left + area.right) / 2;
    let top = area.top + scale(2, dpi);
    (0..height)
        .map(|i| {
            let half = if up { i } else { height - 1 - i };
            RECT {
                left: middle - half,
                top: top + i,
                right: middle + half + 1,
                bottom: top + i + 1,
            }
        })
        .collect()
}

/// One header item, painted in the theme's colors (see `header_own_draw`).
fn draw_header_item(hdr: HWND, cd: &NMCUSTOMDRAW, theme: &Theme, ext_zone_on: bool) {
    let hdc = cd.hdc;
    let rc = cd.rc;
    let dpi = theme.dpi;
    let pal = &theme.palette;
    let mut buf = [0u16; 64];
    let mut item = HDITEMW {
        mask: HDI_TEXT | HDI_FORMAT,
        pszText: PWSTR(buf.as_mut_ptr()),
        cchTextMax: buf.len() as i32,
        ..Default::default()
    };
    send(
        hdr,
        HDM_GETITEMW,
        cd.dwItemSpec,
        &mut item as *mut _ as isize,
    );
    let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    let zone = (ext_zone_on && cd.dwItemSpec == COL_NAME)
        .then(|| ext_zone(hdr, theme.column_dpi))
        .flatten();
    let ext_arrow = zone.and_then(|_| {
        let mut ext = HDITEMW {
            mask: HDI_FORMAT,
            ..Default::default()
        };
        send(hdr, HDM_GETITEMW, COL_EXT, &mut ext as *mut _ as isize);
        sort_arrow(ext.fmt)
    });
    let background = if cd.uItemState.0 & CDIS_SELECTED.0 != 0 {
        theme.brushes.splitter
    } else if cd.uItemState.0 & CDIS_HOT.0 != 0 {
        theme.brushes.status_bg
    } else {
        theme.brushes.window_bg
    };
    let margin = scale(HEADER_TEXT_MARGIN, dpi);
    let format = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS;
    // SAFETY: `hdc` is the header's paint DC for this item, given to its custom draw; its
    // state is saved and restored around the drawing. The theme's brushes outlive this
    // call, the arrow's brush is deleted before returning; rectangles and text buffers
    // are locals.
    unsafe {
        let saved = SaveDC(hdc);
        FillRect(hdc, &rc, background);
        let divider = |x: i32| {
            let line = RECT {
                left: x - 1,
                right: x,
                ..rc
            };
            FillRect(hdc, &line, theme.brushes.splitter);
        };
        divider(rc.right);
        let font = send(hdr, WM_GETFONT, 0, 0);
        if font != 0 {
            SelectObject(hdc, HGDIOBJ(font as _));
        }
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, pal.text);
        let mut title = RECT {
            left: rc.left + margin,
            right: zone.map_or(rc.right, |z| z.left) - margin,
            ..rc
        };
        if title.right > title.left {
            let align = if item.fmt.0 & HDF_RIGHT.0 != 0 {
                DT_RIGHT
            } else {
                DT_LEFT
            };
            DrawTextW(hdc, &mut buf[..len], &mut title, format | align);
        }
        let arrow = CreateSolidBrush(pal.text_dim);
        if let Some(up) = sort_arrow(item.fmt) {
            for row in sort_arrow_rows(rc, up, dpi) {
                FillRect(hdc, &row, arrow);
            }
        }
        if let Some(zone) = zone {
            divider(zone.left);
            let mut ext: Vec<u16> = COLUMNS[COL_EXT].0.encode_utf16().collect();
            let mut title = RECT {
                left: zone.left + margin,
                ..zone
            };
            DrawTextW(hdc, &mut ext, &mut title, format | DT_LEFT);
            if let Some(up) = ext_arrow {
                for row in sort_arrow_rows(zone, up, dpi) {
                    FillRect(hdc, &row, arrow);
                }
            }
        }
        let _ = DeleteObject(HGDIOBJ(arrow.0));
        let _ = RestoreDC(hdc, saved);
    }
}

/// Whether `row` is selected: in a panel, the cursor row. Asked of the list, as the
/// custom draw state of a list with LVS_SHOWSELALWAYS does not say it reliably.
pub fn is_selected(hwnd: HWND, row: usize) -> bool {
    let state = send(hwnd, LVM_GETITEMSTATE, row, LVIS_SELECTED.0 as isize);
    state as u32 & LVIS_SELECTED.0 != 0
}

/// Space between the edge of a cell and its text, at any DPI: what the list itself
/// leaves in a column after the first one, and after an icon.
const CELL_TEXT_MARGIN: i32 = 6;
const LABEL_TEXT_MARGIN: i32 = 2;

/// Paints a selected row whole: its background in `color` (`background`: a brush of it),
/// then its icon and its texts in `cd.clrText`, laid out as the list lays out a row that
/// is not selected. For CDDS_ITEMPREPAINT of that row, to be answered with
/// CDRF_SKIPDEFAULT.
///
/// The list's own painting of a selected row is in the system's selection colors, which
/// are light. Where Windows has no dark list (`DarkMode::dark_list_rows`) it cannot be
/// talked out of them in a way every version takes, so the row is not left to it at all.
pub fn draw_selected_row(cd: &NMLVCUSTOMDRAW, background: HBRUSH, color: COLORREF) {
    let list = cd.nmcd.hdr.hwndFrom;
    let hdc = cd.nmcd.hdc;
    let row = cd.nmcd.dwItemSpec;
    // LVM_GETITEMRECT: left = portion code on input.
    let mut bounds = RECT {
        left: LVIR_BOUNDS as i32,
        ..Default::default()
    };
    if send(list, LVM_GETITEMRECT, row, &mut bounds as *mut _ as isize) == 0 {
        return;
    }
    let mut client = RECT::default();
    // What the list would ask its owner for: the icon and whether it is dimmed.
    let mut item = LVITEMW {
        mask: LVIF_IMAGE | LVIF_STATE,
        iItem: row as i32,
        stateMask: LVIS_CUT,
        ..Default::default()
    };
    send(list, LVM_GETITEMW, 0, &mut item as *mut _ as isize);
    let images = HIMAGELIST(send(list, LVM_GETIMAGELIST, LVSIL_SMALL as usize, 0));
    let columns = send(header(list), HDM_GETITEMCOUNT, 0, 0).max(0) as usize;
    // SAFETY: `hdc` is the list's paint DC, given to its custom draw; its state is saved
    // and restored around the drawing. The caller's brush outlives this call; rectangles
    // and the text buffer are locals.
    unsafe {
        let saved = SaveDC(hdc);
        let _ = GetClientRect(list, &mut client);
        // Also right of the last column, should the list be wider than its columns.
        bounds.right = bounds.right.max(client.right);
        FillRect(hdc, &bounds, background);

        let (mut cx, mut cy) = (0, 0);
        if !images.is_invalid()
            && item.iImage >= 0
            && ImageList_GetIconSize(images, Some(&mut cx), Some(&mut cy)).as_bool()
            && let Some(icon) = icon_rect(list, row)
        {
            // A dimmed icon is half the row's color.
            let style = if item.state.0 & LVIS_CUT.0 != 0 {
                ILD_TRANSPARENT | ILD_BLEND50
            } else {
                ILD_TRANSPARENT
            };
            let _ = ImageList_DrawEx(
                images,
                item.iImage,
                hdc,
                icon.left + (icon.right - icon.left - cx) / 2,
                icon.top + (icon.bottom - icon.top - cy) / 2,
                0,
                0,
                COLORREF(CLR_NONE as u32),
                color,
                style,
            );
        }

        let font = send(list, WM_GETFONT, 0, 0);
        if font != 0 {
            SelectObject(hdc, HGDIOBJ(font as _));
        }
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, cd.clrText);
        let mut buf = [0u16; 520];
        for column in 0..columns {
            let Some(mut cell) = cell_rect(list, row, column, true) else {
                continue;
            };
            let margin = if column == 0 {
                LABEL_TEXT_MARGIN
            } else {
                CELL_TEXT_MARGIN
            };
            cell.left += margin;
            cell.right -= margin;
            if cell.right <= cell.left {
                continue; // a column with no width, or with none left for text
            }
            let mut text = LVITEMW {
                iSubItem: column as i32,
                pszText: PWSTR(buf.as_mut_ptr()),
                cchTextMax: buf.len() as i32,
                ..Default::default()
            };
            let len = send(list, LVM_GETITEMTEXTW, row, &mut text as *mut _ as isize);
            let len = (len.max(0) as usize).min(buf.len() - 1);
            if len == 0 {
                continue;
            }
            let mut col = LVCOLUMNW {
                mask: LVCF_FMT,
                ..Default::default()
            };
            send(list, LVM_GETCOLUMNW, column, &mut col as *mut _ as isize);
            let align = if col.fmt.0 & LVCFMT_RIGHT.0 != 0 {
                DT_RIGHT
            } else {
                DT_LEFT
            };
            // The owner may have handed out a buffer of its own for the text.
            let units = std::slice::from_raw_parts_mut(text.pszText.0, len);
            DrawTextW(
                hdc,
                units,
                &mut cell,
                align | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
        }
        let _ = RestoreDC(hdc, saved);
    }
}

/// The lines between the columns of a list: one pixel wide at the right end of every
/// header item that has a width, where a header has its divider, from `top` to `bottom`.
/// `items`: the header items, in the coordinates the lines are wanted in.
fn column_lines(items: &[RECT], top: i32, bottom: i32) -> Vec<RECT> {
    let wide = items.iter().filter(|rc| rc.right > rc.left);
    wide.map(|rc| RECT {
        left: rc.right - 1,
        top,
        right: rc.right,
        bottom,
    })
    .collect()
}

/// Draws the lines between the columns of a list, from its header down to its bottom,
/// leaving out its selected row. For CDDS_POSTPAINT of a dark list whose Windows draws no
/// such lines (`DarkMode::dark_list_rows`); the dark list of Windows 11 has its own.
pub fn draw_column_lines(list: HWND, hdc: HDC, brush: HBRUSH) {
    let hdr = header(list);
    let count = send(hdr, HDM_GETITEMCOUNT, 0, 0).max(0) as usize;
    let mut client = RECT::default();
    let mut place = RECT::default();
    // SAFETY: valid HWNDs and out RECTs; a RECT is two POINTs. `hdc` is the list's paint
    // DC, given to its custom draw; its state is saved and restored around the drawing.
    // The caller's brush outlives this call.
    unsafe {
        if GetClientRect(list, &mut client).is_err() || GetWindowRect(hdr, &mut place).is_err() {
            return;
        }
        // The header in the list's coordinates: it moves with the horizontal scrolling.
        let corners = std::slice::from_raw_parts_mut(&mut place as *mut RECT as *mut POINT, 2);
        MapWindowPoints(None, Some(list), corners);
        let items: Vec<RECT> = (0..count)
            .filter_map(|i| {
                let mut rc = RECT::default();
                (send(hdr, HDM_GETITEMRECT, i, &mut rc as *mut _ as isize) != 0).then_some(rc)
            })
            .map(|rc| RECT {
                left: rc.left + place.left,
                right: rc.right + place.left,
                ..rc
            })
            .collect();
        let saved = SaveDC(hdc);
        let mut row = -1;
        loop {
            row = send(list, LVM_GETNEXTITEM, row as usize, LVNI_SELECTED as isize);
            if row < 0 {
                break;
            }
            let mut rc = RECT {
                left: LVIR_BOUNDS as i32,
                ..Default::default()
            };
            if send(
                list,
                LVM_GETITEMRECT,
                row as usize,
                &mut rc as *mut _ as isize,
            ) != 0
            {
                ExcludeClipRect(hdc, client.left, rc.top, client.right, rc.bottom);
            }
        }
        for line in column_lines(&items, place.bottom.max(client.top), client.bottom) {
            FillRect(hdc, &line, brush);
        }
        let _ = RestoreDC(hdc, saved);
    }
}

/// Moves the divider at the right end of a header item Windows has painted one pixel to
/// the left, for CDDS_ITEMPOSTPAINT of that item. The dark list of Windows 11 draws the
/// lines between its columns one pixel left of where its header has its dividers
/// (`DarkMode::dark_list_rows`); this puts the two in one line.
pub fn align_header_divider(cd: &NMCUSTOMDRAW) {
    let rc = cd.rc;
    if rc.right - rc.left < 4 {
        return; // no room for a divider, its new place and background to take from
    }
    let height = rc.bottom - rc.top;
    // SAFETY: `cd.hdc` is the header's paint DC for this item, given to its custom draw;
    // source and destination are inside the item just painted.
    unsafe {
        let hdc = cd.hdc;
        let _ = BitBlt(
            hdc,
            rc.right - 2,
            rc.top,
            1,
            height,
            Some(hdc),
            rc.right - 1,
            rc.top,
            SRCCOPY,
        );
        let _ = BitBlt(
            hdc,
            rc.right - 1,
            rc.top,
            1,
            height,
            Some(hdc),
            rc.right - 3,
            rc.top,
            SRCCOPY,
        );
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
        } else if theme.is_dark {
            // No dark style to ask for, and the light highlight the "Explorer" style
            // puts under the mouse has no place on a dark list.
            let _ = SetWindowTheme(hwnd, PCWSTR::null(), PCWSTR::null());
            let _ = SetWindowTheme(hdr, PCWSTR::null(), PCWSTR::null());
        } else {
            let _ = SetWindowTheme(hwnd, w!("Explorer"), PCWSTR::null());
            let _ = SetWindowTheme(hdr, PCWSTR::null(), PCWSTR::null());
        }
    }
    send(hwnd, WM_SETFONT, theme.list_font.0 as usize, 1);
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

    #[test]
    fn the_ext_title_fits_its_zone_in_a_large_list_font() {
        let fonts = sc_core::settings::Fonts {
            list: sc_core::settings::FontSpec::parse("Arial,20"),
            mono: None,
        };
        let theme = Theme::styled(true, 96, &fonts, &Default::default());
        let room = ext_zone_width(theme.column_dpi) - 2 * scale(HEADER_TEXT_MARGIN, 96);
        assert!(crate::theme::text_width(theme.list_font, "Ext") <= room);
        assert_eq!(ext_zone_width(96), EXT_ZONE_WIDTH);
    }

    fn icon(size: i32) -> RECT {
        RECT {
            left: 100,
            top: 40,
            right: 100 + size,
            bottom: 40 + size,
        }
    }

    // ----- the selected row, as a real list paints it ---------------------------------

    use std::cell::Cell;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, GetDC, GetPixel, ReleaseDC,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;

    const LIST_BG: u32 = 0x0019_1919;
    const ROW_BG: u32 = 0x0040_3020;
    const TEXT: u32 = 0x00E0_E0E0;
    /// PRF_CLIENT | PRF_ERASEBKGND.
    const PRINT_CLIENT: isize = 0x4 | 0x8;

    thread_local! {
        /// The color the test's window has `draw_selected_row` paint the selected row
        /// on. None: the row is left to the list.
        static OWN: Cell<Option<u32>> = const { Cell::new(None) };
        /// The color the test's window has `draw_column_lines` draw the lines between
        /// the columns in. None: no lines.
        static LINES: Cell<Option<u32>> = const { Cell::new(None) };
    }

    fn cell_text(column: i32) -> &'static str {
        ["A name", "ext", "1,234,567", "2026-12-21 10:00", "-a--"][column as usize]
    }

    /// Stands in for the main window: texts and an icon for every row, the colors of a
    /// dark theme, and `draw_selected_row` for the selected row where the test asks.
    unsafe extern "system" fn parent_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: WM_NOTIFY carries an NMHDR; LVN_GETDISPINFOW an NMLVDISPINFOW, whose
        // text buffer holds cchTextMax units; NM_CUSTOMDRAW of a list an NMLVCUSTOMDRAW.
        unsafe {
            if msg != WM_NOTIFY {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let code = (*(lparam.0 as *const NMHDR)).code;
            if code == LVN_GETDISPINFOW {
                let item = &mut (*(lparam.0 as *mut NMLVDISPINFOW)).item;
                if item.mask.contains(LVIF_TEXT) && item.cchTextMax > 0 {
                    let text: Vec<u16> = cell_text(item.iSubItem).encode_utf16().collect();
                    let len = text.len().min(item.cchTextMax as usize - 1);
                    let out = std::slice::from_raw_parts_mut(item.pszText.0, len + 1);
                    out[..len].copy_from_slice(&text[..len]);
                    out[len] = 0;
                }
                if item.mask.contains(LVIF_IMAGE) {
                    item.iImage = 0;
                }
            } else if code == NM_CUSTOMDRAW {
                let cd = &mut *(lparam.0 as *mut NMLVCUSTOMDRAW);
                if cd.nmcd.dwDrawStage == CDDS_PREPAINT {
                    let after = LINES.get().map_or(0, |_| CDRF_NOTIFYPOSTPAINT);
                    return LRESULT((CDRF_NOTIFYITEMDRAW | after) as isize);
                }
                if cd.nmcd.dwDrawStage == CDDS_POSTPAINT
                    && let Some(color) = LINES.get()
                {
                    let brush = CreateSolidBrush(COLORREF(color));
                    draw_column_lines(cd.nmcd.hdr.hwndFrom, cd.nmcd.hdc, brush);
                    let _ = DeleteObject(HGDIOBJ(brush.0));
                }
                if cd.nmcd.dwDrawStage == CDDS_ITEMPREPAINT {
                    cd.clrText = COLORREF(TEXT);
                    cd.clrTextBk = COLORREF(LIST_BG);
                    if let Some(color) = OWN.get()
                        && is_selected(cd.nmcd.hdr.hwndFrom, cd.nmcd.dwItemSpec)
                    {
                        let brush = CreateSolidBrush(COLORREF(color));
                        draw_selected_row(cd, brush, COLORREF(color));
                        let _ = DeleteObject(HGDIOBJ(brush.0));
                        return LRESULT(CDRF_SKIPDEFAULT as isize);
                    }
                }
            }
            LRESULT(0)
        }
    }

    /// Every pixel of the third row of a list of six rows, as the list paints it, row
    /// by row of pixels. The list is set up as the panels' lists are for the dark theme
    /// where Windows has no dark list. `selected`: the third row is the selected one
    /// (otherwise the last row is); `own`: see `OWN`.
    fn painted_row(selected: bool, own: Option<u32>) -> (Vec<u32>, usize) {
        static CLASS: std::sync::Once = std::sync::Once::new();
        let class = w!("RustCommander.TestListParent");
        let (width, height) = (500, 200);
        OWN.set(own);
        // SAFETY: plain window and GDI calls on the test's own thread; everything made
        // here is destroyed or deleted before returning.
        unsafe {
            let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            CLASS.call_once(|| {
                let _ = InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                    dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                    dwICC: ICC_LISTVIEW_CLASSES,
                });
                RegisterClassExW(&WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(parent_proc),
                    hInstance: hinstance,
                    lpszClassName: class,
                    ..Default::default()
                });
            });
            let parent = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                600,
                300,
                None,
                None,
                Some(hinstance),
                None,
            )
            .unwrap();
            let theme = Theme::new(true, 96);
            let list = create(parent, 1, hinstance, &theme).unwrap();
            // The undocumented dark mode turned off: as on a Windows without it.
            apply_theme(list, &theme, &DarkMode::new(false));
            let images = ImageList_Create(16, 16, ILC_COLOR32 | ILC_MASK, 1, 0);
            assert!(!images.is_invalid());
            ImageList_ReplaceIcon(images, -1, LoadIconW(None, IDI_APPLICATION).unwrap());
            set_image_list(list, images);
            let _ = MoveWindow(list, 0, 0, width, height, false);
            fit_columns(list, 96, false);
            set_count(list, 6, false);
            set_cursor(list, if selected { 2 } else { 5 });

            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, width, height);
            ReleaseDC(None, screen);
            let old = SelectObject(dc, HGDIOBJ(bitmap.0));
            send(list, WM_PRINTCLIENT, dc.0 as usize, PRINT_CLIENT);
            let mut rc = RECT {
                left: LVIR_BOUNDS as i32,
                ..Default::default()
            };
            assert_ne!(
                send(list, LVM_GETITEMRECT, 2, &mut rc as *mut _ as isize),
                0
            );
            let columns = rc.left.max(0)..rc.right.min(width);
            let pixels = (rc.top..rc.bottom)
                .flat_map(|y| columns.clone().map(move |x| (x, y)))
                .map(|(x, y)| GetPixel(dc, x, y).0)
                .collect();
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(dc);
            let _ = DestroyWindow(parent);
            let _ = ImageList_Destroy(Some(images));
            (pixels, columns.len())
        }
    }

    /// Where two paintings of a row differ: (x, y, one, other) of the first few pixels.
    fn differences(a: &[u32], b: &[u32], width: usize) -> Vec<(usize, usize, u32, u32)> {
        let all = a.iter().zip(b).enumerate();
        let differing = all.filter(|(_, (a, b))| a != b);
        differing
            .map(|(i, (a, b))| (i % width, i / width, *a, *b))
            .take(12)
            .collect()
    }

    #[test]
    fn by_itself_a_list_paints_its_selected_row_in_light_system_colors() {
        // What made the cursor row of a dark panel nearly white before Windows 10 1903.
        let (system, _) = painted_row(true, None);
        let dark = system.iter().filter(|c| **c == LIST_BG).count();
        assert!(dark < system.len() / 4, "{dark} of {}", system.len());
    }

    #[test]
    fn the_row_painted_here_is_the_row_the_list_paints() {
        // On the list's own background `draw_selected_row` gives, to the pixel, the row
        // the list paints while it is not selected: icon, texts, margins, alignment.
        let (native, width) = painted_row(false, None);
        let (own, _) = painted_row(true, Some(LIST_BG));
        assert!(native.contains(&TEXT), "there is text to compare");
        assert_eq!(
            differences(&native, &own, width),
            [],
            "(x, y, the list's, ours)"
        );
    }

    #[test]
    fn a_selected_row_is_painted_on_the_color_asked_for() {
        let (own, _) = painted_row(true, Some(ROW_BG));
        // No pixel of the list's background or of a system selection color is left:
        // what is not the row's color is text or icon, on it.
        let on_color = own.iter().filter(|c| **c == ROW_BG).count();
        assert!(on_color > own.len() / 2, "{on_color} of {}", own.len());
        assert!(own.iter().all(|c| *c != LIST_BG && *c != 0x00F0_F0F0));
        assert!(own.contains(&TEXT));
    }

    #[test]
    fn a_line_stands_at_the_right_end_of_every_column_that_has_a_width() {
        let item = |left, right| RECT {
            left,
            top: 0,
            right,
            bottom: 22,
        };
        // The second column has no width (Ext while extensions follow the name).
        let items = [item(-30, 120), item(120, 120), item(120, 200)];
        let lines = column_lines(&items, 22, 300);
        let at: Vec<_> = lines.iter().map(|l| (l.left, l.right)).collect();
        assert_eq!(at, [(119, 120), (199, 200)]);
        assert!(lines.iter().all(|l| l.top == 22 && l.bottom == 300));
    }

    #[test]
    fn the_lines_between_the_columns_cross_every_row_but_the_selected_one() {
        const LINE: u32 = 0x0030_5070;
        LINES.set(Some(LINE));
        let (plain, width) = painted_row(false, None);
        let (cursor, _) = painted_row(true, Some(ROW_BG));
        LINES.set(None);
        let height = plain.len() / width;
        let lines = |row: &[u32]| row.iter().filter(|c| **c == LINE).count();
        // One pixel wide, the whole height of the row, one for each of the columns.
        assert_eq!(lines(&plain), COLUMNS.len() * height);
        assert_eq!(lines(&cursor), 0);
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

    #[test]
    fn a_sort_arrow_is_a_triangle_in_the_middle_of_its_item() {
        let item = RECT {
            left: 100,
            top: 0,
            right: 201,
            bottom: 22,
        };
        for dpi in [96, 120, 144, 192] {
            let up = sort_arrow_rows(item, true, dpi);
            let down = sort_arrow_rows(item, false, dpi);
            assert_eq!(up.len(), down.len());
            let width = |r: &RECT| r.right - r.left;
            // Ascending: a point on top that widens by a pixel each side per row.
            assert_eq!(width(&up[0]), 1, "dpi {dpi}");
            for pair in up.windows(2) {
                assert_eq!(width(&pair[1]), width(&pair[0]) + 2);
                assert_eq!(pair[1].top, pair[0].bottom);
            }
            // Descending: the same rows, the other way up.
            let widths = |rows: &[RECT]| rows.iter().map(width).collect::<Vec<_>>();
            let mut flipped = widths(&down);
            flipped.reverse();
            assert_eq!(widths(&up), flipped);
            for r in up.iter().chain(&down) {
                assert_eq!(r.left + r.right, item.left + item.right, "centred");
                assert!(r.top >= item.top && r.bottom <= item.bottom);
            }
        }
    }
}
