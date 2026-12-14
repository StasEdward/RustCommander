//! Moving. On one volume with the `*.*` mask, each top-level folder whose target does not
//! exist yet is renamed in one step, and that before anything is scanned (`rename_first`):
//! such a folder is never read, however much it holds, and the summary counts it as one
//! folder. Everything else goes file by file through the lanes:
//! renamed on the same volume, copied and then deleted across volumes. At the end, source
//! folders that are empty are removed, deepest first.
//!
//! A source is never deleted before its copy succeeded: a rename is atomic, and the
//! copy-then-delete path deletes only after `CopyFile2` (or the overwrite swap) succeeded.
//!
//! A selected folder link (junction or folder symlink) moves as one item and the folder
//! it points to is never touched. On the same volume the link itself is renamed, with
//! the mask ignored and one item-level conflict question. Across volumes its contents
//! are copied (all of them, without the mask) and no file behind it is deleted; when
//! everything under it was copied, only the link is removed.

use super::{
    ATTR_DIRECTORY, ATTR_READONLY, BLOCKING_ATTRS, Choice, ConflictInfo, E_ACCESSDENIED,
    E_ALREADY_EXISTS, E_FILE_EXISTS, E_IS_FOLDER, E_SAME_FILE, Fail, Job, JobSpec, Lane, Outcome,
    SETTABLE_ATTRS, copy_fail, is_dir, lock, set_attrs, stat,
};
use crate::copy::file::Control;
use crate::copy::names::{Decision, auto_rename};
use crate::copy::plan::{Plan, PlanDir, PlanFile, scan};
use crate::copy::{Kind, Target};
use crate::mask::MaskSet;
use crate::path::WPath;
use crate::sort::starts_with_ignore_case;
use std::os::windows::fs::MetadataExt;
use std::sync::atomic::{AtomicBool, Ordering};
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
        if self.spec.kind == Kind::Copy || self.is_link_item(top) {
            // Nothing behind a selected folder link is ever deleted.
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
    /// asks about each colliding file and reports each real error. A selected folder link
    /// on the same volume is renamed whatever the mask (see [`Job::move_link`]). Top-level
    /// files always go through the lanes. Runs after the target folder exists.
    pub(super) fn move_whole_folders(&self) {
        let target = self.target_dir();
        // The sources usually share one folder: ask once per folder in a row.
        let mut last: Option<(WPath, bool)> = None;
        let mut same: Vec<bool> = self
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
        // With another mask only matching files move, so whole folders cannot.
        let whole_folders = self.spec.mask.is_match_all();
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
            let link = self.is_link_item(Some(k));
            if !link && !whole_folders {
                continue;
            }
            if !self.ctl().wait_if_paused() {
                break;
            }
            if link {
                match self.move_link(k, d) {
                    LinkStep::Moved => self.settled(k, files[k], bytes[k], true),
                    LinkStep::Skipped => self.settled(k, files[k], bytes[k], false),
                    // Copied across after all, like a link on another volume.
                    LinkStep::OtherVolume => same[k] = false,
                    LinkStep::Stop => break,
                }
                continue;
            }
            if stat(&d.target).is_some() || rename(&d.source, &d.target, false).is_err() {
                continue;
            }
            self.settled(k, files[k], bytes[k], true);
        }
        let _ = self.same_vol.set(same);
    }

    /// Top-level item `k` is done as a whole: renamed (`moved`), or skipped. Instant, yet
    /// the progress shows its files and bytes as done.
    fn settled(&self, k: usize, files: u64, bytes: u64, moved: bool) {
        self.moved_whole[k].store(true, Ordering::Relaxed);
        self.remaining[k].store(0, Ordering::Relaxed);
        self.sh.files_done.fetch_add(files, Ordering::Relaxed);
        self.sh.bytes_passed.fetch_add(bytes, Ordering::Relaxed);
        if moved {
            // One item moved; what it holds is not counted as files moved.
            lock(&self.totals).folders_moved += 1;
        }
    }

    /// Renames a selected folder link on the same volume: the link itself, never what is
    /// behind it. An existing target is one item-level conflict. "Overwrite" replaces
    /// only an empty folder or a link (`RemoveDirectoryW` refuses anything else), and is
    /// a skip otherwise; nothing is merged through the link.
    fn move_link(&self, k: usize, d: &PlanDir) -> LinkStep {
        let skip = |failed: Option<i32>| {
            let mut totals = lock(&self.totals);
            match failed {
                Some(hr) => totals.failed.push((d.source.clone(), hr)),
                None => totals.skipped.push(d.source.clone()),
            }
            self.trouble(Some(k));
            LinkStep::Skipped
        };
        let mut dst = d.target.clone();
        let mut exists_rounds = 0;
        loop {
            if self.ctl().is_cancelled() {
                return LinkStep::Stop;
            }
            let mut old = stat(&dst);
            // The "existing target" may be the link itself: never a conflict, never
            // removed. A change of case only is a plain rename; anything else (its own
            // folder as the target, another path to it) is refused.
            if old.is_some() && same_file(&d.source, &dst) {
                let (s, t) = (d.source.as_wide(), dst.as_wide());
                if s == t || !eq_ignore_case(s, t) {
                    return skip(Some(E_SAME_FILE));
                }
                old = None;
            }
            if let Some(old) = old {
                let info = ConflictInfo {
                    source: d.source.clone(),
                    target: dst.clone(),
                    src_size: 0,
                    src_mtime: d.mtime,
                    dst_size: old.size,
                    dst_mtime: old.mtime,
                    dst_attrs: old.attrs,
                    dst_encrypted: false,
                };
                match self.decide_conflict(info) {
                    None => return LinkStep::Stop,
                    Some(Decision::Copy | Decision::Overwrite) => {
                        if old.attrs & ATTR_DIRECTORY == 0 || !remove_empty_dir(&dst, old.attrs) {
                            return skip(None);
                        }
                    }
                    Some(Decision::Skip | Decision::AskUser) => return skip(None),
                    Some(Decision::Rename(_)) => {
                        let Some((dir, name)) = dst.parent() else {
                            return skip(None);
                        };
                        let free = auto_rename(&name, true, &|n| stat(&dir.join(n)).is_some());
                        dst = dir.join(&free);
                    }
                }
            }
            let hr = match rename(&d.source, &dst, false) {
                Ok(()) => return LinkStep::Moved,
                Err(hr) => hr,
            };
            if self.ctl().is_cancelled() {
                return LinkStep::Stop;
            }
            if hr == E_NOT_SAME_DEVICE {
                return LinkStep::OtherVolume;
            }
            if (hr == E_FILE_EXISTS || hr == E_ALREADY_EXISTS) && exists_rounds < 3 {
                // A target appeared since we looked: decide again.
                exists_rounds += 1;
                continue;
            }
            match self.on_error(&d.source, hr, hr == E_ACCESSDENIED) {
                Choice::Retry => {}
                Choice::Skip => return skip(None),
                Choice::SkipSilently => return skip(Some(hr)),
                Choice::Stop => return LinkStep::Stop,
            }
        }
    }

    /// Whether the planned folder or file belongs to an item settled as a whole.
    pub(super) fn moved_as_whole(&self, top: Option<usize>) -> bool {
        top.is_some_and(|k| self.moved_whole[k].load(Ordering::Relaxed))
    }

    /// Whether the planned folder or file belongs to a selected folder link (moves only).
    pub(super) fn is_link_item(&self, top: Option<usize>) -> bool {
        top.is_some_and(|k| self.link_item.get(k).copied().unwrap_or(false))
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
    /// skipped, failed or non-matching file, a link), so those stay. Nothing behind a
    /// selected folder link is removed: only the link itself, once everything under it
    /// was copied (no file or folder skipped or failed, no inner link left uncopied).
    pub(super) fn remove_empty_sources(&self) {
        for (i, d) in self.plan.dirs.iter().enumerate().rev() {
            let top = self.dir_top[i];
            if self.dir_made[i].load(Ordering::Relaxed)
                && d.attrs & ATTR_REPARSE_POINT == 0
                && !self.is_link_item(top)
            {
                remove_empty_dir(&d.source, d.attrs);
            }
        }
        for (r, d) in self.plan.dirs.iter().enumerate() {
            let Some(k) = self.dir_top[r] else {
                continue;
            };
            let clean = d.source == self.spec.sources[k]
                && self.is_link_item(Some(k))
                && !self.moved_as_whole(Some(k))
                && self.remaining[k].load(Ordering::Relaxed) == 0
                && !self.item_trouble[k].load(Ordering::Relaxed)
                && !self
                    .plan
                    .links_skipped
                    .iter()
                    .any(|l| is_under(l, &d.source));
            if clean {
                // On a link, RemoveDirectoryW removes the link, not the folder it points to.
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
pub(super) fn is_under(path: &WPath, dir: &WPath) -> bool {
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
pub(super) fn delete_moved(path: &WPath) -> Result<(), i32> {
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

/// Removes a folder only if it is empty (or a folder link, which goes without touching
/// its target); a read-only one has that attribute cleared first, and put back if it
/// stays. True when it is gone.
fn remove_empty_dir(path: &WPath, attrs: u32) -> bool {
    remove_moved_dir(path, attrs).is_ok()
}

/// [`remove_empty_dir`] that tells why a folder stays: the HRESULT of the last attempt
/// (`ERROR_DIR_NOT_EMPTY` for one with something left in it).
pub(super) fn remove_moved_dir(path: &WPath, attrs: u32) -> Result<(), i32> {
    let w = path.to_extended();
    let p = PCWSTR(w.as_ptr());
    // SAFETY: `w` is a NUL-terminated UTF-16 path that outlives every call below.
    let hr = match unsafe { RemoveDirectoryW(p) } {
        Ok(()) => return Ok(()),
        Err(e) => e.code().0,
    };
    if attrs & ATTR_READONLY == 0 {
        return Err(hr);
    }
    set_attrs(path, attrs & SETTABLE_ATTRS & !ATTR_READONLY);
    // SAFETY: as above.
    unsafe { RemoveDirectoryW(p) }.map_err(|e| {
        set_attrs(path, attrs & SETTABLE_ATTRS);
        e.code().0
    })
}

/// A selected folder link: a junction or folder symlink (a name-surrogate reparse point,
/// as `std` reports it), not a cloud or dedup folder.
pub(super) fn is_folder_link(path: &WPath) -> bool {
    std::fs::symlink_metadata(path.to_string_lossy())
        .is_ok_and(|m| m.file_attributes() & ATTR_DIRECTORY != 0 && m.file_type().is_symlink())
}

/// The scan for a move: like a copy's, except that the mask does not apply inside a
/// selected folder link, which moves as one item with everything in it.
pub(super) fn scan_move(spec: &JobSpec, links: &[bool], cancel: &AtomicBool) -> Plan {
    if spec.mask.is_match_all() || !links.contains(&true) {
        return scan(&spec.sources, &spec.target, &spec.mask, cancel);
    }
    let pick = |want: bool| -> Vec<WPath> {
        spec.sources
            .iter()
            .zip(links)
            .filter(|&(_, &l)| l == want)
            .map(|(s, _)| s.clone())
            .collect()
    };
    let mut plan = scan(&pick(false), &spec.target, &spec.mask, cancel);
    let linked = scan(&pick(true), &spec.target, &MaskSet::parse("*.*"), cancel);
    // Each item's folders stay together and start with its root, as `Job::new` expects.
    let offset = plan.dirs.len();
    plan.dirs.extend(linked.dirs);
    plan.files.extend(linked.files.into_iter().map(|mut f| {
        f.dir_index = f.dir_index.map(|i| i + offset);
        f
    }));
    plan.links_skipped.extend(linked.links_skipped);
    plan.unreadable.extend(linked.unreadable);
    plan.bytes += linked.bytes;
    plan
}

/// The first step of a move, before anything is scanned: each selected folder that can go
/// in one rename does. That is a real folder (a folder link has its own rules, see
/// [`Job::move_link`]) with the `*.*` mask and nothing at its target; a rename to another
/// volume fails, as does one into a folder that is not there, and such a folder is left
/// for the job proper like any other. So is everything once the job is cancelled.
///
/// Gives the number of folders moved, and the sources left with their `links` flags.
/// `files` are sources known to be files (from a listing of their folder): not looked at.
pub(super) fn rename_first(
    spec: &JobSpec,
    links: &[bool],
    files: &std::collections::HashSet<usize>,
    ctl: &Control,
) -> (u64, Vec<WPath>, Vec<bool>) {
    // Into a folder that is not there yet nothing can be renamed: the job makes it first,
    // and asks what to do when it cannot.
    let ready = spec.mask.is_match_all()
        && match &spec.target {
            Target::Into(root) => is_dir(root),
            Target::As(_) | Target::Mirror { .. } => true,
        };
    let mut moved = 0;
    let (mut rest, mut rest_links) = (Vec::new(), Vec::new());
    for (k, (source, &link)) in spec.sources.iter().zip(links).enumerate() {
        let whole =
            ready && !link && !files.contains(&k) && ctl.wait_if_paused() && is_dir(source) && {
                let target = spec.target.dest_of(source);
                stat(&target).is_none() && rename(source, &target, false).is_ok()
            };
        if whole {
            moved += 1;
        } else {
            rest.push(source.clone());
            rest_links.push(link);
        }
    }
    (moved, rest, rest_links)
}

/// What became of a selected folder link on the same volume.
enum LinkStep {
    Moved,
    Skipped,
    /// The rename crossed volumes after all: copy it across instead.
    OtherVolume,
    Stop,
}

/// Volume serial and file index of whatever is at `path` (a link not followed).
pub(super) fn file_id(path: &WPath) -> Option<(u32, u32, u32)> {
    open_id(path, false).ok()
}

/// Volume serial and file index of what `path` names, links followed to the end.
pub(super) fn followed_id(path: &WPath) -> Option<(u32, u32, u32)> {
    open_id(path, true).ok()
}

/// Where a file link leads, compared with an existing target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LinkTarget {
    /// The link, followed to the end, is the target file.
    Is,
    /// It is another file, or nothing (a dangling link, or the target went away).
    IsNot,
    /// It could not be checked (the HRESULT of the failed open): a link class the
    /// symlink evaluation policy disables (a remote link, say), access denied, ...
    Unknown(i32),
}

/// Whether the file link `link`, followed to the end, is the file at `path` (not
/// followed). Only "not found" while following counts as [`LinkTarget::IsNot`]: any other
/// failure is [`LinkTarget::Unknown`], and the caller must not overwrite.
pub(super) fn link_points_to(link: &WPath, path: &WPath) -> LinkTarget {
    let to = match open_id(link, true) {
        Ok(id) => id,
        Err(hr) if is_not_found(hr) => return LinkTarget::IsNot,
        Err(hr) => return LinkTarget::Unknown(hr),
    };
    match open_id(path, false) {
        Ok(id) if id == to => LinkTarget::Is,
        Ok(_) => LinkTarget::IsNot,
        Err(hr) if is_not_found(hr) => LinkTarget::IsNot,
        Err(hr) => LinkTarget::Unknown(hr),
    }
}

/// `ERROR_FILE_NOT_FOUND`, `ERROR_PATH_NOT_FOUND` or `ERROR_CANT_RESOLVE_FILENAME` (a
/// link loop or a chain too long) as HRESULTs.
fn is_not_found(hr: i32) -> bool {
    const NOT_FOUND: [u32; 3] = [0x8007_0002, 0x8007_0003, 0x8007_0781];
    NOT_FOUND.contains(&(hr as u32))
}

/// Test hook: following a link whose path contains this fails with
/// `ERROR_SYMLINK_CLASS_DISABLED`, as a remote link does under the default policy.
#[cfg(test)]
pub(super) const TEST_NO_FOLLOW: &str = "__nofollow__";

/// Volume serial and file index of `path`, or of what a link at it points to (`follow`).
/// The error is the HRESULT of the failed open or query.
fn open_id(path: &WPath, follow: bool) -> Result<(u32, u32, u32), i32> {
    #[cfg(test)]
    if follow && path.to_string_lossy().contains(TEST_NO_FOLLOW) {
        return Err(0x8007_05B7u32 as i32); // ERROR_SYMLINK_CLASS_DISABLED (1463)
    }
    let w = path.to_extended();
    let flags = if follow {
        FILE_FLAG_BACKUP_SEMANTICS
    } else {
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
    };
    // SAFETY: `w` is a NUL-terminated UTF-16 path that outlives the call. Access 0 only
    // reads metadata; backup semantics let folders open too.
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            flags,
            None,
        )
    }
    .map_err(|e| e.code().0)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `h` is a valid handle and `info` a writable struct; the handle is closed once.
    let res = unsafe {
        let res = GetFileInformationByHandle(h, &mut info).map_err(|e| e.code().0);
        let _ = CloseHandle(h);
        res
    };
    res.map(|()| {
        (
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        )
    })
}

/// The ids of `path` and of every folder above it, links followed: what an item must not
/// be to stay clear of `path`, however the item's own path is written (a junction, a
/// subst drive, an admin share). A folder that cannot be opened is left out.
pub(super) fn ids_up_from(path: &WPath) -> Vec<(u32, u32, u32)> {
    let mut ids = Vec::new();
    let mut at = Some(path.clone());
    while let Some(p) = at {
        ids.extend(open_id(&p, true));
        at = p.parent().map(|(folder, _)| folder);
    }
    ids
}

/// Whether two paths name the same file. False when either cannot be opened.
pub(super) fn same_file(a: &WPath, b: &WPath) -> bool {
    matches!((file_id(a), file_id(b)), (Some(x), Some(y)) if x == y)
}
