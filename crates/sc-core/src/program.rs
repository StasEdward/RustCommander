//! Finding the program to start for a name (F4's editor, the consoles of F11/F12, the
//! command line), never in the folder being browsed.
//!
//! `ShellExecute` given a bare name such as `notepad.exe` and a working folder looks in
//! that folder first: a file of that name in a browsed folder (an unpacked archive, a
//! USB stick, a share) would start instead of the real program. So a bare name is looked
//! up here in the folders given (the system folders and the absolute folders of `PATH`)
//! and started by its full path. Only a name with a folder part (`.\tool`, `bin\x.exe`)
//! is taken relative to the panel's folder: that one was asked for.

use crate::command::resolve_dir;
use crate::path::WPath;

/// What `PATHEXT` holds when it is not set.
const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

/// The extensions a program name is tried with, upper-case, from a `PATHEXT` value.
pub fn extensions(pathext: Option<&str>) -> Vec<String> {
    let list = |v: &str| -> Vec<String> {
        v.split(';')
            .map(|e| e.trim().to_uppercase())
            .filter(|e| e.starts_with('.') && e.len() > 1)
            .collect()
    };
    match pathext.map(list) {
        Some(v) if !v.is_empty() => v,
        _ => list(DEFAULT_PATHEXT),
    }
}

/// The absolute folders of a `PATH` value, in order. Relative entries (`.`, `bin`) are
/// dropped: they would be taken from the current folder.
pub fn path_folders(path: &str) -> Vec<WPath> {
    path.split(';')
        .map(|f| f.trim().trim_matches('"').trim())
        .filter(|f| !f.is_empty())
        .filter_map(WPath::parse)
        .collect()
}

/// The program file `path` names: itself when its name has an extension, then with each
/// of `exts` added, like cmd. Folders do not count (`is_file`).
fn with_extension(
    path: &WPath,
    exts: &[String],
    is_file: &dyn Fn(&WPath) -> bool,
) -> Option<WPath> {
    let (_, name) = path.parent()?;
    if name.contains(&u16::from(b'.')) && is_file(path) {
        return Some(path.clone());
    }
    exts.iter()
        .filter_map(|e| WPath::parse(&format!("{path}{}", e.to_lowercase())))
        .find(|p| is_file(p))
}

/// The program to start for `name`, by its full path:
/// - a bare name (`notepad.exe`, `pwsh`): the first of `folders` that has it, else its
///   App Paths entry (`app_path`, asked with the name's extension). Never `base`.
/// - a name with a folder part (`.\tool`, `bin\x.exe`, `\x`): relative to `base` (the
///   panel's folder), if there is one.
/// - a full path: itself, with an extension added if that finds the file.
///
/// None when a bare or relative name is found nowhere. `is_file` must be false for folders.
pub fn locate(
    name: &str,
    base: Option<&WPath>,
    folders: &[WPath],
    exts: &[String],
    is_file: &dyn Fn(&WPath) -> bool,
    app_path: &dyn Fn(&str) -> Option<WPath>,
) -> Option<WPath> {
    let name = name.trim().trim_matches('"').trim();
    if name.is_empty() {
        return None;
    }
    if let Some(full) = WPath::parse(name).filter(|p| !p.is_remote()) {
        return Some(with_extension(&full, exts, is_file).unwrap_or(full));
    }
    if name.contains(['\\', '/', ':']) {
        return with_extension(&resolve_dir(base?, name)?, exts, is_file);
    }
    let wide: Vec<u16> = name.encode_utf16().collect();
    if let Some(found) = folders
        .iter()
        .find_map(|f| with_extension(&f.join(&wide), exts, is_file))
    {
        return Some(found);
    }
    let registered = if name.contains('.') {
        app_path(name)
    } else {
        app_path(&format!("{name}.exe"))
    };
    registered.filter(|p| is_file(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn p(s: &str) -> WPath {
        WPath::parse(s).unwrap()
    }

    /// A file system holding exactly `files` (compared without regard to case).
    fn files(files: &[&str]) -> impl Fn(&WPath) -> bool {
        let set: HashSet<String> = files.iter().map(|f| f.to_uppercase()).collect();
        move |w: &WPath| set.contains(&w.to_string().to_uppercase())
    }

    fn exts() -> Vec<String> {
        extensions(None)
    }

    fn no_app_paths(_: &str) -> Option<WPath> {
        None
    }

    #[test]
    fn pathext_default_and_own() {
        assert_eq!(extensions(None), [".COM", ".EXE", ".BAT", ".CMD"]);
        assert_eq!(extensions(Some(" .exe ; ;.PS1;")), [".EXE", ".PS1"]);
        assert_eq!(extensions(Some("")), [".COM", ".EXE", ".BAT", ".CMD"]);
    }

    #[test]
    fn path_keeps_only_absolute_folders() {
        assert_eq!(
            path_folders(r#"C:\Windows\system32;.;bin;"C:\Program Files\Git\cmd";;\\srv\tools\"#),
            [
                p(r"C:\Windows\system32"),
                p(r"C:\Program Files\Git\cmd"),
                p(r"\\srv\tools"),
            ]
        );
    }

    #[test]
    fn bare_name_is_never_taken_from_the_panel_folder() {
        let fs = files(&[r"D:\stick\notepad.exe", r"C:\Windows\System32\notepad.exe"]);
        let folders = [p(r"C:\Windows\System32")];
        let base = p(r"D:\stick");
        for name in ["notepad.exe", "notepad", "NOTEPAD.EXE", " notepad.exe "] {
            let found = locate(name, Some(&base), &folders, &exts(), &fs, &no_app_paths);
            assert_eq!(
                found.map(|w| w.to_string().to_uppercase()),
                Some(r"C:\WINDOWS\SYSTEM32\NOTEPAD.EXE".to_string()),
                "{name}"
            );
        }
        // Found nowhere else: not started from the panel folder either.
        let only_here = files(&[r"D:\stick\pwsh.exe"]);
        assert_eq!(
            locate(
                "pwsh.exe",
                Some(&base),
                &folders,
                &exts(),
                &only_here,
                &no_app_paths
            ),
            None
        );
    }

    #[test]
    fn bare_name_in_folder_order_then_app_paths() {
        let fs = files(&[r"C:\a\tool.cmd", r"C:\b\tool.exe", r"C:\apps\wide.exe"]);
        let folders = [p(r"C:\a"), p(r"C:\b")];
        assert_eq!(
            locate("tool", None, &folders, &exts(), &fs, &no_app_paths),
            Some(p(r"C:\a\tool.cmd")),
            "the first folder that has it, like cmd"
        );
        let app_paths = |name: &str| (name == "wide.exe").then(|| p(r"C:\apps\wide.exe"));
        assert_eq!(
            locate("wide", None, &folders, &exts(), &fs, &app_paths),
            Some(p(r"C:\apps\wide.exe")),
            "registered under App Paths with its extension"
        );
        let gone = |_: &str| Some(p(r"C:\apps\gone.exe"));
        assert_eq!(
            locate("gone.exe", None, &folders, &exts(), &fs, &gone),
            None,
            "an App Paths entry whose file is missing"
        );
    }

    #[test]
    fn name_with_a_folder_part_is_relative_to_the_panel_folder() {
        let fs = files(&[r"D:\work\tool.exe", r"D:\work\bin\x.bat"]);
        let base = p(r"D:\work");
        let at =
            |name: &str, base: Option<&WPath>| locate(name, base, &[], &exts(), &fs, &no_app_paths);
        assert_eq!(at(r".\tool", Some(&base)), Some(p(r"D:\work\tool.exe")));
        assert_eq!(at(r".\tool.exe", Some(&base)), Some(p(r"D:\work\tool.exe")));
        assert_eq!(at(r"bin\x", Some(&base)), Some(p(r"D:\work\bin\x.bat")));
        assert_eq!(at("bin/x.bat", Some(&base)), Some(p(r"D:\work\bin\x.bat")));
        assert_eq!(at(r".\missing", Some(&base)), None);
        // A folder is not a program.
        let with_dir = files(&[r"D:\work\git"]);
        let is_file = |w: &WPath| with_dir(w) && !w.to_string().ends_with("git");
        assert_eq!(
            locate(r".\git", Some(&base), &[], &exts(), &is_file, &no_app_paths),
            None
        );
        // Without a folder to be relative to (the configured editor), nothing.
        assert_eq!(at(r".\tool", None), None);
    }

    #[test]
    fn absolute_name_is_used_as_given() {
        let fs = files(&[r"C:\Tools\ed.exe"]);
        let at = |name: &str| locate(name, None, &[], &exts(), &fs, &no_app_paths);
        assert_eq!(at(r"C:\Tools\ed.exe"), Some(p(r"C:\Tools\ed.exe")));
        assert_eq!(at(r"C:\Tools\ed"), Some(p(r"C:\Tools\ed.exe")));
        assert_eq!(
            at(r#""C:\Tools\ed.exe""#),
            Some(p(r"C:\Tools\ed.exe")),
            "quoted, as in the settings"
        );
        assert_eq!(
            at(r"C:\Other\x.exe"),
            Some(p(r"C:\Other\x.exe")),
            "not found: Windows says so when it is started"
        );
    }
}
