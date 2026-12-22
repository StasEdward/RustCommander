//! A copy job: scan, create folders, copy files on several lanes, ask about conflicts and
//! errors one at a time, then report a summary.
//!
//! Threads: [`start`] spawns one job thread. It scans, creates the target folders in plan
//! order, then runs the lanes (scoped threads) and, once they all finished, sets folder
//! times. A lane that needs an answer takes the "question" lock, sends the event and waits
//! on the answer slot; other lanes keep copying until they need an answer too.
//!
//! A move runs the same way, with the differences in [`moves`]: whole folders renamed up
//! front when possible, files renamed or copied-then-deleted, emptied sources removed.

mod moves;
mod remote;

use super::file::{Control, Counters, copy_file};
use super::names::{Decision, apply_answer, auto_rename, decide};
use super::plan::{Plan, PlanFile, SourceFacts, plan_from_archive, scan, scan_looked};
use super::{ConflictAnswer, Kind, OverwriteMode, Target};
use crate::mask::MaskSet;
use crate::path::WPath;
use crate::storage::has_seek_penalty;
use moves::{E_NOT_SAME_DEVICE, LinkTarget, Method, link_points_to, same_file, scan_move};
#[cfg(test)]
use moves::{file_id, same_volume};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::Storage::FileSystem::{
    CreateDirectoryW, CreateFileW, DeleteFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, GetFileAttributesExW,
    GetFileExInfoStandard, MOVEFILE_REPLACE_EXISTING, MoveFileExW, OPEN_EXISTING,
    SetFileAttributesW, SetFileTime, WIN32_FILE_ATTRIBUTE_DATA,
};
use windows::core::PCWSTR;

/// Files this large go to the large lane, one at a time.
const LARGE_FROM: u64 = 64 << 20;
/// HRESULT_FROM_WIN32(ERROR_DISK_FULL): an extraction that does not fit the target volume.
pub const E_DISK_FULL: i32 = 0x8007_0070_u32 as i32;

/// The folder the items go into.
fn target_folder(target: &Target) -> WPath {
    target.folder()
}

/// Free-space check for an extraction; tests force a refusal with `__nospace__` in the path.
fn free_space(dir: &WPath, needed: u64) -> Result<(), u64> {
    #[cfg(test)]
    if dir.to_string_lossy().contains("__nospace__") {
        return Err(0);
    }
    crate::archive::extract::free_space_ok(dir, needed)
}
const MAX_LANES: usize = 8;

const E_ACCESSDENIED: i32 = 0x8007_0005u32 as i32;
const E_PATH_NOT_FOUND: i32 = 0x8007_0003u32 as i32;
const E_FILE_EXISTS: i32 = 0x8007_0050u32 as i32;
const E_ALREADY_EXISTS: i32 = 0x8007_00B7u32 as i32;
/// Reported (in `Summary::failed`) for an item whose target is its own source: a move
/// onto itself through another path (a subst drive, a junction, an admin share), or a
/// file link put onto the file it points to. Refused, so nothing is deleted or replaced
/// as if it were a copy. A customer HRESULT (bit 29), so no system error has this code;
/// the UI shows its own text for it.
pub const E_SAME_FILE: i32 = 0xA000_0001u32 as i32;
/// Reported (in `Summary::failed`) for a file link whose existing target was not replaced
/// because where the link points could not be checked (a remote link the symlink
/// evaluation policy will not follow, say): it might be that very file. Another customer
/// HRESULT with its own text in the UI.
pub const E_LINK_UNCHECKED: i32 = 0xA000_0002u32 as i32;
/// A server refused something, or is gone: `ErrorInfo::detail` has its words.
pub const E_REMOTE: i32 = 0xA000_0003u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_DIRECTORY_NOT_SUPPORTED)`: a file cannot replace a folder.
const E_IS_FOLDER: i32 = 0x8007_0150u32 as i32;

const ATTR_READONLY: u32 = 0x1;
const ATTR_HIDDEN: u32 = 0x2;
const ATTR_SYSTEM: u32 = 0x4;
const ATTR_DIRECTORY: u32 = 0x10;
/// Attributes `SetFileAttributesW` accepts: read-only, hidden, system, archive, temporary,
/// offline, not content indexed.
const SETTABLE_ATTRS: u32 = 0x1 | 0x2 | 0x4 | 0x20 | 0x100 | 0x1000 | 0x2000;
/// Attributes that block or hide an overwrite; cleared on the old target before the swap.
const BLOCKING_ATTRS: u32 = ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM;

/// Gives each job its own id for the events channel.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// What to copy, where, and how to treat existing targets.
#[derive(Debug, Clone)]
pub struct JobSpec {
    pub kind: Kind,
    /// Top-level items. With `source_archive` they are display paths inside the archive
    /// (`C:\a.zip\sub\file`) and are extracted, not copied.
    pub sources: Vec<WPath>,
    /// The archive the sources live in, for F5 from inside an archive (read-only: a move
    /// is refused).
    pub source_archive: Option<WPath>,
    /// The password of the archive the job reads or writes (encrypted names or files of
    /// RAR, zip or 7z).
    pub password: Option<crate::archive::Password>,
    /// The target is inside this archive (F5/F6 into it); with `source_archive` the
    /// same archive, a copy or move within it.
    pub target_archive: Option<WPath>,
    /// Changes to an archive (F8, F7, rename, saving an edited file back): `sources`
    /// are not used.
    pub archive_edit: Option<ArchiveEdit>,
    /// Alt+F5: `target_archive` is a new archive (or a zip to add to) packed as this says.
    pub pack: Option<crate::archive::pack::PackOptions>,
    /// The connection to the server that the sources, the target or both are on (see
    /// `crate::remote`); never together with an archive.
    pub remote: Option<crate::sftp::Sftp>,
    pub target: Target,
    pub mask: MaskSet,
    pub mode: OverwriteMode,
}

/// A list of changes to one archive, written in one rewrite.
#[derive(Debug, Clone)]
pub struct ArchiveEdit {
    pub archive: WPath,
    pub changes: Vec<crate::archive::change::Change>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Scanning,
    Running,
    Paused,
    Done,
    Cancelled,
    Failed,
}

/// A snapshot for the progress window. `files_done` and `bytes_done` count every finished
/// file, skipped and failed ones included, so they reach the totals when the job is done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub state: JobState,
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// Bytes of the current file copied so far, and its size.
    pub file_done: u64,
    pub file_total: u64,
    /// Source and target of the current file: the large lane's while it copies, otherwise
    /// the most recently started one.
    pub current: Option<(WPath, WPath)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictInfo {
    pub source: WPath,
    pub target: WPath,
    pub src_size: u64,
    pub src_mtime: u64,
    pub dst_size: u64,
    pub dst_mtime: u64,
    pub dst_attrs: u32,
    /// The existing target is an encrypted zip entry: replacing it stores the new
    /// version without a password (asked even under "Overwrite all"). Never set for a 7z, which
    /// encrypts it again.
    pub dst_encrypted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorInfo {
    /// The source, or the target when the error is about creating it.
    pub path: WPath,
    pub hresult: i32,
    /// Access denied when creating in the target folder (or, for a move, when deleting
    /// a source that was copied).
    pub needs_admin: bool,
    /// "Use Windows copy" may be offered: `needs_admin` and the mask copies everything.
    pub windows_copy_allowed: bool,
    /// More about the error when the job knows it: the missing volume's file name for
    /// `E_VOLUME_MISSING`.
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorAnswer {
    Retry,
    /// Retry with this password from now on (a wrong or missing archive password).
    RetryWith(crate::archive::Password),
    Skip,
    SkipAll,
    Cancel,
    /// Ends the job; every top-level item with work left goes to `Summary::windows_copy`.
    UseWindowsCopy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub state: JobState,
    /// Files copied, or moved for a move. A moved file whose source could not be deleted
    /// counts here too, and its source is also listed in `skipped` or `failed`.
    pub files_copied: u64,
    /// Folders (and folder links) moved whole, each by one rename. What they hold was not
    /// looked at and is not in `files_copied`.
    pub folders_moved: u64,
    /// Files and folders the user chose to skip (conflict or error answers).
    pub skipped: Vec<WPath>,
    /// Items skipped without a question: after "Skip all" on an error, a selected item or
    /// folder the scan could not read (everything else is still copied), or a move or
    /// link whose target is its own source.
    pub failed: Vec<(WPath, i32)>,
    pub links_not_copied: Vec<WPath>,
    /// F6 out of an archive: entries the panel does not show (devices, FIFOs), which stayed
    /// in the archive with their folders.
    pub kept_in_archive: Vec<WPath>,
    /// Top-level items handed to `IFileOperation`.
    pub windows_copy: Vec<WPath>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobEvent {
    Conflict(ConflictInfo),
    Error(ErrorInfo),
    Finished(Summary),
}

#[derive(Debug, Clone)]
enum Answer {
    Conflict(ConflictAnswer),
    Error(ErrorAnswer),
}

/// One copying thread's progress.
#[derive(Debug, Default)]
struct Lane {
    counters: Counters,
    /// Source and target of the file this lane started last.
    current: Mutex<Option<(WPath, WPath)>>,
    busy: AtomicBool,
}

/// State shared by the handle, the job thread and the lanes.
#[derive(Debug)]
struct Shared {
    ctl: Control,
    state: Mutex<JobState>,
    files_total: AtomicU64,
    bytes_total: AtomicU64,
    files_done: AtomicU64,
    /// Bytes of files finished outside the lanes' counters: skipped, failed, or moved
    /// with their folder in one rename.
    bytes_passed: AtomicU64,
    lanes: Mutex<Vec<Arc<Lane>>>,
    last_lane: AtomicUsize,
    answer: Mutex<Option<Answer>>,
    answer_cv: Condvar,
    /// The archive password given to "Retry with password", for the rest of the job.
    new_password: Mutex<Option<crate::archive::Password>>,
    /// Held closed while a queued job waits for its turn.
    gate: Arc<Gate>,
    /// Test hooks: one-pass extractions and single-entry extractions of archive sources.
    #[cfg(test)]
    archive_passes: AtomicUsize,
    #[cfg(test)]
    archive_singles: AtomicUsize,
}

impl Shared {
    fn new(gate: Arc<Gate>) -> Shared {
        Shared {
            ctl: Control::default(),
            state: Mutex::new(JobState::Queued),
            files_total: AtomicU64::new(0),
            bytes_total: AtomicU64::new(0),
            files_done: AtomicU64::new(0),
            bytes_passed: AtomicU64::new(0),
            lanes: Mutex::new(Vec::new()),
            last_lane: AtomicUsize::new(0),
            answer: Mutex::new(None),
            answer_cv: Condvar::new(),
            new_password: Mutex::new(None),
            gate,
            #[cfg(test)]
            archive_passes: AtomicUsize::new(0),
            #[cfg(test)]
            archive_singles: AtomicUsize::new(0),
        }
    }
}

/// Holds a job back until the queue opens it, and tells the queue when the job is over.
#[derive(Debug)]
pub(crate) struct Gate {
    /// `(open, finished)`.
    st: Mutex<(bool, bool)>,
    cv: Condvar,
}

impl Gate {
    pub(crate) fn new(open: bool) -> Arc<Gate> {
        Arc::new(Gate {
            st: Mutex::new((open, false)),
            cv: Condvar::new(),
        })
    }

    pub(crate) fn open(&self) {
        lock(&self.st).0 = true;
        self.cv.notify_all();
    }

    /// Wakes a waiting job after its cancel flag was set.
    fn poke(&self) {
        // Under the lock, so the waiter cannot miss the flag between its check and its wait.
        let _g = lock(&self.st);
        self.cv.notify_all();
    }

    /// Blocks until open or cancelled; returns whether the job may run.
    fn wait_open(&self, ctl: &Control) -> bool {
        let mut st = lock(&self.st);
        while !st.0 && !ctl.is_cancelled() {
            st = self.cv.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
        !ctl.is_cancelled()
    }

    /// The job sent its `Finished` event (or never started).
    fn set_finished(&self) {
        lock(&self.st).1 = true;
        self.cv.notify_all();
    }

    pub(crate) fn wait_finished(&self) {
        let mut st = lock(&self.st);
        while !st.1 {
            st = self.cv.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Controls one running job. Cheap to clone; every clone controls the same job.
#[derive(Debug, Clone)]
pub struct JobHandle {
    id: u64,
    shared: Arc<Shared>,
    /// The archive whose password the job may ask for.
    password_archive: Option<WPath>,
}

impl JobHandle {
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The archive a password question of this job is about: the one it reads, else the one
    /// it writes.
    pub fn password_archive(&self) -> Option<&WPath> {
        self.password_archive.as_ref()
    }

    pub fn progress(&self) -> Progress {
        let s = &*self.shared;
        let base = *lock(&s.state);
        let state = if base == JobState::Running && *lock(&s.ctl.paused) {
            JobState::Paused
        } else {
            base
        };
        let lanes = lock(&s.lanes);
        let bytes_done = s.bytes_passed.load(Ordering::Relaxed)
            + lanes
                .iter()
                .map(|l| l.counters.bytes_done.load(Ordering::Relaxed))
                .sum::<u64>();
        let shown = match lanes.first() {
            Some(large) if lanes.len() > 1 && large.busy.load(Ordering::Relaxed) => Some(large),
            _ => lanes.get(s.last_lane.load(Ordering::Relaxed)),
        };
        let (file_done, file_total, current) = match shown {
            Some(l) => (
                l.counters.file_done.load(Ordering::Relaxed),
                l.counters.file_total.load(Ordering::Relaxed),
                lock(&l.current).clone(),
            ),
            None => (0, 0, None),
        };
        Progress {
            state,
            files_done: s.files_done.load(Ordering::Relaxed),
            files_total: s.files_total.load(Ordering::Relaxed),
            bytes_done,
            bytes_total: s.bytes_total.load(Ordering::Relaxed),
            file_done,
            file_total,
            current,
        }
    }

    /// Lanes stop before their next file, or at the next chunk of the one they copy.
    pub fn pause(&self) {
        self.shared.ctl.pause();
    }

    pub fn resume(&self) {
        self.shared.ctl.resume();
    }

    /// Stops the job, paused lanes and a pending question included. Files being copied
    /// are removed; finished ones stay.
    pub fn cancel(&self) {
        self.shared.ctl.cancel();
        self.shared.gate.poke();
        // Under the answer lock, so a lane cannot miss it between its check and its wait.
        let _slot = lock(&self.shared.answer);
        self.shared.answer_cv.notify_all();
    }

    pub fn answer_conflict(&self, a: ConflictAnswer) {
        self.answer(Answer::Conflict(a));
    }

    pub fn answer_error(&self, a: ErrorAnswer) {
        self.answer(Answer::Error(a));
    }

    fn answer(&self, a: Answer) {
        *lock(&self.shared.answer) = Some(a);
        self.shared.answer_cv.notify_all();
    }
}

/// Starts a job on its own thread. Every event is sent with the job's id, followed by a
/// call to `wake`; the last one is always `Finished`.
pub fn start(
    spec: JobSpec,
    events: Sender<(u64, JobEvent)>,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> JobHandle {
    start_gated(spec, events, wake, Gate::new(true))
}

/// [`start`] with a gate: the job reports `Queued` and does nothing (no scan, no target)
/// until the gate opens. Cancelling it meanwhile finishes it `Cancelled`. The gate is marked
/// finished once `Finished` was sent.
pub(crate) fn start_gated(
    spec: JobSpec,
    events: Sender<(u64, JobEvent)>,
    wake: Arc<dyn Fn() + Send + Sync>,
    gate: Arc<Gate>,
) -> JobHandle {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let shared = Arc::new(Shared::new(gate));
    let handle = JobHandle {
        id,
        shared: shared.clone(),
        password_archive: (spec.source_archive.as_ref())
            .or(spec.target_archive.as_ref())
            .or(spec.archive_edit.as_ref().map(|e| &e.archive))
            .cloned(),
    };
    let (fallback_events, fallback_wake) = (events.clone(), wake.clone());
    let spawned = std::thread::Builder::new()
        .name(format!("copy-job-{id}"))
        .spawn(move || {
            let mut exit = ExitGuard {
                id,
                shared,
                events,
                wake,
                sent: false,
            };
            let summary = if exit.shared.gate.wait_open(&exit.shared.ctl) {
                run_job(id, &spec, &exit.shared, &exit.events, &*exit.wake)
            } else {
                Summary {
                    state: JobState::Cancelled,
                    ..empty_summary()
                }
            };
            *lock(&exit.shared.state) = summary.state;
            let _ = exit.events.send((id, JobEvent::Finished(summary)));
            exit.sent = true;
            (exit.wake)();
        });
    if spawned.is_err() {
        *lock(&handle.shared.state) = JobState::Failed;
        let summary = Summary {
            state: JobState::Failed,
            ..empty_summary()
        };
        let _ = fallback_events.send((id, JobEvent::Finished(summary)));
        fallback_wake();
        handle.shared.gate.set_finished();
    }
    handle
}

/// Ends the job thread's work however it exits. If the thread unwinds before `Finished`
/// was sent (a panic in the job or a lane), it reports a `Failed` job so the UI and the
/// queue never wait for it; the gate is always marked finished.
struct ExitGuard {
    id: u64,
    shared: Arc<Shared>,
    events: Sender<(u64, JobEvent)>,
    wake: Arc<dyn Fn() + Send + Sync>,
    sent: bool,
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        if !self.sent {
            *lock(&self.shared.state) = JobState::Failed;
            let summary = Summary {
                state: JobState::Failed,
                ..empty_summary()
            };
            let _ = self.events.send((self.id, JobEvent::Finished(summary)));
            // A second panic while unwinding would abort the process.
            let wake = &self.wake;
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake()));
        }
        self.shared.gate.set_finished();
    }
}

fn empty_summary() -> Summary {
    Summary {
        state: JobState::Done,
        files_copied: 0,
        folders_moved: 0,
        skipped: Vec::new(),
        failed: Vec::new(),
        links_not_copied: Vec::new(),
        kept_in_archive: Vec::new(),
        windows_copy: Vec::new(),
    }
}

/// The archive password a job uses now: the one it was started with, or a later one.
fn password_now(spec: &JobSpec, sh: &Shared) -> Option<crate::archive::Password> {
    let new = lock(&sh.new_password).clone();
    new.or_else(|| spec.password.clone())
}

fn is_password_error(hr: i32) -> bool {
    use crate::archive::{E_PASSWORD_REQUIRED, E_WRONG_PASSWORD, E_WRONG_PASSWORD_OR_DAMAGED};
    [
        E_PASSWORD_REQUIRED,
        E_WRONG_PASSWORD,
        E_WRONG_PASSWORD_OR_DAMAGED,
    ]
    .contains(&hr)
}

fn file_name(p: &WPath) -> Option<String> {
    p.parent().map(|(_, name)| String::from_utf16_lossy(&name))
}

fn size_of(p: &WPath) -> u64 {
    std::fs::metadata(p.to_extended_os()).map_or(0, |m| m.len())
}

/// How many bytes a change adds to an archive.
fn added(c: &crate::archive::change::Change) -> u64 {
    match c {
        crate::archive::change::Change::AddFile { source, .. } => size_of(source),
        _ => 0,
    }
}

/// What an error's question can add from the archive: the missing volume's name, the
/// archive's name for a password prompt, or the dictionary size for the memory limit.
fn error_detail(
    archive: Option<&(WPath, Arc<crate::archive::ArchiveIndex>)>,
    hr: i32,
) -> Option<String> {
    let (a, ix) = archive?;
    match hr {
        crate::archive::E_VOLUME_MISSING => ix.missing_volume.as_ref().and_then(file_name),
        hr if is_password_error(hr) => file_name(a),
        crate::archive::E_MEMORY_LIMIT => crate::archive::dictionary_text(ix.max_dictionary),
        _ => None,
    }
}

/// RAR members with dictionaries above this run on one lane: several decoders each holding
/// up to 4 GiB would add up.
const RAR_BIG_DICTIONARY: u64 = 256 << 20;

/// An F5 job from this archive runs on one lane (large RAR5/7 dictionaries).
fn rar_needs_one_lane(index: &crate::archive::ArchiveIndex) -> bool {
    index.format == crate::archive::Format::Rar && index.max_dictionary > RAR_BIG_DICTIONARY
}

fn run_job(
    id: u64,
    spec: &JobSpec,
    sh: &Shared,
    events: &Sender<(u64, JobEvent)>,
    wake: &(dyn Fn() + Send + Sync),
) -> Summary {
    // A folder selected with something inside it is done once, with what it holds.
    let on_disk = spec.source_archive.is_none();
    let outer;
    // On a server `a` and `A` are two files, and a selection is of one folder.
    let on_server = spec.sources.iter().any(WPath::is_remote);
    // Every selected item is looked at once, here, for all the steps before the files.
    let local = on_disk && !on_server && spec.archive_edit.is_none();
    let facts = if local {
        SourceFacts::look(&spec.sources, crate::copy::plan::LIST_FROM)
    } else {
        SourceFacts::default()
    };
    let kept = if on_server {
        None
    } else {
        outermost_sources(&spec.sources, on_disk, &facts)
    };
    let spec = match kept {
        Some(sources) => {
            outer = JobSpec {
                sources,
                ..spec.clone()
            };
            &outer
        }
        None => spec,
    };
    run_job_listing(id, spec, sh, events, wake, None, &facts)
}

/// The sources without the ones that lie inside another selected source, and without
/// repeats; None when there is nothing to leave out. A folder and its own subfolder can
/// be selected together on a search results tab or dropped from elsewhere: the subfolder
/// goes with its folder anyway, and planning it again would copy it twice and, for a
/// move, ask false overwrite questions and fail on files already moved.
///
/// Paths are compared ignoring case. With `on_disk` (not inside an archive), selected
/// folders are also compared by file id, links followed above the item, so another path
/// to a selected folder (a junction, a subst drive, an admin share) counts as that
/// folder. Files are never compared by id: two names of one file (hard links) both stay.
/// The first of repeated items stays, and the order is kept.
fn outermost_sources(sources: &[WPath], on_disk: bool, facts: &SourceFacts) -> Option<Vec<WPath>> {
    if sources.len() < 2 {
        return None;
    }
    let key = |w: &[u16]| {
        let mut k = String::from_utf16_lossy(w).to_uppercase();
        while k.ends_with('\\') {
            k.pop();
        }
        k
    };
    let mut first_of: HashMap<String, usize> = HashMap::new();
    for (k, s) in sources.iter().enumerate() {
        first_of.entry(key(s.as_wide())).or_insert(k);
    }
    // Selected folders by id (a link by its own id), the first of each.
    let mut folder_ids: HashMap<(u32, u32, u32), usize> = HashMap::new();
    let mut own_id = vec![None; sources.len()];
    if on_disk {
        for (k, s) in sources.iter().enumerate() {
            if facts.of(s).is_ok_and(|f| f.is_dir()) {
                own_id[k] = moves::file_id(s);
                if let Some(id) = own_id[k] {
                    folder_ids.entry(id).or_insert(k);
                }
            }
        }
    }
    // Ids of the folders above the items: they share parents, so each is opened once.
    let mut above: HashMap<String, Option<(u32, u32, u32)>> = HashMap::new();
    // The selected items each one lies in (or repeats).
    let mut holders: Vec<Vec<usize>> = vec![Vec::new(); sources.len()];
    for (k, s) in sources.iter().enumerate() {
        let w = s.as_wide();
        let own = key(w);
        let h = &mut holders[k];
        if first_of[&own] != k {
            h.push(first_of[&own]);
        }
        if let Some(&j) = own_id[k].and_then(|id| folder_ids.get(&id))
            && j != k
        {
            h.push(j);
        }
        for i in (1..w.len()).filter(|&i| w[i] == u16::from(b'\\')) {
            let p = key(&w[..i]);
            if p != own
                && let Some(&j) = first_of.get(&p)
            {
                h.push(j);
            }
        }
        if !folder_ids.is_empty() {
            let mut at = s.parent();
            while let Some((folder, _)) = at {
                let id = *above
                    .entry(key(folder.as_wide()))
                    .or_insert_with(|| moves::followed_id(&folder));
                if let Some(&j) = id.and_then(|id| folder_ids.get(&id))
                    && j != k
                {
                    h.push(j);
                }
                at = folder.parent();
            }
        }
    }
    if holders.iter().all(Vec::is_empty) {
        return None;
    }
    // An item goes when an item holding it stays, or goes itself inside one that stays.
    // Junctions can make items hold each other in a ring with none outside: they all
    // stay then, rather than none of them being done.
    let mut keep: Vec<Option<bool>> = holders
        .iter()
        .map(|h| h.is_empty().then_some(true))
        .collect();
    loop {
        let mut changed = false;
        for k in 0..sources.len() {
            if keep[k].is_none() && holders[k].iter().any(|&j| keep[j].is_some()) {
                keep[k] = Some(false);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let kept: Vec<WPath> = sources
        .iter()
        .zip(&keep)
        .filter(|(_, k)| k.unwrap_or(true))
        .map(|(s, _)| s.clone())
        .collect();
    (kept.len() < sources.len()).then_some(kept)
}

/// `run_job`; with `copied`, also lists there the source of every file that was copied.
fn run_job_listing(
    id: u64,
    spec: &JobSpec,
    sh: &Shared,
    events: &Sender<(u64, JobEvent)>,
    wake: &(dyn Fn() + Send + Sync),
    copied: Option<&mut Vec<WPath>>,
    facts: &SourceFacts,
) -> Summary {
    #[cfg(test)]
    if spec
        .sources
        .iter()
        .any(|p| p.to_string_lossy().contains("__panic__"))
    {
        panic!("test hook: job panics");
    }
    if let Some(sftp) = &spec.remote {
        return remote::run(id, spec, sh, events, wake, sftp);
    }
    if spec.pack.is_some() {
        return run_pack(id, spec, sh, events, wake);
    }
    if spec.archive_edit.is_some() || spec.target_archive.is_some() {
        return run_archive_write(id, spec, sh, events, wake);
    }
    let mut summary = empty_summary();
    let moving = spec.kind == Kind::Move;
    *lock(&sh.state) = JobState::Scanning;
    // Move: selected folder links move as one item, never emptied (see `moves`).
    let links: Vec<bool> = if moving {
        (spec.sources.iter())
            .map(|s| facts.of(s).is_ok_and(|f| f.is_dir() && f.link))
            .collect()
    } else {
        Vec::new()
    };
    // Reading an archive: no rewrite of it may replace the file while this job runs
    // (and a rewrite already running is waited for).
    let _reading = match &spec.source_archive {
        Some(a) if !moving => match crate::archive::gate::read(a, &sh.ctl.cancel) {
            Some(g) => Some(g),
            None => {
                summary.state = JobState::Cancelled;
                return summary;
            }
        },
        _ => None,
    };
    // Archive sources: read-only, planned from the archive's index.
    let archive = match &spec.source_archive {
        // F6 out of an archive: extract, then remove what was extracted. RAR is
        // read-only.
        Some(a) if moving => {
            match crate::archive::index_for(a, spec.password.as_ref(), &sh.ctl.cancel) {
                Ok(ix) if crate::archive::write::is_writable(ix.format) => {
                    return move_out_of_archive(id, spec, sh, events, wake, a, &ix);
                }
                Ok(_) => summary
                    .failed
                    .push((a.clone(), crate::archive::E_READ_ONLY)),
                Err(hr) => summary.failed.push((a.clone(), hr)),
            }
            summary.state = JobState::Failed;
            return summary;
        }
        Some(a) => match crate::archive::index_for(a, spec.password.as_ref(), &sh.ctl.cancel) {
            Ok(index) => Some((a.clone(), index)),
            Err(hr) => {
                summary.state = JobState::Failed;
                summary.failed.push((a.clone(), hr));
                return summary;
            }
        },
        None => None,
    };
    // A move, before anything is scanned: what can go in one rename goes now. A tree of
    // any size is then moved at once and never read; only the rest is planned.
    let rest;
    let (spec, links) = if moving {
        // Running, not scanning: this is the job's work already, and it waits while the
        // job is paused, which only a running job shows.
        *lock(&sh.state) = JobState::Running;
        let (moved, sources, links) = moves::rename_first(spec, &links, facts, &sh.ctl);
        *lock(&sh.state) = JobState::Scanning;
        summary.folders_moved = moved;
        rest = JobSpec {
            sources,
            ..spec.clone()
        };
        (&rest, links)
    } else {
        (spec, links)
    };
    // What cannot be read is listed in the plan and reported as failed; the rest goes on.
    let plan = if let Some((a, index)) = &archive {
        plan_from_archive(index, a, &spec.sources, &spec.target, &spec.mask)
    } else if moving {
        scan_move(spec, &links, facts, &sh.ctl.cancel)
    } else {
        scan_looked(
            &spec.sources,
            &spec.target,
            &spec.mask,
            &sh.ctl.cancel,
            facts,
        )
    };
    summary.links_not_copied = plan.links_skipped.clone();
    if sh.ctl.is_cancelled() {
        summary.state = JobState::Cancelled;
        summary.failed = plan.unreadable;
        return summary;
    }
    sh.files_total
        .store(plan.files.len() as u64, Ordering::Relaxed);
    sh.bytes_total.store(plan.bytes, Ordering::Relaxed);
    // Extraction: refuse up front what cannot fit, rather than fail halfway.
    if archive.is_some()
        && let Err(_available) = free_space(&target_folder(&spec.target), plan.bytes)
    {
        summary.state = JobState::Failed;
        summary
            .failed
            .push((target_folder(&spec.target), E_DISK_FULL));
        return summary;
    }
    *lock(&sh.state) = JobState::Running;

    let mut job = Job::new(id, spec, sh, events, wake, &plan);
    job.link_item = links;
    job.archive = archive;
    job.list_copied = copied.is_some();
    if job.ensure_root() {
        if moving {
            job.move_whole_folders();
        }
        if !sh.ctl.is_cancelled() {
            job.create_dirs();
        }
        if !sh.ctl.is_cancelled() {
            job.copy_files();
        }
    }
    job.set_dir_times();
    if moving {
        job.remove_empty_sources();
        job.links_left(&mut summary.links_not_copied);
    }
    if let Some(out) = copied {
        *out = std::mem::take(&mut lock(&job.totals).copied);
    }
    job.finish(summary)
}

/// The mode for a conflict on an archive entry: an encrypted entry is never replaced
/// without a question ("Overwrite all" and "Overwrite older" ask for it).
fn archive_mode(mode: OverwriteMode, encrypted: bool) -> OverwriteMode {
    match mode {
        OverwriteMode::OverwriteAll | OverwriteMode::OverwriteOlder if encrypted => {
            OverwriteMode::Ask
        }
        m => m,
    }
}

/// The path inside `archive` of the display path `p` (`archive\inner`), `""` for the
/// archive's root; None when `p` is not inside it.
fn inner_of(archive: &WPath, p: &WPath) -> Option<String> {
    let (a, d) = (archive.as_wide(), p.as_wide());
    let up = |s: &[u16]| String::from_utf16_lossy(s).to_uppercase();
    if d.len() < a.len() || up(&d[..a.len()]) != up(a) {
        return None;
    }
    if d.len() == a.len() {
        return Some(String::new());
    }
    (d[a.len()] == u16::from(b'\\')).then(|| String::from_utf16_lossy(&d[a.len() + 1..]))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn same_archive(a: &WPath, b: &WPath) -> bool {
    let k = |p: &WPath| crate::archive::set_key(p).to_string_lossy().to_uppercase();
    k(a) == k(b)
}

/// Files of a pack that are not taken: those skipped when they could not be opened (already
/// reported), and a new zip itself, which a selected folder holds.
struct PackSkip {
    sources: HashSet<Vec<u16>>,
    /// The zip did not exist before this job: what holds it is not refused as its own source.
    new_archive: bool,
}

impl PackSkip {
    fn has(&self, p: &WPath) -> bool {
        self.sources.contains(&upper_wide(p))
    }
}

fn upper_wide(p: &WPath) -> Vec<u16> {
    String::from_utf16_lossy(p.as_wide())
        .to_uppercase()
        .encode_utf16()
        .collect()
}

/// Whether a file planned for a pack is no longer what was planned: then a Move keeps it.
fn changed_since_planned(f: &PlanFile) -> bool {
    std::fs::metadata(f.source.to_extended_os()).map_or(true, |m| m.len() != f.size)
}

/// Alt+F5: packs the sources into `spec.target_archive`. Every file is opened once first:
/// one that cannot be is asked about (Retry / Skip), before anything is written. A zip
/// then goes the way of F5 into a zip (an empty one is made first when there is none, and
/// removed again if the job does not end with something in it); the other formats are
/// written in one stream into a temporary file next to the target, which replaces it only
/// when it is complete. Nothing is packed when every file was skipped or refused.
fn run_pack(
    id: u64,
    spec: &JobSpec,
    sh: &Shared,
    events: &Sender<(u64, JobEvent)>,
    wake: &(dyn Fn() + Send + Sync),
) -> Summary {
    use crate::archive::pack::{PackFormat, PackItem, temp_path, write_stream_counting};
    let mut summary = empty_summary();
    let (Some(options), Some(archive)) = (&spec.pack, &spec.target_archive) else {
        return summary;
    };
    let exists = std::fs::metadata(archive.to_extended_os()).is_ok();
    *lock(&sh.state) = JobState::Scanning;
    let lane = Arc::new(Lane::default());
    *lock(&sh.lanes) = vec![lane.clone()];
    let plan = scan(&spec.sources, &spec.target, &spec.mask, &sh.ctl.cancel);
    summary.links_not_copied = plan.links_skipped.clone();
    summary.failed.extend(plan.unreadable.iter().cloned());
    if sh.ctl.is_cancelled() {
        summary.state = JobState::Cancelled;
        return summary;
    }
    let job = Job::new(id, spec, sh, events, wake, &plan);
    // An archive that exists, packed into itself through a selected folder that holds it:
    // that item is refused, as F5 into a zip refuses it. (A zip's own pass does this too.)
    let above = if exists && options.format != PackFormat::Zip {
        moves::ids_up_from(archive)
    } else {
        Vec::new()
    };
    let own: Vec<bool> = spec
        .sources
        .iter()
        .map(|s| moves::file_id(s).is_some_and(|id| above.contains(&id)))
        .collect();
    for (s, _) in spec.sources.iter().zip(&own).filter(|(_, o)| **o) {
        summary.failed.push((s.clone(), E_SAME_FILE));
    }
    let refused = |top: Option<usize>| top.is_some_and(|k| own[k]);
    let target_key = upper_wide(archive);
    let mut skip = PackSkip {
        sources: HashSet::from([target_key.clone()]),
        new_archive: !exists,
    };
    let mut taken = Vec::new();
    for (i, f) in plan.files.iter().enumerate() {
        if refused(job.file_top[i]) || upper_wide(&f.source) == target_key {
            continue;
        }
        loop {
            if sh.ctl.is_cancelled() {
                summary.state = JobState::Cancelled;
                return summary;
            }
            match std::fs::File::open(f.source.to_extended_os()) {
                Ok(_) => {
                    taken.push(i);
                    break;
                }
                Err(e) => match job.ask_error(&f.source, crate::archive::io_hr(&e), false, false) {
                    Choice::Retry => continue,
                    Choice::Stop => {
                        summary.state = JobState::Cancelled;
                        return summary;
                    }
                    Choice::Skip | Choice::SkipSilently => {
                        summary.skipped.push(f.source.clone());
                        skip.sources.insert(upper_wide(&f.source));
                        break;
                    }
                },
            }
        }
    }
    let nothing_left = |s: &Summary| !s.skipped.is_empty() || !s.failed.is_empty();
    if taken.is_empty() && nothing_left(&summary) {
        summary.state = JobState::Failed;
        return summary;
    }
    if options.format == PackFormat::Zip {
        if !exists && let Err(hr) = crate::archive::zip_write::create_empty(archive) {
            summary.state = JobState::Failed;
            summary.failed.push((archive.clone(), hr));
            return summary;
        }
        let mut written = run_archive_write_with(id, spec, sh, events, wake, Some(&skip));
        written.skipped.extend(summary.skipped);
        written.failed.extend(summary.failed);
        let empty = written.files_copied == 0 && nothing_left(&written);
        if empty && written.state == JobState::Done {
            written.state = JobState::Failed;
        }
        if !exists && written.state != JobState::Done {
            let _ = std::fs::remove_file(archive.to_extended_os());
        }
        return written;
    }
    let mut items = Vec::new();
    for (i, d) in plan.dirs.iter().enumerate() {
        if let Some(inner) = inner_of(archive, &d.target)
            && !inner.is_empty()
            && !refused(job.dir_top[i])
        {
            items.push(PackItem {
                source: None,
                inner,
                size: 0,
                mtime: d.mtime,
                attrs: d.attrs,
            });
        }
    }
    let mut done: Vec<&PlanFile> = Vec::new();
    for &i in &taken {
        let f = &plan.files[i];
        if let Some(inner) = inner_of(archive, &f.target) {
            items.push(PackItem {
                source: Some(f.source.clone()),
                inner,
                size: f.size,
                mtime: f.mtime,
                attrs: f.attrs,
            });
            done.push(f);
        }
    }
    sh.files_total.store(done.len() as u64, Ordering::Relaxed);
    sh.bytes_total
        .store(done.iter().map(|f| f.size).sum(), Ordering::Relaxed);
    *lock(&sh.state) = JobState::Running;
    let temp = temp_path(archive);
    loop {
        if done.is_empty() && nothing_left(&summary) {
            summary.state = JobState::Failed;
            return summary;
        }
        lane.counters.bytes_done.store(0, Ordering::Relaxed);
        sh.files_done.store(0, Ordering::Relaxed);
        let packed = write_stream_counting(
            &temp,
            &items,
            options,
            &sh.ctl,
            &lane.counters,
            &sh.files_done,
        );
        match packed {
            Ok(()) => break,
            Err((_, hr)) if hr == crate::copy::file::E_ABORTED => {
                summary.state = JobState::Cancelled;
                return summary;
            }
            Err((on, hr)) => {
                match job.ask_error(on.as_ref().unwrap_or(archive), hr, false, false) {
                    Choice::Retry => continue,
                    Choice::Stop => {
                        summary.state = JobState::Cancelled;
                        return summary;
                    }
                    // A file that failed in the stream: the archive is written again without it.
                    Choice::Skip | Choice::SkipSilently if on.is_some() => {
                        let on = on.expect("checked");
                        items.retain(|it| it.source.as_ref() != Some(&on));
                        done.retain(|f| f.source != on);
                        summary.skipped.push(on);
                    }
                    Choice::Skip | Choice::SkipSilently => {
                        summary.state = JobState::Failed;
                        summary.failed.push((archive.clone(), hr));
                        return summary;
                    }
                }
            }
        }
    }
    if let Err((state, hr)) = put_in_place(&job, &temp, archive, exists, &sh.ctl) {
        let _ = std::fs::remove_file(temp.to_extended_os());
        summary.state = state;
        if let Some(hr) = hr {
            summary.failed.push((archive.clone(), hr));
        }
        return summary;
    }
    summary.files_copied = done.len() as u64;
    sh.files_done.store(done.len() as u64, Ordering::Relaxed);
    if spec.kind == Kind::Move {
        for f in &done {
            if changed_since_planned(f) {
                summary
                    .failed
                    .push((f.source.clone(), crate::archive::E_SOURCE_CHANGED));
                continue;
            }
            if let Err(hr) = moves::delete_moved(&f.source) {
                summary.failed.push((f.source.clone(), hr));
            }
        }
        const E_DIR_NOT_EMPTY: i32 = 0x8007_0091_u32 as i32;
        for (i, d) in plan.dirs.iter().enumerate().rev() {
            if !refused(job.dir_top[i])
                && let Err(hr) = moves::remove_moved_dir(&d.source, d.attrs)
                && hr != E_DIR_NOT_EMPTY
            {
                summary.failed.push((d.source.clone(), hr));
            }
        }
    }
    summary.state = JobState::Done;
    summary
}

/// Moves the finished `temp` to `archive`, replacing it (the user agreed to that): a
/// read-only one too, and under the archive's write gate, so that no extraction of ours
/// reads it meanwhile. A failure is asked about, and Retry tries again: the packed data
/// stays in `temp` until then. Else how the job ends, with the error to report.
fn put_in_place(
    job: &Job,
    temp: &WPath,
    archive: &WPath,
    exists: bool,
    ctl: &Control,
) -> Result<(), (JobState, Option<i32>)> {
    loop {
        let result = {
            let Some(_writing) = crate::archive::gate::write(archive, &ctl.cancel) else {
                return Err((JobState::Cancelled, None));
            };
            if exists && let Ok(m) = std::fs::metadata(archive.to_extended_os()) {
                let mut p = m.permissions();
                if p.readonly() {
                    #[allow(clippy::permissions_set_readonly_false)]
                    p.set_readonly(false);
                    let _ = std::fs::set_permissions(archive.to_extended_os(), p);
                }
            }
            std::fs::rename(temp.to_extended_os(), archive.to_extended_os())
        };
        match result {
            Ok(()) => return Ok(()),
            Err(e) => {
                let hr = crate::archive::io_hr(&e);
                match job.ask_error(archive, hr, false, false) {
                    Choice::Retry => continue,
                    Choice::Stop => return Err((JobState::Cancelled, None)),
                    Choice::Skip | Choice::SkipSilently => {
                        return Err((JobState::Failed, Some(hr)));
                    }
                }
            }
        }
    }
}
/// How a rewrite writes the files it adds: as the pack says, else as F5 into a zip.
fn new_entries(spec: &JobSpec) -> crate::archive::zip_write::NewEntries {
    match &spec.pack {
        Some(p) => crate::archive::zip_write::NewEntries {
            level: p.level.zip(),
            password: p.password.clone(),
        },
        None => Default::default(),
    }
}

/// Rewrites `archive` with `changes` under its write gate; errors ask Retry/Skip like a
/// copy error. True when written, false when given up (reported in `summary`).
fn write_changes(
    job: &Job,
    archive: &WPath,
    changes: &[crate::archive::change::Change],
    new: &crate::archive::zip_write::NewEntries,
    counters: &Counters,
    summary: &mut Summary,
) -> bool {
    loop {
        // Again from the start after a Retry.
        counters.bytes_done.store(0, Ordering::Relaxed);
        let password = job.password();
        match crate::archive::write::rewrite(
            archive,
            changes,
            new,
            password.as_ref(),
            job.ctl(),
            counters,
        ) {
            Ok(done) => {
                let kept = done.kept.iter().map(|inner| archive.join(&wide(inner)));
                summary.kept_in_archive.extend(kept);
                return true;
            }
            Err(crate::copy::file::E_ABORTED) => {
                summary.state = JobState::Cancelled;
                return false;
            }
            Err(hr) => match job.ask_error(archive, hr, false, false) {
                Choice::Retry => continue,
                Choice::Stop => {
                    summary.state = JobState::Cancelled;
                    return false;
                }
                _ => {
                    summary.state = JobState::Failed;
                    summary.failed.push((archive.clone(), hr));
                    return false;
                }
            },
        }
    }
}

/// F5/F6 into an archive (from disk, or within the same one) and archive edits (F8, F7,
/// rename, save-back): decided like a copy, written in one rewrite under the archive's
/// write gate. Sources of a move into it are deleted only after the rewrite.
fn run_archive_write(
    id: u64,
    spec: &JobSpec,
    sh: &Shared,
    events: &Sender<(u64, JobEvent)>,
    wake: &(dyn Fn() + Send + Sync),
) -> Summary {
    run_archive_write_with(id, spec, sh, events, wake, None)
}

/// `run_archive_write`, for a pack leaving out what `skip` names.
fn run_archive_write_with(
    id: u64,
    spec: &JobSpec,
    sh: &Shared,
    events: &Sender<(u64, JobEvent)>,
    wake: &(dyn Fn() + Send + Sync),
    skip: Option<&PackSkip>,
) -> Summary {
    use crate::archive::change::Change;
    let mut summary = empty_summary();
    *lock(&sh.state) = JobState::Scanning;
    let lane = Arc::new(Lane::default());
    *lock(&sh.lanes) = vec![lane.clone()];
    let archive = match (&spec.archive_edit, &spec.target_archive) {
        (Some(e), _) => e.archive.clone(),
        (None, Some(a)) => a.clone(),
        (None, None) => return summary,
    };
    // Wait for the reads and writes running on the archive; nobody starts one meanwhile.
    let Some(_writing) = crate::archive::gate::write(&archive, &sh.ctl.cancel) else {
        summary.state = JobState::Cancelled;
        return summary;
    };
    let empty = Plan::default();
    if let Some(edit) = &spec.archive_edit {
        *lock(&sh.state) = JobState::Running;
        sh.files_total
            .store(edit.changes.len() as u64, Ordering::Relaxed);
        sh.bytes_total.store(
            size_of(&archive) + edit.changes.iter().map(added).sum::<u64>(),
            Ordering::Relaxed,
        );
        let job = Job::new(id, spec, sh, events, wake, &empty);
        if write_changes(
            &job,
            &archive,
            &edit.changes,
            &Default::default(),
            &lane.counters,
            &mut summary,
        ) {
            summary.state = JobState::Done;
            summary.files_copied = edit.changes.len() as u64;
        }
        return summary;
    }
    let index = loop {
        let password = password_now(spec, sh);
        let hr = match crate::archive::index_for(&archive, password.as_ref(), &sh.ctl.cancel) {
            Ok(ix) if crate::archive::write::is_writable(ix.format) => break ix,
            Ok(_) => crate::archive::E_READ_ONLY,
            Err(hr) => hr,
        };
        if is_password_error(hr) {
            let job = Job::new(id, spec, sh, events, wake, &empty);
            match job.ask_error(&archive, hr, false, false) {
                Choice::Retry => continue,
                Choice::Stop => {
                    summary.state = JobState::Cancelled;
                    return summary;
                }
                _ => {}
            }
        }
        summary.state = JobState::Failed;
        summary.failed.push((archive.clone(), hr));
        return summary;
    };
    let within = spec
        .source_archive
        .as_ref()
        .is_some_and(|s| same_archive(s, &archive));
    let moving = spec.kind == Kind::Move;
    let plan = if within {
        plan_from_archive(&index, &archive, &spec.sources, &spec.target, &spec.mask)
    } else {
        scan(&spec.sources, &spec.target, &spec.mask, &sh.ctl.cancel)
    };
    summary.links_not_copied = plan.links_skipped.clone();
    summary.failed.extend(plan.unreadable.iter().cloned());
    if sh.ctl.is_cancelled() {
        summary.state = JobState::Cancelled;
        return summary;
    }
    let job = Job::new(id, spec, sh, events, wake, &plan);
    // An item from disk that is the archive, or a folder holding it, under another path
    // (a junction, a subst drive, an admin share): the archive would go into itself, and
    // a move would then delete it as its own source. Nothing of such an item is taken.
    let mut own = vec![false; spec.sources.len()];
    // A new zip of a pack, in a selected folder: that folder is packed without it (`skip`).
    let new_archive = skip.is_some_and(|s| s.new_archive);
    if !within && !new_archive {
        let above = moves::ids_up_from(&archive);
        for (k, s) in spec.sources.iter().enumerate() {
            if moves::file_id(s).is_some_and(|id| above.contains(&id)) {
                own[k] = true;
                summary.failed.push((s.clone(), E_SAME_FILE));
            }
        }
    }
    let refused = |top: Option<usize>| top.is_some_and(|k| own[k]);
    let zip = index.format == crate::archive::Format::Zip;
    let mut changes: Vec<Change> = Vec::new();
    let mut taken: HashSet<String> = HashSet::new();
    for (i, d) in plan.dirs.iter().enumerate() {
        if refused(job.dir_top[i]) {
            continue;
        }
        let Some(inner) = inner_of(&archive, &d.target) else {
            continue;
        };
        if !inner.is_empty()
            && index.get(&wide(&inner)).is_none()
            && taken.insert(inner.to_uppercase())
        {
            changes.push(Change::AddDir { inner });
        }
    }
    let mut done: Vec<&PlanFile> = Vec::new();
    // Files planned so far, by upper-cased target: the change that writes each, and the
    // file it comes from.
    let mut planned: HashMap<String, (usize, &PlanFile)> = HashMap::new();
    for (i, f) in plan.files.iter().enumerate() {
        if sh.ctl.is_cancelled() {
            summary.state = JobState::Cancelled;
            return summary;
        }
        if refused(job.file_top[i]) || skip.is_some_and(|s| s.has(&f.source)) {
            continue;
        }
        let Some(mut target) = inner_of(&archive, &f.target) else {
            summary
                .failed
                .push((f.source.clone(), crate::archive::E_READ_ONLY));
            continue;
        };
        let from = if within {
            inner_of(&archive, &f.source)
        } else {
            None
        };
        // Moving or copying a folder into itself, or a file onto itself.
        if let Some(src) = &from {
            let (s, t) = (src.to_uppercase(), target.to_uppercase());
            if s == t || t.starts_with(&format!("{s}\\")) {
                summary.failed.push((f.source.clone(), E_SAME_FILE));
                continue;
            }
        }
        // What is at the target already: a file planned before this one (two selected
        // folders with a file of this name, say), or an entry of the archive. A second
        // file of one name would make the rewrite fail, so it is a conflict like an entry.
        let key = target.to_uppercase();
        let earlier = planned.get(&key).copied();
        let existing = match earlier {
            Some((_, p)) => Some((p.size, p.mtime, p.attrs, false)),
            // A folder planned under this name.
            None if taken.contains(&key) => {
                summary.failed.push((f.source.clone(), E_SAME_FILE));
                continue;
            }
            None => match index.get(&wide(&target)) {
                Some(e) if e.entry.is_dir() => {
                    summary.failed.push((f.source.clone(), E_SAME_FILE));
                    continue;
                }
                Some(e) => Some((
                    e.entry.size,
                    e.entry.mtime,
                    e.entry.attrs,
                    zip && e.encrypted,
                )),
                None => None,
            },
        };
        let mut replace_existing = false;
        let mut replace_planned = None;
        if let Some((dst_size, dst_mtime, dst_attrs, dst_encrypted)) = existing {
            let info = ConflictInfo {
                source: f.source.clone(),
                target: f.target.clone(),
                src_size: f.size,
                src_mtime: f.mtime,
                dst_size,
                dst_mtime,
                dst_attrs,
                dst_encrypted,
            };
            let Some(decision) = job.decide_conflict(info) else {
                summary.state = JobState::Cancelled;
                return summary;
            };
            match decision {
                Decision::Copy | Decision::Overwrite => match earlier {
                    Some((at, _)) => replace_planned = Some(at),
                    None => replace_existing = true,
                },
                Decision::Skip | Decision::AskUser => {
                    summary.skipped.push(f.source.clone());
                    continue;
                }
                Decision::Rename(_) => {
                    let (dir, name) = match target.rsplit_once('\\') {
                        Some((d, n)) => (format!("{d}\\"), n.to_string()),
                        None => (String::new(), target.clone()),
                    };
                    let free = auto_rename(&wide(&name), false, &|n| {
                        let cand = format!("{dir}{}", String::from_utf16_lossy(n));
                        index.get(&wide(&cand)).is_some() || taken.contains(&cand.to_uppercase())
                    });
                    target = format!("{dir}{}", String::from_utf16_lossy(&free));
                }
            }
        }
        let key = target.to_uppercase();
        taken.insert(key.clone());
        if replace_existing && from.is_some() {
            changes.push(Change::Delete {
                inner: target.clone(),
            });
        }
        let change = match from {
            Some(src) if moving => Change::Rename {
                from: src,
                to: target,
            },
            Some(src) => Change::Copy {
                from: src,
                to: target,
            },
            None => Change::AddFile {
                inner: target,
                source: f.source.clone(),
                mtime: f.mtime,
                attrs: f.attrs,
            },
        };
        // Overwriting the file planned before: it is replaced by this one, as on disk.
        // One moved within the archive goes, like a moved file that was overwritten.
        let at = match replace_planned {
            Some(at) => match &changes[at] {
                Change::Rename { from: old, .. } => {
                    changes[at] = Change::Delete { inner: old.clone() };
                    changes.push(change);
                    changes.len() - 1
                }
                _ => {
                    changes[at] = change;
                    at
                }
            },
            None => {
                changes.push(change);
                changes.len() - 1
            }
        };
        planned.insert(key, (at, f));
        done.push(f);
    }
    // A move within the archive with everything selected: the moved folders' own entries go.
    if within && moving && spec.mask.is_match_all() {
        for d in &plan.dirs {
            if let Some(src) = inner_of(&archive, &d.source)
                && !src.is_empty()
            {
                changes.push(Change::Delete { inner: src });
            }
        }
    }
    sh.files_total.store(done.len() as u64, Ordering::Relaxed);
    sh.bytes_total
        .store(plan.bytes + size_of(&archive), Ordering::Relaxed);
    *lock(&sh.state) = JobState::Running;
    if changes.is_empty() {
        summary.state = JobState::Done;
        return summary;
    }
    if !write_changes(
        &job,
        &archive,
        &changes,
        &new_entries(spec),
        &lane.counters,
        &mut summary,
    ) {
        return summary;
    }
    summary.files_copied = done.len() as u64;
    sh.files_done.store(done.len() as u64, Ordering::Relaxed);
    // A move from disk: the sources go now that the archive holds them. One that cannot
    // be deleted is listed as failed: it is in the archive and still on disk. A folder
    // that keeps something (a skipped file, one the mask left, one that failed) stays
    // without a report of its own.
    if moving && !within {
        for f in &done {
            if spec.pack.is_some() && changed_since_planned(f) {
                summary
                    .failed
                    .push((f.source.clone(), crate::archive::E_SOURCE_CHANGED));
                continue;
            }
            if let Err(hr) = moves::delete_moved(&f.source) {
                summary.failed.push((f.source.clone(), hr));
            }
        }
        const E_DIR_NOT_EMPTY: i32 = 0x8007_0091_u32 as i32;
        for (i, d) in plan.dirs.iter().enumerate().rev() {
            if !refused(job.dir_top[i])
                && let Err(hr) = moves::remove_moved_dir(&d.source, d.attrs)
                && hr != E_DIR_NOT_EMPTY
            {
                summary.failed.push((d.source.clone(), hr));
            }
        }
    }
    summary.state = JobState::Done;
    summary
}

/// F6 out of an archive: extract like a copy, then remove from the archive exactly what was
/// extracted (whole items when everything in them came out and the mask takes all).
/// Only a file the copy lists as copied is removed: a file of a folder that was skipped
/// is in no list of the summary, and stays.
fn move_out_of_archive(
    id: u64,
    spec: &JobSpec,
    sh: &Shared,
    events: &Sender<(u64, JobEvent)>,
    wake: &(dyn Fn() + Send + Sync),
    archive: &WPath,
    index: &crate::archive::ArchiveIndex,
) -> Summary {
    use crate::archive::change::Change;
    let mut copy = spec.clone();
    copy.kind = Kind::Copy;
    // What is extracted is deleted from the archive below: each file has to be on the
    // disk, not only in the system's cache, before that.
    sh.ctl.flush_files.store(true, Ordering::Relaxed);
    let mut extracted = Vec::new();
    let mut summary = run_job_listing(
        id,
        &copy,
        sh,
        events,
        wake,
        Some(&mut extracted),
        &SourceFacts::default(),
    );
    if summary.state != JobState::Done {
        return summary;
    }
    let plan = plan_from_archive(index, archive, &spec.sources, &spec.target, &spec.mask);
    let up = |p: &WPath| p.to_string_lossy().to_uppercase();
    let extracted: HashSet<String> = extracted.iter().map(up).collect();
    let under = |p: &WPath, top: &WPath| {
        let (p, t) = (up(p), up(top));
        p == t || p.starts_with(&format!("{t}\\"))
    };
    // Skipped and failed folders are listed too: theirs is everything below them.
    let trouble = |top: &WPath| {
        let failed = summary.failed.iter().map(|(p, _)| p);
        summary.skipped.iter().chain(failed).any(|p| under(p, top))
    };
    let mut changes = Vec::new();
    for s in &spec.sources {
        let Some(inner) = inner_of(archive, s) else {
            continue;
        };
        let files: Vec<&PlanFile> = plan.files.iter().filter(|f| under(&f.source, s)).collect();
        // A link inside the archive is not extracted: it, and its folders, stay.
        let all_out = files.iter().all(|f| extracted.contains(&up(&f.source)))
            && !trouble(s)
            && !plan.unreadable.iter().any(|(p, _)| under(p, s))
            && !plan.links_skipped.iter().any(|p| under(p, s));
        let is_dir = index.get(&wide(&inner)).is_some_and(|e| e.entry.is_dir());
        if all_out && spec.mask.is_match_all() {
            let change = if is_dir {
                // Devices and the like are not in the panel, so they were not extracted.
                Change::DeleteTree {
                    inner,
                    keep_special: true,
                }
            } else {
                Change::Delete { inner }
            };
            changes.push((s.clone(), change));
        } else {
            for f in files.iter().filter(|f| extracted.contains(&up(&f.source))) {
                if let Some(i) = inner_of(archive, &f.source) {
                    changes.push((f.source.clone(), Change::Delete { inner: i }));
                }
            }
        }
    }
    if changes.is_empty() {
        return summary;
    }
    let Some(_writing) = crate::archive::gate::write(archive, &sh.ctl.cancel) else {
        summary.state = JobState::Cancelled;
        return summary;
    };
    // Written to meanwhile (a writer waiting while this extracted got the archive first):
    // what was extracted may no longer be what is in it. Nothing is deleted; the items
    // are listed as not moved.
    if crate::archive::extract::check_unchanged(index).is_err() {
        summary.failed.extend(
            changes
                .into_iter()
                .map(|(p, _)| (p, crate::archive::E_CHANGED)),
        );
        return summary;
    }
    let changes: Vec<Change> = changes.into_iter().map(|(_, c)| c).collect();
    let empty = Plan::default();
    let job = Job::new(id, spec, sh, events, wake, &empty);
    // The rewrite goes on from where the extraction's progress ended.
    let lane = Arc::new(Lane::default());
    let lanes = std::mem::replace(&mut *lock(&sh.lanes), vec![lane.clone()]);
    let extracted = lanes
        .iter()
        .map(|l| l.counters.bytes_done.load(Ordering::Relaxed));
    sh.bytes_passed
        .fetch_add(extracted.sum(), Ordering::Relaxed);
    sh.bytes_total
        .fetch_add(size_of(archive), Ordering::Relaxed);
    write_changes(
        &job,
        archive,
        &changes,
        &Default::default(),
        &lane.counters,
        &mut summary,
    );
    summary
}

/// An entry's data handed out by a one-pass read of an archive, watched: whether any of it
/// was read, and whether reading failed with damage (the decoder then cannot go on).
struct Watched<'a> {
    data: &'a mut dyn std::io::Read,
    read: bool,
    damaged: bool,
}

impl<'a> Watched<'a> {
    fn new(data: &'a mut dyn std::io::Read) -> Self {
        Watched {
            data,
            read: false,
            damaged: false,
        }
    }
}

impl std::io::Read for Watched<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let res = self.data.read(buf);
        match &res {
            Ok(_) => self.read = true,
            Err(e) if crate::archive::extract::is_damage(e) => self.damaged = true,
            Err(_) => {}
        }
        res
    }
}

/// What a lane does with one file after looking at its target.
enum Action {
    Copy(WPath),
    /// Replace the existing target, whose attributes are given.
    Overwrite(u32),
    Skip,
    /// Not done, without a question; listed as failed with this HRESULT.
    Refuse(i32),
    Stop,
}

/// How a file ended.
enum Outcome {
    Copied,
    NotCopied,
    Stopped,
}

/// The user's (or the job's standing) decision about an error.
enum Choice {
    Retry,
    Skip,
    /// Skipped without a question, after "Skip all".
    SkipSilently,
    Stop,
}

/// A failed step: the path to report, the HRESULT, and whether creating in the target
/// folder was refused.
struct Fail {
    path: WPath,
    hr: i32,
    target_denied: bool,
}

#[derive(Default)]
struct Queues {
    large: VecDeque<usize>,
    small: VecDeque<usize>,
}

#[derive(Default)]
struct Totals {
    files_copied: u64,
    /// Top-level folders and folder links renamed whole.
    folders_moved: u64,
    skipped: Vec<WPath>,
    failed: Vec<(WPath, i32)>,
    /// Sources of the copied files; filled only with `Job::list_copied`.
    copied: Vec<WPath>,
}

struct Job<'a> {
    id: u64,
    spec: &'a JobSpec,
    sh: &'a Shared,
    events: &'a Sender<(u64, JobEvent)>,
    wake: &'a (dyn Fn() + Send + Sync),
    plan: &'a Plan,
    /// Index into `spec.sources` of the top-level item each dir / file belongs to.
    dir_top: Vec<Option<usize>>,
    file_top: Vec<Option<usize>>,
    /// Index into `plan.dirs` of each dir's parent, if planned.
    dir_parent: Vec<Option<usize>>,
    dir_created: Vec<AtomicBool>,
    /// The scan could not list this folder: it is not created, and its source stays.
    dir_unreadable: Vec<bool>,
    /// The target folder exists: created, or merged into.
    dir_made: Vec<AtomicBool>,
    dir_skipped: Vec<AtomicBool>,
    /// Move: per top-level item, whether it is on the target's volume. Set once the
    /// target folder exists.
    same_vol: OnceLock<Vec<bool>>,
    /// Move: per top-level item, settled as a whole (renamed, or a folder link skipped);
    /// its folders and files are done.
    moved_whole: Vec<AtomicBool>,
    /// Move: per top-level item, a selected folder link (empty for a copy).
    link_item: Vec<bool>,
    /// Per top-level item: a folder or file of it was skipped or failed.
    item_trouble: Vec<AtomicBool>,
    /// Per top-level item: its planned folders and files not processed yet. Processed
    /// means created or merged, copied, or skipped (by an answer or the mode).
    remaining: Vec<AtomicU64>,
    queues: Mutex<Queues>,
    /// Held by the lane whose question is on screen.
    question: Mutex<()>,
    mode: Mutex<OverwriteMode>,
    skip_all_errors: AtomicBool,
    /// Set by "Use Windows copy".
    hand_over: AtomicBool,
    totals: Mutex<Totals>,
    /// The archive the sources are extracted from, with its index.
    archive: Option<(WPath, Arc<crate::archive::ArchiveIndex>)>,
    /// The archive's password; "Retry with password" replaces it.
    password: Mutex<Option<crate::archive::Password>>,
    /// Parsed zip directories of `archive`, shared by the lanes.
    zips: crate::archive::extract::ZipPool,
    /// List the source of every copied file in `Totals::copied`.
    list_copied: bool,
    /// What the server said about the error being asked about.
    detail: Mutex<Option<String>>,
}

impl<'a> Job<'a> {
    fn new(
        id: u64,
        spec: &'a JobSpec,
        sh: &'a Shared,
        events: &'a Sender<(u64, JobEvent)>,
        wake: &'a (dyn Fn() + Send + Sync),
        plan: &'a Plan,
    ) -> Job<'a> {
        let top_of: HashMap<&WPath, usize> = spec
            .sources
            .iter()
            .enumerate()
            .map(|(k, s)| (s, k))
            .collect();
        // The dirs of one top-level item are contiguous and start with its root.
        let mut dir_top = Vec::with_capacity(plan.dirs.len());
        let mut cur = None;
        let mut index_of: HashMap<&WPath, usize> = HashMap::new();
        let mut dir_parent = Vec::with_capacity(plan.dirs.len());
        for (i, d) in plan.dirs.iter().enumerate() {
            if let Some(&k) = top_of.get(&d.source) {
                cur = Some(k);
            }
            dir_top.push(cur);
            dir_parent.push(
                d.target
                    .parent()
                    .and_then(|(p, _)| index_of.get(&p).copied()),
            );
            index_of.insert(&d.target, i);
        }
        let file_top = plan
            .files
            .iter()
            .map(|f| match f.dir_index {
                Some(d) => dir_top[d],
                None => top_of.get(&f.source).copied(),
            })
            .collect();
        let flags = |n: usize| (0..n).map(|_| AtomicBool::new(false)).collect::<Vec<_>>();
        let remaining: Vec<AtomicU64> =
            (0..spec.sources.len()).map(|_| AtomicU64::new(0)).collect();
        for k in dir_top.iter().chain(&file_top).flatten() {
            remaining[*k].fetch_add(1, Ordering::Relaxed);
        }
        let unreadable: HashSet<&WPath> = plan.unreadable.iter().map(|(p, _)| p).collect();
        let dir_unreadable = plan
            .dirs
            .iter()
            .map(|d| unreadable.contains(&d.source))
            .collect();
        Job {
            id,
            spec,
            sh,
            events,
            wake,
            plan,
            dir_top,
            file_top,
            dir_parent,
            dir_created: flags(plan.dirs.len()),
            dir_unreadable,
            dir_made: flags(plan.dirs.len()),
            dir_skipped: flags(plan.dirs.len()),
            same_vol: OnceLock::new(),
            moved_whole: flags(spec.sources.len()),
            link_item: Vec::new(),
            item_trouble: flags(spec.sources.len()),
            remaining,
            queues: Mutex::new(Queues::default()),
            question: Mutex::new(()),
            mode: Mutex::new(spec.mode),
            skip_all_errors: AtomicBool::new(false),
            hand_over: AtomicBool::new(false),
            totals: Mutex::new(Totals::default()),
            archive: None,
            password: Mutex::new(password_now(spec, sh)),
            zips: crate::archive::extract::ZipPool::default(),
            list_copied: false,
            detail: Mutex::new(None),
        }
    }

    fn ctl(&self) -> &Control {
        &self.sh.ctl
    }

    /// One planned folder or file of a top-level item is processed.
    fn processed(&self, top: Option<usize>) {
        if let Some(k) = top {
            self.remaining[k].fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// A folder or file of a top-level item was skipped or failed.
    fn trouble(&self, top: Option<usize>) {
        if let Some(k) = top {
            self.item_trouble[k].store(true, Ordering::Relaxed);
        }
    }

    /// A file finished without being copied still moves the progress on.
    fn pass(&self, size: u64) {
        self.sh.files_done.fetch_add(1, Ordering::Relaxed);
        self.sh.bytes_passed.fetch_add(size, Ordering::Relaxed);
    }

    /// Creates the "into" folder and its missing parents. False when the job stops.
    fn ensure_root(&self) -> bool {
        let Target::Into(root) = &self.spec.target else {
            return true; // a full new name: its folder must exist
        };
        loop {
            let Err((path, hr)) = create_dir_all(root) else {
                return true;
            };
            // Never "Use Windows copy" here: Windows copy needs the folder to exist too.
            match self.ask_error(&path, hr, hr == E_ACCESSDENIED, false) {
                Choice::Retry => continue,
                // Nothing can be copied without the target folder.
                Choice::Skip | Choice::SkipSilently | Choice::Stop => {
                    self.ctl().cancel();
                    return false;
                }
            }
        }
    }

    /// Creates the target folders in plan order (parents first), keeping attributes.
    /// Existing folders are merged into and left as they are.
    fn create_dirs(&self) {
        for (i, d) in self.plan.dirs.iter().enumerate() {
            if self.ctl().is_cancelled() {
                return;
            }
            if self.moved_as_whole(self.dir_top[i]) {
                continue;
            }
            if self.dir_parent[i].is_some_and(|p| self.dir_skipped[p].load(Ordering::Relaxed)) {
                self.dir_skipped[i].store(true, Ordering::Relaxed);
                self.processed(self.dir_top[i]);
                continue;
            }
            if self.dir_unreadable[i] {
                // Already reported as failed (see `finish`).
                self.dir_skipped[i].store(true, Ordering::Relaxed);
                self.trouble(self.dir_top[i]);
                self.processed(self.dir_top[i]);
                continue;
            }
            loop {
                match create_dir(&d.target) {
                    // A move onto itself through another path (a subst drive, a junction,
                    // an admin share): the "existing target" is the source. Nothing under
                    // it is moved, so no emptied folder below it is removed either.
                    Ok(false)
                        if self.spec.kind == Kind::Move && same_file(&d.source, &d.target) =>
                    {
                        lock(&self.totals)
                            .failed
                            .push((d.source.clone(), E_SAME_FILE));
                        self.dir_skipped[i].store(true, Ordering::Relaxed);
                        self.trouble(self.dir_top[i]);
                        self.processed(self.dir_top[i]);
                        break;
                    }
                    Ok(created) => {
                        if created {
                            set_attrs(&d.target, d.attrs & SETTABLE_ATTRS);
                            self.dir_created[i].store(true, Ordering::Relaxed);
                        }
                        self.dir_made[i].store(true, Ordering::Relaxed);
                        self.processed(self.dir_top[i]);
                        break;
                    }
                    Err(hr) => {
                        match self.on_error(&d.target, hr, hr == E_ACCESSDENIED) {
                            Choice::Retry => continue,
                            Choice::Skip => lock(&self.totals).skipped.push(d.source.clone()),
                            Choice::SkipSilently => {
                                lock(&self.totals).failed.push((d.source.clone(), hr))
                            }
                            Choice::Stop => return,
                        }
                        self.dir_skipped[i].store(true, Ordering::Relaxed);
                        self.trouble(self.dir_top[i]);
                        self.processed(self.dir_top[i]);
                        break;
                    }
                }
            }
        }
    }

    /// Runs the lanes until every file is done or the job is cancelled.
    fn copy_files(&self) {
        let todo: Vec<usize> = (0..self.plan.files.len())
            .filter(|&i| !self.moved_as_whole(self.file_top[i]))
            .collect();
        if todo.is_empty() {
            return;
        }
        if self.archive_is_sequential() {
            self.extract_in_one_pass(todo);
            return;
        }
        // Renames on one volume go one at a time: several at once into one folder wait on
        // each other (and on whatever scans new names), and were twenty times slower here
        // than one after the other.
        let renames_only = todo
            .iter()
            .all(|&i| self.method(self.file_top[i]) == Method::Rename);
        let n = if renames_only {
            1
        } else {
            self.lane_count(todo.len())
        };
        {
            let mut q = lock(&self.queues);
            for i in todo {
                let f = &self.plan.files[i];
                // With one lane everything goes in plan order through one queue.
                if n > 1 && f.size >= LARGE_FROM {
                    q.large.push_back(i);
                } else {
                    q.small.push_back(i);
                }
            }
        }
        let lanes: Vec<Arc<Lane>> = (0..n).map(|_| Arc::new(Lane::default())).collect();
        *lock(&self.sh.lanes) = lanes.clone();
        std::thread::scope(|s| {
            for (i, lane) in lanes.iter().enumerate() {
                s.spawn(move || self.lane(i, lane));
            }
        });
    }

    /// Compressed tar, solid 7z, solid RAR and RAR volume sets can only be read front to
    /// back.
    fn archive_is_sequential(&self) -> bool {
        use crate::archive::Format;
        self.archive.as_ref().is_some_and(|(_, ix)| {
            matches!(
                ix.format,
                Format::SevenZ | Format::TarGz | Format::TarBz2 | Format::TarXz
            ) || (ix.format == Format::Rar && (ix.solid || !ix.volumes.is_empty()))
        })
    }

    /// The archive password now (it can change with "Retry with password").
    fn password(&self) -> Option<crate::archive::Password> {
        lock(&self.password).clone()
    }

    /// One lane, one pass over the archive in its stored order, with one decoder. Entries
    /// the pass does not deliver (hard links sharing another entry's data, entries left
    /// after a password change) are then extracted one by one.
    ///
    /// Data that turns out damaged ends the pass there. What it did not reach gets one
    /// more pass (blocks of a 7z that do not depend on the damaged one can still be read),
    /// and so on while each pass gets some entry out whole. Once a pass gets none, the
    /// stream is broken for all that is left: those entries are reported as failed
    /// (`E_DAMAGED`) instead of each being decoded again from the start up to the same
    /// damage, which cost one full pass per entry.
    fn extract_in_one_pass(&self, todo: Vec<usize>) {
        use crate::archive::Locator;
        let Some((archive, index)) = &self.archive else {
            return;
        };
        let lane = Arc::new(Lane::default());
        *lock(&self.sh.lanes) = vec![lane.clone()];
        let prefix = archive.as_wide().len() + 1;
        let mut first: HashMap<Locator, usize> = HashMap::new();
        let mut later = Vec::new();
        for i in todo {
            let inner = &self.plan.files[i].source.as_wide()[prefix..];
            match index.get(inner).map(|e| e.locator) {
                Some(loc @ (Locator::SevenZ(_) | Locator::Tar { .. } | Locator::Rar(_)))
                    if !first.contains_key(&loc) =>
                {
                    first.insert(loc, i);
                }
                _ => later.push(i),
            }
        }
        let mut delivered = vec![false; self.plan.files.len()];
        // Entries with data of their own that no pass delivered yet.
        let mut pending = first;
        let mut broken = false;
        loop {
            #[cfg(test)]
            self.sh.archive_passes.fetch_add(1, Ordering::SeqCst);
            // A failed pass is not reported here: what it did not deliver is retried below,
            // and those single extractions report their own errors. The pass decodes with
            // the password it started with: after "Retry with password" the rest go below
            // with the new one.
            let pass_password = self.password();
            let (mut damaged, mut whole) = (false, 0usize);
            let res = crate::archive::extract::for_each_in_order(
                archive,
                index,
                &|l| pending.get(l).copied(),
                &|| !self.ctl().wait_if_paused() || self.ctl().is_cancelled(),
                &|| self.ctl().is_paused(),
                pass_password.as_ref(),
                &mut |i, r| {
                    if !self.ctl().wait_if_paused() {
                        return Ok(false);
                    }
                    delivered[i] = true;
                    let mut data = Watched::new(r);
                    self.process(0, &lane, i, Some(&mut data));
                    if data.damaged {
                        damaged = true;
                        return Ok(false);
                    }
                    if data.read {
                        whole += 1;
                    }
                    Ok(!self.ctl().is_cancelled() && self.password() == pass_password)
                },
            );
            pending.retain(|_, i| !delivered[*i]);
            let stream_broke = damaged || res == Err(crate::archive::E_DAMAGED);
            if !stream_broke || pending.is_empty() || self.ctl().is_cancelled() {
                break;
            }
            if whole == 0 {
                broken = true;
                break;
            }
        }
        // The stream broke before these: their data is out of reach.
        let unreachable: HashSet<Locator> = if broken {
            pending.keys().copied().collect()
        } else {
            HashSet::new()
        };
        let mut rest: Vec<usize> = pending.into_values().collect();
        rest.extend(later);
        rest.sort_unstable();
        for i in rest {
            if !self.ctl().wait_if_paused() || self.ctl().is_cancelled() {
                break;
            }
            let inner = &self.plan.files[i].source.as_wide()[prefix..];
            if index
                .get(inner)
                .is_some_and(|e| unreachable.contains(&e.locator))
            {
                self.not_reached(i, crate::archive::E_DAMAGED);
            } else {
                self.process(0, &lane, i, None);
            }
        }
    }

    /// A file of an archive whose data stream broke before it: listed as failed without
    /// a question, like a file "Skip all" skips.
    fn not_reached(&self, i: usize, hr: i32) {
        let f = &self.plan.files[i];
        let top = self.file_top[i];
        let dir_skipped = f
            .dir_index
            .is_some_and(|d| self.dir_skipped[d].load(Ordering::Relaxed));
        if !dir_skipped {
            lock(&self.totals).failed.push((f.source.clone(), hr));
            self.trouble(top);
        }
        self.pass(f.size);
        self.processed(top);
    }

    /// One large lane plus N-1 small ones, N = min(8, CPUs); one lane in all when the
    /// source or the target is on a disk with a seek penalty. Never more than `files`.
    fn lane_count(&self, files: usize) -> usize {
        let mut folders = vec![self.target_dir()];
        let sources: Vec<WPath> = match &self.archive {
            Some((a, _)) => vec![a.clone()],
            None => self.spec.sources.clone(),
        };
        for s in &sources {
            let folder = s.parent().map_or_else(|| s.clone(), |(d, _)| d);
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
        if folders.iter().any(|f| has_seek_penalty(f) == Some(true)) {
            return 1;
        }
        if self
            .archive
            .as_ref()
            .is_some_and(|(_, ix)| rar_needs_one_lane(ix))
        {
            return 1;
        }
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        cpus.clamp(1, MAX_LANES).min(files.max(1))
    }

    /// The folder the items go into.
    fn target_dir(&self) -> WPath {
        self.spec.target.folder()
    }

    /// Lane 0 takes large files first, then helps with small ones; the others take only
    /// small ones.
    fn lane(&self, index: usize, lane: &Lane) {
        loop {
            if !self.ctl().wait_if_paused() {
                return;
            }
            let next = {
                let mut q = lock(&self.queues);
                if index == 0 {
                    q.large.pop_front().or_else(|| q.small.pop_front())
                } else {
                    q.small.pop_front()
                }
            };
            let Some(i) = next else {
                return;
            };
            self.process(index, lane, i, None);
        }
    }

    fn process(&self, index: usize, lane: &Lane, i: usize, stream: Option<&mut dyn std::io::Read>) {
        let f = &self.plan.files[i];
        if f.dir_index
            .is_some_and(|d| self.dir_skipped[d].load(Ordering::Relaxed))
        {
            self.pass(f.size);
            self.processed(self.file_top[i]);
            return;
        }
        *lock(&lane.current) = Some((f.source.clone(), f.target.clone()));
        lane.counters.file_done.store(0, Ordering::Relaxed);
        lane.counters.file_total.store(f.size, Ordering::Relaxed);
        lane.busy.store(true, Ordering::Relaxed);
        self.sh.last_lane.store(index, Ordering::Relaxed);
        match self.copy_one(f, lane, self.method(self.file_top[i]), stream) {
            Outcome::Copied => {
                let mut totals = lock(&self.totals);
                totals.files_copied += 1;
                if self.list_copied {
                    totals.copied.push(f.source.clone());
                }
                drop(totals);
                self.sh.files_done.fetch_add(1, Ordering::Relaxed);
                self.processed(self.file_top[i]);
            }
            Outcome::NotCopied => {
                self.pass(f.size);
                self.trouble(self.file_top[i]);
                self.processed(self.file_top[i]);
            }
            Outcome::Stopped => {}
        }
        lane.busy.store(false, Ordering::Relaxed);
    }

    /// Writes `f`'s data to `dst` (which must not exist): CopyFile2 for a file, extraction
    /// for an archive entry. `stream` is the entry's data when an archive pass delivers it
    /// (used once; a retry extracts the entry again by itself).
    fn transfer(
        &self,
        f: &PlanFile,
        dst: &WPath,
        lane: &Lane,
        stream: Option<&mut dyn std::io::Read>,
    ) -> Result<(), i32> {
        let Some((archive, index)) = &self.archive else {
            return copy_file(
                &f.source,
                dst,
                f.size,
                f.is_link,
                self.ctl(),
                &lane.counters,
            );
        };
        let inner = &f.source.as_wide()[archive.as_wide().len() + 1..];
        match stream {
            Some(r) => {
                let entry = index.get(inner).ok_or(crate::archive::E_DAMAGED)?;
                crate::archive::extract::write_entry(
                    r,
                    entry,
                    archive,
                    dst,
                    self.ctl(),
                    &lane.counters,
                )
            }
            None => {
                #[cfg(test)]
                self.sh.archive_singles.fetch_add(1, Ordering::SeqCst);
                crate::archive::extract::extract_entry_with(
                    archive,
                    index,
                    inner,
                    dst,
                    self.ctl(),
                    &lane.counters,
                    &self.zips,
                    self.password().as_ref(),
                )
            }
        }
    }

    fn copy_one(
        &self,
        f: &PlanFile,
        lane: &Lane,
        mut method: Method,
        mut stream: Option<&mut dyn std::io::Read>,
    ) -> Outcome {
        // A target that appears between our look and the copy sends us back to decide
        // again; a few rounds at most, then it is reported as an error.
        let mut exists_rounds = 0;
        loop {
            if self.ctl().is_cancelled() {
                return Outcome::Stopped;
            }
            let rename = method == Method::Rename;
            let res = match self.resolve(f) {
                Action::Copy(dst) if rename => self.rename_to(f, &dst, lane),
                Action::Copy(dst) => self
                    .transfer(f, &dst, lane, stream.take())
                    .map_err(|hr| copy_fail(f, &dst, hr)),
                Action::Overwrite(old_attrs) if rename => self.rename_over(f, old_attrs, lane),
                Action::Overwrite(old_attrs) => self.overwrite(f, old_attrs, lane, stream.take()),
                Action::Skip => {
                    lock(&self.totals).skipped.push(f.source.clone());
                    return Outcome::NotCopied;
                }
                Action::Refuse(hr) => {
                    lock(&self.totals).failed.push((f.source.clone(), hr));
                    return Outcome::NotCopied;
                }
                Action::Stop => return Outcome::Stopped,
            };

            let fail = match res {
                // The copy is complete: only now may the source go.
                Ok(()) if method == Method::CopyThenDelete => return self.delete_source(f),
                Ok(()) => return Outcome::Copied,
                Err(fail) => fail,
            };
            // `file::E_ABORTED` without a cancel is unexpected: reported like any other error.
            if self.ctl().is_cancelled() {
                return Outcome::Stopped;
            }
            if rename && fail.hr == E_NOT_SAME_DEVICE {
                // Another volume after all (a mount point below the target, say).
                method = Method::CopyThenDelete;
                continue;
            }
            if (fail.hr == E_FILE_EXISTS || fail.hr == E_ALREADY_EXISTS) && exists_rounds < 3 {
                exists_rounds += 1;
                continue;
            }
            match self.on_error(&fail.path, fail.hr, fail.target_denied) {
                Choice::Retry => continue,
                Choice::Skip => {
                    lock(&self.totals).skipped.push(f.source.clone());
                    return Outcome::NotCopied;
                }
                Choice::SkipSilently => {
                    lock(&self.totals).failed.push((f.source.clone(), fail.hr));
                    return Outcome::NotCopied;
                }
                Choice::Stop => return Outcome::Stopped,
            }
        }
    }

    /// Looks at the target and decides, asking the user if the mode says so.
    fn resolve(&self, f: &PlanFile) -> Action {
        // Case-insensitive like the file system: `a.txt` is found for `A.txt`.
        let Some(dst) = stat(&f.target) else {
            return Action::Copy(f.target.clone());
        };
        if self.spec.kind == Kind::Move && same_file(&f.source, &f.target) {
            return Action::Refuse(E_SAME_FILE);
        }
        // A file link put onto the very file it points to would replace that file with a
        // link to itself (copy, or a move across volumes) or rename the link over it (a
        // move on one volume): refused for both kinds, whatever the mode says. When that
        // cannot be checked, it is refused too; only a dangling link goes on.
        if f.is_link {
            match link_points_to(&f.source, &f.target) {
                LinkTarget::Is => return Action::Refuse(E_SAME_FILE),
                LinkTarget::Unknown(_) => return Action::Refuse(E_LINK_UNCHECKED),
                LinkTarget::IsNot => {}
            }
        }
        let info = ConflictInfo {
            source: f.source.clone(),
            target: f.target.clone(),
            src_size: f.size,
            src_mtime: f.mtime,
            dst_size: dst.size,
            dst_mtime: dst.mtime,
            dst_attrs: dst.attrs,
            dst_encrypted: false,
        };
        let Some(decision) = self.decide_conflict(info) else {
            return Action::Stop;
        };
        match decision {
            Decision::Copy | Decision::Overwrite => Action::Overwrite(dst.attrs),
            Decision::Skip | Decision::AskUser => Action::Skip,
            Decision::Rename(_) => {
                let Some((dir, name)) = f.target.parent() else {
                    return Action::Skip;
                };
                let free = auto_rename(&name, false, &|n| stat(&dir.join(n)).is_some());
                Action::Copy(dir.join(&free))
            }
        }
    }

    /// Decides about an existing target by the mode, asking the user if it says so.
    /// `None` when the job stops (cancel, or the user's "Cancel").
    fn decide_conflict(&self, info: ConflictInfo) -> Option<Decision> {
        let (src_mtime, dst_mtime) = (info.src_mtime, info.dst_mtime);
        let encrypted = info.dst_encrypted;
        let mode_now = || archive_mode(*lock(&self.mode), encrypted);
        let mut decision = decide(mode_now(), src_mtime, dst_mtime);
        if decision != Decision::AskUser {
            return Some(decision);
        }
        let _question = lock(&self.question);
        if self.ctl().is_cancelled() {
            return None;
        }
        // Another lane's "... all" answer may have come while we waited our turn.
        decision = decide(mode_now(), src_mtime, dst_mtime);
        if decision != Decision::AskUser {
            return Some(decision);
        }
        let answer = match self.ask(JobEvent::Conflict(info)) {
            Some(Answer::Conflict(a)) => a,
            _ => return None,
        };
        if answer == ConflictAnswer::Cancel {
            self.ctl().cancel();
            return None;
        }
        let mut mode = lock(&self.mode);
        decision = apply_answer(&mut mode, answer);
        if decision == Decision::AskUser {
            // "Overwrite all older": decided by this item's times.
            decision = decide(*mode, src_mtime, dst_mtime);
        }
        Some(decision)
    }

    /// Copies to a temporary file next to the target (see [`temp_name`]), then swaps it
    /// in. The old target survives any failure or cancel, and no temporary file is left
    /// behind.
    fn overwrite(
        &self,
        f: &PlanFile,
        old_attrs: u32,
        lane: &Lane,
        stream: Option<&mut dyn std::io::Read>,
    ) -> Result<(), Fail> {
        let fail = |hr| Fail {
            path: f.target.clone(),
            hr,
            target_denied: hr == E_ACCESSDENIED,
        };
        if old_attrs & ATTR_DIRECTORY != 0 {
            return Err(Fail {
                path: f.target.clone(),
                hr: E_IS_FOLDER,
                target_denied: false,
            });
        }
        let (dir, _) = f.target.parent().ok_or_else(|| fail(E_ACCESSDENIED))?;
        let tmp = dir.join(&temp_name(&dir));
        self.transfer(f, &tmp, lane, stream)
            .map_err(|hr| copy_fail(f, &tmp, hr))?;
        // The copy is complete: swap it in even if a cancel came meanwhile.
        let blocking = old_attrs & BLOCKING_ATTRS;
        if blocking != 0 {
            set_attrs(&f.target, old_attrs & SETTABLE_ATTRS & !blocking);
        }
        move_replace(&tmp, &f.target).map_err(|hr| {
            if blocking != 0 {
                set_attrs(&f.target, old_attrs & SETTABLE_ATTRS);
            }
            let _ = delete_file(&tmp);
            // The new copy is gone: take its bytes back out of the lane's total.
            let credited = lane.counters.file_done.swap(0, Ordering::Relaxed);
            lane.counters
                .bytes_done
                .fetch_sub(credited, Ordering::Relaxed);
            fail(hr)
        })
    }

    /// Asks the user about an error, unless "Skip all" or a cancel already decided.
    fn on_error(&self, path: &WPath, hr: i32, needs_admin: bool) -> Choice {
        self.ask_error(path, hr, needs_admin, true)
    }

    /// [`Job::on_error`]; "Use Windows copy" is offered only with `may_hand_over` (and
    /// when `needs_admin`, the mask copies everything and an item can still go).
    fn ask_error(&self, path: &WPath, hr: i32, needs_admin: bool, may_hand_over: bool) -> Choice {
        let settled = || {
            if self.ctl().is_cancelled() {
                Some(Choice::Stop)
            } else if self.skip_all_errors.load(Ordering::Relaxed) {
                Some(Choice::SkipSilently)
            } else {
                None
            }
        };
        if let Some(c) = settled() {
            return c;
        }
        let _question = lock(&self.question);
        if let Some(c) = settled() {
            return c;
        }
        // Selected folder links are never handed over: some other unfinished item must be.
        // Mirror items go to different folders; Windows copy takes one target folder.
        let windows_copy_allowed = may_hand_over
            && self.archive.is_none()
            && !matches!(self.spec.target, Target::Mirror { .. })
            && needs_admin
            && self.spec.mask.is_match_all()
            && (0..self.spec.sources.len()).any(|k| {
                !self.is_link_item(Some(k)) && self.remaining[k].load(Ordering::Relaxed) > 0
            });
        let detail = error_detail(self.archive.as_ref(), hr)
            .or_else(|| lock(&self.detail).clone())
            // A job that writes an archive: `path` is the archive.
            .or_else(|| is_password_error(hr).then(|| file_name(path)).flatten());
        let info = ErrorInfo {
            path: path.clone(),
            hresult: hr,
            needs_admin,
            windows_copy_allowed,
            detail,
        };
        let answer = match self.ask(JobEvent::Error(info)) {
            Some(Answer::Error(a)) => a,
            _ => return Choice::Stop,
        };
        match answer {
            ErrorAnswer::Retry => Choice::Retry,
            ErrorAnswer::RetryWith(pw) => {
                *lock(&self.sh.new_password) = Some(pw.clone());
                *lock(&self.password) = Some(pw);
                Choice::Retry
            }
            ErrorAnswer::Skip => Choice::Skip,
            ErrorAnswer::SkipAll => {
                self.skip_all_errors.store(true, Ordering::Relaxed);
                Choice::Skip
            }
            ErrorAnswer::Cancel => {
                self.ctl().cancel();
                Choice::Stop
            }
            ErrorAnswer::UseWindowsCopy => {
                if windows_copy_allowed {
                    self.hand_over.store(true, Ordering::Relaxed);
                }
                self.ctl().cancel();
                Choice::Stop
            }
        }
    }

    /// Sends a question and waits for an answer of the same kind. `None` on cancel, or
    /// when nobody listens any more (which cancels the job). The caller holds `question`.
    fn ask(&self, event: JobEvent) -> Option<Answer> {
        let conflict = matches!(event, JobEvent::Conflict(_));
        // Drop an answer nobody asked for.
        *lock(&self.sh.answer) = None;
        if self.events.send((self.id, event)).is_err() {
            self.ctl().cancel();
            return None;
        }
        (self.wake)();
        let mut slot = lock(&self.sh.answer);
        loop {
            if self.ctl().is_cancelled() {
                return None;
            }
            match slot.take() {
                Some(a @ Answer::Conflict(_)) if conflict => return Some(a),
                Some(a @ Answer::Error(_)) if !conflict => return Some(a),
                _ => {}
            }
            slot = self
                .sh
                .answer_cv
                .wait(slot)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Folder times last: adding files changed them. Only folders this job created.
    fn set_dir_times(&self) {
        for (i, d) in self.plan.dirs.iter().enumerate().rev() {
            if self.dir_created[i].load(Ordering::Relaxed) {
                set_mtime(&d.target, d.mtime);
            }
        }
    }

    fn finish(&self, mut summary: Summary) -> Summary {
        let totals = std::mem::take(&mut *lock(&self.totals));
        summary.files_copied = totals.files_copied;
        summary.folders_moved += totals.folders_moved;
        summary.skipped = totals.skipped;
        // What the scan could not read first, unless it moved with its item in one rename.
        summary.failed =
            self.plan
                .unreadable
                .iter()
                .filter(|(p, _)| {
                    !self.spec.sources.iter().enumerate().any(|(k, s)| {
                        self.moved_as_whole(Some(k)) && (p == s || moves::is_under(p, s))
                    })
                })
                .cloned()
                .chain(totals.failed)
                .collect();
        if self.hand_over.load(Ordering::Relaxed) {
            // Every item with work left goes, partly copied ones included: Explorer asks
            // its own questions about the files already there. A selected folder link
            // never goes (Explorer would move what is behind it): it stays in place and
            // is reported as failed, with the access denied that led here.
            for (k, s) in self.spec.sources.iter().enumerate() {
                if self.remaining[k].load(Ordering::Relaxed) == 0 {
                    continue;
                }
                if self.is_link_item(Some(k)) {
                    summary.failed.push((s.clone(), E_ACCESSDENIED));
                } else {
                    summary.windows_copy.push(s.clone());
                }
            }
        }
        summary.state = if self.ctl().is_cancelled() {
            JobState::Cancelled
        } else {
            JobState::Done
        };
        summary
    }
}

/// Describes a failed `copy_file`. Access denied while the source can be read means the
/// target folder refused the new file.
fn copy_fail(f: &PlanFile, dst: &WPath, hr: i32) -> Fail {
    if hr == E_ACCESSDENIED && can_read(&f.source, f.is_link) {
        Fail {
            path: dst.clone(),
            hr,
            target_denied: true,
        }
    } else {
        Fail {
            path: f.source.clone(),
            hr,
            target_denied: false,
        }
    }
}

struct Stat {
    attrs: u32,
    size: u64,
    mtime: u64,
}

/// Attributes, size and last-write time of whatever is at `path` (a link not followed).
fn stat(path: &WPath) -> Option<Stat> {
    let w = path.to_extended();
    let mut data = WIN32_FILE_ATTRIBUTE_DATA::default();
    // SAFETY: `w` is a NUL-terminated UTF-16 path and `data` is the struct this info level
    // fills; both outlive the call.
    unsafe {
        GetFileAttributesExW(
            PCWSTR(w.as_ptr()),
            GetFileExInfoStandard,
            &mut data as *mut WIN32_FILE_ATTRIBUTE_DATA as *mut c_void,
        )
    }
    .ok()?;
    let t = data.ftLastWriteTime;
    Some(Stat {
        attrs: data.dwFileAttributes,
        size: (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow),
        mtime: (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime),
    })
}

fn is_dir(path: &WPath) -> bool {
    stat(path).is_some_and(|s| s.attrs & ATTR_DIRECTORY != 0)
}

/// Creates one folder. `Ok(false)` when a folder is already there.
fn create_dir(path: &WPath) -> Result<bool, i32> {
    let w = path.to_extended();
    // SAFETY: `w` is a NUL-terminated UTF-16 path that outlives the call.
    match unsafe { CreateDirectoryW(PCWSTR(w.as_ptr()), None) } {
        Ok(()) => Ok(true),
        Err(e) if e.code().0 == E_ALREADY_EXISTS && is_dir(path) => Ok(false),
        Err(e) => Err(e.code().0),
    }
}

/// Creates a folder and its missing parents; the error names the folder that failed.
fn create_dir_all(path: &WPath) -> Result<(), (WPath, i32)> {
    match create_dir(path) {
        Ok(_) => Ok(()),
        Err(E_PATH_NOT_FOUND) => {
            let (parent, _) = path.parent().ok_or((path.clone(), E_PATH_NOT_FOUND))?;
            create_dir_all(&parent)?;
            create_dir(path)
                .map(|_| ())
                .map_err(|hr| (path.clone(), hr))
        }
        Err(hr) => Err((path.clone(), hr)),
    }
}

fn set_attrs(path: &WPath, attrs: u32) -> bool {
    let attrs = if attrs == 0 {
        FILE_ATTRIBUTE_NORMAL
    } else {
        FILE_FLAGS_AND_ATTRIBUTES(attrs)
    };
    let w = path.to_extended();
    // SAFETY: `w` is a NUL-terminated UTF-16 path that outlives the call.
    unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), attrs) }.is_ok()
}

fn move_replace(from: &WPath, to: &WPath) -> Result<(), i32> {
    let (f, t) = (from.to_extended(), to.to_extended());
    // SAFETY: both are NUL-terminated UTF-16 paths that outlive the call.
    unsafe {
        MoveFileExW(
            PCWSTR(f.as_ptr()),
            PCWSTR(t.as_ptr()),
            MOVEFILE_REPLACE_EXISTING,
        )
    }
    .map_err(|e| e.code().0)
}

/// Deletes a file of ours, read-only or not. A file that still cannot be deleted gets
/// its attributes back; the error is the HRESULT of the last attempt.
fn delete_file(path: &WPath) -> Result<(), i32> {
    let w = path.to_extended();
    let p = PCWSTR(w.as_ptr());
    // SAFETY: `w` is a NUL-terminated UTF-16 path that outlives every call below.
    let hr = match unsafe { DeleteFileW(p) } {
        Ok(()) => return Ok(()),
        Err(e) => e.code().0,
    };
    let Some(old) = stat(path) else {
        return Err(hr);
    };
    if !set_attrs(path, 0) {
        return Err(hr);
    }
    // SAFETY: as above.
    unsafe { DeleteFileW(p) }.map_err(|e| {
        set_attrs(path, old.attrs & SETTABLE_ATTRS);
        e.code().0
    })
}

/// A free name for the temporary copy next to a target, `~sc<8 hex digits>.sc-tmp`: as
/// short whatever the target's length, so a target near the 255-character limit can be
/// replaced too. Never the name of something already there.
fn temp_name(dir: &WPath) -> Vec<u16> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let pid = u64::from(std::process::id());
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let mix = (nanos ^ (pid << 32)).wrapping_add(n.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let name = wide(&format!("~sc{:08x}.sc-tmp", (mix ^ (mix >> 32)) as u32));
        if stat(&dir.join(&name)).is_none() {
            return name;
        }
    }
}

/// Whether the file's data can be opened for reading.
fn can_read(path: &WPath, link: bool) -> bool {
    let w = path.to_extended();
    let flags = if link {
        FILE_FLAG_OPEN_REPARSE_POINT
    } else {
        FILE_FLAGS_AND_ATTRIBUTES(0)
    };
    // SAFETY: `w` is a NUL-terminated UTF-16 path that outlives the call.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            flags,
            None,
        )
    };
    match handle {
        Ok(h) => {
            // SAFETY: a valid handle from CreateFileW, closed once.
            unsafe {
                let _ = CloseHandle(h);
            }
            true
        }
        Err(_) => false,
    }
}

/// Sets a folder's last-write time (a FILETIME value).
fn set_mtime(path: &WPath, mtime: u64) -> bool {
    let w = path.to_extended();
    // SAFETY: `w` is a NUL-terminated UTF-16 path that outlives the call. Folders open
    // only with backup semantics; writing attributes works on read-only ones too.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    };
    let Ok(h) = handle else {
        return false;
    };
    let ft = FILETIME {
        dwLowDateTime: mtime as u32,
        dwHighDateTime: (mtime >> 32) as u32,
    };
    // SAFETY: `h` is a valid handle opened with FILE_WRITE_ATTRIBUTES; `ft` outlives the
    // call. The handle is closed once.
    unsafe {
        let ok = SetFileTime(h, None, None, Some(&ft)).is_ok();
        let _ = CloseHandle(h);
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{Receiver, channel};
    use std::time::{Duration, Instant, SystemTime};
    use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};
    use windows::core::PCWSTR;

    const HIDDEN: u32 = 0x2;
    const READONLY: u32 = 0x1;
    const SHARING_VIOLATION: i32 = 0x8007_0020u32 as i32;
    const ACCESS_DENIED: i32 = 0x8007_0005u32 as i32;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let p = std::env::temp_dir().join(format!("sc_job_{tag}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
        fn path(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }
        fn w(&self, rel: &str) -> WPath {
            wp(&self.path(rel))
        }
        fn file(&self, rel: &str, data: &[u8]) -> PathBuf {
            let p = self.path(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, data).unwrap();
            p
        }
        fn dir(&self, rel: &str) -> PathBuf {
            let p = self.path(rel);
            std::fs::create_dir_all(&p).unwrap();
            p
        }
        /// A file of real (non-sparse) data.
        fn data_file(&self, rel: &str, len: usize) -> PathBuf {
            let p = self.path(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            let mut f = std::io::BufWriter::new(std::fs::File::create(&p).unwrap());
            let chunk: Vec<u8> = (0..1usize << 20).map(|i| (i * 31 % 251) as u8).collect();
            let mut left = len;
            while left > 0 {
                let n = left.min(chunk.len());
                f.write_all(&chunk[..n]).unwrap();
                left -= n;
            }
            f.flush().unwrap();
            p
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn wp(p: &Path) -> WPath {
        WPath::parse(&p.to_string_lossy()).unwrap()
    }

    fn set_attrs(p: &Path, attrs: u32) {
        let w = wp(p).to_extended();
        // SAFETY: `w` is a NUL-terminated UTF-16 path that outlives the call.
        unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attrs)) }
            .unwrap();
    }

    fn attrs(p: &Path) -> u32 {
        std::fs::symlink_metadata(p).unwrap().file_attributes()
    }

    fn set_dir_mtime(p: &Path, t: SystemTime) {
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        std::fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(p)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    /// Opens `p` with no sharing, so every other open fails with a sharing violation.
    fn lock(p: &Path) -> std::fs::File {
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(p)
            .unwrap()
    }

    fn spec(sources: Vec<WPath>, into: WPath, mode: OverwriteMode) -> JobSpec {
        JobSpec {
            kind: Kind::Copy,
            sources,
            source_archive: None,
            password: None,
            target_archive: None,
            pack: None,
            archive_edit: None,
            remote: None,
            target: Target::Into(into),
            mask: MaskSet::parse("*.*"),
            mode,
        }
    }

    #[test]
    fn sync_mode_skips_a_target_saved_after_the_comparison() {
        let t = Tmp::new("mirror_newer");
        t.file(r"L\a.txt", b"listed as newer");
        t.file(r"R\a.txt", b"edited since");
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(t.path(r"L\a.txt"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let mut s = spec(
            vec![t.w(r"L\a.txt")],
            t.w("R"),
            OverwriteMode::OverwriteOlderSync,
        );
        s.target = Target::Mirror {
            from: t.w("L"),
            to: t.w("R"),
        };
        let out = run(s, no_questions);
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(std::fs::read(t.path(r"R\a.txt")).unwrap(), b"edited since");
        assert_eq!(out.summary.skipped, vec![t.w(r"L\a.txt")]);
    }

    #[test]
    fn mirror_never_offers_windows_copy() {
        let t = Tmp::new("mirror_wincopy");
        t.file(r"L\sub\a.txt", b"a");
        let dst = t.dir(r"R\sub");
        let Some(_deny) = DenyCreate::new(&dst) else {
            eprintln!("skipped: icacls could not set a deny entry here");
            return;
        };
        let mut s = spec(
            vec![t.w(r"L\sub\a.txt")],
            t.w("R"),
            OverwriteMode::OverwriteOlderSync,
        );
        s.target = Target::Mirror {
            from: t.w("L"),
            to: t.w("R"),
        };
        let out = run(s, |h, ev| {
            if let JobEvent::Error(_) = ev {
                h.answer_error(ErrorAnswer::Skip);
            }
        });
        assert_eq!(out.errors.len(), 1, "{:?}", out.errors);
        assert!(!out.errors[0].windows_copy_allowed, "{:?}", out.errors[0]);
    }

    #[test]
    fn mirror_copies_to_relative_paths() {
        let t = Tmp::new("mirror");
        t.file(r"L\a.txt", b"new a");
        t.file(r"L\b\c\y.txt", b"new y");
        t.file(r"L\newdir\z.txt", b"z");
        t.file(r"R\b\c\y.txt", b"old");
        let mut s = spec(
            vec![t.w(r"L\a.txt"), t.w(r"L\b\c\y.txt"), t.w(r"L\newdir")],
            t.w("R"),
            OverwriteMode::OverwriteAll,
        );
        s.target = Target::Mirror {
            from: t.w("L"),
            to: t.w("R"),
        };
        let out = run(s, no_questions);
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(std::fs::read(t.path(r"R\a.txt")).unwrap(), b"new a");
        assert_eq!(std::fs::read(t.path(r"R\b\c\y.txt")).unwrap(), b"new y");
        assert_eq!(std::fs::read(t.path(r"R\newdir\z.txt")).unwrap(), b"z");
        assert!(!t.path(r"R\y.txt").exists());
    }

    fn launch(spec: JobSpec) -> (JobHandle, Receiver<(u64, JobEvent)>) {
        let (tx, rx) = channel();
        let h = start(spec, tx, Arc::new(|| {}));
        (h, rx)
    }

    /// Cancels on drop so a failed assertion never leaves a job thread waiting forever.
    struct CancelOnDrop(JobHandle);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            self.0.cancel();
        }
    }

    #[derive(Debug)]
    struct Outcome {
        summary: Summary,
        conflicts: Vec<ConflictInfo>,
        errors: Vec<ErrorInfo>,
    }

    /// Runs the event loop until `Finished`, handing each question to `on`.
    fn drive(
        h: &JobHandle,
        rx: &Receiver<(u64, JobEvent)>,
        mut on: impl FnMut(&JobHandle, &JobEvent),
    ) -> Outcome {
        let _guard = CancelOnDrop(h.clone());
        let (mut conflicts, mut errors) = (Vec::new(), Vec::new());
        loop {
            let (id, ev) = rx
                .recv_timeout(Duration::from_secs(60))
                .expect("no job event within 60 s");
            assert_eq!(id, h.id());
            match &ev {
                JobEvent::Finished(s) => {
                    return Outcome {
                        summary: s.clone(),
                        conflicts,
                        errors,
                    };
                }
                JobEvent::Conflict(c) => conflicts.push(c.clone()),
                JobEvent::Error(e) => errors.push(e.clone()),
            }
            on(h, &ev);
        }
    }

    fn run(spec: JobSpec, on: impl FnMut(&JobHandle, &JobEvent)) -> Outcome {
        let (h, rx) = launch(spec);
        drive(&h, &rx, on)
    }

    fn no_questions(_: &JobHandle, ev: &JobEvent) {
        panic!("unexpected question: {ev:?}");
    }

    fn wait_until(what: &str, cond: impl Fn() -> bool) {
        let start = Instant::now();
        while !cond() {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "timed out waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Every file name below `dir`, recursively.
    fn all_names(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            out.push(e.file_name().to_string_lossy().into_owned());
            if e.file_type().unwrap().is_dir() {
                out.extend(all_names(&e.path()));
            }
        }
        out
    }

    fn assert_no_tmp(dir: &Path) {
        let names = all_names(dir);
        assert!(
            !names.iter().any(|n| n.ends_with(".sc-tmp")),
            "temporary file left: {names:?}"
        );
    }

    #[test]
    fn copies_tree_with_many_small_files() {
        let t = Tmp::new("tree");
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
        for d in 0..5 {
            for i in 0..100 {
                t.file(
                    &format!("src\\tree\\d{d}\\f{i}.txt"),
                    format!("{d}-{i}").repeat(i + 1).as_bytes(),
                );
            }
        }
        set_attrs(&t.path("src\\tree\\d2"), HIDDEN);
        for d in 0..5 {
            set_dir_mtime(
                &t.path(&format!("src\\tree\\d{d}")),
                old + Duration::from_secs(d),
            );
        }
        set_dir_mtime(&t.path("src\\tree"), old);
        t.dir("dst");

        let out = run(
            spec(vec![t.w("src\\tree")], t.w("dst"), OverwriteMode::Ask),
            no_questions,
        );

        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.files_copied, 500);
        assert!(out.summary.skipped.is_empty() && out.summary.failed.is_empty());
        for d in 0..5 {
            for i in 0..100 {
                let rel = format!("tree\\d{d}\\f{i}.txt");
                assert_eq!(
                    std::fs::read(t.path(&format!("src\\{rel}"))).unwrap(),
                    std::fs::read(t.path(&format!("dst\\{rel}"))).unwrap(),
                    "{rel}"
                );
            }
        }
        for rel in [
            "tree", "tree\\d0", "tree\\d1", "tree\\d2", "tree\\d3", "tree\\d4",
        ] {
            let (s, d) = (
                t.path(&format!("src\\{rel}")),
                t.path(&format!("dst\\{rel}")),
            );
            assert_eq!(
                std::fs::metadata(&d).unwrap().modified().unwrap(),
                std::fs::metadata(&s).unwrap().modified().unwrap(),
                "mtime of {rel}"
            );
            assert_eq!(attrs(&d) & HIDDEN, attrs(&s) & HIDDEN, "attrs of {rel}");
        }
        assert_ne!(attrs(&t.path("dst\\tree\\d2")) & HIDDEN, 0);
    }

    #[test]
    fn ask_conflict_then_skip_all() {
        let t = Tmp::new("skipall");
        let mut srcs = Vec::new();
        for n in ["a.txt", "b.txt", "c.txt"] {
            t.file(&format!("src\\{n}"), b"new");
            t.file(&format!("dst\\{n}"), b"old");
            srcs.push(t.w(&format!("src\\{n}")));
        }

        let out = run(spec(srcs, t.w("dst"), OverwriteMode::Ask), |h, ev| {
            if let JobEvent::Conflict(_) = ev {
                // Long enough for the other lanes to reach their conflicts and queue up.
                std::thread::sleep(Duration::from_millis(200));
                h.answer_conflict(ConflictAnswer::SkipAll);
            }
        });

        assert_eq!(out.conflicts.len(), 1, "{:?}", out.conflicts);
        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.files_copied, 0);
        assert_eq!(out.summary.skipped.len(), 3);
        for n in ["a.txt", "b.txt", "c.txt"] {
            assert_eq!(std::fs::read(t.path(&format!("dst\\{n}"))).unwrap(), b"old");
        }
    }

    /// The user's report: "Overwrite all older" answered to the first question, and the
    /// copy "did not start". `dst_time` is the targets' time against the sources' `T`.
    fn overwrite_all_older_with_targets_at(name: &str, dst_time: u64) -> (Tmp, Outcome) {
        const T: u64 = 132_000_000_000_000_000;
        let t = Tmp::new(name);
        let mut srcs = Vec::new();
        for n in ["a.txt", "b.txt", "c.txt"] {
            t.file(&format!("src\\{n}"), b"new");
            t.file(&format!("dst\\{n}"), b"old");
            assert!(set_mtime(&t.w(&format!("src\\{n}")), T));
            assert!(set_mtime(&t.w(&format!("dst\\{n}")), T + dst_time - 100));
            srcs.push(t.w(&format!("src\\{n}")));
        }
        let out = run(spec(srcs, t.w("dst"), OverwriteMode::Ask), |h, ev| {
            if let JobEvent::Conflict(_) = ev {
                std::thread::sleep(Duration::from_millis(200));
                h.answer_conflict(ConflictAnswer::OverwriteAllOlder);
            }
        });
        (t, out)
    }

    #[test]
    fn overwrite_all_older_replaces_the_older_targets() {
        // Targets 100 ticks older than the sources.
        let (t, out) = overwrite_all_older_with_targets_at("allolder", 0);
        assert_eq!(out.conflicts.len(), 1, "{:?}", out.conflicts);
        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.files_copied, 3);
        for n in ["a.txt", "b.txt", "c.txt"] {
            assert_eq!(std::fs::read(t.path(&format!("dst\\{n}"))).unwrap(), b"new");
        }
    }

    #[test]
    fn overwrite_all_older_leaves_targets_of_the_same_time() {
        // Targets of exactly the sources' time: what a second copy of the same files meets.
        let (t, out) = overwrite_all_older_with_targets_at("allolder_same", 100);
        assert_eq!(out.conflicts.len(), 1, "{:?}", out.conflicts);
        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.files_copied, 0);
        assert_eq!(out.summary.skipped.len(), 3);
        for n in ["a.txt", "b.txt", "c.txt"] {
            assert_eq!(std::fs::read(t.path(&format!("dst\\{n}"))).unwrap(), b"old");
        }
    }

    #[test]
    fn overwrite_keeps_old_on_failure() {
        let t = Tmp::new("keepold");
        let src = t.file("src\\s\\f.txt", b"new content");
        t.file("dst\\s\\f.txt", b"old");
        // The scan only lists the folder; the copy is the first to open the file.
        let _lock = lock(&src);

        let out = run(
            spec(vec![t.w("src\\s")], t.w("dst"), OverwriteMode::OverwriteAll),
            |h, ev| {
                if let JobEvent::Error(_) = ev {
                    h.answer_error(ErrorAnswer::Skip);
                }
            },
        );

        assert_eq!(out.errors.len(), 1);
        assert_eq!(out.errors[0].hresult, SHARING_VIOLATION);
        assert!(!out.errors[0].needs_admin);
        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.skipped, vec![wp(&src)]);
        assert_eq!(std::fs::read(t.path("dst\\s\\f.txt")).unwrap(), b"old");
        assert_no_tmp(&t.path("dst"));
    }

    #[test]
    fn overwrite_clears_readonly_target() {
        let t = Tmp::new("readonly");
        t.file("src\\f.txt", b"new");
        let dst = t.file("dst\\f.txt", b"old");
        set_attrs(&dst, READONLY | HIDDEN);

        let out = run(
            spec(
                vec![t.w("src\\f.txt")],
                t.w("dst"),
                OverwriteMode::OverwriteAll,
            ),
            no_questions,
        );

        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.files_copied, 1);
        assert_eq!(std::fs::read(&dst).unwrap(), b"new");
        assert_eq!(attrs(&dst) & (READONLY | HIDDEN), 0);
        assert_no_tmp(&t.path("dst"));
    }

    #[test]
    fn overwrite_works_for_a_name_near_the_length_limit() {
        // 250 characters: a temp name built from it (`~<name>.sc-tmp`) would be too long.
        let t = Tmp::new("longname");
        let name = format!("{}.txt", "n".repeat(246));
        t.file(&format!("src\\{name}"), b"new");
        let dst = t.file(&format!("dst\\{name}"), b"old");
        let out = run(
            spec(
                vec![t.w(&format!("src\\{name}"))],
                t.w("dst"),
                OverwriteMode::OverwriteAll,
            ),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(std::fs::read(&dst).unwrap(), b"new");
        assert_no_tmp(&t.path("dst"));
    }

    #[test]
    fn a_delete_that_fails_keeps_the_attributes() {
        let t = Tmp::new("delattrs");
        let f = t.file("f.txt", b"x");
        set_attrs(&f, READONLY | HIDDEN);
        // Open without delete sharing: the delete fails with a sharing violation.
        let hold = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1)
            .open(&f)
            .unwrap();
        let _ = delete_file(&wp(&f));
        drop(hold);
        assert!(f.exists());
        assert_eq!(attrs(&f) & (READONLY | HIDDEN), READONLY | HIDDEN);
        set_attrs(&f, 0x80);
    }

    #[test]
    fn file_never_replaces_a_folder() {
        let t = Tmp::new("isfolder");
        t.file("src\\f.txt", b"new");
        t.file("dst\\f.txt\\inner.txt", b"keep");

        let out = run(
            spec(
                vec![t.w("src\\f.txt")],
                t.w("dst"),
                OverwriteMode::OverwriteAll,
            ),
            |h, ev| {
                if let JobEvent::Error(_) = ev {
                    h.answer_error(ErrorAnswer::Skip);
                }
            },
        );

        assert_eq!(out.errors.len(), 1);
        assert_eq!(out.errors[0].hresult, 0x8007_0150u32 as i32);
        assert!(!out.errors[0].needs_admin);
        assert_eq!(out.summary.skipped, vec![t.w("src\\f.txt")]);
        assert_eq!(
            std::fs::read(t.path("dst\\f.txt\\inner.txt")).unwrap(),
            b"keep"
        );
        assert_no_tmp(&t.path("dst"));
    }

    #[test]
    fn rename_all_auto_names() {
        let t = Tmp::new("rename");
        t.file("src\\a.txt", b"new");
        t.file("dst\\a.txt", b"old");

        let out = run(
            spec(
                vec![t.w("src\\a.txt")],
                t.w("dst"),
                OverwriteMode::RenameAll,
            ),
            no_questions,
        );

        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.files_copied, 1);
        assert_eq!(std::fs::read(t.path("dst\\a (2).txt")).unwrap(), b"new");
        assert_eq!(std::fs::read(t.path("dst\\a.txt")).unwrap(), b"old");
    }

    #[test]
    fn case_only_difference_is_a_conflict() {
        let t = Tmp::new("case");
        t.file("src\\A.txt", b"new!");
        t.file("dst\\a.txt", b"old");

        let out = run(
            spec(vec![t.w("src\\A.txt")], t.w("dst"), OverwriteMode::Ask),
            |h, ev| {
                if let JobEvent::Conflict(_) = ev {
                    h.answer_conflict(ConflictAnswer::Skip);
                }
            },
        );

        assert_eq!(out.conflicts.len(), 1);
        let c = &out.conflicts[0];
        assert_eq!(c.source, t.w("src\\A.txt"));
        assert_eq!((c.src_size, c.dst_size), (4, 3));
        assert_eq!(out.summary.skipped, vec![t.w("src\\A.txt")]);
        assert_eq!(std::fs::read(t.path("dst\\a.txt")).unwrap(), b"old");
    }

    #[test]
    fn locked_source_reports_error_and_continues() {
        let t = Tmp::new("locked");
        for i in 0..10 {
            t.file(&format!("src\\d\\f{i}.txt"), format!("data {i}").as_bytes());
        }
        let locked = t.path("src\\d\\f3.txt");
        let _lock = lock(&locked);

        let out = run(
            spec(vec![t.w("src\\d")], t.w("dst"), OverwriteMode::Ask),
            |h, ev| {
                if let JobEvent::Error(_) = ev {
                    h.answer_error(ErrorAnswer::Skip);
                }
            },
        );

        assert_eq!(out.errors.len(), 1);
        assert_eq!(out.errors[0].path, wp(&locked));
        assert_eq!(out.errors[0].hresult, SHARING_VIOLATION);
        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.files_copied, 9);
        assert_eq!(out.summary.skipped, vec![wp(&locked)]);
        assert!(!t.path("dst\\d\\f3.txt").exists());
        for i in (0..10).filter(|&i| i != 3) {
            assert_eq!(
                std::fs::read(t.path(&format!("dst\\d\\f{i}.txt"))).unwrap(),
                format!("data {i}").as_bytes()
            );
        }
    }

    #[test]
    fn long_paths_copy() {
        let t = Tmp::new("long");
        let mut rel = String::from("src\\top");
        while t.path(&rel).to_string_lossy().len() < 300 {
            rel.push_str("\\a_rather_long_folder_name_0123456789");
        }
        let file = format!("{rel}\\file.txt");
        let src = t.file(&file, b"deep");
        assert!(src.to_string_lossy().len() > 300);

        let out = run(
            spec(vec![t.w("src\\top")], t.w("dst"), OverwriteMode::Ask),
            no_questions,
        );

        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.files_copied, 1);
        let dst = t.path(&format!("dst{}", &file["src".len()..]));
        assert_eq!(std::fs::read(dst).unwrap(), b"deep");
    }

    #[test]
    fn pause_resume_and_progress() {
        let t = Tmp::new("pause");
        const BIG: usize = 100 << 20;
        t.data_file("src\\p\\big.bin", BIG);
        for i in 0..3 {
            t.file(&format!("src\\p\\s{i}.txt"), b"small");
        }
        let total = BIG as u64 + 3 * 5;
        let (h, rx) = launch(spec(vec![t.w("src\\p")], t.w("dst"), OverwriteMode::Ask));
        let _guard = CancelOnDrop(h.clone());
        h.pause();

        wait_until("Paused", || h.progress().state == JobState::Paused);
        // Let a chunk that was in flight when pausing land.
        std::thread::sleep(Duration::from_millis(100));
        let p = h.progress();
        assert_eq!((p.files_total, p.bytes_total), (4, total));
        std::thread::sleep(Duration::from_millis(300));
        let q = h.progress();
        assert_eq!(q.state, JobState::Paused);
        assert_eq!(q.bytes_done, p.bytes_done, "bytes moved while paused");
        assert!(q.bytes_done < total);
        h.resume();
        let out = drive(&h, &rx, no_questions);

        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.files_copied, 4);
        let end = h.progress();
        assert_eq!(end.state, JobState::Done);
        assert_eq!((end.files_done, end.bytes_done), (4, total));
        assert_eq!(
            std::fs::metadata(t.path("dst\\p\\big.bin")).unwrap().len(),
            BIG as u64
        );
    }

    #[test]
    fn cancel_mid_job() {
        let t = Tmp::new("cancel");
        for i in 0..40 {
            t.file(
                &format!("src\\s\\f{i:02}.txt"),
                format!("file {i}").as_bytes(),
            );
        }
        t.data_file("src\\s\\mid.bin", 8 << 20);
        t.file("src\\s\\c.txt", b"new");
        t.file("dst\\s\\c.txt", b"old");
        // One existing target pairs with Overwrite-all: the other files would have been
        // overwritten through temporary files, had the job got that far.
        for i in 30..40 {
            t.file(&format!("dst\\s\\f{i:02}.txt"), b"old");
        }

        // The conflict question holds one lane; cancelling then stops the job wherever
        // the other lanes are.
        let out = run(
            spec(vec![t.w("src\\s")], t.w("dst"), OverwriteMode::Ask),
            |h, ev| {
                if let JobEvent::Conflict(_) = ev {
                    h.cancel();
                }
            },
        );

        assert_eq!(out.summary.state, JobState::Cancelled);
        assert_eq!(out.conflicts.len(), 1);
        assert_no_tmp(&t.path("dst"));
        for name in all_names(&t.path("dst\\s")) {
            let got = std::fs::read(t.path(&format!("dst\\s\\{name}"))).unwrap();
            if got != b"old" {
                let want = std::fs::read(t.path(&format!("src\\s\\{name}"))).unwrap();
                assert_eq!(got, want, "partial file {name}");
            }
        }
    }

    /// Denies creating files in a folder (for everyone) until dropped.
    struct DenyCreate(PathBuf);
    impl DenyCreate {
        fn new(dir: &Path) -> Option<DenyCreate> {
            let ok = std::process::Command::new("icacls")
                .arg(dir)
                .args(["/deny", "*S-1-1-0:(WD,AD)"])
                .output()
                .ok()?
                .status
                .success();
            ok.then(|| DenyCreate(dir.to_path_buf()))
        }
    }
    impl Drop for DenyCreate {
        fn drop(&mut self) {
            let _ = std::process::Command::new("icacls")
                .arg(&self.0)
                .args(["/remove:d", "*S-1-1-0"])
                .output();
        }
    }

    /// Denies listing a folder (for everyone) until dropped.
    struct DenyList(PathBuf);
    impl DenyList {
        fn new(dir: &Path) -> Option<DenyList> {
            let ok = std::process::Command::new("icacls")
                .arg(dir)
                .args(["/deny", "*S-1-1-0:(RD)"])
                .output()
                .ok()?
                .status
                .success();
            // The entry must really stop us, or the test proves nothing.
            (ok && std::fs::read_dir(dir).is_err()).then(|| DenyList(dir.to_path_buf()))
        }
    }
    impl Drop for DenyList {
        fn drop(&mut self) {
            let _ = std::process::Command::new("icacls")
                .arg(&self.0)
                .args(["/remove:d", "*S-1-1-0"])
                .output();
        }
    }

    #[test]
    fn unreadable_folder_fails_alone_in_a_copy() {
        let t = Tmp::new("unreadc");
        t.file("src\\tree\\a.txt", b"a");
        t.file("src\\tree\\sub\\b.txt", b"b");
        let bad = t.path("src\\tree\\bad");
        t.file("src\\tree\\bad\\x.txt", b"x");
        t.dir("dst");
        let Some(_deny) = DenyList::new(&bad) else {
            eprintln!("skipped: icacls could not set a deny entry here");
            return;
        };

        let out = run(
            spec(
                vec![t.w("src\\tree"), t.w("src\\missing.txt")],
                t.w("dst"),
                OverwriteMode::Ask,
            ),
            no_questions,
        );

        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.files_copied, 2);
        let failed: Vec<&WPath> = out.summary.failed.iter().map(|(p, _)| p).collect();
        assert_eq!(failed, [&wp(&bad), &t.w("src\\missing.txt")]);
        assert_eq!(out.summary.failed[0].1, ACCESS_DENIED);
        assert_eq!(std::fs::read(t.path("dst\\tree\\a.txt")).unwrap(), b"a");
        assert_eq!(
            std::fs::read(t.path("dst\\tree\\sub\\b.txt")).unwrap(),
            b"b"
        );
        assert!(
            !t.path("dst\\tree\\bad").exists(),
            "unreadable folder created"
        );
    }

    #[test]
    fn unreadable_folder_stays_in_a_move() {
        let t = Tmp::new("unreadm");
        t.file("src\\tree\\a.txt", b"a");
        t.file("src\\tree\\sub\\b.txt", b"b");
        let bad = t.path("src\\tree\\bad");
        t.file("src\\tree\\bad\\x.txt", b"x");
        // An existing target folder: merged file by file, not renamed in one step.
        t.dir("dst\\tree");
        let Some(deny) = DenyList::new(&bad) else {
            eprintln!("skipped: icacls could not set a deny entry here");
            return;
        };

        let out = run(
            move_spec(
                vec![t.w("src\\tree")],
                t.w("dst"),
                OverwriteMode::Ask,
                "*.*",
            ),
            no_questions,
        );

        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.files_copied, 2);
        assert_eq!(out.summary.failed, vec![(wp(&bad), ACCESS_DENIED)]);
        assert_eq!(std::fs::read(t.path("dst\\tree\\a.txt")).unwrap(), b"a");
        assert!(!t.path("src\\tree\\a.txt").exists());
        assert!(!t.path("src\\tree\\sub").exists(), "emptied folder stays");
        assert!(
            !t.path("dst\\tree\\bad").exists(),
            "unreadable folder created"
        );
        drop(deny);
        assert_eq!(std::fs::read(bad.join("x.txt")).unwrap(), b"x");
    }

    #[test]
    fn access_denied_offers_windows_copy() {
        let t = Tmp::new("denied");
        t.file("src\\a.txt", b"a");
        t.file("src\\b.txt", b"b");
        let dst = t.dir("dst");
        let Some(_deny) = DenyCreate::new(&dst) else {
            eprintln!("skipped: icacls could not set a deny entry here");
            return;
        };

        let out = run(
            spec(
                vec![t.w("src\\a.txt"), t.w("src\\b.txt")],
                t.w("dst"),
                OverwriteMode::Ask,
            ),
            |h, ev| {
                if let JobEvent::Error(_) = ev {
                    h.answer_error(ErrorAnswer::UseWindowsCopy);
                }
            },
        );

        assert_eq!(out.errors.len(), 1, "{:?}", out.errors);
        let e = &out.errors[0];
        assert_eq!(e.hresult, ACCESS_DENIED);
        assert!(e.needs_admin && e.windows_copy_allowed, "{e:?}");
        assert_eq!(out.summary.state, JobState::Cancelled);
        assert_eq!(
            out.summary.windows_copy,
            vec![t.w("src\\a.txt"), t.w("src\\b.txt")]
        );
        assert_eq!(out.summary.files_copied, 0);
    }

    #[test]
    fn denied_target_folder_never_offers_windows_copy() {
        let t = Tmp::new("deniedroot");
        t.file("src\\a.txt", b"a");
        let dst = t.dir("dst");
        let Some(_deny) = DenyCreate::new(&dst) else {
            eprintln!("skipped: icacls could not set a deny entry here");
            return;
        };

        let out = run(
            spec(vec![t.w("src\\a.txt")], t.w("dst\\new"), OverwriteMode::Ask),
            |h, ev| {
                if let JobEvent::Error(_) = ev {
                    // Ignored when not offered: the job must not hand anything over.
                    h.answer_error(ErrorAnswer::UseWindowsCopy);
                }
            },
        );

        assert_eq!(out.errors.len(), 1, "{:?}", out.errors);
        let e = &out.errors[0];
        assert_eq!(
            (e.path.clone(), e.hresult),
            (t.w("dst\\new"), ACCESS_DENIED)
        );
        assert!(e.needs_admin && !e.windows_copy_allowed, "{e:?}");
        assert_eq!(out.summary.state, JobState::Cancelled);
        assert!(out.summary.windows_copy.is_empty());
        assert!(!t.path("dst\\new").exists());
    }

    #[test]
    fn windows_copy_hands_over_untouched_folders() {
        let t = Tmp::new("handover");
        // More files in A than lanes: every lane fails on an A file and waits its turn to
        // ask, so no lane reaches B before the answer.
        for i in 0..20 {
            t.file(&format!("src\\A\\a{i:02}.txt"), b"a");
        }
        for i in 0..5 {
            t.file(&format!("src\\B\\b{i}.txt"), b"b");
        }
        let denied = t.dir("dst\\A");
        let Some(_deny) = DenyCreate::new(&denied) else {
            eprintln!("skipped: icacls could not set a deny entry here");
            return;
        };

        let out = run(
            spec(
                vec![t.w("src\\A"), t.w("src\\B")],
                t.w("dst"),
                OverwriteMode::Ask,
            ),
            |h, ev| {
                if let JobEvent::Error(_) = ev {
                    h.answer_error(ErrorAnswer::UseWindowsCopy);
                }
            },
        );

        assert_eq!(out.errors.len(), 1, "{:?}", out.errors);
        assert!(out.errors[0].needs_admin && out.errors[0].windows_copy_allowed);
        assert_eq!(out.summary.state, JobState::Cancelled);
        assert_eq!(out.summary.files_copied, 0);
        // B's folder was created up front, yet none of its files were copied: it goes too.
        assert_eq!(out.summary.windows_copy, vec![t.w("src\\A"), t.w("src\\B")]);
    }

    #[test]
    fn windows_copy_includes_partly_copied_item() {
        let t = Tmp::new("partly");
        t.file("src\\d.txt", b"d");
        t.file("src\\C\\x.txt", b"x");
        t.file("src\\C\\sub\\y.txt", b"y");
        let denied = t.dir("dst\\C\\sub");
        let Some(_deny) = DenyCreate::new(&denied) else {
            eprintln!("skipped: icacls could not set a deny entry here");
            return;
        };

        // d.txt and x.txt come before y.txt in the plan, so even a single lane copies
        // them before it fails on y.txt; the answer waits until both are done.
        let out = run(
            spec(
                vec![t.w("src\\d.txt"), t.w("src\\C")],
                t.w("dst"),
                OverwriteMode::Ask,
            ),
            |h, ev| {
                if let JobEvent::Error(_) = ev {
                    wait_until("d.txt and x.txt copied", || h.progress().files_done >= 2);
                    h.answer_error(ErrorAnswer::UseWindowsCopy);
                }
            },
        );

        assert_eq!(out.errors.len(), 1, "{:?}", out.errors);
        assert!(out.errors[0].needs_admin);
        assert_eq!(out.summary.state, JobState::Cancelled);
        assert_eq!(out.summary.files_copied, 2);
        assert_eq!(std::fs::read(t.path("dst\\C\\x.txt")).unwrap(), b"x");
        // d.txt is finished and stays; C was partly copied and goes.
        assert_eq!(out.summary.windows_copy, vec![t.w("src\\C")]);
    }

    /// How many times each of `paths` was looked at by itself before its job's files.
    fn looks_at(paths: &[WPath]) -> Vec<usize> {
        let looked = crate::copy::plan::LOOKED_ALL
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        paths
            .iter()
            .map(|p| looked.iter().filter(|l| *l == p).count())
            .collect()
    }

    #[test]
    fn each_selected_item_is_looked_at_once_before_a_job() {
        let t = Tmp::new("looked_once");
        for i in 0..6 {
            t.file(&format!("src\\f{i}.txt"), b"x");
        }
        t.file("src\\d\\in.txt", b"y");
        junction(&t.path("src\\L"), &t.dir("real"));
        t.dir("dst");
        t.dir("dst2");
        let mut sources: Vec<WPath> = (0..6).map(|i| t.w(&format!("src\\f{i}.txt"))).collect();
        sources.extend([t.w("src\\d"), t.w("src\\L"), t.w("src\\gone.txt")]);
        // A copy: outermost items and the plan.
        let out = run(
            spec(sources.clone(), t.w("dst2"), OverwriteMode::Ask),
            no_questions,
        );
        assert_eq!(out.summary.files_copied, 7, "{:?}", out.summary);
        assert_eq!(looks_at(&sources), vec![1; sources.len()], "copy");
        // A move: also folder links and whole folders.
        let out = run(
            move_spec(sources.clone(), t.w("dst"), OverwriteMode::Ask, "*.*"),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(
            looks_at(&sources),
            vec![2; sources.len()],
            "copy, then move"
        );
        assert!(t.path("dst\\d\\in.txt").exists() && t.path("dst\\f5.txt").exists());
        assert!(is_link(&t.path("dst\\L")), "the link moved as a link");
    }

    #[test]
    fn files_renamed_on_one_volume_go_through_one_lane() {
        let t = Tmp::new("mv_one_lane");
        for i in 0..40 {
            t.file(&format!("src\\f{i:02}.txt"), b"x");
        }
        t.dir("dst");
        let sources: Vec<WPath> = (0..40).map(|i| t.w(&format!("src\\f{i:02}.txt"))).collect();
        let (h, rx) = launch(move_spec(sources, t.w("dst"), OverwriteMode::Ask, "*.*"));
        let out = drive(&h, &rx, no_questions);
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(out.summary.files_copied, 40);
        assert_eq!(
            super::lock(&h.shared.lanes).len(),
            1,
            "renames, one after the other"
        );
        assert_eq!(all_names(&t.path("dst")).len(), 40);
        // A copy of the same files still has its lanes (where the machine has the CPUs).
        let sources: Vec<WPath> = (0..40).map(|i| t.w(&format!("dst\\f{i:02}.txt"))).collect();
        let (h, rx) = launch(spec(sources, t.w("copy"), OverwriteMode::Ask));
        let out = drive(&h, &rx, no_questions);
        assert_eq!(out.summary.files_copied, 40);
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        if cpus > 1 && has_seek_penalty(&t.w("copy")) != Some(true) {
            assert!(super::lock(&h.shared.lanes).len() > 1);
        }
    }

    #[test]
    fn folders_free_to_go_are_renamed_before_anything_is_scanned() {
        let t = Tmp::new("mv_rename_first");
        t.file("src\\A\\one.txt", b"1");
        t.file("src\\A\\deep\\two.txt", b"22");
        t.file("src\\B\\new.txt", b"new");
        t.file("src\\f.txt", b"f");
        junction(&t.path("src\\L"), &t.dir("real"));
        t.file("dst\\B\\old.txt", b"old");
        let sources = vec![
            t.w("src\\A"),
            t.w("src\\B"),
            t.w("src\\f.txt"),
            t.w("src\\L"),
        ];
        let links = [false, false, false, true];
        let ctl = Control::default();
        let spec = move_spec(sources.clone(), t.w("dst"), OverwriteMode::Ask, "*.*");
        // Only matching files move with another mask: nothing goes whole.
        let masked = move_spec(sources.clone(), t.w("dst"), OverwriteMode::Ask, "*.txt");
        assert_eq!(
            moves::rename_first(&masked, &links, &SourceFacts::default(), &ctl).0,
            0
        );
        // Into a folder that is not there yet: the job makes it first.
        let nowhere = move_spec(sources.clone(), t.w("none"), OverwriteMode::Ask, "*.*");
        assert_eq!(
            moves::rename_first(&nowhere, &links, &SourceFacts::default(), &ctl).0,
            0
        );
        assert!(t.path("src\\A").exists() && !t.path("none").exists());

        // A scanner may still hold a file made a moment ago, and its folder cannot be
        // renamed meanwhile (the job then moves the files one by one): try until it can.
        let mut tries = 0;
        let (moved, rest, rest_links) = loop {
            let got = moves::rename_first(&spec, &links, &SourceFacts::default(), &ctl);
            tries += 1;
            if got.0 == 1 || tries == 100 {
                break got;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(
            moved, 1,
            "A; B has a folder in its way, f.txt is a file, L a link"
        );
        assert_eq!(rest, [t.w("src\\B"), t.w("src\\f.txt"), t.w("src\\L")]);
        assert_eq!(rest_links, [false, false, true]);
        assert!(!t.path("src\\A").exists());
        assert_eq!(
            tree_files(&t.path("dst\\A")),
            [
                ("deep\\two.txt".to_string(), b"22".to_vec()),
                ("one.txt".to_string(), b"1".to_vec())
            ]
        );
        assert!(t.path("src\\B\\new.txt").exists(), "left for the job");
        // A cancelled job renames nothing more.
        t.file("src\\C\\c.txt", b"c");
        ctl.cancel();
        let again = move_spec(vec![t.w("src\\C")], t.w("dst"), OverwriteMode::Ask, "*.*");
        assert_eq!(
            moves::rename_first(&again, &[false], &SourceFacts::default(), &ctl).0,
            0
        );
        assert!(t.path("src\\C\\c.txt").exists());
    }

    #[test]
    fn a_move_counts_whole_folders_apart_from_files() {
        let t = Tmp::new("mv_counts");
        t.file("src\\A\\one.txt", b"1");
        t.file("src\\A\\deep\\two.txt", b"22");
        t.file("src\\B\\new.txt", b"new");
        t.file("src\\f.txt", b"f");
        t.file("dst\\B\\old.txt", b"old");
        let sources = vec![t.w("src\\A"), t.w("src\\B"), t.w("src\\f.txt")];
        let out = run(
            move_spec(sources, t.w("dst"), OverwriteMode::Ask, "*.*"),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        // A in one rename, or its two files one by one (see `moved_or_files`).
        assert_eq!(
            moved_or_files(&out.summary, 1, 2),
            2,
            "B's file, merged in, and f.txt"
        );
        assert!(out.summary.failed.is_empty() && out.summary.skipped.is_empty());
        let mut names = all_names(&t.path("dst"));
        names.sort();
        assert_eq!(
            names,
            [
                "A", "B", "deep", "f.txt", "new.txt", "old.txt", "one.txt", "two.txt"
            ]
        );
        assert!(all_names(&t.path("src")).is_empty(), "nothing stays behind");
    }

    #[test]
    fn a_move_of_folders_alone_ends_done() {
        let t = Tmp::new("mv_only_folders");
        t.file("src\\A\\one.txt", b"1");
        t.dir("src\\E");
        t.dir("dst");
        let out = run(
            move_spec(
                vec![t.w("src\\A"), t.w("src\\E")],
                t.w("dst"),
                OverwriteMode::Ask,
                "*.*",
            ),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        // Two folders in one rename each; A's file one by one where its rename failed.
        assert!(out.summary.folders_moved <= 2 && out.summary.files_copied <= 1);
        assert!(
            out.summary.folders_moved == 2 || out.summary.files_copied == 1 || {
                // Only the empty folder's rename failed: it was made anew.
                out.summary.folders_moved == 1
            },
            "{:?}",
            out.summary
        );
        assert_eq!(std::fs::read(t.path("dst\\A\\one.txt")).unwrap(), b"1");
        assert!(t.path("dst\\E").is_dir() && all_names(&t.path("src")).is_empty());
    }

    /// Checks the summary of a move in which `folders` folders, holding `files` files in
    /// all, could each go in one rename, and gives the number of other files moved. A
    /// folder's rename fails while a scanner still holds a file made a moment ago; its
    /// files then move one by one, and that is right too. So either all those folders
    /// are counted as folders, or all their files as files (the tests have one such
    /// folder with files).
    fn moved_or_files(s: &Summary, folders: u64, files: u64) -> u64 {
        if s.folders_moved == folders {
            s.files_copied
        } else {
            assert_eq!(s.folders_moved, 0, "{s:?}");
            assert!(s.files_copied >= files, "{s:?}");
            s.files_copied - files
        }
    }

    fn move_spec(sources: Vec<WPath>, into: WPath, mode: OverwriteMode, mask: &str) -> JobSpec {
        JobSpec {
            kind: Kind::Move,
            sources,
            source_archive: None,
            password: None,
            target_archive: None,
            pack: None,
            archive_edit: None,
            remote: None,
            target: Target::Into(into),
            mask: MaskSet::parse(mask),
            mode,
        }
    }

    /// A folder on another fixed drive than %TEMP%, removed on drop.
    struct OtherDrive(PathBuf);
    impl OtherDrive {
        fn new(tag: &str) -> Option<OtherDrive> {
            use windows::Win32::Storage::FileSystem::GetDriveTypeW;
            const DRIVE_FIXED: u32 = 3;
            let temp = std::env::temp_dir();
            let temp_drive = temp.to_string_lossy().chars().next()?.to_ascii_uppercase();
            for letter in 'C'..='Z' {
                if letter == temp_drive {
                    continue;
                }
                let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain([0]).collect();
                // SAFETY: `root` is a NUL-terminated UTF-16 string that outlives the call.
                if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != DRIVE_FIXED {
                    continue;
                }
                let dir = PathBuf::from(format!("{letter}:\\sc-test-{}-{tag}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                if std::fs::create_dir_all(&dir).is_err() {
                    continue;
                }
                if same_volume(&wp(&temp), &wp(&dir)) {
                    let _ = std::fs::remove_dir_all(&dir);
                    continue;
                }
                return Some(OtherDrive(dir));
            }
            None
        }
        fn path(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }
    }
    impl Drop for OtherDrive {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Every file below `dir` with its contents, keyed by the path relative to `dir`.
    fn tree_files(dir: &Path) -> Vec<(String, Vec<u8>)> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let e = e.unwrap();
                if e.file_type().unwrap().is_dir() {
                    walk(root, &e.path(), out);
                } else {
                    let rel = e
                        .path()
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into();
                    out.push((rel, std::fs::read(e.path()).unwrap()));
                }
            }
        }
        let mut out = Vec::new();
        if dir.exists() {
            walk(dir, dir, &mut out);
        }
        out.sort();
        out
    }

    /// Makes `link` a junction to `to` (`mklink /J`).
    fn junction(link: &Path, to: &Path) {
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        let out = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(to)
            .output()
            .unwrap();
        assert!(out.status.success(), "mklink failed");
    }

    fn is_link(p: &Path) -> bool {
        std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
    }

    /// A real folder for a link to point at: two files, a sub folder and an empty folder.
    fn link_target(t: &Tmp) -> PathBuf {
        t.file("real\\f.txt", b"f");
        t.file("real\\b.bin", b"bin");
        t.file("real\\sub\\g.txt", b"g");
        t.dir("real\\empty");
        t.path("real")
    }

    #[test]
    fn same_volume_move_of_folder_link_renames_the_link() {
        let t = Tmp::new("mvlink");
        let real = link_target(&t);
        let before = tree_files(&real);
        junction(&t.path("src\\j"), &real);
        t.dir("dst");

        let out = run(
            move_spec(vec![t.w("src\\j")], t.w("dst"), OverwriteMode::Ask, "*.*"),
            no_questions,
        );

        assert_eq!(out.summary.state, JobState::Done);
        assert!(!t.path("src\\j").exists());
        assert!(is_link(&t.path("dst\\j")), "the link itself moved");
        assert_eq!(std::fs::read(t.path("dst\\j\\sub\\g.txt")).unwrap(), b"g");
        assert_eq!(tree_files(&real), before, "the link's target changed");
        assert!(real.join("empty").is_dir());
    }

    #[test]
    fn same_volume_move_of_folder_link_with_mask_or_existing_target() {
        let t = Tmp::new("mvlinkx");
        let real = link_target(&t);
        let before = tree_files(&real);
        let unchanged = |t: &Tmp| {
            assert_eq!(tree_files(&real), before, "the link's target changed");
            assert!(real.join("empty").is_dir());
            assert!(t.path("real").is_dir());
        };

        // A mask does not apply inside a selected link: the link moves whole.
        junction(&t.path("src\\j"), &real);
        let out = run(
            move_spec(vec![t.w("src\\j")], t.w("m"), OverwriteMode::Ask, "*.txt"),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done);
        assert!(is_link(&t.path("m\\j")) && !t.path("src\\j").exists());
        unchanged(&t);

        // Existing real folder with data: one item-level question; Overwrite never
        // merges through the link, so it is a skip.
        t.file("o\\j\\keep.txt", b"keep");
        let out = run(
            move_spec(vec![t.w("m\\j")], t.w("o"), OverwriteMode::Ask, "*.*"),
            |h, ev| {
                if let JobEvent::Conflict(_) = ev {
                    h.answer_conflict(ConflictAnswer::Overwrite);
                }
            },
        );
        assert_eq!(out.conflicts.len(), 1, "{:?}", out.conflicts);
        assert_eq!(out.conflicts[0].source, t.w("m\\j"));
        assert_eq!(out.summary.skipped, vec![t.w("m\\j")]);
        assert!(is_link(&t.path("m\\j")));
        assert_eq!(all_names(&t.path("o\\j")), vec!["keep.txt".to_string()]);
        unchanged(&t);

        // Rename all: the link moves under a free name.
        let out = run(
            move_spec(vec![t.w("m\\j")], t.w("o"), OverwriteMode::RenameAll, "*.*"),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done);
        assert!(is_link(&t.path("o\\j (2)")) && !t.path("m\\j").exists());
        unchanged(&t);

        // Overwrite all onto an empty folder: replaced by the link.
        t.dir("e\\j (2)");
        let out = run(
            move_spec(
                vec![t.w("o\\j (2)")],
                t.w("e"),
                OverwriteMode::OverwriteAll,
                "*.*",
            ),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done);
        assert!(out.summary.skipped.is_empty());
        assert!(is_link(&t.path("e\\j (2)")) && !t.path("o\\j (2)").exists());
        unchanged(&t);
    }

    #[test]
    fn move_of_folder_link_onto_itself_never_removes_it() {
        let t = Tmp::new("mvlinkself");
        let real = link_target(&t);
        let before = tree_files(&real);
        junction(&t.path("src\\j"), &real);

        // Its own folder as the target, with Overwrite all: refused, the link stays.
        let out = run(
            move_spec(
                vec![t.w("src\\j")],
                t.w("src"),
                OverwriteMode::OverwriteAll,
                "*.*",
            ),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.failed, vec![(t.w("src\\j"), E_SAME_FILE)]);
        assert!(is_link(&t.path("src\\j")), "the link was removed");
        assert_eq!(tree_files(&real), before, "the link's target changed");

        // A change of case only: a plain rename, no question.
        let mut s = move_spec(vec![t.w("src\\j")], t.w("src"), OverwriteMode::Ask, "*.*");
        s.target = Target::As(t.w("src\\J"));
        let out = run(s, no_questions);
        assert_eq!(out.summary.state, JobState::Done);
        assert!(out.summary.failed.is_empty() && out.summary.skipped.is_empty());
        assert_eq!(all_names(&t.path("src")), vec!["J".to_string()]);
        assert!(is_link(&t.path("src\\J")));
        assert_eq!(tree_files(&real), before, "the link's target changed");
        assert!(real.join("empty").is_dir());
    }

    #[test]
    fn move_onto_itself_through_a_junction_removes_nothing() {
        let t = Tmp::new("mvalias");
        t.file("data\\photos\\f.txt", b"f");
        t.file("data\\photos\\sub\\g.txt", b"g");
        t.dir("data\\photos\\empty");
        t.dir("data\\photos\\sub\\empty2");
        let before = tree_files(&t.path("data"));
        // `alias` is another path to `data`, like a subst drive or an admin share.
        junction(&t.path("alias"), &t.path("data"));

        let out = run(
            move_spec(
                vec![t.w("data\\photos")],
                t.w("alias"),
                OverwriteMode::OverwriteAll,
                "*.*",
            ),
            no_questions,
        );

        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.files_copied, 0);
        assert!(
            out.summary
                .failed
                .contains(&(t.w("data\\photos"), E_SAME_FILE)),
            "{:?}",
            out.summary.failed
        );
        assert_eq!(tree_files(&t.path("data")), before);
        assert!(
            t.path("data\\photos\\empty").is_dir(),
            "empty folder removed"
        );
        assert!(
            t.path("data\\photos\\sub\\empty2").is_dir(),
            "empty folder removed"
        );
        // The junction goes first: removing `data` through it would empty the real folder.
        std::fs::remove_dir(t.path("alias")).unwrap();
    }

    #[test]
    fn link_points_to_follows_only_the_link() {
        // A junction needs no privilege; the file case below may be skipped.
        let t = Tmp::new("pointsto");
        let real = t.dir("real");
        t.dir("other");
        junction(&t.path("j"), &real);
        use moves::LinkTarget::{Is, IsNot};
        assert_eq!(moves::link_points_to(&t.w("j"), &t.w("real")), Is);
        assert!(
            !same_file(&t.w("j"), &t.w("real")),
            "the link itself is not it"
        );
        assert_eq!(moves::link_points_to(&t.w("j"), &t.w("other")), IsNot);
        assert_eq!(moves::link_points_to(&t.w("real"), &t.w("j")), IsNot);
    }

    /// What `Job::resolve` decides for one hand-built planned file, in a copy job with
    /// `mode`: "copy", "overwrite", "skip", "stop" or "refuse <HRESULT>".
    fn resolve_one(f: PlanFile, mode: OverwriteMode) -> String {
        let into = f.target.parent().unwrap().0;
        let spec = spec(vec![f.source.clone()], into, mode);
        let sh = Shared::new(Gate::new(true));
        let (tx, rx) = channel();
        let wake = || {};
        let plan = Plan {
            files: vec![f],
            ..Plan::default()
        };
        let job = Job::new(0, &spec, &sh, &tx, &wake, &plan);
        let decided = match job.resolve(&plan.files[0]) {
            Action::Copy(_) => "copy".to_string(),
            Action::Overwrite(_) => "overwrite".to_string(),
            Action::Skip => "skip".to_string(),
            Action::Refuse(hr) => format!("refuse {:08X}", hr as u32),
            Action::Stop => "stop".to_string(),
        };
        assert!(rx.try_recv().is_err(), "a question was sent");
        decided
    }

    /// A planned file link (the "link" may be a junction: `is_link` is set by hand).
    fn link_file(source: WPath, target: WPath) -> PlanFile {
        PlanFile {
            source,
            target,
            size: 1,
            mtime: 0,
            attrs: 0,
            is_link: true,
            dir_index: None,
        }
    }

    #[test]
    fn resolve_refuses_a_link_onto_its_own_target_before_the_mode() {
        let t = Tmp::new("resolvelink");
        let real = t.file("real\\r.txt", b"real");
        junction(&t.path("j"), &t.path("real"));
        t.file("other\\r.txt", b"other");
        junction(&t.path("k"), &t.path("other"));
        let refuse = format!("refuse {:08X}", E_SAME_FILE as u32);

        // The junction leads to `real`: refused even with Overwrite all.
        let f = link_file(t.w("j"), t.w("real"));
        assert_eq!(resolve_one(f.clone(), OverwriteMode::OverwriteAll), refuse);
        // With Ask, refused before any question (resolve_one fails on a question).
        assert_eq!(resolve_one(f, OverwriteMode::Ask), refuse);
        // The same target from a link that leads elsewhere: the mode decides.
        let f = link_file(t.w("k"), t.w("real"));
        assert_eq!(resolve_one(f, OverwriteMode::OverwriteAll), "overwrite");
        assert_eq!(std::fs::read(&real).unwrap(), b"real");
    }

    #[test]
    fn resolve_refuses_when_the_link_cannot_be_followed() {
        let t = Tmp::new("resolvenofollow");
        let real = t.file("b\\r.txt", b"real");
        // Following this source fails with ERROR_SYMLINK_CLASS_DISABLED (test hook), as
        // for a link on a share under the default symlink evaluation policy.
        let link = t.file(&format!("a\\r{}.txt", moves::TEST_NO_FOLLOW), b"x");
        let f = link_file(wp(&link), wp(&real));
        let refuse = format!("refuse {:08X}", E_LINK_UNCHECKED as u32);
        assert_eq!(resolve_one(f.clone(), OverwriteMode::OverwriteAll), refuse);
        assert_eq!(resolve_one(f, OverwriteMode::Ask), refuse);
        assert_eq!(std::fs::read(&real).unwrap(), b"real", "target touched");
    }

    #[test]
    fn resolve_lets_a_dangling_link_overwrite() {
        let t = Tmp::new("resolvedangling");
        t.dir("gone");
        junction(&t.path("j"), &t.path("gone"));
        std::fs::remove_dir(t.path("gone")).unwrap();
        t.file("b\\r.txt", b"real");
        let f = link_file(t.w("j"), t.w("b\\r.txt"));
        assert_eq!(resolve_one(f, OverwriteMode::OverwriteAll), "overwrite");
    }

    #[test]
    fn file_link_onto_the_file_it_points_to_is_refused() {
        let t = Tmp::new("flinkself");
        let real = t.file("b\\r.txt", b"real");
        t.dir("src");
        if std::os::windows::fs::symlink_file(&real, t.path("src\\r.txt")).is_err() {
            eprintln!("skipped: no privilege to create a file symbolic link here");
            return;
        }
        let other = OtherDrive::new("flinkself");
        if let Some(o) = &other {
            std::fs::create_dir_all(&o.0).unwrap();
            std::os::windows::fs::symlink_file(&real, o.path("r.txt")).unwrap();
        }
        // Copy, a same-volume move (rename) and a cross-volume move (copy, then delete).
        let mut cases = vec![
            (Kind::Copy, t.w("src\\r.txt")),
            (Kind::Move, t.w("src\\r.txt")),
        ];
        if let Some(o) = &other {
            cases.push((Kind::Move, wp(&o.path("r.txt"))));
        }
        for (kind, link) in cases {
            let mut s = spec(vec![link.clone()], t.w("b"), OverwriteMode::OverwriteAll);
            s.kind = kind;
            let out = run(s, no_questions);
            let what = format!("{kind:?} {link}");
            assert_eq!(out.summary.state, JobState::Done, "{what}");
            assert_eq!(
                out.summary.failed,
                vec![(link.clone(), E_SAME_FILE)],
                "{what}"
            );
            assert_eq!(out.summary.files_copied, 0, "{what}");
            assert!(!is_link(&real), "{what}: the file became a link");
            assert_eq!(std::fs::read(&real).unwrap(), b"real", "{what}");
            assert!(
                is_link(Path::new(&link.to_string_lossy())),
                "{what}: the link went"
            );
            assert_no_tmp(&t.path("b"));
        }
        if other.is_none() {
            eprintln!("note: no second fixed drive; cross-volume case not run");
        }
    }

    #[test]
    fn move_never_hands_folder_link_to_windows_copy() {
        let t = Tmp::new("mvlinkwin");
        let real = link_target(&t);
        let before = tree_files(&real);
        junction(&t.path("src\\j"), &real);
        t.file("src\\a.txt", b"a");
        let dst = t.dir("dst");
        let Some(_deny) = DenyCreate::new(&dst) else {
            eprintln!("skipped: icacls could not set a deny entry here");
            return;
        };

        let out = run(
            move_spec(
                vec![t.w("src\\j"), t.w("src\\a.txt")],
                t.w("dst"),
                OverwriteMode::Ask,
                "*.*",
            ),
            |h, ev| {
                if let JobEvent::Error(_) = ev {
                    h.answer_error(ErrorAnswer::UseWindowsCopy);
                }
            },
        );

        assert_eq!(out.errors.len(), 1, "{:?}", out.errors);
        assert!(out.errors[0].needs_admin && out.errors[0].windows_copy_allowed);
        assert_eq!(out.summary.state, JobState::Cancelled);
        assert_eq!(out.summary.windows_copy, vec![t.w("src\\a.txt")]);
        assert_eq!(out.summary.failed, vec![(t.w("src\\j"), ACCESS_DENIED)]);
        assert!(is_link(&t.path("src\\j")));
        assert_eq!(tree_files(&real), before, "the link's target changed");
    }

    #[test]
    fn cross_volume_move_of_folder_link_copies_and_removes_only_the_link() {
        let Some(other) = OtherDrive::new("xlink") else {
            eprintln!("skipped: no second fixed drive with a writable folder");
            return;
        };
        let t = Tmp::new("xlink");
        let real = link_target(&t);
        let before = tree_files(&real);
        junction(&t.path("src\\j"), &real);

        // The mask does not apply inside the link: b.bin is copied too.
        let out = run(
            move_spec(
                vec![t.w("src\\j")],
                wp(&other.0),
                OverwriteMode::Ask,
                "*.txt",
            ),
            no_questions,
        );

        assert_eq!(out.summary.state, JobState::Done);
        assert!(out.summary.skipped.is_empty() && out.summary.failed.is_empty());
        assert_eq!(tree_files(&other.path("j")), before);
        assert!(other.path("j\\empty").is_dir());
        assert!(!t.path("src\\j").exists(), "the link stayed");
        assert_eq!(tree_files(&real), before, "the link's target changed");
        assert!(real.join("empty").is_dir());
    }

    #[test]
    fn cross_volume_move_of_folder_link_keeps_link_when_a_file_is_skipped() {
        let Some(other) = OtherDrive::new("xlinkskip") else {
            eprintln!("skipped: no second fixed drive with a writable folder");
            return;
        };
        let t = Tmp::new("xlinkskip");
        let real = link_target(&t);
        let before = tree_files(&real);
        junction(&t.path("src\\j"), &real);
        std::fs::create_dir_all(other.path("j")).unwrap();
        std::fs::write(other.path("j\\f.txt"), b"old").unwrap();

        let out = run(
            move_spec(vec![t.w("src\\j")], wp(&other.0), OverwriteMode::Ask, "*.*"),
            |h, ev| {
                if let JobEvent::Conflict(_) = ev {
                    h.answer_conflict(ConflictAnswer::Skip);
                }
            },
        );

        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.skipped, vec![t.w("src\\j\\f.txt")]);
        assert!(is_link(&t.path("src\\j")), "the link was removed");
        assert_eq!(std::fs::read(other.path("j\\f.txt")).unwrap(), b"old");
        assert_eq!(std::fs::read(other.path("j\\sub\\g.txt")).unwrap(), b"g");
        assert_eq!(tree_files(&real), before, "the link's target changed");
        assert!(real.join("empty").is_dir());
    }

    #[test]
    fn same_volume_check_for_move() {
        let t = Tmp::new("samevol");
        t.dir("a\\b");
        assert!(same_volume(&t.w("a"), &t.w("a\\b")));
        assert!(same_volume(&wp(&std::env::temp_dir()), &t.w("a\\b")));
        if let Some(other) = OtherDrive::new("samevol") {
            assert!(!same_volume(&t.w("a"), &wp(&other.0)));
        }
    }

    #[test]
    fn same_volume_move_is_rename() {
        let t = Tmp::new("mvrename");
        for i in 0..999 {
            t.file(&format!("src\\big\\f{i:04}.txt"), b"data");
        }
        t.file("src\\big\\sub\\deep.txt", b"deep");
        t.dir("dst");
        let id = file_id(&t.w("src\\big\\sub\\deep.txt")).unwrap();
        // A rename keeps every file's id; a copy would give each a new one. Checked on
        // ids, not on time: an antivirus scanning the new files can make even renames
        // slow, and a timing check failed at random (P-1 of the code review).
        let rel: Vec<String> = (0..999)
            .map(|i| format!("big\\f{i:04}.txt"))
            .chain(Some("big\\sub\\deep.txt".to_string()))
            .collect();
        let ids_in = |root: &str| -> Vec<Option<(u32, u32, u32)>> {
            rel.iter()
                .map(|r| file_id(&t.w(&format!("{root}\\{r}"))))
                .collect()
        };
        let before = ids_in("src");
        assert!(before.iter().all(Option::is_some));

        let (h, rx) = launch(move_spec(
            vec![t.w("src\\big")],
            t.w("dst"),
            OverwriteMode::Ask,
            "*.*",
        ));
        let out = drive(&h, &rx, no_questions);

        assert_eq!(out.summary.state, JobState::Done);
        // One folder, whose files were never counted; or its thousand files one by one
        // (renames as well, so the ids below hold either way).
        let whole = out.summary.folders_moved == 1;
        assert_eq!(
            moved_or_files(&out.summary, 1, 1000),
            0,
            "{:?}",
            out.summary
        );
        assert_eq!(ids_in("dst"), before, "every file renamed, none copied");
        assert!(!t.path("src\\big").exists());
        let names = all_names(&t.path("dst\\big"));
        assert_eq!(names.len(), 1001, "1000 files and one folder");
        assert_eq!(
            std::fs::read(t.path("dst\\big\\sub\\deep.txt")).unwrap(),
            b"deep"
        );
        assert_eq!(
            file_id(&t.w("dst\\big\\sub\\deep.txt")),
            Some(id),
            "renamed, not copied"
        );
        // What was not scanned has no files to count in the progress either. A folder
        // renamed only after a scan (the first try failed) shows its files as done.
        let p = h.progress();
        let scanned = (1000, 999 * 4 + 4);
        let seen = (p.files_total, p.bytes_total);
        assert!(seen == scanned || (whole && seen == (0, 0)), "{seen:?}");
        assert_eq!((p.files_done, p.bytes_done), seen);
    }

    #[test]
    fn same_volume_move_conflict_inside_falls_back() {
        let t = Tmp::new("mvmerge");
        t.file("src\\a\\x.txt", b"new x");
        t.file("src\\a\\y.txt", b"y");
        t.file("src\\a\\sub\\z.txt", b"z");
        t.dir("src\\a\\empty");
        t.file("src\\b\\q.txt", b"q");
        t.file("dst\\a\\x.txt", b"old x");

        let out = run(
            move_spec(
                vec![t.w("src\\a"), t.w("src\\b")],
                t.w("dst"),
                OverwriteMode::Ask,
                "*.*",
            ),
            |h, ev| {
                if let JobEvent::Conflict(_) = ev {
                    h.answer_conflict(ConflictAnswer::Skip);
                }
            },
        );

        assert_eq!(out.conflicts.len(), 1, "{:?}", out.conflicts);
        assert_eq!(out.conflicts[0].source, t.w("src\\a\\x.txt"));
        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.skipped, vec![t.w("src\\a\\x.txt")]);
        // b in one rename, or its one file by itself (see `moved_or_files`).
        assert_eq!(
            moved_or_files(&out.summary, 1, 1),
            2,
            "y and z, merged into dst\\a"
        );
        assert_eq!(std::fs::read(t.path("dst\\a\\x.txt")).unwrap(), b"old x");
        assert_eq!(std::fs::read(t.path("dst\\a\\y.txt")).unwrap(), b"y");
        assert_eq!(std::fs::read(t.path("dst\\a\\sub\\z.txt")).unwrap(), b"z");
        assert!(t.path("dst\\a\\empty").is_dir());
        assert_eq!(std::fs::read(t.path("dst\\b\\q.txt")).unwrap(), b"q");
        // The skipped file stays, so its folder does; emptied folders are removed.
        assert_eq!(std::fs::read(t.path("src\\a\\x.txt")).unwrap(), b"new x");
        assert!(!t.path("src\\a\\y.txt").exists());
        assert!(!t.path("src\\a\\sub").exists());
        assert!(!t.path("src\\a\\empty").exists());
        assert!(!t.path("src\\b").exists());
    }

    #[test]
    fn same_volume_move_with_mask_moves_matching_files_only() {
        let t = Tmp::new("mvmask");
        t.file("src\\d\\a.txt", b"a");
        t.file("src\\d\\b.bin", b"b");
        t.file("src\\d\\s\\c.txt", b"c");
        t.file("src\\d\\t\\only.bin", b"o");
        t.file("src\\top.txt", b"top");
        t.file("src\\top.bin", b"topbin");
        let id = file_id(&t.w("src\\d\\s\\c.txt")).unwrap();

        let out = run(
            move_spec(
                vec![t.w("src\\d"), t.w("src\\top.txt"), t.w("src\\top.bin")],
                t.w("dst"),
                OverwriteMode::Ask,
                "*.txt",
            ),
            no_questions,
        );

        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.files_copied, 3);
        assert_eq!(std::fs::read(t.path("dst\\d\\a.txt")).unwrap(), b"a");
        assert_eq!(std::fs::read(t.path("dst\\d\\s\\c.txt")).unwrap(), b"c");
        // Same volume, file by file: each file is renamed, not copied.
        assert_eq!(file_id(&t.w("dst\\d\\s\\c.txt")), Some(id));
        assert_eq!(std::fs::read(t.path("dst\\top.txt")).unwrap(), b"top");
        assert!(!t.path("dst\\d\\b.bin").exists());
        assert!(!t.path("dst\\d\\t").exists());
        assert!(!t.path("dst\\top.bin").exists());
        assert_eq!(std::fs::read(t.path("src\\d\\b.bin")).unwrap(), b"b");
        assert_eq!(std::fs::read(t.path("src\\d\\t\\only.bin")).unwrap(), b"o");
        assert_eq!(std::fs::read(t.path("src\\top.bin")).unwrap(), b"topbin");
        assert!(!t.path("src\\d\\a.txt").exists());
        assert!(!t.path("src\\d\\s").exists());
        assert!(!t.path("src\\top.txt").exists());
    }

    #[test]
    fn same_volume_move_overwrite_and_kind_mismatch() {
        let t = Tmp::new("mvover");
        t.file("src\\f.txt", b"new");
        let ro = t.file("dst\\f.txt", b"old");
        set_attrs(&ro, READONLY | HIDDEN);
        t.file("src\\g.txt", b"file g");
        t.file("dst\\g.txt\\inner.txt", b"keep g");
        t.file("src\\h\\in.txt", b"folder h");
        t.file("dst\\h", b"file h");

        let out = run(
            move_spec(
                vec![t.w("src\\f.txt"), t.w("src\\g.txt"), t.w("src\\h")],
                t.w("dst"),
                OverwriteMode::OverwriteAll,
                "*.*",
            ),
            |h, ev| {
                if let JobEvent::Error(_) = ev {
                    h.answer_error(ErrorAnswer::Skip);
                }
            },
        );

        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.files_copied, 1);
        assert_eq!(std::fs::read(&ro).unwrap(), b"new");
        assert!(!t.path("src\\f.txt").exists());
        // A file never replaces a folder, nor a folder a file: both stay where they were.
        assert_eq!(out.errors.len(), 2, "{:?}", out.errors);
        assert_eq!(std::fs::read(t.path("src\\g.txt")).unwrap(), b"file g");
        assert_eq!(
            std::fs::read(t.path("dst\\g.txt\\inner.txt")).unwrap(),
            b"keep g"
        );
        assert_eq!(
            std::fs::read(t.path("src\\h\\in.txt")).unwrap(),
            b"folder h"
        );
        assert_eq!(std::fs::read(t.path("dst\\h")).unwrap(), b"file h");
    }

    #[test]
    fn cross_volume_move_deletes_after_copy() {
        let Some(other) = OtherDrive::new("xmove") else {
            eprintln!("skipped: no second fixed drive with a writable folder");
            return;
        };
        let t = Tmp::new("xmove");
        for i in 0..20 {
            t.file(&format!("src\\m\\f{i}.txt"), format!("file {i}").as_bytes());
        }
        t.data_file("src\\m\\sub\\big.bin", 3 << 20);
        let ro = t.file("src\\m\\ro.txt", b"read-only");
        set_attrs(&ro, READONLY);
        t.dir("src\\m\\empty");
        let before = tree_files(&t.path("src\\m"));

        let (h, rx) = launch(move_spec(
            vec![t.w("src\\m")],
            wp(&other.0),
            OverwriteMode::Ask,
            "*.*",
        ));
        let out = drive(&h, &rx, no_questions);

        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(out.summary.files_copied, 22);
        assert!(out.summary.skipped.is_empty() && out.summary.failed.is_empty());
        assert!(!t.path("src\\m").exists(), "source left behind");
        assert_eq!(tree_files(&other.path("m")), before);
        assert!(other.path("m\\empty").is_dir());
        assert_ne!(attrs(&other.path("m\\ro.txt")) & READONLY, 0);
        let p = h.progress();
        assert_eq!((p.files_done, p.bytes_done), (p.files_total, p.bytes_total));
    }

    #[test]
    fn cancelled_move_keeps_unmoved_sources() {
        let t = Tmp::new("mvcancel");
        t.file("src\\d\\c.txt", b"new");
        for i in 0..40 {
            t.file(&format!("src\\d\\f{i:02}.txt"), format!("d {i}").as_bytes());
        }
        for i in 0..200 {
            t.file(&format!("src\\e\\g{i:03}.txt"), format!("e {i}").as_bytes());
        }
        t.file("dst\\d\\c.txt", b"old");
        // An existing folder sends `e` through file by file too.
        t.dir("dst\\e");
        let before: Vec<(String, Vec<u8>)> = tree_files(&t.path("src"));

        // The conflict holds one lane; cancelling stops the others wherever they are.
        let out = run(
            move_spec(
                vec![t.w("src\\d"), t.w("src\\e")],
                t.w("dst"),
                OverwriteMode::Ask,
                "*.*",
            ),
            |h, ev| {
                if let JobEvent::Conflict(_) = ev {
                    h.cancel();
                }
            },
        );

        assert_eq!(out.summary.state, JobState::Cancelled);
        assert_eq!(out.conflicts.len(), 1);
        assert_eq!(std::fs::read(t.path("src\\d\\c.txt")).unwrap(), b"new");
        assert_eq!(std::fs::read(t.path("dst\\d\\c.txt")).unwrap(), b"old");
        // Every file is in exactly one place, whole.
        for (rel, data) in &before {
            let (s, d) = (
                t.path(&format!("src\\{rel}")),
                t.path(&format!("dst\\{rel}")),
            );
            if rel == "d\\c.txt" {
                continue;
            }
            assert!(s.exists() != d.exists(), "{rel}: in both or in neither");
            let got = std::fs::read(if s.exists() { &s } else { &d }).unwrap();
            assert_eq!(&got, data, "{rel}");
        }
    }

    #[test]
    fn cross_volume_cancelled_move_keeps_sources() {
        let Some(other) = OtherDrive::new("xcancel") else {
            eprintln!("skipped: no second fixed drive with a writable folder");
            return;
        };
        let t = Tmp::new("xcancel");
        t.data_file("src\\m\\big.bin", 80 << 20);
        for i in 0..10 {
            t.file(
                &format!("src\\m\\s{i}.txt"),
                format!("small {i}").as_bytes(),
            );
        }
        let before = tree_files(&t.path("src\\m"));
        let (h, rx) = launch(move_spec(
            vec![t.w("src\\m")],
            wp(&other.0),
            OverwriteMode::Ask,
            "*.*",
        ));
        let _guard = CancelOnDrop(h.clone());
        h.pause();
        wait_until("Paused", || h.progress().state == JobState::Paused);
        h.cancel();
        let out = drive(&h, &rx, no_questions);

        assert_eq!(out.summary.state, JobState::Cancelled);
        for (rel, data) in &before {
            let (s, d) = (
                t.path(&format!("src\\m\\{rel}")),
                other.path(&format!("m\\{rel}")),
            );
            assert!(s.exists() != d.exists(), "{rel}: in both or in neither");
            let got = std::fs::read(if s.exists() { &s } else { &d }).unwrap();
            assert_eq!(&got, data, "{rel}");
        }
        assert!(t.path("src\\m\\big.bin").exists());
        assert_no_tmp(&other.0);
    }

    // ----- archive sources (F5 from inside an archive) -----

    fn archive_spec(archive: &Path, items: &[&str], into: WPath, mode: OverwriteMode) -> JobSpec {
        let a = wp(archive);
        JobSpec {
            kind: Kind::Copy,
            sources: items
                .iter()
                .map(|i| WPath::parse(&format!("{}\\{i}", a.to_string_lossy())).unwrap())
                .collect(),
            source_archive: Some(a),
            password: None,
            target_archive: None,
            pack: None,
            archive_edit: None,
            remote: None,
            target: Target::Into(into),
            mask: MaskSet::parse("*.*"),
            mode,
        }
    }

    fn test_zip(t: &Tmp) -> PathBuf {
        let p = t.path("arc.zip");
        crate::archive::index::tests::make_zip(&p);
        p
    }

    #[test]
    fn extracts_folder_subtree_from_zip() {
        let t = Tmp::new("arc_tree");
        let z = test_zip(&t);
        t.dir("dst");
        let out = run(
            archive_spec(&z, &["a", "d.txt", "e"], t.w("dst"), OverwriteMode::Ask),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(out.summary.files_copied, 2);
        assert_eq!(
            std::fs::read(t.path("dst\\a\\b\\c.txt")).unwrap(),
            b"hello c"
        );
        assert_eq!(std::fs::read(t.path("dst\\d.txt")).unwrap(), b"dd");
        assert!(t.path("dst\\e").is_dir());
    }

    // ----- RAR sources: passwords, volumes, lanes -----

    fn rar_copies(t: &Tmp, names: &[&str]) {
        for n in names {
            std::fs::copy(crate::archive::tests::rar_fixture(n), t.path(n)).unwrap();
        }
    }

    fn rar_spec(archive: &Path, items: &[&str], into: WPath, pw: Option<&str>) -> JobSpec {
        let mut spec = archive_spec(archive, items, into, OverwriteMode::Ask);
        spec.password = pw.map(crate::archive::Password::new);
        spec
    }

    const ENC_SET: [&str; 4] = [
        "encrypted_members_multivol.part1.rar",
        "encrypted_members_multivol.part2.rar",
        "encrypted_members_multivol.part3.rar",
        "encrypted_members_multivol.part4.rar",
    ];

    fn crc(data: &[u8]) -> u32 {
        let mut c = flate2::Crc::new();
        c.update(data);
        c.sum()
    }

    #[test]
    fn rar_job_extracts_with_password() {
        let t = Tmp::new("rar_pw");
        rar_copies(&t, &ENC_SET);
        t.dir("dst");
        let items = ["m1.bin", "m2.bin", "m3.bin", "m4.bin"];
        let out = run(
            rar_spec(&t.path(ENC_SET[0]), &items, t.w("dst"), Some("password")),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        let crcs = [0x2d62_b28b, 0x9ac9_e626, 0xe804_5ecc, 0x64c8_dbc2];
        for (n, c) in items.iter().zip(crcs) {
            let got = std::fs::read(t.path(&format!("dst\\{n}"))).unwrap();
            assert_eq!(crc(&got), c, "{n}");
        }
    }

    #[test]
    fn rar_job_wrong_password_retry_with_new() {
        let t = Tmp::new("rar_retry");
        rar_copies(&t, &ENC_SET);
        t.dir("dst");
        let items = ["m1.bin", "m2.bin", "m3.bin", "m4.bin"];
        let mut first = None;
        let out = run(
            rar_spec(&t.path(ENC_SET[0]), &items, t.w("dst"), Some("wrong")),
            |h, ev| {
                if let JobEvent::Error(e) = ev {
                    first.get_or_insert(e.hresult);
                    h.answer_error(ErrorAnswer::RetryWith(crate::archive::Password::new(
                        "password",
                    )));
                }
            },
        );
        assert_eq!(
            first,
            Some(crate::archive::E_WRONG_PASSWORD),
            "{:?}",
            out.summary
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(out.summary.files_copied, 4);
        assert_eq!(out.errors.len(), 1, "the new password is used for the rest");
        assert_eq!(
            out.errors[0].detail.as_deref(),
            Some("encrypted_members_multivol.part1.rar"),
            "the archive's name, for the password prompt"
        );
    }

    /// A 7z of three files whose data is encrypted with "secret" (names are not).
    fn encrypted_7z(t: &Tmp) -> std::path::PathBuf {
        use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
        let p = t.path("enc.7z");
        let mut a = sevenz_rust2::ArchiveWriter::create(&p).unwrap();
        a.set_content_methods(vec![
            AesEncoderOptions::new("secret".into()).into(),
            Lzma2Options::default().into(),
        ]);
        a.set_encrypt_header(false);
        for n in ["a.txt", "b.txt", "c.txt"] {
            let data = format!("{n} ").repeat(500).into_bytes();
            let entry = sevenz_rust2::ArchiveEntry::new_file(n);
            a.push_archive_entry(entry, Some(std::io::Cursor::new(data)))
                .unwrap();
        }
        a.finish().unwrap();
        p
    }

    #[test]
    fn sevenz_job_wrong_password_asks_and_skip_leaves_the_rest_asked_too() {
        let t = Tmp::new("7z_wrong_skip");
        let p = encrypted_7z(&t);
        t.dir("dst");
        let mut asked = Vec::new();
        let out = run(
            rar_spec(&p, &["a.txt", "b.txt", "c.txt"], t.w("dst"), Some("wrong")),
            |h, ev| {
                if let JobEvent::Error(e) = ev {
                    asked.push(e.hresult);
                    h.answer_error(ErrorAnswer::Skip);
                }
            },
        );
        let wrong = crate::archive::E_WRONG_PASSWORD_OR_DAMAGED;
        assert_eq!(asked.first(), Some(&wrong), "{:?}", out.summary);
        assert!(
            out.summary.failed.iter().all(|f| f.1 == wrong),
            "nothing said to be damaged: {:?}",
            out.summary
        );
        assert_eq!(out.summary.files_copied, 0);
    }

    #[test]
    fn sevenz_job_wrong_password_retry_with_new() {
        let t = Tmp::new("7z_wrong_retry");
        let p = encrypted_7z(&t);
        t.dir("dst");
        let mut asked = Vec::new();
        let out = run(
            rar_spec(&p, &["a.txt", "b.txt", "c.txt"], t.w("dst"), Some("wrong")),
            |h, ev| {
                if let JobEvent::Error(e) = ev {
                    asked.push(e.hresult);
                    h.answer_error(ErrorAnswer::RetryWith(crate::archive::Password::new(
                        "secret",
                    )));
                }
            },
        );
        assert_eq!(
            asked,
            vec![crate::archive::E_WRONG_PASSWORD_OR_DAMAGED],
            "{:?}",
            out.summary
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(out.summary.files_copied, 3);
        let b = std::fs::read_to_string(t.path("dst\\b.txt")).unwrap();
        assert!(b.starts_with("b.txt b.txt"));
    }

    // ----- packing (Alt+F5) -----

    use crate::archive::pack::{Level, PackFormat, PackOptions};

    fn pack_spec(t: &Tmp, sources: &[&str], archive: &str, format: PackFormat) -> JobSpec {
        let target = t.w(archive);
        JobSpec {
            target_archive: Some(target.clone()),
            pack: Some(PackOptions {
                format,
                level: Level::Normal,
                password: None,
            }),
            ..spec(
                sources.iter().map(|s| t.w(s)).collect(),
                target,
                OverwriteMode::Ask,
            )
        }
    }

    fn listed(p: &Path, pw: Option<&str>) -> Vec<String> {
        let pw = pw.map(crate::archive::Password::new);
        let ix = crate::archive::build_index(&wpath_of(p), pw.as_ref(), &AtomicBool::new(false))
            .unwrap();
        let mut names: Vec<String> = ix
            .list(&[])
            .unwrap_or_default()
            .iter()
            .flat_map(|e| ix.subtree(&e.entry.name))
            .map(|(n, _)| String::from_utf16_lossy(&n))
            .collect();
        names.sort();
        names
    }

    fn wpath_of(p: &Path) -> WPath {
        WPath::parse(&p.to_string_lossy()).unwrap()
    }

    fn pack_tree(t: &Tmp) {
        t.file("src\\a.txt", &b"alpha ".repeat(100));
        t.file("src\\d\\b.txt", b"beta");
        t.dir("src\\d\\empty");
    }

    #[test]
    fn pack_job_writes_each_format_with_nothing_left_beside() {
        for format in PackFormat::ALL {
            let t = Tmp::new(&format!("pack_{}", format.name()));
            pack_tree(&t);
            let name = format!("out.{}", format.name());
            let out = run(
                pack_spec(&t, &["src\\a.txt", "src\\d"], &name, format),
                no_questions,
            );
            assert_eq!(
                out.summary.state,
                JobState::Done,
                "{format:?}: {:?}",
                out.summary
            );
            assert_eq!(out.summary.files_copied, 2, "{format:?}");
            let names = listed(&t.path(&name), None);
            for want in ["a.txt", "d", "d\\b.txt", "d\\empty"] {
                assert!(
                    names.iter().any(|n| n == want),
                    "{format:?}: {want} in {names:?}"
                );
            }
            let beside: Vec<_> = std::fs::read_dir(t.path(""))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|n| n.contains("rc-pack") || n.contains("rc-tmp"))
                .collect();
            assert!(beside.is_empty(), "{format:?}: {beside:?}");
        }
    }

    #[test]
    fn a_cancelled_pack_leaves_no_archive() {
        for format in [PackFormat::Zip, PackFormat::SevenZ] {
            let t = Tmp::new(&format!("pack_cancel_{}", format.name()));
            pack_tree(&t);
            let name = format!("c.{}", format.name());
            let (h, rx) = launch(pack_spec(&t, &["src"], &name, format));
            h.cancel();
            let out = drive(&h, &rx, |_, _| {});
            assert_ne!(out.summary.state, JobState::Done, "{format:?}");
            assert!(!t.path(&name).exists(), "{format:?}");
        }
    }

    #[test]
    fn a_pack_move_deletes_the_sources_only_once_the_archive_is_complete() {
        for format in [PackFormat::Zip, PackFormat::TarXz] {
            let t = Tmp::new(&format!("pack_move_{}", format.name()));
            pack_tree(&t);
            let name = format!("m.{}", format.name());
            let mut s = pack_spec(&t, &["src\\a.txt", "src\\d"], &name, format);
            s.kind = Kind::Move;
            let out = run(s, no_questions);
            assert_eq!(
                out.summary.state,
                JobState::Done,
                "{format:?}: {:?}",
                out.summary
            );
            assert!(
                !t.path("src\\a.txt").exists() && !t.path("src\\d").exists(),
                "{format:?}"
            );
            assert!(listed(&t.path(&name), None).contains(&"d\\b.txt".to_string()));
        }
    }

    #[test]
    fn a_source_gone_after_planning_is_asked_about_and_the_rest_packed() {
        let t = Tmp::new("pack_gone");
        pack_tree(&t);
        let mut s = pack_spec(&t, &["src\\a.txt", "src\\d"], "g.7z", PackFormat::SevenZ);
        s.kind = Kind::Move;
        let mut asked = 0;
        let gone = t.path("src\\d\\b.txt");
        // Removed while the job waits for the first question it has: none here, so the
        // file is removed before the job starts and planning does not see it... unless it
        // is locked: hold it open without sharing so that reading it fails.
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&gone)
            .unwrap();
        let out = run(s, |h, ev| {
            if let JobEvent::Error(_) = ev {
                asked += 1;
                h.answer_error(ErrorAnswer::Skip);
            }
        });
        drop(lock);
        assert_eq!(asked, 1, "{:?}", out.summary);
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        let names = listed(&t.path("g.7z"), None);
        assert!(names.contains(&"a.txt".to_string()) && !names.contains(&"d\\b.txt".to_string()));
        assert!(!t.path("src\\a.txt").exists(), "packed: moved");
        assert!(gone.exists(), "not packed: kept");
    }

    #[test]
    fn a_pack_into_an_existing_zip_adds_to_it() {
        let t = Tmp::new("pack_add");
        pack_tree(&t);
        let first = run(
            pack_spec(&t, &["src\\a.txt"], "z.zip", PackFormat::Zip),
            no_questions,
        );
        assert_eq!(first.summary.state, JobState::Done);
        let second = run(
            pack_spec(&t, &["src\\d"], "z.zip", PackFormat::Zip),
            no_questions,
        );
        assert_eq!(second.summary.state, JobState::Done, "{:?}", second.summary);
        let names = listed(&t.path("z.zip"), None);
        assert!(names.contains(&"a.txt".to_string()) && names.contains(&"d\\b.txt".to_string()));
    }

    fn lock_file(p: &Path) -> std::fs::File {
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(p)
            .unwrap()
    }

    #[test]
    fn a_pack_with_every_file_skipped_makes_no_archive() {
        for format in [PackFormat::Zip, PackFormat::SevenZ] {
            let t = Tmp::new(&format!("pack_none_{}", format.name()));
            t.file("src\\only.txt", b"x");
            let _lock = lock_file(&t.path("src\\only.txt"));
            let name = format!("n.{}", format.name());
            let out = run(pack_spec(&t, &["src\\only.txt"], &name, format), |h, ev| {
                if let JobEvent::Error(_) = ev {
                    h.answer_error(ErrorAnswer::Skip);
                }
            });
            assert_ne!(
                out.summary.state,
                JobState::Done,
                "{format:?}: {:?}",
                out.summary
            );
            assert!(!t.path(&name).exists(), "{format:?}: no empty archive");
        }
    }

    #[test]
    fn an_archive_is_not_replaced_by_one_with_nothing_in_it() {
        let t = Tmp::new("pack_replace_own");
        pack_tree(&t);
        // The archive inside the folder packed: packing that folder again is refused.
        let first = run(
            pack_spec(&t, &["src"], "src\\src.7z", PackFormat::SevenZ),
            no_questions,
        );
        assert_eq!(first.summary.state, JobState::Done, "{:?}", first.summary);
        let before = std::fs::read(t.path("src\\src.7z")).unwrap();
        let again = run(
            pack_spec(&t, &["src"], "src\\src.7z", PackFormat::SevenZ),
            no_questions,
        );
        assert_ne!(again.summary.state, JobState::Done, "{:?}", again.summary);
        assert_eq!(
            std::fs::read(t.path("src\\src.7z")).unwrap(),
            before,
            "the old one stays"
        );
    }

    #[test]
    fn a_new_zip_inside_the_folder_packed_takes_the_folder_without_itself() {
        let t = Tmp::new("pack_zip_inside");
        pack_tree(&t);
        let out = run(
            pack_spec(&t, &["src"], "src\\src.zip", PackFormat::Zip),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        let names = listed(&t.path("src\\src.zip"), None);
        assert!(names.contains(&"src\\a.txt".to_string()), "{names:?}");
        assert!(!names.iter().any(|n| n.ends_with("src.zip")), "{names:?}");
    }

    #[test]
    fn a_zip_pack_skips_a_locked_file_and_packs_the_rest() {
        let t = Tmp::new("pack_zip_locked");
        pack_tree(&t);
        let _lock = lock_file(&t.path("src\\d\\b.txt"));
        let mut asked = Vec::new();
        let out = run(
            pack_spec(&t, &["src\\a.txt", "src\\d"], "l.zip", PackFormat::Zip),
            |h, ev| {
                if let JobEvent::Error(e) = ev {
                    asked.push(e.path.clone());
                    h.answer_error(ErrorAnswer::Skip);
                }
            },
        );
        assert_eq!(
            asked,
            vec![t.w("src\\d\\b.txt")],
            "the file is named, not the zip"
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert!(listed(&t.path("l.zip"), None).contains(&"a.txt".to_string()));
    }

    #[test]
    fn a_read_only_archive_is_replaced_when_asked_to() {
        let t = Tmp::new("pack_ro");
        pack_tree(&t);
        let p = t.file("r.7z", b"old");
        let mut perm = std::fs::metadata(&p).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&p, perm).unwrap();
        let out = run(
            pack_spec(&t, &["src\\a.txt"], "r.7z", PackFormat::SevenZ),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert!(listed(&p, None).contains(&"a.txt".to_string()));
    }

    #[test]
    fn a_moved_file_that_changed_while_packed_is_kept() {
        let t = Tmp::new("pack_changed");
        t.file("src\\grows.txt", b"");
        t.file("src\\same.txt", b"same");
        let mut s = pack_spec(
            &t,
            &["src\\grows.txt", "src\\same.txt"],
            "c.tar",
            PackFormat::Tar,
        );
        s.kind = Kind::Move;
        let grows = t.path("src\\grows.txt");
        // Locked when the job opens it: while it asks, the file is let go and grows, and
        // Retry packs it as it was planned (empty).
        let lock = std::cell::RefCell::new(Some(lock_file(&grows)));
        let out = run(s, |h, ev| {
            if let JobEvent::Error(_) = ev {
                lock.borrow_mut().take();
                std::fs::write(&grows, b"grown").unwrap();
                h.answer_error(ErrorAnswer::Retry);
            }
        });
        assert!(grows.exists(), "changed: not deleted {:?}", out.summary);
        assert!(!t.path("src\\same.txt").exists(), "unchanged: moved");
        let changed = out
            .summary
            .failed
            .iter()
            .find(|f| f.0 == t.w("src\\grows.txt"));
        assert_eq!(changed.map(|f| f.1), Some(crate::archive::E_SOURCE_CHANGED));
    }
    #[test]
    fn a_pack_with_a_password_encrypts_zip_and_7z() {
        for format in [PackFormat::Zip, PackFormat::SevenZ] {
            let t = Tmp::new(&format!("pack_pw_{}", format.name()));
            pack_tree(&t);
            let name = format!("p.{}", format.name());
            let mut s = pack_spec(&t, &["src\\a.txt"], &name, format);
            s.pack.as_mut().unwrap().password = Some(crate::archive::Password::new("secret"));
            assert_eq!(run(s, no_questions).summary.state, JobState::Done);
            let pw = crate::archive::Password::new("secret");
            let ix = crate::archive::build_index(
                &wpath_of(&t.path(&name)),
                Some(&pw),
                &AtomicBool::new(false),
            )
            .unwrap();
            assert!(
                ix.get(&"a.txt".encode_utf16().collect::<Vec<_>>())
                    .unwrap()
                    .encrypted,
                "{format:?}"
            );
        }
    }
    // ----- nested sources -----

    #[test]
    fn move_of_a_folder_with_its_own_subfolder_moves_it_once() {
        let t = Tmp::new("mvnested");
        t.file("src\\a\\x.txt", b"x");
        t.file("src\\a\\b\\y.txt", b"y");
        t.dir("dst");
        let out = run(
            move_spec(
                vec![t.w("src\\a"), t.w("src\\a\\b")],
                t.w("dst"),
                OverwriteMode::Ask,
                "*.*",
            ),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert!(out.summary.failed.is_empty(), "{:?}", out.summary);
        assert_eq!(std::fs::read(t.path("dst\\a\\b\\y.txt")).unwrap(), b"y");
        assert_eq!(std::fs::read(t.path("dst\\a\\x.txt")).unwrap(), b"x");
        assert!(
            !t.path("dst\\b").exists(),
            "the subfolder went with its folder"
        );
        assert!(!t.path("src\\a").exists());
    }

    #[test]
    fn move_by_mask_of_a_subfolder_listed_before_its_folder_asks_nothing() {
        let t = Tmp::new("mvnested_mask");
        t.file("src\\a\\x.txt", b"x");
        t.file("src\\a\\b\\y.txt", b"y");
        t.file("src\\a\\b\\keep.bin", b"k");
        t.dir("dst");
        let out = run(
            move_spec(
                vec![t.w("src\\a\\b"), t.w("src\\A")],
                t.w("dst"),
                OverwriteMode::Ask,
                "*.txt",
            ),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert!(out.summary.failed.is_empty(), "{:?}", out.summary);
        assert_eq!(std::fs::read(t.path("dst\\A\\b\\y.txt")).unwrap(), b"y");
        assert_eq!(std::fs::read(t.path("dst\\A\\x.txt")).unwrap(), b"x");
        assert!(
            !t.path("dst\\b").exists(),
            "no second, empty copy of the subfolder"
        );
        assert!(t.path("src\\a\\b\\keep.bin").exists(), "not matched: stays");
    }

    #[test]
    fn outermost_sources_leave_out_nested_and_repeated_items() {
        let t = Tmp::new("outermost");
        t.file("real\\sub\\f.txt", b"f");
        t.file("x.txt", b"x");
        std::fs::hard_link(t.path("x.txt"), t.path("y.txt")).unwrap();
        junction(&t.path("alias"), &t.path("real"));
        let sources = vec![
            t.w("real\\sub\\f.txt"),
            t.w("REAL"),
            t.w("alias\\sub"),
            t.w("x.txt"),
            t.w("y.txt"),
            t.w("real"),
        ];
        assert_eq!(
            outermost_sources(&sources, true, &SourceFacts::default()),
            Some(vec![t.w("REAL"), t.w("x.txt"), t.w("y.txt")]),
            "inside a selected folder by path or through a junction, or selected twice"
        );
        assert_eq!(
            outermost_sources(&sources, false, &SourceFacts::default()),
            Some(vec![
                t.w("REAL"),
                t.w("alias\\sub"),
                t.w("x.txt"),
                t.w("y.txt")
            ]),
            "inside an archive only paths are compared"
        );
        assert_eq!(
            outermost_sources(&[t.w("x.txt"), t.w("y.txt")], true, &SourceFacts::default()),
            None,
            "two names of one file (hard links) both stay"
        );
        // `p` reached through `r` and `r` reached through `p`: each holds the other, and
        // leaving both out would do neither.
        t.dir("ring\\p");
        t.dir("ring\\r");
        junction(&t.path("ring\\r\\up"), &t.path("ring"));
        junction(&t.path("ring\\p\\up"), &t.path("ring"));
        let ring = [t.w("ring\\r\\up\\p"), t.w("ring\\p\\up\\r")];
        assert_eq!(
            outermost_sources(&ring, true, &SourceFacts::default()),
            None
        );
    }

    // ----- writing into zip archives -----

    fn zip_with(p: &Path, entries: &[(&str, &[u8])]) {
        let mut z = zip::ZipWriter::new(std::fs::File::create(p).unwrap());
        for (name, data) in entries {
            if name.ends_with('/') {
                z.add_directory(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
            } else {
                z.start_file(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                std::io::Write::write_all(&mut z, data).unwrap();
            }
        }
        z.finish().unwrap();
    }

    fn zip_read(p: &Path, name: &str) -> Option<Vec<u8>> {
        let mut za = zip::ZipArchive::new(std::fs::File::open(p).unwrap()).unwrap();
        let mut f = za.by_name(name).ok()?;
        let mut v = Vec::new();
        std::io::Read::read_to_end(&mut f, &mut v).unwrap();
        Some(v)
    }

    /// F5/F6 of disk items into `inner` of the zip (`""` = its root).
    fn into_zip(sources: Vec<WPath>, zip: &Path, inner: &str, kind: Kind) -> JobSpec {
        let a = wp(zip);
        let dir = if inner.is_empty() {
            a.clone()
        } else {
            WPath::parse(&format!("{}\\{inner}", a.to_string_lossy())).unwrap()
        };
        JobSpec {
            kind,
            sources,
            source_archive: None,
            password: None,
            target_archive: Some(a),
            pack: None,
            archive_edit: None,
            remote: None,
            target: Target::Into(dir),
            mask: MaskSet::parse("*.*"),
            mode: OverwriteMode::Ask,
        }
    }

    fn in_zip(zip: &Path, inner: &str) -> WPath {
        WPath::parse(&format!("{}\\{inner}", wp(zip).to_string_lossy())).unwrap()
    }

    #[test]
    fn copy_into_zip_adds_files() {
        let t = Tmp::new("zw_copy_in");
        let z = t.path("a.zip");
        zip_with(&z, &[("x.txt", b"x")]);
        t.file("src\\t\\a.txt", b"aaa");
        t.file("src\\t\\sub\\b.txt", b"bb");
        let out = run(
            into_zip(vec![t.w("src\\t")], &z, "", Kind::Copy),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(zip_read(&z, "t/a.txt").unwrap(), b"aaa");
        assert_eq!(zip_read(&z, "t/sub/b.txt").unwrap(), b"bb");
        assert_eq!(zip_read(&z, "x.txt").unwrap(), b"x");
        assert!(t.path("src\\t\\a.txt").exists(), "a copy keeps the sources");
    }

    #[test]
    fn move_into_zip_deletes_sources_after() {
        let t = Tmp::new("zw_move_in");
        let z = t.path("a.zip");
        zip_with(&z, &[("x.txt", b"x")]);
        t.file("src\\t\\a.txt", b"aaa");
        let out = run(
            into_zip(vec![t.w("src\\t")], &z, "", Kind::Move),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(zip_read(&z, "t/a.txt").unwrap(), b"aaa");
        assert!(
            !t.path("src\\t").exists(),
            "moved: the source folder is gone"
        );
    }

    #[test]
    fn move_into_zip_failure_keeps_sources() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = Tmp::new("zw_move_fail");
        let z = t.path("a.zip");
        zip_with(&z, &[("x.txt", b"x")]);
        t.file("src\\a.txt", b"aaa");
        let hold = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0x1)
            .open(&z)
            .unwrap();
        let out = run(
            into_zip(vec![t.w("src\\a.txt")], &z, "", Kind::Move),
            |h, ev| {
                if let JobEvent::Error(_) = ev {
                    h.answer_error(ErrorAnswer::Skip);
                }
            },
        );
        drop(hold);
        assert_ne!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert!(
            t.path("src\\a.txt").exists(),
            "nothing moved, nothing deleted"
        );
        assert!(zip_read(&z, "a.txt").is_none());
    }

    #[test]
    fn move_into_zip_reports_a_source_it_could_not_delete() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = Tmp::new("zw_move_undeletable");
        let z = t.path("a.zip");
        zip_with(&z, &[("x.txt", b"x")]);
        let src = t.file("src\\a.txt", b"aaa");
        // Readable, but not deletable while this handle is open.
        let hold = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1)
            .open(&src)
            .unwrap();
        let out = run(into_zip(vec![wp(&src)], &z, "", Kind::Move), no_questions);
        drop(hold);
        assert_eq!(zip_read(&z, "a.txt").unwrap(), b"aaa");
        assert_eq!(out.summary.failed, vec![(wp(&src), SHARING_VIOLATION)]);
        assert!(src.exists(), "listed as not moved, and still there");
    }

    #[test]
    fn move_into_zip_of_a_folder_with_its_own_file_stores_it_once() {
        let t = Tmp::new("zw_move_nested");
        let z = t.path("a.zip");
        zip_with(&z, &[("x.txt", b"x")]);
        t.file("src\\t\\a.txt", b"aaa");
        let out = run(
            into_zip(
                vec![t.w("src\\t"), t.w("src\\t\\a.txt")],
                &z,
                "",
                Kind::Move,
            ),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert!(out.summary.failed.is_empty(), "{:?}", out.summary);
        assert_eq!(zip_names(&z), ["t/", "t/a.txt", "x.txt"]);
        assert!(!t.path("src\\t").exists());
    }

    /// Two files named `a.txt` from different folders, copied or moved into `a.zip`.
    fn same_name_twice(t: &Tmp) -> (PathBuf, PathBuf, PathBuf) {
        let z = t.path("a.zip");
        zip_with(&z, &[("x.txt", b"x")]);
        let first = t.file("one\\a.txt", b"first");
        let second = t.file("two\\a.txt", b"second!");
        (z, first, second)
    }

    #[test]
    fn same_name_from_two_folders_into_zip_asks_like_an_existing_entry() {
        let t = Tmp::new("zw_same_name");
        let (z, first, second) = same_name_twice(&t);
        let mut seen = Vec::new();
        let out = run(
            into_zip(vec![wp(&first), wp(&second)], &z, "", Kind::Copy),
            |h, ev| {
                if let JobEvent::Conflict(c) = ev {
                    seen.push((c.source.clone(), c.dst_size));
                    h.answer_conflict(ConflictAnswer::Overwrite);
                }
            },
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(
            seen,
            vec![(wp(&second), 5)],
            "asked about the second, with the first one's size"
        );
        assert_eq!(zip_names(&z), ["a.txt", "x.txt"]);
        assert_eq!(zip_read(&z, "a.txt").unwrap(), b"second!");
    }

    #[test]
    fn same_name_from_two_folders_moved_into_zip_keeps_the_skipped_one() {
        let t = Tmp::new("zw_same_name_skip");
        let (z, first, second) = same_name_twice(&t);
        let out = run(
            into_zip(vec![wp(&first), wp(&second)], &z, "", Kind::Move),
            |h, ev| {
                if let JobEvent::Conflict(_) = ev {
                    h.answer_conflict(ConflictAnswer::Skip);
                }
            },
        );
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(out.summary.skipped, vec![wp(&second)]);
        assert_eq!(zip_read(&z, "a.txt").unwrap(), b"first");
        assert!(!first.exists(), "moved");
        assert!(second.exists(), "skipped: stays");
    }

    #[test]
    fn same_name_from_two_folders_into_zip_is_renamed_under_rename_all() {
        let t = Tmp::new("zw_same_name_rename");
        let (z, first, second) = same_name_twice(&t);
        let mut spec = into_zip(vec![wp(&first), wp(&second)], &z, "", Kind::Copy);
        spec.mode = OverwriteMode::RenameAll;
        let out = run(spec, no_questions);
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(zip_read(&z, "a.txt").unwrap(), b"first");
        assert_eq!(zip_read(&z, "a (2).txt").unwrap(), b"second!");
    }

    /// `real\box\a.zip` next to `real\box\other.txt`, and `alias`, a junction to `real`:
    /// another path to the same files, like a subst drive or an admin share. Returns the
    /// archive's path through the alias.
    fn zip_behind_alias(t: &Tmp) -> PathBuf {
        t.file("real\\box\\other.txt", b"other");
        zip_with(
            &t.path("real\\box\\a.zip"),
            &[("doc.txt", b"the only copy")],
        );
        junction(&t.path("alias"), &t.path("real"));
        t.path("alias\\box\\a.zip")
    }

    #[test]
    fn move_into_zip_refuses_the_archive_itself_through_another_path() {
        let t = Tmp::new("zw_move_self");
        let through_alias = zip_behind_alias(&t);
        let z = t.path("real\\box\\a.zip");
        let out = run(
            into_zip(vec![wp(&z)], &through_alias, "", Kind::Move),
            no_questions,
        );
        assert_eq!(out.summary.failed, vec![(wp(&z), E_SAME_FILE)]);
        assert_eq!(out.summary.files_copied, 0);
        assert_eq!(zip_names(&z), ["doc.txt"], "the archive is as it was");
    }

    #[test]
    fn copy_into_zip_refuses_the_archive_itself_through_another_path() {
        let t = Tmp::new("zw_copy_self");
        let through_alias = zip_behind_alias(&t);
        let z = t.path("real\\box\\a.zip");
        let out = run(
            into_zip(vec![wp(&z)], &through_alias, "", Kind::Copy),
            no_questions,
        );
        assert_eq!(out.summary.failed, vec![(wp(&z), E_SAME_FILE)]);
        assert_eq!(zip_names(&z), ["doc.txt"], "the archive is as it was");
    }

    #[test]
    fn move_into_zip_refuses_a_folder_holding_the_archive_through_another_path() {
        let t = Tmp::new("zw_move_self_dir");
        let through_alias = zip_behind_alias(&t);
        t.file("real\\free.txt", b"free");
        let out = run(
            into_zip(
                vec![t.w("real\\box"), t.w("real\\free.txt")],
                &through_alias,
                "",
                Kind::Move,
            ),
            no_questions,
        );
        assert_eq!(out.summary.failed, vec![(t.w("real\\box"), E_SAME_FILE)]);
        let z = t.path("real\\box\\a.zip");
        assert_eq!(
            zip_names(&z),
            ["doc.txt", "free.txt"],
            "nothing of the folder holding the archive went in; the other item did"
        );
        assert_eq!(
            std::fs::read(t.path("real\\box\\other.txt")).unwrap(),
            b"other"
        );
        assert!(!t.path("real\\free.txt").exists(), "moved in");
    }

    #[test]
    fn conflict_in_zip_asks() {
        let t = Tmp::new("zw_conflict");
        let z = t.path("a.zip");
        zip_with(&z, &[("a.txt", b"old!")]);
        t.file("src\\a.txt", b"new");
        let mut seen = None;
        let out = run(
            into_zip(vec![t.w("src\\a.txt")], &z, "", Kind::Copy),
            |h, ev| {
                if let JobEvent::Conflict(c) = ev {
                    seen = Some(c.dst_size);
                    h.answer_conflict(ConflictAnswer::Overwrite);
                }
            },
        );
        assert_eq!(seen, Some(4), "the entry's size");
        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(zip_read(&z, "a.txt").unwrap(), b"new");
    }

    #[test]
    fn encrypted_entry_is_always_asked() {
        assert_eq!(
            archive_mode(OverwriteMode::OverwriteAll, true),
            OverwriteMode::Ask
        );
        assert_eq!(
            archive_mode(OverwriteMode::OverwriteOlder, true),
            OverwriteMode::Ask
        );
        assert_eq!(
            archive_mode(OverwriteMode::SkipAll, true),
            OverwriteMode::SkipAll
        );
        assert_eq!(
            archive_mode(OverwriteMode::OverwriteAll, false),
            OverwriteMode::OverwriteAll
        );
    }

    #[test]
    fn move_out_of_zip_removes_extracted_entries() {
        let t = Tmp::new("zw_move_out");
        let z = t.path("a.zip");
        zip_with(&z, &[("a.txt", b"aaa"), ("b.txt", b"bbb")]);
        t.file("dst\\b.txt", b"mine");
        let mut spec = archive_spec(&z, &["a.txt", "b.txt"], t.w("dst"), OverwriteMode::Ask);
        spec.kind = Kind::Move;
        let out = run(spec, |h, ev| {
            if let JobEvent::Conflict(_) = ev {
                h.answer_conflict(ConflictAnswer::Skip);
            }
        });
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(std::fs::read(t.path("dst\\a.txt")).unwrap(), b"aaa");
        assert!(zip_read(&z, "a.txt").is_none(), "moved out");
        assert_eq!(
            zip_read(&z, "b.txt").unwrap(),
            b"bbb",
            "skipped: stays in the zip"
        );
        assert_eq!(std::fs::read(t.path("dst\\b.txt")).unwrap(), b"mine");
        // The entry is about to leave the archive: its copy has to be on the disk first.
        assert!(crate::archive::extract::was_flushed(&t.path("dst\\a.txt")));
    }

    #[test]
    fn copying_out_of_a_zip_does_not_flush_every_file() {
        let t = Tmp::new("zr_copy_no_flush");
        let z = t.path("a.zip");
        zip_with(&z, &[("a.txt", b"aaa")]);
        let spec = archive_spec(&z, &["a.txt"], t.w("dst"), OverwriteMode::Ask);
        let out = run(spec, no_questions);
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(std::fs::read(t.path("dst\\a.txt")).unwrap(), b"aaa");
        assert!(!crate::archive::extract::was_flushed(&t.path("dst\\a.txt")));
    }

    fn zip_names(p: &Path) -> Vec<String> {
        let za = zip::ZipArchive::new(std::fs::File::open(p).unwrap()).unwrap();
        let mut names: Vec<String> = za.file_names().map(|n| n.unwrap().to_string()).collect();
        names.sort();
        names
    }

    /// F6 of folder `A` out of a zip whose `A\sub` cannot be created in the target (a file
    /// has that name) and is skipped.
    fn move_out_with_skipped_folder(t: &Tmp, entries: &[(&str, &[u8])], mask: &str) -> Outcome {
        let z = t.path("a.zip");
        zip_with(&z, entries);
        t.file("dst\\A\\sub", b"a file named sub");
        let mut spec = archive_spec(&z, &["A"], t.w("dst"), OverwriteMode::Ask);
        spec.kind = Kind::Move;
        spec.mask = MaskSet::parse(mask);
        let out = run(spec, |h, ev| {
            if let JobEvent::Error(_) = ev {
                h.answer_error(ErrorAnswer::Skip);
            }
        });
        assert_eq!(out.errors.len(), 1, "one question, for A\\sub: {out:?}");
        assert_eq!(
            std::fs::read(t.path("dst\\A\\sub")).unwrap(),
            b"a file named sub"
        );
        out
    }

    #[test]
    fn move_out_of_zip_keeps_files_of_a_skipped_folder() {
        let t = Tmp::new("zw_move_out_skipdir");
        let entries: [(&str, &[u8]); 3] = [
            ("A/top.txt", b"top"),
            ("A/sub/keep.txt", b"precious"),
            ("A/sub/deep/more.txt", b"more"),
        ];
        move_out_with_skipped_folder(&t, &entries, "*.*");
        assert_eq!(std::fs::read(t.path("dst\\A\\top.txt")).unwrap(), b"top");
        assert_eq!(
            zip_names(&t.path("a.zip")),
            ["A/sub/deep/more.txt", "A/sub/keep.txt"],
            "extracted files leave the zip; the skipped folder's files stay"
        );
        assert_eq!(
            zip_read(&t.path("a.zip"), "A/sub/keep.txt").unwrap(),
            b"precious"
        );
    }

    #[test]
    fn move_out_of_zip_by_mask_keeps_files_of_a_skipped_folder() {
        let t = Tmp::new("zw_move_out_skipdir_mask");
        let entries: [(&str, &[u8]); 3] = [
            ("A/top.txt", b"top"),
            ("A/other.bin", b"bin"),
            ("A/sub/keep.txt", b"precious"),
        ];
        move_out_with_skipped_folder(&t, &entries, "*.txt");
        assert_eq!(std::fs::read(t.path("dst\\A\\top.txt")).unwrap(), b"top");
        assert_eq!(
            zip_names(&t.path("a.zip")),
            ["A/other.bin", "A/sub/keep.txt"],
            "only the extracted file leaves the zip"
        );
    }

    #[test]
    fn move_out_of_zip_of_a_folder_keeps_a_file_of_the_same_name() {
        // The panel shows the folder `x` (holding `y`) and the file `x` as `x (2)`: moving
        // the folder must not take the file with it.
        let t = Tmp::new("zw_move_out_clash");
        let z = t.path("a.zip");
        zip_with(&z, &[("x", b"file x"), ("x/y", b"y"), ("other.txt", b"o")]);
        let mut spec = archive_spec(&z, &["x"], t.w("dst"), OverwriteMode::Ask);
        spec.kind = Kind::Move;
        let out = run(spec, no_questions);
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(std::fs::read(t.path("dst\\x\\y")).unwrap(), b"y");
        assert_eq!(
            zip_names(&z),
            ["other.txt", "x"],
            "the folder left the zip, the file of the same name stayed"
        );
        assert_eq!(zip_read(&z, "x").unwrap(), b"file x");
    }

    #[test]
    fn move_out_of_zip_keeps_an_empty_folder_that_was_skipped() {
        let t = Tmp::new("zw_move_out_skipdir_empty");
        let entries: [(&str, &[u8]); 3] = [("A/", b""), ("A/top.txt", b"top"), ("A/sub/", b"")];
        move_out_with_skipped_folder(&t, &entries, "*.*");
        assert_eq!(std::fs::read(t.path("dst\\A\\top.txt")).unwrap(), b"top");
        assert_eq!(
            zip_names(&t.path("a.zip")),
            ["A/", "A/sub/"],
            "the folder that was not created stays, and so does its parent"
        );
    }

    #[test]
    fn move_out_keeps_entries_changed_during_extraction() {
        use crate::archive::{change::Change, zip_write::rewrite};
        let t = Tmp::new("zw_move_changed");
        let z = t.path("a.zip");
        zip_with(&z, &[("a.txt", b"aaa"), ("b.txt", b"bbb")]);
        t.file("dst\\b.txt", b"mine");
        t.file("newer", b"NEWER");
        let mut spec = archive_spec(&z, &["a.txt", "b.txt"], t.w("dst"), OverwriteMode::Ask);
        spec.kind = Kind::Move;
        let out = run(spec, |h, ev| {
            if let JobEvent::Conflict(_) = ev {
                // Someone saves a.txt into the zip while the move waits (an F4 save-back
                // that got the archive right after the extraction let go of it).
                let change = Change::AddFile {
                    inner: "a.txt".into(),
                    source: t.w("newer"),
                    mtime: 0,
                    attrs: 0,
                };
                rewrite(
                    &wp(&z),
                    &[change],
                    &Control::default(),
                    &Counters::default(),
                )
                .unwrap();
                h.answer_conflict(ConflictAnswer::Skip);
            }
        });
        assert_ne!(out.summary.state, JobState::Running);
        assert_eq!(
            zip_read(&z, "a.txt").unwrap(),
            b"NEWER",
            "the write that came in meanwhile is not deleted"
        );
        assert_eq!(zip_read(&z, "b.txt").unwrap(), b"bbb");
    }

    #[test]
    fn move_out_keeps_link_entries() {
        let t = Tmp::new("zw_move_link");
        let z = t.path("a.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&z).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            w.add_directory("d/", o).unwrap();
            w.start_file("d/x.txt", o).unwrap();
            std::io::Write::write_all(&mut w, b"xx").unwrap();
            w.add_symlink("d/l", "x.txt", o).unwrap();
            w.add_symlink("top", "d/x.txt", o).unwrap();
            w.finish().unwrap();
        }
        for item in ["d", "top"] {
            let mut spec = archive_spec(&z, &[item], t.w("dst"), OverwriteMode::Ask);
            spec.kind = Kind::Move;
            let out = run(spec, no_questions);
            assert_ne!(out.summary.state, JobState::Running);
        }
        assert_eq!(std::fs::read(t.path("dst\\d\\x.txt")).unwrap(), b"xx");
        assert!(zip_read(&z, "d/x.txt").is_none(), "extracted: moved out");
        let za = zip::ZipArchive::new(std::fs::File::open(&z).unwrap()).unwrap();
        let names: Vec<String> = za.file_names().map(|n| n.unwrap().to_string()).collect();
        assert!(
            names.iter().any(|n| n == "d/l"),
            "link not extracted: stays {names:?}"
        );
        assert!(
            names.iter().any(|n| n == "top"),
            "link not extracted: stays {names:?}"
        );
    }

    #[test]
    fn copy_and_move_within_zip() {
        let t = Tmp::new("zw_within");
        let z = t.path("a.zip");
        zip_with(&z, &[("d/", b""), ("d/x.txt", b"xx"), ("m.txt", b"mm")]);
        let mut copy = into_zip(vec![in_zip(&z, "d\\x.txt")], &z, "e", Kind::Copy);
        copy.source_archive = Some(wp(&z));
        let out = run(copy, no_questions);
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(zip_read(&z, "e/x.txt").unwrap(), b"xx");
        assert_eq!(zip_read(&z, "d/x.txt").unwrap(), b"xx");
        let mut mv = into_zip(vec![in_zip(&z, "m.txt")], &z, "d", Kind::Move);
        mv.source_archive = Some(wp(&z));
        let out = run(mv, no_questions);
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(zip_read(&z, "d/m.txt").unwrap(), b"mm");
        assert!(zip_read(&z, "m.txt").is_none());
    }

    #[test]
    fn same_name_from_two_folders_moved_within_zip_overwrites_like_on_disk() {
        let t = Tmp::new("zw_within_same_name");
        let z = t.path("a.zip");
        zip_with(
            &z,
            &[
                ("one/a.txt", b"first"),
                ("two/a.txt", b"second!"),
                ("e/", b""),
            ],
        );
        let mut mv = into_zip(
            vec![in_zip(&z, "one\\a.txt"), in_zip(&z, "two\\a.txt")],
            &z,
            "e",
            Kind::Move,
        );
        mv.source_archive = Some(wp(&z));
        mv.mode = OverwriteMode::OverwriteAll;
        let out = run(mv, no_questions);
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(zip_names(&z), ["e/", "e/a.txt"]);
        assert_eq!(zip_read(&z, "e/a.txt").unwrap(), b"second!");
    }

    #[test]
    fn archive_edit_delete_and_new_folder() {
        use crate::archive::change::Change;
        let t = Tmp::new("zw_edit");
        let z = t.path("a.zip");
        zip_with(&z, &[("a.txt", b"a"), ("b.txt", b"b")]);
        let spec = JobSpec {
            kind: Kind::Copy,
            sources: Vec::new(),
            source_archive: None,
            password: None,
            target_archive: None,
            remote: None,
            pack: None,
            archive_edit: Some(ArchiveEdit {
                archive: wp(&z),
                changes: vec![
                    Change::Delete {
                        inner: "a.txt".into(),
                    },
                    Change::AddDir {
                        inner: "New".into(),
                    },
                ],
            }),
            target: Target::Into(wp(&z)),
            mask: MaskSet::parse("*.*"),
            mode: OverwriteMode::Ask,
        };
        let out = run(spec, no_questions);
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert!(zip_read(&z, "a.txt").is_none());
        assert_eq!(zip_read(&z, "b.txt").unwrap(), b"b");
        let za = zip::ZipArchive::new(std::fs::File::open(&z).unwrap()).unwrap();
        assert!(za.file_names().any(|n| n.is_ok_and(|n| n == "New/")));
    }

    #[test]
    fn write_waits_for_running_read() {
        use crate::archive::change::Change;
        let t = Tmp::new("zw_wait");
        let z = t.path("a.zip");
        zip_with(&z, &[("a.txt", &[5u8; 1 << 20]), ("b.txt", b"b")]);
        t.dir("dst");
        let (reader, rrx) = launch(archive_spec(&z, &["a.txt"], t.w("dst"), OverwriteMode::Ask));
        reader.pause();
        // Running: it holds the archive's read gate (taken before planning).
        wait_until("the reader runs", || {
            matches!(
                reader.progress().state,
                JobState::Running | JobState::Paused
            )
        });
        let edit = JobSpec {
            kind: Kind::Copy,
            sources: Vec::new(),
            source_archive: None,
            password: None,
            target_archive: None,
            remote: None,
            pack: None,
            archive_edit: Some(ArchiveEdit {
                archive: wp(&z),
                changes: vec![Change::Delete {
                    inner: "b.txt".into(),
                }],
            }),
            target: Target::Into(wp(&z)),
            mask: MaskSet::parse("*.*"),
            mode: OverwriteMode::Ask,
        };
        let (writer, wrx) = launch(edit);
        std::thread::sleep(Duration::from_millis(400));
        assert!(
            zip_read(&z, "b.txt").is_some(),
            "the write waits for the read"
        );
        reader.resume();
        let r = drive(&reader, &rrx, no_questions);
        let w = drive(&writer, &wrx, no_questions);
        assert_eq!(r.summary.state, JobState::Done, "{:?}", r.summary);
        assert_eq!(w.summary.state, JobState::Done, "{:?}", w.summary);
        assert!(zip_read(&z, "b.txt").is_none());
    }

    #[test]
    fn rar_solid_set_uses_one_pass() {
        let t = Tmp::new("rar_onepass");
        let set = [
            "solid_multivol.part01.rar",
            "solid_multivol.part02.rar",
            "solid_multivol.part03.rar",
            "solid_multivol.part04.rar",
            "solid_multivol.part05.rar",
            "solid_multivol.part06.rar",
        ];
        rar_copies(&t, &set);
        t.dir("dst");
        let (h, rx) = launch(rar_spec(
            &t.path(set[0]),
            &["tiny.txt", "bigtext_64k.bin"],
            t.w("dst"),
            None,
        ));
        let out = drive(&h, &rx, no_questions);
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(
            crc(&std::fs::read(t.path("dst\\bigtext_64k.bin")).unwrap()),
            0xddc9_5682
        );
        assert_eq!(h.shared.archive_passes.load(Ordering::SeqCst), 1);
        assert_eq!(
            h.shared.archive_singles.load(Ordering::SeqCst),
            0,
            "no file decoded again from the start"
        );
    }

    #[test]
    fn handle_knows_the_archive_of_its_password() {
        let t = Tmp::new("rar_handle");
        rar_copies(&t, &["stored.rar"]);
        t.dir("dst");
        let spec = rar_spec(&t.path("stored.rar"), &["x"], t.w("dst"), None);
        let (h, rx) = launch(spec);
        assert_eq!(h.password_archive(), Some(&wp(&t.path("stored.rar"))));
        let _ = drive(&h, &rx, |_, _| {});
    }

    #[test]
    fn rar_job_names_encrypted_needs_password() {
        let t = Tmp::new("rar_hdr");
        rar_copies(&t, &["header_encrypted.rar"]);
        t.dir("dst");
        let out = run(
            rar_spec(&t.path("header_encrypted.rar"), &["x"], t.w("dst"), None),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Failed);
        assert_eq!(out.summary.failed[0].1, crate::archive::E_PASSWORD_REQUIRED);
    }

    #[test]
    fn rar_volume_missing_has_detail() {
        let t = Tmp::new("rar_missing");
        rar_copies(
            &t,
            &["solid_multivol.part01.rar", "solid_multivol.part02.rar"],
        );
        t.dir("dst");
        let out = run(
            rar_spec(
                &t.path("solid_multivol.part01.rar"),
                &["tiny.txt", "bigtext_64k.bin"],
                t.w("dst"),
                None,
            ),
            |h, ev| {
                if let JobEvent::Error(_) = ev {
                    h.answer_error(ErrorAnswer::Skip);
                }
            },
        );
        assert_eq!(out.errors.len(), 1, "{:?}", out.errors);
        assert_eq!(out.errors[0].hresult, crate::archive::E_VOLUME_MISSING);
        assert_eq!(
            out.errors[0].detail.as_deref(),
            Some("solid_multivol.part03.rar")
        );
        assert_eq!(
            std::fs::read(t.path("dst\\tiny.txt")).unwrap(),
            b"AAAAAAAA\n"
        );
    }

    #[test]
    fn memory_errors_name_the_dictionary() {
        let mut ix = crate::archive::index::from_raw(crate::archive::Format::Rar, Vec::new());
        ix.max_dictionary = 8 << 30;
        let a = (wp(Path::new(r"C:\x\big.rar")), Arc::new(ix));
        assert_eq!(
            error_detail(Some(&a), crate::archive::E_MEMORY_LIMIT).as_deref(),
            Some("8 GB")
        );
        assert_eq!(
            error_detail(Some(&a), crate::archive::E_WRONG_PASSWORD).as_deref(),
            Some("big.rar")
        );
        assert_eq!(error_detail(None, crate::archive::E_MEMORY_LIMIT), None);
    }

    #[test]
    fn large_dictionary_uses_one_lane() {
        let mut ix = crate::archive::index::from_raw(crate::archive::Format::Rar, Vec::new());
        ix.max_dictionary = 512 << 20;
        assert!(rar_needs_one_lane(&ix));
        ix.max_dictionary = 128 << 20;
        assert!(!rar_needs_one_lane(&ix));
        let mut zip = crate::archive::index::from_raw(crate::archive::Format::Zip, Vec::new());
        zip.max_dictionary = 512 << 20;
        assert!(!rar_needs_one_lane(&zip));
    }

    #[test]
    fn archive_conflict_uses_same_flow() {
        let t = Tmp::new("arc_conf");
        let z = test_zip(&t);
        t.file("dst\\d.txt", b"mine");
        let out = run(
            archive_spec(&z, &["d.txt"], t.w("dst"), OverwriteMode::Ask),
            |h, ev| {
                if let JobEvent::Conflict(_) = ev {
                    h.answer_conflict(ConflictAnswer::SkipAll);
                }
            },
        );
        assert_eq!(out.conflicts.len(), 1);
        assert_eq!(std::fs::read(t.path("dst\\d.txt")).unwrap(), b"mine");
    }

    #[test]
    fn archive_overwrite_via_sc_tmp() {
        let t = Tmp::new("arc_over");
        let z = test_zip(&t);
        t.file("dst\\d.txt", b"mine");
        let out = run(
            archive_spec(&z, &["d.txt"], t.w("dst"), OverwriteMode::OverwriteAll),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Done);
        assert_eq!(std::fs::read(t.path("dst\\d.txt")).unwrap(), b"dd");
        assert_no_tmp(&t.path("dst"));
    }

    #[test]
    fn archive_cancel_no_partial() {
        let t = Tmp::new("arc_cancel");
        let z = test_zip(&t);
        t.dir("dst");
        let (h, rx) = launch(archive_spec(
            &z,
            &["a", "d.txt"],
            t.w("dst"),
            OverwriteMode::Ask,
        ));
        h.pause();
        h.cancel();
        let out = drive(&h, &rx, no_questions);
        assert_eq!(out.summary.state, JobState::Cancelled);
        assert!(!t.path("dst\\d.txt").exists());
        assert!(!t.path("dst\\a\\b\\c.txt").exists());
        assert_no_tmp(&t.path("dst"));
    }

    #[test]
    fn solid_7z_single_lane_in_order() {
        let t = Tmp::new("arc_7z");
        let p = t.path("arc.7z");
        crate::archive::index::tests::make_7z(&p);
        t.dir("dst");
        let (h, rx) = launch(archive_spec(
            &p,
            &["a", "d.txt"],
            t.w("dst"),
            OverwriteMode::Ask,
        ));
        let out = drive(&h, &rx, no_questions);
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert_eq!(
            std::fs::read(t.path("dst\\a\\b\\c.txt")).unwrap(),
            b"hello c"
        );
        assert_eq!(std::fs::read(t.path("dst\\d.txt")).unwrap(), b"dd");
        assert_eq!(
            h.shared.archive_passes.load(Ordering::SeqCst),
            1,
            "one decoder pass"
        );
        assert_eq!(h.shared.archive_singles.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn damaged_solid_7z_is_not_decoded_again_for_each_file_after_the_damage() {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter, SourceReader};
        let t = Tmp::new("arc_7z_damaged");
        let p = t.path("solid.7z");
        let names: Vec<String> = (0..12).map(|i| format!("f{i:02}.txt")).collect();
        let data: Vec<Vec<u8>> = (0..12u32)
            .map(|i| {
                (0..6000u32)
                    .flat_map(|k| format!("{i}:{} ", k * 7919 % 10007).into_bytes())
                    .collect()
            })
            .collect();
        {
            let mut wr = ArchiveWriter::create(&p).unwrap();
            let entries = names.iter().map(|n| ArchiveEntry::new_file(n)).collect();
            let readers = data
                .iter()
                .map(|d| SourceReader::new(std::io::Cursor::new(d.clone())))
                .collect();
            wr.push_archive_entries(entries, readers).unwrap();
            wr.finish().unwrap();
        }
        // Damage the packed data (after the 32-byte signature header) a third of the way in.
        let mut bytes = std::fs::read(&p).unwrap();
        let at = 32 + (bytes.len() - 32) / 3;
        for b in &mut bytes[at..at + 16] {
            *b ^= 0x5A;
        }
        std::fs::write(&p, &bytes).unwrap();
        t.dir("dst");
        let items: Vec<&str> = names.iter().map(String::as_str).collect();
        let (h, rx) = launch(archive_spec(&p, &items, t.w("dst"), OverwriteMode::Ask));
        let out = drive(&h, &rx, |h, ev| {
            if let JobEvent::Error(_) = ev {
                h.answer_error(ErrorAnswer::SkipAll);
            }
        });
        assert_eq!(
            h.shared.archive_singles.load(Ordering::SeqCst),
            0,
            "no file decoded again from the start on its own"
        );
        assert!(h.shared.archive_passes.load(Ordering::SeqCst) <= 2);
        // What came out is right; everything else is reported.
        for (n, d) in names.iter().zip(&data) {
            if let Ok(got) = std::fs::read(t.path(&format!("dst\\{n}"))) {
                assert!(&got == d, "{n} came out wrong");
            }
        }
        let reported = out.summary.failed.len() + out.summary.skipped.len();
        assert_eq!(
            out.summary.files_copied as usize + reported,
            names.len(),
            "{:?}",
            out.summary
        );
        assert!(out.summary.files_copied < 12, "the damage was seen");
        assert!(out.errors.len() <= 1, "{:?}", out.errors);
    }

    #[test]
    fn archive_free_space_refused() {
        let t = Tmp::new("arc_space");
        let z = test_zip(&t);
        t.dir("dst__nospace__");
        let out = run(
            archive_spec(
                &z,
                &["a", "d.txt"],
                t.w("dst__nospace__"),
                OverwriteMode::Ask,
            ),
            no_questions,
        );
        assert_eq!(out.summary.state, JobState::Failed);
        assert!(out.summary.failed.iter().any(|(_, hr)| *hr == E_DISK_FULL));
        assert!(
            std::fs::read_dir(t.path("dst__nospace__"))
                .unwrap()
                .next()
                .is_none()
        );
    }

    #[test]
    fn windows_copy_never_offered_for_archive() {
        let t = Tmp::new("arc_nowin");
        let z = test_zip(&t);
        let dst = t.dir("dst");
        let Some(_deny) = DenyCreate::new(&dst) else {
            eprintln!("skipped: icacls could not set a deny entry here");
            return;
        };
        let out = run(
            archive_spec(&z, &["d.txt"], t.w("dst"), OverwriteMode::Ask),
            |h, ev| {
                if let JobEvent::Error(_) = ev {
                    h.answer_error(ErrorAnswer::Cancel);
                }
            },
        );
        assert!(!out.errors.is_empty());
        assert!(
            out.errors.iter().all(|e| !e.windows_copy_allowed),
            "{:?}",
            out.errors
        );
    }

    #[test]
    fn archive_symlink_reported_not_copied() {
        let t = Tmp::new("arc_link");
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_ustar();
        h.set_size(1);
        h.set_cksum();
        b.append_data(&mut h, "f.txt", &b"x"[..]).unwrap();
        let mut h = tar::Header::new_ustar();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        h.set_link_name("f.txt").unwrap();
        h.set_cksum();
        b.append_data(&mut h, "sym", &[][..]).unwrap();
        let p = t.path("l.tar");
        std::fs::write(&p, b.into_inner().unwrap()).unwrap();
        t.dir("dst");
        let out = run(
            archive_spec(&p, &["f.txt", "sym"], t.w("dst"), OverwriteMode::Ask),
            no_questions,
        );
        assert_eq!(out.summary.files_copied, 1);
        assert_eq!(out.summary.links_not_copied.len(), 1, "{:?}", out.summary);
        assert!(!t.path("dst\\sym").exists());
    }

    // ----- writing into 7z and tar archives -----

    const WRITABLE: [&str; 3] = ["a.7z", "a.tar", "a.tar.gz"];

    /// An archive of the format its name says, packed by Alt+F5's code. A name ending in
    /// `\` is a folder.
    fn archive_with(t: &Tmp, name: &str, entries: &[(&str, &str)], key: Option<&str>) -> PathBuf {
        use crate::archive::pack::*;
        let items: Vec<PackItem> = entries
            .iter()
            .enumerate()
            .map(|(i, (n, data))| PackItem {
                source: (!n.ends_with('\\'))
                    .then(|| wp(&t.file(&format!("made\\{i}"), data.as_bytes()))),
                inner: n.trim_end_matches('\\').to_string(),
                size: data.len() as u64,
                mtime: 132_000_000_000_000_000,
                attrs: 0x20,
            })
            .collect();
        let p = t.path(name);
        let options = PackOptions {
            format: format_of_name(name).unwrap(),
            level: Level::Fast,
            password: key.map(crate::archive::Password::new),
        };
        write_stream(
            &wp(&p),
            &items,
            &options,
            &Control::default(),
            &Counters::default(),
        )
        .unwrap();
        std::fs::remove_dir_all(t.path("made")).unwrap();
        p
    }

    /// Everything the panel shows in the archive: `path = data`, or `path\` for a folder.
    fn held(p: &Path, key: Option<&str>) -> Vec<String> {
        let key = key.map(crate::archive::Password::new);
        let no = AtomicBool::new(false);
        let ix = crate::archive::index::build_index(&wp(p), key.as_ref(), &no).unwrap();
        let mut out = Vec::new();
        let mut folders = vec![String::new()];
        while let Some(f) = folders.pop() {
            for e in ix.list(&wide(&f)).unwrap_or_default().iter() {
                let name = String::from_utf16_lossy(&e.entry.name);
                let inner = format!("{f}{}{name}", if f.is_empty() { "" } else { "\\" });
                if e.entry.is_dir() {
                    out.push(format!("{inner}\\"));
                    folders.push(inner);
                    continue;
                }
                let dst = p.with_file_name("held.tmp");
                crate::archive::extract::extract_entry_with(
                    &wp(p),
                    &ix,
                    &wide(&inner),
                    &wp(&dst),
                    &Control::default(),
                    &Counters::default(),
                    &Default::default(),
                    key.as_ref(),
                )
                .unwrap();
                let data = std::fs::read(&dst).unwrap();
                std::fs::remove_file(&dst).unwrap();
                out.push(format!("{inner} = {}", String::from_utf8_lossy(&data)));
            }
        }
        out.sort();
        out
    }

    fn within(mut spec: JobSpec) -> JobSpec {
        spec.source_archive = spec.target_archive.clone();
        spec
    }

    fn edit(p: &Path, changes: Vec<crate::archive::change::Change>) -> JobSpec {
        let mut spec = into_zip(Vec::new(), p, "", Kind::Copy);
        spec.target_archive = None;
        spec.archive_edit = Some(ArchiveEdit {
            archive: wp(p),
            changes,
        });
        spec
    }

    fn done(out: &Outcome) {
        assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
        assert!(out.summary.failed.is_empty(), "{:?}", out.summary);
    }

    #[test]
    fn copy_into_7z_and_tar_asks_about_what_is_there() {
        for name in WRITABLE {
            for (answer, expected) in [
                (
                    ConflictAnswer::Overwrite,
                    ["d\\", "d\\x.txt = new", "d\\y.txt = y", "t.txt = t"].as_slice(),
                ),
                (
                    ConflictAnswer::Skip,
                    &["d\\", "d\\x.txt = old", "d\\y.txt = y", "t.txt = t"],
                ),
                (
                    ConflictAnswer::Rename,
                    &[
                        "d\\",
                        "d\\x (2).txt = new",
                        "d\\x.txt = old",
                        "d\\y.txt = y",
                        "t.txt = t",
                    ],
                ),
            ] {
                let t = Tmp::new("aw_in");
                let p = archive_with(&t, name, &[("d\\x.txt", "old"), ("t.txt", "t")], None);
                t.file("src\\d\\x.txt", b"new");
                t.file("src\\d\\y.txt", b"y");
                let spec = into_zip(vec![t.w("src\\d")], &p, "", Kind::Copy);
                let out = run(spec, |h, ev| {
                    assert!(matches!(ev, JobEvent::Conflict(_)), "{ev:?}");
                    h.answer_conflict(answer);
                });
                done(&out);
                assert_eq!(out.conflicts.len(), 1);
                assert_eq!(held(&p, None), expected, "{name} {answer:?}");
                assert_eq!(all_names(&t.path("")).len(), 5, "no file left behind");
            }
        }
    }

    #[test]
    fn move_into_7z_and_tar_deletes_the_sources_only_when_written() {
        for name in WRITABLE {
            let t = Tmp::new("aw_move_in");
            let p = archive_with(&t, name, &[("x", "x")], None);
            let src = t.file("src\\a.txt", b"aaa");
            crate::archive::extract::tests_set_attributes(&p, 1);
            let spec = into_zip(vec![wp(&src)], &p, "", Kind::Move);
            let out = run(spec.clone(), |h, ev| {
                if let JobEvent::Error(e) = ev {
                    assert_eq!(e.hresult, crate::archive::E_FILE_READ_ONLY);
                    h.answer_error(ErrorAnswer::Skip);
                }
            });
            assert_eq!(out.summary.state, JobState::Failed);
            assert!(src.exists(), "{name}: nothing written, nothing deleted");
            crate::archive::extract::tests_set_attributes(&p, 0x80);
            done(&run(spec, no_questions));
            assert!(!src.exists());
            assert_eq!(held(&p, None), ["a.txt = aaa", "x = x"]);
        }
    }

    #[test]
    fn copy_and_move_within_7z_and_tar() {
        for name in WRITABLE {
            let t = Tmp::new("aw_within");
            let entries = [("d\\", ""), ("d\\x", "x"), ("e\\", ""), ("m", "m")];
            let p = archive_with(&t, name, &entries, None);
            let of = |inner| vec![in_zip(&p, inner)];
            done(&run(
                within(into_zip(of("d"), &p, "e", Kind::Copy)),
                no_questions,
            ));
            done(&run(
                within(into_zip(of("m"), &p, "d", Kind::Move)),
                no_questions,
            ));
            done(&run(
                within(into_zip(of("d"), &p, "e\\d", Kind::Move)),
                no_questions,
            ));
            assert_eq!(
                held(&p, None),
                [
                    "e\\",
                    "e\\d\\",
                    "e\\d\\d\\",
                    "e\\d\\d\\m = m",
                    "e\\d\\d\\x = x",
                    "e\\d\\x = x"
                ],
                "{name}"
            );
        }
    }

    #[test]
    fn move_out_of_7z_and_tar_removes_what_came_out() {
        for name in WRITABLE {
            let t = Tmp::new("aw_out");
            let entries = [
                ("d\\", ""),
                ("d\\x", "x"),
                ("d\\y", "y"),
                ("a", "a"),
                ("b", "b"),
            ];
            let p = archive_with(&t, name, &entries, None);
            t.dir("dst");
            t.file("dst\\a", b"kept");
            let mut spec = archive_spec(&p, &["d", "a"], t.w("dst"), OverwriteMode::SkipAll);
            spec.kind = Kind::Move;
            let out = run(spec, no_questions);
            assert_eq!(out.summary.state, JobState::Done, "{:?}", out.summary);
            assert!(out.summary.kept_in_archive.is_empty());
            assert_eq!(held(&p, None), ["a = a", "b = b"], "{name}");
            assert_eq!(std::fs::read(t.path("dst\\d\\y")).unwrap(), b"y");
            assert_eq!(std::fs::read(t.path("dst\\a")).unwrap(), b"kept");
        }
    }

    /// A tar with a folder `d` holding a file, and an entry of `kind`.
    fn tar_with(p: &Path, kind: tar::EntryType) {
        let mut b = tar::Builder::new(std::fs::File::create(p).unwrap());
        let mut h = tar::Header::new_ustar();
        h.set_size(1);
        b.append_data(&mut h, "d/x", &b"x"[..]).unwrap();
        let mut h = tar::Header::new_ustar();
        h.set_entry_type(kind);
        h.set_size(0);
        if kind == tar::EntryType::Symlink {
            h.set_link_name("x").unwrap();
        }
        b.append_data(&mut h, "d/other", &[][..]).unwrap();
        b.finish().unwrap();
    }

    fn tar_names(p: &Path) -> Vec<String> {
        let mut a = tar::Archive::new(std::fs::File::open(p).unwrap());
        a.entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn move_out_keeps_a_fifo_and_says_so() {
        let t = Tmp::new("aw_fifo");
        let p = t.path("a.tar");
        tar_with(&p, tar::EntryType::Fifo);
        t.dir("dst");
        let mut spec = archive_spec(&p, &["d"], t.w("dst"), OverwriteMode::Ask);
        spec.kind = Kind::Move;
        let out = run(spec, no_questions);
        done(&out);
        assert_eq!(out.summary.kept_in_archive, [in_zip(&p, "d\\other")]);
        assert_eq!(tar_names(&p), ["d/other"]);
        assert!(t.path("dst\\d\\x").exists());
    }

    #[test]
    fn move_out_leaves_a_pax_sparse_file() {
        // The app cannot put its holes back: it says so, and the entry stays.
        for name in ["a.tar", "a.tar.gz"] {
            let t = Tmp::new("aw_sparse");
            let p = t.path(name);
            let mut b = tar::Builder::new(Vec::new());
            let mut h = tar::Header::new_ustar();
            h.set_size(1);
            b.append_data(&mut h, "d/x", &b"x"[..]).unwrap();
            let records = [
                ("GNU.sparse.major", &b"1"[..]),
                ("GNU.sparse.minor", b"0"),
                ("GNU.sparse.name", b"d/big"),
                ("GNU.sparse.realsize", b"4100"),
            ];
            b.append_pax_extensions(records).unwrap();
            let mut data = b"1\n4096\n4\n".to_vec();
            data.resize(512, 0);
            data.extend(b"DATA");
            let mut h = tar::Header::new_ustar();
            h.set_size(516);
            b.append_data(&mut h, "d/GNUSparseFile.0/big", &data[..])
                .unwrap();
            let tar = b.into_inner().unwrap();
            if name == "a.tar" {
                std::fs::write(&p, &tar).unwrap();
            } else {
                let f = std::fs::File::create(&p).unwrap();
                let mut z = flate2::write::GzEncoder::new(f, flate2::Compression::fast());
                std::io::Write::write_all(&mut z, &tar).unwrap();
                z.finish().unwrap();
            }
            t.dir("dst");
            let mut spec = archive_spec(&p, &["d"], t.w("dst"), OverwriteMode::Ask);
            spec.kind = Kind::Move;
            let out = run(spec, |h, ev| match ev {
                JobEvent::Error { .. } => h.answer_error(ErrorAnswer::Skip),
                ev => panic!("unexpected question: {ev:?}"),
            });
            assert!(t.path("dst\\d\\x").exists(), "{name}");
            assert!(!t.path("dst\\d\\big").exists(), "{name}");
            let ix = crate::archive::index::build_index(&wp(&p), None, &AtomicBool::new(false));
            let ix = ix.unwrap();
            assert!(
                ix.get(&wide("d\\big")).is_some(),
                "{name}: {:?}",
                out.summary
            );
            assert!(ix.get(&wide("d\\x")).is_none(), "{name}");
        }
    }

    #[test]
    fn move_out_leaves_a_symbolic_link() {
        let t = Tmp::new("aw_link");
        let p = t.path("a.tar");
        tar_with(&p, tar::EntryType::Symlink);
        t.dir("dst");
        let mut spec = archive_spec(&p, &["d"], t.w("dst"), OverwriteMode::Ask);
        spec.kind = Kind::Move;
        let out = run(spec, no_questions);
        assert_eq!(out.summary.links_not_copied, [in_zip(&p, "d\\other")]);
        assert_eq!(tar_names(&p), ["d/other"]);
    }

    #[test]
    fn two_queued_edits_both_apply() {
        use crate::archive::change::Change;
        for name in WRITABLE {
            let t = Tmp::new("aw_queued");
            let p = archive_with(&t, name, &[("a", "a"), ("b", "b")], None);
            let src = t.file("src\\c", b"c");
            // Both wait for this one, then run in some order.
            let no = AtomicBool::new(false);
            let hold = crate::archive::gate::write(&wp(&p), &no).unwrap();
            let delete = vec![Change::Delete { inner: "a".into() }];
            let (h1, rx1) = launch(edit(&p, delete));
            let (h2, rx2) = launch(into_zip(vec![wp(&src)], &p, "", Kind::Copy));
            std::thread::sleep(Duration::from_millis(50));
            drop(hold);
            done(&drive(&h1, &rx1, no_questions));
            done(&drive(&h2, &rx2, no_questions));
            assert_eq!(held(&p, None), ["b = b", "c = c"], "{name}");
        }
    }

    /// A 7z whose file is encrypted and whose names are not.
    fn visible_7z(t: &Tmp) -> PathBuf {
        let p = t.path("v.7z");
        let mut w = sevenz_rust2::ArchiveWriter::create(&p).unwrap();
        w.set_content_methods(crate::archive::pack::methods_7z(
            Some(&crate::archive::Password::new("k")),
            Some(1),
        ));
        w.set_encrypt_header(false);
        let entries = ["a", "b"].map(sevenz_rust2::ArchiveEntry::new_file);
        let data = [&b"a"[..], b"b"].map(sevenz_rust2::SourceReader::new);
        w.push_archive_entries(entries.into(), data.into()).unwrap();
        w.finish().unwrap();
        p
    }

    #[test]
    fn a_wrong_password_then_retry() {
        use crate::archive::{E_PASSWORD_REQUIRED, E_WRONG_PASSWORD_OR_DAMAGED};
        for hidden in [false, true] {
            for given in [None, Some("no")] {
                let t = Tmp::new("aw_password");
                let p = match hidden {
                    true => archive_with(&t, "v.7z", &[("a", "a"), ("b", "b")], Some("k")),
                    false => visible_7z(&t),
                };
                let src = t.file("src\\c", b"c");
                let mut spec = into_zip(vec![wp(&src)], &p, "", Kind::Copy);
                spec.password = given.map(crate::archive::Password::new);
                let out = run(spec, |h, ev| {
                    assert_eq!(h.password_archive(), Some(&wp(&p)));
                    if let JobEvent::Error(_) = ev {
                        let pw = crate::archive::Password::new("k");
                        h.answer_error(ErrorAnswer::RetryWith(pw));
                    }
                });
                done(&out);
                let asked: Vec<_> = out.errors.iter().map(|e| e.hresult).collect();
                let wanted = match given {
                    None => E_PASSWORD_REQUIRED,
                    Some(_) => E_WRONG_PASSWORD_OR_DAMAGED,
                };
                assert_eq!(asked, [wanted], "hidden: {hidden}");
                assert_eq!(out.errors[0].detail.as_deref(), Some("v.7z"));
                assert_eq!(held(&p, Some("k")), ["a = a", "b = b", "c = c"]);
            }
        }
    }

    #[test]
    fn move_out_uses_the_password_given_while_extracting() {
        let t = Tmp::new("aw_out_password");
        let p = visible_7z(&t);
        t.dir("dst");
        let mut spec = archive_spec(&p, &["a"], t.w("dst"), OverwriteMode::Ask);
        spec.kind = Kind::Move;
        let out = run(spec, |h, ev| {
            if let JobEvent::Error(_) = ev {
                let pw = crate::archive::Password::new("k");
                h.answer_error(ErrorAnswer::RetryWith(pw));
            }
        });
        done(&out);
        assert_eq!(out.errors.len(), 1, "asked once");
        assert_eq!(held(&p, Some("k")), ["b = b"]);
    }

    #[test]
    fn no_password_warning_for_7z() {
        let t = Tmp::new("aw_overwrite");
        let p = visible_7z(&t);
        let src = t.file("src\\a", b"new");
        let mut spec = into_zip(vec![wp(&src)], &p, "", Kind::Copy);
        spec.password = Some(crate::archive::Password::new("k"));
        spec.mode = OverwriteMode::OverwriteAll;
        done(&run(spec, no_questions));
        assert_eq!(held(&p, Some("k")), ["a = new", "b = b"]);
    }

    #[test]
    fn progress_ends_at_its_total() {
        use crate::archive::change::Change;
        for name in WRITABLE {
            let t = Tmp::new("aw_progress");
            let big = "0123456789".repeat(30_000);
            let p = archive_with(&t, name, &[("a", &big), ("b", "b")], None);
            let src = t.file("src\\c", big.as_bytes());
            let add = Change::AddFile {
                inner: "c".into(),
                source: wp(&src),
                mtime: 0,
                attrs: 0,
            };
            let delete = Change::Delete { inner: "b".into() };
            let size = std::fs::metadata(&p).unwrap().len();
            let (h, rx) = launch(edit(&p, vec![add, delete]));
            done(&drive(&h, &rx, no_questions));
            let at = h.progress();
            assert_eq!(at.bytes_total, size + big.len() as u64);
            // Headers of a 7z are not counted.
            assert!(at.bytes_done + 1000 > at.bytes_total, "{name} {at:?}");
        }
    }

    #[test]
    fn rar_is_not_changed() {
        use crate::archive::change::Change;
        let t = Tmp::new("aw_rar");
        rar_copies(&t, &["stored.rar"]);
        let p = t.path("stored.rar");
        let src = t.file("src\\c", b"c");
        t.dir("dst");
        let mut out_of = archive_spec(&p, &["x"], t.w("dst"), OverwriteMode::Ask);
        out_of.kind = Kind::Move;
        let mkdir = Change::AddDir { inner: "n".into() };
        for spec in [
            into_zip(vec![wp(&src)], &p, "", Kind::Move),
            out_of,
            edit(&p, vec![mkdir]),
        ] {
            let out = run(spec, |h, _| h.answer_error(ErrorAnswer::Skip));
            assert_eq!(out.summary.state, JobState::Failed);
            assert_eq!(out.summary.failed[0].1, crate::archive::E_READ_ONLY);
        }
        assert!(src.exists());
        assert!(all_names(&t.path("dst")).is_empty());
    }
}
