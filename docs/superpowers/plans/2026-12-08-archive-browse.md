# Archives as Folders (read-only) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enter zip/7z/tar(.gz/.bz2/.xz) archives like folders in a panel tab, open/view/edit files from them via temp extraction, and extract with F5 through the existing copy engine — read-only.

**Architecture:** A UI-free `sc-core::archive` module (format readers behind one trait, a normalized+sanitized index, an LRU cache, streaming extraction with limits) feeds two consumers. `sc-app` gets an archive tab location: listing comes from the index, and F3/F4/Enter extract to a managed temp folder. The copy engine gets an archive *source kind*, so F5 reuses its dialog, conflicts, progress window and queue.

**Tech Stack:** Rust 2024, windows 0.101. New crates: `zip` (deflate via miniz_oxide), `tar`, `flate2` (rust backend), `sevenz-rust2`, an xz/lzma decoder, and bzip2 (pure Rust if workable, else static C via `cc`). `std::thread` and channels; no async runtime.

**Spec:** `docs/superpowers/specs/2026-12-08-archive-browse-design.md` (read it first; "Decisions after review" overrides earlier lines).

## Global Constraints

- **Read-only.** Nothing ever writes into an archive. In archive tabs these refuse with the message "Archives are read-only": F6, Shift+F6 / inline rename, F7, F8, Del, Change Attributes, the context menu, and F5/F6 *into* an archive.
- **Enter enters** only `.zip .7z .tar .tar.gz .tgz .tar.bz2 .tbz2 .tbz .tar.xz .txz` (longest match first). Ctrl+PgDn enters any file whose *content* is a supported archive. Zip-based documents (`.jar .war .ear .apk .cbz .epub`, Office files) open normally on Enter.
- **Names are sanitized** for display and extraction in every format:
  - drop a component that is `..`, a drive (`C:`) or a root;
  - replace `<>:"|?*` and control characters with `_`;
  - trim trailing dots and spaces;
  - append `_` to device names (CON PRN AUX NUL COM1-9 LPT1-9);
  - give a later case-insensitive collision an automatic suffix.
- **Folders and noise.** Missing parent folders are synthesized. `__MACOSX\` and `.DS_Store` are hidden.
- **Links and special entries.**
  - Tar hard links resolve to their target entry's contents.
  - Symlinks (tar, and zip with Unix symlink mode) are listed but never extracted; they are reported as "link not copied".
  - Devices, FIFOs and other special entries are hidden.
  - No real link is ever created.
- **Limits.**
  - Extraction streams in 256 KiB chunks and never writes more than the entry's declared unpacked size. On overflow the entry fails as "damaged archive" and the partial file is deleted.
  - Before F5 and before a temp extraction, the sum of declared sizes is checked against the target volume's free space.
  - There is no compression-ratio rule.
- **Mark of the Web.** If the archive has a `Zone.Identifier` stream, it is copied to every extracted file (temp and F5).
- **Cache.** An LRU of 8 indexes, keyed by the full archive path and validated by (size, mtime). Opening and listing happen outside the lock.
- **Temp folder.**
  - Path: `%TEMP%\StasevCommander\<pid>\<n>\<name>`.
  - The `<pid>` folder is deleted at exit (best effort). At startup, folders of dead pids are deleted.
  - An unchanged extraction of the same entry from the same archive (size, mtime) is reused for a repeated F3.
- **No blocking.** The UI thread never reads an archive.
- **Errors.** Archive errors are HRESULTs with custom codes, each with its own UI text: "not an archive", "unsupported method", "encrypted", "damaged". Use the `0xA000_00xx` range next to `E_SAME_FILE` / `E_LINK_UNCHECKED` and pick unused values.
- **Order of extraction.** Solid 7z and compressed tar are extracted in archive order by a single lane that reuses one open decoder. Zip may use the normal lanes.
- **Saved tabs.** Archive locations are stored explicitly as INI `Tab{i}Archive` / `Tab{i}Inner` next to the existing keys. Old INIs keep working.
- **Size and checks.**
  - Exe growth should stay under ~1.5 MB; record it in `docs/metrics.md`.
  - Every `unsafe` needs a `// SAFETY:` comment.
  - `build.ps1 -Check` must pass after every task.
  - All existing UI smoke tests must keep passing.

## Review Focus

1. **A zip with entries `a.txt` and `A.TXT`, or `x` as both a file and a folder.** Expect both to be visible (with a suffix) and no crash. Test in Task 2 (`case_collision_and_file_folder_clash`).
2. **An archive that changes on disk while a tab shows it** (replaced by a newer build). Expect Ctrl+R to show the new contents and F3 never to serve stale bytes. Test in Task 3 (`cache_revalidates_on_change`) and Task 7 (`temp_reuse_requires_same_archive_state`).
3. **An empty archive and an archive with only folders.** Expect an empty listing (just `..`), not an error. Test in Task 2 (`empty_and_folder_only_archives`).
4. **A non-ASCII name stored as CP437 in an older zip** (no UTF-8 flag). Expect it decoded as CP437 rather than garbage or a failed listing. Test in Task 2 (`cp437_names_decode`).
5. **Entering an archive on a slow network share and then pressing Esc or `..` before the index is ready.** Expect the UI to stay responsive and the stale result to be dropped by generation. Test in Task 6 (`stale_index_result_ignored`).

---

### Task 1: Dependencies, format detection, error codes, name sanitizing

**Files:**
- Modify: `crates/sc-core/Cargo.toml` (new crates), `crates/sc-core/src/lib.rs` (`pub mod archive;`)
- Create: `crates/sc-core/src/archive/mod.rs`, `crates/sc-core/src/archive/names.rs`

**Interfaces — Produces:**
- `pub enum Format { Zip, SevenZ, Tar, TarGz, TarBz2, TarXz }`
- `pub fn detect_by_name(name: &[u16]) -> Option<Format>`. It uses the Enter extension list, longest match first, case-insensitive.
- `pub fn detect_by_content(path: &WPath) -> Option<Format>`. It reads the header; for gz/bz2/xz the decompressed stream must start with a ustar header.
- `pub const E_NOT_ARCHIVE`, `E_UNSUPPORTED`, `E_ENCRYPTED`, `E_DAMAGED: i32` and `pub fn error_text(hr: i32) -> Option<&'static str>`.
- `names::normalize(raw: &str) -> Option<Vec<String>>`. It returns the components after normalization and sanitizing; `None` means the name is dropped entirely.
- `names::sanitize_component(c: &str) -> String`.

- [ ] **Step 1: Write failing tests:**

```rust
#[test] fn detect_by_name_longest_match() { /* a.tar.gz→TarGz, a.TGZ→TarGz, a.gz→None, a.jar→None, a.zip→Zip, a.7z→SevenZ */ }
#[test] fn detect_by_content_sniffs() { /* zip bytes in "x.bin" → Zip; gzip of a non-tar → None; gzip of a tar → TarGz; text file → None */ }
#[test] fn normalize_strips_traversal_and_roots() { /* "../../etc/passwd"→["etc","passwd"]; "/abs/x"→["abs","x"]; "C:\\w\\x"→["w","x"]; "a//b/./c"→["a","b","c"]; ".."→None */ }
#[test] fn sanitize_component_rules() { /* "a:b"→"a_b"; "con"→"con_"; "COM1.txt"→"COM1_.txt" (a device name is reserved with any extension, so "_" goes after the stem); "x. "→"x"; "a\u{1}b"→"a_b" */ }
#[test] fn error_texts_exist() { /* each new code → Some(text) */ }
```

- [ ] **Step 2: Run** `cargo test -p sc-core --lib archive`. Expected: FAIL.
- [ ] **Step 3: Implement.** Add the crates to `Cargo.toml`. Prefer pure-Rust features: zip with `default-features = false, features = ["deflate"]`. Confirm the release build links.
- [ ] **Step 4: Run** the focused tests, then `build.ps1 -Check`. Expected: PASS. Note the exe size before and after in the commit message.
- [ ] **Step 5: Commit** `feat(archive): detection, error codes, name sanitizing`.

### Task 2: Index — readers, listing, synthesized folders, links

**Files:**
- Create: `crates/sc-core/src/archive/zip.rs`, `sevenz.rs`, `tar.rs`, `index.rs`
- Tests: in-module. Generate zip and tar archives in the tests (`zip::ZipWriter`, `tar::Builder` with flate2/bzip2/xz encoders as dev-deps if needed). For 7z, check in small fixtures under `crates/sc-core/tests/fixtures/archive/` if writing 7z from tests is impractical.

**Interfaces — Produces:**
- `pub struct IndexEntry { pub entry: crate::entry::Entry /* sanitized name, unpacked size, mtime FILETIME, attrs */, pub locator: Locator, pub link: Option<LinkKind> }`
- `pub enum LinkKind { Symlink(String), Hard(String) }` (the target text)
- `pub struct ArchiveIndex { pub format: Format, /* private: folders: HashMap<inner_path_upper, Vec<IndexEntry>> */ }`
- `ArchiveIndex::list(&self, inner: &[u16]) -> Option<&[IndexEntry]>`
- `ArchiveIndex::subtree(&self, inner: &[u16]) -> Vec<(Vec<u16> /*inner path*/, &IndexEntry)>`
- `ArchiveIndex::total_declared(&self, items: &[Vec<u16>]) -> u64`
- `pub fn build_index(path: &WPath, cancel: &AtomicBool) -> Result<ArchiveIndex, i32>`
- `pub(crate) trait Reader` (format-specific; shape left to the builder)

- [ ] **Step 1: Write failing tests:**

```rust
#[test] fn lists_nested_zip_with_synth_folders() { /* zip with only "a/b/c.txt" → list("")=[a dir], list("a")=[b dir], list("a\\b")=[c.txt size,mtime] */ }
#[test] fn hides_macos_noise() { /* __MACOSX/x, a/.DS_Store hidden */ }
#[test] fn case_collision_and_file_folder_clash() { /* "a.txt"+"A.TXT" → two rows, second suffixed; "x" file + "x/y" → both visible */ }
#[test] fn empty_and_folder_only_archives() { /* list("") is empty / only dirs, no error */ }
#[test] fn cp437_names_decode() { /* zip entry with CP437 bytes, no UTF-8 flag → expected Unicode name */ }
#[test] fn tar_links_and_specials() { /* hardlink → IndexEntry with link Hard + target's size; symlink listed with Symlink; fifo/device hidden */ }
#[test] fn tar_gz_bz2_xz_and_7z_list() { /* same tree in each format lists identically */ }
#[test] fn encrypted_zip_entry_marked() { /* listing ok; entry flagged so extraction yields E_ENCRYPTED */ }
#[test] fn not_an_archive_errors() { /* text file → Err(E_NOT_ARCHIVE); truncated zip → Err(E_DAMAGED) */ }
```

- [ ] **Step 2: Run** `cargo test -p sc-core --lib archive::index`. Expected: FAIL.
- [ ] **Step 3: Implement the readers and `build_index`.**
  - Normalize every name with Task 1 `names::normalize`; hide dropped names.
  - Synthesize missing ancestors.
  - Map attributes: zip Windows external attributes when present, otherwise dir/read-only.
  - Convert dates to FILETIME.
  - Resolve hard links after the scan.
- [ ] **Step 4: Run** the focused tests, then `build.ps1 -Check`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(archive): readers and index`.

### Task 3: Cache

**Files:**
- Create: `crates/sc-core/src/archive/cache.rs`

**Interfaces — Produces:** `pub fn index_for(path: &WPath, cancel: &AtomicBool) -> Result<Arc<ArchiveIndex>, i32>`. It is a process-wide LRU of 8, keyed by the upper-cased full path and validated by (size, mtime). Open and build happen outside the lock.

- [ ] **Step 1: Write failing tests:**
  - `cache_hits_same_arc`: two calls return `Arc::ptr_eq`.
  - `cache_revalidates_on_change`: rewrite the archive with different contents, bump the mtime, and the call returns a new index with the new contents.
  - `cache_evicts_lru`: 9 archives, so the first one is rebuilt.
- [ ] **Step 2: Run** `cargo test -p sc-core --lib archive::cache`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the focused tests. Expected: PASS.
- [ ] **Step 5: Commit** `feat(archive): index cache`.

### Task 4: Streaming extraction with limits, MotW, pause/cancel

**Files:**
- Create: `crates/sc-core/src/archive/extract.rs`

**Interfaces:**
- Consumes: `copy::file::{Control, Counters}`, `ArchiveIndex`, `IndexEntry`.
- Produces:
  - `pub fn extract_entry(archive: &WPath, index: &ArchiveIndex, inner: &[u16], dst: &WPath, ctl: &Control, counters: &Counters) -> Result<(), i32>`. It extracts a single entry: chunks of 256 KiB, a hard cap at the declared size, mtime and R/H/S attributes kept, and the `Zone.Identifier` stream copied from the archive. On failure or cancel it deletes `dst` if it created it (same rule as `copy_file`) and un-counts the bytes. A symlink entry gives `Err(E_LINK_NOT_COPIED)`; reuse an existing code if the copy engine has one.
  - `pub struct SequentialExtractor`. It walks entries in archive order with one decoder, for solid 7z and compressed tar: `fn new(archive, index, ctl) -> Result<Self, i32>` and `fn extract_next_matching(&mut self, wanted: &dyn Fn(&IndexEntry) -> Option<WPath /*dst*/>, counters: &Counters) -> Option<Result<(), i32>>`. The builder may reshape this, but it must keep a single pass.
  - `pub fn free_space_ok(target_dir: &WPath, needed: u64) -> Result<(), u64 /*available*/>`

- [ ] **Step 1: Write failing tests:**

```rust
#[test] fn extracts_entry_with_metadata() { /* bytes, mtime, hidden attr equal */ }
#[test] fn forged_declared_size_stops() { /* zip whose local/central size says 10 but data inflates to 1 MB → Err(E_DAMAGED), dst absent */ }
#[test] fn pause_then_resume_completes() { /* pause before start: counters stay 0 for 300 ms; resume → Ok, bytes equal */ }
#[test] fn cancel_leaves_no_file() {}
#[test] fn motw_copied_from_archive() { /* write archive:Zone.Identifier stream; extracted file has the same stream content */ }
#[test] fn sequential_extracts_tar_gz_in_one_pass() { /* 3 selected of 5 entries; decoder opened once (count via test hook) */ }
#[test] fn free_space_check() { /* needed = u64::MAX → Err(avail) */ }
#[test] fn symlink_entry_not_extracted() {}
```

- [ ] **Step 2: Run** `cargo test -p sc-core --lib archive::extract`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the focused tests, then `build.ps1 -Check`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(archive): streaming extraction with limits`.

### Task 5: Copy engine — archive source kind (F5 extraction)

**Files:**
- Modify: `crates/sc-core/src/copy/job.rs`, `copy/plan.rs`, `copy/mod.rs`

**Interfaces:**
- Consumes: `archive::{index_for, ArchiveIndex, extract_entry, SequentialExtractor, free_space_ok}`.
- Produces:
  - `pub enum Source { Paths(Vec<WPath>), Archive { archive: WPath, items: Vec<Vec<u16>> /*inner paths*/ } }`.
  - `JobSpec.sources: Vec<WPath>` becomes `JobSpec.source: Source`. Update every constructor: sc-app `copy_or_move`, `copy_bench`, tests.
  - `plan::plan_from_archive(index, items, target, mask) -> Plan`, with the same `Plan` shape. `PlanFile.source` holds a display path (`archive\inner`) plus a new `PlanFile.archive_inner: Option<Vec<u16>>`.

- [ ] **Step 1: Write failing tests** in `job.rs`:

```rust
#[test] fn extracts_folder_subtree_from_zip() { /* Source::Archive{items:["a"]} Into(T) → T\a tree equal to archive contents, Done */ }
#[test] fn archive_conflict_uses_same_flow() { /* existing target, Ask → Conflict event; SkipAll → unchanged */ }
#[test] fn archive_overwrite_via_sc_tmp() { /* OverwriteAll → new content, no .sc-tmp left */ }
#[test] fn archive_cancel_no_partial() {}
#[test] fn solid_7z_single_lane_in_order() { /* via test hook: one decoder open, entries in archive order */ }
#[test] fn archive_move_refused() { /* Kind::Move + Source::Archive → Finished(Failed) with read-only error, nothing written */ }
#[test] fn archive_free_space_refused() { /* hook forcing free_space_ok Err → Finished(Failed), nothing created */ }
#[test] fn windows_copy_never_offered_for_archive() {}
```

- [ ] **Step 2: Run** `cargo test -p sc-core --lib copy::`. Expected: the new tests FAIL and the old tests still compile once constructors are updated.
- [ ] **Step 3: Implement.**
  - The scan step picks `scan` or `plan_from_archive` by `Source`.
  - `copy_one` uses `extract_entry` in place of `copy_file` for archive files; `overwrite` still goes through `.sc-tmp`.
  - Lanes: 1 for SevenZ, TarGz, TarBz2 and TarXz, which use `SequentialExtractor`. Zip uses the normal lanes.
- [ ] **Step 4: Run** `cargo test -p sc-core --lib copy::` (3 runs), then `build.ps1 -Check`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(copy): archive source kind`.

### Task 6: Archive tab location, listing, navigation, persistence

**Files:**
- Modify: `crates/sc-app/src/window.rs`, `crates/sc-core/src/settings.rs` (`TabSession.archive: Option<(String, String)>`, INI `Tab{i}Archive`/`Tab{i}Inner`)

**Interfaces:**
- Consumes: `archive::{detect_by_name, detect_by_content, index_for, error_text}`.
- Produces:
  - In `TabState`: `archive: Option<ArchiveLoc { archive: WPath, inner: Vec<u16> }>`. `model.path()` stays a display `WPath` (`archive\inner`).
  - History entries carry the location: `history: Vec<(Loc, Option<Vec<u16>>)>`, with `enum Loc { Dir(WPath), Archive(ArchiveLoc) }`.
  - `fn navigate_archive(&self, idx, loc: ArchiveLoc, opts: NavOpts)`. The worker calls `index_for` and sends the same `ListEvent` batches, tagged with the generation.

- [ ] **Step 1: Write a failing settings test,** `archive_tab_roundtrip`: write a tab with `archive: Some(("C:\\a.zip", "sub"))`, read it back equal. An INI without the keys reads `None`.
- [ ] **Step 2: Run** `cargo test -p sc-core --lib settings`. Expected: FAIL. **Step 3:** implement. **Step 4:** PASS.
- [ ] **Step 5: Implement navigation.**
  - Enter or double click on a `detect_by_name` file enters it; Ctrl+PgDn uses `detect_by_content`.
  - Enter on a folder inside the archive goes deeper.
  - `..` goes up; from the root it leaves to the archive's folder with the cursor on the archive.
  - Back/forward, tabs and session restore work. A missing archive on restore falls back to its folder.
  - Ctrl+R re-reads (the cache revalidates).
  - No watcher for archive tabs.
  - A failed index shows the error text and keeps the previous location.
- [ ] **Step 6: Add a pure helper test** `stale_index_result_ignored`. It uses the existing generation mechanism; a unit test of the generation check, or a short harness note, is enough.
- [ ] **Step 7: Run** `build.ps1 -Check` and `scripts\smoke_all.ps1` (after building `target\m4`). Expected: all pass.
- [ ] **Step 8: Commit** `feat(ui): archive tab location and navigation`.

### Task 7: Commands inside archives — temp extraction, F3/F4/Enter, F5, read-only refusals

**Files:**
- Create: `crates/sc-app/src/archive_temp.rs`
- Modify: `crates/sc-app/src/window.rs`, `crates/sc-app/src/main.rs`

**Interfaces — Produces:**
- `archive_temp::extract_for_open(archive: &WPath, inner: &[u16], done: impl FnOnce(Result<WPath, i32>) + Send + 'static)`. It runs on a worker thread and reuses an unchanged earlier extraction keyed by (archive path, size, mtime, inner).
- `archive_temp::cleanup_on_exit()` and `archive_temp::cleanup_stale_at_start()`.

- [ ] **Step 1: Write failing unit tests** in `archive_temp.rs` (pure parts):
  - `temp_paths_unique_per_extraction`;
  - `temp_reuse_requires_same_archive_state` (a different mtime gives a new extraction);
  - `stale_pid_folders_removed` (a fake dead-pid folder is removed, the current pid is kept).
- [ ] **Step 2: Run** `cargo test -p sc-app archive_temp`. Expected: FAIL. **Step 3:** implement. **Step 4:** PASS.
- [ ] **Step 5: Wire the commands.**
  - Enter on a file inside an archive: extract, then `shell_open`.
  - F3: extract, then `viewer::open`.
  - F4: extract, then the editor, with the status note "Edited copy is not saved into the archive".
  - The status line shows "Extracting name…" during the extraction.
  - F5 inside an archive: the F5 dialog, then `JobSpec { source: Source::Archive{..}, kind: Copy, .. }` through `start_copy_job`.
  - The refusals listed in the Global Constraints show "Archives are read-only".
  - Call `cleanup_on_exit` on exit and `cleanup_stale_at_start` at startup.
- [ ] **Step 6: Run** `build.ps1 -Check` and `smoke_all`. Expected: pass.
- [ ] **Step 7: Commit** `feat(ui): open, view, edit and extract from archives; read-only guards`.

### Task 8: UI smoke test, metrics, docs

**Files:**
- Create: `scripts/smoke_archive.ps1` (the same style as `smoke_copy.ps1`: temp only, INI backed up; send WM_COMMAND to buttons, not BM_CLICK)
- Modify: `scripts/smoke_all.ps1`, `README.md` (Features), `docs/PLAN.md`, `docs/metrics.md`

- [ ] **Step 1: Write `smoke_archive.ps1`.** It runs this sequence:
  1. Create a zip with `sub\a.txt` and `b.txt`.
  2. Enter the zip; the rows are `..`, `sub` and `b.txt`.
  3. Go into `sub`, then `..` twice; the cursor ends on the zip file.
  4. F3 on `b.txt` opens the viewer with the right title. Close it with Esc.
  5. F5 to the other panel; the file exists with equal bytes.
  6. F8 shows "Archives are read-only" in the panel status.
  7. After exit, `%TEMP%\StasevCommander\<pid>` is gone.
- [ ] **Step 2: Run** `smoke_archive` 3× and `smoke_all`. Expected: all pass.
- [ ] **Step 3: Record metrics** in `docs/metrics.md`: exe size before and after, the time to list a 10,000-entry zip, and the time to list a 1 GB tar.gz. Write the file as UTF-8 without BOM.
- [ ] **Step 4: Update README and PLAN.** In README, list archive browsing with its formats and say it is read-only. In PLAN, mark step 1 done and note step 2 (save back into zip) and RAR as later.
- [ ] **Step 5: Commit** `test(archive): UI smoke test; docs and metrics`.
