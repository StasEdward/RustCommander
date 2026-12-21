//! Catalogue reader for zip archives. Names stored without the UTF-8 flag are decoded as
//! CP437 by the zip crate.

use super::index::{Locator, RawEntry, RawKind};
use super::{E_DAMAGED, Format, io_hr, open_read};
use crate::copy::file::E_ABORTED;
use crate::path::WPath;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

/// Flag bit 6 of a zip entry: PKWARE's strong encryption.
pub(crate) const STRONG_ENCRYPTION: u16 = 0x40;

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
            // The central directory's record: `by_index_raw` would seek to the entry's local
            // header and read it, once per entry, all over the archive.
            let f = za.by_index_data(i).map_err(|_| E_DAMAGED)?;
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
                windows_attrs(f.unix_mode(), f.external_attributes()),
                // PKWARE's strong encryption (flag bit 6) is not read: no password helps.
                f.encrypted() && f.flags().as_u16() & STRONG_ENCRYPTION == 0,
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
fn windows_attrs(unix_mode: Option<u32>, external_attributes: u32) -> u32 {
    use crate::entry::{ATTR_ARCHIVE, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
    match unix_mode {
        None => external_attributes & (ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_ARCHIVE),
        Some(mode) if mode & 0o200 == 0 => ATTR_READONLY,
        Some(_) => 0,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::index::tests::{TempDir, make_zip, wpath};

    /// The catalogue comes from the central directory alone: listing must not visit the
    /// local header of every entry (a seek and a read each, all over the archive).
    #[test]
    fn listing_does_not_read_local_headers() {
        let t = TempDir::new("zip-list-central");
        let p = t.file("a.zip");
        make_zip(&p);
        let mut bytes = std::fs::read(&p).unwrap();
        assert_eq!(&bytes[..4], b"PK\x03\x04");
        bytes[..4].copy_from_slice(b"XXXX"); // the first local header is now unreadable
        std::fs::write(&p, &bytes).unwrap();
        let never = AtomicBool::new(false);
        let listed = read_zip(&wpath(&p), Format::Zip, &never).unwrap();
        let names: Vec<&str> = listed.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["a/b/c.txt", "d.txt", "e/"]);
        assert_eq!(listed[0].size, 7);
    }
}
