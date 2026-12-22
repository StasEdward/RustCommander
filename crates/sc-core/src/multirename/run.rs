//! Renames items of one folder in an order that works: an item waits for the one that has its
//! new name, and a ring (`a` to `b`, `b` to `a`) goes through a temporary name.

use super::key;
use crate::path::WPath;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
use windows::core::PCWSTR;

const E_ALREADY_EXISTS: i32 = 0x8007_00B7_u32 as i32;
const MAX_NAME: usize = 255;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pair {
    pub old: Vec<u16>,
    pub new: Vec<u16>,
}

/// What became of a pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fate {
    Done,
    /// It has its old name; the HRESULT says why.
    Failed(i32),
    /// Cancelled before its turn.
    Skipped,
    /// In a ring that could neither be finished nor taken back: it is called `temp` now.
    Left {
        hr: i32,
        temp: Vec<u16>,
    },
}

/// Never replaces anything: Windows refuses a name that is there.
fn rename(folder: &WPath, from: &[u16], to: &[u16]) -> Result<(), i32> {
    let (f, t) = (
        folder.join(from).to_extended(),
        folder.join(to).to_extended(),
    );
    // SAFETY: both are NUL-terminated UTF-16 paths that outlive the call.
    unsafe { MoveFileExW(PCWSTR(f.as_ptr()), PCWSTR(t.as_ptr()), MOVE_FILE_FLAGS(0)) }
        .map_err(|e| e.code().0)
}

/// `name`, as much of it as there is room for, and `end`.
fn temp_name(name: &[u16], end: &[u16]) -> Vec<u16> {
    let mut keep = name.len().min(MAX_NAME - end.len());
    // Not the first half of a character alone.
    if keep < name.len() && keep > 0 && (0xD800..0xDC00).contains(&name[keep - 1]) {
        keep -= 1;
    }
    [&name[..keep], end].concat()
}

/// Gives `name` a temporary name, which it returns.
fn set_aside(folder: &WPath, name: &[u16]) -> Result<Vec<u16>, i32> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let mut last = E_ALREADY_EXISTS;
    for _ in 0..100 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let end: Vec<u16> = format!(".rc-ren-{}-{n}", std::process::id())
            .encode_utf16()
            .collect();
        let temp = temp_name(name, &end);
        match rename(folder, name, &temp) {
            Ok(()) => return Ok(temp),
            Err(E_ALREADY_EXISTS) => {}
            Err(hr) => {
                last = hr;
                break;
            }
        }
    }
    Err(last)
}

/// Renames `pairs` in `folder`; the fate of each, in their order. `progress` gets the number
/// of pairs dealt with. `cancel` skips the ones not begun; a ring is finished.
pub fn run(
    folder: &WPath,
    pairs: &[Pair],
    cancel: &AtomicBool,
    progress: &dyn Fn(usize),
) -> Vec<Fate> {
    let holder: HashMap<Vec<u16>, usize> = pairs
        .iter()
        .enumerate()
        .map(|(i, p)| (key(&p.old), i))
        .collect();
    // The pair that has the new name of this one, and must go first.
    let waits_for = |i: usize| holder.get(&key(&pairs[i].new)).copied().filter(|&j| j != i);
    let mut fates: Vec<Option<Fate>> = vec![None; pairs.len()];
    let mut done = 0;
    // Where a pair is in `path`, for the walk with this number.
    let mut place: Vec<(usize, usize)> = vec![(usize::MAX, 0); pairs.len()];
    for start in 0..pairs.len() {
        let mut path = Vec::new();
        let mut next = Some(start);
        let mut ring = None;
        while let Some(i) = next.filter(|&i| fates[i].is_none()) {
            if place[i].0 == start {
                ring = Some(place[i].1);
                break;
            }
            place[i] = (start, path.len());
            path.push(i);
            next = waits_for(i);
        }
        if let Some(at) = ring {
            let ring = path.split_off(at);
            if cancel.load(Ordering::Relaxed) {
                ring.iter().for_each(|&i| fates[i] = Some(Fate::Skipped));
            } else {
                turn(folder, pairs, &ring, &mut fates);
                done += ring.len();
                progress(done);
            }
        }
        for &i in path.iter().rev() {
            fates[i] = Some(if cancel.load(Ordering::Relaxed) {
                Fate::Skipped
            } else {
                let result = rename(folder, &pairs[i].old, &pairs[i].new);
                done += 1;
                progress(done);
                result.map_or_else(Fate::Failed, |()| Fate::Done)
            });
        }
    }
    fates
        .into_iter()
        .map(|f| f.unwrap_or(Fate::Skipped))
        .collect()
}

/// Renames a ring, in which each one waits for the next and the last for the first: all of it
/// or, if one fails, nothing.
fn turn(folder: &WPath, pairs: &[Pair], ring: &[usize], fates: &mut [Option<Fate>]) {
    let Some((&first, rest)) = ring.split_first() else {
        return;
    };
    // The pair at fault says why; the others, that their names were not free.
    let mut fail = |at: usize, hr: i32| {
        for &i in ring {
            fates[i] = Some(Fate::Failed(if i == at { hr } else { E_ALREADY_EXISTS }));
        }
    };
    let temp = match set_aside(folder, &pairs[first].old) {
        Ok(temp) => temp,
        Err(hr) => return fail(first, hr),
    };
    let mut turned = Vec::new();
    let mut fault = None;
    for &i in rest.iter().rev() {
        match rename(folder, &pairs[i].old, &pairs[i].new) {
            Ok(()) => turned.push(i),
            Err(hr) => {
                fault = Some((i, hr));
                break;
            }
        }
    }
    if fault.is_none() {
        match rename(folder, &temp, &pairs[first].new) {
            Ok(()) => {
                ring.iter().for_each(|&i| fates[i] = Some(Fate::Done));
                return;
            }
            Err(hr) => fault = Some((first, hr)),
        }
    }
    let Some((at, hr)) = fault else { return };
    fail(at, hr);
    // Back again, the last one first. One that will not go keeps its new name.
    for &i in turned.iter().rev() {
        if rename(folder, &pairs[i].new, &pairs[i].old).is_err() {
            fates[i] = Some(Fate::Done);
        }
    }
    if let Err(hr) = rename(folder, &temp, &pairs[first].old) {
        fates[first] = Some(Fate::Left { hr, temp });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_temporary_name_does_not_split_a_character() {
        let end: Vec<u16> = ".rc-ren-1-1".encode_utf16().collect();
        let mut name = vec![u16::from(b'x'); MAX_NAME - end.len() - 1];
        name.extend("😀 and more".encode_utf16());
        let temp = temp_name(&name, &end);
        assert_eq!(temp.len(), MAX_NAME - 1);
        assert!(String::from_utf16(&temp).unwrap().ends_with("x.rc-ren-1-1"));
        let short: Vec<u16> = "a😀".encode_utf16().collect();
        let temp = temp_name(&short, &end);
        assert_eq!(String::from_utf16(&temp).unwrap(), "a😀.rc-ren-1-1");
    }
    use std::cell::Cell;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;

    struct Tmp(std::path::PathBuf);

    impl Tmp {
        /// A folder with `files`, each holding its name.
        fn new(what: &str, files: &[&str]) -> Tmp {
            let d = std::env::temp_dir().join(format!("sc-mren-{what}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            for f in files {
                std::fs::write(d.join(f), f).unwrap();
            }
            Tmp(d)
        }

        fn path(&self) -> WPath {
            WPath::parse(self.0.to_str().unwrap()).unwrap()
        }

        /// `name = content` of everything in the folder, sorted.
        fn shown(&self) -> Vec<String> {
            shown(&self.0)
        }

        fn run(&self, pairs: &[(&str, &str)]) -> Vec<Fate> {
            run(
                &self.path(),
                &self::pairs(pairs),
                &AtomicBool::new(false),
                &|_| (),
            )
        }

        /// Nobody can rename the file while this lives.
        fn lock(&self, name: &str) -> std::fs::File {
            let mut o = std::fs::OpenOptions::new();
            o.read(true).share_mode(0).open(self.0.join(name)).unwrap()
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn shown(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                let name = e.file_name().into_string().unwrap();
                match std::fs::read_to_string(e.path()) {
                    Ok(text) => format!("{name} = {text}"),
                    Err(_) => name,
                }
            })
            .collect();
        v.sort();
        v
    }

    fn pairs(p: &[(&str, &str)]) -> Vec<Pair> {
        let w = |s: &str| s.encode_utf16().collect();
        p.iter()
            .map(|p| Pair {
                old: w(p.0),
                new: w(p.1),
            })
            .collect()
    }

    const EXISTS: Fate = Fate::Failed(0x8007_00B7_u32 as i32);
    const LOCKED: Fate = Fate::Failed(0x8007_0020_u32 as i32);

    #[test]
    fn a_chain_in_any_order() {
        for order in [[0, 1, 2], [2, 1, 0], [1, 0, 2]] {
            let t = Tmp::new("chain", &["1", "2", "3"]);
            let all = [("1", "2"), ("2", "3"), ("3", "4")];
            let fates = t.run(&order.map(|i| all[i]));
            assert_eq!(fates, [Fate::Done, Fate::Done, Fate::Done]);
            assert_eq!(t.shown(), ["2 = 1", "3 = 2", "4 = 3"]);
        }
    }

    #[test]
    fn rings() {
        let t = Tmp::new("ring", &["a", "b", "x", "y", "z"]);
        let fates = t.run(&[("a", "b"), ("x", "y"), ("b", "a"), ("y", "z"), ("z", "x")]);
        assert_eq!(fates, vec![Fate::Done; 5]);
        assert_eq!(t.shown(), ["a = b", "b = a", "x = z", "y = x", "z = y"]);
    }

    #[test]
    fn only_the_case_changes() {
        let t = Tmp::new("case", &["a.txt"]);
        std::fs::create_dir(t.0.join("dir")).unwrap();
        let fates = t.run(&[("a.txt", "A.TXT"), ("dir", "DIR")]);
        assert_eq!(fates, [Fate::Done, Fate::Done]);
        assert_eq!(t.shown(), ["A.TXT = a.txt", "DIR"]);
    }

    #[test]
    fn nothing_is_overwritten() {
        let t = Tmp::new("over", &["a", "b"]);
        assert_eq!(t.run(&[("a", "B")]), [EXISTS]);
        assert_eq!(t.shown(), ["a = a", "b = b"]);
    }

    #[test]
    fn a_failure_leaves_the_rest() {
        let t = Tmp::new("fail", &["a", "x", "z"]);
        let lock = t.lock("x");
        let fates = t.run(&[("a", "1"), ("x", "2"), ("z", "3")]);
        assert_eq!(fates, [Fate::Done, LOCKED, Fate::Done]);
        drop(lock);
        assert_eq!(t.shown(), ["1 = a", "3 = z", "x = x"]);
    }

    #[test]
    fn a_chain_stops_behind_a_failure() {
        let t = Tmp::new("chainfail", &["1", "2", "3"]);
        let lock = t.lock("2");
        let fates = t.run(&[("1", "2"), ("2", "3"), ("3", "4")]);
        assert_eq!(fates, [EXISTS, LOCKED, Fate::Done]);
        drop(lock);
        assert_eq!(t.shown(), ["1 = 1", "2 = 2", "4 = 3"]);
    }

    #[test]
    fn a_locked_file_in_a_ring_goes_back() {
        for locked in ["a", "b", "c"] {
            let t = Tmp::new("ringfail", &["a", "b", "c"]);
            let lock = t.lock(locked);
            let fates = t.run(&[("a", "b"), ("b", "c"), ("c", "a")]);
            assert!(
                fates.iter().all(|f| matches!(f, Fate::Failed(_))),
                "{locked}: {fates:?}"
            );
            assert!(fates.contains(&LOCKED));
            drop(lock);
            assert_eq!(t.shown(), ["a = a", "b = b", "c = c"], "{locked}");
        }
    }

    #[test]
    fn cancel_skips_the_rest() {
        let t = Tmp::new("cancel", &["a", "b", "c", "x", "y"]);
        let cancel = AtomicBool::new(false);
        let seen = Cell::new(0);
        let progress = |n| {
            seen.set(n);
            cancel.store(true, Ordering::Relaxed);
        };
        // A ring once begun is finished.
        let all = [("x", "y"), ("y", "x"), ("a", "1"), ("b", "2")];
        let fates = run(&t.path(), &pairs(&all), &cancel, &progress);
        assert_eq!(
            fates,
            [Fate::Done, Fate::Done, Fate::Skipped, Fate::Skipped]
        );
        assert_eq!(seen.get(), 2);
        assert_eq!(t.shown(), ["a = a", "b = b", "c = c", "x = y", "y = x"]);
    }

    #[test]
    fn undo_takes_back_what_was_done() {
        let t = Tmp::new("undo", &["1", "2", "a", "b", "x"]);
        let before = t.shown();
        let all = [("1", "2"), ("2", "3"), ("a", "b"), ("b", "a"), ("x", "y")];
        let lock = t.lock("x");
        let fates = t.run(&all);
        drop(lock);
        assert_ne!(t.shown(), before);
        let back: Vec<Pair> = pairs(&all)
            .into_iter()
            .zip(&fates)
            .filter(|(_, f)| **f == Fate::Done)
            .map(|(p, _)| Pair {
                old: p.new,
                new: p.old,
            })
            .collect();
        assert_eq!(back.len(), 4);
        let fates = run(&t.path(), &back, &AtomicBool::new(false), &|_| ());
        assert_eq!(fates, vec![Fate::Done; 4]);
        assert_eq!(t.shown(), before);
    }

    #[test]
    fn long_and_read_only() {
        let t = Tmp::new("long", &["ro"]);
        let mut perm = std::fs::metadata(t.0.join("ro")).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(t.0.join("ro"), perm).unwrap();
        // In a ring: the temporary name of a name of full length has to fit, too.
        let (long, other) = ("l".repeat(250), "m".repeat(255));
        let deep = WPath::parse(&format!("{}\\{}", t.path(), "d".repeat(100))).unwrap();
        std::fs::create_dir(deep.to_extended_os()).unwrap();
        for n in [&long, &other] {
            let n: Vec<u16> = n.encode_utf16().collect();
            std::fs::write(deep.join(&n).to_extended_os(), "x").unwrap();
        }
        let all = pairs(&[(&long, &other), (&other, &long)]);
        let fates = run(&deep, &all, &AtomicBool::new(false), &|_| ());
        assert_eq!(fates, [Fate::Done, Fate::Done]);
        assert_eq!(t.run(&[("ro", "rw")]), [Fate::Done]);
        #[allow(clippy::permissions_set_readonly_false)]
        {
            let mut perm = std::fs::metadata(t.0.join("rw")).unwrap().permissions();
            perm.set_readonly(false);
            std::fs::set_permissions(t.0.join("rw"), perm).unwrap();
        }
        std::fs::remove_dir_all(deep.to_extended_os()).unwrap();
    }

    #[test]
    fn a_long_chain() {
        let names: Vec<String> = (0..=2000).map(|i| format!("n{i}")).collect();
        let files: Vec<&str> = names[..2000].iter().map(|n| &n[..]).collect();
        let t = Tmp::new("many", &files);
        let all: Vec<(&str, &str)> = names.windows(2).map(|w| (&w[0][..], &w[1][..])).collect();
        assert_eq!(t.run(&all), vec![Fate::Done; 2000]);
        assert_eq!(std::fs::read_to_string(t.0.join("n2000")).unwrap(), "n1999");
    }
}
