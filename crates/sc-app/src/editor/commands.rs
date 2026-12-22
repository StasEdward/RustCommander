//! The commands of the editor that have a key or a place in the menu of the right button:
//! one table says what each is called, which key runs it, and whether it changes the text.

use super::*;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::ClientToScreen;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Command {
    Save,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    Delete,
    SelectAll,
    Find,
    FindNext,
    FindPrev,
    Replace,
    GoTo,
    Duplicate,
    DeleteLine,
    MoveUp,
    MoveDown,
    Comment,
    Upper,
    Lower,
    Trim,
    Wrap,
    Spaces,
    LineEnds,
    AllChars,
    Guides,
    ZoomReset,
    EolWindows,
    EolUnix,
    EolMac,
}

pub(super) struct Def {
    pub command: Command,
    pub label: &'static str,
    /// As the menu shows it; the control's own keys (Ctrl+Z...) are only said here.
    pub hint: &'static str,
    /// Its name in the settings (`ed_Save`) and its default keys (`Ctrl+S | Ctrl+Q`).
    pub name: &'static str,
    pub default: &'static str,
    /// Changes the text: not for the viewer.
    pub edits: bool,
}

const fn def(
    command: Command,
    name: &'static str,
    label: &'static str,
    hint: &'static str,
    default: &'static str,
    edits: bool,
) -> Def {
    Def {
        command,
        label,
        hint,
        name,
        default,
        edits,
    }
}

pub(super) static COMMANDS: &[Def] = &[
    def(Command::Save, "ed_Save", "Save", "Ctrl+S", "Ctrl+S", true),
    def(Command::Undo, "ed_Undo", "Undo", "Ctrl+Z", "", true),
    def(Command::Redo, "ed_Redo", "Redo", "Ctrl+Y", "", true),
    def(Command::Cut, "ed_Cut", "Cut", "Ctrl+X", "", true),
    def(Command::Copy, "ed_Copy", "Copy", "Ctrl+C", "", false),
    def(Command::Paste, "ed_Paste", "Paste", "Ctrl+V", "", true),
    def(Command::Delete, "ed_Delete", "Delete", "Del", "", true),
    def(
        Command::SelectAll,
        "ed_SelectAll",
        "Select All",
        "Ctrl+A",
        "",
        false,
    ),
    def(
        Command::Find,
        "ed_Find",
        "Find...",
        "Ctrl+F",
        "Ctrl+F",
        false,
    ),
    def(
        Command::FindNext,
        "ed_FindNext",
        "Find Next",
        "F3",
        "F3",
        false,
    ),
    def(
        Command::FindPrev,
        "ed_FindPrev",
        "Find Previous",
        "Shift+F3",
        "Shift+F3",
        false,
    ),
    def(
        Command::Replace,
        "ed_Replace",
        "Replace...",
        "Ctrl+H",
        "Ctrl+H",
        true,
    ),
    def(
        Command::GoTo,
        "ed_GoTo",
        "Go to Line...",
        "Ctrl+G",
        "Ctrl+G",
        false,
    ),
    def(
        Command::Duplicate,
        "ed_Duplicate",
        "Duplicate Line",
        "Ctrl+D",
        "Ctrl+D",
        true,
    ),
    def(
        Command::DeleteLine,
        "ed_DeleteLine",
        "Delete Line",
        "Ctrl+L",
        "Ctrl+L",
        true,
    ),
    def(
        Command::MoveUp,
        "ed_MoveUp",
        "Move Line Up",
        "Ctrl+Shift+Up",
        "Ctrl+Shift+Up",
        true,
    ),
    def(
        Command::MoveDown,
        "ed_MoveDown",
        "Move Line Down",
        "Ctrl+Shift+Down",
        "Ctrl+Shift+Down",
        true,
    ),
    def(
        Command::Comment,
        "ed_Comment",
        "Toggle Line Comment",
        "Ctrl+/",
        "Ctrl+/ | Ctrl+Q",
        true,
    ),
    def(
        Command::Upper,
        "ed_Upper",
        "UPPERCASE",
        "Ctrl+Shift+U",
        "Ctrl+Shift+U",
        true,
    ),
    def(
        Command::Lower,
        "ed_Lower",
        "lowercase",
        "Ctrl+U",
        "Ctrl+U",
        true,
    ),
    def(
        Command::Trim,
        "ed_Trim",
        "Trim Trailing Spaces",
        "",
        "",
        true,
    ),
    def(
        Command::Wrap,
        "ed_Wrap",
        "Word Wrap",
        "Alt+Z",
        "Alt+Z",
        false,
    ),
    def(
        Command::Spaces,
        "ed_Spaces",
        "Show Spaces and Tabs",
        "",
        "",
        false,
    ),
    def(
        Command::LineEnds,
        "ed_LineEnds",
        "Show Line Endings",
        "",
        "",
        false,
    ),
    def(
        Command::AllChars,
        "ed_AllChars",
        "Show All Characters",
        "Ctrl+Shift+W",
        "Ctrl+Shift+W",
        false,
    ),
    def(
        Command::Guides,
        "ed_Guides",
        "Indentation Guides",
        "",
        "",
        false,
    ),
    def(
        Command::ZoomReset,
        "ed_ZoomReset",
        "Reset Zoom",
        "Ctrl+0",
        "Ctrl+0",
        false,
    ),
    def(
        Command::EolWindows,
        "ed_EolWindows",
        "Windows (CR LF)",
        "",
        "",
        true,
    ),
    def(Command::EolUnix, "ed_EolUnix", "Unix (LF)", "", "", true),
    def(
        Command::EolMac,
        "ed_EolMac",
        "Classic Mac (CR)",
        "",
        "",
        true,
    ),
];

fn def_of(c: Command) -> &'static Def {
    COMMANDS
        .iter()
        .find(|d| d.command == c)
        .expect("every command is in the table")
}

/// The command a key is bound to, if any: by the keys of Options, Hotkeys.
pub(super) fn command_for(vk: u16, ctrl: bool, shift: bool, alt: bool) -> Option<Command> {
    // The keypad zero too.
    let vk = if vk == VK_NUMPAD0.0 {
        u16::from(b'0')
    } else {
        vk
    };
    let chord = sc_core::hotkeys::Chord {
        ctrl,
        alt,
        shift,
        vk,
    };
    match crate::commands::editor_find(chord) {
        sc_core::hotkeys::Found::Command(name) => COMMANDS
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(name))
            .map(|d| d.command),
        _ => None,
    }
}

/// What the menu shows beside the command: its first key as the user has it; for the
/// commands that the control does on its own keys (Ctrl+Z...), what they are.
fn hint_of(d: &Def) -> String {
    let keys = crate::commands::editor_keys_text(d.name);
    if keys.is_empty() && d.default.is_empty() {
        d.hint.to_string()
    } else {
        keys
    }
}

/// The names, default keys and labels of the commands, for the Hotkeys page.
pub(crate) fn key_defs() -> Vec<(&'static str, &'static str, &'static str)> {
    COMMANDS
        .iter()
        .map(|d| (d.name, d.default, d.label))
        .collect()
}

/// The line comment of a language, with what goes after it.
pub(super) fn comment_token(lexer: &str) -> Option<&'static str> {
    Some(match lexer {
        "cpp" | "rust" | "dart" | "zig" | "pascal" | "json" => "//",
        "python" | "bash" | "yaml" | "toml" | "props" | "conf" | "makefile" | "cmake" | "ruby"
        | "perl" | "r" | "powershell" | "nix" | "gdscript" | "julia" | "tcl" | "diff" => "#",
        "sql" | "lua" | "haskell" => "--",
        "batch" => "REM ",
        "vb" | "vbscript" => "'",
        "asm" | "registry" | "inno" | "nsis" => ";",
        "latex" => "%",
        _ => return None,
    })
}

impl Editor {
    fn bytes_of_line(&self, line: isize) -> Vec<u8> {
        let len = self.send(msg::SCI_LINELENGTH, line as usize, 0).max(0) as usize;
        let mut buf = vec![0u8; len + 1];
        self.send(msg::SCI_GETLINE, line as usize, buf.as_mut_ptr() as isize);
        buf.truncate(len);
        buf
    }

    /// The first and the last line of the selection (a selection that ends at the start of
    /// a line does not take that line).
    fn selected_lines(&self) -> (isize, isize) {
        let (s, e) = (
            self.send(msg::SCI_GETSELECTIONSTART, 0, 0),
            self.send(msg::SCI_GETSELECTIONEND, 0, 0),
        );
        let first = self.send(msg::SCI_LINEFROMPOSITION, s as usize, 0);
        let mut last = self.send(msg::SCI_LINEFROMPOSITION, e as usize, 0);
        if e > s && last > first && self.send(msg::SCI_POSITIONFROMLINE, last as usize, 0) == e {
            last -= 1;
        }
        (first, last)
    }

    pub(super) fn run(&self, c: Command) {
        use msg::*;
        if def_of(c).edits && self.read_only {
            return;
        }
        let s = |m: u32| {
            self.send(m, 0, 0);
        };
        match c {
            Command::Save => {
                self.save();
            }
            Command::Undo => s(SCI_UNDO),
            Command::Redo => s(SCI_REDO),
            Command::Cut => s(SCI_CUT),
            Command::Copy => s(SCI_COPY),
            Command::Paste => s(SCI_PASTE),
            Command::Delete => s(SCI_CLEAR),
            Command::SelectAll => s(SCI_SELECTALL),
            Command::Find => self.open_find(false),
            Command::Replace => self.open_find(true),
            Command::FindNext => {
                self.find(true);
            }
            Command::FindPrev => {
                self.find(false);
            }
            Command::GoTo => self.goto_prompt(),
            Command::Duplicate => s(SCI_SELECTIONDUPLICATE),
            Command::DeleteLine => s(SCI_LINEDELETE),
            Command::MoveUp => s(SCI_MOVESELECTEDLINESUP),
            Command::MoveDown => s(SCI_MOVESELECTEDLINESDOWN),
            Command::Comment => self.toggle_comment(),
            Command::Upper => s(SCI_UPPERCASE),
            Command::Lower => s(SCI_LOWERCASE),
            Command::Trim => self.trim_trailing(),
            Command::Wrap => self.toggle_wrap(),
            Command::Spaces => self.toggle_view(SCI_GETVIEWWS, SCI_SETVIEWWS),
            Command::LineEnds => self.toggle_view(SCI_GETVIEWEOL, SCI_SETVIEWEOL),
            Command::AllChars => {
                let both =
                    self.send(SCI_GETVIEWWS, 0, 0) != 0 && self.send(SCI_GETVIEWEOL, 0, 0) != 0;
                let v = usize::from(!both);
                self.send(SCI_SETVIEWWS, v, 0);
                self.send(SCI_SETVIEWEOL, v, 0);
            }
            Command::Guides => {
                let on = self.send(SCI_GETINDENTATIONGUIDES, 0, 0) != 0;
                self.send(
                    SCI_SETINDENTATIONGUIDES,
                    if on { 0 } else { SC_IV_LOOKBOTH as usize },
                    0,
                );
            }
            Command::ZoomReset => {
                self.send(SCI_SETZOOM, 0, 0);
                self.fit_margin();
            }
            Command::EolWindows => self.set_eol(SC_EOL_CRLF),
            Command::EolUnix => self.set_eol(SC_EOL_LF),
            Command::EolMac => self.set_eol(SC_EOL_CR),
        }
        self.redraw_status();
    }

    fn toggle_view(&self, get: u32, set: u32) {
        let on = self.send(get, 0, 0) != 0;
        self.send(set, usize::from(!on), 0);
    }

    /// Converts the line endings of the whole text to `mode`, which is also the one that
    /// Enter makes from now on.
    pub(super) fn set_eol(&self, mode: u32) {
        self.send(msg::SCI_SETEOLMODE, mode as usize, 0);
        self.send(msg::SCI_CONVERTEOLS, mode as usize, 0);
        self.eol.set(mode);
        self.update_title();
    }

    /// Puts the line comment of the language before the lines of the selection, or takes
    /// it away when all of them have it.
    fn toggle_comment(&self) {
        let Some(token) = self.language.and_then(|l| comment_token(l.lexer)) else {
            self.set_note("This language has no line comment");
            return;
        };
        let bare = token.trim_end().as_bytes();
        let (first, last) = self.selected_lines();
        struct Line {
            start: isize,
            indent: usize,
            blank: bool,
            commented: bool,
        }
        let lines: Vec<Line> = (first..=last)
            .map(|l| {
                let text = self.bytes_of_line(l);
                let indent = text
                    .iter()
                    .take_while(|b| matches!(**b, b' ' | b'\t'))
                    .count();
                let rest = &text[indent..];
                Line {
                    start: self.send(msg::SCI_POSITIONFROMLINE, l as usize, 0),
                    indent,
                    blank: rest.iter().all(|b| matches!(*b, b'\r' | b'\n')),
                    commented: rest.starts_with(bare),
                }
            })
            .collect();
        let used = || lines.iter().filter(|l| !l.blank);
        if used().next().is_none() {
            return;
        }
        let uncomment = used().all(|l| l.commented);
        let column = used().map(|l| l.indent).min().unwrap_or(0);
        let (sel_start, sel_end) = (
            self.send(msg::SCI_GETSELECTIONSTART, 0, 0),
            self.send(msg::SCI_GETSELECTIONEND, 0, 0),
        );
        // How far the caret moves when it is in a line that changes.
        let mut caret = sel_end;
        self.send(msg::SCI_BEGINUNDOACTION, 0, 0);
        // From the last line up, so that the positions of the ones above stay right.
        for l in lines.iter().rev().filter(|l| !l.blank) {
            if uncomment {
                let at = l.start + l.indent as isize;
                // The space after it goes too, the one that was put there with it.
                let after = self.send(msg::SCI_GETCHARAT, (at as usize) + bare.len(), 0);
                let n = bare.len() + usize::from(after == isize::from(b' '));
                self.send(msg::SCI_DELETERANGE, at as usize, n as isize);
                if sel_start == sel_end && caret > at {
                    caret = (caret - n as isize).max(at);
                }
            } else {
                let mut text = token.as_bytes().to_vec();
                if token.len() == bare.len() {
                    text.push(b' ');
                }
                text.push(0);
                self.send(
                    msg::SCI_INSERTTEXT,
                    (l.start + column as isize) as usize,
                    text.as_ptr() as isize,
                );
                if sel_start == sel_end && caret >= l.start + column as isize {
                    caret += (text.len() - 1) as isize;
                }
            }
        }
        self.send(msg::SCI_ENDUNDOACTION, 0, 0);
        // The editing of the text drops the selection: the same lines stay selected, so
        // that the key can be pressed again to undo what it did.
        if sel_start == sel_end {
            self.send(msg::SCI_SETSEL, caret as usize, caret);
        } else {
            let a = self.send(msg::SCI_POSITIONFROMLINE, first as usize, 0);
            let b = self.send(msg::SCI_GETLINEENDPOSITION, last as usize, 0);
            self.send(msg::SCI_SETSEL, a as usize, b);
        }
    }

    fn trim_trailing(&self) {
        let lines = self.send(msg::SCI_GETLINECOUNT, 0, 0);
        let mut changed = 0usize;
        self.send(msg::SCI_BEGINUNDOACTION, 0, 0);
        for l in (0..lines).rev() {
            let text = self.bytes_of_line(l);
            let content = text
                .iter()
                .rposition(|b| !matches!(*b, b'\r' | b'\n'))
                .map_or(0, |i| i + 1);
            let spaces = text[..content]
                .iter()
                .rev()
                .take_while(|b| matches!(**b, b' ' | b'\t'))
                .count();
            if spaces > 0 {
                let start = self.send(msg::SCI_POSITIONFROMLINE, l as usize, 0);
                self.send(
                    msg::SCI_DELETERANGE,
                    (start as usize) + content - spaces,
                    spaces as isize,
                );
                changed += 1;
            }
        }
        self.send(msg::SCI_ENDUNDOACTION, 0, 0);
        self.set_note(&match changed {
            0 => "Nothing to trim".to_string(),
            1 => "Trimmed 1 line".to_string(),
            n => format!("Trimmed {n} lines"),
        });
    }

    // ----- the menu of the right button --------------------------------------------------

    fn state_of(&self, c: Command) -> (bool, bool) {
        use msg::*;
        let has_selection = self.send(SCI_GETSELECTIONEMPTY, 0, 0) == 0;
        let enabled = match c {
            Command::Undo => self.send(SCI_CANUNDO, 0, 0) != 0,
            Command::Redo => self.send(SCI_CANREDO, 0, 0) != 0,
            Command::Cut | Command::Delete => has_selection,
            Command::Copy => has_selection,
            Command::Paste => self.send(SCI_CANPASTE, 0, 0) != 0,
            Command::Upper | Command::Lower => has_selection,
            Command::Save => self.send(SCI_GETMODIFY, 0, 0) != 0,
            _ => true,
        };
        let checked = match c {
            Command::Wrap => self.wrap.get(),
            Command::Spaces => self.send(SCI_GETVIEWWS, 0, 0) != 0,
            Command::LineEnds => self.send(SCI_GETVIEWEOL, 0, 0) != 0,
            Command::Guides => self.send(SCI_GETINDENTATIONGUIDES, 0, 0) != 0,
            Command::EolWindows => self.eol.get() == SC_EOL_CRLF,
            Command::EolUnix => self.eol.get() == SC_EOL_LF,
            Command::EolMac => self.eol.get() == SC_EOL_CR,
            _ => false,
        };
        (enabled && !(def_of(c).edits && self.read_only), checked)
    }

    /// The menu of the right button, at `lparam` (the position of the mouse in screen
    /// coordinates, or -1 when it was asked for by the keyboard: at the caret).
    pub(super) fn context_menu(&self, lparam: LPARAM) {
        let (x, y) = (lparam.0 as i16 as i32, (lparam.0 >> 16) as i16 as i32);
        let at = if lparam.0 == -1 {
            let pos = self.position() as usize;
            let mut p = POINT {
                x: self.send(msg::SCI_POINTXFROMPOSITION, 0, pos as isize) as i32,
                y: self.send(msg::SCI_POINTYFROMPOSITION, 0, pos as isize) as i32
                    + self.send(msg::SCI_TEXTHEIGHT, 0, 0) as i32,
            };
            // SAFETY: valid HWND and in/out pointer.
            unsafe {
                let _ = ClientToScreen(self.sci.get(), &mut p);
            }
            p
        } else {
            POINT { x, y }
        };
        // SAFETY: menus made here are destroyed before returning; text lives over the calls.
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let add = |parent: HMENU, c: Command| {
                let d = def_of(c);
                let (enabled, checked) = self.state_of(c);
                let mut flags = MF_STRING;
                if !enabled {
                    flags |= MF_GRAYED;
                }
                if checked {
                    flags |= MF_CHECKED;
                }
                let hint = hint_of(d);
                let label = if hint.is_empty() {
                    d.label.to_string()
                } else {
                    format!("{}\t{hint}", d.label)
                };
                let w = wide(&label);
                let id = COMMANDS.iter().position(|x| x.command == c).unwrap_or(0) + 1;
                let _ = AppendMenuW(parent, flags, id, PCWSTR(w.as_ptr()));
            };
            let sep = |parent: HMENU| {
                let _ = AppendMenuW(parent, MF_SEPARATOR, 0, PCWSTR::null());
            };
            let sub = |parent: HMENU, title: &str, items: &[Command]| {
                if let Ok(m) = CreatePopupMenu() {
                    for c in items {
                        add(m, *c);
                    }
                    let w = wide(title);
                    let _ = AppendMenuW(parent, MF_POPUP, m.0 as usize, PCWSTR(w.as_ptr()));
                }
            };
            use Command::*;
            for c in [Undo, Redo] {
                add(menu, c);
            }
            sep(menu);
            for c in [Cut, Copy, Paste, Delete, SelectAll] {
                add(menu, c);
            }
            sep(menu);
            for c in [Find, FindNext, FindPrev, Replace, GoTo] {
                add(menu, c);
            }
            sep(menu);
            sub(
                menu,
                "Line",
                &[
                    Duplicate, DeleteLine, MoveUp, MoveDown, Comment, Upper, Lower, Trim,
                ],
            );
            sub(
                menu,
                "View",
                &[Wrap, Spaces, LineEnds, AllChars, Guides, ZoomReset],
            );
            sub(menu, "Line Endings", &[EolWindows, EolUnix, EolMac]);
            sep(menu);
            add(menu, Save);
            let picked = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                at.x,
                at.y,
                None,
                self.window(),
                None,
            );
            let _ = DestroyMenu(menu);
            if picked.0 > 0
                && let Some(d) = COMMANDS.get(picked.0 as usize - 1)
            {
                self.run(d.command);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_bound_once_and_found() {
        let mut seen = Vec::new();
        for d in COMMANDS {
            for k in d
                .default
                .split('|')
                .map(str::trim)
                .filter(|k| !k.is_empty())
            {
                assert!(!seen.contains(&k), "{} shares its key", d.label);
                seen.push(k);
            }
        }
        assert_eq!(
            command_for(u16::from(b'D'), true, false, false),
            Some(Command::Duplicate)
        );
        assert_eq!(
            command_for(VK_F3.0, false, true, false),
            Some(Command::FindPrev)
        );
        assert_eq!(
            command_for(u16::from(b'Q'), true, false, false),
            Some(Command::Comment)
        );
        assert_eq!(command_for(u16::from(b'D'), false, false, false), None);
    }

    #[test]
    fn languages_have_their_line_comments() {
        assert_eq!(comment_token("rust"), Some("//"));
        assert_eq!(comment_token("python"), Some("#"));
        assert_eq!(comment_token("sql"), Some("--"));
        assert_eq!(comment_token("xml"), None);
        for l in syntax::languages() {
            // A comment token is never empty, and never has a space inside.
            if let Some(t) = comment_token(l.lexer) {
                assert!(!t.trim().is_empty() && !t.trim().contains(' '));
            }
        }
    }
}
