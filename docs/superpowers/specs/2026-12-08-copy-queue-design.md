# Copy/move engine with background windows, pause and resume

Date: 2026-12-08. Status: draft for approval.

## Intent

F5/F6 should work the way they do in Total Commander, which the user likes. Today they open a plain
"path" input box and hand the job to Explorer (`IFileOperation`), which shows Explorer's own
progress window and cannot pause or run in our UI. The user wants:

- a TC-style copy/move dialog;
- multi-threaded copy and move;
- every operation running in the background, in its own non-modal window;
- pause and resume while the program is open.

## Goals

1. **F5/F6 dialog, TC style.** It has:
   - a title line such as "Copy 3 files, 1 folder to:";
   - the target path, prefilled with the other panel's folder, with a history dropdown;
   - an "Only files of this type" mask (default `*.*`);
   - an overwrite mode: Ask / Overwrite all / Skip all / Overwrite older / Rename automatically;
   - buttons **OK**, **F2 Queue** and **Cancel**.
2. **A progress window per job.** It is a non-modal top-level window, and the panels stay usable
   while it is open. It shows:
   - the current source and target;
   - a progress bar for the current file and one for the total by bytes;
   - files done out of total, speed and time left;
   - buttons **Pause/Resume** and **Cancel**.

   Several jobs can run at once. F2 puts a job into one shared queue, which runs its jobs one
   after another; a queued job shows "Waiting in queue" in its window.
3. **Conflict dialog, TC style.** It shows the source and the target (size, date, attributes) and
   offers: Overwrite / Overwrite all / Skip / Skip all / Overwrite all older / Rename / Rename all
   (automatic name) / Cancel. The dialog shows the target's attributes; a read-only, hidden or
   system target needs no separate question (see "Decisions after review", 6).
4. **Error dialog for a file:** Retry / Skip / Skip all / Cancel. When writing is refused because
   administrator rights are needed (access denied on the target folder), the dialog also offers
   "Use Windows copy": the rest of the job goes to the existing `IFileOperation` path, which can
   ask for UAC.
5. **Faster than today for many small files and no slower for large ones.** This is checked with a
   benchmark against the current `IFileOperation` path. Atlas reports 5.6× over Explorer for
   2,000 small files with parallel `CopyFile2`.

## Non-goals

- Resuming a job after the program closes or the PC restarts (the user chose: pause/resume only
  while the program runs). Closing the program with jobs running asks "N operations are running.
  Stop them and exit?" and cancels them.
- A speed limit, verifying copies with a hash, copying NTFS permissions (the target inherits, as
  with Explorer), undo.
- Delete (F8), new folder and rename keep using `IFileOperation` (Recycle Bin, Explorer dialogs).

## Anti-goals (a failure even if it "works")

- Losing data: a move never deletes a source file before its copy finished successfully. A cancel
  or failure never leaves a half-written target behind; `CopyFile2` deletes a partial target on
  cancel, and our code makes sure of it after an error.
- Overwriting anything without an explicit answer or a chosen overwrite mode.
- Blocking the UI thread on disk or network I/O.
- Following directory links into loops: the walk never recurses through a symlink or junction
  inside the tree (see "Decisions after review", 2).

## Constraints

- Win32/GDI app, no new runtime (no Tokio/rayon); plain `std::thread` + channels like the rest of
  sc-core. The windows crate 0.101 is already a dependency.
- Look and theming must match the existing dialogs (`crates/sc-app/src/dialog.rs`, dark mode via
  `DarkMode`/`Theme`), per-monitor DPI, keyboard driven (Enter = OK, Esc = Cancel, F2 = Queue).
- Engine code testable without UI (unit tests on temp folders), like `listing`/`search`.
- Existing behaviours kept: a plain name typed for a single item copies/renames within the same
  folder; "source and target folder are the same" is refused.

## Approaches

Considered for the engine (chosen by the user: **1**):

1. **`CopyFile2` per file, our own queue and threads.** Windows copies data and metadata
   (attributes, times, alternate data streams, sparse, EFS). It also uses SMB server-side copy,
   ODX and ReFS block cloning where available. Pause/cancel come from the progress callback.
   The trade-off is that a speed limit or a hash check could only be added roughly later.
2. **Own `ReadFile`/`WriteFile` engine (unbuffered, double-buffered).** It gives full control (exact
   speed limit, hash on the fly), but we would have to copy streams, attributes, sparse and EFS by
   hand, which risks data loss, and it is no faster: it loses server-side copy, ODX and block
   cloning.
3. **Keep `IFileOperation`, run it in the background behind our own window.** It cannot pause.
   Rejected.

## Design (decided)

### Modules

```
crates/sc-core/src/copy/        engine, no UI
  mod.rs      CopyJob, JobSpec, events, public API
  plan.rs     scan: expands sources into a list of dirs/files with sizes (uses listing::enumerate)
  worker.rs   lanes, CopyFile2 wrapper, pause/cancel, move logic
  names.rs    automatic rename ("name (2).ext"), mask filtering, conflict policy decisions (pure)
crates/sc-app/src/
  copy_dialog.rs    F5/F6 dialog
  copy_window.rs    progress window (one per job), conflict and error dialogs
```

### Engine

- **Job lifecycle:** Scanning → Running ⇄ Paused → Done / Cancelled / Failed.
  - The scan runs first on the job's thread. It records every directory and file under the
    sources that matches the mask, never recursing into links, and sums the totals, so the window can show progress and time left from the start.
  - Directories are created on the target before their files, keeping attributes.
  - Directory timestamps are set after all their files have been copied, because adding files
    changes them.
- **Lanes (threads per job):**
  - One "large" lane copies files of 64 MiB or more, one at a time, together with N−1 "small"
    lanes for the rest. N = min(8, CPUs).
  - If the source or target is on a disk with a seek penalty (`storage::has_seek_penalty`), there
    is a single lane.
  - Lanes take work from a shared index under a mutex. No per-file allocation beyond the path.
- **`CopyFile2` flags:**
  - always `COPY_FILE_COPY_SYMLINK` (copy file links as links) and `COPY_FILE_FAIL_IF_EXISTS`,
    since conflicts are resolved by us before the call. An overwrite copies to a temporary
    name, as described in "Decisions after review", 1;
  - `COPY_FILE_NO_BUFFERING` for files of 256 MiB or more.
- **Progress:** lanes add bytes and files to atomics from the `CopyFile2` callback
  (`COPYFILE2_CALLBACK_CHUNK_FINISHED`). The window reads them on a 150 ms timer, so the UI does
  not depend on how fast events arrive. Speed is a moving average over the last 3 s.
- **Pause:** a per-job flag with a `Condvar`.
  - Lanes check it before taking the next file.
  - A file already being copied pauses *inside* the progress callback, which waits on the
    `Condvar`. The handles stay open and resume is instant with no re-copy.
  - The trade-off: files being copied stay open (locked) while paused.
- **Cancel:** the flag wakes paused lanes; the callback returns `COPYFILE2_PROGRESS_CANCEL`
  (Windows deletes the partial target). Files not yet started are not touched.
- **Conflicts:**
  - Before copying a file, the lane checks whether the target exists. If it does and the
    overwrite mode is Ask, the lane sends a conflict event and waits for the answer. Other lanes
    keep copying until they also need an answer; questions are asked one at a time.
  - Answers ending in "all" update the job's policy for later conflicts.
  - "Overwrite older" compares last-write times.
  - Overwriting a read-only, hidden or system target clears those attributes first.
- **Errors:** an error event carries the HRESULT; the lane waits for Retry / Skip / Skip all /
  Cancel. Access denied when creating in the target folder is reported as "needs administrator";
  the UI then offers "Use Windows copy" (limits in "Decisions after review", 5).
- **Move:**
  - Within one volume (same volume serial / volume path), each top-level item is moved with
    `MoveFileExW`, which is instant. Conflicts are resolved first; the item uses
    `MOVEFILE_REPLACE_EXISTING` only after an overwrite answer. If a directory move hits a
    conflict inside the folder, that folder falls back to the cross-volume method.
  - Across volumes: each file is copied, then its source is deleted only after `CopyFile2`
    succeeded. Source directories are removed at the end if they are empty.
  - Cancel leaves the sources that were not moved yet.

### UI

- The F5/F6 dialog replaces `ask()` in `copy_or_move`. It is modal and short-lived (like now).
- OK starts the job immediately; F2 adds it to the queue. Either way a progress window opens and
  focus returns to the panel.
- The progress window is an owned top-level window, so it minimizes with the main window, but it
  can be moved, put behind other windows, or minimized on its own. It closes itself when the job
  is done; if anything was skipped or failed, it stays open with a summary.
- Conflict and error dialogs are modal to their progress window only, so the panels stay usable.

Text sketches:

```
┌ Copy ────────────────────────────────────────────┐
│ Copy 3 files, 1 folder to:                        │
│ [D:\Backup\                                    ▾] │
│ Only files of this type: [*.*                  ]  │
│ If the file exists: [Ask                       ▾] │
│                       [ OK ] [ F2 Queue ] [Cancel]│
└───────────────────────────────────────────────────┘

┌ Copying 42% — 1.2 GB of 2.9 GB ─────────────────┐
│ From: C:\Photos\2026\IMG_0412.CR3                 │
│ To:   D:\Backup\2026\IMG_0412.CR3                 │
│ [██████████░░░░░░░░░░░] file 51%                  │
│ [████████░░░░░░░░░░░░░] total 42%                 │
│ 1,204 of 2,880 files · 312 MB/s · 0:06 left       │
│                           [ Pause ] [ Cancel ]    │
└───────────────────────────────────────────────────┘
```

## Testing and evidence

- Unit tests on temp trees cover:
  - copying a nested tree with attributes and times kept;
  - mask filtering;
  - each conflict policy and automatic rename;
  - pause, then resume during a large file;
  - cancel leaving no partial target;
  - a same-volume move;
  - a cross-volume move, run only if a second fixed drive exists (skipped otherwise);
  - a read-only target;
  - a directory junction not followed.
- `examples/copy_bench.rs` compares the new engine with `IFileOperation` on 2,000 small files and
  one 2 GB file, same disk and disk to disk. The results go into `docs/metrics.md`.
- A UI smoke test (`scripts/smoke_copy.ps1`) covers F5 with OK, F2 queue, Pause/Resume, a
  conflict answered "Skip all", and exiting with a running job.

## Decisions after review

The builder check raised these questions. Each one is decided here as Claude's call, so the user
can check them while reading.

1. **How an overwrite happens.** The source is copied to a temporary name in the target folder
   (`~name.sc-tmp`, hidden). Only after `CopyFile2` succeeds is it swapped in with
   `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`. The old target survives any failure or cancel, which
   follows the anti-goal of never losing data.
   - Cost: the target folder needs room for both files for a moment.
   - The new file inherits the folder's ACL, exactly as if the old one had been deleted first.
     Hard links to the old target are not kept.
   - A full disk is reported as a normal error (Retry / Skip / Cancel).
   - Read-only, hidden and system attributes on the old target are cleared before the swap.
2. **Links.**
   - Only name-surrogate reparse points count as links: symlinks and junctions.
   - OneDrive and other cloud folders, dedup folders and similar are walked and copied like
     normal folders. Copying a cloud placeholder downloads it, as in Explorer and in our search.
   - A directory link the user selected directly is followed: its contents are copied, and links
     inside it are not followed.
   - A directory link deeper in the tree is not copied. It is listed in the end summary as
     "link not copied".
   - A file symlink is copied as a link. If that fails with `ERROR_PRIVILEGE_NOT_HELD` (no
     Developer Mode), the file's contents are copied instead.
3. **The "Only files of this type" mask.**
   - It uses the existing `sc_core::mask` syntax (`;` lists, `|` exclusions), the same as Select
     Group and search, so the app behaves consistently. A pattern without wildcards is a
     substring, as there.
   - The mask applies to files only, including files selected directly. Directories are always
     walked.
   - With `*.*`, empty folders are copied too. With any other mask, a target folder is created
     only when at least one file inside it matches.
   - A same-volume move with a mask other than `*.*` moves file by file instead of moving whole
     folders.
4. **How the target box is read (TC rules).**
   - A path ending in `\`, or an existing folder, means "into this folder". A missing folder
     written with a trailing `\` is created.
   - With one source item, a full path that is not an existing folder means "copy/move under
     this name" (the parent must exist).
   - With several items, a path that does not exist is created as the target folder.
   - A plain name (no path) for one item still copies or renames within the same folder.
5. **"Use Windows copy".** It is offered only for top-level items not started yet, and only when
   the mask is `*.*`. With a mask, the failing file just gets the normal Retry / Skip / Cancel.
   Explorer then asks its own conflict questions for those items; the dialog says so.
6. **Read-only targets.** No separate "read-only, overwrite anyway?" question.
   - The conflict dialog shows the target's attributes, and its answer decides.
   - A mode chosen up front (Overwrite all, Overwrite older) covers read-only targets too.

## Left to the builder

- Exact control layout and sizes, reusing `dialog.rs` helpers.
- History storage for the target dropdown (INI section like `[CommandHistory]`).
- Wording of status texts.
- Whether the queue runs in its own thread or reuses one job's thread.
