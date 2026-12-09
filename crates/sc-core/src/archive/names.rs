//! Entry names inside archives: normalized into components and made safe to show and to
//! use as Windows file names. Every format goes through this, so no archive can make us
//! write outside a target folder (zip-slip, absolute paths, drives, `..`), hit a device
//! (CON, NUL, COM1…), an alternate data stream (`:`), or a name Windows trims.

/// Deeper entries are left out: no real archive nests this far, and a hostile one could
/// otherwise exhaust the stack of the code that walks the folder tree.
pub const MAX_DEPTH: usize = 512;

/// The longest path Windows can use, in UTF-16 units (with `\\?\`): a longer inner path
/// could never be extracted, and is left out like a too-deep one.
pub const MAX_PATH_UNITS: usize = 32_767;

/// Splits `raw` on `/` and `\`, drops empty, `.`, `..` and drive (`C:`) components, and
/// sanitizes the rest. None when nothing is left, or the path is deeper than `MAX_DEPTH`
/// or longer than `MAX_PATH_UNITS` (the entry is not shown).
pub fn normalize(raw: &str) -> Option<Vec<String>> {
    let parts: Vec<String> = raw
        .split(['/', '\\'])
        .filter(|c| !c.is_empty() && *c != "." && *c != ".." && !is_drive(c))
        .map(sanitize_component)
        .collect();
    if parts.is_empty() || parts.len() > MAX_DEPTH {
        return None;
    }
    // Joined with `\`, in UTF-16 units.
    let units: usize = parts
        .iter()
        .map(|p| p.encode_utf16().count())
        .sum::<usize>()
        + parts.len()
        - 1;
    (units <= MAX_PATH_UNITS).then_some(parts)
}

/// `C:` and similar: a drive letter, never a real name inside an archive.
pub(crate) fn is_drive(c: &str) -> bool {
    let b = c.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Names Windows reserves for devices, with or without an extension: the superscript
/// digits ¹ ² ³ count as digits there, and the console has names of its own.
const DEVICES: &[&str] = &[
    "CON",
    "PRN",
    "AUX",
    "NUL",
    "COM0",
    "COM1",
    "COM2",
    "COM3",
    "COM4",
    "COM5",
    "COM6",
    "COM7",
    "COM8",
    "COM9",
    "COM\u{b9}",
    "COM\u{b2}",
    "COM\u{b3}",
    "LPT0",
    "LPT1",
    "LPT2",
    "LPT3",
    "LPT4",
    "LPT5",
    "LPT6",
    "LPT7",
    "LPT8",
    "LPT9",
    "LPT\u{b9}",
    "LPT\u{b2}",
    "LPT\u{b3}",
    "CONIN$",
    "CONOUT$",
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
    // The part before the first dot, without the spaces Windows trims there (`NUL .txt`
    // is the device NUL too).
    let stem_len = out[..out.find('.').unwrap_or(out.len())]
        .trim_end_matches(' ')
        .len();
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
    fn normalize_refuses_paths_longer_than_windows_allows() {
        // 32,767 UTF-16 units joined with `\`: the longest path Windows has.
        let part = "n".repeat(255);
        let parts = MAX_PATH_UNITS / 256; // 127 components of 255 + separators
        let fits = vec![part.as_str(); parts].join("/");
        assert_eq!(normalize(&fits).map(|c| c.len()), Some(parts));
        let over = format!("{fits}/{}", "x".repeat(MAX_PATH_UNITS - parts * 256 + 1));
        assert_eq!(normalize(&over), None, "one unit too long");
        let exact = format!("{fits}/{}", "x".repeat(MAX_PATH_UNITS - parts * 256));
        assert!(normalize(&exact).is_some(), "exactly the limit");
        // One huge component is too long as well, and counts in UTF-16 units.
        assert_eq!(normalize(&"\u{1F600}".repeat(MAX_PATH_UNITS / 2 + 1)), None);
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
    fn device_names_windows_still_sees_through_spaces_superscripts_and_console_names() {
        // Windows trims spaces before the extension: `NUL .txt` is the device NUL.
        assert_eq!(sanitize_component("NUL .txt"), "NUL_ .txt");
        assert_eq!(sanitize_component("con  .tar.gz"), "con_  .tar.gz");
        // COM¹ … LPT³ and COM0/LPT0 are devices too.
        assert_eq!(sanitize_component("COM\u{b9}"), "COM\u{b9}_");
        assert_eq!(sanitize_component("lpt\u{b2}.log"), "lpt\u{b2}_.log");
        assert_eq!(sanitize_component("COM\u{b3}.txt"), "COM\u{b3}_.txt");
        assert_eq!(sanitize_component("com0"), "com0_");
        assert_eq!(sanitize_component("LPT0.x"), "LPT0_.x");
        // The console's own names.
        assert_eq!(sanitize_component("CONIN$"), "CONIN$_");
        assert_eq!(sanitize_component("conout$.txt"), "conout$_.txt");
        // Not devices.
        assert_eq!(sanitize_component("NULL.txt"), "NULL.txt");
        assert_eq!(sanitize_component("COM10"), "COM10");
        assert_eq!(sanitize_component("a NUL.txt"), "a NUL.txt");
    }

    #[test]
    fn normalize_sanitizes_each_component() {
        assert_eq!(normalize("a:b/con/x."), v(&["a_b", "con_", "x"]));
    }
}
