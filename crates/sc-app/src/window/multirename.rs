//! Ctrl+M: many items of a panel renamed at once. The window is in `multirename_dialog`, the
//! names and the renaming in `sc_core::multirename`.

use super::*;
use crate::multirename_dialog::{self, Init};
use sc_core::multirename::run::Pair;
use sc_core::multirename::{Neighbours, Source};

/// What `name` is called after `pairs`.
fn renamed(pairs: &[Pair], name: Vec<u16>) -> Vec<u16> {
    let pair = pairs.iter().find(|p| p.old == name);
    pair.map_or(name, |p| p.new.clone())
}

fn renamed_names(names: NameSet, pairs: &[Pair]) -> NameSet {
    let new: HashMap<&[u16], &[u16]> = pairs.iter().map(|p| (&p.old[..], &p.new[..])).collect();
    names
        .into_iter()
        .map(|n| {
            new.get(&n[..])
                .map_or_else(|| n.clone(), |new| (*new).into())
        })
        .collect()
}

/// `pairs` as changes of the archive folder `loc`, which holds `sources`.
fn changes_in_archive(
    loc: &ArchiveLoc,
    sources: &[Source],
    pairs: &[Pair],
) -> Vec<sc_core::archive::change::Change> {
    let folders: HashSet<&[u16]> = sources
        .iter()
        .filter(|s| s.is_dir)
        .map(|s| &s.name[..])
        .collect();
    pairs
        .iter()
        .map(|p| {
            let new = String::from_utf16_lossy(&p.new);
            rename_change(loc, &p.old, &new, folders.contains(&p.old[..]))
        })
        .collect()
}

impl MainWindow {
    /// Ctrl+M, Files > Multi-Rename...
    pub(super) fn multi_rename(&self, idx: usize) {
        if self.exiting.get() || self.refuse_unless_writable(idx) {
            return;
        }
        self.end_inline_rename(true, None);
        let panel = &self.panels[idx];
        let cursor = listview::cursor(panel.list());
        let refused = {
            let st = panel.st();
            if st.feed.is_some() {
                Some("Multi-Rename: not in search results")
            } else if st.model.path().is_some_and(WPath::is_remote) {
                Some("Multi-Rename: not on a server")
            } else {
                None
            }
        };
        if let Some(text) = refused {
            self.set_error(idx, text.to_string());
            return;
        }
        let archive = self.writable_panel(idx).map(|a| a.0);
        let (base, init, marks, at_cursor) = {
            let st = panel.st();
            let Some(base) = st.model.path().cloned() else {
                return;
            };
            let marks = st.model.marked_names();
            let rows: Vec<usize> = if marks.is_empty() {
                cursor.into_iter().collect()
            } else {
                let all = 0..st.model.row_count();
                all.filter(|&r| st.model.is_marked(r)).collect()
            };
            // In the order of the panel, which the counter follows.
            let sources: Vec<Source> = rows
                .into_iter()
                .filter_map(|r| match st.model.row(r) {
                    Some(Row::Entry(_, e)) => Some(Source {
                        name: e.name.to_vec(),
                        is_dir: e.is_dir(),
                        time: crate::util::stamp(e.mtime),
                    }),
                    _ => None,
                })
                .collect();
            if sources.is_empty() {
                return;
            }
            // Hidden and filtered out ones, too: their names are taken all the same.
            let all = Neighbours::new(st.model.entries().iter().map(|e| &e.name[..]));
            let init = Init {
                folder: archive.is_none().then(|| base.clone()),
                sources,
                all,
            };
            (base, init, marks, st.name_at(cursor))
        };
        let theme = {
            let (is_dark, dpi) = (self.theme.borrow().is_dark, self.dpi());
            self.make_theme(is_dark, dpi)
        };
        // No borrow is held: the dialog's modal loop re-enters our window procedure.
        let Some(pairs) = multirename_dialog::show(self.hwnd(), &self.dark, &theme, &init) else {
            return;
        };
        if let Some(loc) = archive {
            // The panel may have gone elsewhere: the archive edit is of the one it shows.
            if self.panels[idx].st().model.path() != Some(&base) {
                self.set_error(
                    idx,
                    "Multi-Rename: not done, the panel shows another folder now".to_string(),
                );
                return;
            }
            let changes = changes_in_archive(&loc, &init.sources, &pairs);
            if let Some(id) = self.start_archive_edit(idx, &loc, changes)
                && let Some(job) = self.copy_jobs.borrow_mut().get_mut(&id)
            {
                job.renamed = pairs;
            }
            return;
        }
        // As they were before: the watcher may have listed the new names already, unmarked.
        self.show_renamed(idx, base, &pairs, marks, at_cursor);
        self.refresh(1 - idx);
    }

    /// The job that renamed `pairs` in the archive folder `base` is done.
    pub(super) fn on_renamed_in_archive(&self, idx: usize, base: WPath, pairs: &[Pair]) {
        let cursor = listview::cursor(self.panels[idx].list());
        let (marks, at_cursor) = {
            let st = self.panels[idx].st();
            (st.model.marked_names(), st.name_at(cursor))
        };
        self.show_renamed(idx, base, pairs, marks, at_cursor);
        self.refresh(1 - idx);
    }

    /// Lists `base` again if panel `idx` still shows it, with the marks and the cursor on the
    /// new names of the ones given.
    fn show_renamed(
        &self,
        idx: usize,
        base: WPath,
        pairs: &[Pair],
        marks: NameSet,
        at_cursor: Option<Vec<u16>>,
    ) {
        if self.panels[idx].st().model.path() != Some(&base) {
            return;
        }
        let cursor = listview::cursor(self.panels[idx].list());
        self.navigate(
            idx,
            base,
            NavOpts {
                focus: at_cursor.map(|n| renamed(pairs, n)),
                marks: Some(renamed_names(marks, pairs)),
                keep_live: true,
                quiet: true,
                climb_on_fail: true,
                fallback_row: cursor,
                ..NavOpts::default()
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_changes() {
        use sc_core::archive::change::Change;
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let source = |name: &str, is_dir| Source {
            name: w(name),
            is_dir,
            time: None,
        };
        let loc = ArchiveLoc {
            archive: WPath::parse(r"C:\a.zip").unwrap(),
            inner: w("sub"),
        };
        let sources = [source("d", true), source("f", false), source("g", false)];
        let pair = |old: &str, new: &str| Pair {
            old: w(old),
            new: w(new),
        };
        assert_eq!(
            changes_in_archive(&loc, &sources, &[pair("f", "d"), pair("d", "f")]),
            [
                Change::Rename {
                    from: r"sub\f".into(),
                    to: r"sub\d".into()
                },
                Change::RenameTree {
                    from: r"sub\d".into(),
                    to: r"sub\f".into()
                },
            ]
        );
    }

    #[test]
    fn marks_and_cursor_follow_the_new_names() {
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let pair = |a: &str, b: &str| Pair {
            old: w(a),
            new: w(b),
        };
        let pairs = [pair("a", "b"), pair("b", "a"), pair("c", "d")];
        let marks: NameSet = ["a", "c", "x"].iter().map(|n| w(n).into()).collect();
        let want: NameSet = ["b", "d", "x"].iter().map(|n| w(n).into()).collect();
        assert_eq!(renamed_names(marks, &pairs), want);
        assert_eq!(renamed(&pairs, w("b")), w("a"));
        assert_eq!(renamed(&pairs, w("x")), w("x"));
    }
}
