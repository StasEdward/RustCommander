//! Icons of the button bar: read on a worker thread (an icon file may be on a slow share)
//! and painted with a stand-in until they arrive.

use crate::drivebar::IconCache;
use crate::programs;
use crate::util::wide;
use sc_core::buttonbar::{Action, BarButton, expand_env, program_and_args};
use sc_core::path::WPath;
use sc_shell::ComApartment;
use std::sync::mpsc::Sender;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, DT_CENTER, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::UI::Shell::{
    SHDefExtractIconW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGetFileInfoW,
    SIID_APPLICATION, SIID_FOLDER,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DI_NORMAL, DestroyIcon, DrawIconEx, HICON, PostMessageW,
};
use windows::core::{PCWSTR, w};

/// Icon size in 96-DPI pixels.
pub const ICON_SIZE: i32 = 16;

/// An icon of ours, destroyed with its owner. Kept as a number so that it can cross threads
/// (icon handles belong to the process).
pub struct OwnedIcon(isize);

impl OwnedIcon {
    fn new(h: HICON) -> Option<Self> {
        (!h.is_invalid()).then_some(OwnedIcon(h.0 as isize))
    }

    pub fn handle(&self) -> HICON {
        HICON(self.0 as _)
    }
}

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        // SAFETY: the icon was created for us and is destroyed once.
        unsafe {
            let _ = DestroyIcon(self.handle());
        }
    }
}

/// An icon read by the worker, with the id its button was given.
pub struct Loaded {
    pub id: u64,
    pub icon: OwnedIcon,
}

/// Reads the icons of `items` on a worker thread. Each goes to `tx`, and `msg` is posted to
/// `hwnd`. Buttons with no icon of their own send nothing.
pub fn spawn(
    mut items: Vec<(u64, BarButton)>,
    size: i32,
    tx: Sender<Loaded>,
    hwnd: HWND,
    msg: u32,
) {
    items.retain(|(_, b)| !b.is_separator());
    if items.is_empty() {
        return;
    }
    // A share that does not answer holds up only the buttons behind it.
    let remote = |b: &BarButton| b.icon.starts_with(r"\\") || b.command.contains(r"\\");
    items.sort_by_key(|(_, b)| remote(b));
    let hwnd = hwnd.0 as isize;
    let _ = std::thread::Builder::new()
        .name("sc-bar-icons".into())
        .spawn(move || {
            let _com = ComApartment::init_sta();
            for (id, button) in items {
                let Some(icon) = load(&button, size) else {
                    continue;
                };
                if tx.send(Loaded { id, icon }).is_err() {
                    return;
                }
                // SAFETY: plain post; a window that is gone makes it fail.
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as _)), msg, WPARAM(0), LPARAM(0));
                }
            }
        });
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The icon of one button: the one it names, else the one of what it opens.
fn load(button: &BarButton, size: i32) -> Option<OwnedIcon> {
    if let Some((file, index)) = button.icon_spec() {
        let file = expand_env(&file, &env);
        let full = if file.contains('\\') {
            Some(file)
        } else {
            programs::locate(&file, None)
        };
        let named = full.and_then(|f| extract(&f, index, size).or_else(|| shell_icon(&f, size)));
        if named.is_some() {
            return named;
        }
    }
    if let Some(folder) = button.folder() {
        // A share is not asked: it may take its time, and the stock folder will do.
        let path = WPath::parse(&expand_env(folder, &env))?.to_string();
        return if path.starts_with(r"\\") {
            None
        } else {
            shell_icon(&path, size)
        };
    }
    let Action::Command(command) = button.action() else {
        return None;
    };
    let (program, _) = program_and_args(&expand_env(command, &env), &programs::is_file_path);
    let full = programs::locate(&program, None)?;
    extract(&full, 0, size).or_else(|| shell_icon(&full, size))
}

/// Icon `index` of a program, library or icon file.
fn extract(file: &str, index: i32, size: i32) -> Option<OwnedIcon> {
    let file = wide(file);
    let mut icon = HICON::default();
    // SAFETY: NUL-terminated path; `icon` is a valid out pointer. S_FALSE: no such icon.
    let hr = unsafe {
        SHDefExtractIconW(
            PCWSTR(file.as_ptr()),
            index,
            0,
            Some(&mut icon),
            None,
            size as u32 & 0xFFFF,
        )
    };
    hr.is_ok().then(|| OwnedIcon::new(icon)).flatten()
}

/// The icon Explorer shows for a file or folder.
fn shell_icon(path: &str, size: i32) -> Option<OwnedIcon> {
    let path = wide(path);
    let mut info = SHFILEINFOW::default();
    let which = if size > 20 {
        SHGFI_LARGEICON
    } else {
        SHGFI_SMALLICON
    };
    // SAFETY: NUL-terminated path; info is a valid out struct of the size passed. The icon
    // is ours to destroy.
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(path.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | which,
        )
    };
    (ok != 0).then(|| OwnedIcon::new(info.hIcon)).flatten()
}

/// The symbol (Segoe MDL2 Assets) that stands for one of our commands.
fn glyph(command: &str) -> char {
    let table: &[(&str, char)] = &[
        ("cm_RereadSource", '\u{E72C}'),
        ("cm_SearchFor", '\u{E721}'),
        ("cm_GotoPreviousDir", '\u{E72B}'),
        ("cm_GotoNextDir", '\u{E72A}'),
        ("cm_Delete", '\u{E74D}'),
        ("cm_Copy", '\u{E8C8}'),
        ("cm_RenMov", '\u{E8C6}'),
        ("cm_MkDir", '\u{E8F4}'),
        ("cm_List", '\u{E890}'),
        ("cm_Edit", '\u{E70F}'),
        ("cm_FileSync", '\u{E895}'),
        ("cm_Config", '\u{E713}'),
        ("cm_ConfigSaveSettings", '\u{E74E}'),
        ("cm_ExecuteDOS", '\u{E756}'),
        ("cm_PowerShell", '\u{E756}'),
        ("cm_About", '\u{E946}'),
        ("cm_VersionInfo", '\u{E946}'),
        ("cm_OpenNewTab", '\u{E710}'),
        ("cm_CloseCurrentTab", '\u{E711}'),
        ("cm_Exit", '\u{E711}'),
        ("cm_SelectAll", '\u{E8B3}'),
        ("cm_Exchange", '\u{E8AB}'),
        ("cm_OpenDesktop", '\u{E7F4}'),
        ("cm_SwitchHidSys", '\u{E7B3}'),
        ("cm_SwitchDarkmode", '\u{E793}'),
        ("cm_SrcByName", '\u{E8CB}'),
        ("cm_SrcByExt", '\u{E8CB}'),
        ("cm_SrcByDateTime", '\u{E8CB}'),
        ("cm_SrcBySize", '\u{E8CB}'),
        ("cm_SrcNegOrder", '\u{E8CB}'),
    ];
    table
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(command))
        .map_or('\u{E945}', |(_, g)| *g)
}

/// Paints the picture of `button` in the middle of `rc`: its icon, or the stand-in for what
/// it does.
pub fn draw(
    hdc: HDC,
    rc: &RECT,
    button: &BarButton,
    icon: Option<&OwnedIcon>,
    size: i32,
    text: COLORREF,
    stock: &IconCache,
) {
    let x = rc.left + (rc.right - rc.left - size) / 2;
    let y = rc.top + (rc.bottom - rc.top - size) / 2;
    let icon = match (icon, button.action()) {
        (Some(i), _) => Some(i.handle()),
        (None, Action::Separator) => return,
        (None, Action::Internal(_)) => None,
        (None, Action::Command(_)) => {
            let id = if button.folder().is_some() {
                SIID_FOLDER
            } else {
                SIID_APPLICATION
            };
            stock.get(id, size > 20)
        }
    };
    // SAFETY: valid paint DC; the icon outlives the call; the glyph font is kept (see
    // `glyph_font`) and selected out again before the call returns.
    unsafe {
        if let Some(h) = icon {
            let _ = DrawIconEx(hdc, x, y, h, size, size, 0, None, DI_NORMAL);
            return;
        }
        let Action::Internal(command) = button.action() else {
            return;
        };
        let font = glyph_font(size);
        if font.is_invalid() {
            return;
        }
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, text);
        let mut symbol = [glyph(command) as u16];
        let mut rc = *rc;
        DrawTextW(
            hdc,
            &mut symbol,
            &mut rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(hdc, old);
    }
}

thread_local! {
    /// The glyph font of the button bar and the size it was made for. It was made and
    /// deleted for every button at every paint of the bar; now when the size changes (DPI).
    /// The bar is painted on the UI thread only; the last one is freed with the process.
    static GLYPH_FONT: std::cell::Cell<(i32, HFONT)> =
        const { std::cell::Cell::new((0, HFONT(std::ptr::null_mut()))) };
}

/// The Segoe MDL2 Assets font `size` pixels high, made once per size.
fn glyph_font(size: i32) -> HFONT {
    let (kept_size, kept) = GLYPH_FONT.get();
    if kept_size == size && !kept.is_invalid() {
        return kept;
    }
    // SAFETY: plain font creation; the one it replaces is no longer selected anywhere (it
    // is selected only for the length of a `draw`), so deleting it is safe.
    let font = unsafe {
        let font = CreateFontW(
            -size,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            w!("Segoe MDL2 Assets"),
        );
        if !kept.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(kept.0));
        }
        font
    };
    GLYPH_FONT.set((size, font));
    font
}
