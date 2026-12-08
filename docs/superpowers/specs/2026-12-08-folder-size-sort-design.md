# Sorting by computed folder size (design, approved 2026-12-08)

## Intent
After Alt+Shift+Enter shows the size of every folder, sorting by Size should order the
folders by that size, as in Total Commander. Today the comparator sorts folders by name
under Size (`sort.rs`), and the computed sizes live only in the window's panel state.

## Behaviour (approved)
- Sort key Size: folders with a computed size are ordered by it and follow the direction;
  folders always stay above files.
- Folders without a computed size come after those that have one, by name ascending, in
  both directions.
- The list re-sorts once, when an Alt+Shift+Enter calculation (all folders) finishes; the
  cursor stays on the same item. Space on one folder (and sizes of marked folders) does
  not re-sort: the cursor row must not jump while the user marks.
- Other re-sorts (column click, listing batches, watcher refresh) use the sizes known.

## Approaches
- Computed sizes owned by `PanelModel` (chosen): one source for the Size column, the sort
  and refreshes; the window inserts sizes as they arrive and asks for a re-sort at the end.
- Sizes kept in the window and handed to the sort on each call: every re-sort path in the
  model (append, set_sort) would need them passed in; easy to miss one.
- Writing the size into `Entry.size` of folders: mixes listed and computed data (the
  footer totals and copy planning read `Entry.size`).

## Builder's calls
- `sort::compare_with(a, b, spec, dir_size)` with `compare` as the no-sizes case.
- Sizes are cleared where the window cleared them (leaving the folder), not on a quiet
  refresh of the same folder.
