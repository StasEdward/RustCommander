//! File name masks for search: `*.rs;*.toml | target*`.
//!
//! - Masks are separated by `;`. Masks after a `|` exclude names.
//! - `*` matches any run of characters, `?` exactly one. Matching ignores case.
//! - A mask without `*` or `?` matches as a substring (`report` = `*report*`), which is
//!   what people expect from a search box. Where masks pick files to act on (F5/F6 "only
//!   files of this type", selecting a group), `MaskSet::parse_names` takes such a mask as
//!   the whole name instead: `log` must not pick `catalog.db`.
//! - `*.*` matches every name, including names without a dot (TC behavior).
//! - An empty include list matches everything.

use crate::sort::fold;

const STAR: u32 = '*' as u32;
const QUESTION: u32 = '?' as u32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mask {
    /// Case-folded pattern units.
    pat: Vec<u32>,
}

impl Mask {
    /// A mask for searching: without `*` or `?` it matches as a substring.
    pub fn new(text: &str) -> Option<Mask> {
        Mask::build(text, true)
    }

    /// A mask for picking names: without `*` or `?` it matches the whole name.
    pub fn name(text: &str) -> Option<Mask> {
        Mask::build(text, false)
    }

    fn build(text: &str, substring: bool) -> Option<Mask> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let text = if text == "*.*" { "*" } else { text };
        let mut pat: Vec<u32> = text.encode_utf16().map(fold).collect();
        if substring && !pat.iter().any(|&c| c == STAR || c == QUESTION) {
            pat.insert(0, STAR);
            pat.push(STAR);
        }
        // Collapse runs of '*' so matching never backtracks over them twice.
        pat.dedup_by(|a, b| *a == STAR && *b == STAR);
        Some(Mask { pat })
    }

    /// Wildcard match of a whole UTF-16 name. Linear in practice: on mismatch it only
    /// backtracks to the last `*`.
    pub fn matches(&self, name: &[u16]) -> bool {
        let p = &self.pat;
        let (mut pi, mut ni) = (0usize, 0usize);
        let mut star: Option<(usize, usize)> = None;
        while ni < name.len() {
            if pi < p.len() && p[pi] == STAR {
                star = Some((pi, ni));
                pi += 1;
            } else if pi < p.len() && (p[pi] == QUESTION || p[pi] == fold(name[ni])) {
                pi += 1;
                ni += 1;
            } else if let Some((sp, sn)) = star {
                pi = sp + 1;
                ni = sn + 1;
                star = Some((sp, sn + 1));
            } else {
                return false;
            }
        }
        p[pi..].iter().all(|&c| c == STAR)
    }

    pub fn is_match_all(&self) -> bool {
        self.pat == [STAR]
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MaskSet {
    pub include: Vec<Mask>,
    pub exclude: Vec<Mask>,
}

impl MaskSet {
    /// Masks for searching (a mask without wildcards is a substring).
    pub fn parse(text: &str) -> MaskSet {
        MaskSet::parse_with(text, Mask::new)
    }

    /// Masks that pick names to act on (a mask without wildcards is the whole name).
    pub fn parse_names(text: &str) -> MaskSet {
        MaskSet::parse_with(text, Mask::name)
    }

    fn parse_with(text: &str, mask: fn(&str) -> Option<Mask>) -> MaskSet {
        let (inc, exc) = match text.split_once('|') {
            Some((a, b)) => (a, b),
            None => (text, ""),
        };
        let list = |s: &str| s.split(';').filter_map(mask).collect::<Vec<_>>();
        let mut include = list(inc);
        if include.iter().any(Mask::is_match_all) {
            include.clear();
        }
        MaskSet {
            include,
            exclude: list(exc),
        }
    }

    pub fn matches(&self, name: &[u16]) -> bool {
        (self.include.is_empty() || self.include.iter().any(|m| m.matches(name)))
            && !self.exclude.iter().any(|m| m.matches(name))
    }

    pub fn is_match_all(&self) -> bool {
        self.include.is_empty() && self.exclude.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn m(mask: &str, name: &str) -> bool {
        MaskSet::parse(mask).matches(&w(name))
    }

    #[test]
    fn wildcards() {
        assert!(m("*.rs", "main.rs"));
        assert!(m("*.RS", "Main.rs"));
        assert!(!m("*.rs", "main.rsx"));
        assert!(m("a?c.txt", "abc.txt"));
        assert!(!m("a?c.txt", "ac.txt"));
        assert!(m("*a*b*c", "xxaxxbxxc"));
        assert!(!m("*a*b*c", "xxaxxbxx"));
        assert!(m("*.*", "Makefile"));
        assert!(m("**.txt", "a.txt"));
    }

    #[test]
    fn substring_without_wildcards() {
        assert!(m("port", "Report-2026.docx"));
        assert!(!m("port", "readme.md"));
    }

    #[test]
    fn names_mode_takes_a_mask_without_wildcards_as_the_whole_name() {
        // F5/F6 "only files of this type" and Num+ select by names, not substrings.
        let n = |mask: &str, name: &str| MaskSet::parse_names(mask).matches(&w(name));
        assert!(n("log", "LOG"));
        assert!(!n("log", "catalog.db"));
        assert!(!n("log", "dialog.rs"));
        assert!(n("a.txt", "A.TXT"));
        assert!(!n("a.txt", "data.txt"));
        assert!(n("*.txt", "data.txt"));
        assert!(n("a?.txt", "ab.txt"));
        assert!(n("*.*", "Makefile"));
        assert!(MaskSet::parse_names("*.*").is_match_all());
        let set = MaskSet::parse_names("*.rs | main.rs");
        assert!(set.matches(&w("lib.rs")));
        assert!(!set.matches(&w("main.rs")));
        assert!(
            set.matches(&w("domain.rs")),
            "the exclusion is a whole name too"
        );
    }

    #[test]
    fn non_ascii_case() {
        assert!(m("ОТЧЁТ*", "отчёт за год.xlsx"));
        assert!(m("*.TXT", "файл.txt"));
    }

    #[test]
    fn lists_and_excludes() {
        let set = MaskSet::parse("*.rs; *.toml | build*;*.bak");
        assert!(set.matches(&w("lib.rs")));
        assert!(set.matches(&w("Cargo.toml")));
        assert!(!set.matches(&w("build.rs")));
        assert!(!set.matches(&w("x.md")));
        assert!(MaskSet::parse("").is_match_all());
        assert!(MaskSet::parse(" * ").is_match_all());
        let only_exclude = MaskSet::parse("|*.tmp");
        assert!(only_exclude.matches(&w("a.txt")));
        assert!(!only_exclude.matches(&w("a.tmp")));
    }
}
