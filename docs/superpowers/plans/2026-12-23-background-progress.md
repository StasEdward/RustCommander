# Background Progress Window Implementation Plan

**Spec:** `docs/superpowers/specs/2026-12-23-background-progress-design.md`

**Architecture:** all in `crates/sc-app/src/copy_window.rs`. `View` (Full, Compact, Summary) and
`spot(view, id)` say which controls are shown and where, in dialog units; `apply_view` lays the
window out by them. No change in `sc-core` or in the main window.

- [x] **Task 1: layouts and texts.** `View`, `spot`, `compact_title`, `compact_text`,
      `stack_place` with unit tests; the template and `finish` use `spot` too.
- [x] **Task 2: switching.** The Background/Foreground button, places of both layouts, stacking.
- [x] **Task 3: focus.** `before` is kept in WM_ACTIVATE; `hand_back` after every action in the
      small window; questions of a background job open without activation.
- [x] **Task 4: check.** `scripts/smoke_background.ps1`, `scripts/check.ps1`, README.

Not checked: a real move between monitors of different DPI (both monitors here are at 96), a job
to a server, and the small window of a move or packing job (same code, tested with copies).
