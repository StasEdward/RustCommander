//! File content matcher: finds a text in UTF-8 and UTF-16LE encodings at once.
//!
//! Files are read in 1 MB chunks; the tail of each chunk is kept so a match that spans
//! two chunks is still found. Case-insensitive search folds both the needle and the
//! haystack with a same-length mapping (ASCII, Latin-1, Cyrillic, Greek and other
//! characters whose lowercase form has the same encoded length), then runs `memmem`.
//! Characters whose lowercase form has a different length are compared as-is.
//!
//! Legacy 8-bit code pages (for example Windows-1251) are not decoded: a Cyrillic word
//! in a cp1251 file only matches if the text is ASCII.

use memchr::memmem::Finder;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

pub const CHUNK: usize = 1 << 20;

pub struct ContentMatcher {
    case_sensitive: bool,
    /// The text is plain ASCII: folding the ASCII bytes of UTF-8 data is then enough.
    ascii: bool,
    utf8: Finder<'static>,
    utf16: Finder<'static>,
    /// Bytes kept from the end of a chunk (even, so UTF-16 alignment is preserved).
    overlap: usize,
}

/// Reusable buffers, one set per worker thread.
#[derive(Default)]
pub struct Scratch {
    buf: Vec<u8>,
    fold8: Vec<u8>,
    fold16: Vec<u8>,
}

impl ContentMatcher {
    /// Returns None for an empty text.
    pub fn new(text: &str, case_sensitive: bool) -> Option<ContentMatcher> {
        if text.is_empty() {
            return None;
        }
        let raw8 = text.as_bytes().to_vec();
        let raw16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let (n8, n16) = if case_sensitive {
            (raw8, raw16)
        } else {
            let mut a = Vec::new();
            fold_utf8(&raw8, &mut a);
            let mut b = Vec::new();
            fold_utf16(&raw16, 0, &mut b);
            (a, b)
        };
        // +8 covers a multi-byte sequence left unfolded at a chunk end.
        let overlap = (n8.len().max(n16.len()) + 8).next_multiple_of(2);
        Some(ContentMatcher {
            case_sensitive,
            ascii: text.is_ascii(),
            utf8: Finder::new(&n8).into_owned(),
            utf16: Finder::new(&n16).into_owned(),
            overlap,
        })
    }

    /// True if the data contains the text. Stops early when `cancel` is set (returns
    /// Ok(false) then).
    pub fn find_in<R: Read>(
        &self,
        reader: &mut R,
        scratch: &mut Scratch,
        cancel: &AtomicBool,
    ) -> std::io::Result<bool> {
        let Scratch { buf, fold8, fold16 } = scratch;
        // Not cleared: zeroing a megabyte for every file costs more than reading a small
        // one. What an earlier file left behind lies past `filled` and is never looked at.
        let want = CHUNK + self.overlap;
        if buf.len() != want {
            buf.resize(want, 0);
        }
        let mut filled = 0usize; // bytes valid in buf
        let mut buf_offset = 0u64; // file offset of buf[0]
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let n = read_full(reader, &mut buf[filled..])?;
            let eof = filled + n < buf.len();
            filled += n;
            let data = &buf[..filled];
            let odd_start = buf_offset % 2 == 1;
            let found = if self.case_sensitive {
                self.utf8.find(data).is_some() || self.utf16.find(data).is_some()
            } else {
                if self.ascii {
                    // No byte of a multi-byte sequence is below 0x80 before or after
                    // folding, so an ASCII needle matches the same places either way.
                    fold8.clear();
                    fold8.extend_from_slice(data);
                    fold8.make_ascii_lowercase();
                } else {
                    fold_utf8(data, fold8);
                }
                self.utf8.find(fold8).is_some() || {
                    fold_utf16(data, usize::from(odd_start), fold16);
                    self.utf16.find(fold16).is_some()
                }
            };
            if found {
                return Ok(true);
            }
            if eof {
                return Ok(false);
            }
            // Keep the tail, starting at an even file offset.
            let mut keep_from = filled.saturating_sub(self.overlap);
            if (buf_offset + keep_from as u64) % 2 == 1 {
                keep_from = keep_from.saturating_sub(1);
            }
            buf.copy_within(keep_from..filled, 0);
            buf_offset += keep_from as u64;
            filled -= keep_from;
        }
    }

    pub fn find_in_bytes(&self, data: &[u8]) -> bool {
        let never = AtomicBool::new(false);
        self.find_in(&mut &data[..], &mut Scratch::default(), &never)
            .unwrap_or(false)
    }
}

/// Reads until `buf` is full or EOF. Returns the number of bytes read.
fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match r.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

/// Lowercase of one char if it encodes to the same number of UTF-8 bytes and UTF-16 units.
#[inline]
fn lower_same_len(c: char) -> Option<char> {
    let mut it = c.to_lowercase();
    let l = it.next()?;
    if it.next().is_some() || l == c || l.len_utf8() != c.len_utf8() {
        return None;
    }
    Some(l)
}

/// `lower_same_len` for every UTF-16 unit, ASCII included (a unit that has no such
/// lowercase, or is half of a surrogate pair, maps to itself). Folding a megabyte of data
/// asks half a million times; the Unicode tables behind `to_lowercase` are too slow for that.
fn fold_table() -> &'static [u16; 0x1_0000] {
    static TABLE: std::sync::OnceLock<Box<[u16; 0x1_0000]>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t: Box<[u16; 0x1_0000]> = vec![0u16; 0x1_0000].try_into().expect("64K units");
        for (u, slot) in t.iter_mut().enumerate() {
            let u = u as u16;
            *slot = if u < 0x80 {
                u16::from((u as u8).to_ascii_lowercase())
            } else {
                match char::from_u32(u32::from(u)).and_then(lower_same_len) {
                    Some(l) if (l as u32) <= 0xFFFF => l as u16,
                    _ => u,
                }
            };
        }
        t
    })
}

/// Same-length case folding of UTF-8 bytes into `out`. Invalid or incomplete sequences
/// are copied unchanged.
pub fn fold_utf8(src: &[u8], out: &mut Vec<u8>) {
    let table = fold_table();
    out.clear();
    out.extend_from_slice(src);
    let cont = |b: u8| b & 0xC0 == 0x80;
    let mut i = 0;
    while i < out.len() {
        let b = out[i];
        if b < 0x80 {
            out[i] = b.to_ascii_lowercase();
            i += 1;
            continue;
        }
        let len = match b {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => {
                i += 1;
                continue;
            }
        };
        if i + len > out.len() {
            break; // incomplete at the end: the next chunk's overlap re-folds it
        }
        match len {
            2 => {
                let b1 = out[i + 1];
                if !cont(b1) {
                    i += 1;
                    continue;
                }
                let c = (u16::from(b & 0x1F) << 6) | u16::from(b1 & 0x3F);
                let l = table[usize::from(c)];
                if l != c {
                    // Same encoded length, so still two bytes.
                    out[i] = 0xC0 | (l >> 6) as u8;
                    out[i + 1] = 0x80 | (l & 0x3F) as u8;
                }
                i += 2;
            }
            3 => {
                let (b1, b2) = (out[i + 1], out[i + 2]);
                // As `str::from_utf8` has it: no overlong forms, no surrogates.
                let b1_ok = match b {
                    0xE0 => (0xA0..=0xBF).contains(&b1),
                    0xED => (0x80..=0x9F).contains(&b1),
                    _ => cont(b1),
                };
                if !b1_ok || !cont(b2) {
                    i += 1;
                    continue;
                }
                let c = (u16::from(b & 0x0F) << 12)
                    | (u16::from(b1 & 0x3F) << 6)
                    | u16::from(b2 & 0x3F);
                let l = table[usize::from(c)];
                if l != c {
                    // Same encoded length, so still three bytes.
                    out[i] = 0xE0 | (l >> 12) as u8;
                    out[i + 1] = 0x80 | ((l >> 6) & 0x3F) as u8;
                    out[i + 2] = 0x80 | (l & 0x3F) as u8;
                }
                i += 3;
            }
            // Outside the BMP: rare, and the table does not reach it.
            _ => match std::str::from_utf8(&out[i..i + len]) {
                Ok(s) => {
                    if let Some(l) = s.chars().next().and_then(lower_same_len) {
                        l.encode_utf8(&mut out[i..i + len]);
                    }
                    i += len;
                }
                Err(_) => i += 1,
            },
        }
    }
}

/// Same-length case folding of UTF-16LE bytes into `out`. `start` is 1 when the data
/// begins at an odd file offset (that first byte is copied as-is).
pub fn fold_utf16(src: &[u8], start: usize, out: &mut Vec<u8>) {
    let table = fold_table();
    out.clear();
    out.extend_from_slice(src);
    let Some(units) = out.get_mut(start..) else {
        return;
    };
    for unit in units.as_chunks_mut::<2>().0 {
        *unit = table[usize::from(u16::from_le_bytes(*unit))].to_le_bytes();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16le(s: &str) -> Vec<u8> {
        let mut v = vec![0xFF, 0xFE];
        v.extend(s.encode_utf16().flat_map(u16::to_le_bytes));
        v
    }

    #[test]
    fn a_reused_scratch_does_not_match_what_the_last_file_left() {
        let never = AtomicBool::new(false);
        let mut scratch = Scratch::default();
        for case_sensitive in [true, false] {
            let m = ContentMatcher::new("needle", case_sensitive).unwrap();
            let long = b"a long text with the needle somewhere near its end";
            assert!(m.find_in(&mut &long[..], &mut scratch, &never).unwrap());
            assert!(!m.find_in(&mut &b"short"[..], &mut scratch, &never).unwrap());
            assert!(!m.find_in(&mut &b""[..], &mut scratch, &never).unwrap());
        }
    }

    /// The folds as first written, straight from `to_lowercase`: what the table must equal.
    fn reference_fold_utf8(src: &[u8], out: &mut Vec<u8>) {
        out.clear();
        out.extend_from_slice(src);
        let mut i = 0;
        while i < out.len() {
            let b = out[i];
            if b < 0x80 {
                out[i] = b.to_ascii_lowercase();
                i += 1;
                continue;
            }
            let len = match b {
                0xC2..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xF4 => 4,
                _ => {
                    i += 1;
                    continue;
                }
            };
            if i + len > out.len() {
                break; // incomplete at the end: the next chunk's overlap re-folds it
            }
            match std::str::from_utf8(&out[i..i + len]) {
                Ok(s) => {
                    if let Some(l) = s.chars().next().and_then(lower_same_len) {
                        l.encode_utf8(&mut out[i..i + len]);
                    }
                    i += len;
                }
                Err(_) => i += 1,
            }
        }
    }

    fn reference_fold_utf16(src: &[u8], start: usize, out: &mut Vec<u8>) {
        out.clear();
        out.extend_from_slice(src);
        let mut i = start;
        while i + 1 < out.len() {
            let u = u16::from_le_bytes([out[i], out[i + 1]]);
            let l = if u < 0x80 {
                (u as u8).to_ascii_lowercase() as u16
            } else {
                match char::from_u32(u as u32).and_then(lower_same_len) {
                    Some(l) if (l as u32) <= 0xFFFF => l as u16,
                    _ => u,
                }
            };
            if l != u {
                out[i..i + 2].copy_from_slice(&l.to_le_bytes());
            }
            i += 2;
        }
    }

    #[test]
    fn folding_equals_the_unicode_lowercase_it_replaces() {
        let (mut got, mut want) = (Vec::new(), Vec::new());
        // Every scalar value, as UTF-8 and (in the BMP) as a UTF-16 unit.
        let mut all8 = String::new();
        all8.extend((0..=0x10_FFFFu32).filter_map(char::from_u32));
        fold_utf8(all8.as_bytes(), &mut got);
        reference_fold_utf8(all8.as_bytes(), &mut want);
        assert!(got == want, "utf-8, all scalar values");
        let all16: Vec<u8> = (0..=u16::MAX).flat_map(u16::to_le_bytes).collect();
        for start in [0, 1] {
            fold_utf16(&all16, start, &mut got);
            reference_fold_utf16(&all16, start, &mut want);
            assert!(got == want, "utf-16, all units, start {start}");
        }
        // Arbitrary bytes: invalid, overlong, surrogate and cut-off sequences.
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        let noise: Vec<u8> = (0..1 << 20)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 32) as u8
            })
            .collect();
        for cut in [noise.len(), noise.len() - 1, noise.len() - 2, 3, 2, 1, 0] {
            fold_utf8(&noise[..cut], &mut got);
            reference_fold_utf8(&noise[..cut], &mut want);
            assert!(got == want, "utf-8 noise, {cut} bytes");
            for start in [0, 1] {
                fold_utf16(&noise[..cut], start, &mut got);
                reference_fold_utf16(&noise[..cut], start, &mut want);
                assert!(got == want, "utf-16 noise, {cut} bytes, start {start}");
            }
        }
        // Lead bytes with every second byte: the edges of the valid ranges.
        let mut edges = Vec::new();
        for lead in 0xC0..=0xFFu8 {
            for second in 0..=0xFFu8 {
                edges.extend_from_slice(&[lead, second, 0x80, 0xBF, b'A']);
            }
        }
        fold_utf8(&edges, &mut got);
        reference_fold_utf8(&edges, &mut want);
        assert!(got == want, "utf-8 edges");
    }

    #[test]
    fn an_ascii_text_is_found_among_other_scripts() {
        let m = ContentMatcher::new("Needle", false).unwrap();
        assert!(m.find_in_bytes("ЖУК İ ß nEEDLE ёлка".as_bytes()));
        assert!(m.find_in_bytes(&utf16le("ЖУК İ ß NEEDLe ёлка")));
        assert!(!m.find_in_bytes("ЖУК İ ß nEEDL ёлка".as_bytes()));
        // Bytes that are no UTF-8 at all around it.
        let mut bin = vec![0xFF, 0xC3, 0xE2, 0x80, 0xF0];
        bin.extend_from_slice(b"NEEDLE");
        bin.extend_from_slice(&[0xC3, 0xFF]);
        assert!(m.find_in_bytes(&bin));
    }

    #[test]
    fn utf8_and_utf16_case_sensitive() {
        let m = ContentMatcher::new("Hello Мир", true).unwrap();
        assert!(m.find_in_bytes("xx Hello Мир yy".as_bytes()));
        assert!(!m.find_in_bytes("xx hello мир yy".as_bytes()));
        assert!(m.find_in_bytes(&utf16le("a Hello Мир b")));
        assert!(!m.find_in_bytes(&utf16le("a hello мир b")));
    }

    #[test]
    fn case_insensitive_cyrillic_and_ascii() {
        let m = ContentMatcher::new("ПРИВЕТ World", false).unwrap();
        assert!(m.find_in_bytes("--привет world--".as_bytes()));
        assert!(m.find_in_bytes(&utf16le("--Привет WORLD--")));
        assert!(!m.find_in_bytes("--привет word--".as_bytes()));
        let yo = ContentMatcher::new("ёлка", false).unwrap();
        assert!(yo.find_in_bytes("ЁЛКА".as_bytes()));
    }

    #[test]
    fn match_across_chunk_boundary() {
        for case_sensitive in [true, false] {
            let m = ContentMatcher::new("needle", case_sensitive).unwrap();
            for shift in 0..8 {
                let mut data = vec![b'.'; CHUNK - 3 + shift];
                data.extend_from_slice(b"needle");
                data.extend(vec![b'.'; 100]);
                assert!(m.find_in_bytes(&data), "utf8 shift {shift}");
                // UTF-16 needle straddling the boundary.
                let mut data16 = vec![0u8; CHUNK - 4 + shift * 2];
                data16.extend("needle".encode_utf16().flat_map(u16::to_le_bytes));
                data16.extend(vec![0u8; 64]);
                assert!(m.find_in_bytes(&data16), "utf16 shift {shift}");
            }
            let mut big = vec![b'x'; CHUNK * 3];
            big.extend_from_slice(b"needl");
            assert!(!m.find_in_bytes(&big));
        }
    }

    #[test]
    fn cyrillic_split_at_chunk_end_insensitive() {
        let m = ContentMatcher::new("ЖУК", false).unwrap();
        for shift in 0..6 {
            let mut data = vec![b' '; CHUNK - 3 + shift];
            data.extend_from_slice("жук".as_bytes());
            assert!(m.find_in_bytes(&data), "shift {shift}");
        }
    }

    #[test]
    fn cancel_stops() {
        let m = ContentMatcher::new("zz", true).unwrap();
        let cancel = AtomicBool::new(true);
        let data = [b'z'; 10];
        assert!(
            !m.find_in(&mut &data[..], &mut Scratch::default(), &cancel)
                .unwrap()
        );
    }

    #[test]
    fn empty_text_is_none() {
        assert!(ContentMatcher::new("", false).is_none());
    }
}
