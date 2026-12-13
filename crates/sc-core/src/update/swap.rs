//! Putting a new exe in place of the running one. Windows lets a running exe be renamed,
//! not deleted or overwritten, so the swap is two renames: the running exe to
//! `<stem>.old.exe`, the new one to the running exe's name.
//!
//! Every name comes from the running exe, whatever it is called. A downloaded exe waits
//! next to it as `<stem>.new-<pid>.exe`, so that copies of the app running at the same
//! time never take each other's download.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

fn stem(exe: &Path) -> String {
    exe.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn sibling(exe: &Path, name: String) -> PathBuf {
    exe.with_file_name(name)
}

/// Where the process `pid` keeps the exe it downloaded until it is swapped in.
pub fn pending_path(exe: &Path, pid: u32) -> PathBuf {
    sibling(exe, format!("{}.new-{pid}.exe", stem(exe)))
}

/// Where the replaced exe goes; the new version deletes it.
pub fn old_path(exe: &Path) -> PathBuf {
    sibling(exe, format!("{}.old.exe", stem(exe)))
}

/// Why a swap failed. `NotWritable`: the exe's folder (or the exe) cannot be changed; the
/// user should be pointed at the release page instead.
#[derive(Debug)]
pub enum SwapError {
    NotWritable(io::Error),
    Other(io::Error),
}

impl fmt::Display for SwapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SwapError::NotWritable(e) => {
                write!(f, "The folder of Rust Commander cannot be written ({e}).")
            }
            SwapError::Other(e) => write!(f, "The new version could not be put in place: {e}"),
        }
    }
}

fn classify(e: io::Error) -> SwapError {
    // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION.
    if e.kind() == io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(5 | 32)) {
        SwapError::NotWritable(e)
    } else {
        SwapError::Other(e)
    }
}

/// A done swap, which can still be undone (the new version did not come up).
#[derive(Debug)]
pub struct Swapped {
    exe: PathBuf,
    old: PathBuf,
    new: PathBuf,
}

impl Swapped {
    /// Puts the old exe back; the new one returns to where it was downloaded to.
    pub fn undo(self) -> io::Result<()> {
        std::fs::rename(&self.exe, &self.new)?;
        std::fs::rename(&self.old, &self.exe)
    }
}

/// Renames `exe` to [`old_path`] and `new` to `exe`. If the second rename fails, the
/// first is undone before returning, so `exe` is always a working exe.
pub fn swap_in(exe: &Path, new: &Path) -> Result<Swapped, SwapError> {
    let old = old_path(exe);
    // A leftover of an earlier update (deleting fails if a copy still runs it).
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).map_err(classify)?;
    if let Err(e) = std::fs::rename(new, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(classify(e));
    }
    Ok(Swapped {
        exe: exe.to_path_buf(),
        old,
        new: new.to_path_buf(),
    })
}

/// Whether files can be created in `dir` (tried with a probe file, removed again).
pub fn can_write_dir(dir: &Path) -> bool {
    let probe = dir.join(format!(".rc-write-probe-{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(f) => {
            drop(f);
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// A process id written in a file name (digits only).
fn pid_of(digits: &str) -> Option<u32> {
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Removes the release zips (and their `.part`) that copies of the app no longer running
/// left in `temp_dir`: `<pid>-RustCommander-<tag>-windows-x64.zip[.part]`. Errors ignored.
pub fn cleanup_temp_zips(temp_dir: &Path, is_running: impl Fn(u32) -> bool) {
    let Ok(entries) = std::fs::read_dir(temp_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((pid, rest)) = name.split_once('-') else {
            continue;
        };
        let rest = rest.strip_suffix(".part").unwrap_or(rest);
        let ours = rest.starts_with("RustCommander-v") && rest.ends_with("-windows-x64.zip");
        if ours
            && let Some(pid) = pid_of(pid)
            && !is_running(pid)
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Removes what earlier updates left next to `exe`: its `.old.exe`, and the downloads of
/// copies of the app that no longer run (`<stem>.new-<pid>.exe` whose `pid` is not
/// running). Errors are ignored: the next start tries again.
pub fn cleanup(exe: &Path, is_running: impl Fn(u32) -> bool) {
    let _ = std::fs::remove_file(old_path(exe));
    let Some(dir) = exe.parent() else {
        return;
    };
    let prefix = format!("{}.new-", stem(exe)).to_lowercase();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        // `<stem>.new-<pid>.exe`, or its `.part` while it was being unpacked.
        let pid = name.strip_prefix(&prefix).and_then(|rest| {
            let rest = rest.strip_suffix(".part").unwrap_or(rest);
            rest.strip_suffix(".exe").and_then(pid_of)
        });
        if let Some(pid) = pid
            && !is_running(pid)
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::index::tests::TempDir;

    fn read(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap()
    }

    #[test]
    fn names_follow_the_running_exe() {
        let exe = Path::new(r"D:\tools\rc-dev.exe");
        assert_eq!(
            pending_path(exe, 77),
            Path::new(r"D:\tools\rc-dev.new-77.exe")
        );
        assert_eq!(old_path(exe), Path::new(r"D:\tools\rc-dev.old.exe"));
    }

    #[test]
    fn swap_and_undo() {
        let t = TempDir::new("upd-swap");
        let exe = t.file("rc.exe");
        let new = pending_path(&exe, 5);
        std::fs::write(&exe, "old").unwrap();
        std::fs::write(&new, "new").unwrap();
        let swapped = swap_in(&exe, &new).unwrap();
        assert_eq!(read(&exe), "new");
        assert_eq!(read(&old_path(&exe)), "old");
        assert!(!new.exists());
        swapped.undo().unwrap();
        assert_eq!(read(&exe), "old");
        assert!(!old_path(&exe).exists());
    }

    #[test]
    fn a_leftover_old_exe_does_not_stop_the_swap() {
        let t = TempDir::new("upd-swap-leftover");
        let exe = t.file("rc.exe");
        let new = pending_path(&exe, 5);
        std::fs::write(&exe, "old").unwrap();
        std::fs::write(&new, "new").unwrap();
        std::fs::write(old_path(&exe), "older").unwrap();
        swap_in(&exe, &new).unwrap();
        assert_eq!(read(&exe), "new");
        assert_eq!(read(&old_path(&exe)), "old");
    }

    #[test]
    fn a_failed_second_rename_puts_the_exe_back() {
        let t = TempDir::new("upd-swap-fail");
        let exe = t.file("rc.exe");
        std::fs::write(&exe, "old").unwrap();
        let missing = pending_path(&exe, 5);
        assert!(swap_in(&exe, &missing).is_err());
        assert_eq!(read(&exe), "old");
        assert!(!old_path(&exe).exists());
    }

    #[test]
    #[cfg(windows)]
    fn swap_reports_not_writable() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = TempDir::new("upd-swap-locked");
        let exe = t.file("rc.exe");
        let new = pending_path(&exe, 5);
        std::fs::write(&exe, "old").unwrap();
        std::fs::write(&new, "new").unwrap();
        // Held open without FILE_SHARE_DELETE: it cannot be renamed, like a locked folder.
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1) // FILE_SHARE_READ
            .open(&exe)
            .unwrap();
        match swap_in(&exe, &new) {
            Err(SwapError::NotWritable(_)) => {}
            other => panic!("{other:?}"),
        }
        assert_eq!(read(&exe), "old");
        assert_eq!(read(&new), "new");
        assert!(!old_path(&exe).exists());
    }

    #[test]
    fn a_folder_is_writable_or_not() {
        let t = TempDir::new("upd-writable");
        assert!(can_write_dir(&t.0));
        assert!(!can_write_dir(&t.file("no-such-folder")));
        assert_eq!(std::fs::read_dir(&t.0).unwrap().count(), 0, "probe removed");
    }

    #[test]
    fn cleanup_also_takes_unfinished_unpacking() {
        let t = TempDir::new("upd-cleanup-part");
        for f in ["rc.exe", "rc.new-1.exe.part", "rc.new-2.exe.part"] {
            std::fs::write(t.file(f), "x").unwrap();
        }
        cleanup(&t.file("rc.exe"), |pid| pid == 2);
        assert!(!t.file("rc.new-1.exe.part").exists());
        assert!(t.file("rc.new-2.exe.part").exists());
    }

    #[test]
    fn temp_zips_of_copies_that_ended_are_removed() {
        let t = TempDir::new("upd-temp-zips");
        for f in [
            "1-RustCommander-v0.1.23-windows-x64.zip",
            "1-RustCommander-v0.1.23-windows-x64.zip.part",
            "2-RustCommander-v0.1.23-windows-x64.zip.part",
            "1-Other-v0.1.23-windows-x64.zip",
            "RustCommander-v0.1.23-windows-x64.zip",
        ] {
            std::fs::write(t.file(f), "x").unwrap();
        }
        cleanup_temp_zips(&t.0, |pid| pid == 2);
        let mut left: Vec<String> = std::fs::read_dir(&t.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "1-Other-v0.1.23-windows-x64.zip",
                "2-RustCommander-v0.1.23-windows-x64.zip.part",
                "RustCommander-v0.1.23-windows-x64.zip",
            ]
        );
    }

    #[test]
    fn cleanup_spares_other_running_copies() {
        let t = TempDir::new("upd-cleanup");
        for f in [
            "rc.exe",
            "rc.old.exe",
            "rc.new-1.exe",
            "rc.new-2.exe",
            "rc.new-x.exe",
            "other.new-1.exe",
        ] {
            std::fs::write(t.file(f), "x").unwrap();
        }
        cleanup(&t.file("rc.exe"), |pid| pid == 2);
        let mut left: Vec<String> = std::fs::read_dir(&t.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            ["other.new-1.exe", "rc.exe", "rc.new-2.exe", "rc.new-x.exe"]
        );
    }
}
