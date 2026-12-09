//! Command line of the bottom bar: built-in `cd` and drive switches, everything else
//! is started as an external program in the active panel's folder.

use crate::path::WPath;

/// Most recent commands kept in the history (and in the INI).
pub const MAX_CMD_HISTORY: usize = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Nothing to do (empty line, bare `cd`).
    Nothing,
    /// Show this folder in the active panel.
    ChangeDir(WPath),
    /// `cd` with a target we cannot turn into a path.
    BadDir(String),
    /// Start a program; `program` is unquoted, `args` is passed through as typed.
    Run { program: String, args: String },
}

/// Interprets one command line typed while `current` is shown in the active panel.
pub fn parse(line: &str, current: &WPath) -> Command {
    let line = line.trim();
    if line.is_empty() {
        return Command::Nothing;
    }
    // "D:" alone switches the drive (to its root).
    let b = line.as_bytes();
    if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return match WPath::parse(line) {
            Some(p) => Command::ChangeDir(p),
            None => Command::BadDir(line.to_string()),
        };
    }
    if let Some(target) = cd_target(line) {
        let target = strip_switch(target.trim());
        if target.is_empty() {
            return Command::Nothing;
        }
        return match resolve_dir(current, target) {
            Some(p) => Command::ChangeDir(p),
            None => Command::BadDir(target.to_string()),
        };
    }
    let (program, args) = split_program(line);
    // A share typed alone (`\\server\share`, `\\10.20.150.22\c$`) can only be a folder:
    // it opens in the panel, as `cd` would, instead of in Explorer. Other folders typed
    // alone are recognized by the caller, which can ask the disk (`folder_typed_alone`).
    if args.is_empty()
        && let Some(path) = share_root(&program)
    {
        return Command::ChangeDir(path);
    }
    Command::Run { program, args }
}

/// `text` as the root of a network share (`\\server\share`, with or without a trailing
/// `\`), else None.
fn share_root(text: &str) -> Option<WPath> {
    let path = WPath::parse(text.trim_end_matches(['\\', '/']))?;
    (text.starts_with(r"\\") && path.is_root()).then_some(path)
}

/// For a command line that names one full path and nothing else: that path, which the
/// caller opens in the panel when it is a folder (TC opens a folder typed alone; Windows
/// would show it in Explorer).
pub fn folder_typed_alone(line: &str) -> Option<WPath> {
    let (program, args) = split_program(line);
    if !args.is_empty() {
        return None;
    }
    WPath::parse(program.trim_end_matches(['\\', '/']).trim())
}

/// The text after `cd`/`chdir` if `line` is one of those commands. Like cmd.exe, the
/// target may follow without a space when it starts with `\`, `/` or `.` (`cd..`).
fn cd_target(line: &str) -> Option<&str> {
    for kw in ["chdir", "cd"] {
        let Some(head) = line.get(..kw.len()) else {
            continue;
        };
        if !head.eq_ignore_ascii_case(kw) {
            continue;
        }
        let rest = &line[kw.len()..];
        match rest.chars().next() {
            None => return Some(""),
            Some(c) if c.is_whitespace() || matches!(c, '\\' | '/' | '.') => return Some(rest),
            _ => {}
        }
    }
    None
}

/// Drops cmd.exe's `/d` switch (we always change the drive too).
fn strip_switch(target: &str) -> &str {
    match target.get(..2) {
        Some(s) if s.eq_ignore_ascii_case("/d") => {
            let rest = &target[2..];
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                rest.trim_start()
            } else {
                target
            }
        }
        _ => target,
    }
}

fn unquote(s: &str) -> &str {
    let s = s.trim();
    s.strip_prefix('"')
        .map(|r| r.strip_suffix('"').unwrap_or(r))
        .unwrap_or(s)
        .trim()
}

/// Resolves a `cd` target: absolute (`C:\x`, `\\srv\share`), rooted on the current
/// drive (`\x`), or relative to `current` (`x`, `..`, `..\y`). `..` is resolved
/// textually; whether the folder exists is checked when it is listed.
pub fn resolve_dir(current: &WPath, target: &str) -> Option<WPath> {
    let t = unquote(target).replace('/', "\\");
    if t.is_empty() {
        return None;
    }
    if let Some(p) = WPath::parse(&t) {
        return Some(p);
    }
    let b = t.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        // "C:dir" (drive-relative): we keep no per-drive folder, so use the root.
        return WPath::parse(&format!("{}\\{}", &t[..2], &t[2..]));
    }
    let base = if t.starts_with('\\') {
        current.root().to_string()
    } else {
        current.to_string()
    };
    WPath::parse(&format!(
        "{}\\{}",
        base.trim_end_matches('\\'),
        t.trim_start_matches('\\')
    ))
}

/// Splits off the program: a quoted first token or everything up to the first space.
/// The program is returned without quotes, the arguments untouched.
pub fn split_program(line: &str) -> (String, String) {
    let line = line.trim();
    if let Some(rest) = line.strip_prefix('"') {
        return match rest.find('"') {
            Some(end) => (
                rest[..end].to_string(),
                rest[end + 1..].trim_start().to_string(),
            ),
            None => (rest.to_string(), String::new()),
        };
    }
    match line.find(char::is_whitespace) {
        Some(pos) => (
            line[..pos].to_string(),
            line[pos..].trim_start().to_string(),
        ),
        None => (line.to_string(), String::new()),
    }
}

/// Puts `cmd` at the front of the history: most recent first, no duplicates,
/// at most [`MAX_CMD_HISTORY`] entries.
pub fn push_history(history: &mut Vec<String>, cmd: &str) {
    let cmd = cmd.trim();
    if cmd.is_empty() {
        return;
    }
    history.retain(|h| h != cmd);
    history.insert(0, cmd.to_string());
    history.truncate(MAX_CMD_HISTORY);
}

/// Arguments for `cmd.exe` running `line` in a console that stays open. Without `/S` and
/// the outer quotes, cmd would strip the first and the last quote of the line itself,
/// unquoting a program name such as `"setup (1).exe"`.
pub fn console_args(line: &str) -> String {
    format!("/S /K \"{line}\"")
}

/// Text to insert for a file name (Ctrl+Enter): quoted if it contains spaces or any
/// character cmd.exe treats specially (`notes&go.cmd` would otherwise run `go.cmd`).
/// A `%` inside quotes is still expanded by cmd when it names a variable.
pub fn quote_arg(name: &str) -> String {
    const SPECIAL: &[char] = &[
        '&', '|', '<', '>', '^', '(', ')', '%', '!', ';', ',', '=', '\'', '`', '+', '[', ']', '{',
        '}', '~',
    ];
    let needs = name.contains(char::is_whitespace) || name.contains(SPECIAL);
    if needs && !name.starts_with('"') {
        format!("\"{name}\"")
    } else {
        name.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> WPath {
        WPath::parse(s).unwrap()
    }

    fn cd(line: &str, cur: &str) -> Command {
        parse(line, &p(cur))
    }

    #[test]
    fn cd_variants() {
        let cur = r"C:\Users\me";
        assert_eq!(cd("cd ..", cur), Command::ChangeDir(p(r"C:\Users")));
        assert_eq!(cd("cd..", cur), Command::ChangeDir(p(r"C:\Users")));
        assert_eq!(cd(r"cd\", cur), Command::ChangeDir(p(r"C:\")));
        assert_eq!(cd("cd /", cur), Command::ChangeDir(p(r"C:\")));
        assert_eq!(
            cd(r"cd \Windows", cur),
            Command::ChangeDir(p(r"C:\Windows"))
        );
        assert_eq!(
            cd("CD Docs", cur),
            Command::ChangeDir(p(r"C:\Users\me\Docs"))
        );
        assert_eq!(
            cd(r#"cd "My Files\a""#, cur),
            Command::ChangeDir(p(r"C:\Users\me\My Files\a"))
        );
        assert_eq!(
            cd(r"cd ..\other", cur),
            Command::ChangeDir(p(r"C:\Users\other"))
        );
        assert_eq!(cd(r"cd /d D:\x", cur), Command::ChangeDir(p(r"D:\x")));
        assert_eq!(cd(r"chdir D:\x", cur), Command::ChangeDir(p(r"D:\x")));
        assert_eq!(
            cd(r"cd \\srv\share\d", cur),
            Command::ChangeDir(p(r"\\srv\share\d"))
        );
        assert_eq!(cd("cd", cur), Command::Nothing);
        assert_eq!(cd("cd   ", cur), Command::Nothing);
        assert_eq!(cd(r"cd ..\..\..\..", cur), Command::ChangeDir(p(r"C:\")));
        // A computer: its shares are listed, as in Total Commander.
        assert_eq!(cd(r"cd \\srv", cur), Command::ChangeDir(p(r"\\srv")));
        assert_eq!(
            cd(r"\\10.20.150.22", cur),
            Command::ChangeDir(p(r"\\10.20.150.22"))
        );
    }

    #[test]
    fn cd_to_an_admin_share_by_ip() {
        assert_eq!(
            cd(r"cd \\10.20.150.22\c$", r"C:\x"),
            Command::ChangeDir(p(r"\\10.20.150.22\c$"))
        );
        assert_eq!(
            cd(r"cd \\10.20.150.22\c$\Windows", r"C:\x"),
            Command::ChangeDir(p(r"\\10.20.150.22\c$\Windows"))
        );
        assert_eq!(
            cd(r#"cd "\\srv\My Share\a b""#, r"C:\x"),
            Command::ChangeDir(p(r"\\srv\My Share\a b"))
        );
    }

    #[test]
    fn a_share_typed_alone_opens_in_the_panel() {
        // A share or a folder in it cannot be a program: like `cd`, not Explorer.
        assert_eq!(
            cd(r"\\10.20.150.22\c$", r"C:\x"),
            Command::ChangeDir(p(r"\\10.20.150.22\c$"))
        );
        assert_eq!(
            cd(r"\\10.20.150.22\c$\", r"C:\x"),
            Command::ChangeDir(p(r"\\10.20.150.22\c$"))
        );
        // A program on a share still runs.
        assert_eq!(
            cd(r"\\srv\tools\x.exe /q", r"C:\x"),
            Command::Run {
                program: r"\\srv\tools\x.exe".into(),
                args: "/q".into()
            }
        );
    }

    #[test]
    fn a_full_path_typed_alone_is_offered_as_a_folder() {
        assert_eq!(
            folder_typed_alone(r"\\10.20.150.22\c$\Windows"),
            Some(p(r"\\10.20.150.22\c$\Windows"))
        );
        assert_eq!(
            folder_typed_alone(r#""D:\My Work\""#),
            Some(p(r"D:\My Work"))
        );
        assert_eq!(
            folder_typed_alone(r"D:\tools\x.exe /q"),
            None,
            "arguments: a program"
        );
        assert_eq!(folder_typed_alone("notepad"), None, "not a full path");
    }

    #[test]
    fn cd_from_root_and_unc() {
        assert_eq!(
            cd("cd Windows", r"C:\"),
            Command::ChangeDir(p(r"C:\Windows"))
        );
        assert_eq!(
            cd(r"cd \x", r"\\srv\share\a\b"),
            Command::ChangeDir(p(r"\\srv\share\x"))
        );
        assert_eq!(cd("cd D:sub", r"C:\"), Command::ChangeDir(p(r"D:\sub")));
    }

    #[test]
    fn drive_switch() {
        assert_eq!(cd("d:", r"C:\x"), Command::ChangeDir(p(r"D:\")));
        assert_eq!(cd(" E: ", r"C:\x"), Command::ChangeDir(p(r"E:\")));
    }

    #[test]
    fn not_cd() {
        // "cdrom.exe" and "cmd" are programs, not cd.
        assert_eq!(
            cd("cdrom.exe /x", r"C:\"),
            Command::Run {
                program: "cdrom.exe".into(),
                args: "/x".into()
            }
        );
        assert_eq!(
            cd(r#""C:\Program Files\App\a.exe" -n  "b c""#, r"C:\"),
            Command::Run {
                program: r"C:\Program Files\App\a.exe".into(),
                args: r#"-n  "b c""#.into()
            }
        );
        assert_eq!(
            cd("notepad", r"C:\"),
            Command::Run {
                program: "notepad".into(),
                args: String::new()
            }
        );
        assert_eq!(cd("   ", r"C:\"), Command::Nothing);
    }

    #[test]
    fn split_unterminated_quote() {
        assert_eq!(
            split_program(r#""C:\a b\x.exe"#),
            (r"C:\a b\x.exe".to_string(), String::new())
        );
    }

    #[test]
    fn history_order_dedup_limit() {
        let mut h = Vec::new();
        push_history(&mut h, "a");
        push_history(&mut h, "b");
        push_history(&mut h, " a ");
        push_history(&mut h, "");
        assert_eq!(h, vec!["a".to_string(), "b".to_string()]);
        for i in 0..50 {
            push_history(&mut h, &format!("c{i}"));
        }
        assert_eq!(h.len(), MAX_CMD_HISTORY);
        assert_eq!(h[0], "c49");
    }

    #[test]
    fn quoting() {
        assert_eq!(quote_arg("a.txt"), "a.txt");
        assert_eq!(quote_arg("my file.txt"), "\"my file.txt\"");
    }

    #[test]
    fn names_with_cmd_metacharacters_are_quoted() {
        for name in [
            "setup(1).exe",
            "notes&go.cmd&.txt",
            "a^b",
            "100%.txt",
            "x|y",
            "a<b>c",
            "a;b",
            "a,b",
            "a=b",
            "a!b",
        ] {
            assert_eq!(quote_arg(name), format!("\"{name}\""), "{name}");
        }
        assert_eq!(quote_arg("\"already\""), "\"already\"");
    }

    #[test]
    fn line_for_a_console_that_stays_open_is_passed_whole() {
        // With /S cmd strips exactly the outer pair of quotes and runs the rest as typed.
        assert_eq!(
            console_args(r#""setup (1).exe" /q"#),
            r#"/S /K ""setup (1).exe" /q""#
        );
        assert_eq!(console_args("dir"), r#"/S /K "dir""#);
    }
}
