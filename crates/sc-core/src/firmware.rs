//! Dumps of microcontrollers and memory chips: Intel HEX (`.hex`), Motorola S-record
//! (`.mot`, `.srec`, `.s19`...) and plain binary (`.bin`), as one memory image.
//!
//! An image (`Memory`) is a list of segments, each a run of bytes at an address, so a file
//! with a bootloader at `0x08000000` and settings at `0x0807F000` stays that, without
//! megabytes of filler between them. The three formats read into it and are written from it,
//! so a dump can be viewed, patched byte by byte and saved as it was or as another format.

use std::fmt;

/// The most that an image may be flattened to (`Memory::flatten`).
pub const FLATTEN_LIMIT: u64 = 256 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Binary,
    IntelHex,
    SRecord,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Format::Binary => "Binary",
            Format::IntelHex => "Intel HEX",
            Format::SRecord => "Motorola S-record",
        }
    }

    /// The format a file name asks for (when the file is written under that name).
    pub fn of_extension(name: &str) -> Format {
        let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
        match ext.to_ascii_lowercase().as_str() {
            "hex" | "ihx" | "i86" | "ihex" | "h86" => Format::IntelHex,
            "mot" | "srec" | "s19" | "s28" | "s37" | "sre" | "s1" | "s2" | "s3" | "mhx" => {
                Format::SRecord
            }
            _ => Format::Binary,
        }
    }
}

/// The format that the start of a file shows: a first line of records, or neither.
pub fn sniff(head: &[u8]) -> Format {
    let head = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let text = match head.iter().position(|b| !b.is_ascii_whitespace()) {
        Some(i) => &head[i..],
        None => return Format::Binary,
    };
    let line = text
        .split(|b| *b == b'\n' || *b == b'\r')
        .next()
        .unwrap_or_default();
    let hex = |s: &[u8]| s.len() >= 2 && s.iter().all(u8::is_ascii_hexdigit);
    // `:` LL AAAA TT ... CC, so at least 11 characters; `S` T LL AA CC, at least 10.
    if line.first() == Some(&b':') && line.len() >= 11 && hex(&line[1..line.len().min(41)]) {
        return Format::IntelHex;
    }
    if matches!(line.first(), Some(b'S' | b's'))
        && line.get(1).is_some_and(u8::is_ascii_digit)
        && line.len() >= 10
        && hex(&line[2..line.len().min(42)])
    {
        return Format::SRecord;
    }
    Format::Binary
}

/// What a file is: by its start; the name decides only when the start does not say.
pub fn format_of(head: &[u8]) -> Format {
    sniff(head)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub addr: u64,
    pub data: Vec<u8>,
}

impl Segment {
    pub fn end(&self) -> u64 {
        self.addr + self.data.len() as u64
    }
}

/// An error in a file of records, with the line it is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

fn err(line: usize, message: &str) -> ParseError {
    ParseError {
        line,
        message: message.to_string(),
    }
}

/// A memory image: bytes at addresses, in segments that are in order and do not touch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Memory {
    segs: Vec<Segment>,
    /// The start (entry) address of the file, if it names one.
    pub start: Option<u64>,
    /// The text of the S0 record of an S-record file.
    pub header: Option<Vec<u8>>,
    /// Intel HEX in the 20-bit segment form (record type 02) and not the linear (04).
    pub segmented: bool,
    /// Bytes of data in a record when it is written (the length of the first one read).
    pub line_len: usize,
    /// S-record file: the width of the addresses it had (1, 2 or 3 for S1, S2, S3).
    pub srec_kind: u8,
}

impl Memory {
    pub fn new() -> Memory {
        Memory {
            line_len: 16,
            ..Memory::default()
        }
    }

    /// One run of bytes at `addr`: a binary file at its base.
    pub fn from_flat(addr: u64, data: Vec<u8>) -> Memory {
        let mut m = Memory::new();
        if !data.is_empty() {
            m.segs.push(Segment { addr, data });
        }
        m
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segs
    }

    /// How many bytes the image holds.
    pub fn len(&self) -> u64 {
        self.segs.iter().map(|s| s.data.len() as u64).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.segs.is_empty()
    }

    pub fn min_addr(&self) -> Option<u64> {
        self.segs.first().map(|s| s.addr)
    }

    /// One past the last byte.
    pub fn end_addr(&self) -> Option<u64> {
        self.segs.last().map(Segment::end)
    }

    /// The byte at `addr`, if the image has one there.
    pub fn get(&self, addr: u64) -> Option<u8> {
        let i = self.segs.partition_point(|s| s.addr <= addr);
        let s = self.segs.get(i.checked_sub(1)?)?;
        s.data.get((addr - s.addr) as usize).copied()
    }

    /// Changes a byte that the image has; false when it has none at `addr`.
    pub fn set(&mut self, addr: u64, value: u8) -> bool {
        let i = self.segs.partition_point(|s| s.addr <= addr);
        let Some(s) = i.checked_sub(1).and_then(|i| self.segs.get_mut(i)) else {
            return false;
        };
        match s.data.get_mut((addr - s.addr) as usize) {
            Some(b) => {
                *b = value;
                true
            }
            None => false,
        }
    }

    /// Puts `bytes` at `addr`: over what is there, joined to the segments it touches.
    pub fn write(&mut self, addr: u64, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let end = addr + bytes.len() as u64;
        // Most records follow the one before them.
        if let Some(last) = self.segs.last_mut()
            && addr >= last.addr
            && addr <= last.end()
        {
            let at = (addr - last.addr) as usize;
            let overlap = (last.data.len() - at).min(bytes.len());
            last.data[at..at + overlap].copy_from_slice(&bytes[..overlap]);
            last.data.extend_from_slice(&bytes[overlap..]);
            return;
        }
        // The segments that overlap or touch [addr, end].
        let first = self.segs.partition_point(|s| s.end() < addr);
        let last = self.segs.partition_point(|s| s.addr <= end);
        let start = self.segs.get(first).map_or(addr, |s| s.addr.min(addr));
        let stop = last
            .checked_sub(1)
            .filter(|l| *l >= first)
            .map_or(end, |l| self.segs[l].end().max(end));
        let mut data = vec![0u8; (stop - start) as usize];
        for s in &self.segs[first..last] {
            let at = (s.addr - start) as usize;
            data[at..at + s.data.len()].copy_from_slice(&s.data);
        }
        let at = (addr - start) as usize;
        data[at..at + bytes.len()].copy_from_slice(bytes);
        self.segs
            .splice(first..last, [Segment { addr: start, data }]);
    }

    /// The bytes from `base` to the end of the image as one run, the places that the image
    /// does not have filled with `fill`. Refused when that is more than `FLATTEN_LIMIT`.
    pub fn flatten(&self, base: u64, fill: u8) -> Result<Vec<u8>, String> {
        let Some(end) = self.end_addr() else {
            return Ok(Vec::new());
        };
        if end <= base {
            return Ok(Vec::new());
        }
        let size = end - base;
        if size > FLATTEN_LIMIT {
            return Err(format!(
                "the addresses 0x{base:X}..0x{end:X} are too far apart to be one binary ({} MB)",
                size >> 20
            ));
        }
        let mut out = vec![fill; size as usize];
        for s in &self.segs {
            let (from, to) = (s.addr.max(base), s.end());
            if to > from {
                let src = &s.data[(from - s.addr) as usize..];
                out[(from - base) as usize..(to - base) as usize].copy_from_slice(src);
            }
        }
        Ok(out)
    }

    /// Where the first byte of an image that is written as a binary file is: its lowest
    /// address.
    pub fn base(&self) -> u64 {
        self.min_addr().unwrap_or(0)
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// The bytes that hex digits spell; None for an odd count or a character that is not one.
fn unhex(text: &[u8]) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let (pairs, _) = text.as_chunks::<2>();
    pairs
        .iter()
        .map(|p| Some(hex_val(p[0])? << 4 | hex_val(p[1])?))
        .collect()
}

fn lines_of(text: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    let text = text.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(text);
    text.split(|b| *b == b'\n')
        .enumerate()
        .map(|(i, l)| (i + 1, l.trim_ascii()))
        .filter(|(_, l)| !l.is_empty())
}

/// Reads an Intel HEX file.
pub fn parse_ihex(text: &[u8]) -> Result<Memory, ParseError> {
    let mut mem = Memory::new();
    let mut base = 0u64;
    let mut first_data = true;
    let mut seen = false;
    for (n, line) in lines_of(text) {
        if line[0] != b':' {
            return Err(err(n, "a record starts with ':'"));
        }
        let b = unhex(&line[1..]).ok_or_else(|| err(n, "not hex digits (or an odd count)"))?;
        if b.len() < 5 || b.len() != usize::from(b[0]) + 5 {
            return Err(err(n, "the length of the record is not what it says"));
        }
        if b.iter().fold(0u8, |s, x| s.wrapping_add(*x)) != 0 {
            return Err(err(n, "checksum does not match"));
        }
        seen = true;
        let (len, off, kind, data) = (
            usize::from(b[0]),
            u64::from(u16::from_be_bytes([b[1], b[2]])),
            b[3],
            &b[4..b.len() - 1],
        );
        match kind {
            0 => {
                if first_data {
                    first_data = false;
                    mem.line_len = len.clamp(1, 255);
                }
                mem.write(base + off, data);
            }
            1 => break,
            2 if len == 2 => {
                base = u64::from(u16::from_be_bytes([data[0], data[1]])) << 4;
                mem.segmented = true;
            }
            4 if len == 2 => {
                base = u64::from(u16::from_be_bytes([data[0], data[1]])) << 16;
            }
            3 if len == 4 => {
                let cs = u64::from(u16::from_be_bytes([data[0], data[1]]));
                let ip = u64::from(u16::from_be_bytes([data[2], data[3]]));
                mem.start = Some((cs << 4) + ip);
            }
            5 if len == 4 => {
                mem.start = Some(u64::from(u32::from_be_bytes([
                    data[0], data[1], data[2], data[3],
                ])));
            }
            _ => return Err(err(n, "a record of a type or a length that is not known")),
        }
    }
    if !seen {
        return Err(err(1, "no records"));
    }
    Ok(mem)
}

/// Reads a Motorola S-record file.
pub fn parse_srec(text: &[u8]) -> Result<Memory, ParseError> {
    let mut mem = Memory::new();
    let mut first_data = true;
    let mut seen = false;
    for (n, line) in lines_of(text) {
        if !matches!(line[0], b'S' | b's') || line.len() < 4 {
            return Err(err(n, "a record starts with 'S' and a digit"));
        }
        let kind = line[1];
        if !kind.is_ascii_digit() {
            return Err(err(n, "a record starts with 'S' and a digit"));
        }
        let b = unhex(&line[2..]).ok_or_else(|| err(n, "not hex digits (or an odd count)"))?;
        if b.len() < 4 || b.len() != usize::from(b[0]) + 1 {
            return Err(err(n, "the count of the record is not what it says"));
        }
        let sum = b[..b.len() - 1].iter().fold(0u8, |s, x| s.wrapping_add(*x));
        if !sum != b[b.len() - 1] {
            return Err(err(n, "checksum does not match"));
        }
        seen = true;
        let body = &b[1..b.len() - 1];
        let width = match kind {
            b'0' | b'1' | b'9' => 2,
            b'2' | b'8' => 3,
            b'3' | b'7' => 4,
            b'5' => 2,
            b'6' => 3,
            _ => return Err(err(n, "a record of a type that is not known")),
        };
        if body.len() < width {
            return Err(err(n, "the record is too short for its address"));
        }
        let addr = body[..width]
            .iter()
            .fold(0u64, |a, x| a << 8 | u64::from(*x));
        let data = &body[width..];
        match kind {
            b'0' => mem.header = Some(data.to_vec()),
            b'1'..=b'3' => {
                if first_data {
                    first_data = false;
                    mem.line_len = data.len().clamp(1, 255);
                    mem.srec_kind = kind - b'0';
                }
                mem.write(addr, data);
            }
            b'7'..=b'9' => mem.start = Some(addr),
            _ => {}
        }
    }
    if !seen {
        return Err(err(1, "no records"));
    }
    Ok(mem)
}

/// Reads `bytes` as the file of `format`; a binary file is one run at address 0.
pub fn parse(format: Format, bytes: &[u8]) -> Result<Memory, ParseError> {
    match format {
        Format::Binary => Ok(Memory::from_flat(0, bytes.to_vec())),
        Format::IntelHex => parse_ihex(bytes),
        Format::SRecord => parse_srec(bytes),
    }
}

fn record(out: &mut String, prefix: &str, bytes: &[u8], sum: impl Fn(u8) -> u8) {
    out.push_str(prefix);
    for b in bytes {
        out.push_str(&format!("{b:02X}"));
    }
    out.push_str(&format!(
        "{:02X}\r\n",
        sum(bytes.iter().fold(0u8, |s, x| s.wrapping_add(*x)))
    ));
}

/// Writes the image as an Intel HEX file.
pub fn write_ihex(mem: &Memory) -> String {
    let mut out = String::new();
    let ihex_sum = |s: u8| s.wrapping_neg();
    let line_len = mem.line_len.clamp(1, 255);
    let mut window: Option<u64> = None;
    let ext_record = |out: &mut String, w: u64| {
        if mem.segmented {
            let seg = (w >> 4) as u16;
            let [a, b] = seg.to_be_bytes();
            record(out, ":", &[2, 0, 0, 2, a, b], ihex_sum);
        } else {
            let [a, b] = ((w >> 16) as u16).to_be_bytes();
            record(out, ":", &[2, 0, 0, 4, a, b], ihex_sum);
        }
    };
    for seg in &mem.segs {
        let mut at = seg.addr;
        let mut rest = &seg.data[..];
        while !rest.is_empty() {
            let w = at & !0xFFFF;
            if window != Some(w) && !(window.is_none() && w == 0) {
                ext_record(&mut out, w);
            }
            window = Some(w);
            // A record does not cross the end of its 64 KB window.
            let room = (0x1_0000 - (at - w)) as usize;
            let n = rest.len().min(line_len).min(room);
            let off = (at - w) as u16;
            let mut b = vec![n as u8, (off >> 8) as u8, off as u8, 0];
            b.extend_from_slice(&rest[..n]);
            record(&mut out, ":", &b, ihex_sum);
            at += n as u64;
            rest = &rest[n..];
        }
    }
    if let Some(start) = mem.start {
        if mem.segmented {
            let (cs, ip) = ((start >> 4) as u16, (start & 0xF) as u16);
            let mut b = vec![4, 0, 0, 3];
            b.extend_from_slice(&cs.to_be_bytes());
            b.extend_from_slice(&ip.to_be_bytes());
            record(&mut out, ":", &b, ihex_sum);
        } else {
            let mut b = vec![4, 0, 0, 5];
            b.extend_from_slice(&(start as u32).to_be_bytes());
            record(&mut out, ":", &b, ihex_sum);
        }
    }
    record(&mut out, ":", &[0, 0, 0, 1], ihex_sum);
    out
}

/// Writes the image as a Motorola S-record file (S1, S2 or S3: the narrowest that holds
/// the addresses, and not narrower than the file had).
pub fn write_srec(mem: &Memory) -> String {
    let mut out = String::new();
    let top = mem.end_addr().unwrap_or(0).max(mem.start.unwrap_or(0));
    let needed = if top <= 0x1_0000 {
        1
    } else if top <= 0x100_0000 {
        2
    } else {
        3
    };
    let kind = needed.max(mem.srec_kind).clamp(1, 3);
    let width = usize::from(kind) + 1;
    let srec_sum = |s: u8| !s;
    let line_len = mem.line_len.clamp(1, 250 - width);
    let rec = |out: &mut String, t: u8, addr: u64, data: &[u8]| {
        let w = if t == 0 { 2 } else { width };
        let mut b = vec![(w + data.len() + 1) as u8];
        b.extend_from_slice(&addr.to_be_bytes()[8 - w..]);
        b.extend_from_slice(data);
        record(out, &format!("S{t}"), &b, srec_sum);
    };
    if let Some(h) = &mem.header {
        rec(&mut out, 0, 0, &h[..h.len().min(250 - 3)]);
    }
    for seg in &mem.segs {
        for (i, chunk) in seg.data.chunks(line_len).enumerate() {
            rec(&mut out, kind, seg.addr + (i * line_len) as u64, chunk);
        }
    }
    if let Some(start) = mem.start {
        rec(&mut out, 10 - kind, start, &[]);
    }
    out
}

/// The bytes of the file that holds the image in `format`.
pub fn write(format: Format, mem: &Memory) -> Result<Vec<u8>, String> {
    Ok(match format {
        Format::Binary => mem.flatten(mem.base(), 0xFF)?,
        Format::IntelHex => write_ihex(mem).into_bytes(),
        Format::SRecord => write_srec(mem).into_bytes(),
    })
}

/// The CRC-32 (the one of zip and Ethernet) of `data`.
pub fn crc32(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    !data.iter().fold(!0u32, |c, b| {
        TABLE[((c ^ u32::from(*b)) & 0xFF) as usize] ^ (c >> 8)
    })
}

/// The sum of the bytes, modulo 2^32: the checksum many boot loaders use.
pub fn sum32(data: &[u8]) -> u32 {
    data.iter().fold(0u32, |s, b| s.wrapping_add(u32::from(*b)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const IHEX: &str = ":10010000214601360121470136007EFE09D2190140\n:100110002146017E17C20001FF5F16002148011928\n:00000001FF\n";

    #[test]
    fn intel_hex_is_read_and_written_back() {
        let m = parse_ihex(IHEX.as_bytes()).unwrap();
        assert_eq!(m.segments().len(), 1);
        assert_eq!(m.min_addr(), Some(0x100));
        assert_eq!(m.len(), 32);
        assert_eq!(m.get(0x100), Some(0x21));
        assert_eq!(m.get(0x10F), Some(0x01));
        assert_eq!(m.get(0xFF), None);
        let text = write_ihex(&m);
        assert_eq!(text.replace("\r\n", "\n"), IHEX);
        assert_eq!(parse_ihex(text.as_bytes()).unwrap(), m);
    }

    #[test]
    fn motorola_records_are_read_and_written_back() {
        let s = "S00F000068656C6C6F202020202000003C\nS11F00007C0802A6900100049421FFF07C6C1B787C8C23783C6000003863000026\nS9030000FC\n";
        let m = parse_srec(s.as_bytes()).unwrap();
        assert_eq!(m.min_addr(), Some(0));
        assert_eq!(m.len(), 0x1C);
        assert_eq!(m.start, Some(0));
        assert_eq!(m.header.as_deref(), Some(&b"hello     \0\0"[..]));
        let again = parse_srec(write_srec(&m).as_bytes()).unwrap();
        assert_eq!(again, m);
    }

    #[test]
    fn bad_records_are_told_with_their_line() {
        let e = parse_ihex(b":10010000214601360121470136007EFE09D2190141\n").unwrap_err();
        assert_eq!((e.line, e.message.as_str()), (1, "checksum does not match"));
        let e = parse_ihex(b":00000001FF\nnot a record\n:00000001FF").map(|_| ());
        assert!(e.is_ok(), "nothing after the end record is read");
        let e = parse_ihex(b"\n\nhello\n").unwrap_err();
        assert_eq!(e.line, 3);
        assert!(parse_srec(b"S1130000285F245F2212226A000424290008237C2B\n").is_err());
        assert!(parse_ihex(b"").is_err());
    }

    #[test]
    fn far_addresses_stay_apart_and_cross_64k_windows() {
        let mut m = Memory::new();
        m.write(0x0800_0000, &[1, 2, 3]);
        m.write(0x0807_F000, &[9; 40]);
        // A run across the 64 KB end of a window.
        m.write(0x0800_FFF8, &(0..20).collect::<Vec<u8>>());
        assert_eq!(m.segments().len(), 3);
        let text = write_ihex(&m);
        assert!(text.contains(":020000040800F2"), "{text}");
        let back = parse_ihex(text.as_bytes()).unwrap();
        assert_eq!(back.segments(), m.segments());
        let s = write_srec(&m);
        assert!(s.starts_with("S3"), "{s}");
        assert_eq!(parse_srec(s.as_bytes()).unwrap().segments(), m.segments());
    }

    #[test]
    fn segments_join_overwrite_and_are_found() {
        let mut m = Memory::new();
        m.write(10, &[1, 2, 3]);
        m.write(20, &[7, 7]);
        m.write(13, &[4, 5]);
        assert_eq!(m.segments().len(), 2, "touching runs are one");
        assert_eq!(m.segments()[0].data, [1, 2, 3, 4, 5]);
        m.write(11, &[0xAA]);
        assert_eq!(m.get(11), Some(0xAA));
        // A write across the gap joins everything.
        m.write(14, &[9; 7]);
        assert_eq!(m.segments().len(), 1);
        assert_eq!(m.segments()[0].addr, 10);
        assert_eq!(m.get(20), Some(9));
        assert_eq!(m.get(21), Some(7));
        assert!(m.set(12, 0x55));
        assert!(!m.set(99, 1));
        assert_eq!(m.get(12), Some(0x55));
    }

    #[test]
    fn flatten_fills_and_refuses_what_is_too_big() {
        let mut m = Memory::new();
        m.write(0x100, &[1, 2]);
        m.write(0x104, &[3]);
        assert_eq!(m.flatten(0x100, 0xFF).unwrap(), [1, 2, 0xFF, 0xFF, 3]);
        assert_eq!(m.flatten(0x102, 0).unwrap(), [0, 0, 3]);
        m.write(0x8000_0000, &[1]);
        assert!(m.flatten(0x100, 0).is_err());
        assert_eq!(Memory::new().flatten(0, 0).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn formats_are_told_by_the_content() {
        assert_eq!(sniff(IHEX.as_bytes()), Format::IntelHex);
        assert_eq!(
            sniff(b"S1130000285F245F2212226A000424290008237C2A"),
            Format::SRecord
        );
        assert_eq!(sniff(b"hello world"), Format::Binary);
        assert_eq!(sniff(&[0, 1, 2, 3]), Format::Binary);
        assert_eq!(sniff(b""), Format::Binary);
        assert_eq!(sniff(b"\xEF\xBB\xBF:00000001FF"), Format::IntelHex);
        assert_eq!(Format::of_extension("a.HEX"), Format::IntelHex);
        assert_eq!(Format::of_extension("a.s19"), Format::SRecord);
        assert_eq!(Format::of_extension("a.bin"), Format::Binary);
        assert_eq!(Format::of_extension("noext"), Format::Binary);
    }

    #[test]
    fn a_binary_file_and_the_same_in_hex_are_the_same_image() {
        let bin: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        let mut m = Memory::from_flat(0x0800_0000, bin.clone());
        m.line_len = 32;
        let hex = write(Format::IntelHex, &m).unwrap();
        let back = parse(Format::IntelHex, &hex).unwrap();
        assert_eq!(back.flatten(back.base(), 0xFF).unwrap(), bin);
        assert_eq!(write(Format::Binary, &back).unwrap(), bin);
        // The width of the lines and the start are kept.
        assert_eq!(back.line_len, 32);
        m.start = Some(0x0800_0100);
        let again = parse_ihex(write_ihex(&m).as_bytes()).unwrap();
        assert_eq!(again.start, Some(0x0800_0100));
    }

    #[test]
    fn checksums_are_the_known_ones() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
        assert_eq!(sum32(&[1, 2, 3, 250]), 256);
    }
}
