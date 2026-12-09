//! What happens when the app itself has a bug: a panic on the UI thread.
//!
//! A panic that unwinds out of a window procedure (an `extern "system"` function) ends the
//! process at once, copies running included, and a GUI program has no console to say why.
//! So every window procedure runs its body through `guard`: a panic is caught at that
//! border, written to a log file by the panic hook (`install`), and the main window is
//! told; it then says what happened, stops the running copies (which remove their
//! unfinished files) and closes. Panics on worker threads are handled where they run (the
//! copy jobs turn them into a failed job); the hook only logs them.

use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

/// Posted to the main window after a panic was caught on the UI thread.
pub const WM_APP_PANICKED: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 90;

static LOG: OnceLock<PathBuf> = OnceLock::new();
static MAIN_WINDOW: AtomicIsize = AtomicIsize::new(0);
static TOLD: AtomicBool = AtomicBool::new(false);

/// Installs the panic hook, which appends a report to `log` (next to the settings, or in
/// the temp folder) for a panic on any thread.
pub fn install(log: PathBuf) {
    let _ = LOG.set(log);
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(no message)".to_string());
        let location = info.location().map(|l| l.to_string());
        let mut text = report_text(
            thread.name().unwrap_or("(unnamed)"),
            &message,
            location.as_deref(),
        );
        text.push_str(&format!("{}\n", std::backtrace::Backtrace::force_capture()));
        if let Some(log) = LOG.get() {
            append_report(log, &text);
        }
    }));
}

/// The main window, told after a panic on the UI thread.
pub fn set_main_window(hwnd: windows::Win32::Foundation::HWND) {
    MAIN_WINDOW.store(hwnd.0 as isize, Ordering::Relaxed);
}

/// Where reports go, for the message to the user.
pub fn log_path() -> Option<&'static PathBuf> {
    LOG.get()
}

/// Whether a panic was caught on the UI thread.
pub fn panicked() -> bool {
    TOLD.load(Ordering::Relaxed)
}

/// Runs `f` (the body of a window procedure); a panic in it gives `fallback` instead of
/// unwinding into Windows, and the main window is told once (`WM_APP_PANICKED`).
pub fn guard<R>(fallback: R, f: impl FnOnce() -> R) -> R {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(_) => {
            if !TOLD.swap(true, Ordering::Relaxed) {
                let hwnd = MAIN_WINDOW.load(Ordering::Relaxed);
                if hwnd != 0 {
                    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
                    use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
                    // SAFETY: posting to a window handle has no memory preconditions; a
                    // handle that is gone only makes the call fail.
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(hwnd as _)),
                            WM_APP_PANICKED,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            }
            fallback
        }
    }
}

/// One report: when, which thread, what and where.
fn report_text(thread: &str, message: &str, location: Option<&str>) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!(
        "---- Rust Commander {} panicked (unix time {secs})\nthread: {thread}\nmessage: {message}\nat: {}\n",
        env!("CARGO_PKG_VERSION"),
        location.unwrap_or("(unknown)")
    )
}

/// Appends `text` to the log; a log that cannot be written is left alone.
fn append_report(log: &std::path::Path, text: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
    {
        let _ = f.write_all(text.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_says_where_and_what() {
        let text = report_text("sc-ui", "index out of bounds", Some("src\\window.rs:12:5"));
        assert!(text.contains("sc-ui"), "{text}");
        assert!(text.contains("index out of bounds"), "{text}");
        assert!(text.contains("src\\window.rs:12:5"), "{text}");
    }

    #[test]
    fn a_guarded_panic_gives_the_fallback() {
        assert_eq!(guard(7, || 1), 1);
        assert_eq!(guard(7, || -> i32 { panic!("test: a bug") }), 7);
        assert!(panicked(), "noted for the main window");
    }

    #[test]
    fn reports_are_appended_to_the_log() {
        let path = std::env::temp_dir().join(format!("sc-crash-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        append_report(&path, "first\n");
        append_report(&path, "second\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\nsecond\n");
        let _ = std::fs::remove_file(&path);
    }
}
