//! Theme: palette plus the GDI objects built from it for one DPI.
//!
//! One `Theme` is owned by the main window. On a theme or DPI change a new one is built
//! and the old one is dropped (which deletes its GDI objects).

use windows::Win32::Foundation::COLORREF;
use windows::Win32::Graphics::Gdi::{
    CreateFontIndirectW, CreateSolidBrush, DEFAULT_GUI_FONT, DeleteObject, GetStockObject, HBRUSH,
    HFONT, HGDIOBJ,
};
use windows::Win32::UI::HiDpi::SystemParametersInfoForDpi;
use windows::Win32::UI::WindowsAndMessaging::{NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS};

pub const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

#[derive(Debug, Clone, Copy)]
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
};

pub struct Brushes {
    pub window_bg: HBRUSH,
    pub panel_bg: HBRUSH,
    pub splitter: HBRUSH,
    pub status_bg: HBRUSH,
    pub active_bg: HBRUSH,
}

pub struct Theme {
    pub is_dark: bool,
    pub dpi: u32,
    pub palette: Palette,
    pub brushes: Brushes,
    pub font: HFONT,
    font_owned: bool,
}

impl Theme {
    pub fn new(is_dark: bool, dpi: u32) -> Self {
        let palette = if is_dark { DARK } else { LIGHT };
        // SAFETY: CreateSolidBrush has no preconditions; brushes are deleted in Drop.
        let brushes = unsafe {
            Brushes {
                window_bg: CreateSolidBrush(palette.window_bg),
                panel_bg: CreateSolidBrush(palette.panel_bg),
                splitter: CreateSolidBrush(palette.splitter),
                status_bg: CreateSolidBrush(palette.status_bg),
                active_bg: CreateSolidBrush(palette.active_bg),
            }
        };
        let (font, font_owned) = match ui_font(dpi) {
            Some(f) => (f, true),
            // SAFETY: stock objects are always valid and must not be deleted.
            None => (HFONT(unsafe { GetStockObject(DEFAULT_GUI_FONT) }.0), false),
        };
        Self {
            is_dark,
            dpi,
            palette,
            brushes,
            font,
            font_owned,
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
                b.window_bg,
                b.panel_bg,
                b.splitter,
                b.status_bg,
                b.active_bg,
            ] {
                let _ = DeleteObject(HGDIOBJ(h.0));
            }
            if self.font_owned {
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
        }
    }
}

/// The system message font (Segoe UI on Win10/11) at the given DPI.
fn ui_font(dpi: u32) -> Option<HFONT> {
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
        let font = CreateFontIndirectW(&ncm.lfMessageFont);
        (!font.is_invalid()).then_some(font)
    }
}
