//! Asynchronous directory listing on worker threads.
//!
//! Each request carries a generation id. The worker stops as soon as the panel's current
//! generation moves on (the user navigated elsewhere), and the UI drops any event whose
//! generation is stale, so old results can never show up in a new folder.

use crate::entry::Entry;
use crate::path::WPath;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub enum ListEvent {
    /// More entries for `generation`.
    Batch {
        tag: usize,
        generation: u64,
        entries: Vec<Entry>,
    },
    /// Listing finished successfully (possibly with zero entries).
    Done { tag: usize, generation: u64 },
    /// Listing failed before or during enumeration. `hresult` is an HRESULT.
    Failed {
        tag: usize,
        generation: u64,
        hresult: i32,
    },
}

impl ListEvent {
    pub fn tag(&self) -> usize {
        match self {
            ListEvent::Batch { tag, .. }
            | ListEvent::Done { tag, .. }
            | ListEvent::Failed { tag, .. } => *tag,
        }
    }

    pub fn generation(&self) -> u64 {
        match self {
            ListEvent::Batch { generation, .. }
            | ListEvent::Done { generation, .. }
            | ListEvent::Failed { generation, .. } => *generation,
        }
    }
}

/// Batching policy: the first batch goes out quickly so the first screen appears fast,
/// later ones are spaced out so the UI re-sorts only a few times per second.
pub const FIRST_BATCH_MAX: usize = 1000;
pub const FIRST_BATCH_DELAY: Duration = Duration::from_millis(30);
pub const NEXT_BATCH_DELAY: Duration = Duration::from_millis(250);

pub struct ListRequest {
    pub tag: usize,
    pub generation: u64,
    pub path: WPath,
    /// The panel's current generation; the worker quits when it no longer matches.
    pub current: Arc<AtomicU64>,
}

/// Spawns a worker thread that lists `req.path` and sends events to `tx`.
/// `wake` is called after each send (the UI uses it to post a window message).
pub fn spawn_listing<W>(req: ListRequest, tx: Sender<ListEvent>, wake: W)
where
    W: Fn() + Send + 'static,
{
    let spawned = std::thread::Builder::new()
        .name("sc-listing".into())
        .spawn(move || run_listing(req, &tx, &wake));
    if let Err(e) = spawned {
        // Thread creation failed (resource exhaustion): nothing to report it through
        // except the caller's channel, which moved into the closure. Log for debugging.
        eprintln!("failed to spawn listing thread: {e}");
    }
}

fn run_listing(req: ListRequest, tx: &Sender<ListEvent>, wake: &dyn Fn()) {
    let ListRequest {
        tag,
        generation,
        path,
        current,
    } = req;
    let stale = || current.load(Ordering::Acquire) != generation;
    let send = |ev: ListEvent| {
        if tx.send(ev).is_ok() {
            wake();
        }
    };

    let mut batch: Vec<Entry> = Vec::new();
    let mut first = true;
    let mut last_send = Instant::now();
    let result = enumerate(&path, &mut |entry| {
        batch.push(entry);
        let elapsed = last_send.elapsed();
        let due = if first {
            batch.len() >= FIRST_BATCH_MAX || elapsed >= FIRST_BATCH_DELAY
        } else {
            elapsed >= NEXT_BATCH_DELAY
        };
        if due {
            if stale() {
                return false;
            }
            first = false;
            last_send = Instant::now();
            send(ListEvent::Batch {
                tag,
                generation,
                entries: std::mem::take(&mut batch),
            });
        }
        true
    });
    if stale() {
        return;
    }
    match result {
        Ok(()) => {
            if !batch.is_empty() {
                send(ListEvent::Batch {
                    tag,
                    generation,
                    entries: batch,
                });
            }
            send(ListEvent::Done { tag, generation });
        }
        Err(hresult) => send(ListEvent::Failed {
            tag,
            generation,
            hresult,
        }),
    }
}

/// Calls `f` for every entry except "." and "..". `f` returns false to stop early.
/// Returns an HRESULT on failure.
#[cfg(windows)]
pub fn enumerate(path: &WPath, f: &mut dyn FnMut(Entry) -> bool) -> Result<(), i32> {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES};
    use windows::Win32::Storage::FileSystem::{
        FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchNameMatch,
        FindFirstFileExW, FindNextFileW, WIN32_FIND_DATAW,
    };
    use windows::core::PCWSTR;

    let pattern = path.to_search_pattern();
    let mut data = WIN32_FIND_DATAW::default();
    // SAFETY: pattern is NUL-terminated and outlives the call; data is a valid
    // WIN32_FIND_DATAW, which is what FindExInfoBasic fills.
    let handle = unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            &mut data as *mut _ as *mut _,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    let handle = match handle {
        Ok(h) => h,
        // An empty drive root has no "." entry, so "not found" just means empty.
        Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(()),
        Err(e) => return Err(e.code().0),
    };

    let mut result = Ok(());
    loop {
        let len = data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cFileName.len());
        let name = &data.cFileName[..len];
        let is_dot = name == [b'.' as u16] || name == [b'.' as u16, b'.' as u16];
        if !is_dot {
            let size = (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow);
            let t = data.ftLastWriteTime;
            let mtime = (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
            let mut entry = Entry::new(name, size, mtime, data.dwFileAttributes);
            if entry.attrs & crate::entry::ATTR_REPARSE_POINT != 0 {
                // For reparse points FindFirstFile puts the tag in dwReserved0.
                entry.reparse_tag = data.dwReserved0;
            }
            if !f(entry) {
                break;
            }
        }
        // SAFETY: handle is a valid find handle; data is a valid out buffer.
        if let Err(e) = unsafe { FindNextFileW(handle, &mut data) } {
            if e.code() != ERROR_NO_MORE_FILES.to_hresult() {
                result = Err(e.code().0);
            }
            break;
        }
    }
    // SAFETY: handle came from FindFirstFileExW and is closed exactly once.
    unsafe {
        let _ = FindClose(handle);
    }
    result
}

/// Non-Windows stub so the crate (and its pure tests) build everywhere.
#[cfg(not(windows))]
pub fn enumerate(_path: &WPath, _f: &mut dyn FnMut(Entry) -> bool) -> Result<(), i32> {
    Err(0x8000_4001_u32 as i32) // E_NOTIMPL
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn temp_tree(name: &str, files: usize) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sc-list-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("subdir")).unwrap();
        for i in 0..files {
            std::fs::write(dir.join(format!("f{i}.txt")), b"x").unwrap();
        }
        dir
    }

    fn wpath(p: &std::path::Path) -> WPath {
        WPath::parse(&p.to_string_lossy()).unwrap()
    }

    #[test]
    fn lists_everything_and_finishes() {
        let dir = temp_tree("all", 2500);
        let (tx, rx) = channel();
        let current = Arc::new(AtomicU64::new(7));
        spawn_listing(
            ListRequest {
                tag: 1,
                generation: 7,
                path: wpath(&dir),
                current,
            },
            tx,
            || {},
        );
        let mut count = 0;
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                ListEvent::Batch {
                    entries,
                    tag,
                    generation,
                } => {
                    assert_eq!((tag, generation), (1, 7));
                    count += entries.len();
                }
                ListEvent::Done { .. } => break,
                ListEvent::Failed { hresult, .. } => panic!("failed: {hresult:#x}"),
            }
        }
        assert_eq!(count, 2501, "2500 files + subdir, no dot entries");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_dir_fails() {
        let (tx, rx) = channel();
        let current = Arc::new(AtomicU64::new(1));
        spawn_listing(
            ListRequest {
                tag: 0,
                generation: 1,
                path: WPath::parse(r"C:\definitely\not\here\sc-test").unwrap(),
                current,
            },
            tx,
            || {},
        );
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            ListEvent::Failed { .. } => {}
            other => panic!("expected failure, got {other:?}"),
        }
    }

    #[test]
    fn stale_generation_sends_nothing_after_switch() {
        let dir = temp_tree("stale", 10);
        let (tx, rx) = channel();
        // The panel already moved on to generation 2 before the worker even starts.
        let current = Arc::new(AtomicU64::new(2));
        spawn_listing(
            ListRequest {
                tag: 0,
                generation: 1,
                path: wpath(&dir),
                current,
            },
            tx,
            || {},
        );
        // The sender is dropped when the worker exits; nothing may arrive.
        assert!(rx.recv_timeout(Duration::from_secs(10)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_path_is_listed() {
        let base = std::env::temp_dir().join(format!("sc-long-{}", std::process::id()));
        let mut deep = base.clone();
        for _ in 0..4 {
            deep.push("d".repeat(80));
        }
        // std uses \\?\ internally for long paths, so this works without LongPathsEnabled.
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("inner.txt"), b"x").unwrap();
        assert!(deep.to_string_lossy().len() > 260);
        let mut names = Vec::new();
        enumerate(&wpath(&deep), &mut |e| {
            names.push(String::from_utf16_lossy(&e.name));
            true
        })
        .unwrap();
        assert_eq!(names, ["inner.txt"]);
        let _ = std::fs::remove_dir_all(&base);
    }
}
