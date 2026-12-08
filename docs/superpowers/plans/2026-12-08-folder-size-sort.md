# Folder-size sorting Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Sorting by Size orders folders by their computed size after Alt+Shift+Enter.

**Architecture:** `PanelModel` owns the computed folder sizes; the comparator takes a size lookup; the window re-sorts once when an all-folders calculation ends.

**Tech Stack:** Rust 2024, sc-core (`sort.rs`, `panel.rs`), sc-app (`window.rs`).

**Spec:** `docs/superpowers/specs/2026-12-08-folder-size-sort-design.md`

## Global Constraints
- Folders always above files; unknown folder sizes after known ones, by name ascending, in both directions.
- No re-sort after Space on one folder or after sizes of marked folders.

## Review Focus
1. A refresh (watcher) of the same folder after Alt+Shift+Enter keeps the size order — `PanelModel::reset` keeps sizes; covered by `sizes_survive_quiet_reset`.
2. Leaving the folder forgets the sizes (no stale order in another folder) — window clears them where it cleared `dir_sizes`.
3. Descending order with equal sizes stays deterministic (name as tie-break, reversed with the direction like files).
4. The quick filter / hidden files: sizes of hidden folders do not matter (only `view` is sorted).
5. Cursor stays on the same entry after the end-of-calculation re-sort.

---

### Task 1: Comparator and model

**Files:** Modify `crates/sc-core/src/sort.rs`, `crates/sc-core/src/panel.rs`

**Interfaces — Produces:**
- `sort::compare_with(a: &Entry, b: &Entry, spec: SortSpec, dir_size: &dyn Fn(&Entry) -> Option<u64>) -> Ordering`
- `PanelModel::set_dir_size(&mut self, name: Box<[u16]>, bytes: u64)` (no re-sort), `dir_size(&self, name: &[u16]) -> Option<u64>`, `clear_dir_sizes(&mut self)`, `resort_now(&mut self)`

- [ ] Step 1: tests `folders_by_computed_size` (sort.rs: asc and desc, unknown after known by name) and `model_sorts_by_dir_sizes_after_resort_now` + `sizes_survive_quiet_reset` (panel.rs). Run `cargo test -p sc-core --lib sort panel` → FAIL (missing functions).
- [ ] Step 2: implement; run → PASS; whole sc-core suite green.

### Task 2: Window

**Files:** Modify `crates/sc-app/src/window.rs`

- [ ] Replace the panel state's `dir_sizes` with the model's sizes (Size column, events, clear on leaving).
- [ ] `calc_dir_sizes(idx, None)` sets `resort_after_sizes`; on `SizeEvent::Done` with that flag and sort key Size: `resort_now`, keep the cursor entry.
- [ ] `build.ps1 -Check` green; manual check in the app: Alt+Shift+Enter in a folder with subfolders, sort by Size.
- [ ] Commit `feat(sort): sort folders by computed size after Alt+Shift+Enter`.
