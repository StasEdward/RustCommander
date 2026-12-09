//! Parallel file search: N worker threads walk the tree, name/size/date filters, optional
//! content match, streaming results, fast cancel.
//!
//! Threads:
//! - each worker walks its own subtree depth-first from a private stack, and hands the
//!   oldest (largest) pending subtrees to a shared stack when other workers are idle.
//!   Keeping workers in different parts of the tree matters: with one shared stack all
//!   workers listed sibling folders at the same time and 8 threads were only 1.75x faster
//!   than one (measured on C:\, 2026-12-07); with private stacks they scale like `fd`;
//! - one coordinator collects hits every 100 ms (30 ms for the first batch), sends them
//!   to the UI with progress counters, and sends `Done` after all workers have exited.
//!
//! `Done` always comes, from drop guards: a worker that panics gives back its share of
//! the walk and its folder is reported as an error; a coordinator that panics, or a
//! search whose threads cannot be started, ends at once with an error.
//!
//! Cancel sets an `AtomicBool` that workers check per entry and per 1 MB content chunk,
//! so they stop within milliseconds unless a single OS call blocks (for example a
//! directory listing on an unresponsive network share).

use crate::content::{ContentMatcher, Scratch};
use crate::entry::Entry;
use crate::listing::enumerate;
use crate::mask::MaskSet;
use crate::path::WPath;
use crate::storage;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const ATTR_OFFLINE: u32 = 0x1000;
const ATTR_RECALL_ON_OPEN: u32 = 0x4_0000;
const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;

/// Most errors we keep for the report; the counters keep counting past it.
pub const MAX_REPORTED_ERRORS: usize = 200;

#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub roots: Vec<WPath>,
    pub masks: MaskSet,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    /// FILETIME bounds on the last write time: `newer_than <= mtime < older_than`.
    pub newer_than: Option<u64>,
    pub older_than: Option<u64>,
    pub content: Option<String>,
    pub case_sensitive: bool,
    /// Files larger than this are not opened for a content search.
    pub max_content_size: Option<u64>,
    /// 0 = only the root's own entries. None = unlimited.
    pub max_depth: Option<u32>,
    /// Skip (and do not descend into) hidden or system entries.
    pub skip_hidden: bool,
    /// Report folders whose name matches (only when no size/content filter is set).
    pub include_dirs: bool,
    /// Stop after this many hits.
    pub max_hits: Option<u64>,
    /// Worker threads; 0 = number of logical CPUs, capped at 8.
    pub threads: usize,
}

impl Default for SearchQuery {
    fn default() -> Self {
        SearchQuery {
            roots: Vec::new(),
            masks: MaskSet::default(),
            min_size: None,
            max_size: None,
            newer_than: None,
            older_than: None,
            content: None,
            case_sensitive: false,
            max_content_size: None,
            max_depth: None,
            skip_hidden: false,
            include_dirs: true,
            max_hits: None,
            threads: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Hit {
    pub dir: Arc<WPath>,
    pub entry: Entry,
}

impl Hit {
    pub fn path(&self) -> WPath {
        self.dir.join(&self.entry.name)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchStats {
    pub dirs: u64,
    pub files: u64,
    pub hits: u64,
    /// Directories that could not be listed plus files that could not be read.
    pub errors: u64,
}

#[derive(Debug, Clone)]
pub struct SearchError {
    pub path: WPath,
    /// HRESULT.
    pub hresult: i32,
}

#[derive(Debug)]
pub enum SearchEvent {
    Batch {
        id: u64,
        hits: Vec<Hit>,
        stats: SearchStats,
    },
    Done {
        id: u64,
        stats: SearchStats,
        cancelled: bool,
        /// True when `max_hits` stopped the search.
        limited: bool,
        errors: Vec<SearchError>,
        elapsed: Duration,
    },
}

impl SearchEvent {
    pub fn id(&self) -> u64 {
        match self {
            SearchEvent::Batch { id, .. } | SearchEvent::Done { id, .. } => *id,
        }
    }
}

struct Queue {
    stack: Vec<(Arc<WPath>, u32)>,
    /// Workers that own work (a directory in hand or a non-empty private stack).
    busy: usize,
}

struct Shared {
    query: SearchQuery,
    matcher: Option<ContentMatcher>,
    queue: Mutex<Queue>,
    cv: Condvar,
    /// Workers waiting for work; busy workers share subtrees while this is non-zero.
    waiting: AtomicUsize,
    threads: usize,
    cancel: AtomicBool,
    limited: AtomicBool,
    hits: Mutex<Vec<Hit>>,
    dirs: AtomicU64,
    files: AtomicU64,
    hit_count: AtomicU64,
    error_count: AtomicU64,
    errors: Mutex<Vec<SearchError>>,
}

/// Owner's handle. Dropping it does not stop the search; call `cancel`.
pub struct SearchHandle {
    shared: Arc<Shared>,
}

impl SearchHandle {
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Release);
        self.shared.cv.notify_all();
    }
}

/// Starts a search. Events go to `tx`; `wake` runs after each send.
pub fn start<W>(id: u64, query: SearchQuery, tx: Sender<SearchEvent>, wake: W) -> SearchHandle
where
    W: Fn() + Send + 'static,
{
    let matcher = query
        .content
        .as_deref()
        .and_then(|t| ContentMatcher::new(t, query.case_sensitive));
    let stack = query
        .roots
        .iter()
        .rev()
        .map(|r| (Arc::new(r.clone()), 0))
        .collect();
    let threads = if query.threads == 0 {
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .min(8);
        // Parallel reads make a spinning disk seek back and forth: fewer threads there.
        match (storage::any_on_hdd(&query.roots), query.content.is_some()) {
            (true, true) => storage::HDD_READ_THREADS,
            (true, false) => cpus.min(storage::HDD_WALK_THREADS),
            (false, _) => cpus,
        }
    } else {
        query.threads
    };
    let shared = Arc::new(Shared {
        query,
        matcher,
        queue: Mutex::new(Queue { stack, busy: 0 }),
        cv: Condvar::new(),
        waiting: AtomicUsize::new(0),
        threads,
        cancel: AtomicBool::new(false),
        limited: AtomicBool::new(false),
        hits: Mutex::new(Vec::new()),
        dirs: AtomicU64::new(0),
        files: AtomicU64::new(0),
        hit_count: AtomicU64::new(0),
        error_count: AtomicU64::new(0),
        errors: Mutex::new(Vec::new()),
    });
    let reporter = Reporter {
        id,
        sh: shared.clone(),
        tx,
        wake,
        started: Instant::now(),
        completed: false,
    };
    let refuse = test_hook(&shared.query.roots, "__nospawn__");
    // If the thread cannot start, the closure is dropped unrun and `reporter` sends
    // `Done` with an error right away.
    let spawned = spawn_thread("sc-search".into(), refuse, move || {
        coordinate(reporter, threads)
    });
    if let Err(e) = spawned {
        eprintln!("failed to spawn search thread: {e}");
    }
    SearchHandle { shared }
}

/// E_FAIL: the HRESULT reported for a search that broke inside (a panic, a thread that
/// could not start).
const E_FAIL: i32 = 0x8000_4005u32 as i32;

/// The coordinator's line to the owner. Dropping it sends `Done`, so the owner always
/// hears the end: also when the coordinator panics or no thread could be started for it
/// or its workers. Such a search ends with an E_FAIL error, never as "cancelled".
struct Reporter<W: Fn()> {
    id: u64,
    sh: Arc<Shared>,
    tx: Sender<SearchEvent>,
    wake: W,
    started: Instant,
    /// Set when the search ran to its end (finished, cancelled or limited).
    completed: bool,
}

impl<W: Fn()> Reporter<W> {
    fn send(&self, ev: SearchEvent) {
        if self.tx.send(ev).is_ok() {
            (self.wake)();
        }
    }

    /// (cancelled, limited) as `Done` reports them.
    fn outcome(&self) -> (bool, bool) {
        let limited = self.completed && self.sh.limited.load(Ordering::Acquire);
        let cancelled = self.completed && self.sh.cancel.load(Ordering::Acquire) && !limited;
        (cancelled, limited)
    }
}

impl<W: Fn()> Drop for Reporter<W> {
    fn drop(&mut self) {
        let sh = &*self.sh;
        if !self.completed {
            // Stop the workers that did start: nobody collects their hits any more.
            sh.cancel.store(true, Ordering::Release);
            sh.cv.notify_all();
            report_failure(sh, None);
        }
        let (cancelled, limited) = self.outcome();
        let errors = std::mem::take(&mut *sh.errors.lock().unwrap_or_else(|e| e.into_inner()));
        self.send(SearchEvent::Done {
            id: self.id,
            stats: stats(sh),
            cancelled,
            limited,
            errors,
            elapsed: self.started.elapsed(),
        });
    }
}

/// Records a failure inside the search as an E_FAIL error at `path`, or at the first
/// root when there is no better place.
fn report_failure(sh: &Shared, path: Option<WPath>) {
    match path.or_else(|| sh.query.roots.first().cloned()) {
        Some(p) => report_error(sh, p, E_FAIL),
        None => {
            sh.error_count.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Test builds only: true if a root's path contains `tag`.
fn test_hook(roots: &[WPath], tag: &str) -> bool {
    cfg!(test) && roots.iter().any(|r| r.to_string_lossy().contains(tag))
}

/// Starts a named thread running `f`. With `refuse` (a test hook) no thread is started
/// and `f` is dropped unrun, as when the OS cannot create one.
fn spawn_thread<F>(name: String, refuse: bool, f: F) -> std::io::Result<JoinHandle<()>>
where
    F: FnOnce() + Send + 'static,
{
    if refuse {
        drop(f);
        return Err(std::io::Error::other("test hook: no thread"));
    }
    std::thread::Builder::new().name(name).spawn(f)
}

fn stats(sh: &Shared) -> SearchStats {
    SearchStats {
        dirs: sh.dirs.load(Ordering::Relaxed),
        files: sh.files.load(Ordering::Relaxed),
        hits: sh.hit_count.load(Ordering::Relaxed),
        errors: sh.error_count.load(Ordering::Relaxed),
    }
}

/// Runs the search; `Done` is sent when `r` is dropped at the end.
fn coordinate<W: Fn()>(mut r: Reporter<W>, threads: usize) {
    let sh = r.sh.clone();
    if test_hook(&sh.query.roots, "__coordinator_panic__") {
        panic!("test hook: search coordinator panics");
    }
    let workers: Vec<JoinHandle<()>> = (0..threads)
        .filter_map(|i| {
            let sh = sh.clone();
            spawn_thread(format!("sc-search-{i}"), false, move || worker(&sh)).ok()
        })
        .collect();
    if workers.is_empty() {
        return; // not one worker could start: `Done` with an error
    }
    let mut first = true;
    let mut last_stats = SearchStats::default();
    loop {
        let finished = workers.iter().all(|w| w.is_finished());
        if !finished {
            let tick = if first { 30 } else { 100 };
            // Sleep in short steps so a cancel is reported quickly.
            let until = Instant::now() + Duration::from_millis(tick);
            while Instant::now() < until && !sh.cancel.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
                if workers.iter().all(|w| w.is_finished()) {
                    break;
                }
            }
        }
        let hits = std::mem::take(&mut *sh.hits.lock().unwrap_or_else(|e| e.into_inner()));
        let st = stats(&sh);
        if !hits.is_empty() || st != last_stats {
            first = false;
            last_stats = st.clone();
            r.send(SearchEvent::Batch {
                id: r.id,
                hits,
                stats: st,
            });
        }
        if finished || sh.cancel.load(Ordering::Acquire) {
            break;
        }
    }
    for w in workers {
        let _ = w.join();
    }
    // Hits found between the last drain and the workers' exit.
    let hits = std::mem::take(&mut *sh.hits.lock().unwrap_or_else(|e| e.into_inner()));
    r.completed = true;
    let (cancelled, _) = r.outcome();
    if !hits.is_empty() && !cancelled {
        r.send(SearchEvent::Batch {
            id: r.id,
            hits,
            stats: stats(&sh),
        });
    }
}

fn report_error(sh: &Shared, path: WPath, hresult: i32) {
    sh.error_count.fetch_add(1, Ordering::Relaxed);
    let mut errs = sh.errors.lock().unwrap_or_else(|e| e.into_inner());
    if errs.len() < MAX_REPORTED_ERRORS {
        errs.push(SearchError { path, hresult });
    }
}

fn next_dir(sh: &Shared) -> Option<(Arc<WPath>, u32)> {
    let mut q = sh.queue.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if sh.cancel.load(Ordering::Acquire) {
            return None;
        }
        if let Some(item) = q.stack.pop() {
            q.busy += 1;
            return Some(item);
        }
        if q.busy == 0 {
            sh.cv.notify_all();
            return None;
        }
        sh.waiting.fetch_add(1, Ordering::AcqRel);
        q = sh
            .cv
            .wait_timeout(q, Duration::from_millis(50))
            .unwrap_or_else(|e| e.into_inner())
            .0;
        sh.waiting.fetch_sub(1, Ordering::AcqRel);
    }
}

/// After listing a directory: give half of the private stack (its oldest entries, the
/// biggest subtrees) to idle workers, or release the busy slot when out of work.
fn share_or_release(sh: &Shared, local: &mut Vec<(Arc<WPath>, u32)>) {
    let hungry = sh.waiting.load(Ordering::Acquire) > 0;
    if !local.is_empty() && !(hungry && local.len() > 1) {
        return; // keep working alone, no lock taken
    }
    let mut queue = sh.queue.lock().unwrap_or_else(|e| e.into_inner());
    if local.is_empty() {
        queue.busy -= 1;
        let idle = queue.busy == 0 && queue.stack.is_empty();
        drop(queue);
        if idle {
            sh.cv.notify_all(); // the walk is over: let everyone exit
        }
    } else if queue.stack.len() < sh.threads {
        let give = local.len() / 2;
        queue.stack.extend(local.drain(..give));
        drop(queue);
        sh.cv.notify_all();
    }
}

/// A worker's place in the walk. If the worker panics, dropping this gives back its busy
/// slot (the other workers would otherwise wait for it forever and `Done` would never
/// come) and records the folder it was in as an error; the subfolders it still held are
/// not searched.
struct WorkerGuard<'a> {
    sh: &'a Shared,
    /// The folder being searched.
    dir: Option<Arc<WPath>>,
    /// The worker holds a busy slot in the queue.
    busy: bool,
}

impl Drop for WorkerGuard<'_> {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        report_failure(self.sh, self.dir.as_deref().cloned());
        if self.busy {
            let mut queue = self.sh.queue.lock().unwrap_or_else(|e| e.into_inner());
            queue.busy = queue.busy.saturating_sub(1);
        }
        self.sh.cv.notify_all();
    }
}

fn worker(sh: &Shared) {
    let mut guard = WorkerGuard {
        sh,
        dir: None,
        busy: false,
    };
    let q = &sh.query;
    let mut scratch = Scratch::default();
    let mut subdirs: Vec<(Arc<WPath>, u32)> = Vec::new();
    let mut candidates: Vec<Entry> = Vec::new();
    let mut hits: Vec<Hit> = Vec::new();
    let size_filter = q.min_size.is_some() || q.max_size.is_some();
    let dirs_can_match = q.include_dirs && sh.matcher.is_none() && !size_filter;
    let mut local: Vec<(Arc<WPath>, u32)> = Vec::new();
    loop {
        if sh.cancel.load(Ordering::Acquire) {
            break;
        }
        let Some((dir, depth)) = local.pop().or_else(|| next_dir(sh)) else {
            break;
        };
        guard.busy = true;
        guard.dir = Some(dir.clone());
        if test_hook(std::slice::from_ref(&dir), "__panic__") {
            panic!("test hook: search worker panics");
        }
        sh.dirs.fetch_add(1, Ordering::Relaxed);
        let descend = q.max_depth.is_none_or(|m| depth < m);
        let mut files = 0u64;
        let result = enumerate(&dir, &mut |e: Entry| {
            if sh.cancel.load(Ordering::Relaxed) {
                return false;
            }
            if q.skip_hidden && e.is_hidden() {
                return true;
            }
            let date_ok = q.newer_than.is_none_or(|t| e.mtime >= t)
                && q.older_than.is_none_or(|t| e.mtime < t);
            if e.is_dir() {
                if dirs_can_match && date_ok && q.masks.matches(&e.name) {
                    hits.push(Hit {
                        dir: dir.clone(),
                        entry: e.clone(),
                    });
                }
                // Junctions and symlinks are not followed: they can loop. Cloud (OneDrive)
                // and other reparse folders are walked like normal ones.
                if descend && !e.is_link() {
                    subdirs.push((Arc::new(dir.join(&e.name)), depth + 1));
                }
                return true;
            }
            files += 1;
            if date_ok
                && q.min_size.is_none_or(|s| e.size >= s)
                && q.max_size.is_none_or(|s| e.size <= s)
                && q.masks.matches(&e.name)
            {
                if sh.matcher.is_some() {
                    // Never read files that are only in the cloud (OneDrive "online-only")
                    // or offline: opening them would download or recall them.
                    let remote = e.attrs
                        & (ATTR_OFFLINE | ATTR_RECALL_ON_OPEN | ATTR_RECALL_ON_DATA_ACCESS)
                        != 0;
                    if !remote && q.max_content_size.is_none_or(|m| e.size <= m) {
                        candidates.push(e);
                    }
                } else {
                    hits.push(Hit {
                        dir: dir.clone(),
                        entry: e,
                    });
                }
            }
            true
        });
        sh.files.fetch_add(files, Ordering::Relaxed);
        if let Err(hr) = result {
            report_error(sh, (*dir).clone(), hr);
        }
        // Reverse so the stack pops them in listing order. Share before the slow content
        // work so idle workers can go on meanwhile.
        local.extend(subdirs.drain(..).rev());
        if !local.is_empty() {
            share_or_release(sh, &mut local);
        }

        if let Some(m) = &sh.matcher {
            for e in candidates.drain(..) {
                if sh.cancel.load(Ordering::Relaxed) {
                    break;
                }
                let path = dir.join(&e.name);
                match file_contains(m, &path, &mut scratch, &sh.cancel) {
                    Ok(true) => hits.push(Hit {
                        dir: dir.clone(),
                        entry: e,
                    }),
                    Ok(false) => {}
                    Err(hr) => report_error(sh, path, hr),
                }
            }
        }
        candidates.clear();
        if !hits.is_empty() {
            let n = hits.len() as u64;
            let total = sh.hit_count.fetch_add(n, Ordering::Relaxed) + n;
            sh.hits
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .append(&mut hits);
            if q.max_hits.is_some_and(|m| total >= m) {
                sh.limited.store(true, Ordering::Release);
                sh.cancel.store(true, Ordering::Release);
                sh.cv.notify_all();
            }
        }
        if local.is_empty() {
            share_or_release(sh, &mut local); // gives back the busy slot
            guard.busy = false;
        }
    }
}

#[cfg(windows)]
fn file_contains(
    m: &ContentMatcher,
    path: &WPath,
    scratch: &mut Scratch,
    cancel: &AtomicBool,
) -> Result<bool, i32> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
    let mut wide = path.to_extended();
    wide.pop(); // NUL
    // std's default share mode is read|write|delete, so files open even while another
    // process writes them; files opened exclusively fail with a sharing violation.
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
        .open(OsString::from_wide(&wide))
        .map_err(io_hresult)?;
    m.find_in(&mut f, scratch, cancel).map_err(io_hresult)
}

#[cfg(not(windows))]
fn file_contains(
    m: &ContentMatcher,
    path: &WPath,
    scratch: &mut Scratch,
    cancel: &AtomicBool,
) -> Result<bool, i32> {
    let mut f = std::fs::File::open(path.to_string_lossy()).map_err(io_hresult)?;
    m.find_in(&mut f, scratch, cancel).map_err(io_hresult)
}

/// HRESULT_FROM_WIN32 for OS errors, E_FAIL otherwise.
fn io_hresult(e: std::io::Error) -> i32 {
    match e.raw_os_error() {
        Some(c) if c > 0 => (0x8007_0000u32 | (c as u32 & 0xFFFF)) as i32,
        _ => E_FAIL,
    }
}

/// Parses "123", "10K", "1.5M", "2G" (binary units) into bytes.
pub fn parse_size(text: &str) -> Option<u64> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    let upper = t.to_ascii_uppercase();
    let upper = upper.strip_suffix('B').unwrap_or(&upper);
    let (num, mult) = match upper.chars().last()? {
        'K' => (&upper[..upper.len() - 1], 1u64 << 10),
        'M' => (&upper[..upper.len() - 1], 1 << 20),
        'G' => (&upper[..upper.len() - 1], 1 << 30),
        'T' => (&upper[..upper.len() - 1], 1 << 40),
        _ => (upper, 1),
    };
    let v: f64 = num.trim().parse().ok()?;
    if !v.is_finite() || v < 0.0 {
        return None;
    }
    Some((v * mult as f64) as u64)
}

/// Parses "YYYY-MM-DD" into a FILETIME at midnight UTC.
pub fn parse_date(text: &str) -> Option<u64> {
    let mut it = text.trim().split(['-', '.', '/']);
    let y: i64 = it.next()?.trim().parse().ok()?;
    let m: i64 = it.next()?.trim().parse().ok()?;
    let d: i64 = it.next()?.trim().parse().ok()?;
    if it.next().is_some() || !(1601..=9999).contains(&y) || !(1..=12).contains(&m) {
        return None;
    }
    let dim = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][(m - 1) as usize]
        + i64::from(m == 2 && (y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)));
    if !(1..=dim).contains(&d) {
        return None;
    }
    // Days from 1601-01-01 via days-from-civil (proleptic Gregorian).
    let days = days_from_civil(y, m, d) - days_from_civil(1601, 1, 1);
    Some(days as u64 * 86_400 * 10_000_000)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("123"), Some(123));
        assert_eq!(parse_size("10k"), Some(10240));
        assert_eq!(parse_size("1.5 MB"), Some(1_572_864));
        assert_eq!(parse_size("2G"), Some(2 << 30));
        assert_eq!(parse_size(""), None);
        assert_eq!(parse_size("abc"), None);
        assert_eq!(parse_size("-1"), None);
    }

    #[test]
    fn dates() {
        assert_eq!(parse_date("1601-01-01"), Some(0));
        // 1970-01-01 is 11644473600 s after 1601-01-01.
        assert_eq!(parse_date("1970-01-01"), Some(11_644_473_600 * 10_000_000));
        assert_eq!(parse_date("2026.12.07"), parse_date("2026-12-07"));
        assert_eq!(parse_date("2024-02-30"), None);
        assert!(parse_date("2024-02-29").is_some());
        assert_eq!(parse_date("2023-02-29"), None);
        assert_eq!(parse_date("hello"), None);
    }
}

#[cfg(all(test, windows))]
mod walk_tests {
    use super::*;
    use std::sync::mpsc::channel;

    /// tree:
    ///   a.txt ("alpha"), b.rs ("fn main"), big.bin (3 MB, "needle" at the end)
    ///   sub/c.txt (UTF-16LE "Привет мир"), sub/deep/d.TXT, sub/deep/deeper/e.txt
    ///   hidden/ (hidden attr) with h.txt
    fn tree(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sc-search-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub/deep/deeper")).unwrap();
        std::fs::create_dir_all(dir.join("hidden")).unwrap();
        std::fs::write(dir.join("a.txt"), "alpha").unwrap();
        std::fs::write(dir.join("b.rs"), "fn main() {}").unwrap();
        let mut big = vec![b'.'; 3 << 20];
        big.extend_from_slice(b"needle");
        std::fs::write(dir.join("big.bin"), big).unwrap();
        let mut u16le = vec![0xFF, 0xFE];
        u16le.extend("Привет мир".encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(dir.join("sub/c.txt"), u16le).unwrap();
        std::fs::write(dir.join("sub/deep/d.TXT"), "delta").unwrap();
        std::fs::write(dir.join("sub/deep/deeper/e.txt"), "echo").unwrap();
        std::fs::write(dir.join("hidden/h.txt"), "hotel").unwrap();
        set_hidden(&dir.join("hidden"));
        dir
    }

    fn set_hidden(p: &std::path::Path) {
        use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
        let w: Vec<u16> = p.as_os_str().encode_wide_nul();
        // SAFETY: NUL-terminated path.
        unsafe {
            SetFileAttributesW(windows::core::PCWSTR(w.as_ptr()), FILE_ATTRIBUTE_HIDDEN).unwrap();
        }
    }

    trait WideNul {
        fn encode_wide_nul(&self) -> Vec<u16>;
    }
    impl WideNul for std::ffi::OsStr {
        fn encode_wide_nul(&self) -> Vec<u16> {
            use std::os::windows::ffi::OsStrExt;
            self.encode_wide().chain(Some(0)).collect()
        }
    }

    fn run(query: SearchQuery) -> (Vec<String>, SearchStats, Vec<SearchError>) {
        let (tx, rx) = channel();
        let _h = start(1, query, tx, || {});
        let mut names = Vec::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(20)).unwrap() {
                SearchEvent::Batch { hits, .. } => {
                    names.extend(hits.iter().map(|h| String::from_utf16_lossy(&h.entry.name)))
                }
                SearchEvent::Done {
                    stats,
                    errors,
                    cancelled,
                    ..
                } => {
                    assert!(!cancelled);
                    names.sort();
                    return (names, stats, errors);
                }
            }
        }
    }

    fn q(dir: &std::path::Path) -> SearchQuery {
        SearchQuery {
            roots: vec![WPath::parse(&dir.to_string_lossy()).unwrap()],
            ..SearchQuery::default()
        }
    }

    #[test]
    fn names_depth_hidden() {
        let dir = tree("names");
        let mut query = q(&dir);
        query.masks = MaskSet::parse("*.txt");
        let (names, stats, _) = run(query.clone());
        assert_eq!(names, ["a.txt", "c.txt", "d.TXT", "e.txt", "h.txt"]);
        assert_eq!(stats.dirs, 5);

        query.skip_hidden = true;
        assert_eq!(run(query.clone()).0, ["a.txt", "c.txt", "d.TXT", "e.txt"]);

        query.max_depth = Some(1);
        assert_eq!(run(query.clone()).0, ["a.txt", "c.txt"]);
        query.max_depth = Some(0);
        assert_eq!(run(query).0, ["a.txt"]);

        let mut dirs = q(&dir);
        dirs.masks = MaskSet::parse("deep");
        assert_eq!(run(dirs).0, ["deep", "deeper"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn content_utf8_utf16_and_big_file() {
        let dir = tree("content");
        let mut query = q(&dir);
        query.content = Some("ПРИВЕТ".into());
        assert_eq!(run(query.clone()).0, ["c.txt"]);
        query.case_sensitive = true;
        assert!(run(query.clone()).0.is_empty());
        query.content = Some("needle".into());
        assert_eq!(run(query.clone()).0, ["big.bin"]);
        query.max_content_size = Some(1 << 20);
        assert!(run(query).0.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn size_filter_excludes_dirs() {
        let dir = tree("size");
        let mut query = q(&dir);
        query.min_size = Some(1 << 20);
        assert_eq!(run(query).0, ["big.bin"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn locked_file_is_reported_not_fatal() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tree("locked");
        // Hold a.txt open with no sharing: the search must report it and go on.
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(dir.join("a.txt"))
            .unwrap();
        let mut query = q(&dir);
        query.content = Some("e".into()); // in "delta", "echo", "hotel", "needle"...
        let (names, stats, errors) = run(query);
        assert!(names.contains(&"d.TXT".to_string()));
        assert!(!names.contains(&"a.txt".to_string()));
        assert_eq!(stats.errors, 1);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].hresult as u32, 0x8007_0020, "sharing violation");
        drop(_lock);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Events of one search until `Done`: (hit names, the `Done` event). Fails if `Done`
    /// does not come within 10 s.
    fn until_done(rx: &std::sync::mpsc::Receiver<SearchEvent>) -> (Vec<String>, SearchEvent) {
        let mut names = Vec::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(10)) {
                Ok(SearchEvent::Batch { hits, .. }) => {
                    names.extend(hits.iter().map(|h| String::from_utf16_lossy(&h.entry.name)))
                }
                Ok(done) => {
                    names.sort();
                    return (names, done);
                }
                Err(e) => panic!("no Done: {e}"),
            }
        }
    }

    #[test]
    fn a_panicking_worker_still_ends_the_search_with_an_error() {
        let dir = tree("panic");
        std::fs::create_dir_all(dir.join("sub/__panic__")).unwrap();
        std::fs::write(dir.join("sub/__panic__/lost.txt"), "x").unwrap();
        let mut query = q(&dir);
        query.masks = MaskSet::parse("*.txt");
        query.threads = 2;
        let (tx, rx) = channel();
        let _h = start(7, query, tx, || {});
        let (names, done) = until_done(&rx);
        let SearchEvent::Done {
            errors, cancelled, ..
        } = done
        else {
            unreachable!()
        };
        assert!(!cancelled);
        // The root's own hits are handed over before any subfolder is walked.
        assert!(names.contains(&"a.txt".to_string()), "{names:?}");
        assert!(!names.contains(&"lost.txt".to_string()), "{names:?}");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].hresult, E_FAIL);
        assert!(errors[0].path.to_string_lossy().ends_with("__panic__"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_panicking_coordinator_still_sends_done_with_an_error() {
        let dir = tree("__coordinator_panic__");
        let (tx, rx) = channel();
        let _h = start(8, q(&dir), tx, || {});
        let (_, done) = until_done(&rx);
        let SearchEvent::Done { id, errors, .. } = done else {
            unreachable!()
        };
        assert_eq!(id, 8);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].hresult, E_FAIL);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_search_whose_thread_cannot_start_sends_done_at_once() {
        let dir = tree("__nospawn__");
        let (tx, rx) = channel();
        let _h = start(9, q(&dir), tx, || {});
        // Sent before `start` returned: no thread is left to send it later.
        let done = rx.try_recv().expect("Done is already there");
        let SearchEvent::Done {
            id, errors, stats, ..
        } = done
        else {
            panic!("expected Done, got {done:?}")
        };
        assert_eq!(id, 9);
        assert_eq!(stats.errors, 1);
        assert_eq!(errors.len(), 1, "{errors:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_is_fast_and_max_hits_limits() {
        let dir = std::env::temp_dir().join(format!("sc-search-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for i in 0..40 {
            let d = dir.join(format!("d{i}"));
            std::fs::create_dir_all(&d).unwrap();
            for j in 0..50 {
                std::fs::write(d.join(format!("f{j}.txt")), "x").unwrap();
            }
        }
        // Limit.
        let mut query = q(&dir);
        query.masks = MaskSet::parse("*.txt");
        query.max_hits = Some(100);
        let (tx, rx) = channel();
        let _h = start(2, query, tx, || {});
        let mut got = 0;
        loop {
            match rx.recv_timeout(Duration::from_secs(20)).unwrap() {
                SearchEvent::Batch { hits, .. } => got += hits.len(),
                SearchEvent::Done {
                    limited, cancelled, ..
                } => {
                    assert!(limited && !cancelled);
                    break;
                }
            }
        }
        assert!((100..2000).contains(&got), "got {got}");

        // Cancel right after start: Done must arrive quickly.
        let (tx, rx) = channel();
        let h = start(3, q(&dir), tx, || {});
        std::thread::sleep(Duration::from_millis(5));
        let t = Instant::now();
        h.cancel();
        loop {
            if let SearchEvent::Done { cancelled, .. } =
                rx.recv_timeout(Duration::from_secs(5)).unwrap()
            {
                // Might have finished before the cancel on a fast machine.
                let _ = cancelled;
                break;
            }
        }
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "{:?}",
            t.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
