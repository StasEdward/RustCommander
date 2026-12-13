//! The update banner in the main window, the checks for new releases and the Help menu's
//! "Check for Updates...". The network and the decisions are in `crate::update` and
//! `sc_core::update`; this is where they meet the window.

use super::*;
use crate::update::banner::{self, BANNER_HEIGHT, Part};
use crate::update::worker::{self, Event};
use crate::update::{self as upd, State};
use sc_core::update::{Release, Version, allowed_url, banner_for, check_due, notes_markdown};

/// Fires a few seconds after start, then hourly; each time a check is made if one is due.
pub(super) const TIMER_UPDATE_CHECK: usize = 0x5C04;
pub(super) const FIRST_CHECK_MS: u32 = 5_000;
const RECHECK_MS: u32 = 60 * 60 * 1000;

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
            Part::OpenPage | Part::Update => {
                if let Some(r) = self.banner_release() {
                    open_url(r.html_url);
                }
            }
            Part::Cancel | Part::RestartNow => {}
        }
    }

    /// × on the banner: no banner for this release (nor older ones) any more.
    fn dismiss_update(&self) {
        let Some(r) = self.banner_release() else {
            return;
        };
        self.settings.borrow_mut().update.dismissed = Some(r.version);
        let _ = self.save_settings();
        self.set_update_state(State::Idle);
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
        let (on, last) = {
            let s = self.settings.borrow();
            (s.update.check_at_startup, s.update.last_check)
        };
        if upd::is_release_build() && on && check_due(last, now_secs()) {
            self.check_for_updates(false);
        }
    }

    /// Asks GitHub for the releases. `manual`: Help > Check for Updates (always answers).
    pub(super) fn check_for_updates(&self, manual: bool) {
        if self.updates.checking.replace(true) {
            return;
        }
        worker::spawn_check(self.hwnd(), manual, self.updates.tx.clone());
    }

    /// `WM_APP_UPDATE`: handles what the workers sent.
    pub(super) fn on_update_event(&self) {
        while let Ok(event) = self.updates.rx.try_recv() {
            match event {
                Event::Checked { manual, result } => self.on_checked(manual, result),
                Event::Progress { .. } | Event::Ready(_) => {}
            }
        }
    }

    fn on_checked(&self, manual: bool, result: std::result::Result<Vec<Release>, String>) {
        self.updates.checking.set(false);
        let current = self.current_version();
        let releases = match result {
            Ok(r) => r,
            Err(e) => {
                if manual {
                    self.update_message(&format!("Could not check for updates.\n\n{e}"));
                }
                return;
            }
        };
        self.settings.borrow_mut().update.last_check = Some(now_secs());
        let _ = self.save_settings();
        let newest = releases.first().cloned();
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
            let dev = if upd::is_release_build() {
                String::new()
            } else {
                format!("This is a development build ({}).\n\n", current.tag())
            };
            match newest {
                Some(r) if r.version > current => self.update_message(&format!(
                    "{dev}Rust Commander {} is available.",
                    r.version.tag()
                )),
                _ => self.update_message(&format!(
                    "{dev}You have the latest version ({}).",
                    current.tag()
                )),
            }
        }
    }

    fn update_message(&self, text: &str) {
        let text = wide(text);
        // SAFETY: valid owner HWND and NUL-terminated strings. The message box runs a modal
        // loop that re-enters wndproc; no borrow is held here.
        unsafe {
            MessageBoxW(
                Some(self.hwnd()),
                PCWSTR(text.as_ptr()),
                w!("Check for Updates"),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }
}
