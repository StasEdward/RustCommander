//! Process-wide cache of archive indexes, so going in and out of folders inside an
//! archive does not re-read it. Keyed by the full path, valid while the file keeps its
//! size and modification time.

use super::index::{ArchiveIndex, build_index};
use crate::path::WPath;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// How many archives stay indexed at once.
pub const CAPACITY: usize = 8;

/// The index of the archive at `path`: cached if the file is unchanged, else built (on the
/// caller's thread, outside the cache lock).
pub fn index_for(path: &WPath, cancel: &AtomicBool) -> Result<Arc<ArchiveIndex>, i32> {
    static GLOBAL: std::sync::OnceLock<Cache> = std::sync::OnceLock::new();
    GLOBAL
        .get_or_init(|| Cache::new(CAPACITY))
        .get(path, cancel)
}

/// (size, last write time) of a file: what must not change for a cached index to stay valid.
fn stamp(path: &WPath) -> Result<(u64, std::time::SystemTime), i32> {
    let md = super::open_read(path)
        .and_then(|f| f.metadata())
        .map_err(|e| super::io_hr(&e))?;
    Ok((md.len(), md.modified().map_err(|e| super::io_hr(&e))?))
}

/// (upper-cased path, (size, mtime) when indexed, the index).
type Slot = (Vec<u16>, (u64, std::time::SystemTime), Arc<ArchiveIndex>);

/// A small LRU of indexes; the most recently used entry is last.
pub struct Cache {
    capacity: usize,
    entries: Mutex<Vec<Slot>>,
}

impl Cache {
    pub fn new(capacity: usize) -> Self {
        Cache {
            capacity: capacity.max(1),
            entries: Mutex::new(Vec::new()),
        }
    }

    pub fn get(&self, path: &WPath, cancel: &AtomicBool) -> Result<Arc<ArchiveIndex>, i32> {
        let key: Vec<u16> = path
            .to_string_lossy()
            .to_uppercase()
            .encode_utf16()
            .collect();
        let now = stamp(path)?;
        {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(i) = entries.iter().position(|(k, _, _)| *k == key) {
                let entry = entries.remove(i);
                if entry.1 == now {
                    let index = entry.2.clone();
                    entries.push(entry);
                    return Ok(index);
                }
            }
        }
        // Built outside the lock: other archives stay available meanwhile.
        let index = Arc::new(build_index(path, cancel)?);
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|(k, _, _)| *k != key);
        entries.push((key, now, index.clone()));
        while entries.len() > self.capacity {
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
    fn cache_hits_same_arc() {
        let t = TempDir::new("cache-hit");
        let cache = Cache::new(CAPACITY);
        let p = t.file("a.zip");
        make_zip(&p);
        let a = cache.get(&wpath(&p), &AtomicBool::new(false)).unwrap();
        let b = cache.get(&wpath(&p), &AtomicBool::new(false)).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
    }

    #[test]
    fn cache_revalidates_on_change() {
        let t = TempDir::new("cache-change");
        let cache = Cache::new(CAPACITY);
        let p = t.file("a.zip");
        zip_with(&p, "old.txt");
        let a = cache.get(&wpath(&p), &AtomicBool::new(false)).unwrap();
        assert!(a.get(&w("old.txt")).is_some());
        zip_with(&p, "new-and-longer.txt");
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
            .unwrap();
        drop(f);
        let b = cache.get(&wpath(&p), &AtomicBool::new(false)).unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        assert!(b.get(&w("new-and-longer.txt")).is_some());
        assert!(b.get(&w("old.txt")).is_none());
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
            .get(&wpath(&paths[0]), &AtomicBool::new(false))
            .unwrap();
        for p in &paths[1..] {
            cache.get(&wpath(p), &AtomicBool::new(false)).unwrap();
        }
        let again = cache
            .get(&wpath(&paths[0]), &AtomicBool::new(false))
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &again), "the oldest entry was evicted");
    }
}
