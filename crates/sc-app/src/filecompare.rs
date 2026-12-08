//! Ctrl+Shift+F3: two files side by side, as text (a line diff) or hex (by offset).
//!
//! Files are loaded like in the viewer (memory-mapped, or a bounded snapshot of a file open
//! for writing elsewhere). Text mode needs both files decoded in memory, so it is offered up
//! to `TEXT_LIMIT` bytes per file; larger or binary files open in hex.
//!
//! Keys: Esc closes, H or Tab switches text/hex, N or F8 next difference, Shift+N or
//! Shift+F8 previous one, arrows, PgUp/PgDn, Home/End, mouse wheel.

use crate::darkmode::DarkMode;
use crate::theme::Theme;
use crate::util::{app_icons, scale, wide};
use crate::viewer::{self, Data, Encoding};
use sc_core::filediff::{self, DIFF_DEADLINE, Row};
use sc_core::format::group_thousands;
use sc_core::path::WPath;
use std::cell::Cell;
use std::sync::Once;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::SetScrollInfo;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("RustCommander.Compare");
/// Files up to this size can be compared as text.
const TEXT_LIMIT: u64 = 64 << 20;
const HEX_BYTES: usize = 16;
/// Characters of the offset column and the gap after it.
const HEX_OFFSET_CHARS: usize = 12;
/// Rows of context kept above a difference the view jumps to.
const CONTEXT: usize = 3;
const SCROLL_MAX: i32 = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Text,
    Hex,
}

struct Side {
    path: WPath,
    data: Data,
    file_size: u64,
    snapshot: bool,
    encoding: Encoding,
    /// Decoded text and its lines as (start, end) in `text` (text mode only).
    text: Vec<u16>,
    lines: Vec<(usize, usize)>,
}

impl Side {
    fn line(&self, i: usize) -> &[u16] {
        self.lines.get(i).map_or(&[], |&(s, e)| &self.text[s..e])
    }
}

#[derive(Clone, Copy)]
struct Colors {
    bg: COLORREF,
    text: COLORREF,
    dim: COLORREF,
    status_bg: COLORREF,
    removed: COLORREF,
    added: COLORREF,
    changed: COLORREF,
    gap: COLORREF,
    byte: COLORREF,
}

struct Compare {
    a: Side,
    b: Side,
    /// Both files decoded and diffed (text mode available).
    text_ok: bool,
    rows: Vec<Row>,
    identical: bool,
    first_diff: Option<usize>,
    mode: Cell<Mode>,
    top: Cell<usize>,
    left: Cell<usize>,
    /// The difference last jumped to (N / Shift+N go on from it).
    current: Cell<Option<usize>>,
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

/// Character column of byte `i` of a hex row (after the offset), and of its ASCII form.
fn hex_byte_col(i: usize) -> (usize, usize) {
    // "XX " per byte, one more space after the eighth; then a space and the ASCII form.
    let hex = HEX_OFFSET_CHARS + 3 * i + usize::from(i >= 8);
    let ascii = HEX_OFFSET_CHARS + 3 * HEX_BYTES + 1 + 1 + i;
    (hex, ascii)
}

/// One hex row of a file, as in the viewer.
fn hex_line(bytes: &[u8], row: usize) -> Vec<u16> {
    let start = row * HEX_BYTES;
    let chunk = &bytes[start.min(bytes.len())..(start + HEX_BYTES).min(bytes.len())];
    if chunk.is_empty() {
        return Vec::new();
    }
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

/// The row of the first difference, without reading the files again (`first_diff` is the
/// first differing byte, already found).
fn first_row(mode: Mode, rows: &[Row], first_diff: Option<usize>) -> Option<usize> {
    match mode {
        Mode::Text if rows.first().is_some_and(|r| !r.is_same()) => Some(0),
        Mode::Text => filediff::next_block(rows, 0, true),
        Mode::Hex => first_diff.map(|off| off / HEX_BYTES),
    }
}

fn load_side(path: &WPath) -> Result<Side, String> {
    let (data, file_size, snapshot) = viewer::load(path)?;
    let (encoding, start) = viewer::detect_encoding(data.bytes());
    Ok(Side {
        path: path.clone(),
        data,
        file_size,
        snapshot,
        encoding,
        text: Vec::new(),
        lines: Vec::new(),
    }
    .with_text(start))
}

impl Side {
    fn with_text(mut self, start: usize) -> Side {
        let binary = self.encoding != Encoding::Utf16
            && self.data.bytes().iter().take(64 << 10).any(|&b| b == 0);
        if binary || self.file_size > TEXT_LIMIT {
            return self;
        }
        self.text = viewer::decode(self.data.bytes(), self.encoding, start);
        let base = self.text.as_ptr() as usize;
        self.lines = filediff::split_lines(&self.text)
            .iter()
            .map(|l| {
                let s = (l.as_ptr() as usize - base) / 2;
                (s, s + l.len())
            })
            .collect();
        self
    }

    fn has_text(&self) -> bool {
        !self.lines.is_empty() || self.data.bytes().is_empty()
    }
}

impl Compare {
    fn total_rows(&self) -> usize {
        match self.mode.get() {
            Mode::Text => self.rows.len(),
            Mode::Hex => {
                let n = self.a.data.bytes().len().max(self.b.data.bytes().len());
                n.div_ceil(HEX_BYTES)
            }
        }
    }

    /// First row of the next (or previous) difference from the current one (or the top).
    fn next_diff(&self, forward: bool) -> Option<usize> {
        let (a, b) = (self.a.data.bytes(), self.b.data.bytes());
        let base = self.current.get();
        match (self.mode.get(), base) {
            (Mode::Text, Some(from)) => filediff::next_block(&self.rows, from, forward),
            (Mode::Text, None) => {
                let top = self.top.get();
                let at_top = self.rows.get(top).is_some_and(|r| !r.is_same())
                    && (top == 0 || self.rows[top - 1].is_same());
                if forward && at_top {
                    Some(top)
                } else {
                    filediff::next_block(&self.rows, top, forward)
                }
            }
            (Mode::Hex, Some(from)) => filediff::next_hex_row(a, b, from, forward, HEX_BYTES),
            (Mode::Hex, None) => {
                let top = self.top.get();
                if forward && filediff::hex_row_differs(a, b, top, HEX_BYTES) {
                    Some(top)
                } else {
                    filediff::next_hex_row(a, b, top, forward, HEX_BYTES)
                }
            }
        }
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

/// Opens a compare window for `a` (left) and `b` (right). A message if one cannot be read.
pub fn open(
    owner: HWND,
    a: &WPath,
    b: &WPath,
    theme: &Theme,
    dark: &DarkMode,
) -> Result<(), String> {
    register();
    let sa = load_side(a).map_err(|e| format!("{a}: {e}"))?;
    let sb = load_side(b).map_err(|e| format!("{b}: {e}"))?;
    let first_diff = filediff::first_difference(sa.data.bytes(), sb.data.bytes());
    let identical = first_diff.is_none() && !sa.snapshot && !sb.snapshot;
    let text_ok = sa.has_text() && sb.has_text();
    let rows = if text_ok {
        let la: Vec<&[u16]> = (0..sa.lines.len()).map(|i| sa.line(i)).collect();
        let lb: Vec<&[u16]> = (0..sb.lines.len()).map(|i| sb.line(i)).collect();
        filediff::diff_rows(&la, &lb, DIFF_DEADLINE)
    } else {
        Vec::new()
    };
    let blocks = text_ok.then(|| filediff::count_blocks(&rows));
    let title = wide(&format!(
        "{} <-> {} - Compare ({})",
        leaf(a),
        leaf(b),
        summary(identical, blocks, first_diff)
    ));
    let p = &theme.palette;
    let cmp = Box::new(Compare {
        a: sa,
        b: sb,
        text_ok,
        rows,
        identical,
        first_diff,
        mode: Cell::new(if text_ok { Mode::Text } else { Mode::Hex }),
        top: Cell::new(0),
        left: Cell::new(0),
        current: Cell::new(None),
        font: Cell::new(HFONT::default()),
        char_w: Cell::new(8),
        char_h: Cell::new(16),
        colors: Colors {
            bg: p.list_bg,
            text: p.list_text,
            dim: p.text_dim,
            status_bg: p.status_bg,
            removed: p.diff_removed,
            added: p.diff_added,
            changed: p.diff_changed,
            gap: p.diff_gap,
            byte: p.cmp_differs,
        },
    });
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
    if let Some(c) = state(hwnd) {
        // Start at the first difference (already known: the files are not read again).
        if let Some(row) = first_row(c.mode.get(), &c.rows, c.first_diff) {
            c.current.set(Some(row));
            scroll_to(c, hwnd, row.saturating_sub(CONTEXT));
        }
    }
    // SAFETY: valid HWND.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(())
}

fn state<'a>(hwnd: HWND) -> Option<&'a Compare> {
    // SAFETY: GWLP_USERDATA holds the Compare from WM_NCCREATE until WM_NCDESTROY clears it.
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Compare).as_ref() }
}

fn make_font(c: &Compare, hwnd: HWND) {
    // SAFETY: valid HWND; the font is owned by the window and replaced/deleted once.
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let font = CreateFontW(
            -scale(13, dpi),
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

fn page_rows(c: &Compare, hwnd: HWND) -> usize {
    let mut rc = RECT::default();
    // SAFETY: valid HWND.
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let h = c.char_h.get();
    // Header line, rows, status line.
    (((rc.bottom - rc.top) - 2 * h - 8) / h).max(1) as usize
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

fn paint(c: &Compare, hwnd: HWND) {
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
        let k = c.colors;
        fill(mem, &rc, k.bg);
        let old_font = SelectObject(mem, HGDIOBJ(c.font.get().0));
        SetBkMode(mem, TRANSPARENT);
        let (ch, cw) = (c.char_h.get(), c.char_w.get());
        let half = w / 2;
        let cols = ((half - 8) / cw).max(1) as usize;
        // Header: the two file names.
        let header = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: ch + 4,
        };
        fill(mem, &header, k.status_bg);
        SetTextColor(mem, k.dim);
        for (x, side) in [(4, &c.a), (half + 4, &c.b)] {
            let mut t = format!("{}  ({} bytes)", side.path, group_thousands(side.file_size));
            if side.snapshot {
                t.push_str("  snapshot: open for writing elsewhere");
            }
            let t: Vec<u16> = t.encode_utf16().take(cols).collect();
            let _ = TextOutW(mem, x, 2, &t);
        }
        let y0 = ch + 6;
        let rows = page_rows(c, hwnd);
        let total = c.total_rows();
        let (ba, bb) = (c.a.data.bytes(), c.b.data.bytes());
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
                    let (la, lb, bg_a, bg_b) = match c.rows[i] {
                        Row::Same(x, y) => (Some(x), Some(y), None, None),
                        Row::Removed(x) => (Some(x), None, Some(k.removed), Some(k.gap)),
                        Row::Added(y) => (None, Some(y), Some(k.gap), Some(k.added)),
                        Row::Changed(x, y) => (Some(x), Some(y), Some(k.changed), Some(k.changed)),
                    };
                    for (x, bg, line, side) in [(0, bg_a, la, &c.a), (half, bg_b, lb, &c.b)] {
                        if let Some(bg) = bg {
                            fill(mem, &band(x), bg);
                        }
                        let Some(n) = line else {
                            continue;
                        };
                        SetTextColor(mem, k.dim);
                        let num: Vec<u16> = format!("{:>6} ", n + 1).encode_utf16().collect();
                        let _ = TextOutW(mem, x + 4, y, &num);
                        SetTextColor(mem, k.text);
                        let t = viewer::display_units(side.line(n));
                        let l = c.left.get().min(t.len());
                        let shown = &t[l..(l + cols.saturating_sub(7)).min(t.len())];
                        let _ = TextOutW(mem, x + 4 + 7 * cw, y, shown);
                    }
                }
                Mode::Hex => {
                    let differs = filediff::hex_row_differs(ba, bb, i, HEX_BYTES);
                    for (x, bytes, other) in [(0, ba, bb), (half, bb, ba)] {
                        if differs {
                            fill(mem, &band(x), k.changed);
                        }
                        SetTextColor(mem, k.text);
                        let line = hex_line(bytes, i);
                        let _ = TextOutW(mem, x + 4, y, &line);
                        if !differs || line.is_empty() {
                            continue;
                        }
                        // Differing bytes again, in the highlight color.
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
                            let hx: Vec<u16> = format!("{b:02X}").encode_utf16().collect();
                            let _ = TextOutW(mem, x + 4 + hc as i32 * cw, y, &hx);
                            let ach = [line.get(ac).copied().unwrap_or(0x2E)];
                            let _ = TextOutW(mem, x + 4 + ac as i32 * cw, y, &ach);
                        }
                    }
                }
            }
        }
        // The line between the halves.
        let sep = RECT {
            left: half - 1,
            top: ch + 4,
            right: half,
            bottom: h - ch - 4,
        };
        fill(mem, &sep, k.dim);
        // Status line.
        let srect = RECT {
            left: 0,
            top: h - ch - 4,
            right: w,
            bottom: h,
        };
        fill(mem, &srect, k.status_bg);
        SetTextColor(mem, k.dim);
        let blocks = (c.mode.get() == Mode::Text).then(|| filediff::count_blocks(&c.rows));
        let mode = match c.mode.get() {
            Mode::Text => format!("Text {} / {}", c.a.encoding.name(), c.b.encoding.name()),
            Mode::Hex => "Hex".to_string(),
        };
        let status = format!(
            "{}   {}   N/Shift+N: next/previous difference   {}Esc: close",
            summary(c.identical, blocks, c.first_diff),
            mode,
            if c.text_ok { "H: text/hex   " } else { "" },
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

fn shift_down() -> bool {
    // SAFETY: no preconditions.
    unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 }
}

fn jump(c: &Compare, hwnd: HWND, forward: bool) {
    if let Some(row) = c.next_diff(forward) {
        c.current.set(Some(row));
        scroll_to(c, hwnd, row.saturating_sub(CONTEXT));
    }
}

fn on_key(c: &Compare, hwnd: HWND, vk: VIRTUAL_KEY) -> bool {
    let page = page_rows(c, hwnd);
    let top = c.top.get();
    let manual = |t: usize| {
        c.current.set(None);
        scroll_to(c, hwnd, t);
    };
    match vk {
        VK_ESCAPE => {
            // SAFETY: valid HWND.
            unsafe {
                let _ = DestroyWindow(hwnd);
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
            c.left.set((c.left.get() + 8).min(viewer::MAX_LINE_CHARS));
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
    if !c.text_ok {
        return;
    }
    c.mode.set(match c.mode.get() {
        Mode::Text => Mode::Hex,
        Mode::Hex => Mode::Text,
    });
    c.left.set(0);
    c.current.set(None);
    match c.next_diff(true) {
        Some(row) => {
            c.current.set(Some(row));
            scroll_to(c, hwnd, row.saturating_sub(CONTEXT));
        }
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
    c.current.set(None);
    scroll_to(c, hwnd, target);
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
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
                c.current.set(None);
                scroll_to(c, hwnd, t);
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
    fn first_rows() {
        let rows = [
            Row::Same(0, 0),
            Row::Same(1, 1),
            Row::Changed(2, 2),
            Row::Same(3, 3),
        ];
        assert_eq!(first_row(Mode::Text, &rows, Some(9)), Some(2));
        assert_eq!(first_row(Mode::Text, &[Row::Removed(0)], Some(0)), Some(0));
        assert_eq!(first_row(Mode::Text, &rows[..2], None), None);
        assert_eq!(
            first_row(Mode::Hex, &[], Some(0x45)),
            Some(4),
            "from the known offset"
        );
        assert_eq!(first_row(Mode::Hex, &[], None), None);
    }

    #[test]
    fn hex_columns_match_the_row() {
        let line = String::from_utf16_lossy(&hex_line(b"0123456789ABCDEF", 0));
        for i in [0usize, 7, 8, 15] {
            let (hc, ac) = hex_byte_col(i);
            let byte = b"0123456789ABCDEF"[i];
            assert_eq!(&line[hc..hc + 2], format!("{byte:02X}"), "hex of byte {i}");
            assert_eq!(line.as_bytes()[ac], byte, "ascii of byte {i}");
        }
    }
}
