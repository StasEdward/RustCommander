//! Scan: expands the selected sources into a flat copy plan.

use super::Target;
use crate::archive::{ArchiveIndex, LinkKind};
use crate::entry::{ATTR_DIRECTORY, ATTR_REPARSE_POINT};
use crate::listing::enumerate;
use crate::mask::MaskSet;
use crate::path::WPath;
use std::collections::HashMap;
use std::os::windows::fs::MetadataExt;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanDir {
    pub source: WPath,
    pub target: WPath,
    pub attrs: u32,
    pub mtime: u64,
    /// A planned file lives in this folder or below it.
    pub has_files: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanFile {
    pub source: WPath,
    pub target: WPath,
    pub size: u64,
    pub mtime: u64,
    pub attrs: u32,
    /// A file symbolic link: copied as a link, not through it.
    pub is_link: bool,
    /// Index into `Plan::dirs` of the parent folder; `None` for top-level files.
    pub dir_index: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Creation order: a parent comes before its children.
    pub dirs: Vec<PlanDir>,
    pub files: Vec<PlanFile>,
    /// Folder links found below the selected items; they are not copied.
    pub links_skipped: Vec<WPath>,
    /// Selected items that could not be looked at (gone, say) and folders that could not
    /// be listed (access denied, a dangling link), with the HRESULT. Everything else is
    /// planned; a folder listed here is in `dirs` with nothing planned below it.
    pub unreadable: Vec<(WPath, i32)>,
    pub bytes: u64,
}

/// How many selected items of one folder make it cheaper to list the folder once than to
/// look at each of them: a listing costs a fraction of a microsecond an entry, a look at
/// one file tens of microseconds, so this pays off unless the folder holds a hundred times
/// more than was selected in it.
pub(crate) const LIST_FROM: usize = 512;

/// The listing entries of the selected files, found in one listing of each folder that
/// `LIST_FROM` or more of them are in, by the index of the item in `sources`. Folders and
/// what is not found are left to be looked at one by one.
pub(crate) fn listed_files(sources: &[WPath], from: usize) -> HashMap<usize, crate::entry::Entry> {
    let mut by_parent: HashMap<WPath, HashMap<Vec<u16>, usize>> = HashMap::new();
    for (k, s) in sources.iter().enumerate() {
        if let Some((parent, name)) = s.parent() {
            by_parent.entry(parent).or_default().insert(name, k);
        }
    }
    let mut found = HashMap::new();
    for (parent, names) in by_parent.into_iter().filter(|(_, n)| n.len() >= from) {
        let _ = enumerate(&parent, &mut |e| {
            if !e.is_dir()
                && let Some(&k) = names.get(&*e.name)
            {
                found.insert(k, e);
            }
            true
        });
    }
    found
}

/// What a look at a selected item found, as the listing of its folder or
/// `symlink_metadata` tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Facts {
    pub attrs: u32,
    pub size: u64,
    /// FILETIME ticks.
    pub mtime: u64,
    /// A link (a name-surrogate reparse point: symbolic link, junction), not followed.
    pub link: bool,
}

impl Facts {
    pub(crate) fn is_dir(&self) -> bool {
        self.attrs & ATTR_DIRECTORY != 0
    }

    fn of_entry(e: &crate::entry::Entry) -> Facts {
        Facts {
            attrs: e.attrs,
            size: e.size,
            mtime: e.mtime,
            link: e.is_link(),
        }
    }
}

/// The selected items of a job, each looked at once, for every step before its files are
/// done (which items are outermost, which are folder links, which can be renamed whole,
/// the plan). Each step looked at every item for itself before: two to four opens of
/// each, tens of microseconds apiece, for every one of thousands of marked files.
#[derive(Default)]
pub(crate) struct SourceFacts(HashMap<WPath, Result<Facts, i32>>);

#[cfg(test)]
thread_local! {
    /// Paths looked at one by one (`look_one`), for tests that count looks. The tests
    /// that run a job read it from the job's thread through `LOOKED_ALL`.
    static LOOKED: std::cell::RefCell<Vec<WPath>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Every path looked at one by one, by any thread (tests only).
#[cfg(test)]
pub(crate) static LOOKED_ALL: std::sync::Mutex<Vec<WPath>> = std::sync::Mutex::new(Vec::new());

/// One item looked at by itself. `\\?\` like the rest of the engine: the plain form would
/// lose a trailing dot.
fn look_one(path: &WPath) -> Result<Facts, i32> {
    #[cfg(test)]
    {
        LOOKED.with(|l| l.borrow_mut().push(path.clone()));
        LOOKED_ALL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(path.clone());
    }
    let md = std::fs::symlink_metadata(path.to_extended_os()).map_err(|e| hresult(&e))?;
    let attrs = md.file_attributes();
    Ok(Facts {
        attrs,
        size: md.len(),
        mtime: md.last_write_time(),
        link: attrs & ATTR_REPARSE_POINT != 0 && md.file_type().is_symlink(),
    })
}

impl SourceFacts {
    /// Looks at `sources`: the files of a folder `from` or more of them are in, from one
    /// listing of it; every other item by itself.
    pub(crate) fn look(sources: &[WPath], from: usize) -> SourceFacts {
        let listed = listed_files(sources, from);
        let facts = sources
            .iter()
            .enumerate()
            .map(|(k, s)| {
                let found = match listed.get(&k) {
                    Some(e) => Ok(Facts::of_entry(e)),
                    None => look_one(s),
                };
                (s.clone(), found)
            })
            .collect();
        SourceFacts(facts)
    }

    /// What `path` is: as it was looked at, or looked at now if it was not.
    pub(crate) fn of(&self, path: &WPath) -> Result<Facts, i32> {
        match self.0.get(path) {
            Some(found) => *found,
            None => look_one(path),
        }
    }
}

/// Never fails as a whole: what cannot be read goes to [`Plan::unreadable`].
pub fn scan(sources: &[WPath], target: &Target, mask: &MaskSet, cancel: &AtomicBool) -> Plan {
    scan_looked(
        sources,
        target,
        mask,
        cancel,
        &SourceFacts::look(sources, LIST_FROM),
    )
}

/// `scan` of items already looked at.
pub(crate) fn scan_looked(
    sources: &[WPath],
    target: &Target,
    mask: &MaskSet,
    cancel: &AtomicBool,
    facts: &SourceFacts,
) -> Plan {
    let mut plan = Plan::default();
    // Parent index of each planned dir, for the bottom-up `has_files` pass.
    let mut parents: Vec<Option<usize>> = Vec::new();

    for source in sources {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let f = match facts.of(source) {
            Ok(f) => f,
            Err(hr) => {
                plan.unreadable.push((source.clone(), hr));
                continue;
            }
        };
        let (attrs, mtime) = (f.attrs, f.mtime);
        let dest = target.dest_of(source);
        if !f.is_dir() {
            if mask.matches(&leaf_name(source)) {
                plan.bytes += f.size;
                plan.files.push(PlanFile {
                    source: source.clone(),
                    target: dest,
                    size: f.size,
                    mtime,
                    attrs,
                    is_link: f.link,
                    dir_index: None,
                });
            }
            continue;
        }
        // A selected folder (a link included) is walked; links below it are skipped.
        let root = plan.dirs.len();
        plan.dirs.push(PlanDir {
            source: source.clone(),
            target: dest,
            attrs,
            mtime,
            has_files: false,
        });
        parents.push(None);
        let mut stack = vec![root];
        while let Some(idx) = stack.pop() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let (dir_src, dir_dst) = (plan.dirs[idx].source.clone(), plan.dirs[idx].target.clone());
            let mut entries = Vec::new();
            let listed = enumerate(&dir_src, &mut |e| {
                entries.push(e);
                true
            });
            if let Err(hr) = listed {
                // Nothing below it is planned; the rest of the tree still is.
                plan.unreadable.push((dir_src, hr));
                continue;
            }
            let mut children = Vec::new();
            for e in entries {
                let child_src = dir_src.join(&e.name);
                if e.is_dir() {
                    if e.is_link() {
                        plan.links_skipped.push(child_src);
                        continue;
                    }
                    children.push(plan.dirs.len());
                    plan.dirs.push(PlanDir {
                        source: child_src,
                        target: dir_dst.join(&e.name),
                        attrs: e.attrs,
                        mtime: e.mtime,
                        has_files: false,
                    });
                    parents.push(Some(idx));
                } else if mask.matches(&e.name) {
                    plan.bytes += e.size;
                    plan.files.push(PlanFile {
                        source: child_src,
                        target: dir_dst.join(&e.name),
                        size: e.size,
                        mtime: e.mtime,
                        attrs: e.attrs,
                        is_link: e.is_link(),
                        dir_index: Some(idx),
                    });
                }
            }
            stack.extend(children.into_iter().rev());
        }
    }
    finish(&mut plan, &parents, mask.is_match_all());
    plan
}

/// The plan for extracting `items` (display paths `archive\inner`) from an archive: same
/// shape and rules as [`scan`] (mask on files only, empty folders kept only with a
/// match-all mask), built from the archive's index. Symbolic links inside the archive go
/// to `links_skipped`; an item the index does not have goes to `unreadable`.
pub fn plan_from_archive(
    index: &ArchiveIndex,
    archive: &WPath,
    items: &[WPath],
    target: &Target,
    mask: &MaskSet,
) -> Plan {
    const E_NOT_FOUND: i32 = 0x8007_0002_u32 as i32;
    let mut plan = Plan::default();
    let mut parents: Vec<Option<usize>> = Vec::new();
    let prefix = archive.as_wide().len() + 1;
    for item in items {
        let wide = item.as_wide();
        let inner = wide.get(prefix..).unwrap_or_default();
        let subtree = index.subtree(inner);
        if subtree.is_empty() {
            plan.unreadable.push((item.clone(), E_NOT_FOUND));
            continue;
        }
        let top_target = target.dest_of(item);
        // Inner path → index in plan.dirs, for the files' parents.
        let mut dir_of: HashMap<Vec<u16>, usize> = HashMap::new();
        for (path, e) in subtree {
            let rel = &path[inner.len()..];
            let rel = rel.strip_prefix(&[u16::from(b'\\')][..]).unwrap_or(rel);
            let dst = if rel.is_empty() {
                top_target.clone()
            } else {
                rel.split(|&c| c == u16::from(b'\\'))
                    .fold(top_target.clone(), |p, c| p.join(c))
            };
            let mut src = archive.as_wide().to_vec();
            src.push(u16::from(b'\\'));
            src.extend_from_slice(&path);
            let Some(src) = WPath::parse_wide(&src) else {
                continue;
            };
            let parent = path
                .iter()
                .rposition(|&c| c == u16::from(b'\\'))
                .and_then(|i| dir_of.get(&path[..i]).copied());
            if e.entry.is_dir() {
                dir_of.insert(path.clone(), plan.dirs.len());
                parents.push(parent);
                plan.dirs.push(PlanDir {
                    source: src,
                    target: dst,
                    attrs: e.entry.attrs,
                    mtime: e.entry.mtime,
                    has_files: false,
                });
            } else if matches!(e.link.as_deref(), Some(LinkKind::Symlink(_))) {
                plan.links_skipped.push(src);
            } else if mask.matches(&e.entry.name) {
                plan.bytes += e.entry.size;
                plan.files.push(PlanFile {
                    source: src,
                    target: dst,
                    size: e.entry.size,
                    mtime: e.entry.mtime,
                    attrs: e.entry.attrs,
                    is_link: false,
                    dir_index: parent,
                });
            }
        }
    }
    finish(&mut plan, &parents, mask.is_match_all());
    plan
}

/// Sets `has_files` up the tree and, unless everything is copied, drops folders with no
/// planned file below them.
fn finish(plan: &mut Plan, parents: &[Option<usize>], keep_empty: bool) {
    for f in &plan.files {
        let mut cur = f.dir_index;
        while let Some(i) = cur {
            if plan.dirs[i].has_files {
                break;
            }
            plan.dirs[i].has_files = true;
            cur = parents[i];
        }
    }
    if keep_empty {
        return;
    }
    let mut remap = vec![None; plan.dirs.len()];
    let mut kept = Vec::new();
    for (i, d) in std::mem::take(&mut plan.dirs).into_iter().enumerate() {
        if d.has_files {
            remap[i] = Some(kept.len());
            kept.push(d);
        }
    }
    plan.dirs = kept;
    for f in &mut plan.files {
        f.dir_index = f.dir_index.and_then(|i| remap[i]);
    }
}

pub(crate) fn leaf_name(p: &WPath) -> Vec<u16> {
    match p.parent() {
        Some((_, name)) => name,
        // A drive root: use the drive letter as the folder name.
        None => p
            .as_wide()
            .iter()
            .copied()
            .filter(|&c| c != 0x5C && c != 0x3A)
            .collect(),
    }
}

fn hresult(e: &std::io::Error) -> i32 {
    match e.raw_os_error() {
        Some(code) => (0x8007_0000u32 | (code as u32 & 0xFFFF)) as i32,
        None => 0x8000_4005u32 as i32, // E_FAIL-like
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    #[test]
    fn files_found_in_their_folders_listing_are_planned_as_when_looked_at() {
        let t = Tmp::new("listed");
        for i in 0..40 {
            t.file(&format!("a\\f{i:02}.txt"), i);
        }
        t.file("a\\sub\\in.txt", 3);
        t.file("b\\other.txt", 5);
        std::fs::write(t.0.join("a\\ro.txt"), b"ro").unwrap();
        let mut perms = std::fs::metadata(t.0.join("a\\ro.txt"))
            .unwrap()
            .permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(t.0.join("a\\ro.txt"), perms).unwrap();
        let w = |rel: &str| WPath::parse(&t.0.join(rel).to_string_lossy()).unwrap();
        let mut sources: Vec<WPath> = (0..40).map(|i| w(&format!("a\\f{i:02}.txt"))).collect();
        sources.extend([
            w("a\\ro.txt"),
            w("a\\sub"),
            w("a\\gone.txt"),
            w("b\\other.txt"),
        ]);
        let target = Target::Into(w("dst"));
        let never = AtomicBool::new(false);
        for mask in ["*.*", "f1*.txt"] {
            let mask = MaskSet::parse(mask);
            let looked = |from| SourceFacts::look(&sources, from);
            let one_by_one = scan_looked(&sources, &target, &mask, &never, &looked(usize::MAX));
            let listed = scan_looked(&sources, &target, &mask, &never, &looked(2));
            assert_eq!(listed, one_by_one);
        }
        // From the folder with many, not the one with one; never a folder or a missing name.
        let found = listed_files(&sources, 2);
        assert_eq!(found.len(), 41, "the forty files and ro.txt");
        assert!(found.keys().all(|&k| k <= 40));
        let _ = std::fs::set_permissions(t.0.join("a\\ro.txt"), {
            let mut p = std::fs::metadata(t.0.join("a\\ro.txt"))
                .unwrap()
                .permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            p.set_readonly(false);
            p
        });
    }

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let p = std::env::temp_dir().join(format!("sc_plan_{tag}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
        fn file(&self, rel: &str, len: usize) {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, vec![b'x'; len]).unwrap();
        }
        fn dir(&self, rel: &str) {
            std::fs::create_dir_all(self.0.join(rel)).unwrap();
        }
        fn junction(&self, link: &str, to: &str) {
            let out = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(self.0.join(link))
                .arg(self.0.join(to))
                .output()
                .unwrap();
            assert!(out.status.success(), "mklink failed");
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

    fn all() -> MaskSet {
        MaskSet::parse("*.*")
    }

    fn run(srcs: &[WPath], t: &Target, mask: &MaskSet) -> Plan {
        scan(srcs, t, mask, &AtomicBool::new(false))
    }

    fn rels(plan_paths: Vec<&WPath>, root: &Tmp) -> Vec<String> {
        let prefix = root.0.to_string_lossy().to_string();
        plan_paths
            .iter()
            .map(|p| {
                p.to_string_lossy()
                    .strip_prefix(&prefix)
                    .unwrap()
                    .trim_start_matches('\\')
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn a_selected_file_whose_name_ends_with_a_dot_is_itself() {
        let t = Tmp::new("dot");
        t.file("src/x", 3);
        // `x.` next to `x`, created through `\\?\` (WSL, git, a stick from elsewhere).
        let dotted = t.w("src").join(&"x.".encode_utf16().collect::<Vec<u16>>());
        let ext = dotted.to_extended();
        let os = <std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(
            &ext[..ext.len() - 1],
        );
        std::fs::write(&os, vec![b'y'; 7]).unwrap();
        t.dir("dst");
        let plan = run(
            std::slice::from_ref(&dotted),
            &Target::Into(t.w("dst")),
            &all(),
        );
        assert_eq!(plan.files.len(), 1, "{plan:?}");
        assert_eq!(plan.files[0].size, 7, "the size of x., not of x");
        let _ = std::fs::remove_file(&os);
    }

    #[test]
    fn nested_tree_maps_to_target() {
        let t = Tmp::new("nested");
        t.file("src/a/x.txt", 3);
        t.file("src/a/s/y.txt", 5);
        t.dir("dst");
        let p = run(&[t.w("src\\a")], &Target::Into(t.w("dst")), &all());
        assert_eq!(
            rels(p.dirs.iter().map(|d| &d.target).collect(), &t),
            ["dst\\a", "dst\\a\\s"]
        );
        assert_eq!(p.files.len(), 2);
        assert_eq!(p.bytes, 8);
        let x = p.files.iter().find(|f| f.size == 3).unwrap();
        assert_eq!(rels(vec![&x.target], &t), ["dst\\a\\x.txt"]);
        assert_eq!(x.dir_index, Some(0));
        let y = p.files.iter().find(|f| f.size == 5).unwrap();
        assert_eq!(rels(vec![&y.target], &t), ["dst\\a\\s\\y.txt"]);
        assert_eq!(y.dir_index, Some(1));
    }

    #[test]
    fn selected_file_is_top_level() {
        let t = Tmp::new("topfile");
        t.file("f.txt", 4);
        let p = run(&[t.w("f.txt")], &Target::Into(t.w("dst")), &all());
        assert_eq!(p.files.len(), 1);
        assert_eq!(p.files[0].dir_index, None);
        assert!(p.dirs.is_empty());
        assert!(!p.files[0].is_link);
    }

    #[test]
    fn mask_filters_files_not_dirs() {
        let t = Tmp::new("maskf");
        t.file("a/x.txt", 1);
        t.file("a/z.bin", 1);
        t.file("a/s/y.txt", 1);
        let p = run(
            &[t.w("a")],
            &Target::Into(t.w("dst")),
            &MaskSet::parse("*.txt"),
        );
        assert_eq!(p.files.len(), 2);
        assert!(
            p.files
                .iter()
                .all(|f| f.source.to_string_lossy().ends_with(".txt"))
        );
        assert_eq!(p.dirs.len(), 2);
        assert!(p.dirs.iter().all(|d| d.has_files));
        assert_eq!(p.bytes, 2);
    }

    #[test]
    fn mask_drops_dirs_without_matches() {
        let t = Tmp::new("maskd");
        t.dir("a/e");
        t.file("a/b/z.bin", 1);
        t.file("a/c/k.txt", 1);
        let p = run(
            &[t.w("a")],
            &Target::Into(t.w("dst")),
            &MaskSet::parse("*.txt"),
        );
        assert_eq!(
            rels(p.dirs.iter().map(|d| &d.source).collect(), &t),
            ["a", "a\\c"]
        );
        assert_eq!(p.files.len(), 1);
        assert_eq!(p.files[0].dir_index, Some(1));
    }

    #[test]
    fn selected_file_not_matching_mask_is_dropped() {
        let t = Tmp::new("maskt");
        t.file("z.bin", 1);
        let p = run(
            &[t.w("z.bin")],
            &Target::Into(t.w("dst")),
            &MaskSet::parse("*.txt"),
        );
        assert!(p.files.is_empty());
    }

    #[test]
    fn match_all_keeps_empty_dirs() {
        let t = Tmp::new("matchall");
        t.dir("a/e");
        let p = run(&[t.w("a")], &Target::Into(t.w("dst")), &all());
        assert_eq!(
            rels(p.dirs.iter().map(|d| &d.source).collect(), &t),
            ["a", "a\\e"]
        );
        assert!(!p.dirs[1].has_files);
    }

    #[test]
    fn nested_junction_not_followed() {
        let t = Tmp::new("njunc");
        t.file("a/s/q.txt", 1);
        t.junction("a\\j", "a\\s");
        let p = run(&[t.w("a")], &Target::Into(t.w("dst")), &all());
        assert_eq!(p.links_skipped, [t.w("a\\j")]);
        assert!(
            p.files
                .iter()
                .all(|f| !f.source.to_string_lossy().contains("\\j\\"))
        );
        assert_eq!(p.files.len(), 1);
        assert_eq!(
            rels(p.dirs.iter().map(|d| &d.source).collect(), &t),
            ["a", "a\\s"]
        );
    }

    #[test]
    fn selected_junction_followed_one_level() {
        let t = Tmp::new("sjunc");
        t.file("real/f.txt", 2);
        t.junction("real\\inner", "real");
        t.junction("j", "real");
        let p = run(&[t.w("j")], &Target::Into(t.w("dst")), &all());
        assert_eq!(p.files.len(), 1);
        assert_eq!(p.links_skipped, [t.w("j\\inner")]);
        assert_eq!(rels(vec![&p.dirs[0].target], &t), ["dst\\j"]);
    }

    #[test]
    fn as_target_renames_single_item() {
        let t = Tmp::new("astarget");
        t.file("a/x.txt", 1);
        let p = run(&[t.w("a")], &Target::As(t.w("dst\\new")), &all());
        assert_eq!(p.dirs[0].target, t.w("dst\\new"));
        assert_eq!(p.files[0].target, t.w("dst\\new\\x.txt"));
    }

    #[test]
    fn missing_source_is_unreadable_and_the_rest_is_planned() {
        const E_FILE_NOT_FOUND: i32 = 0x8007_0002u32 as i32;
        let t = Tmp::new("missing");
        t.file("a/x.txt", 1);
        let p = run(&[t.w("nope"), t.w("a")], &Target::Into(t.w("dst")), &all());
        assert_eq!(p.unreadable, [(t.w("nope"), E_FILE_NOT_FOUND)]);
        assert_eq!(p.files.len(), 1);
        assert_eq!(rels(p.dirs.iter().map(|d| &d.source).collect(), &t), ["a"]);
    }

    #[test]
    fn dangling_selected_link_is_unreadable() {
        let t = Tmp::new("dangling");
        t.dir("gone");
        t.junction("j", "gone");
        std::fs::remove_dir(t.0.join("gone")).unwrap();
        t.file("b/y.txt", 2);
        let p = run(&[t.w("j"), t.w("b")], &Target::Into(t.w("dst")), &all());
        assert_eq!(p.unreadable.len(), 1, "{:?}", p.unreadable);
        assert_eq!(p.unreadable[0].0, t.w("j"));
        // The link's folder is planned, with nothing below it; `b` is planned in full.
        assert_eq!(
            rels(p.dirs.iter().map(|d| &d.source).collect(), &t),
            ["j", "b"]
        );
        assert_eq!(p.files.len(), 1);
        assert_eq!(p.bytes, 2);
    }

    #[test]
    fn cancel_stops_scan() {
        let t = Tmp::new("cancel");
        t.file("a/x.txt", 1);
        let cancel = AtomicBool::new(false);
        cancel.store(true, Ordering::Relaxed);
        let p = scan(&[t.w("a")], &Target::Into(t.w("dst")), &all(), &cancel);
        assert!(p.files.is_empty());
    }
}
