//! The update banner in the main window, the checks for new releases and the Help menu's
//! "Check for Updates...". The network and the decisions are in `crate::update` and
//! `sc_core::update`; this is where they meet the window.

use super::*;
use crate::update::banner::{self, BANNER_HEIGHT, Dismiss, Part};
use crate::update::worker::{self, Event};
use crate::update::{self as upd, Prompt, State};
use sc_core::update::{
    Release, Version, allowed_url, banner_for, check_at_start, check_due, cleanup,
    cleanup_temp_zips, notes_markdown, old_path, release_page, swap_in,
};
use std::path::PathBuf;

/// Fires a few seconds after start, then hourly; each time a check is made if one is due.
pub(super) const TIMER_UPDATE_CHECK: usize = 0x5C04;
pub(super) const FIRST_CHECK_MS: u32 = 5_000;
const RECHECK_MS: u32 = 60 * 60 * 1000;
/// Deletes the old exe of an update once more, after the old process has surely exited.
pub(super) const TIMER_UPDATE_CLEANUP: usize = 0x5C05;
pub(super) const CLEANUP_MS: u32 = 30_000;

/// The running exe.
fn exe_path() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

/// At start, before the window: removes what earlier updates left next to the exe.
pub(super) fn cleanup_at_start() {
    // On a thread: the exe's folder (and %TEMP%) may be slow; nothing waits for this.
    let _ = std::thread::Builder::new()
        .name("sc-update-cleanup".into())
        .spawn(|| {
            if let Some(exe) = exe_path() {
                cleanup(&exe, upd::pid_is_running);
            }
            cleanup_temp_zips(&std::env::temp_dir(), upd::pid_is_running);
        });
}

/// The update's state in the window.
pub(super) struct UpdateUi {
    pub(super) state: RefCell<State>,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    /// The banner row (empty while there is no banner).
    row: Cell<RECT>,
    hot: Cell<Option<Part>>,
    /// A check is running (no second one is started).
    checking: Cell<bool>,
    /// Help > Check for Updates was asked while a check ran: its result is answered.
    manual_waiting: Cell<bool>,
    /// The update timer has fired once (the first tick is the one at start).
    ticked: Cell<bool>,
    /// The app is closing to start the new version (Restart now / a finished download).
    restart_after_close: Cell<bool>,
    /// The releases of the last check, newest first (for "What's new").
    releases: RefCell<Vec<Release>>,
}

impl UpdateUi {
    pub(super) fn new() -> Self {
        let (tx, rx) = channel();
        Self {
            state: RefCell::new(State::Idle),
            tx,
            rx,
            row: Cell::new(RECT::default()),
            hot: Cell::new(None),
            checking: Cell::new(false),
            manual_waiting: Cell::new(false),
            ticked: Cell::new(false),
            restart_after_close: Cell::new(false),
            releases: RefCell::new(Vec::new()),
        }
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Opens a GitHub page in the browser, on a worker thread (ShellExecute can block).
pub(super) fn open_url(url: String) {
    if !allowed_url(&url) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("sc-open-url".into())
        .spawn(move || {
            let _com = ComApartment::init_sta();
            let url = wide(&url);
            // SAFETY: NUL-terminated strings that outlive the call.
            unsafe {
                ShellExecuteW(
                    None,
                    w!("open"),
                    PCWSTR(url.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                );
            }
        });
}

impl MainWindow {
    fn current_version(&self) -> Version {
        upd::current_version()
    }

    /// Height of the banner row now (0: no banner).
    pub(super) fn banner_height(&self) -> i32 {
        let shown = self
            .updates
            .state
            .try_borrow()
            .is_ok_and(|s| banner::content(&s, self.current_version()).is_some());
        if shown {
            scale(BANNER_HEIGHT, self.dpi())
        } else {
            0
        }
    }

    pub(super) fn set_banner_row(&self, row: RECT) {
        self.updates.row.set(row);
    }

    /// Changes the state and re-lays out the window when the banner appears or goes.
    pub(super) fn set_update_state(&self, state: State) {
        let before = self.banner_height();
        *self.updates.state.borrow_mut() = state;
        if self.banner_height() != before {
            self.layout();
            // SAFETY: valid HWND.
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd()), None, false);
            }
        } else {
            self.invalidate_banner();
        }
    }

    pub(super) fn invalidate_banner(&self) {
        let row = self.updates.row.get();
        // SAFETY: valid HWND.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd()), Some(&row), false);
        }
    }

    pub(super) fn paint_banner(&self, hdc: HDC, theme: &Theme) {
        let row = self.updates.row.get();
        if row.bottom <= row.top {
            return;
        }
        if let Ok(state) = self.updates.state.try_borrow() {
            banner::paint(
                hdc,
                row,
                theme,
                &state,
                self.current_version(),
                self.updates.hot.get(),
            );
        }
    }

    fn banner_part_at(&self, pt: POINT) -> Option<Part> {
        let row = self.updates.row.get();
        if !contains(&row, pt) {
            return None;
        }
        let state = self.updates.state.try_borrow().ok()?;
        let (_, parts) = banner::content(&state, self.current_version())?;
        banner::hit(row, parts, pt, self.dpi())
    }

    /// Mouse over the banner: highlights its button. True when the point is on the banner.
    pub(super) fn banner_hover(&self, pt: POINT) -> bool {
        let part = self.banner_part_at(pt);
        if part != self.updates.hot.get() {
            self.updates.hot.set(part);
            self.invalidate_banner();
        }
        part.is_some()
    }

    pub(super) fn banner_leave(&self) {
        if self.updates.hot.replace(None).is_some() {
            self.invalidate_banner();
        }
    }

    /// A click on the banner. True when it was on the banner.
    pub(super) fn banner_click(&self, pt: POINT) -> bool {
        if !contains(&self.updates.row.get(), pt) {
            return false;
        }
        if let Some(part) = self.banner_part_at(pt) {
            self.on_banner_part(part);
        }
        true
    }

    fn banner_release(&self) -> Option<Release> {
        match &*self.updates.state.borrow() {
            State::Available(r) => Some(r.clone()),
            State::Downloading { release, .. }
            | State::Ready { release, .. }
            | State::Failed { release, .. } => Some(release.clone()),
            State::Idle => None,
        }
    }

    fn on_banner_part(&self, part: Part) {
        match part {
            Part::WhatsNew => self.show_whats_new(),
            Part::Dismiss => self.dismiss_update(),
            Part::OpenPage => {
                if let Some(r) = self.banner_release() {
                    open_url(release_page(&r.html_url));
                }
            }
            Part::Update | Part::Retry => self.start_update(),
            Part::Cancel => self.cancel_update(),
            Part::RestartNow => self.restart_for_update(),
        }
    }

    /// Update: downloads and checks the release, unless the exe's folder cannot be written.
    fn start_update(&self) {
        let Some(release) = self.banner_release() else {
            return;
        };
        let Some(exe) = exe_path() else {
            return;
        };
        // Whether the folder can be written is found by the worker (it may be a share).
        let cancel = upd::http::Cancel::default();
        self.set_update_state(State::Downloading {
            release: release.clone(),
            done: 0,
            total: None,
            cancel: cancel.clone(),
        });
        let tx = self.updates.tx.clone();
        if let Err(e) = worker::spawn_download(self.hwnd(), release.clone(), exe, cancel, tx) {
            self.set_update_state(State::Failed {
                release,
                error: format!("The download could not be started: {e}"),
            });
        }
    }

    /// Cancel: asks the worker to stop. The banner says "Cancelling" until the worker has
    /// ended (its files are gone), and only then offers Update again.
    fn cancel_update(&self) {
        if let State::Downloading { cancel, .. } = &*self.updates.state.borrow() {
            cancel.cancel();
        }
        self.invalidate_banner();
    }

    /// Restart now (or a finished download): close the app the normal way; the new exe is
    /// put in place and started once everything is saved (see `install_update_on_close`).
    fn restart_for_update(&self) {
        self.updates.restart_after_close.set(true);
        // SAFETY: valid HWND. WM_CLOSE asks about unsaved work and saves the settings.
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    /// The close was cancelled (the user kept a copy, an edit or a console): no restart;
    /// a downloaded update waits for the next exit.
    pub(super) fn update_close_cancelled(&self) {
        let restart = self.updates.restart_after_close.get();
        self.updates
            .restart_after_close
            .set(upd::keep_restart_after_refused_close(
                restart,
                self.exit_after_saves.get(),
            ));
    }

    /// From WM_CLOSE, after the settings were saved: puts a downloaded update in place and,
    /// after Restart now, starts it. False: the window must stay open (the new version did
    /// not start and the old exe is back, or the swap failed); the error was shown.
    pub(super) fn install_update_on_close(&self) -> bool {
        let restart = self.updates.restart_after_close.replace(false);
        let (release, new_exe) = match &*self.updates.state.borrow() {
            State::Ready { release, new_exe } => (release.clone(), new_exe.clone()),
            _ => return true,
        };
        let Some(exe) = exe_path() else {
            return true;
        };
        let swapped = match swap_in(&exe, &new_exe) {
            Ok(s) => s,
            // At a plain exit nobody waits for the update: it is dropped at the next start.
            Err(_) if !restart => return true,
            Err(e) => {
                self.abort_exit();
                self.fail_update(release, e.to_string());
                return false;
            }
        };
        if !restart {
            return true;
        }
        // SAFETY: valid HWND; shown again below if the new version does not come up.
        unsafe {
            let _ = ShowWindow(self.hwnd(), SW_HIDE);
        }
        match upd::start_and_confirm(&exe) {
            Ok(()) => true,
            Err(e) => {
                let e = match swapped.undo() {
                    Ok(()) => e,
                    Err(u) => format!("{e} Putting the old version back failed too: {u}"),
                };
                // SAFETY: valid HWND.
                unsafe {
                    let _ = ShowWindow(self.hwnd(), SW_SHOW);
                }
                self.abort_exit();
                self.fail_update(release, e);
                false
            }
        }
    }

    /// Windows is ending the session: a downloaded update is put in place, not started.
    pub(super) fn install_update_at_session_end(&self) {
        if let Ok(state) = self.updates.state.try_borrow()
            && let State::Ready { new_exe, .. } = &*state
            && let Some(exe) = exe_path()
        {
            let _ = swap_in(&exe, new_exe);
        }
    }

    fn fail_update(&self, release: Release, error: String) {
        self.update_message(
            w!("Rust Commander Update"),
            &format!("The update could not be installed.\n\n{error}"),
        );
        self.set_update_state(State::Failed { release, error });
    }

    /// 30 s after start: the old exe of an update just installed can go now that the
    /// process that ran it has exited.
    pub(super) fn on_update_cleanup_timer(&self) {
        // SAFETY: valid HWND; one-shot.
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_UPDATE_CLEANUP);
        }
        if let Some(exe) = exe_path() {
            let _ = std::fs::remove_file(old_path(&exe));
        }
    }

    /// × on the banner: no banner for this release (nor older ones) any more.
    fn dismiss_update(&self) {
        let effect = banner::dismiss_effect(&self.updates.state.borrow());
        match effect {
            Dismiss::Hide(version) => {
                self.settings.borrow_mut().update.dismissed = Some(version);
                let _ = self.save_settings();
                self.set_update_state(State::Idle);
            }
            Dismiss::BackToOffer(release) => self.set_update_state(State::Available(release)),
            Dismiss::Nothing => {}
        }
    }

    /// The notes of every release newer than the running one, in the viewer.
    fn show_whats_new(&self) {
        let current = self.current_version();
        let releases = self.updates.releases.borrow().clone();
        let newer = sc_core::update::newer_than(&releases, current);
        let md = notes_markdown(&newer, current);
        let path = std::env::temp_dir().join("RustCommander-whats-new.md");
        if std::fs::write(&path, md).is_err() {
            return;
        }
        let Some(wpath) = WPath::parse(&path.to_string_lossy()) else {
            return;
        };
        let theme = self.theme.borrow();
        let _ = viewer::open(self.hwnd(), &wpath, &theme, &self.dark);
    }

    /// The update timer fired: check when the setting allows and a check is due; re-arm.
    pub(super) fn on_update_timer(&self) {
        // SAFETY: valid HWND; re-armed below with the hourly period.
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_UPDATE_CHECK, RECHECK_MS, None);
        }
        let at_start = !self.updates.ticked.replace(true);
        let (on, due) = {
            let u = &self.settings.borrow().update;
            let now = now_secs();
            let due = if at_start {
                // A release found before the restart gets its banner back now.
                check_at_start(
                    u.last_check,
                    now,
                    u.found,
                    self.current_version(),
                    u.dismissed,
                )
            } else {
                check_due(u.last_check, now)
            };
            (u.check_at_startup, due)
        };
        if upd::is_release_build() && on && due {
            self.check_for_updates(false);
        }
    }

    /// Asks GitHub for the releases. `manual`: Help > Check for Updates (always answers).
    pub(super) fn check_for_updates(&self, manual: bool) {
        if manual {
            // Answered by this check or by the one already running.
            self.updates.manual_waiting.set(true);
        }
        if self.updates.checking.replace(true) {
            return;
        }
        if let Err(e) = worker::spawn_check(self.hwnd(), manual, self.updates.tx.clone()) {
            // Nothing will answer: the next check may try again.
            self.updates.checking.set(false);
            if self.updates.manual_waiting.replace(false) {
                self.update_message(
                    w!("Check for Updates"),
                    &format!("Could not check for updates.\n\n{e}"),
                );
            }
        }
    }

    /// `WM_APP_UPDATE`: handles what the workers sent.
    pub(super) fn on_update_event(&self) {
        while let Ok(event) = self.updates.rx.try_recv() {
            match event {
                Event::Checked { manual, result } => self.on_checked(manual, result),
                Event::Progress { done, total } => {
                    if let State::Downloading {
                        done: d, total: t, ..
                    } = &mut *self.updates.state.borrow_mut()
                    {
                        *d = done;
                        *t = total;
                    }
                    self.invalidate_banner();
                }
                Event::Ready(result) => self.on_downloaded(result),
            }
        }
    }

    fn on_downloaded(&self, result: std::result::Result<PathBuf, String>) {
        let (release, cancelled) = match &*self.updates.state.borrow() {
            State::Downloading {
                release, cancel, ..
            } => (release.clone(), cancel.is_cancelled()),
            _ => return,
        };
        if cancelled {
            // A download that still finished is not kept.
            if let Ok(new_exe) = result {
                let _ = std::fs::remove_file(new_exe);
            }
            self.set_update_state(State::Available(release));
            return;
        }
        match result {
            Ok(new_exe) => {
                self.set_update_state(State::Ready { release, new_exe });
                // SAFETY: no preconditions; a modal dialog of ours disables the window.
                let enabled = unsafe {
                    windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(self.hwnd())
                }
                .as_bool();
                if upd::restart_when_downloaded(enabled) {
                    self.restart_for_update();
                }
            }
            Err(error) => self.set_update_state(State::Failed { release, error }),
        }
    }

    fn on_checked(&self, manual: bool, result: std::result::Result<Vec<Release>, String>) {
        self.updates.checking.set(false);
        let manual = upd::answer_as_manual(manual, self.updates.manual_waiting.replace(false));
        let current = self.current_version();
        let releases = match result {
            Ok(r) => r,
            Err(e) => {
                if manual {
                    self.update_message(
                        w!("Check for Updates"),
                        &format!("Could not check for updates.\n\n{e}"),
                    );
                }
                return;
            }
        };
        let newest = releases.first().cloned();
        {
            let u = &mut self.settings.borrow_mut().update;
            u.last_check = Some(now_secs());
            u.found = newest.as_ref().map(|r| r.version).filter(|&v| v > current);
        }
        let _ = self.save_settings();
        *self.updates.releases.borrow_mut() = releases;
        // A download or a waiting update is not replaced by a newer offer.
        let busy = matches!(
            *self.updates.state.borrow(),
            State::Downloading { .. } | State::Ready { .. }
        );
        let dismissed = if manual {
            None
        } else {
            self.settings.borrow().update.dismissed
        };
        let offer = banner_for(newest.as_ref().map(|r| r.version), current, dismissed);
        if !busy && let (Some(_), Some(r)) = (offer, newest.clone()) {
            self.set_update_state(State::Available(r));
        }
        if manual {
            self.answer_manual_check(newest.as_ref(), current);
        }
    }

    /// The menu check's answer. Its questions are the keyboard's way to the banner's
    /// buttons: install the release, cancel the download, restart to install.
    fn answer_manual_check(&self, newest: Option<&Release>, current: Version) {
        let prompt = upd::manual_prompt(&self.updates.state.borrow(), newest, current);
        let text = upd::prompt_text(&prompt, current, upd::is_release_build());
        if !prompt.asks() {
            self.update_message(w!("Check for Updates"), &text);
            return;
        }
        if !self.update_question(&text) {
            return;
        }
        match prompt {
            Prompt::Offer(release) => {
                if !matches!(*self.updates.state.borrow(), State::Available(_)) {
                    self.set_update_state(State::Available(release));
                }
                self.start_update();
            }
            Prompt::Downloading(_) => self.cancel_update(),
            Prompt::Ready(_) => self.restart_for_update(),
            Prompt::Latest => {}
        }
    }

    fn update_message(&self, title: PCWSTR, text: &str) {
        let text = wide(text);
        // SAFETY: valid owner HWND and NUL-terminated strings. The message box runs a modal
        // loop that re-enters wndproc; no borrow is held here.
        unsafe {
            MessageBoxW(
                Some(self.hwnd()),
                PCWSTR(text.as_ptr()),
                title,
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }

    /// A yes/no question about the update; true: yes.
    fn update_question(&self, text: &str) -> bool {
        let text = wide(text);
        // SAFETY: as in `update_message`; no borrow is held across the modal loop.
        let answer = unsafe {
            MessageBoxW(
                Some(self.hwnd()),
                PCWSTR(text.as_ptr()),
                w!("Check for Updates"),
                MB_YESNO | MB_ICONQUESTION,
            )
        };
        answer == IDYES
    }
}
