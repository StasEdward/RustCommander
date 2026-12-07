//! Settings location: portable mode (next to the exe) with an `%APPDATA%` fallback.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

pub const APP_DIR_NAME: &str = "StasevCommander";
pub const SETTINGS_FILE_NAME: &str = "StasevCommander.ini";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationKind {
    /// Settings live next to the executable.
    Portable,
    /// Exe folder is not writable (for example under Program Files).
    AppData,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsLocation {
    pub kind: LocationKind,
    pub file: PathBuf,
}

/// Picks where the settings file lives.
///
/// Order: exe folder if writable, else `<appdata>\StasevCommander` (created if needed).
/// Returns `None` if neither is usable; the app then runs with defaults and saves nothing.
pub fn resolve(exe_dir: Option<&Path>, appdata: Option<&Path>) -> Option<SettingsLocation> {
    if let Some(dir) = exe_dir
        && is_dir_writable(dir)
    {
        return Some(SettingsLocation {
            kind: LocationKind::Portable,
            file: dir.join(SETTINGS_FILE_NAME),
        });
    }
    let dir = appdata?.join(APP_DIR_NAME);
    fs::create_dir_all(&dir).ok()?;
    is_dir_writable(&dir).then(|| SettingsLocation {
        kind: LocationKind::AppData,
        file: dir.join(SETTINGS_FILE_NAME),
    })
}

/// Resolves the location for the running process (current exe folder and `%APPDATA%`).
pub fn resolve_for_current_process() -> Option<SettingsLocation> {
    let exe = std::env::current_exe().ok();
    let exe_dir = exe.as_deref().and_then(Path::parent);
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    resolve(exe_dir, appdata.as_deref())
}

/// Real write probe: ACLs, read-only media and UAC virtualization make metadata checks unreliable.
fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".sc-write-probe-{}", std::process::id()));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sc-core-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn prefers_exe_dir_when_writable() {
        let exe = temp_dir("exe");
        let loc = resolve(Some(&exe), None).unwrap();
        assert_eq!(loc.kind, LocationKind::Portable);
        assert_eq!(loc.file, exe.join(SETTINGS_FILE_NAME));
        let _ = fs::remove_dir_all(&exe);
    }

    #[test]
    fn falls_back_to_appdata() {
        let appdata = temp_dir("appdata");
        let missing = appdata.join("does-not-exist");
        let loc = resolve(Some(&missing), Some(&appdata)).unwrap();
        assert_eq!(loc.kind, LocationKind::AppData);
        assert_eq!(
            loc.file,
            appdata.join(APP_DIR_NAME).join(SETTINGS_FILE_NAME)
        );
        let _ = fs::remove_dir_all(&appdata);
    }

    #[test]
    fn none_when_nothing_usable() {
        assert_eq!(resolve(None, None), None);
    }
}
