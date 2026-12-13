# Markdown Viewer Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** F3 on a `.md` file shows it rendered (monospace with styles) in the existing viewer;
M switches to the raw text and back.

**Architecture:** `viewer/markdown.rs` lays a Markdown source out for a width in columns into
a UTF-8 buffer of rendered lines, a table of style runs by byte range, and a map from rendered
lines to source offsets (pure, unit-tested). The viewer reads everything text mode shows
through one accessor, `Viewer::shown()`, which yields either the file's bytes or the layout's
buffer, so `Rows`, `row_cells`, selection, word selection, Shift+keys and copy run unchanged on
the rendered text. Painting splits each visible row into style spans and draws them with bold
/ italic fonts, colours, underline / strike lines and code bands.

**Tech Stack:** Rust 2024, `windows` 0.101 (GDI), new dependency `pulldown-cmark` 0.13
(`default-features = false`).

**Spec:** `docs/superpowers/specs/2026-12-13-markdown-viewer-design.md`

## Global Constraints
- Rendered only for `.md` / `.markdown` (any case), file size ≤ 8 MB (`MD_LIMIT = 8 << 20`),
  `Part::Whole`, and not detected as binary; otherwise the viewer behaves exactly as today.
- Keys: **M** rendered ⇄ raw text (no-op on files without Markdown); **H** / **Tab** text ⇄
  hex; hex always shows the file's bytes, and H back returns to the view left (rendered stays
  rendered).
- Status line in the rendered view: `Markdown UTF-8`, and the hint `M: md/text   H: text/hex`
  whenever the file has Markdown.
- No `RefCell` borrow (`Shown`) held across a call that can re-enter (`TrackPopupMenu`,
  `SetWindowPos`, clipboard). Every `unsafe` block has a `SAFETY` comment; `clippy -D warnings`
  passes (`scripts\check.ps1`).
- UI text, comments and docs in English, in the existing comment style.

## Review Focus
- A resize while something is selected in the rendered view: the layout re-wraps, the
  selection is cleared, the top line stays at the same source place, no panic (Task 2 test
  `relayout_rewraps_and_keeps_place`).
- M while a selection made in the rendered view exists, then Ctrl+C: nothing stale is copied
  (selection cleared on M) (Task 2 test `m_switches_to_raw_and_back_keeping_place`).
- A Markdown file in UTF-16 or ANSI: renders, and M maps the place roughly (proportional)
  without slicing outside the file (Task 2 test `markdown_in_utf16`).
- A table wider than the window or a long code line: not wrapped, reachable with Right /
  horizontal scrolling, other rows unaffected (Task 1 test `code_and_tables_are_not_wrapped`).
- A word longer than the width (a URL in a paragraph): cut hard at the width, no endless
  loop (Task 1 test `wrapping`).

---

### Task 1: Markdown layout

**Files:**
- Modify: `crates/sc-app/Cargo.toml` (add `pulldown-cmark = { version = "0.13", default-features = false }`)
- Create: `crates/sc-app/src/viewer/markdown.rs` (with its `#[cfg(test)] mod tests`)
- Modify: `crates/sc-app/src/viewer.rs` (`mod markdown;`)

**Interfaces:**
- Produces:
  - `pub(super) fn render(src: &str, width: usize) -> Rendered` — `width` in columns (chars),
    at least 20 is used.
  - `pub(super) struct Rendered { pub text: Vec<u8>, runs: Vec<Run>, lines: Vec<(usize, usize)>, pub width: usize }`
    — `text` is UTF-8, every line ends in `\n`; `lines` is (rendered line start, source byte
    offset of the block / line it came from), sorted, one per rendered line.
  - `impl Rendered { pub fn style_at(&self, off: usize) -> Style; pub fn source_of(&self, off: usize) -> usize; pub fn at_source(&self, src: usize) -> usize }`
    — `source_of`: the source offset of the rendered line holding byte `off`; `at_source`:
    start of the last rendered line whose source offset ≤ `src` (0 if none).
  - `#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)] pub(super) struct Style { pub ink: Ink, pub bold: bool, pub italic: bool, pub underline: bool, pub strike: bool, pub band: Band }`
  - `#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)] pub(super) enum Ink { #[default] Text, Heading, Link, Code, Dim }`
  - `#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)] pub(super) enum Band { #[default] None, Inline, Block }`

Layout rules (what the tests pin): parser options tables, strikethrough, tasklists. One empty
line between blocks at the same level, none inside a tight list, none at the end. Headings:
bold `Ink::Heading`; H1 followed by a line of `═`, H2 by `─`, as long as the heading text.
Paragraphs wrap greedily at spaces to `width` minus the prefix; soft break = space, hard break
= new line. Prefixes: list item `• ` (every level) or `N. ` on its first line, spaces of the
same width on the next ones, nested items two more columns in; task items `☐ ` / `☑ ` instead
of the bullet; block quote `│ ` (dim) on every line. Code blocks: lines as in the source, not
wrapped, `Ink::Code` + `Band::Block`. Inline code `Ink::Code` + `Band::Inline` (backticks
dropped). Link text `Ink::Link` + underline (URL dropped). Image `[image: alt]` dim. Rule: `─`
× width, dim. HTML: as is, dim. Table: box drawing as in the test, one space of padding, the
header bold, cells aligned as the delimiter row says, not wrapped.

- [ ] **Step 1: Write the failing tests** in `markdown.rs`, with a helper
  `fn lines(r: &Rendered) -> Vec<String>` (the text split on `\n`, without the last empty
  piece):

```rust
#[test]
fn blocks() {
    let src = "# Title\n\nSome **bold** and *it* text.\n\n- one\n- two\n  - inner\n\n1. first\n2. second\n\n- [ ] todo\n- [x] done\n\n> quoted\n\n```rust\nfn x() {}\n```\n\n---\n";
    assert_eq!(lines(&render(src, 30)), [
        "Title", "═════", "",
        "Some bold and it text.", "",
        "• one", "• two", "  • inner", "",
        "1. first", "2. second", "",
        "☐ todo", "☑ done", "",
        "│ quoted", "",
        "fn x() {}", "",
        "──────────────────────────────",
    ]);
}

#[test]
fn wrapping() {
    assert_eq!(lines(&render("aaa bbb ccc ddd eee fff ggg hhh iii jjj kkk", 20)),
        ["aaa bbb ccc ddd eee", "fff ggg hhh iii jjj", "kkk"]);
    assert_eq!(lines(&render("- aaa bbb ccc ddd eee fff ggg hhh", 20)),
        ["• aaa bbb ccc ddd", "  eee fff ggg hhh"]);
    assert_eq!(lines(&render("> aaa bbb ccc ddd eee fff ggg hhh", 20)),
        ["│ aaa bbb ccc ddd", "│ eee fff ggg hhh"]);
    let long = "x".repeat(45);
    assert_eq!(lines(&render(&long, 20)), ["x".repeat(20), "x".repeat(20), "x".repeat(5)]);
}

#[test]
fn tables() {
    let src = "| Name | Key |\n|:-----|----:|\n| Copy | F5 |\n| View | F3 |\n";
    assert_eq!(lines(&render(src, 40)), [
        "┌──────┬─────┐", "│ Name │ Key │", "├──────┼─────┤",
        "│ Copy │  F5 │", "│ View │  F3 │", "└──────┴─────┘",
    ]);
}

#[test]
fn code_and_tables_are_not_wrapped() {
    let code = format!("```\n{}\n```\n", "y".repeat(50));
    assert_eq!(lines(&render(&code, 20)), ["y".repeat(50)]);
    let wide = format!("| {} |\n|---|\n| z |\n", "w".repeat(30));
    assert!(lines(&render(&wide, 20)).iter().all(|l| l.chars().count() == 34));
}

#[test]
fn styles() {
    let r = render("# H\n\nSome **bold** `code` [link](http://x) ~~gone~~\n\n```\nblock\n```\n", 80);
    let at = |s: &str| std::str::from_utf8(&r.text).unwrap().find(s).unwrap();
    assert_eq!(r.style_at(at("H")), Style { ink: Ink::Heading, bold: true, ..Style::default() });
    assert_eq!(r.style_at(at("Some")), Style::default());
    assert!(r.style_at(at("bold")).bold);
    assert_eq!(r.style_at(at("code")), Style { ink: Ink::Code, band: Band::Inline, ..Style::default() });
    assert_eq!(r.style_at(at("link")), Style { ink: Ink::Link, underline: true, ..Style::default() });
    assert!(r.style_at(at("gone")).strike);
    assert_eq!(r.style_at(at("block")).band, Band::Block);
    assert!(!std::str::from_utf8(&r.text).unwrap().contains("http"));
}

#[test]
fn source_offsets() {
    let src = "# A\n\npara one\n\npara two\n";
    let r = render(src, 80);
    let text = std::str::from_utf8(&r.text).unwrap();
    let two = text.find("para two").unwrap();
    assert_eq!(r.source_of(two), src.find("para two").unwrap());
    assert_eq!(r.at_source(src.find("para two").unwrap()), two);
    assert_eq!(r.at_source(0), 0);
    assert_eq!(r.at_source(src.len()), two);
}
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p sc-app markdown`
Expected: compile errors (`render` not defined).

- [ ] **Step 3: Implement `render` and `Rendered`** walking `Parser::new_ext(src, opts).into_offset_iter()`
  with a stack of containers (quote / list item, each with its first-line and later-line
  prefix) and a buffer of styled inline pieces per paragraph / heading / table cell, flushed
  with wrapping at the block's end. Runs are kept only for non-default styles, merged when
  adjacent and equal; `style_at` and `source_of` / `at_source` are binary searches.

- [ ] **Step 4: Run the tests to see them pass**

Run: `cargo test -p sc-app markdown`
Expected: 6 passed.

- [ ] **Step 5: Commit**

```bash
git add crates/sc-app/Cargo.toml Cargo.lock crates/sc-app/src/viewer/markdown.rs crates/sc-app/src/viewer.rs
git commit -m "feat(viewer): lay Markdown out as styled monospace text"
```

### Task 2: The viewer shows the layout (M, hex and back, resize, copy)

**Files:**
- Modify: `crates/sc-app/src/viewer.rs`, `crates/sc-app/src/viewer/select.rs`

**Interfaces:**
- Consumes: Task 1's `render`, `Rendered::{text, width, source_of, at_source}`.
- Produces:
  - `pub(super) struct Shown<'a>` with `pub fn bytes(&self) -> &[u8]`, `pub fn rows(&self) -> Rows<'_>`,
    `pub encoding: Encoding`, `pub start: usize`; inside, either `&'a [u8]` of the file or a
    `Ref<'a, Rendered>`.
  - `impl Viewer { pub(super) fn shown(&self) -> Shown<'_>; fn md_shown(&self) -> bool; fn toggle_markdown(&self) -> bool; fn relayout(&self, cols: usize) }`
    — `md_shown`: the file has Markdown, `md_on` and mode is Text. `toggle_markdown`: false
    (and nothing changes) without Markdown; else flips `md_on`, maps `top` through the source
    offset, sets `left` to 0, clears the selection. `relayout`: without Markdown or with the
    same width, nothing; else renders again at `cols`, keeps the top at the same source
    offset, clears the selection.
  - `pub(super) struct Markdown { src: String, layout: RefCell<Rendered> }` with
    `fn file_off(&self, src_off: usize, v: &Viewer) -> usize` and `fn src_off(&self, file_off: usize, v: &Viewer) -> usize`
    — UTF-8: shift by `text_start`; UTF-16 / ANSI: proportional over the lengths, clamped.
  - `fn markdown_for(path: &WPath, file_size: u64, part: Part, binary: bool) -> bool` —
    the Global Constraints rule.
  - New `Viewer` fields: `md: Option<Markdown>`, `md_on: Cell<bool>`.

The refactor first: every read of `self.data.bytes()`, `self.rows()`, `self.encoding` and
`self.text_start` in text-mode and selection code goes through one `let s = self.shown();`
(two `let`s: the guard must outlive the `Rows`). Existing tests must pass unchanged before the
Markdown behaviour is added. `open` renders at 80 columns; `WM_SIZE` calls
`relayout((client_width - ORIGIN.x) / char_w)` (at least 20) before `update_scrollbar`.
`on_plain_key`: `M` → `toggle_markdown`, then `scroll_to` the new top.

- [ ] **Step 1: Refactor to `Shown`**, no behaviour change. Run `cargo test -p sc-app viewer`;
  expected: all existing viewer and select tests pass.

- [ ] **Step 2: Write the failing tests** in `viewer.rs` tests, with a helper
  `fn md_viewer(src: &str, cols: usize) -> Viewer` (the `viewer()` helper with
  `md: Some(Markdown::new(...))`, `md_on: true`, laid out at `cols`, top 0):

```rust
#[test]
fn markdown_view_shows_the_rendered_text() {
    let v = md_viewer("# T\n\nx **y**\n", 40);
    assert_eq!(texts(&v), ["T", "═", "", "x y"]);
}

#[test]
fn m_switches_to_raw_and_back_keeping_place() {
    let src: String = (0..10).map(|i| format!("p{i}\n\n")).collect();
    let v = md_viewer(&src, 40);
    let shown = |v: &Viewer| String::from_utf8(v.shown().bytes().to_vec()).unwrap();
    v.top.set(shown(&v).find("p5").unwrap());
    v.sel.set(Some(Selection { anchor: 0, caret: 3 }));
    assert!(v.toggle_markdown());
    assert_eq!(v.top.get(), src.find("p5").unwrap());
    assert_eq!(v.sel.get(), None);
    assert!(v.toggle_markdown());
    assert_eq!(v.top.get(), shown(&v).find("p5").unwrap());
}

#[test]
fn hex_and_back_returns_to_markdown() {
    let v = md_viewer("# T\n", 40);
    v.mode.set(Mode::Hex);
    assert_eq!(v.shown().bytes(), b"# T\n");
    v.mode.set(Mode::Text);
    assert!(v.md_shown());
}

#[test]
fn copying_in_markdown_copies_what_is_shown() {
    let v = md_viewer("# T\n\nx **y**\n", 40);
    v.select_all();
    assert_eq!(v.copy_text().unwrap(), "T\r\n═\r\n\r\nx y\r\n");
}

#[test]
fn relayout_rewraps_and_keeps_place() {
    let src = format!("{}\n\nlast\n", "word ".repeat(40));
    let v = md_viewer(&src, 80);
    let rows_wide = texts(&v).len();
    let last = |v: &Viewer| String::from_utf8(v.shown().bytes().to_vec()).unwrap().find("last").unwrap();
    v.top.set(last(&v));
    v.sel.set(Some(Selection { anchor: 0, caret: 4 }));
    v.relayout(20);
    assert!(texts(&v).len() > rows_wide);
    assert_eq!(v.top.get(), last(&v));
    assert_eq!(v.sel.get(), None);
}

#[test]
fn markdown_in_utf16() {
    let mut b = vec![0xFF, 0xFE];
    b.extend("# T\n\npara\n".encode_utf16().flat_map(u16::to_le_bytes));
    let v = md_viewer_bytes(&b, 40); // same helper, from file bytes
    assert_eq!(texts(&v), ["T", "═", "", "para"]);
    assert!(v.toggle_markdown());
    assert!(v.top.get() <= b.len());
}

#[test]
fn only_markdown_files_get_markdown() {
    let p = |s: &str| WPath::parse(s).unwrap();
    assert!(markdown_for(&p(r"C:\a\README.md"), 10, Part::Whole, false));
    assert!(markdown_for(&p(r"C:\a\x.MarkDown"), 10, Part::Whole, false));
    assert!(!markdown_for(&p(r"C:\a\x.txt"), 10, Part::Whole, false));
    assert!(!markdown_for(&p(r"C:\a\x.md"), (8 << 20) + 1, Part::Whole, false));
    assert!(!markdown_for(&p(r"C:\a\x.md"), 10, Part::Snapshot, false));
    assert!(!markdown_for(&p(r"C:\a\x.md"), 10, Part::Whole, true));
    let v = viewer(b"plain");
    assert!(!v.toggle_markdown());
}
```

(`md_viewer` is `md_viewer_bytes(src.as_bytes(), cols)`.)

- [ ] **Step 3: Run them to see them fail**

Run: `cargo test -p sc-app viewer`
Expected: compile errors (`toggle_markdown`, `relayout`, `markdown_for` not defined).

- [ ] **Step 4: Implement** the fields, `Markdown`, `markdown_for`, `md_shown`,
  `toggle_markdown`, `relayout`, `shown()` choosing the layout when `md_shown()`, the M key,
  the `WM_SIZE` call, and in `open` the decision and first layout (mode Text, top 0 when
  rendered).

- [ ] **Step 5: Run all tests**

Run: `cargo test -p sc-app`
Expected: all pass.

- [ ] **Step 6: Commit**

```bash
git add crates/sc-app/src/viewer.rs crates/sc-app/src/viewer/select.rs
git commit -m "feat(viewer): show .md files rendered; M switches to the raw text"
```

### Task 3: Painting the styles

**Files:**
- Modify: `crates/sc-app/src/viewer.rs`

**Interfaces:**
- Consumes: `Rendered::style_at`, `Style`, `Ink`, `Band`; `RowCells` (`offs` per column).
- Produces:
  - `fn style_spans(cells: &RowCells, layout: &Rendered, l: usize, n: usize) -> Vec<(usize, usize, Style)>`
    — the visible columns `l .. l + n` of a row grouped into runs of one style, as
    (first column, one past the last, style), columns relative to `l`.
  - `ViewerColors` gains `heading`, `link`, `code_bg` (theme: `cmp_only`, `cmp_only`,
    `status_bg`); `Viewer` gains `styled: [Cell<HFONT>; 3]` (bold, italic, bold italic,
    Consolas, made and deleted with `font`).

Painting a rendered row: `Band::Block` fills the whole row width with `code_bg` first; each
span fills its `Band::Inline` cells with `code_bg`, then is drawn with `ExtTextOutW` at the
measured edge of its first column (`text_edges`, as now) in the font for bold / italic and the
colour for its ink (`Text` / `Code` → `text`, `Heading` → `heading`, `Link` → `link`, `Dim` →
`dim`); underline and strike are 1-pixel lines (scaled for DPI) under / through the span.
Selection highlighting stays as it is (it repaints the selected part plain in the selection
colours). Status line per Global Constraints.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn rows_are_split_into_style_spans() {
    let v = md_viewer("a **bb** c\n", 40);
    let s = v.shown();
    let cells = v.row_cells(0);
    let layout = v.md.as_ref().unwrap().layout.borrow();
    let bold = Style { bold: true, ..Style::default() };
    assert_eq!(style_spans(&cells, &layout, 0, 6),
        [(0, 2, Style::default()), (2, 4, bold), (4, 6, Style::default())]);
    assert_eq!(style_spans(&cells, &layout, 3, 3), [(0, 1, bold), (1, 3, Style::default())]);
    drop(s);
}
```

- [ ] **Step 2: Run it to see it fail**

Run: `cargo test -p sc-app style_spans`
Expected: compile error (`style_spans` not defined).

- [ ] **Step 3: Implement** `style_spans`, the colours and fonts, the rendered-row painting and
  the status line.

- [ ] **Step 4: Run all checks**

Run: `powershell -File scripts\check.ps1`
Expected: `clippy exit: 0`, `test exit: 0`.

- [ ] **Step 5: Commit**

```bash
git add crates/sc-app/src/viewer.rs
git commit -m "feat(viewer): draw Markdown headings, emphasis, code, links and quotes"
```

### Task 4: Smoke test and README

**Files:**
- Create: `scripts/smoke_viewer_markdown.ps1`
- Modify: `scripts/smoke_all.ps1` (add `smoke_viewer_markdown` to the default list),
  `README.md` (Viewer feature paragraph and "In the viewer" key table: `M` — Markdown
  rendered / raw text)

The script follows `scripts/smoke_viewer_select.ps1` (same INI setup, `KeyWith`, `Copied`,
`Shot`, clipboard put back, `-Shots`), in `%TEMP%\sc-smoke-vmd`, with `a.md` =
`"# Title`n`nSome **bold** text.`n`n- one`n- two`n`n| A | B |`n|---|---|`n| 1 | 2 |`n"`.
Checks, in order:
1. F3 opens a viewer; Ctrl+A, Ctrl+C gives
   `"Title`r`n═════`r`n`r`nSome bold text.`r`n`r`n• one`r`n• two`r`n`r`n┌───┬───┐`r`n│ A │ B │`r`n├───┼───┤`r`n│ 1 │ 2 │`r`n└───┴───┘`r`n"`.
2. A drag over row 3 columns 5 to 9 copies `bold`.
3. M, Ctrl+A, Ctrl+C gives the raw file text (with `\r\n`).
4. H, H (hex and back), Ctrl+A, Ctrl+C still gives the raw text; M again gives the rendered.
5. Narrow the window (`SetWindowPos` to 300 px wide), wait, Ctrl+A, Ctrl+C: every copied line
   but the table's is at most `(client width - 4) / 7·dpi` characters and the text still
   starts `Title`.
6. Still running.

- [ ] **Step 1: Build the smoke binary**

Run: `cargo build --release --target-dir target\m4`
Expected: `Finished`.

- [ ] **Step 2: Write the script and run it**

Run: `powershell -NoProfile -ExecutionPolicy Bypass -File scripts\smoke_viewer_markdown.ps1 -Shots $env:TEMP\vmd-shots`
Expected: every line `ok`, last line `all ok`; the pictures show the styles.

- [ ] **Step 3: Run the other viewer smokes**

Run: `scripts\smoke_viewer_select.ps1` and `scripts\smoke_viewer_place.ps1`
Expected: `all ok` from each.

- [ ] **Step 4: Update README and smoke_all, commit**

```bash
git add scripts/smoke_viewer_markdown.ps1 scripts/smoke_all.ps1 README.md docs/superpowers/plans/2026-12-13-markdown-viewer.md
git commit -m "test: smoke test for Markdown in the viewer; README"
```
