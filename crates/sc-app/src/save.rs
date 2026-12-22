//! Saving a file that the user edited, so that it stays the file it was.
//!
//! The text goes into a new file beside it first, and `ReplaceFileW` puts that in the place
//! of the old one: in one step, with the access rights, the attributes and the other NTFS
//! streams of the old file, so a failure half way leaves it whole. A link is followed: what it
//! points to is replaced. Where Windows cannot do that (the file is open elsewhere, the volume
//! has no such call), the old file is written in place, after a copy of it, which is put back
//! if the writing fails.

use sc_core::path::WPath;
use std::io::Write;
use std::path::{Path, PathBuf};
use windows::Win32::Storage::FileSystem::{REPLACE_FILE_FLAGS, ReplaceFileW};
use windows::core::PCWSTR;

/// Replaces the content of the file `path` with `bytes`; a file that is not there is made. A
/// read-only file is refused, and not touched.
pub(crate) fn save(path: &WPath, bytes: &[u8]) -> std::io::Result<()> {
    save_to(Path::new(&path.to_string()), bytes)
}

fn save_to(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if !path.exists() {
        return std::fs::write(path, bytes);
    }
    // A read-only file says no here, before anything is made.
    drop(std::fs::OpenOptions::new().write(true).open(path)?);
    // The file itself, not a link to it.
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    match replace(&target, bytes) {
        Ok(()) => Ok(()),
        Err(_) => in_place(&target, bytes),
    }
}

fn beside(target: &Path, ending: &str) -> PathBuf {
    let mut name = target.as_os_str().to_os_string();
    name.push(format!(".rc-{}.{ending}", std::process::id()));
    PathBuf::from(name)
}

fn wide(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// A new file beside the old one, then `ReplaceFileW`.
fn replace(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = beside(target, "tmp");
    let made = std::fs::File::create(&tmp).and_then(|mut f| {
        f.write_all(bytes)?;
        f.sync_all()
    });
    if let Err(e) = made {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let (to, from) = (wide(target), wide(&tmp));
    // SAFETY: both are NUL-terminated paths that live over the call; no backup is asked for.
    let done = unsafe {
        ReplaceFileW(
            PCWSTR(to.as_ptr()),
            PCWSTR(from.as_ptr()),
            PCWSTR::null(),
            REPLACE_FILE_FLAGS(0),
            None,
            None,
        )
    };
    match done {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(std::io::Error::other(e.message()))
        }
    }
}

/// The old file written over, after a copy of it that comes back if this fails.
fn in_place(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let backup = beside(target, "bak");
    let mut file = std::fs::OpenOptions::new().write(true).open(target)?;
    std::fs::copy(target, &backup)?;
    let written = file
        .set_len(0)
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.sync_all());
    drop(file);
    if written.is_err() {
        let restored = std::fs::read(&backup).and_then(|old| {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(target)?;
            f.write_all(&old)
        });
        if restored.is_ok() {
            let _ = std::fs::remove_file(&backup);
        }
        return written;
    }
    let _ = std::fs::remove_file(&backup);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scratch(name: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "sc_write_{}_{}_{name}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn saving_keeps_the_file_its_streams_and_leaves_no_copy() {
        let dir = scratch("keep");
        let file = dir.join("a.txt");
        std::fs::write(&file, "old old old").unwrap();
        let stream = format!("{}:note", file.display());
        let has_streams = std::fs::write(&stream, "mark").is_ok();
        let path = WPath::parse(&file.to_string_lossy()).unwrap();
        save(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        if has_streams {
            assert_eq!(
                std::fs::read(&stream).unwrap(),
                b"mark",
                "the stream is lost"
            );
        }
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert_eq!(left.len(), 1, "a copy is left behind: {left:?}");
        // A new file is made.
        let fresh = WPath::parse(&dir.join("b.txt").to_string_lossy()).unwrap();
        save(&fresh, b"x").unwrap();
        assert_eq!(std::fs::read(dir.join("b.txt")).unwrap(), b"x");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_read_only_file_is_refused_and_kept() {
        let dir = scratch("ro");
        let file = dir.join("a.txt");
        std::fs::write(&file, "keep").unwrap();
        let mut perm = std::fs::metadata(&file).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&file, perm).unwrap();
        let path = WPath::parse(&file.to_string_lossy()).unwrap();
        assert!(save(&path, b"new").is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"keep");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let mut perm = std::fs::metadata(&file).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        std::fs::set_permissions(&file, perm).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_through_a_link_changes_what_it_points_to() {
        let dir = scratch("link");
        let real = dir.join("real.txt");
        let link = dir.join("link.txt");
        std::fs::write(&real, "old").unwrap();
        // Making a link may need a privilege: then there is nothing to test.
        if std::os::windows::fs::symlink_file(&real, &link).is_err() {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let path = WPath::parse(&link.to_string_lossy()).unwrap();
        save(&path, b"new").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(std::fs::read(&real).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_fallback_writes_in_place_and_leaves_no_copy() {
        let dir = scratch("inplace");
        let file = dir.join("a.txt");
        std::fs::write(&file, "old old old").unwrap();
        in_place(&file, b"new").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_access_rights_of_the_file_stay() {
        let dir = scratch("acl");
        let file = dir.join("a.txt");
        std::fs::write(&file, "old").unwrap();
        // Hidden is an attribute that a new file would not have.
        let status = std::process::Command::new("attrib")
            .arg("+H")
            .arg(&file)
            .status();
        if status.is_ok_and(|s| s.success()) {
            save_to(&file, b"new").unwrap();
            use std::os::windows::fs::MetadataExt;
            let attrs = std::fs::metadata(&file).unwrap().file_attributes();
            assert_ne!(attrs & 0x2, 0, "the hidden attribute is lost");
            assert_eq!(std::fs::read(&file).unwrap(), b"new");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replacing_works_by_itself_and_keeps_streams_and_attributes() {
        let dir = scratch("replace");
        let file = dir.join("a.txt");
        std::fs::write(&file, "old").unwrap();
        let stream = format!("{}:note", file.display());
        let has_streams = std::fs::write(&stream, "mark").is_ok();
        let status = std::process::Command::new("attrib")
            .arg("+H")
            .arg(&file)
            .status();
        let hidden = status.is_ok_and(|s| s.success());
        replace(&file, b"new").expect("ReplaceFileW");
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        if has_streams {
            assert_eq!(std::fs::read(&stream).unwrap(), b"mark");
        }
        if hidden {
            use std::os::windows::fs::MetadataExt;
            assert_ne!(std::fs::metadata(&file).unwrap().file_attributes() & 0x2, 0);
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
