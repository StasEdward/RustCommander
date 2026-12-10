# Button Bar Implementation Plan

> **For agentic workers:** executed natively in the session that wrote it
> (superpowers:executing-plans). Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** A Total Commander style bar of quick-access buttons under the menu.

**Architecture:** `sc-core::buttonbar` holds the model, parameter expansion, TC import and
pure layout rules (unit-tested). `sc-app/src/window/bar.rs` is the child window and its
wiring into `MainWindow`; `sc-app/src/bar_icons.rs` loads icons on a worker;
`sc-app/src/bar_dialog.rs` is the editor. COM (shortcuts, file/icon pickers) is in `sc-shell`.

**Tech Stack:** Rust 2024, `windows` 0.101, no new dependencies.

**Spec:** `docs/superpowers/specs/2026-12-10-button-bar-design.md`

## Global Constraints
- No disk access on the UI thread (see `window.rs` module docs); no `RefCell` borrow across a
  call that can re-enter.
- UI text and repo text in English. Every `unsafe` block has a `SAFETY` comment
  (`clippy -D warnings`).
- Window procedures and COM callbacks run under `crash::guard`.

## Review Focus
- A name with spaces in `%P%N`: one argument, also when the folder ends in `\` (Task 1 test).
- A corrupt `[ButtonBar]` (Count huge, missing keys): bounded, no panic (Task 1 test).
- A command path with spaces and no quotes (TC stores it so): the whole file runs (Task 1 test).
- An unreachable network icon or folder: the bar paints at once, the icon comes later (Task 2).
- Editing or deleting while icons load: late icons of the old set are dropped (Task 2).

### Task 1: model (`crates/sc-core/src/buttonbar.rs`, `settings.rs`)
Produces: `BarButton { command, params, start_dir, icon, tooltip, show: ShowMode }`,
`BarButton::action() -> Action<'_> { Separator, Internal(&str), Command(&str) }`, `label()`,
`icon_spec() -> Option<(String, i32)>`, `for_path(path, is_dir)`, `expand(params, &Params, env)`,
`expand_env`, `program_and_args(command, is_file)`, `import_tc(text, tc_dir, known) -> Import`,
`read`/`write` for the INI, `move_button`; `Settings::{buttons, show_button_bar}`.
- [x] tests for each, fail, implement, pass

### Task 2: the bar (`window/bar.rs`, `bar_icons.rs`, `menu.rs`, `window.rs`)
Produces: `bar_icons::{spawn, draw, IconSet}`, `layout(width, buttons, dpi) -> Layout`,
`insert_index(cells, x)`, `MainWindow::{create_bar, layout_bar, run_bar_button,
bar_changed}`; `menu::internal(name) -> Option<Internal>`; `Cmd::{ButtonBar, EditButtonBar,
ImportButtonBar}`.
- [x] tests for `layout`, `insert_index`, `internal`; implement; build

### Task 3: drag and drop (`window/bar.rs`, `sc-shell/src/link.rs`)
Produces: `BarDropTarget: DropHandler`, `sc_shell::link::resolve(path) -> Option<Link>`.
- [x] shortcut test (create, resolve), implement; button reorder by mouse

### Task 4: editor (`bar_dialog.rs`, `sc-shell/src/pick.rs`)
Produces: `bar_dialog::show(owner, dark, colors, buttons, selected) -> Option<Vec<BarButton>>`.
- [x] implement; build

### Task 5: verify
- [x] `cargo fmt`, clippy `-D warnings`, tests, `scripts/smoke_buttonbar.ps1`; README
- [ ] by hand: drops from a panel and from Explorer, the right-click and `>>` menus, the pickers
