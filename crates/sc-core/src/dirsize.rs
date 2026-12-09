//! Background folder size calculation (Alt+Shift+Enter, F3 on a folder).
//!
//! Several folders are measured at once, one folder per worker thread; each worker walks
//! its folder depth-first. Links (junctions, symbolic links) are not followed, so a size
//! is never counted twice through a link and loops are impossible. The work stops as soon
//! as the panel's generation changes (the user navigated away). `Done` always comes, also
//! when a worker panics or no thread can be started (see `WorkerSlot`).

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
    // Test hook: no thread can be started for a base containing `__nospawn__`.
    let refuse = cfg!(test) && base.to_string_lossy().contains("__nospawn__");
    let shared = Arc::new(Shared {
        tag,
        generation,
        base,
        names,
        next: AtomicUsize::new(0),
        current,
        tx: Mutex::new(tx),
        wake,
        alive: AtomicUsize::new(threads),
    });
    for _ in 0..threads {
        let slot = WorkerSlot(shared.clone());
        // If the thread cannot start, the closure is dropped unrun and so is `slot`.
        let spawned = spawn_thread(refuse, move || measure(&slot.0));
        if let Err(e) = spawned {
            eprintln!("failed to spawn size thread: {e}");
        }
    }
}

/// What the size workers of one request share.
struct Shared<W> {
    tag: usize,
    generation: u64,
    base: WPath,
    names: Vec<Vec<u16>>,
    /// Index in `names` of the next folder to measure.
    next: AtomicUsize,
    current: Arc<AtomicU64>,
    tx: Mutex<Sender<SizeEvent>>,
    wake: W,
    /// Workers that have not ended yet.
    alive: AtomicUsize,
}

impl<W: Fn()> Shared<W> {
    /// The panel moved on: nobody wants the results.
    fn stopped(&self) -> bool {
        self.current.load(Ordering::Acquire) != self.generation
    }

    fn send(&self, ev: SizeEvent) {
        let sent = self
            .tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(ev)
            .is_ok();
        if sent {
            (self.wake)();
        }
    }
}

/// One worker's place in a request. Dropping it counts the worker out however it ends:
/// done, stopped, panicked, or never started because no thread could be created. The
/// last one out sends `Done`, so the panel never waits for a thread that is gone. A folder
/// whose worker panicked gets no size.
struct WorkerSlot<W: Fn()>(Arc<Shared<W>>);

impl<W: Fn()> Drop for WorkerSlot<W> {
    fn drop(&mut self) {
        let sh = &self.0;
        if sh.alive.fetch_sub(1, Ordering::AcqRel) == 1 && !sh.stopped() {
            sh.send(SizeEvent::Done {
                tag: sh.tag,
                generation: sh.generation,
            });
        }
    }
}

/// A worker: measures folders from the shared list until none is left or the panel
/// moved on.
fn measure<W: Fn()>(sh: &Shared<W>) {
    let stop = || sh.stopped();
    loop {
        let i = sh.next.fetch_add(1, Ordering::AcqRel);
        let Some(name) = sh.names.get(i) else { break };
        if cfg!(test) && String::from_utf16_lossy(name).contains("__panic__") {
            panic!("test hook: size worker panics");
        }
        match folder_size(&sh.base.join(name), &stop) {
            Some(size) => sh.send(SizeEvent::Size {
                tag: sh.tag,
                generation: sh.generation,
                name: name.clone(),
                size,
            }),
            None => break, // stopped: nobody wants the rest
        }
    }
}

/// Starts a size worker running `f`. With `refuse` (a test hook) no thread is started and
/// `f` is dropped unrun, as when the OS cannot create one.
fn spawn_thread<F>(refuse: bool, f: F) -> std::io::Result<()>
where
    F: FnOnce() + Send + 'static,
{
    if refuse {
        drop(f);
        return Err(std::io::Error::other("test hook: no thread"));
    }
    std::thread::Builder::new()
        .name("sc-dirsize".into())
        .spawn(f)
        .map(drop)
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

    fn request(base: &str, names: &[&str]) -> SizeRequest {
        SizeRequest {
            tag: 1,
            generation: 5,
            base: WPath::parse(base).unwrap(),
            names: names.iter().map(|n| n.encode_utf16().collect()).collect(),
            current: Arc::new(AtomicU64::new(5)),
        }
    }

    #[test]
    fn a_panicking_worker_still_sends_done() {
        let dir = std::env::temp_dir();
        let (tx, rx) = channel();
        spawn_sizes(request(&dir.to_string_lossy(), &["__panic__"]), tx, || {});
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(SizeEvent::Done { tag, generation }) => assert_eq!((tag, generation), (1, 5)),
            other => panic!("expected Done, got {other:?}"),
        }
    }

    #[test]
    fn done_comes_at_once_when_no_thread_can_start() {
        let (tx, rx) = channel();
        spawn_sizes(request(r"C:\__nospawn__", &["a", "b"]), tx, || {});
        // Sent before spawn_sizes returned: no thread is left to send it later.
        match rx.try_recv() {
            Ok(SizeEvent::Done { tag, generation }) => assert_eq!((tag, generation), (1, 5)),
            other => panic!("expected Done, got {other:?}"),
        }
    }
}
