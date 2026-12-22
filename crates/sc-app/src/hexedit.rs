//! The viewer and editor of dumps: Intel HEX, Motorola S-record and binary files, as the
//! memory they hold. Addresses on the left, bytes in the middle, their characters on the
//! right; the bytes are changed in place (the hex digits, or characters in the right pane),
//! and the file is saved as it was or as another format (`Save as`: `.bin`, `.hex`,
//! `.mot`). Gaps between the parts of an image are shown as gaps, not as filler.
//!
//! Keys: arrows, PgUp/PgDn, Home/End (Ctrl: of the image), Tab (the other pane), hex digits
//! or characters (type over), Ctrl+Z / Ctrl+Y, Ctrl+S, Ctrl+Shift+S, Ctrl+G (address),
//! Ctrl+F (bytes `DE AD BE EF` or text in quotes `"Boot"`), F3 / Shift+F3, Ctrl+C (hex) /
//! Ctrl+Shift+C (text), Ctrl+V, Ctrl+A, Esc closes. The right button has a menu.

use crate::darkmode::DarkMode;
use crate::dialog::{self, DialogColors};
use crate::editor::{Mode, Refusal};
use crate::theme::{Theme, mono_font};
use crate::util::{
    BackBuffer, app_icons, clipboard_text, message_box, scale, set_clipboard_text, wide,
};
use crate::viewer;
use crate::window;
use sc_core::firmware::{self, Format, Memory};
use sc_core::path::WPath;
use sc_core::settings::FontSpec;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Once;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::SetScrollInfo;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("RustCommander.HexEdit");
/// Largest file the editor takes (it is held in memory, once).
pub const LIMIT: u64 = 64 << 20;
const BYTES: u64 = 16;
/// Set in a row address: the row stands for a gap between two parts of the image.
const GAP: u64 = 1 << 63;
const SCROLL_MAX: i32 = 1 << 20;
/// Selections up to this size get a checksum in the status line.
const SUM_LIMIT: u64 = 16 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Hex,
    Text,
}

/// One byte changed, and what it was.
#[derive(Clone, Copy)]
struct Edit {
    addr: u64,
    old: u8,
    new: u8,
}

#[derive(Clone, Copy)]
struct Colors {
    bg: COLORREF,
    text: COLORREF,
    dim: COLORREF,
    head_bg: COLORREF,
    status_bg: COLORREF,
    changed: COLORREF,
    cursor_bg: COLORREF,
    cursor_text: COLORREF,
    select_bg: COLORREF,
}

struct HexEdit {
    mono: Option<FontSpec>,
    back: BackBuffer,
    path: RefCell<WPath>,
    format: Cell<Format>,
    mem: RefCell<Memory>,
    /// Row addresses of the image, in order; a gap row has `GAP` set.
    rows: RefCell<Vec<u64>>,
    read_only: bool,
    top: Cell<usize>,
    cursor: Cell<u64>,
    /// The other end of the selection, when there is one.
    anchor: Cell<Option<u64>>,
    pane: Cell<Pane>,
    /// 1 after the first digit of a byte was typed.
    nibble: Cell<u8>,
    undo: RefCell<Vec<Edit>>,
    redo: RefCell<Vec<Edit>>,
    /// The length of `undo` when the file was loaded or saved.
    saved_at: Cell<usize>,
    /// The first value of every byte changed: the bytes that differ from the file.
    patched: RefCell<HashMap<u64, u8>>,
    search: RefCell<Vec<u8>>,
    note: RefCell<String>,
    /// CRC-32 and byte sum of the image, kept until a byte changes.
    sums: Cell<Option<(u32, u32)>>,
    dragging: Cell<bool>,
    font: Cell<HFONT>,
    char_w: Cell<i32>,
    char_h: Cell<i32>,
    colors: Colors,
    dark: DarkMode,
    dialog: DialogColors,
    on_close: RefCell<Option<Box<dyn FnOnce()>>>,
}

// ----- the rows -------------------------------------------------------------------------

/// The rows of an image: one for every 16 bytes that hold some, and a gap row between two
/// parts that are apart.
fn build_rows(mem: &Memory) -> Vec<u64> {
    let mut rows = Vec::new();
    let mut next: Option<u64> = None;
    for seg in mem.segments() {
        let first = seg.addr & !(BYTES - 1);
        let last = (seg.end() - 1) & !(BYTES - 1);
        let mut start = first;
        if let Some(n) = next {
            if start < n {
                start = n;
            } else if start > n {
                rows.push(n | GAP);
            }
        }
        let mut a = start;
        while a <= last {
            rows.push(a);
            a += BYTES;
        }
        next = Some(next.map_or(last + BYTES, |n| n.max(last + BYTES)));
    }
    rows
}

fn row_addr(row: u64) -> u64 {
    row & !GAP
}

/// The row that holds `addr`.
fn row_of(rows: &[u64], addr: u64) -> usize {
    let key = addr & !(BYTES - 1);
    rows.partition_point(|r| row_addr(*r) <= key)
        .saturating_sub(1)
}

/// Digits of an address in the first column: enough for the end of the image.
fn addr_digits(end: u64) -> usize {
    let bits = 64 - end.max(1).leading_zeros() as usize;
    (bits.div_ceil(4).max(4) + 1) & !1
}

fn ascii(b: u8) -> u16 {
    if (0x20..0x7F).contains(&b) {
        u16::from(b)
    } else {
        u16::from(b'.')
    }
}

fn mix(a: COLORREF, b: COLORREF, percent: u32) -> COLORREF {
    let ch = |shift: u32| {
        let (x, y) = ((a.0 >> shift) & 0xFF, (b.0 >> shift) & 0xFF);
        ((x * (100 - percent) + y * percent) / 100) << shift
    };
    COLORREF(ch(0) | ch(8) | ch(16))
}

/// The bytes that a search text means: hex pairs (`DE AD be ef`, `0xDEAD`), text in quotes
/// (`"Boot"`), or else the text as it is.
fn pattern_of(text: &str) -> Vec<u8> {
    let t = text.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        return t.as_bytes()[1..t.len() - 1].to_vec();
    }
    if let Some(bytes) = parse_hex_bytes(t) {
        return bytes;
    }
    t.as_bytes().to_vec()
}

/// Bytes from hex text: pairs of digits, with or without spaces, commas or `0x`.
fn parse_hex_bytes(text: &str) -> Option<Vec<u8>> {
    let cleaned: String = text
        .replace("0x", " ")
        .replace("0X", " ")
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ',' && *c != ';')
        .collect();
    if cleaned.is_empty() || !cleaned.len().is_multiple_of(2) {
        return None;
    }
    let (pairs, _) = cleaned.as_bytes().as_chunks::<2>();
    pairs
        .iter()
        .map(|p| {
            let s = std::str::from_utf8(p).ok()?;
            u8::from_str_radix(s, 16).ok()
        })
        .collect()
}

/// An address typed in hex (`08000100`, `0x100`); `+` before it is relative to `from`.
fn parse_address(text: &str, from: u64) -> Option<u64> {
    let t = text.trim();
    let (relative, t) = match t.strip_prefix('+') {
        Some(rest) => (true, rest.trim()),
        None => (false, t),
    };
    let t = t.trim_start_matches("0x").trim_start_matches("0X");
    let v = u64::from_str_radix(t, 16).ok()?;
    Some(if relative { from.checked_add(v)? } else { v })
}

impl HexEdit {
    fn dirty(&self) -> bool {
        self.undo.borrow().len() != self.saved_at.get()
    }

    fn name(&self) -> String {
        self.path
            .borrow()
            .parent()
            .map(|(_, leaf)| String::from_utf16_lossy(&leaf))
            .unwrap_or_default()
    }

    fn title(&self) -> String {
        let mark = if self.dirty() { "* " } else { "" };
        let what = if self.read_only {
            "Hex viewer"
        } else {
            "Hex editor"
        };
        format!(
            "{mark}{} - {what} ({})",
            self.name(),
            self.format.get().name()
        )
    }

    fn set_title(&self, hwnd: HWND) {
        let t = wide(&self.title());
        // SAFETY: valid HWND, NUL-terminated text.
        unsafe {
            let _ = SetWindowTextW(hwnd, PCWSTR(t.as_ptr()));
        }
    }

    fn set_note(&self, text: &str) {
        *self.note.borrow_mut() = text.to_string();
    }

    fn rebuild_rows(&self) {
        *self.rows.borrow_mut() = build_rows(&self.mem.borrow());
        self.sums.set(None);
    }

    // ----- the cursor ---------------------------------------------------------------------

    fn has(&self, addr: u64) -> bool {
        self.mem.borrow().get(addr).is_some()
    }

    /// The byte of the image that is nearest after `addr` (`addr` included).
    fn at_or_after(&self, addr: u64) -> Option<u64> {
        let mem = self.mem.borrow();
        let segs = mem.segments();
        let i = segs.partition_point(|s| s.end() <= addr);
        let s = segs.get(i)?;
        Some(addr.max(s.addr))
    }

    /// The byte of the image that is nearest before `addr` (`addr` included).
    fn at_or_before(&self, addr: u64) -> Option<u64> {
        let mem = self.mem.borrow();
        let segs = mem.segments();
        let i = segs.partition_point(|s| s.addr <= addr);
        let s = segs.get(i.checked_sub(1)?)?;
        Some(addr.min(s.end() - 1))
    }

    fn step(&self, forward: bool, by: u64) -> Option<u64> {
        let c = self.cursor.get();
        if forward {
            self.at_or_after(c.checked_add(by)?)
        } else {
            self.at_or_before(c.checked_sub(by)?)
        }
    }

    /// Moves the cursor to `to` (the selection goes on from the anchor when `select`).
    fn go(&self, hwnd: HWND, to: Option<u64>, select: bool) {
        let Some(to) = to else {
            return;
        };
        if select {
            if self.anchor.get().is_none() {
                self.anchor.set(Some(self.cursor.get()));
            }
        } else {
            self.anchor.set(None);
        }
        self.cursor.set(to);
        self.nibble.set(0);
        self.show_cursor(hwnd);
        self.note.borrow_mut().clear();
        invalidate(hwnd);
    }

    fn page_rows(&self, hwnd: HWND) -> usize {
        let (_, h) = client_size(hwnd);
        let ch = self.char_h.get();
        ((h - 3 * ch - 8) / ch).max(1) as usize
    }

    fn show_cursor(&self, hwnd: HWND) {
        let row = row_of(&self.rows.borrow(), self.cursor.get());
        let page = self.page_rows(hwnd);
        if row < self.top.get() {
            self.top.set(row);
        } else if row >= self.top.get() + page {
            self.top.set(row + 1 - page);
        }
        self.update_scrollbar(hwnd);
    }

    fn selection(&self) -> Option<(u64, u64)> {
        let a = self.anchor.get()?;
        let c = self.cursor.get();
        Some((a.min(c), a.max(c)))
    }

    /// The bytes of the selection, or the byte at the cursor.
    fn selected_bytes(&self) -> Vec<u8> {
        let (lo, hi) = self
            .selection()
            .unwrap_or((self.cursor.get(), self.cursor.get()));
        let mem = self.mem.borrow();
        let mut out = Vec::new();
        for seg in mem.segments() {
            let (from, to) = (seg.addr.max(lo), seg.end().min(hi + 1));
            if to > from {
                out.extend_from_slice(
                    &seg.data[(from - seg.addr) as usize..(to - seg.addr) as usize],
                );
            }
            if out.len() as u64 > LIMIT {
                break;
            }
        }
        out
    }

    // ----- changing bytes -----------------------------------------------------------------

    fn put(&self, addr: u64, new: u8, merge: bool) -> bool {
        let Some(old) = self.mem.borrow().get(addr) else {
            return false;
        };
        let was = old;
        if !self.mem.borrow_mut().set(addr, new) {
            return false;
        }
        {
            let mut undo = self.undo.borrow_mut();
            match undo.last_mut() {
                Some(last) if merge && last.addr == addr => last.new = new,
                _ => undo.push(Edit {
                    addr,
                    old: was,
                    new,
                }),
            }
        }
        self.redo.borrow_mut().clear();
        self.note_patch(addr, was, new);
        self.sums.set(None);
        true
    }

    fn note_patch(&self, addr: u64, old: u8, new: u8) {
        let mut p = self.patched.borrow_mut();
        let original = *p.entry(addr).or_insert(old);
        if original == new {
            p.remove(&addr);
        }
    }

    fn undo_one(&self, hwnd: HWND) {
        let Some(e) = self.undo.borrow_mut().pop() else {
            return;
        };
        self.mem.borrow_mut().set(e.addr, e.old);
        self.note_patch(e.addr, e.new, e.old);
        self.redo.borrow_mut().push(e);
        self.sums.set(None);
        self.go(hwnd, Some(e.addr), false);
        self.set_title(hwnd);
    }

    fn redo_one(&self, hwnd: HWND) {
        let Some(e) = self.redo.borrow_mut().pop() else {
            return;
        };
        self.mem.borrow_mut().set(e.addr, e.new);
        self.note_patch(e.addr, e.old, e.new);
        self.undo.borrow_mut().push(e);
        self.sums.set(None);
        self.go(hwnd, Some(e.addr), false);
        self.set_title(hwnd);
    }

    /// A digit typed in the hex pane: the first sets the high half of the byte, the second
    /// the low half and moves on.
    fn type_digit(&self, hwnd: HWND, digit: u8) {
        let addr = self.cursor.get();
        let Some(old) = self.mem.borrow().get(addr) else {
            return;
        };
        let second = self.nibble.get() == 1;
        let new = if second {
            (old & 0xF0) | digit
        } else {
            (digit << 4) | (old & 0x0F)
        };
        if !self.put(addr, new, second) {
            return;
        }
        if second {
            self.nibble.set(0);
            let next = self.step(true, 1);
            self.anchor.set(None);
            if let Some(n) = next {
                self.cursor.set(n);
            }
        } else {
            self.nibble.set(1);
        }
        self.show_cursor(hwnd);
        self.set_title(hwnd);
        invalidate(hwnd);
    }

    fn type_char(&self, hwnd: HWND, ch: u8) {
        if self.put(self.cursor.get(), ch, false) {
            self.anchor.set(None);
            if let Some(n) = self.step(true, 1) {
                self.cursor.set(n);
            }
            self.nibble.set(0);
            self.show_cursor(hwnd);
            self.set_title(hwnd);
            invalidate(hwnd);
        }
    }

    fn fill_selection(&self, hwnd: HWND) {
        if self.read_only {
            return;
        }
        let (lo, hi) = self
            .selection()
            .unwrap_or((self.cursor.get(), self.cursor.get()));
        let Some(text) = self.ask(hwnd, "Fill", "Byte value in hex (00, FF...):", "FF") else {
            return;
        };
        let value = match parse_hex_bytes(&text).as_deref() {
            Some([v]) => *v,
            _ => {
                self.set_note("One byte, as two hex digits");
                invalidate(hwnd);
                return;
            }
        };
        let mut n = 0usize;
        let mut a = self.at_or_after(lo);
        while let Some(addr) = a.filter(|x| *x <= hi) {
            if self.mem.borrow().get(addr) != Some(value) {
                self.put(addr, value, false);
                n += 1;
            }
            a = self.at_or_after(addr + 1);
        }
        self.set_note(&format!("{n} bytes set to {value:02X}"));
        self.set_title(hwnd);
        invalidate(hwnd);
    }

    fn paste(&self, hwnd: HWND) {
        if self.read_only {
            return;
        }
        let Some(text) = clipboard_text(hwnd) else {
            return;
        };
        let bytes = parse_hex_bytes(&text).unwrap_or_else(|| text.into_bytes());
        let mut addr = self.cursor.get();
        let mut n = 0;
        for b in bytes {
            if !self.has(addr) {
                break;
            }
            self.put(addr, b, false);
            n += 1;
            match self.at_or_after(addr + 1) {
                Some(next) => addr = next,
                None => break,
            }
        }
        self.set_note(&format!("{n} bytes pasted"));
        self.set_title(hwnd);
        invalidate(hwnd);
    }

    fn copy(&self, hwnd: HWND, as_text: bool) {
        let bytes = self.selected_bytes();
        let text = if as_text {
            bytes
                .iter()
                .map(|b| ascii(*b) as u8 as char)
                .collect::<String>()
        } else {
            bytes
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        if set_clipboard_text(hwnd, &text) {
            self.set_note(&format!("{} bytes copied", bytes.len()));
        }
        invalidate(hwnd);
    }

    // ----- find and go to -----------------------------------------------------------------

    fn ask(&self, hwnd: HWND, title: &str, prompt: &str, initial: &str) -> Option<String> {
        let len = initial.encode_utf16().count();
        dialog::input(
            hwnd,
            &self.dark,
            self.dialog,
            title,
            prompt,
            initial,
            Some((0, len)),
        )
    }

    fn goto_prompt(&self, hwnd: HWND) {
        let initial = format!("{:X}", self.cursor.get());
        let Some(text) = self.ask(
            hwnd,
            "Go to address",
            "Address in hex (08000100, 0x100, +20 from here):",
            &initial,
        ) else {
            return;
        };
        match parse_address(&text, self.cursor.get()) {
            Some(addr) => match self.at_or_after(addr).or_else(|| self.at_or_before(addr)) {
                Some(found) => {
                    self.go(hwnd, Some(found), false);
                    if found != addr {
                        self.set_note("Nothing there: the nearest byte");
                    }
                }
                None => self.set_note("The image is empty"),
            },
            None => self.set_note("Not an address"),
        }
        invalidate(hwnd);
    }

    fn find_prompt(&self, hwnd: HWND) {
        let initial = {
            let s = self.search.borrow();
            if s.is_empty() {
                String::new()
            } else {
                s.iter()
                    .map(|b| format!("{b:02X}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            }
        };
        let Some(text) = self.ask(
            hwnd,
            "Find",
            "Bytes (DE AD BE EF), or text in quotes (\"Boot\"):",
            &initial,
        ) else {
            return;
        };
        let pattern = pattern_of(&text);
        if pattern.is_empty() {
            return;
        }
        *self.search.borrow_mut() = pattern;
        self.find(hwnd, true);
    }

    /// The next (or previous) place of the search bytes, round the ends.
    fn find(&self, hwnd: HWND, forward: bool) {
        let pat = self.search.borrow().clone();
        if pat.is_empty() {
            self.find_prompt(hwnd);
            return;
        }
        let found = {
            let mem = self.mem.borrow();
            let from = self.cursor.get();
            let segs = mem.segments();
            // Every match, as (address), in order; the first after the cursor, or the first.
            let in_seg = |s: &firmware::Segment, lo: usize| -> Option<u64> {
                s.data[lo.min(s.data.len())..]
                    .windows(pat.len())
                    .position(|w| w == pat.as_slice())
                    .map(|p| s.addr + (lo + p) as u64)
            };
            let last_in = |s: &firmware::Segment, hi: usize| -> Option<u64> {
                let end = hi.min(s.data.len());
                if end < pat.len() {
                    return None;
                }
                s.data[..end]
                    .windows(pat.len())
                    .rposition(|w| w == pat.as_slice())
                    .map(|p| s.addr + p as u64)
            };
            if forward {
                let start = from + 1;
                segs.iter()
                    .filter(|s| s.end() > start)
                    .find_map(|s| in_seg(s, start.saturating_sub(s.addr) as usize))
                    .map(|a| (a, false))
                    .or_else(|| segs.iter().find_map(|s| in_seg(s, 0)).map(|a| (a, true)))
            } else {
                segs.iter()
                    .rev()
                    .filter(|s| s.addr < from)
                    .find_map(|s| last_in(s, (from - s.addr) as usize + pat.len() - 1))
                    .filter(|a| *a < from)
                    .map(|a| (a, false))
                    .or_else(|| {
                        segs.iter()
                            .rev()
                            .find_map(|s| last_in(s, s.data.len()))
                            .map(|a| (a, true))
                    })
            }
        };
        match found {
            Some((addr, wrapped)) => {
                self.go(hwnd, Some(addr), false);
                let end = addr + pat.len() as u64 - 1;
                self.anchor.set(Some(end));
                self.cursor.set(addr);
                self.set_note(if wrapped { "Wrapped around" } else { "" });
            }
            None => self.set_note("Not found"),
        }
        invalidate(hwnd);
    }

    // ----- saving -------------------------------------------------------------------------

    fn save(&self, hwnd: HWND) -> bool {
        if self.read_only {
            return false;
        }
        let bytes = match firmware::write(self.format.get(), &self.mem.borrow()) {
            Ok(b) => b,
            Err(e) => {
                self.report(hwnd, &e);
                return false;
            }
        };
        match crate::editor::write_file(&self.path.borrow(), &bytes) {
            Ok(()) => {
                self.saved_at.set(self.undo.borrow().len());
                self.patched.borrow_mut().clear();
                self.set_note("Saved");
                self.set_title(hwnd);
                invalidate(hwnd);
                true
            }
            Err(e) => {
                self.report(hwnd, &format!("The file was not saved: {e}"));
                false
            }
        }
    }

    fn report(&self, hwnd: HWND, text: &str) {
        let t = wide(text);
        // SAFETY: valid HWND and NUL-terminated strings.
        unsafe {
            message_box(
                Some(hwnd),
                PCWSTR(t.as_ptr()),
                w!("Hex editor"),
                MB_OK | MB_ICONERROR,
            );
        }
    }

    /// Save as: a name and with it the format (`.bin`, `.hex`, `.mot`...).
    fn save_as(&self, hwnd: HWND) {
        let current = self.path.borrow().to_string();
        let Some(name) = self.ask(
            hwnd,
            "Save as",
            "File name (.bin, .hex, .mot, .srec, .s19 set the format):",
            &current,
        ) else {
            return;
        };
        let name = name.trim().trim_matches('"').to_string();
        let Some(target) = WPath::parse(&name) else {
            self.set_note("Not a file name");
            invalidate(hwnd);
            return;
        };
        let format = Format::of_extension(&name);
        let mut image = self.mem.borrow().clone();
        // A binary file has no addresses: the image of one gets a base when it becomes
        // a file of records.
        if self.format.get() == Format::Binary && format != Format::Binary {
            let Some(text) = self.ask(hwnd, "Save as", "Address of the first byte (hex):", "0")
            else {
                return;
            };
            let Some(base) = parse_address(&text, 0) else {
                self.set_note("Not an address");
                invalidate(hwnd);
                return;
            };
            let flat = image.flatten(image.base(), 0xFF).unwrap_or_default();
            image = Memory::from_flat(base, flat);
        }
        let bytes = match firmware::write(format, &image) {
            Ok(b) => b,
            Err(e) => {
                self.report(hwnd, &e);
                return;
            }
        };
        if let Err(e) = crate::editor::write_file(&target, &bytes) {
            self.report(hwnd, &format!("The file was not saved: {e}"));
            return;
        }
        // The window goes on with the new file.
        *self.mem.borrow_mut() = image;
        *self.path.borrow_mut() = target;
        self.format.set(format);
        self.saved_at.set(self.undo.borrow().len());
        self.patched.borrow_mut().clear();
        self.rebuild_rows();
        self.set_note("Saved");
        self.set_title(hwnd);
        invalidate(hwnd);
    }

    fn may_close(&self, hwnd: HWND) -> bool {
        if !self.dirty() {
            return true;
        }
        let text = wide(&format!("Save the changes to {}?", self.name()));
        // SAFETY: valid HWND and NUL-terminated strings.
        let answer = unsafe {
            message_box(
                Some(hwnd),
                PCWSTR(text.as_ptr()),
                w!("Hex editor"),
                MB_YESNOCANCEL | MB_ICONQUESTION,
            )
        };
        match answer {
            IDYES => self.save(hwnd),
            IDNO => true,
            _ => false,
        }
    }

    // ----- the scroll bar -----------------------------------------------------------------

    fn update_scrollbar(&self, hwnd: HWND) {
        let total = self.rows.borrow().len();
        let page = self.page_rows(hwnd);
        let max_top = total.saturating_sub(page);
        if self.top.get() > max_top {
            self.top.set(max_top);
        }
        let (pos, nmax, npage) = if total <= SCROLL_MAX as usize {
            (
                self.top.get() as i32,
                total.saturating_sub(1) as i32,
                page as u32,
            )
        } else {
            let f = f64::from(SCROLL_MAX) / total as f64;
            (
                (self.top.get() as f64 * f) as i32,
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

    fn scroll_to(&self, hwnd: HWND, top: usize) {
        let max_top = self
            .rows
            .borrow()
            .len()
            .saturating_sub(self.page_rows(hwnd));
        self.top.set(top.min(max_top));
        self.update_scrollbar(hwnd);
        invalidate(hwnd);
    }

    // ----- layout -------------------------------------------------------------------------

    fn digits(&self) -> usize {
        addr_digits(self.mem.borrow().end_addr().unwrap_or(0))
    }

    /// Character column of the hex of byte `i` of a row, and of its text.
    fn columns(&self, i: usize) -> (usize, usize) {
        let d = self.digits();
        let hex = d + 2 + 3 * i + usize::from(i >= 8);
        let text = d + 2 + 3 * 16 + 1 + 2 + i;
        (hex, text)
    }

    /// The byte under a point: its address and which pane it is in.
    fn hit(&self, x: i32, y: i32) -> Option<(u64, Pane)> {
        let (cw, ch) = (self.char_w.get(), self.char_h.get());
        let head = ch + 4;
        if y < head {
            return None;
        }
        let row = self.top.get() + ((y - head) / ch) as usize;
        let rows = self.rows.borrow();
        let r = *rows.get(row)?;
        if r & GAP != 0 {
            return None;
        }
        let col = (x - 4).max(0) / cw;
        let col = col as usize;
        for i in 0..16 {
            let (h, t) = self.columns(i);
            if (h..h + 2).contains(&col) || col == h + 2 && i != 7 && i != 15 {
                return self.has(r + i as u64).then_some((r + i as u64, Pane::Hex));
            }
            if col == t {
                return self.has(r + i as u64).then_some((r + i as u64, Pane::Text));
            }
        }
        None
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

fn invalidate(hwnd: HWND) {
    // SAFETY: valid HWND.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn fill(hdc: HDC, rc: &RECT, color: COLORREF) {
    // SAFETY: valid DC; the brush is deleted here.
    unsafe {
        let b = CreateSolidBrush(color);
        FillRect(hdc, rc, b);
        let _ = DeleteObject(HGDIOBJ(b.0));
    }
}

fn state<'a>(hwnd: HWND) -> Option<&'a HexEdit> {
    // SAFETY: GWLP_USERDATA holds the HexEdit box set in WM_NCCREATE, valid until
    // WM_NCDESTROY (after which it is cleared); everything runs on the UI thread.
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const HexEdit).as_ref() }
}

// ----- painting -------------------------------------------------------------------------

fn paint(h: &HexEdit, hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: BeginPaint/EndPaint pair; what is made here is deleted here; the back buffer
    // is the window's and outlives the paint.
    unsafe {
        let hdc = BeginPaint(hwnd, &mut ps);
        let (w, height) = client_size(hwnd);
        let Some(mem) = h.back.dc(hdc, w, height) else {
            let _ = EndPaint(hwnd, &ps);
            return;
        };
        let k = h.colors;
        let (cw, ch) = (h.char_w.get(), h.char_h.get());
        fill(
            mem,
            &RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: height,
            },
            k.bg,
        );
        let old_font = SelectObject(mem, HGDIOBJ(h.font.get().0));
        SetBkMode(mem, TRANSPARENT);
        let text_at = |col: usize, y: i32, s: &str| {
            let u: Vec<u16> = s.encode_utf16().collect();
            let _ = TextOutW(mem, 4 + col as i32 * cw, y, &u);
        };
        let digits = h.digits();
        // The head: the columns.
        fill(
            mem,
            &RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: ch + 4,
            },
            k.head_bg,
        );
        SetTextColor(mem, k.dim);
        text_at(0, 2, &format!("{:>width$}", "Address", width = digits));
        for i in 0..16 {
            text_at(h.columns(i).0, 2, &format!("{i:02X}"));
        }
        text_at(h.columns(0).1, 2, "Text");

        let rows = h.rows.borrow();
        let memory = h.mem.borrow();
        let patched = h.patched.borrow();
        let sel = h.selection();
        let cursor = h.cursor.get();
        let pane = h.pane.get();
        let page = h.page_rows(hwnd);
        for r in 0..page + 1 {
            let idx = h.top.get() + r;
            let Some(&row) = rows.get(idx) else {
                break;
            };
            let y = ch + 4 + r as i32 * ch;
            if y + ch > height - 2 * ch - 4 {
                break;
            }
            let addr = row_addr(row);
            if row & GAP != 0 {
                let next = rows.get(idx + 1).map_or(addr, |n| row_addr(*n));
                SetTextColor(mem, k.dim);
                text_at(
                    0,
                    y,
                    &format!(
                        "{:>width$}  ... nothing for {} bytes (up to {:X}) ...",
                        "",
                        next - addr,
                        next - 1,
                        width = digits
                    ),
                );
                continue;
            }
            SetTextColor(mem, k.dim);
            text_at(0, y, &format!("{addr:0width$X}", width = digits));
            for i in 0..16usize {
                let a = addr + i as u64;
                let Some(b) = memory.get(a) else {
                    continue;
                };
                let (hc, tc) = h.columns(i);
                let selected = sel.is_some_and(|(lo, hi)| (lo..=hi).contains(&a));
                let is_cursor = a == cursor;
                let changed = patched.contains_key(&a);
                let band = |col: usize, chars: usize, color: COLORREF| {
                    let x = 4 + col as i32 * cw;
                    fill(
                        mem,
                        &RECT {
                            left: x,
                            top: y,
                            right: x + chars as i32 * cw,
                            bottom: y + ch,
                        },
                        color,
                    );
                };
                // The hex of the byte (and the blank after it inside a selection).
                let (hex_back, text_back) = if is_cursor {
                    let on = |p: Pane| if pane == p { k.cursor_bg } else { k.select_bg };
                    (Some(on(Pane::Hex)), Some(on(Pane::Text)))
                } else if selected {
                    (Some(k.select_bg), Some(k.select_bg))
                } else {
                    (None, None)
                };
                if let Some(c) = hex_back {
                    let joined = selected
                        && !is_cursor
                        && i != 7
                        && i != 15
                        && sel.is_some_and(|(_, hi)| a < hi);
                    band(hc, if joined { 3 } else { 2 }, c);
                }
                if let Some(c) = text_back {
                    band(tc, 1, c);
                }
                let color_for = |on_cursor: bool| {
                    if on_cursor {
                        k.cursor_text
                    } else if changed {
                        k.changed
                    } else if b == 0 || b == 0xFF {
                        k.dim
                    } else {
                        k.text
                    }
                };
                SetTextColor(mem, color_for(is_cursor && pane == Pane::Hex));
                text_at(hc, y, &format!("{b:02X}"));
                SetTextColor(mem, color_for(is_cursor && pane == Pane::Text));
                let u = [ascii(b)];
                let _ = TextOutW(mem, 4 + tc as i32 * cw, y, &u);
            }
        }

        // The status: what is under the cursor, and the image.
        let sy = height - 2 * ch - 2;
        fill(
            mem,
            &RECT {
                left: 0,
                top: sy,
                right: w,
                bottom: height,
            },
            k.status_bg,
        );
        SetTextColor(mem, k.text);
        let b = memory.get(cursor);
        let mut line = format!("0x{cursor:X}");
        if let Some(b) = b {
            line.push_str(&format!("   {b:02X} = {b} = {b:08b}"));
            let le = |n: usize| -> Option<u64> {
                (0..n).try_fold(0u64, |acc, i| {
                    Some(acc | u64::from(memory.get(cursor + i as u64)?) << (8 * i))
                })
            };
            if let Some(v) = le(2) {
                line.push_str(&format!("   u16 {v} (0x{v:04X})"));
            }
            if let Some(v) = le(4) {
                line.push_str(&format!("   u32 {v} (0x{v:08X})"));
            }
        }
        if let Some((lo, hi)) = sel {
            let n = hi - lo + 1;
            line.push_str(&format!("   selected {n}"));
            if n <= SUM_LIMIT {
                let bytes = h.selected_bytes();
                line.push_str(&format!(
                    "  sum {:08X}  crc32 {:08X}",
                    firmware::sum32(&bytes),
                    firmware::crc32(&bytes)
                ));
            }
        }
        let note = h.note.borrow();
        if !note.is_empty() {
            line.push_str(&format!("   {note}"));
        }
        let u: Vec<u16> = line.encode_utf16().collect();
        let _ = TextOutW(mem, 4, sy + 1, &u);
        let sums = h.sums.get().or_else(|| {
            (memory.len() <= LIMIT).then(|| {
                let mut crc_input = Vec::with_capacity(memory.len() as usize);
                for s in memory.segments() {
                    crc_input.extend_from_slice(&s.data);
                }
                let v = (firmware::crc32(&crc_input), firmware::sum32(&crc_input));
                h.sums.set(Some(v));
                v
            })
        });
        let first = memory.min_addr().unwrap_or(0);
        let last = memory.end_addr().unwrap_or(0);
        let mut info = format!(
            "{}   {} bytes in {} part{}   0x{first:X}..0x{last:X}",
            h.format.get().name(),
            memory.len(),
            memory.segments().len(),
            if memory.segments().len() == 1 {
                ""
            } else {
                "s"
            }
        );
        if let Some((crc, sum)) = sums {
            info.push_str(&format!("   crc32 {crc:08X}  sum {sum:08X}"));
        }
        if let Some(start) = memory.start {
            info.push_str(&format!("   start 0x{start:X}"));
        }
        let u: Vec<u16> = info.encode_utf16().collect();
        SetTextColor(mem, k.dim);
        let _ = TextOutW(mem, 4, sy + ch + 1, &u);
        let keys = if h.read_only {
            "Ctrl+G address  Ctrl+F find  Tab pane  Esc close"
        } else {
            "Ctrl+S save  Ctrl+G address  Ctrl+F find  Tab pane  right button: menu"
        };
        let u: Vec<u16> = keys.encode_utf16().collect();
        let mut rc = RECT {
            left: 0,
            top: sy + ch + 1,
            right: w - 6,
            bottom: height,
        };
        let mut u2 = u;
        DrawTextW(
            mem,
            &mut u2,
            &mut rc,
            DT_RIGHT | DT_NOPREFIX | DT_SINGLELINE,
        );

        SelectObject(mem, old_font);
        let _ = BitBlt(hdc, 0, 0, w, height, Some(mem), 0, 0, SRCCOPY);
        let _ = EndPaint(hwnd, &ps);
    }
}

// ----- the window -----------------------------------------------------------------------

fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: plain class registration with static names and our window procedure.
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

/// Whether the file at `path` is a dump in records (Intel HEX or S-record): the start of it
/// says so.
pub fn is_dump(path: &WPath) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path.to_string()) else {
        return false;
    };
    let mut head = [0u8; 256];
    let n = f.read(&mut head).unwrap_or(0);
    firmware::sniff(&head[..n]) != Format::Binary
}

/// Opens the file in a hex window. A file of records that does not parse, a file over
/// `LIMIT` and one that cannot be read are refused (the caller does what it did before).
/// `on_close` is taken only when the window opens.
pub fn open(
    owner: HWND,
    path: &WPath,
    mode: Mode,
    theme: &Theme,
    on_close: &mut Option<Box<dyn FnOnce()>>,
) -> Result<(), Refusal> {
    let (hwnd, maximized) = create(owner, path, mode, theme, on_close)?;
    // SAFETY: valid HWND of a window made just now.
    unsafe {
        let _ = ShowWindow(hwnd, if maximized { SW_SHOWMAXIMIZED } else { SW_SHOW });
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
    Ok(())
}

fn create(
    owner: HWND,
    path: &WPath,
    mode: Mode,
    theme: &Theme,
    on_close: &mut Option<Box<dyn FnOnce()>>,
) -> Result<(HWND, bool), Refusal> {
    register();
    let file = std::path::PathBuf::from(path.to_string());
    let size = std::fs::metadata(&file)
        .map_err(|e| Refusal::Failed(e.to_string()))?
        .len();
    if size > LIMIT {
        return Err(Refusal::Unsuitable);
    }
    let bytes = std::fs::read(&file).map_err(|e| Refusal::Failed(e.to_string()))?;
    let format = firmware::sniff(&bytes[..bytes.len().min(256)]);
    let memory = firmware::parse(format, &bytes).map_err(|_| Refusal::Unsuitable)?;
    drop(bytes);
    let p = &theme.palette;
    let colors = Colors {
        bg: p.list_bg,
        text: p.list_text,
        dim: p.list_dim,
        head_bg: p.status_bg,
        status_bg: p.status_bg,
        changed: p.cmp_differs,
        cursor_bg: p.active_bg,
        cursor_text: p.active_text,
        select_bg: mix(p.list_bg, p.active_bg, 40),
    };
    let dark = DarkMode::new(true);
    dark.set_app_dark(theme.is_dark);
    let first = memory.min_addr().unwrap_or(0);
    let rows = build_rows(&memory);
    let h = Box::new(HexEdit {
        mono: theme.mono.clone(),
        back: BackBuffer::default(),
        path: RefCell::new(path.clone()),
        format: Cell::new(format),
        mem: RefCell::new(memory),
        rows: RefCell::new(rows),
        read_only: mode == Mode::View,
        top: Cell::new(0),
        cursor: Cell::new(first),
        anchor: Cell::new(None),
        pane: Cell::new(Pane::Hex),
        nibble: Cell::new(0),
        undo: RefCell::new(Vec::new()),
        redo: RefCell::new(Vec::new()),
        saved_at: Cell::new(0),
        patched: RefCell::new(HashMap::new()),
        search: RefCell::new(Vec::new()),
        note: RefCell::new(String::new()),
        sums: Cell::new(None),
        dragging: Cell::new(false),
        font: Cell::new(HFONT::default()),
        char_w: Cell::new(8),
        char_h: Cell::new(16),
        colors,
        dark,
        dialog: DialogColors {
            dark: theme.is_dark,
            bg: p.status_bg,
            text: p.text,
            edit_bg: p.panel_bg,
            sel_bg: p.active_bg,
            sel_text: p.active_text,
        },
        on_close: RefCell::new(on_close.take()),
    });
    // SAFETY: valid HWND.
    let dpi = unsafe { GetDpiForWindow(owner) };
    let place = viewer::saved_placement()
        .map(|p| window::fit_to_monitor(p, scale(window::WINDOW_EDGE_SLACK, dpi)));
    let (x, y, w, hgt) = match &place {
        Some(p) => (p.left, p.top, p.width(), p.height()),
        None => (
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            scale(1000, dpi),
            scale(700, dpi),
        ),
    };
    let title = wide(&h.title());
    let ptr = Box::into_raw(h);
    // SAFETY: class registered; lpParam is our state, taken over in WM_NCCREATE and freed
    // in WM_NCDESTROY.
    let created = unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VSCROLL,
            x,
            y,
            w,
            hgt,
            Some(owner),
            None,
            Some(hinstance.into()),
            Some(ptr as *const _),
        )
    };
    let hwnd = created.map_err(|e| Refusal::Failed(e.message().trim_end().to_string()))?;
    // SAFETY: the state lives until WM_NCDESTROY.
    let h = unsafe { &*ptr };
    h.dark.apply_to_window(hwnd, theme.is_dark);
    h.dark
        .allow_dark_for_window(hwnd, theme.is_dark && h.dark.undoc_active());
    if theme.is_dark && h.dark.undoc_active() {
        // SAFETY: valid HWND, static theme name.
        unsafe {
            let _ = windows::Win32::UI::Controls::SetWindowTheme(
                hwnd,
                w!("DarkMode_Explorer"),
                PCWSTR::null(),
            );
        }
    }
    h.update_scrollbar(hwnd);
    Ok((hwnd, place.is_some_and(|p| p.maximized)))
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, m: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: the arguments go on as Windows gave them; the guard keeps a panic from
    // unwinding into Windows (see `crash`).
    crate::crash::guard(LRESULT(0), || unsafe {
        wnd_proc_unguarded(hwnd, m, wparam, lparam)
    })
}

fn make_font(h: &HexEdit, hwnd: HWND) {
    // SAFETY: font and DC calls on our own window; the old font is deleted.
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let font = mono_font(h.mono.as_ref(), dpi, false, false);
        let old = h.font.replace(font);
        if !old.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(old.0));
        }
        let hdc = GetDC(Some(hwnd));
        let prev = SelectObject(hdc, HGDIOBJ(font.0));
        let mut tm = TEXTMETRICW::default();
        let _ = GetTextMetricsW(hdc, &mut tm);
        SelectObject(hdc, prev);
        ReleaseDC(Some(hwnd), hdc);
        h.char_w.set(tm.tmAveCharWidth.max(1));
        h.char_h.set(tm.tmHeight.max(1));
    }
}

fn key_down(k: VIRTUAL_KEY) -> bool {
    // SAFETY: no preconditions.
    unsafe { GetKeyState(i32::from(k.0)) < 0 }
}

unsafe fn wnd_proc_unguarded(hwnd: HWND, m: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: Win32 calls on the window we are called for.
    unsafe {
        if m == WM_NCCREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, m, wparam, lparam);
        }
        let Some(h) = state(hwnd) else {
            return DefWindowProcW(hwnd, m, wparam, lparam);
        };
        match m {
            WM_CREATE => {
                make_font(h, hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                paint(h, hwnd);
                LRESULT(0)
            }
            WM_SIZE => {
                h.update_scrollbar(hwnd);
                invalidate(hwnd);
                DefWindowProcW(hwnd, m, wparam, lparam)
            }
            WM_MOVE => {
                viewer::remember_placement(hwnd);
                DefWindowProcW(hwnd, m, wparam, lparam)
            }
            WM_VSCROLL => {
                on_vscroll(h, hwnd, (wparam.0 & 0xFFFF) as u32);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) as i16) as i32;
                let lines = (delta / 120) * 3;
                let top = h.top.get() as i64 - i64::from(lines);
                h.scroll_to(hwnd, top.max(0) as usize);
                LRESULT(0)
            }
            WM_SETFOCUS | WM_KILLFOCUS => LRESULT(0),
            WM_LBUTTONDOWN => {
                let _ = SetFocus(Some(hwnd));
                let (x, y) = (
                    i32::from(lparam.0 as i16),
                    i32::from((lparam.0 >> 16) as i16),
                );
                if let Some((addr, pane)) = h.hit(x, y) {
                    h.pane.set(pane);
                    h.go(hwnd, Some(addr), key_down(VK_SHIFT));
                    h.dragging.set(true);
                    SetCapture(hwnd);
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE if h.dragging.get() => {
                let (x, y) = (
                    i32::from(lparam.0 as i16),
                    i32::from((lparam.0 >> 16) as i16),
                );
                if let Some((addr, _)) = h.hit(x, y) {
                    h.go(hwnd, Some(addr), true);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                h.dragging.set(false);
                let _ = ReleaseCapture();
                LRESULT(0)
            }
            WM_KEYDOWN => {
                if crate::crash::guard(false, || on_key(h, hwnd, wparam.0 as u16)) {
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, m, wparam, lparam)
                }
            }
            WM_CHAR => {
                on_char(h, hwnd, wparam.0 as u32);
                LRESULT(0)
            }
            WM_CONTEXTMENU => {
                crate::crash::guard((), || context_menu(h, hwnd, lparam));
                LRESULT(0)
            }
            WM_CLOSE => {
                if h.may_close(hwnd) {
                    viewer::remember_placement(hwnd);
                    let was_active = GetForegroundWindow() == hwnd;
                    let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
                    let _ = DestroyWindow(hwnd);
                    if was_active && !owner.is_invalid() {
                        let _ = SetForegroundWindow(owner);
                    }
                }
                LRESULT(0)
            }
            WM_NCDESTROY => {
                let done = h.on_close.borrow_mut().take();
                let font = h.font.get();
                if !font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(font.0));
                }
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(h as *const HexEdit as *mut HexEdit));
                if let Some(done) = done {
                    done();
                }
                DefWindowProcW(hwnd, m, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, m, wparam, lparam),
        }
    }
}

fn on_vscroll(h: &HexEdit, hwnd: HWND, code: u32) {
    let page = h.page_rows(hwnd);
    let top = h.top.get();
    let total = h.rows.borrow().len();
    let new = match SCROLLBAR_COMMAND(code as i32) {
        SB_LINEUP => top.saturating_sub(1),
        SB_LINEDOWN => top + 1,
        SB_PAGEUP => top.saturating_sub(page),
        SB_PAGEDOWN => top + page,
        SB_TOP => 0,
        SB_BOTTOM => total,
        SB_THUMBTRACK | SB_THUMBPOSITION => {
            let mut si = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as u32,
                fMask: SIF_TRACKPOS,
                ..Default::default()
            };
            // SAFETY: valid HWND and SCROLLINFO.
            let pos = unsafe {
                let _ = GetScrollInfo(hwnd, SB_VERT, &mut si);
                si.nTrackPos
            };
            if total <= SCROLL_MAX as usize {
                pos.max(0) as usize
            } else {
                (f64::from(pos) / f64::from(SCROLL_MAX) * total as f64) as usize
            }
        }
        _ => return,
    };
    h.scroll_to(hwnd, new);
}

/// Its commands with keys: name, default keys, label (for Options, Hotkeys).
const COMMANDS: [(&str, &str, &str); 12] = [
    ("hx_Save", "Ctrl+S", "Save"),
    ("hx_SaveAs", "Ctrl+Shift+S", "Save As"),
    ("hx_Undo", "Ctrl+Z", "Undo"),
    ("hx_Redo", "Ctrl+Y", "Redo"),
    ("hx_GoTo", "Ctrl+G", "Go to Address"),
    ("hx_Find", "Ctrl+F", "Find"),
    ("hx_FindNext", "F3", "Find Next"),
    ("hx_FindPrev", "Shift+F3", "Find Previous"),
    ("hx_CopyHex", "Ctrl+C", "Copy as Hex"),
    ("hx_CopyText", "Ctrl+Shift+C", "Copy as Text"),
    ("hx_Paste", "Ctrl+V", "Paste Over"),
    ("hx_SelectAll", "Ctrl+A", "Select All"),
];

pub(crate) fn key_defs() -> Vec<(&'static str, &'static str, &'static str)> {
    COMMANDS.to_vec()
}

/// The command of the keys (as Options has them), if any.
fn command_of(vk: u16, ctrl: bool, shift: bool) -> Option<&'static str> {
    let chord = sc_core::hotkeys::Chord {
        ctrl,
        alt: false,
        shift,
        vk,
    };
    match crate::commands::hex_find(chord) {
        sc_core::hotkeys::Found::Command(name) => Some(name),
        _ => None,
    }
}

fn run_command(h: &HexEdit, hwnd: HWND, name: &str) {
    match name {
        "hx_Save" => {
            h.save(hwnd);
        }
        "hx_SaveAs" => h.save_as(hwnd),
        "hx_Undo" => h.undo_one(hwnd),
        "hx_Redo" => h.redo_one(hwnd),
        "hx_GoTo" => h.goto_prompt(hwnd),
        "hx_Find" => h.find_prompt(hwnd),
        "hx_FindNext" => h.find(hwnd, true),
        "hx_FindPrev" => h.find(hwnd, false),
        "hx_CopyHex" => h.copy(hwnd, false),
        "hx_CopyText" => h.copy(hwnd, true),
        "hx_Paste" => h.paste(hwnd),
        "hx_SelectAll" => {
            let (lo, hi) = (h.mem.borrow().min_addr(), h.mem.borrow().end_addr());
            if let (Some(lo), Some(hi)) = (lo, hi) {
                h.anchor.set(Some(lo));
                h.cursor.set(hi - 1);
                invalidate(hwnd);
            }
        }
        _ => {}
    }
}

fn on_key(h: &HexEdit, hwnd: HWND, vk: u16) -> bool {
    let (ctrl, shift, alt) = (key_down(VK_CONTROL), key_down(VK_SHIFT), key_down(VK_MENU));
    let page = h.page_rows(hwnd) as u64 * BYTES;
    if alt {
        return false;
    }
    // F3 has always closed the viewer.
    let closes = vk == VK_F3.0 && h.read_only && !ctrl;
    if !closes && let Some(name) = command_of(vk, ctrl, shift) {
        run_command(h, hwnd, name);
        return true;
    }
    match vk {
        _ if vk == VK_ESCAPE.0 => {
            // SAFETY: valid HWND.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        _ if vk == VK_F3.0 && h.read_only && !ctrl => {
            // SAFETY: valid HWND.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        _ if vk == VK_LEFT.0 => h.go(hwnd, h.step(false, 1), shift),
        _ if vk == VK_RIGHT.0 => h.go(hwnd, h.step(true, 1), shift),
        _ if vk == VK_UP.0 => h.go(hwnd, h.step(false, BYTES), shift),
        _ if vk == VK_DOWN.0 => h.go(hwnd, h.step(true, BYTES), shift),
        _ if vk == VK_PRIOR.0 => h.go(hwnd, h.step(false, page), shift),
        _ if vk == VK_NEXT.0 => h.go(hwnd, h.step(true, page), shift),
        _ if vk == VK_HOME.0 => {
            let to = if ctrl {
                h.mem.borrow().min_addr()
            } else {
                h.at_or_after(h.cursor.get() & !(BYTES - 1))
            };
            h.go(hwnd, to, shift);
        }
        _ if vk == VK_END.0 => {
            let to = if ctrl {
                h.mem.borrow().end_addr().map(|e| e - 1)
            } else {
                h.at_or_before((h.cursor.get() & !(BYTES - 1)) + BYTES - 1)
            };
            h.go(hwnd, to, shift);
        }
        _ if vk == VK_TAB.0 => {
            h.pane.set(if h.pane.get() == Pane::Hex {
                Pane::Text
            } else {
                Pane::Hex
            });
            h.nibble.set(0);
            invalidate(hwnd);
        }
        _ => return false,
    }
    true
}

fn on_char(h: &HexEdit, hwnd: HWND, ch: u32) {
    if h.read_only || ch < 0x20 || ch == 0x7F || key_down(VK_CONTROL) {
        return;
    }
    match h.pane.get() {
        Pane::Hex => {
            if let Some(d) = char::from_u32(ch).and_then(|c| c.to_digit(16)) {
                h.type_digit(hwnd, d as u8);
            }
        }
        Pane::Text => {
            if ch < 0x100 {
                h.type_char(hwnd, ch as u8);
            }
        }
    }
}

fn context_menu(h: &HexEdit, hwnd: HWND, lparam: LPARAM) {
    const COPY: usize = 1;
    const COPY_TEXT: usize = 2;
    const PASTE: usize = 3;
    const FILL: usize = 4;
    const GOTO: usize = 5;
    const FIND: usize = 6;
    const NEXT: usize = 7;
    const UNDO: usize = 8;
    const REDO: usize = 9;
    const ALL: usize = 10;
    const SAVE: usize = 11;
    const SAVE_AS: usize = 12;
    let at = if lparam.0 == -1 {
        let mut p = POINT { x: 40, y: 40 };
        // SAFETY: valid HWND and in/out pointer.
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut p);
        }
        p
    } else {
        POINT {
            x: i32::from(lparam.0 as i16),
            y: i32::from((lparam.0 >> 16) as i16),
        }
    };
    let can_edit = !h.read_only;
    // SAFETY: the menu made here is destroyed before returning; texts live over the calls.
    let picked = unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let add = |id: usize, text: &str, enabled: bool| {
            let w = wide(text);
            let flags = if enabled {
                MF_STRING
            } else {
                MF_STRING | MF_GRAYED
            };
            let _ = AppendMenuW(menu, flags, id, PCWSTR(w.as_ptr()));
        };
        let sep = || {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        };
        add(
            UNDO,
            "Undo\tCtrl+Z",
            can_edit && !h.undo.borrow().is_empty(),
        );
        add(
            REDO,
            "Redo\tCtrl+Y",
            can_edit && !h.redo.borrow().is_empty(),
        );
        sep();
        add(COPY, "Copy as hex\tCtrl+C", true);
        add(COPY_TEXT, "Copy as text\tCtrl+Shift+C", true);
        add(PASTE, "Paste over\tCtrl+V", can_edit);
        add(FILL, "Fill selection with a byte...", can_edit);
        add(ALL, "Select all\tCtrl+A", true);
        sep();
        add(GOTO, "Go to address...\tCtrl+G", true);
        add(FIND, "Find...\tCtrl+F", true);
        add(NEXT, "Find next\tF3", true);
        sep();
        add(SAVE, "Save\tCtrl+S", can_edit && h.dirty());
        add(SAVE_AS, "Save as (.bin, .hex, .mot)...\tCtrl+Shift+S", true);
        let r = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            at.x,
            at.y,
            None,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        r.0 as usize
    };
    match picked {
        COPY => h.copy(hwnd, false),
        COPY_TEXT => h.copy(hwnd, true),
        PASTE => h.paste(hwnd),
        FILL => h.fill_selection(hwnd),
        GOTO => h.goto_prompt(hwnd),
        FIND => h.find_prompt(hwnd),
        NEXT => h.find(hwnd, true),
        UNDO => h.undo_one(hwnd),
        REDO => h.redo_one(hwnd),
        ALL => {
            on_key_select_all(h, hwnd);
        }
        SAVE => {
            h.save(hwnd);
        }
        SAVE_AS => h.save_as(hwnd),
        _ => {}
    }
}

fn on_key_select_all(h: &HexEdit, hwnd: HWND) {
    let (lo, hi) = (h.mem.borrow().min_addr(), h.mem.borrow().end_addr());
    if let (Some(lo), Some(hi)) = (lo, hi) {
        h.anchor.set(Some(lo));
        h.cursor.set(hi - 1);
        invalidate(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem(parts: &[(u64, &[u8])]) -> Memory {
        let mut m = Memory::new();
        for (a, d) in parts {
            m.write(*a, d);
        }
        m
    }

    #[test]
    fn rows_cover_the_parts_and_name_the_gaps() {
        let m = mem(&[(0x10, &[1; 20]), (0x100, &[2; 4])]);
        let rows = build_rows(&m);
        // 0x10 and 0x20 hold the first part (0x10..0x24), then the gap, then 0x100.
        assert_eq!(rows, vec![0x10, 0x20, 0x30 | GAP, 0x100], "{rows:X?}");
        assert_eq!(row_of(&rows, 0x23), 1);
        assert_eq!(row_of(&rows, 0x101), 3);
        // Parts in the same row make one row.
        let m = mem(&[(0x10, &[1; 3]), (0x18, &[2; 3])]);
        assert_eq!(build_rows(&m), vec![0x10]);
        assert!(build_rows(&Memory::new()).is_empty());
    }

    #[test]
    fn addresses_have_the_digits_they_need() {
        assert_eq!(addr_digits(0x100), 4);
        assert_eq!(addr_digits(0x1_0000), 6);
        assert_eq!(addr_digits(0x0807_F000), 8);
        assert_eq!(addr_digits(0x1_0000_0000), 10);
    }

    #[test]
    fn typed_text_means_bytes_text_or_an_address() {
        assert_eq!(pattern_of("DE AD be ef"), [0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!(pattern_of("0xDEAD"), [0xDE, 0xAD]);
        assert_eq!(pattern_of("\"Boot\""), b"Boot");
        assert_eq!(pattern_of("hello"), b"hello");
        assert_eq!(pattern_of("abc"), b"abc", "an odd count is no bytes");
        assert_eq!(parse_address("08000100", 0), Some(0x0800_0100));
        assert_eq!(parse_address("0x10", 0), Some(0x10));
        assert_eq!(parse_address("+20", 0x100), Some(0x120));
        assert_eq!(parse_address("xyz", 0), None);
    }

    #[test]
    fn a_refused_file_keeps_the_close_handler() {
        let dir = std::env::temp_dir().join(format!("sc_hexedit_bad_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("broken.hex");
        std::fs::write(
            &file,
            ":10010000214601360121470136007EFE09D2190100\r\n:00000001FF\r\n",
        )
        .unwrap();
        let path = WPath::parse(&file.to_string_lossy()).unwrap();
        let theme = Theme::new(true, 96);
        let mut kept: Option<Box<dyn FnOnce()>> = Some(Box::new(|| {}));
        // SAFETY: plain window creation on the test thread.
        let owner = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR::null(),
                WS_OVERLAPPED,
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let r = create(owner, &path, Mode::Edit, &theme, &mut kept);
        assert!(r.is_err(), "the file does not parse");
        assert!(kept.is_some(), "a refused file must not eat on_close");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_hex_window_opens_edits_and_saves_a_dump() {
        let hex = ":10010000214601360121470136007EFE09D2190140\r\n:00000001FF\r\n";
        let dir = std::env::temp_dir().join(format!("sc_hexedit_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.hex");
        std::fs::write(&file, hex).unwrap();
        let path = WPath::parse(&file.to_string_lossy()).unwrap();
        let theme = Theme::new(true, 96);
        // SAFETY: plain window creation on the test thread.
        let owner = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR::null(),
                WS_OVERLAPPED,
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let (hwnd, _) = create(owner, &path, Mode::Edit, &theme, &mut None).unwrap();
        let h = state(hwnd).unwrap();
        assert_eq!(h.format.get(), Format::IntelHex);
        assert_eq!(h.cursor.get(), 0x100);
        assert_eq!(h.mem.borrow().len(), 16);
        assert!(!h.dirty());
        // Two digits change one byte, and the cursor moves on.
        h.type_digit(hwnd, 0xA);
        h.type_digit(hwnd, 0xB);
        assert_eq!(h.mem.borrow().get(0x100), Some(0xAB));
        assert_eq!(h.cursor.get(), 0x101);
        assert!(h.dirty());
        assert_eq!(h.patched.borrow().len(), 1);
        assert_eq!(h.undo.borrow().len(), 1, "the two digits are one change");
        // A character in the text pane.
        h.pane.set(Pane::Text);
        h.type_char(hwnd, b'Z');
        assert_eq!(h.mem.borrow().get(0x101), Some(b'Z'));
        h.undo_one(hwnd);
        h.undo_one(hwnd);
        assert!(!h.dirty());
        assert!(h.patched.borrow().is_empty());
        assert_eq!(h.mem.borrow().get(0x100), Some(0x21));
        h.redo_one(hwnd);
        assert_eq!(h.mem.borrow().get(0x100), Some(0xAB));
        // Moves skip what the image does not have.
        h.go(hwnd, Some(0x10F), false);
        assert_eq!(h.step(true, 1), None);
        assert_eq!(h.step(false, 1), Some(0x10E));
        // Find, with the match selected.
        *h.search.borrow_mut() = vec![0x01, 0x36];
        h.go(hwnd, Some(0x100), false);
        h.find(hwnd, true);
        assert_eq!(h.cursor.get(), 0x102);
        assert_eq!(h.selection(), Some((0x102, 0x103)));
        // Save writes the same format back.
        assert!(h.save(hwnd));
        let back = std::fs::read_to_string(&file).unwrap();
        assert!(back.starts_with(":10010000AB"), "{back}");
        assert_eq!(
            firmware::parse_ihex(back.as_bytes()).unwrap().get(0x100),
            Some(0xAB)
        );
        assert!(!h.dirty());
        // SAFETY: valid HWNDs.
        unsafe {
            DestroyWindow(hwnd).unwrap();
            let _ = DestroyWindow(owner);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_text_file_that_is_not_a_dump_is_refused() {
        let dir = std::env::temp_dir().join(format!("sc_hexedit_t_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("bad.hex");
        std::fs::write(&file, ":10010000214601360121470136007EFE09D2190141\r\n").unwrap();
        let path = WPath::parse(&file.to_string_lossy()).unwrap();
        let theme = Theme::new(true, 96);
        assert!(matches!(
            create(HWND::default(), &path, Mode::View, &theme, &mut None),
            Err(Refusal::Unsuitable)
        ));
        assert!(is_dump(&path));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
