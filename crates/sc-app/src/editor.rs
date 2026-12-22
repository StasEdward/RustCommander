//! The built-in editor (F4) and text viewer (F3): one window on the Scintilla control, with
//! the colors of the language of the file.
//!
//! The whole file is held in the control, so it is for files up to `EDIT_LIMIT`: larger
//! files and binary ones are refused (`Refusal`) and the callers use what they used before
//! (the memory-mapped viewer, hex mode, an external editor). The file is read as UTF-8,
//! UTF-16 or the ANSI code page, and saved back in the encoding it had.
//!
//! Keys, besides those of the control (arrows, Ctrl+Z/Y/X/C/V/A, the wheel and Ctrl+wheel
//! to zoom): Ctrl+S saves, Ctrl+F finds (the last text is offered again, so Enter finds the
//! next), F3 and Shift+F3 find the next and the previous (in the viewer F3 closes, as it
//! always did), Ctrl+H replaces, Ctrl+G goes to a line, Alt+Z wraps lines, Esc closes.

mod commands;
mod find;

use find::FindOptions;
pub use find::is_dialog_message;

use crate::darkmode::DarkMode;
use crate::dialog::{self, DialogColors};
use crate::theme::Theme;
use crate::util::{app_icons, scale, wide};
use crate::viewer::{self, Encoding, detect_encoding};
use crate::window;
use sc_core::path::WPath;
use sc_scintilla::syntax::{self, Language};
use sc_scintilla::{Appearance, msg, notify, send};
use std::cell::{Cell, RefCell};
use std::sync::Once;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Globalization::{
    GetLocaleInfoW, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar, WideCharToMultiByte,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE,
    DT_VCENTER, DeleteObject, DrawTextW, EndPaint, FillRect, HGDIOBJ, InvalidateRect, PAINTSTRUCT,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{EM_SETSEL, NMHDR, SetWindowTheme};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("RustCommander.Editor");
/// Largest file the editor takes; larger ones are for the memory-mapped viewer.
pub const EDIT_LIMIT: u64 = 32 << 20;
const STATUS_HEIGHT: i32 = 22;
const ID_SCI: usize = 1;
const SUBCLASS_ID: usize = 1;

/// Why the editor did not take a file; the caller falls back to what it had before.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A binary file or one that is too large: not for a text editor.
    Unsuitable,
    /// The file could not be read.
    Failed(String),
}

/// The file's text as the control holds it, and what is needed to write it back.
#[derive(Debug, PartialEq, Eq)]
struct Text {
    utf8: Vec<u8>,
    encoding: Encoding,
    /// The file begins with a byte order mark (UTF-8) or is UTF-16 with one.
    bom: bool,
}

/// The ANSI code page of the system (1251, 1252, ...). The one of this process is always
/// UTF-8: the manifest asks for that (`activeCodePage`), which is no help for the old text
/// files that this is for.
fn ansi_code_page() -> u32 {
    static PAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *PAGE.get_or_init(|| {
        const LOCALE_SYSTEM_DEFAULT: u32 = 0x0800;
        const LOCALE_IDEFAULTANSICODEPAGE: u32 = 0x1004;
        let mut buf = [0u16; 16];
        // SAFETY: a buffer that lives over the call.
        let n = unsafe {
            GetLocaleInfoW(
                LOCALE_SYSTEM_DEFAULT,
                LOCALE_IDEFAULTANSICODEPAGE,
                Some(&mut buf),
            )
        };
        let text = String::from_utf16_lossy(&buf[..(n.max(1) as usize - 1).min(buf.len())]);
        text.trim().parse().ok().filter(|p| *p > 0).unwrap_or(1252)
    })
}

/// The bytes of a file as text. None: they are binary.
fn decode(bytes: &[u8]) -> Option<Text> {
    let (encoding, start) = detect_encoding(bytes);
    let body = &bytes[start..];
    if encoding == Encoding::Ansi && bytes.iter().take(8192).any(|&b| b == 0) {
        return None;
    }
    let utf8 = match encoding {
        Encoding::Utf8 => body.to_vec(),
        Encoding::Utf16 => {
            let units: Vec<u16> = body
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            String::from_utf16_lossy(&units).into_bytes()
        }
        Encoding::Ansi => {
            if body.is_empty() {
                Vec::new()
            } else {
                // SAFETY: plain conversions of slices that live over the calls.
                let wide = unsafe {
                    let n = MultiByteToWideChar(
                        ansi_code_page(),
                        MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
                        body,
                        None,
                    );
                    let mut out = vec![0u16; n.max(0) as usize];
                    MultiByteToWideChar(
                        ansi_code_page(),
                        MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
                        body,
                        Some(&mut out),
                    );
                    out
                };
                String::from_utf16_lossy(&wide).into_bytes()
            }
        }
    };
    Some(Text {
        utf8,
        encoding,
        bom: start > 0,
    })
}

/// `text` (UTF-8) as the bytes of a file in `encoding`. The second value is true when
/// the encoding cannot hold some of the characters (they are written as `?`).
fn encode(text: &[u8], encoding: Encoding, bom: bool) -> (Vec<u8>, bool) {
    match encoding {
        Encoding::Utf8 => {
            let mut out = Vec::with_capacity(text.len() + 3);
            if bom {
                out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            }
            out.extend_from_slice(text);
            (out, false)
        }
        Encoding::Utf16 => {
            let mut out = vec![0xFF, 0xFE];
            for unit in String::from_utf8_lossy(text).encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            (out, false)
        }
        Encoding::Ansi => {
            let units: Vec<u16> = String::from_utf8_lossy(text).encode_utf16().collect();
            if units.is_empty() {
                return (Vec::new(), false);
            }
            let mut lossy = windows::core::BOOL(0);
            // SAFETY: plain conversions of slices that live over the calls.
            let out = unsafe {
                let n = WideCharToMultiByte(
                    ansi_code_page(),
                    0,
                    &units,
                    None,
                    windows::core::PCSTR::null(),
                    None,
                );
                let mut out = vec![0u8; n.max(0) as usize];
                WideCharToMultiByte(
                    ansi_code_page(),
                    0,
                    &units,
                    Some(&mut out),
                    windows::core::PCSTR::null(),
                    // UTF-8 as the code page cannot say it (and holds every character).
                    (ansi_code_page() != 65001).then_some(&mut lossy),
                );
                out
            };
            (out, lossy.as_bool())
        }
    }
}

/// Tab key and indent make tabs when the file is indented with them, or its language wants
/// them (Makefile, Go); spaces otherwise.
fn indents_with_tabs(text: &[u8], language: Option<&Language>) -> bool {
    if language.is_some_and(|l| l.lexer == "makefile" || l.name == "Go") {
        return true;
    }
    let mut tabs = 0usize;
    let mut spaces = 0usize;
    for line in text.split(|b| *b == b'\n').take(2000) {
        match line.first() {
            Some(b'\t') => tabs += 1,
            Some(b' ') if line.starts_with(b"  ") => spaces += 1,
            _ => {}
        }
    }
    tabs > spaces
}

/// The line ending the text mostly has, by its first line break.
fn eol_of(text: &[u8]) -> u32 {
    match text.iter().position(|&b| b == b'\n' || b == b'\r') {
        Some(i) if text[i] == b'\r' && text.get(i + 1) == Some(&b'\n') => msg::SC_EOL_CRLF,
        Some(i) if text[i] == b'\r' => msg::SC_EOL_CR,
        Some(_) => msg::SC_EOL_LF,
        None => msg::SC_EOL_CRLF,
    }
}

/// The head of what the control sends with its notifications (SCNotification).
#[repr(C)]
struct SciNotification {
    header: NMHDR,
    /// Where it happened; for SCN_STYLENEEDED how far the text is to be styled.
    position: isize,
    /// The character that was typed (SCN_CHARADDED).
    ch: i32,
}

struct Editor {
    sci: Cell<HWND>,
    path: WPath,
    read_only: bool,
    encoding: Cell<Encoding>,
    bom: Cell<bool>,
    /// `text_hash` of the text as the file has it.
    origin: Cell<u64>,
    language: Option<&'static Language>,
    look: Appearance,
    status_bg: COLORREF,
    status_text: COLORREF,
    status_dim: COLORREF,
    dark: DarkMode,
    dialog: DialogColors,
    /// The text to find again.
    search: RefCell<String>,
    /// What the replace puts in its place.
    replace: RefCell<String>,
    opts: Cell<FindOptions>,
    /// The find dialog, when it is open.
    find_dlg: Cell<HWND>,
    /// What the status line says besides the position, until the next key.
    note: RefCell<String>,
    eol: Cell<u32>,
    wrap: Cell<bool>,
    on_close: RefCell<Option<Box<dyn FnOnce()>>>,
}

fn colorref(c: COLORREF) -> u32 {
    c.0
}

/// A color moved a little toward `to`: the line of the caret, as the editors do it.
fn nudge(from: COLORREF, to: COLORREF, percent: u32) -> u32 {
    let mix = |a: u32, b: u32| (a * (100 - percent) + b * percent) / 100;
    let (f, t) = (from.0, to.0);
    let channel = |shift: u32| mix((f >> shift) & 0xFF, (t >> shift) & 0xFF) << shift;
    channel(0) | channel(8) | channel(16)
}

impl Editor {
    fn hwnd_of(&self, sci: HWND) -> HWND {
        // SAFETY: valid HWND.
        unsafe { GetParent(sci) }.unwrap_or_default()
    }

    fn send(&self, m: u32, w: usize, l: isize) -> isize {
        send(self.sci.get(), m, w, l)
    }

    fn window(&self) -> HWND {
        self.hwnd_of(self.sci.get())
    }

    fn position(&self) -> isize {
        self.send(msg::SCI_GETCURRENTPOS, 0, 0)
    }

    /// A hash of the text in the control: what the file holds, once it is loaded or saved.
    fn text_hash(&self) -> u64 {
        /// Not in the generated list of the messages.
        const SCI_GETCHARACTERPOINTER: u32 = 2520;
        use std::hash::{Hash, Hasher};
        let len = self.length().max(0) as usize;
        let ptr = self.send(SCI_GETCHARACTERPOINTER, 0, 0) as *const u8;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        if !ptr.is_null() {
            // SAFETY: the control keeps `len` bytes at the pointer until it is changed,
            // which does not happen while this runs (the UI thread is here).
            unsafe { std::slice::from_raw_parts(ptr, len) }.hash(&mut h);
        }
        h.finish()
    }

    /// The text differs from the file. The control's own flag is the first word, but it
    /// may stay set when the text was put back as it was, so the text is compared too.
    fn changed(&self) -> bool {
        !self.read_only
            && self.send(msg::SCI_GETMODIFY, 0, 0) != 0
            && self.text_hash() != self.origin.get()
    }

    fn length(&self) -> isize {
        self.send(msg::SCI_GETLENGTH, 0, 0)
    }

    fn set_note(&self, text: &str) {
        *self.note.borrow_mut() = text.to_string();
        self.redraw_status();
    }

    fn redraw_status(&self) {
        let hwnd = self.window();
        let mut rc = RECT::default();
        // SAFETY: valid HWND and out pointer.
        unsafe {
            if GetClientRect(hwnd, &mut rc).is_ok() {
                let h = scale(STATUS_HEIGHT, GetDpiForWindow(hwnd));
                rc.top = rc.bottom - h;
                let _ = InvalidateRect(Some(hwnd), Some(&rc), false);
            }
        }
    }

    fn title(&self) -> String {
        let name = self.path.parent().map_or_else(
            || self.path.to_string(),
            |(dir, leaf)| format!("{} - {dir}", String::from_utf16_lossy(&leaf)),
        );
        let mark = if self.changed() { "* " } else { "" };
        let what = if self.read_only { "Viewer" } else { "Editor" };
        format!("{mark}{name} - {what}")
    }

    fn update_title(&self) {
        let title = wide(&self.title());
        // SAFETY: valid HWND, NUL-terminated title.
        unsafe {
            let _ = SetWindowTextW(self.window(), PCWSTR(title.as_ptr()));
        }
    }

    /// The text of the left of the status line.
    fn status_text_left(&self) -> String {
        let pos = self.position();
        let line = self.send(msg::SCI_LINEFROMPOSITION, pos as usize, 0) + 1;
        let col = self.send(msg::SCI_GETCOLUMN, pos as usize, 0) + 1;
        let lines = self.send(msg::SCI_GETLINECOUNT, 0, 0);
        let eol = match self.eol.get() {
            msg::SC_EOL_CRLF => "CRLF",
            msg::SC_EOL_CR => "CR",
            _ => "LF",
        };
        let language = self.language.map_or("Plain text", |l| l.name);
        let mut text = format!("Ln {line}, Col {col}");
        let (a, b) = (
            self.send(msg::SCI_GETSELECTIONSTART, 0, 0),
            self.send(msg::SCI_GETSELECTIONEND, 0, 0),
        );
        if a != b {
            let chars = self.send(msg::SCI_COUNTCHARACTERS, a as usize, b);
            let first = self.send(msg::SCI_LINEFROMPOSITION, a as usize, 0);
            let last = self.send(msg::SCI_LINEFROMPOSITION, b as usize, 0);
            text.push_str(&format!("   Sel {chars}"));
            if last > first {
                text.push_str(&format!(" ({} lines)", last - first + 1));
            }
        }
        text.push_str(&format!(
            "   {lines} lines   {}   {eol}   {language}",
            self.encoding.get().name()
        ));
        if self.read_only {
            text.push_str("   read only");
        }
        let note = self.note.borrow();
        if !note.is_empty() {
            text.push_str("   ");
            text.push_str(&note);
        }
        text
    }

    /// The line of keys under the text, from the keys the user has.
    fn hints(&self) -> String {
        let key = |name: &str| {
            let keys = crate::commands::editor_keys_text(name);
            keys.split(", ").next().unwrap_or_default().to_string()
        };
        let mut parts: Vec<String> = Vec::new();
        let mut add = |name: &str, what: &str| {
            let k = key(name);
            if !k.is_empty() {
                parts.push(format!("{k} {what}"));
            }
        };
        if self.read_only {
            add("ed_Find", "find");
            add("ed_GoTo", "line");
            add("ed_Wrap", "wrap");
            parts.push("Right click: menu".into());
            parts.push("Esc/F3 close".into());
        } else {
            add("ed_Save", "save");
            add("ed_Find", "find");
            add("ed_Replace", "replace");
            add("ed_FindNext", "next");
            add("ed_GoTo", "line");
            parts.push("Right click: menu".into());
        }
        parts.join("   ")
    }

    // ----- the control -------------------------------------------------------------------

    fn setup(&self, text: &Text) {
        use msg::*;
        let s = |m: u32, w: usize, l: isize| {
            self.send(m, w, l);
        };
        s(SCI_SETCODEPAGE, SC_CP_UTF8 as usize, 0);
        s(SCI_SETTABWIDTH, 4, 0);
        s(
            SCI_SETUSETABS,
            usize::from(indents_with_tabs(&text.utf8, self.language)),
            0,
        );
        s(SCI_SETEOLMODE, eol_of(&text.utf8) as usize, 0);
        s(SCI_SETMULTIPLESELECTION, 1, 0);
        s(SCI_SETADDITIONALSELECTIONTYPING, 1, 0);
        s(SCI_SETSCROLLWIDTH, 1, 0);
        s(SCI_SETSCROLLWIDTHTRACKING, 1, 0);
        s(SCI_SETMARGINTYPEN, 0, SC_MARGIN_NUMBER as isize);
        sc_scintilla::apply(self.sci.get(), self.language, &self.look);
        self.setup_editing();
        self.fit_margin();
        s(SCI_ADDTEXT, text.utf8.len(), text.utf8.as_ptr() as isize);
        // Colored now, not at the first paint: nothing plain flashes, and a lexer which has
        // nothing to do until the text is there gets it.
        s(SCI_COLOURISE, 0, -1);
        s(SCI_EMPTYUNDOBUFFER, 0, 0);
        s(SCI_SETSAVEPOINT, 0, 0);
        self.origin.set(self.text_hash());
        s(SCI_GOTOPOS, 0, 0);
        s(SCI_SETREADONLY, usize::from(self.read_only), 0);
        self.eol.set(eol_of(&text.utf8));
    }

    /// What an editor has besides the colors: guides, brackets, marks of the spaces, our menu.
    fn setup_editing(&self) {
        use msg::*;
        let s = |m: u32, w: usize, l: isize| {
            self.send(m, w, l);
        };
        let look = &self.look;
        // The menu of the right button is ours (the control's has no search or view).
        s(SCI_USEPOPUP, 0, 0);
        s(SCI_SETTABINDENTS, 1, 0);
        s(SCI_SETBACKSPACEUNINDENTS, 1, 0);
        s(SCI_SETINDENTATIONGUIDES, SC_IV_LOOKBOTH as usize, 0);
        // The marks of spaces, tabs and line ends (shown on request): quiet, as the numbers.
        s(
            SCI_SETELEMENTCOLOUR,
            70,
            (look.margin_fore | 0xFF00_0000) as isize,
        );
        // A bracket and its pair; a bracket without one.
        let (good, bad) = (
            nudge(COLORREF(look.back), COLORREF(look.fore), 30),
            0x0000_00C8,
        );
        for (style, back, fore) in [
            (STYLE_BRACELIGHT, good, look.fore),
            (
                STYLE_BRACEBAD,
                nudge(COLORREF(look.back), COLORREF(bad), 45),
                look.fore,
            ),
        ] {
            s(SCI_STYLESETFORE, style as usize, fore as isize);
            s(SCI_STYLESETBACK, style as usize, back as isize);
            s(SCI_STYLESETBOLD, style as usize, 1);
        }
    }

    /// The bracket at the caret and its pair, marked.
    fn mark_brackets(&self) {
        if self.is_log() {
            return;
        }
        let pos = self.position();
        let is_bracket = |p: isize| {
            p >= 0
                && matches!(
                    self.send(msg::SCI_GETCHARAT, p as usize, 0) as u8,
                    b'(' | b')' | b'[' | b']' | b'{' | b'}'
                )
        };
        let at = [pos, pos - 1].into_iter().find(|p| is_bracket(*p));
        match at {
            Some(p) => {
                let pair = self.send(msg::SCI_BRACEMATCH, p as usize, 0);
                if pair >= 0 {
                    self.send(msg::SCI_BRACEHIGHLIGHT, p as usize, pair);
                } else {
                    self.send(msg::SCI_BRACEBADLIGHT, p as usize, 0);
                }
            }
            None => {
                self.send(msg::SCI_BRACEHIGHLIGHT, usize::MAX, -1);
            }
        }
    }

    /// After Enter the new line starts where the one before it did.
    fn keep_indent(&self) {
        let line = self.send(msg::SCI_LINEFROMPOSITION, self.position() as usize, 0);
        if line == 0 {
            return;
        }
        let indent = self.send(msg::SCI_GETLINEINDENTATION, (line - 1) as usize, 0);
        if indent > 0 {
            self.send(msg::SCI_SETLINEINDENTATION, line as usize, indent);
            let at = self.send(msg::SCI_GETLINEINDENTPOSITION, line as usize, 0);
            self.send(msg::SCI_GOTOPOS, at as usize, 0);
        }
    }

    fn is_log(&self) -> bool {
        self.language.is_some_and(|l| l.lexer == "log")
    }

    /// The control asks for the colors of the text up to `end` (a log is colored here, by
    /// our own rules, not by a lexer).
    fn style_log(&self, end: isize) {
        let from = self.send(msg::SCI_GETENDSTYLED, 0, 0);
        let first = self.send(msg::SCI_LINEFROMPOSITION, from as usize, 0);
        let last = self.send(msg::SCI_LINEFROMPOSITION, end.max(0) as usize, 0);
        let start = self.send(msg::SCI_POSITIONFROMLINE, first as usize, 0);
        self.send(msg::SCI_STARTSTYLING, start as usize, 0);
        let mut styles = Vec::new();
        for line in first..=last {
            let len = self.send(msg::SCI_LINELENGTH, line as usize, 0).max(0) as usize;
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u8; len + 1];
            self.send(msg::SCI_GETLINE, line as usize, buf.as_mut_ptr() as isize);
            buf.truncate(len);
            sc_scintilla::log::style_line(&buf, &mut styles);
            let mut i = 0;
            while i < styles.len() {
                let style = styles[i];
                let run = styles[i..].iter().take_while(|s| **s == style).count();
                self.send(msg::SCI_SETSTYLING, run, isize::from(style));
                i += run;
            }
        }
    }

    /// The margin as wide as the numbers of the lines need.
    fn fit_margin(&self) {
        let lines = self.send(msg::SCI_GETLINECOUNT, 0, 0).max(1);
        let digits = lines.to_string().len().max(3);
        let sample = format!("_{}\0", "9".repeat(digits));
        let width = self.send(
            msg::SCI_TEXTWIDTH,
            msg::STYLE_LINENUMBER as usize,
            sample.as_ptr() as isize,
        );
        self.send(msg::SCI_SETMARGINWIDTHN, 0, width);
    }

    fn selected_text(&self) -> String {
        let (a, b) = (
            self.send(msg::SCI_GETSELECTIONSTART, 0, 0),
            self.send(msg::SCI_GETSELECTIONEND, 0, 0),
        );
        if a == b || b - a > 200 {
            return String::new();
        }
        let mut buf = vec![0u8; (b - a) as usize + 1];
        self.send(msg::SCI_GETSELTEXT, 0, buf.as_mut_ptr() as isize);
        buf.pop();
        String::from_utf8_lossy(&buf)
            .lines()
            .next()
            .unwrap_or_default()
            .to_string()
    }

    // ----- saving ------------------------------------------------------------------------

    /// Writes the text to the file. False when it did not succeed (the user was told).
    fn save(&self) -> bool {
        if self.read_only {
            return true;
        }
        let len = self.length() as usize;
        let mut buf = vec![0u8; len + 1];
        self.send(msg::SCI_GETTEXT, len + 1, buf.as_mut_ptr() as isize);
        buf.truncate(len);
        let (mut bytes, mut lossy) = encode(&buf, self.encoding.get(), self.bom.get());
        let mut note = "Saved".to_string();
        if lossy {
            // Some characters are not in the code page: UTF-8 keeps them all.
            (bytes, lossy) = encode(&buf, Encoding::Utf8, false);
            debug_assert!(!lossy);
            self.encoding.set(Encoding::Utf8);
            self.bom.set(false);
            note = "Saved as UTF-8: the ANSI code page has not all the characters".into();
        }
        match write_file(&self.path, &bytes) {
            Ok(()) => {
                self.send(msg::SCI_SETSAVEPOINT, 0, 0);
                self.origin.set(self.text_hash());
                self.update_title();
                self.set_note(&note);
                true
            }
            Err(e) => {
                self.set_note(&format!("Not saved: {e}"));
                let text = wide(&format!("Cannot save {}:\n{e}", self.path));
                // SAFETY: valid owner and NUL-terminated strings; the modal loop re-enters
                // the window procedure, and no borrow is held here.
                unsafe {
                    crate::util::message_box(
                        Some(self.window()),
                        PCWSTR(text.as_ptr()),
                        w!("Editor"),
                        MB_OK | MB_ICONWARNING,
                    );
                }
                false
            }
        }
    }

    /// The window is closing: asks about unsaved changes. True: close.
    fn may_close(&self) -> bool {
        if !self.changed() {
            return true;
        }
        let name = self
            .path
            .parent()
            .map(|(_, leaf)| String::from_utf16_lossy(&leaf))
            .unwrap_or_default();
        let text = wide(&format!("Save the changes to {name}?"));
        // SAFETY: as above.
        let answer = unsafe {
            crate::util::message_box(
                Some(self.window()),
                PCWSTR(text.as_ptr()),
                w!("Editor"),
                MB_YESNOCANCEL | MB_ICONQUESTION,
            )
        };
        match answer {
            IDYES => self.save(),
            IDNO => true,
            _ => false,
        }
    }

    // ----- find, replace, go to ----------------------------------------------------------

    fn ask(&self, title: &str, prompt: &str, initial: &str) -> Option<String> {
        let len = initial.encode_utf16().count();
        dialog::input(
            self.window(),
            &self.dark,
            self.dialog,
            title,
            prompt,
            initial,
            Some((0, len)),
        )
    }

    fn goto_prompt(&self) {
        let current = self.send(msg::SCI_LINEFROMPOSITION, self.position() as usize, 0) + 1;
        let lines = self.send(msg::SCI_GETLINECOUNT, 0, 0);
        let Some(text) = self.ask(
            "Go to line",
            &format!("Line (1-{lines}):"),
            &current.to_string(),
        ) else {
            return;
        };
        if let Ok(n) = text.trim().parse::<isize>() {
            let line = (n - 1).clamp(0, lines - 1);
            self.send(msg::SCI_GOTOLINE, line as usize, 0);
            self.send(msg::SCI_SCROLLCARET, 0, 0);
        }
    }

    fn toggle_wrap(&self) {
        let on = !self.wrap.get();
        self.wrap.set(on);
        let mode = if on {
            msg::SC_WRAP_WORD
        } else {
            msg::SC_WRAP_NONE
        };
        self.send(msg::SCI_SETWRAPMODE, mode as usize, 0);
    }

    /// A key pressed in the control. True: handled here.
    fn on_key(&self, vk: u16) -> bool {
        let down = |k: VIRTUAL_KEY| {
            // SAFETY: no preconditions.
            unsafe { GetKeyState(i32::from(k.0)) < 0 }
        };
        let (ctrl, shift, alt) = (down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU));
        if vk == VK_ESCAPE.0 && !ctrl && !alt && !shift {
            self.close();
            return true;
        }
        // F3 has always closed the viewer.
        if vk == VK_F3.0 && self.read_only && !ctrl && !alt {
            self.close();
            return true;
        }
        match commands::command_for(vk, ctrl, shift, alt) {
            Some(c) => {
                self.run(c);
                true
            }
            None => false,
        }
    }

    fn close(&self) {
        // SAFETY: valid HWND; the message is handled by this window.
        unsafe {
            let _ = PostMessageW(Some(self.window()), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// The commands of the editor with their names and default keys (for Options, Hotkeys).
pub(crate) fn key_defs() -> Vec<(&'static str, &'static str, &'static str)> {
    commands::key_defs()
}

/// Writes `bytes` into the file `path`, in place: the file stays the same file, so that its
/// access rights, its other NTFS streams and a link to it (the link is followed) are kept,
/// which a new file taking its name would lose. A copy of the old content is made first, and
/// put back if the writing fails half way. A read-only file is refused, and not touched.
pub(crate) fn write_file(path: &WPath, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let target = std::path::PathBuf::from(path.to_string());
    if !target.exists() {
        return std::fs::write(&target, bytes);
    }
    let mut backup = target.clone().into_os_string();
    backup.push(format!(".rc-{}.bak", std::process::id()));
    let backup = std::path::PathBuf::from(backup);
    // Opened before anything is copied: a file that cannot be written is found out here.
    let mut file = std::fs::OpenOptions::new().write(true).open(&target)?;
    std::fs::copy(&target, &backup)?;
    let written = file
        .set_len(0)
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.sync_all());
    drop(file);
    if written.is_err() {
        // Put the old content back (the copy is the same file as before, ends with it).
        let restored = std::fs::read(&backup).and_then(|old| {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&target)?;
            f.write_all(&old)
        });
        if restored.is_ok() {
            let _ = std::fs::remove_file(&backup);
        }
        return written;
    }
    let _ = std::fs::remove_file(&backup);
    Ok(())
}

// ----- the window -----------------------------------------------------------------------

fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: plain class registrations with static names and our window procedure.
        unsafe {
            let hinstance = GetModuleHandleW(None).unwrap_or_default();
            sc_scintilla::register(hinstance.into());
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

/// What `open` is asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// F3: the file as it is, the keyboard cannot change it.
    View,
    /// F4.
    Edit,
}

/// Opens a window with the file `path`. `on_close` runs when the window has been closed
/// (an edit session asks about a changed copy then). On a refusal it is not run, and not
/// kept: the caller does what it did before.
pub fn open(
    owner: HWND,
    path: &WPath,
    mode: Mode,
    theme: &Theme,
    mut on_close: Option<Box<dyn FnOnce()>>,
) -> Result<(), Refusal> {
    // A dump of a chip (Intel HEX, S-record) is memory, not text: it has its own window.
    if crate::hexedit::is_dump(path)
        && crate::hexedit::open(owner, path, mode, theme, &mut on_close).is_ok()
    {
        return Ok(());
    }
    let (hwnd, maximized) = match create(owner, path, mode, theme, &mut on_close) {
        Ok(created) => created,
        // A binary file is edited as bytes (when it is not too big for that).
        Err(Refusal::Unsuitable) if mode == Mode::Edit => {
            return crate::hexedit::open(owner, path, mode, theme, &mut on_close);
        }
        Err(e) => return Err(e),
    };
    // SAFETY: valid HWND of a window made just now.
    unsafe {
        let _ = ShowWindow(hwnd, if maximized { SW_SHOWMAXIMIZED } else { SW_SHOW });
        let _ = SetForegroundWindow(hwnd);
        if let Some(ed) = state(hwnd) {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(ed.sci.get()));
        }
    }
    Ok(())
}

/// The window of `open`, not shown yet; and whether it is to be shown maximized.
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
    if size > EDIT_LIMIT {
        return Err(Refusal::Unsuitable);
    }
    let bytes = std::fs::read(&file).map_err(|e| Refusal::Failed(e.to_string()))?;
    let text = decode(&bytes).ok_or(Refusal::Unsuitable)?;
    drop(bytes);

    let p = &theme.palette;
    let (font, size_pt) = theme.mono.as_ref().map_or(
        (
            crate::theme::DEFAULT_MONO.0.to_string(),
            crate::theme::DEFAULT_MONO.1,
        ),
        |m| (m.name.clone(), m.size),
    );
    let name = path
        .parent()
        .map(|(_, leaf)| String::from_utf16_lossy(&leaf))
        .unwrap_or_default();
    let language = syntax::language_for(&name);
    let look = Appearance {
        dark: theme.is_dark,
        back: colorref(p.list_bg),
        fore: colorref(p.list_text),
        margin_fore: colorref(p.text_dim),
        margin_back: colorref(p.status_bg),
        selection_back: colorref(p.active_bg),
        selection_fore: colorref(p.active_text),
        line_back: nudge(p.list_bg, p.list_text, 7),
        font,
        size: size_pt,
    };
    let dark = DarkMode::new(true);
    dark.set_app_dark(theme.is_dark);
    let editor = Box::new(Editor {
        sci: Cell::new(HWND::default()),
        path: path.clone(),
        read_only: mode == Mode::View,
        encoding: Cell::new(text.encoding),
        bom: Cell::new(text.bom),
        language,
        look,
        status_bg: p.status_bg,
        status_text: p.text,
        status_dim: p.text_dim,
        dark,
        dialog: DialogColors {
            dark: theme.is_dark,
            bg: p.status_bg,
            text: p.text,
            edit_bg: p.panel_bg,
            sel_bg: p.active_bg,
            sel_text: p.active_text,
        },
        search: RefCell::new(String::new()),
        replace: RefCell::new(String::new()),
        opts: Cell::new(FindOptions::default()),
        find_dlg: Cell::new(HWND::default()),
        note: RefCell::new(String::new()),
        eol: Cell::new(msg::SC_EOL_CRLF),
        wrap: Cell::new(false),
        origin: Cell::new(0),
        on_close: RefCell::new(on_close.take()),
    });
    // The text goes in once the window exists (WM_CREATE reads it from here).
    PENDING.with(|p| *p.borrow_mut() = Some(text));

    // SAFETY: valid HWND.
    let dpi = unsafe { GetDpiForWindow(owner) };
    let place = viewer::saved_placement()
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
    let title = wide(&editor.title());
    let ptr = Box::into_raw(editor);
    // SAFETY: class registered; lpParam is our state, taken over in WM_NCCREATE and freed
    // in WM_NCDESTROY.
    let created = unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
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
    let hwnd = match created {
        Ok(h) => h,
        Err(e) => {
            // The state belongs to the window procedure once WM_NCCREATE ran, and is freed
            // there; a failure before that leaks it (a few KB, only on a broken system).
            PENDING.with(|p| p.borrow_mut().take());
            return Err(Refusal::Failed(e.message().trim_end().to_string()));
        }
    };
    // SAFETY: the state lives until WM_NCDESTROY.
    let editor = unsafe { &*ptr };
    editor.dark.apply_to_window(hwnd, theme.is_dark);
    editor.update_title();
    Ok((hwnd, place.is_some_and(|p| p.maximized)))
}

thread_local! {
    /// The text of the window being made, for its WM_CREATE.
    static PENDING: RefCell<Option<Text>> = const { RefCell::new(None) };
}

fn state<'a>(hwnd: HWND) -> Option<&'a Editor> {
    // SAFETY: GWLP_USERDATA holds the Editor box set in WM_NCCREATE, valid until
    // WM_NCDESTROY (after which it is cleared); everything runs on the UI thread.
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Editor;
        ptr.as_ref()
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, m: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: the arguments go on as Windows gave them; the guard keeps a panic from
    // unwinding into Windows (see `crash`).
    crate::crash::guard(LRESULT(0), || unsafe {
        wnd_proc_unguarded(hwnd, m, wparam, lparam)
    })
}

unsafe fn wnd_proc_unguarded(hwnd: HWND, m: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: Win32 calls on the window we are called for.
    unsafe {
        if m == WM_NCCREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, m, wparam, lparam);
        }
        let Some(ed) = state(hwnd) else {
            return DefWindowProcW(hwnd, m, wparam, lparam);
        };
        match m {
            WM_CREATE => {
                let hinstance = GetModuleHandleW(None).unwrap_or_default();
                let Ok(sci) = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("Scintilla"),
                    PCWSTR::null(),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_HSCROLL | WS_VSCROLL | WS_CLIPCHILDREN,
                    0,
                    0,
                    0,
                    0,
                    Some(hwnd),
                    Some(HMENU(ID_SCI as _)),
                    Some(hinstance.into()),
                    None,
                ) else {
                    return LRESULT(-1);
                };
                ed.sci.set(sci);
                let use_dark = ed.look.dark && ed.dark.undoc_active();
                ed.dark.allow_dark_for_window(sci, use_dark);
                if use_dark {
                    let _ = SetWindowTheme(sci, w!("DarkMode_Explorer"), PCWSTR::null());
                }
                if let Some(text) = PENDING.with(|p| p.borrow_mut().take()) {
                    ed.setup(&text);
                }
                let _ = SetWindowSubclass(
                    sci,
                    Some(sci_proc),
                    SUBCLASS_ID,
                    ed as *const Editor as usize,
                );
                LRESULT(0)
            }
            WM_SIZE => {
                let (w, h) = (
                    i32::from(lparam.0 as u16),
                    i32::from((lparam.0 >> 16) as u16),
                );
                let status = scale(STATUS_HEIGHT, GetDpiForWindow(hwnd));
                let _ = MoveWindow(ed.sci.get(), 0, 0, w, (h - status).max(0), true);
                ed.redraw_status();
                DefWindowProcW(hwnd, m, wparam, lparam)
            }
            WM_SETFOCUS => {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(ed.sci.get()));
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                paint(hwnd, ed);
                LRESULT(0)
            }
            WM_NOTIFY => {
                let header = &*(lparam.0 as *const NMHDR);
                if header.hwndFrom == ed.sci.get() {
                    match header.code {
                        notify::SCN_SAVEPOINTREACHED | notify::SCN_SAVEPOINTLEFT => {
                            ed.update_title();
                        }
                        notify::SCN_UPDATEUI => {
                            ed.note.borrow_mut().clear();
                            ed.mark_brackets();
                            ed.redraw_status();
                        }
                        notify::SCN_STYLENEEDED => {
                            let n = &*(lparam.0 as *const SciNotification);
                            ed.style_log(n.position);
                        }
                        notify::SCN_CHARADDED if !ed.read_only => {
                            let n = &*(lparam.0 as *const SciNotification);
                            let eol_mode = ed.send(msg::SCI_GETEOLMODE, 0, 0) as u32;
                            if n.ch == i32::from(b'\n')
                                || (n.ch == i32::from(b'\r') && eol_mode == msg::SC_EOL_CR)
                            {
                                ed.keep_indent();
                            }
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_MOVE => {
                viewer::remember_placement(hwnd);
                DefWindowProcW(hwnd, m, wparam, lparam)
            }
            WM_CLOSE => {
                if ed.may_close() {
                    viewer::remember_placement(hwnd);
                    // The program window gets the focus back: when its child goes, another
                    // program may be put in front of it.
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
                let done = ed.on_close.borrow_mut().take();
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ed as *const Editor as *mut Editor));
                if let Some(done) = done {
                    done();
                }
                DefWindowProcW(hwnd, m, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, m, wparam, lparam),
        }
    }
}

/// Keys of the control that are ours.
unsafe extern "system" fn sci_proc(
    hwnd: HWND,
    m: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    // SAFETY: `data` is the Editor of the window that owns this control; it outlives the
    // control (freed in WM_NCDESTROY of the parent, after its children are gone).
    unsafe {
        let ed = &*(data as *const Editor);
        match m {
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let handled = crate::crash::guard(false, || ed.on_key(wparam.0 as u16));
                if handled {
                    return LRESULT(0);
                }
            }
            // The character that goes with a handled key must not reach the control
            // (Ctrl+S would type a control character, Alt+Z a beep).
            // A control character (Esc, a Ctrl+letter) is never text: the control would type it
            // when its keydown was not taken by it, as with the keys that we take.
            WM_CHAR if wparam.0 < 0x20 && !matches!(wparam.0, 0x08 | 0x09 | 0x0A | 0x0D) => {
                return LRESULT(0);
            }
            WM_CHAR | WM_SYSCHAR if is_ours(wparam.0 as u16, m == WM_SYSCHAR) => {
                return LRESULT(0);
            }
            WM_CONTEXTMENU => {
                crate::crash::guard((), || ed.context_menu(lparam));
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(sci_proc), SUBCLASS_ID);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, m, wparam, lparam)
    }
}

/// The character codes of Ctrl+S, F, H, G and Alt+Z.
fn is_ours(ch: u16, sys: bool) -> bool {
    if sys {
        return ch == u16::from(b'z') || ch == u16::from(b'Z');
    }
    // Ctrl+letter arrives as the letter's place in the alphabet.
    matches!(ch, 0x13 | 0x06 | 0x08 | 0x07) && {
        // SAFETY: no preconditions.
        unsafe { GetKeyState(i32::from(VK_CONTROL.0)) < 0 }
    }
}

fn paint(hwnd: HWND, ed: &Editor) {
    // SAFETY: GDI calls on the window being painted; every object made is deleted.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let dpi = GetDpiForWindow(hwnd);
        let bar = RECT {
            top: rc.bottom - scale(STATUS_HEIGHT, dpi),
            ..rc
        };
        let back = CreateSolidBrush(ed.status_bg);
        FillRect(hdc, &bar, back);
        let _ = DeleteObject(HGDIOBJ(back.0));
        let font = SendMessageW(hwnd, WM_GETFONT, None, None).0;
        let font = if font == 0 {
            windows::Win32::Graphics::Gdi::GetStockObject(
                windows::Win32::Graphics::Gdi::DEFAULT_GUI_FONT,
            )
        } else {
            HGDIOBJ(font as _)
        };
        let old = SelectObject(hdc, font);
        SetBkMode(hdc, TRANSPARENT);
        let pad = scale(6, dpi);
        let hints = ed.hints();
        let mut hints_w: Vec<u16> = hints.encode_utf16().collect();
        let mut size = windows::Win32::Foundation::SIZE::default();
        let _ = windows::Win32::Graphics::Gdi::GetTextExtentPoint32W(hdc, &hints_w, &mut size);
        let mut right = RECT {
            left: bar.right - pad - size.cx,
            right: bar.right - pad,
            ..bar
        };
        let mut left = RECT {
            left: bar.left + pad,
            right: (right.left - pad).max(bar.left + pad),
            ..bar
        };
        SetTextColor(hdc, ed.status_text);
        let mut text: Vec<u16> = ed.status_text_left().encode_utf16().collect();
        DrawTextW(
            hdc,
            &mut text,
            &mut left,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        SetTextColor(hdc, ed.status_dim);
        if right.left > left.left + pad {
            DrawTextW(
                hdc,
                &mut hints_w,
                &mut right,
                DT_RIGHT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
            );
        }
        SelectObject(hdc, old);
        let _ = EndPaint(hwnd, &ps);
    }
}

#[cfg(test)]
mod tests {
    fn scratch(name: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "sc_write_{}_{}_{name}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn saving_keeps_the_file_its_streams_and_leaves_no_copy() {
        let dir = scratch("keep");
        let file = dir.join("a.txt");
        std::fs::write(&file, "old old old").unwrap();
        let stream = format!("{}:note", file.display());
        let has_streams = std::fs::write(&stream, "mark").is_ok();
        let path = WPath::parse(&file.to_string_lossy()).unwrap();
        write_file(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        if has_streams {
            assert_eq!(
                std::fs::read(&stream).unwrap(),
                b"mark",
                "the stream is lost"
            );
        }
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert_eq!(left.len(), 1, "a copy is left behind: {left:?}");
        // A new file is made.
        let fresh = WPath::parse(&dir.join("b.txt").to_string_lossy()).unwrap();
        write_file(&fresh, b"x").unwrap();
        assert_eq!(std::fs::read(dir.join("b.txt")).unwrap(), b"x");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_read_only_file_is_refused_and_kept() {
        let dir = scratch("ro");
        let file = dir.join("a.txt");
        std::fs::write(&file, "keep").unwrap();
        let mut perm = std::fs::metadata(&file).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&file, perm).unwrap();
        let path = WPath::parse(&file.to_string_lossy()).unwrap();
        assert!(write_file(&path, b"new").is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"keep");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let mut perm = std::fs::metadata(&file).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        std::fs::set_permissions(&file, perm).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_through_a_link_changes_what_it_points_to() {
        let dir = scratch("link");
        let real = dir.join("real.txt");
        let link = dir.join("link.txt");
        std::fs::write(&real, "old").unwrap();
        // Making a link may need a privilege: then there is nothing to test.
        if std::os::windows::fs::symlink_file(&real, &link).is_err() {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let path = WPath::parse(&link.to_string_lossy()).unwrap();
        write_file(&path, b"new").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(std::fs::read(&real).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;
    use commands::Command;

    #[test]
    fn utf8_with_and_without_a_bom_is_kept_as_it_is() {
        let plain = decode(b"abc\r\ndef").unwrap();
        assert_eq!(plain.utf8, b"abc\r\ndef");
        assert!(!plain.bom);
        let with_bom = decode(b"\xEF\xBB\xBFabc").unwrap();
        assert_eq!(
            (with_bom.utf8.as_slice(), with_bom.bom),
            (&b"abc"[..], true)
        );
        let (back, lossy) = encode(&with_bom.utf8, with_bom.encoding, with_bom.bom);
        assert_eq!((back.as_slice(), lossy), (&b"\xEF\xBB\xBFabc"[..], false));
    }

    #[test]
    fn utf16_goes_to_utf8_and_back() {
        let bytes: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("héllo\nЖ".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        let text = decode(&bytes).unwrap();
        assert_eq!(text.encoding, Encoding::Utf16);
        assert_eq!(text.utf8, "héllo\nЖ".as_bytes());
        assert_eq!(encode(&text.utf8, Encoding::Utf16, true).0, bytes);
    }

    #[test]
    fn binary_files_are_refused() {
        assert!(decode(&[0, 1, 2, 0xFF, 0xFE, 0x80, 0, 0, 0, 0]).is_none());
    }

    #[test]
    fn ansi_text_round_trips_through_the_system_code_page() {
        // What the old text files of the machine have, whichever code page it is.
        let original = b"caf\xE9 \x80 ok";
        let text = decode(original).unwrap();
        assert_eq!(text.encoding, Encoding::Ansi);
        assert!(!String::from_utf8_lossy(&text.utf8).contains('\u{FFFD}'));
        let (back, lossy) = encode(&text.utf8, Encoding::Ansi, false);
        assert!(!lossy);
        assert_eq!(back, original);
        // A character no code page has is told, not lost without a word.
        if ansi_code_page() != 65001 {
            let (_, lossy) = encode("a\u{1F600}".as_bytes(), Encoding::Ansi, false);
            assert!(lossy);
        }
    }

    #[test]
    fn the_first_line_break_says_the_line_ending() {
        assert_eq!(eol_of(b"a\r\nb\n"), msg::SC_EOL_CRLF);
        assert_eq!(eol_of(b"a\nb\r\n"), msg::SC_EOL_LF);
        assert_eq!(eol_of(b"a\rb"), msg::SC_EOL_CR);
        assert_eq!(eol_of(b"one line"), msg::SC_EOL_CRLF);
    }

    #[test]
    fn find_options_say_the_flags_of_the_search() {
        let none = FindOptions::default();
        assert!(none.wrap);
        assert_eq!(none.flags(), 0);
        let all = FindOptions {
            case: true,
            word: true,
            regex: true,
            wrap: false,
        };
        assert_eq!(all.flags() & 0x6, 0x6);
        assert_ne!(all.flags() & 0x0020_0000, 0);
    }

    #[test]
    fn a_file_is_written_whole_or_not_at_all() {
        let dir = std::env::temp_dir().join(format!("sc_editor_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, b"old").unwrap();
        let path = WPath::parse(&file.to_string_lossy()).unwrap();
        write_file(&path, b"new text").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"new text");
        // No stray temp file stays.
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(names.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ----- a real window ---------------------------------------------------------------

    fn temp_file(name: &str, bytes: &[u8]) -> (std::path::PathBuf, WPath) {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sc_editor_win_{}_{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(name);
        std::fs::write(&file, bytes).unwrap();
        let path = WPath::parse(&file.to_string_lossy()).unwrap();
        (file, path)
    }

    fn owner() -> HWND {
        // SAFETY: plain window creation on the test thread.
        unsafe {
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
        }
    }

    fn control_of(hwnd: HWND) -> HWND {
        // SAFETY: valid HWND.
        unsafe { GetDlgItem(Some(hwnd), ID_SCI as i32) }.unwrap()
    }

    #[test]
    fn a_python_file_opens_colored_is_edited_and_saved() {
        let (file, path) = temp_file("a.py", b"def f():\r\n    return 42  # hi\r\n");
        let theme = Theme::new(true, 96);
        let closed = std::rc::Rc::new(Cell::new(false));
        let flag = closed.clone();
        let (hwnd, _) = create(
            owner(),
            &path,
            Mode::Edit,
            &theme,
            &mut Some(Box::new(move || flag.set(true))),
        )
        .unwrap();
        let sci = control_of(hwnd);
        let ed = state(hwnd).unwrap();
        assert_eq!(send(sci, msg::SCI_GETLENGTH, 0, 0), 31);
        assert_eq!(ed.eol.get(), msg::SC_EOL_CRLF);
        // `def` (a keyword), `42` (a number) and the comment have styles of their own.
        let style = |at: usize| send(sci, msg::SCI_GETSTYLEAT, at, 0);
        let (kw, num, comment) = (style(0), style(21), style(25));
        assert_ne!(kw, 0, "keyword");
        assert_ne!(num, 0, "number");
        assert_ne!(comment, 0, "comment");
        assert_eq!(
            [kw, num, comment]
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            3
        );
        assert_eq!(send(sci, msg::SCI_GETMODIFY, 0, 0), 0);
        assert!(ed.title().starts_with("a.py"), "{}", ed.title());
        // Esc and Ctrl+letter characters are not typed into the text.
        // SAFETY: valid HWND of the control.
        unsafe {
            for ch in [0x1B_usize, 0x01, 0x13] {
                SendMessageW(sci, WM_CHAR, Some(WPARAM(ch)), Some(LPARAM(0)));
            }
        }
        assert_eq!(send(sci, msg::SCI_GETLENGTH, 0, 0), 31);
        assert!(!ed.changed());
        // Typing marks it changed; saving writes the file as it was encoded.
        let add = b"x = 1\r\n";
        send(sci, msg::SCI_ADDTEXT, add.len(), add.as_ptr() as isize);
        assert_ne!(send(sci, msg::SCI_GETMODIFY, 0, 0), 0);
        assert!(ed.title().starts_with("* a.py"));
        assert!(ed.save());
        assert_eq!(send(sci, msg::SCI_GETMODIFY, 0, 0), 0);
        let saved = std::fs::read(&file).unwrap();
        assert!(
            saved.starts_with(b"x = 1\r\ndef f():"),
            "{:?}",
            String::from_utf8_lossy(&saved)
        );
        // Find goes round the end, and tells when there is nothing.
        *ed.search.borrow_mut() = "return".into();
        assert!(ed.find(true));
        assert_eq!(
            send(sci, msg::SCI_GETSELECTIONEND, 0, 0) - send(sci, msg::SCI_GETSELECTIONSTART, 0, 0),
            6
        );
        *ed.search.borrow_mut() = "nope".into();
        assert!(!ed.find(true));
        // Closing runs what was asked to run.
        assert!(!closed.get());
        // SAFETY: valid HWND.
        unsafe {
            DestroyWindow(hwnd).unwrap();
        }
        assert!(closed.get());
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn the_viewer_cannot_be_typed_into_and_binary_files_are_refused() {
        let (file, path) = temp_file("data.json", b"{\"a\": [1, true, null]}");
        let theme = Theme::new(false, 96);
        let (hwnd, _) = create(owner(), &path, Mode::View, &theme, &mut None).unwrap();
        let sci = control_of(hwnd);
        assert_ne!(send(sci, msg::SCI_GETREADONLY, 0, 0), 0);
        assert_ne!(
            send(sci, msg::SCI_GETSTYLEAT, 1, 0),
            send(sci, msg::SCI_GETSTYLEAT, 7, 0)
        );
        // SAFETY: valid HWND.
        unsafe {
            DestroyWindow(hwnd).unwrap();
        }
        let (_, blob) = temp_file("blob.bin", &[0u8, 1, 2, 3, 0, 0, 255, 254, 0, 0]);
        assert!(matches!(
            create(owner(), &blob, Mode::Edit, &theme, &mut None),
            Err(Refusal::Unsuitable)
        ));
        // A refusal leaves the handler for the window that takes the file instead.
        let mut kept: Option<Box<dyn FnOnce()>> = Some(Box::new(|| {}));
        assert!(matches!(
            create(owner(), &blob, Mode::Edit, &theme, &mut kept),
            Err(Refusal::Unsuitable)
        ));
        assert!(kept.is_some(), "a refused file must not eat on_close");
        let missing = WPath::parse(&file.with_file_name("none.txt").to_string_lossy()).unwrap();
        assert!(matches!(
            create(owner(), &missing, Mode::Edit, &theme, &mut None),
            Err(Refusal::Failed(_))
        ));
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    // ----- the commands and the search on a real window --------------------------------

    fn open_text(name: &str, text: &str) -> (HWND, std::path::PathBuf) {
        let (file, path) = temp_file(name, text.as_bytes());
        let theme = Theme::new(true, 96);
        let (hwnd, _) = create(owner(), &path, Mode::Edit, &theme, &mut None).unwrap();
        (hwnd, file)
    }

    fn body(sci: HWND) -> String {
        let len = send(sci, msg::SCI_GETLENGTH, 0, 0) as usize;
        let mut buf = vec![0u8; len + 1];
        send(sci, msg::SCI_GETTEXT, len + 1, buf.as_mut_ptr() as isize);
        buf.truncate(len);
        String::from_utf8(buf).unwrap()
    }

    fn finish(hwnd: HWND, file: std::path::PathBuf) {
        // SAFETY: valid HWND.
        unsafe {
            DestroyWindow(hwnd).unwrap();
        }
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    fn look_for(ed: &Editor, what: &str, with: &str, case: bool, word: bool, regex: bool) {
        *ed.search.borrow_mut() = what.into();
        *ed.replace.borrow_mut() = with.into();
        ed.opts.set(FindOptions {
            case,
            word,
            regex,
            wrap: true,
        });
    }

    #[test]
    fn replace_all_counts_cases_words_and_expressions() {
        let (hwnd, file) = open_text("r.txt", "cat Cat concat cat\n");
        let sci = control_of(hwnd);
        let ed = state(hwnd).unwrap();
        look_for(ed, "cat", "dog", false, false, false);
        assert_eq!(ed.count_matches(), 4);
        look_for(ed, "cat", "dog", true, false, false);
        assert_eq!(ed.count_matches(), 3);
        look_for(ed, "cat", "dog", false, true, false);
        assert_eq!(ed.count_matches(), 3);
        look_for(ed, "cat", "dog", true, true, false);
        assert_eq!(ed.replace_all(), 2);
        assert_eq!(body(sci), "dog Cat concat dog\n");
        // One undo puts all of it back.
        send(sci, msg::SCI_UNDO, 0, 0);
        assert_eq!(body(sci), "cat Cat concat cat\n");
        // A regular expression with a group, and one that matches nothing at all.
        look_for(ed, "(c)at", "\\1-x", true, false, true);
        assert_eq!(ed.replace_all(), 3);
        assert_eq!(body(sci), "c-x Cat conc-x c-x\n");
        look_for(ed, "^", "> ", false, false, true);
        // Both lines have a start: the one with the text and the empty one after it.
        assert_eq!(ed.replace_all(), 2);
        assert_eq!(body(sci), "> c-x Cat conc-x c-x\n> ");
        look_for(ed, "(", "", false, false, true);
        assert_eq!(ed.count_matches(), 0);
        finish(hwnd, file);
    }

    #[test]
    fn find_goes_both_ways_and_wraps_only_when_asked() {
        let (hwnd, file) = open_text("f.txt", "one two one two one");
        let sci = control_of(hwnd);
        let ed = state(hwnd).unwrap();
        look_for(ed, "one", "", false, false, false);
        let at = || send(sci, msg::SCI_GETSELECTIONSTART, 0, 0);
        assert!(ed.find(true));
        assert_eq!(at(), 0);
        assert!(ed.find(true));
        assert_eq!(at(), 8);
        assert!(ed.find(true));
        assert_eq!(at(), 16);
        assert!(ed.find(true), "wraps");
        assert_eq!(at(), 0);
        assert!(ed.find(false), "wraps back");
        assert_eq!(at(), 16);
        assert!(ed.find(false));
        assert_eq!(at(), 8);
        ed.opts.set(FindOptions {
            wrap: false,
            ..ed.opts.get()
        });
        send(sci, msg::SCI_SETSEL, 16, 19);
        assert!(!ed.find(true));
        // Replace puts its text in the selected match and moves to the next.
        ed.opts.set(FindOptions::default());
        *ed.replace.borrow_mut() = "1".into();
        send(sci, msg::SCI_SETSEL, 0, 3);
        assert!(ed.replace_one());
        assert_eq!(body(sci), "1 two one two one");
        assert_eq!(at(), 6);
        finish(hwnd, file);
    }

    #[test]
    fn the_commands_of_the_menu_change_the_text() {
        let (hwnd, file) = open_text("c.rs", "fn a() {\r\n    let x = 1;  \r\n}\r\n");
        let sci = control_of(hwnd);
        let ed = state(hwnd).unwrap();
        // Duplicate, and delete, the line of the caret.
        send(sci, msg::SCI_GOTOPOS, 12, 0);
        ed.run(Command::Duplicate);
        assert_eq!(body(sci).matches("let x").count(), 2);
        ed.run(Command::DeleteLine);
        assert_eq!(body(sci).matches("let x").count(), 1);
        // Trailing spaces.
        ed.run(Command::Trim);
        assert!(!body(sci).contains("; "), "{:?}", body(sci));
        // Comments go on and off, the lines of the selection together.
        send(sci, msg::SCI_SETSEL, 0, body(sci).len() as isize);
        ed.run(Command::Comment);
        assert!(body(sci).starts_with("// fn a() {"), "{:?}", body(sci));
        assert_eq!(body(sci).matches("// ").count(), 3);
        ed.run(Command::Comment);
        assert_eq!(body(sci), "fn a() {\r\n    let x = 1;\r\n}\r\n");
        // Case.
        send(sci, msg::SCI_SETSEL, 0, 2);
        ed.run(Command::Upper);
        assert!(body(sci).starts_with("FN a"));
        // The line ends of the whole text.
        ed.run(Command::EolUnix);
        assert!(!body(sci).contains('\r'));
        assert_eq!(ed.eol.get(), msg::SC_EOL_LF);
        ed.run(Command::EolWindows);
        assert!(body(sci).contains("\r\n"));
        // The marks of the spaces and ends of lines.
        ed.run(Command::AllChars);
        assert_ne!(send(sci, msg::SCI_GETVIEWWS, 0, 0), 0);
        assert_ne!(send(sci, msg::SCI_GETVIEWEOL, 0, 0), 0);
        ed.run(Command::AllChars);
        assert_eq!(send(sci, msg::SCI_GETVIEWWS, 0, 0), 0);
        assert_eq!(send(sci, msg::SCI_GETVIEWEOL, 0, 0), 0);
        finish(hwnd, file);
    }

    #[test]
    fn enter_keeps_the_indent_and_the_viewer_ignores_the_commands() {
        let (hwnd, file) = open_text("i.py", "if x:\n    y = 1");
        let sci = control_of(hwnd);
        send(sci, msg::SCI_GOTOPOS, 15, 0);
        // SCI_NEWLINE
        send(sci, 2329, 0, 0);
        assert_eq!(
            body(sci),
            "if x:\n    y = 1\n    ",
            "the file indents with spaces"
        );
        finish(hwnd, file);
        let (file, path) = temp_file("v.txt", b"a b\n");
        let theme = Theme::new(false, 96);
        let (hwnd, _) = create(owner(), &path, Mode::View, &theme, &mut None).unwrap();
        let ed = state(hwnd).unwrap();
        ed.run(Command::DeleteLine);
        ed.run(Command::Upper);
        assert_eq!(body(control_of(hwnd)), "a b\n");
        finish(hwnd, file);
    }

    #[test]
    fn a_log_is_colored_by_the_program_not_by_a_lexer() {
        let log = "2026-12-16 19:01:22 ERROR cannot open C:\\a\\b.txt\n[19:01:22:452]: ok 42\n";
        let (hwnd, file) = open_text("run.log", log);
        let sci = control_of(hwnd);
        let style = |at: usize| send(sci, msg::SCI_GETSTYLEAT, at, 0);
        let error = log.find("ERROR").unwrap();
        assert_eq!(style(0), isize::from(sc_scintilla::log::style::TIME));
        assert_eq!(style(error), isize::from(sc_scintilla::log::style::ERROR));
        assert_eq!(
            style(error + 8),
            isize::from(sc_scintilla::log::style::ERROR_TEXT)
        );
        let second = log.find("[19").unwrap();
        assert_eq!(style(second), isize::from(sc_scintilla::log::style::TIME));
        let n = log.find("42").unwrap();
        assert_eq!(style(n), isize::from(sc_scintilla::log::style::NUMBER));
        finish(hwnd, file);
    }
}
