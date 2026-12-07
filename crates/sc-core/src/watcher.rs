//! Directory change watcher: tells the UI "something in this folder changed", debounced.
//!
//! Uses FindFirstChangeNotificationW rather than ReadDirectoryChangesW: the panel re-lists
//! the folder anyway, so per-file details are not needed, and this API is simpler and
//! cannot overflow a buffer. The handle is opened on the worker thread, so a slow or dead
//! network share never blocks the UI.

use crate::path::WPath;
use std::sync::Arc;
use std::time::Duration;

/// Quiet period: changes are reported once no new change arrived for this long...
pub const DEBOUNCE: Duration = Duration::from_millis(150);
/// ...or at the latest after this long during a continuous stream of changes.
pub const MAX_DELAY: Duration = Duration::from_millis(1000);

/// Stops the watcher thread when dropped.
pub struct Watcher {
    path: WPath,
    #[cfg(windows)]
    stop: Arc<imp::Event>,
    #[cfg(not(windows))]
    _stop: Arc<()>,
}

impl Watcher {
    pub fn path(&self) -> &WPath {
        &self.path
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
    let thread_stop = stop.clone();
    let thread_path = path.clone();
    std::thread::Builder::new()
        .name("sc-watcher".into())
        .spawn(move || imp::run(&thread_path, &thread_stop, &notify))
        .ok()?;
    Some(Watcher { path, stop })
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

#[cfg(windows)]
mod imp {
    use super::{DEBOUNCE, MAX_DELAY};
    use crate::path::WPath;
    use std::time::Instant;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::Storage::FileSystem::{
        FILE_NOTIFY_CHANGE, FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME,
        FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
        FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects,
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
    }

    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: we own the handle and close it once.
            unsafe {
                let _ = CloseHandle(self.0);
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

    pub fn run(path: &WPath, stop: &Event, notify: &dyn Fn()) {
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
    use std::sync::atomic::{AtomicUsize, Ordering};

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
        std::thread::sleep(DEBOUNCE * 4 + MAX_DELAY);
        let n = hits.load(Ordering::SeqCst);
        assert!((1..=3).contains(&n), "expected 1-3 notifications, got {n}");
        drop(w);
        std::thread::sleep(Duration::from_millis(100));
        let before = hits.load(Ordering::SeqCst);
        std::fs::write(dir.join("after"), b"x").unwrap();
        std::thread::sleep(DEBOUNCE * 3);
        assert_eq!(hits.load(Ordering::SeqCst), before, "no events after drop");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
