//! Changing a zip archive: a new archive is written next to the old one (unchanged entries
//! copied raw, new ones compressed), then swapped in with `ReplaceFileW`. A failure or
//! Cancel at any point leaves the original archive as it was and no temp file behind.
//!
//! Existing entries are named by their inner path as the panel shows it (`\`-separated).
//! The listing sanitizes names and renames clashing ones (`x (2)`, `A (2).TXT`), so every
//! stored entry is given the path the listing shows for it (`index::shown_paths`), and
//! changes are matched against that: a change reaches exactly the entry the user saw under
//! that name. New names are stored with `/`, their existing folders spelled as stored.

use super::extract::{CHUNK, free_space_ok};
use super::{E_DAMAGED, E_DUPLICATE_NAMES, io_hr, names};
use crate::copy::file::{Control, Counters, E_ABORTED};
use crate::path::WPath;
use std::collections::{HashMap, HashSet};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// HRESULT_FROM_WIN32(ERROR_DISK_FULL).
pub const E_DISK_FULL: i32 = 0x8007_0070_u32 as i32;

/// One change to a zip. `inner`, `from` and `to` are inner paths (`\`-separated).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZipChange {
    /// Adds the file `source` (replacing an entry of that name).
    AddFile {
        inner: String,
        source: WPath,
        /// FILETIME (UTC), 0 = now.
        mtime: u64,
        /// DOS attributes (read-only, hidden, system, archive).
        attrs: u32,
    },
    AddDir {
        inner: String,
    },
    Delete {
        inner: String,
    },
    /// A folder and everything below it.
    DeleteTree {
        inner: String,
    },
    Rename {
        from: String,
        to: String,
    },
    /// A folder and everything below it.
    RenameTree {
        from: String,
        to: String,
    },
    Copy {
        from: String,
        to: String,
    },
    CopyTree {
        from: String,
        to: String,
    },
}

/// The stored-name form of an inner path.
pub fn zip_name(inner: &str) -> String {
    inner.replace('\\', "/")
}

fn upper(s: &str) -> String {
    s.to_uppercase()
}

/// A stored name as the index sees it (normalized, upper-cased, `\`-joined).
fn norm(stored: &str) -> Option<String> {
    names::normalize(stored).map(|c| upper(&c.join("\\")))
}

/// Stored components, keeping their stored spelling: the ones `names::normalize` keeps
/// (no empty, `.`, `..` or drive components), so they pair up with the shown ones.
fn stored_parts(stored: &str) -> Vec<&str> {
    stored
        .split(['/', '\\'])
        .filter(|c| !c.is_empty() && *c != "." && *c != ".." && !names::is_drive(c))
        .collect()
}

/// `n` (a shown path, upper-cased) is `top` or below it.
fn in_tree(n: &str, top: &str) -> bool {
    let top = upper(top);
    n == top || n.starts_with(&format!("{top}\\"))
}

/// Every shown folder (upper-cased) → its stored spelling (`/`-joined), learned from the
/// entries in and below it.
fn stored_folders(stored: &[(String, bool)], shown: &[Option<String>]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for ((name, is_dir), s) in stored.iter().zip(shown) {
        let Some(s) = s else { continue };
        let parts = stored_parts(name);
        let joined = parts.join("/");
        // Ends of the first 1, 2, … components in each spelling.
        let ends = |text: &str, sep: char| -> Vec<usize> {
            let mut v: Vec<usize> = text.match_indices(sep).map(|(i, _)| i).collect();
            v.push(text.len());
            v
        };
        let (s_ends, p_ends) = (ends(s, '\\'), ends(&joined, '/'));
        if parts.is_empty() || s_ends.len() != p_ends.len() {
            continue;
        }
        let folders = if *is_dir {
            parts.len()
        } else {
            parts.len() - 1
        };
        // Deepest first: once a folder is known, so are the ones above it.
        for d in (0..folders).rev() {
            let key = &s[..s_ends[d]];
            if map.contains_key(key) {
                break;
            }
            map.insert(key.to_string(), joined[..p_ends[d]].to_string());
        }
    }
    map
}

/// The stored name of a new entry at the shown path `inner`: the deepest of its folders
/// that exists is spelled as stored (it may be shown under another name), the rest as
/// given.
fn stored_name(inner: &str, folders: &HashMap<String, String>) -> String {
    let parts: Vec<&str> = inner.split('\\').filter(|c| !c.is_empty()).collect();
    for d in (1..parts.len()).rev() {
        if let Some(stored) = folders.get(&upper(&parts[..d].join("\\"))) {
            let mut name = stored.clone();
            for p in &parts[d..] {
                name.push('/');
                name.push_str(p);
            }
            return name;
        }
    }
    zip_name(inner)
}

/// The stored name an entry gets when the tree `from` becomes `to`.
fn moved_name(stored: &str, from: &str, to: &str, folders: &HashMap<String, String>) -> String {
    let k = from.split('\\').filter(|c| !c.is_empty()).count();
    let parts = stored_parts(stored);
    let mut name = stored_name(to, folders);
    for p in parts.iter().skip(k) {
        name.push('/');
        name.push_str(p);
    }
    if stored.ends_with('/') {
        name.push('/');
    }
    name
}

fn zip_err(e: &zip::result::ZipError) -> i32 {
    match e {
        zip::result::ZipError::Io(io) => io_hr(io),
        _ => E_DAMAGED,
    }
}

/// Deletes the temp file unless the rewrite completed.
struct TempGuard(Option<PathBuf>);

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// `p` in its `\\?\` form, for std and Win32 file calls.
#[cfg(windows)]
fn extended(p: &WPath) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    let wide = p.to_extended();
    PathBuf::from(std::ffi::OsString::from_wide(
        &wide[..wide.len().saturating_sub(1)],
    ))
}

#[cfg(not(windows))]
fn extended(p: &WPath) -> PathBuf {
    PathBuf::from(p.to_string_lossy())
}

fn temp_path(archive: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = archive
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    archive.with_file_name(format!("{name}.rc-tmp-{}-{n}", std::process::id()))
}

/// A FILETIME as a zip (DOS, local time) date; now when 0 or out of range.
fn dos_time(ft: u64) -> zip::DateTime {
    local_parts(ft)
        .and_then(|(y, mo, d, h, mi, s)| zip::DateTime::from_date_and_time(y, mo, d, h, mi, s).ok())
        .unwrap_or_else(zip::DateTime::default_for_write)
}

#[cfg(windows)]
fn local_parts(ft: u64) -> Option<(u16, u8, u8, u8, u8, u8)> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    if ft == 0 {
        return None;
    }
    let ftime = FILETIME {
        dwLowDateTime: ft as u32,
        dwHighDateTime: (ft >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: valid pointers to stack values for the duration of the calls.
    unsafe {
        FileTimeToSystemTime(&ftime, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some((
        local.wYear,
        local.wMonth as u8,
        local.wDay as u8,
        local.wHour as u8,
        local.wMinute as u8,
        local.wSecond as u8,
    ))
}

#[cfg(not(windows))]
fn local_parts(_: u64) -> Option<(u16, u8, u8, u8, u8, u8)> {
    None
}

/// The entry count of the zip's end of central directory record (Zip64 one when needed),
/// or None when it cannot be read.
fn cd_entry_count(file: &std::fs::File, size: u64) -> Option<u64> {
    use std::io::{Seek, SeekFrom};
    const EOCD: [u8; 4] = [0x50, 0x4b, 5, 6];
    const LOCATOR: [u8; 4] = [0x50, 0x4b, 6, 7];
    const EOCD64: [u8; 4] = [0x50, 0x4b, 6, 6];
    let mut f = file;
    let tail_len = size.min(22 + 0xFFFF);
    f.seek(SeekFrom::Start(size - tail_len)).ok()?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail).ok()?;
    let pos = (0..=tail.len().checked_sub(22)?)
        .rev()
        .find(|&i| tail[i..i + 4] == EOCD)?;
    let total = u16::from_le_bytes([tail[pos + 10], tail[pos + 11]]);
    if total != 0xFFFF {
        return Some(u64::from(total));
    }
    let loc = pos.checked_sub(20)?;
    if tail[loc..loc + 4] != LOCATOR {
        return None;
    }
    let offset = u64::from_le_bytes(tail[loc + 8..loc + 16].try_into().ok()?);
    f.seek(SeekFrom::Start(offset)).ok()?;
    let mut rec = [0u8; 56];
    f.read_exact(&mut rec).ok()?;
    if rec[0..4] != EOCD64 {
        return None;
    }
    Some(u64::from_le_bytes(rec[32..40].try_into().ok()?))
}

/// `E_DUPLICATE_NAMES` when a change touches an entry whose name another entry also has,
/// differing only in case (`readme.txt` and `README.TXT`): matching by name could not
/// tell them apart, and the one the user did not pick would be changed too.
fn refuse_case_clashes<R: Read + std::io::Seek>(
    src: &mut zip::ZipArchive<R>,
    changes: &[ZipChange],
) -> Result<(), i32> {
    let mut count: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for i in 0..src.len() {
        let f = src.by_index_raw(i).map_err(|e| zip_err(&e))?;
        if let Some(n) = norm(&f.name().map_err(|e| zip_err(&e))?) {
            *count.entry(n).or_default() += 1;
        }
    }
    let touched = |n: &String| {
        changes.iter().any(|c| match c {
            ZipChange::AddFile { inner, .. }
            | ZipChange::AddDir { inner }
            | ZipChange::Delete { inner } => *n == upper(inner),
            ZipChange::Rename { from, .. } | ZipChange::Copy { from, .. } => *n == upper(from),
            ZipChange::DeleteTree { inner } => in_tree(n, inner),
            ZipChange::RenameTree { from, .. } | ZipChange::CopyTree { from, .. } => {
                in_tree(n, from)
            }
        })
    };
    if count.iter().any(|(n, k)| *k > 1 && touched(n)) {
        return Err(E_DUPLICATE_NAMES);
    }
    Ok(())
}

/// Rewrites `archive` with `changes` (see the module doc). The caller holds the archive's
/// write gate and has settled conflicts. A panic while reading the old archive (a decoder
/// bug its data can reach) fails the rewrite as damage; the temp file goes and the archive
/// stays as it was.
pub fn rewrite(
    archive: &WPath,
    changes: &[ZipChange],
    ctl: &Control,
    counters: &Counters,
) -> Result<(), i32> {
    super::guarded(|| rewrite_unguarded(archive, changes, ctl, counters))
}

fn rewrite_unguarded(
    archive: &WPath,
    changes: &[ZipChange],
    ctl: &Control,
    counters: &Counters,
) -> Result<(), i32> {
    use std::os::windows::fs::OpenOptionsExt;
    if ctl.is_cancelled() {
        return Err(E_ABORTED);
    }
    // The `\\?\` form for every step, the swap included: `ReplaceFileW` and `MoveFileExW`
    // do not add it themselves, so a long path would fail only at the very end.
    let path = extended(archive);
    // Read it without letting anyone write it meanwhile; fails if someone is writing it.
    const SHARE_READ_DELETE: u32 = 0x1 | 0x4;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_DELETE)
        .open(&path)
        .map_err(|e| io_hr(&e))?;
    let size = file.metadata().map_err(|e| io_hr(&e))?.len();
    let mut added = 0u64;
    for c in changes {
        if let ZipChange::AddFile { source, .. } = c {
            let md = std::fs::metadata(extended(source)).map_err(|e| io_hr(&e))?;
            added += md.len();
        }
    }
    if let Some((dir, _)) = archive.parent()
        && free_space_ok(&dir, size + added).is_err()
    {
        return Err(E_DISK_FULL);
    }
    let stored_count = cd_entry_count(&file, size);
    let mut src = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| zip_err(&e))?;
    // The reader keeps one of several entries with the same name: a rewrite would lose
    // the others.
    if stored_count.is_some_and(|n| n != src.len() as u64) {
        return Err(E_DUPLICATE_NAMES);
    }
    refuse_case_clashes(&mut src, changes)?;
    let mut stored = Vec::with_capacity(src.len());
    for i in 0..src.len() {
        let f = src.by_index_raw(i).map_err(|e| zip_err(&e))?;
        stored.push((f.name().map_err(|e| zip_err(&e))?.into_owned(), f.is_dir()));
    }
    let shown = super::index::shown_paths(&stored);
    let folders = stored_folders(&stored, &shown);
    let temp = temp_path(&path);
    let out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|e| io_hr(&e))?;
    let mut guard = TempGuard(Some(temp.clone()));
    let mut w = zip::ZipWriter::new(BufWriter::with_capacity(CHUNK, out));
    if !src.comment().is_empty() {
        w.set_raw_comment(src.comment().into())
            .map_err(|e| zip_err(&e))?;
    }
    let replaced: HashSet<String> = changes
        .iter()
        .filter_map(|c| match c {
            ZipChange::AddFile { inner, .. } | ZipChange::AddDir { inner } => Some(upper(inner)),
            _ => None,
        })
        .collect();
    for i in 0..src.len() {
        if !ctl.wait_if_paused() || ctl.is_cancelled() {
            return Err(E_ABORTED);
        }
        let packed = src
            .by_index_raw(i)
            .map_err(|e| zip_err(&e))?
            .compressed_size();
        let stored = &stored[i].0;
        let n = &shown[i];
        let dropped = n.as_ref().is_some_and(|n| {
            replaced.contains(n)
                || changes.iter().any(|c| match c {
                    ZipChange::Delete { inner } => *n == upper(inner),
                    ZipChange::DeleteTree { inner } => in_tree(n, inner),
                    _ => false,
                })
        });
        if dropped {
            continue;
        }
        let renamed = n.as_ref().and_then(|n| {
            changes.iter().find_map(|c| match c {
                ZipChange::Rename { from, to } if *n == upper(from) => {
                    let slash = if stored.ends_with('/') { "/" } else { "" };
                    Some(format!("{}{slash}", stored_name(to, &folders)))
                }
                ZipChange::RenameTree { from, to } if in_tree(n, from) => {
                    Some(moved_name(stored, from, to, &folders))
                }
                _ => None,
            })
        });
        let f = src.by_index_raw(i).map_err(|e| zip_err(&e))?;
        match renamed {
            Some(new) => w.raw_copy_file_rename(f, new),
            None => w.raw_copy_file(f),
        }
        .map_err(|e| zip_err(&e))?;
        counters.bytes_done.fetch_add(packed, Ordering::Relaxed);
        // Copies inside the archive: the same raw data again under the new names.
        let copies: Vec<String> = n
            .as_ref()
            .map(|n| {
                changes
                    .iter()
                    .filter_map(|c| match c {
                        ZipChange::Copy { from, to } if *n == upper(from) => {
                            Some(stored_name(to, &folders))
                        }
                        ZipChange::CopyTree { from, to } if in_tree(n, from) => {
                            Some(moved_name(stored, from, to, &folders))
                        }
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        for to in copies {
            let f = src.by_index_raw(i).map_err(|e| zip_err(&e))?;
            w.raw_copy_file_rename(f, to).map_err(|e| zip_err(&e))?;
            counters.bytes_done.fetch_add(packed, Ordering::Relaxed);
        }
    }
    let mut buf = vec![0u8; CHUNK];
    for c in changes {
        match c {
            ZipChange::AddDir { inner } => {
                let opts = zip::write::SimpleFileOptions::default()
                    .last_modified_time(zip::DateTime::default_for_write());
                w.add_directory(format!("{}/", stored_name(inner, &folders)), opts)
                    .map_err(|e| zip_err(&e))?;
            }
            ZipChange::AddFile {
                inner,
                source,
                mtime,
                attrs,
            } => {
                let mut input = std::fs::File::open(extended(source)).map_err(|e| io_hr(&e))?;
                let len = input.metadata().map_err(|e| io_hr(&e))?.len();
                let opts = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated)
                    .compression_level(Some(6))
                    .last_modified_time(dos_time(*mtime))
                    .large_file(len >= 0xFFFF_0000)
                    .external_attributes(attrs & 0x27);
                w.start_file(stored_name(inner, &folders), opts)
                    .map_err(|e| zip_err(&e))?;
                counters.file_total.store(len, Ordering::Relaxed);
                counters.file_done.store(0, Ordering::Relaxed);
                loop {
                    if !ctl.wait_if_paused() || ctl.is_cancelled() {
                        return Err(E_ABORTED);
                    }
                    let n = match input.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(io_hr(&e)),
                    };
                    w.write_all(&buf[..n]).map_err(|e| io_hr(&e))?;
                    counters.file_done.fetch_add(n as u64, Ordering::Relaxed);
                    counters.bytes_done.fetch_add(n as u64, Ordering::Relaxed);
                }
            }
            _ => {}
        }
    }
    let out = w.finish().map_err(|e| zip_err(&e))?;
    let out = out.into_inner().map_err(|e| io_hr(e.error()))?;
    out.sync_all().map_err(|e| io_hr(&e))?;
    drop(out);
    drop(src); // our read handle on the original
    let swapped = swap_in(&path, &temp, &replace_file);
    // Without the original, the temp file may be the only copy left: it stays.
    if swapped.is_ok() || !path.exists() {
        guard.0 = None;
    }
    swapped
}

/// `name.rc-bak-<pid>-<n>` next to `original`: where `ReplaceFileW` parks the original.
fn backup_path(original: &Path) -> PathBuf {
    let t = temp_path(original);
    let name = t.file_name().unwrap_or_default().to_string_lossy();
    t.with_file_name(name.replacen(".rc-tmp-", ".rc-bak-", 1))
}

/// Swaps the finished `temp` in for `original` with `swap` (`ReplaceFileW`), never losing
/// both. A failed swap is undone as far as its documented outcomes allow: the original is
/// moved back from the backup name it may have been given; an original already gone is
/// replaced by `temp`, which is then success. Err leaves `temp` to the caller.
fn swap_in(
    original: &Path,
    temp: &Path,
    swap: &dyn Fn(&Path, &Path, &Path) -> Result<(), i32>,
) -> Result<(), i32> {
    let backup = backup_path(original);
    let Err(hr) = swap(original, temp, &backup) else {
        let _ = std::fs::remove_file(&backup);
        return Ok(());
    };
    if original.exists() {
        return Err(hr); // 1175, 1176 with a backup name, or nothing done
    }
    // 1177: the original went to the backup name and the new file did not follow.
    if backup.exists() && move_no_replace(&backup, original).is_ok() {
        return Err(hr);
    }
    // The original is gone (1176 without a backup, or the move back failed): the new
    // file, complete and flushed, takes its place.
    move_no_replace(temp, original).map_err(|_| hr)
}

/// Renames `from` to `to`, which must not exist.
#[cfg(windows)]
fn move_no_replace(from: &Path, to: &Path) -> Result<(), i32> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    use windows::core::PCWSTR;
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(Some(0)).collect() };
    let (f, t) = (wide(from), wide(to));
    // SAFETY: NUL-terminated paths that outlive the call.
    unsafe {
        MoveFileExW(
            PCWSTR(f.as_ptr()),
            PCWSTR(t.as_ptr()),
            MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|e| e.code().0)
}

#[cfg(not(windows))]
fn move_no_replace(from: &Path, to: &Path) -> Result<(), i32> {
    std::fs::rename(from, to).map_err(|e| io_hr(&e))
}

/// HRESULT_FROM_WIN32 of ERROR_INVALID_FUNCTION and ERROR_NOT_SUPPORTED: what a volume
/// without `ReplaceFileW` support (some network file systems) answers.
const E_INVALID_FUNCTION: i32 = 0x8007_0001_u32 as i32;
const E_NOT_SUPPORTED: i32 = 0x8007_0032_u32 as i32;

/// Puts `temp` in place of `original` with `replace` (`ReplaceFileW`). Where the volume
/// does not support that, a rename over the original instead: atomic on one volume, so
/// either file is whole at any moment. The original's attributes and Mark of the Web are
/// carried over by hand; its ACL and other streams are not.
fn replace_or_move(
    original: &Path,
    temp: &Path,
    backup: &Path,
    replace: &dyn Fn(&Path, &Path, &Path) -> Result<(), i32>,
) -> Result<(), i32> {
    match replace(original, temp, backup) {
        Err(hr) if hr == E_INVALID_FUNCTION || hr == E_NOT_SUPPORTED => {
            let attrs = attributes_of(original);
            let zone_stream = |p: &Path| {
                let mut s = p.as_os_str().to_owned();
                s.push(":Zone.Identifier");
                PathBuf::from(s)
            };
            let zone = std::fs::read(zone_stream(original)).ok();
            move_replacing(temp, original)?;
            // Best effort, as when extracting: the new archive is in place either way.
            if let Some(zone) = zone {
                let _ = std::fs::write(zone_stream(original), zone);
            }
            if let Some(a) = attrs {
                let _ = set_attributes(original, a);
            }
            Ok(())
        }
        other => other,
    }
}

/// Hidden, system and archive attributes of `p` (read-only would stop the rename anyway).
#[cfg(windows)]
fn attributes_of(p: &Path) -> Option<u32> {
    use std::os::windows::fs::MetadataExt;
    std::fs::metadata(p)
        .ok()
        .map(|m| m.file_attributes() & 0x26)
}

#[cfg(not(windows))]
fn attributes_of(_: &Path) -> Option<u32> {
    None
}

#[cfg(windows)]
fn set_attributes(p: &Path, attrs: u32) -> Result<(), i32> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};
    use windows::core::PCWSTR;
    let w: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: w is NUL-terminated and outlives the call.
    unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attrs)) }
        .map_err(|e| e.code().0)
}

#[cfg(not(windows))]
fn set_attributes(_: &Path, _: u32) -> Result<(), i32> {
    Ok(())
}

/// Renames `from` to `to`, replacing `to`, flushed before it returns.
#[cfg(windows)]
fn move_replacing(from: &Path, to: &Path) -> Result<(), i32> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    use windows::core::PCWSTR;
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(Some(0)).collect() };
    let (f, t) = (wide(from), wide(to));
    // SAFETY: NUL-terminated paths that outlive the call.
    unsafe {
        MoveFileExW(
            PCWSTR(f.as_ptr()),
            PCWSTR(t.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|e| e.code().0)
}

#[cfg(not(windows))]
fn move_replacing(from: &Path, to: &Path) -> Result<(), i32> {
    std::fs::rename(from, to).map_err(|e| io_hr(&e))
}

/// `replace_or_move` with `ReplaceFileW`.
fn replace_file(original: &Path, temp: &Path, backup: &Path) -> Result<(), i32> {
    replace_or_move(original, temp, backup, &replace_file_w)
}

/// `ReplaceFileW`: puts `temp` in place of `original`, keeping the original's attributes,
/// ACL and streams; the original goes to `backup` meanwhile. With a backup name, a failure
/// never leaves the original deleted (see `swap_in`).
#[cfg(windows)]
fn replace_file_w(original: &Path, temp: &Path, backup: &Path) -> Result<(), i32> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW};
    use windows::core::PCWSTR;
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(Some(0)).collect() };
    let (o, t, b) = (wide(original), wide(temp), wide(backup));
    // SAFETY: NUL-terminated paths that outlive the call.
    unsafe {
        ReplaceFileW(
            PCWSTR(o.as_ptr()),
            PCWSTR(t.as_ptr()),
            PCWSTR(b.as_ptr()),
            REPLACEFILE_IGNORE_MERGE_ERRORS,
            None,
            None,
        )
    }
    .map_err(|e| e.code().0)
}

#[cfg(not(windows))]
fn replace_file_w(original: &Path, temp: &Path, _backup: &Path) -> Result<(), i32> {
    std::fs::rename(temp, original).map_err(|e| io_hr(&e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::index::tests::{TempDir, wpath};
    use crate::copy::file::{Control, Counters};
    use std::io::{Read, Write};

    fn zip_of(p: &std::path::Path, entries: &[(&str, &[u8])]) {
        let mut z = zip::ZipWriter::new(std::fs::File::create(p).unwrap());
        for (name, data) in entries {
            if name.ends_with('/') {
                z.add_directory(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
            } else {
                z.start_file(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                z.write_all(data).unwrap();
            }
        }
        z.finish().unwrap();
    }

    /// (name, raw compressed bytes, crc, method) of every entry, in order.
    fn raw_entries(p: &std::path::Path) -> Vec<(String, Vec<u8>, u32, String)> {
        let mut za = zip::ZipArchive::new(std::fs::File::open(p).unwrap()).unwrap();
        (0..za.len())
            .map(|i| {
                let mut f = za.by_index_raw(i).unwrap();
                let mut v = Vec::new();
                f.read_to_end(&mut v).unwrap();
                (
                    f.name().unwrap().into_owned(),
                    v,
                    f.crc32(),
                    format!("{:?}", f.compression()),
                )
            })
            .collect()
    }

    fn read_entry(p: &std::path::Path, name: &str) -> Option<Vec<u8>> {
        let mut za = zip::ZipArchive::new(std::fs::File::open(p).unwrap()).unwrap();
        let mut f = za.by_name(name).ok()?;
        let mut v = Vec::new();
        f.read_to_end(&mut v).unwrap();
        Some(v)
    }

    fn names(p: &std::path::Path) -> Vec<String> {
        raw_entries(p).into_iter().map(|e| e.0).collect()
    }

    fn no_temp_left(dir: &std::path::Path) -> bool {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .all(|e| !e.file_name().to_string_lossy().contains(".rc-tmp-"))
    }

    fn leftovers(dir: &std::path::Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".rc-"))
            .collect();
        v.sort();
        v
    }

    /// `a.zip` holding "old" and the finished rewrite `a.zip.rc-tmp` holding "new".
    fn before_swap(t: &TempDir) -> (PathBuf, PathBuf) {
        let (original, temp) = (t.file("a.zip"), t.file("a.zip.rc-tmp"));
        std::fs::write(&original, b"old").unwrap();
        std::fs::write(&temp, b"new").unwrap();
        (original, temp)
    }

    const UNABLE_TO_MOVE_REPLACEMENT: i32 = 0x8007_0498u32 as i32; // 1176
    const UNABLE_TO_MOVE_REPLACEMENT_2: i32 = 0x8007_0499u32 as i32; // 1177
    const UNABLE_TO_REMOVE_REPLACED: i32 = 0x8007_0497u32 as i32; // 1175

    #[test]
    fn swap_failure_with_both_names_kept_leaves_the_original() {
        let t = TempDir::new("zw-swap-kept");
        let (original, temp) = before_swap(&t);
        // 1175, and 1176 with a backup name: the files keep their names.
        for hr in [UNABLE_TO_REMOVE_REPLACED, UNABLE_TO_MOVE_REPLACEMENT] {
            let got = swap_in(&original, &temp, &|_, _, _| Err(hr));
            assert_eq!(got, Err(hr));
            assert_eq!(std::fs::read(&original).unwrap(), b"old");
            assert_eq!(leftovers(&t.0), ["a.zip.rc-tmp"], "the caller removes it");
        }
    }

    #[test]
    fn swap_failure_after_the_original_went_to_the_backup_puts_it_back() {
        let t = TempDir::new("zw-swap-backup");
        let (original, temp) = before_swap(&t);
        // 1177: the original was renamed to the backup name, the new file did not move.
        let got = swap_in(&original, &temp, &|o, _, backup| {
            std::fs::rename(o, backup).unwrap();
            Err(UNABLE_TO_MOVE_REPLACEMENT_2)
        });
        assert_eq!(got, Err(UNABLE_TO_MOVE_REPLACEMENT_2));
        assert_eq!(std::fs::read(&original).unwrap(), b"old");
        assert_eq!(leftovers(&t.0), ["a.zip.rc-tmp"], "no backup left");
    }

    #[test]
    fn swap_failure_that_lost_the_original_keeps_the_new_file_in_its_place() {
        let t = TempDir::new("zw-swap-lost");
        let (original, temp) = before_swap(&t);
        // 1176 as documented without a backup name: the original is gone.
        let got = swap_in(&original, &temp, &|o, _, _| {
            std::fs::remove_file(o).unwrap();
            Err(UNABLE_TO_MOVE_REPLACEMENT)
        });
        assert_eq!(got, Ok(()), "the archive holds the rewrite");
        assert_eq!(std::fs::read(&original).unwrap(), b"new");
        assert!(leftovers(&t.0).is_empty(), "{:?}", leftovers(&t.0));
    }

    #[test]
    fn rewrite_of_a_zip_with_a_long_path() {
        let t = TempDir::new("zw-long");
        let mut dir = t.0.clone();
        while dir.as_os_str().len() < 280 {
            dir.push("a-rather-long-folder-name-for-the-path");
        }
        std::fs::create_dir_all(&dir).unwrap();
        let z = dir.join("a.zip");
        zip_of(&z, &[("a.txt", b"a"), ("b.txt", b"b")]);
        assert!(z.as_os_str().len() > 260);
        go(
            &z,
            &[ZipChange::Delete {
                inner: "a.txt".into(),
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["b.txt"]);
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
    }

    const NOT_SUPPORTED: i32 = 0x8007_0032u32 as i32; // ERROR_NOT_SUPPORTED
    const INVALID_FUNCTION: i32 = 0x8007_0001u32 as i32; // ERROR_INVALID_FUNCTION

    #[test]
    fn swap_falls_back_to_a_move_where_replace_is_not_supported() {
        use std::os::windows::fs::MetadataExt;
        for hr in [NOT_SUPPORTED, INVALID_FUNCTION] {
            let t = TempDir::new("zw-swap-fallback");
            let (original, temp) = before_swap(&t);
            let zone = "[ZoneTransfer]\r\nZoneId=3\r\n";
            std::fs::write(format!("{}:Zone.Identifier", original.display()), zone).unwrap();
            crate::archive::extract::tests_set_attributes(&original, 0x2); // hidden
            let got = replace_or_move(&original, &temp, &backup_path(&original), &|_, _, _| {
                Err(hr)
            });
            assert_eq!(got, Ok(()));
            assert_eq!(std::fs::read(&original).unwrap(), b"new");
            assert!(leftovers(&t.0).is_empty(), "{:?}", leftovers(&t.0));
            let attrs = std::fs::metadata(&original).unwrap().file_attributes();
            assert_ne!(attrs & 0x2, 0, "still hidden");
            let got = std::fs::read_to_string(format!("{}:Zone.Identifier", original.display()));
            assert_eq!(got.unwrap(), zone);
        }
    }

    #[test]
    fn swap_does_not_fall_back_on_other_failures() {
        let t = TempDir::new("zw-swap-nofallback");
        let (original, temp) = before_swap(&t);
        let got = replace_or_move(&original, &temp, &backup_path(&original), &|_, _, _| {
            Err(UNABLE_TO_REMOVE_REPLACED)
        });
        assert_eq!(got, Err(UNABLE_TO_REMOVE_REPLACED));
        assert_eq!(std::fs::read(&original).unwrap(), b"old");
        assert_eq!(std::fs::read(&temp).unwrap(), b"new");
    }

    #[test]
    fn rewrite_leaves_no_backup() {
        let t = TempDir::new("zw-no-backup");
        let z = t.file("a.zip");
        zip_of(&z, &[("a.txt", b"a"), ("b.txt", b"b")]);
        go(
            &z,
            &[ZipChange::Delete {
                inner: "a.txt".into(),
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["b.txt"]);
        assert!(leftovers(&t.0).is_empty(), "{:?}", leftovers(&t.0));
    }

    fn go(p: &std::path::Path, changes: &[ZipChange]) -> Result<(), i32> {
        rewrite(
            &wpath(p),
            changes,
            &Control::default(),
            &Counters::default(),
        )
    }

    fn src(t: &TempDir, name: &str, data: &[u8]) -> WPath {
        let f = t.file(name);
        std::fs::write(&f, data).unwrap();
        wpath(&f)
    }

    #[test]
    fn unchanged_entries_are_copied_raw() {
        let t = TempDir::new("zw-raw");
        let z = t.file("a.zip");
        zip_of(
            &z,
            &[
                ("one.txt", b"one one one"),
                ("dir/", b""),
                ("dir/two.txt", b"two"),
            ],
        );
        let before = raw_entries(&z);
        let s = src(&t, "new.txt", b"brand new");
        go(
            &z,
            &[ZipChange::AddFile {
                inner: "new.txt".into(),
                source: s,
                mtime: 0,
                attrs: 0,
            }],
        )
        .unwrap();
        let after = raw_entries(&z);
        assert_eq!(
            &after[..before.len()],
            &before[..],
            "same bytes, crc, method, order"
        );
        assert_eq!(read_entry(&z, "new.txt").unwrap(), b"brand new");
        assert!(no_temp_left(&t.0));
    }

    #[test]
    fn replace_delete_rename() {
        let t = TempDir::new("zw-rdr");
        let z = t.file("a.zip");
        zip_of(
            &z,
            &[
                ("a.txt", b"old a"),
                ("b.txt", b"bbb"),
                ("c.txt", b"ccc"),
                ("e.txt", b"eee"),
            ],
        );
        let s = src(&t, "a2.txt", b"new a");
        go(
            &z,
            &[
                ZipChange::AddFile {
                    inner: "a.txt".into(),
                    source: s,
                    mtime: 0,
                    attrs: 0,
                },
                ZipChange::Delete {
                    inner: "B.TXT".into(),
                },
                ZipChange::Rename {
                    from: "c.txt".into(),
                    to: "d.txt".into(),
                },
            ],
        )
        .unwrap();
        assert_eq!(read_entry(&z, "a.txt").unwrap(), b"new a");
        assert!(read_entry(&z, "b.txt").is_none());
        assert!(read_entry(&z, "c.txt").is_none());
        assert_eq!(read_entry(&z, "d.txt").unwrap(), b"ccc");
        assert_eq!(read_entry(&z, "e.txt").unwrap(), b"eee");
    }

    #[test]
    fn folder_rename_and_delete_tree() {
        let t = TempDir::new("zw-tree");
        let z = t.file("a.zip");
        zip_of(
            &z,
            &[
                ("sub/", b""),
                ("sub/x.txt", b"x"),
                ("sub/in/y.txt", b"y"),
                ("keep.txt", b"k"),
            ],
        );
        go(
            &z,
            &[ZipChange::RenameTree {
                from: "sub".into(),
                to: "new".into(),
            }],
        )
        .unwrap();
        let n = names(&z);
        assert!(
            n.contains(&"new/".to_string()) && n.contains(&"new/x.txt".to_string()),
            "{n:?}"
        );
        assert!(n.contains(&"new/in/y.txt".to_string()));
        assert!(!n.iter().any(|e| e.starts_with("sub")));
        go(
            &z,
            &[ZipChange::DeleteTree {
                inner: "new".into(),
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["keep.txt"]);
    }

    #[test]
    fn copy_within() {
        let t = TempDir::new("zw-copy");
        let z = t.file("a.zip");
        zip_of(&z, &[("x.txt", b"xx"), ("d/", b""), ("d/q.txt", b"q")]);
        go(
            &z,
            &[
                ZipChange::Copy {
                    from: "x.txt".into(),
                    to: "d\\x.txt".into(),
                },
                ZipChange::CopyTree {
                    from: "d".into(),
                    to: "e".into(),
                },
            ],
        )
        .unwrap();
        assert_eq!(read_entry(&z, "x.txt").unwrap(), b"xx");
        assert_eq!(read_entry(&z, "d/x.txt").unwrap(), b"xx");
        assert_eq!(read_entry(&z, "e/q.txt").unwrap(), b"q");
        assert_eq!(read_entry(&z, "d/q.txt").unwrap(), b"q");
    }

    #[test]
    fn add_folder_and_file_inside() {
        let t = TempDir::new("zw-adddir");
        let z = t.file("a.zip");
        zip_of(&z, &[("x.txt", b"xx")]);
        let s = src(&t, "f.txt", b"f");
        go(
            &z,
            &[
                ZipChange::AddDir {
                    inner: "New folder".into(),
                },
                ZipChange::AddFile {
                    inner: "New folder\\f.txt".into(),
                    source: s,
                    mtime: 0,
                    attrs: 0,
                },
            ],
        )
        .unwrap();
        let n = names(&z);
        assert!(n.contains(&"New folder/".to_string()), "{n:?}");
        assert_eq!(read_entry(&z, "New folder/f.txt").unwrap(), b"f");
    }

    #[test]
    fn last_entry_removed_leaves_empty_zip() {
        let t = TempDir::new("zw-empty");
        let z = t.file("a.zip");
        zip_of(&z, &[("only.txt", b"o")]);
        go(
            &z,
            &[ZipChange::Delete {
                inner: "only.txt".into(),
            }],
        )
        .unwrap();
        assert!(z.exists());
        assert!(names(&z).is_empty());
    }

    #[test]
    fn cancel_leaves_original_identical() {
        let t = TempDir::new("zw-cancel");
        let z = t.file("a.zip");
        zip_of(&z, &[("x.txt", b"xx")]);
        let before = std::fs::read(&z).unwrap();
        let s = src(&t, "big.bin", &vec![7u8; 4 << 20]);
        let ctl = Control::default();
        ctl.cancel();
        let r = rewrite(
            &wpath(&z),
            &[ZipChange::AddFile {
                inner: "big.bin".into(),
                source: s,
                mtime: 0,
                attrs: 0,
            }],
            &ctl,
            &Counters::default(),
        );
        assert_eq!(r, Err(crate::copy::file::E_ABORTED));
        assert_eq!(std::fs::read(&z).unwrap(), before);
        assert!(no_temp_left(&t.0));
    }

    #[test]
    fn failure_leaves_original_identical() {
        let t = TempDir::new("zw-fail");
        let z = t.file("a.zip");
        zip_of(&z, &[("x.txt", b"xx")]);
        let before = std::fs::read(&z).unwrap();
        let gone = wpath(&t.file("not-there.txt"));
        let r = go(
            &z,
            &[ZipChange::AddFile {
                inner: "n.txt".into(),
                source: gone,
                mtime: 0,
                attrs: 0,
            }],
        );
        assert!(r.is_err());
        assert_eq!(std::fs::read(&z).unwrap(), before);
        assert!(no_temp_left(&t.0));
    }

    #[test]
    fn locked_archive_fails_cleanly() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = TempDir::new("zw-locked");
        let z = t.file("a.zip");
        zip_of(&z, &[("x.txt", b"xx")]);
        let before = std::fs::read(&z).unwrap();
        // Another program has it open for writing (read sharing only).
        let hold = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0x1)
            .open(&z)
            .unwrap();
        let r = go(
            &z,
            &[ZipChange::Delete {
                inner: "x.txt".into(),
            }],
        );
        assert!(r.is_err(), "{r:?}");
        drop(hold);
        assert_eq!(std::fs::read(&z).unwrap(), before);
        assert!(no_temp_left(&t.0));
    }

    #[test]
    fn keeps_motw_attributes_and_comment() {
        use std::os::windows::fs::MetadataExt;
        let t = TempDir::new("zw-motw");
        let z = t.file("a.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&z).unwrap());
            w.set_comment("hello comment").unwrap();
            w.start_file("x.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(b"xx").unwrap();
            w.finish().unwrap();
        }
        let zone = "[ZoneTransfer]\r\nZoneId=3\r\n";
        std::fs::write(format!("{}:Zone.Identifier", z.display()), zone).unwrap();
        let hidden = 0x2;
        crate::archive::extract::tests_set_attributes(&z, hidden);
        go(
            &z,
            &[ZipChange::Delete {
                inner: "x.txt".into(),
            }],
        )
        .unwrap();
        let got = std::fs::read_to_string(format!("{}:Zone.Identifier", z.display())).unwrap();
        assert_eq!(got, zone);
        assert_ne!(std::fs::metadata(&z).unwrap().file_attributes() & hidden, 0);
        let za = zip::ZipArchive::new(std::fs::File::open(&z).unwrap()).unwrap();
        assert_eq!(za.comment(), b"hello comment");
    }

    #[test]
    fn epub_mimetype_stays_first() {
        let t = TempDir::new("zw-epub");
        let z = t.file("book.epub");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&z).unwrap());
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            w.start_file("mimetype", stored).unwrap();
            w.write_all(b"application/epub+zip").unwrap();
            w.start_file("OEBPS/c.xhtml", zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(b"<html/>").unwrap();
            w.finish().unwrap();
        }
        let s = src(&t, "n.css", b"body{}");
        go(
            &z,
            &[ZipChange::AddFile {
                inner: "OEBPS\\n.css".into(),
                source: s,
                mtime: 0,
                attrs: 0,
            }],
        )
        .unwrap();
        let e = raw_entries(&z);
        assert_eq!(e[0].0, "mimetype");
        assert_eq!(e[0].3, "Stored");
    }

    #[test]
    fn added_file_keeps_time_and_attributes() {
        let t = TempDir::new("zw-meta");
        let z = t.file("a.zip");
        zip_of(&z, &[("x.txt", b"xx")]);
        let s = src(&t, "m.txt", b"m");
        // 2023-11-14 22:13:20 UTC
        let ft = crate::archive::unix_to_filetime(1_700_000_000);
        go(
            &z,
            &[ZipChange::AddFile {
                inner: "m.txt".into(),
                source: s,
                mtime: ft,
                attrs: 0x1,
            }],
        )
        .unwrap();
        let mut za = zip::ZipArchive::new(std::fs::File::open(&z).unwrap()).unwrap();
        let f = za.by_name("m.txt").unwrap();
        assert_eq!(f.external_attributes() & 0x1, 0x1, "read-only kept");
        let dt = f.last_modified().unwrap();
        assert_eq!(dt.year(), 2023);
    }

    #[test]
    fn names_differing_in_case_are_refused() {
        let t = TempDir::new("zw-case");
        let z = t.file("a.zip");
        zip_of(
            &z,
            &[
                ("readme.txt", b"lower"),
                ("README.TXT", b"UPPER"),
                ("x.txt", b"xxxxx"),
            ],
        );
        let before = std::fs::read(&z).unwrap();
        let r = go(
            &z,
            &[ZipChange::Delete {
                inner: "readme.txt".into(),
            }],
        );
        assert_eq!(r, Err(E_DUPLICATE_NAMES));
        assert_eq!(std::fs::read(&z).unwrap(), before, "unchanged");
        // A change that does not touch them still works.
        go(
            &z,
            &[ZipChange::Delete {
                inner: "x.txt".into(),
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["readme.txt", "README.TXT"]);
    }

    /// The name the panel shows for the stored entry `stored` among `entries` (files).
    fn shown_name(entries: &[&str], stored: &str) -> String {
        let flat: Vec<(&str, bool)> = entries.iter().map(|e| (*e, e.ends_with('/'))).collect();
        let at = entries.iter().position(|e| *e == stored).unwrap();
        let ix = crate::archive::index::from_raw_for_tests(&flat);
        let parent = match stored.trim_end_matches('/').rsplit_once('/') {
            Some((p, _)) => p.replace('/', "\\"),
            None => String::new(),
        };
        let w: Vec<u16> = parent.encode_utf16().collect();
        let e = ix
            .list(&w)
            .unwrap()
            .iter()
            .find(|e| e.locator == crate::archive::Locator::Zip(at))
            .unwrap();
        String::from_utf16_lossy(&e.entry.name)
    }

    #[test]
    fn delete_takes_the_entry_shown_under_that_name() {
        // `A.TXT` clashes with `a.txt` and is shown as `A (2).TXT`; the stored
        // `A (2).TXT` is shown under yet another name.
        let t = TempDir::new("zw-shown-delete");
        let z = t.file("a.zip");
        let stored = ["a.txt", "A.TXT", "A (2).TXT"];
        zip_of(
            &z,
            &[
                ("a.txt", b"lower"),
                ("A.TXT", b"UPPER"),
                ("A (2).TXT", b"real two"),
            ],
        );
        assert_eq!(shown_name(&stored, "A.TXT"), "A (2).TXT");
        go(
            &z,
            &[ZipChange::Delete {
                inner: "A (2).TXT".into(),
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["a.txt", "A (2).TXT"]);
        assert_eq!(read_entry(&z, "A (2).TXT").unwrap(), b"real two");
        assert_eq!(read_entry(&z, "a.txt").unwrap(), b"lower");
    }

    #[test]
    fn delete_of_a_shown_clash_name_without_the_real_one_still_deletes() {
        // Only `a.txt` and `A.TXT`: deleting the row `A (2).TXT` deletes `A.TXT`.
        let t = TempDir::new("zw-shown-delete2");
        let z = t.file("a.zip");
        zip_of(&z, &[("a.txt", b"lower"), ("A.TXT", b"UPPER")]);
        go(
            &z,
            &[ZipChange::Delete {
                inner: "A (2).TXT".into(),
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["a.txt"]);
    }

    #[test]
    fn delete_tree_of_a_folder_keeps_a_file_of_the_same_name() {
        let t = TempDir::new("zw-tree-clash");
        let z = t.file("a.zip");
        zip_of(&z, &[("x", b"file x"), ("x/y", b"y"), ("other.txt", b"o")]);
        go(&z, &[ZipChange::DeleteTree { inner: "x".into() }]).unwrap();
        assert_eq!(names(&z), ["x", "other.txt"]);
        assert_eq!(read_entry(&z, "x").unwrap(), b"file x");
        // The file, shown as `x (2)`, is deleted by that name.
        go(
            &z,
            &[ZipChange::Delete {
                inner: "x (2)".into(),
            }],
        )
        .unwrap();
        assert_eq!(
            names(&z),
            ["x", "other.txt"],
            "no `x (2)` now: nothing to do"
        );
    }

    #[test]
    fn a_folder_takes_its_hidden_ds_store_along() {
        let t = TempDir::new("zw-ds-store");
        let z = t.file("a.zip");
        zip_of(
            &z,
            &[
                ("d/f.txt", b"f"),
                ("d/.DS_Store", b"mac"),
                ("__MACOSX/d/._f.txt", b"fork"),
            ],
        );
        go(
            &z,
            &[ZipChange::RenameTree {
                from: "d".into(),
                to: "e".into(),
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["e/f.txt", "e/.DS_Store", "__MACOSX/d/._f.txt"]);
        go(&z, &[ZipChange::DeleteTree { inner: "e".into() }]).unwrap();
        assert_eq!(names(&z), ["__MACOSX/d/._f.txt"]);
    }

    #[test]
    fn rename_of_a_file_shown_under_a_clash_name_renames_that_file() {
        let t = TempDir::new("zw-shown-rename");
        let z = t.file("a.zip");
        zip_of(&z, &[("x", b"file x"), ("x/y", b"y")]);
        go(
            &z,
            &[ZipChange::Rename {
                from: "x (2)".into(),
                to: "z".into(),
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["z", "x/y"]);
        assert_eq!(read_entry(&z, "z").unwrap(), b"file x");
    }

    #[test]
    fn a_file_added_into_a_folder_shown_under_another_name_goes_into_that_folder() {
        // `d` and `D` are files (shown `d`, `D (2)`), so the folder `D (2)` is shown under
        // another name; adding into the shown folder must add into the stored one.
        let t = TempDir::new("zw-shown-folder");
        let z = t.file("a.zip");
        let stored = ["d", "D", "D (2)/f.txt"];
        zip_of(&z, &[("d", b"d"), ("D", b"D"), ("D (2)/f.txt", b"f")]);
        let ix = crate::archive::index::from_raw_for_tests(&[
            ("d", false),
            ("D", false),
            ("D (2)/f.txt", false),
        ]);
        let folder = ix
            .list(&[])
            .unwrap()
            .iter()
            .find(|e| e.entry.is_dir())
            .map(|e| String::from_utf16_lossy(&e.entry.name))
            .unwrap();
        assert_ne!(folder, "D (2)", "{stored:?}: the folder is shown renamed");
        let s = src(&t, "n.txt", b"new");
        go(
            &z,
            &[ZipChange::AddFile {
                inner: format!("{folder}\\n.txt"),
                source: s,
                mtime: 0,
                attrs: 0,
            }],
        )
        .unwrap();
        assert_eq!(read_entry(&z, "D (2)/n.txt").unwrap(), b"new");
    }

    #[test]
    fn identical_names_are_refused() {
        // Two entries named a.txt: the reader shows one, a rewrite would drop the other.
        let t = TempDir::new("zw-dup");
        let z = t.file("a.zip");
        zip_of(&z, &[("a.txt", b"one"), ("b.txt", b"bbb")]);
        // Rename b.txt to a.txt in place (same length) in both headers.
        let mut bytes = std::fs::read(&z).unwrap();
        for i in 0..bytes.len() - 5 {
            if &bytes[i..i + 5] == b"b.txt" {
                bytes[i] = b'a';
            }
        }
        std::fs::write(&z, &bytes).unwrap();
        let r = go(
            &z,
            &[ZipChange::AddDir {
                inner: "New".into(),
            }],
        );
        assert_eq!(r, Err(E_DUPLICATE_NAMES));
        assert_eq!(std::fs::read(&z).unwrap(), bytes, "unchanged");
    }
}
