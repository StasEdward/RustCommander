//! Sorting of directory entries. Directories always come first, like in Total Commander.

use crate::entry::Entry;
use std::cmp::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortKey {
    #[default]
    Name,
    Ext,
    Size,
    Date,
    Attr,
}

impl SortKey {
    /// Column index in the panel list (Name, Ext, Size, Date, Attr).
    pub fn from_column(col: usize) -> Option<Self> {
        Some(match col {
            0 => SortKey::Name,
            1 => SortKey::Ext,
            2 => SortKey::Size,
            3 => SortKey::Date,
            4 => SortKey::Attr,
            _ => return None,
        })
    }

    pub fn column(self) -> usize {
        self as usize
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SortKey::Name => "name",
            SortKey::Ext => "ext",
            SortKey::Size => "size",
            SortKey::Date => "date",
            SortKey::Attr => "attr",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "name" => SortKey::Name,
            "ext" => SortKey::Ext,
            "size" => SortKey::Size,
            "date" => SortKey::Date,
            "attr" => SortKey::Attr,
            _ => return None,
        })
    }

    /// Initial direction when the user first clicks this column: newest/largest first.
    pub fn default_descending(self) -> bool {
        matches!(self, SortKey::Size | SortKey::Date)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SortSpec {
    pub key: SortKey,
    pub descending: bool,
}

impl SortSpec {
    /// `name,asc` / `size,desc`.
    pub fn to_setting(self) -> String {
        format!(
            "{},{}",
            self.key.as_str(),
            if self.descending { "desc" } else { "asc" }
        )
    }

    pub fn parse_setting(s: &str) -> Option<Self> {
        let (k, d) = s.split_once(',').unwrap_or((s, "asc"));
        Some(SortSpec {
            key: SortKey::parse(k)?,
            descending: d.trim().eq_ignore_ascii_case("desc"),
        })
    }
}

/// Simple case folding for one UTF-16 unit. ASCII fast path; other BMP characters use
/// Rust's lowercase mapping (first char only); surrogates compare as-is.
#[inline]
pub fn fold(c: u16) -> u32 {
    if c < 0x80 {
        if (b'A' as u16..=b'Z' as u16).contains(&c) {
            (c + 32) as u32
        } else {
            c as u32
        }
    } else {
        match char::from_u32(c as u32) {
            Some(ch) => ch.to_lowercase().next().map_or(c as u32, |l| l as u32),
            None => c as u32,
        }
    }
}

/// Case-insensitive ordinal comparison of UTF-16 strings.
pub fn cmp_ignore_case(a: &[u16], b: &[u16]) -> Ordering {
    for (&x, &y) in a.iter().zip(b) {
        if x != y {
            let o = fold(x).cmp(&fold(y));
            if o != Ordering::Equal {
                return o;
            }
        }
    }
    a.len().cmp(&b.len())
}

/// Case-insensitive "starts with".
pub fn starts_with_ignore_case(s: &[u16], prefix: &[u16]) -> bool {
    s.len() >= prefix.len() && s.iter().zip(prefix).all(|(&a, &b)| fold(a) == fold(b))
}

/// Attribute rank used for sorting: letters r, a, h, s as bits.
fn attr_rank(e: &Entry) -> u32 {
    e.attrs & 0x27
}

/// Compares two entries for display order.
pub fn compare(a: &Entry, b: &Entry, spec: SortSpec) -> Ordering {
    compare_with(a, b, spec, &|_| None)
}

/// `compare` with the computed sizes of folders (Alt+Shift+Enter): by Size, folders with
/// a size are ordered by it and follow the direction; folders without one come after
/// them, by name ascending, in both directions.
pub fn compare_with(
    a: &Entry,
    b: &Entry,
    spec: SortSpec,
    dir_size: &dyn Fn(&Entry) -> Option<u64>,
) -> Ordering {
    // Directories first regardless of direction.
    match (a.is_dir(), b.is_dir()) {
        (true, false) => return Ordering::Less,
        (false, true) => return Ordering::Greater,
        _ => {}
    }
    let by_name = || cmp_ignore_case(&a.name, &b.name);
    if spec.key == SortKey::Size && a.is_dir() {
        return match (dir_size(a), dir_size(b)) {
            (Some(x), Some(y)) => {
                let o = x.cmp(&y).then_with(by_name);
                if spec.descending { o.reverse() } else { o }
            }
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => by_name(),
        };
    }
    let primary = match spec.key {
        SortKey::Name => by_name(),
        SortKey::Ext => cmp_ignore_case(a.ext(), b.ext()).then_with(by_name),
        SortKey::Size => a.size.cmp(&b.size).then_with(by_name),
        SortKey::Date => a.mtime.cmp(&b.mtime).then_with(by_name),
        SortKey::Attr => attr_rank(a).cmp(&attr_rank(b)).then_with(by_name),
    };
    if spec.descending {
        primary.reverse()
    } else {
        primary
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::ATTR_DIRECTORY;

    fn e(name: &str, size: u64, mtime: u64, dir: bool) -> Entry {
        let w: Vec<u16> = name.encode_utf16().collect();
        Entry::new(&w, size, mtime, if dir { ATTR_DIRECTORY } else { 0 })
    }

    fn names(mut v: Vec<Entry>, spec: SortSpec) -> Vec<String> {
        v.sort_by(|a, b| compare(a, b, spec));
        v.iter()
            .map(|e| String::from_utf16_lossy(&e.name))
            .collect()
    }

    #[test]
    fn dirs_first_and_case_insensitive() {
        let v = vec![
            e("b.txt", 1, 0, false),
            e("A.txt", 1, 0, false),
            e("zdir", 0, 0, true),
            e("Adir", 0, 0, true),
        ];
        assert_eq!(
            names(v.clone(), SortSpec::default()),
            ["Adir", "zdir", "A.txt", "b.txt"]
        );
        let desc = SortSpec {
            key: SortKey::Name,
            descending: true,
        };
        assert_eq!(names(v, desc), ["zdir", "Adir", "b.txt", "A.txt"]);
    }

    #[test]
    fn folders_by_computed_size() {
        let v = vec![
            e("a.txt", 5, 0, false),
            e("big", 0, 0, true),
            e("small", 0, 0, true),
            e("unknown2", 0, 0, true),
            e("unknown1", 0, 0, true),
            e("mid", 0, 0, true),
        ];
        let size = |x: &Entry| match String::from_utf16_lossy(&x.name).as_str() {
            "big" => Some(900),
            "small" => Some(10),
            "mid" => Some(100),
            _ => None,
        };
        let sorted = |spec: SortSpec| {
            let mut v = v.clone();
            v.sort_by(|a, b| compare_with(a, b, spec, &size));
            v.iter()
                .map(|x| String::from_utf16_lossy(&x.name))
                .collect::<Vec<_>>()
        };
        let mut spec = SortSpec {
            key: SortKey::Size,
            descending: true,
        };
        assert_eq!(
            sorted(spec),
            ["big", "mid", "small", "unknown1", "unknown2", "a.txt"]
        );
        spec.descending = false;
        assert_eq!(
            sorted(spec),
            ["small", "mid", "big", "unknown1", "unknown2", "a.txt"]
        );
    }

    #[test]
    fn by_size_and_ext() {
        let v = vec![
            e("small.c", 1, 0, false),
            e("big.a", 100, 0, false),
            e("mid.b", 10, 0, false),
            e("d2", 0, 0, true),
            e("d1", 0, 0, true),
        ];
        let size_desc = SortSpec {
            key: SortKey::Size,
            descending: true,
        };
        assert_eq!(
            names(v.clone(), size_desc),
            ["d1", "d2", "big.a", "mid.b", "small.c"]
        );
        let ext = SortSpec {
            key: SortKey::Ext,
            descending: false,
        };
        assert_eq!(names(v, ext), ["d1", "d2", "big.a", "mid.b", "small.c"]);
    }

    #[test]
    fn sort_setting_roundtrip() {
        for key in [
            SortKey::Name,
            SortKey::Ext,
            SortKey::Size,
            SortKey::Date,
            SortKey::Attr,
        ] {
            for descending in [false, true] {
                let s = SortSpec { key, descending };
                assert_eq!(SortSpec::parse_setting(&s.to_setting()), Some(s));
            }
        }
        assert_eq!(SortSpec::parse_setting("bogus"), None);
        assert_eq!(
            SortSpec::parse_setting("Date"),
            Some(SortSpec {
                key: SortKey::Date,
                descending: false
            })
        );
    }

    #[test]
    fn non_ascii_folding() {
        let a: Vec<u16> = "Ärger".encode_utf16().collect();
        let b: Vec<u16> = "ärger".encode_utf16().collect();
        assert_eq!(cmp_ignore_case(&a, &b), Ordering::Equal);
        let c: Vec<u16> = "Привет".encode_utf16().collect();
        let d: Vec<u16> = "пРИВЕТ".encode_utf16().collect();
        assert_eq!(cmp_ignore_case(&c, &d), Ordering::Equal);
        assert!(starts_with_ignore_case(
            &c,
            &"при".encode_utf16().collect::<Vec<_>>()
        ));
    }
}
