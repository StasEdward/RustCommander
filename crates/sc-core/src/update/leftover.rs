//! What the self-update of earlier versions left next to the exe.
//!
//! Those versions replaced their own exe by renaming it to `<stem>.old.exe` and counted on
//! the version they started to delete that file. This version is installed by hand and
//! never touches its exe, but it may well be the one such an update started, so it still
//! deletes the file.

use std::path::{Path, PathBuf};

/// Where a self-updating version moved the exe it replaced.
pub fn old_exe_path(exe: &Path) -> PathBuf {
    let stem = exe
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    exe.with_file_name(format!("{stem}.old.exe"))
}

/// Deletes the old exe next to `exe`. False: it is still there (the process that ran it
/// has not exited yet, or the folder cannot be written); worth another try later.
pub fn remove_old_exe(exe: &Path) -> bool {
    let old = old_exe_path(exe);
    match std::fs::remove_file(&old) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::index::tests::TempDir;

    #[test]
    fn the_name_follows_the_running_exe() {
        assert_eq!(
            old_exe_path(Path::new(r"D:\tools\rc-dev.exe")),
            Path::new(r"D:\tools\rc-dev.old.exe")
        );
    }

    #[test]
    fn only_the_old_exe_is_removed() {
        let t = TempDir::new("upd-leftover");
        for f in ["rc.exe", "rc.old.exe", "other.old.exe", "rc.new-1.exe"] {
            std::fs::write(t.file(f), "x").unwrap();
        }
        assert!(remove_old_exe(&t.file("rc.exe")));
        let mut left: Vec<String> = std::fs::read_dir(&t.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["other.old.exe", "rc.exe", "rc.new-1.exe"]);
        // Nothing to remove is not a failure.
        assert!(remove_old_exe(&t.file("rc.exe")));
    }

    #[test]
    #[cfg(windows)]
    fn an_old_exe_still_in_use_is_reported() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = TempDir::new("upd-leftover-busy");
        let exe = t.file("rc.exe");
        let old = old_exe_path(&exe);
        std::fs::write(&old, "x").unwrap();
        // Held open without FILE_SHARE_DELETE, like the exe of a running process.
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1) // FILE_SHARE_READ
            .open(&old)
            .unwrap();
        assert!(!remove_old_exe(&exe));
        assert!(old.exists());
        drop(lock);
        assert!(remove_old_exe(&exe));
        assert!(!old.exists());
    }
}
