//! Catalogue reader for 7z archives.

use super::index::{Locator, RawEntry, RawKind};
use super::{E_DAMAGED, E_ENCRYPTED, Format, io_hr, open_read};
use crate::copy::file::E_ABORTED;
use crate::path::WPath;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set in 7z attributes when the high 16 bits hold a Unix mode.
const UNIX_EXTENSION: u32 = 0x8000;
const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;

/// Maps a 7z error: a missing password means an encrypted header.
pub(crate) fn map_err(e: &sevenz_rust2::Error) -> i32 {
    match e {
        sevenz_rust2::Error::PasswordRequired | sevenz_rust2::Error::MaybeBadPassword(_) => {
            E_ENCRYPTED
        }
        _ => E_DAMAGED,
    }
}

pub(crate) fn read_7z(
    path: &WPath,
    _format: Format,
    cancel: &AtomicBool,
) -> Result<Vec<RawEntry>, i32> {
    let mut file = std::io::BufReader::new(open_read(path).map_err(|e| io_hr(&e))?);
    let archive = sevenz_rust2::Archive::read(&mut file, &sevenz_rust2::Password::empty())
        .map_err(|e| map_err(&e))?;
    let mut out = Vec::with_capacity(archive.files.len());
    for (i, f) in archive.files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(E_ABORTED);
        }
        if f.is_anti_item {
            continue;
        }
        let a = if f.has_windows_attributes {
            f.windows_attributes
        } else {
            0
        };
        let unix_link = a & UNIX_EXTENSION != 0 && (a >> 16) & S_IFMT == S_IFLNK;
        let kind = if f.is_directory {
            RawKind::Dir
        } else if unix_link {
            RawKind::Symlink(String::new())
        } else {
            RawKind::File
        };
        out.push(RawEntry {
            name: f.name.clone(),
            kind,
            size: f.size,
            mtime: u64::from(f.last_modified_date),
            attrs: a & 0x27,
            locator: Locator::SevenZ(i),
            encrypted: false,
        });
    }
    Ok(out)
}
