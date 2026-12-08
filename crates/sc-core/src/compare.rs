//! Folder comparison (Shift+F2) and the synchronization list (Ctrl+Shift+F2).
//!
//! Names match case-insensitively. Two files are the same when their times are within
//! [`TIME_TOLERANCE`] (FAT stores times in 2 s steps) and their sizes match; with the same
//! time and different sizes they "differ" and have no direction; otherwise the later one is
//! newer. A file on one side and a folder of the same name on the other also differ.
//! Reparse points (junctions, symlinked folders) are never followed.

use crate::entry::{ATTR_REPARSE_POINT, Entry};
use crate::path::WPath;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

/// 2 s in FILETIME units (100 ns).
pub const TIME_TOLERANCE: u64 = 20_000_000;

/// How an entry of one panel compares with the other panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpState {
    /// No entry of that name on the other side.
    OnlyHere,
    Newer,
    Older,
    /// Same time and another size, or a file against a folder.
    Differs,
    Same,
    /// A folder on both sides, not compared yet (a worker compares its contents).
    Pending,
}

/// The states of both panels' entries, keyed by each side's own names.
pub type Level = (HashMap<Box<[u16]>, CmpState>, HashMap<Box<[u16]>, CmpState>);

/// A name for case-insensitive matching, one UTF-16 unit at a time like NTFS (and the
/// rest of the app): "ß" stays "ß", it does not become "SS".
pub fn name_key(name: &[u16]) -> Vec<u32> {
    name.iter().map(|&c| crate::sort::fold(c)).collect()
}

fn key(name: &[u16]) -> Vec<u32> {
    name_key(name)
}

/// Files: newer/older/same/differs by time (with tolerance) and size.
fn file_state(mine: (u64, u64), theirs: (u64, u64)) -> CmpState {
    let (size, time) = mine;
    let (other_size, other_time) = theirs;
    if time.abs_diff(other_time) <= TIME_TOLERANCE {
        if size == other_size {
            CmpState::Same
        } else {
            CmpState::Differs
        }
    } else if time > other_time {
        CmpState::Newer
    } else {
        CmpState::Older
    }
}

/// One level: the entries of the two folders.
pub fn compare_level(left: &[Entry], right: &[Entry]) -> Level {
    let index = |side: &[Entry]| -> HashMap<Vec<u32>, usize> {
        side.iter()
            .enumerate()
            .map(|(i, e)| (key(&e.name), i))
            .collect()
    };
    let (li, ri) = (index(left), index(right));
    let states = |mine: &[Entry], theirs: &[Entry], their_index: &HashMap<Vec<u32>, usize>| {
        mine.iter()
            .map(|e| {
                let state = match their_index.get(&key(&e.name)).map(|&i| &theirs[i]) {
                    None => CmpState::OnlyHere,
                    Some(o) => match (e.is_dir(), o.is_dir()) {
                        (true, true) => CmpState::Pending,
                        (false, false) => file_state((e.size, e.mtime), (o.size, o.mtime)),
                        _ => CmpState::Differs,
                    },
                };
                (e.name.clone(), state)
            })
            .collect()
    };
    (states(left, right, &ri), states(right, left, &li))
}

/// What synchronizing two folder trees involves. Paths are absolute, on the side named.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TreeDiff {
    /// Only on the left (a folder as a whole): copied to the right.
    pub only_left: Vec<WPath>,
    pub only_right: Vec<WPath>,
    /// Files newer on that side.
    pub newer_left: Vec<WPath>,
    pub newer_right: Vec<WPath>,
    /// Same time, different size, or a file against a folder (left path): no direction.
    pub differ: Vec<WPath>,
    /// Not compared: reparse points, folders that could not be read.
    pub skipped: Vec<WPath>,
    pub bytes_to_right: u64,
    pub bytes_to_left: u64,
}

impl TreeDiff {
    /// Nothing differs (skipped items aside).
    pub fn is_same(&self) -> bool {
        self.only_left.is_empty()
            && self.only_right.is_empty()
            && self.newer_left.is_empty()
            && self.newer_right.is_empty()
            && self.differ.is_empty()
    }

    /// What goes to the right: items only on the left and files newer there.
    pub fn to_right(&self) -> Vec<WPath> {
        self.only_left
            .iter()
            .chain(&self.newer_left)
            .cloned()
            .collect()
    }

    pub fn to_left(&self) -> Vec<WPath> {
        self.only_right
            .iter()
            .chain(&self.newer_right)
            .cloned()
            .collect()
    }
}

/// Compares two folder trees. None when cancelled.
pub fn diff_tree(left: &WPath, right: &WPath, cancel: &AtomicBool) -> Option<TreeDiff> {
    let mut d = TreeDiff::default();
    walk(left, right, &mut d, cancel)?;
    Some(d)
}

/// Whether two folder trees hold the same files (Shift+F2 on a folder present on both
/// sides). Stops at the first difference and computes no sizes. A folder that cannot be
/// read, or a link inside, counts as a difference: nothing says it is the same. None when
/// cancelled.
pub fn dirs_same(left: &WPath, right: &WPath, cancel: &AtomicBool) -> Option<bool> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let (Ok(l), Ok(r)) = (list(left), list(right)) else {
        return Some(false);
    };
    if l.len() != r.len() {
        return Some(false);
    }
    let theirs: HashMap<Vec<u32>, &Item> = r.iter().map(|it| (key(&it.name), it)).collect();
    for it in &l {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let Some(o) = theirs.get(&key(&it.name)) else {
            return Some(false);
        };
        if it.reparse || o.reparse {
            return Some(false);
        }
        let same = match (it.dir, o.dir) {
            (true, true) => dirs_same(&left.join(&it.name), &right.join(&o.name), cancel)?,
            (false, false) => file_state((it.size, it.mtime), (o.size, o.mtime)) == CmpState::Same,
            _ => false,
        };
        if !same {
            return Some(false);
        }
    }
    Some(true)
}

/// One entry of a folder as read from disk.
struct Item {
    name: Vec<u16>,
    dir: bool,
    reparse: bool,
    size: u64,
    mtime: u64,
}

fn list(dir: &WPath) -> std::io::Result<Vec<Item>> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;
    let mut items = Vec::new();
    for entry in std::fs::read_dir(dir.to_string_lossy())? {
        let entry = entry?;
        // From the directory listing itself (FindNextFile data): no extra file opens.
        let md = entry.metadata()?;
        items.push(Item {
            name: entry.file_name().encode_wide().collect(),
            dir: md.is_dir(),
            reparse: md.file_attributes() & ATTR_REPARSE_POINT != 0,
            size: md.len(),
            mtime: md.last_write_time(),
        });
    }
    Ok(items)
}

/// Total size of the files under a folder (reparse points not followed).
fn tree_size(dir: &WPath, cancel: &AtomicBool) -> Option<u64> {
    let mut total = 0;
    for it in list(dir).unwrap_or_default() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if it.reparse {
            continue;
        }
        total += if it.dir {
            tree_size(&dir.join(&it.name), cancel)?
        } else {
            it.size
        };
    }
    Some(total)
}

fn walk(left: &WPath, right: &WPath, d: &mut TreeDiff, cancel: &AtomicBool) -> Option<()> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let (Ok(l), Ok(r)) = (list(left), list(right)) else {
        d.skipped.push(left.clone());
        return Some(());
    };
    let theirs: HashMap<Vec<u32>, &Item> = r.iter().map(|it| (key(&it.name), it)).collect();
    let mut matched = std::collections::HashSet::new();
    for it in &l {
        let lp = left.join(&it.name);
        let Some(o) = theirs.get(&key(&it.name)) else {
            if it.reparse {
                d.skipped.push(lp);
                continue;
            }
            d.bytes_to_right += if it.dir {
                tree_size(&lp, cancel)?
            } else {
                it.size
            };
            d.only_left.push(lp);
            continue;
        };
        matched.insert(key(&o.name));
        let rp = right.join(&o.name);
        if it.reparse || o.reparse {
            d.skipped.push(if it.reparse { lp } else { rp });
            continue;
        }
        match (it.dir, o.dir) {
            (true, true) => walk(&lp, &rp, d, cancel)?,
            (false, false) => match file_state((it.size, it.mtime), (o.size, o.mtime)) {
                CmpState::Newer => {
                    d.bytes_to_right += it.size;
                    d.newer_left.push(lp);
                }
                CmpState::Older => {
                    d.bytes_to_left += o.size;
                    d.newer_right.push(rp);
                }
                CmpState::Differs => d.differ.push(lp),
                _ => {}
            },
            _ => d.differ.push(lp),
        }
    }
    for o in &r {
        if matched.contains(&key(&o.name)) {
            continue;
        }
        let rp = right.join(&o.name);
        if o.reparse {
            d.skipped.push(rp);
            continue;
        }
        d.bytes_to_left += if o.dir {
            tree_size(&rp, cancel)?
        } else {
            o.size
        };
        d.only_right.push(rp);
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::ATTR_DIRECTORY;
    use std::path::{Path, PathBuf};

    const SEC: u64 = 10_000_000;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn file(name: &str, size: u64, secs: u64) -> Entry {
        Entry::new(&w(name), size, secs * SEC, 0)
    }

    fn dir(name: &str) -> Entry {
        Entry::new(&w(name), 0, 0, ATTR_DIRECTORY)
    }

    fn st(level: &HashMap<Box<[u16]>, CmpState>, name: &str) -> Option<CmpState> {
        level.get(w(name).as_slice()).copied()
    }

    #[test]
    fn level_states() {
        let left = [
            file("only.txt", 1, 100),
            file("New.txt", 1, 200),
            file("same.txt", 5, 100),
            file("size.txt", 5, 100),
            dir("both"),
            dir("clash"),
            dir("onlydir"),
        ];
        let right = [
            file("NEW.TXT", 1, 100),
            file("same.txt", 5, 101),
            file("size.txt", 6, 100),
            dir("BOTH"),
            file("clash", 1, 1),
            file("theirs.txt", 1, 1),
        ];
        let (l, r) = compare_level(&left, &right);
        assert_eq!(st(&l, "only.txt"), Some(CmpState::OnlyHere));
        assert_eq!(st(&l, "New.txt"), Some(CmpState::Newer));
        assert_eq!(st(&r, "NEW.TXT"), Some(CmpState::Older));
        assert_eq!(st(&l, "same.txt"), Some(CmpState::Same), "1 s apart: same");
        assert_eq!(st(&l, "size.txt"), Some(CmpState::Differs));
        assert_eq!(st(&r, "size.txt"), Some(CmpState::Differs));
        assert_eq!(st(&l, "both"), Some(CmpState::Pending));
        assert_eq!(st(&r, "BOTH"), Some(CmpState::Pending));
        assert_eq!(st(&l, "clash"), Some(CmpState::Differs));
        assert_eq!(st(&r, "clash"), Some(CmpState::Differs));
        assert_eq!(st(&l, "onlydir"), Some(CmpState::OnlyHere));
        assert_eq!(st(&r, "theirs.txt"), Some(CmpState::OnlyHere));
    }

    #[test]
    fn case_folding_matches_ntfs() {
        // One UTF-16 unit at a time, like NTFS: "ß" does not become "SS".
        let left = [file("Straße", 1, 1), file("Ärger.txt", 1, 1)];
        let right = [file("STRASSE", 1, 1), file("äRGER.TXT", 1, 1)];
        let (l, r) = compare_level(&left, &right);
        assert_eq!(st(&l, "Straße"), Some(CmpState::OnlyHere));
        assert_eq!(st(&r, "STRASSE"), Some(CmpState::OnlyHere));
        assert_eq!(st(&l, "Ärger.txt"), Some(CmpState::Same));
        assert_eq!(name_key(&w("ÄrGer")), name_key(&w("äRGER")));
    }

    #[test]
    fn same_time_within_two_seconds() {
        assert_eq!(file_state((1, 100 * SEC), (1, 102 * SEC)), CmpState::Same);
        assert_eq!(file_state((1, 103 * SEC), (1, 100 * SEC)), CmpState::Newer);
        assert_eq!(file_state((1, 100 * SEC), (1, 103 * SEC)), CmpState::Older);
    }

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("sc-cmp-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
        /// A file with `data`, modified `secs` after an arbitrary base time.
        fn file(&self, rel: &str, data: &[u8], secs: u64) -> PathBuf {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, data).unwrap();
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + secs);
            std::fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(t)
                .unwrap();
            p
        }
        fn dir(&self, rel: &str) -> PathBuf {
            let p = self.0.join(rel);
            std::fs::create_dir_all(&p).unwrap();
            p
        }
        fn w(&self, rel: &str) -> WPath {
            wp(&self.0.join(rel))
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

    fn sorted(mut v: Vec<WPath>) -> Vec<String> {
        let mut s: Vec<String> = v.drain(..).map(|p| p.to_string()).collect();
        s.sort();
        s
    }

    #[test]
    fn diff_tree_finds_everything() {
        let t = Tmp::new("tree");
        t.file("L/same.txt", b"abc", 10);
        t.file("R/same.txt", b"abc", 11);
        t.file("L/newer.txt", b"new", 50);
        t.file("R/newer.txt", b"old", 10);
        t.file("L/older.txt", b"old", 10);
        t.file("R/older.txt", b"newer", 50);
        t.file("L/size.txt", b"aaaa", 10);
        t.file("R/size.txt", b"aa", 10);
        t.file("L/onlyL.txt", b"12345", 10);
        t.file("R/onlyR.txt", b"1", 10);
        t.file("L/sub/deep/x.txt", b"xx", 10);
        t.dir("R/sub/deep");
        t.file("L/newdir/a.txt", b"aaaaaaa", 10);
        t.file("L/newdir/b.txt", b"bbb", 10);
        t.file("L/Case.TXT", b"c", 10);
        t.file("R/case.txt", b"c", 10);
        let d = diff_tree(&t.w("L"), &t.w("R"), &AtomicBool::new(false)).unwrap();
        assert_eq!(
            sorted(d.only_left.clone()),
            sorted(vec![
                t.w("L\\newdir"),
                t.w("L\\onlyL.txt"),
                t.w("L\\sub\\deep\\x.txt")
            ])
        );
        assert_eq!(
            sorted(d.only_right.clone()),
            sorted(vec![t.w("R\\onlyR.txt")])
        );
        assert_eq!(d.newer_left, vec![t.w("L\\newer.txt")]);
        assert_eq!(d.newer_right, vec![t.w("R\\older.txt")]);
        assert_eq!(d.differ, vec![t.w("L\\size.txt")]);
        assert_eq!(
            d.bytes_to_right,
            10 + 3 + 5 + 2,
            "newdir + newer + onlyL + x"
        );
        assert_eq!(d.bytes_to_left, 5 + 1);
        assert!(!d.is_same());
        let same = diff_tree(
            &t.w("L\\sub\\deep"),
            &t.w("L\\sub\\deep"),
            &AtomicBool::new(false),
        );
        assert!(same.unwrap().is_same());
    }

    #[test]
    fn diff_tree_skips_reparse_points() {
        let t = Tmp::new("reparse");
        t.file("target/t.txt", b"t", 10);
        t.dir("L");
        t.dir("R");
        let link = t.0.join("L").join("j");
        let ok = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(t.0.join("target"))
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(ok, "mklink /J");
        let d = diff_tree(&t.w("L"), &t.w("R"), &AtomicBool::new(false)).unwrap();
        assert_eq!(d.skipped, vec![t.w("L\\j")]);
        assert!(d.is_same(), "{d:?}");
    }

    #[test]
    fn dirs_same_answers_without_sizes() {
        let t = Tmp::new("same");
        t.file("L/a/x.txt", b"x", 10);
        t.file("R/a/x.txt", b"x", 10);
        t.file("L/b.txt", b"b", 10);
        t.file("R/b.txt", b"b", 11);
        let no = AtomicBool::new(false);
        assert_eq!(dirs_same(&t.w("L"), &t.w("R"), &no), Some(true));
        t.file("R/a/y.txt", b"y", 10);
        assert_eq!(dirs_same(&t.w("L"), &t.w("R"), &no), Some(false));
        assert_eq!(
            dirs_same(&t.w("L"), &t.w("R"), &AtomicBool::new(true)),
            None
        );
    }

    #[test]
    fn unreadable_or_link_contents_are_not_same() {
        let t = Tmp::new("notsame");
        t.file("target/t.txt", b"t", 10);
        t.dir("L");
        t.dir("R");
        for side in ["L", "R"] {
            let ok = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(t.0.join(side).join("j"))
                .arg(t.0.join("target"))
                .output()
                .is_ok_and(|o| o.status.success());
            assert!(ok, "mklink /J");
        }
        // Both sides only hold a junction: nothing could be compared.
        assert_eq!(
            dirs_same(&t.w("L"), &t.w("R"), &AtomicBool::new(false)),
            Some(false)
        );
    }

    #[test]
    fn diff_tree_cancel() {
        let t = Tmp::new("cancel");
        t.file("L/a.txt", b"a", 1);
        t.dir("R");
        assert_eq!(
            diff_tree(&t.w("L"), &t.w("R"), &AtomicBool::new(true)),
            None
        );
    }
}
