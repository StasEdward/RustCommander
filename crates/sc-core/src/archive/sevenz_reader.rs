//! Catalogue reader for 7z archives.

use super::index::{Locator, RawEntry, RawKind};
use super::{
    E_DAMAGED, E_PASSWORD_REQUIRED, E_TOO_LARGE, E_UNSUPPORTED, E_WRONG_PASSWORD_OR_DAMAGED,
    Password, io_hr, open_read,
};
use crate::copy::file::E_ABORTED;
use crate::path::WPath;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set in 7z attributes when the high 16 bits hold a Unix mode.
const UNIX_EXTENSION: u32 = 0x8000;
const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;

/// Maps a 7z error. 7z cannot tell a wrong password from damage: with a password given,
/// what may be either is said as both.
pub(crate) fn map_err(e: &sevenz_rust2::Error, password: Option<&Password>) -> i32 {
    match (e, password) {
        (sevenz_rust2::Error::PasswordRequired, _) => E_PASSWORD_REQUIRED,
        (sevenz_rust2::Error::MaybeBadPassword(_), None) => E_PASSWORD_REQUIRED,
        (sevenz_rust2::Error::MaybeBadPassword(_), Some(_)) => E_WRONG_PASSWORD_OR_DAMAGED,
        (sevenz_rust2::Error::UnsupportedCompressionMethod(_), _) => E_UNSUPPORTED,
        _ => E_DAMAGED,
    }
}

/// The archive's password as the 7z decoder takes it (UTF-16 of the text).
pub(crate) fn password_of(password: Option<&Password>) -> sevenz_rust2::Password {
    match password {
        Some(p) => sevenz_rust2::Password::from(String::from_utf8_lossy(p.bytes()).as_ref()),
        None => sevenz_rust2::Password::empty(),
    }
}

/// What listing a 7z gives.
type Listed = (Vec<RawEntry>, SevenBlocks);

/// The compressed blocks of a 7z, for telling what a change needs (`write_needs_password`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SevenBlocks {
    /// The block each file's data is in; None for folders and empty files.
    pub(crate) block_of: Vec<Option<u32>>,
    pub(crate) blocks: Vec<SevenBlock>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SevenBlock {
    pub encrypted: bool,
    /// It can be copied as it is: every file in it has a CRC.
    pub raw: bool,
    pub files: u32,
}

/// The block of the file `i`, if it has data.
pub(crate) fn block_of(a: &sevenz_rust2::Archive, i: usize) -> Option<usize> {
    let block = a.stream_map.file_block_index.get(i).copied().flatten();
    block.filter(|_| a.files[i].has_stream)
}

pub(crate) fn blocks_of(a: &sevenz_rust2::Archive) -> SevenBlocks {
    let mut blocks: Vec<SevenBlock> =
        a.blocks
            .iter()
            .map(|b| SevenBlock {
                encrypted: b.coders.iter().any(|c| {
                    c.encoder_method_id() == sevenz_rust2::EncoderMethod::ID_AES256_SHA256
                }),
                raw: true,
                files: 0,
            })
            .collect();
    let block_of = (0..a.files.len())
        .map(|i| {
            let b = block_of(a, i)?;
            let block = blocks.get_mut(b)?;
            block.files += 1;
            block.raw &= a.files[i].has_crc;
            u32::try_from(b).ok()
        })
        .collect();
    SevenBlocks { block_of, blocks }
}

/// The archive in `file` with a limit (KB) on the memory its header may take;
/// `E_TOO_LARGE` past it.
fn parse(
    file: &mut (impl std::io::Read + std::io::Seek),
    password: Option<&Password>,
    memory_limit_kb: usize,
) -> Result<sevenz_rust2::Archive, i32> {
    file.seek(std::io::SeekFrom::Start(0))
        .map_err(|e| io_hr(&e))?;
    sevenz_rust2::Archive::read_with_memory_limit(file, &password_of(password), memory_limit_kb)
        .map_err(|e| match e {
            sevenz_rust2::Error::MaxMemLimited { .. } => E_TOO_LARGE,
            e => map_err(&e, password),
        })
}

/// The archive in `file`, and whether its names are encrypted.
pub(crate) fn parse_archive(
    file: &mut (impl std::io::Read + std::io::Seek),
    password: Option<&Password>,
) -> Result<(sevenz_rust2::Archive, bool), i32> {
    // Without a password first, as in `read_7z`.
    match parse(file, None, MAX_HEADER_KB) {
        Err(E_PASSWORD_REQUIRED) if password.is_some() => {
            parse(file, password, MAX_HEADER_KB).map(|a| (a, true))
        }
        other => other.map(|a| (a, false)),
    }
}

/// The entries, and whether the names are encrypted (then they were read with `password`).
pub(crate) fn read_7z(
    path: &WPath,
    password: Option<&Password>,
    cancel: &AtomicBool,
) -> Result<(Listed, bool), i32> {
    // Without a password first: names that are not encrypted are listed the same with
    // or without one, and the index then says that a password is not needed to list.
    match read_7z_within(path, None, cancel, MAX_HEADER_KB) {
        Err(E_PASSWORD_REQUIRED) if password.is_some() => {
            read_7z_within(path, password, cancel, MAX_HEADER_KB).map(|r| (r, true))
        }
        other => other.map(|r| (r, false)),
    }
}

/// The most memory (KB) reading a 7z header may take (its bytes, and the decoder of a
/// compressed header), as RAR's `MAX_HEADER_BYTES`: without a limit a small archive can
/// declare (and get) a header of gigabytes. Extraction later reads the same header again,
/// already checked here, so it needs no limit of its own.
const MAX_HEADER_KB: usize = 256 << 10;

/// `read_7z` with a limit (KB) on the memory its header may take; `E_TOO_LARGE` past it.
pub(crate) fn read_7z_within(
    path: &WPath,
    password: Option<&Password>,
    cancel: &AtomicBool,
    memory_limit_kb: usize,
) -> Result<Listed, i32> {
    let mut file = std::io::BufReader::new(open_read(path).map_err(|e| io_hr(&e))?);
    let archive = parse(&mut file, password, memory_limit_kb)?;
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
            encrypted: archive.is_file_encrypted(i),
        });
    }
    Ok((out, blocks_of(&archive)))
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
            read_7z_within(&wpath(&p), None, &no, 0).err(),
            Some(E_TOO_LARGE),
            "its header is more than 0 KB"
        );
        // The limit covers the header's decoder (its dictionary) too.
        assert_eq!(
            read_7z_within(&wpath(&p), None, &no, 64 << 10).map(|r| r.0.len()),
            Ok(5)
        );
    }
}
