//! Minimal INI reader/writer that keeps section and key order.
//!
//! Format: `[Section]` headers, `key=value` lines, `;` or `#` comments.
//! Keys and sections are matched case-insensitively, as in classic Windows INI files.
//! Comments are not preserved on write; the settings file is owned by the app.

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Ini {
    sections: Vec<Section>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Section {
    name: String,
    entries: Vec<(String, String)>,
}

impl Ini {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses INI text. Never fails: malformed lines are ignored.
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
                    ini.set(&current, k, v.trim());
                }
            }
        }
        ini
    }

    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        self.sections
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(section))?
            .entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    pub fn set(&mut self, section: &str, key: &str, value: &str) {
        let sec = self.section_mut(section);
        match sec
            .entries
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
        {
            Some(entry) => entry.1 = value.to_string(),
            None => sec.entries.push((key.to_string(), value.to_string())),
        }
    }

    /// Removes all keys of a section (the section header stays, keeping file order).
    pub fn clear_section(&mut self, name: &str) {
        self.section_mut(name).entries.clear();
    }

    fn section_mut(&mut self, name: &str) -> &mut Section {
        let idx = match self
            .sections
            .iter()
            .position(|s| s.name.eq_ignore_ascii_case(name))
        {
            Some(i) => i,
            None => {
                self.sections.push(Section {
                    name: name.to_string(),
                    entries: Vec::new(),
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
                write!(f, "{k}={v}\r\n")?;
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
}
