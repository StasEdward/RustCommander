# Multi-Rename Design

Approved and built 2026-12-22. Lines marked *(call)* were not discussed: they are the author's choices.

## Intent

Rename many files at once, as Total Commander's Multi-Rename Tool does: number photos, put the
date into names, drop a common prefix. The new names are seen before anything is renamed.

**Goals:** masks, find and replace, case, counter; a live preview; swaps and changes of case only;
Undo. **Non-goals for now:** SSH servers, regular expressions, saved templates, files from
subfolders. **Anti-goal:** a file overwritten or lost because two names met.

## Approaches

1. **A window of its own with a preview** - picked: the result is seen before it happens.
2. A mask in the F6 dialog - simpler, but nothing shows what will come out.
3. The names as a list in a text editor - more flexible, but without counter and dates.

## The window

Ctrl+M, *Files > Multi-Rename...*, command `cm_MultiRenameFiles`. It works on the marked items, or
the one under the cursor, in the order of the panel. Modal over the main window *(call)*.

```
Name: [N]_[C]            Extension: [E]
Find: IMG_               Replace with: Holiday_
Case: [Unchanged v]      Counter: start 1  step 1  digits 3
------------------------------------------------------------
Old name          New name                   Status
IMG_0412.JPG      Holiday_0412_001.JPG
IMG_0413.JPG      Holiday_0413_002.JPG
------------------------------------------------------------
2 will be renamed              [Rename] [Undo] [Close]
```

It starts with `[N]`, `[E]`, nothing to find, Unchanged, counter 1 / 1 / 1 *(call)*.

### Masks

| Mask | Gives |
|---|---|
| `[N]`, `[E]` | the old name without its extension, the extension without its dot |
| `[N3]`, `[N2-5]`, `[N2-]` | characters 3, 2 to 5, 2 to the end (from 1; the same for `E`); past the end: nothing |
| `[C]` | the counter |
| `[YMD]`, `[hms]` | local modification time as `20261222`, `171623` |
| `[Y]` `[M]` `[D]` `[h]` `[m]` `[s]` | its parts, four digits for the year, else two *(call)* |

Anything else in brackets is an error shown in the status line, and Rename is off. An item without a
time gives nothing for the date masks. Characters are whole code points; a name that is not valid
UTF-16 keeps its units.

### Order of the rules *(call)*

1. The masks make name and extension, joined by a dot if the extension is not empty. A folder has no
   extension: only the Name mask counts for it.
2. Find and replace: every occurrence in the whole name, extension included, ignoring case, taken
   literally.
3. Case of the whole name: Unchanged, UPPER CASE, lower case, First letter (the rest lower).

The counter goes up for every item in the list, also for one whose name stays. Start and step may
be negative; Digits (1 to 9) pads with zeros.

### Status

- Empty for an item that will be renamed; `unchanged` for one that keeps its name.
- The text of `filename::NameProblem` for a name Windows does not take.
- `same new name twice` for each of the items that would get one name.
- `the name is taken` where another item of the folder, shown or hidden, has it and keeps it.

Names are compared ignoring case, as the disk does. The last three are drawn in the error color and keep Rename off,
as does a list in which nothing changes.

## Renaming on disk

- `MoveFileExW` without replacing: a file that appeared meanwhile is never overwritten, and the item
  is listed as failed.
- An item whose new name is the old name of another one waits for that one. A ring (`a` to `b`, `b`
  to `a`) goes through a temporary name `<name>.rc-ren-<pid>-<n>` in the same folder. If the ring
  cannot be closed, the item gets its old name back; if that fails too, the message names the
  temporary name.
- It runs on a thread. The window shows progress, and its Close button becomes Cancel: it stops
  after the current item.
- A failure does not stop the others. Afterwards the Status column says `renamed` or the reason,
  failures first, and the fields are off. When nothing at all was renamed the fields stay on, so that
  Rename can be tried again.
- **Undo** renames what was done back, in the same way, and brings the fields back. It is there
  until the window is closed.
- Unlike Shift+F6 there is no question for administrator rights: such an item fails with "Access is
  denied" *(call)*.
- Afterwards the panels are read again. The marks and the cursor follow the new names *(call)*.

## In archives

In zip, 7z and tar the same window, preview and checks; Rename closes it and starts one archive
edit with all the renames, so the archive is rewritten once, with the usual progress window. There
is no Undo there. RAR is refused as for Shift+F6.

Search results and servers are refused with a message.

## Left to the builder

Layout and sizes of the window, module boundaries, how the preview is kept fast: with 10,000 items
typing must not lag visibly (under 50 ms per keystroke in a release build).
