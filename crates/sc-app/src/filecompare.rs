//! Ctrl+Shift+F3: two files side by side, as text (a line diff) or hex (by offset).
//!
//! The window opens at once; the files are loaded and compared on a worker thread (Esc
//! closes the window and stops it). Files are loaded like in the viewer (memory-mapped from
//! internal disks, otherwise read into memory up to a limit; a file open for writing
//! elsewhere is a snapshot). Text mode needs both files
//! decoded in memory, so it is offered up to `TEXT_LIMIT` bytes and `TEXT_LINES` lines per
//! file; larger or binary files open in hex, and the status line says why.
//!
//! Going to the next difference never walks a file on the window's thread in one go: text
//! blocks are listed by the worker, and in hex mode the search runs in slices on a timer
//! (Esc stops it), so the window stays usable on files of many GB.
//!
//! Keys: Esc closes, H or Tab switches text/hex, N or F8 next difference, Shift+N or
//! Shift+F8 previous one, arrows, PgUp/PgDn, Home/End, mouse wheel.

use crate::darkmode::DarkMode;
use crate::theme::{Theme, mono_font};
use crate::util::{app_icons, scale, wide};
use crate::viewer::{self, Data, Encoding, Part};
use sc_core::filediff::{self, DIFF_DEADLINE, Row, Step};
use sc_core::firmware;
use sc_core::format::group_thousands;
use sc_core::path::WPath;
use sc_core::settings::FontSpec;
use std::cell::{Cell, OnceCell, RefCell};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::SetScrollInfo;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("RustCommander.Compare");
/// The worker has finished: the result is waiting in `Compare::rx`.
const WM_APP_LOADED: u32 = WM_APP + 1;
/// Files up to this size can be compared as text.
const TEXT_LIMIT: u64 = 64 << 20;
/// Files of up to this many lines can be compared as text (the diff keeps a few words per
/// line of both files).
const TEXT_LINES: usize = 2_000_000;
/// Characters of a line that can be shown (scrolled to); longer lines are cut.
const LINE_CHARS: usize = 1 << 16;
const HEX_BYTES: usize = 16;
/// Characters of the offset column and the gap after it.
const HEX_OFFSET_CHARS: usize = 12;
/// Characters of the line number column in text mode.
const NUM_CHARS: usize = 7;
/// Rows of context kept above a difference the view jumps to.
const CONTEXT: usize = 3;
const SCROLL_MAX: i32 = 1 << 20;
/// Timer that runs a hex search for the next difference, a slice per tick.
const SEARCH_TIMER: usize = 1;
/// Bytes of both files compared per search step.
const SEARCH_STEP: usize = 4 << 20;
/// How long one slice of a search may hold the window (it then goes on at the next tick,
/// after input and painting).
const SEARCH_SLICE: Duration = Duration::from_millis(30);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Text,
    Hex,
}

/// Why text mode is not offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoText {
    Binary,
    TooLarge,
    TooManyLines,
}

/// Why a file cannot be compared as text, if it cannot. `lines` counts its lines; it is
/// asked only when the file is neither binary nor too large.
fn text_refusal(binary: bool, file_size: u64, lines: impl FnOnce() -> usize) -> Option<NoText> {
    if binary {
        Some(NoText::Binary)
    } else if file_size > TEXT_LIMIT {
        Some(NoText::TooLarge)
    } else if lines() > TEXT_LINES {
        Some(NoText::TooManyLines)
    } else {
        None
    }
}

struct Side {
    data: Data,
    file_size: u64,
    part: Part,
    encoding: Encoding,
    no_text: Option<NoText>,
    /// The lines of the text as byte ranges of `data` (text mode only; a file compared as
    /// text is at most `TEXT_LIMIT` bytes). A line is decoded when it is shown: the
    /// window keeps no decoded copy of the files.
    lines: Vec<(u32, u32)>,
}

impl Side {
    /// The bytes of line `i`, without its line break.
    fn line_bytes(&self, i: usize) -> &[u8] {
        self.lines
            .get(i)
            .map_or(&[], |&(s, e)| &self.data.bytes()[s as usize..e as usize])
    }

    /// Line `i` decoded, as far as it can be shown (`LINE_CHARS`).
    fn line(&self, i: usize) -> Vec<u16> {
        let bytes = self.line_bytes(i);
        // No character takes more than four bytes; an even count keeps UTF-16 whole.
        let shown = &bytes[..bytes.len().min(LINE_CHARS * 4 + 4)];
        viewer::decode(shown, self.encoding, 0)
    }
}

/// The lines of the text in `bytes` from `start` on, as byte ranges: split at line feeds,
/// with a carriage return before one dropped and no empty last line after a final line
/// feed, exactly as `filediff::split_lines` splits the decoded text. None when there are
/// more than `max` lines.
fn line_ranges(
    bytes: &[u8],
    encoding: Encoding,
    start: usize,
    max: usize,
) -> Option<Vec<(u32, u32)>> {
    let start = start.min(bytes.len());
    // The width of a unit, and the text cut to whole units (a decoder drops half a one).
    let unit = if encoding == Encoding::Utf16 { 2 } else { 1 };
    let end = start + (bytes.len() - start) / unit * unit;
    let is = |at: usize, c: u8| bytes[at] == c && (unit == 1 || bytes[at + 1] == 0);
    let mut lines = Vec::new();
    let mut from = start;
    let mut at = start;
    let mut push = |from: usize, to: usize| {
        let to = if to - from >= unit && is(to - unit, b'\r') {
            to - unit
        } else {
            to
        };
        lines.push((from as u32, to as u32));
        lines.len() <= max
    };
    while at < end {
        let feed = if unit == 1 {
            memchr::memchr(b'\n', &bytes[at..end]).map(|i| at + i)
        } else {
            (at..end).step_by(2).find(|&i| is(i, b'\n'))
        };
        let Some(feed) = feed else {
            break;
        };
        if !push(from, feed) {
            return None;
        }
        from = feed + unit;
        at = from;
    }
    // A last line without a line break counts too.
    if from < end && !push(from, end) {
        return None;
    }
    Some(lines)
}

/// The comparison, made on the worker.
struct Loaded {
    a: Side,
    b: Side,
    no_text: Option<NoText>,
    /// The line diff ran into its deadline.
    approximate: bool,
    rows: Vec<Row>,
    /// The first row of each block of differences in `rows`.
    blocks: Vec<usize>,
    identical: bool,
    first_diff: Option<usize>,
    /// The address of the first byte, when the files are memory images (`.hex`, `.mot`):
    /// both are laid out from the lowest address of the two, and the offsets show addresses.
    base: u64,
    /// What the images are (Intel HEX, S-record, binary), when they are.
    image: Option<&'static str>,
}

impl Loaded {
    fn text_ok(&self) -> bool {
        self.no_text.is_none()
    }

    fn summary(&self, mode: Mode) -> String {
        let blocks = (mode == Mode::Text).then_some(self.blocks.len());
        summary(
            self.identical,
            blocks,
            self.first_diff.map(|off| off + self.base as usize),
        )
    }
}

#[derive(Clone, Copy)]
struct Colors {
    bg: COLORREF,
    text: COLORREF,
    dim: COLORREF,
    /// Dim text on `bg`, and the text on the bands of the four below.
    list_dim: COLORREF,
    diff_text: COLORREF,
    status_bg: COLORREF,
    removed: COLORREF,
    added: COLORREF,
    changed: COLORREF,
    gap: COLORREF,
    byte: COLORREF,
}

struct Compare {
    /// The monospace font chosen when the window was opened.
    mono: Option<FontSpec>,
    /// What `paint` draws into, kept between paints.
    back: crate::util::BackBuffer,
    a_path: WPath,
    b_path: WPath,
    loaded: OnceCell<Loaded>,
    error: RefCell<Option<String>>,
    rx: Receiver<Result<Loaded, String>>,
    cancel: Arc<AtomicBool>,
    mode: Cell<Mode>,
    top: Cell<usize>,
    left: Cell<usize>,
    /// The difference last jumped to (N / Shift+N go on from it).
    current: Cell<Option<usize>>,
    /// A hex search for the next difference that is still running (a slice per timer tick).
    search: Cell<Option<HexSearch>>,
    font: Cell<HFONT>,
    char_w: Cell<i32>,
    char_h: Cell<i32>,
    colors: Colors,
}

fn leaf(p: &WPath) -> String {
    p.parent()
        .map_or_else(|| p.to_string(), |(_, n)| String::from_utf16_lossy(&n))
}

/// What the title says about the comparison.
fn summary(identical: bool, text: Option<usize>, first_diff: Option<usize>) -> String {
    match (identical, text, first_diff) {
        (true, ..) => "files are identical".to_string(),
        (_, Some(0), Some(_)) => "same text, bytes differ (line ends or encoding)".to_string(),
        (_, Some(1), _) => "1 difference".to_string(),
        (_, Some(n), Some(_)) => format!("{n} differences"),
        (_, None, Some(off)) => format!("files differ from offset 0x{off:X}"),
        // Snapshots of files open for writing: only the part read was compared.
        _ => "no differences in the part that could be read".to_string(),
    }
}

/// The note in the status line about text mode.
fn note(no_text: Option<NoText>, approximate: bool) -> Option<&'static str> {
    match (no_text, approximate) {
        (Some(NoText::Binary), _) => Some("binary file: hex only"),
        (Some(NoText::TooLarge), _) => Some("file over 64 MB: hex only"),
        (Some(NoText::TooManyLines), _) => Some("over 2 million lines: hex only"),
        (None, true) => Some("diff simplified: it took too long"),
        (None, false) => None,
    }
}

/// The differing middle of two lines (after a common start and end), as ranges in each.
fn changed_span(a: &[u16], b: &[u16]) -> Option<(Range<usize>, Range<usize>)> {
    if a == b {
        return None;
    }
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let room = a.len().min(b.len()) - prefix;
    let suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take(room)
        .take_while(|(x, y)| x == y)
        .count();
    Some((prefix..a.len() - suffix, prefix..b.len() - suffix))
}

/// The part of a line that fits `cols` characters.
fn fit(line: &[u16], cols: usize) -> &[u16] {
    &line[..line.len().min(cols)]
}

/// Character column of byte `i` of a hex row (after the offset), and of its ASCII form.
fn hex_byte_col(i: usize) -> (usize, usize) {
    // "XX " per byte, one more space after the eighth; then a space and the ASCII form.
    let hex = HEX_OFFSET_CHARS + 3 * i + usize::from(i >= 8);
    let ascii = HEX_OFFSET_CHARS + 3 * HEX_BYTES + 1 + 1 + i;
    (hex, ascii)
}

/// One hex row of a file, as in the viewer.
fn hex_line(bytes: &[u8], row: usize, base: u64) -> Vec<u16> {
    let start = row * HEX_BYTES;
    let chunk = &bytes[start.min(bytes.len())..(start + HEX_BYTES).min(bytes.len())];
    if chunk.is_empty() {
        return Vec::new();
    }
    let mut s = format!("{:010X}  ", start as u64 + base);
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

/// The row of the first difference, without reading the files again (`blocks` lists the
/// text blocks of differences, `first_diff` is the first differing byte, both already found).
fn first_row(mode: Mode, blocks: &[usize], first_diff: Option<usize>) -> Option<usize> {
    match mode {
        Mode::Text => blocks.first().copied(),
        Mode::Hex => first_diff.map(|off| off / HEX_BYTES),
    }
}

/// A hex search for the next difference, run a slice at a time (see `run_search`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HexSearch {
    /// Where the search goes on: the next byte to look at forward, the byte after the next
    /// one to look at backward.
    pos: usize,
    forward: bool,
}

/// Where N (or Shift+N) goes in hex mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HexJump {
    /// To this row at once.
    Row(usize),
    /// Wherever this search finds the next difference.
    Search(HexSearch),
}

/// The hex jump from the difference last jumped to (`current`) or else from the top row
/// (`top`; `top_differs` says whether it differs, which forward goes to at once).
fn hex_jump(current: Option<usize>, top: usize, top_differs: bool, forward: bool) -> HexJump {
    if current.is_none() && forward && top_differs {
        return HexJump::Row(top);
    }
    let from = current.unwrap_or(top);
    let pos = if forward { from + 1 } else { from } * HEX_BYTES;
    HexJump::Search(HexSearch { pos, forward })
}

/// How a slice of a hex search ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchEnd {
    /// The difference is on this row.
    Row(usize),
    /// No difference that way.
    Nothing,
    /// Time is up: the search goes on from here in the next slice.
    Paused(HexSearch),
}

/// Runs `search` in steps of `step` bytes while `more()` says there is time left (it is
/// asked after each step, so a slice makes at least one).
fn run_search(
    a: &[u8],
    b: &[u8],
    search: HexSearch,
    step: usize,
    more: &mut dyn FnMut() -> bool,
) -> SearchEnd {
    let mut search = search;
    loop {
        match filediff::diff_step(a, b, search.pos, search.forward, step) {
            Step::Found(off) => return SearchEnd::Row(off / HEX_BYTES),
            Step::Nothing => return SearchEnd::Nothing,
            Step::Continue(pos) => {
                search.pos = pos;
                if !more() {
                    return SearchEnd::Paused(search);
                }
            }
        }
    }
}

fn load_side(path: &WPath) -> Result<Side, String> {
    let (data, file_size, part) = viewer::load(path)?;
    let (encoding, start) = viewer::detect_encoding(data.bytes());
    let binary = encoding != Encoding::Utf16 && data.bytes().iter().take(64 << 10).any(|&b| b == 0);
    let mut lines = Vec::new();
    let no_text = text_refusal(binary, file_size, || {
        match line_ranges(data.bytes(), encoding, start, TEXT_LINES) {
            Some(found) => {
                lines = found;
                lines.len()
            }
            None => TEXT_LINES + 1,
        }
    });
    lines.shrink_to_fit();
    Ok(Side {
        data,
        file_size,
        part,
        encoding,
        no_text,
        lines,
    })
}

/// The line diff of two sides that both have text. Lines are compared as the bytes they
/// are when both files have one encoding; otherwise the same text has other bytes, and
/// the lines are compared decoded (only for the time of the diff).
fn diff_sides(a: &Side, b: &Side) -> (Vec<Row>, bool) {
    if a.encoding == b.encoding {
        let la: Vec<&[u8]> = (0..a.lines.len()).map(|i| a.line_bytes(i)).collect();
        let lb: Vec<&[u8]> = (0..b.lines.len()).map(|i| b.line_bytes(i)).collect();
        return filediff::diff_rows_checked(&la, &lb, DIFF_DEADLINE);
    }
    let whole = |s: &Side| -> Vec<Vec<u16>> {
        (0..s.lines.len())
            .map(|i| viewer::decode(s.line_bytes(i), s.encoding, 0))
            .collect()
    };
    filediff::diff_rows_checked(&whole(a), &whole(b), DIFF_DEADLINE)
}

/// A file of records (Intel HEX, S-record) read as the memory image it is, as long as it
/// is not big; None for any other file (it is compared as it is).
fn memory_image(side: &Side) -> Option<(firmware::Memory, firmware::Format)> {
    const IMAGE_LIMIT: u64 = 64 << 20;
    if side.part != Part::Whole || side.file_size > IMAGE_LIMIT {
        return None;
    }
    let bytes = side.data.bytes();
    let format = firmware::sniff(&bytes[..bytes.len().min(4096)]);
    if format == firmware::Format::Binary {
        return None;
    }
    firmware::parse(format, bytes).ok().map(|m| (m, format))
}

/// Loads and compares the two files (on the worker). Ok(None) when cancelled.
fn compute(a: &WPath, b: &WPath, cancel: &AtomicBool) -> Result<Option<Loaded>, String> {
    let mut sa = load_side(a).map_err(|e| format!("{a}: {e}"))?;
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let mut sb = load_side(b).map_err(|e| format!("{b}: {e}"))?;
    // Two dumps in `.hex` or `.mot` are compared by address, as the memory they describe, and
    // so is one of them with a `.bin` (which starts where the image does).
    let (ima, imb) = (memory_image(&sa), memory_image(&sb));
    let mut base = 0u64;
    let mut image = None;
    if ima.is_some() || imb.is_some() {
        base = [&ima, &imb]
            .into_iter()
            .flatten()
            .map(|(m, _)| m.base())
            .min()
            .unwrap_or(0);
        for (side, im) in [(&mut sa, &ima), (&mut sb, &imb)] {
            if let Some((m, _)) = im {
                let flat = m.flatten(base, 0xFF)?;
                side.data = Data::Owned(flat);
                side.no_text = Some(NoText::Binary);
                side.lines = Vec::new();
            } else {
                // A binary file against an image: no text either.
                side.no_text = Some(NoText::Binary);
                side.lines = Vec::new();
            }
        }
        image = Some(match (&ima, &imb) {
            (Some((_, f)), _) | (None, Some((_, f))) => f.name(),
            _ => unreachable!("one of them is an image"),
        });
    }
    let Ok(first_diff) = filediff::first_difference_until(sa.data.bytes(), sb.data.bytes(), cancel)
    else {
        return Ok(None);
    };
    let identical = first_diff.is_none() && sa.part == Part::Whole && sb.part == Part::Whole;
    let no_text = sa.no_text.or(sb.no_text);
    let (mut rows, approximate) = if no_text.is_none() {
        diff_sides(&sa, &sb)
    } else {
        (Vec::new(), false)
    };
    // Kept as long as the window: without the room it grew by last.
    rows.shrink_to_fit();
    let blocks = filediff::block_list(&rows);
    Ok(Some(Loaded {
        a: sa,
        b: sb,
        no_text,
        approximate,
        rows,
        blocks,
        identical,
        first_diff,
        base,
        image,
    }))
}

impl Compare {
    fn total_rows(&self) -> usize {
        let Some(l) = self.loaded.get() else {
            return 0;
        };
        match self.mode.get() {
            Mode::Text => l.rows.len(),
            Mode::Hex => {
                let n = l.a.data.bytes().len().max(l.b.data.bytes().len());
                n.div_ceil(HEX_BYTES)
            }
        }
    }

    /// First row of the next (or previous) block of text differences from the current one
    /// (or the top). A lookup in the block list made on the worker.
    fn next_text_diff(&self, forward: bool) -> Option<usize> {
        let l = self.loaded.get()?;
        match self.current.get() {
            Some(from) => filediff::next_block_in(&l.blocks, from, forward),
            None => {
                let top = self.top.get();
                if forward && l.blocks.binary_search(&top).is_ok() {
                    Some(top)
                } else {
                    filediff::next_block_in(&l.blocks, top, forward)
                }
            }
        }
    }

    /// Where N (or Shift+N) goes in hex mode.
    fn hex_jump(&self, forward: bool) -> Option<HexJump> {
        let l = self.loaded.get()?;
        let top = self.top.get();
        let differs = filediff::hex_row_differs(l.a.data.bytes(), l.b.data.bytes(), top, HEX_BYTES);
        Some(hex_jump(self.current.get(), top, differs, forward))
    }

    /// The changed part of a text row, in displayed characters of each side.
    fn row_span(&self, row: usize) -> Option<(Range<usize>, Range<usize>)> {
        let l = self.loaded.get()?;
        let Some(&Row::Changed(x, y)) = l.rows.get(row) else {
            return None;
        };
        let da = viewer::display_units_upto(&l.a.line(x), LINE_CHARS);
        let db = viewer::display_units_upto(&l.b.line(y), LINE_CHARS);
        changed_span(&da, &db)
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

fn title_text(a: &WPath, b: &WPath, state: &str) -> Vec<u16> {
    wide(&format!("{} <-> {} - Compare ({state})", leaf(a), leaf(b)))
}

/// Opens a compare window for `a` (left) and `b` (right); the files are read and compared
/// on a worker thread meanwhile. Errors reading them are shown in the window.
pub fn open(
    owner: HWND,
    a: &WPath,
    b: &WPath,
    theme: &Theme,
    dark: &DarkMode,
) -> Result<(), String> {
    register();
    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let p = &theme.palette;
    let cmp = Box::new(Compare {
        mono: theme.mono.clone(),
        back: Default::default(),
        a_path: a.clone(),
        b_path: b.clone(),
        loaded: OnceCell::new(),
        error: RefCell::new(None),
        rx,
        cancel: cancel.clone(),
        mode: Cell::new(Mode::Text),
        top: Cell::new(0),
        left: Cell::new(0),
        current: Cell::new(None),
        search: Cell::new(None),
        font: Cell::new(HFONT::default()),
        char_w: Cell::new(8),
        char_h: Cell::new(16),
        colors: Colors {
            bg: p.list_bg,
            text: p.list_text,
            dim: p.text_dim,
            list_dim: p.list_dim,
            diff_text: p.diff_text,
            status_bg: p.status_bg,
            removed: p.diff_removed,
            added: p.diff_added,
            changed: p.diff_changed,
            gap: p.diff_gap,
            byte: p.cmp_differs,
        },
    });
    let title = title_text(a, b, "comparing...");
    let ptr = Box::into_raw(cmp);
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
            scale(1300, dpi),
            scale(760, dpi),
            Some(owner),
            None,
            Some(hinstance.into()),
            Some(ptr as *const _),
        )
    }
    // See viewer::open: after a failed creation the state may already be freed.
    .map_err(|e| e.message().trim_end().to_string())?;
    dark.apply_to_window(hwnd, theme.is_dark);
    dark.allow_dark_for_window(hwnd, theme.is_dark && dark.undoc_active());
    if theme.is_dark && dark.undoc_active() {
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
    let (a, b) = (a.clone(), b.clone());
    let hwnd_raw = hwnd.0 as isize;
    let spawned = std::thread::Builder::new()
        .name("sc-file-compare".into())
        .spawn(move || {
            let result = match compute(&a, &b, &cancel) {
                Ok(Some(l)) => Ok(l),
                Ok(None) => return, // the window was closed
                Err(e) => Err(e),
            };
            // A closed window dropped the receiver: the result is dropped here.
            if tx.send(result).is_ok() {
                // SAFETY: PostMessageW is thread-safe; a destroyed window just fails.
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as _)),
                        WM_APP_LOADED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        });
    if let Err(e) = spawned
        && let Some(c) = state(hwnd)
    {
        *c.error.borrow_mut() = Some(e.to_string());
    }
    Ok(())
}

/// The worker's result arrived.
fn on_loaded(c: &Compare, hwnd: HWND) {
    let Ok(result) = c.rx.try_recv() else {
        return;
    };
    let title = match result {
        Ok(l) => {
            c.mode.set(if l.text_ok() { Mode::Text } else { Mode::Hex });
            let t = title_text(&c.a_path, &c.b_path, &l.summary(c.mode.get()));
            let _ = c.loaded.set(l);
            t
        }
        Err(e) => {
            *c.error.borrow_mut() = Some(e);
            title_text(&c.a_path, &c.b_path, "cannot read")
        }
    };
    // SAFETY: valid HWND; NUL-terminated title.
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(title.as_ptr()));
    }
    let first = c
        .loaded
        .get()
        .and_then(|l| first_row(c.mode.get(), &l.blocks, l.first_diff));
    match first {
        Some(row) => go_to(c, hwnd, row),
        None => scroll_to(c, hwnd, 0),
    }
}

fn state<'a>(hwnd: HWND) -> Option<&'a Compare> {
    // SAFETY: GWLP_USERDATA holds the Compare from WM_NCCREATE until WM_NCDESTROY clears it.
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Compare).as_ref() }
}

fn make_font(c: &Compare, hwnd: HWND) {
    // SAFETY: valid HWND; the font is owned by the window and replaced/deleted once.
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let font = mono_font(c.mono.as_ref(), dpi, false, false);
        let old = c.font.replace(font);
        if !old.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(old.0));
        }
        let hdc = GetDC(Some(hwnd));
        let prev = SelectObject(hdc, HGDIOBJ(font.0));
        let mut tm = TEXTMETRICW::default();
        let _ = GetTextMetricsW(hdc, &mut tm);
        SelectObject(hdc, prev);
        ReleaseDC(Some(hwnd), hdc);
        c.char_w.set(tm.tmAveCharWidth.max(1));
        c.char_h.set(tm.tmHeight.max(1));
    }
}

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut rc = RECT::default();
    // SAFETY: valid HWND.
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    (rc.right - rc.left, rc.bottom - rc.top)
}

fn page_rows(c: &Compare, hwnd: HWND) -> usize {
    let (_, h) = client_size(hwnd);
    let ch = c.char_h.get();
    // Header line, rows, status line.
    ((h - 2 * ch - 8) / ch).max(1) as usize
}

/// Characters that fit in one half of the window.
fn half_cols(c: &Compare, hwnd: HWND) -> usize {
    let (w, _) = client_size(hwnd);
    ((w / 2 - 8) / c.char_w.get()).max(1) as usize
}

fn update_scrollbar(c: &Compare, hwnd: HWND) {
    let total = c.total_rows();
    let page = page_rows(c, hwnd);
    let max_top = total.saturating_sub(page);
    if c.top.get() > max_top {
        c.top.set(max_top);
    }
    let (pos, nmax, npage) = if total <= SCROLL_MAX as usize {
        (
            c.top.get() as i32,
            total.saturating_sub(1) as i32,
            page as u32,
        )
    } else {
        let f = SCROLL_MAX as f64 / total as f64;
        (
            (c.top.get() as f64 * f) as i32,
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

fn scroll_to(c: &Compare, hwnd: HWND, top: usize) {
    let max_top = c.total_rows().saturating_sub(page_rows(c, hwnd));
    c.top.set(top.min(max_top));
    update_scrollbar(c, hwnd);
    // SAFETY: valid HWND.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Shows difference `row`: a few rows of context above it and, for a changed line, its
/// changed part scrolled into view.
fn go_to(c: &Compare, hwnd: HWND, row: usize) {
    c.current.set(Some(row));
    if c.mode.get() == Mode::Text
        && let Some((sa, sb)) = c.row_span(row)
    {
        let start = sa.start.min(sb.start);
        let visible = half_cols(c, hwnd).saturating_sub(NUM_CHARS).max(1);
        let left = c.left.get();
        if start < left || start >= left + visible.saturating_sub(4) {
            c.left.set(start.saturating_sub(8));
        }
    }
    scroll_to(c, hwnd, row.saturating_sub(CONTEXT));
}

/// Fills `rc` with `color` on `hdc`.
///
/// # Safety
/// `hdc` must be a valid device context.
unsafe fn fill(hdc: HDC, rc: &RECT, color: COLORREF) {
    // SAFETY: valid DC (caller); the brush is deleted here.
    unsafe {
        let b = CreateSolidBrush(color);
        FillRect(hdc, rc, b);
        let _ = DeleteObject(HGDIOBJ(b.0));
    }
}

/// Draws `text` at character column `col` of a pane starting at `x`.
///
/// # Safety
/// `hdc` must be a valid device context.
unsafe fn text_at(hdc: HDC, x: i32, cw: i32, col: usize, y: i32, text: &[u16]) {
    // SAFETY: valid DC (caller).
    unsafe {
        let _ = TextOutW(hdc, x + 4 + col as i32 * cw, y, text);
    }
}

fn paint(c: &Compare, hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: BeginPaint/EndPaint pair; what is made here is deleted here; the back buffer
    // is the window's (`Compare::back`) and outlives the paint.
    unsafe {
        let hdc = BeginPaint(hwnd, &mut ps);
        let (w, h) = client_size(hwnd);
        let rc = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        let Some(mem) = c.back.dc(hdc, w, h) else {
            let _ = EndPaint(hwnd, &ps);
            return;
        };
        let k = c.colors;
        fill(mem, &rc, k.bg);
        let old_font = SelectObject(mem, HGDIOBJ(c.font.get().0));
        SetBkMode(mem, TRANSPARENT);
        let (ch, cw) = (c.char_h.get(), c.char_w.get());
        let half = w / 2;
        let cols = half_cols(c, hwnd);
        let loaded = c.loaded.get();
        // Header: the two file names.
        let header = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: ch + 4,
        };
        fill(mem, &header, k.status_bg);
        SetTextColor(mem, k.dim);
        for (x, path, side) in [
            (0, &c.a_path, loaded.map(|l| &l.a)),
            (half, &c.b_path, loaded.map(|l| &l.b)),
        ] {
            let mut t = path.to_string();
            if let Some(s) = side {
                t.push_str(&format!("  ({} bytes)", group_thousands(s.file_size)));
                if let Some(note) = viewer::part_note(s.part) {
                    t.push_str(&format!("  {note}"));
                }
            }
            let t: Vec<u16> = t.encode_utf16().collect();
            text_at(mem, x, cw, 0, 2, fit(&t, cols));
        }
        let y0 = ch + 6;
        match loaded {
            None => {
                let msg = match c.error.borrow().as_ref() {
                    Some(e) => format!("Cannot compare: {e}"),
                    None => "Comparing... (Esc cancels)".to_string(),
                };
                SetTextColor(mem, k.text);
                let msg: Vec<u16> = msg.encode_utf16().collect();
                text_at(mem, 0, cw, 0, y0, &msg);
            }
            Some(l) => paint_rows(c, l, mem, hwnd, y0, half, cols),
        }
        // The line between the halves.
        let sep = RECT {
            left: half - 1,
            top: ch + 4,
            right: half,
            bottom: h - ch - 4,
        };
        if loaded.is_some() {
            fill(mem, &sep, k.dim);
        }
        // Status line.
        let srect = RECT {
            left: 0,
            top: h - ch - 4,
            right: w,
            bottom: h,
        };
        fill(mem, &srect, k.status_bg);
        SetTextColor(mem, k.dim);
        let status = match (loaded, c.search.get()) {
            (None, _) => "Esc: close".to_string(),
            (Some(_), Some(s)) => format!(
                "Looking for the {} difference... at offset 0x{:X}   Esc: stop",
                if s.forward { "next" } else { "previous" },
                s.pos
            ),
            (Some(l), None) => {
                let mode = match c.mode.get() {
                    Mode::Text => format!("Text {} / {}", l.a.encoding.name(), l.b.encoding.name()),
                    Mode::Hex => "Hex".to_string(),
                };
                let note = match l.image {
                    Some(kind) => Some(format!("{kind} images, by address")),
                    None => note(l.no_text, l.approximate && c.mode.get() == Mode::Text)
                        .map(str::to_string),
                }
                .map_or_else(String::new, |n| format!("   ({n})"));
                format!(
                    "{}   {mode}{note}   N/Shift+N: next/previous difference   {}Esc: close",
                    l.summary(c.mode.get()),
                    if l.text_ok() { "H: text/hex   " } else { "" },
                )
            }
        };
        let s: Vec<u16> = status.encode_utf16().collect();
        let _ = TextOutW(mem, 4, h - ch - 2, &s);
        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old_font);
        let _ = EndPaint(hwnd, &ps);
    }
}

/// The rows of both panes.
///
/// # Safety
/// `mem` must be a valid device context with the font selected.
unsafe fn paint_rows(
    c: &Compare,
    l: &Loaded,
    mem: HDC,
    hwnd: HWND,
    y0: i32,
    half: i32,
    cols: usize,
) {
    let k = c.colors;
    let (ch, cw) = (c.char_h.get(), c.char_w.get());
    let rows = page_rows(c, hwnd);
    let total = c.total_rows();
    let (ba, bb) = (l.a.data.bytes(), l.b.data.bytes());
    // SAFETY: valid DC (caller).
    unsafe {
        for r in 0..rows {
            let i = c.top.get() + r;
            if i >= total {
                break;
            }
            let y = y0 + r as i32 * ch;
            let band = |x: i32| RECT {
                left: x,
                top: y,
                right: x + half - 1,
                bottom: y + ch,
            };
            match c.mode.get() {
                Mode::Text => {
                    let (la, lb, bg_a, bg_b) = match l.rows[i] {
                        Row::Same(x, y) => (Some(x), Some(y), None, None),
                        Row::Removed(x) => (Some(x), None, Some(k.removed), Some(k.gap)),
                        Row::Added(y) => (None, Some(y), Some(k.gap), Some(k.added)),
                        Row::Changed(x, y) => (Some(x), Some(y), Some(k.changed), Some(k.changed)),
                    };
                    let spans = c.row_span(i);
                    let visible = cols.saturating_sub(NUM_CHARS);
                    let left = c.left.get();
                    for (x, bg, line, side, span) in [
                        (0, bg_a, la, &l.a, spans.as_ref().map(|s| s.0.clone())),
                        (half, bg_b, lb, &l.b, spans.as_ref().map(|s| s.1.clone())),
                    ] {
                        if let Some(bg) = bg {
                            fill(mem, &band(x), bg);
                        }
                        let Some(n) = line else {
                            continue;
                        };
                        let (dim, text) = match bg {
                            Some(_) => (k.dim, k.diff_text),
                            None => (k.list_dim, k.text),
                        };
                        SetTextColor(mem, dim);
                        let num: Vec<u16> = format!("{:>6} ", n + 1).encode_utf16().collect();
                        text_at(mem, x, cw, 0, y, &num);
                        SetTextColor(mem, text);
                        let t = viewer::display_units_upto(&side.line(n), LINE_CHARS);
                        let from = left.min(t.len());
                        let to = (left + visible).min(t.len());
                        text_at(mem, x, cw, NUM_CHARS, y, &t[from..to]);
                        // The changed part again, in the highlight color.
                        if let Some(s) = span {
                            let (s0, s1) = (s.start.max(from), s.end.min(to));
                            if s0 < s1 {
                                SetTextColor(mem, k.byte);
                                text_at(mem, x, cw, NUM_CHARS + s0 - from, y, &t[s0..s1]);
                            }
                        }
                    }
                }
                Mode::Hex => {
                    let differs = filediff::hex_row_differs(ba, bb, i, HEX_BYTES);
                    for (x, bytes, other) in [(0, ba, bb), (half, bb, ba)] {
                        if differs {
                            fill(mem, &band(x), k.changed);
                        }
                        SetTextColor(mem, if differs { k.diff_text } else { k.text });
                        let line = hex_line(bytes, i, l.base);
                        text_at(mem, x, cw, 0, y, fit(&line, cols));
                        if !differs || line.is_empty() {
                            continue;
                        }
                        // Differing bytes again, in the highlight color (within the pane).
                        SetTextColor(mem, k.byte);
                        for j in 0..HEX_BYTES {
                            let at = i * HEX_BYTES + j;
                            let Some(&b) = bytes.get(at) else {
                                break;
                            };
                            if other.get(at) == Some(&b) {
                                continue;
                            }
                            let (hc, ac) = hex_byte_col(j);
                            if hc + 2 <= cols {
                                let hx: Vec<u16> = format!("{b:02X}").encode_utf16().collect();
                                text_at(mem, x, cw, hc, y, &hx);
                            }
                            if ac < cols {
                                let ach = [line.get(ac).copied().unwrap_or(0x2E)];
                                text_at(mem, x, cw, ac, y, &ach);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn shift_down() -> bool {
    // SAFETY: no preconditions.
    unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 }
}

fn jump(c: &Compare, hwnd: HWND, forward: bool) {
    stop_search(c, hwnd);
    match c.mode.get() {
        Mode::Text => {
            if let Some(row) = c.next_text_diff(forward) {
                go_to(c, hwnd, row);
            }
        }
        Mode::Hex => match c.hex_jump(forward) {
            Some(HexJump::Row(row)) => go_to(c, hwnd, row),
            Some(HexJump::Search(s)) => {
                c.search.set(Some(s));
                search_slice(c, hwnd);
            }
            None => {}
        },
    }
}

/// Runs the hex search for one slice of time; if it is not done, the timer goes on with it
/// (timer ticks come after input and painting, so the window stays usable meanwhile).
fn search_slice(c: &Compare, hwnd: HWND) {
    let (Some(s), Some(l)) = (c.search.get(), c.loaded.get()) else {
        stop_search(c, hwnd);
        return;
    };
    let started = Instant::now();
    let end = run_search(
        l.a.data.bytes(),
        l.b.data.bytes(),
        s,
        SEARCH_STEP,
        &mut || started.elapsed() < SEARCH_SLICE,
    );
    match end {
        SearchEnd::Row(row) => {
            stop_search(c, hwnd);
            go_to(c, hwnd, row);
        }
        SearchEnd::Nothing => stop_search(c, hwnd),
        SearchEnd::Paused(s) => {
            c.search.set(Some(s));
            // SAFETY: valid HWND; setting the same timer again only restarts it.
            unsafe {
                SetTimer(Some(hwnd), SEARCH_TIMER, USER_TIMER_MINIMUM, None);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }
}

/// Stops a running hex search, if any.
fn stop_search(c: &Compare, hwnd: HWND) {
    if c.search.take().is_some() {
        // SAFETY: valid HWND; the timer may already be gone.
        unsafe {
            let _ = KillTimer(Some(hwnd), SEARCH_TIMER);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn on_key(c: &Compare, hwnd: HWND, vk: VIRTUAL_KEY) -> bool {
    if c.search.get().is_some() {
        match vk {
            // A search is running: N goes on with it, Esc stops it, any other key stops it
            // and then does what it does.
            VK_F8 => return true,
            _ if vk.0 == u16::from(b'N') => return true,
            VK_ESCAPE => {
                stop_search(c, hwnd);
                return true;
            }
            _ => stop_search(c, hwnd),
        }
    }
    let page = page_rows(c, hwnd);
    let top = c.top.get();
    let manual = |t: usize| {
        c.current.set(None);
        scroll_to(c, hwnd, t);
    };
    match vk {
        VK_ESCAPE => {
            // Closed after this returns: destroying the window now would free `c` while it
            // is borrowed here.
            // SAFETY: valid HWND.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        VK_TAB => toggle_mode(c, hwnd),
        _ if vk.0 == u16::from(b'H') => toggle_mode(c, hwnd),
        VK_F8 => jump(c, hwnd, !shift_down()),
        _ if vk.0 == u16::from(b'N') => jump(c, hwnd, !shift_down()),
        VK_DOWN => manual(top + 1),
        VK_UP => manual(top.saturating_sub(1)),
        VK_NEXT | VK_SPACE => manual(top + page),
        VK_PRIOR => manual(top.saturating_sub(page)),
        VK_HOME => {
            c.left.set(0);
            manual(0);
        }
        VK_END => manual(usize::MAX),
        VK_RIGHT if c.mode.get() == Mode::Text => {
            c.left.set((c.left.get() + 8).min(LINE_CHARS));
            scroll_to(c, hwnd, top);
        }
        VK_LEFT if c.mode.get() == Mode::Text => {
            c.left.set(c.left.get().saturating_sub(8));
            scroll_to(c, hwnd, top);
        }
        _ => return false,
    }
    true
}

fn toggle_mode(c: &Compare, hwnd: HWND) {
    let Some(l) = c.loaded.get() else {
        return;
    };
    if !l.text_ok() {
        return;
    }
    stop_search(c, hwnd);
    c.mode.set(match c.mode.get() {
        Mode::Text => Mode::Hex,
        Mode::Hex => Mode::Text,
    });
    c.left.set(0);
    c.current.set(None);
    match first_row(c.mode.get(), &l.blocks, l.first_diff) {
        Some(row) => go_to(c, hwnd, row),
        None => scroll_to(c, hwnd, 0),
    }
}

fn on_vscroll(c: &Compare, hwnd: HWND, code: u32) {
    let page = page_rows(c, hwnd);
    let top = c.top.get();
    let total = c.total_rows();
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
    stop_search(c, hwnd);
    c.current.set(None);
    scroll_to(c, hwnd, target);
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
    // SAFETY: (whole function) standard window procedure; the Compare pointer is managed in
    // WM_NCCREATE / WM_NCDESTROY and only shared references are made from it.
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        if msg == WM_NCDESTROY {
            let p = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut Compare;
            if !p.is_null() {
                let c = Box::from_raw(p);
                // A running worker stops; its result (if any) is dropped with the receiver.
                c.cancel.store(true, Ordering::Relaxed);
                let f = c.font.get();
                if !f.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let Some(c) = state(hwnd) else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_CREATE => {
                make_font(c, hwnd);
                LRESULT(0)
            }
            WM_APP_LOADED => {
                on_loaded(c, hwnd);
                LRESULT(0)
            }
            WM_SIZE => {
                update_scrollbar(c, hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                paint(c, hwnd);
                LRESULT(0)
            }
            WM_KEYDOWN => {
                if on_key(c, hwnd, VIRTUAL_KEY(wparam.0 as u16)) {
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                let lines = (delta.abs() / 40).max(1) as usize;
                let top = c.top.get();
                let t = if delta < 0 {
                    top + lines
                } else {
                    top.saturating_sub(lines)
                };
                stop_search(c, hwnd);
                c.current.set(None);
                scroll_to(c, hwnd, t);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == SEARCH_TIMER => {
                search_slice(c, hwnd);
                LRESULT(0)
            }
            WM_VSCROLL => {
                on_vscroll(c, hwnd, (wparam.0 & 0xFFFF) as u32);
                LRESULT(0)
            }
            WM_DPICHANGED => {
                make_font(c, hwnd);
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

    #[test]
    fn summaries() {
        assert_eq!(summary(true, Some(0), None), "files are identical");
        assert_eq!(summary(false, Some(1), Some(4)), "1 difference");
        assert_eq!(summary(false, Some(3), Some(4)), "3 differences");
        assert_eq!(
            summary(false, None, Some(0x1F)),
            "files differ from offset 0x1F"
        );
        // Same text with other line ends or encoding: bytes differ, lines do not.
        assert_eq!(
            summary(false, Some(0), Some(2)),
            "same text, bytes differ (line ends or encoding)"
        );
    }

    #[test]
    fn changed_spans() {
        let u = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        assert_eq!(
            changed_span(&u("hello world"), &u("hello there")),
            Some((6..11, 6..11))
        );
        assert_eq!(changed_span(&u("abc"), &u("abXc")), Some((2..2, 2..3)));
        assert_eq!(changed_span(&u("same"), &u("same")), None);
        assert_eq!(changed_span(&u("aaa"), &u("aa")), Some((2..3, 2..2)));
    }

    #[test]
    fn notes() {
        assert_eq!(
            note(Some(NoText::Binary), false),
            Some("binary file: hex only")
        );
        assert_eq!(
            note(Some(NoText::TooLarge), false),
            Some("file over 64 MB: hex only")
        );
        assert_eq!(note(None, true), Some("diff simplified: it took too long"));
        assert_eq!(note(None, false), None);
    }

    #[test]
    fn rows_fit_their_half() {
        let line: Vec<u16> = "0123456789".encode_utf16().collect();
        assert_eq!(fit(&line, 4).len(), 4);
        assert_eq!(fit(&line, 40).len(), 10);
    }

    #[test]
    fn first_rows() {
        let rows = [
            Row::Same(0, 0),
            Row::Same(1, 1),
            Row::Changed(2, 2),
            Row::Same(3, 3),
        ];
        let blocks = |r: &[Row]| filediff::block_list(r);
        assert_eq!(first_row(Mode::Text, &blocks(&rows), Some(9)), Some(2));
        assert_eq!(
            first_row(Mode::Text, &blocks(&[Row::Removed(0)]), Some(0)),
            Some(0)
        );
        assert_eq!(first_row(Mode::Text, &blocks(&rows[..2]), None), None);
        assert_eq!(
            first_row(Mode::Hex, &[], Some(0x45)),
            Some(4),
            "from the known offset"
        );
        assert_eq!(first_row(Mode::Hex, &[], None), None);
    }

    /// The bytes of `s` in `encoding`, after `bom` bytes that are not text.
    fn encoded(s: &str, encoding: Encoding, bom: usize) -> Vec<u8> {
        let mut bytes = vec![0xEE; bom];
        match encoding {
            Encoding::Utf16 => bytes.extend(s.encode_utf16().flat_map(u16::to_le_bytes)),
            _ => bytes.extend_from_slice(s.as_bytes()),
        }
        bytes
    }

    #[test]
    fn lines_of_the_bytes_are_the_lines_of_the_decoded_text() {
        let texts = [
            "",
            "a",
            "a\n",
            "a\r\nb",
            "a\n\nb\n",
            "\n",
            "\n\n",
            "\r\n",
            "\r",
            "a\rb\n\r\n",
            "x\r\r\ny",
            "Жук\r\nёлка\nlast",
            "\u{0A0D}\u{0D0A}\n\u{010A}",
        ];
        for s in texts {
            for (encoding, bom) in [
                (Encoding::Utf8, 0),
                (Encoding::Utf8, 3),
                (Encoding::Ansi, 0),
                (Encoding::Utf16, 0),
                (Encoding::Utf16, 2),
            ] {
                // The ANSI code page is whatever this PC has: plain ASCII there.
                if encoding == Encoding::Ansi && !s.is_ascii() {
                    continue;
                }
                let bytes = encoded(s, encoding, bom);
                let whole = viewer::decode(&bytes, encoding, bom);
                let want: Vec<Vec<u16>> = filediff::split_lines(&whole)
                    .iter()
                    .map(|l| l.to_vec())
                    .collect();
                let ranges = line_ranges(&bytes, encoding, bom, usize::MAX).unwrap();
                let got: Vec<Vec<u16>> = ranges
                    .iter()
                    .map(|&(a, b)| viewer::decode(&bytes[a as usize..b as usize], encoding, 0))
                    .collect();
                assert_eq!(got, want, "{s:?} as {encoding:?} after {bom}");
                // No more lines than asked for: one too many is a refusal.
                assert!(line_ranges(&bytes, encoding, bom, want.len()).is_some());
                if !want.is_empty() {
                    assert!(line_ranges(&bytes, encoding, bom, want.len() - 1).is_none());
                }
            }
        }
        // Half a UTF-16 unit at the end is no text, as for the decoder.
        let mut odd = encoded("a\nb", Encoding::Utf16, 0);
        odd.push(0x0A);
        assert_eq!(
            line_ranges(&odd, Encoding::Utf16, 0, 9),
            Some(vec![(0, 2), (4, 6)])
        );
    }

    /// A side with this text, for the diff.
    fn side_of(s: &str, encoding: Encoding) -> Side {
        let bytes = encoded(s, encoding, 0);
        let lines = line_ranges(&bytes, encoding, 0, usize::MAX).unwrap();
        Side {
            file_size: bytes.len() as u64,
            data: Data::Owned(bytes),
            part: Part::Whole,
            encoding,
            no_text: None,
            lines,
        }
    }

    #[test]
    fn the_same_text_in_two_encodings_has_no_changed_lines() {
        let text = "first\r\nвторая строка\r\nthird\r\n";
        let other = "first\r\nдругая строка\r\nthird\r\n";
        let same = |rows: &[Row]| rows.iter().all(|r| r.is_same());
        for (ea, eb) in [
            (Encoding::Utf8, Encoding::Utf8),
            (Encoding::Utf16, Encoding::Utf16),
            (Encoding::Utf8, Encoding::Utf16),
            (Encoding::Utf16, Encoding::Utf8),
        ] {
            let (rows, _) = diff_sides(&side_of(text, ea), &side_of(text, eb));
            assert!(
                rows.len() == 3 && same(&rows),
                "{ea:?} and {eb:?}: {rows:?}"
            );
            // Other line ends are the same lines too.
            let unix = text.replace("\r\n", "\n");
            let (rows, _) = diff_sides(&side_of(text, ea), &side_of(&unix, eb));
            assert!(
                rows.len() == 3 && same(&rows),
                "{ea:?} and {eb:?}, LF: {rows:?}"
            );
            let (rows, _) = diff_sides(&side_of(text, ea), &side_of(other, eb));
            assert_eq!(
                rows,
                [Row::Same(0, 0), Row::Changed(1, 1), Row::Same(2, 2)],
                "{ea:?} and {eb:?}"
            );
        }
        // A shown line is the decoded text, cut where it can no longer be shown.
        let side = side_of("ab\r\nЖук", Encoding::Utf16);
        assert_eq!(String::from_utf16_lossy(&side.line(1)), "Жук");
        assert!(side.line(7).is_empty());
        let long = side_of(&"x".repeat(LINE_CHARS * 5), Encoding::Utf8);
        assert_eq!(long.line(0).len(), LINE_CHARS * 4 + 4);
    }

    #[test]
    fn too_many_lines_means_hex_only() {
        assert_eq!(
            text_refusal(false, 10, || TEXT_LINES + 1),
            Some(NoText::TooManyLines)
        );
        assert_eq!(text_refusal(false, 10, || TEXT_LINES), None);
        assert_eq!(
            text_refusal(true, 10, || unreachable!("binary: not counted")),
            Some(NoText::Binary)
        );
        assert_eq!(
            text_refusal(false, TEXT_LIMIT + 1, || unreachable!(
                "too large: not counted"
            )),
            Some(NoText::TooLarge)
        );
        assert_eq!(
            note(Some(NoText::TooManyLines), false),
            Some("over 2 million lines: hex only")
        );
    }

    #[test]
    fn hex_jumps() {
        let search = |pos, forward| HexJump::Search(HexSearch { pos, forward });
        // From the difference last jumped to.
        assert_eq!(hex_jump(Some(3), 0, false, true), search(64, true));
        assert_eq!(hex_jump(Some(3), 0, false, false), search(48, false));
        // From the top: a differing top row is the next difference.
        assert_eq!(hex_jump(None, 5, true, true), HexJump::Row(5));
        assert_eq!(hex_jump(None, 5, false, true), search(96, true));
        assert_eq!(hex_jump(None, 5, true, false), search(80, false));
    }

    #[test]
    fn hex_searches_run_in_slices() {
        let a = vec![0u8; 4096];
        let mut b = a.clone();
        b[3000] = 1;
        let start = HexSearch {
            pos: 16,
            forward: true,
        };
        // Two steps of 100 bytes per slice: the search pauses where it got to.
        let mut left = 2;
        let mut two_steps = || {
            left -= 1;
            left > 0
        };
        assert_eq!(
            run_search(&a, &b, start, 100, &mut two_steps),
            SearchEnd::Paused(HexSearch {
                pos: 216,
                forward: true
            })
        );
        assert_eq!(
            run_search(&a, &b, start, 100, &mut || true),
            SearchEnd::Row(3000 / HEX_BYTES)
        );
        let back = HexSearch {
            pos: 2992,
            forward: false,
        };
        assert_eq!(
            run_search(&a, &b, back, 100, &mut || true),
            SearchEnd::Nothing
        );
        let end = HexSearch {
            pos: 4096,
            forward: false,
        };
        assert_eq!(
            run_search(&a, &b, end, 100, &mut || true),
            SearchEnd::Row(3000 / HEX_BYTES)
        );
    }

    #[test]
    fn hex_columns_match_the_row() {
        let line = String::from_utf16_lossy(&hex_line(b"0123456789ABCDEF", 0, 0));
        for i in [0usize, 7, 8, 15] {
            let (hc, ac) = hex_byte_col(i);
            let byte = b"0123456789ABCDEF"[i];
            assert_eq!(&line[hc..hc + 2], format!("{byte:02X}"), "hex of byte {i}");
            assert_eq!(line.as_bytes()[ac], byte, "ascii of byte {i}");
        }
    }

    #[test]
    fn a_hex_file_and_the_binary_of_it_are_the_same_image() {
        let dir = std::env::temp_dir().join(format!("sc_cmp_img_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin: Vec<u8> = (0..=255u8).cycle().take(300).collect();
        let mut m = firmware::Memory::from_flat(0x0800_0000, bin.clone());
        m.line_len = 32;
        let write = |name: &str, bytes: &[u8]| {
            let f = dir.join(name);
            std::fs::write(&f, bytes).unwrap();
            WPath::parse(&f.to_string_lossy()).unwrap()
        };
        let hex = write("a.hex", firmware::write_ihex(&m).as_bytes());
        let binf = write("a.bin", &bin);
        let cancel = AtomicBool::new(false);
        let l = compute(&hex, &binf, &cancel).unwrap().unwrap();
        assert!(l.identical, "same bytes");
        assert_eq!(l.base, 0x0800_0000);
        assert_eq!(l.image, Some("Intel HEX"));
        // One byte changed in the binary is found, and told by its address.
        let mut other = bin.clone();
        other[0x20] ^= 0xFF;
        let binf2 = write("b.bin", &other);
        let l = compute(&hex, &binf2, &cancel).unwrap().unwrap();
        assert!(!l.identical);
        assert_eq!(l.first_diff, Some(0x20));
        assert!(
            l.summary(Mode::Hex).contains("0x8000020"),
            "{}",
            l.summary(Mode::Hex)
        );
        // The same image in the S-record form is the same too.
        let mot = write("a.mot", firmware::write_srec(&m).as_bytes());
        let l = compute(&hex, &mot, &cancel).unwrap().unwrap();
        assert!(l.identical);
        // Plain text files are compared as they were.
        let t1 = write("1.txt", b"one\ntwo\n");
        let t2 = write("2.txt", b"one\n2\n");
        let l = compute(&t1, &t2, &cancel).unwrap().unwrap();
        assert!(l.image.is_none() && l.text_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
