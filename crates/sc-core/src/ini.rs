//! Minimal INI reader/writer that keeps section and key order.
//!
//! Format: `[Section]` headers, `key=value` lines, `;` or `#` comments.
//! Keys and sections are matched case-insensitively, as in classic Windows INI files.
//! Comments are not preserved on write; the settings file is owned by the app.
//!
//! Values are escaped on write so that any string reads back unchanged: a folder name
//! from a volume written by another OS may hold a line break, which would otherwise start
//! a new line in the file and could add a section or a key such as `Editor`. Escapes are
//! `%XX` (a UTF-8 byte in hex) and are used only for what would not survive as is: control
//! characters (CR, LF, tab, ...), whitespace at either end of the value (lines are
//! trimmed), and a `%` followed by two hex digits. Everything else, including backslashes
//! and other `%` signs (`%ProgramFiles%`), is written as it is, so hand-edited files and
//! files written before escaping read the same, except a literal `%XX` there, which now
//! reads as the byte it names. Section names and keys come from the app and are not
//! escaped.
//!
//! Sections and keys are indexed in hash maps, so parsing is linear in the file size even
//! for a hostile file with many thousands of keys.

use std::borrow::Cow;
use std::collections::HashMap;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Ini {
    sections: Vec<Section>,
    /// Lowercased section name -> index in `sections`.
    index: HashMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Section {
    name: String,
    entries: Vec<(String, String)>,
    /// Lowercased key -> index in `entries`.
    index: HashMap<String, usize>,
}

/// The lookup form of a section name or key: matching ignores ASCII case.
fn fold(name: &str) -> String {
    name.to_ascii_lowercase()
}

/// `value` as written to the file; see the module docs.
fn escape(value: &str) -> Cow<'_, str> {
    let chars: Vec<char> = value.chars().collect();
    let first = chars.iter().position(|c| !c.is_whitespace());
    let last = chars.iter().rposition(|c| !c.is_whitespace());
    let hex2 = |i: usize| {
        chars.get(i + 1).is_some_and(char::is_ascii_hexdigit)
            && chars.get(i + 2).is_some_and(char::is_ascii_hexdigit)
    };
    let needs = |i: usize, c: char| {
        c.is_control()
            || (c.is_whitespace() && first.is_none_or(|f| i < f || last.is_some_and(|l| i > l)))
            || (c == '%' && hex2(i))
    };
    if !chars.iter().enumerate().any(|(i, &c)| needs(i, c)) {
        return Cow::Borrowed(value);
    }
    let mut out = String::with_capacity(value.len() + 8);
    for (i, &c) in chars.iter().enumerate() {
        if needs(i, c) {
            let mut utf8 = [0u8; 4];
            for b in c.encode_utf8(&mut utf8).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// A value as read from the file: `%XX` escapes decoded. Text whose escapes do not form
/// UTF-8 (hand-edited) is kept as it is.
fn unescape(raw: &str) -> Cow<'_, str> {
    if !raw.contains('%') {
        return Cow::Borrowed(raw);
    }
    let bytes = raw.as_bytes();
    let hex = |b: u8| (b as char).to_digit(16);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            )
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    match String::from_utf8(out) {
        Ok(s) => Cow::Owned(s),
        Err(_) => Cow::Borrowed(raw),
    }
}

impl Ini {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses INI text. Never fails: malformed lines are ignored. Values are unescaped.
    pub fn parse(text: &str) -> Self {
        let mut ini = Ini::new();
        // Keys before the first header go into an unnamed section.
        let mut current = String::new();
        for raw in text.lines() {
            let line = raw.trim().trim_start_matches('\u{feff}');
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if let Some(rest) = line.strip_prefix('[') {
                if let Some(name) = rest.strip_suffix(']') {
                    current = name.trim().to_string();
                    ini.section_mut(&current);
                }
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim();
                if !k.is_empty() {
                    ini.set(&current, k, &unescape(v.trim()));
                }
            }
        }
        ini
    }

    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        let sec = &self.sections[*self.index.get(&fold(section))?];
        let (_, v) = &sec.entries[*sec.index.get(&fold(key))?];
        Some(v.as_str())
    }

    /// The keys and values of a section, in the order of the file.
    pub fn entries(&self, section: &str) -> Vec<(&str, &str)> {
        let sec = self.index.get(&fold(section)).map(|&i| &self.sections[i]);
        let entries = sec.into_iter().flat_map(|s| &s.entries);
        entries.map(|(k, v)| (k.as_str(), v.as_str())).collect()
    }

    pub fn set(&mut self, section: &str, key: &str, value: &str) {
        let sec = self.section_mut(section);
        match sec.index.get(&fold(key)) {
            Some(&i) => sec.entries[i].1 = value.to_string(),
            None => {
                sec.index.insert(fold(key), sec.entries.len());
                sec.entries.push((key.to_string(), value.to_string()));
            }
        }
    }

    /// Removes all keys of a section (the section header stays, keeping file order).
    pub fn clear_section(&mut self, name: &str) {
        let sec = self.section_mut(name);
        sec.entries.clear();
        sec.index.clear();
    }

    /// Removes a section with its header; nothing happens if there is none.
    pub fn remove_section(&mut self, name: &str) {
        let Some(at) = self.index.remove(&fold(name)) else {
            return;
        };
        self.sections.remove(at);
        for i in self.index.values_mut() {
            if *i > at {
                *i -= 1;
            }
        }
    }

    fn section_mut(&mut self, name: &str) -> &mut Section {
        let idx = match self.index.get(&fold(name)) {
            Some(&i) => i,
            None => {
                self.index.insert(fold(name), self.sections.len());
                self.sections.push(Section {
                    name: name.to_string(),
                    entries: Vec::new(),
                    index: HashMap::new(),
                });
                self.sections.len() - 1
            }
        };
        &mut self.sections[idx]
    }
}

impl std::fmt::Display for Ini {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut first = true;
        for sec in &self.sections {
            if sec.name.is_empty() && sec.entries.is_empty() {
                continue;
            }
            if !first {
                f.write_str("\r\n")?;
            }
            first = false;
            if !sec.name.is_empty() {
                write!(f, "[{}]\r\n", sec.name)?;
            }
            for (k, v) in &sec.entries {
                write!(f, "{k}={}\r\n", escape(v))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_get() {
        let ini = Ini::parse("; comment\n[Theme]\nMode = dark\n\n[Other]\nx=1\n");
        assert_eq!(ini.get("theme", "MODE"), Some("dark"));
        assert_eq!(ini.get("Other", "x"), Some("1"));
        assert_eq!(ini.get("Other", "missing"), None);
    }

    #[test]
    fn set_overwrites_and_appends() {
        let mut ini = Ini::parse("[A]\nk=1\n");
        ini.set("a", "K", "2");
        ini.set("B", "n", "3");
        assert_eq!(ini.get("A", "k"), Some("2"));
        assert_eq!(ini.get("B", "n"), Some("3"));
    }

    #[test]
    fn roundtrip() {
        let mut ini = Ini::new();
        ini.set("Theme", "Mode", "system");
        ini.set("Theme", "UndocumentedDarkMode", "1");
        let text = ini.to_string();
        assert_eq!(Ini::parse(&text), ini);
    }

    #[test]
    fn ignores_garbage_and_bom() {
        let ini = Ini::parse("\u{feff}[S]\nno equals sign\n=novalue\n[broken\nk=v\n");
        assert_eq!(ini.get("S", "k"), Some("v"));
    }

    #[test]
    fn line_breaks_in_a_value_cannot_inject_a_section_or_key() {
        // A folder name from a volume written by another OS may hold line breaks.
        for hostile in [
            "D:\\x\r\n[Tools]\r\nEditor=evil.exe",
            "D:\\x\n[Tools]\nEditor=evil.exe",
            "D:\\x\r[Tools]\rEditor=evil.exe",
        ] {
            let mut ini = Ini::new();
            ini.set("Tools", "Editor", "notepad.exe");
            ini.set("Panels", "LeftPath", hostile);
            let text = ini.to_string();
            let back = Ini::parse(&text);
            assert_eq!(back.get("Tools", "Editor"), Some("notepad.exe"), "{text}");
            assert_eq!(back.get("Panels", "LeftPath"), Some(hostile), "{text}");
            // Two sections of one key each and the blank line between them.
            assert_eq!(text.lines().count(), 5, "{text}");
        }
    }

    #[test]
    fn values_round_trip_exactly() {
        for value in [
            "",
            "  leading and trailing spaces  ",
            "\ttab at both ends\t",
            "ideographic space at the end\u{3000}",
            "a\rb\nc\u{0}d",
            "100%",
            "%",
            "%41 looks like an escape",
            "%%0A%4",
            "%ProgramFiles%\\ed.exe",
            "C:\\new\\table",
            "Привет; # = [x]",
        ] {
            let mut ini = Ini::new();
            ini.set("S", "k", value);
            let text = ini.to_string();
            assert_eq!(Ini::parse(&text).get("S", "k"), Some(value), "{text}");
        }
    }

    #[test]
    fn plain_values_are_written_as_they_are() {
        // Hand-edited files stay readable: only what would not survive is escaped.
        let mut ini = Ini::new();
        ini.set("Tools", "Editor", "%ProgramFiles%\\My Editor\\ed.exe");
        ini.set("Panels", "LeftPath", "D:\\100% done");
        assert_eq!(
            ini.to_string(),
            "[Tools]\r\nEditor=%ProgramFiles%\\My Editor\\ed.exe\r\n\r\n\
             [Panels]\r\nLeftPath=D:\\100% done\r\n"
        );
    }

    #[test]
    fn files_from_before_escaping_still_read() {
        let ini = Ini::parse("[A]\npath=C:\\new\\dir\nenv=%ProgramFiles%\\x.exe\npct=100%\n");
        assert_eq!(ini.get("A", "path"), Some("C:\\new\\dir"));
        assert_eq!(ini.get("A", "env"), Some("%ProgramFiles%\\x.exe"));
        assert_eq!(ini.get("A", "pct"), Some("100%"));
    }

    #[test]
    fn a_hostile_file_with_many_keys_parses_in_linear_time() {
        // Each line used to scan all earlier sections or keys: tens of seconds here.
        let mut text = String::new();
        for i in 0..20_000 {
            text.push_str(&format!("[Section{i}]\nk=v\n"));
        }
        text.push_str("[Section49000]\n");
        for i in 0..50_000 {
            text.push_str(&format!("key{i}=v{i}\n"));
        }
        let start = std::time::Instant::now();
        let ini = Ini::parse(&text);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(3),
            "{:?}",
            start.elapsed()
        );
        assert_eq!(ini.get("section49000", "KEY49999"), Some("v49999"));
    }
}
