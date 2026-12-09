//! Names the user types for files and folders (rename, F7, the F5/F6 target): checked
//! before anything is created. The copy engine works with `\\?\` paths, which turn off
//! the Win32 name rules: `x.`, `x ` or `con` would be created as typed, and then neither
//! Explorer nor most programs could open or delete them. Archive entry names are made
//! safe separately (`archive::names`).

use crate::path::WPath;

/// Why a name cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameProblem {
    Empty,
    /// `.` or `..`.
    Dots,
    /// A character Windows refuses in names (`\ / : * ? " < > |`, control characters).
    BadCharacter,
    /// A device name (`CON`, `NUL`, `COM1`, ...), with or without an extension.
    Device,
    /// Windows drops a trailing dot or space, so the name would mean another file.
    TrailingDotOrSpace,
    /// Longer than the 255 characters a name may have.
    TooLong,
}

impl std::fmt::Display for NameProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            NameProblem::Empty => "the name is empty",
            NameProblem::Dots => "\".\" and \"..\" are not names",
            NameProblem::BadCharacter => "a name cannot contain \\ / : * ? \" < > |",
            NameProblem::Device => "the name is reserved for a device (CON, NUL, COM1, ...)",
            NameProblem::TrailingDotOrSpace => "a name cannot end with a dot or a space",
            NameProblem::TooLong => "the name is longer than 255 characters",
        })
    }
}

const MAX_NAME: usize = 255;

/// Device names, compared with the part of a name before its first dot.
const DEVICES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM1", "COM2", "COM3", "COM4", "COM5",
    "COM6", "COM7", "COM8", "COM9", "COM¹", "COM²", "COM³", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5",
    "LPT6", "LPT7", "LPT8", "LPT9", "LPT¹", "LPT²", "LPT³",
];

/// Whether `name` (one component, UTF-16) can be created as a file or folder name.
pub fn check_name(name: &[u16]) -> Result<(), NameProblem> {
    const BAD: [u16; 9] = [
        b'\\' as u16,
        b'/' as u16,
        b':' as u16,
        b'*' as u16,
        b'?' as u16,
        b'"' as u16,
        b'<' as u16,
        b'>' as u16,
        b'|' as u16,
    ];
    let (dot, space) = (u16::from(b'.'), u16::from(b' '));
    if name.is_empty() {
        return Err(NameProblem::Empty);
    }
    if name.iter().all(|&c| c == dot) && name.len() <= 2 {
        return Err(NameProblem::Dots);
    }
    if name.iter().any(|&c| c < 0x20 || BAD.contains(&c)) {
        return Err(NameProblem::BadCharacter);
    }
    let stem_end = name.iter().position(|&c| c == dot).unwrap_or(name.len());
    let stem = String::from_utf16_lossy(&name[..stem_end]);
    if DEVICES
        .iter()
        .any(|d| d.to_uppercase() == stem.trim_end().to_uppercase())
    {
        return Err(NameProblem::Device);
    }
    if name.last().is_some_and(|&c| c == dot || c == space) {
        return Err(NameProblem::TrailingDotOrSpace);
    }
    if name.len() > MAX_NAME {
        return Err(NameProblem::TooLong);
    }
    Ok(())
}

/// Checks every component of `path` after its root (`D:\`, `\\srv\share`). Returns the
/// first bad component with its problem.
pub fn check_path(path: &WPath) -> Result<(), (String, NameProblem)> {
    let root = path.root();
    let rest = &path.as_wide()[root.as_wide().len().min(path.as_wide().len())..];
    for part in rest.split(|&c| c == u16::from(b'\\')) {
        if part.is_empty() {
            continue;
        }
        check_name(part).map_err(|p| (String::from_utf16_lossy(part), p))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn check(s: &str) -> Result<(), NameProblem> {
        check_name(&w(s))
    }

    #[test]
    fn ordinary_names_pass() {
        for name in [
            "a.txt",
            "Makefile",
            ".gitignore",
            "a b",
            "отчёт.docx",
            "console",
            "COM10",
            "x..y",
        ] {
            assert_eq!(check(name), Ok(()), "{name}");
        }
    }

    #[test]
    fn names_windows_cannot_handle_are_refused() {
        assert_eq!(check(""), Err(NameProblem::Empty));
        assert_eq!(check("."), Err(NameProblem::Dots));
        assert_eq!(check(".."), Err(NameProblem::Dots));
        assert_eq!(check("dest."), Err(NameProblem::TrailingDotOrSpace));
        assert_eq!(check("backup "), Err(NameProblem::TrailingDotOrSpace));
        for name in [
            "a:b", "a*b", "a?b", "a<b", "a>b", "a|b", "a\"b", "a/b", "a\\b", "a\u{1}b",
        ] {
            assert_eq!(check(name), Err(NameProblem::BadCharacter), "{name:?}");
        }
        for name in [
            "con",
            "CON",
            "nul.txt",
            "Com1",
            "lpt9.tar.gz",
            "aux",
            "PRN.",
            "COM¹",
            "conin$",
            "CONOUT$",
        ] {
            assert_eq!(check(name), Err(NameProblem::Device), "{name}");
        }
        assert_eq!(check(&"a".repeat(255)), Ok(()));
        assert_eq!(check(&"a".repeat(256)), Err(NameProblem::TooLong));
    }

    #[test]
    fn every_component_after_the_root_is_checked() {
        let p = |s: &str| WPath::parse(s).unwrap();
        assert_eq!(check_path(&p(r"D:\backup\2026")), Ok(()));
        assert_eq!(check_path(&p(r"D:\")), Ok(()));
        assert_eq!(check_path(&p(r"\\srv\share\x")), Ok(()));
        assert_eq!(
            check_path(&p(r"D:\x\con\y")),
            Err(("con".to_string(), NameProblem::Device))
        );
        assert_eq!(
            check_path(&p(r"D:\dest.\y")),
            Err(("dest.".to_string(), NameProblem::TrailingDotOrSpace))
        );
    }

    #[test]
    fn problems_say_what_is_wrong() {
        assert!(NameProblem::Device.to_string().contains("device"));
        assert!(NameProblem::TrailingDotOrSpace.to_string().contains("end"));
    }
}
