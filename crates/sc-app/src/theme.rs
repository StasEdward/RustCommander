//! Theme: palette plus the GDI objects built from it for one DPI.
//!
//! One `Theme` is owned by the main window. On a theme or DPI change a new one is built
//! and the old one is dropped (which deletes its GDI objects).

use crate::util::{scale, wide};
use sc_core::settings::{ColorSet, Colors, FontSpec, Fonts};
use windows::Win32::Foundation::{COLORREF, LPARAM, SIZE};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontIndirectW, CreateFontW, CreateSolidBrush,
    DEFAULT_CHARSET, DEFAULT_GUI_FONT, DeleteObject, EnumFontFamiliesExW, FF_MODERN, FIXED_PITCH,
    FW_BOLD, FW_NORMAL, GetDC, GetStockObject, GetTextExtentPoint32W, HBRUSH, HFONT, HGDIOBJ,
    LOGFONTW, OUT_DEFAULT_PRECIS, ReleaseDC, SelectObject, TEXTMETRICW,
};
use windows::Win32::UI::HiDpi::SystemParametersInfoForDpi;
use windows::Win32::UI::WindowsAndMessaging::{NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS};
use windows::core::PCWSTR;

pub const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub window_bg: COLORREF,
    pub panel_bg: COLORREF,
    pub splitter: COLORREF,
    pub status_bg: COLORREF,
    pub text: COLORREF,
    pub text_dim: COLORREF,
    /// File list background and text.
    pub list_bg: COLORREF,
    pub list_text: COLORREF,
    /// Text of marked (selected with Insert/Space) entries.
    pub marked: COLORREF,
    /// The "!" on the icon of a hidden or system entry.
    pub hidden_mark: COLORREF,
    /// Path bar of the active panel.
    pub active_bg: COLORREF,
    pub active_text: COLORREF,
    /// Folder compare (Shift+F2): only on this side, newer here, same time other size.
    pub cmp_only: COLORREF,
    pub cmp_newer: COLORREF,
    pub cmp_differs: COLORREF,
    /// File compare (Ctrl+Shift+F3): backgrounds of removed / added / changed lines and
    /// of the gap opposite a line that is only on one side.
    pub diff_removed: COLORREF,
    pub diff_added: COLORREF,
    pub diff_changed: COLORREF,
    pub diff_gap: COLORREF,
    /// Scroll bars the app paints itself (`listscroll`): the track, and the thumb at
    /// rest, under the mouse and while dragged.
    pub scroll_track: COLORREF,
    pub scroll_thumb: COLORREF,
    pub scroll_thumb_hot: COLORREF,
    pub scroll_thumb_pressed: COLORREF,
    /// Derived, with no name in the settings (see [`palette_with`]): dim text on the list
    /// background, the cursor row of the panel without the keyboard, and the text on the
    /// diff backgrounds.
    pub list_dim: COLORREF,
    pub idle_bg: COLORREF,
    pub diff_text: COLORREF,
    /// Errors on the bars: the built-in red of the theme, whatever the user made of `marked`.
    pub error: COLORREF,
}

pub const LIGHT: Palette = Palette {
    window_bg: rgb(0xF3, 0xF3, 0xF3),
    panel_bg: rgb(0xFF, 0xFF, 0xFF),
    splitter: rgb(0xD0, 0xD0, 0xD0),
    status_bg: rgb(0xE8, 0xE8, 0xE8),
    text: rgb(0x1A, 0x1A, 0x1A),
    text_dim: rgb(0x60, 0x60, 0x60),
    list_bg: rgb(0xFF, 0xFF, 0xFF),
    list_text: rgb(0x1A, 0x1A, 0x1A),
    marked: rgb(0xD0, 0x10, 0x10),
    hidden_mark: rgb(0xD0, 0x10, 0x10),
    active_bg: rgb(0x00, 0x5F, 0xB8),
    active_text: rgb(0xFF, 0xFF, 0xFF),
    cmp_only: rgb(0x00, 0x5A, 0xC8),
    cmp_newer: rgb(0x10, 0x7C, 0x10),
    cmp_differs: rgb(0xC0, 0x50, 0x00),
    diff_removed: rgb(0xFF, 0xDD, 0xDD),
    diff_added: rgb(0xDD, 0xF5, 0xDD),
    diff_changed: rgb(0xFF, 0xF0, 0xC0),
    diff_gap: rgb(0xEE, 0xEE, 0xEE),
    scroll_track: rgb(0xF0, 0xF0, 0xF0),
    scroll_thumb: rgb(0xC1, 0xC1, 0xC1),
    scroll_thumb_hot: rgb(0xA6, 0xA6, 0xA6),
    scroll_thumb_pressed: rgb(0x78, 0x78, 0x78),
    list_dim: rgb(0x60, 0x60, 0x60),
    idle_bg: rgb(0xD0, 0xD0, 0xD0),
    diff_text: rgb(0x1A, 0x1A, 0x1A),
    error: rgb(0xD0, 0x10, 0x10),
};

pub const DARK: Palette = Palette {
    window_bg: rgb(0x20, 0x20, 0x20),
    panel_bg: rgb(0x19, 0x19, 0x19),
    splitter: rgb(0x3A, 0x3A, 0x3A),
    status_bg: rgb(0x2B, 0x2B, 0x2B),
    text: rgb(0xE6, 0xE6, 0xE6),
    text_dim: rgb(0x9A, 0x9A, 0x9A),
    list_bg: rgb(0x19, 0x19, 0x19),
    list_text: rgb(0xE0, 0xE0, 0xE0),
    marked: rgb(0xFF, 0x70, 0x70),
    hidden_mark: rgb(0xFF, 0x4A, 0x4A),
    active_bg: rgb(0x1F, 0x4E, 0x79),
    active_text: rgb(0xFF, 0xFF, 0xFF),
    cmp_only: rgb(0x5C, 0xB8, 0xFF),
    cmp_newer: rgb(0x6C, 0xCB, 0x5F),
    cmp_differs: rgb(0xFF, 0xB4, 0x54),
    diff_removed: rgb(0x4B, 0x1E, 0x1E),
    diff_added: rgb(0x1E, 0x40, 0x1E),
    diff_changed: rgb(0x45, 0x3A, 0x10),
    diff_gap: rgb(0x26, 0x26, 0x26),
    scroll_track: rgb(0x24, 0x24, 0x24),
    scroll_thumb: rgb(0x4D, 0x4D, 0x4D),
    scroll_thumb_hot: rgb(0x6A, 0x6A, 0x6A),
    scroll_thumb_pressed: rgb(0x8A, 0x8A, 0x8A),
    list_dim: rgb(0x9A, 0x9A, 0x9A),
    idle_bg: rgb(0x3A, 0x3A, 0x3A),
    diff_text: rgb(0xE0, 0xE0, 0xE0),
    error: rgb(0xFF, 0x70, 0x70),
};

/// 0xRRGGBB, as the settings keep colors, as a COLORREF.
pub const fn colorref(rgb_value: u32) -> COLORREF {
    rgb(
        (rgb_value >> 16) as u8,
        (rgb_value >> 8) as u8,
        rgb_value as u8,
    )
}

/// The reverse of [`colorref`].
pub const fn rgb_of(color: COLORREF) -> u32 {
    (color.0 & 0xFF) << 16 | (color.0 & 0xFF00) | (color.0 >> 16 & 0xFF)
}

/// The palette field that goes by `name` (one of `COLOR_NAMES`) in the settings.
fn field<'a>(p: &'a mut Palette, name: &str) -> Option<&'a mut COLORREF> {
    Some(match name {
        "WindowBg" => &mut p.window_bg,
        "PanelBg" => &mut p.panel_bg,
        "Splitter" => &mut p.splitter,
        "StatusBg" => &mut p.status_bg,
        "Text" => &mut p.text,
        "TextDim" => &mut p.text_dim,
        "ListBg" => &mut p.list_bg,
        "ListText" => &mut p.list_text,
        "Marked" => &mut p.marked,
        "HiddenMark" => &mut p.hidden_mark,
        "ActiveBg" => &mut p.active_bg,
        "ActiveText" => &mut p.active_text,
        "CmpOnly" => &mut p.cmp_only,
        "CmpNewer" => &mut p.cmp_newer,
        "CmpDiffers" => &mut p.cmp_differs,
        "DiffRemoved" => &mut p.diff_removed,
        "DiffAdded" => &mut p.diff_added,
        "DiffChanged" => &mut p.diff_changed,
        "DiffGap" => &mut p.diff_gap,
        "ScrollTrack" => &mut p.scroll_track,
        "ScrollThumb" => &mut p.scroll_thumb,
        "ScrollThumbHot" => &mut p.scroll_thumb_hot,
        "ScrollThumbPressed" => &mut p.scroll_thumb_pressed,
        _ => return None,
    })
}

/// `base` with the colors of `set` laid over it. What is shown on the list background but
/// was made for the built-in one is derived from the user's, to stay readable on it, unless
/// it was set too.
pub fn palette_with(base: Palette, set: &ColorSet) -> Palette {
    let mut p = base;
    for (name, value) in set {
        if let Some(color) = field(&mut p, name) {
            *color = colorref(*value);
        }
    }
    p.error = base.marked;
    let is_set = |name: &str| set.iter().any(|c| c.0 == name);
    let own_list = (p.list_bg, p.list_text) != (base.list_bg, base.list_text);
    if is_set("TextDim") {
        p.list_dim = p.text_dim;
    } else if own_list {
        p.list_dim = mix(p.list_bg, p.list_text, 60);
    }
    if own_list {
        p.idle_bg = mix(p.list_bg, p.list_text, 20);
    } else {
        p.idle_bg = p.splitter;
    }
    let bands = ["DiffRemoved", "DiffAdded", "DiffChanged", "DiffGap"];
    if bands.into_iter().any(is_set) {
        p.diff_text = p.list_text;
    }
    p
}

/// `a` with `percent` of `b` in it.
fn mix(a: COLORREF, b: COLORREF, percent: u32) -> COLORREF {
    let (a, b) = (rgb_of(a), rgb_of(b));
    let part = |shift: u32| {
        let (a, b) = (a >> shift & 0xFF, b >> shift & 0xFF);
        (a * (100 - percent) + b * percent) / 100
    };
    colorref(part(16) << 16 | part(8) << 8 | part(0))
}

/// The color of the palette field named `name` (one of `COLOR_NAMES`).
pub fn color_of(palette: &Palette, name: &str) -> Option<COLORREF> {
    field(&mut { *palette }, name).map(|c| *c)
}

/// The background of code in the viewer: the status bar's, as long as the list background
/// is the built-in one; else that background with a little of its text color in it, so
/// that the text stays readable on it.
pub fn code_bg(p: &Palette) -> COLORREF {
    if p.list_bg == p.panel_bg {
        return p.status_bg;
    }
    mix(p.list_bg, p.list_text, 10)
}

/// The monospace font when none is chosen, as the Font page names it.
pub const DEFAULT_MONO: (&str, u32) = ("Consolas", 10);

/// The height for CreateFont of `size` points.
pub fn point_height(size: u32, dpi: u32) -> i32 {
    -(((size * dpi + 36) / 72) as i32)
}

/// The height of the monospace font. The default is 13 pixels at 96 DPI, scaled: its
/// 10 points would be another pixel at some scalings.
pub fn mono_height(spec: Option<&FontSpec>, dpi: u32) -> i32 {
    spec.map_or_else(|| -scale(13, dpi), |s| point_height(s.size, dpi))
}

/// The monospace font of the viewer, the compare window and the consoles, deleted by the
/// caller. `bold` and `italic` add to what the chosen font is.
pub fn mono_font(spec: Option<&FontSpec>, dpi: u32, bold: bool, italic: bool) -> HFONT {
    let name = wide(spec.map_or(DEFAULT_MONO.0, |s| &s.name));
    let bold = bold || spec.is_some_and(|s| s.bold);
    let italic = italic || spec.is_some_and(|s| s.italic);
    // SAFETY: plain font creation; the name is NUL-terminated and outlives the call.
    unsafe {
        CreateFontW(
            mono_height(spec, dpi),
            0,
            0,
            0,
            if bold { FW_BOLD.0 } else { FW_NORMAL.0 } as i32,
            u32::from(italic),
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            FIXED_PITCH.0 as u32 | FF_MODERN.0 as u32,
            PCWSTR(name.as_ptr()),
        )
    }
}

/// `spec` as Windows describes a font.
pub fn logfont(spec: &FontSpec, dpi: u32) -> LOGFONTW {
    let mut lf = LOGFONTW {
        lfHeight: point_height(spec.size, dpi),
        lfWeight: if spec.bold { FW_BOLD.0 } else { FW_NORMAL.0 } as i32,
        lfItalic: spec.italic.into(),
        lfCharSet: DEFAULT_CHARSET,
        lfQuality: CLEARTYPE_QUALITY,
        ..Default::default()
    };
    // The last unit stays 0: the terminator.
    let room = lf.lfFaceName.len() - 1;
    for (to, from) in lf.lfFaceName[..room]
        .iter_mut()
        .zip(spec.name.encode_utf16())
    {
        *to = from;
    }
    lf
}

/// A font made from `spec`, deleted by the caller; None if Windows cannot make it.
pub fn font_from(spec: &FontSpec, dpi: u32) -> Option<HFONT> {
    // SAFETY: a complete LOGFONTW that lives for the call.
    let font = unsafe { CreateFontIndirectW(&logfont(spec, dpi)) };
    (!font.is_invalid()).then_some(font)
}

/// `spec` if its font is installed (and, if `fixed`, monospace), else None: the default.
/// Windows itself would take some other font without a word.
pub fn usable(spec: Option<&FontSpec>, fixed: bool) -> Option<&FontSpec> {
    spec.filter(|s| {
        let found = pitch_of(s);
        found.is_some_and(|is_fixed| is_fixed || !fixed)
    })
}

/// Whether the installed font `spec` names is monospace; None: there is no such font.
fn pitch_of(spec: &FontSpec) -> Option<bool> {
    unsafe extern "system" fn found(
        lf: *const LOGFONTW,
        _: *const TEXTMETRICW,
        _: u32,
        out: LPARAM,
    ) -> i32 {
        // SAFETY: Windows gives a complete LOGFONTW; `out` is the local of `pitch_of`,
        // alive for the enumeration, which runs inside its call.
        unsafe {
            let fixed = (*lf).lfPitchAndFamily & 3 == FIXED_PITCH.0;
            *(out.0 as *mut Option<bool>) = Some(fixed);
        }
        0 // one is enough
    }
    let wanted = LOGFONTW {
        lfFaceName: logfont(spec, 96).lfFaceName,
        lfCharSet: DEFAULT_CHARSET,
        ..Default::default()
    };
    let mut out: Option<bool> = None;
    // SAFETY: the screen DC, released here; `wanted` and `out` outlive the call.
    unsafe {
        let hdc = GetDC(None);
        EnumFontFamiliesExW(hdc, &wanted, Some(found), LPARAM(&raw mut out as isize), 0);
        ReleaseDC(None, hdc);
    }
    out
}

/// The file list font when none is chosen, as the Font page names it.
pub fn default_list_font(dpi: u32) -> FontSpec {
    let (name, size) = match message_font(dpi) {
        Some(lf) => (
            from_wide(&lf.lfFaceName),
            (lf.lfHeight.unsigned_abs() * 72 + dpi / 2) / dpi.max(1),
        ),
        None => ("Segoe UI".to_string(), 9),
    };
    FontSpec {
        name,
        size,
        bold: false,
        italic: false,
    }
}

fn from_wide(name: &[u16]) -> String {
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    String::from_utf16_lossy(&name[..len])
}

/// The width of a date column's text in `font`.
fn date_width(font: HFONT) -> i32 {
    text_width(font, "2026-12-28 20:38")
}

/// The width of `text` in `font`, in pixels.
pub fn text_width(font: HFONT, text: &str) -> i32 {
    let text: Vec<u16> = text.encode_utf16().collect();
    let mut size = SIZE::default();
    // SAFETY: the screen DC, released here with its font put back.
    unsafe {
        let hdc = GetDC(None);
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let _ = GetTextExtentPoint32W(hdc, &text, &mut size);
        SelectObject(hdc, old);
        ReleaseDC(None, hdc);
    }
    size.cx
}

pub struct Brushes {
    pub window_bg: HBRUSH,
    pub list_bg: HBRUSH,
    pub panel_bg: HBRUSH,
    pub splitter: HBRUSH,
    pub status_bg: HBRUSH,
    pub active_bg: HBRUSH,
    pub idle_bg: HBRUSH,
}

pub struct Theme {
    pub is_dark: bool,
    pub dpi: u32,
    pub palette: Palette,
    pub brushes: Brushes,
    /// The bars, the tabs and the footers.
    pub font: HFONT,
    font_owned: bool,
    /// The file lists: the font the user chose, or `font`.
    pub list_font: HFONT,
    /// The DPI to scale the fixed columns of the lists by: more than `dpi` when the list
    /// font is wider than the default one.
    pub column_dpi: u32,
    /// The user has chosen the list's or the highlight's colors: the cursor row is painted
    /// by the app, as Windows would paint it in its own.
    pub own_list: bool,
    /// The monospace font the user chose; None: the default (see [`mono_font`]).
    pub mono: Option<FontSpec>,
}

impl Theme {
    /// The built-in look.
    pub fn new(is_dark: bool, dpi: u32) -> Self {
        Self::styled(is_dark, dpi, &Fonts::default(), &Colors::default())
    }

    /// The look with what the user chose laid over the built-in one.
    pub fn styled(is_dark: bool, dpi: u32, fonts: &Fonts, colors: &Colors) -> Self {
        let built_in = if is_dark { DARK } else { LIGHT };
        let palette = palette_with(built_in, colors.of(is_dark));
        let of_list = |p: &Palette| (p.list_bg, p.list_text, p.active_bg, p.active_text);
        let own_list = of_list(&palette) != of_list(&built_in);
        // SAFETY: CreateSolidBrush has no preconditions; brushes are deleted in Drop.
        let brushes = unsafe {
            Brushes {
                window_bg: CreateSolidBrush(palette.window_bg),
                list_bg: CreateSolidBrush(palette.list_bg),
                panel_bg: CreateSolidBrush(palette.panel_bg),
                splitter: CreateSolidBrush(palette.splitter),
                status_bg: CreateSolidBrush(palette.status_bg),
                active_bg: CreateSolidBrush(palette.active_bg),
                idle_bg: CreateSolidBrush(palette.idle_bg),
            }
        };
        let (font, font_owned) = match ui_font(dpi) {
            Some(f) => (f, true),
            // SAFETY: stock objects are always valid and must not be deleted.
            None => (HFONT(unsafe { GetStockObject(DEFAULT_GUI_FONT) }.0), false),
        };
        let chosen = usable(fonts.list.as_ref(), false).and_then(|spec| font_from(spec, dpi));
        let list_font = chosen.unwrap_or(font);
        let column_dpi = match chosen {
            Some(_) => {
                let (new, default) = (date_width(list_font), date_width(font).max(1));
                (dpi as i64 * new as i64 / default as i64).max(dpi as i64) as u32
            }
            None => dpi,
        };
        Self {
            is_dark,
            dpi,
            palette,
            brushes,
            font,
            font_owned,
            list_font,
            column_dpi,
            own_list,
            mono: usable(fonts.mono.as_ref(), true).cloned(),
        }
    }
}

impl Drop for Theme {
    fn drop(&mut self) {
        let b = &self.brushes;
        // SAFETY: objects were created by this Theme and are not selected into any DC
        // outside of a WM_PAINT handler, which always restores the previous objects.
        unsafe {
            for h in [
                b.list_bg,
                b.idle_bg,
                b.window_bg,
                b.panel_bg,
                b.splitter,
                b.status_bg,
                b.active_bg,
            ] {
                let _ = DeleteObject(HGDIOBJ(h.0));
            }
            if self.list_font != self.font {
                let _ = DeleteObject(HGDIOBJ(self.list_font.0));
            }
            if self.font_owned {
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
        }
    }
}

/// The system message font (Segoe UI on Win10/11) at the given DPI.
fn ui_font(dpi: u32) -> Option<HFONT> {
    // SAFETY: a complete LOGFONTW that lives for the call.
    let font = unsafe { CreateFontIndirectW(&message_font(dpi)?) };
    (!font.is_invalid()).then_some(font)
}

fn message_font(dpi: u32) -> Option<LOGFONTW> {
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
    }
    Some(ncm.lfMessageFont)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_core::settings::COLOR_NAMES;

    #[test]
    fn errors_keep_the_built_in_red() {
        let p = palette_with(LIGHT, &vec![("Marked", 0xFFFF00)]);
        assert_eq!(
            p.error, LIGHT.marked,
            "yellow would not be seen on the light bar"
        );
        assert_eq!((LIGHT.error, DARK.error), (LIGHT.marked, DARK.marked));
    }

    #[test]
    fn what_goes_with_the_list_follows_the_users_colors() {
        for p in [LIGHT, DARK] {
            assert_eq!((p.list_dim, p.idle_bg), (p.text_dim, p.splitter));
            assert_eq!(p.diff_text, p.list_text);
        }
        // White on black in the light theme: its gray and its pale bands stay behind.
        let set = vec![("ListBg", 0x000000), ("ListText", 0xFFFFFF)];
        let p = palette_with(LIGHT, &set);
        assert_eq!(p.list_dim, colorref(0x999999), "readable on the list");
        assert_eq!(
            p.idle_bg,
            colorref(0x333333),
            "the cursor row without the keyboard"
        );
        assert_eq!(p.diff_text, LIGHT.list_text, "dark on the pale bands");
        assert_eq!(p.text_dim, LIGHT.text_dim, "the bars keep theirs");
        // Colors set by name stand.
        let mut set = set;
        set.extend([("TextDim", 0x123456), ("DiffAdded", 0x002000)]);
        let p = palette_with(LIGHT, &set);
        assert_eq!(p.list_dim, colorref(0x123456));
        assert_eq!(p.diff_text, p.list_text);
    }

    #[test]
    fn the_app_paints_the_cursor_row_in_colors_of_the_users() {
        let own = |name| {
            let colors = Colors {
                light: vec![(name, 0x123456)],
                dark: vec![],
            };
            Theme::styled(false, 96, &Fonts::default(), &colors).own_list
        };
        for name in ["ListBg", "ListText", "ActiveBg", "ActiveText"] {
            assert!(own(name), "{name}");
        }
        assert!(!own("Marked"));
        assert!(!Theme::new(false, 96).own_list && !Theme::new(true, 96).own_list);
    }

    #[test]
    fn a_font_that_is_not_there_is_the_default_one() {
        let f = |s| FontSpec::parse(s);
        assert_eq!(usable(f("No Such Font Xyz,11").as_ref(), false), None);
        assert_eq!(
            usable(f("Arial,11").as_ref(), false),
            f("Arial,11").as_ref()
        );
        assert_eq!(usable(f("Arial,11").as_ref(), true), None, "not monospace");
        assert_eq!(
            usable(f("Consolas,11").as_ref(), true),
            f("Consolas,11").as_ref()
        );
        let fonts = Fonts {
            list: f("No Such Font Xyz,20"),
            mono: f("Arial,20"),
        };
        let t = Theme::styled(true, 96, &fonts, &Colors::default());
        assert_eq!((t.list_font, t.column_dpi, &t.mono), (t.font, 96, &None));
    }

    #[test]
    fn code_stays_readable_on_a_background_of_the_users() {
        assert_eq!(code_bg(&DARK), DARK.status_bg);
        assert_eq!(code_bg(&LIGHT), LIGHT.status_bg);
        let own = palette_with(DARK, &vec![("ListBg", 0xFFFFFF), ("ListText", 0x000000)]);
        assert_eq!(code_bg(&own), colorref(0xE5E5E5));
    }

    #[test]
    fn every_color_name_is_a_field_of_its_own() {
        for (i, name) in COLOR_NAMES.iter().enumerate() {
            let rgb = 0x010203 + i as u32;
            let p = palette_with(DARK, &vec![(*name, rgb)]);
            assert_eq!(color_of(&p, name), Some(colorref(rgb)), "{name}");
            // One field changed, the others as they were.
            let same = COLOR_NAMES
                .iter()
                .filter(|n| color_of(&p, n) == color_of(&DARK, n))
                .count();
            assert_eq!(same, COLOR_NAMES.len() - 1, "{name}");
        }
        assert_eq!(color_of(&DARK, "Nope"), None);
        assert_eq!(palette_with(LIGHT, &ColorSet::new()), LIGHT);
    }

    #[test]
    fn a_color_of_the_file_is_red_green_blue() {
        assert_eq!(colorref(0x102030), rgb(0x10, 0x20, 0x30));
        assert_eq!(rgb_of(rgb(0x10, 0x20, 0x30)), 0x102030);
    }

    #[test]
    fn colors_of_one_theme_stay_out_of_the_other() {
        let colors = Colors {
            dark: vec![("ListBg", 0x101418)],
            light: vec![],
        };
        let none = Fonts::default();
        let list_bg = Theme::styled(true, 96, &none, &colors).palette.list_bg;
        assert_eq!(list_bg, colorref(0x101418));
        assert_eq!(Theme::styled(false, 96, &none, &colors).palette, LIGHT);
        assert_eq!(Theme::new(true, 96).palette, DARK);
    }

    #[test]
    fn the_default_monospace_height_is_todays() {
        for dpi in [96, 120, 144, 168, 192] {
            assert_eq!(mono_height(None, dpi), -scale(13, dpi), "{dpi}");
        }
        let f = |s| FontSpec::parse(s).unwrap();
        assert_eq!(mono_height(Some(&f("Consolas,10")), 96), -13);
        assert_eq!(mono_height(Some(&f("Consolas,12")), 144), -24);
    }

    #[test]
    fn columns_widen_with_the_list_font_and_never_narrow() {
        let with = |s| {
            let fonts = Fonts {
                list: FontSpec::parse(s),
                mono: None,
            };
            Theme::styled(true, 96, &fonts, &Colors::default()).column_dpi
        };
        assert_eq!(Theme::new(true, 96).column_dpi, 96);
        assert!(with("Segoe UI,20") > 180);
        assert_eq!(with("Segoe UI,6"), 96);
    }
}
