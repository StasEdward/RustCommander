# Drag and drop (design, approved 2026-12-09)

## Intent
Files and folders are dragged with the mouse, as in Total Commander: between the two
panels, from a panel to Explorer, the desktop or any other application, and from Explorer
into a panel. Dropping into a panel never acts at once: it opens the F5/F6 dialog with the
target filled in, so a slip of the mouse costs nothing.

## Behaviour (approved)
- Dragging starts with the left button (the right button keeps its TC marking role). The
  row under the mouse is dragged; if it is marked, all marked items are dragged.
- Drop on a panel's empty area or on a file row: into the panel's folder. Drop on a folder
  row: into that folder (the row is highlighted while hovering). Drop on `..`: into the
  parent folder.
- A drop into a panel opens the F5 Copy dialog, or F6 Move with Shift held at the drop.
  The cursor shows copy or move accordingly. Enter starts the job in our copy engine
  (progress window, queue, conflicts) like F5/F6 do.
- From Explorer (or any app offering files): the same dialog. A right-button drop shows a
  small menu first: Copy here / Move here / Cancel.
- To Explorer, the desktop, other apps: they receive the standard shell file list and do
  the work themselves (Explorer's own copy/move rules apply). Hovering over a taskbar
  button brings that window forward (Windows does this for every drag).
- From an archive panel items can be dragged into the other panel only (our engine
  extracts them). Into an archive panel: zip only, as with F5.
- Refused (no-drop cursor): onto the folder being dragged or one inside it, onto the panel
  folder the items already are in, data without real files (virtual files, text).

## Non-goals (this round)
- Dragging out of an archive to Explorer (would need extraction on the fly).
- Tabs and drive buttons as drop targets.
- An elevated Rust Commander cannot receive drops from a normal Explorer (Windows UIPI).

## Approaches
- **Native OLE drag and drop throughout (chosen).** Each list is an `IDropTarget`; a drag
  starts from `LVN_BEGINDRAG` with `SHDoDragDrop` and a shell data object for the paths,
  so every shell target understands it. An internal drag is recognised by the window's
  own "drag in progress" state (OLE runs the drag loop on our UI thread), so it needs no
  private clipboard format. One mechanism, standard drag images and cursors.
- Own capture-based drag inside the window, OLE only past its edge: two mechanisms that
  look and behave differently, with a seam between them. No gain.
- `WM_DROPFILES` for incoming files: no hover feedback, no refusal, no right-button drop,
  and nothing for outgoing drags.

## Builder's calls
- All COM code in `sc-shell` (`dnd.rs`): `OleApartment` (the UI thread needs
  `OleInitialize` instead of `CoInitializeEx`), the shell data object for paths, an
  empty data object (archive drags), `SHDoDragDrop`, `CF_HDROP` reading and a `DropTarget`
  (`#[implement(IDropTarget)]`, already available in the `windows` crate) that forwards to
  a Rust trait and drives `IDropTargetHelper` for drag images.
- `Drop` never opens the dialog itself: it records the drop and posts a message, so
  Explorer's drag loop is not blocked by our modal dialog. It reports `DROPEFFECT_COPY`
  to the source, so a source never deletes anything because of our answer; the real
  move (if chosen) is done by our engine.
- The F5/F6 flow (`copy_or_move`) is split so that a drop supplies the items and the
  default target; the dialog, history, password and job start are shared.
- Pure decisions (target folder for a drop point, refusal rules, copy/move from key
  state) are plain functions with unit tests.
- Lists scroll when a drag hovers near their top or bottom edge.
