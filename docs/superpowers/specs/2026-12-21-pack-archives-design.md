# Packing new archives (Alt+F5) — design

## Intent

The app reads zip, 7z, tar and RAR and writes into zips, but cannot make an archive. The user
asked to finish the archive items of the roadmap in order; this is the second, after passwords.
The user approved the dialog and the behaviour below on 2026-12-21.

## Goals

- **Alt+F5**, and *Files > Pack...*, pack what F5 would copy: the marked files and folders of
  the active panel, or the one under the cursor. Folders go in with all they hold. Names in the
  archive are relative to the panel's folder.
- The dialog:

  ```
   Pack files
    Pack 3 files, 1 folder to the archive:
    [ D:\Backup\Photos.zip                               v ]
    Format: (•) zip  ( ) 7z  ( ) tar  ( ) tar.gz  ( ) tar.bz2  ( ) tar.xz
    Compression: [ Normal v ]   (Store / Fast / Normal / Maximum)
    [ ] Encrypt with a password      (zip and 7z)
    [ ] Move to the archive (delete the originals afterwards)
                                 [ OK ]  [ F2 Queue ]  [ Cancel ]
  ```

  - The prompt counts as F5's does ("Pack "a.txt" to the archive:" for one item).
  - The default path: the other panel's folder, the name of the one item (without its
    extension) or else of the active panel's folder, and the format's extension. Choosing
    another format changes the extension of the typed path. The list holds the F5 history.
  - Compression is disabled for tar; Encrypt is disabled for the tar formats.
  - Encrypt asks for the password on OK, twice; Cancel there goes back to the dialog. zip
    entries are encrypted with AES-256; 7z data and names with AES-256.
  - The last format, compression and the Move box are kept while the app runs.
- The job is a background job like a copy: progress window, pause, cancel, F2 queue, errors
  per file with Retry / Skip. Files that cannot be read are reported, the rest is packed.
- **No partial archive**: a new archive is written to a temporary file next to the target and
  renamed to the target only when it is complete. Cancel or a failure removes the
  temporary file.
- **The target exists**:
  - a zip: the files are added to it, as F5 into a zip does (conflicts asked per file);
  - any other format: the dialog asks "Replace D:\Backup\Photos.7z?" before the job; No goes
    back to the dialog;
  - a folder of that name: refused in the dialog.
- **Move**: the sources are deleted only after the archive is complete, as F6 into a zip.
- Packing the archive into itself, or a folder that holds it, is refused for that item, as
  F5 into a zip refuses it.
- Afterwards the other panel shows the new archive (it refreshes as after a copy).

## Non-goals

- Self-extracting archives, volumes, one archive per file.
- Packing items from inside an archive or from an SSH server (the dialog says so).
- Adding to an existing 7z or tar (the next step of the roadmap).
- Remembering the format between runs, a compression setting per format, a tar with
  ownership or Unix modes.

## Anti-goals

- A half-written or empty archive left behind after Cancel, an error or a crash (a crash may
  leave the temporary file, never a broken target).
- A source deleted when its data is not in the finished archive.
- A password in the settings file, or on disk outside the encrypted archive.
- Any change to F5, F6 or F5 into a zip.

## Constraints

- Copy jobs (`sc-core/src/copy/job.rs`) scan sources into a `Plan` (`scan`), and F5 into a zip
  turns that plan into `ZipChange`s written by `zip_write::rewrite` under the archive's write
  gate, with conflicts asked through `decide_conflict`; `zip_write::rewrite` needs an existing
  zip and writes new entries with Deflate level 6, not encrypted.
- `JobSpec.target_archive` marks F5 into a zip; the app builds it in `window.rs`
  (`copy_or_move`) from the F5 dialog (`copy_dialog.rs`).
- Writers available (a throwaway test on 2026-12-21 wrote and read them back):
  `zip` 9 with `aes-crypto`; `sevenz-rust2` 0.25 with `compress` and `aes256`
  (`ArchiveWriter`, `set_content_methods`, `set_encrypt_header`); `tar` with `flate2`
  (gzip), `bzip2` 0.6 and `lzma-rust2` (`xz`, needs its `encoder` feature).
- No new crate; the new features grow the exe, to be measured and noted in metrics.md.

## Approaches

1. **Pack as a kind of copy job** (picked). The job takes a `pack` description (format, level,
   password) with the target archive. For zip it is F5 into a zip: an empty zip is created
   first if there is none, and the rewrite writes new entries with the chosen level and
   password. For 7z and tar a new writer goes through the plan in one stream into the
   temporary file. Progress, pause, cancel, queue, errors and Move come from the copy job.
2. **A packer of its own beside the copy jobs**: dropped, it would repeat scanning, progress,
   conflicts and Move.
3. **Through an installed 7-Zip**: dropped, the app does not depend on other programs.

## Decided

- The dialog, the formats, the options, Replace for non-zip formats, adding into an existing
  zip, Move after the archive is complete (the user, 2026-12-21).
- My calls: 7z solid (7-Zip's default); the levels map to zip Deflate 0/1/6/9, 7z LZMA2
  presets 0/1/5/9 (Store: copy method), gzip/bzip2/xz levels 1/6/9 for Fast/Normal/Maximum
  with Store meaning the plain tar; the password asked twice; empty folders are kept as
  entries; file times kept (modification time), attributes kept in zip and 7z.

## Left to the builder

- Where the pack options live in `JobSpec` and how the job branches; the writer module
  (suggested `sc-core/src/archive/pack.rs`, tested without a window).
- How an empty new zip is removed when the zip path fails or is cancelled.
- Error codes for a writer failure; how a read error of a source in the middle of a 7z or tar
  stream is asked (Retry / Skip of that file, without breaking the stream).
- The dialog's layout and ids, the menu item, the help text.
- Tests: each format written and read back by the app's own readers (names, sizes, times,
  folders, encrypted entries opening with the password), Cancel and a failing source leaving
  no file, Move deleting only after success, adding into an existing zip. A smoke test:
  Alt+F5 to each format, then Enter on the result lists it. README and metrics.md.
