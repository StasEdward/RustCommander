# Hotkeys page — design

## Intent

The keys of the panels are fixed in code. People who come from Total Commander bring their
own combinations, and want keys for commands that have none (Target = Source, Dark <-> Normal).
The configuration window gets a **Hotkeys** page on which any command of the app can be given
other keys. This is the last open part of that window (PLAN.md, M5 and section 1.3).

The user chose this scope: keys run commands of the app, not programs or folders.

## Goals

- A section **Hotkeys** in the configuration window, between Operation's Edit/View and Updates:

  ```
  Find: [copy____________]
  +--------------------------------------+
  | Copy                              F5 |
  | Copy to Clipboard             Ctrl+C |
  | Pack                          Alt+F5 |
  | Target = Source                      |
  +--------------------------------------+
  Key: [Ctrl+Shift+C ]  [Assign] [Remove]
  Used by: Pack
                          [Default keys]
  ```

- **Find** narrows the list to commands whose name or keys contain the text, in any case.
- **Assign**: choose a command, press the combination in the Key field, press Assign. A command
  can have several keys; the new one goes after those it has.
- **Conflicts**: when the key belongs to another command, the line under the field names it.
  Assign takes the key away from that command.
- **Remove** takes the key in the field away from the chosen command. Choosing a command puts
  its first key in the field.
- **Default keys** puts all commands back to their default keys.
- OK and Apply take effect at once. Cancel drops what was not applied. The menus and the bottom
  button row show each command's first key, and no key for a command without one.
- `RustCommander.ini` holds only what differs from the defaults. A line replaces all keys of
  its command; an empty one leaves it without keys:

  ```ini
  [Hotkeys]
  cm_PackFiles=Alt+F5 | F9
  cm_Copy=
  ```

- Commands are named as for the button bar (`cm_...`). The 16 panel actions that have no name
  yet get one, and those names work on the button bar too.

| Action | Name | Default keys |
|---|---|---|
| New File | `cm_EditNewFile` | Shift+F4 |
| Rename | `cm_RenameOnly` | Shift+F6 |
| Delete Permanently | `cm_DeletePermanently` | Shift+Del, Shift+F8 |
| Parent Folder | `cm_GoToParent` | Ctrl+PgUp |
| Root Folder | `cm_GoToRoot` | Ctrl+\ |
| Open as Archive | `cm_OpenAsArchive` | Ctrl+PgDn |
| Left Drive Menu | `cm_LeftOpenDrives` | Alt+F1 |
| Right Drive Menu | `cm_RightOpenDrives` | Alt+F2 |
| Next Tab | `cm_SwitchToNextTab` | Ctrl+Tab |
| Previous Tab | `cm_SwitchToPreviousTab` | Ctrl+Shift+Tab |
| Quick Filter | `cm_QuickFilter` | Ctrl+S |
| Calculate All Folder Sizes | `cm_CountDirContent` | Alt+Shift+Enter |
| Context Menu | `cm_ContextMenu` | Shift+F10, Menu |
| Name to Command Line | `cm_AddFilenameToCmdline` | Ctrl+Enter |
| Path to Command Line | `cm_AddPathAndFilenameToCmdline` | Ctrl+Shift+Enter |
| Command Line History | `cm_ShowCmdLineHistory` | Ctrl+Down |

## Rules

- **Exact match.** Today some keys also work with an extra modifier (Ctrl+Shift+T is Ctrl+T).
  They no longer do, so those combinations are free. Every combination in the README keeps
  its default meaning.
- **Fixed keys**, which cannot be assigned. The page says why under the field:

  | Keys | Reason shown |
  |---|---|
  | Characters, alone or with Shift; digits, `.` and `/` of the number pad | Types into the command line |
  | Arrows, Home, End, PgUp, PgDn, Enter, Space, Backspace, Esc, Tab, alone or with Shift; Insert alone | Used by the file list |
  | Alt+character, with or without Shift | Opens the menus |
  | Ctrl+Alt+character, with or without Shift | Quick search by name |
  | Alt+F4, Alt+Tab, Alt+Esc, Alt+Space, Ctrl+Esc, Alt+digit of the number pad, all with or without other modifiers | Used by Windows |

  Arrows, Enter and the like *with Ctrl or Alt* can be assigned: Alt+Left and Alt+Enter are
  default keys of commands.
- **A default key that was taken off does nothing.** It does not fall through to what the
  Windows list control would do with it.
- **In the command line** function keys without Ctrl run their commands, whatever they are
  now; F10 stays the edit field's. Other keys edit the text.
- **From the file**: unknown commands do nothing and stay in the file. A key that cannot be
  read or assigned is skipped; a line on which none can be read counts as absent. If two lines
  name one key, the first has it. A key in the file beats another command's default.
- Quit always has Alt+F4, which Windows owns. It is shown when Quit has no other key; the
  bottom row always shows Alt+F4 for Exit.

## Non-goals

- Keys for programs, folders or commands with parameters. The file format leaves room: a
  later step can add other names on the left.
- Keys in consoles, the viewer, file compare, dialogs and text fields.
- Key sequences, the Win key, mouse buttons, import of Total Commander's shortcuts.
- Changing the texts elsewhere that name a default key ("F4 editor:", messages).

## Anti-goals

- A settings file without `[Hotkeys]` behaving otherwise than today, but for the exact match.
- A bad line in the file stopping the start, or leaving no way to the configuration window:
  the menu always has it.
- The list of commands kept in two places that can drift apart.

## Constraints

- Key logic is in `sc-core`, tested without a window; `sc-core` has no window types.
- The page is a `Page` entry; the frame gets no code that names a hotkey.
- No new crate.

## Approaches

1. **One table of commands with default keys, and the user's differences laid over it**
   (picked). Panels, menus, bottom row and page all read the resulting key map. As with fonts
   and colors, the file stays small and new default keys reach every user.
2. **The whole key map in the file.** Simpler to resolve, but a new default key would never
   reach someone who has saved once.
3. **A Windows accelerator table.** Windows would match the keys, but it takes them before
   the focused control does, so consoles, the command line and the filter would each need
   exceptions.

## Left to the builder

Layout in dialog units, control ids, and how the code is split within these constraints.
