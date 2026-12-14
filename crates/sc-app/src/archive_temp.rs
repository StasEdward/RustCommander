//! Private temp folder for files opened from archives (Enter, F3, F4).
//!
//! Each extraction gets its own numbered folder under `%TEMP%\RustCommander\<pid>`, so
//! names never clash. The `<pid>` folder is removed at exit; folders left by runs that
//! crashed are removed at the next start. A repeated F3 on the same entry of an unchanged
//! archive reuses the file already extracted.
//!
//! The copies kept for reuse are held to `TEMP_BUDGET` bytes in a long session: past it,
//! those used longest ago go (`trim`). Never a copy opened for editing (`protect`), one
//! extracted less than `MIN_AGE` ago (a program may still be opening it), nor one that
//! cannot be deleted (a program has it open).

use sc_core::archive::extract::ZipCatalogue;
use sc_core::copy::file::Control;
use sc_core::path::WPath;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// How many bytes of copies are kept for reuse before older ones go.
const TEMP_BUDGET: u64 = 1 << 30;
/// How long a new copy is left alone, whatever the budget.
const MIN_AGE: Duration = Duration::from_secs(5 * 60);

/// What must match for an earlier extraction to be reused: the archive (upper-cased path,
/// and the stamp of every file it was read from, all volumes of a set) and the entry
/// (upper-cased inner path). A decrypted copy of an encrypted
/// entry is reused only for a request that has the password.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Key {
    pub archive: String,
    pub stamp: Vec<sc_core::archive::FileStamp>,
    pub inner: String,
    pub encrypted: bool,
}

/// Size and modified time of a temp file: a copy edited since (F4) is not reused.
type FileStamp = (u64, SystemTime);

fn stamp(file: &std::path::Path) -> Option<FileStamp> {
    let md = std::fs::metadata(file).ok()?;
    Some((md.len(), md.modified().ok()?))
}

/// An earlier extraction kept for reuse.
struct Kept {
    file: PathBuf,
    /// Its size and mtime right after extraction.
    stamp: FileStamp,
    /// When it was extracted.
    made: Instant,
    /// When it was last given out (a counter: higher is later).
    used: u64,
}

pub struct TempArea {
    root: PathBuf,
    pid: u32,
    next: AtomicU64,
    reuse: Mutex<HashMap<Key, Kept>>,
    /// Copies opened for editing: never removed before the program ends.
    protected: Mutex<std::collections::HashSet<PathBuf>>,
    /// The counter behind `Kept::used`.
    uses: AtomicU64,
    /// The catalogue of the zip opened last, with the archive and stamps it was parsed for.
    catalogue: Mutex<Option<(String, Vec<sc_core::archive::FileStamp>, ZipCatalogue)>>,
}

/// Largest catalogue kept between opens: about 150 bytes an entry, so some 30 MB.
const MAX_KEPT_CATALOGUE: usize = 200_000;

impl TempArea {
    pub fn new(root: PathBuf, pid: u32) -> Self {
        TempArea {
            root,
            pid,
            next: AtomicU64::new(1),
            reuse: Mutex::new(HashMap::new()),
            protected: Mutex::new(std::collections::HashSet::new()),
            uses: AtomicU64::new(0),
            catalogue: Mutex::new(None),
        }
    }

    /// The catalogue kept for the archive of `key`, if it was parsed from it as it is now.
    fn catalogue_for(&self, key: &Key) -> Option<ZipCatalogue> {
        let kept = self.catalogue.lock().unwrap_or_else(|e| e.into_inner());
        let (archive, stamp, c) = kept.as_ref()?;
        (*archive == key.archive && *stamp == key.stamp).then(|| c.clone())
    }

    /// Keeps `c`, parsed from the archive of `key`, for the next open, in place of the one
    /// kept before; one too large to keep is not.
    fn keep_catalogue(&self, key: &Key, c: ZipCatalogue) {
        let mut kept = self.catalogue.lock().unwrap_or_else(|e| e.into_inner());
        *kept = (c.entries() <= MAX_KEPT_CATALOGUE)
            .then(|| (key.archive.clone(), key.stamp.clone(), c));
    }

    /// `file` is opened for editing: it stays until the program ends.
    pub fn protect(&self, file: &std::path::Path) {
        self.protected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(file.to_path_buf());
    }

    /// Removes copies kept for reuse, those used longest ago first, until they hold at most
    /// `budget` bytes, leaving alone what is protected, younger than `min_age`, or cannot be
    /// deleted. A removed copy's folder goes too when nothing else is in it.
    fn trim(&self, budget: u64, min_age: Duration) {
        let protected = self.protected.lock().unwrap_or_else(|e| e.into_inner());
        let mut reuse = self.reuse.lock().unwrap_or_else(|e| e.into_inner());
        let mut held: u64 = reuse.values().map(|k| k.stamp.0).sum();
        if held <= budget {
            return;
        }
        let mut oldest: Vec<(u64, Key)> = reuse
            .iter()
            .filter(|(_, k)| !protected.contains(&k.file) && k.made.elapsed() >= min_age)
            .map(|(key, k)| (k.used, key.clone()))
            .collect();
        oldest.sort_unstable_by_key(|(used, _)| *used);
        for (_, key) in oldest {
            if held <= budget {
                break;
            }
            let Some(k) = reuse.get(&key) else {
                continue;
            };
            // A copy changed since it was extracted is not ours to throw away any more.
            if stamp(&k.file).as_ref() != Some(&k.stamp) || std::fs::remove_file(&k.file).is_err() {
                continue;
            }
            if let Some(dir) = k.file.parent() {
                let _ = std::fs::remove_dir(dir); // only when nothing else is in it
            }
            held -= k.stamp.0;
            reuse.remove(&key);
        }
    }

    /// The area for this process: `%TEMP%\RustCommander\<pid>`.
    pub fn global() -> &'static TempArea {
        static AREA: std::sync::OnceLock<TempArea> = std::sync::OnceLock::new();
        AREA.get_or_init(|| {
            TempArea::new(
                std::env::temp_dir().join("RustCommander"),
                std::process::id(),
            )
        })
    }

    fn own_dir(&self) -> PathBuf {
        self.root.join(self.pid.to_string())
    }

    /// A new empty folder for one extraction.
    pub fn fresh_dir(&self) -> std::io::Result<PathBuf> {
        loop {
            let n = self.next.fetch_add(1, Ordering::Relaxed);
            let dir = self.own_dir().join(n.to_string());
            if dir.exists() {
                continue;
            }
            std::fs::create_dir_all(&dir)?;
            return Ok(dir);
        }
    }

    /// The file of an earlier extraction with the same key, if it is still there as it
    /// was extracted.
    pub fn cached(&self, key: &Key, has_password: bool) -> Option<PathBuf> {
        if key.encrypted && !has_password {
            return None;
        }
        let mut reuse = self.reuse.lock().unwrap_or_else(|e| e.into_inner());
        let kept = reuse.get_mut(key)?;
        if stamp(&kept.file).as_ref() != Some(&kept.stamp) {
            return None;
        }
        kept.used = self.uses.fetch_add(1, Ordering::Relaxed);
        Some(kept.file.clone())
    }

    pub fn remember(&self, key: Key, file: PathBuf) {
        self.remember_within(key, file, TEMP_BUDGET, MIN_AGE);
    }

    /// `remember`, then older copies trimmed to `budget` (see `trim`).
    fn remember_within(&self, key: Key, file: PathBuf, budget: u64, min_age: Duration) {
        let Some(now) = stamp(&file) else {
            return;
        };
        let kept = Kept {
            file,
            stamp: now,
            made: Instant::now(),
            used: self.uses.fetch_add(1, Ordering::Relaxed),
        };
        self.reuse
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, kept);
        self.trim(budget, min_age);
    }

    /// Deletes the decrypted copies of `archive`'s encrypted entries (its password was
    /// forgotten) and forgets them. `archive` is the upper-cased path, as in `Key`.
    pub fn forget_encrypted(&self, archive: &str) {
        let mut reuse = self.reuse.lock().unwrap_or_else(|e| e.into_inner());
        reuse.retain(|key, kept| {
            let drop = key.encrypted && key.archive == archive;
            if drop {
                let _ = std::fs::remove_file(&kept.file);
            }
            !drop
        });
    }

    /// Removes this process's folder (best effort: a file still open stays).
    pub fn cleanup_own(&self) {
        let _ = std::fs::remove_dir_all(self.own_dir());
    }

    /// Removes the folders of processes that are no longer running.
    pub fn cleanup_stale(&self, is_alive: &dyn Fn(u32) -> bool) {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return;
        };
        for e in entries.flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
                continue;
            };
            if pid != self.pid && !is_alive(pid) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
}

/// The password of `archive` was forgotten: its decrypted temp copies go.
pub fn forget(archive: &WPath) {
    let set = sc_core::archive::set_key(archive);
    TempArea::global().forget_encrypted(&set.to_string_lossy().to_uppercase());
}

/// Passwords typed outside the panels (Retry in a copy window), for the panels to take
/// over: F3 on the same archive then does not ask again.
static HANDED_OVER: Mutex<Vec<(WPath, sc_core::archive::Password)>> = Mutex::new(Vec::new());

pub fn hand_over_password(archive: WPath, password: sc_core::archive::Password) {
    HANDED_OVER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((archive, password));
}

pub fn take_handed_over_passwords() -> Vec<(WPath, sc_core::archive::Password)> {
    std::mem::take(&mut *HANDED_OVER.lock().unwrap_or_else(|e| e.into_inner()))
}

pub fn cleanup_on_exit() {
    TempArea::global().cleanup_own();
}

/// Removes the folders of runs that ended. A process that cannot be opened (another
/// user's, an elevated one) counts as running, so its open files stay.
pub fn cleanup_stale_at_start() {
    let alive = sc_core::archive::process_alive;
    TempArea::global().cleanup_stale(&alive);
    // Folders left under the name used before the rename (StasevCommander).
    let legacy = std::env::temp_dir().join(sc_core::portable::LEGACY_APP_DIR_NAME);
    TempArea::new(legacy.clone(), std::process::id()).cleanup_stale(&alive);
    let _ = std::fs::remove_dir(legacy); // only when nothing is left in it
}

/// HRESULT_FROM_WIN32(ERROR_DISK_FULL).
const E_DISK_FULL: i32 = 0x8007_0070_u32 as i32;

/// Extracts `inner` from `archive` into a fresh temp folder on a worker thread and calls
/// `done` there with the file's path (or an HRESULT). `ctl.cancel()` stops it (E_ABORTED).
pub fn extract_for_open(
    archive: WPath,
    inner: Vec<u16>,
    password: Option<sc_core::archive::Password>,
    ctl: std::sync::Arc<Control>,
    done: impl FnOnce(Result<WPath, i32>) + Send + 'static,
) {
    // Called once: on the thread, or here with an error if it cannot be started, so the
    // panel never waits for an extraction that does not run.
    type Done = Box<dyn FnOnce(Result<WPath, i32>) + Send>;
    let slot: std::sync::Arc<std::sync::Mutex<Option<Done>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Some(Box::new(done))));
    let take = |s: &std::sync::Mutex<Option<Done>>| {
        s.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    };
    let theirs = slot.clone();
    let spawned = std::thread::Builder::new()
        .name("sc-archive-open".into())
        .spawn(move || {
            let result = extract_now_in(
                TempArea::global(),
                &archive,
                &inner,
                password.as_ref(),
                &ctl,
            );
            if let Some(done) = take(&theirs) {
                done(result);
            }
        });
    if spawned.is_err()
        && let Some(done) = take(&slot)
    {
        const E_OUTOFMEMORY: i32 = 0x8007_000E_u32 as i32;
        done(Err(E_OUTOFMEMORY));
    }
}

fn extract_now_in(
    area: &TempArea,
    archive: &WPath,
    inner: &[u16],
    password: Option<&sc_core::archive::Password>,
    ctl: &Control,
) -> Result<WPath, i32> {
    use sc_core::archive::extract::{ZipPool, extract_entry_with, free_space_ok};
    use sc_core::copy::file::{Counters, E_ABORTED};
    if ctl.is_cancelled() {
        return Err(E_ABORTED);
    }
    // Waits for a rewrite of the archive; none may start while this one is extracted.
    let _reading = sc_core::archive::gate::read(archive, &ctl.cancel).ok_or(E_ABORTED)?;
    let index = sc_core::archive::index_for(archive, password, &ctl.cancel)?;
    if ctl.is_cancelled() {
        return Err(E_ABORTED);
    }
    let entry = index.get(inner).ok_or(0x8007_0002_u32 as i32)?;
    let key = Key {
        archive: sc_core::archive::set_key(archive)
            .to_string_lossy()
            .to_uppercase(),
        stamp: index.stamp.iter().map(|(_, s)| *s).collect(),
        inner: String::from_utf16_lossy(inner).to_uppercase(),
        encrypted: entry.encrypted,
    };
    if let Some(file) = area.cached(&key, password.is_some()) {
        return WPath::parse(&file.to_string_lossy()).ok_or(0x8000_4005_u32 as i32);
    }
    let dir = area.fresh_dir().map_err(|e| {
        e.raw_os_error()
            .map_or(0x8000_4005_u32 as i32, |c| (0x8007_0000 | c as u32) as i32)
    })?;
    let dir_w = WPath::parse(&dir.to_string_lossy()).ok_or(0x8000_4005_u32 as i32)?;
    if free_space_ok(&dir_w, entry.entry.size).is_err() {
        return Err(E_DISK_FULL);
    }
    let dst = dir_w.join(&entry.entry.name);
    // The zip's catalogue parsed for the last open, when it is of this archive as it is
    // now: F3 on one entry after another of a large zip then parses it once.
    let pool = ZipPool::with_catalogue(area.catalogue_for(&key));
    extract_entry_with(
        archive,
        &index,
        inner,
        &dst,
        ctl,
        &Counters::default(),
        &pool,
        password,
    )?;
    if let Some(c) = pool.catalogue() {
        area.keep_catalogue(&key, c);
    }
    let file = PathBuf::from(dst.to_string_lossy());
    make_writable(&file);
    area.remember(key, file);
    Ok(dst)
}

/// Clears the read-only attribute of a temp copy, so the editor (F4) can save it. The
/// other attributes (hidden, system) stay. Best effort.
fn make_writable(file: &std::path::Path) {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, FILE_FLAGS_AND_ATTRIBUTES,
        SetFileAttributesW,
    };
    let Ok(md) = std::fs::metadata(file) else {
        return;
    };
    let attrs = md.file_attributes();
    if attrs & FILE_ATTRIBUTE_READONLY.0 == 0 {
        return;
    }
    let mut rest = attrs & !FILE_ATTRIBUTE_READONLY.0;
    if rest == 0 {
        rest = FILE_ATTRIBUTE_NORMAL.0; // "no attributes" must be said this way
    }
    let wide: Vec<u16> = file.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: wide is NUL-terminated and outlives the call.
    let _ = unsafe {
        SetFileAttributesW(
            windows::core::PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(rest),
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Root(PathBuf);
    impl Root {
        fn new(tag: &str) -> Root {
            let p = std::env::temp_dir().join(format!("sc-tmparea-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Root(p)
        }
    }
    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn key(mtime_secs: u64) -> Key {
        Key {
            archive: "C:\\X\\A.ZIP".into(),
            stamp: vec![sc_core::archive::FileStamp {
                size: 10,
                modified: SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(mtime_secs),
                changed: 0,
            }],
            inner: "SUB\\F.TXT".into(),
            encrypted: false,
        }
    }

    #[test]
    fn encrypted_copy_needs_password_to_reuse() {
        let r = Root::new("enc-reuse");
        let area = TempArea::new(r.0.clone(), 4242);
        let file = area.fresh_dir().unwrap().join("s.txt");
        std::fs::write(&file, "secret").unwrap();
        let k = Key {
            encrypted: true,
            ..key(100)
        };
        area.remember(k.clone(), file.clone());
        assert_eq!(
            area.cached(&k, false),
            None,
            "no password: extract (and ask) again"
        );
        assert_eq!(area.cached(&k, true), Some(file));
    }

    #[test]
    fn forget_deletes_encrypted_copies() {
        let r = Root::new("enc-forget");
        let area = TempArea::new(r.0.clone(), 4242);
        let plain = area.fresh_dir().unwrap().join("p.txt");
        let secret = area.fresh_dir().unwrap().join("s.txt");
        std::fs::write(&plain, "p").unwrap();
        std::fs::write(&secret, "s").unwrap();
        area.remember(key(100), plain.clone());
        let enc = Key {
            encrypted: true,
            inner: "S.TXT".into(),
            ..key(100)
        };
        area.remember(enc.clone(), secret.clone());
        area.forget_encrypted("C:\\X\\A.ZIP");
        assert!(plain.exists(), "plain copies keep the reuse rule");
        assert!(
            !secret.exists(),
            "decrypted copies go when the password is forgotten"
        );
        assert_eq!(area.cached(&enc, true), None);
        assert_eq!(area.cached(&key(100), false), Some(plain));
    }

    #[test]
    fn opening_entries_of_one_zip_parses_its_catalogue_once() {
        let r = Root::new("catalogue");
        let area = TempArea::new(r.0.join("area"), 4242);
        let zp = r.0.join("a.zip");
        {
            use std::io::Write;
            let mut z = zip::ZipWriter::new(std::fs::File::create(&zp).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            for name in ["one.txt", "two.txt"] {
                z.start_file(name, o).unwrap();
                z.write_all(name.as_bytes()).unwrap();
            }
            z.finish().unwrap();
        }
        let archive = WPath::parse(&zp.to_string_lossy()).unwrap();
        let open = |name: &str| {
            let inner: Vec<u16> = name.encode_utf16().collect();
            let got = extract_now_in(&area, &archive, &inner, None, &Control::default()).unwrap();
            std::fs::read(got.to_string()).unwrap()
        };
        assert_eq!(open("one.txt"), b"one.txt");
        let first = area
            .catalogue
            .lock()
            .unwrap()
            .as_ref()
            .map(|k| k.2.clone())
            .unwrap();
        assert_eq!(open("two.txt"), b"two.txt");
        let second = area
            .catalogue
            .lock()
            .unwrap()
            .as_ref()
            .map(|k| k.2.clone())
            .unwrap();
        assert!(
            second.same(&first),
            "the second open used the first one's catalogue"
        );
        // The archive changed: its catalogue is parsed again.
        {
            use std::io::Write;
            let mut z = zip::ZipWriter::new(std::fs::File::create(&zp).unwrap());
            z.start_file("one.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(b"changed").unwrap();
            z.finish().unwrap();
        }
        assert_eq!(open("one.txt"), b"changed");
        let third = area
            .catalogue
            .lock()
            .unwrap()
            .as_ref()
            .map(|k| k.2.clone())
            .unwrap();
        assert!(!third.same(&first));
    }

    #[test]
    fn copies_past_the_budget_go_oldest_first_but_not_those_in_use() {
        let r = Root::new("budget");
        let area = TempArea::new(r.0.clone(), 4242);
        let copy = |name: &str, len: usize| {
            let file = area.fresh_dir().unwrap().join(name);
            std::fs::write(&file, vec![b'x'; len]).unwrap();
            let k = Key {
                inner: name.to_uppercase(),
                ..key(100)
            };
            (k, file)
        };
        let (ka, a) = copy("a.bin", 400);
        let (kb, b) = copy("b.bin", 400);
        let (kc, c) = copy("c.bin", 400);
        let (ke, e) = copy("edited.bin", 400);
        let (kh, h) = copy("held.bin", 400);
        let none = Duration::ZERO;
        for (k, f) in [(&ke, &e), (&ka, &a), (&kb, &b), (&kh, &h)] {
            area.remember_within(k.clone(), f.clone(), u64::MAX, none);
        }
        area.protect(&e);
        // Held open without sharing delete, as an editor or viewer may hold it.
        let open = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0x1) // FILE_SHARE_READ only
                .open(&h)
                .unwrap()
        };
        // A was given out again, so B is now the one used longest ago after the protected E.
        assert_eq!(area.cached(&ka, false), Some(a.clone()));
        area.remember_within(kc.clone(), c.clone(), 1300, none);
        assert!(e.exists(), "opened for editing: stays");
        assert!(!b.exists(), "used longest ago: went first");
        assert!(!b.parent().unwrap().exists(), "and its folder");
        assert!(h.exists(), "held open: cannot go, and is skipped");
        assert!(!a.exists(), "then the next oldest, to get under the budget");
        assert!(c.exists(), "the one just made stays");
        assert_eq!(area.cached(&kb, false), None);
        assert_eq!(area.cached(&kc, false), Some(c.clone()));
        drop(open);
        // A young copy is left alone however small the budget.
        let (kd, d) = copy("d.bin", 400);
        area.remember_within(kd, d.clone(), 0, Duration::from_secs(3600));
        assert!(d.exists() && c.exists() && h.exists());
    }

    #[test]
    fn temp_paths_unique_per_extraction() {
        let r = Root::new("unique");
        let area = TempArea::new(r.0.clone(), 4242);
        let a = area.fresh_dir().unwrap();
        let b = area.fresh_dir().unwrap();
        assert_ne!(a, b);
        assert!(a.is_dir() && b.is_dir());
        assert!(a.starts_with(r.0.join("4242")));
    }

    #[test]
    fn temp_reuse_requires_same_archive_state() {
        let r = Root::new("reuse");
        let area = TempArea::new(r.0.clone(), 4242);
        let dir = area.fresh_dir().unwrap();
        let file = dir.join("f.txt");
        std::fs::write(&file, "x").unwrap();
        area.remember(key(100), file.clone());
        assert_eq!(area.cached(&key(100), false), Some(file.clone()));
        assert_eq!(
            area.cached(&key(200), false),
            None,
            "archive changed: extract again"
        );
        std::fs::remove_file(&file).unwrap();
        assert_eq!(
            area.cached(&key(100), false),
            None,
            "file gone: extract again"
        );
    }

    #[test]
    fn temp_reuse_refuses_an_edited_copy() {
        // F4 edits the temp copy; a later F3 must not show those bytes as the archive's.
        let r = Root::new("edited");
        let area = TempArea::new(r.0.clone(), 4242);
        let file = area.fresh_dir().unwrap().join("f.txt");
        std::fs::write(&file, "from the archive").unwrap();
        area.remember(key(100), file.clone());
        assert_eq!(area.cached(&key(100), false), Some(file.clone()));
        std::fs::write(&file, "edited by the user").unwrap();
        assert_eq!(area.cached(&key(100), false), None);
    }

    #[test]
    fn temp_copy_is_made_writable() {
        // Entries stored read-only (Go module zips, 0444 tarballs) could not be saved in F4.
        let r = Root::new("writable");
        let file = r.0.join("ro.txt");
        std::fs::write(&file, "x").unwrap();
        let mut perm = std::fs::metadata(&file).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&file, perm).unwrap();
        make_writable(&file);
        assert!(!std::fs::metadata(&file).unwrap().permissions().readonly());
    }

    #[test]
    fn a_changed_later_volume_is_extracted_again() {
        let r = Root::new("vol-reuse");
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("sc-core")
            .join("tests")
            .join("data")
            .join("rar");
        let set = r.0.join("set");
        std::fs::create_dir_all(&set).unwrap();
        for n in [
            "multivol.part1.rar",
            "multivol.part2.rar",
            "multivol.part3.rar",
        ] {
            std::fs::copy(data.join(n), set.join(n)).unwrap();
        }
        let area = TempArea::new(r.0.join("area"), 4242);
        let archive = WPath::parse(&set.join("multivol.part1.rar").to_string_lossy()).unwrap();
        let inner: Vec<u16> = "random_4k.bin".encode_utf16().collect();
        let ctl = Control::default();
        let a = extract_now_in(&area, &archive, &inner, None, &ctl).unwrap();
        let again = extract_now_in(&area, &archive, &inner, None, &ctl).unwrap();
        assert_eq!(a, again, "unchanged: reused");
        let f = std::fs::File::options()
            .write(true)
            .open(set.join("multivol.part3.rar"))
            .unwrap();
        f.set_modified(SystemTime::now() + std::time::Duration::from_secs(10))
            .unwrap();
        drop(f);
        let b = extract_now_in(&area, &archive, &inner, None, &ctl).unwrap();
        assert_ne!(a, b, "a later volume changed: extracted again");
    }

    #[test]
    fn typed_passwords_are_handed_over_once() {
        let a = WPath::parse(r"C:\x\s.rar").unwrap();
        hand_over_password(a.clone(), sc_core::archive::Password::new("pw"));
        let got = take_handed_over_passwords();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, a);
        assert!(take_handed_over_passwords().is_empty());
    }

    #[test]
    fn cancelled_open_does_nothing() {
        let r = Root::new("cancel");
        let area = TempArea::new(r.0.clone(), 4242);
        let ctl = Control::default();
        ctl.cancel();
        let archive = WPath::parse(&r.0.join("none.zip").to_string_lossy()).unwrap();
        let got = extract_now_in(&area, &archive, &[u16::from(b'f')], None, &ctl);
        assert_eq!(got, Err(sc_core::copy::file::E_ABORTED));
        assert!(!r.0.join("4242").exists(), "no temp folder made");
    }

    #[test]
    fn stale_pid_folders_removed() {
        let r = Root::new("stale");
        for d in ["111", "222", "4242", "notapid"] {
            std::fs::create_dir_all(r.0.join(d).join("1")).unwrap();
        }
        let area = TempArea::new(r.0.clone(), 4242);
        area.cleanup_stale(&|pid| pid == 222);
        assert!(!r.0.join("111").exists(), "dead process: removed");
        assert!(r.0.join("222").exists(), "running process: kept");
        assert!(r.0.join("4242").exists(), "our own folder: kept");
        assert!(r.0.join("notapid").exists(), "not ours: kept");
        area.cleanup_own();
        assert!(!r.0.join("4242").exists());
    }
}
