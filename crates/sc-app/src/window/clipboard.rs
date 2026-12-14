//! Files through the system clipboard, both ways and with any program: Ctrl+C / Ctrl+X in
//! a file list put the selection there as Explorer does (Ctrl+V in Explorer pastes it),
//! Ctrl+V takes files copied or cut anywhere (Explorer, our other panel).
//!
//! A paste is not a job of its own: like a drop, it opens the F5 dialog (F6 for cut
//! files) with the panel's folder filled in, and the copy engine does the rest (queue,
//! overwrite questions, progress). Cut files are moved by our own job; once it has
//! started the clipboard is emptied, as Explorer does, so a second paste does not look
//! for files that are gone.

use super::drag::parse_paths;
use super::*;
use sc_shell::clipboard;

/// Why files on the clipboard cannot be pasted.
const NOT_PASTABLE: &str = "Paste: these files cannot be pasted here (a drive, or not a full path)";
const NO_COMMON_FOLDER: &str =
    "Paste: the files are on different drives; paste them one drive at a time";

/// The items of a paste into `panel`, or the reason there are none.
fn pasted_items(panel: usize, paths: &[Vec<u16>]) -> std::result::Result<CopyItems, &'static str> {
    let sources = parse_paths(paths).ok_or(NOT_PASTABLE)?;
    CopyItems::files(panel, sources).ok_or(NO_COMMON_FOLDER)
}

impl MainWindow {
    /// Ctrl+C (`cut` false) / Ctrl+X: the marked items, or the one under the cursor, on the
    /// clipboard as files. Only files on disk: an archive's items or a server's have no
    /// path another program could open.
    pub(super) fn copy_to_clipboard(&self, idx: usize, cut: bool) {
        if self.refuse_in_network(idx) || self.refuse_on_server(idx) {
            return;
        }
        if self.panels[idx].st().archive.is_some() {
            self.set_error(
                idx,
                "Files inside an archive cannot go to the clipboard: copy them out first (F5)"
                    .into(),
            );
            return;
        }
        let Some((base, names)) = self.selection(idx) else {
            return;
        };
        let paths: Vec<Vec<u16>> = names
            .iter()
            .map(|n| base.join(n).as_wide().to_vec())
            .collect();
        if let Err(e) = clipboard::put_files(&paths, cut) {
            self.set_error(idx, format!("Clipboard: {}", e.message().trim_end()));
        }
    }

    /// Ctrl+V: the files on the clipboard copied (moved, if they were cut) into the folder
    /// panel `idx` shows, through the F5/F6 dialog.
    pub(super) fn paste_from_clipboard(&self, idx: usize) {
        if self.exiting.get() || self.refuse_in_network(idx) {
            return;
        }
        let (target, other_archive) = {
            let st = self.panels[idx].st();
            let Some(target) = st.model.path().cloned() else {
                return;
            };
            (target, st.archive.is_some())
        };
        // Into an archive only a zip can take them (as with a drop).
        if other_archive && self.zip_panel(idx).is_none() {
            self.set_error(idx, only_zip_text());
            return;
        }
        let clip = match clipboard::files() {
            Ok(Some(clip)) => clip,
            Ok(None) => {
                self.set_error(idx, "Paste: there are no files on the clipboard".into());
                return;
            }
            Err(e) => {
                self.set_error(
                    idx,
                    format!("Paste: the clipboard is busy ({})", e.message().trim_end()),
                );
                return;
            }
        };
        let items = match pasted_items(idx, &clip.paths) {
            Ok(items) => items,
            Err(why) => {
                self.set_error(idx, why.into());
                return;
            }
        };
        // No borrow is held: the dialog's modal loop re-enters our window procedure.
        if self.copy_or_move_items(items, clip.cut, Some(&target)) && clip.cut {
            clipboard::clear_if_unchanged(clip.sequence);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn files_of_one_folder_come_from_it() {
        let items = pasted_items(1, &[w(r"C:\src\a.txt"), w(r"C:\src\Sub")])
            .ok()
            .unwrap();
        assert_eq!(items.panel, 1);
        assert_eq!(items.base, WPath::parse(r"C:\src").unwrap());
        assert_eq!(items.names, vec![w("a.txt"), w("Sub")]);
        assert_eq!(items.sources.len(), 2);
        assert!(!items.listed && items.archive.is_none());
    }

    #[test]
    fn files_of_several_folders_come_from_the_one_holding_them() {
        // Copied from search results: the names stay the leaf names.
        let items = pasted_items(0, &[w(r"D:\x\one\a.txt"), w(r"D:\x\two\deep\b.txt")])
            .ok()
            .unwrap();
        assert_eq!(items.base, WPath::parse(r"D:\x").unwrap());
        assert_eq!(items.names, vec![w("a.txt"), w("b.txt")]);
    }

    #[test]
    fn drives_partial_paths_and_two_drives_are_refused() {
        assert_eq!(pasted_items(0, &[w(r"C:\")]).err(), Some(NOT_PASTABLE));
        assert_eq!(pasted_items(0, &[w("a.txt")]).err(), Some(NOT_PASTABLE));
        assert_eq!(
            pasted_items(0, &[w(r"C:\a.txt"), w(r"D:\b.txt")]).err(),
            Some(NO_COMMON_FOLDER)
        );
    }
}
