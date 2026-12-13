//! Copy, move, delete, rename, new folder and new file through `IFileOperation`.
//!
//! Each operation runs on its own STA thread, so the shell's progress, conflict and
//! elevation dialogs never block our UI thread. The result comes back through a callback.

use crate::ComApartment;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use windows::Win32::Foundation::{ERROR_PATH_NOT_FOUND, HWND};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOCONFIRMMKDIR,
    FOF_WANTNUKEWARNING, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IShellItem,
    SHCreateItemFromParsingName,
};
use windows::core::PCWSTR;

/// Paths are plain display paths (`C:\dir\file`), NUL-free UTF-16.
#[derive(Debug, Clone)]
pub enum FileOp {
    /// Copies `sources` into the folder `dest`, created first (on the operation's thread)
    /// if missing. With `new_name` (single source only) the copy gets that name.
    Copy {
        sources: Vec<Vec<u16>>,
        dest: Vec<u16>,
        new_name: Option<Vec<u16>>,
    },
    /// Moves `sources` into the folder `dest` (created first if missing), optionally
    /// renaming a single source.
    Move {
        sources: Vec<Vec<u16>>,
        dest: Vec<u16>,
        new_name: Option<Vec<u16>>,
    },
    /// Deletes to the Recycle Bin (`recycle`) or permanently (the shell then confirms).
    Delete {
        sources: Vec<Vec<u16>>,
        recycle: bool,
    },
    Rename {
        source: Vec<u16>,
        new_name: Vec<u16>,
    },
    NewFolder {
        parent: Vec<u16>,
        name: Vec<u16>,
    },
    /// An empty file `name` in the folder `parent`.
    NewFile {
        parent: Vec<u16>,
        name: Vec<u16>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpOutcome {
    Done,
    /// Done for every source but these, which the shell could not find (gone since they
    /// were listed): they were left out rather than stopping the whole operation.
    Partial(Vec<Vec<u16>>),
    /// The user cancelled at least part of the operation in a shell dialog.
    Aborted,
    /// HRESULT of the failure.
    Failed(i32),
}

/// Runs `op` on a new STA thread. `owner` (an HWND as isize) parents the shell dialogs.
/// `done` is called on that thread when the operation has finished, or at once (on the
/// caller's thread) with `Failed` if the thread could not be started: the caller always
/// hears back.
pub fn spawn<F>(op: FileOp, owner: isize, done: F)
where
    F: FnOnce(OpOutcome) + Send + 'static,
{
    let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(done)));
    let theirs = slot.clone();
    let spawned = std::thread::Builder::new()
        .name("sc-fileop".into())
        .spawn(move || {
            let outcome = match ComApartment::init_sta() {
                Ok(_com) => match perform(&op, HWND(owner as _)) {
                    Ok((true, _)) => OpOutcome::Aborted,
                    Ok((false, left_out)) if left_out.is_empty() => OpOutcome::Done,
                    Ok((false, left_out)) => OpOutcome::Partial(left_out),
                    Err(e) => OpOutcome::Failed(e.code().0),
                },
                Err(e) => OpOutcome::Failed(e.code().0),
            };
            let done = theirs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(done) = done {
                done(outcome);
            }
        });
    if spawned.is_err() {
        let done = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(done) = done {
            const E_OUTOFMEMORY: i32 = 0x8007_000E_u32 as i32;
            done(OpOutcome::Failed(E_OUTOFMEMORY));
        }
    }
}

fn nul(s: &[u16]) -> Vec<u16> {
    s.iter().copied().chain(Some(0)).collect()
}

fn item(path: &[u16]) -> windows::core::Result<IShellItem> {
    let p = nul(path);
    // SAFETY: p is NUL-terminated and outlives the call.
    unsafe { SHCreateItemFromParsingName(PCWSTR(p.as_ptr()), None) }
}

/// Creates the folder `path` and its missing parents, each through `IFileOperation` so
/// the shell can ask for elevation. Ok(true) if the user aborted.
fn ensure_folder(path: &[u16], owner: HWND) -> windows::core::Result<bool> {
    let os = OsString::from_wide(path);
    let mut missing = Vec::new();
    let mut cur = Path::new(&os);
    while !cur.is_dir() {
        let (Some(parent), Some(name)) = (cur.parent(), cur.file_name()) else {
            // A root that does not exist (no such drive or share).
            return Err(ERROR_PATH_NOT_FOUND.to_hresult().into());
        };
        missing.push((parent, name));
        cur = parent;
    }
    for (parent, name) in missing.into_iter().rev() {
        let op = FileOp::NewFolder {
            parent: parent.as_os_str().encode_wide().collect(),
            name: name.encode_wide().collect(),
        };
        if perform(&op, owner)?.0 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Shell items for `sources`; those the shell cannot find (gone since they were listed)
/// are returned apart instead of failing the whole operation. Fails only when none is left.
fn items(sources: &[Vec<u16>]) -> windows::core::Result<(Vec<IShellItem>, Vec<Vec<u16>>)> {
    let (mut found, mut left_out, mut last_err) = (Vec::new(), Vec::new(), None);
    for s in sources {
        match item(s) {
            Ok(i) => found.push(i),
            Err(e) => {
                left_out.push(s.clone());
                last_err = Some(e);
            }
        }
    }
    match last_err {
        Some(e) if found.is_empty() => Err(e),
        _ => Ok((found, left_out)),
    }
}

/// The `IFileOperation` flags for `op`. Deleting is where they matter most: to the Recycle
/// Bin we confirmed in our own UI already, and the shell warns if an item cannot be
/// recycled (it would be gone for good); a permanent delete has no undo and always gets
/// the shell's own confirmation.
fn flags_for(op: &FileOp) -> u32 {
    match op {
        FileOp::Delete { recycle: true, .. } => {
            FOF_ALLOWUNDO.0 | FOFX_RECYCLEONDELETE.0 | FOF_NOCONFIRMATION.0 | FOF_WANTNUKEWARNING.0
        }
        FileOp::Delete { recycle: false, .. } => 0,
        _ => FOF_ALLOWUNDO.0 | FOF_NOCONFIRMMKDIR.0,
    }
}

/// Returns whether any part was aborted by the user, and the sources left out because
/// the shell could not find them.
fn perform(op: &FileOp, owner: HWND) -> windows::core::Result<(bool, Vec<Vec<u16>>)> {
    if let FileOp::Copy { dest, .. } | FileOp::Move { dest, .. } = op
        && ensure_folder(dest, owner)?
    {
        return Ok((true, Vec::new()));
    }
    let mut left_out = Vec::new();
    // SAFETY: COM is initialized on this thread (STA); FileOperation is a system CLSID.
    let fo: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) }?;
    let flags = flags_for(op);
    // SAFETY: all calls below are plain COM method calls on a live interface; string
    // arguments are NUL-terminated buffers that outlive each call.
    unsafe {
        fo.SetOperationFlags(FILEOPERATION_FLAGS(flags))?;
        if !owner.is_invalid() {
            fo.SetOwnerWindow(owner)?;
        }
        match op {
            FileOp::Copy {
                sources,
                dest,
                new_name,
            }
            | FileOp::Move {
                sources,
                dest,
                new_name,
            } => {
                let dest = item(dest)?;
                let name = new_name.as_deref().map(nul);
                let name_ptr = name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
                let is_copy = matches!(op, FileOp::Copy { .. });
                let (found, missing) = items(sources)?;
                left_out = missing;
                for src in found {
                    if is_copy {
                        fo.CopyItem(&src, &dest, name_ptr, None)?;
                    } else {
                        fo.MoveItem(&src, &dest, name_ptr, None)?;
                    }
                }
            }
            FileOp::Delete { sources, .. } => {
                let (found, missing) = items(sources)?;
                left_out = missing;
                for src in found {
                    fo.DeleteItem(&src, None)?;
                }
            }
            FileOp::Rename { source, new_name } => {
                let name = nul(new_name);
                fo.RenameItem(&item(source)?, PCWSTR(name.as_ptr()), None)?;
            }
            FileOp::NewFolder { parent, name } | FileOp::NewFile { parent, name } => {
                let attributes = match op {
                    FileOp::NewFolder { .. } => FILE_ATTRIBUTE_DIRECTORY,
                    _ => FILE_ATTRIBUTE_NORMAL,
                };
                let name = nul(name);
                fo.NewItem(
                    &item(parent)?,
                    attributes.0,
                    PCWSTR(name.as_ptr()),
                    PCWSTR::null(),
                    None,
                )?;
            }
        }
        // PerformOperations reports a user cancel as an error code too.
        if let Err(e) = fo.PerformOperations() {
            if fo
                .GetAnyOperationsAborted()
                .map(|b| b.as_bool())
                .unwrap_or(false)
            {
                return Ok((true, left_out));
            }
            return Err(e);
        }
        let aborted = fo
            .GetAnyOperationsAborted()
            .map(|b| b.as_bool())
            .unwrap_or(false);
        Ok((aborted, left_out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn run(op: FileOp) -> OpOutcome {
        let (tx, rx) = channel();
        spawn(op, 0, move |o| {
            let _ = tx.send(o);
        });
        rx.recv_timeout(Duration::from_secs(60))
            .expect("operation finished")
    }

    /// Copy, rename, move, new folder and new file in a private temp folder. Delete is not tested
    /// here: recycling would litter the user's Recycle Bin and permanent delete shows a
    /// confirmation dialog.
    #[test]
    fn operations_in_temp_dir() {
        let base = std::env::temp_dir().join(format!("sc-fileop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("src")).unwrap();
        std::fs::create_dir_all(base.join("dst")).unwrap();
        std::fs::write(base.join("src").join("a.txt"), b"hello").unwrap();
        let p = |rel: &str| w(&base.join(rel).to_string_lossy());

        let r = run(FileOp::Copy {
            sources: vec![p(r"src\a.txt")],
            dest: p("dst"),
            new_name: None,
        });
        assert_eq!(r, OpOutcome::Done);
        assert!(base.join(r"dst\a.txt").exists());

        let r = run(FileOp::Rename {
            source: p(r"dst\a.txt"),
            new_name: w("b.txt"),
        });
        assert_eq!(r, OpOutcome::Done);
        assert!(base.join(r"dst\b.txt").exists());

        let r = run(FileOp::Move {
            sources: vec![p(r"dst\b.txt")],
            dest: p("src"),
            new_name: Some(w("c.txt")),
        });
        assert_eq!(r, OpOutcome::Done);
        assert!(base.join(r"src\c.txt").exists());
        assert!(!base.join(r"dst\b.txt").exists());

        let r = run(FileOp::NewFolder {
            parent: p("dst"),
            name: w("New folder"),
        });
        assert_eq!(r, OpOutcome::Done);
        assert!(base.join(r"dst\New folder").is_dir());

        let r = run(FileOp::NewFile {
            parent: p("dst"),
            name: w("notes.txt"),
        });
        assert_eq!(r, OpOutcome::Done);
        let made = std::fs::metadata(base.join(r"dst\notes.txt")).unwrap();
        assert!(made.is_file() && made.len() == 0, "an empty file");

        // A missing destination (two levels) is created first.
        let r = run(FileOp::Copy {
            sources: vec![p(r"src\c.txt")],
            dest: p(r"new\deeper"),
            new_name: None,
        });
        assert_eq!(r, OpOutcome::Done);
        assert_eq!(
            std::fs::read(base.join(r"new\deeper\c.txt")).unwrap(),
            b"hello"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn one_vanished_item_does_not_stop_the_others() {
        let base = std::env::temp_dir().join(format!("sc-fileop-gone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("src")).unwrap();
        std::fs::create_dir_all(base.join("dst")).unwrap();
        std::fs::write(base.join("src").join("a.txt"), b"a").unwrap();
        let p = |rel: &str| w(&base.join(rel).to_string_lossy());
        let gone = p(r"src\gone.txt");
        let r = run(FileOp::Copy {
            sources: vec![gone.clone(), p(r"src\a.txt")],
            dest: p("dst"),
            new_name: None,
        });
        assert_eq!(r, OpOutcome::Partial(vec![gone]));
        assert!(base.join(r"dst\a.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn delete_flags_recycle_or_ask() {
        let has = |op: FileOp, flag: u32| flags_for(&op) & flag != 0;
        let delete = |recycle| FileOp::Delete {
            sources: vec![w(r"C:\x\a.txt")],
            recycle,
        };
        // To the Recycle Bin: undo kept, our own confirmation already given, and a warning
        // if an item cannot be recycled (it would be deleted for good).
        assert!(has(delete(true), FOF_ALLOWUNDO.0));
        assert!(has(delete(true), FOFX_RECYCLEONDELETE.0));
        assert!(has(delete(true), FOF_NOCONFIRMATION.0));
        assert!(has(delete(true), FOF_WANTNUKEWARNING.0));
        // For good: no undo, and never without the shell's own confirmation.
        assert_eq!(flags_for(&delete(false)), 0);
        // Copies and moves keep undo and do not ask before creating folders.
        let copy = FileOp::Copy {
            sources: vec![w(r"C:\x\a.txt")],
            dest: w(r"D:\y"),
            new_name: None,
        };
        assert!(has(copy, FOF_ALLOWUNDO.0));
        let rename = FileOp::Rename {
            source: w(r"C:\x\a.txt"),
            new_name: w("b.txt"),
        };
        assert!(!has(rename, FOF_NOCONFIRMATION.0));
    }

    #[test]
    fn missing_source_fails() {
        let r = run(FileOp::Rename {
            source: w(r"C:\definitely\not\here\sc-x.txt"),
            new_name: w("y.txt"),
        });
        assert!(matches!(r, OpOutcome::Failed(_)), "{r:?}");
    }
}
