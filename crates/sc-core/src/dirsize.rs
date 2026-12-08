//! Background folder size calculation (Alt+Shift+Enter, F3 on a folder).
//!
//! Several folders are measured at once, one folder per worker thread; each worker walks
//! its folder depth-first. Links (junctions, symbolic links) are not followed, so a size
//! is never counted twice through a link and loops are impossible. The work stops as soon
//! as the panel's generation changes (the user navigated away).

use crate::entry::Entry;
use crate::listing::enumerate;
use crate::path::WPath;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderSize {
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
    /// Subfolders that could not be listed (access denied and similar).
    pub errors: u64,
}

#[derive(Debug)]
pub enum SizeEvent {
    Size {
        tag: usize,
        generation: u64,
        name: Vec<u16>,
        size: FolderSize,
    },
    Done {
        tag: usize,
        generation: u64,
    },
}

/// Measures one folder. `stop` is polled per entry; returns None when stopped.
pub fn folder_size(path: &WPath, stop: &dyn Fn() -> bool) -> Option<FolderSize> {
    let mut total = FolderSize::default();
    let mut stack = vec![path.clone()];
    while let Some(dir) = stack.pop() {
        let mut stopped = false;
        let result = enumerate(&dir, &mut |e: Entry| {
            if stop() {
                stopped = true;
                return false;
            }
            if e.is_dir() {
                total.dirs += 1;
                if !e.is_link() {
                    stack.push(dir.join(&e.name));
                }
            } else {
                total.files += 1;
                total.bytes += e.size;
            }
            true
        });
        if stopped {
            return None;
        }
        if result.is_err() {
            total.errors += 1;
        }
    }
    Some(total)
}

pub struct SizeRequest {
    pub tag: usize,
    pub generation: u64,
    pub base: WPath,
    /// Folder names (may be relative paths in a search feed) under `base`.
    pub names: Vec<Vec<u16>>,
    /// The panel's current generation; the work stops when it no longer matches.
    pub current: Arc<AtomicU64>,
}

/// Starts measuring; sends one `Size` per folder as it completes, then `Done`.
pub fn spawn_sizes<W>(req: SizeRequest, tx: Sender<SizeEvent>, wake: W)
where
    W: Fn() + Send + Sync + 'static,
{
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    // Parallel walks make a spinning disk seek back and forth: fewer threads there.
    let cpus = if crate::storage::any_on_hdd(std::slice::from_ref(&req.base)) {
        cpus.min(crate::storage::HDD_WALK_THREADS)
    } else {
        cpus
    };
    let threads = cpus.min(req.names.len().max(1));
    let SizeRequest {
        tag,
        generation,
        base,
        names,
        current,
    } = req;
    let shared = Arc::new((
        base,
        names,
        AtomicUsize::new(0),
        current,
        Mutex::new(tx),
        wake,
        AtomicUsize::new(threads),
    ));
    for _ in 0..threads {
        let sh = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("sc-dirsize".into())
            .spawn(move || {
                let (base, names, next, current, tx, wake, alive) = &*sh;
                let stop = || current.load(Ordering::Acquire) != generation;
                let send = |ev: SizeEvent| {
                    let ok = tx.lock().map(|t| t.send(ev).is_ok()).unwrap_or(false);
                    if ok {
                        wake();
                    }
                };
                loop {
                    let i = next.fetch_add(1, Ordering::AcqRel);
                    let Some(name) = names.get(i) else { break };
                    match folder_size(&base.join(name), &stop) {
                        Some(size) => send(SizeEvent::Size {
                            tag,
                            generation,
                            name: name.clone(),
                            size,
                        }),
                        None => return, // stopped: nobody wants the rest
                    }
                }
                // The last worker to finish reports the end.
                if alive.fetch_sub(1, Ordering::AcqRel) == 1 && !stop() {
                    send(SizeEvent::Done { tag, generation });
                }
            });
        if let Err(e) = spawned {
            eprintln!("failed to spawn size thread: {e}");
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[test]
    fn sizes_of_two_folders() {
        let dir = std::env::temp_dir().join(format!("sc-dirsize-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a/deep")).unwrap();
        std::fs::create_dir_all(dir.join("b")).unwrap();
        std::fs::write(dir.join("a/x.bin"), vec![0u8; 1000]).unwrap();
        std::fs::write(dir.join("a/deep/y.bin"), vec![0u8; 234]).unwrap();
        std::fs::write(dir.join("b/z.bin"), vec![0u8; 5]).unwrap();
        let base = WPath::parse(&dir.to_string_lossy()).unwrap();
        let (tx, rx) = channel();
        let current = Arc::new(AtomicU64::new(3));
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        spawn_sizes(
            SizeRequest {
                tag: 0,
                generation: 3,
                base,
                names: vec![w("a"), w("b")],
                current,
            },
            tx,
            || {},
        );
        let mut got = Vec::new();
        while let SizeEvent::Size { name, size, .. } =
            rx.recv_timeout(Duration::from_secs(10)).unwrap()
        {
            got.push((
                String::from_utf16_lossy(&name),
                size.bytes,
                size.files,
                size.dirs,
            ));
        }
        got.sort();
        assert_eq!(got, [("a".into(), 1234, 2, 1), ("b".into(), 5, 1, 0)]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
