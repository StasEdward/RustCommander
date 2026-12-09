//! Windows path handling on raw UTF-16, independent of the host OS so it is unit-testable.
//!
//! A `WPath` is always kept in normalized display form:
//! - drive root: `C:\`; other drive paths: `C:\dir\sub` (no trailing backslash)
//! - UNC share root: `\\server\share`; deeper: `\\server\share\dir`
//!
//! The `\\?\` prefix is only added when a path is handed to a file API
//! (see [`WPath::to_search_pattern`]), so paths longer than MAX_PATH work.

const BACKSLASH: u16 = b'\\' as u16;
const SLASH: u16 = b'/' as u16;
const COLON: u16 = b':' as u16;
const DOT: u16 = b'.' as u16;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WPath(Vec<u16>);

fn is_sep(c: u16) -> bool {
    c == BACKSLASH || c == SLASH
}

fn is_drive_letter(c: u16) -> bool {
    (b'A' as u16..=b'Z' as u16).contains(&c) || (b'a' as u16..=b'z' as u16).contains(&c)
}

fn to_upper_ascii(c: u16) -> u16 {
    if (b'a' as u16..=b'z' as u16).contains(&c) {
        c - 32
    } else {
        c
    }
}

impl WPath {
    /// Parses and normalizes user input such as `c:`, `C:/Users/../Windows`, `\\srv\share\`.
    /// Returns `None` for relative or otherwise unsupported paths.
    pub fn parse(input: &str) -> Option<Self> {
        let wide: Vec<u16> = input.trim().encode_utf16().collect();
        Self::parse_wide(&wide)
    }

    pub fn parse_wide(input: &[u16]) -> Option<Self> {
        // Strip a \\?\ prefix the user may have typed; we add it back ourselves.
        let mut s: &[u16] = input;
        let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
        let unc_prefix: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
        let mut unc_from_prefix = false;
        if s.len() >= unc_prefix.len()
            && s[..unc_prefix.len()]
                .iter()
                .zip(&unc_prefix)
                .all(|(a, b)| to_upper_ascii(*a) == *b)
        {
            s = &s[unc_prefix.len()..];
            unc_from_prefix = true;
        } else if s.starts_with(&prefix) {
            s = &s[prefix.len()..];
        }

        let (root, rest): (Vec<u16>, &[u16]) =
            if unc_from_prefix || (s.len() >= 2 && is_sep(s[0]) && is_sep(s[1])) {
                // UNC: \\server\share[\...]
                let body = if unc_from_prefix { s } else { &s[2..] };
                let mut parts = body.split(|&c| is_sep(c)).filter(|p| !p.is_empty());
                let server = parts.next()?;
                let share = parts.next()?;
                let mut root = vec![BACKSLASH, BACKSLASH];
                root.extend_from_slice(server);
                root.push(BACKSLASH);
                root.extend_from_slice(share);
                // Remainder after "server<seps>share".
                let skip_part = |from: usize| {
                    let mut i = from;
                    while i < body.len() && is_sep(body[i]) {
                        i += 1;
                    }
                    while i < body.len() && !is_sep(body[i]) {
                        i += 1;
                    }
                    i
                };
                let consumed = skip_part(skip_part(0));
                (root, &body[consumed..])
            } else if s.len() >= 2 && is_drive_letter(s[0]) && s[1] == COLON {
                if s.len() > 2 && !is_sep(s[2]) {
                    return None; // "C:foo" is drive-relative: unsupported
                }
                (vec![to_upper_ascii(s[0]), COLON], &s[2..])
            } else {
                return None;
            };

        // Normalize the remaining components: drop empty and ".", resolve "..".
        let mut comps: Vec<&[u16]> = Vec::new();
        for part in rest.split(|&c| is_sep(c)) {
            if part.is_empty() || part == [DOT] {
                continue;
            }
            if part == [DOT, DOT] {
                comps.pop();
                continue;
            }
            comps.push(part);
        }
        let mut out = root;
        let is_unc = out.starts_with(&[BACKSLASH, BACKSLASH]);
        if comps.is_empty() {
            if !is_unc {
                out.push(BACKSLASH);
            }
        } else {
            for c in comps {
                out.push(BACKSLASH);
                out.extend_from_slice(c);
            }
        }
        Some(WPath(out))
    }

    pub fn as_wide(&self) -> &[u16] {
        &self.0
    }

    pub fn to_string_lossy(&self) -> String {
        String::from_utf16_lossy(&self.0)
    }

    fn is_unc(&self) -> bool {
        self.0.starts_with(&[BACKSLASH, BACKSLASH])
    }

    /// Drive root (`C:\`) or UNC share root (`\\server\share`).
    pub fn is_root(&self) -> bool {
        if self.is_unc() {
            self.0[2..].iter().filter(|&&c| c == BACKSLASH).count() == 1
        } else {
            self.0.len() == 3
        }
    }

    /// The root of this path: `C:\` or `\\server\share`.
    pub fn root(&self) -> WPath {
        if self.is_unc() {
            let mut seps = 0;
            for (i, &c) in self.0.iter().enumerate().skip(2) {
                if c == BACKSLASH {
                    seps += 1;
                    if seps == 2 {
                        return WPath(self.0[..i].to_vec());
                    }
                }
            }
            self.clone()
        } else {
            WPath(self.0[..3].to_vec())
        }
    }

    /// Parent path and the name of the last component, or `None` at a root.
    pub fn parent(&self) -> Option<(WPath, Vec<u16>)> {
        if self.is_root() {
            return None;
        }
        let pos = self.0.iter().rposition(|&c| c == BACKSLASH)?;
        let name = self.0[pos + 1..].to_vec();
        let mut parent = self.0[..pos].to_vec();
        if !self.is_unc() && parent.len() == 2 {
            parent.push(BACKSLASH); // "C:" -> "C:\"
        }
        Some((WPath(parent), name))
    }

    /// Appends one component (a file or directory name, no separators).
    pub fn join(&self, name: &[u16]) -> WPath {
        let mut out = self.0.clone();
        if out.last() != Some(&BACKSLASH) {
            out.push(BACKSLASH);
        }
        out.extend_from_slice(name);
        WPath(out)
    }

    /// Full path with the `\\?\` prefix, NUL-terminated, for file APIs.
    pub fn to_extended(&self) -> Vec<u16> {
        let mut out: Vec<u16> = if self.is_unc() {
            let mut v: Vec<u16> = r"\\?\UNC".encode_utf16().collect();
            v.extend_from_slice(&self.0[1..]); // keep one leading backslash
            v
        } else {
            let mut v: Vec<u16> = r"\\?\".encode_utf16().collect();
            v.extend_from_slice(&self.0);
            v
        };
        out.push(0);
        out
    }

    /// The `\\?\` form as an `OsString`, for `std::fs`: unlike `to_string_lossy`, it keeps
    /// unpaired surrogates, a trailing dot or space, and paths beyond `MAX_PATH`.
    #[cfg(windows)]
    pub fn to_extended_os(&self) -> std::ffi::OsString {
        use std::os::windows::ffi::OsStringExt;
        let ext = self.to_extended();
        std::ffi::OsString::from_wide(&ext[..ext.len() - 1])
    }

    /// `\\?\<path>\*`, NUL-terminated: the pattern for listing this directory.
    pub fn to_search_pattern(&self) -> Vec<u16> {
        let mut out = self.to_extended();
        out.pop(); // NUL
        if out.last() != Some(&BACKSLASH) {
            out.push(BACKSLASH);
        }
        out.push(b'*' as u16);
        out.push(0);
        out
    }

    /// Display form, NUL-terminated, for ShellExecute and similar shell APIs only. Windows
    /// normalizes it (a trailing dot or space is dropped) and limits it to `MAX_PATH`: file
    /// system calls take `to_extended` instead.
    pub fn to_shell_display_nul(&self) -> Vec<u16> {
        let mut v = self.0.clone();
        v.push(0);
        v
    }
}

impl std::fmt::Display for WPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_string_lossy())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> WPath {
        WPath::parse(s).unwrap_or_else(|| panic!("parse failed: {s}"))
    }

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn parse_normalizes() {
        assert_eq!(p("c:").to_string(), r"C:\");
        assert_eq!(p(r"c:\").to_string(), r"C:\");
        assert_eq!(p("C:/Users//x/").to_string(), r"C:\Users\x");
        assert_eq!(p(r"C:\a\.\b\..\c").to_string(), r"C:\a\c");
        assert_eq!(p(r"C:\..\..").to_string(), r"C:\");
        assert_eq!(p(r"\\srv\share\").to_string(), r"\\srv\share");
        assert_eq!(p(r"\\srv\share\dir\..\x").to_string(), r"\\srv\share\x");
        assert_eq!(p(r"\\?\C:\Windows").to_string(), r"C:\Windows");
        assert_eq!(p(r"\\?\UNC\srv\share\d").to_string(), r"\\srv\share\d");
    }

    #[test]
    fn parse_rejects_relative() {
        assert!(WPath::parse("foo").is_none());
        assert!(WPath::parse(r"\foo").is_none());
        assert!(WPath::parse("C:foo").is_none());
        assert!(WPath::parse(r"\\srv").is_none());
        assert!(WPath::parse("").is_none());
    }

    #[test]
    fn roots_and_parents() {
        assert!(p(r"C:\").is_root());
        assert!(!p(r"C:\a").is_root());
        assert!(p(r"\\s\sh").is_root());
        assert!(!p(r"\\s\sh\a").is_root());
        assert_eq!(p(r"C:\").parent(), None);
        assert_eq!(p(r"C:\a").parent(), Some((p(r"C:\"), w("a"))));
        assert_eq!(p(r"C:\a\b").parent(), Some((p(r"C:\a"), w("b"))));
        assert_eq!(p(r"\\s\sh\a").parent(), Some((p(r"\\s\sh"), w("a"))));
        assert_eq!(p(r"\\s\sh").parent(), None);
        assert_eq!(p(r"C:\a\b").root(), p(r"C:\"));
        assert_eq!(p(r"\\s\sh\a\b").root(), p(r"\\s\sh"));
    }

    #[test]
    fn join_and_extended() {
        assert_eq!(p(r"C:\").join(&w("x")).to_string(), r"C:\x");
        assert_eq!(p(r"C:\a").join(&w("x")).to_string(), r"C:\a\x");
        assert_eq!(p(r"\\s\sh").join(&w("x")).to_string(), r"\\s\sh\x");
        let pat = p(r"C:\a").to_search_pattern();
        assert_eq!(String::from_utf16_lossy(&pat), "\\\\?\\C:\\a\\*\0");
        let pat = p(r"C:\").to_search_pattern();
        assert_eq!(String::from_utf16_lossy(&pat), "\\\\?\\C:\\*\0");
        let pat = p(r"\\s\sh\d").to_search_pattern();
        assert_eq!(String::from_utf16_lossy(&pat), "\\\\?\\UNC\\s\\sh\\d\\*\0");
    }

    #[test]
    fn long_paths_survive() {
        let long = format!(r"C:\{}", vec!["d".repeat(100); 5].join(r"\"));
        assert!(long.len() > 260);
        let path = p(&long);
        assert_eq!(path.to_string(), long);
        let (parent, name) = path.parent().unwrap();
        assert_eq!(name, w(&"d".repeat(100)));
        assert_eq!(parent.join(&name), path);
    }
}
