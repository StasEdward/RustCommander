//! Catalogue reader for tar archives, plain or compressed with gzip, bzip2 or xz.

use super::index::{Locator, RawEntry, RawKind};
use super::{E_DAMAGED, E_TOO_LARGE, Format, io_hr, open_read};
use crate::copy::file::E_ABORTED;
use crate::path::WPath;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};

/// The decompressed tar stream of an archive file, behind a `HeaderGuard`.
pub(crate) fn open_stream(path: &WPath, format: Format) -> Result<Box<dyn Read>, i32> {
    let file = BufReader::new(open_read(path).map_err(|e| io_hr(&e))?);
    Ok(match format {
        Format::TarGz => Box::new(HeaderGuard::new(flate2::read::GzDecoder::new(file))),
        Format::TarBz2 => Box::new(HeaderGuard::new(bzip2::read::BzDecoder::new(file))),
        Format::TarXz => Box::new(HeaderGuard::new(lzma_rust2::XzReader::new(file, false))),
        _ => Box::new(HeaderGuard::new(file)),
    })
}

#[cfg(test)]
thread_local! {
    /// Bytes this thread read from plain tar files while listing them.
    static PLAIN_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A plain tar file being listed: the `tar` crate seeks over each entry's data instead of
/// reading it, so listing reads only the headers. A seek past the end of the file fails
/// as damage, as reading the missing data would: a tar cut short is still reported.
struct PlainTar {
    file: BufReader<std::fs::File>,
    len: u64,
    pos: u64,
}

impl PlainTar {
    fn open(path: &WPath) -> Result<PlainTar, i32> {
        let file = open_read(path).map_err(|e| io_hr(&e))?;
        let len = file.metadata().map_err(|e| io_hr(&e))?.len();
        Ok(PlainTar {
            file: BufReader::new(file),
            len,
            pos: 0,
        })
    }
}

impl Read for PlainTar {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.file.read(buf)?;
        self.pos += n as u64;
        #[cfg(test)]
        PLAIN_READ.with(|c| c.set(c.get() + n as u64));
        Ok(n)
    }
}

impl Seek for PlainTar {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let target = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
        };
        let Some(target) = target.filter(|&t| t <= self.len) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "tar data runs past the end of the file",
            ));
        };
        // Relative, so a short hop stays inside the buffer.
        let delta = i64::try_from(i128::from(target) - i128::from(self.pos))
            .map_err(|_| std::io::Error::other("tar seek out of range"))?;
        self.file.seek_relative(delta)?;
        self.pos = target;
        Ok(target)
    }
}

/// Largest GNU long-name/long-link or PAX header accepted. The tar crate reads these
/// whole into memory, so a hostile size would exhaust it; real ones are a few KB.
const MAX_META: u64 = 1 << 20;

/// Watches the tar headers going past and fails the stream (as damage) on a metadata
/// header larger than `MAX_META`. It follows the stream block by block the way the `tar`
/// crate does: data lengths come from each header, read with the crate's own rules, a PAX
/// `size=` record applies to the next entry, and GNU sparse extension blocks are skipped.
/// It fails closed: a header it cannot verify fails the stream, so it can never lose step
/// with the crate and stop checking.
pub(crate) struct HeaderGuard<R> {
    inner: R,
    block: [u8; 512],
    fill: usize,
    /// Data bytes (padded to blocks) still to pass before the next header.
    skip: u64,
    /// Data to skip once the GNU sparse extension blocks are done.
    after_sparse: u64,
    in_sparse_ext: bool,
    /// Contents of the PAX header being read, and how much of it is left.
    pax: Option<Vec<u8>>,
    pax_left: u64,
    /// A PAX size for the next entry.
    next_size: Option<u64>,
}

fn padded(size: u64) -> u64 {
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
fn header_number(field: &[u8]) -> Option<u64> {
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
fn recognized(block: &[u8; 512]) -> bool {
    let (magic, version) = (&block[257..263], &block[263..265]);
    (magic == b"ustar\0" && version == b"00") || (magic == b"ustar " && version == b" \0")
}

fn checksum_ok(block: &[u8; 512]) -> bool {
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
fn pax_size(data: &[u8]) -> Option<u64> {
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

impl<R: Read> HeaderGuard<R> {
    pub(crate) fn new(inner: R) -> Self {
        HeaderGuard {
            inner,
            block: [0; 512],
            fill: 0,
            skip: 0,
            after_sparse: 0,
            in_sparse_ext: false,
            pax: None,
            pax_left: 0,
            next_size: None,
        }
    }

    fn on_block(&mut self) -> std::io::Result<()> {
        let damaged = |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, what);
        let b = &self.block;
        if self.in_sparse_ext {
            self.in_sparse_ext = b[504] == 1;
            if !self.in_sparse_ext {
                self.skip = self.after_sparse;
            }
            return Ok(());
        }
        if b.iter().all(|&x| x == 0) {
            return Ok(()); // end-of-archive blocks
        }
        if !checksum_ok(b) {
            return Err(damaged("tar header checksum mismatch"));
        }
        let Some(mut size) = header_number(&b[124..136]) else {
            return Err(damaged("tar header size unreadable"));
        };
        match b[156] {
            kind @ (b'L' | b'K' | b'x' | b'g') => {
                let metadata = recognized(b) && kind != b'g';
                if (metadata || kind == b'g') && size > MAX_META {
                    return Err(damaged("tar metadata header too large"));
                }
                if !metadata {
                    // Handed out as an entry of its own: a pending PAX size is spent.
                    self.next_size = None;
                } else if kind == b'x' {
                    self.pax = Some(Vec::new());
                    self.pax_left = size;
                    if size == 0 {
                        self.end_pax();
                    }
                }
                self.skip = padded(size);
            }
            kind => {
                if let Some(s) = self.next_size.take() {
                    size = s;
                }
                if kind == b'S' && b[482] == 1 {
                    self.in_sparse_ext = true;
                    self.after_sparse = padded(size);
                } else {
                    self.skip = padded(size);
                }
            }
        }
        Ok(())
    }

    fn end_pax(&mut self) {
        if let Some(data) = self.pax.take()
            && let Some(s) = pax_size(&data)
        {
            self.next_size = Some(s);
        }
    }
}

impl<R: Read> Read for HeaderGuard<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        let mut i = 0;
        while i < n {
            if self.skip > 0 {
                let k = (self.skip.min((n - i) as u64)) as usize;
                if self.pax_left > 0
                    && let Some(p) = self.pax.as_mut()
                {
                    let take = (self.pax_left.min(k as u64)) as usize;
                    p.extend_from_slice(&buf[i..i + take]);
                    self.pax_left -= take as u64;
                }
                self.skip -= k as u64;
                i += k;
                if self.skip == 0 && self.pax.is_some() {
                    self.end_pax();
                }
                continue;
            }
            let k = (512 - self.fill).min(n - i);
            self.block[self.fill..self.fill + k].copy_from_slice(&buf[i..i + k]);
            self.fill += k;
            i += k;
            if self.fill == 512 {
                self.fill = 0;
                self.on_block()?;
            }
        }
        Ok(n)
    }
}

/// Seeking, for a plain tar being listed: the `tar` crate seeks only forward, from the
/// end of a header or of metadata it read, over what is left of an entry's data (padding
/// included), which is exactly what the guard expects to skip. Any other seek would make
/// it lose step with the headers, so it fails the stream as damage.
impl<R: Read + Seek> Seek for HeaderGuard<R> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let damaged =
            || std::io::Error::new(std::io::ErrorKind::InvalidData, "tar seek out of step");
        let SeekFrom::Current(d) = to else {
            return Err(damaged());
        };
        let n = u64::try_from(d).map_err(|_| damaged())?;
        if n > 0 && (self.fill != 0 || self.in_sparse_ext || self.pax_left > 0 || n > self.skip) {
            return Err(damaged());
        }
        let at = self.inner.seek(SeekFrom::Current(d))?;
        self.skip -= n;
        if n > 0 && self.skip == 0 && self.pax.is_some() {
            self.end_pax();
        }
        Ok(at)
    }
}

/// The locator of the `ordinal`th entry of a tar stream (the same for listing and reading).
pub(crate) fn locator<R: Read>(ordinal: usize, e: &tar::Entry<'_, R>) -> Locator {
    Locator::Tar {
        ordinal: ordinal as u64,
        data_offset: e.raw_file_position(),
        sparse: e.header().entry_type() == tar::EntryType::GNUSparse,
    }
}

/// Limits on reading a tar's list of contents: a small compressed tar can unpack to
/// millions of headers, and every listed entry is kept in memory.
pub(crate) struct TocLimits {
    /// Entries handed out by the tar reader.
    pub entries: u64,
    /// Bytes of names and link targets kept.
    pub bytes: u64,
}

/// The limits for real use, as RAR's (`rar_reader::MAX_HEADERS`, `MAX_HEADER_BYTES`).
const TOC_LIMITS: TocLimits = TocLimits {
    entries: 1_000_000,
    bytes: 256 << 20,
};

pub(crate) fn read_tar(
    path: &WPath,
    format: Format,
    cancel: &AtomicBool,
) -> Result<Vec<RawEntry>, i32> {
    read_tar_within(path, format, cancel, &TOC_LIMITS)
}

/// `read_tar` with the given limits; `E_TOO_LARGE` past them.
pub(crate) fn read_tar_within(
    path: &WPath,
    format: Format,
    cancel: &AtomicBool,
    limits: &TocLimits,
) -> Result<Vec<RawEntry>, i32> {
    if format == Format::Tar {
        // Plain: seek over the data (only the headers are read).
        let mut archive = tar::Archive::new(HeaderGuard::new(PlainTar::open(path)?));
        let entries = archive.entries_with_seek().map_err(|_| E_DAMAGED)?;
        return list_entries(entries, cancel, limits);
    }
    // Compressed: the stream can only be read through.
    let mut archive = tar::Archive::new(open_stream(path, format)?);
    let entries = archive.entries().map_err(|_| E_DAMAGED)?;
    list_entries(entries, cancel, limits)
}

/// The entries of a tar, as the index wants them, within `limits`.
fn list_entries<R: Read>(
    entries: tar::Entries<'_, R>,
    cancel: &AtomicBool,
    limits: &TocLimits,
) -> Result<Vec<RawEntry>, i32> {
    let mut out = Vec::new();
    let mut bytes = 0u64;
    for (ordinal, e) in entries.enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(E_ABORTED);
        }
        if ordinal as u64 >= limits.entries {
            return Err(E_TOO_LARGE);
        }
        let e = e.map_err(|_| E_DAMAGED)?;
        let h = e.header();
        let link = || {
            e.link_name_bytes()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default()
        };
        use tar::EntryType as T;
        let kind = match h.entry_type() {
            T::Regular | T::Continuous | T::GNUSparse => RawKind::File,
            T::Directory => RawKind::Dir,
            T::Symlink => RawKind::Symlink(link()),
            T::Link => RawKind::HardLink(link()),
            T::XGlobalHeader | T::XHeader | T::GNULongName | T::GNULongLink => continue,
            _ => RawKind::Special,
        };
        let readonly = h.mode().is_ok_and(|m| m & 0o222 == 0);
        let name = String::from_utf8_lossy(&e.path_bytes()).into_owned();
        let link_len = match &kind {
            RawKind::Symlink(t) | RawKind::HardLink(t) => t.len(),
            _ => 0,
        };
        bytes = bytes.saturating_add((name.len() + link_len) as u64);
        if bytes > limits.bytes {
            return Err(E_TOO_LARGE);
        }
        out.push(RawEntry {
            name,
            kind,
            size: e.size(),
            mtime: h.mtime().map_or(0, |s| super::unix_to_filetime(s as i64)),
            attrs: if readonly {
                crate::entry::ATTR_READONLY
            } else {
                0
            },
            locator: locator(ordinal, &e),
            encrypted: false,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::index::tests::{TempDir, tar_tree, wpath};

    fn tar_file(t: &TempDir) -> WPath {
        let p = t.file("t.tar");
        std::fs::write(&p, tar_tree()).unwrap();
        wpath(&p)
    }

    /// A plain tar with two large files around a small one.
    fn large_tar(t: &TempDir) -> std::path::PathBuf {
        let mut b = tar::Builder::new(Vec::new());
        for (name, len) in [
            ("big.bin", 8u64 << 20),
            ("small.txt", 5),
            ("after.bin", 3 << 20),
        ] {
            let mut h = tar::Header::new_ustar();
            h.set_size(len);
            h.set_cksum();
            b.append_data(&mut h, name, std::io::repeat(7).take(len))
                .unwrap();
        }
        let p = t.file("big.tar");
        std::fs::write(&p, b.into_inner().unwrap()).unwrap();
        p
    }

    #[test]
    fn listing_a_plain_tar_reads_only_its_headers() {
        let t = TempDir::new("tar-seek");
        let p = large_tar(&t);
        PLAIN_READ.with(|n| n.set(0));
        let got = read_tar(&wpath(&p), Format::Tar, &AtomicBool::new(false)).unwrap();
        let read = PLAIN_READ.with(std::cell::Cell::get);
        assert_eq!(got.len(), 3);
        assert_eq!(got[2].size, 3 << 20);
        assert!(read < 1 << 20, "read {read} bytes of {}", 11 << 20);
    }

    #[test]
    fn a_plain_tar_cut_short_is_still_damaged() {
        let t = TempDir::new("tar-short");
        let p = large_tar(&t);
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_len(4 << 20).unwrap();
        drop(f);
        let got = read_tar(&wpath(&p), Format::Tar, &AtomicBool::new(false));
        assert_eq!(got.err(), Some(E_DAMAGED));
    }

    #[test]
    fn more_entries_than_the_limit_are_refused() {
        let t = TempDir::new("tar-count");
        let p = tar_file(&t); // three entries
        let no = AtomicBool::new(false);
        let limits = |entries| TocLimits {
            entries,
            bytes: 1 << 20,
        };
        assert_eq!(
            read_tar_within(&p, Format::Tar, &no, &limits(2)).err(),
            Some(E_TOO_LARGE)
        );
        assert_eq!(
            read_tar_within(&p, Format::Tar, &no, &limits(3)).map(|r| r.len()),
            Ok(3)
        );
    }

    #[test]
    fn more_name_bytes_than_the_limit_are_refused() {
        let t = TempDir::new("tar-bytes");
        let p = tar_file(&t); // "a/b/c.txt", "d.txt", "e/": 16 bytes of names
        let no = AtomicBool::new(false);
        let limits = |bytes| TocLimits {
            entries: 100,
            bytes,
        };
        assert_eq!(
            read_tar_within(&p, Format::Tar, &no, &limits(15)).err(),
            Some(E_TOO_LARGE)
        );
        assert!(read_tar_within(&p, Format::Tar, &no, &limits(16)).is_ok());
    }
}
