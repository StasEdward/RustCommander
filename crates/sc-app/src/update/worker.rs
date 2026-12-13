//! Worker threads of the update: they talk to GitHub and send `Event`s to the main window,
//! posting `WM_APP_UPDATE` after each.

use super::http::{self, Cancel};
use sc_core::update::{MAX_ANSWER, Release, parse_releases, releases_url};
use std::path::PathBuf;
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

/// Asks GitHub for the release list on a worker thread.
pub fn spawn_check(hwnd: HWND, manual: bool, tx: Sender<Event>) {
    let hwnd = hwnd.0 as isize;
    let _ = std::thread::Builder::new()
        .name("sc-update-check".into())
        .spawn(move || {
            let result = http::get(&releases_url(), MAX_ANSWER as u64, &Cancel::default())
                .and_then(|body| {
                    String::from_utf8(body).map_err(|_| "GitHub's answer is not text.".into())
                })
                .and_then(|text| parse_releases(&text));
            send(hwnd, &tx, Event::Checked { manual, result });
        });
}
