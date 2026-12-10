//! Pure rules of the copy engine: target parsing, auto-rename, conflict policy.

use super::{ConflictAnswer, OverwriteMode, Target};
use crate::path::WPath;
use crate::sort::starts_with_ignore_case;

const BACKSLASH: u16 = b'\\' as u16;

const ERR_SAME: &str = "source and target folder are the same";
const ERR_INSIDE: &str = "the target is inside the source folder";

fn eq_ignore_case(a: &[u16], b: &[u16]) -> bool {
    a.len() == b.len() && starts_with_ignore_case(a, b)
}

/// True if `path` equals `folder` or lies under it (case-insensitive, per component).
pub fn is_inside(path: &WPath, folder: &WPath) -> bool {
    let (p, f) = (path.as_wide(), folder.as_wide());
    if !starts_with_ignore_case(p, f) {
        return false;
    }
    p.len() == f.len() || f.last() == Some(&BACKSLASH) || p[f.len()] == BACKSLASH
}

/// Expands `%NAME%` in a typed target with `lookup` (the environment), as Explorer and
/// cmd do; an unknown name or a lone `%` stays as typed.
pub fn expand_vars(text: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => match lookup(&after[..end]) {
                Some(value) => {
                    out.push_str(&value);
                    rest = &after[end + 1..];
                }
                None => {
                    out.push('%');
                    rest = after;
                }
            },
            Some(_) => {
                out.push_str("%%");
                rest = &after[1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Decides what the user's target text means. `is_dir` tells whether a path is an existing folder.
pub fn resolve_target(
    input: &str,
    base: &WPath,
    sources: &[WPath],
    is_dir: &dyn Fn(&WPath) -> bool,
) -> Result<Target, String> {
    let trimmed = input.trim();
    let ends_with_sep = trimmed.ends_with('\\') || trimmed.ends_with('/');
    let is_plain_name = !trimmed.is_empty() && !trimmed.contains(['\\', '/', ':']);
    let path = if is_plain_name {
        let name: Vec<u16> = trimmed.encode_utf16().collect();
        base.join(&name)
    } else {
        WPath::parse(trimmed).ok_or_else(|| "invalid target path".to_string())?
    };

    let target = if ends_with_sep || is_dir(&path) {
        Target::Into(path)
    } else if sources.len() == 1 {
        Target::As(path)
    } else if sources.len() > 1 {
        Target::Into(path)
    } else {
        return Err("nothing to copy".to_string());
    };

    // The network and a computer list computers and shares; nothing can go into them.
    if let Target::Into(p) | Target::As(p) = &target
        && p.net_level().is_some()
    {
        return Err("the network or a computer is not a folder: pick one of its shares".into());
    }
    // The engine creates these names through `\\?\`, which would keep `x.`, `x ` or `con`
    // as typed: refuse them here.
    // (On a server other names are fine.)
    if let Target::Into(p) | Target::As(p) = &target
        && !p.is_remote()
        && let Err((name, problem)) = crate::filename::check_path(p)
    {
        return Err(format!("\"{name}\": {problem}"));
    }
    match &target {
        Target::Into(folder) => {
            if eq_ignore_case(folder.as_wide(), base.as_wide()) {
                return Err(ERR_SAME.to_string());
            }
            if sources.iter().any(|s| is_inside(folder, s)) {
                return Err(ERR_INSIDE.to_string());
            }
        }
        Target::Mirror { .. } => {}
        Target::As(full) => {
            if sources
                .iter()
                .any(|s| eq_ignore_case(s.as_wide(), full.as_wide()))
            {
                return Err(ERR_SAME.to_string());
            }
            if sources.iter().any(|s| is_inside(full, s)) {
                return Err(ERR_INSIDE.to_string());
            }
        }
    }
    Ok(target)
}

/// Returns `name (2).ext`, `name (3).ext`, ... until `exists` says the name is free.
/// Folders (and files without an extension) get the counter appended to the whole name.
pub fn auto_rename(name: &[u16], is_dir: bool, exists: &dyn Fn(&[u16]) -> bool) -> Vec<u16> {
    auto_rename_from(name, is_dir, 2, exists).0
}

/// `auto_rename` starting at counter `start`; also returns the counter it used, so a
/// caller naming many duplicates can go on from there instead of probing from 2 again.
pub fn auto_rename_from(
    name: &[u16],
    is_dir: bool,
    start: u32,
    exists: &dyn Fn(&[u16]) -> bool,
) -> (Vec<u16>, u32) {
    let dot = b'.' as u16;
    let split = if is_dir {
        name.len()
    } else {
        match name.iter().rposition(|&c| c == dot) {
            Some(i) if i > 0 => i,
            _ => name.len(),
        }
    };
    let (stem, ext) = name.split_at(split);
    let mut n = start.max(2);
    loop {
        let mut candidate = stem.to_vec();
        candidate.extend(format!(" ({n})").encode_utf16());
        candidate.extend_from_slice(ext);
        if !exists(&candidate) {
            return (candidate, n);
        }
        n += 1;
    }
}

/// What to do with one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Copy,
    Overwrite,
    Skip,
    /// Rename the new item; the caller fills in the name (see [`auto_rename`]).
    Rename(Vec<u16>),
    AskUser,
}

/// Conflict decision for an existing destination, given modification times.
pub fn decide(mode: OverwriteMode, src_mtime: u64, dst_mtime: u64) -> Decision {
    match mode {
        OverwriteMode::Ask => Decision::AskUser,
        OverwriteMode::OverwriteAll => Decision::Overwrite,
        OverwriteMode::SkipAll => Decision::Skip,
        OverwriteMode::OverwriteOlder => {
            if src_mtime > dst_mtime {
                Decision::Overwrite
            } else {
                Decision::Skip
            }
        }
        OverwriteMode::RenameAll => Decision::Rename(Vec::new()),
        OverwriteMode::OverwriteOlderSync => {
            if src_mtime > dst_mtime.saturating_add(crate::compare::TIME_TOLERANCE) {
                Decision::Overwrite
            } else {
                Decision::Skip
            }
        }
    }
}

/// Turns a prompt answer into a decision; the "all" answers update `mode`.
/// `Cancel` yields `Skip`; the caller must check for it before calling.
pub fn apply_answer(mode: &mut OverwriteMode, answer: ConflictAnswer) -> Decision {
    match answer {
        ConflictAnswer::Overwrite => Decision::Overwrite,
        ConflictAnswer::OverwriteAll => {
            *mode = OverwriteMode::OverwriteAll;
            Decision::Overwrite
        }
        ConflictAnswer::Skip | ConflictAnswer::Cancel => Decision::Skip,
        ConflictAnswer::SkipAll => {
            *mode = OverwriteMode::SkipAll;
            Decision::Skip
        }
        ConflictAnswer::OverwriteAllOlder => {
            *mode = OverwriteMode::OverwriteOlder;
            // Needs the item's times: the caller re-runs `decide` with the updated mode.
            Decision::AskUser
        }
        ConflictAnswer::Rename => Decision::Rename(Vec::new()),
        ConflictAnswer::RenameAll => {
            *mode = OverwriteMode::RenameAll;
            Decision::Rename(Vec::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> WPath {
        WPath::parse(s).unwrap()
    }
    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }
    fn no_dirs(_: &WPath) -> bool {
        false
    }

    #[test]
    fn target_names_windows_cannot_handle_are_refused() {
        let src = [p("C:\\a\\f.txt")];
        for t in [
            "D:\\backup \\",
            "D:\\dest.",
            "D:\\x\\con",
            "D:\\x\\nul.txt\\",
            "con",
            "f.",
        ] {
            let r = resolve_target(t, &p("C:\\a"), &src, &no_dirs);
            assert!(r.is_err(), "{t}: {r:?}");
        }
        let r = resolve_target("D:\\x\\con\\", &p("C:\\a"), &src, &no_dirs);
        assert!(r.unwrap_err().contains("\"con\""), "names the component");
    }

    #[test]
    fn the_network_and_a_computer_are_no_target() {
        let src = [p("C:\\a\\f.txt")];
        for t in ["\\\\", "\\\\srv", "\\\\srv\\"] {
            let r = resolve_target(t, &p("C:\\a"), &src, &no_dirs);
            assert!(r.is_err(), "{t}: {r:?}");
        }
        let share = resolve_target("\\\\srv\\c$\\", &p("C:\\a"), &src, &no_dirs);
        assert_eq!(
            share,
            Ok(Target::Into(p("\\\\srv\\c$"))),
            "a share is a folder"
        );
    }

    #[test]
    fn environment_variables_in_the_target_are_expanded() {
        let env = |v: &str| match v.to_uppercase().as_str() {
            "TEMP" => Some(r"C:\Users\me\AppData\Local\Temp".to_string()),
            _ => None,
        };
        assert_eq!(
            expand_vars(r"%TEMP%\x", &env),
            r"C:\Users\me\AppData\Local\Temp\x"
        );
        assert_eq!(
            expand_vars(r"%temp%\x", &env),
            r"C:\Users\me\AppData\Local\Temp\x"
        );
        assert_eq!(expand_vars(r"D:\100%\x", &env), r"D:\100%\x", "a lone %");
        assert_eq!(expand_vars(r"D:\%NOPE%\x", &env), r"D:\%NOPE%\x", "unknown");
        assert_eq!(expand_vars(r"D:\a%%b", &env), r"D:\a%%b");
    }

    #[test]
    fn trailing_backslash_means_into() {
        let r = resolve_target("D:\\x\\", &p("C:\\a"), &[p("C:\\a\\f.txt")], &no_dirs);
        assert_eq!(r, Ok(Target::Into(p("D:\\x"))));
    }

    #[test]
    fn existing_folder_means_into() {
        let d = |x: &WPath| *x == p("D:\\x");
        let r = resolve_target("D:\\x", &p("C:\\a"), &[p("C:\\a\\f.txt")], &d);
        assert_eq!(r, Ok(Target::Into(p("D:\\x"))));
    }

    #[test]
    fn single_full_path_means_as() {
        let r = resolve_target(
            "D:\\x\\new.txt",
            &p("C:\\a"),
            &[p("C:\\a\\f.txt")],
            &no_dirs,
        );
        assert_eq!(r, Ok(Target::As(p("D:\\x\\new.txt"))));
    }

    #[test]
    fn many_sources_missing_path_means_into() {
        let s = [p("C:\\a\\f.txt"), p("C:\\a\\g.txt")];
        let r = resolve_target("D:\\new", &p("C:\\a"), &s, &no_dirs);
        assert_eq!(r, Ok(Target::Into(p("D:\\new"))));
    }

    #[test]
    fn plain_name_single_source_renames_in_base() {
        let r = resolve_target("b.txt", &p("C:\\a"), &[p("C:\\a\\f.txt")], &no_dirs);
        assert_eq!(r, Ok(Target::As(p("C:\\a\\b.txt"))));
    }

    #[test]
    fn same_folder_is_refused() {
        let r = resolve_target("c:\\A\\", &p("C:\\a"), &[p("C:\\a\\f.txt")], &no_dirs);
        assert_eq!(r, Err("source and target folder are the same".to_string()));
    }

    #[test]
    fn target_inside_source_is_refused() {
        let r = resolve_target("C:\\a\\sub\\", &p("C:\\"), &[p("C:\\a")], &no_dirs);
        assert_eq!(r, Err("the target is inside the source folder".to_string()));
        // A sibling that merely shares a prefix is fine.
        let r = resolve_target("C:\\ab\\", &p("C:\\"), &[p("C:\\a")], &no_dirs);
        assert_eq!(r, Ok(Target::Into(p("C:\\ab"))));
    }

    #[test]
    fn auto_rename_counts_up() {
        let taken = [w("a.txt"), w("a (2).txt")];
        let exists = |n: &[u16]| taken.iter().any(|t| t == n);
        assert_eq!(auto_rename(&w("a.txt"), false, &exists), w("a (3).txt"));
        assert_eq!(auto_rename(&w("d"), true, &|_| false), w("d (2)"));
        assert_eq!(auto_rename(&w("v1.2"), true, &|_| false), w("v1.2 (2)"));
    }

    #[test]
    fn sync_overwrites_only_clearly_older_targets() {
        const S: u64 = 10_000_000;
        let m = OverwriteMode::OverwriteOlderSync;
        assert_eq!(decide(m, 103 * S, 100 * S), Decision::Overwrite);
        assert_eq!(decide(m, 101 * S, 100 * S), Decision::Skip, "within 2 s");
        assert_eq!(decide(m, 100 * S, 103 * S), Decision::Skip, "target newer");
    }

    #[test]
    fn overwrite_older_compares_times() {
        assert_eq!(
            decide(OverwriteMode::OverwriteOlder, 2, 1),
            Decision::Overwrite
        );
        assert_eq!(decide(OverwriteMode::OverwriteOlder, 1, 2), Decision::Skip);
        assert_eq!(decide(OverwriteMode::OverwriteOlder, 1, 1), Decision::Skip);
    }

    #[test]
    fn all_answers_update_mode() {
        let mut m = OverwriteMode::Ask;
        assert_eq!(
            apply_answer(&mut m, ConflictAnswer::SkipAll),
            Decision::Skip
        );
        assert_eq!(m, OverwriteMode::SkipAll);
        assert_eq!(
            apply_answer(&mut m, ConflictAnswer::OverwriteAll),
            Decision::Overwrite
        );
        assert_eq!(m, OverwriteMode::OverwriteAll);
        assert_eq!(
            apply_answer(&mut m, ConflictAnswer::RenameAll),
            Decision::Rename(Vec::new())
        );
        assert_eq!(m, OverwriteMode::RenameAll);
        let mut m = OverwriteMode::Ask;
        apply_answer(&mut m, ConflictAnswer::OverwriteAllOlder);
        assert_eq!(m, OverwriteMode::OverwriteOlder);
    }
}
