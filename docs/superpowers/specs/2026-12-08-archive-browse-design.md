# Archives as folders (read-only)

Date: 2026-12-08. Status: draft for approval.

## Intent

The user wants archives to behave as in Total Commander. A double click (or Enter) on an
archive opens it in the same tab as if it were a folder. Inside it you can browse, run a
file, view it (F3) and edit it (F4), and copy files out. They pointed at Atlas
(neondeex/atlas-filemanager) as prior art. It was analysed, and its useful ideas are folded
in here: an `{archive, inner}` location, a cached index, synthesized folders and
extract-to-temp. Its gaps are avoided: temp files that are never deleted, a bomb guard that
can be bypassed, 7z paths that are not sanitized, and extraction on the UI thread.

Step 1 (this design) is **read-only**: nothing is ever written into an archive. Saving edits
back into zip archives is a possible step 2. It is not designed here.

## Goals

1. **Enter an archive like a folder.** In a panel, Enter or a double click on a file with a
   supported extension opens it in the same tab.
   - The path bar shows `C:\dir\a.zip\sub`.
   - `..` goes up inside the archive. From the archive root it returns to the archive's
     folder with the cursor on the archive file.
   - History, tabs and saved sessions remember archive locations.
2. **Browse with the normal panel features.** These work inside archives as they do in
   folders: columns (name, ext, unpacked size, date, attributes), sorting, marking (Insert,
   Space, right button, masks), quick filter (Ctrl+S) and quick search.
3. **Open, view and edit a file inside.** Enter on a file inside an archive, F3 and F4
   extract just that file on a worker thread into a private temp folder. Then the file is
   launched (ShellExecute), opened in our viewer, or opened in the external editor.
   - F4 edits the temporary copy. A status line says the edited copy is not saved into the
     archive.
4. **Copy out (F5).** F5 inside an archive opens the existing F5 dialog: target, history,
   mask and "if the file exists". It extracts the selection to the target through the copy
   engine.
   - Conflicts, errors and the background progress window with Pause/Resume and Cancel all
     work as for normal copies.
   - F2 Queue also works.
5. **Formats:** zip, 7z, tar, tar.gz, tar.bz2, tar.xz. Which files Enter enters, and which
   need Ctrl+PgDn, is settled in "Decisions after review" 1.

## Non-goals (step 1)

- Writing into archives: copy or move into an archive, delete, rename, new folder, saving
  edited files back.
- RAR, and plain single-file `.gz`/`.bz2`/`.xz` (not tar).
- Passwords. An encrypted entry or archive shows a clear error ("Encrypted archives are not
  supported yet").
- Archives inside archives. Enter on an inner archive extracts it to temp and hands it to
  Windows, the same as any other file.
- Search (Alt+F7) inside archives, drag and drop, the Explorer context menu inside
  archives, and folder sizes inside archives.
- Auto-entering zip-based documents and packages on Enter (Office files, `.jar`, `.epub`
  and so on). Enter opens them as usual; Ctrl+PgDn enters them (see "Decisions after
  review" 1).

## Anti-goals

- **Writing outside the target.** No path from an archive entry may make us write outside
  the chosen target folder or our temp folder. This covers zip-slip, absolute paths, drive
  letters, `..`, device names (CON, NUL, COM1…), ADS colons, and trailing dots or spaces.
  These names are sanitized for display and extraction in every format.
- **Unbounded memory or disk use.** A crafted archive cannot exhaust memory or disk.
  Extraction streams in chunks. It never buffers a whole entry in memory, and it stops when
  the bytes produced exceed the entry's declared size.
- **Leftover temp files.** Temp files must not pile up. Our temp folder is removed at exit,
  and stale ones from crashed runs are removed at the next start.
- **UI blocking.** The UI thread never reads an archive. Building the index, extracting a
  file for F3/F4/Enter and F5 all run on worker threads.
- **Silent fallback to a folder.** A damaged archive must not quietly show as an empty
  folder. It shows an error in the panel and the tab stays where it was.

## Constraints

- Rust crates are allowed now: this is the first time the project takes real dependencies.
  - Prefer pure Rust: `zip` with deflate via `miniz_oxide`, `tar`, `flate2` (rust backend),
    `sevenz-rust2`, and a pure-Rust xz/lzma decoder where one exists.
  - A crate that builds static C code with `cc` is acceptable (bzip2) if no pure-Rust option
    works.
  - Exe size growth should stay under ~1.5 MB. Record it in `docs/metrics.md`.
- No async runtime. Use `std::thread` and the existing channels and patterns.
- Archive support lives in `sc-core` (UI-free, unit-tested). The panel/tab integration lives
  in `sc-app`.
- Existing behaviour for normal folders must not change, and every UI smoke test must keep
  passing.

## Approaches considered

1. **Rust crates in-process.** Chosen by the user. It is fast, works on Windows 10 and 11,
   and gives full control: our own cache, sanitizing, streaming limits and errors. The cost
   is the first dependencies and a bigger exe.
2. **Windows shell namespace (Explorer's compressed folders).** No dependencies, and RAR, 7z
   and tar are free on Windows 11 23H2+. But Windows 10 only gets zip, it is slow, and we
   would have little control over errors or passwords.
3. **Hybrid.** Crates, plus RAR through Windows 11 or an installed 7-Zip `7z.dll`. This gives
   the widest coverage but needs two code paths. Deferred.

For F5 copy-out, extraction plugs into the existing copy engine as a new *source kind*,
rather than unpacking into a staging folder and then running a normal copy. Staging would
write every byte twice and need twice the disk space. With a source kind, conflicts, errors,
overwrite safety (`.sc-tmp` then swap), progress, pause, cancel and the queue all come for
free.

## Design (decided)

### sc-core: `archive` module

```
crates/sc-core/src/archive/
  mod.rs       Format detection, ArchiveIndex, Entry metadata, open/list API, errors
  names.rs     entry-path normalization + sanitizing (shared by all formats)
  cache.rs     process-wide LRU (8 archives) keyed by path, validated by (size, mtime)
  zip.rs / sevenz.rs / tar.rs   one reader per format behind a small trait
  extract.rs   streaming extraction of one entry to a file, with limits, pause, cancel
```

- **Detection.** `detect(name) -> Option<Format>` checks the extension, longest match first
  (`.tar.gz` before `.gz`). When an archive is opened, its signature is checked, so a
  renamed file gives a clear error rather than garbage.
- **Index.**
  - It is built once per archive on a worker thread.
  - Every entry gets a normalized inner path: separators become `\`, and leading `\`,
    `.\` and duplicate separators are removed.
  - Missing parent folders are synthesized.
  - `__MACOSX\` and `.DS_Store` are hidden.
  - Each folder gets its listing as `Vec<sc_core::entry::Entry>`. The name and attributes
    are mapped as follows:
    - zip uses Windows external attributes when present, otherwise directory/read-only only;
    - 7z and tar map what they have.
  - mtime is converted to FILETIME. Size is the unpacked size.
  - Per entry, it also records whatever the reader needs to find the data again: the zip
    index, the 7z folder/entry, the tar offset or ordinal.
- **Sanitizing (`names.rs`).** It is applied to every name before it is shown or used as a
  file name. It applies the Atlas rules and fixes their gaps:
  - a component that is `..`, a drive (`C:`) or a root is dropped;
  - `<>:"|?*` and control characters become `_`;
  - trailing dots and spaces are trimmed;
  - device names get `_` appended.

  When two entries collide after sanitizing, the later one gets an automatic suffix. This
  rule applies to zip, 7z and tar alike.
- **Cache.** An LRU of 8 opened indexes, keyed by the archive's full path and validated by
  (size, mtime). It is held in `sc-core` behind a `Mutex`. Opening and listing happen
  outside the lock.
- **Extraction (`extract.rs`).**
  - `extract_entry(archive, entry, dst, ctl, counters) -> Result<(), i32>` streams the
    entry into `dst` in 256 KiB chunks.
  - It checks the copy engine's `Control` (pause and cancel) between chunks. It stops with
    an error if the output exceeds the entry's declared size (see "Decisions after
    review" 3).
  - It keeps the entry's mtime and the read-only, hidden and system attributes.
  - On failure or cancel it deletes `dst` if it created it, following the same rule as
    `copy_file`.
  - Solid 7z and compressed tar can only be read in order. So for a multi-file extraction
    of those formats, a single lane processes entries in archive order and reuses one open
    decoder. Zip may use the normal lanes.
- **Errors.** Errors are mapped to HRESULTs, with custom codes for "not an archive",
  "unsupported method", "encrypted" and "damaged". Each code gets its own UI text, like
  `E_SAME_FILE`.

### sc-core: copy engine source kind

- **Plan.** `JobSpec` gets a source that is either filesystem paths (today) or an archive
  location with entries: `{archive: WPath, inner_items: Vec<inner path>}`. The plan builder
  takes those items and their subtrees from the index instead of `scan`. The mask rules and
  target mapping stay the same.
- **Copy step.** `copy_one` calls `archive::extract_entry` in place of `copy_file` for
  archive sources. Overwrite still goes to `~name.sc-tmp` and is swapped in afterwards.
- **Move.** `Kind::Move` from an archive is refused, because archives are read-only.
- **Fallback.** "Use Windows copy" is never offered for archive sources.

### sc-app: tab location and commands

- **Location.** `TabState` gains an archive location: the archive's `WPath` plus a relative
  inner path, where empty means the root.
  - `PanelModel` keeps a display `WPath` (`archive\inner`) for headers and history, so
    sorting, marking, quick filter and search-as-you-type work unchanged.
  - Listing an archive location builds or fetches the index on a worker thread and feeds
    the same `ListEvent` batches.
  - Archive tabs have no watcher. Ctrl+R re-reads the index if the file's size or mtime
    changed.
- **Navigation.**
  - Enter or double click on a supported archive (Office documents excluded) enters it.
  - Ctrl+PgDn enters any supported file.
  - Enter on a folder inside the archive goes deeper. `..` goes up, and from the root it
    leaves the archive with the cursor on the archive file.
  - Back/forward history and saved tabs store the display path. On restore, a path is split
    at the first component that is an existing file with a supported extension. If the
    archive is gone, the tab falls back to its folder.
- **Commands inside an archive.**
  - Enter on a file, F3 and F4 extract to temp, then launch, view or edit.
  - F5 extracts. When the other panel is also inside an archive, F5 is refused (read-only).
  - These are refused with "Archives are read-only": F6, Shift+F6/inline rename, F7, F8,
    Del, Change Attributes, and the context menu (a short right-button long-press and the
    Menu key show the message instead).
  - F5 or F6 *into* an archive from the other panel is refused the same way.
- **Temp folder.**
  - Files go to `%TEMP%\StasevCommander\<pid>\<n>\<name>`, with a fresh numbered subfolder
    per extraction so names never clash.
  - At exit the `<pid>` folder is deleted (best effort; a file still open in an editor is
    left).
  - At start, `<pid>` folders whose process is not running are deleted.
  - A file already extracted, unchanged and for the same archive (size, mtime) is reused for
    repeated F3.
- **Feedback.** While an index is built, the panel shows its usual loading state. While a
  file is extracted for F3/F4/Enter, the status line shows "Extracting name…". It is
  cancellable with Esc if it takes long.

## Testing and evidence

- **sc-core unit tests.** Small archives are generated in the tests themselves (zip, tar,
  tar.gz, tar.bz2, tar.xz, 7z) and cover:
  - listing, synthesized folders and metadata;
  - sanitizing: zip-slip, absolute paths, devices, ADS, collisions;
  - a forged declared size stopped, and the free-space pre-check refusing an oversized extraction;
  - an encrypted entry giving a clear error;
  - tar hard links resolved, symlinks listed but skipped, special entries hidden;
  - the Mark of the Web copied from the archive to extracted files;
  - extraction of one entry, plus pause and cancel cleanup;
  - cache invalidation on (size, mtime).

  A small fixture set may be checked in under `crates/sc-core/tests/fixtures/archive/` if a
  format (7z) cannot easily be written from tests.
- **Copy-engine tests.** F5-style extraction of a folder subtree to a target. Conflicts,
  overwrite via `.sc-tmp`, cancel leaving no partial file, and solid 7z extracted in order
  with one decoder.
- **UI smoke test** (`scripts/smoke_archive.ps1`):
  - enter a zip, go down a folder and back with `..` to the archive file;
  - F3 on a text file opens the viewer;
  - F5 extracts to the other panel;
  - F8 shows "Archives are read-only";
  - temp folder gone after exit.
- **Metrics.** Exe size before and after. Time to list a large zip (10,000 entries) and a
  1 GB tar.gz.

## Decisions after review

The builder check raised these questions. Each one is decided here as Claude's call, so the user
can check them while reading.

1. **What counts as an archive, and how its place in a path is remembered.**
   - **Enter and double click** enter only files with these extensions: `.zip`, `.7z`,
     `.tar`, `.tar.gz`, `.tgz`, `.tar.bz2`, `.tbz2`, `.tbz`, `.tar.xz`, `.txz`. Zip-based
     documents and packages (`.jar`, `.war`, `.ear`, `.apk`, `.cbz`, `.epub`, Office files)
     open as usual on Enter.
   - **Ctrl+PgDn** enters any file whose *content* is a supported archive, whatever its
     extension. Detection reads the header bytes: the zip, 7z and ustar signatures, and for
     gzip, bzip2 or xz, the decompressed stream has to start with a tar header.
   - **Saving.** Saved tabs and history store the archive location explicitly, not just a
     display path: the archive's full path and the inner path. In the INI this is
     `Tab{i}Archive` / `Tab{i}Inner` next to the existing keys. Old INIs without those keys
     keep working.
2. **Links and special entries inside archives.**
   - We never create a real link from an archive.
   - **Hard links** (tar) are resolved to the entry they point to inside the archive. They
     are listed and extracted with that entry's contents. A hard link to a missing or later
     entry is reported as failed.
   - **Symbolic links** (tar, and zip with a Unix symlink mode) are listed with a link mark
     and their target text. Extracting or opening one is skipped and reported as "link not
     copied", like the copy engine's `links_not_copied`.
   - **Devices, FIFOs and other special entries** are hidden.
3. **Limits against archive bombs and runaway disk use.** These replace the ratio rule in
   the Design section.
   - Extraction never writes more than the entry's declared unpacked size. If the stream
     produces more, the entry fails with "damaged archive" and the partial file is deleted.
     This works for every format, because zip, 7z and tar all record unpacked sizes.
   - Before an F5 extraction, and before a temp extraction, the sum of declared sizes is
     checked against the target volume's free space. If it does not fit, nothing starts and
     the error says how much space is needed.
   - No compression-ratio rule. Zero-filled images and sparse data legitimately pass any
     fixed ratio. The declared-size cap and the free-space check bound the output instead.
   - During F5, a tripped limit is an ordinary per-file error (Retry / Skip / Skip all /
     Cancel).
4. **Mark of the Web.** If the archive has a `Zone.Identifier` stream (it was downloaded),
   that stream is copied to every file extracted from it, both temp files for
   Enter/F3/F4 and F5 targets, as Explorer does. So SmartScreen and Office Protected View
   still apply to files from downloaded archives.

## Left to the builder

- Exact crates and versions within the constraints, and the reader trait's shape.
- Wording of messages.
- Whether Ctrl+R re-validates automatically on tab focus.
- Fixture generation details.
