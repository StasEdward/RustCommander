//! F3 quick viewer: text or hex view of a file, memory-mapped where that is safe.
//!
//! Safety of the mapping: reading a mapped page that cannot be fetched raises
//! `EXCEPTION_IN_PAGE_ERROR`, which ends the whole process (copies running included).
//! Pages fail to come in when the disk goes away: a removed USB stick or disk, a lost
//! network share, a cloud placeholder that cannot be downloaded. So only files on internal
//! fixed disks are mapped (`sc_core::storage::may_map`); there a file cannot be cut short
//! under the view either, as Windows refuses to truncate a file that has a mapped view,
//! and writes by others show up in it coherently. Every other file is read into memory,
//! up to `SNAPSHOT_LIMIT` bytes. A file another process is writing (a live log) is never
//! mapped: it is read the same way, as a snapshot. The status line says when the view
//! does not hold the whole file.
//!
//! Keys: Esc or F3 closes, H (or Tab) switches text/hex, arrows, PgUp/PgDn, Home/End,
//! mouse wheel.

use crate::darkmode::DarkMode;
use crate::theme::Theme;
use crate::util::{app_icons, scale, wide};
use memchr::memchr_iter;
use sc_core::format::group_thousands;
use sc_core::path::WPath;
use std::cell::{Cell, RefCell};
use std::sync::Once;
use windows::Win32::Foundation::{
    COLORREF, CloseHandle, GENERIC_READ, HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Globalization::{CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_SEQUENTIAL_SCAN, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetFileSizeEx, OPEN_EXISTING, ReadFile,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READONLY,
    UnmapViewOfFile,
};
use windows::Win32::UI::Controls::SetScrollInfo;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("RustCommander.Viewer");
/// Largest in-memory copy of a file that cannot be mapped (open for writing elsewhere).
pub(crate) const SNAPSHOT_LIMIT: u64 = 64 << 20;
/// Files above this open in hex mode (the text line index costs time and memory).
const TEXT_DEFAULT_LIMIT: u64 = 256 << 20;
/// Characters decoded per line at most (very long lines are cut on screen).
pub(crate) const MAX_LINE_CHARS: usize = 4096;
const HEX_BYTES: usize = 16;
const TAB: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Text,
    Hex,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Encoding {
    Utf8,
    Utf16,
    Ansi,
}

impl Encoding {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf16 => "UTF-16LE",
            Encoding::Ansi => "ANSI",
        }
    }
}

/// How much of the file a `Data` holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Part {
    /// All of it: mapped, or read while nobody could write it.
    Whole,
    /// A copy of a file that is open for writing elsewhere (at most `SNAPSHOT_LIMIT`).
    Snapshot,
    /// Its first `SNAPSHOT_LIMIT` bytes: a large file on a disk it is not mapped from.
    Head,
}

pub(crate) enum Data {
    Empty,
    Mapped {
        mapping: HANDLE,
        view: MEMORY_MAPPED_VIEW_ADDRESS,
        len: usize,
    },
    Owned(Vec<u8>),
}

// SAFETY: a Data owns its mapping (or buffer) outright; nothing else refers to the view, and
// the mapping handle and view may be used and released from any thread. The file compare
// loads files on a worker thread and hands them to the window this way.
unsafe impl Send for Data {}

impl Data {
    pub(crate) fn bytes(&self) -> &[u8] {
        match self {
            Data::Empty => &[],
            // SAFETY: the view maps `len` readable bytes and lives as long as `self`.
            // The file cannot be truncated below it, and it is mapped only from a disk
            // that does not go away under it (see the module docs).
            Data::Mapped { view, len, .. } => unsafe {
                std::slice::from_raw_parts(view.Value as *const u8, *len)
            },
            Data::Owned(v) => v,
        }
    }
}

impl Drop for Data {
    fn drop(&mut self) {
        if let Data::Mapped { mapping, view, .. } = self {
            // SAFETY: view and mapping came from MapViewOfFile/CreateFileMappingW and are
            // released exactly once.
            unsafe {
                let _ = UnmapViewOfFile(*view);
                let _ = CloseHandle(*mapping);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub struct ViewerColors {
    pub bg: COLORREF,
    pub text: COLORREF,
    pub dim: COLORREF,
    pub status_bg: COLORREF,
}

struct Viewer {
    data: Data,
    /// File size on disk (data may hold less, see `part`).
    file_size: u64,
    part: Part,
    encoding: Encoding,
    /// Byte offset where text starts (after a BOM).
    text_start: usize,
    mode: Cell<Mode>,
    /// Start offsets of text lines, built when text mode is first shown.
    lines: RefCell<Option<Vec<usize>>>,
    /// First visible line (text) or row (hex).
    top: Cell<usize>,
    /// First visible column (text mode).
    left: Cell<usize>,
    font: Cell<HFONT>,
    char_w: Cell<i32>,
    char_h: Cell<i32>,
    colors: ViewerColors,
}

impl Viewer {
    fn ensure_lines(&self) {
        if self.lines.borrow().is_some() {
            return;
        }
        let bytes = self.data.bytes();
        let mut starts = vec![self.text_start];
        match self.encoding {
            Encoding::Utf16 => {
                for p in memchr_iter(b'\n', bytes) {
                    if p % 2 == 0 && bytes.get(p + 1) == Some(&0) && p + 2 < bytes.len() {
                        starts.push(p + 2);
                    }
                }
            }
            _ => {
                for p in memchr_iter(b'\n', bytes) {
                    if p + 1 < bytes.len() {
                        starts.push(p + 1);
                    }
                }
            }
        }
        *self.lines.borrow_mut() = Some(starts);
    }

    fn total_rows(&self) -> usize {
        match self.mode.get() {
            Mode::Hex => self.data.bytes().len().div_ceil(HEX_BYTES),
            Mode::Text => {
                self.ensure_lines();
                self.lines.borrow().as_ref().map_or(0, Vec::len)
            }
        }
    }

    /// Decoded text of line `i` without the line break, tabs expanded, cut to a limit.
    fn line_text(&self, i: usize) -> Vec<u16> {
        let lines = self.lines.borrow();
        let Some(lines) = lines.as_ref() else {
            return Vec::new();
        };
        let bytes = self.data.bytes();
        let Some(&start) = lines.get(i) else {
            return Vec::new();
        };
        let end = lines.get(i + 1).copied().unwrap_or(bytes.len());
        let raw = &bytes[start..end];
        let mut units: Vec<u16> = match self.encoding {
            Encoding::Utf16 => raw
                .as_chunks::<2>()
                .0
                .iter()
                .take(MAX_LINE_CHARS * 2)
                .map(|c| u16::from_le_bytes(*c))
                .collect(),
            Encoding::Utf8 => {
                let cut = &raw[..raw.len().min(MAX_LINE_CHARS * 4)];
                String::from_utf8_lossy(cut).encode_utf16().collect()
            }
            Encoding::Ansi => ansi_to_wide(&raw[..raw.len().min(MAX_LINE_CHARS)]),
        };
        while matches!(units.last(), Some(&0x0A) | Some(&0x0D)) {
            units.pop();
        }
        display_units(&units)
    }

    fn hex_row(&self, row: usize) -> Vec<u16> {
        let bytes = self.data.bytes();
        let start = row * HEX_BYTES;
        let chunk = &bytes[start.min(bytes.len())..(start + HEX_BYTES).min(bytes.len())];
        let mut s = format!("{start:010X}  ");
        for i in 0..HEX_BYTES {
            match chunk.get(i) {
                Some(b) => s.push_str(&format!("{b:02X} ")),
                None => s.push_str("   "),
            }
            if i == 7 {
                s.push(' ');
            }
        }
        s.push(' ');
        for &b in chunk {
            s.push(if (0x20..0x7F).contains(&b) {
                b as char
            } else {
                '.'
            });
        }
        s.encode_utf16().collect()
    }
}

/// A line as drawn: tabs expanded, other control characters as a middle dot, cut at
/// `MAX_LINE_CHARS`.
pub(crate) fn display_units(units: &[u16]) -> Vec<u16> {
    display_units_upto(units, MAX_LINE_CHARS)
}

/// `display_units` cut at `limit` characters.
pub(crate) fn display_units_upto(units: &[u16], limit: usize) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len().min(limit));
    for &u in units {
        match u {
            0x09 => {
                let n = TAB - out.len() % TAB;
                out.extend(std::iter::repeat_n(b' ' as u16, n));
            }
            // Other control characters would draw as boxes or move nothing.
            0..=0x1F => out.push(0x00B7),
            _ => out.push(u),
        }
        if out.len() >= limit {
            out.truncate(limit);
            break;
        }
    }
    out
}

/// The whole text of a file from `start` (after a BOM) in UTF-16.
pub(crate) fn decode(bytes: &[u8], encoding: Encoding, start: usize) -> Vec<u16> {
    let b = &bytes[start.min(bytes.len())..];
    match encoding {
        Encoding::Utf16 => b
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect(),
        Encoding::Utf8 => String::from_utf8_lossy(b).encode_utf16().collect(),
        Encoding::Ansi => ansi_to_wide(b),
    }
}

fn ansi_to_wide(bytes: &[u8]) -> Vec<u16> {
    if bytes.is_empty() {
        return Vec::new();
    }
    // SAFETY: first call sizes the buffer, second fills it; both slices are valid.
    unsafe {
        let n = MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None);
        if n <= 0 {
            return bytes.iter().map(|&b| b as u16).collect();
        }
        let mut out = vec![0u16; n as usize];
        MultiByteToWideChar(
            CP_ACP,
            MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
            bytes,
            Some(&mut out),
        );
        out
    }
}

pub(crate) fn detect_encoding(bytes: &[u8]) -> (Encoding, usize) {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return (Encoding::Utf16, 2);
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return (Encoding::Utf8, 3);
    }
    let head = &bytes[..bytes.len().min(64 << 10)];
    // UTF-16LE without BOM: many zero bytes at odd positions, almost none at even ones.
    // (Checked first: ASCII text in UTF-16 is also valid UTF-8, NULs included.)
    let zeros_odd = head.iter().skip(1).step_by(2).filter(|&&b| b == 0).count();
    let zeros_even = head.iter().step_by(2).filter(|&&b| b == 0).count();
    let pairs = head.len() / 2;
    if pairs >= 4 && zeros_odd * 3 > pairs && zeros_even * 10 < pairs {
        return (Encoding::Utf16, 0);
    }
    // A cut multi-byte sequence at the end of the sample is fine.
    let valid = match std::str::from_utf8(head) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    };
    if valid {
        return (Encoding::Utf8, 0);
    }
    (Encoding::Ansi, 0)
}

/// Opens the file: memory-mapped where that is safe and nobody writes it, otherwise read
/// into memory up to `SNAPSHOT_LIMIT` bytes.
pub(crate) fn load(path: &WPath) -> Result<(Data, u64, Part), String> {
    load_with(path, &safe_to_map, SNAPSHOT_LIMIT)
}

/// What the status line says about data that is not the whole file as it is now.
pub(crate) fn part_note(part: Part) -> Option<String> {
    let mb = SNAPSHOT_LIMIT >> 20;
    match part {
        Part::Whole => None,
        Part::Snapshot => Some(format!(
            "Snapshot (file is open for writing elsewhere; first {mb} MB)"
        )),
        Part::Head => Some(format!(
            "First {mb} MB only (removable or network disk: read into memory)"
        )),
    }
}

/// The display form of a final path from `GetFinalPathNameByHandleW` (`\\?\C:\x`,
/// `\\?\UNC\srv\share\x`).
fn display_path(final_path: &[u16]) -> Option<WPath> {
    let s = String::from_utf16_lossy(final_path);
    let plain = match s.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => s.strip_prefix(r"\\?\").unwrap_or(&s).to_string(),
    };
    WPath::parse(&plain)
}

/// Whether the open file `file` may be mapped: decided on its final path (links resolved,
/// so a link to a share is a share) and its attributes (cloud placeholders are not).
fn safe_to_map(file: HANDLE) -> bool {
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_NAME_NORMALIZED, GETFINALPATHNAMEBYHANDLE_FLAGS,
        GetFileInformationByHandle, GetFinalPathNameByHandleW, VOLUME_NAME_DOS,
    };
    let mut buf = vec![0u16; 1024];
    loop {
        // SAFETY: valid handle; buf is writable for its length.
        let n = unsafe {
            GetFinalPathNameByHandleW(
                file,
                &mut buf,
                GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0),
            )
        } as usize;
        if n == 0 {
            return false;
        }
        if n < buf.len() {
            buf.truncate(n);
            break;
        }
        buf.resize(n + 1, 0);
    }
    let Some(path) = display_path(&buf) else {
        return false;
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: valid handle and out pointer.
    if unsafe { GetFileInformationByHandle(file, &mut info) }.is_err() {
        return false;
    }
    sc_core::storage::may_map(
        &sc_core::storage::volume_facts(&path),
        info.dwFileAttributes,
    )
}

/// `load` with the mapping decision and the in-memory limit given.
pub(crate) fn load_with(
    path: &WPath,
    may_map: &dyn Fn(HANDLE) -> bool,
    limit: u64,
) -> Result<(Data, u64, Part), String> {
    let ext = path.to_extended();
    let open = |share| {
        // SAFETY: NUL-terminated path; the handle is closed by the caller.
        unsafe {
            CreateFileW(
                PCWSTR(ext.as_ptr()),
                GENERIC_READ.0,
                share,
                None,
                OPEN_EXISTING,
                FILE_FLAG_SEQUENTIAL_SCAN,
                None,
            )
        }
    };
    let err = |e: windows::core::Error| e.message().trim_end().to_string();
    let (file, live) = match open(FILE_SHARE_READ | FILE_SHARE_DELETE) {
        Ok(h) => (h, false),
        Err(_) => (
            open(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).map_err(err)?,
            true,
        ),
    };
    struct Close(HANDLE);
    impl Drop for Close {
        fn drop(&mut self) {
            // SAFETY: handle from CreateFileW, closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    let file = Close(file);
    let mut size = 0i64;
    // SAFETY: valid handle and out pointer.
    unsafe { GetFileSizeEx(file.0, &mut size) }.map_err(err)?;
    let size = size.max(0) as u64;
    if size == 0 {
        return Ok((Data::Empty, 0, Part::Whole));
    }
    if live || !may_map(file.0) {
        let want = size.min(limit) as usize;
        let mut buf = vec![0u8; want];
        let mut got = 0usize;
        while got < want {
            let mut n = 0u32;
            let chunk = (want - got).min(1 << 24);
            // SAFETY: valid handle; the buffer slice is valid for `chunk` bytes.
            unsafe { ReadFile(file.0, Some(&mut buf[got..got + chunk]), Some(&mut n), None) }
                .map_err(err)?;
            if n == 0 {
                break;
            }
            got += n as usize;
        }
        buf.truncate(got);
        let part = if live {
            Part::Snapshot
        } else if (got as u64) < size {
            Part::Head
        } else {
            Part::Whole
        };
        return Ok((Data::Owned(buf), size, part));
    }
    let len = usize::try_from(size).map_err(|_| "file too large".to_string())?;
    // SAFETY: valid file handle; a read-only mapping of the whole file. The mapping
    // keeps the file referenced, so the file handle may be closed after this.
    unsafe {
        let mapping =
            CreateFileMappingW(file.0, None, PAGE_READONLY, 0, 0, PCWSTR::null()).map_err(err)?;
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
        if view.Value.is_null() {
            let e = windows::core::Error::from_thread();
            let _ = CloseHandle(mapping);
            return Err(err(e));
        }
        Ok((Data::Mapped { mapping, view, len }, size, Part::Whole))
    }
}

fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: plain class registration with a static name and our window procedure.
        unsafe {
            let hinstance = GetModuleHandleW(None).unwrap_or_default();
            let (icon, icon_small) = app_icons(hinstance.into());
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance.into(),
                hIcon: icon,
                hIconSm: icon_small,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
    });
}

/// Opens a viewer window for `path`. Returns a message if the file cannot be read.
pub fn open(owner: HWND, path: &WPath, theme: &Theme, dark: &DarkMode) -> Result<(), String> {
    register();
    let (data, file_size, part) = load(path)?;
    let (encoding, text_start) = detect_encoding(data.bytes());
    let binary = encoding == Encoding::Ansi && data.bytes().iter().take(8192).any(|&b| b == 0);
    let mode = if file_size > TEXT_DEFAULT_LIMIT || binary {
        Mode::Hex
    } else {
        Mode::Text
    };
    let p = &theme.palette;
    let viewer = Box::new(Viewer {
        data,
        file_size,
        part,
        encoding,
        text_start,
        mode: Cell::new(mode),
        lines: RefCell::new(None),
        top: Cell::new(0),
        left: Cell::new(0),
        font: Cell::new(HFONT::default()),
        char_w: Cell::new(8),
        char_h: Cell::new(16),
        colors: ViewerColors {
            bg: p.list_bg,
            text: p.list_text,
            dim: p.text_dim,
            status_bg: p.status_bg,
        },
    });
    let title = wide(&format!("{} - Viewer", path));
    let ptr = Box::into_raw(viewer);
    // SAFETY: class registered; lpParam is our state, taken over in WM_NCCREATE and freed
    // in WM_NCDESTROY.
    let hwnd = unsafe {
        let dpi = GetDpiForWindow(owner);
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VSCROLL,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            scale(1000, dpi),
            scale(700, dpi),
            Some(owner),
            None,
            Some(hinstance.into()),
            Some(ptr as *const _),
        )
    };
    let hwnd = match hwnd {
        Ok(h) => h,
        Err(e) => {
            // SAFETY: creation failed; if WM_NCCREATE ran, WM_NCDESTROY freed the state and
            // cleared the pointer, which we cannot see here. CreateWindowEx fails before
            // WM_NCCREATE only for class/parameter errors, so freeing here would risk a
            // double free; leak instead (a few KB, only on a broken system).
            return Err(e.message().trim_end().to_string());
        }
    };
    dark.apply_to_window(hwnd, theme.is_dark);
    dark.allow_dark_for_window(hwnd, theme.is_dark && dark.undoc_active());
    if theme.is_dark && dark.undoc_active() {
        // Dark scroll bar.
        // SAFETY: valid HWND, static theme name.
        unsafe {
            let _ = windows::Win32::UI::Controls::SetWindowTheme(
                hwnd,
                w!("DarkMode_Explorer"),
                PCWSTR::null(),
            );
        }
    }
    // SAFETY: valid HWND.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(())
}

fn state<'a>(hwnd: HWND) -> Option<&'a Viewer> {
    // SAFETY: GWLP_USERDATA holds the Viewer from WM_NCCREATE until WM_NCDESTROY clears it.
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Viewer).as_ref() }
}

fn make_font(v: &Viewer, hwnd: HWND) {
    // SAFETY: valid HWND; the font is owned by the viewer and replaced/deleted once.
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let height = -scale(13, dpi);
        let font = CreateFontW(
            height,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            FIXED_PITCH.0 as u32 | FF_MODERN.0 as u32,
            w!("Consolas"),
        );
        let old = v.font.replace(font);
        if !old.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(old.0));
        }
        let hdc = GetDC(Some(hwnd));
        let prev = SelectObject(hdc, HGDIOBJ(font.0));
        let mut tm = TEXTMETRICW::default();
        let _ = GetTextMetricsW(hdc, &mut tm);
        SelectObject(hdc, prev);
        ReleaseDC(Some(hwnd), hdc);
        v.char_w.set(tm.tmAveCharWidth.max(1));
        v.char_h.set(tm.tmHeight.max(1));
    }
}

/// Visible text rows (without the status line).
fn page_rows(v: &Viewer, hwnd: HWND) -> usize {
    let mut rc = RECT::default();
    // SAFETY: valid HWND.
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let h = v.char_h.get();
    (((rc.bottom - rc.top) - h - 4) / h).max(1) as usize
}

const SCROLL_MAX: i32 = 1 << 20;

fn update_scrollbar(v: &Viewer, hwnd: HWND) {
    let total = v.total_rows();
    let page = page_rows(v, hwnd);
    let max_top = total.saturating_sub(page);
    if v.top.get() > max_top {
        v.top.set(max_top);
    }
    // Map rows onto a fixed range so files with more than i32::MAX rows still scroll.
    let (pos, nmax, npage) = if total <= SCROLL_MAX as usize {
        (
            v.top.get() as i32,
            total.saturating_sub(1) as i32,
            page as u32,
        )
    } else {
        let f = SCROLL_MAX as f64 / total as f64;
        (
            (v.top.get() as f64 * f) as i32,
            SCROLL_MAX - 1,
            ((page as f64 * f).ceil() as u32).max(1),
        )
    };
    let si = SCROLLINFO {
        cbSize: size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_DISABLENOSCROLL,
        nMin: 0,
        nMax: nmax.max(0),
        nPage: npage,
        nPos: pos,
        nTrackPos: 0,
    };
    // SAFETY: valid HWND and SCROLLINFO.
    unsafe {
        SetScrollInfo(hwnd, SB_VERT, &si, true);
    }
}

fn scroll_to(v: &Viewer, hwnd: HWND, top: usize) {
    let max_top = v.total_rows().saturating_sub(page_rows(v, hwnd));
    v.top.set(top.min(max_top));
    update_scrollbar(v, hwnd);
    // SAFETY: valid HWND.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn paint(v: &Viewer, hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: BeginPaint/EndPaint pair; all GDI objects created here are deleted here.
    unsafe {
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w.max(1), h.max(1));
        let old_bmp = SelectObject(mem, HGDIOBJ(bmp.0));
        let c = v.colors;
        let bg = CreateSolidBrush(c.bg);
        FillRect(mem, &rc, bg);
        let _ = DeleteObject(HGDIOBJ(bg.0));
        let old_font = SelectObject(mem, HGDIOBJ(v.font.get().0));
        SetBkMode(mem, TRANSPARENT);
        SetTextColor(mem, c.text);
        let ch = v.char_h.get();
        let cw = v.char_w.get();
        let rows = page_rows(v, hwnd);
        let total = v.total_rows();
        let cols = (w / cw).max(1) as usize + 1;
        for r in 0..rows {
            let i = v.top.get() + r;
            if i >= total {
                break;
            }
            let line = match v.mode.get() {
                Mode::Hex => v.hex_row(i),
                Mode::Text => {
                    let t = v.line_text(i);
                    let l = v.left.get().min(t.len());
                    t[l..(l + cols).min(t.len())].to_vec()
                }
            };
            let _ = TextOutW(mem, 4, 2 + r as i32 * ch, &line);
        }
        // Status line.
        let srect = RECT {
            left: 0,
            top: h - ch - 4,
            right: w,
            bottom: h,
        };
        let sb = CreateSolidBrush(c.status_bg);
        FillRect(mem, &srect, sb);
        let _ = DeleteObject(HGDIOBJ(sb.0));
        SetTextColor(mem, c.dim);
        let pct = if total <= rows {
            100
        } else {
            ((v.top.get() + rows).min(total) * 100 / total) as u32
        };
        let mode = match v.mode.get() {
            Mode::Text => format!("Text {}", v.encoding.name()),
            Mode::Hex => "Hex".to_string(),
        };
        let status = format!(
            "{} bytes   {}   {}%   {}H: text/hex   Esc: close",
            group_thousands(v.file_size),
            mode,
            pct,
            match part_note(v.part) {
                Some(note) => format!("{note}   "),
                None => String::new(),
            }
        );
        let s: Vec<u16> = status.encode_utf16().collect();
        let _ = TextOutW(mem, 4, h - ch - 2, &s);
        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old_font);
        SelectObject(mem, old_bmp);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        let _ = EndPaint(hwnd, &ps);
    }
}

fn on_key(v: &Viewer, hwnd: HWND, vk: VIRTUAL_KEY) -> bool {
    let page = page_rows(v, hwnd);
    let top = v.top.get();
    match vk {
        VK_ESCAPE | VK_F3 => {
            // SAFETY: valid HWND.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        VK_TAB => toggle_mode(v, hwnd),
        _ if vk.0 == u16::from(b'H') => toggle_mode(v, hwnd),
        VK_DOWN => scroll_to(v, hwnd, top + 1),
        VK_UP => scroll_to(v, hwnd, top.saturating_sub(1)),
        VK_NEXT | VK_SPACE => scroll_to(v, hwnd, top + page),
        VK_PRIOR => scroll_to(v, hwnd, top.saturating_sub(page)),
        VK_HOME => {
            v.left.set(0);
            scroll_to(v, hwnd, 0);
        }
        VK_END => scroll_to(v, hwnd, usize::MAX),
        VK_RIGHT if v.mode.get() == Mode::Text => {
            v.left.set((v.left.get() + 8).min(MAX_LINE_CHARS));
            scroll_to(v, hwnd, top);
        }
        VK_LEFT if v.mode.get() == Mode::Text => {
            v.left.set(v.left.get().saturating_sub(8));
            scroll_to(v, hwnd, top);
        }
        _ => return false,
    }
    true
}

fn toggle_mode(v: &Viewer, hwnd: HWND) {
    // Keep roughly the same place in the file.
    let offset = match v.mode.get() {
        Mode::Hex => v.top.get() * HEX_BYTES,
        Mode::Text => v
            .lines
            .borrow()
            .as_ref()
            .and_then(|l| l.get(v.top.get()).copied())
            .unwrap_or(0),
    };
    let next = if v.mode.get() == Mode::Text {
        Mode::Hex
    } else {
        Mode::Text
    };
    v.mode.set(next);
    v.left.set(0);
    let top = match next {
        Mode::Hex => offset / HEX_BYTES,
        Mode::Text => {
            v.ensure_lines();
            v.lines
                .borrow()
                .as_ref()
                .map_or(0, |l| l.partition_point(|&s| s <= offset).saturating_sub(1))
        }
    };
    scroll_to(v, hwnd, top);
}

fn on_vscroll(v: &Viewer, hwnd: HWND, code: u32) {
    let page = page_rows(v, hwnd);
    let top = v.top.get();
    let total = v.total_rows();
    let target = match SCROLLBAR_COMMAND(code as i32) {
        SB_LINEDOWN => top + 1,
        SB_LINEUP => top.saturating_sub(1),
        SB_PAGEDOWN => top + page,
        SB_PAGEUP => top.saturating_sub(page),
        SB_TOP => 0,
        SB_BOTTOM => usize::MAX,
        SB_THUMBTRACK | SB_THUMBPOSITION => {
            let mut si = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as u32,
                fMask: SIF_TRACKPOS,
                ..Default::default()
            };
            // SAFETY: valid HWND and SCROLLINFO.
            unsafe {
                let _ = GetScrollInfo(hwnd, SB_VERT, &mut si);
            }
            let pos = si.nTrackPos.max(0) as usize;
            if total <= SCROLL_MAX as usize {
                pos
            } else {
                (pos as f64 * total as f64 / SCROLL_MAX as f64) as usize
            }
        }
        _ => return,
    };
    scroll_to(v, hwnd, target);
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: (whole function) standard window procedure; the Viewer pointer is managed in
    // WM_NCCREATE / WM_NCDESTROY and only shared references are made from it.
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        if msg == WM_NCDESTROY {
            let p = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut Viewer;
            if !p.is_null() {
                let v = Box::from_raw(p);
                let f = v.font.get();
                if !f.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let Some(v) = state(hwnd) else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_CREATE => {
                make_font(v, hwnd);
                LRESULT(0)
            }
            WM_SIZE => {
                update_scrollbar(v, hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                paint(v, hwnd);
                LRESULT(0)
            }
            WM_KEYDOWN => {
                if on_key(v, hwnd, VIRTUAL_KEY(wparam.0 as u16)) {
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                let lines = (delta.abs() / 40).max(1) as usize;
                let top = v.top.get();
                let t = if delta < 0 {
                    top + lines
                } else {
                    top.saturating_sub(lines)
                };
                scroll_to(v, hwnd, t);
                LRESULT(0)
            }
            WM_VSCROLL => {
                on_vscroll(v, hwnd, (wparam.0 & 0xFFFF) as u32);
                LRESULT(0)
            }
            WM_DPICHANGED => {
                make_font(v, hwnd);
                let r = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempFile(std::path::PathBuf);
    impl TempFile {
        fn new(tag: &str, data: &[u8]) -> TempFile {
            let p = std::env::temp_dir().join(format!("sc_viewer_{tag}_{}", std::process::id()));
            std::fs::write(&p, data).unwrap();
            TempFile(p)
        }
        fn w(&self) -> WPath {
            WPath::parse(&self.0.to_string_lossy()).unwrap()
        }
    }
    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn file_on_a_disk_safe_to_map_is_mapped() {
        let f = TempFile::new("map", b"0123456789");
        let (data, size, part) = load_with(&f.w(), &|_| true, 1 << 20).unwrap();
        assert!(matches!(data, Data::Mapped { .. }));
        assert_eq!(data.bytes(), b"0123456789");
        assert_eq!((size, part), (10, Part::Whole));
    }

    #[test]
    fn file_on_another_disk_is_read_into_memory() {
        let f = TempFile::new("read", b"0123456789");
        let (data, size, part) = load_with(&f.w(), &|_| false, 1 << 20).unwrap();
        assert!(matches!(data, Data::Owned(_)), "never mapped");
        assert_eq!(data.bytes(), b"0123456789");
        assert_eq!((size, part), (10, Part::Whole));
    }

    #[test]
    fn large_file_on_another_disk_shows_its_beginning() {
        let f = TempFile::new("head", b"0123456789");
        let (data, size, part) = load_with(&f.w(), &|_| false, 4).unwrap();
        assert_eq!(data.bytes(), b"0123");
        assert_eq!((size, part), (10, Part::Head));
    }

    #[test]
    fn file_open_for_writing_elsewhere_is_a_snapshot() {
        use std::os::windows::fs::OpenOptionsExt;
        let f = TempFile::new("live", b"0123456789");
        let _writer = std::fs::OpenOptions::new()
            .write(true)
            .share_mode(0x1 | 0x2) // read | write
            .open(&f.0)
            .unwrap();
        let (data, _, part) = load_with(&f.w(), &|_| true, 1 << 20).unwrap();
        assert!(matches!(data, Data::Owned(_)), "never mapped");
        assert_eq!(part, Part::Snapshot);
    }

    #[test]
    fn final_paths_as_display_paths() {
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        assert_eq!(
            display_path(&w(r"\\?\C:\a\b.txt")),
            WPath::parse(r"C:\a\b.txt")
        );
        assert_eq!(
            display_path(&w(r"\\?\UNC\srv\share\b.txt")),
            WPath::parse(r"\\srv\share\b.txt")
        );
    }

    #[test]
    fn encodings() {
        assert!(matches!(
            detect_encoding(b"\xFF\xFEa\0"),
            (Encoding::Utf16, 2)
        ));
        assert!(matches!(
            detect_encoding(b"\xEF\xBB\xBFabc"),
            (Encoding::Utf8, 3)
        ));
        assert!(matches!(
            detect_encoding("plain text".as_bytes()),
            (Encoding::Utf8, 0)
        ));
        assert!(matches!(
            detect_encoding("Привет".as_bytes()),
            (Encoding::Utf8, 0)
        ));
        // cp1251 "Привет" is not valid UTF-8.
        assert!(matches!(
            detect_encoding(b"\xCF\xF0\xE8\xE2\xE5\xF2 x"),
            (Encoding::Ansi, 0)
        ));
        let u16: Vec<u8> = "hello world"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert!(matches!(detect_encoding(&u16), (Encoding::Utf16, 0)));
    }

    fn viewer(bytes: &[u8]) -> Viewer {
        let (encoding, text_start) = detect_encoding(bytes);
        Viewer {
            data: Data::Owned(bytes.to_vec()),
            file_size: bytes.len() as u64,
            part: Part::Whole,
            encoding,
            text_start,
            mode: Cell::new(Mode::Text),
            lines: RefCell::new(None),
            top: Cell::new(0),
            left: Cell::new(0),
            font: Cell::new(HFONT::default()),
            char_w: Cell::new(8),
            char_h: Cell::new(16),
            colors: ViewerColors {
                bg: COLORREF(0),
                text: COLORREF(0),
                dim: COLORREF(0),
                status_bg: COLORREF(0),
            },
        }
    }

    fn text(v: &Viewer, i: usize) -> String {
        String::from_utf16_lossy(&v.line_text(i))
    }

    #[test]
    fn lines_utf8_crlf_tabs() {
        let v = viewer(b"one\r\n\ttwo\nthree");
        assert_eq!(v.total_rows(), 3);
        assert_eq!(text(&v, 0), "one");
        assert_eq!(text(&v, 1), "    two");
        assert_eq!(text(&v, 2), "three");
    }

    #[test]
    fn lines_utf16_with_bom() {
        let mut b = vec![0xFF, 0xFE];
        b.extend("a\r\nб\n".encode_utf16().flat_map(u16::to_le_bytes));
        let v = viewer(&b);
        assert_eq!(v.total_rows(), 2);
        assert_eq!(text(&v, 0), "a");
        assert_eq!(text(&v, 1), "б");
    }

    #[test]
    fn hex_rows() {
        let v = viewer(b"ABC");
        v.mode.set(Mode::Hex);
        assert_eq!(v.total_rows(), 1);
        let row = String::from_utf16_lossy(&v.hex_row(0));
        assert!(row.starts_with("0000000000  41 42 43"), "{row}");
        assert!(row.ends_with("ABC"), "{row}");
    }
}
