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

impl MainWindow {
    /// Ctrl+M, Files > Multi-Rename...
    pub(super) fn multi_rename(&self, idx: usize) {
        if self.exiting.get() || self.refuse_in_network(idx) {
            return;
        }
        self.end_inline_rename(true, None);
        let panel = &self.panels[idx];
        let cursor = listview::cursor(panel.list());
        let refused = {
            let st = panel.st();
            if st.feed.is_some() {
                Some("Multi-Rename: not in search results")
            } else if st.archive.is_some() {
                Some("Multi-Rename: not in archives yet")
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
                folder: base.clone(),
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
        if self.panels[idx].st().model.path() == Some(&base) {
            // The watcher may have listed the new names already, without marks.
            self.navigate(
                idx,
                base,
                NavOpts {
                    focus: at_cursor.map(|n| renamed(&pairs, n)),
                    marks: Some(renamed_names(marks, &pairs)),
                    keep_live: true,
                    quiet: true,
                    climb_on_fail: true,
                    fallback_row: cursor,
                    ..NavOpts::default()
                },
            );
        }
        self.refresh(1 - idx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
