//! Drag and drop of the panels: dragging items out of a list (to the other panel, Explorer,
//! the desktop, any program) and drops into a list (from the other panel or a program).
//!
//! A drop never acts at once: like Total Commander it opens the F5 (or F6 with Shift)
//! dialog with the target filled in. The dialog is opened from a posted message, never
//! inside `IDropTarget::Drop`, so the source's drag loop (Explorer's) is not held by it.
//! The keys follow the Windows rules (see `dnd::key_intent`); no drop is taken while a
//! modal dialog of ours is open.

use super::*;
use crate::dnd;
use sc_shell::dnd::{self as shell_dnd, AsyncDrop, DragFiles, DropHandler};
use std::time::Duration;
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;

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
    /// Files of an asynchronous source, read through the drop's `hold` once the source's
    /// drag loop has ended.
    Unread,
}

pub(super) struct PendingDrop {
    items: Dropped,
    /// Panel dropped on and the folder the items go into.
    panel: usize,
    target: WPath,
    is_move: bool,
    /// Effects the source allows: a copy-only source's files are never moved.
    allowed: DROPEFFECT,
    /// A right-button drag from another program: ask Copy here / Move here first.
    ask: bool,
    /// Keeps the source's files until our job is done: an asynchronous source's, or our
    /// links to the temporary files of a copy-only source (see `AsyncDrop`).
    hold: Option<AsyncDrop>,
}

/// Where a drop at a point goes.
struct DropSpot {
    target: WPath,
    /// The folder row highlighted (None: the panel's own folder).
    row: Option<usize>,
    /// The target is inside the archive the panel shows (not `..` at its root).
    in_archive: bool,
}

/// What a drag over a list offers, worked out once when it enters: the moves over the list
/// only look it up.
#[derive(Default)]
enum Offer {
    /// Nothing we take: no files, or an unusable path (see `parse_paths`).
    #[default]
    Nothing,
    /// Files of an asynchronous source, read only after the drop: checked then.
    Unread,
    /// The items, and the archive they are in (a drag out of one of our archive panels).
    Items {
        sources: Vec<WPath>,
        archive: Option<ArchiveLoc>,
    },
}

/// The drop target of one list. `app` is the MainWindow, which outlives the list: the
/// registration is revoked when the list is destroyed, which also cuts off sources that
/// still hold a proxy to us, before the window state is dropped.
struct ListDropTarget {
    app: *const MainWindow,
    idx: usize,
    /// What the drag over us offers, as known at enter.
    offer: RefCell<Offer>,
    /// The last target folder checked against the offer and whether a drop may go there.
    checked: RefCell<Option<(WPath, bool)>>,
    /// The drag is driven by the right button.
    right: Cell<bool>,
    last_scroll: Cell<Option<Instant>>,
}

impl ListDropTarget {
    fn app(&self) -> &MainWindow {
        // SAFETY: see the struct comment; all calls arrive on the UI thread.
        unsafe { &*self.app }
    }

    /// The effect the keys ask for, or none while drops are blocked.
    fn wanted_effect(&self, keys: u32, allowed: DROPEFFECT) -> DROPEFFECT {
        if self.app().drops_blocked() {
            DROPEFFECT_NONE
        } else {
            dnd::drop_effect(keys, allowed)
        }
    }

    fn effect_at(&self, keys: u32, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
        let app = self.app();
        let effect = self.wanted_effect(keys, allowed);
        let spot = match self.offer.try_borrow() {
            Ok(offer) if effect != DROPEFFECT_NONE => {
                app.drop_target_ok(self.idx, pt, &offer, &self.checked)
            }
            _ => None,
        };
        let Some(spot) = spot else {
            app.set_drop_hover(None);
            return DROPEFFECT_NONE;
        };
        app.set_drop_hover(spot.row.map(|r| (self.idx, r)));
        effect
    }
}

/// Called from the shell's `IDropTarget`, a COM callback: a panic must not unwind into
/// Windows (see `crash`), so each runs under the panic guard.
impl DropHandler for ListDropTarget {
    fn enter(&self, files: &DragFiles, keys: u32, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
        crate::crash::guard(DROPEFFECT_NONE, || self.on_enter(files, keys, pt, allowed))
    }

    fn over(&self, keys: u32, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
        crate::crash::guard(DROPEFFECT_NONE, || self.on_over(keys, pt, allowed))
    }

    fn leave(&self) {
        crate::crash::guard((), || self.on_leave())
    }

    fn dropped(
        &self,
        files: DragFiles,
        hold: Option<AsyncDrop>,
        keys: u32,
        pt: POINT,
        allowed: DROPEFFECT,
    ) -> DROPEFFECT {
        crate::crash::guard(DROPEFFECT_NONE, || {
            self.on_dropped(files, hold, keys, pt, allowed)
        })
    }
}

impl ListDropTarget {
    fn on_enter(&self, files: &DragFiles, keys: u32, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
        // The paths are parsed here, once per drag.
        *self.offer.borrow_mut() = self.app().offer(files);
        *self.checked.borrow_mut() = None;
        self.right.set(dnd::right_button(keys));
        self.last_scroll.set(None);
        self.effect_at(keys, pt, allowed)
    }

    fn on_over(&self, keys: u32, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
        self.app().drag_autoscroll(self.idx, pt, &self.last_scroll);
        self.effect_at(keys, pt, allowed)
    }

    fn on_leave(&self) {
        self.app().set_drop_hover(None);
        *self.offer.borrow_mut() = Offer::Nothing;
        *self.checked.borrow_mut() = None;
    }

    fn on_dropped(
        &self,
        files: DragFiles,
        hold: Option<AsyncDrop>,
        keys: u32,
        pt: POINT,
        allowed: DROPEFFECT,
    ) -> DROPEFFECT {
        let app = self.app();
        app.set_drop_hover(None);
        let offer = self.offer.take();
        let effect = self.wanted_effect(keys, allowed);
        if effect == DROPEFFECT_NONE {
            return DROPEFFECT_NONE; // `hold` goes: the source learns the drop failed
        }
        // The rules see what entered (for a copy-only source of temporary files `files`
        // are our links to them), unless the files could not be left unread after all.
        let offer = match (offer, &files) {
            (Offer::Unread, DragFiles::Paths(_)) => app.offer(&files),
            (offer, _) => offer,
        };
        let Some(spot) = app.drop_target_ok(self.idx, pt, &offer, &self.checked) else {
            return DROPEFFECT_NONE;
        };
        let internal = app.drag_source.borrow().clone();
        let ask = internal.is_none() && self.right.get();
        let items = match (internal, files) {
            (Some(items), _) => Dropped::Panel(items),
            (None, DragFiles::Paths(paths)) => match parse_paths(&paths) {
                Some(sources) => Dropped::Files(sources),
                None => return DROPEFFECT_NONE,
            },
            (None, DragFiles::Unread) if hold.is_some() => Dropped::Unread,
            _ => return DROPEFFECT_NONE,
        };
        *app.pending_drop.borrow_mut() = Some(PendingDrop {
            items,
            panel: self.idx,
            target: spot.target,
            is_move: effect == DROPEFFECT_MOVE,
            allowed,
            ask,
            hold,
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

/// Dropped file paths, or None if any is unusable: not a full path, or a drive root
/// (copying a whole drive is not something a drop should start).
fn parse_paths(paths: &[Vec<u16>]) -> Option<Vec<WPath>> {
    paths
        .iter()
        .map(|p| WPath::parse_wide(p).filter(|w| w.parent().is_some()))
        .collect()
}

/// Whether a drop of `sources` may go into `target`, remembered for the last target: a
/// drag hovering over one folder asks again on every mouse move.
fn allowed_into(memo: &RefCell<Option<(WPath, bool)>>, target: &WPath, sources: &[WPath]) -> bool {
    if let Ok(memo) = memo.try_borrow()
        && let Some((t, ok)) = memo.as_ref()
        && t == target
    {
        return *ok;
    }
    let ok = dnd::drop_allowed(target, sources);
    if let Ok(mut memo) = memo.try_borrow_mut() {
        *memo = Some((target.clone(), ok));
    }
    ok
}

impl MainWindow {
    /// Makes the list of panel `idx` a drop target.
    pub(super) fn register_drop_target(&self, idx: usize) {
        let handler = ListDropTarget {
            app: self as *const Self,
            idx,
            offer: RefCell::new(Offer::Nothing),
            checked: RefCell::new(None),
            right: Cell::new(false),
            last_scroll: Cell::new(None),
        };
        // A failure only loses drops into this list, and the panel says so. A registration
        // replaced (none is expected) is revoked after the borrow has ended.
        match shell_dnd::register_drop_target(self.panels[idx].list(), Box::new(handler)) {
            Ok(reg) => {
                let old = self.panels[idx].drop_reg.replace(Some(reg));
                drop(old);
            }
            Err(e) => self.set_error(
                idx,
                format!(
                    "Dropping files into this panel is not available: {}",
                    e.message().trim_end()
                ),
            ),
        }
    }

    /// Ends the list's drop target registration (WM_DESTROY of the list).
    pub(super) fn revoke_drop_target(&self, idx: usize) {
        let reg = self.panels[idx].drop_reg.borrow_mut().take();
        if let Some(reg) = reg {
            reg.revoke();
        }
    }

    /// True while no drop may be taken: a modal dialog of ours is open (it disables this
    /// window), or an earlier drop still waits for its dialog.
    pub(super) fn drops_blocked(&self) -> bool {
        // SAFETY: valid HWND.
        let enabled = unsafe { IsWindowEnabled(self.hwnd()) }.as_bool();
        let pending = self.pending_drop.try_borrow().map_or(true, |p| p.is_some());
        dnd::drop_blocked(enabled, pending)
    }

    /// What a drag entering a list offers: our own drag's items, or the files of another
    /// program's.
    fn offer(&self, files: &DragFiles) -> Offer {
        if let Ok(drag) = self.drag_source.try_borrow()
            && let Some(items) = drag.as_ref()
        {
            return Offer::Items {
                sources: items.sources(),
                archive: items.archive.clone(),
            };
        }
        match files {
            DragFiles::None => Offer::Nothing,
            DragFiles::Unread => Offer::Unread,
            DragFiles::Paths(paths) => match parse_paths(paths) {
                Some(sources) => Offer::Items {
                    sources,
                    archive: None,
                },
                None => Offer::Nothing,
            },
        }
    }

    /// LVN_BEGINDRAG on `row` of panel `idx`: drags the marked items if the row is marked,
    /// else the row's item. Returns once the drag has ended (a modal loop).
    pub(super) fn begin_drag(&self, idx: usize, row: usize) {
        self.disarm_slow_click();
        self.end_inline_rename(true, None);
        // Computers and shares in a network place are no files to drag.
        if self.refuse_in_network(idx) {
            return;
        }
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
        let (data, effects) = if items.archive.is_some() || items.base.is_remote() {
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
    fn drop_target_at(&self, idx: usize, pt: POINT) -> Option<DropSpot> {
        let list = self.panels[idx].list();
        let mut client = pt;
        // SAFETY: valid HWND and a local point.
        unsafe {
            let _ = ScreenToClient(list, &mut client);
        }
        let st = self.panels[idx].try_st()?;
        let base = st.model.path()?.clone();
        let in_archive = st.archive.is_some();
        if let Some((row, _)) = listview::hit_test(list, client) {
            match st.model.row(row) {
                Some(Row::Parent) => {
                    if let Some((parent, _)) = base.parent() {
                        // `..` at an archive's root is the ordinary folder holding it.
                        let at_root = st.archive.as_ref().is_some_and(|l| l.inner.is_empty());
                        return Some(DropSpot {
                            target: parent,
                            row: Some(row),
                            in_archive: in_archive && !at_root,
                        });
                    }
                }
                Some(Row::Entry(_, e)) if e.is_dir() => {
                    return Some(DropSpot {
                        target: base.join(&e.name),
                        row: Some(row),
                        in_archive,
                    });
                }
                _ => {}
            }
        }
        Some(DropSpot {
            target: base,
            row: None,
            in_archive,
        })
    }

    /// `drop_target_at`, or None when nothing may be dropped there: no files offered, a
    /// drive root among them, into a dragged folder or the folder the items come from
    /// (`dnd::drop_allowed`, remembered in `memo` for the last target), into a non-zip
    /// archive, or between two archives.
    fn drop_target_ok(
        &self,
        idx: usize,
        pt: POINT,
        offer: &Offer,
        memo: &RefCell<Option<(WPath, bool)>>,
    ) -> Option<DropSpot> {
        let spot = self.drop_target_at(idx, pt)?;
        let (sources, source_archive) = match offer {
            Offer::Nothing => return None,
            // Rendered on demand: checked after the drop, when they are read.
            Offer::Unread => (None, None),
            Offer::Items { sources, archive } => (Some(sources), archive.as_ref()),
        };
        if spot.in_archive {
            let st = self.panels[idx].try_st()?;
            let zip = st
                .archive_index
                .as_ref()
                .is_some_and(|ix| ix.format == sc_core::archive::Format::Zip);
            if !zip {
                return None;
            }
            if let (Some(t), Some(s)) = (&st.archive, source_archive)
                && sc_core::archive::set_key(&t.archive) != sc_core::archive::set_key(&s.archive)
            {
                return None;
            }
        }
        if let Some(sources) = sources
            && !allowed_into(memo, &spot.target, sources)
        {
            return None;
        }
        Some(spot)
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
            match self.ask_drop_kind(drop.allowed) {
                Some(m) => is_move = m,
                None => return,
            }
        }
        let dropped = match drop.items {
            // The source renders its files now that its drag loop has ended (an archiver
            // extracts them). The rules wait for them: they could not be checked before.
            Dropped::Unread => {
                let sources = drop
                    .hold
                    .as_ref()
                    .and_then(AsyncDrop::read_paths)
                    .and_then(|paths| parse_paths(&paths));
                match sources {
                    Some(sources) if dnd::drop_allowed(&drop.target, &sources) => {
                        Dropped::Files(sources)
                    }
                    // `hold` goes with `drop`: the source learns the drop failed.
                    _ => {
                        self.set_error(drop.panel, "Drop: these files cannot go here".into());
                        return;
                    }
                }
            }
            other => other,
        };
        let mut items = match dropped {
            Dropped::Panel(d) => CopyItems::listed(d.panel, d.base, d.names, d.archive),
            Dropped::Unread => return, // read above
            Dropped::Files(sources) => {
                // The deepest folder holding them all, whichever came first; there is one:
                // items sharing none were refused at the drop.
                let Some(base) = dnd::drop_base(&sources) else {
                    return;
                };
                let names = sources
                    .iter()
                    .filter_map(|p| p.parent().map(|(_, leaf)| leaf))
                    .collect();
                CopyItems {
                    panel: drop.panel,
                    base,
                    names,
                    sources,
                    archive: None,
                    listed: false,
                    hold: None,
                }
            }
        };
        items.hold = drop.hold;
        self.copy_or_move_items(items, is_move, Some(&drop.target));
    }

    /// The menu of a right-button drop: Some(false) copy, Some(true) move, None cancel.
    /// What the source does not allow is greyed out.
    fn ask_drop_kind(&self, allowed: DROPEFFECT) -> Option<bool> {
        const COPY: usize = 1;
        const MOVE: usize = 2;
        const CANCEL: usize = 3;
        let mut pt = POINT::default();
        // SAFETY: the menu is created, shown and destroyed here; the labels outlive the
        // calls (the menu copies them). TrackPopupMenu re-enters wndproc: no borrow is held.
        let cmd = unsafe {
            let _ = GetCursorPos(&mut pt);
            let menu = CreatePopupMenu().ok()?;
            for (id, label, effect) in [
                (COPY, "&Copy here", DROPEFFECT_COPY),
                (MOVE, "&Move here", DROPEFFECT_MOVE),
            ] {
                let w = wide(label);
                let flags = if allowed.0 & effect.0 != 0 {
                    MF_STRING
                } else {
                    MF_STRING | MF_GRAYED
                };
                let _ = AppendMenuW(menu, flags, id, PCWSTR(w.as_ptr()));
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let w = wide("Cancel");
            let _ = AppendMenuW(menu, MF_STRING, CANCEL, PCWSTR(w.as_ptr()));
            let default = if allowed.0 & DROPEFFECT_COPY.0 != 0 {
                COPY
            } else {
                MOVE
            };
            let _ = SetMenuDefaultItem(menu, default as u32, 0);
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

#[cfg(test)]
mod tests {
    use super::parse_paths;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn dropped_paths_refuse_drive_roots_and_relative_paths() {
        assert_eq!(
            parse_paths(&[w(r"C:\a\b.txt"), w(r"D:\x")]).map(|v| v.len()),
            Some(2)
        );
        assert!(parse_paths(&[w(r"C:\a\b.txt"), w(r"C:\")]).is_none());
        assert!(parse_paths(&[w("relative.txt")]).is_none());
    }
}
