//! Catalogue reader for 7z archives.

use super::index::{Locator, RawEntry, RawKind};
use super::{E_DAMAGED, E_ENCRYPTED, E_TOO_LARGE, Format, io_hr, open_read};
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
    read_7z_within(path, cancel, MAX_HEADER_KB)
}

/// The most memory (KB) reading a 7z header may take (its bytes, and the decoder of a
/// compressed header), as RAR's `MAX_HEADER_BYTES`: without a limit a small archive can
/// declare (and get) a header of gigabytes. Extraction later reads the same header again,
/// already checked here, so it needs no limit of its own.
const MAX_HEADER_KB: usize = 256 << 10;

/// `read_7z` with a limit (KB) on the memory its header may take; `E_TOO_LARGE` past it.
pub(crate) fn read_7z_within(
    path: &WPath,
    cancel: &AtomicBool,
    memory_limit_kb: usize,
) -> Result<Vec<RawEntry>, i32> {
    let mut file = std::io::BufReader::new(open_read(path).map_err(|e| io_hr(&e))?);
    let archive = sevenz_rust2::Archive::read_with_memory_limit(
        &mut file,
        &sevenz_rust2::Password::empty(),
        memory_limit_kb,
    )
    .map_err(|e| match e {
        sevenz_rust2::Error::MaxMemLimited { .. } => E_TOO_LARGE,
        e => map_err(&e),
    })?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::index::tests::{TempDir, make_7z, wpath};

    #[test]
    fn a_header_over_the_memory_limit_is_refused() {
        let t = TempDir::new("7z-limit");
        let p = t.file("t.7z");
        make_7z(&p);
        let no = AtomicBool::new(false);
        assert_eq!(
            read_7z_within(&wpath(&p), &no, 0).err(),
            Some(E_TOO_LARGE),
            "its header is more than 0 KB"
        );
        // The limit covers the header's decoder (its dictionary) too.
        assert_eq!(
            read_7z_within(&wpath(&p), &no, 64 << 10).map(|r| r.len()),
            Ok(5)
        );
    }
}
