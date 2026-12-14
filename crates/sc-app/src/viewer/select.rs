//! Selecting in the viewer and what Ctrl+C copies.
//!
//! A selection is a range of bytes of the file, whichever mode shows them, so it stays when
//! H switches between text and hex. Text mode finds which byte a column of a row stands for
//! (`RowCells`) as it needs it, like the rows themselves.

use super::{Encoding, HEX_BYTES, MAX_LINE_CHARS, Mode, TAB, Viewer, ansi_to_wide, decode};

/// Most bytes copied at once: the clipboard gets a copy in memory, and other programs one
/// each when they paste.
const COPY_LIMIT: usize = 64 << 20;

/// Where the bytes start in a hex row (see `Viewer::hex_row`), and the characters after them.
const HEX_COL: usize = 12;
const CHAR_COL: usize = HEX_COL + HEX_BYTES * 3 + 2;

/// A selection: from where it began to where it goes to now, in bytes of the file. The two
/// may be in either order; equal, nothing is selected (but Shift goes on from there).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Selection {
    pub anchor: usize,
    pub caret: usize,
}

impl Selection {
    pub fn range(self) -> (usize, usize) {
        (self.anchor.min(self.caret), self.anchor.max(self.caret))
    }
}

/// Where a key moves the end of the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    Left,
    Right,
    Up(usize),
    Down(usize),
    RowStart,
    RowEnd,
    Start,
    End,
}

/// A row of text as it is drawn, and the byte each of its columns stands for.
pub(super) struct RowCells {
    pub units: Vec<u16>,
    /// Byte offset of each column's character, and last where the text ends (in front of the
    /// line break). Never falling; the columns of a tab, and the two halves of a surrogate
    /// pair, share one.
    pub offs: Vec<usize>,
}

impl RowCells {
    /// The column of byte `off`: the first one that stands for it or a later one.
    pub fn col(&self, off: usize) -> usize {
        self.offs[..self.units.len()].partition_point(|o| *o < off)
    }

    /// The byte at column `col`; past the end of the row, where its text ends.
    pub fn off(&self, col: usize) -> usize {
        self.offs[col.min(self.units.len())]
    }
}

/// Column of byte `i` of a hex row: its two digits start there.
pub(super) fn hex_col(i: usize) -> usize {
    HEX_COL + i * 3 + usize::from(i > 7)
}

/// Column of byte `i` of a hex row in the characters at the right.
pub(super) fn char_col(i: usize) -> usize {
    CHAR_COL + i
}

/// What kind of character `u` is, for selecting words: a run of one kind is a word.
fn kind(u: u16) -> u8 {
    match char::from_u32(u32::from(u)) {
        Some(c) if c.is_whitespace() => 0,
        Some(c) if c.is_alphanumeric() || c == '_' => 1,
        Some(_) => 2,
        None => 1, // half of a surrogate pair
    }
}

impl Viewer {
    /// The bytes selected, if any.
    pub(super) fn selected(&self) -> Option<(usize, usize)> {
        let (a, b) = self.sel.get()?.range();
        let a = match self.mode.get() {
            Mode::Text => a.max(self.shown().start),
            Mode::Hex => a,
        };
        (a < b).then_some((a, b))
    }

    /// The first byte that can be selected.
    fn floor(&self) -> usize {
        match self.mode.get() {
            Mode::Text => self.shown().rows().first(),
            Mode::Hex => 0,
        }
    }

    /// The text row that starts at byte `start`.
    pub(super) fn row_cells(&self, start: usize) -> RowCells {
        let shown = self.shown();
        let bytes = shown.bytes();
        let end = shown.rows().end(start);
        let start = start.min(end);
        let mut raw = &bytes[start..end];
        // Without the line break.
        match shown.encoding {
            Encoding::Utf16 => {
                raw = &raw[..raw.len() / 2 * 2];
                while let [head @ .., 0x0A | 0x0D, 0] = raw {
                    raw = head;
                }
            }
            _ => {
                while let [head @ .., b'\n' | b'\r'] = raw {
                    raw = head;
                }
            }
        }
        let mut cells = RowCells {
            units: Vec::new(),
            offs: Vec::new(),
        };
        // False once the row is full: the rest of it is not drawn.
        let mut push = |u: u16, at: usize| -> bool {
            let shown = match u {
                0x09 => {
                    let n = TAB - cells.units.len() % TAB;
                    cells.units.extend(std::iter::repeat_n(b' ' as u16, n));
                    n
                }
                // Other control characters would draw as boxes or move nothing.
                0..=0x1F => {
                    cells.units.push(0x00B7);
                    1
                }
                _ => {
                    cells.units.push(u);
                    1
                }
            };
            cells.offs.extend(std::iter::repeat_n(start + at, shown));
            cells.units.len() < MAX_LINE_CHARS
        };
        match shown.encoding {
            Encoding::Utf16 => {
                let mut high = None;
                for (i, c) in raw.as_chunks::<2>().0.iter().enumerate() {
                    let u = u16::from_le_bytes(*c);
                    let at = match high {
                        Some(at) if (0xDC00..0xE000).contains(&u) => at,
                        _ => i * 2,
                    };
                    high = (0xD800..0xDC00).contains(&u).then_some(at);
                    if !push(u, at) {
                        break;
                    }
                }
            }
            Encoding::Utf8 => {
                let mut at = 0;
                'row: for chunk in raw.utf8_chunks() {
                    for c in chunk.valid().chars() {
                        for u in c.encode_utf16(&mut [0; 2]) {
                            if !push(*u, at) {
                                break 'row;
                            }
                        }
                        at += c.len_utf8();
                    }
                    let bad = chunk.invalid().len();
                    if bad > 0 && !push(0xFFFD, at) {
                        break;
                    }
                    at += bad;
                }
            }
            Encoding::Ansi => {
                let cut = &raw[..raw.len().min(MAX_LINE_CHARS)];
                let units = ansi_to_wide(cut);
                if units.len() == cut.len() {
                    for (at, u) in units.into_iter().enumerate() {
                        if !push(u, at) {
                            break;
                        }
                    }
                } else {
                    // A code page with characters of two bytes.
                    let mut at = 0;
                    while at < cut.len() {
                        // SAFETY: no preconditions.
                        let two = unsafe { windows::Win32::Globalization::IsDBCSLeadByte(cut[at]) }
                            .is_ok();
                        let n = (if two { 2 } else { 1 }).min(cut.len() - at);
                        if !ansi_to_wide(&cut[at..at + n])
                            .into_iter()
                            .all(|u| push(u, at))
                        {
                            break;
                        }
                        at += n;
                    }
                }
            }
        }
        cells.units.truncate(MAX_LINE_CHARS);
        cells.offs.truncate(MAX_LINE_CHARS);
        cells.offs.push(start + raw.len());
        cells
    }

    /// The byte range of the word (or run of spaces or signs) at byte `off`.
    pub(super) fn word_at(&self, off: usize) -> (usize, usize) {
        let len = self.shown().bytes().len();
        if self.mode.get() == Mode::Hex {
            return (off.min(len), (off + 1).min(len));
        }
        let cells = self.row_cells(self.shown().rows().containing(off));
        let n = cells.units.len();
        if n == 0 {
            return (off, off);
        }
        let mut a = cells.col(off).min(n - 1);
        let mut b = a;
        let k = kind(cells.units[a]);
        while a > 0 && kind(cells.units[a - 1]) == k {
            a -= 1;
        }
        while b < n && kind(cells.units[b]) == k {
            b += 1;
        }
        (cells.off(a), cells.off(b))
    }

    /// Where byte `off` gets by `step`.
    pub(super) fn stepped(&self, off: usize, step: Step) -> usize {
        let shown = self.shown();
        let len = shown.bytes().len();
        let to = match (self.mode.get(), step) {
            (_, Step::Start) => 0,
            (_, Step::End) => len,
            (Mode::Hex, Step::Left) => off.saturating_sub(1),
            (Mode::Hex, Step::Right) => off + 1,
            (Mode::Hex, Step::Up(n)) => match off.checked_sub(n * HEX_BYTES) {
                Some(to) => to,
                None => off % HEX_BYTES,
            },
            (Mode::Hex, Step::Down(n)) => off + n * HEX_BYTES,
            (Mode::Hex, Step::RowStart) => off / HEX_BYTES * HEX_BYTES,
            (Mode::Hex, Step::RowEnd) => (off / HEX_BYTES + 1) * HEX_BYTES,
            (Mode::Text, step) => {
                let rows = shown.rows();
                let row = rows.containing(off);
                let cells = self.row_cells(row);
                match step {
                    Step::Left => {
                        let before = cells.offs.iter().rev().find(|o| **o < off);
                        match (before, rows.prev(row)) {
                            (Some(o), _) => *o,
                            // The end of the row above.
                            (None, Some(up)) => self.row_cells(up).off(usize::MAX),
                            (None, None) => off,
                        }
                    }
                    Step::Right => {
                        let after = cells.offs.iter().find(|o| **o > off);
                        after.copied().unwrap_or_else(|| rows.end(row))
                    }
                    Step::RowStart => row,
                    Step::RowEnd => cells.off(usize::MAX),
                    Step::Up(n) | Step::Down(n) => {
                        let to = if matches!(step, Step::Up(_)) {
                            rows.back(row, n)
                        } else {
                            rows.forward(row, n)
                        };
                        self.row_cells(to).off(cells.col(off))
                    }
                    Step::Start | Step::End => off, // above
                }
            }
        };
        to.clamp(self.floor().min(len), len)
    }

    /// Everything.
    pub(super) fn select_all(&self) {
        self.sel.set(Some(Selection {
            anchor: self.floor(),
            caret: self.shown().bytes().len(),
        }));
    }

    /// The columns of the text row `cells` that are selected, and whether the line break
    /// after them is too.
    pub(super) fn text_span(&self, cells: &RowCells) -> Option<(usize, usize, bool)> {
        let (a, b) = self.selected()?;
        let end = cells.off(usize::MAX);
        let (from, to) = (cells.col(a), cells.col(b));
        let past = a <= end && b > end;
        (from < to || past).then_some((from, to, past))
    }

    /// The bytes of hex row `row` that are selected: their first and one past their last
    /// index in the row.
    pub(super) fn hex_span(&self, row: usize) -> Option<(usize, usize)> {
        let (a, b) = self.selected()?;
        let start = row * HEX_BYTES;
        let (from, to) = (a.max(start), b.min(start + HEX_BYTES));
        (from < to).then(|| (from - start, to - start))
    }

    /// The text Ctrl+C puts on the clipboard: what is selected, in hex mode as hex digits.
    /// Err says why there is none.
    pub(super) fn copy_text(&self) -> Result<String, String> {
        self.copy_text_upto(COPY_LIMIT)
    }

    fn copy_text_upto(&self, limit: usize) -> Result<String, String> {
        let Some((mut a, b)) = self.selected() else {
            return Err("Nothing is selected".to_string());
        };
        // Three characters a byte in hex.
        let limit = match self.mode.get() {
            Mode::Text => limit,
            Mode::Hex => limit / 4,
        };
        if b - a > limit {
            return Err(format!(
                "Too much to copy at once (more than {} MB)",
                (limit >> 20).max(1)
            ));
        }
        let shown = self.shown();
        let bytes = shown.bytes();
        if self.mode.get() == Mode::Hex {
            let lines: Vec<String> = bytes[a..b]
                .chunks(HEX_BYTES)
                .map(|row| {
                    let digits: Vec<String> = row.iter().map(|x| format!("{x:02X}")).collect();
                    digits.join(" ")
                })
                .collect();
            return Ok(lines.join("\r\n"));
        }
        if shown.encoding == Encoding::Utf16 {
            // A selection made in hex mode may start inside a unit.
            a -= (a - shown.start) % 2;
        }
        let mut text = String::new();
        let mut last = ' ';
        for c in char::decode_utf16(decode(&bytes[a..b], shown.encoding, 0)) {
            let c = c.unwrap_or(char::REPLACEMENT_CHARACTER);
            match c {
                // Windows' line breaks, as programs expect them on the clipboard.
                '\n' if last != '\r' => text.push_str("\r\n"),
                // It would end the text there.
                '\0' => text.push(' '),
                c => text.push(c),
            }
            last = c;
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{utf16, viewer};
    use super::*;

    fn sel(v: &Viewer, a: usize, b: usize) {
        v.sel.set(Some(Selection {
            anchor: a,
            caret: b,
        }));
    }

    #[test]
    fn columns_stand_for_bytes() {
        let v = viewer("\ta\u{44F}\u{1F600}z\r\nnext".as_bytes());
        let c = v.row_cells(0);
        // Tab (4 columns), a, я (2 bytes), an emoji (4 bytes, 2 columns), z, the line break.
        assert_eq!(c.offs, [0, 0, 0, 0, 1, 2, 4, 4, 8, 9]);
        assert_eq!(c.units.len() + 1, c.offs.len());
        assert_eq!(c.col(1), 4);
        assert_eq!(c.col(4), 6, "the emoji's first half");
        assert_eq!(c.off(2), 0);
        assert_eq!(c.off(99), 9, "past the end: in front of the line break");
        assert_eq!(v.row_cells(11).offs, [11, 12, 13, 14, 15]);
        assert_eq!(viewer(b"").row_cells(0).offs, [0]);
    }

    #[test]
    fn columns_of_utf16_ansi_and_broken_text() {
        let v = viewer(&utf16("a\u{1F600}b\r\n", true));
        assert_eq!(v.row_cells(2).offs, [2, 4, 4, 8, 10]);
        let v = viewer(b"\xCF\xF0\xE8\xE2\n");
        assert_eq!(v.row_cells(0).offs, [0, 1, 2, 3, 4]);
        let mut v = viewer(b"a\xFF\xFEb");
        v.doc.get_mut().unwrap().encoding = Encoding::Utf8;
        assert_eq!(v.row_cells(0).offs, [0, 1, 2, 3, 4]);
    }

    #[test]
    fn a_very_long_row_is_cut_but_ends_where_its_text_ends() {
        let v = viewer(&vec![b'x'; MAX_LINE_CHARS + 100]);
        let c = v.row_cells(0);
        assert_eq!(c.units.len(), MAX_LINE_CHARS);
        assert_eq!(c.off(usize::MAX), MAX_LINE_CHARS + 100);
        let tabs = viewer(&vec![b'\t'; MAX_LINE_CHARS]).row_cells(0);
        assert_eq!(tabs.units.len(), MAX_LINE_CHARS);
        assert_eq!(tabs.offs.len(), MAX_LINE_CHARS + 1);
    }

    #[test]
    fn copying_text() {
        let v = viewer("one\ntwo\r\n\u{44F}".as_bytes());
        assert!(v.copy_text().is_err(), "nothing selected");
        sel(&v, 5, 5);
        assert!(v.copy_text().is_err());
        sel(&v, 5, 1); // backwards
        assert_eq!(v.copy_text().unwrap(), "ne\r\nt");
        v.select_all();
        assert_eq!(v.copy_text().unwrap(), "one\r\ntwo\r\n\u{44F}");
        assert!(v.copy_text_upto(4).is_err(), "too much");
        let v = viewer(b"a\0b");
        sel(&v, 0, 3);
        assert_eq!(v.copy_text().unwrap(), "a b");
    }

    #[test]
    fn copying_leaves_the_bom_out() {
        let v = viewer(&utf16("a\u{431}", true));
        v.select_all();
        assert_eq!(v.copy_text().unwrap(), "a\u{431}");
        // Selected in hex, from the middle of a unit, and looked at as text.
        sel(&v, 0, 6);
        assert_eq!(v.copy_text().unwrap(), "a\u{431}");
        sel(&v, 3, 6);
        assert_eq!(v.copy_text().unwrap(), "a\u{431}");
    }

    #[test]
    fn copying_hex() {
        let v = viewer(b"ABCDEFGHIJKLMNOPQR");
        v.mode.set(Mode::Hex);
        sel(&v, 1, 4);
        assert_eq!(v.copy_text().unwrap(), "42 43 44");
        v.select_all();
        assert_eq!(
            v.copy_text().unwrap(),
            "41 42 43 44 45 46 47 48 49 4A 4B 4C 4D 4E 4F 50\r\n51 52"
        );
    }

    #[test]
    fn what_is_highlighted() {
        let v = viewer(b"one\ntwo\nthree");
        let span = |start| v.text_span(&v.row_cells(start));
        assert_eq!(span(0), None);
        sel(&v, 1, 6);
        assert_eq!(span(0), Some((1, 3, true)));
        assert_eq!(span(4), Some((0, 2, false)));
        assert_eq!(span(8), None);
        // Only a line break.
        sel(&v, 3, 4);
        assert_eq!(span(0), Some((3, 3, true)));
        assert_eq!(span(4), None);
        // The end of the file is no line break.
        v.select_all();
        assert_eq!(span(8), Some((0, 5, false)));

        v.mode.set(Mode::Hex);
        sel(&v, 2, 13);
        assert_eq!(v.hex_span(0), Some((2, 13)));
        assert_eq!(v.hex_span(1), None);
    }

    #[test]
    fn hex_columns_match_the_row() {
        let v = viewer(b"ABCDEFGHIJKLMNOP");
        let row = String::from_utf16(&v.hex_row(0)).unwrap();
        for i in 0..HEX_BYTES {
            let digits = format!("{:02X}", 0x41 + i);
            assert_eq!(&row[hex_col(i)..hex_col(i) + 2], digits, "byte {i}");
            let c = char::from(0x41 + i as u8).to_string();
            assert_eq!(&row[char_col(i)..char_col(i) + 1], c, "byte {i}");
        }
    }

    #[test]
    fn words() {
        let v = viewer("let  x_1 = \u{43F}\u{440}(a);\n\nz".as_bytes());
        let word = |off| {
            let (a, b) = v.word_at(off);
            std::str::from_utf8(&v.doc().data.bytes()[a..b]).unwrap()
        };
        assert_eq!(word(1), "let");
        assert_eq!(word(3), "  ");
        assert_eq!(word(6), "x_1");
        assert_eq!(word(13), "\u{43F}\u{440}");
        assert_eq!(word(17), ");");
        assert_eq!(v.word_at(20), (20, 20), "an empty row");
    }

    #[test]
    fn keys_move_the_end_of_the_selection() {
        let v = viewer("ab\r\n\u{44F}z\nlonger".as_bytes());
        // Rows: 0 "ab", 4 "яz" (я is 4..6), 8 "longer".
        let at = |off, step| v.stepped(off, step);
        assert_eq!(at(0, Step::Right), 1);
        assert_eq!(at(2, Step::Right), 4, "over the line break");
        assert_eq!(at(4, Step::Left), 2, "and back");
        assert_eq!(at(4, Step::Right), 6, "a whole character");
        assert_eq!(at(6, Step::Left), 4);
        assert_eq!(at(0, Step::Left), 0);
        assert_eq!(at(14, Step::Right), 14);
        assert_eq!(at(1, Step::Down(1)), 6, "the same column");
        assert_eq!(at(12, Step::Up(1)), 7, "a shorter row: its end");
        assert_eq!(at(12, Step::Up(9)), 2);
        assert_eq!(at(1, Step::Down(9)), 9);
        assert_eq!(at(6, Step::RowStart), 4);
        assert_eq!(at(4, Step::RowEnd), 7);
        assert_eq!((at(6, Step::Start), at(6, Step::End)), (0, 14));
        let bom = viewer(b"\xEF\xBB\xBFab");
        assert_eq!(bom.stepped(4, Step::Start), 3, "not into the BOM");
        assert_eq!(bom.stepped(3, Step::Left), 3);
        assert_eq!(viewer(b"").stepped(0, Step::Right), 0);
    }

    #[test]
    fn keys_in_hex() {
        let v = viewer(&[0; 40]);
        v.mode.set(Mode::Hex);
        let at = |off, step| v.stepped(off, step);
        assert_eq!(at(5, Step::Down(1)), 21);
        assert_eq!(at(30, Step::Down(1)), 40);
        assert_eq!(at(21, Step::Up(1)), 5);
        assert_eq!(at(21, Step::Up(9)), 5);
        assert_eq!(at(21, Step::RowStart), 16);
        assert_eq!(at(21, Step::RowEnd), 32);
        assert_eq!(at(0, Step::Left), 0);
        assert_eq!(at(40, Step::Right), 40);
    }
}
