# Multi-Rename Implementation Plan

**Status:** done 2026-12-22; the steps below were not ticked off one by one.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ctrl+M renames the marked items by masks, with a live preview and Undo.

**Architecture:** `sc-core::multirename` makes new names from rules and judges them (pure);
`multirename::run` orders the renames and does them on disk. `sc-app/src/multirename_dialog.rs` is the
window, `window/multirename.rs` connects it to the panel and, for archives, to the archive edit job.

**Tech Stack:** Rust 2024, `windows`. No new dependency.

**Spec:** `docs/superpowers/specs/2026-12-22-multi-rename-design.md`

## Global Constraints

- Masks, order of the rules, statuses and texts exactly as in the spec.
- Nothing is ever overwritten: no `MOVEFILE_REPLACE_EXISTING`, no check-then-rename instead of it.
- `sc-core` gets no window types; the local time comes in as numbers.
- No `RefCell` borrow is held across a call that sends messages or runs a modal loop. Window
  procedures run under `crate::crash::guard`; every `unsafe` block has a true `SAFETY` comment.
- New menu command ids go at the end of `Cmd` (the UI smoke tests use the numbers).
- UI text, comments and docs in English. Working-copy files use CRLF.
- `cargo fmt --all --check`, clippy with `-D warnings` and all tests pass after every task.
- Branch `feature/multi-rename` from `main`; no push or PR without asking.

## Review Focus

- A chain or ring where one rename fails: the others must not land on wrong names
  (Task 2, `a_locked_file_in_a_ring_goes_back`).
- A new name taken by an item the panel hides (hidden files off, quick filter on)
  (Task 1, `a_hidden_neighbour_takes_a_name`; Task 4 passes all entries).
- Change of case only, for files and folders (Task 2, `only_the_case_changes`).
- Emoji and broken UTF-16 in `[N2-5]` (Task 1, `parts_count_whole_characters`).
- Undo after a partly failed run touches only what was renamed (Task 2, `undo_takes_back_what_was_done`).

---

### Task 1: New names and their problems

**Files:** Create `crates/sc-core/src/multirename.rs` (tests inside); modify `crates/sc-core/src/lib.rs`.

**Interfaces - produces:**

```rust
pub struct Stamp { pub year: u16, pub month: u16, pub day: u16, pub hour: u16, pub minute: u16, pub second: u16 }
pub struct Source { pub name: Vec<u16>, pub is_dir: bool, pub time: Option<Stamp> }
pub enum Case { Keep, Upper, Lower, First }
pub struct Rules { pub name: String, pub ext: String, pub find: String, pub replace: String,
                   pub case: Case, pub start: i64, pub step: i64, pub digits: u8 } // Default as in the spec
pub struct MaskError(pub String);                    // Display: `unknown mask [X]`, `"[" without "]"`
pub enum Status { Rename, Unchanged, Bad(NameProblem), Twice, Taken }
pub struct Preview { pub items: Vec<(Vec<u16>, Status)>, pub changes: usize, pub problems: usize }
impl Preview { pub fn ready(&self) -> bool }         // changes > 0 && problems == 0
/// Upper-cased names of the folder, made once when the window opens.
pub struct Neighbours; impl Neighbours { pub fn new<'a>(all: impl Iterator<Item = &'a [u16]>) -> Self }
pub fn preview(sources: &[Source], rules: &Rules, all: &Neighbours) -> Result<Preview, MaskError>;
```

- [ ] **Step 1: Write the failing tests.** `new(rules, name)` is the one new name of a file from 2026-12-22 17:16:23.
  - `masks`: `IMG_0412.JPG` with `[N]_[C]`, digits 3 → `IMG_0412_001.JPG`; `[N5-]` → `0412.JPG`; `[N1]-[E2-3]` → `I-PG.JPG`; `[YMD]-[hms]` → `20261222-171623.JPG`; `[Y].[M].[D] [h][m][s]` → `2026.12.22 171623.JPG`; extension mask empty → `IMG_0412`; `[N20]x` → `x.JPG`.
  - `names_without_an_extension`: `.gitignore` and `README` with `[N]` / `[E]` stay `Unchanged`; the folder `a.b` with Name `[N]x`, Extension `txt` → `a.bx`.
  - `wrong_masks`: `[X]`, `[N0]`, `[N5-2]`, `[N`, `[]` are errors.
  - `find_ignores_case_and_replaces_all`: `IMG_img.JPG`, find `img`, replace `a` → `a_a.JPG`; find `.jpg`, replace `.jpeg` → `IMG_img.jpeg`; find `.` is a plain dot; Cyrillic `ПРИВЕТ.txt`, find `привет`, replace `x` → `x.txt`.
  - `case_of_the_whole_name`: `aB.TxT` → `AB.TXT`, `ab.txt`, `Ab.txt`.
  - `the_counter_goes_on`: three items, the second unchanged by the rules, start 10, step -5, digits 2 → `10`, `05`, `00`; next `-5` → `-05`.
  - `parts_count_whole_characters`: `😀ab` with `[N1-2]` → `😀a`; a lone surrogate `0xD800` survives `[N]`.
  - `problems`: new name `a?` → `Bad(BadCharacter)`; two items to `x.txt` and `X.TXT` → both `Twice`; to a neighbour that stays → `Taken`; `a→b, b→a` both `Rename`; `a→b` while the source `b` is unchanged → `Taken`; `a.txt→A.txt` is `Rename`.
  - `a_hidden_neighbour_takes_a_name`: the neighbour is only in `all`, not in the sources → `Taken`.
- [ ] **Step 2:** `cargo test -p sc-core --lib multirename` - Expected: does not compile, `preview` not found.
- [ ] **Step 3: Implement.** Masks are parsed once per `preview`, not per item. Extensions as `Entry` finds them. Problems by one `HashMap<upper name, count>` over the new names plus a set of the source names that go away: linear.
- [ ] **Step 4:** same command - Expected: all pass.
- [ ] **Step 5: Commit** `feat(core): new names from masks, with their problems`.

### Task 2: Renaming on disk

**Files:** Create `crates/sc-core/src/multirename/run.rs` (move `multirename.rs` to `multirename/mod.rs`).

**Interfaces - consumes:** nothing of Task 1 but its names. **Produces:**

```rust
pub struct Pair { pub old: Vec<u16>, pub new: Vec<u16> }
pub enum Fate { Done, Failed(i32), Skipped, Left { hr: i32, temp: Vec<u16> } } // Skipped: cancelled
pub fn run(folder: &WPath, pairs: &[Pair], cancel: &AtomicBool, progress: &dyn Fn(usize)) -> Vec<Fate>; // one per pair
pub fn undo_of(pairs: &[Pair], fates: &[Fate]) -> Vec<Pair>; // only Done, reversed; from Left: temp → old
```

- [ ] **Step 1: Write the failing tests** (real files in a temp folder, each file holding its old name):
  - `a_chain_in_any_order`: `1→2, 2→3, 3→4`, given forwards and backwards; contents follow.
  - `rings`: `a→b, b→a` and `a→b, b→c, c→a`; afterwards no `*.rc-ren-*` is left.
  - `only_the_case_changes`: file `a.txt→A.TXT` and folder `dir→DIR`; the listing shows the new case.
  - `nothing_is_overwritten`: `b` exists and is not in the pairs: `a→b` is `Failed(0x800700B7)`, both files keep their contents.
  - `a_failure_leaves_the_rest`: `x` opened without sharing: `Failed(0x80070020)`, the other two `Done`.
  - `a_locked_file_in_a_ring_goes_back`: `a→b, b→a` with `b` locked: `a` keeps its name and contents, no temp name left, neither is `Done`.
  - `cancel_skips_the_rest`: cancel set from `progress` after the first: the others `Skipped`; a ring once begun is finished or taken back.
  - `undo_takes_back_what_was_done`: after a run with one failure `run(undo_of(..))` restores the first listing exactly.
  - `long_and_read_only`: a path over 260 characters and a read-only file are renamed.
- [ ] **Step 2:** `cargo test -p sc-core --lib multirename::run` - Expected: does not compile.
- [ ] **Step 3: Implement.** `MoveFileExW` on `to_extended()` paths with no flags. Follow each item to the one that holds its new name (names compared upper-cased): rename the end of the chain first; for a ring move its first item to the temporary name, do the others, then the first. When a rename fails, the ones waiting for its name fail with their own error from Windows. Iterative, not recursive (a chain can be 10,000 long).
- [ ] **Step 4:** same command - Expected: all pass.
- [ ] **Step 5: Commit** `feat(core): rename many files, chains and rings included`.

### Task 3: The window

**Files:** Create `crates/sc-app/src/multirename_dialog.rs`; modify `main.rs`, `util.rs` (`pub fn stamp(ticks: u64) -> Option<Stamp>`, local time, None for 0).

**Interfaces - consumes:** Tasks 1 and 2. **Produces:**

```rust
pub enum Place { Folder(WPath), Archive }
pub struct Init { pub place: Place, pub sources: Vec<Source>, pub all: Neighbours }
pub enum Outcome { Nothing, Renamed(Vec<Pair>), Archive(Vec<Pair>) } // Renamed: what stands after Undo
pub fn show(owner: HWND, dark: &DarkMode, theme: &Theme, init: Init) -> Outcome;
```

- [ ] **Step 1: Write the failing tests** for the parts without a window: `stamp(0)` is None and `stamp` agrees with `format_filetime`; `number_text` reads `-5`, refuses `x` and an empty field; `summary` gives `2 will be renamed`, `2 will be renamed, 1 problem`, `Nothing to rename`, `1 renamed, 1 failed`; `result_order` puts failures first and keeps the order otherwise.
- [ ] **Step 2:** `cargo test -p sc-app multirename` - Expected: does not compile.
- [ ] **Step 3: Implement** on the pattern of `pack_dialog.rs` (modal template, colors, dark theme) with a virtual list as in `search.rs`. Control ids 700 Name, 701 Extension, 702 Find, 703 Replace, 704 Case, 705 Start, 706 Step, 707 Digits, 708 list, 709 summary, 710 Undo, `IDOK` Rename, `IDCANCEL` Close. Title `Multi-Rename`. Every `EN_CHANGE` / `CBN_SELCHANGE` makes the preview again. The run is a thread that posts a private message; the window cannot be closed under it, only cancelled. In an archive Rename ends the dialog with `Archive`; Undo is hidden.
- [ ] **Step 4:** same command - Expected: pass. Then the speed: an ignored test `preview_speed` prints the time of `preview` for 10,000 items in release - Expected: under 50 ms; into `docs/metrics.md`.
- [ ] **Step 5: Commit** `feat(app): the Multi-Rename window`.

### Task 4: The command, on disk

**Files:** Create `crates/sc-app/src/window/multirename.rs`, `scripts/smoke_multirename.ps1`; modify `menu.rs`, `commands.rs`, `window.rs`, `scripts/smoke_all.ps1`, `README.md`.

**Interfaces - consumes:** `multirename_dialog::show`. **Produces:** `MainWindow::multi_rename(&self, idx: usize)`; `Cmd::MultiRename` (last in `Cmd`, id 1044).

- [ ] **Step 1: Write the failing tests:** in `commands.rs`, `cm_MultiRenameFiles` is `Cmd::MultiRename` on `Ctrl+M`; in `menu.rs`, `item_text("Multi-Rena&me...", ..)` ends in `\tCtrl+M`; in `window/multirename.rs`, `renamed_names(marks, pairs)` maps marks and cursor to new names, also for `a→b, b→a`.
- [ ] **Step 2:** `cargo test -p sc-app` - Expected: does not compile.
- [ ] **Step 3: Implement.** Items in row order (`model.row`), all of `model.entries()` as neighbours. Refused with a message: search results (`Multi-Rename: not in search results`), servers (`Multi-Rename: not on a server`), archives for now (Task 5). Then both panels are refreshed, marks and cursor by `renamed_names`.
- [ ] **Step 4:** `cargo test -p sc-app` - Expected: pass.
- [ ] **Step 5: UI smoke test** on the pattern of `smoke_pack.ps1`: Ctrl+M opens the window for three marked files; typing shows the new names in the list; two equal names turn Rename off; Rename changes the files on disk; Undo brings them back; swap by Find works; a hidden neighbour is `the name is taken`; Esc renames nothing. Expected: `all passed`. Also `smoke_menu`, `smoke_hotkeys`, `smoke_rename_click`: `all passed`.
- [ ] **Step 6: README** (feature text, key table, roadmap: multi-rename and hotkeys are done). **Commit** `feat(app): Ctrl+M renames many files`.

### Task 5: In archives

Needs PR 44 in `main`: merge `origin/main` into the branch first. If PR 44 is not merged yet, stop here and say so.

**Files:** Modify `window/multirename.rs`, `crates/sc-core/src/archive/write.rs` (tests), `scripts/smoke_multirename.ps1`, `README.md`.

**Interfaces - consumes:** `Outcome::Archive`, `rename_change`, `start_archive_edit`, `writable_panel`, `refuse_unless_writable`.

- [ ] **Step 1: Write the test** `many_renames_at_once` for zip, 7z and tar: `a→b, b→a`, a chain, a change of case and a folder with files in it, in one batch; contents follow. A test that passes at once is fine here (the batch is existing code); one that fails is fixed test-first.
- [ ] **Step 2: Write the failing test** `archive_changes` in `window/multirename.rs`: pairs in an inner folder become `Change::Rename` for files and `Change::RenameTree` for folders. Run: does not compile.
- [ ] **Step 3: Implement** and run `cargo test --workspace` - Expected: pass.
- [ ] **Step 4: Smoke:** three files of a zip and of a 7z renamed in one go, Undo not shown, a RAR refused. Expected: `all passed`; also `smoke_archivewrite`, `smoke_zipwrite`.
- [ ] **Step 5: Commit** `feat(app): Multi-Rename in archives`.

## Final checks

- [ ] Fmt, clippy, all tests; release build to `target/m4`; the smoke tests named above, one after another.
- [ ] `docs/metrics.md`: exe size before and after.
