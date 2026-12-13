//! Worker threads of the update: they talk to GitHub and send `Event`s to the main window,
//! posting `WM_APP_UPDATE` after each.

use super::http::{self, Cancel};
use sc_core::update::{
    MAX_ANSWER, MAX_ZIP, Release, can_write_dir, extract_exe, parse_releases, parse_sha256_file,
    pending_path, releases_url, sha256_file,
};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted to the main window when an `Event` is waiting.
pub const WM_APP_UPDATE: u32 = WM_APP + 15;

/// What a worker reports.
#[derive(Debug)]
pub enum Event {
    /// The release list (newest first), or why it could not be had.
    Checked {
        manual: bool,
        result: Result<Vec<Release>, String>,
    },
    /// Bytes of the zip downloaded so far.
    Progress { done: u64, total: Option<u64> },
    /// The new exe, checked and waiting next to the running one, or why not.
    Ready(Result<PathBuf, String>),
}

/// Sends `event` and wakes the window (gone: nothing happens).
pub(super) fn send(hwnd: isize, tx: &Sender<Event>, event: Event) {
    if tx.send(event).is_ok() {
        // SAFETY: plain post; a window that is gone makes it fail.
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as _)), WM_APP_UPDATE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Downloads `release` on a worker thread: the zip to `%TEMP%`, its SHA-256 checked against
/// the release's `.sha256`, the exe taken out next to `exe` (as `pending_path(exe, pid)`)
/// and its file version checked. The zip is removed in every case; on any failure no new
/// exe is left. Ends with `Event::Ready`.
pub fn spawn_download(
    hwnd: HWND,
    release: Release,
    exe: PathBuf,
    cancel: Cancel,
    tx: Sender<Event>,
) -> std::io::Result<()> {
    let hwnd = hwnd.0 as isize;
    std::thread::Builder::new()
        .name("sc-update-download".into())
        .spawn(move || {
            let zip = temp_zip(std::process::id(), &release.zip_name);
            let new_exe = pending_path(&exe, std::process::id());
            let result = download_and_check(hwnd, &tx, &release, &zip, &new_exe, &cancel);
            let _ = std::fs::remove_file(&zip);
            if result.is_err() {
                let _ = std::fs::remove_file(&new_exe);
            }
            send(hwnd, &tx, Event::Ready(result.map(|()| new_exe)));
        })
        .map(|_| ())
}

fn download_and_check(
    hwnd: isize,
    tx: &Sender<Event>,
    release: &Release,
    zip: &Path,
    new_exe: &Path,
    cancel: &Cancel,
) -> Result<(), String> {
    // Off the UI thread: the folder may be on a slow share.
    if !new_exe.parent().is_some_and(can_write_dir) {
        return Err("The folder of Rust Commander cannot be written.".into());
    }
    let hash_text = http::get(&release.sha_url, 4096, cancel)?;
    let hash_text = String::from_utf8(hash_text).map_err(|_| "The checksum file is not text.")?;
    let expected = parse_sha256_file(&hash_text, &release.zip_name)?;
    // Progress is sent when the percentage (or, without a length, the MB count) changes.
    let mut last = u64::MAX;
    http::download(
        &release.zip_url,
        zip,
        MAX_ZIP,
        cancel,
        &mut |done, total| {
            let step = match total {
                Some(t) if t > 0 => done * 100 / t,
                _ => done >> 20,
            };
            if step != last {
                last = step;
                send(hwnd, tx, Event::Progress { done, total });
            }
        },
    )?;
    let actual = sha256_file(zip).map_err(|e| format!("The download cannot be read: {e}"))?;
    if actual != expected {
        return Err("The download does not match its checksum.".into());
    }
    if cancel.is_cancelled() {
        return Err("Cancelled.".into());
    }
    extract_exe(zip, new_exe)?;
    match super::file_version(new_exe) {
        Some(v) if v == release.version => Ok(()),
        Some(v) => Err(format!(
            "The downloaded program is version {}, not {}.",
            v.tag(),
            release.version.tag()
        )),
        None => Err("The downloaded file is not a program with a version.".into()),
    }
}

/// Where process `pid` downloads a release zip: its own name, so that copies of the app
/// updating at the same time do not share a file.
fn temp_zip(pid: u32, zip_name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("{pid}-{zip_name}"))
}

/// Asks GitHub for the release list on a worker thread.
pub fn spawn_check(hwnd: HWND, manual: bool, tx: Sender<Event>) -> std::io::Result<()> {
    let hwnd = hwnd.0 as isize;
    std::thread::Builder::new()
        .name("sc-update-check".into())
        .spawn(move || {
            let result = http::get(&releases_url(), MAX_ANSWER as u64, &Cancel::default())
                .and_then(|body| {
                    String::from_utf8(body).map_err(|_| "GitHub's answer is not text.".into())
                })
                .and_then(|text| parse_releases(&text));
            send(hwnd, &tx, Event::Checked { manual, result });
        })
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "network"]
    fn a_real_release_downloads_checks_and_unpacks() {
        let text = String::from_utf8(
            http::get(&releases_url(), MAX_ANSWER as u64, &Cancel::default()).unwrap(),
        )
        .unwrap();
        let releases = parse_releases(&text).unwrap();
        let release = releases
            .iter()
            .find(|r| r.version.tag() == "v0.1.20")
            .expect("v0.1.20 is listed");
        let dir = std::env::temp_dir().join(format!("sc-upd-e2e-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip = dir.join(&release.zip_name);
        let new_exe = dir.join("RustCommander.new-1.exe");
        let (tx, rx) = std::sync::mpsc::channel();
        download_and_check(0, &tx, release, &zip, &new_exe, &Cancel::default()).unwrap();
        assert_eq!(super::super::file_version(&new_exe), Some(release.version));
        assert!(rx.try_iter().any(|e| matches!(e, Event::Progress { .. })));
        // A zip that does not match its checksum is refused.
        let mut wrong = release.clone();
        wrong.sha_url = releases[1].sha_url.clone();
        wrong.zip_name = releases[1].zip_name.clone();
        let e = download_and_check(0, &tx, &wrong, &zip, &dir.join("x.exe"), &Cancel::default())
            .unwrap_err();
        assert!(e.contains("checksum"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod name_tests {
    use super::*;

    #[test]
    fn a_folder_that_cannot_be_written_is_found_before_any_download() {
        let release = Release {
            version: sc_core::update::Version::parse("0.1.23").unwrap(),
            notes: String::new(),
            html_url: String::new(),
            zip_name: "z.zip".into(),
            // Not allowed: a download would fail with "not allowed" instead.
            zip_url: "https://example.com/z.zip".into(),
            zip_size: 0,
            sha_url: "https://example.com/z.zip.sha256".into(),
        };
        let dir = std::env::temp_dir().join("sc-upd-no-such-folder").join("x");
        let (tx, _rx) = std::sync::mpsc::channel();
        let e = download_and_check(
            0,
            &tx,
            &release,
            &std::env::temp_dir().join("z.zip"),
            &dir.join("rc.new-1.exe"),
            &Cancel::default(),
        )
        .unwrap_err();
        assert!(e.contains("cannot be written"), "{e}");
    }

    #[test]
    fn copies_of_the_app_download_to_their_own_temp_zip() {
        let a = temp_zip(7, "RustCommander-v0.1.23-windows-x64.zip");
        let b = temp_zip(8, "RustCommander-v0.1.23-windows-x64.zip");
        assert_ne!(a, b);
        assert!(a.starts_with(std::env::temp_dir()));
        assert!(
            a.to_string_lossy()
                .ends_with("RustCommander-v0.1.23-windows-x64.zip")
        );
    }
}
