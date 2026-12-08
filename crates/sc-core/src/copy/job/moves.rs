//! Moving. On one volume with the `*.*` mask, each top-level folder whose target does not
//! exist yet is renamed in one step. Everything else goes file by file through the lanes:
//! renamed on the same volume, copied and then deleted across volumes. At the end, source
//! folders that are empty are removed, deepest first.
//!
//! A source is never deleted before its copy succeeded: a rename is atomic, and the
//! copy-then-delete path deletes only after `CopyFile2` (or the overwrite swap) succeeded.

use super::{
    ATTR_DIRECTORY, ATTR_READONLY, BLOCKING_ATTRS, Choice, E_ACCESSDENIED, E_IS_FOLDER, Fail, Job,
    Lane, Outcome, SETTABLE_ATTRS, copy_fail, lock, set_attrs, stat,
};
use crate::copy::Kind;
use crate::copy::plan::PlanFile;
use crate::path::WPath;
use crate::sort::starts_with_ignore_case;
use std::sync::atomic::Ordering;
use windows::Win32::Foundation::{CloseHandle, MAX_PATH};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, DeleteFileW, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetFileInformationByHandle, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    MOVE_FILE_FLAGS, MOVEFILE_REPLACE_EXISTING, MoveFileExW, OPEN_EXISTING, RemoveDirectoryW,
};
use windows::core::PCWSTR;

/// `HRESULT_FROM_WIN32(ERROR_NOT_SAME_DEVICE)`: a rename cannot cross volumes.
pub(super) const E_NOT_SAME_DEVICE: i32 = 0x8007_0011u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_FILE_EXISTS)`, reported for a move whose existing target is
/// its own source (seen through a subst drive, say): refused, so the source is never
/// deleted as if it were a copy.
pub(super) const E_SAME_FILE: i32 = 0x8007_0050u32 as i32;
const ATTR_REPARSE_POINT: u32 = 0x400;
const BACKSLASH: u16 = b'\\' as u16;

/// How one file gets to its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Method {
    Copy,
    /// Across volumes: copy, then delete the source once the copy succeeded.
    CopyThenDelete,
    /// On one volume: `MoveFileExW`, instant and atomic.
    Rename,
}

impl Job<'_> {
    /// How the files of top-level item `top` are moved (or copied).
    pub(super) fn method(&self, top: Option<usize>) -> Method {
        if self.spec.kind == Kind::Copy {
            return Method::Copy;
        }
        let same = top.zip(self.same_vol.get()).is_some_and(|(k, v)| v[k]);
        if same {
            Method::Rename
        } else {
            Method::CopyThenDelete
        }
    }

    /// Notes which top-level items are on the target's volume, then, with the `*.*` mask,
    /// renames each such folder whose target does not exist yet. A folder whose target
    /// exists, or whose rename is refused for any reason, is merged file by file, which
    /// asks about each colliding file and reports each real error. Top-level files always
    /// go through the lanes. Runs after the target folder exists.
    pub(super) fn move_whole_folders(&self) {
        let target = self.target_dir();
        // The sources usually share one folder: ask once per folder in a row.
        let mut last: Option<(WPath, bool)> = None;
        let same: Vec<bool> = self
            .spec
            .sources
            .iter()
            .map(|s| {
                let folder = s.parent().map_or_else(|| s.clone(), |(d, _)| d);
                if let Some((f, v)) = &last
                    && *f == folder
                {
                    return *v;
                }
                let v = same_volume(&folder, &target);
                last = Some((folder, v));
                v
            })
            .collect();
        let same = self.same_vol.get_or_init(|| same);
        if !self.spec.mask.is_match_all() {
            // Only matching files move: whole folders cannot.
            return;
        }
        let n = self.spec.sources.len();
        let (mut files, mut bytes) = (vec![0u64; n], vec![0u64; n]);
        for (i, f) in self.plan.files.iter().enumerate() {
            if let Some(k) = self.file_top[i] {
                files[k] += 1;
                bytes[k] += f.size;
            }
        }
        for (r, d) in self.plan.dirs.iter().enumerate() {
            let Some(k) = self.dir_top[r] else {
                continue;
            };
            // Only the root folder of a top-level item.
            if d.source != self.spec.sources[k] || !same[k] {
                continue;
            }
            if !self.ctl().wait_if_paused() {
                return;
            }
            if stat(&d.target).is_some() || rename(&d.source, &d.target, false).is_err() {
                continue;
            }
            self.moved_whole[k].store(true, Ordering::Relaxed);
            self.remaining[k].store(0, Ordering::Relaxed);
            // Instant, yet the progress shows its files and bytes as done.
            self.sh.files_done.fetch_add(files[k], Ordering::Relaxed);
            self.sh.bytes_passed.fetch_add(bytes[k], Ordering::Relaxed);
            lock(&self.totals).files_copied += files[k];
        }
    }

    /// Whether the planned folder or file belongs to an item renamed as a whole.
    pub(super) fn moved_as_whole(&self, top: Option<usize>) -> bool {
        top.is_some_and(|k| self.moved_whole[k].load(Ordering::Relaxed))
    }

    /// Renames the file to `dst`, which did not exist.
    pub(super) fn rename_to(&self, f: &PlanFile, dst: &WPath, lane: &Lane) -> Result<(), Fail> {
        rename(&f.source, dst, false).map_err(|hr| copy_fail(f, dst, hr))?;
        credit(lane, f.size);
        Ok(())
    }

    /// Replaces the existing target file by renaming the source over it. Its blocking
    /// attributes are cleared first and put back if the rename fails. A folder is never
    /// replaced by a file.
    pub(super) fn rename_over(
        &self,
        f: &PlanFile,
        old_attrs: u32,
        lane: &Lane,
    ) -> Result<(), Fail> {
        if old_attrs & ATTR_DIRECTORY != 0 {
            return Err(Fail {
                path: f.target.clone(),
                hr: E_IS_FOLDER,
                target_denied: false,
            });
        }
        let blocking = old_attrs & BLOCKING_ATTRS;
        if blocking != 0 {
            set_attrs(&f.target, old_attrs & SETTABLE_ATTRS & !blocking);
        }
        if let Err(hr) = rename(&f.source, &f.target, true) {
            if blocking != 0 {
                set_attrs(&f.target, old_attrs & SETTABLE_ATTRS);
            }
            return Err(copy_fail(f, &f.target, hr));
        }
        credit(lane, f.size);
        Ok(())
    }

    /// After a successful copy: deletes the source, asking about errors. The copy stays
    /// in any case; a source that could not be deleted is listed as skipped or failed.
    /// Runs even if a cancel came during the copy, which finished anyway.
    pub(super) fn delete_source(&self, f: &PlanFile) -> Outcome {
        loop {
            let Err(hr) = delete_moved(&f.source) else {
                return Outcome::Copied;
            };
            match self.on_error(&f.source, hr, hr == E_ACCESSDENIED) {
                Choice::Retry => {}
                Choice::Skip => {
                    lock(&self.totals).skipped.push(f.source.clone());
                    return Outcome::Copied;
                }
                Choice::SkipSilently => {
                    lock(&self.totals).failed.push((f.source.clone(), hr));
                    return Outcome::Copied;
                }
                // Both copies stay; the item counts as not finished (for "Use Windows copy").
                Choice::Stop => return Outcome::Stopped,
            }
        }
    }

    /// Removes source folders, deepest first, whose target folder exists (created or
    /// merged into). `RemoveDirectoryW` refuses a folder with anything left in it (a
    /// skipped, failed or non-matching file, a link), so those stay. Folder links are left
    /// alone: removing one would not depend on what is left behind it.
    pub(super) fn remove_empty_sources(&self) {
        for (i, d) in self.plan.dirs.iter().enumerate().rev() {
            if self.dir_made[i].load(Ordering::Relaxed) && d.attrs & ATTR_REPARSE_POINT == 0 {
                remove_empty_dir(&d.source, d.attrs);
            }
        }
    }

    /// Links below items renamed as a whole moved with them.
    pub(super) fn links_left(&self, links: &mut Vec<WPath>) {
        links.retain(|l| {
            !self
                .spec
                .sources
                .iter()
                .enumerate()
                .any(|(k, s)| self.moved_as_whole(Some(k)) && is_under(l, s))
        });
    }
}

/// A renamed file counts as fully transferred.
fn credit(lane: &Lane, size: u64) {
    lane.counters.file_done.store(size, Ordering::Relaxed);
    lane.counters.bytes_done.fetch_add(size, Ordering::Relaxed);
}

fn eq_ignore_case(a: &[u16], b: &[u16]) -> bool {
    a.len() == b.len() && starts_with_ignore_case(a, b)
}

/// Whether `path` lies below the folder `dir` (as built by joining names to it).
fn is_under(path: &WPath, dir: &WPath) -> bool {
    let (p, d) = (path.as_wide(), dir.as_wide());
    p.len() > d.len()
        && p.starts_with(d)
        && (d.last() == Some(&BACKSLASH) || p[d.len()] == BACKSLASH)
}

/// Whether `a` and `b` are on one volume, so a rename can move between them. Compares the
/// volume names (`\\?\Volume{GUID}\`) of their mount points; a path with no volume name
/// (a network share, a subst drive) is identified by its mount path. False when either
/// cannot be resolved, which leads to the always-safe copy-then-delete.
pub(super) fn same_volume(a: &WPath, b: &WPath) -> bool {
    match (volume_id(a), volume_id(b)) {
        (Some(x), Some(y)) => eq_ignore_case(&x, &y),
        _ => false,
    }
}

fn volume_id(path: &WPath) -> Option<Vec<u16>> {
    let full = path.to_extended();
    // The mount point is a prefix of the path (plus a backslash).
    let mut mount = vec![0u16; full.len().max(MAX_PATH as usize) + 2];
    // SAFETY: `full` is a NUL-terminated UTF-16 path; `mount` is a writable buffer whose
    // length the binding passes along. Both outlive the call.
    unsafe { GetVolumePathNameW(PCWSTR(full.as_ptr()), &mut mount) }.ok()?;
    let len = mount.iter().position(|&c| c == 0)?;
    mount.truncate(len);
    // \\?\C:\ -> C:\ (GetVolumeNameForVolumeMountPointW wants the plain form).
    let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
    if mount.starts_with(&prefix) && mount.get(5) == Some(&(b':' as u16)) {
        mount.drain(..4);
    }
    mount.push(0);
    let mut volume = [0u16; 64];
    // SAFETY: `mount` is NUL-terminated and ends with a backslash; `volume` is a writable
    // buffer whose length the binding passes along. Both outlive the call.
    if unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(mount.as_ptr()), &mut volume) }.is_ok() {
        let n = volume.iter().position(|&c| c == 0)?;
        return Some(volume[..n].to_vec());
    }
    mount.pop();
    Some(mount)
}

/// `MoveFileExW` without `MOVEFILE_COPY_ALLOWED`: a rename only, never a hidden copy.
fn rename(from: &WPath, to: &WPath, replace: bool) -> Result<(), i32> {
    let flags = if replace {
        MOVEFILE_REPLACE_EXISTING
    } else {
        MOVE_FILE_FLAGS(0)
    };
    let (f, t) = (from.to_extended(), to.to_extended());
    // SAFETY: both are NUL-terminated UTF-16 paths that outlive the call.
    unsafe { MoveFileExW(PCWSTR(f.as_ptr()), PCWSTR(t.as_ptr()), flags) }.map_err(|e| e.code().0)
}

/// Deletes a moved file's source. A read-only one has that attribute cleared first, and
/// put back if the delete still fails.
fn delete_moved(path: &WPath) -> Result<(), i32> {
    let w = path.to_extended();
    let p = PCWSTR(w.as_ptr());
    // SAFETY: `w` is a NUL-terminated UTF-16 path that outlives every call below.
    let hr = match unsafe { DeleteFileW(p) } {
        Ok(()) => return Ok(()),
        Err(e) => e.code().0,
    };
    let Some(s) = stat(path).filter(|s| hr == E_ACCESSDENIED && s.attrs & ATTR_READONLY != 0)
    else {
        return Err(hr);
    };
    set_attrs(path, s.attrs & SETTABLE_ATTRS & !ATTR_READONLY);
    // SAFETY: as above.
    unsafe { DeleteFileW(p) }.map_err(|e| {
        set_attrs(path, s.attrs & SETTABLE_ATTRS);
        e.code().0
    })
}

/// Removes a folder only if it is empty; a read-only one has that attribute cleared first,
/// and put back if it stays.
fn remove_empty_dir(path: &WPath, attrs: u32) {
    let w = path.to_extended();
    let p = PCWSTR(w.as_ptr());
    // SAFETY: `w` is a NUL-terminated UTF-16 path that outlives every call below.
    if unsafe { RemoveDirectoryW(p) }.is_ok() || attrs & ATTR_READONLY == 0 {
        return;
    }
    set_attrs(path, attrs & SETTABLE_ATTRS & !ATTR_READONLY);
    // SAFETY: as above.
    if unsafe { RemoveDirectoryW(p) }.is_err() {
        set_attrs(path, attrs & SETTABLE_ATTRS);
    }
}

/// Volume serial and file index of whatever is at `path` (a link not followed).
pub(super) fn file_id(path: &WPath) -> Option<(u32, u32, u32)> {
    let w = path.to_extended();
    // SAFETY: `w` is a NUL-terminated UTF-16 path that outlives the call. Access 0 only
    // reads metadata; backup semantics let folders open too.
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `h` is a valid handle and `info` a writable struct; the handle is closed once.
    let ok = unsafe {
        let ok = GetFileInformationByHandle(h, &mut info).is_ok();
        let _ = CloseHandle(h);
        ok
    };
    ok.then_some((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

/// Whether two paths name the same file. False when either cannot be opened.
pub(super) fn same_file(a: &WPath, b: &WPath) -> bool {
    matches!((file_id(a), file_id(b)), (Some(x), Some(y)) if x == y)
}
