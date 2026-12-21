//! Process-wide cache of archive indexes, so going in and out of folders inside an
//! archive does not re-read it. Keyed by the full path, valid while every file it was
//! read from (all volumes of a RAR set) keeps its stamp (size, modification and change
//! time). An index
//! of an archive with encrypted names is served only to a request with the same password.

use super::Password;
use super::index::{ArchiveIndex, build_index};
use crate::path::WPath;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// How many archives stay indexed at once.
pub const CAPACITY: usize = 8;
/// How many entries the cached indexes hold together at most (about 120 bytes each, so
/// some 120 MB): a few huge archives must not stay in memory for the rest of the session
/// because eight others were not opened since. The one used last always stays.
pub const ROOM: usize = 1_000_000;

/// The index of the archive at `path`: cached if its files are unchanged (and, for
/// encrypted names, the password is the same), else built on the caller's thread,
/// outside the cache lock. `password` matters for RAR and 7z with encrypted names.
pub fn index_for(
    path: &WPath,
    password: Option<&Password>,
    cancel: &AtomicBool,
) -> Result<Arc<ArchiveIndex>, i32> {
    global().get(path, password, cancel)
}

/// The index of the archive at `path` if the cache already holds a valid one; never reads
/// the archive. For the UI thread, which must not wait for a large archive to be indexed.
pub fn cached_index(path: &WPath, password: Option<&Password>) -> Option<Arc<ArchiveIndex>> {
    global().peek(path, password)
}

/// The password of `path` was forgotten: drop what the cache keeps with it (the password
/// and, for encrypted names, the decrypted listing).
pub fn forget_password(path: &WPath) {
    global().forget(path);
}

fn global() -> &'static Cache {
    static GLOBAL: std::sync::OnceLock<Cache> = std::sync::OnceLock::new();
    GLOBAL.get_or_init(|| Cache::new(CAPACITY))
}

/// True while every file the index was read from is as it was, and a volume it found
/// missing is still missing (one that came back makes the index stale).
fn unchanged(index: &ArchiveIndex) -> bool {
    let missing_still_missing = index
        .missing_volume
        .as_ref()
        .is_none_or(|m| !std::path::Path::new(&m.to_string_lossy()).exists());
    missing_still_missing
        && !index.stamp.is_empty()
        && index
            .stamp
            .iter()
            .all(|(p, stamp)| super::file_stamp(p).is_ok_and(|now| now == *stamp))
}

fn key_of(path: &WPath) -> Vec<u16> {
    path.to_string_lossy()
        .to_uppercase()
        .encode_utf16()
        .collect()
}

/// (upper-cased path, the password it was built with, the index).
type Slot = (Vec<u16>, Option<Password>, Arc<ArchiveIndex>);

/// A small LRU of indexes; the most recently used entry is last.
pub struct Cache {
    capacity: usize,
    /// Entries of all indexes together, see `ROOM`.
    room: usize,
    entries: Mutex<Vec<Slot>>,
}

impl Cache {
    /// Drops the slots of `path`'s archive (any volume of its set) that hold a password.
    pub fn forget(&self, path: &WPath) {
        let set = key_of(&super::set_key(path));
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|(k, pw, _)| {
            let same = WPath::parse_wide(k).is_some_and(|p| key_of(&super::set_key(&p)) == set);
            !same || pw.is_none()
        });
    }

    /// The cached index of `path`, if there is a valid one for `password`; never builds.
    pub fn peek(&self, path: &WPath, password: Option<&Password>) -> Option<Arc<ArchiveIndex>> {
        let key = key_of(path);
        let slot = {
            let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            entries.iter().find(|(k, _, _)| *k == key).cloned()?
        };
        let same_password = !slot.2.headers_encrypted || slot.1.as_ref() == password;
        (same_password && unchanged(&slot.2)).then_some(slot.2)
    }

    pub fn new(capacity: usize) -> Self {
        Cache::with_room(capacity, ROOM)
    }

    /// A cache of at most `capacity` indexes holding at most `room` entries together.
    pub fn with_room(capacity: usize, room: usize) -> Self {
        Cache {
            capacity: capacity.max(1),
            room,
            entries: Mutex::new(Vec::new()),
        }
    }

    pub fn get(
        &self,
        path: &WPath,
        password: Option<&Password>,
        cancel: &AtomicBool,
    ) -> Result<Arc<ArchiveIndex>, i32> {
        let key = key_of(path);
        // A missing or locked file reports its own error.
        super::file_stamp(path)?;
        let hit = {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            entries
                .iter()
                .position(|(k, _, _)| *k == key)
                .map(|i| entries.remove(i))
        };
        if let Some(slot) = hit {
            let same_password = !slot.2.headers_encrypted || slot.1.as_ref() == password;
            // Checked outside the lock: a volume set means one stat per volume.
            if same_password && unchanged(&slot.2) {
                let index = slot.2.clone();
                let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                entries.retain(|(k, _, _)| *k != key);
                entries.push(slot);
                return Ok(index);
            }
            if !same_password && unchanged(&slot.2) {
                // Keep the good index for requests with its password.
                let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                entries.retain(|(k, _, _)| *k != key);
                entries.push(slot);
                return build_index(path, password, cancel).map(Arc::new);
            }
        }
        // Built outside the lock: other archives stay available meanwhile.
        let index = Arc::new(build_index(path, password, cancel)?);
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|(k, _, _)| *k != key);
        entries.push((key, password.cloned(), index.clone()));
        let held = |e: &[Slot]| e.iter().map(|(_, _, i)| i.entry_count()).sum::<usize>();
        while entries.len() > self.capacity || (entries.len() > 1 && held(&entries) > self.room) {
            entries.remove(0);
        }
        Ok(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::index::tests::{TempDir, make_zip, w, wpath};
    use std::io::Write;

    fn zip_with(p: &std::path::Path, name: &str) {
        let mut z = zip::ZipWriter::new(std::fs::File::create(p).unwrap());
        z.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        z.write_all(b"x").unwrap();
        z.finish().unwrap();
    }

    #[test]
    fn peek_gives_only_what_is_already_indexed() {
        let t = TempDir::new("cache-peek");
        let cache = Cache::new(CAPACITY);
        let p = t.file("a.zip");
        make_zip(&p);
        assert!(cache.peek(&wpath(&p), None).is_none(), "never builds one");
        let built = cache
            .get(&wpath(&p), None, &AtomicBool::new(false))
            .unwrap();
        let seen = cache.peek(&wpath(&p), None).expect("indexed now");
        assert!(Arc::ptr_eq(&built, &seen));
        zip_with(&p, "changed.txt");
        assert!(cache.peek(&wpath(&p), None).is_none(), "stale once changed");
    }

    #[test]
    fn cache_hits_same_arc() {
        let t = TempDir::new("cache-hit");
        let cache = Cache::new(CAPACITY);
        let p = t.file("a.zip");
        make_zip(&p);
        let a = cache
            .get(&wpath(&p), None, &AtomicBool::new(false))
            .unwrap();
        let b = cache
            .get(&wpath(&p), None, &AtomicBool::new(false))
            .unwrap();
        assert!(Arc::ptr_eq(&a, &b));
    }

    #[test]
    fn cache_revalidates_on_change() {
        let t = TempDir::new("cache-change");
        let cache = Cache::new(CAPACITY);
        let p = t.file("a.zip");
        zip_with(&p, "old.txt");
        let a = cache
            .get(&wpath(&p), None, &AtomicBool::new(false))
            .unwrap();
        assert!(a.get(&w("old.txt")).is_some());
        zip_with(&p, "new-and-longer.txt");
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
            .unwrap();
        drop(f);
        let b = cache
            .get(&wpath(&p), None, &AtomicBool::new(false))
            .unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        assert!(b.get(&w("new-and-longer.txt")).is_some());
        assert!(b.get(&w("old.txt")).is_none());
    }

    #[test]
    fn cache_sees_a_change_that_kept_size_and_date() {
        // A tool that writes the archive anew and puts the old date back (`touch -r`,
        // some sync tools): size and date alone would serve the old listing.
        let t = TempDir::new("cache-same-stamp");
        let cache = Cache::new(CAPACITY);
        let p = t.file("a.zip");
        zip_with(&p, "old.txt");
        let md = std::fs::metadata(&p).unwrap();
        let (size, mtime) = (md.len(), md.modified().unwrap());
        let a = cache
            .get(&wpath(&p), None, &AtomicBool::new(false))
            .unwrap();
        // Later than the first write by more than any clock tick.
        std::thread::sleep(std::time::Duration::from_millis(20));
        zip_with(&p, "new.txt");
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(mtime).unwrap();
        drop(f);
        let md = std::fs::metadata(&p).unwrap();
        assert_eq!((md.len(), md.modified().unwrap()), (size, mtime));
        let b = cache
            .get(&wpath(&p), None, &AtomicBool::new(false))
            .unwrap();
        assert!(!Arc::ptr_eq(&a, &b), "rebuilt");
        assert!(b.get(&w("new.txt")).is_some());
    }

    fn rar(name: &str) -> WPath {
        wpath(&crate::archive::tests::rar_fixture(name))
    }

    #[test]
    fn encrypted_index_not_served_without_password() {
        let cache = Cache::new(CAPACITY);
        let p = rar("header_encrypted.rar");
        let pw = crate::archive::Password::new("password");
        let no = AtomicBool::new(false);
        let a = cache.get(&p, Some(&pw), &no).unwrap();
        assert_eq!(
            cache.get(&p, None, &no).err(),
            Some(crate::archive::E_PASSWORD_REQUIRED),
            "an index built with a password is not served without it"
        );
        let wrong = crate::archive::Password::new("nope");
        assert!(cache.get(&p, Some(&wrong), &no).is_err());
        let b = cache.get(&p, Some(&pw), &no).unwrap();
        assert!(Arc::ptr_eq(&a, &b), "same password: a hit");
    }

    #[test]
    fn forgetting_drops_the_password_and_names() {
        let cache = Cache::new(CAPACITY);
        let p = rar("header_encrypted.rar");
        let pw = crate::archive::Password::new("password");
        let no = AtomicBool::new(false);
        let a = cache.get(&p, Some(&pw), &no).unwrap();
        cache.forget(&p);
        let b = cache.get(&p, Some(&pw), &no).unwrap();
        assert!(!Arc::ptr_eq(&a, &b), "the slot with the password is gone");
        // A plain archive's index has nothing secret: it stays.
        let q = rar("stored.rar");
        let c = cache.get(&q, None, &no).unwrap();
        cache.forget(&q);
        assert!(Arc::ptr_eq(&c, &cache.get(&q, None, &no).unwrap()));
    }

    #[test]
    fn plain_index_served_regardless_of_password() {
        let cache = Cache::new(CAPACITY);
        let p = rar("stored.rar");
        let no = AtomicBool::new(false);
        let a = cache.get(&p, None, &no).unwrap();
        let pw = crate::archive::Password::new("whatever");
        let b = cache.get(&p, Some(&pw), &no).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
    }

    #[test]
    fn volume_change_rebuilds() {
        let t = TempDir::new("cache-vol");
        for n in [
            "multivol.part1.rar",
            "multivol.part2.rar",
            "multivol.part3.rar",
        ] {
            std::fs::copy(crate::archive::tests::rar_fixture(n), t.file(n)).unwrap();
        }
        let cache = Cache::new(CAPACITY);
        let p = wpath(&t.file("multivol.part1.rar"));
        let no = AtomicBool::new(false);
        let a = cache.get(&p, None, &no).unwrap();
        let f = std::fs::File::options()
            .write(true)
            .open(t.file("multivol.part3.rar"))
            .unwrap();
        f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(10))
            .unwrap();
        drop(f);
        let b = cache.get(&p, None, &no).unwrap();
        assert!(!Arc::ptr_eq(&a, &b), "a later volume changed: rebuilt");
    }

    #[test]
    fn missing_volume_coming_back_rebuilds() {
        let t = TempDir::new("cache-vol-back");
        for n in ["multivol.part1.rar", "multivol.part2.rar"] {
            std::fs::copy(crate::archive::tests::rar_fixture(n), t.file(n)).unwrap();
        }
        let cache = Cache::new(CAPACITY);
        let p = wpath(&t.file("multivol.part1.rar"));
        let no = AtomicBool::new(false);
        let a = cache.get(&p, None, &no).unwrap();
        assert!(a.missing_volume.is_some());
        // The user downloads the missing volume.
        std::fs::copy(
            crate::archive::tests::rar_fixture("multivol.part3.rar"),
            t.file("multivol.part3.rar"),
        )
        .unwrap();
        let b = cache.get(&p, None, &no).unwrap();
        assert!(
            !Arc::ptr_eq(&a, &b),
            "rebuilt with the volume that came back"
        );
        assert_eq!(b.missing_volume, None);
    }

    #[test]
    fn large_indexes_push_older_ones_out() {
        let t = TempDir::new("cache-size");
        let paths: Vec<_> = (0..3)
            .map(|i| {
                let p = t.file(&format!("{i}.zip"));
                make_zip(&p);
                p
            })
            .collect();
        let never = AtomicBool::new(false);
        let one = build_index(&wpath(&paths[0]), None, &never)
            .unwrap()
            .entry_count();
        assert_eq!(one, 5, "a, b, c.txt, d.txt, e");
        // Room for two such archives, however many the cache may hold by number.
        let cache = Cache::with_room(CAPACITY, 2 * one);
        for p in &paths {
            cache.get(&wpath(p), None, &never).unwrap();
        }
        assert!(
            cache.peek(&wpath(&paths[0]), None).is_none(),
            "the oldest went"
        );
        assert!(cache.peek(&wpath(&paths[1]), None).is_some());
        assert!(cache.peek(&wpath(&paths[2]), None).is_some());
        // An archive larger than all the room is still kept: it is the one in use.
        let small = Cache::with_room(CAPACITY, 1);
        small.get(&wpath(&paths[0]), None, &never).unwrap();
        assert!(small.peek(&wpath(&paths[0]), None).is_some());
        small.get(&wpath(&paths[1]), None, &never).unwrap();
        assert!(small.peek(&wpath(&paths[0]), None).is_none());
        assert!(small.peek(&wpath(&paths[1]), None).is_some());
    }

    #[test]
    fn cache_evicts_lru() {
        let t = TempDir::new("cache-lru");
        let cache = Cache::new(CAPACITY);
        let paths: Vec<_> = (0..=CAPACITY)
            .map(|i| {
                let p = t.file(&format!("{i}.zip"));
                make_zip(&p);
                p
            })
            .collect();
        let first = cache
            .get(&wpath(&paths[0]), None, &AtomicBool::new(false))
            .unwrap();
        for p in &paths[1..] {
            cache.get(&wpath(p), None, &AtomicBool::new(false)).unwrap();
        }
        let again = cache
            .get(&wpath(&paths[0]), None, &AtomicBool::new(false))
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &again), "the oldest entry was evicted");
    }
}
