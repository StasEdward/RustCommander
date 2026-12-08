# Writing into zip archives

Date: 2026-12-08. Status: draft for approval.

## Intent

Rust Commander opens zip, 7z, tar and RAR archives like folders, read-only
(`2026-12-08-archive-browse-design.md`, `2026-12-08-rar-design.md`). The user wants to
finish the archive work the Total Commander way: inside a **zip** archive every panel
operation works as in a folder. This is step 2 of the archive plan ("save back into zip,
then copy/delete inside zips"). The other formats stay read-only.

## Goals

1. **Copy and move into a zip (F5/F6).** With a zip shown in the other panel (or a target
   path inside a zip typed in the F5 dialog), files and folders from disk go into it.
   - The existing F5 dialog, its "only files of this type" mask and "if the file exists"
     mode, conflict questions (overwrite, skip, overwrite older, rename, each with "all"),
     errors with Retry/Skip, background progress window with Pause/Resume/Cancel, and the
     F2 queue all work as for normal copies.
   - F6 into a zip deletes the sources from disk only after the archive was written
     successfully.
2. **Move out of a zip (F6).** F6 from a zip to disk extracts, then removes the moved
   entries from the archive.
3. **Delete (F8/Del) inside a zip.** After a confirmation that says the files are removed
   from the archive for good (there is no Recycle Bin inside an archive).
4. **New folder (F7)** inside a zip.
5. **Rename (Shift+F6 and the in-place click rename)** of files and folders inside a zip;
   a folder rename renames everything below it.
6. **Save an edited file back (F4).** As in Total Commander: when the editor that F4
   started ends and the temp copy has changed, ask "Update <name> in <archive>?" (Yes/No).
   For editors that hand the file to an already open window and end at once, a small
   non-modal window says "Editing <name>, click Done when you have finished" and asks the
   same question on Done. If the archive changed on disk since the file was extracted, the
   question says so.
7. **The panel shows the result.** Tabs that show the changed archive refresh after each
   write; the cursor lands on the new or renamed entry.

## Non-goals

- Writing 7z, tar or RAR (they stay read-only, with a text saying only zip archives can be
  changed).
- Creating new archives (Alt+F5 "pack"): a separate step.
- Copying from one archive into another archive (within the same zip is in scope, see
  "Decisions after review" 2).
- Passwords: adding to or creating encrypted zips. Existing encrypted entries are kept as
  they are when the archive is rewritten.
- Changing attributes or properties of entries inside a zip.
- Drag and drop into archives.

## Anti-goals

- **Never a broken archive.** A failure, Cancel, a full disk, a crash or a power loss in
  the middle of a write leaves the original archive exactly as it was.
- **Never lose data in a move.** Sources are deleted only after their copy is safely in
  place (the archive replaced for moves into a zip; the files extracted for moves out).
- **No silent recompression.** Entries that do not change are copied byte for byte
  (compression method, encryption, times and order stay as they were).
- **No freezing the UI.** All writes run on worker threads; big archives show progress.

## Approaches

1. **Rewrite on every change (chosen).** Write a new archive next to the original: copy
   unchanged entries raw (the `zip` crate's `raw_copy_file` / `raw_copy_file_rename`, no
   recompression), add or replace the changed ones, leave out deleted ones; then replace
   the original atomically. Safe by construction; costs a full copy of the archive per
   operation (fast: raw copy, no compression), so one operation's whole selection goes into
   one rewrite.
2. **Append in place.** Instant for additions, but delete and rename need a rewrite anyway,
   replaced entries stay as dead weight, and a crash while appending can corrupt the
   archive. Rejected.

## How it fits (decided)

- **Writable** means: the panel shows a zip (`Format::Zip`, whatever the extension, also
  when entered with Ctrl+PgDn). For other formats the existing read-only guards stay, with
  the text "Only zip archives can be changed".
- **One write = one rewrite job**, run by the copy engine (its job thread, progress window,
  pause/cancel, queue). Additions are compressed with Deflate (level 6); directories get
  their own entries; names are stored as UTF-8 with the flag set; Zip64 is used when
  needed; modified times and DOS attributes of added files are kept.
- **Atomic replace:** the new archive is written to a temp file in the archive's own folder
  (`<name>.rc-tmp-<pid>-<n>`), flushed, then `ReplaceFileW` swaps it in (keeping the
  original's attributes, ACL and alternate streams such as the Mark of the Web). On any
  failure or Cancel the temp file is deleted and the original is untouched. Free space is
  checked first (original size plus the bytes added).
- **Locks and concurrency:** a write fails cleanly if another program holds the archive
  open for writing. Writes to an archive wait for other jobs that read from or write to the
  same archive (they queue behind them), so a running F5 out of the archive never sees the
  file replaced under it.
- **Conflicts inside the archive** compare the existing entry's size and modified time with
  the source, through the existing conflict question.
- **After a write** the index cache sees the new size/mtime (rebuilt on next listing), the
  tabs showing that archive are refreshed, and any temp copies from it are invalidated.
- **F4 tracking:** F4 inside a zip starts the editor with `ShellExecuteEx` and keeps the
  process handle (worker thread waits). It records the temp file's size/mtime and the
  archive's stamp at extraction. "Ends at once" means within 2 seconds with the file
  unchanged.

## Left to the builder

- Module layout (expected: a `zip_write` module in `sc-core::archive` for the rewrite, a
  job kind in `copy::job`), the temp file naming detail, how conflicts are surfaced from the
  rewrite (decided per entry before writing, like the copy engine's plan).
- The confirmation and the "Editing… Done" window's look, built like the existing dialogs.
- Tests: the rewrite against real zips (raw copy keeps bytes and order; add, replace,
  delete, rename, folder rename; failure and Cancel leave the original byte-identical; a
  temp file is never left behind), UI smoke for F5 into a zip, F8 inside and F4 save-back.

## Decisions after review

1. **Replacing an encrypted entry (user's decision).** When F5/F6 "overwrite" or an F4
   save-back would replace an encrypted entry with a plain one, the user is warned and asked:
   "<name> is encrypted in the archive; the new version will be saved without a password.
   Continue?" Yes / No (No skips that file). F4 on an encrypted entry is tracked as usual
   (the password was already asked to open it). Removing encrypted entries (F8, F6 out)
   needs no warning.
2. **Copy and move inside the same zip (user's decision).** F5/F6 between folders of the
   same zip, and F6 to a new path inside it, work without extracting: entries are copied raw
   under their new names (a move drops the old names in the same rewrite). Rename (Goal 5)
   is the same operation with one item. Conflicts use the normal question.
3. **Pending F4 edits at exit (user's decision).** If an editor started by F4 is still
   running, or an edited temp copy was not saved back, closing the program asks
   "N edited files are not saved into their archives": Update and exit / Exit without
   saving / Cancel. "Update and exit" runs the save-back writes and exits when they are done.
4. **The last entry removed (my call).** The archive stays, as an empty zip (22 bytes); the
   file itself is never deleted by a delete inside it.
5. **Readers and writers of one archive (my call).** Each archive has a reader/writer gate
   in `sc-core` used by copy jobs, `archive_temp` extractions (Enter/F3/F4) and writes:
   - a write waits until the reads and writes running on that archive finish, and any read
     or write started meanwhile waits for it (shown in its window as waiting);
   - this happens whether or not the job was put in the F2 queue;
   - panel listings do not take the gate (they read headers once and the cache stamp
     catches a replaced file).
