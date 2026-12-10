//! The button bar's model: its buttons, what a click on one does, the placeholders of the
//! parameters (`%P%N`), reading and writing the settings file, and importing a Total
//! Commander bar (`default.bar`).
//!
//! Values come from a file the user (or another program) may have edited, so nothing in
//! them is trusted: counts are bounded and unknown words fall back to defaults.

use crate::command::split_program;
use crate::ini::Ini;

/// Most buttons kept; also what a corrupt count in a file is cut to.
pub const MAX_BUTTONS: usize = 200;

/// The window a button's program starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShowMode {
    #[default]
    Normal,
    Minimized,
    Maximized,
}

impl ShowMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ShowMode::Normal => "normal",
            ShowMode::Minimized => "minimized",
            ShowMode::Maximized => "maximized",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "normal" => Some(ShowMode::Normal),
            "minimized" => Some(ShowMode::Minimized),
            "maximized" => Some(ShowMode::Maximized),
            _ => None,
        }
    }
}

/// One button of the bar. A button without a command is a separator.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BarButton {
    /// `cd <folder>`, a `cm_...` command of ours, or a program (with or without quotes).
    pub command: String,
    /// Parameters of the program; see [`expand`].
    pub params: String,
    /// Folder the program starts in; empty: the active panel's.
    pub start_dir: String,
    /// `file` or `file,index`; empty: the icon that goes with the command.
    pub icon: String,
    pub tooltip: String,
    pub show: ShowMode,
}

/// What a click on a button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action<'a> {
    Separator,
    /// A command of ours, by Total Commander's name for it (`cm_SearchFor`).
    Internal(&'a str),
    /// A command line: `cd ...` or a program.
    Command(&'a str),
}

impl BarButton {
    pub fn action(&self) -> Action<'_> {
        let c = self.command.trim();
        if c.is_empty() {
            Action::Separator
        } else if has_prefix(c, "cm_") {
            Action::Internal(c)
        } else {
            Action::Command(c)
        }
    }

    pub fn is_separator(&self) -> bool {
        self.action() == Action::Separator
    }

    /// The folder a `cd` button opens, as written.
    pub fn folder(&self) -> Option<&str> {
        let c = self.command.trim();
        if !has_prefix(c, "cd") {
            return None;
        }
        let rest = &c[2..];
        let target = rest.trim_start();
        (target.len() < rest.len() && !target.is_empty()).then(|| target.trim_matches('"'))
    }

    /// The button for a dropped file or folder. `path` is a full path.
    pub fn for_path(path: &str, is_dir: bool) -> BarButton {
        let trimmed = path.trim_end_matches('\\');
        let (parent, name) = trimmed.rsplit_once('\\').unwrap_or(("", trimmed));
        // `C:\` has no name but the drive's.
        let name = if name.is_empty() { path } else { name };
        if is_dir {
            return BarButton {
                command: format!("cd {path}"),
                tooltip: name.to_string(),
                ..BarButton::default()
            };
        }
        let (stem, ext) = split_ext(name);
        let runs = ["exe", "com", "bat", "cmd", "lnk", "msc"]
            .iter()
            .any(|e| ext.eq_ignore_ascii_case(e));
        BarButton {
            command: path.to_string(),
            start_dir: if parent.is_empty() {
                String::new()
            } else {
                format!("{parent}\\")
            },
            tooltip: if runs { stem } else { name }.to_string(),
            ..BarButton::default()
        }
    }

    /// What the button is called in a tooltip or a menu: its tooltip (the part before
    /// TC's `|`), else what it does.
    pub fn label(&self) -> String {
        let tip = self.tooltip.split('|').next().unwrap_or_default().trim();
        if !tip.is_empty() {
            return tip.to_string();
        }
        match self.folder() {
            Some(f) => f.to_string(),
            None => self.command.trim().to_string(),
        }
    }

    /// The icon file and index the button names; None: the command's own icon.
    pub fn icon_spec(&self) -> Option<(String, i32)> {
        let icon = self.icon.trim();
        if icon.is_empty() {
            return None;
        }
        let (file, index) = match icon.rsplit_once(',') {
            Some((f, i)) => match i.trim().parse() {
                Ok(i) => (f, i),
                Err(_) => (icon, 0),
            },
            None => (icon, 0),
        };
        Some((file.trim().trim_matches('"').to_string(), index))
    }
}

fn has_prefix(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
}

/// Name and extension (without the dot); a leading dot starts no extension.
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(p) if p > 0 => (&name[..p], &name[p + 1..]),
        _ => (name, ""),
    }
}

// ----- parameters ------------------------------------------------------------------------

/// What the placeholders stand for.
#[derive(Debug, Clone, Default)]
pub struct Params {
    /// Folders of the active and of the other panel, ending in `\`.
    pub source: String,
    pub target: String,
    /// Names under the cursor there; empty on `..`.
    pub name: String,
    pub target_name: String,
    /// The marked names, or the one under the cursor.
    pub selected: Vec<String>,
}

/// `text` with the environment variables (`%NAME%`) it names replaced; unknown ones stay.
pub fn expand_env(text: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('%') {
        out.push_str(&rest[..pos]);
        rest = &rest[pos..];
        match env_at(rest, env) {
            Some((value, len)) => {
                out.push_str(&value);
                rest = &rest[len..];
            }
            None => {
                out.push('%');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The environment variable at the start of `text` (`%NAME%...`): its value and how many
/// bytes the reference takes. Names of one letter are left to the placeholders.
fn env_at(text: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<(String, usize)> {
    let end = text[1..].find('%')?;
    let name = &text[1..1 + end];
    if name.chars().count() < 2 {
        return None;
    }
    Some((env(name)?, end + 2))
}

/// The parameters of a button with the placeholders filled in, as in Total Commander:
/// `%P` `%T` folders, `%N` `%M` the names under the cursor, `%O` `%E` the first one's name
/// and extension, `%S` the marked names, `%%` a percent sign, `%NAME%` an environment
/// variable. A word that got a space this way, and has no quotes of its own, is quoted, so
/// `%P%N` stays one argument.
pub fn expand(text: &str, p: &Params, env: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = Word::default();
    let mut in_quotes = false;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let mut len = c.len_utf8();
        match c {
            '"' => {
                in_quotes = !in_quotes;
                word.quoted = true;
                word.text.push(c);
            }
            c if c.is_whitespace() && !in_quotes => {
                out.push_str(&std::mem::take(&mut word).finish());
                out.push(c);
            }
            '%' => {
                if let Some((value, n)) = env_at(rest, env) {
                    word.fill(&value);
                    len = n;
                } else {
                    let key = rest[1..].chars().next();
                    len += key.map_or(0, char::len_utf8);
                    let (stem, ext) = split_ext(&p.name);
                    match key.map(|k| k.to_ascii_uppercase()) {
                        Some('P') => word.fill(&p.source),
                        Some('T') => word.fill(&p.target),
                        Some('N') => word.fill(&p.name),
                        Some('M') => word.fill(&p.target_name),
                        Some('O') => word.fill(stem),
                        Some('E') => word.fill(ext),
                        Some('S') => word.fill_list(&p.selected),
                        Some('%') => word.text.push('%'),
                        _ => {
                            word.text.push('%');
                            len = 1;
                        }
                    }
                }
            }
            c => word.text.push(c),
        }
        rest = &rest[len..];
    }
    out.push_str(&word.finish());
    out
}

/// One word of the parameters while it is being filled in.
#[derive(Default)]
struct Word {
    text: String,
    /// Has quotes of its own, or is a list already quoted item by item.
    quoted: bool,
    filled: bool,
}

impl Word {
    fn fill(&mut self, value: &str) {
        self.text.push_str(value);
        self.filled = true;
    }

    /// Every item with what the word holds so far in front (`%P%S`: full paths).
    fn fill_list(&mut self, items: &[String]) {
        let prefix = std::mem::take(&mut self.text);
        let quoted = self.quoted;
        let one = |n: &String| {
            let item = format!("{prefix}{n}");
            if quoted { item } else { quote(&item) }
        };
        self.text = items.iter().map(one).collect::<Vec<_>>().join(" ");
        self.quoted = true;
    }

    fn finish(self) -> String {
        if self.filled && !self.quoted {
            quote(&self.text)
        } else {
            self.text
        }
    }
}

/// `arg` in quotes if it holds a space. A `\` at its end is doubled, or it would escape
/// the closing quote (`"C:\My Files\"`).
fn quote(arg: &str) -> String {
    if !arg.contains(char::is_whitespace) {
        return arg.to_string();
    }
    let tail = if arg.ends_with('\\') { "\\" } else { "" };
    format!("\"{arg}{tail}\"")
}

/// The program and arguments of a button's command. Total Commander keeps a path with
/// spaces without quotes, so the longest part of the line that is a file (`is_file`) is the
/// program; else it is what the command line takes it for.
pub fn program_and_args(command: &str, is_file: &dyn Fn(&str) -> bool) -> (String, String) {
    let command = command.trim();
    if !command.starts_with('"') {
        let mut end = command.len();
        loop {
            let head = command[..end].trim_end();
            if head.is_empty() {
                break;
            }
            if is_file(head) {
                return (head.to_string(), command[end..].trim().to_string());
            }
            match head.rfind(char::is_whitespace) {
                Some(p) => end = p,
                None => break,
            }
        }
    }
    split_program(command)
}

/// Moves button `from` in front of the button that is at `before` now (the number of
/// buttons: to the end). Returns where it is afterwards.
pub fn move_button(buttons: &mut Vec<BarButton>, from: usize, before: usize) -> usize {
    if from >= buttons.len() {
        return from;
    }
    let b = buttons.remove(from);
    let to = if before > from { before - 1 } else { before }.min(buttons.len());
    buttons.insert(to, b);
    to
}

// ----- settings file ---------------------------------------------------------------------

const SECTION: &str = "ButtonBar";

/// The buttons saved in `ini`.
pub fn read(ini: &Ini) -> Vec<BarButton> {
    let count = ini
        .get(SECTION, "Count")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0)
        .min(MAX_BUTTONS);
    (0..count)
        .map(|i| {
            let get = |key: &str| {
                ini.get(SECTION, &format!("{key}{i}"))
                    .unwrap_or_default()
                    .to_string()
            };
            BarButton {
                command: get("Cmd"),
                params: get("Param"),
                start_dir: get("Path"),
                icon: get("Icon"),
                tooltip: get("Tip"),
                show: ShowMode::parse(&get("Run")).unwrap_or_default(),
            }
        })
        .collect()
}

/// Whether the bar is shown (saved as `Show`); None: not saved.
pub fn read_shown(ini: &Ini) -> Option<&str> {
    ini.get(SECTION, "Show")
}

pub fn write(ini: &mut Ini, buttons: &[BarButton], shown: bool) {
    ini.clear_section(SECTION);
    ini.set(SECTION, "Show", if shown { "1" } else { "0" });
    let buttons = &buttons[..buttons.len().min(MAX_BUTTONS)];
    ini.set(SECTION, "Count", &buttons.len().to_string());
    for (i, b) in buttons.iter().enumerate() {
        // A key is written only when it says something; a separator has none at all.
        for (key, value) in [
            ("Cmd", b.command.as_str()),
            ("Param", &b.params),
            ("Path", &b.start_dir),
            ("Icon", &b.icon),
            ("Tip", &b.tooltip),
            (
                "Run",
                if b.show == ShowMode::Normal {
                    ""
                } else {
                    b.show.as_str()
                },
            ),
        ] {
            if !value.is_empty() {
                ini.set(SECTION, &format!("{key}{i}"), value);
            }
        }
    }
}

// ----- import from Total Commander ---------------------------------------------------------

/// Buttons read from a Total Commander bar.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Import {
    pub buttons: Vec<BarButton>,
    /// Buttons left out: commands we do not have, nested bars, unknown placeholders.
    pub skipped: usize,
}

/// Reads the text of a `.bar` file. `tc_dir` is Total Commander's folder, where its icon
/// files are; `is_file` says whether a file exists there; `known` whether we have a `cm_`
/// command. Separators that the skipped buttons leave side by side become one.
pub fn import_tc(
    text: &str,
    tc_dir: Option<&str>,
    is_file: &dyn Fn(&str) -> bool,
    known: &dyn Fn(&str) -> bool,
) -> Import {
    let keys = bar_keys(text);
    let get = |key: &str, i: usize| {
        keys.get(&format!("{key}{i}"))
            .map(|v| v.trim().to_string())
            .unwrap_or_default()
    };
    let count = keys
        .get("buttoncount")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0)
        .min(MAX_BUTTONS);
    let env = |name: &str| {
        name.eq_ignore_ascii_case("COMMANDER_PATH")
            .then(|| tc_dir.map(|d| d.trim_end_matches('\\').to_string()))
            .flatten()
    };
    let mut out = Import::default();
    for i in 1..=count {
        let command = expand_env(&get("cmd", i), &env);
        if command.is_empty() {
            out.buttons.push(BarButton::default());
            continue;
        }
        let internal = has_prefix(&command, "cm_") || has_prefix(&command, "em_");
        let nested = command.to_ascii_lowercase().ends_with(".bar");
        let params = get("param", i);
        // `?` in front asks for the parameters first; we start the program at once.
        let params = params.strip_prefix('?').unwrap_or(&params).trim();
        if (internal && !known(&command)) || nested || needs_list_file(params) {
            out.skipped += 1;
            continue;
        }
        let mut icon = expand_env(&get("button", i), &env);
        // An icon file without a folder is one of Total Commander's own.
        if !icon.is_empty()
            && !icon.contains('\\')
            && let Some(dir) = tc_dir
        {
            let full = format!("{}\\{icon}", dir.trim_end_matches('\\'));
            let file = full.rsplit_once(',').map_or(full.as_str(), |(f, _)| f);
            if is_file(file) {
                icon = full;
            }
        }
        out.buttons.push(BarButton {
            command,
            params: expand_env(params, &env),
            start_dir: expand_env(&get("path", i), &env),
            icon,
            tooltip: get("menu", i),
            show: match get("iconic", i).parse::<i32>() {
                Ok(1) => ShowMode::Minimized,
                Ok(n) if n != 0 => ShowMode::Maximized,
                _ => ShowMode::Normal,
            },
        });
    }
    tidy(&mut out.buttons);
    out
}

/// Drops separators at the ends and next to another one.
pub fn tidy(buttons: &mut Vec<BarButton>) {
    buttons.dedup_by(|b, a| a.is_separator() && b.is_separator());
    if buttons.last().is_some_and(BarButton::is_separator) {
        buttons.pop();
    }
    if buttons.first().is_some_and(BarButton::is_separator) {
        buttons.remove(0);
    }
}

/// The keys of the `[Buttonbar]` section, in lower case. Not read as our own INI: its `%XX`
/// escapes are not Total Commander's.
fn bar_keys(text: &str) -> std::collections::HashMap<String, &str> {
    let mut keys = std::collections::HashMap::new();
    let mut in_bar = false;
    for line in text.lines() {
        let line = line.trim().trim_start_matches('\u{feff}');
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_bar = name.trim().eq_ignore_ascii_case("buttonbar");
        } else if in_bar && let Some((k, v)) = line.split_once('=') {
            keys.insert(k.trim().to_ascii_lowercase(), v);
        }
    }
    keys
}

/// Total Commander's placeholders for a file that lists the marked files (`%L` and its
/// relatives): we write no such file.
fn needs_list_file(params: &str) -> bool {
    params
        .split_whitespace()
        .map(|w| w.trim_matches('"').to_ascii_uppercase())
        .any(|w| {
            ["%L", "%F", "%D", "%WL", "%WF", "%UL", "%UF"]
                .iter()
                .any(|p| w.ends_with(p))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn cmd(command: &str) -> BarButton {
        BarButton {
            command: command.into(),
            ..BarButton::default()
        }
    }

    #[test]
    fn actions() {
        assert_eq!(cmd("  ").action(), Action::Separator);
        assert_eq!(
            cmd("cm_SearchFor").action(),
            Action::Internal("cm_SearchFor")
        );
        assert_eq!(
            cmd("CM_searchfor").action(),
            Action::Internal("CM_searchfor")
        );
        assert_eq!(cmd(r"cd c:\x").action(), Action::Command(r"cd c:\x"));
        assert_eq!(cmd("notepad").action(), Action::Command("notepad"));
        // Not ASCII: no panic at the prefix.
        assert_eq!(cmd("яя").action(), Action::Command("яя"));
    }

    #[test]
    fn folder_of_a_cd_button() {
        assert_eq!(cmd(r"cd c:\My Files").folder(), Some(r"c:\My Files"));
        assert_eq!(cmd(r#"CD "c:\My Files""#).folder(), Some(r"c:\My Files"));
        assert_eq!(cmd("cd").folder(), None);
        assert_eq!(cmd("cdburner.exe").folder(), None);
        assert_eq!(cmd("яя").folder(), None);
    }

    #[test]
    fn dropped_paths_become_buttons() {
        let b = BarButton::for_path(r"C:\Users\me\source", true);
        assert_eq!(b.command, r"cd C:\Users\me\source");
        assert_eq!(b.tooltip, "source");
        let b = BarButton::for_path(r"C:\", true);
        assert_eq!((b.command.as_str(), b.tooltip.as_str()), (r"cd C:\", r"C:"));
        let b = BarButton::for_path(r"C:\Program Files\My App\app.exe", false);
        assert_eq!(b.command, r"C:\Program Files\My App\app.exe");
        assert_eq!(b.start_dir, r"C:\Program Files\My App\");
        assert_eq!(b.tooltip, "app");
        assert_eq!(
            BarButton::for_path(r"D:\notes.txt", false).tooltip,
            "notes.txt"
        );
    }

    #[test]
    fn labels() {
        let mut b = cmd(r"cd c:\x");
        assert_eq!(b.label(), r"c:\x");
        b.tooltip = "My folder|long text".into();
        assert_eq!(b.label(), "My folder");
        assert_eq!(cmd("notepad.exe").label(), "notepad.exe");
    }

    #[test]
    fn icon_files_and_indexes() {
        let icon = |s: &str| {
            BarButton {
                icon: s.into(),
                ..BarButton::default()
            }
            .icon_spec()
        };
        assert_eq!(icon(" "), None);
        assert_eq!(icon(r"c:\a.exe"), Some((r"c:\a.exe".into(), 0)));
        assert_eq!(icon(r"c:\a.exe,3"), Some((r"c:\a.exe".into(), 3)));
        assert_eq!(
            icon(r#""c:\a b.dll", -5"#),
            Some((r"c:\a b.dll".into(), -5))
        );
        assert_eq!(icon(r"c:\a, b.ico"), Some((r"c:\a, b.ico".into(), 0)));
    }

    fn params() -> Params {
        Params {
            source: r"C:\My Files\".into(),
            target: r"D:\out\".into(),
            name: "a b.tar.gz".into(),
            target_name: "x.txt".into(),
            selected: vec!["a b.txt".into(), "c.txt".into()],
        }
    }

    #[test]
    fn placeholders() {
        let p = params();
        let ex = |s: &str| expand(s, &p, &no_env);
        assert_eq!(ex("%T%M"), r"D:\out\x.txt");
        assert_eq!(ex("-x %t -y"), r"-x D:\out\ -y");
        assert_eq!(ex("%E"), "gz");
        assert_eq!(ex("100%%"), "100%");
        assert_eq!(ex("50% %Z %"), "50% %Z %");
        assert_eq!(ex(""), "");
        // `..` under the cursor: nothing to put there.
        assert_eq!(expand("[%N]", &Params::default(), &no_env), "[]");
    }

    #[test]
    fn a_filled_word_with_spaces_is_one_argument() {
        let p = params();
        let ex = |s: &str| expand(s, &p, &no_env);
        assert_eq!(ex("%P%N"), r#""C:\My Files\a b.tar.gz""#);
        assert_eq!(ex("/f=%P%N -q"), r#""/f=C:\My Files\a b.tar.gz" -q"#);
        // The closing quote must not be escaped by the folder's own `\`.
        assert_eq!(ex("%P"), r#""C:\My Files\\""#);
        // Quotes the user wrote are left alone.
        assert_eq!(ex(r#""%P%N""#), r#""C:\My Files\a b.tar.gz""#);
        assert_eq!(ex(r#""a  b" %M"#), r#""a  b" x.txt"#);
    }

    #[test]
    fn marked_names_are_quoted_one_by_one() {
        let p = params();
        assert_eq!(expand("%S", &p, &no_env), r#""a b.txt" c.txt"#);
        assert_eq!(
            expand("-o %P%S", &p, &no_env),
            r#"-o "C:\My Files\a b.txt" "C:\My Files\c.txt""#
        );
        assert_eq!(expand("%S", &Params::default(), &no_env), "");
    }

    #[test]
    fn environment_variables() {
        let env = |n: &str| (n == "ProgramFiles").then(|| r"C:\Program Files".to_string());
        assert_eq!(
            expand_env(r"%ProgramFiles%\x.exe", &env),
            r"C:\Program Files\x.exe"
        );
        assert_eq!(
            expand_env(r"%NoSuch%\x %ProgramFiles%", &env),
            r"%NoSuch%\x C:\Program Files"
        );
        assert_eq!(expand_env("50%", &env), "50%");
        // `%P` of the placeholders does not eat the start of `%ProgramFiles%`.
        assert_eq!(
            expand(r"%ProgramFiles%\x %M", &params(), &env),
            r#""C:\Program Files\x" x.txt"#
        );
    }

    #[test]
    fn a_program_path_with_spaces_needs_no_quotes() {
        let is_file = |p: &str| p == r"C:\Program Files\x y.exe";
        let run = |c: &str| program_and_args(c, &is_file);
        assert_eq!(
            run(r"C:\Program Files\x y.exe"),
            (r"C:\Program Files\x y.exe".into(), String::new())
        );
        assert_eq!(
            run(r"C:\Program Files\x y.exe /a b"),
            (r"C:\Program Files\x y.exe".into(), "/a b".into())
        );
        assert_eq!(
            run("notepad.exe  a.txt"),
            ("notepad.exe".into(), "a.txt".into())
        );
        assert_eq!(
            run(r#""C:\a b.exe" -q"#),
            (r"C:\a b.exe".into(), "-q".into())
        );
        assert_eq!(run(""), (String::new(), String::new()));
    }

    #[test]
    fn moving_a_button() {
        let names = |b: &[BarButton]| b.iter().map(|b| b.command.clone()).collect::<String>();
        let bar = || vec![cmd("a"), cmd("b"), cmd("c"), cmd("d")];
        for (from, before, want, at) in [
            (0, 2, "bacd", 1),
            (0, 4, "bcda", 3),
            (3, 0, "dabc", 0),
            (1, 1, "abcd", 1),
            (1, 2, "abcd", 1),
            (0, 99, "bcda", 3),
        ] {
            let mut b = bar();
            assert_eq!(move_button(&mut b, from, before), at, "{from} -> {before}");
            assert_eq!(names(&b), want, "{from} -> {before}");
        }
        let mut b = bar();
        move_button(&mut b, 9, 0);
        assert_eq!(names(&b), "abcd");
    }

    #[test]
    fn saved_and_read_back() {
        let buttons = vec![
            BarButton {
                command: r"C:\a b\x.exe".into(),
                params: "%P%N /fa%20b".into(),
                start_dir: r"C:\a b\".into(),
                icon: r"C:\a b\x.exe,2".into(),
                tooltip: "Икс".into(),
                show: ShowMode::Maximized,
            },
            BarButton::default(),
            cmd(r"cd \\srv\share"),
        ];
        let mut ini = Ini::new();
        ini.set("ButtonBar", "Cmd7", "stale");
        write(&mut ini, &buttons, false);
        let back = Ini::parse(&ini.to_string());
        assert_eq!(read(&back), buttons);
        assert_eq!(read_shown(&back), Some("0"));
        assert_eq!(back.get("ButtonBar", "Cmd7"), None);
    }

    #[test]
    fn a_corrupt_section_is_bounded() {
        let ini = Ini::parse("[ButtonBar]\nCount=4000000000\nCmd1=x\nRun1=sideways\n");
        let b = read(&ini);
        assert_eq!(b.len(), MAX_BUTTONS);
        assert_eq!(b[1], cmd("x"));
        assert!(b[0].is_separator());
        assert!(read(&Ini::parse("[ButtonBar]\nCount=-1\n")).is_empty());
        assert!(read(&Ini::new()).is_empty());
    }

    const BAR: &str = "\u{feff}[Buttonbar]\r\nButtoncount=9\r\n\
        button1=wcmicons.dll\r\ncmd1=cm_Rereadsource\r\n\
        button2=\r\n\
        button3=wcmicons.dll,3\r\ncmd3=cm_srcshort\r\n\
        button4=\r\n\
        button5=notepad.exe\r\ncmd5=notepad.exe\r\nmenu5=Notepad\r\niconic5=1\r\n\
        button6=%COMMANDER_PATH%\\TOTALCMD64.EXE,1\r\ncmd6=cd c:\\Users\\me\r\n\
        button7=\r\n\
        button8=x.ico\r\ncmd8=sub.bar\r\n\
        button9=\r\n";

    #[test]
    fn import_of_a_total_commander_bar() {
        let got = import_tc(
            BAR,
            Some(r"C:\tc\"),
            &|f| f == r"C:\tc\wcmicons.dll",
            &|c| c.eq_ignore_ascii_case("cm_RereadSource"),
        );
        assert_eq!(got.skipped, 2); // cm_srcshort, sub.bar
        let b = &got.buttons;
        assert_eq!(b.len(), 4, "{b:#?}");
        assert_eq!(b[0].command, "cm_Rereadsource");
        assert_eq!(b[0].icon, r"C:\tc\wcmicons.dll");
        // Two separators around the skipped button became one; none at the end.
        assert!(b[1].is_separator());
        assert_eq!(b[2].command, "notepad.exe");
        assert_eq!(b[2].icon, "notepad.exe");
        assert_eq!(b[2].tooltip, "Notepad");
        assert_eq!(b[2].show, ShowMode::Minimized);
        assert_eq!(b[3].command, r"cd c:\Users\me");
        assert_eq!(b[3].icon, r"C:\tc\TOTALCMD64.EXE,1");
    }

    #[test]
    fn import_of_other_text_is_empty() {
        let none = |t: &str| import_tc(t, None, &|_| false, &|_| true);
        assert_eq!(none(""), Import::default());
        assert_eq!(none("[Other]\nButtoncount=1\ncmd1=x\n"), Import::default());
        let huge = none("[Buttonbar]\nButtoncount=99999999\ncmd1=a\n");
        assert_eq!(huge.buttons.len(), 1);
        let list = none("[buttonbar]\nbuttoncount=1\ncmd1=a.exe\nparam1=\"%L\"\n");
        assert_eq!((list.buttons.len(), list.skipped), (0, 1));
    }
}
