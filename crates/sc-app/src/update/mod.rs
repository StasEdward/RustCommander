//! Updating the app from its GitHub Releases: the network, the banner and the restart.
//! What needs no window or network is in `sc_core::update`.

pub mod banner;
pub mod http;
pub mod worker;

use sc_core::update::{Release, Version};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
};
use windows::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, OpenProcess, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, STARTUPINFOW, TerminateProcess, WaitForInputIdle,
};
use windows::core::{PCWSTR, PWSTR, w};

/// Where an update stands; the banner shows it.
#[derive(Debug, Clone, Default)]
pub enum State {
    /// Nothing to show.
    #[default]
    Idle,
    /// A newer release is out.
    Available(Release),
    /// Its zip is being downloaded and checked.
    Downloading {
        release: Release,
        done: u64,
        total: Option<u64>,
        cancel: http::Cancel,
    },
    /// The new exe waits next to the running one; it is swapped in when the app exits.
    Ready { release: Release, new_exe: PathBuf },
    /// Updating to `release` failed.
    Failed { release: Release, error: String },
}

/// Whether this exe was built by the release workflow (which sets `RC_RELEASE_BUILD=1`).
/// Other builds report the version in `Cargo.toml` and do not look for updates by
/// themselves.
pub fn is_release_build() -> bool {
    option_env!("RC_RELEASE_BUILD") == Some("1")
}

/// The version of the running exe.
pub fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Version {
        major: 0,
        minor: 0,
        patch: 0,
    })
}

/// WM_CLOSE came back without closing. A restart for an update is kept only when the close
/// is merely waiting for archive saves ("save my edits and exit", which closes again when
/// they are done); a close the user cancelled drops it, and the update waits for the exit.
pub fn keep_restart_after_refused_close(restart: bool, waiting_for_saves: bool) -> bool {
    restart && waiting_for_saves
}

/// Whether a finished download may close the app to restart now. Not while a dialog of
/// ours is open (the main window is then disabled): closing would destroy it under the
/// user. The banner then offers Restart now, and the update installs at exit anyway.
pub fn restart_when_downloaded(window_enabled: bool) -> bool {
    window_enabled
}

/// What Help > Check for Updates says (and asks) after a check: it is also the keyboard's
/// way to the banner's buttons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prompt {
    Latest,
    /// Download and install it now?
    Offer(Release),
    /// Cancel the download?
    Downloading(Version),
    /// Restart now to install it?
    Ready(Version),
}

impl Prompt {
    /// Whether the message is a yes/no question.
    pub fn asks(&self) -> bool {
        !matches!(self, Prompt::Latest)
    }
}

/// The menu check's answer for the update's `state` and the newest release found.
pub fn manual_prompt(state: &State, newest: Option<&Release>, current: Version) -> Prompt {
    match state {
        State::Downloading { release, .. } => Prompt::Downloading(release.version),
        State::Ready { release, .. } => Prompt::Ready(release.version),
        _ => match newest {
            Some(r) if r.version > current => Prompt::Offer(r.clone()),
            _ => Prompt::Latest,
        },
    }
}

/// The text of `prompt`; `release_build`: false adds that this is a development build.
pub fn prompt_text(prompt: &Prompt, current: Version, release_build: bool) -> String {
    let dev = if release_build {
        String::new()
    } else {
        format!("This is a development build ({}).\n\n", current.tag())
    };
    let body = match prompt {
        Prompt::Latest => format!("You have the latest version ({}).", current.tag()),
        Prompt::Offer(r) => format!(
            "Rust Commander {} is available (you have {}).\n\nDownload and install it now?",
            r.version.tag(),
            current.tag()
        ),
        Prompt::Downloading(v) => format!(
            "Rust Commander {} is being downloaded.\n\nCancel the download?",
            v.tag()
        ),
        Prompt::Ready(v) => format!(
            "Rust Commander {} is downloaded and ready.\n\nRestart now to install it?",
            v.tag()
        ),
    };
    format!("{dev}{body}")
}

/// A check's result is answered like a manual one when it was asked for from the menu,
/// or when the menu asked while this (automatic) check was already running.
pub fn answer_as_manual(asked_manually: bool, manual_waiting: bool) -> bool {
    asked_manually || manual_waiting
}

fn wide_path(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// The file version in an exe's version resource (major.minor.build), if it has one.
pub fn file_version(path: &Path) -> Option<Version> {
    let name = wide_path(path);
    // SAFETY: NUL-terminated path.
    let size = unsafe { GetFileVersionInfoSizeW(PCWSTR(name.as_ptr()), None) };
    if size == 0 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    // SAFETY: the buffer holds `size` bytes.
    unsafe {
        GetFileVersionInfoW(
            PCWSTR(name.as_ptr()),
            None,
            size,
            data.as_mut_ptr() as *mut c_void,
        )
    }
    .ok()?;
    let mut info: *mut c_void = std::ptr::null_mut();
    let mut len: u32 = 0;
    // SAFETY: `data` is a version block from GetFileVersionInfoW; the pointer returned
    // points into it and is read only while `data` lives.
    let found = unsafe {
        VerQueryValueW(
            data.as_ptr() as *const c_void,
            w!("\\"),
            &mut info,
            &mut len,
        )
    };
    if !found.as_bool() || info.is_null() || (len as usize) < size_of::<VS_FIXEDFILEINFO>() {
        return None;
    }
    // SAFETY: checked above: a VS_FIXEDFILEINFO inside `data` (read unaligned).
    let fixed = unsafe { std::ptr::read_unaligned(info as *const VS_FIXEDFILEINFO) };
    if fixed.dwSignature != 0xFEEF_04BD {
        return None;
    }
    Some(Version {
        major: fixed.dwFileVersionMS >> 16,
        minor: fixed.dwFileVersionMS & 0xFFFF,
        patch: fixed.dwFileVersionLS >> 16,
    })
}

/// A process that cannot be opened for lack of rights exists (and may still use its files);
/// any other failure means there is no such process.
pub fn running_when_open_fails(win32_error: u32) -> bool {
    win32_error == 5 // ERROR_ACCESS_DENIED
}

/// Whether a process with this id is running.
pub fn pid_is_running(pid: u32) -> bool {
    // SAFETY: plain query; the handle is closed below.
    let h = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(h) => h,
        Err(e) => return running_when_open_fails((e.code().0 as u32) & 0xFFFF),
    };
    let mut code: u32 = 0;
    // SAFETY: a valid process handle.
    let running =
        unsafe { GetExitCodeProcess(h, &mut code) }.is_ok() && code == STILL_ACTIVE.0 as u32;
    // SAFETY: the handle OpenProcess gave us, closed once.
    unsafe {
        let _ = CloseHandle(h);
    }
    running
}

/// How long the new version may take to come up after an update.
const START_WAIT_MS: u32 = 20_000;

/// Starts `exe` with no arguments and waits (up to 20 s) until it is ready for input. If it
/// does not come up, or exits, it is ended and the error returned.
pub fn start_and_confirm(exe: &Path) -> Result<(), String> {
    let app = wide_path(exe);
    let mut cmd: Vec<u16> = format!("\"{}\"", exe.display())
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let dir: Option<Vec<u16>> = exe.parent().map(wide_path);
    let si = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: NUL-terminated application name and folder, a writable command line; si and
    // pi are valid for the call; the handles in pi are closed below.
    unsafe {
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            PROCESS_CREATION_FLAGS(0),
            None,
            dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            &si,
            &mut pi,
        )
    }
    .map_err(|e| format!("The new version could not be started: {e}"))?;
    // SAFETY: the process handle from CreateProcessW.
    let idle = unsafe { WaitForInputIdle(pi.hProcess, START_WAIT_MS) };
    let mut code: u32 = 0;
    // SAFETY: the process handle from CreateProcessW.
    let alive = unsafe { GetExitCodeProcess(pi.hProcess, &mut code) }.is_ok()
        && code == STILL_ACTIVE.0 as u32;
    let result = if idle == 0 && alive {
        Ok(())
    } else {
        if alive {
            // SAFETY: the process handle from CreateProcessW.
            unsafe {
                let _ = TerminateProcess(pi.hProcess, 1);
            }
        }
        Err("The new version did not start.".to_string())
    };
    // SAFETY: the handles CreateProcessW gave us, closed once.
    unsafe {
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_versions_are_read() {
        let windir = std::env::var("SystemRoot").unwrap();
        let v = file_version(&std::path::Path::new(&windir).join(r"System32\notepad.exe")).unwrap();
        assert!(v.major >= 10, "{v}");
        assert_eq!(file_version(std::path::Path::new(r"C:\no\such.exe")), None);
    }

    #[test]
    fn this_process_is_running_and_a_made_up_one_is_not() {
        assert!(pid_is_running(std::process::id()));
        assert!(!pid_is_running(0xFFFF_FFF0));
    }

    #[test]
    fn a_program_that_exits_at_once_is_not_taken_as_started() {
        let windir = std::env::var("SystemRoot").unwrap();
        let whoami = std::path::Path::new(&windir).join(r"System32\whoami.exe");
        assert!(start_and_confirm(&whoami).is_err());
        assert!(start_and_confirm(std::path::Path::new(r"C:\no\such.exe")).is_err());
    }

    #[test]
    fn a_dev_build_is_not_a_release_build() {
        // Tests are never built by the release workflow.
        assert!(!is_release_build());
        assert_eq!(current_version().to_string(), env!("CARGO_PKG_VERSION"));
    }
}

#[cfg(test)]
mod close_tests {
    use super::*;

    #[test]
    fn a_close_that_waits_for_archive_saves_keeps_the_restart() {
        // "Update", then "Yes, save my edits and exit": WM_CLOSE returns to save first.
        assert!(keep_restart_after_refused_close(true, true));
        // The user said No to a question: no restart; the update waits for the exit.
        assert!(!keep_restart_after_refused_close(true, false));
        assert!(!keep_restart_after_refused_close(false, true));
    }

    #[test]
    fn a_finished_download_restarts_only_with_no_dialog_open() {
        assert!(restart_when_downloaded(true));
        assert!(!restart_when_downloaded(false));
    }

    #[test]
    fn a_process_that_cannot_be_opened_for_lack_of_rights_counts_as_running() {
        assert!(running_when_open_fails(5)); // ERROR_ACCESS_DENIED: it exists
        assert!(!running_when_open_fails(87)); // ERROR_INVALID_PARAMETER: no such pid
    }

    #[test]
    fn a_manual_check_waiting_on_a_running_one_is_answered() {
        assert!(answer_as_manual(false, true));
        assert!(answer_as_manual(true, false));
        assert!(!answer_as_manual(false, false));
    }
}

#[cfg(test)]
mod prompt_tests {
    use super::*;

    fn release(v: &str) -> Release {
        Release {
            version: Version::parse(v).unwrap(),
            notes: String::new(),
            html_url: String::new(),
            zip_name: String::new(),
            zip_url: String::new(),
            zip_size: 0,
            sha_url: String::new(),
        }
    }

    #[test]
    fn the_menu_check_asks_what_fits_the_state() {
        let cur = Version::parse("0.1.20").unwrap();
        let newest = release("0.1.23");
        assert_eq!(
            manual_prompt(&State::Idle, Some(&newest), cur),
            Prompt::Offer(newest.clone())
        );
        assert_eq!(manual_prompt(&State::Idle, None, cur), Prompt::Latest);
        assert_eq!(
            manual_prompt(&State::Idle, Some(&release("0.1.20")), cur),
            Prompt::Latest
        );
        let downloading = State::Downloading {
            release: newest.clone(),
            done: 0,
            total: None,
            cancel: Default::default(),
        };
        assert_eq!(
            manual_prompt(&downloading, Some(&newest), cur),
            Prompt::Downloading(newest.version)
        );
        let ready = State::Ready {
            release: newest.clone(),
            new_exe: "x".into(),
        };
        assert_eq!(
            manual_prompt(&ready, Some(&newest), cur),
            Prompt::Ready(newest.version)
        );
    }

    #[test]
    fn prompt_texts() {
        let cur = Version::parse("0.1.20").unwrap();
        let v = Version::parse("0.1.23").unwrap();
        assert_eq!(
            prompt_text(&Prompt::Offer(release("0.1.23")), cur, true),
            "Rust Commander v0.1.23 is available (you have v0.1.20).\n\nDownload and install it now?"
        );
        assert_eq!(
            prompt_text(&Prompt::Latest, cur, true),
            "You have the latest version (v0.1.20)."
        );
        assert_eq!(
            prompt_text(&Prompt::Downloading(v), cur, true),
            "Rust Commander v0.1.23 is being downloaded.\n\nCancel the download?"
        );
        assert_eq!(
            prompt_text(&Prompt::Ready(v), cur, true),
            "Rust Commander v0.1.23 is downloaded and ready.\n\nRestart now to install it?"
        );
        assert!(
            prompt_text(&Prompt::Latest, cur, false)
                .starts_with("This is a development build (v0.1.20).\n\n")
        );
        assert!(Prompt::Offer(release("0.1.23")).asks());
        assert!(!Prompt::Latest.asks());
    }
}
