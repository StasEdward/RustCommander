# Copy/Move Engine with Background Windows Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace F5/F6's Explorer copy with our own multi-threaded `CopyFile2` engine, a TC-style dialog and non-modal progress windows with pause/resume and a queue.

**Architecture:** A UI-free engine in `sc-core/src/copy/` (scan → lanes calling `CopyFile2`, conflicts and errors answered through a job handle) streams events over an mpsc channel. `sc-app` adds the F5/F6 dialog and one owned top-level progress window per job. Delete, rename and new folder stay on `IFileOperation`.

**Tech Stack:** Rust 2024, windows 0.101 (Win32 + GDI), `std::thread` + `mpsc` + `Condvar` (no new crates).

**Spec:** `docs/superpowers/specs/2026-12-08-copy-queue-design.md` (read it first; "Decisions after review" overrides earlier lines).

## Global Constraints

- No new crates and no async runtime. Threads are `std::thread`, waits are `Condvar`, events use `std::sync::mpsc`.
- The UI thread never does disk I/O for copying. Every engine call from the UI either returns at once or posts work.
- Lanes per job: N = min(8, available_parallelism). One "large" lane plus N−1 "small" lanes. Large means ≥ 64 MiB. If the source or target has a seek penalty (`storage::has_seek_penalty == Some(true)`), there is a single lane.
- `CopyFile2` flags: always `COPY_FILE_COPY_SYMLINK | COPY_FILE_FAIL_IF_EXISTS`; add `COPY_FILE_NO_BUFFERING` for files ≥ 256 MiB.
- Overwrite: copy to `~<name>.sc-tmp` (hidden) in the target folder, then `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`. Clear read-only, hidden and system on the old target before the swap.
- Automatic rename: `name (2).ext`, `name (3).ext`, … (folders: `name (2)`).
- A move never deletes a source before its copy succeeded. Cancel and failure never leave a partial target or a leftover `.sc-tmp`.
- Links are only name-surrogate reparse points (`IsReparseTagNameSurrogate`, i.e. tag bit `0x2000_0000`).
  - A top-level selected directory link is followed one level: its contents are copied, links inside it are not.
  - Directory links deeper in the tree are not copied; they are listed in the summary.
  - A file symlink is copied as a link; on `ERROR_PRIVILEGE_NOT_HELD` it is copied again without `COPY_FILE_COPY_SYMLINK`.
- Mask: `sc_core::mask::MaskSet`, applied to files only (selected files too).
  - With `*.*` (`is_match_all`), empty folders are copied.
  - With any other mask, a target folder is created only if a file inside it matches.
- The progress window refreshes on a 150 ms timer. Speed is a moving average over the last 3 s.
- Theming, DPI and keyboard handling follow `crates/sc-app/src/dialog.rs`: `DialogColors`, `DarkMode`, Enter = OK, Esc = Cancel, F2 = Queue.
- Run commands with `powershell -File build.ps1 -Check` (clippy `-D warnings` + tests + release build). It must pass after every task.

## Review Focus

1. **A target inside the source** (copy `C:\a` into `C:\a\sub`). Expect a refusal before any work starts, not endless recursion. Test in Task 1 (`target_inside_source_is_refused`).
2. **A source file locked by another process** (opened without sharing). Expect an error event with Retry/Skip, and the other files still copied. Test in Task 4 (`locked_source_reports_error_and_continues`).
3. **Paths longer than 260 characters.** Expect them to copy like short ones (use `to_wide_nul()`, which adds `\\?\`). Test in Task 4 (`long_paths_copy`).
4. **Closing the progress window or the app while paused.** Expect cancel to wake paused lanes and remove partial files, with no hang. Test in Task 3 (`cancel_while_paused_cleans_up`).
5. **A file name that is the same but differs in case only on the target** (`A.txt` vs `a.txt`). Expect it to count as a conflict, as NTFS is case-insensitive. Test in Task 4 (`case_only_difference_is_a_conflict`).

---

### Task 1: Pure rules — target parsing, auto-rename, conflict policy

**Files:**
- Create: `crates/sc-core/src/copy/mod.rs` (module root, public types)
- Create: `crates/sc-core/src/copy/names.rs`
- Modify: `crates/sc-core/src/lib.rs` (add `pub mod copy;`)

**Interfaces:**
- Produces (in `copy/mod.rs`):
  - `pub enum Kind { Copy, Move }`
  - `pub enum OverwriteMode { Ask, OverwriteAll, SkipAll, OverwriteOlder, RenameAll }` (Default = Ask)
  - `pub enum Target { Into(WPath), As(WPath) }`. `Into` means a folder, created if missing. `As` means the full new path of a single item.
  - `pub enum ConflictAnswer { Overwrite, OverwriteAll, Skip, SkipAll, OverwriteAllOlder, Rename, RenameAll, Cancel }`
- Produces (in `copy/names.rs`):
  - `pub fn resolve_target(input: &str, base: &WPath, sources: &[WPath], is_dir: &dyn Fn(&WPath) -> bool) -> Result<Target, String>`. Rules (spec, Decisions 4):
    - a path ending in `\` → `Into`;
    - an existing folder → `Into`;
    - one source and a full path that is not a folder → `As`;
    - several sources and a missing path → `Into`;
    - a plain name with one source → `As(base.join(name))`;
    - otherwise `Err`.

    `Err` texts: "source and target folder are the same" and "the target is inside the source folder".
  - `pub fn auto_rename(name: &[u16], is_dir: bool, exists: &dyn Fn(&[u16]) -> bool) -> Vec<u16>`
  - `pub enum Decision { Copy, Overwrite, Skip, Rename(Vec<u16>), AskUser }`
  - `pub fn decide(mode: OverwriteMode, src_mtime: u64, dst_mtime: u64) -> Decision`. `Ask` gives `AskUser`. `OverwriteOlder` gives `Overwrite` only if `src_mtime > dst_mtime`, else `Skip`. `RenameAll` gives `Rename` (the caller fills in the name).
  - `pub fn apply_answer(mode: &mut OverwriteMode, answer: ConflictAnswer) -> Decision`. The "all" answers update `mode`.

- [ ] **Step 1: Write failing tests in `names.rs`:**

```rust
#[test] fn trailing_backslash_means_into() { /* "D:\\x\\" -> Target::Into(D:\x) even if missing */ }
#[test] fn existing_folder_means_into() {}
#[test] fn single_full_path_means_as() { /* "D:\\x\\new.txt", 1 source, not a dir -> As */ }
#[test] fn many_sources_missing_path_means_into() {}
#[test] fn plain_name_single_source_renames_in_base() { /* "b.txt" -> As(base\b.txt) */ }
#[test] fn same_folder_is_refused() { /* Err("source and target folder are the same") */ }
#[test] fn target_inside_source_is_refused() { /* sources [C:\a], "C:\\a\\sub\\" -> Err(..inside..) */ }
#[test] fn auto_rename_counts_up() { /* exists: a.txt, a (2).txt -> "a (3).txt"; dir "d" -> "d (2)" */ }
#[test] fn overwrite_older_compares_times() { /* decide(OverwriteOlder, 2, 1)=Overwrite; (1,2)=Skip; (1,1)=Skip */ }
#[test] fn all_answers_update_mode() { /* apply_answer(&mut Ask, SkipAll) == Skip and mode == SkipAll */ }
```

- [ ] **Step 2: Run** `cargo test -p sc-core --lib copy::names`. Expected: FAIL (module missing).
- [ ] **Step 3: Implement the types and functions above.** Compare paths case-insensitively (`starts_with_ignore_case` in `sc_core::sort`, or upper-case UTF-16).
- [ ] **Step 4: Run the same command.** Expected: PASS.
- [ ] **Step 5: Commit** `feat(copy): target rules, auto-rename, conflict policy`.

### Task 2: Scan — expand sources into a copy plan

**Files:**
- Create: `crates/sc-core/src/copy/plan.rs`

**Interfaces:**
- Consumes: `listing::enumerate`, `MaskSet`, `Target` (Task 1).
- Produces:
  - `pub struct PlanDir { pub source: WPath, pub target: WPath, pub attrs: u32, pub mtime: u64, pub has_files: bool }`
  - `pub struct PlanFile { pub source: WPath, pub target: WPath, pub size: u64, pub mtime: u64, pub attrs: u32, pub is_link: bool, pub dir_index: Option<usize> }`
  - `pub struct Plan { pub dirs: Vec<PlanDir>, pub files: Vec<PlanFile>, pub links_skipped: Vec<WPath>, pub bytes: u64 }`. `dirs` are in creation order: a parent comes before its children.
  - `pub fn scan(sources: &[WPath], target: &Target, mask: &MaskSet, cancel: &AtomicBool) -> Result<Plan, (WPath, i32)>`

- [ ] **Step 1: Write failing tests** (temp trees under `%TEMP%`, like `listing.rs` tests):

```rust
#[test] fn nested_tree_maps_to_target() { /* a/{x.txt, s/{y.txt}} into T -> dirs [T\a, T\a\s], files 2, bytes = sum */ }
#[test] fn mask_filters_files_not_dirs() { /* *.txt over a/{x.txt,z.bin,s/y.txt} -> files x,y; dirs a, a\s both has_files */ }
#[test] fn mask_drops_dirs_without_matches() { /* *.txt, a/{e/(empty), b/z.bin} -> dirs only those with matches */ }
#[test] fn match_all_keeps_empty_dirs() { /* *.* keeps a\e */ }
#[test] fn nested_junction_not_followed() { /* mklink /J a\j -> a\s : links_skipped == [a\j], no files under j */ }
#[test] fn selected_junction_followed_one_level() { /* sources [j] -> its files copied, inner links skipped */ }
#[test] fn as_target_renames_single_item() { /* Target::As(T\new) for dir a -> dirs[0].target == T\new */ }
#[test] fn cancel_stops_scan() {}
```

- [ ] **Step 2: Run** `cargo test -p sc-core --lib copy::plan`. Expected: FAIL.
- [ ] **Step 3: Implement `scan`.** Use an iterative DFS and keep sibling order. Detect a name surrogate as `attrs & REPARSE != 0 && reparse_tag & 0x2000_0000 != 0`. After the walk, compute `has_files` bottom-up.
- [ ] **Step 4: Run the same command.** Expected: PASS.
- [ ] **Step 5: Commit** `feat(copy): scan sources into a plan`.

### Task 3: `CopyFile2` wrapper with progress, pause and cancel

**Files:**
- Create: `crates/sc-core/src/copy/file.rs`
- Modify: `crates/sc-core/Cargo.toml` (if `CopyFile2` needs another windows feature; it lives in `Win32_Storage_FileSystem`)

**Interfaces:**
- Produces:
  - `pub struct Control { pub paused: Mutex<bool>, pub cv: Condvar, pub cancel: AtomicBool }`, with `pub fn pause(&self)`, `pub fn resume(&self)`, `pub fn cancel(&self)` (cancel also wakes waiters) and `pub fn wait_if_paused(&self) -> bool` (false = cancelled).
  - `pub struct Counters { pub bytes_done: AtomicU64, pub file_done: AtomicU64, pub file_total: AtomicU64 }`
  - `pub fn copy_file(src: &WPath, dst: &WPath, size: u64, link: bool, ctl: &Control, counters: &Counters) -> Result<(), i32>`. It returns `Err(HRESULT)`; a cancel gives `ERROR_REQUEST_ABORTED` (`0x800704D3`). On `ERROR_PRIVILEGE_NOT_HELD` with `link`, it retries without `COPY_FILE_COPY_SYMLINK`.

- [ ] **Step 1: Write failing tests:**

```rust
#[test] fn copies_data_attrs_and_times() { /* 3 MB file, hidden+archive, set mtime; after copy: bytes equal, attrs, mtime equal */ }
#[test] fn fail_if_exists() { /* dst exists -> Err(ERROR_FILE_EXISTS hresult) and dst untouched */ }
#[test] fn pause_blocks_and_resume_finishes() { /* 300 MB sparse-free file; pause after bytes_done>0; wait 300 ms: bytes_done unchanged; resume -> Ok, sizes equal */ }
#[test] fn cancel_leaves_no_target() { /* cancel mid-copy -> Err(0x800704D3), !dst.exists() */ }
#[test] fn cancel_while_paused_cleans_up() { /* pause, cancel -> returns within 1 s, !dst.exists() */ }
```

- [ ] **Step 2: Run** `cargo test -p sc-core --lib copy::file`. Expected: FAIL.
- [ ] **Step 3: Implement `copy_file`.**
  - `COPYFILE2_EXTENDED_PARAMETERS` with `pProgressRoutine`, and `pvCallbackContext` = `&(ctl, counters)`.
  - On `COPYFILE2_CALLBACK_CHUNK_FINISHED`: store the file's progress and add the delta to `bytes_done`. If cancel is set, return `COPYFILE2_PROGRESS_CANCEL`; otherwise call `wait_if_paused()` and return `COPYFILE2_PROGRESS_CONTINUE`, or `CANCEL` if it reports cancelled.
  - After a failure, delete a leftover `dst` if one exists.
- [ ] **Step 4: Run the same command.** Expected: PASS.
- [ ] **Step 5: Commit** `feat(copy): CopyFile2 wrapper with pause and cancel`.

### Task 4: Copy job — lanes, conflicts, errors, summary

**Files:**
- Modify: `crates/sc-core/src/copy/mod.rs` (job API)
- Create: `crates/sc-core/src/copy/job.rs`

**Interfaces:**
- Consumes: Tasks 1–3, `storage::has_seek_penalty`.
- Produces (re-exported from `copy`):
  - `pub struct JobSpec { pub kind: Kind, pub sources: Vec<WPath>, pub target: Target, pub mask: MaskSet, pub mode: OverwriteMode }`
  - `pub enum JobState { Queued, Scanning, Running, Paused, Done, Cancelled, Failed }`
  - `pub struct Progress { pub state: JobState, pub files_done: u64, pub files_total: u64, pub bytes_done: u64, pub bytes_total: u64, pub file_done: u64, pub file_total: u64, pub current: Option<(WPath, WPath)> }`
  - `pub struct ConflictInfo { pub source: WPath, pub target: WPath, pub src_size: u64, pub src_mtime: u64, pub dst_size: u64, pub dst_mtime: u64, pub dst_attrs: u32 }`
  - `pub struct ErrorInfo { pub path: WPath, pub hresult: i32, pub needs_admin: bool, pub windows_copy_allowed: bool }`
  - `pub enum ErrorAnswer { Retry, Skip, SkipAll, Cancel, UseWindowsCopy }`
  - `pub struct Summary { pub state: JobState, pub files_copied: u64, pub skipped: Vec<WPath>, pub failed: Vec<(WPath, i32)>, pub links_not_copied: Vec<WPath>, pub windows_copy: Vec<WPath> }`. `windows_copy` holds the top-level items handed to `IFileOperation`.
  - `pub enum JobEvent { Conflict(ConflictInfo), Error(ErrorInfo), Finished(Summary) }`
  - `pub struct JobHandle` (Clone). Methods:
    - `fn id(&self) -> u64`
    - `fn progress(&self) -> Progress`
    - `fn pause(&self)`, `fn resume(&self)`, `fn cancel(&self)`
    - `fn answer_conflict(&self, a: ConflictAnswer)`
    - `fn answer_error(&self, a: ErrorAnswer)`
  - `pub fn start(spec: JobSpec, events: Sender<(u64, JobEvent)>, wake: Arc<dyn Fn() + Send + Sync>) -> JobHandle`

- [ ] **Step 1: Write failing tests** (a test helper drives the event loop and answers through the handle):

```rust
#[test] fn copies_tree_with_many_small_files() { /* 500 files in 5 dirs -> Finished(Done), files_copied == 500, contents equal, dir mtimes and attributes (e.g. hidden dir) equal to source */ }
#[test] fn ask_conflict_then_skip_all() { /* 3 existing targets, Ask: first Conflict answered SkipAll -> no more Conflict events, targets unchanged */ }
#[test] fn overwrite_keeps_old_on_failure() { /* make source unreadable after scan (lock it): old target content intact, no ~*.sc-tmp left */ }
#[test] fn overwrite_clears_readonly_target() { /* OverwriteAll over read-only target -> new content, no RO attr */ }
#[test] fn rename_all_auto_names() { /* RenameAll -> "a (2).txt" created, original untouched */ }
#[test] fn case_only_difference_is_a_conflict() { /* source A.txt, target a.txt -> Conflict event */ }
#[test] fn locked_source_reports_error_and_continues() { /* 1 locked of 10: Error event; answer Skip -> 9 copied, summary.skipped has 1 */ }
#[test] fn long_paths_copy() { /* source tree with a 300-char path -> copied */ }
#[test] fn pause_resume_and_progress() { /* pause: state Paused, bytes_done frozen for 300 ms; resume -> Done; progress totals match plan */ }
#[test] fn cancel_mid_job() { /* Finished(Cancelled), no partial or .sc-tmp files */ }
```

- [ ] **Step 2: Run** `cargo test -p sc-core --lib copy::job`. Expected: FAIL.
- [ ] **Step 3: Implement `start`.**
  - One job thread does three things: it scans (state Scanning), creates the dirs, then spawns the lanes (state Running).
  - Large and small lanes pull from two index queues under one `Mutex`.
  - A lane that needs an answer sends the event, then waits on a per-job `Mutex<Option<Answer>>` + `Condvar`. One question is asked at a time, guarded by a "question in flight" lock.
  - Directory times are set after all lanes have finished.
  - Calling `wake()` after each event send is enough; the UI polls `progress()` on its timer.
- [ ] **Step 4: Run the same command.** Expected: PASS.
- [ ] **Step 5: Commit** `feat(copy): copy jobs with lanes, conflicts and errors`.

### Task 5: Move — same volume and cross volume

**Files:**
- Modify: `crates/sc-core/src/copy/job.rs`

**Interfaces:**
- Consumes: Task 4 job internals.
- Produces: `Kind::Move` handled by `start`. A same-volume check helper: `fn same_volume(a: &WPath, b: &WPath) -> bool`, which compares `GetVolumePathNameW` + `GetVolumeNameForVolumeMountPointW`.

- [ ] **Step 1: Write failing tests:**

```rust
#[test] fn same_volume_move_is_rename() { /* dir with 1000 files moved within %TEMP%: < 200 ms, source gone, target complete */ }
#[test] fn same_volume_move_conflict_inside_falls_back() { /* target already has a\x.txt: Ask -> Conflict for x.txt only; others moved; empty source dirs removed */ }
#[test] fn same_volume_move_with_mask_moves_matching_files_only() { /* *.txt: .bin files stay in source */ }
#[test] fn cross_volume_move_deletes_after_copy() { /* only if a second fixed drive exists (skip otherwise): source gone, target complete */ }
#[test] fn cancelled_move_keeps_unmoved_sources() {}
```

- [ ] **Step 2: Run** `cargo test -p sc-core --lib copy::job::tests::*move*`. Expected: FAIL.
- [ ] **Step 3: Implement.**
  - Same volume with `*.*`: `MoveFileExW` per top-level item. On `ERROR_ALREADY_EXISTS` for a directory, fall back to file-by-file for that directory.
  - With a mask, or across volumes: copy each file (Task 4 path), then `DeleteFileW` the source on success. Remove empty source dirs deepest first at the end.
- [ ] **Step 4: Run the same command.** Expected: PASS.
- [ ] **Step 5: Commit** `feat(copy): move within and across volumes`.

### Task 6: Queue

**Files:**
- Create: `crates/sc-core/src/copy/queue.rs`

**Interfaces:**
- Produces: `pub struct JobQueue` (cheap Clone), with `pub fn new() -> Self` and `pub fn push(&self, spec: JobSpec, events: Sender<(u64, JobEvent)>, wake: Arc<dyn Fn() + Send + Sync>) -> JobHandle`. The job starts in `Queued` and runs when the previous queued job reaches `Finished`. Cancelling a queued job removes it without running it.

- [ ] **Step 1: Write failing tests:** `queued_jobs_run_one_after_another`, which records start/finish order and checks that job 2 starts after job 1 finishes. `cancel_queued_job_never_runs`, which checks that its target was never created.
- [ ] **Step 2: Run** `cargo test -p sc-core --lib copy::queue`. Expected: FAIL.
- [ ] **Step 3: Implement it with one dispatcher thread and a `Condvar`.** This reuses `start`, which gets an extra "gate" so a queued job waits before scanning.
- [ ] **Step 4: Run the same command.** Expected: PASS.
- [ ] **Step 5: Commit** `feat(copy): background queue`.

### Task 7: Benchmark against IFileOperation

**Files:**
- Create: `crates/sc-shell/examples/copy_bench.rs`
- Modify: `crates/sc-shell/Cargo.toml` (`[dev-dependencies] sc-core.workspace = true`)
- Modify: `docs/metrics.md`

- [ ] **Step 1: Write `copy_bench`.**
  - Usage: `copy_bench [SRC_ROOT] [DST_ROOT]`, with both defaulting to `%TEMP%`.
  - It creates 2,000 × 4 KiB files and one 2 GiB file. It copies each set with `copy::start` and with `fileop::spawn(FileOp::Copy)`, 3 runs each, deleting targets between runs, and prints medians.
- [ ] **Step 2: Run** `cargo run --release -p sc-shell --example copy_bench`, on the same disk and from C: to D:. Expected: the new engine is faster than `IFileOperation` on small files and within ±10% on the large file.
- [ ] **Step 3: Record the table in `docs/metrics.md`** with the date and hardware line, then commit `bench(copy): engine vs IFileOperation`.

### Task 8: F5/F6 dialog and target history

**Files:**
- Create: `crates/sc-app/src/copy_dialog.rs`
- Modify: `crates/sc-app/src/main.rs` (`#[cfg(windows)] mod copy_dialog;`)
- Modify: `crates/sc-core/src/settings.rs` (`pub copy_history: Vec<String>`, INI `[CopyHistory]` Count/Item0..N, max 20, same shape as `cmd_history`)
- Modify: `crates/sc-app/src/window.rs` (`copy_or_move`)

**Interfaces:**
- Consumes: `resolve_target`, `OverwriteMode`, `Kind` (Task 1).
- Produces:
  - `pub struct CopyDialogInit<'a> { pub title: &'a str, pub prompt: &'a str, pub target: &'a str, pub history: &'a [String], pub mask: &'a str, pub mode: OverwriteMode }`
  - `pub struct CopyDialogResult { pub target: String, pub mask: String, pub mode: OverwriteMode, pub queue: bool }`
  - `pub fn show(owner: HWND, dark: &DarkMode, colors: DialogColors, init: &CopyDialogInit) -> Option<CopyDialogResult>`

- [ ] **Step 1: Write a failing settings test,** `copy_history_roundtrip` in `settings.rs`: write 3 items, read them back in order, and check that more than 20 are capped.
- [ ] **Step 2: Run** `cargo test -p sc-core --lib settings`. Expected: FAIL. **Step 3:** implement. **Step 4:** PASS.
- [ ] **Step 5: Build `copy_dialog::show`.**
  - Controls, top to bottom:
    - the prompt label ("Copy 3 files, 1 folder to:");
    - a combo box for the target (editable, with history);
    - "Only files of this type:" with an edit field (default `*.*`);
    - "If the file exists:" with a dropdown in the `OverwriteMode` order;
    - OK, F2 Queue, Cancel.
  - F2 anywhere in the dialog means Queue.
  - It is modal to `owner`.
- [ ] **Step 6: Wire `copy_or_move`.**
  - Show the dialog.
  - Run `resolve_target`; on `Err`, `set_error` with the text.
  - Push the target to `copy_history`.
  - Build a `JobSpec` and hand it to Task 9's `start_copy_job(spec, queue)`. Until Task 9 lands, call `copy::start` and ignore events.
- [ ] **Step 7: Run** `powershell -File build.ps1 -Check`. Expected: OK. Then do a manual F5 run: the dialog is themed in dark and light mode, and Esc cancels.
- [ ] **Step 8: Commit** `feat(ui): TC-style F5/F6 dialog with target history`.

### Task 9: Progress window, conflict and error dialogs, queue and exit

**Files:**
- Create: `crates/sc-app/src/copy_window.rs`
- Modify: `crates/sc-app/src/window.rs`
- Modify: `crates/sc-app/src/main.rs`

**Interfaces:**
- Consumes: `JobHandle`, `JobEvent`, `JobQueue`, `ConflictInfo`, `ErrorInfo`, `Summary` (Tasks 4–6).
- Produces:
  - `pub fn open(owner: HWND, job: JobHandle, kind: Kind, theme: &Theme, dark: &DarkMode) -> windows::core::Result<HWND>`. It creates an owned top-level window that is not modal.
  - `pub fn on_event(hwnd: HWND, ev: JobEvent)`. A conflict or error shows a dialog modal to this window only and sends the answer through the handle. `Finished` closes the window, or keeps it open with a summary if anything was skipped, failed or not copied.
  - In `window.rs`:
    - fields `copy_jobs: RefCell<HashMap<u64, HWND>>`, `job_tx/job_rx` (channel), `queue: JobQueue`;
    - `fn start_copy_job(&self, spec: JobSpec, queue: bool)`;
    - a new `WM_APP_COPY_EVENT` drains `job_rx` and routes each event by job id. On `Finished` it refreshes both panels and drive info (like `on_op_done`) and unmarks the selection when the job completed.
    - `ErrorAnswer::UseWindowsCopy` → `run_op(FileOp::Copy/Move { sources: summary.windows_copy, … })`.

- [ ] **Step 1: Build the progress window.** It shows:
  - the From and To lines;
  - a file bar and a total bar (`PROGRESS_CLASS`, themed like `dialog.rs`);
  - "x of y files · speed · time left";
  - Pause/Resume and Cancel buttons.

  The title is "Copying 42% — 1.2 GB of 2.9 GB". A 150 ms timer reads `job.progress()`, and speed is a 3 s moving average. Closing the window means Cancel, after "Cancel this operation?". Queued jobs show "Waiting in queue".
- [ ] **Step 2: Build the conflict dialog.**
  - It shows the source and target size, date and attributes (R/H/S), with the buttons from the spec, Goal 3.
  - Esc means Cancel.
  - Its result is a `ConflictAnswer`.
- [ ] **Step 3: Build the error dialog.**
  - It shows the message from the HRESULT and offers Retry / Skip / Skip all / Cancel.
  - When `windows_copy_allowed` is set, it adds "Use Windows copy" with the note "Windows will ask its own questions for these items".
- [ ] **Step 4: Handle exit.** In `WM_CLOSE`, if `copy_jobs` is not empty, ask "N operations are running. Stop them and exit?". On Yes, cancel all jobs, wait up to 3 s for `Finished`, then close. On No, keep running.
- [ ] **Step 5: Run** `powershell -File build.ps1 -Check`. Expected: OK.
- [ ] **Step 6: Commit** `feat(ui): background progress windows, conflict/error dialogs, queue`.

### Task 10: UI smoke test, README, metrics

**Files:**
- Create: `scripts/smoke_copy.ps1` (same style as `scripts/smoke_m5.ps1`: temp folders only, INI backed up and restored)
- Modify: `scripts/smoke_all.ps1` (add `smoke_copy`), `README.md` (Features: copy/move section), `docs/PLAN.md` (mark the copy queue as done)

- [ ] **Step 1: Write `smoke_copy.ps1`.** It covers:
  - F5 + Enter copies 50 files: the window appears, then closes, and the target is complete;
  - F5 + F2 twice: two windows, and the second shows "Waiting in queue" until the first finishes;
  - Pause: bytes frozen for 1 s; Resume finishes the job;
  - a conflict answered with Skip all: targets are unchanged;
  - Alt+F4 during a paused job, answered Yes: the app exits, with no `.sc-tmp` and no partial files.
- [ ] **Step 2: Run** `powershell -File scripts\smoke_all.ps1`. Expected: every script passes.
- [ ] **Step 3: Update README and PLAN, then commit** `test(copy): UI smoke test; docs`.
