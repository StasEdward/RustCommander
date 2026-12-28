//! F3 quick viewer: text, picture or hex view of a file, memory-mapped where that is safe.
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
//! The file is opened and read on a worker thread (`start_load`), since a share or a stick
//! may take seconds and the viewer lives on the thread of the panels. Opening waits for it
//! only a moment (`QUICK_LOAD`); a file that is not there by then gets its window at once,
//! empty and saying "Loading...", and is shown when the read ends. Closing that window
//! stops the read.
//!
//! Text mode finds rows from byte offsets as it draws and scrolls (`Rows`), and its scroll
//! bar is by bytes, so it needs no line index and stays quick on files of many GB.
//!
//! Keys: Esc or F3 closes, H (or Tab) switches text/hex, arrows, PgUp/PgDn, Home/End,
//! mouse wheel. The mouse selects (a double click a word), as do Shift and the arrows;
//! Ctrl+A selects all, Ctrl+C copies. Pictures have keys of their own (`picture`).

mod markdown;
mod picture;
mod select;

use crate::darkmode::DarkMode;
use crate::theme::{Theme, code_bg, mono_font};
use crate::util::{app_icons, scale, set_clipboard_text, wide};
use crate::window;
use markdown::Rendered;
use memchr::memchr_iter;
use picture::Picture;
use sc_core::format::group_thousands;
use sc_core::path::WPath;
use sc_core::settings::FontSpec;
use sc_core::settings::WindowPlacement;
use select::{RowCells, Selection, Step, char_col, hex_col};
use std::cell::{Cell, OnceCell, Ref, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, PoisonError};
use std::time::Duration;
use windows::Win32::Foundation::{
    COLORREF, CloseHandle, GENERIC_READ, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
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
/// Posted to a viewer that opened before its file was read: the read has ended.
const WM_APP_LOADED: u32 = WM_APP + 1;
/// How long opening waits for the file before it shows the window without it. A file on
/// an internal disk is there long before; a share or a stick may take seconds, and the
/// panels must not stand still for them.
const QUICK_LOAD: Duration = Duration::from_millis(150);
/// Largest in-memory copy of a file that cannot be mapped (open for writing elsewhere).
pub(crate) const SNAPSHOT_LIMIT: u64 = 64 << 20;
/// Files above this open in hex mode (most such files are not text). H switches any file
/// to text: text mode keeps no line index (see `Rows`), so that is cheap at any size.
const TEXT_DEFAULT_LIMIT: u64 = 256 << 20;
/// Largest Markdown file shown rendered: the whole of it is laid out at once.
const MD_LIMIT: u64 = 8 << 20;
/// Characters decoded per line at most (very long lines are cut on screen).
pub(crate) const MAX_LINE_CHARS: usize = 4096;
/// Bytes of one text row at most: a longer line goes on in the next row (see `Rows`).
const ROW_BYTES: usize = MAX_LINE_CHARS * 4;
/// How far a step up looks back for the start of a line (see `Rows`).
const BACK_WINDOW: usize = 1 << 20;
const HEX_BYTES: usize = 16;
const TAB: usize = 4;
/// Where the text begins in the window, in pixels.
const ORIGIN: POINT = POINT { x: 4, y: 2 };
/// Scrolls while the mouse is held outside the text, selecting on.
const TIMER_SCROLL: usize = 1;
const SCROLL_INTERVAL_MS: u32 = 50;
/// The window stopped being resized: the Markdown is laid out for its new width.
const TIMER_RELAYOUT: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Text,
    Hex,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
    pub sel_bg: COLORREF,
    pub sel_text: COLORREF,
    /// Markdown: headings, links, and the band behind code.
    pub heading: COLORREF,
    pub link: COLORREF,
    pub code_bg: COLORREF,
    /// Dim text on `bg`.
    pub list_dim: COLORREF,
}

/// What reading a file gives: its bytes, its size on disk, and how much of it they are.
pub(crate) type Loaded = (Data, u64, Part);
/// A file read for the viewer, and the picture in it if it is named as one: that, or why
/// it cannot be shown.
type Read = (Loaded, Option<Result<Picture, String>>);

/// The file a viewer shows, and what its first bytes say about it.
struct Doc {
    data: Data,
    /// File size on disk (data may hold less, see `part`).
    file_size: u64,
    part: Part,
    encoding: Encoding,
    /// Byte offset where text starts (after a BOM).
    text_start: usize,
    /// The file's Markdown, for a Markdown file.
    md: Option<Markdown>,
    /// The picture in it: what text mode shows, if there is one.
    picture: Option<Picture>,
    /// Why a file named as a picture is not shown as one.
    no_picture: Option<String>,
    /// The view it opens in: hex for a binary or a very large file.
    mode: Mode,
}

impl Doc {
    /// What a viewer shows while its file is being read: an empty file.
    fn blank() -> Doc {
        Doc {
            data: Data::Empty,
            file_size: 0,
            part: Part::Whole,
            encoding: Encoding::Utf8,
            text_start: 0,
            md: None,
            picture: None,
            no_picture: None,
            mode: Mode::Text,
        }
    }

    /// The file `path` as read, with the picture in it.
    fn with_picture(path: &WPath, (loaded, picture): Read) -> Doc {
        let mut doc = Doc::new(path, loaded);
        match picture {
            Some(Ok(p)) => {
                doc.picture = Some(p);
                doc.mode = Mode::Text;
            }
            Some(Err(e)) => doc.no_picture = Some(e),
            None => {}
        }
        doc
    }

    /// The file `path` as read.
    fn new(path: &WPath, (data, file_size, part): Loaded) -> Doc {
        let (encoding, text_start) = detect_encoding(data.bytes());
        let binary = encoding == Encoding::Ansi && data.bytes().iter().take(8192).any(|&b| b == 0);
        let mode = if file_size > TEXT_DEFAULT_LIMIT || binary {
            Mode::Hex
        } else {
            Mode::Text
        };
        // Laid out for the window's width when it gets one (WM_SIZE).
        let md = (mode == Mode::Text && markdown_for(path, file_size, part, binary))
            .then(|| Markdown::new(data.bytes(), encoding, text_start, 80));
        Doc {
            data,
            file_size,
            part,
            encoding,
            text_start,
            md,
            picture: None,
            no_picture: None,
            mode,
        }
    }

    /// The top it opens at.
    fn top(&self) -> usize {
        match self.mode {
            Mode::Text if self.md.is_none() => self.text_start,
            _ => 0,
        }
    }
}

/// A file being read on a worker thread, and where its result goes.
#[derive(Default)]
struct Slot {
    state: Mutex<SlotState>,
    ready: Condvar,
    /// The viewer is gone: the read may stop.
    stop: AtomicBool,
}

#[derive(Default)]
struct SlotState {
    result: Option<Result<Read, String>>,
    /// The window to tell (`WM_APP_LOADED`) once there is a result.
    window: Option<isize>,
}

impl Slot {
    fn lock(&self) -> MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn post(window: isize) {
        // SAFETY: posting to a window handle; one that is gone makes the call fail, which
        // is all that happens. `abandon` takes the handle away before the window goes.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(window as *mut core::ffi::c_void)),
                WM_APP_LOADED,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    /// The worker's: the result of the read, and word of it to a window that waits.
    fn finish(&self, result: Result<Read, String>) {
        let mut s = self.lock();
        s.result = Some(result);
        if let Some(window) = s.window {
            Slot::post(window);
        }
        drop(s);
        self.ready.notify_all();
    }

    /// The result, if it comes within `patience`.
    fn wait(&self, patience: Duration) -> Option<Result<Read, String>> {
        let (mut s, _) = self
            .ready
            .wait_timeout_while(self.lock(), patience, |s| s.result.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        s.result.take()
    }

    /// `hwnd` is told when the result is there, at once if it already is.
    fn tell(&self, hwnd: HWND) {
        let mut s = self.lock();
        s.window = Some(hwnd.0 as isize);
        if s.result.is_some() {
            Slot::post(hwnd.0 as isize);
        }
    }

    fn take(&self) -> Option<Result<Read, String>> {
        self.lock().result.take()
    }

    /// Nobody wants the result any more: the read stops at its next chunk, and nothing is
    /// posted to the window that closed.
    fn abandon(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let mut s = self.lock();
        s.window = None;
        s.result = None;
    }
}

/// Reads `path` on a worker thread, and decodes the picture in it. Without a thread to be
/// had it is read here, as it always was.
fn start_load(path: &WPath) -> Arc<Slot> {
    let slot = Arc::new(Slot::default());
    let (worker, p) = (slot.clone(), path.clone());
    let spawned = std::thread::Builder::new()
        .name("viewer-load".into())
        .spawn(move || {
            let read = std::panic::AssertUnwindSafe(|| {
                let loaded = load_stoppable(&p, &safe_to_map, SNAPSHOT_LIMIT, &worker.stop)?;
                if worker.stop.load(Ordering::Relaxed) {
                    return Err("The viewer was closed.".to_string());
                }
                let picture = picture::decode(&p, &loaded);
                Ok((loaded, picture))
            });
            let result = std::panic::catch_unwind(read)
                .unwrap_or_else(|_| Err("The file could not be read.".to_string()));
            worker.finish(result);
        });
    if spawned.is_err() {
        slot.finish(load(path).map(|loaded| (loaded, None)));
    }
    slot
}

/// A read that has not given the viewer its file.
enum Pending {
    No,
    Loading(Arc<Slot>),
    Failed(String),
}

impl Pending {
    /// What the window says in place of the file.
    fn message(&self) -> Option<String> {
        match self {
            Pending::No => None,
            Pending::Loading(_) => Some("Loading...".to_string()),
            Pending::Failed(e) => Some(format!("The file could not be read: {e}")),
        }
    }
}

struct Viewer {
    /// The monospace font chosen when the window was opened.
    mono: Option<FontSpec>,
    path: WPath,
    /// The file, once it is read: at once when that is quick, later from a slow disk.
    doc: OnceCell<Doc>,
    /// What is shown until then.
    blank: Doc,
    pending: RefCell<Pending>,
    /// What `paint` draws into, kept between paints.
    back: crate::util::BackBuffer,
    /// When the Markdown was last laid out for the window's width (`WM_SIZE`).
    relaid_at: Cell<Option<std::time::Instant>>,
    mode: Cell<Mode>,
    /// The first visible row: its byte offset in text mode (a row start, see `Rows`), its
    /// number in hex mode.
    top: Cell<usize>,
    /// First visible column (text mode).
    left: Cell<usize>,
    font: Cell<HFONT>,
    /// `font` bold, italic, and both (Markdown).
    styled: [Cell<HFONT>; 3],
    char_w: Cell<i32>,
    char_h: Cell<i32>,
    colors: ViewerColors,
    sel: Cell<Option<Selection>>,
    /// The left button is held down, selecting.
    selecting: Cell<bool>,
    /// What copying did, for the status line, until the selection changes.
    note: RefCell<String>,
    /// Text mode shows the Markdown rendered (M switches).
    md_on: Cell<bool>,
    /// H to hex left this place of the file at this hex top: H back while the top is the
    /// same returns there exactly (hex rows round it down).
    left_place: Cell<Option<(usize, usize)>>,
    /// How the picture is shown.
    view: picture::View,
}

/// A Markdown file's text, and that laid out for the window.
pub(super) struct Markdown {
    src: String,
    /// Where the text starts in the file (after a BOM).
    start: usize,
    file_len: usize,
    /// Offsets in `src` are the file's from `start` on (UTF-8 as it was); else they map by
    /// proportion.
    exact: bool,
    /// The width the window wants, in columns; the layout catches up when it is shown.
    cols: Cell<usize>,
    layout: RefCell<Rendered>,
}

impl Markdown {
    fn new(bytes: &[u8], encoding: Encoding, start: usize, cols: usize) -> Markdown {
        let start = start.min(bytes.len());
        let (src, exact) = match std::str::from_utf8(&bytes[start..]) {
            Ok(s) if encoding == Encoding::Utf8 => (s.to_string(), true),
            _ => (
                String::from_utf16_lossy(&decode(bytes, encoding, start)),
                false,
            ),
        };
        let layout = RefCell::new(markdown::render(&src, cols));
        Markdown {
            src,
            start,
            file_len: bytes.len(),
            exact,
            cols: Cell::new(cols),
            layout,
        }
    }

    /// The file offset of source offset `off`.
    fn file_off(&self, off: usize) -> usize {
        let span = self.file_len - self.start;
        let off = off.min(self.src.len());
        self.start
            + if self.exact {
                off
            } else {
                (off as u128 * span as u128 / self.src.len().max(1) as u128) as usize
            }
    }

    /// The source offset of file offset `off`.
    fn src_off(&self, off: usize) -> usize {
        let off = off.clamp(self.start, self.file_len) - self.start;
        if self.exact {
            off
        } else {
            let span = (self.file_len - self.start).max(1);
            (off as u128 * self.src.len() as u128 / span as u128) as usize
        }
    }
}

/// Whether the file at `path` is shown as Markdown: by its name, if it is all there, small
/// enough to lay out, and text.
fn markdown_for(path: &WPath, file_size: u64, part: Part, binary: bool) -> bool {
    let name = path.to_string().to_lowercase();
    (name.ends_with(".md") || name.ends_with(".markdown"))
        && file_size <= MD_LIMIT
        && part == Part::Whole
        && !binary
}

impl Viewer {
    /// A viewer of the file `path`, not read yet.
    fn new(path: &WPath, colors: ViewerColors, pending: Pending) -> Viewer {
        Viewer {
            mono: None,
            path: path.clone(),
            doc: OnceCell::new(),
            blank: Doc::blank(),
            pending: RefCell::new(pending),
            back: Default::default(),
            relaid_at: Cell::new(None),
            mode: Cell::new(Mode::Text),
            top: Cell::new(0),
            left: Cell::new(0),
            font: Cell::new(HFONT::default()),
            styled: Default::default(),
            char_w: Cell::new(8),
            char_h: Cell::new(16),
            colors,
            sel: Cell::new(None),
            selecting: Cell::new(false),
            note: RefCell::new(String::new()),
            md_on: Cell::new(false),
            left_place: Cell::new(None),
            view: Default::default(),
        }
    }

    /// The file shown: an empty one until it is read.
    fn doc(&self) -> &Doc {
        self.doc.get().unwrap_or(&self.blank)
    }

    /// Starts showing the file now read, from its top and in its own view. Once: a file
    /// that is shown stays.
    fn show(&self, doc: Doc) {
        if self.doc.get().is_some() {
            return;
        }
        self.mode.set(doc.mode);
        self.top.set(doc.top());
        self.left.set(0);
        self.md_on.set(doc.md.is_some());
        self.sel.set(None);
        self.left_place.set(None);
        self.note.borrow_mut().clear();
        let _ = self.doc.set(doc);
    }

    /// The picture, while it is what the window shows.
    fn picture(&self) -> Option<&Picture> {
        let picture = self.doc().picture.as_ref();
        picture.filter(|_| self.mode.get() == Mode::Text)
    }

    /// What text mode shows, and hex mode (which always shows the file).
    pub(super) fn shown(&self) -> Shown<'_> {
        if let Some(md) = self.doc().md.as_ref().filter(|_| self.md_shown()) {
            return Shown {
                buf: Buf::Markdown(md.layout.borrow()),
                encoding: Encoding::Utf8,
                start: 0,
            };
        }
        Shown {
            buf: Buf::File(self.doc().data.bytes()),
            encoding: self.doc().encoding,
            start: self.doc().text_start,
        }
    }

    fn hex_rows(&self) -> usize {
        self.doc().data.bytes().len().div_ceil(HEX_BYTES)
    }

    /// The last top that still fills a page of `page` rows.
    fn max_top(&self, page: usize) -> usize {
        match self.mode.get() {
            Mode::Hex => self.hex_rows().saturating_sub(page),
            Mode::Text => {
                let shown = self.shown();
                let rows = shown.rows();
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
            Mode::Text => top.max(self.shown().rows().first()),
        }
    }

    /// The top `n` rows down (or up) from the current one.
    fn moved(&self, down: bool, n: usize) -> usize {
        let top = self.top.get();
        match (self.mode.get(), down) {
            (Mode::Hex, true) => top.saturating_add(n),
            (Mode::Hex, false) => top.saturating_sub(n),
            (Mode::Text, true) => self.shown().rows().forward(top, n),
            (Mode::Text, false) => self.shown().rows().back(top, n),
        }
    }

    /// Where the page of `page` rows from the top ends: a byte offset in text mode, a row
    /// number in hex mode.
    fn page_end(&self, page: usize) -> usize {
        match self.mode.get() {
            Mode::Hex => (self.top.get() + page).min(self.hex_rows()),
            Mode::Text => {
                let shown = self.shown();
                let rows = shown.rows();
                let mut at = self.top.get();
                for _ in 0..page {
                    match rows.next(at) {
                        Some(next) => at = next,
                        None => return shown.bytes().len(),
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
                self.shown().bytes().len(),
            ),
        }
    }

    /// The top for scroll bar position `pos` (in the units of `scroll_extent`).
    fn top_at(&self, pos: usize) -> usize {
        match self.mode.get() {
            Mode::Hex => pos,
            Mode::Text => self.shown().rows().containing(pos),
        }
    }

    /// Text mode shows the Markdown rendered.
    fn md_shown(&self) -> bool {
        self.doc().md.is_some() && self.md_on.get() && self.mode.get() == Mode::Text
    }

    /// Where in the file the top is.
    fn place(&self) -> usize {
        let top = self.top.get();
        match (self.mode.get(), &self.doc().md) {
            (Mode::Hex, _) => top * HEX_BYTES,
            (Mode::Text, Some(md)) if self.md_shown() => {
                md.file_off(md.layout.borrow().source_of(top))
            }
            (Mode::Text, _) => top,
        }
    }

    /// The top that shows file offset `off` in the view now chosen.
    fn top_at_place(&self, off: usize) -> usize {
        match (self.mode.get(), &self.doc().md) {
            (Mode::Hex, _) => off / HEX_BYTES,
            (Mode::Text, Some(md)) if self.md_shown() => {
                md.layout.borrow().at_source(md.src_off(off))
            }
            (Mode::Text, _) => self.shown().rows().containing(off),
        }
    }

    /// H: text ⇄ hex, at about the same place in the file, for a window `cols` columns wide.
    /// A selection of the rendered Markdown is taken away: its bytes are not the file's.
    fn switch_mode(&self, cols: usize) {
        let off = match (self.mode.get(), self.left_place.take()) {
            (Mode::Hex, Some((top, off))) if top == self.top.get() => off,
            _ => self.place(),
        };
        if self.doc().md.is_some() && self.md_on.get() {
            self.sel.set(None);
            self.note.borrow_mut().clear();
        }
        self.mode.set(match self.mode.get() {
            Mode::Text => Mode::Hex,
            Mode::Hex => Mode::Text,
        });
        if let Some(md) = &self.doc().md {
            md.cols.set(cols.max(markdown::MIN_WIDTH));
        }
        self.fit_layout();
        self.top.set(self.top_at_place(off));
        self.left.set(0);
        if self.mode.get() == Mode::Hex {
            self.left_place.set(Some((self.top.get(), off)));
        }
    }

    /// Lays the Markdown shown out again if the window's width changed while it was not.
    fn fit_layout(&self) {
        if let Some(md) = self.doc().md.as_ref().filter(|_| self.md_shown())
            && md.layout.borrow().width != md.cols.get()
        {
            *md.layout.borrow_mut() = markdown::render(&md.src, md.cols.get());
        }
    }

    /// M: the Markdown rendered or its text, at about the same place. Nothing for a file
    /// without Markdown (false). The selection is taken away: its bytes are of the other.
    fn toggle_markdown(&self) -> bool {
        if self.doc().md.is_none() {
            return false;
        }
        let off = self.place();
        self.md_on.set(!self.md_on.get());
        self.mode.set(Mode::Text);
        self.fit_layout();
        self.top.set(self.top_at_place(off));
        self.left.set(0);
        self.sel.set(None);
        true
    }

    /// The window is now `cols` columns wide: the Markdown shown is laid out again (the place
    /// kept, the selection taken away); one not shown is when it is shown next.
    fn relayout(&self, cols: usize) {
        let Some(md) = &self.doc().md else {
            return;
        };
        let cols = cols.max(markdown::MIN_WIDTH);
        md.cols.set(cols);
        if !self.md_shown() || md.layout.borrow().width == cols {
            return;
        }
        let off = self.place();
        *md.layout.borrow_mut() = markdown::render(&md.src, cols);
        self.top.set(self.top_at_place(off));
        self.sel.set(None);
    }

    fn hex_row(&self, row: usize) -> Vec<u16> {
        let bytes = self.doc().data.bytes();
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

/// The bytes the view shows and how to read them: the file's, or a Markdown file laid out.
/// It borrows the layout, which a resize replaces: keep it only while handling one message,
/// never across a call that can re-enter the window procedure.
pub(super) struct Shown<'a> {
    buf: Buf<'a>,
    pub encoding: Encoding,
    /// Where the text starts (after a BOM).
    pub start: usize,
}

enum Buf<'a> {
    File(&'a [u8]),
    Markdown(Ref<'a, Rendered>),
}

impl Shown<'_> {
    pub fn bytes(&self) -> &[u8] {
        match &self.buf {
            Buf::File(b) => b,
            Buf::Markdown(r) => &r.text,
        }
    }

    pub fn rows(&self) -> Rows<'_> {
        Rows::new(self.bytes(), self.encoding, self.start)
    }

    /// The Markdown layout, when that is what is shown.
    fn markdown(&self) -> Option<&Rendered> {
        match &self.buf {
            Buf::File(_) => None,
            Buf::Markdown(r) => Some(r),
        }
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

/// A line as drawn: tabs expanded, other control characters as a middle dot, cut at `limit`
/// characters.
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
) -> Result<Loaded, String> {
    load_stoppable(path, may_map, limit, &AtomicBool::new(false))
}

/// `load_with` that gives up between two chunks of a read into memory once `stop` is set
/// (the viewer that asked for the file was closed).
fn load_stoppable(
    path: &WPath,
    may_map: &dyn Fn(HANDLE) -> bool,
    limit: u64,
    stop: &AtomicBool,
) -> Result<Loaded, String> {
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
            if stop.load(Ordering::Relaxed) {
                return Err("The viewer was closed.".to_string());
            }
            let mut n = 0u32;
            let chunk = (want - got).min(1 << 20);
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

/// The point of a mouse message.
fn point(lparam: LPARAM) -> POINT {
    POINT {
        x: i32::from(lparam.0 as u16 as i16),
        y: i32::from((lparam.0 >> 16) as u16 as i16),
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
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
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

thread_local! {
    /// Where the next viewer opens: the place of the one moved or resized last. The viewers
    /// are all on the UI thread.
    static PLACEMENT: Cell<Option<WindowPlacement>> = const { Cell::new(None) };
}

/// Where the last viewer was, for the settings; None: none was open yet.
pub fn placement() -> Option<WindowPlacement> {
    PLACEMENT.get()
}

/// The place saved in the settings.
pub fn set_placement(p: Option<WindowPlacement>) {
    PLACEMENT.set(p);
}

/// Records where the window `hwnd` is. A maximized one keeps the frame it returns to.
fn remember_placement(hwnd: HWND) {
    // SAFETY: valid HWND and out pointer.
    let (minimized, maximized, rc) = unsafe {
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_err() {
            return;
        }
        (IsIconic(hwnd).as_bool(), IsZoomed(hwnd).as_bool(), rc)
    };
    if minimized {
        return;
    }
    let frame = WindowPlacement {
        left: rc.left,
        top: rc.top,
        right: rc.right,
        bottom: rc.bottom,
        maximized: false,
    };
    PLACEMENT.set(Some(WindowPlacement {
        maximized,
        ..PLACEMENT.get().filter(|_| maximized).unwrap_or(frame)
    }));
}

/// Opens a viewer window for `path`. Returns a message if the file cannot be read.
pub fn open(owner: HWND, path: &WPath, theme: &Theme, dark: &DarkMode) -> Result<(), String> {
    register();
    // Read on a worker: the file may be on a share or a stick that takes seconds, and this
    // is the thread the panels live on. What is there at once opens as it always did; the
    // rest opens empty, says so, and is filled in when the read ends (`WM_APP_LOADED`).
    let slot = start_load(path);
    let (doc, pending) = match slot.wait(QUICK_LOAD) {
        Some(Ok(read)) => (Some(Doc::with_picture(path, read)), Pending::No),
        Some(Err(e)) => return Err(e),
        None => (None, Pending::Loading(slot.clone())),
    };
    let loading = doc.is_none();
    let p = &theme.palette;
    let colors = ViewerColors {
        bg: p.list_bg,
        text: p.list_text,
        dim: p.text_dim,
        status_bg: p.status_bg,
        sel_bg: p.active_bg,
        sel_text: p.active_text,
        heading: p.cmp_only,
        link: p.cmp_only,
        code_bg: code_bg(p),
        list_dim: p.list_dim,
    };
    let mut viewer = Box::new(Viewer::new(path, colors, pending));
    viewer.mono = theme.mono.clone();
    if let Some(doc) = doc {
        viewer.show(doc);
    }
    // SAFETY: valid HWND.
    let dpi = unsafe { GetDpiForWindow(owner) };
    let place = PLACEMENT
        .get()
        .map(|p| window::fit_to_monitor(p, scale(window::WINDOW_EDGE_SLACK, dpi)));
    let (x, y, w, h) = match &place {
        Some(p) => (p.left, p.top, p.width(), p.height()),
        None => (
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            scale(1000, dpi),
            scale(700, dpi),
        ),
    };
    let title = wide(&format!("{} - Viewer", path));
    let ptr = Box::into_raw(viewer);
    // SAFETY: class registered; lpParam is our state, taken over in WM_NCCREATE and freed
    // in WM_NCDESTROY.
    let hwnd = unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VSCROLL,
            x,
            y,
            w,
            h,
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
            slot.abandon();
            return Err(e.message().trim_end().to_string());
        }
    };
    if loading {
        slot.tell(hwnd);
    }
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
        let show = if place.is_some_and(|p| p.maximized) {
            SW_SHOWMAXIMIZED
        } else {
            SW_SHOW
        };
        let _ = ShowWindow(hwnd, show);
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(())
}

fn state<'a>(hwnd: HWND) -> Option<&'a Viewer> {
    // SAFETY: GWLP_USERDATA holds the Viewer from WM_NCCREATE until WM_NCDESTROY clears it.
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Viewer).as_ref() }
}

fn make_font(v: &Viewer, hwnd: HWND) {
    // SAFETY: valid HWND; the fonts are owned by the viewer and replaced/deleted once.
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let make = |bold, italic| mono_font(v.mono.as_ref(), dpi, bold, italic);
        let font = make(false, false);
        let fonts = [make(true, false), make(false, true), make(true, true)];
        for (cell, new) in std::iter::once((&v.font, font)).chain(v.styled.iter().zip(fonts)) {
            let old = cell.replace(new);
            if !old.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(old.0));
            }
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

/// Columns of text that fit in the window.
fn text_cols(v: &Viewer, hwnd: HWND) -> usize {
    let mut rc = RECT::default();
    // SAFETY: valid HWND.
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    ((rc.right - ORIGIN.x) / v.char_w.get()).max(1) as usize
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
    if let Some(p) = v.picture() {
        return picture::update_scrollbar(v, p, hwnd);
    }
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
    // SAFETY: BeginPaint/EndPaint pair; the brushes made here are deleted here; the back
    // buffer is the window's (`Viewer::back`) and outlives the paint.
    unsafe {
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        let Some(mem) = v.back.dc(hdc, w, h) else {
            let _ = EndPaint(hwnd, &ps);
            return;
        };
        let c = v.colors;
        let bg = CreateSolidBrush(c.bg);
        FillRect(mem, &rc, bg);
        let _ = DeleteObject(HGDIOBJ(bg.0));
        let old_font = SelectObject(mem, HGDIOBJ(v.font.get().0));
        SetBkMode(mem, TRANSPARENT);
        SetTextColor(mem, c.text);
        let ch = v.char_h.get();
        let cw = v.char_w.get();
        let picture = v.picture();
        if let Some(p) = picture {
            picture::paint(v, p, hwnd, mem);
        }
        let rows = page_rows(v, hwnd);
        let cols = (w / cw).max(1) as usize + 1;
        let shown = v.shown();
        let text_rows = shown.rows();
        let mut at = Some(v.top.get());
        for r in 0..if picture.is_some() { 0 } else { rows } {
            let y = ORIGIN.y + r as i32 * ch;
            match v.mode.get() {
                Mode::Hex => {
                    let i = v.top.get() + r;
                    if i >= v.hex_rows() {
                        break;
                    }
                    let line = v.hex_row(i);
                    let _ = TextOutW(mem, ORIGIN.x, y, &line);
                    if let Some((from, to)) = v.hex_span(i) {
                        let x = |col: usize| ORIGIN.x + col as i32 * cw;
                        paint_selected(
                            mem,
                            c,
                            &line,
                            y,
                            ch,
                            (x(hex_col(from)), x(hex_col(to - 1) + 2)),
                        );
                        paint_selected(mem, c, &line, y, ch, (x(char_col(from)), x(char_col(to))));
                        SetTextColor(mem, c.text);
                    }
                }
                Mode::Text => {
                    let Some(start) = at else {
                        break;
                    };
                    at = text_rows.next(start);
                    let cells = v.row_cells(start);
                    let (line, l) = visible(&cells, v.left.get(), cols);
                    match shown.markdown() {
                        Some(layout) => paint_markdown_row(mem, v, layout, &cells, l, line, y, w),
                        None => {
                            let _ = TextOutW(mem, ORIGIN.x, y, line);
                        }
                    }
                    if let Some((from, to, past)) = v.text_span(&cells)
                        && (to > l || past)
                    {
                        let edges = text_edges(mem, line);
                        let x = |col: usize| {
                            ORIGIN.x + edges[col.saturating_sub(l).min(edges.len() - 1)]
                        };
                        // A selected line break shows as half a character.
                        let end = x(to) + if past && to >= l { (cw / 2).max(1) } else { 0 };
                        paint_selected(mem, c, line, y, ch, (x(from), end));
                        SetTextColor(mem, c.text);
                    }
                }
            }
        }
        // No file yet, or none to come: the window says which.
        let pending = v.pending.borrow().message();
        if let Some(text) = &pending {
            SetTextColor(mem, c.list_dim);
            let text: Vec<u16> = text.encode_utf16().collect();
            let _ = TextOutW(mem, ORIGIN.x, ORIGIN.y, &text);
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
            Mode::Text if shown.markdown().is_some() => {
                format!("Markdown {}", v.doc().encoding.name())
            }
            Mode::Text => format!("Text {}", shown.encoding.name()),
            Mode::Hex => "Hex".to_string(),
        };
        let keys = if v.doc().md.is_some() {
            "M: md/text   H: text/hex"
        } else if v.doc().picture.is_some() {
            "H: picture/hex"
        } else {
            "H: text/hex"
        };
        let mut notes = String::new();
        if let Some(note) = part_note(v.doc().part) {
            notes.push_str(&format!("{note}   "));
        }
        if let Some(why) = &v.doc().no_picture {
            notes.push_str(&format!("No picture: {why}   "));
        }
        if let Some((a, b)) = v.selected() {
            notes.push_str(&format!(
                "Selected: {} bytes   ",
                group_thousands((b - a) as u64)
            ));
        }
        let copied = v.note.borrow();
        if !copied.is_empty() {
            notes.push_str(&format!("{copied}   "));
        }
        let status = if pending.is_some() {
            "Esc: close".to_string()
        } else if let Some(p) = picture {
            format!(
                "{} bytes   {}   Esc: close",
                group_thousands(v.doc().file_size),
                picture::status(v, p, hwnd)
            )
        } else {
            format!(
                "{} bytes   {}   {}%   {}{}   Esc: close",
                group_thousands(v.doc().file_size),
                mode,
                pct,
                notes,
                keys
            )
        };
        drop(copied);
        let s: Vec<u16> = status.encode_utf16().collect();
        let _ = TextOutW(mem, 4, h - ch - 2, &s);
        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old_font);
        let _ = EndPaint(hwnd, &ps);
    }
}

/// The part of a text row in view: its columns from `left` on, at most `cols`, and the first
/// of them.
fn visible(cells: &RowCells, left: usize, cols: usize) -> (&[u16], usize) {
    let l = left.min(cells.units.len());
    (&cells.units[l..(l + cols).min(cells.units.len())], l)
}

/// The visible columns `l .. l + n` of a rendered Markdown row, in runs of one style: (first
/// column, one past the last, style), counted from `l`.
fn style_spans(
    cells: &RowCells,
    layout: &Rendered,
    l: usize,
    n: usize,
) -> Vec<(usize, usize, markdown::Style)> {
    let end = (l + n).min(cells.units.len());
    let mut spans: Vec<(usize, usize, markdown::Style)> = Vec::new();
    for (i, &off) in cells.offs[l.min(end)..end].iter().enumerate() {
        let style = layout.style_at(off);
        match spans.last_mut() {
            Some(last) if last.2 == style => last.1 = i + 1,
            _ => spans.push((i, i + 1, style)),
        }
    }
    spans
}

/// Draws the visible part `line` (from column `l`) of a rendered Markdown row at `y`, in its
/// styles: code on its band (a code block's across the width `w`), bold and italic fonts,
/// colours, underlines and strikes.
#[allow(clippy::too_many_arguments)]
fn paint_markdown_row(
    hdc: HDC,
    v: &Viewer,
    layout: &Rendered,
    cells: &RowCells,
    l: usize,
    line: &[u16],
    y: i32,
    w: i32,
) {
    use markdown::{Band, Ink};
    let c = v.colors;
    let ch = v.char_h.get();
    // A line's thickness: one pixel at 96 DPI.
    let px = (ch / 15).max(1);
    let fill = |rc: RECT, color: COLORREF| {
        // SAFETY: valid DC; the brush is deleted here.
        unsafe {
            let brush = CreateSolidBrush(color);
            FillRect(hdc, &rc, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
        }
    };
    // The line break of a code block's row carries its style, also on an empty row.
    if layout.style_at(cells.off(usize::MAX)).band == Band::Block {
        fill(
            RECT {
                left: 0,
                top: y,
                right: w,
                bottom: y + ch,
            },
            c.code_bg,
        );
    }
    let edges = text_edges(hdc, line);
    for (a, b, st) in style_spans(cells, layout, l, line.len()) {
        let (x0, x1) = (ORIGIN.x + edges[a], ORIGIN.x + edges[b]);
        if st.band == Band::Inline {
            fill(
                RECT {
                    left: x0,
                    top: y,
                    right: x1,
                    bottom: y + ch,
                },
                c.code_bg,
            );
        }
        let ink = match st.ink {
            Ink::Text | Ink::Code => c.text,
            Ink::Heading => c.heading,
            Ink::Link => c.link,
            Ink::Dim => c.list_dim,
        };
        let font = match (st.bold, st.italic) {
            (false, false) => v.font.get(),
            (true, false) => v.styled[0].get(),
            (false, true) => v.styled[1].get(),
            (true, true) => v.styled[2].get(),
        };
        let part = &line[a..b];
        // SAFETY: valid DC; the font is the viewer's and put back below; the string is as
        // long as said.
        unsafe {
            SelectObject(hdc, HGDIOBJ(font.0));
            SetTextColor(hdc, ink);
            let _ = ExtTextOutW(
                hdc,
                x0,
                y,
                ETO_OPTIONS(0),
                None,
                PCWSTR(part.as_ptr()),
                part.len() as u32,
                None,
            );
        }
        let stroke = |at: i32| {
            fill(
                RECT {
                    left: x0,
                    top: y + at,
                    right: x1,
                    bottom: y + at + px,
                },
                ink,
            )
        };
        if st.underline {
            stroke(ch - ch / 8 - px);
        }
        if st.strike {
            stroke(ch / 2 + px);
        }
    }
    // SAFETY: valid DC; the plain font and colour, as the caller drew with.
    unsafe {
        SelectObject(hdc, HGDIOBJ(v.font.get().0));
        SetTextColor(hdc, c.text);
    }
}

/// Where each character of `line` begins in pixels from the line's start, and last where the
/// line ends. Measured, not counted: a character the font lacks comes from another font and
/// may be wider.
fn text_edges(hdc: HDC, line: &[u16]) -> Vec<i32> {
    let mut edges = vec![0; line.len() + 1];
    if !line.is_empty() {
        let mut size = SIZE::default();
        // SAFETY: valid DC; the string and the positions are as long as said.
        unsafe {
            let _ = GetTextExtentExPointW(
                hdc,
                PCWSTR(line.as_ptr()),
                line.len() as i32,
                0,
                None,
                Some(edges[1..].as_mut_ptr()),
                &mut size,
            );
        }
    }
    edges
}

/// Paints the pixels `span` of a line drawn at `y` again, as selected: the whole line once
/// more in the same place, clipped, so the characters stay where they were.
fn paint_selected(hdc: HDC, c: ViewerColors, line: &[u16], y: i32, ch: i32, span: (i32, i32)) {
    let rc = RECT {
        left: span.0,
        top: y,
        right: span.1,
        bottom: y + ch,
    };
    // SAFETY: valid paint DC; the string is as long as said. The text color is the caller's
    // to set again.
    unsafe {
        let brush = CreateSolidBrush(c.sel_bg);
        FillRect(hdc, &rc, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
        SetTextColor(hdc, c.sel_text);
        if !line.is_empty() {
            let _ = ExtTextOutW(
                hdc,
                ORIGIN.x,
                y,
                ETO_CLIPPED,
                Some(&rc),
                PCWSTR(line.as_ptr()),
                line.len() as u32,
                None,
            );
        }
    }
}

fn redraw(hwnd: HWND) {
    // SAFETY: valid HWND.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Sets the selection (or takes it away).
fn set_selection(v: &Viewer, hwnd: HWND, sel: Option<Selection>) {
    v.sel.set(sel);
    v.note.borrow_mut().clear();
    redraw(hwnd);
}

/// The byte at `pt` (client coordinates): the one under it, or for `nearest` the place
/// between two bytes that is nearest. Outside the text, the nearest row's.
fn offset_at(v: &Viewer, hwnd: HWND, pt: POINT, nearest: bool) -> usize {
    let shown = v.shown();
    let len = shown.bytes().len();
    let (cw, ch) = (v.char_w.get(), v.char_h.get());
    let page = page_rows(v, hwnd);
    let r = ((pt.y - ORIGIN.y).div_euclid(ch)).clamp(0, page as i32 - 1) as usize;
    let x = pt.x - ORIGIN.x;
    // How many of the characters that begin and end at these edges are left of `x`.
    let passed = |begin: i32, end: i32| {
        let edge = if nearest { (begin + end) / 2 } else { end - 1 };
        x > edge
    };
    match v.mode.get() {
        Mode::Hex => {
            let row = v.top.get() + r;
            let cell = |i: usize| {
                let (from, to) = if x >= char_col(0) as i32 * cw - cw {
                    (char_col(i), char_col(i) + 1)
                } else {
                    (hex_col(i), hex_col(i) + 3)
                };
                passed(from as i32 * cw, to as i32 * cw)
            };
            let i = (0..HEX_BYTES).take_while(|i| cell(*i)).count();
            (row * HEX_BYTES + i).min(len)
        }
        Mode::Text => {
            let rows = shown.rows();
            let mut row = v.top.get();
            for _ in 0..r {
                match rows.next(row) {
                    Some(next) => row = next,
                    None => return len, // below the last row
                }
            }
            let cells = v.row_cells(row);
            let mut rc = RECT::default();
            // SAFETY: valid HWND; the window DC is released here, its font put back.
            let (l, edges) = unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
                let cols = (rc.right / cw).max(1) as usize + 1;
                let (line, l) = visible(&cells, v.left.get(), cols);
                let hdc = GetDC(Some(hwnd));
                let old = SelectObject(hdc, HGDIOBJ(v.font.get().0));
                let edges = text_edges(hdc, line);
                SelectObject(hdc, old);
                ReleaseDC(Some(hwnd), hdc);
                (l, edges)
            };
            let i = edges.windows(2).take_while(|e| passed(e[0], e[1])).count();
            cells.off(l + i)
        }
    }
}

/// The left button went down at `pt`: a selection begins there, or with Shift goes there.
fn begin_select(v: &Viewer, hwnd: HWND, pt: POINT, shift: bool) {
    let caret = offset_at(v, hwnd, pt, true);
    let anchor = match v.sel.get() {
        Some(s) if shift => s.anchor,
        _ => caret,
    };
    set_selection(v, hwnd, Some(Selection { anchor, caret }));
    // SAFETY: valid HWND; let go of at the button's release.
    unsafe {
        SetCapture(hwnd);
        SetTimer(Some(hwnd), TIMER_SCROLL, SCROLL_INTERVAL_MS, None);
    }
    v.selecting.set(true);
}

/// The mouse is at `pt` with the button held down.
fn select_to(v: &Viewer, hwnd: HWND, pt: POINT) {
    let Some(sel) = v.sel.get() else {
        return;
    };
    let caret = offset_at(v, hwnd, pt, true);
    if caret != sel.caret {
        set_selection(v, hwnd, Some(Selection { caret, ..sel }));
    }
}

fn end_select(v: &Viewer, hwnd: HWND) {
    if v.selecting.replace(false) {
        // SAFETY: valid HWND; our own timer and capture.
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_SCROLL);
            let _ = ReleaseCapture();
        }
    }
}

/// While the button is held down outside the text, the text scrolls that way.
fn scroll_select(v: &Viewer, hwnd: HWND) {
    let mut pt = POINT::default();
    let mut rc = RECT::default();
    // SAFETY: valid HWND and out pointers.
    unsafe {
        if GetCursorPos(&mut pt).is_err() {
            return;
        }
        let _ = ScreenToClient(hwnd, &mut pt);
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let ch = v.char_h.get();
    let bottom = rc.bottom - ch - 4; // the status line
    let (past, down) = if pt.y < 0 {
        (-pt.y, false)
    } else if pt.y >= bottom {
        (pt.y - bottom, true)
    } else {
        (-1, false)
    };
    let mut scrolled = false;
    if past >= 0 {
        // Faster the further out.
        let rows = 1 + (past / (2 * ch)).min(10) as usize;
        scroll_to(v, hwnd, v.moved(down, rows));
        scrolled = true;
    }
    if v.mode.get() == Mode::Text {
        let left = v.left.get();
        let to = if pt.x < 0 {
            left.saturating_sub(4)
        } else if pt.x > rc.right {
            (left + 4).min(MAX_LINE_CHARS)
        } else {
            left
        };
        if to != left {
            v.left.set(to);
            scrolled = true;
        }
    }
    if scrolled {
        select_to(v, hwnd, pt);
        redraw(hwnd);
    }
}

/// Shift and a key: the end of the selection moves, and the view follows it.
fn step_select(v: &Viewer, hwnd: HWND, step: Step) {
    let start = match v.mode.get() {
        Mode::Text => v.top.get(),
        Mode::Hex => v.top.get() * HEX_BYTES,
    };
    // With nothing selected it begins at the top of what is seen.
    let sel = v.sel.get().unwrap_or(Selection {
        anchor: start,
        caret: start,
    });
    let caret = v.stepped(sel.caret, step);
    set_selection(v, hwnd, Some(Selection { caret, ..sel }));
    let page = page_rows(v, hwnd);
    let top = v.top.get();
    match v.mode.get() {
        Mode::Hex => {
            let row = caret / HEX_BYTES;
            if row < top {
                scroll_to(v, hwnd, row);
            } else if row >= top + page {
                scroll_to(v, hwnd, row + 1 - page);
            }
        }
        Mode::Text => {
            let shown = v.shown();
            let rows = shown.rows();
            let row = rows.containing(caret);
            if row < top {
                scroll_to(v, hwnd, row);
            } else if row > rows.forward(top, page - 1) {
                scroll_to(v, hwnd, rows.back(row, page - 1));
            }
            let mut rc = RECT::default();
            // SAFETY: valid HWND.
            unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
            }
            let cols = ((rc.right - ORIGIN.x) / v.char_w.get()).max(2) as usize;
            let col = v.row_cells(row).col(caret);
            let left = v.left.get();
            if col < left {
                v.left.set(col);
            } else if col >= left + cols {
                v.left.set(col + 1 - cols);
            }
        }
    }
}

/// Ctrl+C.
fn copy(v: &Viewer, hwnd: HWND) {
    let note = match v.copy_text() {
        Ok(text) if set_clipboard_text(hwnd, &text) => "Copied".to_string(),
        Ok(_) => "The clipboard is in use by another program".to_string(),
        Err(why) => why,
    };
    *v.note.borrow_mut() = note;
    redraw(hwnd);
}

fn select_all(v: &Viewer, hwnd: HWND) {
    v.select_all();
    v.note.borrow_mut().clear();
    redraw(hwnd);
}

/// The right-click menu, at `pt` (screen; (-1, -1) from the keyboard).
fn context_menu(v: &Viewer, hwnd: HWND, pt: POINT) {
    const COPY: usize = 1;
    const ALL: usize = 2;
    let mut pt = pt;
    // SAFETY: the menu is created, shown and destroyed here. It re-enters the window
    // procedure, which makes shared references only; the window is not destroyed in it.
    let picked = unsafe {
        if pt.x == -1 && pt.y == -1 {
            pt = ORIGIN;
            let _ = ClientToScreen(hwnd, &mut pt);
        }
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let copy_flags = if v.selected().is_some() {
            MF_STRING
        } else {
            MF_STRING | MF_GRAYED
        };
        let _ = AppendMenuW(menu, copy_flags, COPY, w!("&Copy\tCtrl+C"));
        let _ = AppendMenuW(menu, MF_STRING, ALL, w!("Select &All\tCtrl+A"));
        let picked = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        picked.0 as usize
    };
    match picked {
        COPY => copy(v, hwnd),
        ALL => select_all(v, hwnd),
        _ => {}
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
    if let Some(p) = v.picture() {
        return picture::on_key(v, p, hwnd, vk)
            .unwrap_or_else(|| on_plain_key(v, hwnd, vk, page, top));
    }
    // SAFETY: no preconditions.
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(k.0)) } < 0;
    let (ctrl, shift) = (down(VK_CONTROL), down(VK_SHIFT));
    if ctrl && !shift {
        match vk {
            VK_INSERT => copy(v, hwnd),
            _ if vk.0 == u16::from(b'C') => copy(v, hwnd),
            _ if vk.0 == u16::from(b'A') => select_all(v, hwnd),
            _ => return on_plain_key(v, hwnd, vk, page, top),
        }
        return true;
    }
    if shift {
        let step = match vk {
            VK_LEFT => Step::Left,
            VK_RIGHT => Step::Right,
            VK_UP => Step::Up(1),
            VK_DOWN => Step::Down(1),
            VK_PRIOR => Step::Up(page),
            VK_NEXT => Step::Down(page),
            VK_HOME if ctrl => Step::Start,
            VK_END if ctrl => Step::End,
            VK_HOME => Step::RowStart,
            VK_END => Step::RowEnd,
            _ => return on_plain_key(v, hwnd, vk, page, top),
        };
        step_select(v, hwnd, step);
        return true;
    }
    on_plain_key(v, hwnd, vk, page, top)
}

/// A key that does not select or copy.
fn on_plain_key(v: &Viewer, hwnd: HWND, vk: VIRTUAL_KEY, page: usize, top: usize) -> bool {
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
        _ if vk.0 == u16::from(b'M') => {
            if v.toggle_markdown() {
                v.note.borrow_mut().clear();
                scroll_to(v, hwnd, v.top.get());
            }
        }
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

/// The read of the file has ended: the window shows the file, or why there is none.
fn on_loaded(v: &Viewer, hwnd: HWND) {
    let slot = match &*v.pending.borrow() {
        Pending::Loading(slot) => slot.clone(),
        _ => return,
    };
    let Some(result) = slot.take() else {
        return;
    };
    match result {
        Ok(read) => {
            v.show(Doc::with_picture(&v.path, read));
            *v.pending.borrow_mut() = Pending::No;
            v.relayout(text_cols(v, hwnd));
        }
        Err(e) => *v.pending.borrow_mut() = Pending::Failed(e),
    }
    update_scrollbar(v, hwnd);
    redraw(hwnd);
}

fn toggle_mode(v: &Viewer, hwnd: HWND) {
    v.switch_mode(text_cols(v, hwnd));
    scroll_to(v, hwnd, v.top.get());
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
                if let Pending::Loading(slot) = &*v.pending.borrow() {
                    slot.abandon();
                }
                for f in std::iter::once(&v.font).chain(&v.styled) {
                    let f = f.get();
                    if !f.is_invalid() {
                        let _ = DeleteObject(HGDIOBJ(f.0));
                    }
                }
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let Some(v) = state(hwnd) else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        if let Some(p) = v.picture()
            && let Some(done) = picture::on_message(v, p, hwnd, msg, wparam, lparam)
        {
            return done;
        }
        match msg {
            WM_CREATE => {
                make_font(v, hwnd);
                LRESULT(0)
            }
            WM_MOVE => {
                remember_placement(hwnd);
                LRESULT(0)
            }
            WM_SIZE => {
                remember_placement(hwnd);
                // A minimized window has no width to lay out for. While the window keeps
                // being resized, the Markdown is laid out again once the sizes stop coming:
                // each width re-wraps the whole document.
                if wparam.0 != SIZE_MINIMIZED as usize {
                    let now = crate::util::relayout_now(v.relaid_at.get());
                    v.view.settling.set(!now);
                    if now {
                        v.relaid_at.set(Some(std::time::Instant::now()));
                        v.relayout(text_cols(v, hwnd));
                    } else {
                        let ms = crate::util::RELAYOUT_PAUSE.as_millis() as u32;
                        SetTimer(Some(hwnd), TIMER_RELAYOUT, ms, None);
                    }
                }
                update_scrollbar(v, hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_APP_LOADED => {
                on_loaded(v, hwnd);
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
            WM_LBUTTONDOWN => {
                let shift = wparam.0 & 0x4 != 0; // MK_SHIFT
                begin_select(v, hwnd, point(lparam), shift);
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                let (anchor, caret) = v.word_at(offset_at(v, hwnd, point(lparam), false));
                set_selection(v, hwnd, Some(Selection { anchor, caret }));
                LRESULT(0)
            }
            WM_MOUSEMOVE if v.selecting.get() => {
                select_to(v, hwnd, point(lparam));
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                end_select(v, hwnd);
                LRESULT(0)
            }
            // Taken by another window, whose it stays.
            WM_CAPTURECHANGED => {
                if v.selecting.replace(false) {
                    let _ = KillTimer(Some(hwnd), TIMER_SCROLL);
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_RELAYOUT => {
                let _ = KillTimer(Some(hwnd), TIMER_RELAYOUT);
                v.view.settling.set(false);
                v.relaid_at.set(Some(std::time::Instant::now()));
                v.relayout(text_cols(v, hwnd));
                update_scrollbar(v, hwnd);
                redraw(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_SCROLL => {
                if v.selecting.get() {
                    scroll_select(v, hwnd);
                }
                LRESULT(0)
            }
            WM_CONTEXTMENU => {
                context_menu(v, hwnd, point(lparam));
                LRESULT(0)
            }
            WM_SETCURSOR if lparam.0 & 0xFFFF == HTCLIENT as isize => {
                if let Ok(c) = LoadCursorW(None, IDC_IBEAM) {
                    SetCursor(Some(c));
                }
                LRESULT(1)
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

    /// A viewer of the file named `name` whose read has not ended.
    fn unread(name: &str) -> Viewer {
        let colors = ViewerColors {
            bg: COLORREF(0),
            text: COLORREF(0),
            dim: COLORREF(0),
            status_bg: COLORREF(0),
            sel_bg: COLORREF(0),
            sel_text: COLORREF(0),
            heading: COLORREF(0),
            link: COLORREF(0),
            code_bg: COLORREF(0),
            list_dim: COLORREF(0),
        };
        let path = WPath::parse(&format!(r"C:\{name}")).unwrap();
        Viewer::new(&path, colors, Pending::Loading(Arc::new(Slot::default())))
    }

    /// What reading a file of these bytes gives.
    fn read(bytes: &[u8]) -> Loaded {
        (Data::Owned(bytes.to_vec()), bytes.len() as u64, Part::Whole)
    }

    /// A viewer of these bytes as text (never Markdown, and text whatever they are).
    pub(super) fn viewer(bytes: &[u8]) -> Viewer {
        let v = unread("file.txt");
        v.show(Doc::new(&v.path, read(bytes)));
        *v.pending.borrow_mut() = Pending::No;
        v.mode.set(Mode::Text);
        v.top.set(v.doc().text_start);
        v
    }

    #[test]
    fn a_viewer_is_empty_until_its_file_is_read() {
        let v = unread("notes.txt");
        assert_eq!(texts(&v), [""]);
        assert_eq!(v.pending.borrow().message().as_deref(), Some("Loading..."));
        v.show(Doc::new(&v.path, read(b"one\ntwo\n")));
        assert_eq!(texts(&v), ["one", "two"]);
        // Once: what is shown stays.
        v.show(Doc::new(&v.path, read(b"other\n")));
        assert_eq!(texts(&v), ["one", "two"]);
    }

    #[test]
    fn a_file_read_late_opens_in_its_own_view() {
        let v = unread("blob.bin");
        v.show(Doc::new(&v.path, read(&[0, 1, 2, 0xFF, 0, 7])));
        assert_eq!(v.mode.get(), Mode::Hex, "binary: hex");
        let v = unread("readme.md");
        // Whatever was done to the empty window is not carried over.
        v.mode.set(Mode::Hex);
        v.top.set(3);
        v.show(Doc::new(&v.path, read(b"# Title\n\ntext\n")));
        assert!(v.md_shown());
        assert_eq!(v.top.get(), 0);
        let v = unread("bom.txt");
        v.show(Doc::new(&v.path, read(b"\xEF\xBB\xBFtext\n")));
        assert_eq!(v.top.get(), 3, "after the BOM");
        assert_eq!(texts(&v), ["text"]);
    }

    #[test]
    fn a_read_that_takes_long_is_not_waited_for() {
        let slot = Slot::default();
        assert!(slot.wait(Duration::from_millis(5)).is_none());
        slot.finish(Ok((read(b"late"), None)));
        let got = slot.take().expect("the result").expect("read");
        assert_eq!(got.0.0.bytes(), b"late");
        assert!(slot.take().is_none(), "taken once");
    }

    #[test]
    fn a_quick_read_is_there_within_the_wait() {
        let slot = Arc::new(Slot::default());
        let worker = slot.clone();
        let t = std::thread::spawn(move || worker.finish(Err("gone".to_string())));
        let got = slot.wait(Duration::from_secs(60)).expect("in time");
        t.join().unwrap();
        assert_eq!(got.err().as_deref(), Some("gone"));
    }

    #[test]
    fn a_read_nobody_waits_for_stops() {
        let f = TempFile::new("stop", &vec![b'x'; 3 << 20]);
        let slot = Slot::default();
        slot.finish(Ok((read(b"old"), None)));
        slot.abandon();
        assert!(slot.take().is_none(), "its result is dropped");
        assert!(load_stoppable(&f.w(), &|_| false, 1 << 30, &slot.stop).is_err());
        // The same read, wanted, goes through.
        let (data, ..) =
            load_stoppable(&f.w(), &|_| false, 1 << 30, &AtomicBool::new(false)).expect("read");
        assert_eq!(data.bytes().len(), 3 << 20);
    }

    #[test]
    fn starting_a_load_reads_the_file() {
        let f = TempFile::new("start", b"0123456789");
        let slot = start_load(&f.w());
        let ((data, size, part), picture) = slot
            .wait(Duration::from_secs(60))
            .expect("in time")
            .expect("read");
        assert_eq!(data.bytes(), b"0123456789");
        assert_eq!((size, part), (10, Part::Whole));
        assert!(picture.is_none(), "not named as one");
    }

    #[test]
    fn a_picture_is_shown_and_h_shows_its_bytes() {
        let bytes = picture::sample();
        let v = unread("photo.tif");
        let loaded = read(&bytes);
        let picture = picture::decode(&v.path, &loaded);
        v.show(Doc::with_picture(&v.path, (loaded, picture)));
        assert!(v.picture().is_some());
        v.switch_mode(80);
        assert!(v.picture().is_none());
        assert_eq!((v.mode.get(), v.top.get()), (Mode::Hex, 0));
        v.switch_mode(80);
        assert!(v.picture().is_some(), "and back");
    }

    #[test]
    fn a_broken_picture_opens_as_any_other_file() {
        let show = |bytes: &[u8]| {
            let v = unread("photo.png");
            let loaded = read(bytes);
            let picture = picture::decode(&v.path, &loaded);
            v.show(Doc::with_picture(&v.path, (loaded, picture)));
            assert!(v.picture().is_none());
            assert!(v.doc().no_picture.is_some(), "the status line says why");
            v.mode.get()
        };
        assert_eq!(show(b"<html>not found</html>"), Mode::Text);
        assert_eq!(show(b"\x89PNG\0\x01\x02\xFF"), Mode::Hex);
    }

    /// The text of every row, as drawn.
    fn texts(v: &Viewer) -> Vec<String> {
        starts(&v.shown().rows())
            .into_iter()
            .map(|s| String::from_utf16_lossy(&v.row_cells(s).units))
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
        v.switch_mode(80);
        assert_eq!(v.top.get(), 2, "offset 40 is in hex row 2");
        v.top.set(3); // offset 48 = "line 06"
        v.switch_mode(80);
        assert_eq!(v.top.get(), 48);
        v.mode.set(Mode::Hex);
        v.top.set(4); // offset 64 = "line 08"
        v.switch_mode(80);
        assert_eq!(v.top.get(), 64);
        v.mode.set(Mode::Hex);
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

    pub(super) fn utf16(s: &str, bom: bool) -> Vec<u8> {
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

    /// A viewer of the Markdown file `bytes`, rendered for `cols` columns.
    fn md_viewer_bytes(bytes: &[u8], cols: usize) -> Viewer {
        let v = unread("file.md");
        let mut doc = Doc::new(&v.path, read(bytes));
        doc.md = Some(Markdown::new(
            doc.data.bytes(),
            doc.encoding,
            doc.text_start,
            cols,
        ));
        doc.mode = Mode::Text;
        v.show(doc);
        *v.pending.borrow_mut() = Pending::No;
        v
    }

    fn md_viewer(src: &str, cols: usize) -> Viewer {
        md_viewer_bytes(src.as_bytes(), cols)
    }

    /// The text shown.
    fn shown_text(v: &Viewer) -> String {
        String::from_utf8(v.shown().bytes().to_vec()).unwrap()
    }

    #[test]
    fn markdown_view_shows_the_rendered_text() {
        let v = md_viewer("# T\n\nx **y**\n", 40);
        assert_eq!(texts(&v), ["T", "═", "", "x y"]);
    }

    #[test]
    fn m_switches_to_raw_and_back_keeping_place() {
        let src: String = (0..10).map(|i| format!("p{i}\n\n")).collect();
        let v = md_viewer(&src, 40);
        v.top.set(shown_text(&v).find("p5").unwrap());
        v.sel.set(Some(Selection {
            anchor: 0,
            caret: 3,
        }));
        assert!(v.toggle_markdown());
        assert!(!v.md_shown());
        assert_eq!(v.top.get(), src.find("p5").unwrap());
        assert_eq!(v.sel.get(), None);
        assert!(v.toggle_markdown());
        assert!(v.md_shown());
        assert_eq!(v.top.get(), shown_text(&v).find("p5").unwrap());
    }

    #[test]
    fn hex_and_back_returns_to_markdown() {
        let v = md_viewer("# T\n", 40);
        v.mode.set(Mode::Hex);
        assert!(!v.md_shown());
        assert_eq!(v.shown().bytes(), b"# T\n");
        v.mode.set(Mode::Text);
        assert!(v.md_shown());
        // H keeps the place through the source.
        let src: String = (0..40).map(|i| format!("para {i}\n\n")).collect();
        let v = md_viewer(&src, 40);
        v.top.set(shown_text(&v).find("para 30").unwrap());
        v.switch_mode(40);
        assert_eq!(v.mode.get(), Mode::Hex);
        assert_eq!(v.top.get(), src.find("para 30").unwrap() / HEX_BYTES);
    }

    #[test]
    fn back_from_hex_after_a_resize_starts_at_a_row_of_the_new_layout() {
        let src: String = (0..30)
            .map(|i| format!("p{i} {}\n\n", "word ".repeat(30)))
            .collect();
        let v = md_viewer(&src, 80);
        v.top.set(shown_text(&v).find("p20").unwrap());
        v.switch_mode(80);
        v.relayout(25);
        v.switch_mode(25);
        assert!(v.md_shown());
        let top = v.top.get();
        assert_eq!(v.shown().rows().containing(top), top, "a row start");
        assert!(shown_text(&v)[top..].starts_with("p20"), "the same place");
    }

    #[test]
    fn copying_in_markdown_copies_what_is_shown() {
        let v = md_viewer("# T\n\nx **y**\n", 40);
        v.select_all();
        assert_eq!(v.copy_text().unwrap(), "T\r\n═\r\n\r\nx y\r\n");
    }

    #[test]
    fn relayout_rewraps_and_keeps_place() {
        let src = format!("{}\n\nlast\n", "word ".repeat(40));
        let v = md_viewer(&src, 80);
        let rows_wide = texts(&v).len();
        v.top.set(shown_text(&v).find("last").unwrap());
        v.sel.set(Some(Selection {
            anchor: 0,
            caret: 4,
        }));
        v.relayout(20);
        assert!(texts(&v).len() > rows_wide);
        assert_eq!(v.top.get(), shown_text(&v).find("last").unwrap());
        assert_eq!(v.sel.get(), None);
        // The same width again changes nothing.
        v.sel.set(Some(Selection {
            anchor: 0,
            caret: 4,
        }));
        v.relayout(20);
        assert!(v.sel.get().is_some());
    }

    #[test]
    fn widths_below_the_minimum_are_one_layout() {
        let v = md_viewer("# T\n\nx **y**\n", 20);
        v.sel.set(Some(Selection {
            anchor: 0,
            caret: 1,
        }));
        v.relayout(1);
        v.relayout(5);
        assert!(v.sel.get().is_some(), "not laid out again");
    }

    #[test]
    fn markdown_in_utf16() {
        let mut b = vec![0xFF, 0xFE];
        b.extend("# T\n\npara\n".encode_utf16().flat_map(u16::to_le_bytes));
        let v = md_viewer_bytes(&b, 40);
        assert_eq!(texts(&v), ["T", "═", "", "para"]);
        v.top.set(shown_text(&v).find("para").unwrap());
        assert!(v.toggle_markdown());
        assert!(v.top.get() >= 2 && v.top.get() < b.len());
        assert!(v.toggle_markdown());
        assert!(v.top.get() < v.shown().bytes().len());
    }

    #[test]
    fn rows_are_split_into_style_spans() {
        use markdown::Style;
        let v = md_viewer("a **bb** c\n", 40);
        let cells = v.row_cells(0);
        let layout = v.doc().md.as_ref().unwrap().layout.borrow();
        let bold = Style {
            bold: true,
            ..Style::default()
        };
        let plain = Style::default();
        assert_eq!(
            style_spans(&cells, &layout, 0, 6),
            [(0, 2, plain), (2, 4, bold), (4, 6, plain)]
        );
        assert_eq!(
            style_spans(&cells, &layout, 3, 3),
            [(0, 1, bold), (1, 3, plain)]
        );
        assert_eq!(
            style_spans(&cells, &layout, 0, 99).len(),
            3,
            "cut at the row's end"
        );
    }

    #[test]
    fn only_markdown_files_get_markdown() {
        let p = |s: &str| WPath::parse(s).unwrap();
        assert!(markdown_for(&p(r"C:\a\README.md"), 10, Part::Whole, false));
        assert!(markdown_for(&p(r"C:\a\x.MarkDown"), 10, Part::Whole, false));
        assert!(!markdown_for(&p(r"C:\a\x.txt"), 10, Part::Whole, false));
        assert!(!markdown_for(&p(r"C:\a\md"), 10, Part::Whole, false));
        assert!(!markdown_for(
            &p(r"C:\a\x.md"),
            (8 << 20) + 1,
            Part::Whole,
            false
        ));
        assert!(!markdown_for(&p(r"C:\a\x.md"), 10, Part::Snapshot, false));
        assert!(!markdown_for(&p(r"C:\a\x.md"), 10, Part::Whole, true));
        let v = viewer(b"plain");
        assert!(!v.toggle_markdown());
        assert!(!v.md_shown());
    }
}
