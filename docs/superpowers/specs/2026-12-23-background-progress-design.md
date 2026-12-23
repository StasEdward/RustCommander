# Background mode of the progress window

Date: 2026-12-23. Status: built as written; the user asked for it in these terms.

## Intent

A long copy or move should not be in the way. As in Total Commander, its progress window can be
made small and put aside while the user goes on working in the panels, and made full again.

## What the user sees

- The progress window has a **Background** button, left of Pause and Cancel.
- Background makes the window small: the bar of the whole job, one line (`42% · 312 MB/s`) and
  the buttons **Foreground**, **Pause** (Resume while paused) and **Cancel**. The title is short:
  `Copying 42%`.
- Foreground brings the full window back where it was, with the present state.
- The job is not touched by either: only the window changes.

It is one window for every job of the copy engine (copy, move, packing, unpacking, archives,
SFTP), so all of them have it.

## Rules

1. **Place.** The small window goes to the bottom right corner of the main window; several stack
   upwards, then to the left. It can be dragged; it goes back to where it was dragged to when the
   same job is sent to the background again. A place that is on no monitor any more is not used.
2. **Focus.** The small window never keeps the focus. A click on its buttons, its background or
   its title works, then the window that was active before gets the activation back (the main
   window when that one is gone, disabled or belongs to another program). Foreground keeps the
   focus in the window: the user asked for it.
3. **Questions.** Conflicts and errors of a job in the background open their usual dialog over the
   small window, without taking the focus: a key meant for the panel must not answer
   "Overwrite?". Its title flashes, and the taskbar button when another program is in front. The
   first click into it puts the focus on its default button. A minimized small window is restored
   for a question. In the full window questions take the focus, as before.
4. **End.** Without problems the window closes, as before. With a summary to show (failed files,
   links not copied) it becomes full by itself, without taking the focus, so the list is readable.
5. **Cancel, Esc, close box** mean the same as in the full window: "Cancel this operation?".
6. **Queue.** A waiting job can be put in the background too: `Waiting in queue`.
7. **DPI and themes.** Both layouts are in dialog units and laid out anew on every switch;
   Windows scales the dialog when it changes monitor. Colors are those of the full window.

## Approaches

- **One window, two layouts (chosen).** State, timer, events and questions stay as they are, so a
  switch cannot lose or stop anything.
- A second small window per job: two windows to keep in step, and to hand questions between.
- One list window for all background jobs: more than was asked for; Pause and Cancel per job
  would need a row of buttons each.

## Non-goals

Starting in the background by default, remembering the mode, a speed limit, one common list.
