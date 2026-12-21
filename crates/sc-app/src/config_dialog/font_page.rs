//! The Font page: the font of the file lists and the monospace font, each shown in its own
//! look, with a button for Windows' font dialog and one for the default. The chosen fonts
//! are on no control: they are in the frame's draft.

use super::Values;
use super::frame::draft;
use super::pages::note;
use crate::dialog::{BUTTON, STATIC, TemplateItem, item_hwnd, set_item_text};
use crate::theme::{DEFAULT_MONO, default_list_font, font_from, logfont, mono_font, usable};
use crate::util::center_on_owner;
use sc_core::settings::{FontSpec, Fonts};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, HGDIOBJ};
use windows::Win32::UI::Controls::Dialogs::{
    CF_ENABLEHOOK, CF_FIXEDPITCHONLY, CF_FORCEFONTEXIST, CF_INITTOLOGFONTSTRUCT, CF_LIMITSIZE,
    CF_NOVERTFONTS, CF_SCREENFONTS, CHOOSEFONTW, ChooseFontW,
};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::WindowsAndMessaging::*;

const ID_LIST_SAMPLE: i32 = 760;
const ID_LIST_CHANGE: i32 = 761;
const ID_LIST_DEFAULT: i32 = 762;
const ID_MONO_SAMPLE: i32 = 763;
const ID_MONO_CHANGE: i32 = 764;
const ID_MONO_DEFAULT: i32 = 765;
const ID_LIST_HEAD: i32 = 766;
const ID_MONO_HEAD: i32 = 767;
const ID_NOTE: i32 = 768;

/// The buttons of the page, for the frame to theme.
pub(super) const BUTTONS: [i32; 4] = [
    ID_LIST_CHANGE,
    ID_LIST_DEFAULT,
    ID_MONO_CHANGE,
    ID_MONO_DEFAULT,
];

/// Static styles: the text in the middle of its box, cut with "...", with no mnemonics.
const SS_SAMPLE: u32 = 0x0200 | 0x4000 | 0x0080;
/// The largest size a sample is drawn at: more does not fit its box. The line names the size.
const SAMPLE_MAX: u32 = 16;

/// One of the two fonts.
#[derive(Clone, Copy)]
enum Which {
    List,
    Mono,
}

impl Which {
    fn of(self, fonts: &mut Fonts) -> &mut Option<FontSpec> {
        match self {
            Which::List => &mut fonts.list,
            Which::Mono => &mut fonts.mono,
        }
    }

    fn default(self, dpi: u32) -> FontSpec {
        match self {
            Which::List => default_list_font(dpi),
            Which::Mono => FontSpec {
                name: DEFAULT_MONO.0.to_string(),
                size: DEFAULT_MONO.1,
                bold: false,
                italic: false,
            },
        }
    }
}

pub(super) fn items() -> Vec<TemplateItem> {
    let block = |y: i16, head: i32, sample: i32, change: i32, default: i32| {
        [
            (0, [7, y, 256, 10], head, STATIC),
            (
                SS_SAMPLE | WS_BORDER.0,
                [7, y + 12, 150, 22],
                sample,
                STATIC,
            ),
            (WS_TABSTOP.0, [161, y + 16, 50, 14], change, BUTTON),
            (WS_TABSTOP.0, [213, y + 16, 50, 14], default, BUTTON),
        ]
    };
    let mut items = block(
        7,
        ID_LIST_HEAD,
        ID_LIST_SAMPLE,
        ID_LIST_CHANGE,
        ID_LIST_DEFAULT,
    )
    .to_vec();
    items.extend(block(
        51,
        ID_MONO_HEAD,
        ID_MONO_SAMPLE,
        ID_MONO_CHANGE,
        ID_MONO_DEFAULT,
    ));
    items.push(note(97, ID_NOTE));
    items
}

pub(super) fn init(p: HWND) {
    for (id, text) in [
        (ID_LIST_HEAD, "File list font:"),
        (ID_MONO_HEAD, "Viewer, compare and console font:"),
        (ID_LIST_CHANGE, "Change..."),
        (ID_MONO_CHANGE, "Change..."),
        (ID_LIST_DEFAULT, "Default"),
        (ID_MONO_DEFAULT, "Default"),
        (
            ID_NOTE,
            "Menus, bars, tabs and dialogs keep the Windows font.",
        ),
    ] {
        set_item_text(p, id, text);
    }
}

pub(super) fn load(p: HWND, v: &Values) {
    show(p, Which::List, v.fonts.list.as_ref());
    show(p, Which::Mono, v.fonts.mono.as_ref());
}

pub(super) fn store(p: HWND, v: &mut Values) {
    v.fonts = draft(p, |d| d.fonts.clone());
}

pub(super) fn message(p: HWND, msg: u32, wparam: WPARAM, _: LPARAM) -> Option<isize> {
    match msg {
        WM_COMMAND if (wparam.0 >> 16) as u32 == BN_CLICKED => {
            match (wparam.0 & 0xFFFF) as i32 {
                ID_LIST_CHANGE => change(p, Which::List),
                ID_MONO_CHANGE => change(p, Which::Mono),
                ID_LIST_DEFAULT => set(p, Which::List, None),
                ID_MONO_DEFAULT => set(p, Which::Mono, None),
                _ => return None,
            }
            Some(1)
        }
        WM_DESTROY => {
            for id in [ID_LIST_SAMPLE, ID_MONO_SAMPLE] {
                give_font(p, id, None);
            }
            None
        }
        _ => None,
    }
}

/// `Segoe UI, 11 pt, bold - report.pdf`
fn font_line(font: &FontSpec, sample: &str) -> String {
    let bold = if font.bold { ", bold" } else { "" };
    let italic = if font.italic { ", italic" } else { "" };
    format!("{}, {} pt{bold}{italic} - {sample}", font.name, font.size)
}

/// Asks for a font, starting from the one that is chosen now.
fn change(p: HWND, which: Which) {
    // SAFETY: valid HWND.
    let dpi = unsafe { GetDpiForWindow(p) };
    let default = which.default(dpi);
    let now = draft(p, |d| which.of(&mut d.fonts).clone());
    let fixed = matches!(which, Which::Mono);
    let start = usable(now.as_ref(), fixed).unwrap_or(&default);
    if let Some(font) = choose_font(p, start, fixed) {
        // The default chosen by hand is the default: the file holds what differs from it.
        set(p, which, (font != default).then_some(font));
    }
}

fn set(p: HWND, which: Which, font: Option<FontSpec>) {
    draft(p, |d| *which.of(&mut d.fonts) = font.clone());
    show(p, which, font.as_ref());
}

/// Names `font` in its sample, written in that font; with none, or one that is not
/// installed, the default, which is what the app shows then.
fn show(p: HWND, which: Which, font: Option<&FontSpec>) {
    // SAFETY: valid HWND.
    let dpi = unsafe { GetDpiForWindow(p) };
    let font = usable(font, matches!(which, Which::Mono));
    let named = font.cloned().unwrap_or_else(|| which.default(dpi));
    let drawn = FontSpec {
        size: named.size.min(SAMPLE_MAX),
        ..named.clone()
    };
    let (id, sample, look) = match which {
        Which::List => (ID_LIST_SAMPLE, "report.pdf", font_from(&drawn, dpi)),
        Which::Mono => {
            let look = mono_font(font.map(|_| &drawn), dpi, false, false);
            (
                ID_MONO_SAMPLE,
                "fn main() {}",
                (!look.is_invalid()).then_some(look),
            )
        }
    };
    give_font(p, id, look);
    set_item_text(p, id, &font_line(&named, sample));
}

/// Gives a sample its font, or that of the dialog, and deletes the one it had from us.
fn give_font(p: HWND, id: i32, font: Option<HFONT>) {
    let control = item_hwnd(p, id);
    // SAFETY: valid HWNDs. A font of the control that is not the dialog's was made by
    // `show` for it alone, and it has let go of it when it is deleted.
    unsafe {
        let of = |h: HWND| SendMessageW(h, WM_GETFONT, None, None).0;
        let (dialogs, old) = (of(p), of(control));
        let new = font.map_or(dialogs, |f| f.0 as isize);
        SendMessageW(
            control,
            WM_SETFONT,
            Some(WPARAM(new as usize)),
            Some(LPARAM(1)),
        );
        if old != 0 && old != dialogs && old != new {
            let _ = DeleteObject(HGDIOBJ(old as _));
        }
    }
}

/// What the user chose in Windows' font dialog, or None for Cancel.
fn choose_font(owner: HWND, start: &FontSpec, fixed_pitch: bool) -> Option<FontSpec> {
    // The dialog turns heights into points by the DPI of the system, not of the window.
    // SAFETY: no preconditions.
    let mut lf = logfont(start, unsafe { GetDpiForSystem() });
    let mut flags = CF_SCREENFONTS
        | CF_INITTOLOGFONTSTRUCT
        | CF_ENABLEHOOK
        | CF_FORCEFONTEXIST
        | CF_NOVERTFONTS
        | CF_LIMITSIZE;
    if fixed_pitch {
        flags |= CF_FIXEDPITCHONLY;
    }
    let mut cf = CHOOSEFONTW {
        lStructSize: size_of::<CHOOSEFONTW>() as u32,
        hwndOwner: owner,
        lpLogFont: &mut lf,
        Flags: flags,
        lpfnHook: Some(center_hook),
        nSizeMin: *FontSpec::SIZES.start() as i32,
        nSizeMax: *FontSpec::SIZES.end() as i32,
        ..Default::default()
    };
    // SAFETY: a complete CHOOSEFONTW; it and the LOGFONTW outlive the call, a modal loop
    // during which no reference to the frame's state is alive.
    if !unsafe { ChooseFontW(&mut cf) }.as_bool() {
        return None;
    }
    let (size, bold) = ((cf.iPointSize + 5) / 10, lf.lfWeight >= 600);
    let len = lf.lfFaceName.iter().position(|&c| c == 0).unwrap_or(32);
    let chosen = FontSpec {
        name: String::from_utf16_lossy(&lf.lfFaceName[..len]),
        size: size.max(0) as u32,
        bold,
        italic: lf.lfItalic != 0,
    };
    // Only what the settings file can give back.
    FontSpec::parse(&chosen.to_ini())
}

/// The hook of Windows' font and color dialogs: they open in the middle of our window.
pub(super) unsafe extern "system" fn center_hook(
    dlg: HWND,
    msg: u32,
    _: WPARAM,
    _: LPARAM,
) -> usize {
    crate::crash::guard((), || {
        if msg == WM_INITDIALOG {
            center_on_owner(dlg);
        }
    });
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_font_line_names_the_font_and_shows_a_sample() {
        let f = |s| FontSpec::parse(s).unwrap();
        assert_eq!(
            font_line(&f("Segoe UI,9"), "report.pdf"),
            "Segoe UI, 9 pt - report.pdf"
        );
        assert_eq!(
            font_line(&f("Cascadia Mono,10,bold,italic"), "fn main() {}"),
            "Cascadia Mono, 10 pt, bold, italic - fn main() {}"
        );
    }
}
