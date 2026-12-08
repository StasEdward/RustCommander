//! Entry names inside archives: normalized into components and made safe to show and to
//! use as Windows file names. Every format goes through this, so no archive can make us
//! write outside a target folder (zip-slip, absolute paths, drives, `..`), hit a device
//! (CON, NUL, COM1…), an alternate data stream (`:`), or a name Windows trims.

/// Deeper entries are left out: no real archive nests this far, and a hostile one could
/// otherwise exhaust the stack of the code that walks the folder tree.
pub const MAX_DEPTH: usize = 512;

/// Splits `raw` on `/` and `\`, drops empty, `.`, `..` and drive (`C:`) components, and
/// sanitizes the rest. None when nothing is left (the entry is not shown).
pub fn normalize(raw: &str) -> Option<Vec<String>> {
    let parts: Vec<String> = raw
        .split(['/', '\\'])
        .filter(|c| !c.is_empty() && *c != "." && *c != ".." && !is_drive(c))
        .map(sanitize_component)
        .collect();
    (!parts.is_empty() && parts.len() <= MAX_DEPTH).then_some(parts)
}

/// `C:` and similar: a drive letter, never a real name inside an archive.
fn is_drive(c: &str) -> bool {
    let b = c.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Names Windows reserves for devices, with or without an extension.
const DEVICES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Makes one path component a valid, harmless Windows file name.
pub fn sanitize_component(c: &str) -> String {
    let mut out: String = c
        .chars()
        .map(|ch| match ch {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\' => '_',
            ch if (ch as u32) < 0x20 => '_',
            ch => ch,
        })
        .collect();
    // Windows drops trailing dots and spaces, so "x." would name another file.
    let trimmed = out.trim_end_matches(['.', ' ']).len();
    out.truncate(trimmed);
    if out.is_empty() {
        return "_".into();
    }
    let stem_len = out.find('.').unwrap_or(out.len());
    if DEVICES
        .iter()
        .any(|d| d.eq_ignore_ascii_case(&out[..stem_len]))
    {
        out.insert(stem_len, '_');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(parts: &[&str]) -> Option<Vec<String>> {
        Some(parts.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn normalize_refuses_absurd_depth() {
        let deep = "a/".repeat(MAX_DEPTH) + "f";
        assert_eq!(normalize(&deep), None, "deeper than MAX_DEPTH");
        let ok = "a/".repeat(MAX_DEPTH - 1) + "f";
        assert_eq!(normalize(&ok).map(|c| c.len()), Some(MAX_DEPTH));
    }

    #[test]
    fn normalize_strips_traversal_and_roots() {
        assert_eq!(normalize("../../etc/passwd"), v(&["etc", "passwd"]));
        assert_eq!(normalize("/abs/x"), v(&["abs", "x"]));
        assert_eq!(normalize("C:\\w\\x"), v(&["w", "x"]));
        assert_eq!(normalize("a//b/./c"), v(&["a", "b", "c"]));
        assert_eq!(normalize("dir/"), v(&["dir"]));
        assert_eq!(normalize(".."), None);
        assert_eq!(normalize(""), None);
        assert_eq!(normalize("./"), None);
    }

    #[test]
    fn sanitize_component_rules() {
        assert_eq!(sanitize_component("a:b"), "a_b");
        assert_eq!(sanitize_component("a<b>c\"d|e?f*g"), "a_b_c_d_e_f_g");
        assert_eq!(sanitize_component("con"), "con_");
        assert_eq!(sanitize_component("NUL"), "NUL_");
        assert_eq!(sanitize_component("COM1.txt"), "COM1_.txt");
        assert_eq!(sanitize_component("lpt9.tar.gz"), "lpt9_.tar.gz");
        assert_eq!(sanitize_component("console"), "console");
        assert_eq!(sanitize_component("x. "), "x");
        assert_eq!(sanitize_component("..."), "_");
        assert_eq!(sanitize_component("a\u{1}b"), "a_b");
        assert_eq!(sanitize_component("ok name.txt"), "ok name.txt");
        assert_eq!(sanitize_component("Привет.txt"), "Привет.txt");
    }

    #[test]
    fn normalize_sanitizes_each_component() {
        assert_eq!(normalize("a:b/con/x."), v(&["a_b", "con_", "x"]));
    }
}
