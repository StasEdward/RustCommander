//! The Color page: the theme, and nine colors of each theme as swatches that open Windows'
//! color dialog. The chosen colors are on no control: they are in the frame's draft.

use super::Values;
use super::font_page::center_hook;
use super::frame::{colors, draft};
use super::pages::{ROW, TOP, check_row, checked, field_label, note, send, set_check};
use crate::dialog::{BUTTON, COMBO, SS_NOTIFY, STATIC, TemplateItem, item_hwnd, set_item_text};
use crate::theme::{DARK, LIGHT, color_of, palette_with, rgb_of};
use sc_core::settings::{Colors, ThemeMode, set_color};
use std::cell::Cell;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, FillRect, FrameRect, HGDIOBJ, InvalidateRect,
};
use windows::Win32::UI::Controls::Dialogs::{
    CC_ENABLEHOOK, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, ChooseColorW,
};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_FOCUS};
use windows::Win32::UI::WindowsAndMessaging::*;

pub(super) const ID_THEME: i32 = 730;
pub(super) const ID_UNDOC: i32 = 731;
/// Whose colors the swatches show.
pub(super) const ID_WHOSE: i32 = 732;
pub(super) const ID_DEFAULTS: i32 = 733;
const ID_L_THEME: i32 = 735;
pub(super) const ID_L_UNDOC: i32 = 736;
const ID_N_UNDOC: i32 = 737;
const ID_L_WHOSE: i32 = 738;
const ID_L_WHOSE_END: i32 = 739;

/// The theme modes in the order of the combo box.
const MODES: [(ThemeMode, &str); 3] = [
    (ThemeMode::System, "Same as Windows"),
    (ThemeMode::Light, "Light"),
    (ThemeMode::Dark, "Dark"),
];

/// The colors of the page, down the first column and then the second: the swatch, its
/// label, the label's text, the color's name in the settings.
const SWATCHES: [(i32, i32, &str, &str); 9] = [
    (770, 780, "Background", "ListBg"),
    (771, 781, "Text", "ListText"),
    (772, 782, "Cursor and highlight", "ActiveBg"),
    (773, 783, "Highlighted text", "ActiveText"),
    (774, 784, "Marked files", "Marked"),
    (775, 785, "Mark on hidden files", "HiddenMark"),
    (776, 786, "Compare: only here", "CmpOnly"),
    (777, 787, "Compare: newer", "CmpNewer"),
    (778, 788, "Compare: differs", "CmpDiffers"),
];
/// Swatches in the first column.
const COLUMN: i16 = 5;

thread_local! {
    /// The colors the user has mixed in Windows' dialog, kept while the app runs.
    static CUSTOM: Cell<[COLORREF; 16]> = const { Cell::new([COLORREF(0xFFFFFF); 16]) };
}

pub(super) fn items() -> Vec<TemplateItem> {
    let list = CBS_DROPDOWNLIST as u32 | WS_TABSTOP.0;
    let mut items = vec![
        field_label(TOP, ID_L_THEME),
        (list | WS_VSCROLL.0, [50, TOP, 100, 60], ID_THEME, COMBO),
    ];
    items.extend(check_row(TOP + 18, ID_UNDOC, ID_L_UNDOC));
    items.extend([
        (0, [7, 46, 46, 10], ID_L_WHOSE, STATIC),
        (list, [54, 44, 44, 50], ID_WHOSE, COMBO),
        (0, [102, 46, 40, 10], ID_L_WHOSE_END, STATIC),
        (WS_TABSTOP.0, [193, 43, 70, 14], ID_DEFAULTS, BUTTON),
    ]);
    for (at, &(swatch, label, ..)) in (0i16..).zip(&SWATCHES) {
        let (x, y) = (7 + 131 * (at / COLUMN), 62 + ROW * (at % COLUMN));
        items.push((
            BS_OWNERDRAW as u32 | WS_TABSTOP.0,
            [x, y, 22, 10],
            swatch,
            BUTTON,
        ));
        items.push((SS_NOTIFY, [x + 26, y + 1, 98, 10], label, STATIC));
    }
    items.push(note(134, ID_N_UNDOC));
    items
}

pub(super) fn init(p: HWND) {
    for (id, text) in [
        (ID_L_THEME, "Theme:"),
        (ID_L_UNDOC, "Dark menus and scroll bars (undocumented API)"),
        (
            ID_N_UNDOC,
            "The dark menus option takes effect after a restart.",
        ),
        (ID_L_WHOSE, "Colors of the"),
        (ID_L_WHOSE_END, "theme:"),
        (ID_DEFAULTS, "Default colors"),
    ] {
        set_item_text(p, id, text);
    }
    for (_, label, text, _) in SWATCHES {
        set_item_text(p, label, text);
    }
    let fill = |id: i32, names: &[&str]| {
        for name in names {
            let w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            send(item_hwnd(p, id), CB_ADDSTRING, 0, w.as_ptr() as isize);
        }
    };
    fill(ID_THEME, &MODES.map(|m| m.1));
    fill(ID_WHOSE, &["Dark", "Light"]);
    // It starts on the theme the app is in, and stays where the user puts it.
    let row = usize::from(!colors(p).dark);
    send(item_hwnd(p, ID_WHOSE), CB_SETCURSEL, row, 0);
}

pub(super) fn load(p: HWND, v: &Values) {
    let at = MODES.iter().position(|m| m.0 == v.theme_mode).unwrap_or(0);
    send(item_hwnd(p, ID_THEME), CB_SETCURSEL, at, 0);
    set_check(p, ID_UNDOC, v.undocumented_dark_mode);
    repaint(p);
}

pub(super) fn store(p: HWND, v: &mut Values) {
    let at = send(item_hwnd(p, ID_THEME), CB_GETCURSEL, 0, 0);
    // Nothing chosen (CB_ERR): the mode stays.
    if let Some(mode) = usize::try_from(at).ok().and_then(|at| MODES.get(at)) {
        v.theme_mode = mode.0;
    }
    v.undocumented_dark_mode = checked(p, ID_UNDOC);
    v.colors = draft(p, |d| d.colors.clone());
}

pub(super) fn message(p: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
    let id = (wparam.0 & 0xFFFF) as i32;
    match msg {
        WM_COMMAND => {
            let code = (wparam.0 >> 16) as u32;
            if id == ID_WHOSE && code == CBN_SELCHANGE {
                repaint(p);
            } else if id == ID_DEFAULTS && code == BN_CLICKED {
                let dark = shows_dark(p);
                draft(p, |d| d.colors.of_mut(dark).clear());
                repaint(p);
            } else if code == BN_CLICKED // a click on a label has the same code
                && let Some(swatch) = SWATCHES.iter().find(|s| s.0 == id || s.1 == id)
            {
                change(p, swatch.3);
            } else {
                return None;
            }
            Some(1)
        }
        WM_DRAWITEM => {
            let swatch = SWATCHES.iter().find(|s| s.0 == id)?;
            // SAFETY: for WM_DRAWITEM lparam points to a DRAWITEMSTRUCT for this call.
            draw(p, swatch.3, unsafe {
                &*(lparam.0 as *const DRAWITEMSTRUCT)
            });
            Some(1)
        }
        _ => None,
    }
}

/// Whether the swatches show the colors of the dark theme.
fn shows_dark(p: HWND) -> bool {
    send(item_hwnd(p, ID_WHOSE), CB_GETCURSEL, 0, 0) == 0
}

/// What a swatch shows: the color set for that theme, else the built-in one.
fn shown(colors: &Colors, dark: bool, name: &str) -> COLORREF {
    let built_in = if dark { DARK } else { LIGHT };
    color_of(&palette_with(built_in, colors.of(dark)), name).unwrap_or_default()
}

/// Sets a color of one theme. The built-in one is no color set: the file holds what differs.
fn put(colors: &mut Colors, dark: bool, name: &str, color: COLORREF) {
    let set = colors.of_mut(dark);
    if color_of(if dark { &DARK } else { &LIGHT }, name) == Some(color) {
        set.retain(|c| c.0 != name);
    } else {
        set_color(set, name, rgb_of(color));
    }
}

fn change(p: HWND, name: &str) {
    let dark = shows_dark(p);
    let now = draft(p, |d| shown(&d.colors, dark, name));
    if let Some(color) = choose_color(p, now)
        && color != now
    {
        draft(p, |d| put(&mut d.colors, dark, name, color));
        repaint(p);
    }
}

fn repaint(p: HWND) {
    for (swatch, ..) in SWATCHES {
        // SAFETY: valid HWND.
        unsafe {
            let _ = InvalidateRect(Some(item_hwnd(p, swatch)), None, false);
        }
    }
}

/// Paints a swatch: its color in a frame, a thicker one when it has the focus.
fn draw(p: HWND, name: &str, d: &DRAWITEMSTRUCT) {
    let dark = shows_dark(p);
    let color = draft(p, |v| shown(&v.colors, dark, name));
    let dialog = colors(p);
    let mut rc = d.rcItem;
    // SAFETY: the DC is the button's for this message; the brushes are deleted here.
    unsafe {
        let [fill, edge, gap] = [color, dialog.text, dialog.bg].map(|c| CreateSolidBrush(c));
        FillRect(d.hDC, &rc, fill);
        let mut frame = |brush| {
            FrameRect(d.hDC, &rc, brush);
            rc.left += 1;
            rc.top += 1;
            rc.right -= 1;
            rc.bottom -= 1;
        };
        frame(edge);
        if d.itemState.0 & ODS_FOCUS.0 != 0 {
            frame(edge);
            frame(gap);
        }
        for brush in [fill, edge, gap] {
            let _ = DeleteObject(HGDIOBJ(brush.0));
        }
    }
}

/// What the user chose in Windows' color dialog, or None for Cancel.
fn choose_color(owner: HWND, start: COLORREF) -> Option<COLORREF> {
    let mut custom = CUSTOM.get();
    let mut cc = CHOOSECOLORW {
        lStructSize: size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: owner,
        rgbResult: start,
        lpCustColors: custom.as_mut_ptr(),
        Flags: CC_RGBINIT | CC_FULLOPEN | CC_ENABLEHOOK,
        lpfnHook: Some(center_hook),
        ..Default::default()
    };
    // SAFETY: a complete CHOOSECOLORW; it and the 16 custom colors outlive the call, a modal
    // loop during which no reference to the frame's state is alive.
    let chosen = unsafe { ChooseColorW(&mut cc) }.as_bool();
    CUSTOM.set(custom);
    chosen.then_some(cc.rgbResult)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::colorref;

    #[test]
    fn the_nine_colors_of_the_page_are_palette_fields() {
        let of = |text: &str| SWATCHES.iter().find(|s| s.2 == text).unwrap().3;
        for (text, name) in [
            ("Background", "ListBg"),
            ("Text", "ListText"),
            ("Cursor and highlight", "ActiveBg"),
            ("Highlighted text", "ActiveText"),
            ("Marked files", "Marked"),
            ("Mark on hidden files", "HiddenMark"),
            ("Compare: only here", "CmpOnly"),
            ("Compare: newer", "CmpNewer"),
            ("Compare: differs", "CmpDiffers"),
        ] {
            assert_eq!(of(text), name);
            assert!(color_of(&DARK, name).is_some(), "{name}");
        }
    }

    #[test]
    fn a_swatch_shows_the_set_color_or_the_built_in_one() {
        let colors = Colors {
            dark: vec![("Marked", 0x112233)],
            light: vec![],
        };
        assert_eq!(shown(&colors, true, "Marked"), colorref(0x112233));
        assert_eq!(shown(&colors, false, "Marked"), LIGHT.marked);
        assert_eq!(shown(&colors, true, "ListBg"), DARK.list_bg);
    }

    #[test]
    fn the_built_in_color_chosen_by_hand_is_no_color_set() {
        let mut colors = Colors::default();
        put(&mut colors, true, "Marked", colorref(0x112233));
        assert_eq!(colors.dark, vec![("Marked", 0x112233)]);
        put(&mut colors, true, "Marked", DARK.marked);
        assert_eq!(colors, Colors::default());
    }
}
