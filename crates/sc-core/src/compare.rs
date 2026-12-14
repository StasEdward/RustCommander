//! Folder comparison (Shift+F2) and the synchronization list (Ctrl+Shift+F2).
//!
//! Names are matched exactly first; a name matches another case-insensitively only when
//! it is the one name on each side that folds that way (see [`pending_pairs`]). Names a
//! case-sensitive folder (WSL, git) holds in several spellings are never merged: what has
//! no sure partner is reported as differing. Two files are the same when their times are
//! within [`TIME_TOLERANCE`] (FAT stores times in 2 s steps), or exactly one hour apart
//! within that tolerance (FAT stores local time, so a DST change shifts every time), and
//! their sizes match; with the same time and different sizes they "differ" and have no
//! direction; otherwise the later one is newer. A file on one side and a folder of the
//! same name on the other also differ. Links (junctions, symbolic links, mount points)
//! are never followed; other reparse points (cloud and dedup files) are compared like
//! ordinary files and folders. Folder trees are walked with an explicit stack, so depth
//! does not matter.

use crate::entry::Entry;
use crate::listing::enumerate;
use crate::path::WPath;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

/// 2 s in FILETIME units (100 ns).
pub const TIME_TOLERANCE: u64 = 20_000_000;

/// One hour in FILETIME units: the shift of FAT times after a DST change.
const HOUR: u64 = 3600 * 10_000_000;

/// How an entry of one panel compares with the other panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpState {
    /// No entry of that name on the other side.
    OnlyHere,
    Newer,
    Older,
    /// Same time and another size, a file against a folder, or a name that matches
    /// several names on the other side only by case.
    Differs,
    Same,
    /// A folder on both sides, not compared yet (a worker compares its contents).
    Pending,
}

/// The states of both panels' entries, keyed by each side's own names.
pub type Level = (HashMap<Box<[u16]>, CmpState>, HashMap<Box<[u16]>, CmpState>);

/// A folder present on both sides: its name on the left and on the right.
pub type NamePair = (Box<[u16]>, Box<[u16]>);

/// A name for case-insensitive matching, one UTF-16 unit at a time like NTFS (and the
/// rest of the app): "ß" stays "ß", it does not become "SS".
pub fn name_key(name: &[u16]) -> Vec<u32> {
    name.iter().map(|&c| crate::sort::fold(c)).collect()
}

/// Files: newer/older/same/differs by time (with tolerance) and size.
fn file_state(mine: (u64, u64), theirs: (u64, u64)) -> CmpState {
    let (size, time) = mine;
    let (other_size, other_time) = theirs;
    let apart = time.abs_diff(other_time);
    let dst_shift = apart.abs_diff(HOUR) <= TIME_TOLERANCE;
    if apart <= TIME_TOLERANCE || (dst_shift && size == other_size) {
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

/// How one entry of a folder matches the entries of the other folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Match {
    /// The entry at this index on the other side.
    Pair(usize),
    /// No name on the other side matches, even ignoring case.
    Alone,
    /// Names on the other side match only ignoring case, and which one is meant is
    /// unclear (a case-sensitive folder holds several spellings).
    Ambiguous,
}

/// Pairs the entries of two folders by name. An exact name pairs with the same name;
/// otherwise a name pairs case-insensitively only when it is the one name on each side
/// with its key. The rest is [`Match::Ambiguous`] when the other side has names with the
/// same key and [`Match::Alone`] when it has none.
fn pair(left: &[Entry], right: &[Entry]) -> (Vec<Match>, Vec<Match>) {
    let mut lm = vec![Match::Alone; left.len()];
    let mut rm = vec![Match::Alone; right.len()];
    let exact: HashMap<&[u16], usize> = right
        .iter()
        .enumerate()
        .rev() // the first of duplicate names wins (a listing has none)
        .map(|(j, e)| (&*e.name, j))
        .collect();
    for (i, e) in left.iter().enumerate() {
        if let Some(&j) = exact.get(&*e.name)
            && rm[j] == Match::Alone
        {
            lm[i] = Match::Pair(j);
            rm[j] = Match::Pair(i);
        }
    }
    // The usual case, two folders with the same names: the pass below only ever changes
    // an entry that is still alone, so its keys and groups need not be built at all.
    if !lm.contains(&Match::Alone) && !rm.contains(&Match::Alone) {
        return (lm, rm);
    }
    // Every name by key: (left indices, right indices).
    let mut groups: HashMap<Vec<u32>, (Vec<usize>, Vec<usize>)> = HashMap::new();
    for (i, e) in left.iter().enumerate() {
        groups.entry(name_key(&e.name)).or_default().0.push(i);
    }
    for (j, e) in right.iter().enumerate() {
        groups.entry(name_key(&e.name)).or_default().1.push(j);
    }
    for (ls, rs) in groups.values() {
        if let ([i], [j]) = (ls.as_slice(), rs.as_slice()) {
            if lm[*i] == Match::Alone {
                lm[*i] = Match::Pair(*j);
                rm[*j] = Match::Pair(*i);
            }
            continue;
        }
        for (mine, theirs, states) in [(ls, rs, &mut lm), (rs, ls, &mut rm)] {
            if theirs.is_empty() {
                continue;
            }
            for &k in mine {
                if states[k] == Match::Alone {
                    states[k] = Match::Ambiguous;
                }
            }
        }
    }
    (lm, rm)
}

/// One level: the entries of the two folders.
pub fn compare_level(left: &[Entry], right: &[Entry]) -> Level {
    let (lm, rm) = pair(left, right);
    let states = |mine: &[Entry], theirs: &[Entry], matches: &[Match]| {
        mine.iter()
            .zip(matches)
            .map(|(e, m)| {
                let state = match *m {
                    Match::Alone => CmpState::OnlyHere,
                    Match::Ambiguous => CmpState::Differs,
                    Match::Pair(j) => {
                        let o = &theirs[j];
                        match (e.is_dir(), o.is_dir()) {
                            (true, true) => CmpState::Pending,
                            (false, false) => file_state((e.size, e.mtime), (o.size, o.mtime)),
                            _ => CmpState::Differs,
                        }
                    }
                };
                (e.name.clone(), state)
            })
            .collect()
    };
    (states(left, right, &lm), states(right, left, &rm))
}

/// The folders [`compare_level`] marks [`CmpState::Pending`], as (left name, right name)
/// pairs: what to hand to [`dirs_same`]. Pairs exactly as `compare_level` does, so two
/// folders whose names differ only in case are never crossed.
pub fn pending_pairs(left: &[Entry], right: &[Entry]) -> Vec<NamePair> {
    let (lm, _) = pair(left, right);
    left.iter()
        .zip(lm)
        .filter_map(|(e, m)| match m {
            Match::Pair(j) if e.is_dir() && right[j].is_dir() => {
                Some((e.name.clone(), right[j].name.clone()))
            }
            _ => None,
        })
        .collect()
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
    /// No direction: same time and different size, or a file against a folder (left
    /// path); a name that matches several names on the other side only by case (its own
    /// side's path).
    pub differ: Vec<WPath>,
    /// Not compared: links, folders that could not be read. Also folders that could not
    /// be read inside a folder copied as a whole: its byte count leaves them out.
    pub skipped: Vec<WPath>,
    pub bytes_to_right: u64,
    pub bytes_to_left: u64,
}

impl TreeDiff {
    /// Nothing differs and nothing was skipped: the trees are known to be the same.
    pub fn is_same(&self) -> bool {
        self.only_left.is_empty()
            && self.only_right.is_empty()
            && self.newer_left.is_empty()
            && self.newer_right.is_empty()
            && self.differ.is_empty()
            && self.skipped.is_empty()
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

/// Reads a folder: its entries, or an HRESULT.
type Lister<'a> = &'a dyn Fn(&WPath) -> Result<Vec<Entry>, i32>;

/// The entries of a folder, read with [`enumerate`] (exact UTF-16 names, long paths).
fn list(dir: &WPath) -> Result<Vec<Entry>, i32> {
    let mut entries = Vec::new();
    enumerate(dir, &mut |e| {
        entries.push(e);
        true
    })?;
    Ok(entries)
}

/// Compares two folder trees. None when cancelled.
pub fn diff_tree(left: &WPath, right: &WPath, cancel: &AtomicBool) -> Option<TreeDiff> {
    diff_tree_with(left, right, cancel, &list)
}

/// Whether two folder trees hold the same files (Shift+F2 on a folder present on both
/// sides). Stops at the first difference and computes no sizes. A folder that cannot be
/// read, or a link inside, counts as a difference: nothing says it is the same. None when
/// cancelled.
pub fn dirs_same(left: &WPath, right: &WPath, cancel: &AtomicBool) -> Option<bool> {
    dirs_same_with(left, right, cancel, &list)
}

fn dirs_same_with(left: &WPath, right: &WPath, cancel: &AtomicBool, list: Lister) -> Option<bool> {
    let mut work = vec![(left.clone(), right.clone())];
    while let Some((left, right)) = work.pop() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let (Ok(l), Ok(r)) = (list(&left), list(&right)) else {
            return Some(false);
        };
        if l.len() != r.len() {
            return Some(false);
        }
        // Pairs are one to one: with equal counts, every left entry paired means every
        // right one is too.
        let (lm, _) = pair(&l, &r);
        for (it, m) in l.iter().zip(lm) {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let Match::Pair(j) = m else {
                return Some(false);
            };
            let o = &r[j];
            if it.is_link() || o.is_link() {
                return Some(false);
            }
            match (it.is_dir(), o.is_dir()) {
                (true, true) => work.push((left.join(&it.name), right.join(&o.name))),
                (false, false) => {
                    if file_state((it.size, it.mtime), (o.size, o.mtime)) != CmpState::Same {
                        return Some(false);
                    }
                }
                _ => return Some(false),
            }
        }
    }
    Some(true)
}

/// Total size of the files under a folder (links not followed). Folders that cannot be
/// read go to `unread`. None when cancelled.
fn tree_size(
    dir: &WPath,
    cancel: &AtomicBool,
    list: Lister,
    unread: &mut Vec<WPath>,
) -> Option<u64> {
    let mut total = 0;
    let mut work = vec![dir.clone()];
    while let Some(dir) = work.pop() {
        let Ok(entries) = list(&dir) else {
            unread.push(dir);
            continue;
        };
        for it in entries {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            if it.is_link() {
                continue;
            }
            if it.is_dir() {
                work.push(dir.join(&it.name));
            } else {
                total += it.size;
            }
        }
    }
    Some(total)
}

fn diff_tree_with(
    left: &WPath,
    right: &WPath,
    cancel: &AtomicBool,
    list: Lister,
) -> Option<TreeDiff> {
    let mut d = TreeDiff::default();
    let mut work = vec![(left.clone(), right.clone())];
    while let Some((left, right)) = work.pop() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let l = match list(&left) {
            Ok(l) => l,
            Err(_) => {
                d.skipped.push(left);
                continue;
            }
        };
        let r = match list(&right) {
            Ok(r) => r,
            Err(_) => {
                d.skipped.push(right);
                continue;
            }
        };
        let (lm, rm) = pair(&l, &r);
        for (it, m) in l.iter().zip(lm) {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let lp = left.join(&it.name);
            let o = match m {
                Match::Pair(j) => &r[j],
                _ if it.is_link() => {
                    d.skipped.push(lp);
                    continue;
                }
                Match::Ambiguous => {
                    d.differ.push(lp);
                    continue;
                }
                Match::Alone => {
                    d.bytes_to_right += if it.is_dir() {
                        tree_size(&lp, cancel, list, &mut d.skipped)?
                    } else {
                        it.size
                    };
                    d.only_left.push(lp);
                    continue;
                }
            };
            let rp = right.join(&o.name);
            if it.is_link() || o.is_link() {
                d.skipped.push(if it.is_link() { lp } else { rp });
                continue;
            }
            match (it.is_dir(), o.is_dir()) {
                (true, true) => work.push((lp, rp)),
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
        for (o, m) in r.iter().zip(rm) {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let rp = right.join(&o.name);
            match m {
                Match::Pair(_) => {}
                _ if o.is_link() => d.skipped.push(rp),
                Match::Ambiguous => d.differ.push(rp),
                Match::Alone => {
                    d.bytes_to_left += if o.is_dir() {
                        tree_size(&rp, cancel, list, &mut d.skipped)?
                    } else {
                        o.size
                    };
                    d.only_right.push(rp);
                }
            }
        }
    }
    Some(d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::{ATTR_DIRECTORY, ATTR_REPARSE_POINT};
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

    #[test]
    fn one_hour_apart_with_equal_sizes_is_same() {
        // FAT32 stores local time: after a DST change every time is off by one hour.
        let t = 10_000 * SEC;
        assert_eq!(file_state((7, t), (7, t + 3600 * SEC)), CmpState::Same);
        assert_eq!(file_state((7, t + 3600 * SEC), (7, t)), CmpState::Same);
        assert_eq!(file_state((7, t), (7, t + 3602 * SEC)), CmpState::Same);
        assert_eq!(file_state((7, t + 3598 * SEC), (7, t)), CmpState::Same);
        // Outside the tolerance, or another size: a real difference.
        assert_eq!(file_state((7, t), (7, t + 3603 * SEC)), CmpState::Older);
        assert_eq!(file_state((7, t + 3597 * SEC), (7, t)), CmpState::Newer);
        assert_eq!(file_state((7, t), (8, t + 3600 * SEC)), CmpState::Older);
        assert_eq!(file_state((7, t), (7, t + 7200 * SEC)), CmpState::Older);
    }

    #[test]
    fn names_differing_only_in_case_are_kept_apart() {
        // Case-sensitive folders (WSL, git) on both sides: exact names pair up.
        let left = [file("Makefile", 1, 100), file("makefile", 2, 200)];
        let right = [file("makefile", 2, 200), file("Makefile", 1, 100)];
        let (l, r) = compare_level(&left, &right);
        assert_eq!(st(&l, "Makefile"), Some(CmpState::Same));
        assert_eq!(st(&l, "makefile"), Some(CmpState::Same));
        assert_eq!(st(&r, "Makefile"), Some(CmpState::Same));
        assert_eq!(st(&r, "makefile"), Some(CmpState::Same));

        // One side has both, the other one of them: the exact pair is compared, the
        // extra name matches nothing for sure and is reported, not dropped.
        let right = [file("Makefile", 1, 100)];
        let (l, r) = compare_level(&left, &right);
        assert_eq!(st(&l, "Makefile"), Some(CmpState::Same));
        assert_eq!(st(&l, "makefile"), Some(CmpState::Differs));
        assert_eq!(st(&r, "Makefile"), Some(CmpState::Same));

        // No exact match and several candidates: nothing is paired by guess.
        let right = [file("MAKEFILE", 1, 100)];
        let (l, r) = compare_level(&left, &right);
        assert_eq!(st(&l, "Makefile"), Some(CmpState::Differs));
        assert_eq!(st(&l, "makefile"), Some(CmpState::Differs));
        assert_eq!(st(&r, "MAKEFILE"), Some(CmpState::Differs));

        // Nothing of that name on the other side: both are there only.
        let (l, _) = compare_level(&left, &[]);
        assert_eq!(st(&l, "Makefile"), Some(CmpState::OnlyHere));
        assert_eq!(st(&l, "makefile"), Some(CmpState::OnlyHere));
        assert_eq!(l.len(), 2);
    }

    #[test]
    fn pending_pairs_follow_exact_names() {
        let left = [dir("Src"), dir("src"), dir("Docs"), file("x", 1, 1)];
        let right = [dir("src"), dir("Src"), dir("DOCS"), file("x", 1, 1)];
        let mut pairs = pending_pairs(&left, &right);
        pairs.sort();
        let b = |s: &str| w(s).into_boxed_slice();
        assert_eq!(
            pairs,
            vec![
                (b("Docs"), b("DOCS")),
                (b("Src"), b("Src")),
                (b("src"), b("src"))
            ]
        );
    }

    /// A lister over made-up folders: path text -> entries (missing paths fail).
    fn fake(tree: Vec<(String, Vec<Entry>)>) -> impl Fn(&WPath) -> Result<Vec<Entry>, i32> {
        move |p: &WPath| {
            let p = p.to_string();
            tree.iter()
                .find(|(k, _)| *k == p)
                .map(|(_, v)| v.clone())
                .ok_or(0x8007_0005_u32 as i32) // E_ACCESSDENIED
        }
    }

    fn tagged(mut e: Entry, tag: u32) -> Entry {
        e.attrs |= ATTR_REPARSE_POINT;
        e.reparse_tag = tag;
        e
    }

    const CLOUD: u32 = 0x9000_601A; // IO_REPARSE_TAG_CLOUD_6 (OneDrive)
    const DEDUP: u32 = 0x8000_0013; // IO_REPARSE_TAG_DEDUP
    const JUNCTION: u32 = 0xA000_0003; // IO_REPARSE_TAG_MOUNT_POINT

    #[test]
    fn cloud_and_dedup_files_are_compared_not_skipped() {
        let p = |s: &str| WPath::parse(s).unwrap();
        let list = fake(vec![
            (
                r"C:\L".into(),
                vec![
                    tagged(file("cloud.txt", 5, 100), CLOUD),
                    tagged(file("dedup.bin", 9, 300), DEDUP),
                    tagged(dir("OneDrive"), CLOUD),
                ],
            ),
            (
                r"C:\R".into(),
                vec![
                    file("cloud.txt", 5, 100),
                    tagged(file("dedup.bin", 9, 100), DEDUP),
                    dir("OneDrive"),
                ],
            ),
            (r"C:\L\OneDrive".into(), vec![file("a.txt", 1, 1)]),
            (r"C:\R\OneDrive".into(), vec![file("a.txt", 1, 1)]),
        ]);
        let no = AtomicBool::new(false);
        let d = diff_tree_with(&p(r"C:\L"), &p(r"C:\R"), &no, &list).unwrap();
        assert!(d.skipped.is_empty(), "{d:?}");
        assert_eq!(d.newer_left, vec![p(r"C:\L\dedup.bin")]);
        assert_eq!(
            dirs_same_with(&p(r"C:\L\OneDrive"), &p(r"C:\R\OneDrive"), &no, &list),
            Some(true)
        );

        // A junction is a link: skipped, and the result does not claim "same".
        let list = fake(vec![
            (r"C:\L".into(), vec![tagged(dir("j"), JUNCTION)]),
            (r"C:\R".into(), vec![]),
        ]);
        let d = diff_tree_with(&p(r"C:\L"), &p(r"C:\R"), &no, &list).unwrap();
        assert_eq!(d.skipped, vec![p(r"C:\L\j")]);
        assert!(!d.is_same());
    }

    #[test]
    fn unreadable_folder_under_a_new_folder_is_reported() {
        let p = |s: &str| WPath::parse(s).unwrap();
        let list = fake(vec![
            (r"C:\L".into(), vec![dir("new")]),
            (r"C:\R".into(), vec![]),
            (r"C:\L\new".into(), vec![file("a", 4, 1), dir("locked")]),
        ]);
        let d = diff_tree_with(&p(r"C:\L"), &p(r"C:\R"), &AtomicBool::new(false), &list).unwrap();
        assert_eq!(d.only_left, vec![p(r"C:\L\new")]);
        assert_eq!(d.bytes_to_right, 4);
        assert_eq!(d.skipped, vec![p(r"C:\L\new\locked")]);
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
        assert!(
            !d.is_same(),
            "a skipped item is not known to be the same: {d:?}"
        );
    }

    /// Sets a file's modification time, `secs` after an arbitrary base time.
    fn set_time(p: &Path, secs: u64) {
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + secs);
        std::fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    /// Makes an empty folder case-sensitive; false when this system cannot.
    fn case_sensitive(dir: &Path) -> bool {
        std::process::Command::new("fsutil.exe")
            .args(["file", "setCaseSensitiveInfo"])
            .arg(dir)
            .arg("enable")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[test]
    fn case_sensitive_folders_compare_every_name() {
        let t = Tmp::new("casesens");
        let (l, r) = (t.dir("L"), t.dir("R"));
        if !case_sensitive(&l) || !case_sensitive(&r) {
            eprintln!("skipped: per-folder case sensitivity is not available");
            return;
        }
        t.file("L/Makefile", b"AAAA", 10);
        t.file("R/Makefile", b"AAAA", 10);
        t.file("L/makefile", b"b", 50);
        t.file("R/makefile", b"bbbbbbb", 10);
        let d = diff_tree(&t.w("L"), &t.w("R"), &AtomicBool::new(false)).unwrap();
        assert_eq!(d.newer_left, vec![t.w("L\\makefile")], "{d:?}");
        assert_eq!(d.bytes_to_right, 1);
        assert!(d.only_left.is_empty() && d.only_right.is_empty(), "{d:?}");
        assert!(d.differ.is_empty() && d.skipped.is_empty(), "{d:?}");
        assert_eq!(
            dirs_same(&t.w("L"), &t.w("R"), &AtomicBool::new(false)),
            Some(false)
        );
    }

    #[test]
    fn names_with_unpaired_surrogates_are_read() {
        use std::os::windows::ffi::OsStringExt;
        let t = Tmp::new("surrogate");
        let odd = std::ffi::OsString::from_wide(&[b'd' as u16, 0xD800, b'x' as u16]);
        for side in ["L", "R"] {
            let p = t.0.join(side).join(&odd).join("x.txt");
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"x").unwrap();
            set_time(&p, 10);
        }
        let no = AtomicBool::new(false);
        let d = diff_tree(&t.w("L"), &t.w("R"), &no).unwrap();
        assert!(d.skipped.is_empty(), "{d:?}");
        assert!(d.is_same(), "{d:?}");
        assert_eq!(dirs_same(&t.w("L"), &t.w("R"), &no), Some(true));
    }

    #[test]
    fn long_paths_are_read() {
        let t = Tmp::new("long");
        let deep: String = (0..30)
            .map(|i| format!("folder-{i:02}-xxxxxxxx\\"))
            .collect();
        t.file(&format!("L\\{deep}a.txt"), b"a", 10);
        t.file(&format!("R\\{deep}a.txt"), b"a", 10);
        t.file(&format!("L\\{deep}b.txt"), b"bb", 10);
        assert!(t.0.join(&deep).as_os_str().len() > 300);
        let d = diff_tree(&t.w("L"), &t.w("R"), &AtomicBool::new(false)).unwrap();
        assert!(d.skipped.is_empty(), "{d:?}");
        assert_eq!(d.only_left.len(), 1, "{d:?}");
        assert_eq!(d.bytes_to_right, 2);
    }

    #[test]
    fn unreadable_folder_is_reported_not_counted_as_empty() {
        let t = Tmp::new("acl");
        t.file("L/new/a.txt", b"aaaa", 10);
        t.file("L/new/locked/big.bin", &[0u8; 1000], 10);
        t.dir("R");
        let locked = t.0.join("L").join("new").join("locked");
        let icacls = |args: &[&str]| {
            std::process::Command::new("icacls")
                .arg(&locked)
                .args(args)
                .output()
                .is_ok_and(|o| o.status.success())
        };
        // Everyone: deny listing the folder.
        if !icacls(&["/deny", "*S-1-1-0:(RD)"]) {
            eprintln!("skipped: icacls failed");
            return;
        }
        let d = diff_tree(&t.w("L"), &t.w("R"), &AtomicBool::new(false));
        icacls(&["/remove:d", "*S-1-1-0"]);
        let d = d.unwrap();
        assert_eq!(d.only_left, vec![t.w("L\\new")]);
        assert_eq!(d.skipped, vec![t.w("L\\new\\locked")], "{d:?}");
        assert_eq!(d.bytes_to_right, 4);
    }

    #[test]
    fn deep_trees_do_not_overflow_the_stack() {
        // In memory: thousands of nested folders on disk take half a minute to make.
        // C:\L\a\a\...\a and C:\R\a\a\...\a end in the same x; C:\L\b\...\b only on the
        // left, ending in y.
        const DEPTH: usize = 3000;
        let list = |p: &WPath| -> Result<Vec<Entry>, i32> {
            let s = p.as_wide();
            let level = s.iter().filter(|&&c| c == b'\\' as u16).count() - 1;
            Ok(if level == 0 {
                if s[3] == b'L' as u16 {
                    vec![dir("a"), dir("b")]
                } else {
                    vec![dir("a")]
                }
            } else if level < DEPTH {
                vec![dir(&String::from_utf16_lossy(&s[s.len() - 1..]))]
            } else if s[s.len() - 1] == b'a' as u16 {
                vec![file("x", 1, 10)]
            } else {
                vec![file("y", 3, 10)]
            })
        };
        let p = |s: &str| WPath::parse(s).unwrap();
        // A small stack: recursion one frame per level would overflow it (it did, on
        // disk, before the walk used an explicit stack).
        let worker = std::thread::Builder::new()
            .stack_size(256 << 10)
            .spawn(move || {
                let no = AtomicBool::new(false);
                (
                    diff_tree_with(&p(r"C:\L"), &p(r"C:\R"), &no, &list),
                    dirs_same_with(&p(r"C:\L\a"), &p(r"C:\R\a"), &no, &list),
                )
            })
            .unwrap();
        let (d, same) = worker.join().unwrap();
        let d = d.unwrap();
        assert_eq!(d.only_left, vec![WPath::parse(r"C:\L\b").unwrap()]);
        assert_eq!(d.bytes_to_right, 3);
        assert!(d.skipped.is_empty() && d.differ.is_empty(), "{d:?}");
        assert_eq!(same, Some(true));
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
