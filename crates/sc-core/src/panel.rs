//! Panel model: the listing of one directory, its display order and the user's marks.
//!
//! Rows are what the list control shows. Row 0 is ".." when the directory has a parent;
//! all other rows map through `view` to `entries`. Marks belong to entries, so they
//! survive re-sorting.

use crate::entry::Entry;
use crate::mask::Mask;
use crate::path::WPath;
use crate::sort::{SortSpec, compare_with, starts_with_ignore_case};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row<'a> {
    Parent,
    Entry(u32, &'a Entry),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub files: usize,
    pub dirs: usize,
    pub total_size: u64,
    pub marked_files: usize,
    pub marked_dirs: usize,
    pub marked_size: u64,
}

#[derive(Debug, Default)]
pub struct PanelModel {
    path: Option<WPath>,
    /// Whether `path` has somewhere to go up to, so the view starts with a ".." row. Kept
    /// here because `row` asks for every painted cell and `WPath::up` allocates.
    has_parent: bool,
    entries: Vec<Entry>,
    view: Vec<u32>,
    marked: Vec<bool>,
    sort: SortSpec,
    /// Quick filter: only matching entries are in `view` (directories too).
    filter: Option<Mask>,
    filter_text: String,
    /// Entries with any of these attribute bits (hidden, system) are left out of `view`.
    hide_attrs: u32,
    /// Computed folder sizes (Space, Alt+Shift+Enter) by name: the Size column and, after
    /// `resort_now`, the sort by size. Kept across a refresh of the same folder.
    dir_sizes: HashMap<Box<[u16]>, u64>,
    /// `stats()` as last worked out; dropped by every change of the model. The footer asks
    /// for it at each paint, and it counts every entry shown.
    stats: std::cell::Cell<Option<Stats>>,
}

/// Whether an entry is shown: quick filter and the hidden/system files settings.
fn passes(filter: &Option<Mask>, hide_attrs: u32, e: &Entry) -> bool {
    e.attrs & hide_attrs == 0 && filter.as_ref().is_none_or(|m| m.matches(&e.name))
}

impl PanelModel {
    pub fn new(sort: SortSpec) -> Self {
        Self {
            sort,
            ..Default::default()
        }
    }

    pub fn path(&self) -> Option<&WPath> {
        self.path.as_ref()
    }

    /// All entries in arrival order (not display order).
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn sort(&self) -> SortSpec {
        self.sort
    }

    /// A ".." row wherever "up" leads somewhere: also on a share root (to its computer) and
    /// on a computer (to the network).
    fn has_parent_row(&self) -> bool {
        self.has_parent
    }

    fn row_offset(&self) -> usize {
        usize::from(self.has_parent_row())
    }

    /// Starts showing a new directory with its first batch of entries.
    pub fn reset(&mut self, path: WPath, entries: Vec<Entry>) {
        self.stats.set(None);
        self.has_parent = path.up().is_some();
        self.path = Some(path);
        self.entries.clear();
        self.view.clear();
        self.marked.clear();
        self.append(entries);
    }

    /// Adds more entries of the current directory and re-sorts.
    pub fn append(&mut self, entries: Vec<Entry>) {
        self.stats.set(None);
        let start = self.entries.len() as u32;
        let shown = self.view.len();
        self.marked.resize(self.marked.len() + entries.len(), false);
        let (filter, hide) = (&self.filter, self.hide_attrs);
        self.view.extend(
            entries
                .iter()
                .enumerate()
                .filter(|(_, e)| passes(filter, hide, e))
                .map(|(i, _)| start + i as u32),
        );
        self.entries.extend(entries);
        self.resort_after(shown);
    }

    /// Quick filter text (mask rules of search: substring unless it has `*` or `?`).
    /// Empty text removes the filter. Marks on entries that get hidden are cleared, so
    /// an operation never touches files the user cannot see.
    pub fn set_filter(&mut self, text: &str) {
        self.stats.set(None);
        self.filter_text = text.to_string();
        self.filter = Mask::new(text);
        self.rebuild_view();
    }

    /// Leaves out entries having any of the attribute bits in `attrs`: normally
    /// [`ATTR_HIDDEN`](crate::entry::ATTR_HIDDEN) and/or
    /// [`ATTR_SYSTEM`](crate::entry::ATTR_SYSTEM), 0 shows everything. Same mark rule as
    /// the filter.
    pub fn set_hide_attrs(&mut self, attrs: u32) {
        self.stats.set(None);
        if attrs != self.hide_attrs {
            self.hide_attrs = attrs;
            self.rebuild_view();
        }
    }

    pub fn hide_attrs(&self) -> u32 {
        self.hide_attrs
    }

    fn rebuild_view(&mut self) {
        let (filter, hide) = (&self.filter, self.hide_attrs);
        self.view = (0..self.entries.len() as u32)
            .filter(|&i| passes(filter, hide, &self.entries[i as usize]))
            .collect();
        let mut visible = vec![false; self.entries.len()];
        for &i in &self.view {
            visible[i as usize] = true;
        }
        for (m, v) in self.marked.iter_mut().zip(visible) {
            *m &= v;
        }
        self.resort();
    }

    pub fn filter_text(&self) -> &str {
        &self.filter_text
    }

    /// Entries hidden by the quick filter.
    pub fn hidden_by_filter(&self) -> usize {
        self.entries.len() - self.view.len()
    }

    pub fn set_sort(&mut self, sort: SortSpec) {
        self.stats.set(None);
        self.sort = sort;
        self.resort();
    }

    fn resort(&mut self) {
        self.resort_after(0);
    }

    /// Sorts the view, whose first `sorted` rows were in order before more were added
    /// behind them (a listing arrives in batches): the new rows are sorted alone and the
    /// two runs merged, not everything sorted again for every batch.
    fn resort_after(&mut self, sorted: usize) {
        let entries = &self.entries;
        let spec = self.sort;
        let sizes = &self.dir_sizes;
        let size = |e: &Entry| sizes.get(&e.name).copied();
        let by_spec = |a: &u32, b: &u32| {
            compare_with(&entries[*a as usize], &entries[*b as usize], spec, &size)
        };
        // Names are unique within a directory, so an unstable sort is deterministic.
        if sorted == 0 || sorted >= self.view.len() {
            self.view.sort_unstable_by(by_spec);
            return;
        }
        self.view[sorted..].sort_unstable_by(by_spec);
        // A stable sort merges runs it finds, and is a full sort where the head was not in
        // order after all (folder sizes that came in since).
        self.view.sort_by(by_spec);
    }

    /// Re-sorts with the folder sizes known now (the end of a size calculation).
    pub fn resort_now(&mut self) {
        self.stats.set(None);
        self.resort();
    }

    /// A computed folder size; the order changes only at the next re-sort.
    pub fn set_dir_size(&mut self, name: Box<[u16]>, bytes: u64) {
        self.stats.set(None);
        self.dir_sizes.insert(name, bytes);
    }

    pub fn dir_size(&self, name: &[u16]) -> Option<u64> {
        self.dir_sizes.get(name).copied()
    }

    pub fn clear_dir_sizes(&mut self) {
        self.stats.set(None);
        self.dir_sizes.clear();
    }

    pub fn row_count(&self) -> usize {
        self.view.len() + self.row_offset()
    }

    pub fn row(&self, row: usize) -> Option<Row<'_>> {
        let off = self.row_offset();
        if off == 1 && row == 0 {
            return Some(Row::Parent);
        }
        let idx = *self.view.get(row.checked_sub(off)?)?;
        Some(Row::Entry(idx, &self.entries[idx as usize]))
    }

    pub fn entry_index(&self, row: usize) -> Option<u32> {
        match self.row(row)? {
            Row::Entry(i, _) => Some(i),
            Row::Parent => None,
        }
    }

    pub fn row_of_entry(&self, idx: u32) -> Option<usize> {
        self.view
            .iter()
            .position(|&i| i == idx)
            .map(|p| p + self.row_offset())
    }

    /// Exact (case-insensitive) name lookup.
    pub fn row_of_name(&self, name: &[u16]) -> Option<usize> {
        self.view
            .iter()
            .position(|&i| {
                let n = &self.entries[i as usize].name;
                n.len() == name.len() && starts_with_ignore_case(n, name)
            })
            .map(|p| p + self.row_offset())
    }

    /// First row at or after `start` (wrapping) whose name starts with `prefix`.
    pub fn find_prefix(&self, prefix: &[u16], start: usize) -> Option<usize> {
        let n = self.row_count();
        (0..n)
            .map(|k| (start + k) % n)
            .find(|&r| match self.row(r) {
                Some(Row::Entry(_, e)) => starts_with_ignore_case(&e.name, prefix),
                _ => false,
            })
    }

    pub fn is_marked(&self, row: usize) -> bool {
        self.entry_index(row)
            .is_some_and(|i| self.marked[i as usize])
    }

    /// Toggles the mark of a row; ".." cannot be marked. Returns the new state.
    pub fn toggle_mark(&mut self, row: usize) -> bool {
        self.stats.set(None);
        match self.entry_index(row) {
            Some(i) => {
                let m = &mut self.marked[i as usize];
                *m = !*m;
                *m
            }
            None => false,
        }
    }

    /// Sets the mark of a row (right-button drag marking); ".." is left alone.
    /// Returns true if the mark changed.
    pub fn set_mark(&mut self, row: usize, value: bool) -> bool {
        self.stats.set(None);
        match self.entry_index(row) {
            Some(i) if self.marked[i as usize] != value => {
                self.marked[i as usize] = value;
                true
            }
            _ => false,
        }
    }

    /// Marks every visible entry (the quick filter limits it).
    pub fn mark_all(&mut self, include_dirs: bool) {
        self.stats.set(None);
        for &i in &self.view {
            if include_dirs || !self.entries[i as usize].is_dir() {
                self.marked[i as usize] = true;
            }
        }
    }

    /// Sets the mark of every visible entry for which `pred` holds (".." excluded).
    pub fn set_marks_where(&mut self, value: bool, pred: impl Fn(&Entry) -> bool) {
        self.stats.set(None);
        for &i in &self.view {
            if pred(&self.entries[i as usize]) {
                self.marked[i as usize] = value;
            }
        }
    }

    pub fn unmark_all(&mut self) {
        self.stats.set(None);
        self.marked.iter_mut().for_each(|m| *m = false);
    }

    /// Inverts marks on files (directories are left alone, as in Total Commander).
    pub fn invert_marks(&mut self) {
        self.stats.set(None);
        for &i in &self.view {
            if !self.entries[i as usize].is_dir() {
                let m = &mut self.marked[i as usize];
                *m = !*m;
            }
        }
    }

    pub fn marked_names(&self) -> HashSet<Box<[u16]>> {
        self.entries
            .iter()
            .zip(&self.marked)
            .filter(|(_, m)| **m)
            .map(|(e, _)| e.name.clone())
            .collect()
    }

    /// Re-applies marks by name after a refresh.
    pub fn mark_names(&mut self, names: &HashSet<Box<[u16]>>) {
        self.stats.set(None);
        for &i in &self.view {
            if names.contains(&self.entries[i as usize].name) {
                self.marked[i as usize] = true;
            }
        }
    }

    pub fn stats(&self) -> Stats {
        if let Some(s) = self.stats.get() {
            return s;
        }
        let s = self.count_stats();
        self.stats.set(Some(s));
        s
    }

    fn count_stats(&self) -> Stats {
        let mut s = Stats::default();
        // Visible entries only: the footer describes what the panel shows.
        for &i in &self.view {
            let (e, m) = (&self.entries[i as usize], self.marked[i as usize]);
            if e.is_dir() {
                s.dirs += 1;
                s.marked_dirs += usize::from(m);
            } else {
                s.files += 1;
                s.total_size += e.size;
                if m {
                    s.marked_files += 1;
                    s.marked_size += e.size;
                }
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::ATTR_DIRECTORY;
    use crate::sort::SortKey;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn e(name: &str, size: u64, dir: bool) -> Entry {
        Entry::new(&w(name), size, 0, if dir { ATTR_DIRECTORY } else { 0 })
    }

    fn row_name(m: &PanelModel, r: usize) -> String {
        match m.row(r).unwrap() {
            Row::Parent => "..".into(),
            Row::Entry(_, e) => String::from_utf16_lossy(&e.name),
        }
    }

    #[test]
    fn kept_totals_follow_every_change() {
        let mut m = PanelModel::new(SortSpec::default());
        let mut x = 0x2545_F491u32;
        let mut next = |n: u32| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x % n
        };
        let entries = |next: &mut dyn FnMut(u32) -> u32, from: u32| -> Vec<Entry> {
            (from..from + 40)
                .map(|i| {
                    let attrs = [0, ATTR_DIRECTORY, crate::entry::ATTR_HIDDEN][next(3) as usize];
                    Entry::new(
                        &w(&format!("n{i:03}.{}", ["txt", "md"][next(2) as usize])),
                        u64::from(next(1000)),
                        0,
                        attrs,
                    )
                })
                .collect()
        };
        m.reset(WPath::parse(r"C:\x").unwrap(), entries(&mut next, 0));
        for step in 0..400u32 {
            let _ = m.stats(); // kept, so that a change that forgot to drop it shows
            let rows = m.row_count();
            match next(13) {
                0 => m.append(entries(&mut next, 1000 + step * 40)),
                1 => m.set_filter(["", "*.md", "n0"][next(3) as usize]),
                2 => m.set_hide_attrs([0, crate::entry::ATTR_HIDDEN][next(2) as usize]),
                3 => {
                    let _ = m.toggle_mark(next(rows.max(1) as u32) as usize);
                }
                4 => {
                    let _ = m.set_mark(next(rows.max(1) as u32) as usize, next(2) == 0);
                }
                5 => m.mark_all(next(2) == 0),
                6 => m.set_marks_where(next(2) == 0, |e| e.size % 2 == 0),
                7 => m.unmark_all(),
                8 => m.invert_marks(),
                9 => {
                    let names = m.marked_names();
                    m.unmark_all();
                    m.mark_names(&names);
                }
                10 => m.set_sort(SortSpec {
                    key: [SortKey::Name, SortKey::Size][next(2) as usize],
                    descending: next(2) == 0,
                }),
                11 => m.reset(WPath::parse(r"C:\y").unwrap(), entries(&mut next, 5000)),
                _ => m.set_dir_size(w("n001.txt").into(), 7),
            }
            assert_eq!(m.stats(), m.count_stats(), "step {step}");
        }
    }

    #[test]
    fn batches_sort_as_one_listing_would() {
        let names: Vec<String> = (0..500u32)
            .map(|i| format!("f{:03}.txt", i.wrapping_mul(7919) % 500))
            .collect();
        let entry = |n: &String| e(n, u64::from(n.as_bytes()[2]), n.ends_with("7.txt"));
        for key in [SortKey::Name, SortKey::Size, SortKey::Ext] {
            for descending in [false, true] {
                let spec = SortSpec { key, descending };
                let mut whole = PanelModel::new(spec);
                whole.reset(
                    WPath::parse(r"C:\x").unwrap(),
                    names.iter().map(entry).collect(),
                );
                let mut parts = PanelModel::new(spec);
                parts.reset(WPath::parse(r"C:\x").unwrap(), Vec::new());
                for chunk in names.chunks(64) {
                    parts.append(chunk.iter().map(entry).collect());
                }
                // Sizes that arrive between two batches leave the head out of order.
                parts.set_dir_size(w("f007.txt").into(), 1 << 40);
                whole.set_dir_size(w("f007.txt").into(), 1 << 40);
                parts.append(vec![e("zz-last", 3, false)]);
                whole.append(vec![e("zz-last", 3, false)]);
                whole.resort_now();
                let rows = |m: &PanelModel| -> Vec<String> {
                    (0..m.row_count()).map(|r| row_name(m, r)).collect()
                };
                assert_eq!(
                    rows(&parts),
                    rows(&whole),
                    "{key:?} descending {descending}"
                );
            }
        }
    }

    #[test]
    fn model_sorts_by_dir_sizes_after_resort_now() {
        let mut m = PanelModel::new(SortSpec {
            key: SortKey::Size,
            descending: true,
        });
        m.reset(
            WPath::parse(r"C:\").unwrap(),
            vec![e("a", 0, true), e("b", 0, true), e("f.txt", 1, false)],
        );
        assert_eq!(row_name(&m, 0), "a");
        m.set_dir_size(w("b").into_boxed_slice(), 50);
        m.set_dir_size(w("a").into_boxed_slice(), 5);
        assert_eq!(row_name(&m, 0), "a", "no re-sort while sizes arrive");
        assert_eq!(m.dir_size(&w("b")), Some(50));
        m.resort_now();
        assert_eq!(row_name(&m, 0), "b");
        assert_eq!(row_name(&m, 1), "a");
        m.clear_dir_sizes();
        assert_eq!(m.dir_size(&w("b")), None);
    }

    #[test]
    fn sizes_survive_quiet_reset() {
        let mut m = PanelModel::new(SortSpec {
            key: SortKey::Size,
            descending: true,
        });
        let path = WPath::parse(r"C:\").unwrap();
        m.reset(path.clone(), vec![e("a", 0, true), e("b", 0, true)]);
        m.set_dir_size(w("b").into_boxed_slice(), 50);
        m.resort_now();
        // A watcher refresh lists the same folder again.
        m.reset(
            path,
            vec![e("a", 0, true), e("b", 0, true), e("c", 0, true)],
        );
        assert_eq!(row_name(&m, 0), "b");
    }

    #[test]
    fn hide_hidden_and_marks_where() {
        use crate::entry::{ATTR_HIDDEN, ATTR_SYSTEM};
        let mut m = PanelModel::default();
        let hidden = Entry::new(&w("h.txt"), 1, 0, ATTR_HIDDEN);
        m.reset(
            WPath::parse(r"C:\").unwrap(),
            vec![
                e("a.txt", 1, false),
                hidden,
                e("b.rs", 1, false),
                e("d", 0, true),
            ],
        );
        assert_eq!(m.row_count(), 4);
        m.set_marks_where(true, |e| !e.is_dir());
        assert_eq!(m.stats().marked_files, 3);
        m.set_hide_attrs(ATTR_HIDDEN | ATTR_SYSTEM);
        assert_eq!(m.row_count(), 3);
        assert_eq!(m.stats().marked_files, 2, "hidden entry loses its mark");
        m.set_marks_where(false, |e| e.ext() == w("txt").as_slice());
        assert_eq!(m.stats().marked_files, 1);
        // New entries arriving while hidden files are off stay out too.
        m.append(vec![Entry::new(&w("h2"), 1, 0, ATTR_HIDDEN)]);
        assert_eq!(m.row_count(), 3);
        m.set_hide_attrs(0);
        assert_eq!(m.row_count(), 5);
    }

    #[test]
    fn hidden_and_system_are_hidden_apart() {
        use crate::entry::{ATTR_HIDDEN, ATTR_SYSTEM};
        let mut m = PanelModel::default();
        m.reset(
            WPath::parse(r"C:\").unwrap(),
            vec![
                e("plain", 1, false),
                Entry::new(&w("h"), 1, 0, ATTR_HIDDEN),
                Entry::new(&w("s"), 1, 0, ATTR_SYSTEM),
                Entry::new(&w("hs"), 1, 0, ATTR_HIDDEN | ATTR_SYSTEM),
            ],
        );
        let names = |m: &PanelModel| -> Vec<String> {
            (0..m.row_count()).map(|r| row_name(m, r)).collect()
        };
        assert_eq!(names(&m), ["h", "hs", "plain", "s"]);
        m.set_hide_attrs(ATTR_HIDDEN);
        assert_eq!(names(&m), ["plain", "s"]);
        m.set_hide_attrs(ATTR_SYSTEM);
        assert_eq!(names(&m), ["h", "plain"]);
        m.set_hide_attrs(ATTR_HIDDEN | ATTR_SYSTEM);
        assert_eq!(names(&m), ["plain"]);
    }

    #[test]
    fn a_share_and_a_computer_have_a_parent_row_the_network_has_none() {
        let mut m = PanelModel::default();
        for (path, rows) in [(r"\\srv\c$", 2), (r"\\srv", 2), (r"\\", 1)] {
            m.reset(WPath::parse(path).unwrap(), vec![e("a", 1, true)]);
            assert_eq!(m.row_count(), rows, "{path}");
        }
    }

    #[test]
    fn parent_row_only_below_root() {
        let mut m = PanelModel::default();
        m.reset(WPath::parse(r"C:\").unwrap(), vec![e("a", 1, false)]);
        assert_eq!(m.row_count(), 1);
        assert_eq!(row_name(&m, 0), "a");
        m.reset(WPath::parse(r"C:\x").unwrap(), vec![e("a", 1, false)]);
        assert_eq!(m.row_count(), 2);
        assert_eq!(row_name(&m, 0), "..");
        assert!(!m.toggle_mark(0), ".. cannot be marked");
        assert!(!m.set_mark(0, true), ".. cannot be marked");
        assert!(m.set_mark(1, true));
        assert!(!m.set_mark(1, true), "already marked: no change");
        assert!(m.is_marked(1));
        assert!(m.set_mark(1, false));
        assert!(!m.is_marked(1));
        assert!(!m.set_mark(9, true), "row out of range");
    }

    #[test]
    fn batches_resort_and_marks_follow_entries() {
        let mut m = PanelModel::default();
        m.reset(WPath::parse(r"C:\x").unwrap(), vec![e("c", 3, false)]);
        assert!(m.toggle_mark(1));
        m.append(vec![e("a", 1, false), e("dir", 0, true)]);
        assert_eq!(
            (1..m.row_count())
                .map(|r| row_name(&m, r))
                .collect::<Vec<_>>(),
            ["dir", "a", "c"]
        );
        assert!(m.is_marked(3), "mark stays on 'c' after resort");
        m.set_sort(SortSpec {
            key: SortKey::Size,
            descending: true,
        });
        assert_eq!(row_name(&m, 2), "c");
        assert!(m.is_marked(2));
        let s = m.stats();
        assert_eq!((s.files, s.dirs, s.total_size), (2, 1, 4));
        assert_eq!((s.marked_files, s.marked_size), (1, 3));
    }

    #[test]
    fn mark_operations() {
        let mut m = PanelModel::default();
        m.reset(
            WPath::parse(r"C:\").unwrap(),
            vec![e("d", 0, true), e("f1", 1, false), e("f2", 2, false)],
        );
        m.mark_all(false);
        assert_eq!(m.stats().marked_files, 2);
        assert_eq!(m.stats().marked_dirs, 0);
        m.invert_marks();
        assert_eq!(m.stats().marked_files, 0);
        m.mark_all(true);
        assert_eq!(m.stats().marked_dirs, 1);
        let names = m.marked_names();
        m.unmark_all();
        assert_eq!(m.stats().marked_files, 0);
        m.mark_names(&names);
        assert_eq!(m.stats().marked_files, 2);
    }

    #[test]
    fn lookup() {
        let mut m = PanelModel::default();
        m.reset(
            WPath::parse(r"C:\x").unwrap(),
            vec![
                e("Alpha", 0, true),
                e("beta.txt", 1, false),
                e("bravo", 1, false),
            ],
        );
        assert_eq!(m.row_of_name(&w("ALPHA")), Some(1));
        assert_eq!(m.find_prefix(&w("b"), 0), Some(2));
        assert_eq!(m.find_prefix(&w("b"), 3), Some(3));
        assert_eq!(m.find_prefix(&w("b"), 4), Some(2), "wraps around");
        assert_eq!(m.find_prefix(&w("zzz"), 0), None);
    }

    #[test]
    fn quick_filter() {
        let mut m = PanelModel::default();
        m.reset(
            WPath::parse(r"C:\x").unwrap(),
            vec![
                e("src", 0, true),
                e("main.rs", 10, false),
                e("lib.rs", 20, false),
                e("readme.md", 5, false),
            ],
        );
        m.mark_all(false);
        assert_eq!(m.stats().marked_files, 3);
        m.set_filter(".rs");
        assert_eq!(m.row_count(), 3, ".. + 2 matches");
        assert_eq!(m.hidden_by_filter(), 2);
        assert_eq!(m.stats().marked_files, 2, "hidden readme.md lost its mark");
        // New entries from a streaming load are filtered too.
        m.append(vec![e("build.rs", 1, false), e("notes.txt", 1, false)]);
        assert_eq!(m.row_count(), 4);
        m.set_filter("");
        assert_eq!(m.row_count(), 7);
        assert_eq!(m.filter_text(), "");
        m.set_filter("*.MD");
        assert_eq!(m.row_count(), 2);
    }
}
