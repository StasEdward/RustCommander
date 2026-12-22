//! The programs the app starts (F4's editor, the consoles of F11/F12, the command line),
//! found by their full path with `sc_core::program`: never in the folder being browsed.

use crate::util::wide;
use sc_core::path::WPath;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
};
use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetSystemWindowsDirectoryW};
use windows::core::PCWSTR;

/// A folder from one of the `Get...DirectoryW` calls.
fn folder(get: impl Fn(&mut [u16]) -> u32) -> Option<WPath> {
    let mut buf = vec![0u16; 260];
    let n = get(&mut buf) as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    WPath::parse(&String::from_utf16_lossy(&buf[..n]))
}

/// `C:\Windows\System32`.
fn system_dir() -> Option<WPath> {
    // SAFETY: the buffer is writable for its length.
    folder(|b| unsafe { GetSystemDirectoryW(Some(b)) })
}

/// `C:\Windows`.
fn windows_dir() -> Option<WPath> {
    // SAFETY: the buffer is writable for its length.
    folder(|b| unsafe { GetSystemWindowsDirectoryW(Some(b)) })
}

/// `is_file` for a full path as text; false for anything else.
pub fn is_file_path(path: &str) -> bool {
    WPath::parse(path).is_some_and(|p| is_file(&p))
}

/// An existing file, not a folder.
fn is_file(path: &WPath) -> bool {
    let p = path.to_extended();
    // SAFETY: NUL-terminated path.
    let attrs = unsafe { GetFileAttributesW(PCWSTR(p.as_ptr())) };
    attrs != INVALID_FILE_ATTRIBUTES && attrs & FILE_ATTRIBUTE_DIRECTORY.0 == 0
}

/// Whether the file at the full path `path` carries the mark Windows puts on downloads: a
/// `Zone.Identifier` stream naming the internet zone (3) or a more restricted one. Windows
/// may refuse to start such a program, without a word.
pub fn from_internet(path: &str) -> bool {
    let Some(file) = WPath::parse(path) else {
        return false;
    };
    let mut stream = file.to_extended_os();
    stream.push(":Zone.Identifier");
    let Ok(mark) = std::fs::read(stream) else {
        return false;
    };
    String::from_utf8_lossy(&mark)
        .lines()
        .find_map(|l| l.trim().strip_prefix("ZoneId="))
        .and_then(|zone| zone.trim().parse::<u32>().ok())
        .is_some_and(|zone| zone >= 3)
}

/// The App Paths entry of `name` (with its extension): where installers register programs
/// that are not on `PATH` (the Store's PowerShell, many editors). Per user first.
fn app_path(name: &str) -> Option<WPath> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
    };
    let key = wide(&format!(
        r"Software\Microsoft\Windows\CurrentVersion\App Paths\{name}"
    ));
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let mut buf = vec![0u16; 1024];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: key is NUL-terminated; buf is writable for `size` bytes. A REG_EXPAND_SZ
        // value comes back expanded.
        let rc = unsafe {
            RegGetValueW(
                root,
                PCWSTR(key.as_ptr()),
                PCWSTR::null(),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        if rc != ERROR_SUCCESS {
            continue;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let value = String::from_utf16_lossy(&buf[..len]);
        if let Some(p) = WPath::parse(value.trim().trim_matches('"')) {
            return Some(p);
        }
    }
    None
}

/// Where a bare program name is looked for: the system folders, then the absolute
/// folders of `PATH`.
fn search_folders() -> Vec<WPath> {
    let mut folders: Vec<WPath> = [system_dir(), windows_dir()]
        .into_iter()
        .flatten()
        .collect();
    if let Ok(path) = std::env::var("PATH") {
        folders.extend(sc_core::program::path_folders(&path));
    }
    folders
}

/// The full path of the program `name`, or None if it is found nowhere it may come from.
/// `base` (the panel's folder) is used only for a name with a folder part (`.\tool`).
pub fn locate(name: &str, base: Option<&WPath>) -> Option<String> {
    let exts = sc_core::program::extensions(std::env::var("PATHEXT").ok().as_deref());
    sc_core::program::locate(name, base, &search_folders(), &exts, &is_file, &app_path)
        .map(|p| p.to_string())
}

/// `rel` under the system folder, if it is there (`WindowsPowerShell\v1.0\powershell.exe`).
pub fn system_program(rel: &str) -> Option<String> {
    let p = WPath::parse(&format!("{}\\{rel}", system_dir()?))?;
    is_file(&p).then(|| p.to_string())
}

/// ssh.exe: the one `RUSTCOMMANDER_SSH` names (a full path), else Windows' own, else one
/// found like another program.
pub fn ssh() -> Option<String> {
    let chosen = std::env::var("RUSTCOMMANDER_SSH").ok();
    chosen
        .filter(|p| is_file_path(p))
        .or_else(|| system_program(r"OpenSSH\ssh.exe"))
        .or_else(|| locate("ssh.exe", None))
}

/// adb.exe: the one `configured` names (Options), else `RUSTCOMMANDER_ADB`, else one on the
/// `PATH`, else the one of the Android SDK (`ANDROID_HOME`, `ANDROID_SDK_ROOT`, or where
/// Android Studio puts it).
pub fn adb(configured: &str) -> Option<String> {
    let configured = configured.trim().trim_matches('"');
    let chosen = std::env::var("RUSTCOMMANDER_ADB").ok();
    let sdk = |var: &str| {
        std::env::var(var)
            .ok()
            .map(|d| format!(r"{}\platform-tools\adb.exe", d.trim_end_matches('\\')))
    };
    let studio = std::env::var("LOCALAPPDATA")
        .ok()
        .map(|d| format!(r"{d}\Android\Sdk\platform-tools\adb.exe"));
    [Some(configured.to_string()), chosen]
        .into_iter()
        .flatten()
        .find(|p| !p.is_empty() && is_file_path(p))
        .or_else(|| locate("adb.exe", None))
        .or_else(|| {
            [sdk("ANDROID_HOME"), sdk("ANDROID_SDK_ROOT"), studio]
                .into_iter()
                .flatten()
                .find(|p| is_file_path(p))
        })
}

/// cmd.exe: `%ComSpec%` when it is a full path to a file, else the system's own.
pub fn comspec() -> Option<String> {
    std::env::var("ComSpec")
        .ok()
        .and_then(|c| WPath::parse(c.trim().trim_matches('"')))
        .filter(is_file)
        .map(|p| p.to_string())
        .or_else(|| system_program("cmd.exe"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(std::path::PathBuf);
    impl Folder {
        fn new(tag: &str) -> Folder {
            let p = std::env::temp_dir().join(format!("sc_programs_{tag}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Folder(p)
        }
        fn w(&self) -> WPath {
            WPath::parse(&self.0.to_string_lossy()).unwrap()
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn in_system(name: &str) -> String {
        format!("{}\\{name}", system_dir().unwrap()).to_uppercase()
    }

    #[test]
    fn a_program_planted_in_the_browsed_folder_is_not_started() {
        let f = Folder::new("planted");
        for name in ["notepad.exe", "cmd.exe", "whoami.exe"] {
            std::fs::write(f.0.join(name), b"MZ planted").unwrap();
        }
        let base = f.w();
        for (name, real) in [
            ("notepad.exe", "notepad.exe"),
            ("notepad", "notepad.exe"),
            ("cmd", "cmd.exe"),
            ("whoami.exe", "whoami.exe"),
        ] {
            let got = locate(name, Some(&base)).map(|p| p.to_uppercase());
            assert_eq!(got, Some(in_system(real)), "{name}");
        }
    }

    #[test]
    fn a_relative_name_is_taken_from_the_browsed_folder() {
        let f = Folder::new("relative");
        std::fs::write(f.0.join("tool.exe"), b"MZ").unwrap();
        std::fs::create_dir(f.0.join("sc_no_such_program_dir")).unwrap();
        let base = f.w();
        let tool = format!("{base}\\tool.exe");
        assert_eq!(locate(r".\tool", Some(&base)), Some(tool));
        assert_eq!(locate(r".\sc_no_such_program_dir", Some(&base)), None);
        assert_eq!(locate("sc_no_such_program_dir", Some(&base)), None);
    }

    #[test]
    fn a_downloaded_program_is_known_by_its_mark() {
        let f = Folder::new("zone");
        let exe = f.0.join("ed.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        let path = exe.to_string_lossy().to_string();
        assert!(!from_internet(&path), "no mark");
        for (zone, marked) in [("0", false), ("2", false), ("3", true), ("4", true)] {
            let mark =
                format!("[ZoneTransfer]\r\nZoneId={zone}\r\nHostUrl=https://x/?ZoneId=9\r\n");
            std::fs::write(format!("{path}:Zone.Identifier"), mark).unwrap();
            assert_eq!(from_internet(&path), marked, "zone {zone}");
        }
        assert!(!from_internet(r"C:\sc_no_such_dir\ed.exe"), "no such file");
        assert!(!from_internet("ed.exe"), "not a full path");
    }

    #[test]
    fn system_consoles_by_full_path() {
        assert_eq!(
            comspec().map(|c| c.to_uppercase()),
            Some(in_system("cmd.exe")),
            "ComSpec normally names the system's cmd.exe"
        );
        assert!(
            system_program(r"WindowsPowerShell\v1.0\powershell.exe").is_some(),
            "Windows PowerShell ships with Windows"
        );
        assert_eq!(system_program("sc_no_such_program.exe"), None);
    }
}
