//! The changes a rewrite makes to an archive, and how they find its entries, for every
//! format that can be changed.
//!
//! Existing entries are named by their inner path as the panel shows it (`\`-separated).
//! The listing sanitizes names and renames clashing ones (`x (2)`, `A (2).TXT`), so every
//! stored entry is given the path the listing shows for it (`index::shown_paths`), and
//! changes are matched against that: a change reaches exactly the entry the user saw under
//! that name. New names are stored with `/`, their existing folders spelled as stored.

use super::index::Stored;
use super::names;
use super::swap::extended;
use crate::path::WPath;
use std::collections::{HashMap, HashSet};

/// One change to an archive. `inner`, `from` and `to` are inner paths (`\`-separated).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Adds the file `source` (replacing an entry of that name).
    AddFile {
        inner: String,
        source: WPath,
        /// FILETIME (UTC), 0 = now.
        mtime: u64,
        /// DOS attributes (read-only, hidden, system, archive).
        attrs: u32,
    },
    /// A folder; one that is there stays as it is.
    AddDir {
        inner: String,
    },
    Delete {
        inner: String,
    },
    /// A folder and everything below it.
    DeleteTree {
        inner: String,
        /// Devices, FIFOs and other entries the panel does not show stay (a move out of
        /// the archive did not take them), and the folders above them.
        keep_special: bool,
    },
    Rename {
        from: String,
        to: String,
    },
    /// A folder and everything below it.
    RenameTree {
        from: String,
        to: String,
    },
    Copy {
        from: String,
        to: String,
    },
    CopyTree {
        from: String,
        to: String,
    },
}

/// The stored-name form of an inner path.
pub fn zip_name(inner: &str) -> String {
    inner.replace('\\', "/")
}

pub(crate) fn upper(s: &str) -> String {
    s.to_uppercase()
}

/// A stored name as the index sees it (normalized, upper-cased, `\`-joined).
pub(crate) fn norm(stored: &str) -> Option<String> {
    names::normalize(stored).map(|c| upper(&c.join("\\")))
}

/// Stored components, keeping their stored spelling: the ones `names::normalize` keeps
/// (no empty, `.`, `..` or drive components), so they pair up with the shown ones.
pub(crate) fn stored_parts(stored: &str) -> Vec<&str> {
    stored
        .split(['/', '\\'])
        .filter(|c| !c.is_empty() && *c != "." && *c != ".." && !names::is_drive(c))
        .collect()
}

/// Every shown folder (upper-cased) → its stored spelling (`/`-joined), learned from the
/// entries in and below it.
pub(crate) fn stored_folders(
    stored: &[(String, Stored)],
    shown: &[Option<String>],
) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for ((name, kind), s) in stored.iter().zip(shown) {
        let Some(s) = s else { continue };
        let parts = stored_parts(name);
        let joined = parts.join("/");
        // Ends of the first 1, 2, … components in each spelling.
        let ends = |text: &str, sep: char| -> Vec<usize> {
            let mut v: Vec<usize> = text.match_indices(sep).map(|(i, _)| i).collect();
            v.push(text.len());
            v
        };
        let (s_ends, p_ends) = (ends(s, '\\'), ends(&joined, '/'));
        if parts.is_empty() || s_ends.len() != p_ends.len() {
            continue;
        }
        let folders = if *kind == Stored::Dir {
            parts.len()
        } else {
            parts.len() - 1
        };
        // Deepest first: once a folder is known, so are the ones above it.
        for d in (0..folders).rev() {
            let key = &s[..s_ends[d]];
            if map.contains_key(key) {
                break;
            }
            map.insert(key.to_string(), joined[..p_ends[d]].to_string());
        }
    }
    map
}

/// The stored name of a new entry at the shown path `inner`: the deepest of its folders
/// that exists is spelled as stored (it may be shown under another name), the rest as
/// given.
pub(crate) fn stored_name(inner: &str, folders: &HashMap<String, String>) -> String {
    let parts: Vec<&str> = inner.split('\\').filter(|c| !c.is_empty()).collect();
    for d in (1..parts.len()).rev() {
        if let Some(stored) = folders.get(&upper(&parts[..d].join("\\"))) {
            let mut name = stored.clone();
            for p in &parts[d..] {
                name.push('/');
                name.push_str(p);
            }
            return name;
        }
    }
    zip_name(inner)
}

/// The stored name an entry gets when the tree `from` becomes `to`.
pub(crate) fn moved_name(
    stored: &str,
    from: &str,
    to: &str,
    folders: &HashMap<String, String>,
) -> String {
    let k = from.split('\\').filter(|c| !c.is_empty()).count();
    let parts = stored_parts(stored);
    let mut name = stored_name(to, folders);
    for p in parts.iter().skip(k) {
        name.push('/');
        name.push_str(p);
    }
    if stored.ends_with('/') {
        name.push('/');
    }
    name
}

/// The changes by upper-cased inner path, built once per rewrite, so each entry is
/// matched by looking up its path and the folders above it, in time that does not grow
/// with the number of changes (comparing every entry with every change made a large
/// rewrite quadratic). Where several changes apply, the first in `changes` wins, as
/// before.
pub(crate) struct Keys<'a> {
    /// `AddFile`: the entry of that name is replaced.
    replaced: HashSet<String>,
    /// `AddDir`.
    made: HashSet<String>,
    deleted: HashSet<String>,
    /// Top → whether its special entries stay.
    deleted_trees: HashMap<String, bool>,
    /// From → (position in the changes, to).
    renamed: HashMap<String, (usize, &'a str)>,
    /// Top → (position, from, to).
    renamed_trees: HashMap<String, (usize, &'a str, &'a str)>,
    copied: HashMap<String, Vec<(usize, &'a str)>>,
    copied_trees: HashMap<String, Vec<(usize, &'a str, &'a str)>>,
}

impl<'a> Keys<'a> {
    pub(crate) fn new(changes: &'a [Change]) -> Self {
        let mut k = Keys {
            replaced: HashSet::new(),
            made: HashSet::new(),
            deleted: HashSet::new(),
            deleted_trees: HashMap::new(),
            renamed: HashMap::new(),
            renamed_trees: HashMap::new(),
            copied: HashMap::new(),
            copied_trees: HashMap::new(),
        };
        for (i, c) in changes.iter().enumerate() {
            match c {
                Change::AddFile { inner, .. } => {
                    k.replaced.insert(upper(inner));
                }
                Change::AddDir { inner } => {
                    k.made.insert(upper(inner));
                }
                Change::Delete { inner } => {
                    k.deleted.insert(upper(inner));
                }
                Change::DeleteTree {
                    inner,
                    keep_special,
                } => {
                    let keep = k.deleted_trees.entry(upper(inner)).or_insert(true);
                    *keep &= *keep_special;
                }
                Change::Rename { from, to } => {
                    k.renamed.entry(upper(from)).or_insert((i, to));
                }
                Change::RenameTree { from, to } => {
                    k.renamed_trees.entry(upper(from)).or_insert((i, from, to));
                }
                Change::Copy { from, to } => {
                    k.copied.entry(upper(from)).or_default().push((i, to));
                }
                Change::CopyTree { from, to } => {
                    k.copied_trees
                        .entry(upper(from))
                        .or_default()
                        .push((i, from, to));
                }
            }
        }
        k
    }

    /// `n` (an upper-cased shown path) and every folder above it: the trees it is in.
    fn tops(n: &str) -> impl Iterator<Item = &str> {
        std::iter::once(n).chain(n.match_indices('\\').map(move |(i, _)| &n[..i]))
    }

    /// The entry shown as `n` is not copied over: replaced by a new one, or deleted. A
    /// `special` entry is not in the panel, so a delete by name never means it, and some
    /// tree deletes leave it.
    pub(crate) fn dropped(&self, n: &str, special: bool) -> bool {
        self.replaced.contains(n)
            || (!special && self.deleted.contains(n))
            || Self::tops(n).any(|t| {
                self.deleted_trees
                    .get(t)
                    .is_some_and(|keep| !(special && *keep))
            })
    }

    /// A new file takes the place of the entry shown as `n`.
    pub(crate) fn replaced(&self, n: &str) -> bool {
        self.replaced.contains(n)
    }

    /// The new stored name of the entry shown as `n` (stored as `stored`), if renamed.
    pub(crate) fn renamed(
        &self,
        n: &str,
        stored: &str,
        folders: &HashMap<String, String>,
    ) -> Option<String> {
        let exact = self.renamed.get(n).map(|&(i, to)| (i, None, to));
        let tree = Self::tops(n)
            .filter_map(|t| self.renamed_trees.get(t))
            .map(|&(i, from, to)| (i, Some(from), to));
        let (_, from, to) = exact.into_iter().chain(tree).min_by_key(|c| c.0)?;
        Some(match from {
            Some(from) => moved_name(stored, from, to, folders),
            None => {
                let slash = if stored.ends_with('/') { "/" } else { "" };
                format!("{}{slash}", stored_name(to, folders))
            }
        })
    }

    /// The stored names of the copies of the entry shown as `n`, in change order.
    pub(crate) fn copies(
        &self,
        n: &str,
        stored: &str,
        folders: &HashMap<String, String>,
    ) -> Vec<String> {
        let mut found: Vec<(usize, String)> = self
            .copied
            .get(n)
            .into_iter()
            .flatten()
            .map(|&(i, to)| (i, stored_name(to, folders)))
            .collect();
        for t in Self::tops(n) {
            for &(i, from, to) in self.copied_trees.get(t).into_iter().flatten() {
                found.push((i, moved_name(stored, from, to, folders)));
            }
        }
        found.sort_by_key(|c| c.0);
        found.into_iter().map(|c| c.1).collect()
    }

    /// The entry shown as `n` is copied within the archive.
    pub(crate) fn copied(&self, n: &str) -> bool {
        self.copied.contains_key(n) || Self::tops(n).any(|t| self.copied_trees.contains_key(t))
    }

    /// Some change reaches the entry shown as `n`.
    pub(crate) fn touched(&self, n: &str) -> bool {
        self.dropped(n, false)
            || self.made.contains(n)
            || self.renamed.contains_key(n)
            || self.copied.contains_key(n)
            || Self::tops(n)
                .any(|t| self.renamed_trees.contains_key(t) || self.copied_trees.contains_key(t))
    }
}

/// `E_DUPLICATE_NAMES` when a change touches one of several `entries` with one name, or
/// names differing only in case: matching by name could not tell them apart. Several
/// headers of one folder are one entry.
pub(crate) fn refuse_clashes(entries: &[(String, Stored)], keys: &Keys) -> Result<(), i32> {
    let mut count: HashMap<String, usize> = HashMap::new();
    let mut dirs: HashSet<String> = HashSet::new();
    for (name, kind) in entries {
        let Some(n) = norm(name) else { continue };
        if *kind != Stored::Dir || dirs.insert(n.clone()) {
            *count.entry(n).or_default() += 1;
        }
    }
    if count.iter().any(|(n, k)| *k > 1 && keys.touched(n)) {
        return Err(super::E_DUPLICATE_NAMES);
    }
    Ok(())
}

/// `E_NAME_TAKEN` when a new, renamed or copied entry would get the name of another one: an
/// unpacker would write one over the other. Folders may meet. `moved` are the new stored names
/// of entries that get one (and whether it is a folder), `kept` the entries that stay under
/// theirs: shown path, stored name, folder. Returns the folders of `AddDir` (upper-cased)
/// that are there already, which stay as they are.
pub(crate) fn refuse_taken<'a>(
    changes: &[Change],
    folders: &HashMap<String, String>,
    moved: impl Iterator<Item = (String, bool)>,
    kept: impl Iterator<Item = (&'a str, &'a str, bool)>,
) -> Result<HashSet<String>, i32> {
    let taken = Err(super::E_NAME_TAKEN);
    // Name → whether it is a folder.
    let mut new: HashMap<String, bool> = HashMap::new();
    let mut there = HashSet::new();
    let added = changes.iter().filter_map(|c| match c {
        Change::AddFile { inner, .. } => Some((inner, false)),
        Change::AddDir { inner } => Some((inner, true)),
        _ => None,
    });
    for (inner, dir) in added {
        // As shown and as stored: a folder may be shown under another name than it has.
        let shown = upper(inner);
        let stored = norm(&stored_name(inner, folders)).filter(|s| *s != shown);
        for n in std::iter::once(shown).chain(stored) {
            if new.insert(n, dir).is_some_and(|d| !(d && dir)) {
                return taken;
            }
        }
    }
    for (name, dir) in moved {
        if let Some(n) = norm(&name)
            && new.insert(n, dir).is_some_and(|d| !(d && dir))
        {
            return taken;
        }
    }
    if new.is_empty() {
        return Ok(there);
    }
    for (shown, stored, dir) in kept {
        let stored = norm(stored).filter(|s| s != shown);
        for n in std::iter::once(shown).chain(stored.as_deref()) {
            if new.get(n).is_some_and(|d| !(*d && dir))
                || Keys::tops(n).skip(1).any(|t| new.get(t) == Some(&false))
            {
                return taken;
            }
        }
        if dir && new.contains_key(shown) {
            there.insert(shown.to_string());
        }
    }
    Ok(there)
}

/// `mtime`, or now for 0 (FILETIME).
pub(crate) fn time_or_now(mtime: u64) -> u64 {
    if mtime != 0 {
        return mtime;
    }
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    (since + 11_644_473_600) * 10_000_000
}

/// What a rewrite did beyond its changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rewritten {
    /// Inner paths of the special entries that a `keep_special` delete left.
    pub kept: Vec<String>,
}

/// How many bytes the added files hold now; an error for one that cannot be looked at.
pub(crate) fn added_bytes(changes: &[Change]) -> Result<u64, i32> {
    let mut added = 0u64;
    for c in changes {
        if let Change::AddFile { source, .. } = c {
            let md = std::fs::metadata(extended(source)).map_err(|e| super::io_hr(&e))?;
            added += md.len();
        }
    }
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_special_tree_drops_files_but_not_specials() {
        let tree = |keep_special| {
            [Change::DeleteTree {
                inner: "d".into(),
                keep_special,
            }]
        };
        let keep = tree(true);
        let k = Keys::new(&keep);
        assert!(k.dropped("D\\F", false));
        assert!(!k.dropped("D\\DEV", true));
        let all = tree(false);
        let k = Keys::new(&all);
        assert!(k.dropped("D\\F", false));
        assert!(k.dropped("D\\DEV", true));
    }

    #[test]
    fn an_exact_delete_is_never_meant_for_a_special() {
        let c = [Change::Delete { inner: "x".into() }];
        let k = Keys::new(&c);
        assert!(k.dropped("X", false));
        assert!(!k.dropped("X", true));
    }

    #[test]
    fn stored_components_pair_up_with_the_shown_ones() {
        // `moved_name` keeps the stored spelling of the components after the moved
        // folder: it must drop exactly the components `names::normalize` drops.
        for raw in ["./a//b/../C:/.../x", "\\d:\\a\\.\\b\\", "a/ /b", "../../x"] {
            let shown = names::normalize(raw).unwrap();
            assert_eq!(stored_parts(raw).len(), shown.len(), "{raw}");
        }
        let folders = HashMap::new();
        assert_eq!(
            moved_name("d/./x/../f.txt", "d", "e", &folders),
            "e/x/f.txt"
        );
    }
}
