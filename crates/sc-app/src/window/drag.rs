//! Drag and drop of the panels: dragging items out of a list (to the other panel, Explorer,
//! the desktop, any program) and drops into a list (from the other panel or a program).
//!
//! A drop never acts at once: like Total Commander it opens the F5 (or F6 with Shift)
//! dialog with the target filled in. The dialog is opened from a posted message, never
//! inside `IDropTarget::Drop`, so the source's drag loop (Explorer's) is not held by it.

use super::*;
use crate::dnd;
use sc_shell::dnd::{self as shell_dnd, DropHandler};
use std::time::Duration;
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};

/// Posted by a drop: `MainWindow::pending_drop` holds what to do.
pub(super) const WM_APP_DROP: u32 = WM_APP + 13;

/// Interval of the scroll steps while a drag hovers at a list's top or bottom edge.
const SCROLL_STEP: Duration = Duration::from_millis(80);

/// Items dragged out of one of our panels (the drag in progress).
#[derive(Clone)]
pub(super) struct DragItems {
    pub panel: usize,
    pub base: WPath,
    pub names: Vec<Vec<u16>>,
    pub archive: Option<ArchiveLoc>,
}

impl DragItems {
    fn sources(&self) -> Vec<WPath> {
        self.names.iter().map(|n| self.base.join(n)).collect()
    }
}

/// What was dropped, waiting for `WM_APP_DROP`.
pub(super) enum Dropped {
    Panel(DragItems),
    Files(Vec<WPath>),
}

pub(super) struct PendingDrop {
    items: Dropped,
    /// Panel dropped on and the folder the items go into.
    panel: usize,
    target: WPath,
    is_move: bool,
    /// A right-button drag from another program: ask Copy here / Move here first.
    ask: bool,
}

/// The drop target of one list. `app` is the MainWindow, which outlives the list: the
/// target is revoked when the list is destroyed, before the window state is dropped.
struct ListDropTarget {
    app: *const MainWindow,
    idx: usize,
    /// The drag over us offers real files (checked once, at enter).
    has_files: Cell<bool>,
    /// The drag is driven by the right button.
    right: Cell<bool>,
    last_scroll: Cell<Option<Instant>>,
}

impl ListDropTarget {
    fn app(&self) -> &MainWindow {
        // SAFETY: see the struct comment; all calls arrive on the UI thread.
        unsafe { &*self.app }
    }

    fn effect_at(&self, keys: u32, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
        let app = self.app();
        let Some((_, row)) = app.drop_target_ok(self.idx, pt, self.has_files.get()) else {
            app.set_drop_hover(None);
            return DROPEFFECT_NONE;
        };
        app.set_drop_hover(row.map(|r| (self.idx, r)));
        dnd::effect(dnd::wants_move(keys), allowed)
    }
}

impl DropHandler for ListDropTarget {
    fn enter(&self, has_files: bool, keys: u32, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
        self.has_files.set(has_files);
        self.right.set(dnd::right_button(keys));
        self.last_scroll.set(None);
        self.effect_at(keys, pt, allowed)
    }

    fn over(&self, keys: u32, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
        self.app().drag_autoscroll(self.idx, pt, &self.last_scroll);
        self.effect_at(keys, pt, allowed)
    }

    fn leave(&self) {
        self.app().set_drop_hover(None);
    }

    fn dropped(
        &self,
        paths: Option<Vec<Vec<u16>>>,
        keys: u32,
        pt: POINT,
        allowed: DROPEFFECT,
    ) -> DROPEFFECT {
        let app = self.app();
        app.set_drop_hover(None);
        let Some((target, _)) = app.drop_target_ok(self.idx, pt, paths.is_some()) else {
            return DROPEFFECT_NONE;
        };
        let internal = app.drag_source.borrow().clone();
        let ask = internal.is_none() && self.right.get();
        let items = match (internal, paths) {
            (Some(items), _) => Dropped::Panel(items),
            (None, Some(paths)) => {
                Dropped::Files(paths.iter().filter_map(|p| WPath::parse_wide(p)).collect())
            }
            (None, None) => return DROPEFFECT_NONE,
        };
        *app.pending_drop.borrow_mut() = Some(PendingDrop {
            items,
            panel: self.idx,
            target,
            is_move: dnd::wants_move(keys),
            ask,
        });
        post(app.hwnd().0 as isize, WM_APP_DROP, 0, 0);
        // Copy as far as the source knows: the source never deletes anything because of
        // our answer; a move is done by our own job after the dialog.
        if allowed.0 & DROPEFFECT_COPY.0 != 0 {
            DROPEFFECT_COPY
        } else {
            DROPEFFECT_NONE
        }
    }
}

impl MainWindow {
    /// Makes the list of panel `idx` a drop target.
    pub(super) fn register_drop_target(&self, idx: usize) {
        let handler = ListDropTarget {
            app: self as *const Self,
            idx,
            has_files: Cell::new(false),
            right: Cell::new(false),
            last_scroll: Cell::new(None),
        };
        // A failure only loses drops into this list.
        let _ = shell_dnd::register_drop_target(self.panels[idx].list(), Box::new(handler));
    }

    /// LVN_BEGINDRAG on `row` of panel `idx`: drags the marked items if the row is marked,
    /// else the row's item. Returns once the drag has ended (a modal loop).
    pub(super) fn begin_drag(&self, idx: usize, row: usize) {
        self.disarm_slow_click();
        self.end_inline_rename(true, None);
        let items = {
            let Some(st) = self.panels[idx].try_st() else {
                return;
            };
            let Some(base) = st.model.path().cloned() else {
                return;
            };
            let Some(name) = st.name_at(Some(row)) else {
                return; // ".." or past the end
            };
            let mut names: Vec<Vec<u16>> = if st.model.is_marked(row) {
                st.model
                    .marked_names()
                    .into_iter()
                    .map(|n| n.to_vec())
                    .collect()
            } else {
                Vec::new()
            };
            if names.is_empty() {
                names.push(name);
            }
            DragItems {
                panel: idx,
                base,
                names,
                archive: st.archive.clone(),
            }
        };
        // Items inside an archive have no file on disk: only our panels take them (the
        // engine extracts them); every other target sees a drag with no data.
        let (data, effects) = if items.archive.is_some() {
            (
                shell_dnd::empty_data_object(),
                DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0),
            )
        } else {
            let paths: Vec<Vec<u16>> = items
                .sources()
                .iter()
                .map(|p| p.as_wide().to_vec())
                .collect();
            match shell_dnd::data_object_for_paths(&paths) {
                Ok(d) => (
                    d,
                    DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0 | DROPEFFECT_LINK.0),
                ),
                Err(e) => {
                    self.set_error(idx, format!("Drag: {}", e.message().trim_end()));
                    return;
                }
            }
        };
        let in_archive = items.archive.is_some();
        *self.drag_source.borrow_mut() = Some(items);
        // No borrow is held: the drag loop dispatches messages and calls our drop targets.
        let effect = shell_dnd::do_drag(self.hwnd(), &data, effects);
        self.drag_source.borrow_mut().take();
        self.set_drop_hover(None);
        // Dropped on another program, which may have moved the items away: show it now
        // rather than at the watcher's next event. A drop on our panels posted its work.
        if effect != DROPEFFECT_NONE && !in_archive && self.pending_drop.borrow().is_none() {
            self.refresh(0);
            self.refresh(1);
        }
    }

    /// Where a drop at `pt` (screen) on panel `idx` goes, and the folder row it highlights:
    /// a folder row (or `..`) is the folder itself, anything else the panel's folder.
    fn drop_target_at(&self, idx: usize, pt: POINT) -> Option<(WPath, Option<usize>)> {
        let list = self.panels[idx].list();
        let mut client = pt;
        // SAFETY: valid HWND and a local point.
        unsafe {
            let _ = ScreenToClient(list, &mut client);
        }
        let st = self.panels[idx].try_st()?;
        let base = st.model.path()?.clone();
        if let Some((row, _)) = listview::hit_test(list, client) {
            match st.model.row(row) {
                Some(Row::Parent) => {
                    if let Some((parent, _)) = base.parent() {
                        return Some((parent, Some(row)));
                    }
                }
                Some(Row::Entry(_, e)) if e.is_dir() => {
                    return Some((base.join(&e.name), Some(row)));
                }
                _ => {}
            }
        }
        Some((base, None))
    }

    /// `drop_target_at`, or None when nothing may be dropped there: no files offered, into
    /// a dragged folder or the folder the items are in, into a non-zip archive, or between
    /// two archives.
    fn drop_target_ok(
        &self,
        idx: usize,
        pt: POINT,
        has_files: bool,
    ) -> Option<(WPath, Option<usize>)> {
        let (target, row) = self.drop_target_at(idx, pt)?;
        let drag = self.drag_source.try_borrow().ok()?;
        if drag.is_none() && !has_files {
            return None;
        }
        {
            let st = self.panels[idx].try_st()?;
            // The archive the target is in: only when the panel shows it (the row's folder is
            // then inside the same archive).
            if st.archive.is_some() {
                let zip = st
                    .archive_index
                    .as_ref()
                    .is_some_and(|ix| ix.format == sc_core::archive::Format::Zip);
                if !zip {
                    return None;
                }
            }
            if let (Some(t), Some(s)) =
                (&st.archive, drag.as_ref().and_then(|d| d.archive.as_ref()))
                && sc_core::archive::set_key(&t.archive) != sc_core::archive::set_key(&s.archive)
            {
                return None;
            }
        }
        if let Some(items) = drag.as_ref()
            && !dnd::drop_allowed(&target, &items.sources())
        {
            return None;
        }
        Some((target, row))
    }

    /// Highlights the folder row a drop would go into (None: no row).
    fn set_drop_hover(&self, hover: Option<(usize, usize)>) {
        let old = self.drop_hover.replace(hover);
        if old == hover {
            return;
        }
        // The drag image is drawn over the list: hide it while rows repaint.
        shell_dnd::show_drag_image(false);
        for (idx, row) in [old, hover].into_iter().flatten() {
            listview::redraw_row(self.panels[idx].list(), row);
            // SAFETY: valid HWND; paints the invalidated row now, under the hidden image.
            unsafe {
                let _ = UpdateWindow(self.panels[idx].list());
            }
        }
        shell_dnd::show_drag_image(true);
    }

    /// Scrolls the list one row while a drag hovers within a row's height of its top or
    /// bottom edge, at most once per `SCROLL_STEP`.
    fn drag_autoscroll(&self, idx: usize, pt: POINT, last: &Cell<Option<Instant>>) {
        let list = self.panels[idx].list();
        let mut client = pt;
        let mut rc = RECT::default();
        // SAFETY: valid HWND, local out parameters.
        unsafe {
            let _ = ScreenToClient(list, &mut client);
            let _ = GetClientRect(list, &mut rc);
        }
        let Some(row_rc) = listview::cell_rect(list, listview::top_index(list), 0, false) else {
            return;
        };
        let row_h = (row_rc.bottom - row_rc.top).max(1);
        let header_bottom = row_rc.top;
        let dir = if client.y >= header_bottom && client.y < header_bottom + row_h {
            -1
        } else if client.y < rc.bottom && client.y >= rc.bottom - row_h {
            1
        } else {
            last.set(None);
            return;
        };
        let now = Instant::now();
        if last
            .get()
            .is_some_and(|t| now.duration_since(t) < SCROLL_STEP)
        {
            return;
        }
        last.set(Some(now));
        shell_dnd::show_drag_image(false);
        listview::scroll_rows(list, dir);
        // SAFETY: valid HWND; repaints the scrolled rows under the hidden image.
        unsafe {
            let _ = UpdateWindow(list);
        }
        shell_dnd::show_drag_image(true);
    }

    /// WM_APP_DROP: the F5/F6 dialog for what was dropped.
    pub(super) fn on_drop(&self) {
        let Some(drop) = self.pending_drop.borrow_mut().take() else {
            return;
        };
        // SAFETY: valid HWND. A drop from another program leaves that program in front.
        unsafe {
            let _ = SetForegroundWindow(self.hwnd());
        }
        self.activate(drop.panel);
        let mut is_move = drop.is_move;
        if drop.ask {
            match self.ask_drop_kind() {
                Some(m) => is_move = m,
                None => return,
            }
        }
        let target = folder_text(&drop.target.to_string());
        let items = match drop.items {
            Dropped::Panel(d) => CopyItems::listed(d.panel, d.base, d.names, d.archive),
            Dropped::Files(sources) => {
                let Some((base, _)) = sources.first().and_then(|p| p.parent()) else {
                    return;
                };
                let names = sources
                    .iter()
                    .map(|p| p.parent().map(|(_, leaf)| leaf).unwrap_or_default())
                    .collect();
                CopyItems {
                    panel: drop.panel,
                    base,
                    names,
                    sources,
                    archive: None,
                    listed: false,
                }
            }
        };
        self.copy_or_move_items(items, is_move, &target);
    }

    /// The menu of a right-button drop: Some(false) copy, Some(true) move, None cancel.
    fn ask_drop_kind(&self) -> Option<bool> {
        const COPY: usize = 1;
        const MOVE: usize = 2;
        const CANCEL: usize = 3;
        let mut pt = POINT::default();
        // SAFETY: the menu is created, shown and destroyed here; the labels outlive the
        // calls (the menu copies them). TrackPopupMenu re-enters wndproc: no borrow is held.
        let cmd = unsafe {
            let _ = GetCursorPos(&mut pt);
            let menu = CreatePopupMenu().ok()?;
            for (id, label) in [(COPY, "&Copy here"), (MOVE, "&Move here")] {
                let w = wide(label);
                let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(w.as_ptr()));
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let w = wide("Cancel");
            let _ = AppendMenuW(menu, MF_STRING, CANCEL, PCWSTR(w.as_ptr()));
            let _ = SetMenuDefaultItem(menu, COPY as u32, 0);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                None,
                self.hwnd(),
                None,
            )
            .0 as usize;
            let _ = DestroyMenu(menu);
            cmd
        };
        match cmd {
            COPY => Some(false),
            MOVE => Some(true),
            _ => None,
        }
    }
}
