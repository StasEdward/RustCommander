//! Writing a changed archive beside the original and putting it in its place, for every
//! format that can be changed. A failure or Cancel at any point leaves the original as it
//! was and no temp file behind.

use super::extract::free_space_ok;
use super::{E_FILE_READ_ONLY, io_hr};
use crate::path::WPath;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// HRESULT_FROM_WIN32(ERROR_DISK_FULL).
pub const E_DISK_FULL: i32 = 0x8007_0070_u32 as i32;

/// A rewrite in progress: the original, open and closed to writers, and the temp file the
/// new archive goes to. Dropped without `commit`, it deletes the temp file.
pub(crate) struct Rewrite {
    /// The `\\?\` form for every step, the swap included: `ReplaceFileW` and `MoveFileExW`
    /// do not add it themselves, so a long path would fail only at the very end.
    path: PathBuf,
    temp: Option<PathBuf>,
}

impl Rewrite {
    /// Opens `archive` for a rewrite that adds `added` bytes: refuses a file with the
    /// read-only attribute (the swap would fail on it after all the work), removes temp
    /// files of runs that crashed and checks the free space.
    pub(crate) fn begin(archive: &WPath, added: u64) -> Result<(Rewrite, File), i32> {
        use std::os::windows::fs::OpenOptionsExt;
        let path = extended(archive);
        // Read it without letting anyone write it meanwhile; fails if someone is writing it.
        const SHARE_READ_DELETE: u32 = 0x1 | 0x4;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ_DELETE)
            .open(&path)
            .map_err(|e| io_hr(&e))?;
        let md = file.metadata().map_err(|e| io_hr(&e))?;
        if md.permissions().readonly() {
            return Err(E_FILE_READ_ONLY);
        }
        if on_local_disk(archive) {
            remove_stale_temps(&path, std::process::id(), &super::process_alive);
        }
        if let Some((dir, _)) = archive.parent()
            && free_space_ok(&dir, md.len() + added).is_err()
        {
            return Err(E_DISK_FULL);
        }
        Ok((Rewrite { path, temp: None }, file))
    }

    /// The new, empty temp file.
    pub(crate) fn create_temp(&mut self) -> Result<File, i32> {
        let temp = temp_path(&self.path);
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| io_hr(&e))?;
        self.temp = Some(temp);
        Ok(file)
    }

    /// Flushes `new`, the finished temp file, and swaps it in for the original. The caller
    /// has closed its handle on the original.
    pub(crate) fn commit(mut self, new: File) -> Result<(), i32> {
        new.sync_all().map_err(|e| io_hr(&e))?;
        drop(new);
        let Some(temp) = self.temp.clone() else {
            return Ok(()); // nothing was written
        };
        let swapped = swap_in(&self.path, &temp, &replace_file);
        // Without the original, the temp file may be the only copy left: it stays.
        if swapped.is_ok() || !self.path.exists() {
            self.temp = None;
        }
        swapped
    }
}

impl Drop for Rewrite {
    fn drop(&mut self) {
        if let Some(p) = self.temp.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// `p` in its `\\?\` form, for std and Win32 file calls.
#[cfg(windows)]
pub(crate) fn extended(p: &WPath) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    let wide = p.to_extended();
    PathBuf::from(std::ffi::OsString::from_wide(
        &wide[..wide.len().saturating_sub(1)],
    ))
}

#[cfg(not(windows))]
pub(crate) fn extended(p: &WPath) -> PathBuf {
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

/// Removes this archive's temp and backup files (`name.rc-tmp-<pid>-<n>`,
/// `name.rc-bak-<pid>-<n>`, see [`temp_path`] and [`backup_path`]) left by a run that
/// ended without cleaning up: a crash or a power cut part way through a rewrite. Called
/// while the archive is open, so a leftover is never its only copy. Files of this
/// process and of any process that may still be running (`is_alive`) stay: such a file
/// can belong to a rewrite in progress.
fn remove_stale_temps(archive: &Path, own_pid: u32, is_alive: &dyn Fn(u32) -> bool) {
    let (Some(dir), Some(name)) = (archive.parent(), archive.file_name()) else {
        return;
    };
    let name = name.to_string_lossy();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    for e in entries.flatten() {
        let file = e.file_name();
        let Some(file) = file.to_str() else {
            continue;
        };
        if !file
            .get(..name.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(&name))
        {
            continue;
        }
        let rest = &file[name.len()..];
        let Some(ids) = rest
            .strip_prefix(".rc-tmp-")
            .or_else(|| rest.strip_prefix(".rc-bak-"))
        else {
            continue;
        };
        let Some((pid, n)) = ids.split_once('-') else {
            continue;
        };
        if !digits(pid) || !digits(n) {
            continue;
        }
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        if pid != own_pid && !is_alive(pid) && e.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Whether the archive is on a disk of this computer. On a share, the process ids in
/// leftover names may be another computer's, so they say nothing here.
#[cfg(windows)]
fn on_local_disk(archive: &WPath) -> bool {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::core::PCWSTR;
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    let w = archive.as_wide();
    if w.len() < 2 || w[1] != u16::from(b':') {
        return false; // a UNC path
    }
    let root = [w[0], u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: `root` is NUL-terminated and outlives the call, which does no I/O.
    let kind = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
    kind == DRIVE_FIXED || kind == DRIVE_REMOVABLE
}

#[cfg(not(windows))]
fn on_local_disk(_: &WPath) -> bool {
    false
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

    #[test]
    fn dropping_a_rewrite_removes_its_temp() {
        let t = TempDir::new("swap-drop");
        let a = t.file("a.tar");
        std::fs::write(&a, b"old").unwrap();
        let (mut rw, original) = Rewrite::begin(&wpath(&a), 0).unwrap();
        let new = rw.create_temp().unwrap();
        assert_eq!(leftovers(&t.0).len(), 1);
        drop(new);
        drop(original);
        drop(rw);
        assert!(leftovers(&t.0).is_empty(), "{:?}", leftovers(&t.0));
        assert_eq!(std::fs::read(&a).unwrap(), b"old");
    }

    #[test]
    fn begin_refuses_a_read_only_file() {
        let t = TempDir::new("swap-ro");
        let a = t.file("a.tar");
        std::fs::write(&a, b"old").unwrap();
        crate::archive::extract::tests_set_attributes(&a, 0x1);
        let got = Rewrite::begin(&wpath(&a), 0).map(|_| ());
        crate::archive::extract::tests_set_attributes(&a, 0x80);
        assert_eq!(got, Err(E_FILE_READ_ONLY));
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
    const NOT_SUPPORTED: i32 = 0x8007_0032u32 as i32; // ERROR_NOT_SUPPORTED
    const INVALID_FUNCTION: i32 = 0x8007_0001u32 as i32; // ERROR_INVALID_FUNCTION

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
    fn leftovers_of_runs_that_are_gone_are_removed_and_nothing_else() {
        let t = TempDir::new("zw-stale");
        let z = t.file("a.zip");
        std::fs::write(&z, b"zip").unwrap();
        let me = std::process::id();
        let mine = format!("a.zip.rc-tmp-{me}-4");
        let names = [
            "a.zip.rc-tmp-111-1",
            "a.zip.rc-bak-111-2",
            "a.zip.rc-tmp-222-3",
            mine.as_str(),
            "b.zip.rc-tmp-111-1",
            "a.zip.rc-tmp-111",
            "a.zip.rc-tmp-x-1",
            "a.zip.rc-tmp-111-1-2",
        ];
        for n in names {
            std::fs::write(t.file(n), b"left").unwrap();
        }
        remove_stale_temps(&z, me, &|pid| pid == 222);
        let mut want = vec![
            "a.zip.rc-tmp-111".to_string(),
            "a.zip.rc-tmp-111-1-2".to_string(),
            "a.zip.rc-tmp-222-3".to_string(),
            mine.clone(),
            "a.zip.rc-tmp-x-1".to_string(),
            "b.zip.rc-tmp-111-1".to_string(),
        ];
        want.sort();
        assert_eq!(
            leftovers(&t.0),
            want,
            "only this archive's, of a process that is gone, in our exact form"
        );
    }
}
