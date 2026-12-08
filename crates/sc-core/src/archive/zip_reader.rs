//! Catalogue reader for zip archives. Names stored without the UTF-8 flag are decoded as
//! CP437 by the zip crate.

use super::index::{Locator, RawEntry, RawKind};
use super::{E_DAMAGED, Format, io_hr, open_read};
use crate::copy::file::E_ABORTED;
use crate::path::WPath;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

/// Longest symbolic-link target text we read from an entry.
const MAX_LINK_TEXT: u64 = 4096;

pub(crate) fn read_zip(
    path: &WPath,
    _format: Format,
    cancel: &AtomicBool,
) -> Result<Vec<RawEntry>, i32> {
    let file = open_read(path).map_err(|e| io_hr(&e))?;
    let mut za = zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(|_| E_DAMAGED)?;
    let mut out = Vec::with_capacity(za.len());
    for i in 0..za.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err(E_ABORTED);
        }
        let (name, is_dir, is_link, size, mtime, attrs, encrypted) = {
            let f = za.by_index_raw(i).map_err(|_| E_DAMAGED)?;
            let mtime = f.last_modified().map_or(0, |t| {
                super::local_to_filetime(
                    t.year(),
                    t.month(),
                    t.day(),
                    t.hour(),
                    t.minute(),
                    t.second(),
                )
            });
            (
                f.name().map_err(|_| E_DAMAGED)?.into_owned(),
                f.is_dir(),
                f.is_symlink(),
                f.size(),
                mtime,
                windows_attrs(&f),
                f.encrypted(),
            )
        };
        let kind = if is_dir {
            RawKind::Dir
        } else if is_link {
            RawKind::Symlink(link_text(&mut za, i))
        } else {
            RawKind::File
        };
        out.push(RawEntry {
            name,
            kind,
            size,
            mtime,
            attrs,
            locator: Locator::Zip(i),
            encrypted,
        });
    }
    Ok(out)
}

/// Read-only, hidden, system and archive bits: from the DOS attributes when the entry was
/// made on Windows/DOS, otherwise read-only when the Unix mode has no owner write bit.
fn windows_attrs<R: Read>(f: &zip::read::ZipFile<'_, R>) -> u32 {
    use crate::entry::{ATTR_ARCHIVE, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
    if f.unix_mode().is_none() {
        return f.external_attributes()
            & (ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_ARCHIVE);
    }
    match f.unix_mode() {
        Some(mode) if mode & 0o200 == 0 => ATTR_READONLY,
        _ => 0,
    }
}

/// The target text of a symbolic-link entry (its data), "" when it cannot be read.
fn link_text<R: Read + std::io::Seek>(za: &mut zip::ZipArchive<R>, i: usize) -> String {
    let Ok(f) = za.by_index(i) else {
        return String::new();
    };
    let mut buf = Vec::new();
    if f.take(MAX_LINK_TEXT).read_to_end(&mut buf).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buf).into_owned()
}
