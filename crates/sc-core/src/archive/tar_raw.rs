//! A tar as the blocks it is stored in: every entry with all of its headers, so that a
//! changed archive can keep the entries it does not touch byte for byte, and a renamed one
//! can keep everything but its name. Entries are told apart, named and measured by the
//! rules of the `tar` crate, which lists and extracts them.

use super::extract::{CHUNK, carried_hr};
use super::tar_reader::TocLimits;
use super::{E_DAMAGED, E_TOO_LARGE, E_TRAILING_DATA, io_hr};
use std::io::{Read, Write};

/// Largest GNU long-name/long-link or PAX header accepted. The tar crate reads these
/// whole into memory, so a hostile size would exhaust it; real ones are a few KB.
pub(crate) const MAX_META: u64 = 1 << 20;

pub(crate) fn padded(size: u64) -> u64 {
    size.div_ceil(512).saturating_mul(512)
}

/// An octal header field as the `tar` crate reads it: up to the first NUL, whitespace
/// trimmed. None where the crate fails too.
fn octal_field(field: &[u8]) -> Option<u64> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    let text = std::str::from_utf8(&field[..end]).ok()?;
    u64::from_str_radix(text.trim(), 8).ok()
}

/// A numeric header field as the `tar` crate reads it: base-256 when the top bit is set
/// (only the last 8 bytes of a longer field count), else octal.
pub(crate) fn header_number(field: &[u8]) -> Option<u64> {
    if field.first().is_some_and(|b| b & 0x80 != 0) {
        let (mut v, rest) = if field.len() == 8 {
            (u64::from(field[0] ^ 0x80), &field[1..])
        } else {
            (0, &field[field.len().saturating_sub(8)..])
        };
        for &b in rest {
            v = (v << 8) | u64::from(b);
        }
        return Some(v);
    }
    octal_field(field)
}

/// The header block says ustar or GNU: only then does the `tar` crate treat `L`, `K` and
/// `x` entries as metadata for the next entry (and read them whole).
pub(crate) fn recognized(block: &[u8; 512]) -> bool {
    let (magic, version) = (&block[257..263], &block[263..265]);
    (magic == b"ustar\0" && version == b"00") || (magic == b"ustar " && version == b" \0")
}

pub(crate) fn checksum_ok(block: &[u8; 512]) -> bool {
    let Some(stored) = octal_field(&block[148..156]) else {
        return false;
    };
    let sum: u64 = block
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            if (148..156).contains(&i) {
                32
            } else {
                u64::from(b)
            }
        })
        .sum();
    sum == stored
}

/// The `size` record of PAX header contents ("<len> size=<n>\n" ...), read as the `tar`
/// crate reads it: records in order, the first malformed one ends the search.
pub(crate) fn pax_size(data: &[u8]) -> Option<u64> {
    for line in data.split(|&b| b == b'\n') {
        if line.is_empty() {
            return None;
        }
        let space = line.iter().position(|&b| b == b' ')?;
        let len: usize = std::str::from_utf8(&line[..space]).ok()?.parse().ok()?;
        if line.len() + 1 != len {
            return None;
        }
        let kv = &line[space + 1..];
        let eq = kv.iter().position(|&b| b == b'=')?;
        if &kv[..eq] != b"size" {
            continue;
        }
        return std::str::from_utf8(&kv[eq + 1..]).ok()?.parse().ok();
    }
    None
}

/// The records of PAX header contents, found as the `tar` crate finds a name: line by line,
/// passing over malformed ones.
fn pax_values(data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    data.split(|&b| b == b'\n')
        .take_while(|line| !line.is_empty())
        .filter_map(|line| {
            let space = line.iter().position(|&b| b == b' ')?;
            let len: usize = std::str::from_utf8(&line[..space]).ok()?.parse().ok()?;
            let kv = &line[space + 1..];
            let eq = kv.iter().position(|&b| b == b'=')?;
            (line.len() + 1 == len).then_some((&kv[..eq], &kv[eq + 1..]))
        })
}

/// The value of the record `key` of PAX header contents.
fn pax_text<'a>(data: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    pax_values(data).find(|(k, _)| *k == key).map(|(_, v)| v)
}

/// What the records of a sparse file in a PAX format say: its name, if they hold it, and its
/// size with the holes. The header's own name and size are those of the packed data.
pub(crate) struct PaxSparse {
    pub name: Option<Vec<u8>>,
    pub size: Option<u64>,
}

/// None for an entry that is not a sparse file in a PAX format.
pub(crate) fn pax_sparse<'a>(
    records: impl Iterator<Item = (&'a [u8], &'a [u8])>,
) -> Option<PaxSparse> {
    let mut found = None;
    for (key, value) in records {
        let Some(key) = key.strip_prefix(b"GNU.sparse.") else {
            continue;
        };
        let s = found.get_or_insert(PaxSparse {
            name: None,
            size: None,
        });
        match key {
            b"name" => s.name = Some(value.to_vec()),
            b"size" | b"realsize" => {
                s.size = std::str::from_utf8(value).ok().and_then(|v| v.parse().ok());
            }
            _ => {}
        }
    }
    found
}

/// The key of a PAX record and the whole record.
type PaxRecord<'a> = (&'a [u8], &'a [u8]);

/// The records of PAX header contents by their declared lengths (a value may hold line
/// breaks), as (key, whole record); and what is left after the last well-formed one.
fn pax_records(mut data: &[u8]) -> (Vec<PaxRecord<'_>>, &[u8]) {
    let mut out = Vec::new();
    while let Some(space) = data.iter().position(|&b| b == b' ') {
        let len = std::str::from_utf8(&data[..space])
            .ok()
            .and_then(|s| s.parse::<usize>().ok());
        let Some(record) = len.and_then(|n| data.get(..n)) else {
            break;
        };
        if record.len() < space + 2 || record[record.len() - 1] != b'\n' {
            break;
        }
        let Some(eq) = record[space + 1..].iter().position(|&b| b == b'=') else {
            break;
        };
        out.push((&record[space + 1..space + 1 + eq], record));
        data = &data[record.len()..];
    }
    (out, data)
}

/// The PAX record `key`=`value`, its length (which counts itself) in front.
fn pax_record(key: &[u8], value: &[u8]) -> Vec<u8> {
    let body = key.len() + value.len() + 3; // space, `=`, line break
    let mut len = body + 1;
    while body + len.to_string().len() != len {
        len = body + len.to_string().len();
    }
    let mut out = format!("{len} ").into_bytes();
    out.extend_from_slice(key);
    out.push(b'=');
    out.extend_from_slice(value);
    out.push(b'\n');
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Dir,
    Symlink,
    HardLink,
    /// A device, FIFO or other entry the listing leaves out.
    Special,
    /// A global PAX header or a stray metadata header: no entry, but kept in its place.
    Global,
}

/// One entry: everything before its data, and how much data follows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    /// Every block before the data: long-name and PAX headers with their contents, the
    /// main header, GNU sparse extension blocks.
    pub head: Vec<u8>,
    pub name: Vec<u8>,
    /// The target of a symbolic or hard link.
    pub link: Vec<u8>,
    pub kind: Kind,
    /// The length of the data as stored, padding included.
    pub data: u64,
}

/// Whose an entry is and what they may do with it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Owner {
    /// The permission bits; None: what a new file gets.
    pub mode: Option<u32>,
    pub uid: u64,
    pub gid: u64,
    pub user: Vec<u8>,
    pub group: Vec<u8>,
}

impl Item {
    /// The owner in the main header, or in PAX records, which come first.
    pub(crate) fn owner(&self) -> Owner {
        let mut at = 0;
        let mut pax: &[u8] = &[];
        while let Some(b) = self.head.get(at..at + 512) {
            let block: &[u8; 512] = b.try_into().expect("512 bytes");
            if !matches!(b[156], b'L' | b'K' | b'x') || !recognized(block) {
                break;
            }
            let size = header_number(&b[124..136]).unwrap_or(0);
            if b[156] == b'x' {
                let end = (at + 512 + size as usize).min(self.head.len());
                pax = &self.head[at + 512..end];
            }
            at += 512 + padded(size) as usize;
        }
        let Some(b) = self.head.get(at..at + 512) else {
            return Owner::default();
        };
        let id = |key: &[u8], field: &[u8]| {
            pax_text(pax, key)
                .and_then(|v| std::str::from_utf8(v).ok()?.parse().ok())
                .or_else(|| header_number(field))
                .unwrap_or(0)
        };
        let name = |key: &[u8], field: &[u8]| match pax_text(pax, key) {
            Some(v) => v.to_vec(),
            // Headers before ustar have no names.
            None if &b[257..262] == b"ustar" => until_nul(field).to_vec(),
            None => Vec::new(),
        };
        Owner {
            mode: header_number(&b[100..108]).map(|m| (m & 0o7777) as u32),
            uid: id(b"uid", &b[108..116]),
            gid: id(b"gid", &b[116..124]),
            user: name(b"uname", &b[265..297]),
            group: name(b"gname", &b[297..329]),
        }
    }
}

/// `header` with `owner` in it. A name longer than its field is left out: the number counts.
pub(crate) fn set_owner(header: &mut tar::Header, owner: &Owner, read_only: bool) {
    if let Some(mode) = owner.mode {
        header.set_mode(if read_only { mode & !0o222 } else { mode });
    }
    header.set_uid(owner.uid);
    header.set_gid(owner.gid);
    let b = header.as_mut_bytes();
    for (name, field) in [(&owner.user, 265..297), (&owner.group, 297..329)] {
        if name.len() < field.len() {
            b[field][..name.len()].copy_from_slice(name);
        }
    }
}

fn until_nul(field: &[u8]) -> &[u8] {
    &field[..field.iter().position(|&b| b == 0).unwrap_or(field.len())]
}

/// The name in a main header, the ustar prefix included.
fn header_name(b: &[u8]) -> Vec<u8> {
    let name = until_nul(&b[..100]);
    let prefix = until_nul(&b[345..500]);
    if &b[257..265] != b"ustar\x0000" || prefix.is_empty() {
        return name.to_vec();
    }
    [prefix, b"/", name].concat()
}

/// The contents of a GNU long-name header without its closing NUL.
fn long_text(data: &[u8]) -> Vec<u8> {
    data.strip_suffix(&[0]).unwrap_or(data).to_vec()
}

/// The most header blocks one entry may have (a sparse file's map is in them).
const MAX_HEAD: usize = 64 << 20;

/// An input that may jump over data nobody wants.
pub(crate) trait Skip: Read {
    /// Jumps over the next `n` bytes; false if it cannot, and they must be read.
    fn skip(&mut self, _n: u64) -> std::io::Result<bool> {
        Ok(false)
    }
}

impl Skip for &[u8] {}

/// Reads a tar from its start, entry by entry: `next`, then `copy_data` or `skip_data`
/// (`next` skips data nobody asked for).
pub(crate) struct Walk<R> {
    inner: R,
    /// Data of the last item not read yet.
    left: u64,
    ended: bool,
    limits: TocLimits,
    entries: u64,
    bytes: u64,
    buf: Vec<u8>,
}

/// What a failed read of the archive means: the code it carries or the disk's, else damage.
fn read_hr(e: &std::io::Error) -> i32 {
    carried_hr(e).unwrap_or_else(|| match e.raw_os_error() {
        Some(_) => io_hr(e),
        None => E_DAMAGED,
    })
}

/// What a failed write means: the code it carries or the disk's.
pub(crate) fn write_hr(e: &std::io::Error) -> i32 {
    carried_hr(e).unwrap_or_else(|| io_hr(e))
}

impl<R: Skip> Walk<R> {
    pub(crate) fn new(inner: R) -> Walk<R> {
        Walk {
            inner,
            left: 0,
            ended: false,
            limits: super::tar_reader::TOC_LIMITS,
            entries: 0,
            bytes: 0,
            buf: vec![0; CHUNK],
        }
    }

    /// Fills `buf`; false at the end of the input. Ending part way is damage.
    fn block(&mut self, buf: &mut [u8]) -> Result<bool, i32> {
        let mut n = 0;
        while n < buf.len() {
            match self.inner.read(&mut buf[n..]) {
                Ok(0) if n == 0 => return Ok(false),
                Ok(0) => return Err(E_DAMAGED),
                Ok(k) => n += k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(read_hr(&e)),
            }
        }
        Ok(true)
    }

    /// Appends the next `len` bytes (padded to blocks) to `head`.
    fn append(&mut self, head: &mut Vec<u8>, len: u64) -> Result<(), i32> {
        let at = head.len();
        head.resize(at + padded(len) as usize, 0);
        if len > 0 && !self.block(&mut head[at..])? {
            return Err(E_DAMAGED);
        }
        Ok(())
    }

    /// The next entry, or None at the end marker (a zero block) or at the end of the input.
    pub(crate) fn next(&mut self) -> Result<Option<Item>, i32> {
        self.skip_data()?;
        if self.ended {
            return Ok(None);
        }
        let mut head = Vec::new();
        let (mut long_name, mut long_link) = (None, None);
        let mut pax: Option<Vec<u8>> = None;
        loop {
            let mut b = [0u8; 512];
            if !self.block(&mut b)? || b.iter().all(|&x| x == 0) {
                self.ended = true;
                // Metadata for an entry that does not come is damage.
                return if head.is_empty() {
                    Ok(None)
                } else {
                    Err(E_DAMAGED)
                };
            }
            if !checksum_ok(&b) {
                return Err(E_DAMAGED);
            }
            let mut size = header_number(&b[124..136]).ok_or(E_DAMAGED)?;
            let kind = b[156];
            let meta = matches!(kind, b'L' | b'K' | b'x' | b'g');
            if meta && size > MAX_META {
                return Err(E_DAMAGED);
            }
            head.extend_from_slice(&b);
            if meta && kind != b'g' && recognized(&b) {
                let at = head.len();
                self.append(&mut head, size)?;
                let data = &head[at..at + size as usize];
                let slot = match kind {
                    b'L' => &mut long_name,
                    b'K' => &mut long_link,
                    _ => &mut pax,
                };
                if slot.replace(data.to_vec()).is_some() {
                    return Err(E_DAMAGED); // two for one entry
                }
                continue;
            }
            let pax = pax.as_deref();
            if meta {
                self.append(&mut head, size)?;
                size = 0;
            } else if let Some(s) = pax.and_then(pax_size) {
                size = s;
            }
            if kind == b'S' {
                let mut more = b[482] == 1;
                while more {
                    if head.len() > MAX_HEAD {
                        return Err(E_TOO_LARGE);
                    }
                    let at = head.len();
                    self.append(&mut head, 512)?;
                    more = head[at + 504] == 1;
                }
            }
            let name = match (&long_name, pax.and_then(|p| pax_text(p, b"path"))) {
                (Some(l), _) => long_text(l),
                (None, Some(p)) => p.to_vec(),
                _ => header_name(&b),
            };
            let name = pax
                .and_then(|p| pax_sparse(pax_values(p)))
                .and_then(|s| s.name)
                .unwrap_or(name);
            let link = match (&long_link, pax.and_then(|p| pax_text(p, b"linkpath"))) {
                (Some(l), _) => long_text(l),
                (None, Some(p)) => p.to_vec(),
                _ => until_nul(&b[157..257]).to_vec(),
            };
            let kind = match kind {
                0 | b'0' | b'7' | b'S' => Kind::File,
                b'5' => Kind::Dir,
                b'2' => Kind::Symlink,
                b'1' => Kind::HardLink,
                _ if meta => Kind::Global,
                _ => Kind::Special,
            };
            self.entries += 1;
            self.bytes = self.bytes.saturating_add((name.len() + link.len()) as u64);
            if self.entries > self.limits.entries || self.bytes > self.limits.bytes {
                return Err(E_TOO_LARGE);
            }
            // Past any file: the reads that follow end in damage, as they should.
            self.left = padded(size);
            return Ok(Some(Item {
                head,
                name,
                link,
                kind,
                data: self.left,
            }));
        }
    }

    /// Writes the rest of the last item's data to `out`.
    pub(crate) fn copy_data(&mut self, out: &mut dyn Write) -> Result<(), i32> {
        while self.left > 0 {
            let want = self.left.min(CHUNK as u64) as usize;
            match self.inner.read(&mut self.buf[..want]) {
                Ok(0) => return Err(E_DAMAGED),
                Ok(n) => {
                    out.write_all(&self.buf[..n]).map_err(|e| write_hr(&e))?;
                    self.left -= n as u64;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(read_hr(&e)),
            }
        }
        Ok(())
    }

    pub(crate) fn skip_data(&mut self) -> Result<(), i32> {
        if self.left > 0 && self.inner.skip(self.left).map_err(|e| read_hr(&e))? {
            self.left = 0;
        }
        self.copy_data(&mut std::io::sink())
    }

    /// Reads what is left after the last entry and gives the input back:
    /// `E_TRAILING_DATA` if there is anything but zeros.
    pub(crate) fn finish(mut self) -> Result<R, i32> {
        while self.next()?.is_some() {}
        loop {
            match self.inner.read(&mut self.buf) {
                Ok(0) => return Ok(self.inner),
                Ok(n) if self.buf[..n].iter().all(|&b| b == 0) => {}
                Ok(_) => return Err(E_TRAILING_DATA),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(read_hr(&e)),
            }
        }
    }
}

/// Which text of an entry `with_text` replaces.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Text {
    Name,
    Link,
}

/// The head of `item` under the name `name`; all else in it stays.
pub(crate) fn with_name(item: &Item, name: &[u8]) -> Vec<u8> {
    with_text(&item.head, Text::Name, name)
}

/// The head of `item` with the link target `link`; all else in it stays.
pub(crate) fn with_link(item: &Item, link: &[u8]) -> Vec<u8> {
    with_text(&item.head, Text::Link, link)
}

/// The head of a new entry: `header` (its name and checksum unset) under `name`.
pub(crate) fn new_head(header: &tar::Header, name: &[u8]) -> Vec<u8> {
    with_text(header.as_bytes(), Text::Name, name)
}

fn set_checksum(b: &mut [u8]) {
    b[148..156].fill(b' ');
    let sum: u32 = b.iter().map(|&x| u32::from(x)).sum();
    b[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
}

/// `head`'s metadata entry `b` (header and contents) with the contents `data`.
fn meta_entry(b: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = b[..512].to_vec();
    out[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
    set_checksum(&mut out);
    out.extend_from_slice(data);
    out.resize(512 + padded(data.len() as u64) as usize, 0);
    out
}

/// A GNU long-name (`L`) or long-link (`K`) entry for `text`.
fn long_entry(kind: u8, text: &[u8]) -> Vec<u8> {
    let mut b = [0u8; 512];
    b[..13].copy_from_slice(b"././@LongLink");
    b[100..108].copy_from_slice(b"0000644\0");
    b[108..116].copy_from_slice(b"0000000\0");
    b[116..124].copy_from_slice(b"0000000\0");
    b[136..148].copy_from_slice(b"00000000000\0");
    b[156] = kind;
    b[257..265].copy_from_slice(b"ustar  \0");
    meta_entry(&b, &[text, &[0]].concat())
}

/// `text` cut to 100 bytes, not in the middle of a character.
fn cut(text: &[u8]) -> &[u8] {
    if text.len() <= 100 {
        return text;
    }
    let mut n = 100;
    while n > 96 && text[n] & 0xC0 == 0x80 {
        n -= 1;
    }
    &text[..n]
}

fn with_text(head: &[u8], which: Text, text: &[u8]) -> Vec<u8> {
    let (long, key, field) = match which {
        Text::Name => (b'L', &b"path"[..], 0..100),
        Text::Link => (b'K', &b"linkpath"[..], 157..257),
    };
    let mut out = Vec::with_capacity(head.len() + 1024);
    let mut at = 0;
    let mut has_pax = false;
    // The metadata in front of the main header.
    while let Some(b) = head.get(at..at + 512) {
        let block: &[u8; 512] = b.try_into().expect("512 bytes");
        if !matches!(b[156], b'L' | b'K' | b'x') || !recognized(block) {
            break;
        }
        let size = header_number(&b[124..136]).unwrap_or(0);
        let end = (at + 512 + padded(size) as usize).min(head.len());
        let entry = &head[at..end];
        at = end;
        if b[156] == b'x' {
            has_pax = true;
            let data = &entry[512..(512 + size as usize).min(entry.len())];
            let (records, rest) = pax_records(data);
            let mut new = pax_record(key, text);
            for (k, record) in records {
                if k == key {
                    continue;
                }
                // The real name of a sparse file in the PAX formats, beside `path`.
                if which == Text::Name && k == b"GNU.sparse.name" {
                    new.extend(pax_record(k, text));
                } else {
                    new.extend_from_slice(record);
                }
            }
            new.extend_from_slice(rest);
            out.extend(meta_entry(entry, &new));
        } else if b[156] != long {
            out.extend_from_slice(entry);
        }
    }
    if !has_pax && text.len() > 100 {
        out.extend(long_entry(long, text));
    }
    let main = out.len();
    out.extend_from_slice(&head[at..]);
    let b = &mut out[main..main + 512];
    let short = cut(text);
    b[field.clone()].fill(0);
    b[field.start..field.start + short.len()].copy_from_slice(short);
    if which == Text::Name && &b[257..265] == b"ustar\x0000" {
        // star keeps dates in the last bytes of the prefix.
        let end = if &b[508..512] == b"tar\0" { 476 } else { 500 };
        b[345..end].fill(0);
    }
    set_checksum(b);
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::archive::index::tests::tar_tree;
    use tar::EntryType as T;

    /// Every item of a tar, with its data.
    pub(crate) fn items(tar: &[u8]) -> Vec<(Item, Vec<u8>)> {
        let mut w = Walk::new(tar);
        let mut out = Vec::new();
        while let Some(i) = w.next().unwrap() {
            let mut data = Vec::new();
            w.copy_data(&mut data).unwrap();
            out.push((i, data));
        }
        w.finish().unwrap();
        out
    }

    pub(crate) fn header(kind: T, magic: &str, size: u64) -> tar::Header {
        let mut h = match magic {
            "ustar" => tar::Header::new_ustar(),
            "gnu" => tar::Header::new_gnu(),
            _ => tar::Header::new_old(),
        };
        h.set_entry_type(kind);
        h.set_mode(0o755);
        h.set_uid(1000);
        h.set_gid(1001);
        if magic != "old" {
            h.set_username("stas").unwrap();
            h.set_groupname("users").unwrap();
        }
        h.set_mtime(1_700_000_123);
        h.set_size(size);
        h
    }

    /// The blocks of an entry named `name` (100 bytes at most) with its header and data.
    pub(crate) fn raw(mut h: tar::Header, name: &str, data: &[u8]) -> Vec<u8> {
        h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        h.set_cksum();
        let mut v = h.as_bytes().to_vec();
        v.extend_from_slice(data);
        v.resize(512 + data.len().div_ceil(512) * 512, 0);
        v
    }

    pub(crate) fn pax(records: &[(&str, &str)]) -> Vec<u8> {
        let body: Vec<u8> = records
            .iter()
            .flat_map(|(k, v)| pax_record(k.as_bytes(), v.as_bytes()))
            .collect();
        raw(
            header(T::XHeader, "ustar", body.len() as u64),
            "PaxHeaders/x",
            &body,
        )
    }

    pub(crate) fn global() -> Vec<u8> {
        let body = pax_record(b"comment", b"0123456789abcdef");
        raw(
            header(T::XGlobalHeader, "ustar", body.len() as u64),
            "pax_global_header",
            &body,
        )
    }

    pub(crate) fn end() -> Vec<u8> {
        vec![0; 1024]
    }

    fn file(magic: &str, name: &str, data: &[u8]) -> Vec<u8> {
        raw(header(T::Regular, magic, data.len() as u64), name, data)
    }

    fn sparse() -> Vec<u8> {
        // One 512-byte piece at the end of a 1 MB hole; an extension block follows.
        let mut h = header(T::GNUSparse, "gnu", 512);
        let g = h.as_gnu_mut().unwrap();
        g.set_is_extended(true);
        g.realsize.copy_from_slice(b"00004001000\0"); // 1 MiB + 512
        let mut b = h.as_bytes().to_vec();
        b[..6].copy_from_slice(b"sparse");
        set_checksum(&mut b);
        let mut ext = vec![0u8; 512];
        ext[..12].copy_from_slice(b"00004000000\0");
        ext[12..24].copy_from_slice(b"00000001000\0");
        b.extend(ext);
        b.extend(vec![7u8; 512]);
        b
    }

    /// Tars of every kind the reader meets.
    fn samples() -> Vec<(&'static str, Vec<u8>)> {
        let long = format!("dir/{}.txt", "n".repeat(180));
        let mut gnu = tar::Builder::new(Vec::new());
        let mut h = header(T::Regular, "gnu", 3);
        gnu.append_data(&mut h, &long, &b"abc"[..]).unwrap();
        let mut h = header(T::Symlink, "gnu", 0);
        gnu.append_link(&mut h, "sym", &long).unwrap();
        let mut h = header(T::Link, "gnu", 0);
        gnu.append_link(&mut h, "hard", &long).unwrap();
        let mut ustar = tar::Builder::new(Vec::new());
        let mut h = header(T::Regular, "ustar", 3);
        let prefixed = format!("{}/{}", "p".repeat(90), "q".repeat(60));
        h.set_path(&prefixed).unwrap();
        h.set_cksum();
        ustar.append(&h, &b"abc"[..]).unwrap();
        let join = |parts: &[Vec<u8>]| parts.concat();
        vec![
            ("tree", tar_tree()),
            ("gnu long names", gnu.into_inner().unwrap()),
            ("ustar prefix", ustar.into_inner().unwrap()),
            (
                "pax name and size",
                join(&[
                    pax(&[
                        ("mtime", "1.5"),
                        ("path", "Привет/мир.txt"),
                        ("size", "700"),
                    ]),
                    raw(header(T::Regular, "ustar", 0), "short", &[5; 700]),
                    pax(&[("linkpath", "Привет/мир.txt"), ("path", "l")]),
                    raw(header(T::Symlink, "ustar", 0), "l", &[]),
                    end(),
                ]),
            ),
            (
                "sparse",
                join(&[sparse(), file("gnu", "after", b"x"), end()]),
            ),
            ("old", join(&[file("old", "v7.txt", b"old"), end()])),
            (
                "fifo",
                join(&[raw(header(T::Fifo, "ustar", 0), "pipe", &[]), end()]),
            ),
            ("global", join(&[global(), file("ustar", "a", b"a"), end()])),
            ("no end marker", file("ustar", "a", b"a")),
            ("empty", end()),
            ("nothing", Vec::new()),
        ]
    }

    #[test]
    fn walk_agrees_with_the_tar_crate() {
        for (what, tar) in samples() {
            let ours: Vec<_> = items(&tar)
                .into_iter()
                .map(|(i, d)| (i.name, i.link, i.kind, d.len() as u64))
                .collect();
            let mut a = tar::Archive::new(&tar[..]);
            let theirs: Vec<_> = a
                .entries()
                .unwrap()
                .map(|e| {
                    let e = e.unwrap();
                    let ty = e.header().entry_type();
                    let kind = match ty {
                        T::Regular | T::Continuous | T::GNUSparse => Kind::File,
                        T::Directory => Kind::Dir,
                        T::Symlink => Kind::Symlink,
                        T::Link => Kind::HardLink,
                        T::XGlobalHeader => Kind::Global,
                        _ => Kind::Special,
                    };
                    let size = match ty {
                        T::GNUSparse => 512,
                        T::XGlobalHeader => 0,
                        _ => e.size().div_ceil(512) * 512,
                    };
                    let link = e.link_name_bytes().unwrap_or_default().into_owned();
                    (e.path_bytes().into_owned(), link, kind, size)
                })
                .collect();
            assert_eq!(ours, theirs, "{what}");
        }
    }

    #[test]
    fn copying_every_item_gives_the_same_bytes() {
        for (what, tar) in samples() {
            let mut out = Vec::new();
            for (i, d) in items(&tar) {
                out.extend(i.head);
                out.extend(d);
            }
            assert_eq!(out, tar[..out.len()], "{what}");
            assert!(tar[out.len()..].iter().all(|&b| b == 0), "{what}");
        }
    }

    /// Everything of the single entry of `tar` but the name.
    type Rest = (u32, u64, u64, u64, Vec<u8>, Vec<u8>, Vec<(String, Vec<u8>)>);

    fn read_one(tar: &[u8]) -> (Vec<u8>, Vec<u8>, Rest) {
        let mut a = tar::Archive::new(tar);
        let mut e = a.entries().unwrap().next().unwrap().unwrap();
        let records = e
            .pax_extensions()
            .unwrap()
            .into_iter()
            .flatten()
            .map(|r| r.unwrap())
            .map(|r| (r.key().unwrap().to_string(), r.value_bytes().to_vec()))
            .filter(|(k, _)| k != "path" && k != "linkpath")
            .collect();
        let h = e.header().clone();
        (
            e.path_bytes().into_owned(),
            e.link_name_bytes().unwrap_or_default().into_owned(),
            (
                h.mode().unwrap(),
                h.uid().unwrap(),
                h.gid().unwrap(),
                h.mtime().unwrap(),
                h.username_bytes().unwrap_or_default().to_vec(),
                h.groupname_bytes().unwrap_or_default().to_vec(),
                records,
            ),
        )
    }

    fn heads(kind: T, link: &str) -> Vec<(&'static str, Vec<u8>)> {
        let of = |magic| {
            let mut h = header(kind, magic, 0);
            if !link.is_empty() {
                h.set_link_name(link).unwrap();
            }
            h
        };
        let mut gnu = tar::Builder::new(Vec::new());
        let mut h = of("gnu");
        gnu.append_data(&mut h, "o".repeat(130), std::io::empty())
            .unwrap();
        let mut gnu = gnu.into_inner().unwrap();
        gnu.truncate(gnu.len() - 1024);
        let mut prefixed = of("ustar");
        prefixed
            .set_path(format!("{}/{}", "p".repeat(90), "q".repeat(60)))
            .unwrap();
        prefixed.set_cksum();
        vec![
            ("ustar", raw(of("ustar"), "a.txt", &[])),
            ("ustar prefix", prefixed.as_bytes().to_vec()),
            ("gnu", raw(of("gnu"), "a.txt", &[])),
            ("gnu long", gnu),
            ("old", raw(of("old"), "a.txt", &[])),
            (
                "pax",
                [
                    pax(&[
                        ("SCHILY.xattr.user.x", "one\ntwo"),
                        ("mtime", "1700000123.5"),
                    ]),
                    raw(of("ustar"), "a.txt", &[]),
                ]
                .concat(),
            ),
            (
                "pax path",
                [
                    pax(&[("path", "old name"), ("mtime", "1700000123.5")]),
                    raw(of("ustar"), "a.txt", &[]),
                ]
                .concat(),
            ),
        ]
    }

    fn new_names() -> [String; 4] {
        [
            "b/new.txt".into(),
            format!("d/{}", "x".repeat(150)),
            format!("{}.txt", "ж".repeat(70)),
            "y".repeat(100),
        ]
    }

    /// The records of the PAX header in `head`, whole, but for `path` and `linkpath`.
    fn kept_records(head: &[u8]) -> Vec<Vec<u8>> {
        if head[156] != b'x' {
            return Vec::new();
        }
        let size = header_number(&head[124..136]).unwrap() as usize;
        let (records, rest) = pax_records(&head[512..512 + size]);
        assert!(rest.is_empty());
        records
            .into_iter()
            .filter(|(k, _)| *k != b"path" && *k != b"linkpath")
            .map(|(_, r)| r.to_vec())
            .collect()
    }

    #[test]
    fn with_name_changes_only_the_name() {
        for (what, head) in heads(T::Regular, "") {
            for name in new_names() {
                let (item, _) = items(&head).remove(0);
                let new = with_name(&item, name.as_bytes());
                assert_eq!(kept_records(&new), kept_records(&head), "{what}");
                // The crate cannot read a record with a line break: compare without it.
                if what == "pax" {
                    let i = items(&new).remove(0).0;
                    assert_eq!(i.name, name.as_bytes(), "{what}");
                    continue;
                }
                let (got, _, rest) = read_one(&new);
                assert_eq!(String::from_utf8(got).unwrap(), name, "{what}");
                assert_eq!(rest, read_one(&head).2, "{what}");
                assert_eq!(items(&new).remove(0).0.name, name.as_bytes(), "{what}");
            }
        }
    }

    #[test]
    fn with_link_changes_only_the_target() {
        for (what, head) in heads(T::Link, "target.txt") {
            for link in new_names() {
                let (item, _) = items(&head).remove(0);
                assert_eq!(item.link, b"target.txt");
                let new = with_link(&item, link.as_bytes());
                assert_eq!(kept_records(&new), kept_records(&head), "{what}");
                let i = items(&new).remove(0).0;
                assert_eq!(
                    (&i.name, i.link.as_slice()),
                    (&item.name, link.as_bytes()),
                    "{what}"
                );
                if what != "pax" {
                    let (name, got, rest) = read_one(&new);
                    assert_eq!((name, got), (item.name, link.into_bytes()), "{what}");
                    assert_eq!(rest, read_one(&head).2, "{what}");
                }
            }
        }
    }

    #[test]
    fn a_pax_sparse_file_is_renamed_in_both_records() {
        let head = [
            pax(&[("GNU.sparse.major", "1"), ("GNU.sparse.name", "big")]),
            raw(header(T::Regular, "ustar", 0), "GNUSparseFile.0/big", &[]),
        ]
        .concat();
        let new = with_name(&items(&head).remove(0).0, b"new");
        let size = header_number(&new[124..136]).unwrap() as usize;
        let data = &new[512..512 + size];
        assert_eq!(pax_text(data, b"path"), Some(&b"new"[..]));
        assert_eq!(pax_text(data, b"GNU.sparse.name"), Some(&b"new"[..]));
        assert_eq!(pax_text(data, b"GNU.sparse.major"), Some(&b"1"[..]));
    }

    #[test]
    fn trailing_data_is_reported() {
        let end_of = |tar: &[u8]| Walk::new(tar).finish().map(|_| ());
        let mut tar = tar_tree();
        assert_eq!(end_of(&tar), Ok(()));
        tar.extend([0; 5000]);
        assert_eq!(end_of(&tar), Ok(()));
        tar.push(1);
        assert_eq!(end_of(&tar), Err(E_TRAILING_DATA));
        let two = [tar_tree(), tar_tree()].concat();
        assert_eq!(end_of(&two), Err(E_TRAILING_DATA));
    }

    #[test]
    fn a_cut_tar_is_damaged() {
        let tar = tar_tree();
        // In a header, in the data, in the padding; between entries it is just an end.
        for len in [100, 512 + 3, 512 + 100, 1024 + 511] {
            assert_eq!(
                Walk::new(&tar[..len]).finish().map(|_| ()),
                Err(E_DAMAGED),
                "{len}"
            );
        }
        assert!(Walk::new(&tar[..1024]).finish().is_ok());
        let only_pax = pax(&[("path", "x")]);
        assert_eq!(
            Walk::new(&only_pax[..]).finish().map(|_| ()),
            Err(E_DAMAGED)
        );
    }

    #[test]
    fn an_oversized_meta_header_is_damaged() {
        for kind in [T::XHeader, T::GNULongName, T::XGlobalHeader] {
            let mut h = header(kind, "gnu", MAX_META + 1);
            h.set_cksum();
            assert_eq!(
                Walk::new(&h.as_bytes()[..]).next(),
                Err(E_DAMAGED),
                "{kind:?}"
            );
        }
    }
}
