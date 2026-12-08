//! Catalogue reader for tar archives, plain or compressed with gzip, bzip2 or xz.

use super::index::{Locator, RawEntry, RawKind};
use super::{E_DAMAGED, Format, io_hr, open_read};
use crate::copy::file::E_ABORTED;
use crate::path::WPath;
use std::io::{BufReader, Read};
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

/// Largest GNU long-name/long-link or PAX header accepted. The tar crate reads these
/// whole into memory, so a hostile size would exhaust it; real ones are a few KB.
const MAX_META: u64 = 1 << 20;

/// Watches the tar headers going past and fails the stream (as damage) on a metadata
/// header larger than `MAX_META`. It follows the stream block by block: data lengths come
/// from each header, with a PAX `size=` record applied to the next entry and old GNU
/// sparse extension blocks skipped. If it ever reads something that is not a valid header
/// where one should be, it stops checking and passes the rest through unchanged.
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
    lost: bool,
}

fn padded(size: u64) -> u64 {
    size.div_ceil(512).saturating_mul(512)
}

/// A numeric header field: octal text, or base-256 when the top bit is set.
fn header_number(field: &[u8]) -> Option<u64> {
    if field.first().is_some_and(|b| b & 0x80 != 0) {
        let mut v: u64 = u64::from(field[0] & 0x7f);
        for &b in &field[1..] {
            v = v.checked_mul(256)?.checked_add(u64::from(b))?;
        }
        return Some(v);
    }
    let text = std::str::from_utf8(field).ok()?;
    let text = text.trim_matches(|c: char| c == '\0' || c == ' ');
    if text.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(text, 8).ok()
}

fn checksum_ok(block: &[u8; 512]) -> bool {
    let Some(stored) = header_number(&block[148..156]) else {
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

/// The `size` record of PAX header contents ("<len> size=<n>\n" ...), if any.
fn pax_size(data: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(data).ok()?;
    text.lines().find_map(|line| {
        let (_, kv) = line.split_once(' ')?;
        kv.strip_prefix("size=")?.trim().parse().ok()
    })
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
            lost: false,
        }
    }

    fn on_block(&mut self) -> std::io::Result<()> {
        let b = &self.block;
        if self.in_sparse_ext {
            self.in_sparse_ext = b[504] != 0;
            if !self.in_sparse_ext {
                self.skip = self.after_sparse;
            }
            return Ok(());
        }
        if b.iter().all(|&x| x == 0) {
            return Ok(()); // end-of-archive blocks
        }
        if !checksum_ok(b) {
            self.lost = true;
            return Ok(());
        }
        let Some(mut size) = header_number(&b[124..136]) else {
            self.lost = true;
            return Ok(());
        };
        match b[156] {
            kind @ (b'L' | b'K' | b'x' | b'g') => {
                if size > MAX_META {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "tar metadata header too large",
                    ));
                }
                if kind == b'x' {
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
                if kind == b'S' && b[482] != 0 {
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
        if self.lost {
            return Ok(n);
        }
        let mut i = 0;
        while i < n && !self.lost {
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

pub(crate) fn read_tar(
    path: &WPath,
    format: Format,
    cancel: &AtomicBool,
) -> Result<Vec<RawEntry>, i32> {
    let mut archive = tar::Archive::new(open_stream(path, format)?);
    let mut out = Vec::new();
    for (ordinal, e) in archive.entries().map_err(|_| E_DAMAGED)?.enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(E_ABORTED);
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
        out.push(RawEntry {
            name: String::from_utf8_lossy(&e.path_bytes()).into_owned(),
            kind,
            size: e.size(),
            mtime: h.mtime().map_or(0, |s| super::unix_to_filetime(s as i64)),
            attrs: if readonly {
                crate::entry::ATTR_READONLY
            } else {
                0
            },
            locator: Locator::Tar {
                ordinal: ordinal as u64,
                data_offset: e.raw_file_position(),
            },
            encrypted: false,
        });
    }
    Ok(out)
}
