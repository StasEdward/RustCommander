# Markdown in the F3 viewer — design

## Intent

Read READMEs and notes comfortably straight from the panel: F3 on a `.md` file shows it
rendered inside the existing viewer, with a key back to the raw text. No browser, no
editor.

## Goals

- `.md` / `.markdown` files up to 8 MB open rendered; larger ones open as plain text.
- **M** switches rendered ⇄ raw text. **H** / **Tab** switch to hex and back (back to the
  view they left), keeping roughly the same place, as today.
- Rendered elements: headings (bold, colour; H1 underlined with `═`, H2 with `─`),
  paragraphs wrapped to the window width (re-wrapped on resize), bold, italic,
  strikethrough, inline `code` and fenced/indented code blocks on a background band (code
  blocks are not wrapped and scroll sideways), bullet / numbered / task lists (`•`, `1.`,
  `☐` / `☑`) with nesting, block quotes with a `│` bar, links in colour and underlined
  (URL not shown), images as `[image: alt]`, tables drawn with box characters and column
  alignment, rules `───`.
- Selection (drag, double click, Shift+arrows, Ctrl+A) and Ctrl+C work in the rendered
  view and copy the text as shown.
- Status line: `Markdown UTF-8 … M: md/text  H: hex`.

## Non-goals

- Proportional fonts or headings of different sizes (the user picked monospace with styles).
- Clicking links, HTML rendering (raw HTML is shown dim, as text), images.
- Editing.

## Anti-goals

- Anything that slows the viewer for non-Markdown files or large files, or changes the
  raw text / hex views, selection in them, or the remembered window place.

## Constraints

- The viewer draws one monospace font (Consolas) on a grid of rows found from byte offsets
  (`Rows`); a selection is a byte range of the buffer being shown.
- GDI only, no new UI toolkit.

## Approaches

1. **pulldown-cmark → rendered text buffer, reusing text mode** (picked). The Markdown is
   laid out into a UTF-8 buffer of the rendered lines (box characters, bullets, wrapped
   paragraphs) plus a table of style runs by byte range. Text mode's machinery — `Rows`,
   `row_cells`, selection, word selection, Shift+keys, copy, scrolling — runs on that
   buffer unchanged; painting adds the styles. Least new code, CommonMark-correct parsing.
2. Hand-written Markdown subset parser, same reuse. No new dependency, but nested lists and
   emphasis rules go wrong and it is more code to keep.
3. A separate rendered-lines model with its own drawing and selection. Duplicates code that
   already works and doubles what can break.

## Decided

- Monospace with styles; the approach above; the key and element list under Goals.
- Size limit 8 MB for opening rendered.

## Left to the builder

- Colours from the theme palette (e.g. headings and links `cmp_only`, code band a shade
  near `status_bg`, quotes/HTML `text_dim`).
- How the place maps between rendered and raw (rendered lines keep their source byte
  offset).
- Selection is cleared when a resize re-wraps the text.
