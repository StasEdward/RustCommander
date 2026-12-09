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
///
/// Uses GetFileInformationByHandleEx(FileIdExtdDirectoryInfo) with a 64 KB buffer, the
/// documented wrapper of NtQueryDirectoryFile: 8-10% faster than FindFirstFileExW for
/// tree walks and ~6% for a 100,000-file folder (examples/enum_exp.rs, 2026-12-08;
/// 256 KB buffers were slower). File systems or redirectors that do not support that
/// class (and every open failure, so callers keep FindFirstFile's error codes) fall back
/// to [`enumerate_find`].
#[cfg(windows)]
pub fn enumerate(path: &WPath, f: &mut dyn FnMut(Entry) -> bool) -> Result<(), i32> {
    match enumerate_by_handle(path, f) {
        Some(result) => result,
        None => enumerate_find(path, f),
    }
}

/// Bytes per GetFileInformationByHandleEx call (see `enumerate`).
#[cfg(windows)]
const DIR_BUFFER_BYTES: usize = 64 << 10;

#[cfg(windows)]
thread_local! {
    /// One directory buffer per thread, reused across calls (a nested call, which no
    /// caller makes today, just allocates its own).
    static DIR_BUFFER: std::cell::Cell<Option<Box<[u64]>>> = const { std::cell::Cell::new(None) };
}

/// None: the directory could not be opened or the information class is not supported;
/// the caller falls back to FindFirstFileExW.
#[cfg(windows)]
fn enumerate_by_handle(path: &WPath, f: &mut dyn FnMut(Entry) -> bool) -> Option<Result<(), i32>> {
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, GENERIC_ACCESS_RIGHTS,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_EXTD_DIR_INFO, FILE_LIST_DIRECTORY,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdExtdDirectoryInfo,
        FileIdExtdDirectoryRestartInfo, GetFileInformationByHandleEx, OPEN_EXISTING,
    };
    use windows::core::PCWSTR;

    // `\\?\` like the copy engine: a plain path would lose a trailing dot or space.
    let wide = path.to_extended();
    // SAFETY: wide is NUL-terminated and outlives the call; the handle is closed below.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_ACCESS_RIGHTS(FILE_LIST_DIRECTORY.0).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .ok()?;
    let mut buf = DIR_BUFFER
        .take()
        .unwrap_or_else(|| vec![0u64; DIR_BUFFER_BYTES / 8].into_boxed_slice());
    let bytes = buf.len() * 8;
    let header = std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileName);
    let mut class = FileIdExtdDirectoryRestartInfo;
    let mut result = Some(Ok(()));
    'calls: loop {
        // SAFETY: buf is `bytes` long and 8-byte aligned, as the records require.
        let r = unsafe {
            GetFileInformationByHandleEx(handle, class, buf.as_mut_ptr().cast(), bytes as u32)
        };
        if let Err(e) = r {
            let code = e.code();
            let first = class == FileIdExtdDirectoryRestartInfo;
            result = if code == ERROR_NO_MORE_FILES.to_hresult() {
                Some(Ok(()))
            } else if first && code == ERROR_FILE_NOT_FOUND.to_hresult() {
                // An empty drive root has no "." entry.
                Some(Ok(()))
            } else if first {
                // Class not supported here (FAT, some redirectors): use FindFirstFile.
                None
            } else {
                Some(Err(code.0))
            };
            break;
        }
        class = FileIdExtdDirectoryInfo;
        let mut off = 0usize;
        loop {
            if off + header > bytes {
                result = Some(Err(windows::Win32::Foundation::ERROR_INVALID_DATA
                    .to_hresult()
                    .0));
                break 'calls;
            }
            // SAFETY: records start at 8-byte aligned offsets inside buf (checked above
            // for the fixed part); the struct is plain data.
            let info = unsafe {
                &*(buf
                    .as_ptr()
                    .cast::<u8>()
                    .add(off)
                    .cast::<FILE_ID_EXTD_DIR_INFO>())
            };
            let name_len = info.FileNameLength as usize / 2;
            if off + header + name_len * 2 > bytes {
                result = Some(Err(windows::Win32::Foundation::ERROR_INVALID_DATA
                    .to_hresult()
                    .0));
                break 'calls;
            }
            // SAFETY: the name lies inside buf (checked) and is u16-aligned (records are
            // 8-byte aligned and FileName sits at an even offset).
            let name = unsafe {
                std::slice::from_raw_parts(
                    buf.as_ptr().cast::<u8>().add(off + header).cast::<u16>(),
                    name_len,
                )
            };
            let is_dot = name == [b'.' as u16] || name == [b'.' as u16, b'.' as u16];
            if !is_dot {
                let attrs = info.FileAttributes;
                let mut entry = Entry::new(
                    name,
                    info.EndOfFile as u64,
                    info.LastWriteTime as u64,
                    attrs,
                );
                if attrs & crate::entry::ATTR_REPARSE_POINT != 0 {
                    entry.reparse_tag = info.ReparsePointTag;
                }
                if !f(entry) {
                    break 'calls;
                }
            }
            if info.NextEntryOffset == 0 {
                break;
            }
            off += info.NextEntryOffset as usize;
        }
    }
    DIR_BUFFER.set(Some(buf));
    // SAFETY: handle came from CreateFileW and is closed exactly once.
    unsafe {
        let _ = CloseHandle(handle);
    }
    result
}

/// FindFirstFileExW (FindExInfoBasic, LARGE_FETCH) listing: the fallback of
/// [`enumerate`], public so examples/enum_exp.rs can compare the two.
#[cfg(windows)]
pub fn enumerate_find(path: &WPath, f: &mut dyn FnMut(Entry) -> bool) -> Result<(), i32> {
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

    /// Creates `name` under `dir` through `\\?\`, which keeps a trailing dot.
    fn create_dir_literally(dir: &std::path::Path, name: &str) -> WPath {
        let p = wpath(dir).join(&name.encode_utf16().collect::<Vec<u16>>());
        let ext = p.to_extended();
        let os = <std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(
            &ext[..ext.len() - 1],
        );
        std::fs::create_dir(&os).unwrap();
        std::fs::write(std::path::Path::new(&os).join("inside_dot.txt"), b"x").unwrap();
        p
    }

    #[test]
    fn a_folder_whose_name_ends_with_a_dot_lists_its_own_content() {
        let dir = temp_tree("dot", 0);
        std::fs::create_dir(dir.join("foo")).unwrap();
        std::fs::write(dir.join("foo").join("inside_plain.txt"), b"y").unwrap();
        let dotted = create_dir_literally(&dir, "foo.");
        type Lister = fn(&WPath, &mut dyn FnMut(Entry) -> bool) -> Result<(), i32>;
        let names = |lister: Lister| {
            let mut v = Vec::new();
            lister(&dotted, &mut |e| {
                v.push(String::from_utf16_lossy(&e.name));
                true
            })
            .unwrap();
            v
        };
        assert_eq!(names(enumerate), ["inside_dot.txt"]);
        assert_eq!(names(enumerate_find), ["inside_dot.txt"]);
        let ext = dotted.to_extended();
        let os = <std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(
            &ext[..ext.len() - 1],
        );
        let _ = std::fs::remove_dir_all(&os);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The handle-based listing must report exactly what FindFirstFileExW reports.
    #[test]
    fn handle_listing_matches_find_first_file() {
        let dir = temp_tree("same", 300);
        std::fs::write(dir.join("big.bin"), vec![7u8; 123_457]).unwrap();
        std::fs::create_dir(dir.join("empty")).unwrap();
        // A junction, to compare reparse tags (mklink /J needs no admin rights).
        let _ = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(dir.join("junction"))
            .arg(dir.join("subdir"))
            .output();
        type Lister = fn(&WPath, &mut dyn FnMut(Entry) -> bool) -> Result<(), i32>;
        let collect = |f: Lister, p: &std::path::Path| {
            let mut v = Vec::new();
            f(&wpath(p), &mut |e| {
                v.push((e.name.to_vec(), e.size, e.mtime, e.attrs, e.reparse_tag));
                true
            })
            .unwrap();
            v.sort();
            v
        };
        let new = collect(enumerate, &dir);
        assert_eq!(new, collect(enumerate_find, &dir));
        assert_eq!(
            new.len(),
            300 + 4 - usize::from(!dir.join("junction").exists())
        );
        assert!(collect(enumerate, &dir.join("empty")).is_empty());
        // Stopping early works.
        let mut n = 0;
        enumerate(&wpath(&dir), &mut |_| {
            n += 1;
            n < 10
        })
        .unwrap();
        assert_eq!(n, 10);
        // Missing folder: an error, as before.
        assert!(enumerate(&wpath(&dir.join("missing")), &mut |_| true).is_err());
        let _ = std::fs::remove_dir_all(&dir);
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
