//! The update banner in the main window, the checks for new releases and the Help menu's
//! "Check for Updates...". The network and the decisions are in `crate::update` and
//! `sc_core::update`; this is where they meet the window.

use super::*;
use crate::update as upd;
use crate::update::banner::{self, BANNER_HEIGHT, Part};
use crate::update::worker::{self, Event};
use sc_core::update::{
    Release, Version, allowed_url, banner_for, check_at_start, notes_markdown, release_page,
    remove_old_exe,
};

/// Fires once, a few seconds after start: a check is made then if one is due. After that
/// only Help > Check for Updates looks for releases.
pub(super) const TIMER_UPDATE_CHECK: usize = 0x5C04;
pub(super) const FIRST_CHECK_MS: u32 = 5_000;
/// When the old exe is tried once more. The version that updated itself to this one waits
/// until this window is up before it exits, so the try at start finds its exe in use.
const OLD_EXE_RETRY: std::time::Duration = std::time::Duration::from_secs(30);

/// At start, before the window: deletes the `<stem>.old.exe` that the self-update of an
/// earlier version left next to the exe. This version never replaces its exe; it only
/// cleans up after those that did. What stays is tried again at the next start.
pub(super) fn remove_old_exe_at_start() {
    // On a thread: the exe's folder may be slow, and the second try waits.
    let _ = std::thread::Builder::new()
        .name("sc-update-cleanup".into())
        .spawn(|| {
            let Ok(exe) = std::env::current_exe() else {
                return;
            };
            if !remove_old_exe(&exe) {
                std::thread::sleep(OLD_EXE_RETRY);
                remove_old_exe(&exe);
            }
        });
}

/// The update's state in the window.
pub(super) struct UpdateUi {
    available: Cell<Option<Version>>,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    /// The banner row (empty while there is no banner).
    row: Cell<RECT>,
    hot: Cell<Option<Part>>,
    /// A check is running (no second one is started).
    checking: Cell<bool>,
    /// Help > Check for Updates was asked while a check ran: its result is answered.
    manual_waiting: Cell<bool>,
    /// The releases of the last check, newest first (for "What's new").
    releases: RefCell<Vec<Release>>,
}

impl UpdateUi {
    pub(super) fn new() -> Self {
        let (tx, rx) = channel();
        Self {
            available: Cell::new(None),
            tx,
            rx,
            row: Cell::new(RECT::default()),
            hot: Cell::new(None),
            checking: Cell::new(false),
            manual_waiting: Cell::new(false),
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
        if self.updates.available.get().is_some() {
            scale(BANNER_HEIGHT, self.dpi())
        } else {
            0
        }
    }

    pub(super) fn set_banner_row(&self, row: RECT) {
        self.updates.row.set(row);
    }

    /// Changes the state and re-lays out the window when the banner appears or goes.
    pub(super) fn set_update_state(&self, state: Option<Version>) {
        let before = self.banner_height();
        self.updates.available.set(state);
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

        banner::paint(
            hdc,
            row,
            theme,
            self.updates.available.get(),
            self.current_version(),
            self.updates.hot.get(),
        );
    }

    fn banner_part_at(&self, pt: POINT) -> Option<Part> {
        let row = self.updates.row.get();
        if !contains(&row, pt) {
            return None;
        }

        let (_, parts) = banner::content(self.updates.available.get(), self.current_version())?;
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

    fn on_banner_part(&self, part: Part) {
        match part {
            Part::WhatsNew => self.show_whats_new(),
            Part::Dismiss => self.dismiss_update(),
            Part::OpenPage => {
                if let Some(r) = self.updates.available.get() {
                    open_url(release_page(r));
                }
            }
        }
    }

    fn dismiss_update(&self) {
        let version = self.updates.available.get();
        if let Some(r) = version {
            self.settings.borrow_mut().update.dismissed = Some(r);
            self.save_settings_soon();
            self.set_update_state(None);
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

    /// The update timer fired (once, at start): check when the setting allows and a check
    /// is due.
    pub(super) fn on_update_timer(&self) {
        // SAFETY: valid HWND; one-shot: the app does not look again while it runs.
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_UPDATE_CHECK);
        }
        let (on, due) = {
            let u = &self.settings.borrow().update;
            // A release found before the restart gets its banner back now.
            let due = check_at_start(
                u.last_check,
                now_secs(),
                u.found,
                self.current_version(),
                u.dismissed,
            );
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
            }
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
        let newest = releases.first().map(|r| r.version);
        {
            let u = &mut self.settings.borrow_mut().update;
            u.last_check = Some(now_secs());
            u.found = newest.filter(|&v| v > current);
        }
        self.save_settings_soon();
        *self.updates.releases.borrow_mut() = releases;
        let dismissed = if manual {
            None
        } else {
            self.settings.borrow().update.dismissed
        };
        let offer = banner_for(newest, current, dismissed);
        self.set_update_state(offer);
        if manual {
            let text = upd::prompt_text(offer, current, upd::is_release_build());
            if let Some(v) = offer {
                if self.update_question(&text) {
                    open_url(release_page(v));
                }
            } else {
                self.update_message(w!("Check for Updates"), &text);
            }
        }
    }

    fn update_message(&self, title: PCWSTR, text: &str) {
        let text = wide(text);
        // SAFETY: valid owner HWND and NUL-terminated strings. The message box runs a modal
        // loop that re-enters wndproc; no borrow is held here.
        unsafe {
            crate::util::message_box(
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
            crate::util::message_box(
                Some(self.hwnd()),
                PCWSTR(text.as_ptr()),
                w!("Check for Updates"),
                MB_YESNO | MB_ICONQUESTION,
            )
        };
        answer == IDYES
    }
}
