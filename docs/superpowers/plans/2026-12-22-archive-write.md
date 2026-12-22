# Writing into Existing 7z and tar Archives Implementation Plan

**Status:** done 2026-12-22; the steps below were not ticked off one by one.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every panel operation that works inside a zip works inside a 7z, tar, tar.gz, tar.bz2 and tar.xz.

**Architecture:** The change list, the name matching and the safe swap move out of `zip_write` into modules all formats share. A 7z writer copies untouched compressed blocks and repacks the others; a tar writer copies raw entries and streams them through the compressor again. `archive::write::rewrite` picks the writer, the copy job calls it where it called zip's, and the app's "is it a zip" checks become "can it be changed".

**Tech Stack:** Rust 2024, `sevenz-rust2` 0.25 (`push_raw_block`, `BlockDecoder`), `tar` 0.4, `flate2`, `bzip2`, `lzma-rust2` 0.25 (`XzWriterMt`), `windows`. No new crate.

**Spec:** `docs/superpowers/specs/2026-12-22-archive-write-design.md`

## Global Constraints

- After an error or a cancel the original is byte-identical and no temporary file is left. The temporary file is `<name>.rc-tmp-<pid>-<n>` beside the archive; the swap is zip's.
- One operation is one rewrite. What zip does does not change, and its tests pass unedited except for renamed types.
- 7z: new blocks are LZMA2 "Normal" (preset 5), solid, at most 256 MB. A repacked block is LZMA2 preset 5, or stored if it was stored, and encrypted only if it was.
- tar: gzip and xz level 6; bzip2 the old file's level; xz up to 4 threads with 24 MB blocks. New entries: GNU header, 0644 (0444 read-only), folders 0755, owner 0, whole seconds.
- Texts: "RAR archives are read-only"; "The archive file is read-only; it was not changed"; "The archive has data after its end; it was not changed".
- Passwords never reach a file, a log or the INI.
- Repository text is English, working-copy files use CRLF, every `unsafe` has a `// SAFETY:` line.
- After every task: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` pass. Commits end with the Co-Authored-By line.
- UI smoke tests use `target/m4/release` and `%TEMP%` only. `D:\RustCommander.exe` is the user's running copy: never stop it.

## Review Focus

1. **A tar whose names start with `./`** (`tar -C dir -czf x.tgz .`, very common): rename, delete and hard links reach the right entries, and untouched names keep their `./`. Task 4.
2. **Two operations queued on one archive** (F8, then F5 in, before the first ends): both take effect. Task 7.
3. **A 7z packed by 7-Zip with a method this app cannot read** (PPMd): F7, rename and F5 in work; F8 of one file in such a block is refused and changes nothing. Task 5.
4. **`git archive` tars with a global PAX header**: it survives, and added files list normally. Task 4.
5. **Cancel while a large solid block is repacked or xz is compressing**: ends within a few seconds, no temporary file, no thread left. Tasks 4 and 5.

## Files

| File (`crates/sc-core/src/archive/`) | Responsibility |
|---|---|
| `change.rs` (new) | `Change`, matching by shown path, stored names of new entries. From `zip_write.rs` |
| `swap.rs` (new) | temporary file, stale leftovers, read-only check, swap. From `zip_write.rs` |
| `streams.rs` (new) | compressed input of one or several streams, compressed output |
| `tar_raw.rs` (new) | tar entries as raw blocks: read, rename, write |
| `tar_write.rs`, `sevenz_write.rs` (new) | the two rewriters |
| `write.rs` (new) | `rewrite`, `is_writable` |
| `zip_write.rs`, `pack.rs`, `tar_reader.rs`, `sevenz_reader.rs`, `extract.rs`, `index.rs`, `mod.rs` | use the above |

Outside it: `copy/job.rs`; in `sc-app` `window.rs`, `window/drag.rs`, `window/clipboard.rs`, `edit_session.rs`, `copy_window.rs`.

---

### Task 1: Shared change list and swap

**Files:** Create `change.rs`, `swap.rs`; modify `zip_write.rs`, `index.rs`, `mod.rs`, `copy/job.rs`, `window.rs`, `examples/archive_bench.rs`.

**Interfaces (produces):**
- `pub enum change::Change`: `ZipChange` renamed, same variants, but `DeleteTree { inner: String, keep_special: bool }`. Every existing caller passes `false`.
- `pub(crate) struct change::Keys<'a>` with `new(&'a [Change])`, `dropped(&self, n: &str, special: bool) -> bool`, `renamed`, `copies`, `touched` as today; `pub(crate) fn stored_folders`, `stored_name`, `moved_name`.
  With `special` true, `dropped` ignores `keep_special` trees and exact deletes.
- `pub(crate) enum index::Stored { File, Dir, Special }` and `shown_paths(&[(String, Stored)]) -> Vec<Option<String>>`. A `Special` gets the path it would have in its folder, as `.DS_Store` does, and creates no folder.
- `pub(crate) struct swap::Rewrite`:
  - `fn begin(archive: &WPath, added: u64) -> Result<(Rewrite, File), i32>`: opens the original denying writers, refuses the read-only attribute, removes stale leftovers, checks free space;
  - `fn create_temp(&mut self) -> Result<File, i32>`;
  - `fn commit(self, new: File) -> Result<(), i32>`: syncs, closes, swaps. The caller has closed its handle on the original;
  - dropping it without `commit` deletes the temporary file.
- `pub const E_FILE_READ_ONLY: i32 = 0xA000_0020`, `pub const E_TRAILING_DATA: i32 = 0xA000_0021`, with the two texts in `error_text`.

- [ ] **Step 1: Check zip today.** Test in `zip_write.rs`: `a_read_only_zip_is_not_changed`: a zip with the read-only attribute, `rewrite` with `AddDir`. Run it on the old code and note the result. If it fails there with an access error, the new expectation is `Err(E_FILE_READ_ONLY)` and an unchanged file. If zip succeeds today, `Rewrite::begin` takes a flag and zip does not refuse.
- [ ] **Step 2: Failing tests.** `change.rs`: `keep_special_tree_drops_files_but_not_specials` (`dropped("D\\F", false)` true, `dropped("D\\DEV", true)` false; with `keep_special: false` both true). `index.rs`: `a_special_entry_has_a_path_but_makes_no_folder`. `swap.rs`: `dropping_a_rewrite_removes_its_temp`, `begin_refuses_a_read_only_file`.
- [ ] **Step 3: Move the code**, changing nothing but names and visibility; the swap tests move with it.
- [ ] **Step 4: Run** `cargo test -p sc-core archive` and the workspace checks. Expected: PASS.
- [ ] **Step 5: Commit** `refactor(archive): change list and swap shared by all formats`

### Task 2: Compressed tars of several streams

**Files:** Create `streams.rs`; modify `tar_reader.rs`, `extract.rs`, `mod.rs` (`detect_by_content`, `detect_empty_tar`), `pack.rs`.

**Interfaces (produces):**
- `pub(crate) struct Input`, `impl Read`; `Input::open(file: File, format: Format) -> io::Result<Input>` for the four tar formats. Reads stream after stream. Zeros after the last stream end the input; anything else ends it too and sets `fn trailing(&self) -> bool`. A damaged stream is an error.
- `pub(crate) enum Output`, `impl Write`; `Output::new(file: BufWriter<File>, format: Format, level: Option<u32>, threads: u32) -> io::Result<Output>` (`None`: plain) and `finish(self) -> io::Result<BufWriter<File>>`. `threads > 1` means `XzWriterMt` with 24 MB blocks. `pack.rs` uses it with 1 thread, so Alt+F5 writes what it wrote.
- `pub(crate) fn bzip2_level(head: &[u8]) -> u32` from `BZh1`..`BZh9`, else 9.

- [ ] **Step 1: Failing tests** in `streams.rs`, for gz, bz2 and xz each: `reads_every_stream` (`tar_tree()` cut at byte 700, each half compressed on its own, gives all bytes back); `zero_padding_is_not_trailing` (8 zero bytes); `garbage_after_the_stream_is_trailing` (`b"junk"`: all data read, `trailing()` true). In `index.rs`: `a_tar_of_several_streams_lists_whole` for the three formats.
- [ ] **Step 2: Run** `cargo test -p sc-core streams`. Expected: FAIL.
- [ ] **Step 3: Implement.** One decoder per stream over a shared `BufRead`; look at the next bytes between streams. Listing and extraction ignore `trailing()`.
- [ ] **Step 4: Run** the workspace checks and `cargo run --release -p sc-core --example archive_bench`; listing and unpacking a tar.gz stay within 5% of the old build.
- [ ] **Step 5: Commit** `fix(archive): read compressed tars made of several streams to their end`

### Task 3: Raw tar entries

**Files:** Create `tar_raw.rs`.

**Interfaces (produces):**
- `pub(crate) enum Kind { File, Dir, Symlink, HardLink, Special, Global }`; a global PAX header is an item of its own.
- `pub(crate) struct Item { head: Vec<u8>, name: Vec<u8>, link: Vec<u8>, kind: Kind, data: u64 }`: `head` is every block before the data (long-name, PAX, main and sparse extension headers), `data` the padded length.
- `pub(crate) struct Walk<R: Read>`: `new(R)`, `next(&mut self) -> Result<Option<Item>, i32>`, `copy_data(&mut self, &mut dyn Write) -> Result<(), i32>`, `skip_data(&mut self) -> Result<(), i32>`, `finish(self) -> Result<R, i32>`: `Err(E_TRAILING_DATA)` if a non-zero byte follows the end marker. A tar without an end marker is accepted. Limits: `MAX_META` and `TOC_LIMITS` of `tar_reader`.
- `pub(crate) fn with_name(item: &Item, name: &[u8]) -> Vec<u8>`, `with_link(...)`: a new `head`, all other fields and PAX records kept. With a PAX header, its `path`/`linkpath` record is replaced or added; without one, the header field if the name fits in 100 bytes, else a GNU `L`/`K` header. The checksum is recomputed.

- [ ] **Step 1: Failing tests.** `walk_agrees_with_the_tar_crate`: for `tar_tree()` and tars with GNU long names, PAX names and sizes, a GNU sparse file, an old V7 header, a FIFO and a global header, names, kinds, links and sizes equal the crate's. `copying_every_item_gives_the_same_bytes`. `with_name_changes_only_the_name`: for a short, a 150-byte and a Cyrillic name, on ustar, GNU and PAX heads, the crate reads the new name and the same mode, uid, gid, user and group names, mtime and other PAX records. `trailing_data_is_reported`, `a_cut_tar_is_damaged`, `an_oversized_meta_header_is_damaged`.
- [ ] **Step 2: Run** `cargo test -p sc-core tar_raw`. Expected: FAIL.
- [ ] **Step 3: Implement**, moving the header number, checksum and PAX parsing of `tar_reader` here for both to use.
- [ ] **Step 4: Run** the workspace checks. Expected: PASS.
- [ ] **Step 5: Commit** `feat(archive): read and rename raw tar entries`

### Task 4: Changing tars

**Files:** Create `tar_write.rs`; modify `pack.rs` (its header for a new entry becomes `pub(crate) fn entry_header(item: &PackItem) -> tar::Header`).

**Interfaces:**
- Consumes: Tasks 1 to 3.
- Produces: `pub(crate) fn rewrite(archive: &WPath, format: Format, changes: &[Change], ctl: &Control, counters: &Counters) -> Result<Rewritten, i32>` and, in `change.rs`, `pub struct Rewritten { pub kept: Vec<String> }`: shown paths of specials that a `keep_special` delete left.

**Algorithm:** three passes over the old archive.
1. Read all heads. Compute shown paths, `E_DUPLICATE_NAMES` for touched names that clash, `E_TRAILING_DATA`, and what happens to each item. A hard link points to the last file before it with the same normalized name. If that file is dropped, its first remaining link becomes the file: the file's data and head are written at the file's place under the link's name, and the link item is left out. Links to a renamed or replaced file get the final name.
2. Write: kept items in order (raw, or with a new head), then `AddDir` and `AddFile` entries.
3. Only for `Copy` and `CopyTree`: read again and append the copies.

With `keep_special`, the folders above a kept special stay too.

Reads and writes check pause and cancel at least every 256 KB. `bytes_done` grows by the compressed bytes read in pass 2 plus the bytes of added files.

- [ ] **Step 1: Failing tests**, run for tar, tar.gz, tar.bz2 and tar.xz through a helper `each_format`:
  - `add_replace_delete_rename_copy`: names and contents as expected, order kept, new entries last;
  - `untouched_entries_keep_their_blocks`: raw items equal before and after a rename of another entry;
  - `metadata_survives_a_rename` (mode 0755, uid 1000, user "stas", mtime, a `SCHILY.xattr` PAX record);
  - `dot_slash_names`: `./d/a.txt`, `./d/b.txt` and a hard link to `./d/a.txt`; rename `d` to `e`: shown `e\a.txt`, the link follows, entries outside `d` still start with `./`;
  - `deleting_a_hard_link_target_moves_its_data`, `replacing_a_hard_link_target_keeps_the_links_data`, `renaming_a_target_updates_its_links`;
  - `a_global_header_survives`, `specials_go_with_a_deleted_folder`, `keep_special_leaves_them_and_reports`;
  - `the_last_entry_leaves_an_empty_tar`: `build_index` opens it with 0 entries;
  - `bzip2_keeps_its_level` (`BZh1` stays `BZh1`).
- [ ] **Step 2: Failing tests for refusals and failures.** Each asserts the original's bytes and that the folder holds only the original: trailing data after the tar and after the last stream, two joined tars, a duplicate name touched (and not touched: succeeds), a cut archive, a missing source, cancel in passes 1, 2 and 3 (a source reader that cancels), the read-only attribute.
- [ ] **Step 3: Interoperability test** `windows_tar_reads_the_result`: `C:\Windows\System32\tar.exe -tf` and `-xf` on each result list and give the expected files.
- [ ] **Step 4: Run** `cargo test -p sc-core tar_write`. Expected: FAIL; **implement**; expected: PASS.
- [ ] **Step 5: Cancel time.** Extend `archive_bench` with a rewrite of a 300 MB tar.xz: cancel to return is under 5 s. (`XzWriterMt` waits for a 24 MB block when its queue is full.) Note the numbers in `docs/metrics.md`.
- [ ] **Step 6: Commit** `feat(archive): change tar, tar.gz, tar.bz2 and tar.xz archives`

### Task 5: Changing 7z

**Files:** Create `sevenz_write.rs`; modify `sevenz_reader.rs`, `index.rs`, `pack.rs` (entry and method building become `pub(crate)`).

**Interfaces (produces):**
- `pub(crate) fn rewrite(archive: &WPath, changes: &[Change], password: Option<&Password>, ctl: &Control, counters: &Counters) -> Result<Rewritten, i32>`.
- `ArchiveIndex.blocks: Option<SevenBlocks>` (7z only): per file its block, per block whether it is encrypted and whether it can be copied raw (every entry with data has a CRC).
- `pub fn ArchiveIndex::encrypted(&self) -> bool`: names or any file.
- `pub fn ArchiveIndex::write_needs_password(&self, changes: &[Change]) -> bool`: false for other formats. True for an encrypted 7z when the names are encrypted, files are added, a block that is encrypted is partly changed or a file in it copied, or an encrypted block cannot be copied raw.

**Algorithm:**
1. Read the header. Bytes past `32 + next header offset + next header size`: `E_TRAILING_DATA`. Shown paths, duplicate check.
2. If a password is needed: none given is `E_PASSWORD_REQUIRED`; else unpack the smallest encrypted block to nowhere first, unless the names were encrypted. A failure is `E_WRONG_PASSWORD_OR_DAMAGED`.
3. For each block: all files dropped: skip; none dropped and raw copy possible: `push_raw_block`; else repack. Files copied within the archive are packed as a new block from their decoded block.
4. Folders, empty files and anti-items, then added files in groups of `solid_groups`, encrypted if the archive is.
5. Before `finish`, set the AES method and `set_encrypt_header(names were encrypted)`. Read the new list back and compare the entry count.

Repacking runs the decoder in a scoped thread that sends 256 KB chunks through a bounded channel; the readers given to `push_archive_entries` take from it. An error or panic of the decoder reaches the writer as an error, and a dropped receiver ends the thread. `bytes_done` grows by the old archive's bytes read plus those of added files.

- [ ] **Step 1: Failing tests:** `add_replace_delete_rename_copy`; `untouched_blocks_are_copied_byte_for_byte` (packed streams found in the new file); `a_repacked_block_keeps_contents_times_and_attributes` (creation, access, modification times, Unix mode bits, a symbolic link); `a_stored_block_stays_stored`; `a_block_without_crc_is_repacked` (clear `has_crc` through a decision function, not a file); `the_last_entry_leaves_an_empty_7z`.
- [ ] **Step 2: Failing tests, encrypted** (names hidden and not): added and repacked files need the password; `rename_and_new_folder_need_no_password` with visible names; `a_wrong_password_writes_nothing`; hidden names stay hidden; `plain_blocks_stay_plain`; a table test of `write_needs_password`.
- [ ] **Step 3: Failing tests, failures** (original intact, no temporary file): trailing data, touched duplicate name, damaged block, missing source, cancel while repacking and while copying raw, a block of an unknown method (patch the method id in an unencrypted header and its CRCs in the test): F7 works, F8 of one of its files gives `E_UNSUPPORTED`.
- [ ] **Step 4: Run** `cargo test -p sc-core sevenz_write`. Expected: FAIL; **implement**; expected: PASS. `windows_tar_reads_the_result` for an unencrypted 7z too.
- [ ] **Step 5: Commit** `feat(archive): change 7z archives`

### Task 6: One entry point

**Files:** Create `write.rs`; modify `zip_write.rs`, `mod.rs`.

**Interfaces (produces):**
- `pub fn is_writable(format: Format) -> bool`: all but `Rar`.
- `pub fn rewrite(archive: &WPath, changes: &[Change], new: &NewEntries, password: Option<&Password>, ctl: &Control, counters: &Counters) -> Result<Rewritten, i32>`: detects the format from the file as `build_index` does, calls the writer inside `guarded`; RAR is `E_READ_ONLY`. `new` matters to zip only.

- [ ] **Step 1: Failing test** `the_file_decides_the_format`: a 7z named `x.zip` and a tar named `x.bin` are changed correctly; a RAR gives `E_READ_ONLY`.
- [ ] **Step 2: Implement, run the workspace checks.** Expected: PASS.
- [ ] **Step 3: Commit** `feat(archive): one rewrite call for every writable format`

### Task 7: Copy jobs

**Files:** Modify `copy/job.rs`.

**Interfaces (produces):**
- `JobSpec.password` is the password of whichever archive the job reads or writes. `JobHandle::password_archive(&self) -> Option<&WPath>` replaces `source_archive()` for the password hand-over: source, else target, else edited archive.
- `Summary.kept_in_archive: Vec<WPath>`: what F6 out left behind.
- `ConflictInfo.dst_encrypted` is set for zip only.

Changes: `write_changes` calls `write::rewrite` with the job's current password, so Retry with a new one works; `run_archive_write_with` lists with the password; format checks use `is_writable`; `move_out_of_zip` becomes `move_out_of_archive` and sends `DeleteTree { keep_special: true }` for tar and 7z; password errors of write jobs carry the archive's name as their detail; edit jobs set `bytes_total` to the archive's size plus the added files.

- [ ] **Step 1: Failing tests**, for 7z, tar and tar.gz: F5 in with a conflict answered Overwrite, Skip and Rename; F6 in deletes sources only after the rewrite, and none on a failure; F5 and F6 within; F6 out removes what came out; `f6_out_keeps_a_fifo_and_says_so`; F6 out of a folder with a symbolic link leaves the link; `two_queued_edits_both_apply`; `a_wrong_password_then_retry` for F5 into an encrypted 7z; `no_password_warning_for_7z` (Overwrite all does not ask); `progress_moves_during_an_edit`; RAR still `E_READ_ONLY`.
- [ ] **Step 2: Run** `cargo test -p sc-core copy::job`. Expected: FAIL; **implement**; expected: PASS, zip job tests unchanged.
- [ ] **Step 3: Commit** `feat(copy): jobs write into 7z and tar`

### Task 8: The app

**Files:** Modify `window.rs`, `window/drag.rs`, `window/clipboard.rs`, `edit_session.rs`, `copy_window.rs`.

- `zip_panel`, `refuse_unless_zip`, `only_zip_text`, `edit_from_zip`, `in_zip` and the `zip_*` helpers become `writable_panel`, `refuse_unless_writable`, `rar_text` ("RAR archives are read-only"), `edit_from_archive`, `in_archive`, `archive_*`; every `Format::Zip` check in the files above uses `is_writable`. `pack.rs` keeps its own: Alt+F5 still replaces a 7z or tar.
- `start_archive_edit` and F5/F6 into an archive ask for the password first if `write_needs_password` says so and it is not known; Cancel starts nothing. For F5/F6 the changes are not known yet: adding to an encrypted 7z is enough. F4 save-back asks the same way; Cancel leaves the session Changed.
- `Session.encrypted` is set for zip only, so a 7z has no "saved without a password" sentence.
- The job summary lists `kept_in_archive` under "Left in the archive (special files):".

- [ ] **Step 1: Failing tests:** `edit_session::a_7z_question_has_no_password_warning`; `copy_window::kept_items_are_listed`; the existing helper tests under their new names.
- [ ] **Step 2: Implement; run the workspace checks.** Expected: PASS.
- [ ] **Step 3: Commit** `feat(app): change 7z and tar archives from the panels`

### Task 9: Smoke test, docs, whole check

**Files:** Create `scripts/smoke_archivewrite.ps1`; modify `scripts/smoke_all.ps1`, `README.md`, `docs/PLAN.md`, `docs/metrics.md`, `site/index.html`.

- [ ] **Step 1: Smoke test**, modelled on `smoke_zipwrite.ps1`, once for `test.7z` and once for `test.tar.gz` (made and read back with `C:\Windows\System32\tar.exe`): F5 in, F7, Shift+F6, F8, F6 out, F4 save-back, each followed by "opens" and "no `*.rc-tmp-*`". Then in a RAR from `tests/data`: F7 opens no dialog and the panel says "RAR archives are read-only". Add an encrypted 7z: F5 in asks for the password, and the result needs it.
- [ ] **Step 2: Docs.** README: the "Zip archives are writable" and packing paragraphs, the roadmap lists. PLAN.md: the archive steps. Site: "No" becomes "Yes" for 7z and tar in the table of formats.
- [ ] **Step 3: Whole check.** Workspace checks; `cargo build --release --target-dir target/m4`; `smoke_archivewrite`, `smoke_zipwrite`, `smoke_pack`, `smoke_archive`, `smoke_passwords`, `smoke_rar`, `smoke_copy`. They share one build and its INI, so they run one after another. Expected: all pass.
- [ ] **Step 4: Commit** `test,docs: writing into 7z and tar`

Then one independent review of the whole branch, fixes, and the question about pushing.

Tasks 2 and 3 to 4 (tar) and Task 5 (7z) need only Task 1; the rest go in order.
