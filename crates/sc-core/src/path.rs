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
/// What a place on an SSH server begins with: `\\sftp:`.
const REMOTE: [u16; 7] = [
    BACKSLASH,
    BACKSLASH,
    b's' as u16,
    b'f' as u16,
    b't' as u16,
    b'p' as u16,
    COLON,
];

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WPath(Vec<u16>);

/// The network places a panel can show besides folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetLevel {
    /// `\\`: the computers of the network.
    Network,
    /// `\\server`: the shares of a computer.
    Computer,
}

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

/// Takes `nas:/home/me`, a place on a server as the user sees it, apart into the server's
/// name and the path. Not `C:/x` (a drive) nor `https://x` (a link).
fn remote_text(s: &[u16]) -> Option<(&[u16], &[u16])> {
    let colon = s.iter().position(|&c| c == COLON)?;
    let (key, rest) = (&s[..colon], &s[colon + 1..]);
    let link = rest.starts_with(&[SLASH, SLASH]);
    (key.len() >= 2
        && !key.iter().any(|&c| is_sep(c))
        && rest.first().is_some_and(|&c| is_sep(c))
        && !link)
        .then_some((key, rest))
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
            if let Some((key, rest)) = remote_text(s).filter(|_| !unc_from_prefix) {
                let mut root = REMOTE.to_vec();
                root.extend_from_slice(key);
                root.extend(r"\root".encode_utf16());
                (root, rest)
            } else if unc_from_prefix || (s.len() >= 2 && is_sep(s[0]) && is_sep(s[1])) {
                // UNC: \\server\share[\...]
                let body = if unc_from_prefix { s } else { &s[2..] };
                let mut parts = body.split(|&c| is_sep(c)).filter(|p| !p.is_empty());
                // The network itself, and a computer without a share: places to list,
                // not folders (see `net_level`).
                let Some(server) = parts.next() else {
                    return Some(WPath(vec![BACKSLASH, BACKSLASH]));
                };
                let Some(share) = parts.next() else {
                    let mut computer = vec![BACKSLASH, BACKSLASH];
                    computer.extend_from_slice(server);
                    return Some(WPath(computer));
                };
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

    /// The network (`\\`).
    pub fn network() -> WPath {
        WPath(vec![BACKSLASH, BACKSLASH])
    }

    /// A place on an SSH server (see `remote`): not a folder Windows knows. Its first part
    /// holds a `:`, which no computer's name can, so that a Windows function it is given by
    /// mistake fails at once.
    pub fn is_remote(&self) -> bool {
        self.0.starts_with(&REMOTE)
    }

    /// For the network (`\\`) and a computer (`\\server`): which of them. These
    /// list computers and shares; they are not folders, and no file operation takes them.
    pub fn net_level(&self) -> Option<NetLevel> {
        if !self.is_unc() || self.0[2..].contains(&BACKSLASH) {
            return None;
        }
        Some(if self.0.len() == 2 {
            NetLevel::Network
        } else {
            NetLevel::Computer
        })
    }

    /// Drive root (`C:\`), UNC share root (`\\server\share`), or a network place
    /// (`\\`, `\\server`), which has nothing above it either for file operations.
    pub fn is_root(&self) -> bool {
        if self.is_unc() {
            self.0[2..].iter().filter(|&&c| c == BACKSLASH).count() <= 1
        } else {
            self.0.len() == 3
        }
    }

    /// Where "up" goes in a panel, with the name to put the cursor on: the parent folder,
    /// and above a share root its computer, above a computer the network. File operations
    /// use `parent`, which stops at the share.
    pub fn up(&self) -> Option<(WPath, Vec<u16>)> {
        if self.is_remote() {
            return self.parent();
        }
        match self.net_level() {
            Some(NetLevel::Network) => None,
            Some(NetLevel::Computer) => Some((WPath::network(), self.0[2..].to_vec())),
            None if self.is_unc() && self.is_root() => {
                let pos = self.0.iter().rposition(|&c| c == BACKSLASH)?;
                Some((WPath(self.0[..pos].to_vec()), self.0[pos + 1..].to_vec()))
            }
            None => self.parent(),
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
        // Sized exactly: a clone and a push would double the capacity, and these paths are
        // kept by the thousand (copy plans, search hits).
        let sep = self.0.last() != Some(&BACKSLASH);
        let mut out = Vec::with_capacity(self.0.len() + usize::from(sep) + name.len());
        out.extend_from_slice(&self.0);
        if sep {
            out.push(BACKSLASH);
        }
        out.extend_from_slice(name);
        WPath(out)
    }

    /// Full path with the `\\?\` prefix, NUL-terminated, for file APIs.
    pub fn to_extended(&self) -> Vec<u16> {
        // One allocation of the final size: this runs before every file API call.
        let (prefix, rest) = if self.is_unc() {
            (r"\\?\UNC", &self.0[1..]) // keep one leading backslash
        } else {
            (r"\\?\", &self.0[..])
        };
        let mut out = Vec::with_capacity(prefix.len() + rest.len() + 1);
        out.extend(prefix.encode_utf16());
        out.extend_from_slice(rest);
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
        match crate::remote::place_text(self) {
            Some(text) => f.write_str(&text),
            None => f.write_str(&self.to_string_lossy()),
        }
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
    fn the_network_and_a_computer_are_paths_of_their_own() {
        assert_eq!(p(r"\\").net_level(), Some(NetLevel::Network));
        assert_eq!(p(r"\\").to_string(), r"\\");
        assert_eq!(p(r"\\srv").net_level(), Some(NetLevel::Computer));
        assert_eq!(p(r"\\10.20.150.22\").to_string(), r"\\10.20.150.22");
        assert_eq!(p(r"//srv").to_string(), r"\\srv");
        assert_eq!(p(r"\\srv\share").net_level(), None);
        assert_eq!(p(r"C:\x").net_level(), None);
        assert_eq!(WPath::network(), p(r"\\"));
        // Roots: nothing above them for file operations.
        assert!(p(r"\\").is_root() && p(r"\\srv").is_root());
        assert_eq!(p(r"\\srv").parent(), None);
        assert_eq!(p(r"\\srv").root(), p(r"\\srv"));
        // Entering: the network → a computer → one of its shares.
        assert_eq!(p(r"\\").join(&w("srv")), p(r"\\srv"));
        assert_eq!(p(r"\\srv").join(&w("c$")), p(r"\\srv\c$"));
    }

    #[test]
    fn up_climbs_from_a_share_to_its_computer_and_the_network() {
        assert_eq!(p(r"C:\x\y").up(), Some((p(r"C:\x"), w("y"))));
        assert_eq!(p(r"C:\").up(), None);
        assert_eq!(
            p(r"\\srv\c$\Windows").up(),
            Some((p(r"\\srv\c$"), w("Windows")))
        );
        assert_eq!(p(r"\\srv\c$").up(), Some((p(r"\\srv"), w("c$"))));
        assert_eq!(p(r"\\srv").up(), Some((p(r"\\"), w("srv"))));
        assert_eq!(p(r"\\").up(), None);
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
        // `\\srv` is a computer now (see `net_level`), not a relative path.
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
    fn joined_paths_carry_no_spare_capacity() {
        for (dir, name) in [
            (r"C:\some\folder", "file.txt"),
            (r"C:\", "x"),
            (r"\\s\sh", "x"),
        ] {
            let joined = p(dir).join(&w(name));
            assert_eq!(joined.0.capacity(), joined.0.len(), "{dir} + {name}");
        }
        for path in [r"C:\some\folder", r"\\s\sh\d"] {
            let ext = p(path).to_extended();
            assert_eq!(ext.capacity(), ext.len(), "{path}");
        }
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
