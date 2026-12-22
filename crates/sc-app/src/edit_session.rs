//! F4 on a file inside an archive: the editor is started with a process handle, and when it
//! ends (or, for editors that hand the file to another window and end at once, when the
//! user clicks Done) a changed temp copy is offered to be saved back into the archive.

use crate::util::wide;
use sc_core::path::WPath;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::{
    MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, SW_SHOWNORMAL,
};
use windows::core::{PCWSTR, w};

/// Size and modified time of a file.
pub type Stamp = (u64, SystemTime);

/// An editor that ends this soon after it was started most likely handed the file to a
/// window that was already open (or started another process) and ended at once.
const AT_ONCE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// The editor is running.
    Editing,
    /// The editor ended at once; the "click OK when you have finished" box is up.
    WaitingDone,
    /// The temp copy changed and the user has not answered yet.
    Changed,
    /// The update job with this id is running.
    Saving(u64),
    Saved,
    Discarded,
}

#[derive(Debug)]
pub struct Session {
    pub id: u64,
    /// Panel it was opened from (status messages, the update job).
    pub panel: usize,
    pub archive: WPath,
    /// The entry's path inside the archive.
    pub inner: Vec<u16>,
    pub temp: PathBuf,
    /// The temp copy as extracted.
    pub file_stamp: Stamp,
    /// The archive when the copy was extracted.
    pub archive_stamp: Stamp,
    pub encrypted: bool,
    pub state: State,
}

/// How the editor's process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// It could not be started.
    Failed = 0,
    /// No process to wait for, or it ended within `AT_ONCE`.
    AtOnce = 1,
    /// It ran for a while: the user closed it. Also the OK of the Done box.
    Later = 2,
}

impl Exit {
    pub fn from_code(code: isize) -> Exit {
        match code {
            0 => Exit::Failed,
            1 => Exit::AtOnce,
            _ => Exit::Later,
        }
    }
}

pub fn stamp(file: &Path) -> Option<Stamp> {
    let md = std::fs::metadata(file).ok()?;
    Some((md.len(), md.modified().ok()?))
}

/// The temp copy was saved since it was extracted (`now` is its stamp, None when gone).
pub fn changed(s: &Session, now: Option<Stamp>) -> bool {
    now.is_some_and(|now| now != s.file_stamp)
}

fn leaf(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Saving a file back leaves it without the password it had: in a zip. A 7z encrypts the new
/// version again.
pub fn saved_plain(format: sc_core::archive::Format, encrypted: bool) -> bool {
    encrypted && format == sc_core::archive::Format::Zip
}

/// "Update f.txt in a.zip?" with what the user should know before answering.
pub fn question(s: &Session, archive_changed: bool) -> String {
    let inner = String::from_utf16_lossy(&s.inner);
    let archive = s.archive.to_string();
    if s.archive.is_remote() {
        return format!("Save {} back to {archive}?", leaf(&inner));
    }
    let mut q = format!("Update {} in {}?", leaf(&inner), leaf(&archive));
    if archive_changed {
        q.push_str("\n\nThe archive changed on disk since the file was opened.");
    }
    if s.encrypted {
        q.push_str(
            "\n\nThe file is encrypted in the archive; the new version is saved without a password.",
        );
    }
    q
}

/// The exit question: `changed` copies not saved into their archives (Yes/No/Cancel), and
/// `open` copies still open in an editor without a change yet (their temp folder goes at
/// exit). None when there is nothing to ask.
pub fn exit_text(changed: usize, open: usize) -> Option<String> {
    let open_line = match open {
        0 => None,
        1 => Some("1 file opened with F4 is still open in an editor".to_string()),
        n => Some(format!(
            "{n} files opened with F4 are still open in an editor"
        )),
    };
    let open_line = open_line
        .map(|l| format!("{l}; what is saved there after exit does not reach the archive."));
    match (changed, open_line) {
        (0, None) => None,
        (0, Some(l)) => Some(format!("{l}\n\nExit anyway?")),
        (n, l) => {
            let head = if n == 1 {
                "1 edited file is not saved into its archive.".to_string()
            } else {
                format!("{n} edited files are not saved into their archives.")
            };
            let l = l.map_or_else(String::new, |l| format!("\n{l}"));
            Some(format!(
                "{head}{l}\n\nYes: update the archives, then exit.\nNo: exit without saving.\nCancel: keep working."
            ))
        }
    }
}

/// Sessions whose edits may still need saving.
pub fn pending(sessions: &[Session]) -> usize {
    sessions
        .iter()
        .filter(|s| {
            matches!(
                s.state,
                State::Editing | State::WaitingDone | State::Changed
            )
        })
        .count()
}

/// Starts `editor "file"` in `dir` on a worker thread and calls `on_exit` there when its
/// process ends (or could not be started). The editor is started by its full path, never
/// looked up in `dir` (see `programs`).
pub fn launch(
    editor: String,
    file: &WPath,
    dir: Option<WPath>,
    on_exit: impl FnOnce(Exit) + Send + 'static,
) {
    let args = format!("\"{file}\"");
    // Called once: on the thread, or here if the thread cannot be started.
    let slot: Once<Exit> = std::sync::Arc::new(std::sync::Mutex::new(Some(Box::new(on_exit))));
    let theirs = slot.clone();
    let spawned = std::thread::Builder::new()
        .name("sc-edit".into())
        .spawn(move || {
            let on_exit = |e: Exit| call_once(&theirs, e);
            let _com = sc_shell::ComApartment::init_sta();
            let Some(editor) = crate::programs::locate(&editor, None) else {
                on_exit(Exit::Failed);
                return;
            };
            let program = wide(&editor);
            let args = wide(&args);
            let dir = dir.map(|d| d.to_shell_display_nul());
            let mut info = SHELLEXECUTEINFOW {
                cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOCLOSEPROCESS,
                lpVerb: w!("open"),
                lpFile: PCWSTR(program.as_ptr()),
                lpParameters: PCWSTR(args.as_ptr()),
                lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            let started = Instant::now();
            // SAFETY: the strings are NUL-terminated and outlive the call.
            if unsafe { ShellExecuteExW(&mut info) }.is_err() {
                on_exit(Exit::Failed);
                return;
            }
            if info.hProcess.is_invalid() {
                on_exit(Exit::AtOnce); // handed to a running program (DDE, a shell verb)
                return;
            }
            // SAFETY: a process handle we own; closed once.
            unsafe {
                WaitForSingleObject(info.hProcess, INFINITE);
                let _ = CloseHandle(info.hProcess);
            }
            on_exit(if started.elapsed() < AT_ONCE {
                Exit::AtOnce
            } else {
                Exit::Later
            });
        });
    if spawned.is_err() {
        call_once(&slot, Exit::Failed);
    }
}

/// A callback to be called at most once, from whichever thread gets to it.
type Once<T> = std::sync::Arc<std::sync::Mutex<Option<Box<dyn FnOnce(T) + Send>>>>;

fn call_once<T>(slot: &Once<T>, value: T) {
    let f = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(f) = f {
        f(value);
    }
}

/// The "click OK when you have finished" box, on its own thread so the panels stay
/// usable; `on_ok` runs there when it is closed.
pub fn wait_done(name: String, archive: String, on_ok: impl FnOnce() + Send + 'static) {
    // Without the box (no thread), the session goes on as if OK was clicked: the user is
    // then asked about the changed copy as usual.
    let slot: Once<()> =
        std::sync::Arc::new(std::sync::Mutex::new(Some(Box::new(move |()| on_ok()))));
    let theirs = slot.clone();
    let spawned = std::thread::Builder::new()
        .name("sc-edit-done".into())
        .spawn(move || {
            let text = wide(&format!(
                "Editing {name} from {archive}.\n\nClick OK when you have finished editing it."
            ));
            // SAFETY: NUL-terminated strings that outlive the call; no owner window, so
            // the main window is not disabled.
            unsafe {
                crate::util::message_box(
                    None::<HWND>,
                    PCWSTR(text.as_ptr()),
                    w!("Rust Commander"),
                    MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND,
                );
            }
            call_once(&theirs, ());
        });
    if spawned.is_err() {
        call_once(&slot, ());
    }
}

/// The name and archive shown in the Done box.
pub fn names(s: &Session) -> (String, String) {
    let inner = String::from_utf16_lossy(&s.inner);
    let archive = s.archive.to_string();
    (leaf(&inner).to_string(), leaf(&archive).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs)
    }

    fn session(state: State) -> Session {
        Session {
            id: 1,
            panel: 0,
            archive: WPath::parse(r"C:\x\a.zip").unwrap(),
            inner: "sub\\f.txt".encode_utf16().collect(),
            temp: PathBuf::from(r"C:\tmp\f.txt"),
            file_stamp: (10, t(100)),
            archive_stamp: (500, t(50)),
            encrypted: false,
            state,
        }
    }

    #[test]
    fn change_detection() {
        let s = session(State::Editing);
        assert!(!changed(&s, Some((10, t(100)))), "same size and time");
        assert!(changed(&s, Some((10, t(101)))), "saved again");
        assert!(changed(&s, Some((11, t(100)))), "other size");
        assert!(!changed(&s, None), "temp copy gone: nothing to save");
    }

    #[test]
    fn question_texts() {
        let mut s = session(State::Changed);
        assert_eq!(question(&s, false), "Update f.txt in a.zip?");
        let q = question(&s, true);
        assert!(q.starts_with("Update f.txt in a.zip?"));
        assert!(q.contains("The archive changed on disk since the file was opened."));
        s.encrypted = true;
        assert!(question(&s, false).contains("without a password"));
    }

    #[test]
    fn a_7z_question_has_no_password_warning() {
        use sc_core::archive::Format;
        assert!(saved_plain(Format::Zip, true));
        assert!(!saved_plain(Format::Zip, false));
        assert!(!saved_plain(Format::SevenZ, true));
    }

    #[test]
    fn exit_texts() {
        assert_eq!(exit_text(0, 0), None);
        let t = exit_text(2, 0).unwrap();
        assert!(t.starts_with("2 edited files are not saved into their archives."));
        assert!(t.contains("Yes: update the archives, then exit."));
        assert!(!t.contains("still open"));
        let t = exit_text(1, 1).unwrap();
        assert!(t.starts_with("1 edited file is not saved into its archive."));
        assert!(t.contains("1 file opened with F4 is still open in an editor"));
        let t = exit_text(0, 3).unwrap();
        assert!(t.starts_with("3 files opened with F4 are still open in an editor"));
        assert!(t.ends_with("Exit anyway?"));
        assert!(!t.contains("Yes:"));
    }

    #[test]
    fn pending_counts() {
        let all = [
            session(State::Editing),
            session(State::WaitingDone),
            session(State::Changed),
            session(State::Saved),
            session(State::Discarded),
        ];
        assert_eq!(pending(&all), 3);
    }
}
