//! Catalogue reader for tar archives, plain or compressed with gzip, bzip2 or xz.

use super::index::{Locator, RawEntry, RawKind};
use super::{E_DAMAGED, Format, io_hr, open_read};
use crate::copy::file::E_ABORTED;
use crate::path::WPath;
use std::io::{BufReader, Read};
use std::sync::atomic::{AtomicBool, Ordering};

/// The decompressed tar stream of an archive file.
pub(crate) fn open_stream(path: &WPath, format: Format) -> Result<Box<dyn Read>, i32> {
    let file = BufReader::new(open_read(path).map_err(|e| io_hr(&e))?);
    Ok(match format {
        Format::TarGz => Box::new(flate2::read::GzDecoder::new(file)),
        Format::TarBz2 => Box::new(bzip2::read::BzDecoder::new(file)),
        Format::TarXz => Box::new(lzma_rust2::XzReader::new(file, false)),
        _ => Box::new(file),
    })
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
