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
//! Text mode finds rows from byte offsets as it draws and scrolls (`Rows`), and its scroll
//! bar is by bytes, so it needs no line index and stays quick on files of many GB.
//!
//! Keys: Esc or F3 closes, H (or Tab) switches text/hex, arrows, PgUp/PgDn, Home/End,
//! mouse wheel.

use crate::darkmode::DarkMode;
use crate::theme::Theme;
use crate::util::{app_icons, scale, wide};
use memchr::memchr_iter;
use sc_core::format::group_thousands;
use sc_core::path::WPath;
use std::cell::Cell;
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
/// Files above this open in hex mode (most such files are not text). H switches any file
/// to text: text mode keeps no line index (see `Rows`), so that is cheap at any size.
const TEXT_DEFAULT_LIMIT: u64 = 256 << 20;
/// Characters decoded per line at most (very long lines are cut on screen).
pub(crate) const MAX_LINE_CHARS: usize = 4096;
/// Bytes of one text row at most: a longer line goes on in the next row (see `Rows`).
const ROW_BYTES: usize = MAX_LINE_CHARS * 4;
/// How far a step up looks back for the start of a line (see `Rows`).
const BACK_WINDOW: usize = 1 << 20;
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
    /// The first visible row: its byte offset in text mode (a row start, see `Rows`), its
    /// number in hex mode.
    top: Cell<usize>,
    /// First visible column (text mode).
    left: Cell<usize>,
    font: Cell<HFONT>,
    char_w: Cell<i32>,
    char_h: Cell<i32>,
    colors: ViewerColors,
}

impl Viewer {
    fn rows(&self) -> Rows<'_> {
        Rows::new(self.data.bytes(), self.encoding, self.text_start)
    }

    fn hex_rows(&self) -> usize {
        self.data.bytes().len().div_ceil(HEX_BYTES)
    }

    /// The last top that still fills a page of `page` rows.
    fn max_top(&self, page: usize) -> usize {
        match self.mode.get() {
            Mode::Hex => self.hex_rows().saturating_sub(page),
            Mode::Text => {
                let rows = self.rows();
                rows.back(rows.last(), page.saturating_sub(1))
            }
        }
    }

    /// `top` brought into range for a page of `page` rows. In text mode `top` is a row start
    /// or past the end.
    fn clamp_top(&self, top: usize, page: usize) -> usize {
        let top = top.min(self.max_top(page));
        match self.mode.get() {
            Mode::Hex => top,
            Mode::Text => top.max(self.rows().first()),
        }
    }

    /// The top `n` rows down (or up) from the current one.
    fn moved(&self, down: bool, n: usize) -> usize {
        let top = self.top.get();
        match (self.mode.get(), down) {
            (Mode::Hex, true) => top.saturating_add(n),
            (Mode::Hex, false) => top.saturating_sub(n),
            (Mode::Text, true) => self.rows().forward(top, n),
            (Mode::Text, false) => self.rows().back(top, n),
        }
    }

    /// Where the page of `page` rows from the top ends: a byte offset in text mode, a row
    /// number in hex mode.
    fn page_end(&self, page: usize) -> usize {
        match self.mode.get() {
            Mode::Hex => (self.top.get() + page).min(self.hex_rows()),
            Mode::Text => {
                let rows = self.rows();
                let mut at = self.top.get();
                for _ in 0..page {
                    match rows.next(at) {
                        Some(next) => at = next,
                        None => return self.data.bytes().len(),
                    }
                }
                at
            }
        }
    }

    /// What the scroll bar shows: (top, page, total), in bytes in text mode and in rows in
    /// hex mode.
    fn scroll_extent(&self, page: usize) -> (usize, usize, usize) {
        let top = self.top.get();
        match self.mode.get() {
            Mode::Hex => (top, page, self.hex_rows()),
            Mode::Text => (
                top,
                self.page_end(page).saturating_sub(top),
                self.data.bytes().len(),
            ),
        }
    }

    /// The top for scroll bar position `pos` (in the units of `scroll_extent`).
    fn top_at(&self, pos: usize) -> usize {
        match self.mode.get() {
            Mode::Hex => pos,
            Mode::Text => self.rows().containing(pos),
        }
    }

    /// The top in mode `next`, at about the same place in the file as the current top.
    fn top_in(&self, next: Mode) -> usize {
        let offset = match self.mode.get() {
            Mode::Hex => self.top.get() * HEX_BYTES,
            Mode::Text => self.top.get(),
        };
        match next {
            Mode::Hex => offset / HEX_BYTES,
            Mode::Text => self.rows().containing(offset),
        }
    }

    /// Decoded text of the row starting at byte `start`, without the line break, tabs
    /// expanded, cut to a limit.
    fn line_text(&self, start: usize) -> Vec<u16> {
        let bytes = self.data.bytes();
        let end = self.rows().end(start);
        let raw = &bytes[start.min(end)..end];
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

/// The text rows of a file, found from byte offsets when they are needed: there is no line
/// index, so text mode costs no memory and no time up front, whatever the file size.
///
/// A row is a line, with its line break. A line longer than `max` bytes goes on in the next
/// row, so one step down never scans more than `max` bytes. A step up looks back at most
/// `window` bytes for the line's start; a line longer than that is cut into rows counted
/// from where the view is instead of from the line's start (the rows still join up).
#[derive(Clone, Copy)]
pub(crate) struct Rows<'a> {
    bytes: &'a [u8],
    /// Where the first row starts (after a BOM).
    first: usize,
    /// Bytes per character unit: 2 for UTF-16, else 1.
    unit: usize,
    max: usize,
    window: usize,
}

impl<'a> Rows<'a> {
    pub(crate) fn new(bytes: &'a [u8], encoding: Encoding, start: usize) -> Rows<'a> {
        Rows::with_limits(bytes, encoding, start, ROW_BYTES, BACK_WINDOW)
    }

    fn with_limits(
        bytes: &'a [u8],
        encoding: Encoding,
        start: usize,
        max: usize,
        window: usize,
    ) -> Rows<'a> {
        let unit = if encoding == Encoding::Utf16 { 2 } else { 1 };
        Rows {
            bytes,
            first: start.min(bytes.len()),
            unit,
            // Whole units, so UTF-16 rows stay aligned.
            max: (max / unit * unit).max(unit),
            window: window.max(max),
        }
    }

    /// A line break ends at `p + unit` (`p` is a `\n` byte on a whole unit).
    fn is_break(&self, p: usize) -> bool {
        match self.unit {
            1 => true,
            // On a whole unit counted from the first row (same parity).
            _ => (p ^ self.first) & 1 == 0 && self.bytes.get(p + 1) == Some(&0),
        }
    }

    /// Start of the first row.
    pub(crate) fn first(&self) -> usize {
        self.first
    }

    /// End of the row that starts at `at`: after its line break, or `max` bytes on.
    pub(crate) fn end(&self, at: usize) -> usize {
        let len = self.bytes.len();
        if at >= len {
            return len;
        }
        let lim = (at + self.max).min(len);
        memchr_iter(b'\n', &self.bytes[at..lim])
            .map(|p| at + p)
            .find(|&p| p + self.unit <= lim && self.is_break(p))
            .map_or(lim, |p| p + self.unit)
    }

    /// Start of the row after the one at `at`; None for the last row.
    pub(crate) fn next(&self, at: usize) -> Option<usize> {
        let end = self.end(at);
        (end < self.bytes.len()).then_some(end)
    }

    /// Start of the row before the one at `at`; None for the first row.
    pub(crate) fn prev(&self, at: usize) -> Option<usize> {
        let at = at.min(self.bytes.len());
        if at <= self.first {
            return None;
        }
        // The last line break before the one that may end the previous row.
        let hi = at.saturating_sub(self.unit).max(self.first);
        let lo = at.saturating_sub(self.window).max(self.first);
        let line_start = memchr::memrchr_iter(b'\n', &self.bytes[lo..hi])
            .map(|p| lo + p)
            .find(|&p| self.is_break(p))
            .map(|p| p + self.unit);
        let line_start = match line_start {
            Some(s) => s,
            None if lo == self.first => self.first,
            // The line starts out of reach: step back one row's worth from here.
            None => {
                let back = at.saturating_sub(self.max).max(self.first);
                return Some(self.first + (back - self.first) / self.unit * self.unit);
            }
        };
        // Rows of that line are `max` bytes long, the last one up to `at`.
        Some(line_start + (at - 1 - line_start) / self.max * self.max)
    }

    /// Start of the row that holds byte `off`.
    pub(crate) fn containing(&self, off: usize) -> usize {
        if off >= self.bytes.len() {
            return self.last();
        }
        if off < self.first {
            return self.first;
        }
        let unit_start = self.first + (off - self.first) / self.unit * self.unit;
        self.prev((unit_start + self.unit).min(self.bytes.len()))
            .unwrap_or(self.first)
    }

    /// Start of the last row.
    pub(crate) fn last(&self) -> usize {
        self.prev(self.bytes.len()).unwrap_or(self.first)
    }

    /// `n` rows down from `at`, stopping at the last row.
    pub(crate) fn forward(&self, mut at: usize, n: usize) -> usize {
        for _ in 0..n {
            match self.next(at) {
                Some(next) => at = next,
                None => break,
            }
        }
        at
    }

    /// `n` rows up from `at`, stopping at the first row.
    pub(crate) fn back(&self, mut at: usize, n: usize) -> usize {
        for _ in 0..n {
            match self.prev(at) {
                Some(prev) => at = prev,
                None => break,
            }
        }
        at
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
        top: Cell::new(if mode == Mode::Text { text_start } else { 0 }),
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
    let page_rows = page_rows(v, hwnd);
    v.top.set(v.clamp_top(v.top.get(), page_rows));
    // Rows (hex) or bytes (text) are mapped onto a fixed range, so any file size scrolls.
    let (top, page, total) = v.scroll_extent(page_rows);
    let (pos, nmax, npage) = if total <= SCROLL_MAX as usize {
        (top as i32, total.saturating_sub(1) as i32, page as u32)
    } else {
        let f = SCROLL_MAX as f64 / total as f64;
        (
            (top as f64 * f) as i32,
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

/// Scrolls to `top`: a row number in hex mode, a row start (or `usize::MAX` for the end) in
/// text mode.
fn scroll_to(v: &Viewer, hwnd: HWND, top: usize) {
    v.top.set(top);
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
        let cols = (w / cw).max(1) as usize + 1;
        let text_rows = v.rows();
        let mut at = Some(v.top.get());
        for r in 0..rows {
            let line = match v.mode.get() {
                Mode::Hex => {
                    let i = v.top.get() + r;
                    if i >= v.hex_rows() {
                        break;
                    }
                    v.hex_row(i)
                }
                Mode::Text => {
                    let Some(start) = at else {
                        break;
                    };
                    at = text_rows.next(start);
                    let t = v.line_text(start);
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
        let pct = percent(v.page_end(rows), v.scroll_extent(rows).2);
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

/// How far `end` (of `total`) is into the file, in percent.
fn percent(end: usize, total: usize) -> u32 {
    if end >= total {
        100
    } else {
        (end as u128 * 100 / total as u128) as u32
    }
}

fn on_key(v: &Viewer, hwnd: HWND, vk: VIRTUAL_KEY) -> bool {
    let page = page_rows(v, hwnd);
    let top = v.top.get();
    match vk {
        VK_ESCAPE | VK_F3 => {
            // Closed after this returns: destroying the window now would free `v` while it
            // is borrowed here.
            // SAFETY: valid HWND.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        VK_TAB => toggle_mode(v, hwnd),
        _ if vk.0 == u16::from(b'H') => toggle_mode(v, hwnd),
        VK_DOWN => scroll_to(v, hwnd, v.moved(true, 1)),
        VK_UP => scroll_to(v, hwnd, v.moved(false, 1)),
        VK_NEXT | VK_SPACE => scroll_to(v, hwnd, v.moved(true, page)),
        VK_PRIOR => scroll_to(v, hwnd, v.moved(false, page)),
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
    let next = if v.mode.get() == Mode::Text {
        Mode::Hex
    } else {
        Mode::Text
    };
    // Keep roughly the same place in the file.
    let top = v.top_in(next);
    v.mode.set(next);
    v.left.set(0);
    scroll_to(v, hwnd, top);
}

fn on_vscroll(v: &Viewer, hwnd: HWND, code: u32) {
    let page = page_rows(v, hwnd);
    let (_, _, total) = v.scroll_extent(page);
    let target = match SCROLLBAR_COMMAND(code as i32) {
        SB_LINEDOWN => v.moved(true, 1),
        SB_LINEUP => v.moved(false, 1),
        SB_PAGEDOWN => v.moved(true, page),
        SB_PAGEUP => v.moved(false, page),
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
            v.top_at(if total <= SCROLL_MAX as usize {
                pos
            } else {
                (pos as f64 * total as f64 / SCROLL_MAX as f64) as usize
            })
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
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows, which would end the process (see `crash`).
    crate::crash::guard(LRESULT(0), || unsafe {
        wnd_proc_unguarded(hwnd, msg, wparam, lparam)
    })
}

/// The body of `wnd_proc`, run under its panic guard.
unsafe fn wnd_proc_unguarded(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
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
                scroll_to(v, hwnd, v.moved(delta < 0, lines));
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
            top: Cell::new(text_start),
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

    /// The text of every row, as drawn.
    fn texts(v: &Viewer) -> Vec<String> {
        starts(&v.rows())
            .into_iter()
            .map(|s| String::from_utf16_lossy(&v.line_text(s)))
            .collect()
    }

    #[test]
    fn lines_utf8_crlf_tabs() {
        let v = viewer(b"one\r\n\ttwo\nthree");
        assert_eq!(texts(&v), ["one", "    two", "three"]);
    }

    #[test]
    fn lines_utf16_with_bom() {
        let mut b = vec![0xFF, 0xFE];
        b.extend("a\r\nб\n".encode_utf16().flat_map(u16::to_le_bytes));
        let v = viewer(&b);
        assert_eq!(texts(&v), ["a", "б"]);
    }

    #[test]
    fn scrolling_text_by_rows() {
        let v = viewer(b"0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n");
        assert_eq!(v.max_top(3), 14, "rows 7, 8, 9 fill the last page");
        assert_eq!(v.clamp_top(usize::MAX, 3), 14, "End");
        assert_eq!(v.clamp_top(0, 3), 0, "Home");
        v.top.set(4);
        assert_eq!(v.moved(true, 3), 10);
        assert_eq!(v.moved(false, 99), 0);
        assert_eq!(v.page_end(3), 10, "rows 2, 3, 4 shown");
        assert_eq!(
            v.scroll_extent(3),
            (4, 6, 20),
            "top, page and total in bytes"
        );
        assert_eq!(v.top_at(7), 6, "a scroll bar position falls on its row");
        assert_eq!(percent(v.page_end(3), 20), 50);
        v.top.set(14);
        assert_eq!(v.page_end(3), 20, "the last page ends at the end");
    }

    #[test]
    fn switching_modes_keeps_the_place() {
        let mut b = Vec::new();
        for i in 0..20 {
            b.extend_from_slice(format!("line {i:02}\n").as_bytes()); // 8 bytes each
        }
        let v = viewer(&b);
        v.top.set(40); // "line 05"
        assert_eq!(v.top_in(Mode::Hex), 2, "offset 40 is in hex row 2");
        v.mode.set(Mode::Hex);
        v.top.set(3); // offset 48 = "line 06"
        assert_eq!(v.top_in(Mode::Text), 48);
        v.top.set(4); // offset 64 = "line 08"
        assert_eq!(v.top_in(Mode::Text), 64);
        assert_eq!(v.max_top(5), 5, "10 hex rows, 5 on a page");
    }

    #[test]
    fn text_mode_for_a_file_with_a_bom_starts_after_it() {
        let v = viewer(b"\xEF\xBB\xBFab\ncd");
        assert_eq!(v.clamp_top(0, 1), 3, "Home is the first row, not the BOM");
        assert_eq!(texts(&v), ["ab", "cd"]);
    }

    /// Every row start, walking down from the first row.
    fn starts(r: &Rows) -> Vec<usize> {
        let mut out = vec![r.first()];
        while let Some(n) = r.next(*out.last().unwrap()) {
            out.push(n);
        }
        out
    }

    fn utf16(s: &str, bom: bool) -> Vec<u8> {
        let mut b = if bom { vec![0xFF, 0xFE] } else { Vec::new() };
        b.extend(s.encode_utf16().flat_map(u16::to_le_bytes));
        b
    }

    #[test]
    fn rows_follow_line_breaks() {
        let b = b"one\r\n\ttwo\nthree";
        let r = Rows::new(b, Encoding::Utf8, 0);
        assert_eq!(starts(&r), [0, 5, 10]);
        assert_eq!(r.end(5), 10);
        assert_eq!(r.end(10), b.len());
        assert_eq!(r.prev(10), Some(5));
        assert_eq!(r.prev(5), Some(0));
        assert_eq!(r.prev(0), None);
        assert_eq!(r.last(), 10);
        assert_eq!(r.containing(0), 0);
        assert_eq!(r.containing(4), 0, "the line break belongs to its row");
        assert_eq!(r.containing(7), 5);
        assert_eq!(r.containing(999), 10, "past the end: the last row");
        assert_eq!(r.forward(0, 1), 5);
        assert_eq!(r.forward(0, 99), 10, "stops at the last row");
        assert_eq!(r.back(10, 99), 0, "stops at the first row");
    }

    #[test]
    fn a_final_line_break_starts_no_empty_row() {
        let r = Rows::new(b"a\nb\n", Encoding::Utf8, 0);
        assert_eq!(starts(&r), [0, 2]);
        assert_eq!(r.last(), 2);
    }

    #[test]
    fn an_empty_file_has_one_empty_row() {
        let r = Rows::new(b"", Encoding::Utf8, 0);
        assert_eq!(starts(&r), [0]);
        assert_eq!(r.last(), 0);
        assert_eq!(r.end(0), 0);
        let bom = Rows::new(b"\xEF\xBB\xBF", Encoding::Utf8, 3);
        assert_eq!(starts(&bom), [3]);
        assert_eq!(bom.last(), 3);
    }

    #[test]
    fn utf16_rows_start_after_the_bom_on_whole_units() {
        // U+010A has a 0x0A byte that is not a line break.
        let b = utf16("a\r\n\u{010A}\nz", true);
        let r = Rows::new(&b, Encoding::Utf16, 2);
        assert_eq!(starts(&r), [2, 8, 12]);
        assert_eq!(r.prev(12), Some(8));
        assert_eq!(r.prev(8), Some(2));
        assert_eq!(r.prev(2), None);
        assert_eq!(r.containing(9), 8, "inside a unit: that unit's row");
        assert_eq!(r.containing(1), 2, "in the BOM: the first row");
    }

    #[test]
    fn long_lines_go_on_in_the_next_row() {
        let b = b"abcdefghij\nxy";
        let r = Rows::with_limits(b, Encoding::Utf8, 0, 4, 1 << 20);
        assert_eq!(starts(&r), [0, 4, 8, 11]);
        assert_eq!(r.prev(11), Some(8));
        assert_eq!(r.prev(8), Some(4));
        assert_eq!(r.prev(4), Some(0));
        assert_eq!(r.containing(9), 8);
        assert_eq!(r.last(), 11);
    }

    #[test]
    fn steps_up_and_down_agree() {
        // Lines of many lengths (some longer than a row), in all three encodings.
        let mut text = String::new();
        let mut seed = 7u32;
        for i in 0..300 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let len = (seed >> 16) as usize % 23;
            text.extend(std::iter::repeat_n(char::from(b'a' + (i % 26) as u8), len));
            text.push_str(if i % 3 == 0 { "\r\n" } else { "\n" });
        }
        let cases = [
            (text.clone().into_bytes(), Encoding::Utf8, 0),
            (utf16(&text, true), Encoding::Utf16, 2),
            (utf16(&text, false), Encoding::Utf16, 0),
        ];
        for (bytes, enc, start) in cases {
            let r = Rows::with_limits(&bytes, enc, start, 8, 1 << 20);
            let all = starts(&r);
            assert!(all.len() > 300, "long lines make extra rows");
            for w in all.windows(2) {
                assert!(w[1] - w[0] <= 8, "no row is longer than the limit");
                assert_eq!(r.prev(w[1]), Some(w[0]), "up from {}", w[1]);
            }
            assert_eq!(r.last(), *all.last().unwrap());
            for off in 0..bytes.len() {
                let want = all
                    .iter()
                    .rev()
                    .find(|&&s| s <= off)
                    .copied()
                    .unwrap_or(start);
                assert_eq!(r.containing(off), want, "row of byte {off}");
            }
        }
    }

    #[test]
    fn a_line_longer_than_the_window_is_cut_where_the_view_is() {
        let mut b = vec![b'x'; 100];
        b.extend_from_slice(b"\nend");
        let r = Rows::with_limits(&b, Encoding::Utf8, 0, 8, 16);
        // Up from the last row: the line start is out of reach, so it steps back a row.
        assert_eq!(r.prev(101), Some(93));
        assert_eq!(r.next(93), Some(101), "and the rows still join up");
        assert_eq!(r.back(101, 1000), 0, "the top is still reached");
    }

    #[test]
    fn hex_rows() {
        let v = viewer(b"ABC");
        v.mode.set(Mode::Hex);
        assert_eq!(v.hex_rows(), 1);
        let row = String::from_utf16_lossy(&v.hex_row(0));
        assert!(row.starts_with("0000000000  41 42 43"), "{row}");
        assert!(row.ends_with("ABC"), "{row}");
    }
}
