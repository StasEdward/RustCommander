//! Directory change watcher: tells the UI "something in this folder changed", debounced.
//!
//! Uses FindFirstChangeNotificationW rather than ReadDirectoryChangesW: the panel re-lists
//! the folder anyway, so per-file details are not needed, and this API is simpler and
//! cannot overflow a buffer. The handle is opened on the worker thread, so a slow or dead
//! network share never blocks the UI.
//!
//! On volumes the user can unplug or eject the folder is polled instead (listed every
//! [`POLL_INTERVAL`]): a change notification holds a handle to the folder, which makes
//! "Safely remove" report the device as busy.

use crate::path::WPath;
use std::sync::Arc;
use std::time::Duration;

/// Quiet period: changes are reported once no new change arrived for this long...
pub const DEBOUNCE: Duration = Duration::from_millis(150);
/// ...or at the latest after this long during a continuous stream of changes.
pub const MAX_DELAY: Duration = Duration::from_millis(1000);

/// How closely a folder is watched. Only a polled folder (see [`POLL_INTERVAL`]) is
/// watched less closely: a change notification costs nothing while nothing changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// On screen, in the program the user works in.
    Live,
    /// On screen, but another program is in front: polled [`BACKGROUND_SLOWER`] times
    /// less often.
    Background,
    /// Not on screen (a tab behind another one): not polled at all. A change made
    /// meanwhile is reported as soon as the pace is another.
    Parked,
}

/// Stops the watcher thread when dropped.
pub struct Watcher {
    path: WPath,
    #[cfg(windows)]
    stop: Arc<imp::Event>,
    #[cfg(windows)]
    pacing: Arc<imp::Pacing>,
    #[cfg(not(windows))]
    _stop: Arc<()>,
}

impl Watcher {
    pub fn path(&self) -> &WPath {
        &self.path
    }

    /// Says how closely the folder needs watching from now on. Coming back from a slower
    /// pace looks at the folder at once.
    pub fn set_pace(&self, pace: Pace) {
        #[cfg(windows)]
        self.pacing.set(pace);
        #[cfg(not(windows))]
        let _ = pace;
    }
}

#[cfg(windows)]
impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.set();
    }
}

/// Starts watching `path` (not recursive). `notify` is called on the worker thread after
/// each debounced burst of changes, and once more if the folder itself disappears.
#[cfg(windows)]
pub fn watch<F>(path: WPath, notify: F) -> Option<Watcher>
where
    F: Fn() + Send + 'static,
{
    let stop = Arc::new(imp::Event::new()?);
    let pacing = Arc::new(imp::Pacing::new()?);
    let (thread_stop, thread_pacing) = (stop.clone(), pacing.clone());
    let thread_path = path.clone();
    std::thread::Builder::new()
        .name("sc-watcher".into())
        .spawn(move || imp::run(&thread_path, &thread_stop, &thread_pacing, &notify))
        .ok()?;
    Some(Watcher { path, stop, pacing })
}

#[cfg(not(windows))]
pub fn watch<F>(path: WPath, _notify: F) -> Option<Watcher>
where
    F: Fn() + Send + 'static,
{
    Some(Watcher {
        path,
        _stop: Arc::new(()),
    })
}

/// How often a folder on a removable volume is listed again to look for changes.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// How many times less often while the program is in the background ([`Pace::Background`]).
pub const BACKGROUND_SLOWER: u32 = 5;

/// True if the folder should be watched by polling: its volume can be unplugged or
/// ejected (USB sticks, card readers, optical drives, external disks, hot-swap bays,
/// mounted VHD and ISO files). A change notification keeps a handle to the folder open,
/// and "Safely remove" then says the device is in use. Closing it when Windows asks to
/// remove the device would need `RegisterDeviceNotification` on a window, which is
/// window-level, so here no handle is held at all on such volumes. Internal disks and
/// network shares keep the change notification.
#[cfg(windows)]
fn should_poll(facts: &crate::storage::VolumeFacts) -> bool {
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_CDROM: u32 = 5;
    /// `STORAGE_BUS_TYPE` of disks outside the machine, which report "fixed": 1394, USB,
    /// SD, MMC, and file-backed virtual disks (mounted VHD files).
    const DETACHABLE_BUSES: [i32; 5] = [4, 7, 12, 13, 15];
    !facts.remote
        && (facts.drive_type == DRIVE_REMOVABLE
            || facts.drive_type == DRIVE_CDROM
            || facts.removable_media
            || facts.bus.is_some_and(|b| DETACHABLE_BUSES.contains(&b)))
}

#[cfg(windows)]
mod imp {
    use super::{BACKGROUND_SLOWER, DEBOUNCE, MAX_DELAY, Pace};
    use crate::entry::Entry;
    use crate::listing::enumerate;
    use crate::path::WPath;
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::Storage::FileSystem::{
        FILE_NOTIFY_CHANGE, FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME,
        FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
        FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects,
    };
    use windows::core::PCWSTR;

    /// Manual-reset event, closed when the last owner drops it.
    pub struct Event(HANDLE);

    // SAFETY: event handles may be used from any thread.
    unsafe impl Send for Event {}
    // SAFETY: SetEvent and waits are thread-safe kernel operations.
    unsafe impl Sync for Event {}

    impl Event {
        pub fn new() -> Option<Self> {
            // SAFETY: unnamed manual-reset event, initially not signaled.
            unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
                .ok()
                .map(Event)
        }

        pub fn set(&self) {
            // SAFETY: the handle is valid until drop.
            unsafe {
                let _ = SetEvent(self.0);
            }
        }

        fn reset(&self) {
            // SAFETY: the handle is valid until drop.
            unsafe {
                let _ = ResetEvent(self.0);
            }
        }
    }

    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: we own the handle and close it once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    /// The pace a watcher is asked to keep, and the event that tells its thread of a new one.
    pub struct Pacing {
        pace: AtomicU8,
        changed: Event,
    }

    impl Pacing {
        pub fn new() -> Option<Self> {
            Some(Pacing {
                pace: AtomicU8::new(Pace::Live as u8),
                changed: Event::new()?,
            })
        }

        pub fn set(&self, pace: Pace) {
            if self.pace.swap(pace as u8, Ordering::SeqCst) != pace as u8 {
                self.changed.set();
            }
        }

        fn get(&self) -> Pace {
            match self.pace.load(Ordering::SeqCst) {
                p if p == Pace::Parked as u8 => Pace::Parked,
                p if p == Pace::Background as u8 => Pace::Background,
                _ => Pace::Live,
            }
        }
    }

    enum Wake {
        Stop,
        Change,
        Timeout,
        Error,
    }

    fn wait(stop: &Event, change: HANDLE, ms: u32) -> Wake {
        // SAFETY: both handles are valid for the duration of the wait.
        let r = unsafe { WaitForMultipleObjects(&[stop.0, change], false, ms) };
        if r == WAIT_OBJECT_0 {
            Wake::Stop
        } else if r.0 == WAIT_OBJECT_0.0 + 1 {
            Wake::Change
        } else if r == WAIT_TIMEOUT {
            Wake::Timeout
        } else {
            Wake::Error
        }
    }

    /// Watches by listing the folder every `interval` and comparing a fingerprint of its
    /// entries (names, sizes, times, attributes). A handle is open only while listing.
    /// The interval follows `pacing`: longer in the background, and no listing at all
    /// while parked. A new pace is taken up at once, with a look at the folder unless it
    /// is parked now, so what changed while nobody looked is reported when someone does.
    pub fn poll(
        path: &WPath,
        stop: &Event,
        pacing: &Pacing,
        notify: &dyn Fn(),
        interval: Duration,
    ) {
        let Some(last) = fingerprint(path) else {
            return; // not listable: no live updates, as when a notification fails
        };
        poll_from(path, last, stop, pacing, notify, interval);
    }

    /// `poll` from a fingerprint `last` already taken: changes are what differs from it.
    pub fn poll_from(
        path: &WPath,
        mut last: u64,
        stop: &Event,
        pacing: &Pacing,
        notify: &dyn Fn(),
        interval: Duration,
    ) {
        loop {
            let ms = match pacing.get() {
                Pace::Live => u32::try_from(interval.as_millis()).unwrap_or(INFINITE - 1),
                Pace::Background => u32::try_from(interval.as_millis())
                    .unwrap_or(INFINITE - 1)
                    .saturating_mul(BACKGROUND_SLOWER)
                    .min(INFINITE - 1),
                Pace::Parked => INFINITE,
            };
            match wait(stop, pacing.changed.0, ms) {
                Wake::Stop | Wake::Error => break,
                Wake::Change => {
                    pacing.changed.reset();
                    if pacing.get() == Pace::Parked {
                        continue;
                    }
                }
                Wake::Timeout => {}
            }
            match fingerprint(path) {
                None => {
                    notify(); // the folder is probably gone: let the UI find out
                    break;
                }
                Some(now) if now != last => {
                    last = now;
                    notify();
                }
                Some(_) => {}
            }
        }
    }

    /// A hash of what a listing shows, independent of the order of the entries.
    pub fn fingerprint(path: &WPath) -> Option<u64> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut sum = 0u64;
        let mut count = 0u64;
        enumerate(path, &mut |e: Entry| {
            // DefaultHasher::new() uses fixed keys: equal entries hash the same each time.
            let mut h = DefaultHasher::new();
            (&e.name, e.size, e.mtime, e.attrs).hash(&mut h);
            sum = sum.wrapping_add(h.finish());
            count += 1;
            true
        })
        .ok()?;
        Some(sum ^ count.rotate_left(32))
    }

    pub fn run(path: &WPath, stop: &Event, pacing: &Pacing, notify: &dyn Fn()) {
        // Asked here, on the worker thread: the volume query may be slow.
        if super::should_poll(&crate::storage::volume_facts(path)) {
            return poll(path, stop, pacing, notify, super::POLL_INTERVAL);
        }
        let filter: FILE_NOTIFY_CHANGE = FILE_NOTIFY_CHANGE(
            FILE_NOTIFY_CHANGE_FILE_NAME.0
                | FILE_NOTIFY_CHANGE_DIR_NAME.0
                | FILE_NOTIFY_CHANGE_SIZE.0
                | FILE_NOTIFY_CHANGE_LAST_WRITE.0
                | FILE_NOTIFY_CHANGE_ATTRIBUTES.0,
        );
        let ext = path.to_extended();
        // SAFETY: ext is NUL-terminated and outlives the call.
        let Ok(change) =
            (unsafe { FindFirstChangeNotificationW(PCWSTR(ext.as_ptr()), false, filter) })
        else {
            return; // not watchable (e.g. some network file systems): no live updates
        };
        let rearm = || {
            // SAFETY: change is a valid notification handle until closed below.
            unsafe { FindNextChangeNotification(change) }.is_ok()
        };
        let mut need_rearm = false;
        'outer: loop {
            if need_rearm && !rearm() {
                notify(); // the folder is probably gone: let the UI find out
                break;
            }
            match wait(stop, change, INFINITE) {
                Wake::Change => {}
                _ => break,
            }
            // Coalesce a burst of changes into one notification.
            let start = Instant::now();
            need_rearm = false;
            loop {
                if !rearm() {
                    notify();
                    break 'outer;
                }
                match wait(stop, change, DEBOUNCE.as_millis() as u32) {
                    Wake::Stop | Wake::Error => break 'outer,
                    Wake::Timeout => break,
                    Wake::Change if start.elapsed() >= MAX_DELAY => {
                        need_rearm = true;
                        break;
                    }
                    Wake::Change => {}
                }
            }
            notify();
        }
        // SAFETY: handle came from FindFirstChangeNotificationW and is closed once.
        unsafe {
            let _ = FindCloseChangeNotification(change);
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::storage::VolumeFacts;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// How long a test waits for something that must happen: long enough for a loaded CI
    /// machine, and only spent in full when the test is failing anyway.
    const DEADLINE: Duration = Duration::from_secs(5);

    /// Waits until `hits` reaches `want` (or DEADLINE passes) and returns what it is then.
    fn wait_for(hits: &AtomicUsize, want: usize) -> usize {
        let start = std::time::Instant::now();
        loop {
            let n = hits.load(Ordering::SeqCst);
            if n >= want || start.elapsed() >= DEADLINE {
                return n;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn reports_changes_and_stops() {
        let dir = std::env::temp_dir().join(format!("sc-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let w = watch(WPath::parse(&dir.to_string_lossy()).unwrap(), move || {
            h.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        // A burst of 50 changes should be coalesced into very few notifications.
        for i in 0..50 {
            std::fs::write(dir.join(format!("f{i}")), b"x").unwrap();
        }
        // Long enough for every notification of the burst; on a slow machine the first
        // may take longer still.
        std::thread::sleep(DEBOUNCE * 4 + MAX_DELAY);
        let n = wait_for(&hits, 1);
        assert!((1..=3).contains(&n), "expected 1-3 notifications, got {n}");
        drop(w);
        std::thread::sleep(Duration::from_millis(100));
        let before = hits.load(Ordering::SeqCst);
        std::fs::write(dir.join("after"), b"x").unwrap();
        std::thread::sleep(DEBOUNCE * 3);
        assert_eq!(hits.load(Ordering::SeqCst), before, "no events after drop");
        let _ = std::fs::remove_dir_all(&dir);
    }

    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;
    const DRIVE_CDROM: u32 = 5;

    fn facts(drive_type: u32, bus: Option<i32>, removable_media: bool) -> VolumeFacts {
        VolumeFacts {
            remote: drive_type == DRIVE_REMOTE,
            drive_type,
            bus,
            removable_media,
        }
    }

    #[test]
    fn polls_instead_of_holding_a_handle_on_volumes_the_user_can_remove() {
        const SATA: i32 = 11;
        const NVME: i32 = 17;
        const USB: i32 = 7;
        const SD: i32 = 12;
        const VIRTUAL_FILE: i32 = 15;
        // Internal disks keep the change notification.
        assert!(!should_poll(&facts(DRIVE_FIXED, Some(SATA), false)));
        assert!(!should_poll(&facts(DRIVE_FIXED, Some(NVME), false)));
        assert!(!should_poll(&facts(DRIVE_FIXED, None, false)));
        // So do network shares: a handle there does not stop a local device going away.
        assert!(!should_poll(&facts(DRIVE_REMOTE, None, false)));
        // USB sticks, card readers, optical drives, external disks (which say "fixed"),
        // hot-swap bays and mounted VHD files can be ejected: no handle stays open.
        assert!(should_poll(&facts(DRIVE_REMOVABLE, Some(USB), true)));
        assert!(should_poll(&facts(DRIVE_REMOVABLE, None, false)));
        assert!(should_poll(&facts(DRIVE_CDROM, None, true)));
        assert!(should_poll(&facts(DRIVE_FIXED, Some(USB), false)));
        assert!(should_poll(&facts(DRIVE_FIXED, Some(SD), false)));
        assert!(should_poll(&facts(DRIVE_FIXED, Some(SATA), true)));
        assert!(should_poll(&facts(DRIVE_FIXED, Some(VIRTUAL_FILE), false)));
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sc-watch-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Runs the polling watcher on `dir` in a thread; returns (hits, stop, thread).
    fn start_polling(
        dir: &std::path::Path,
    ) -> (
        Arc<AtomicUsize>,
        Arc<imp::Event>,
        std::thread::JoinHandle<()>,
    ) {
        let (hits, stop, _, thread) = start_paced(dir, Duration::from_millis(50));
        (hits, stop, thread)
    }

    /// `start_polling` looking every `interval`, with the pace to set. The folder's first
    /// fingerprint is taken here, before the thread starts: what the test changes afterwards
    /// is a change, however late the thread gets going.
    fn start_paced(
        dir: &std::path::Path,
        interval: Duration,
    ) -> (
        Arc<AtomicUsize>,
        Arc<imp::Event>,
        Arc<imp::Pacing>,
        std::thread::JoinHandle<()>,
    ) {
        let hits = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(imp::Event::new().unwrap());
        let pacing = Arc::new(imp::Pacing::new().unwrap());
        let path = WPath::parse(&dir.to_string_lossy()).unwrap();
        let first = imp::fingerprint(&path).unwrap();
        let (h, s, p) = (hits.clone(), stop.clone(), pacing.clone());
        let thread = std::thread::spawn(move || {
            imp::poll_from(
                &path,
                first,
                &s,
                &p,
                &|| {
                    h.fetch_add(1, Ordering::SeqCst);
                },
                interval,
            )
        });
        (hits, stop, pacing, thread)
    }

    /// Stops the watcher's thread and checks that it ends at once: woken by the stop, not
    /// at its next look (never, when parked). The bound leaves room for a slow machine.
    fn stop_at_once(stop: &imp::Event, thread: std::thread::JoinHandle<()>) {
        let t = std::time::Instant::now();
        stop.set();
        thread.join().unwrap();
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    }

    #[test]
    fn a_parked_folder_is_not_polled_and_catches_up_when_shown() {
        let dir = temp_dir("poll-parked");
        std::fs::write(dir.join("a"), b"x").unwrap();
        // In the background a look comes five intervals apart: 2 s, so "at once" below can
        // be told from "at the next look" with room to spare.
        let interval = Duration::from_millis(400);
        let (hits, stop, pacing, thread) = start_paced(&dir, interval);
        std::thread::sleep(Duration::from_millis(150));
        pacing.set(Pace::Parked);
        // A look already under way when the pace changed may still finish.
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(dir.join("b"), b"x").unwrap();
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "nobody looks while it is parked"
        );
        // Shown again: looked at at once, not at the next look in the background.
        let shown = std::time::Instant::now();
        pacing.set(Pace::Background);
        assert_eq!(wait_for(&hits, 1), 1, "what changed meanwhile");
        let background = interval * BACKGROUND_SLOWER;
        assert!(
            shown.elapsed() < background / 2,
            "looked at after {:?}, not at once",
            shown.elapsed()
        );
        // In the background it is still polled, five intervals apart.
        std::fs::write(dir.join("c"), b"x").unwrap();
        assert_eq!(wait_for(&hits, 2), 2, "slower, not never");
        // A parked watcher stops at once too.
        pacing.set(Pace::Parked);
        std::thread::sleep(Duration::from_millis(50));
        stop_at_once(&stop, thread);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn polling_reports_changes_and_stops_at_once() {
        let dir = temp_dir("poll");
        std::fs::write(dir.join("a"), b"x").unwrap();
        let (hits, stop, thread) = start_polling(&dir);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(hits.load(Ordering::SeqCst), 0, "nothing changed yet");
        std::fs::write(dir.join("b"), b"x").unwrap();
        assert_eq!(wait_for(&hits, 1), 1, "a new file");
        std::fs::write(dir.join("a"), b"longer").unwrap();
        assert_eq!(wait_for(&hits, 2), 2, "a file changed size");
        // Nothing more without a change.
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(hits.load(Ordering::SeqCst), 2, "no change, no report");
        stop_at_once(&stop, thread);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn polling_reports_a_vanished_folder_once_and_ends() {
        let dir = temp_dir("poll-gone");
        let (hits, _stop, thread) = start_polling(&dir);
        std::thread::sleep(Duration::from_millis(100));
        std::fs::remove_dir_all(&dir).unwrap();
        thread.join().unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }
}
