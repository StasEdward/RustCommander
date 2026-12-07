//! Text formatting for panel columns and the status line.

use crate::entry::{ATTR_ARCHIVE, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};

/// `1234567` -> `1,234,567`.
pub fn group_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Short human-readable size with binary units: `0 B`, `1023 B`, `1.5 KB`, `12 MB`, `3.21 GB`.
pub fn short_size(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if v < 10.0 {
        format!("{v:.2} {}", UNITS[unit])
    } else if v < 100.0 {
        format!("{v:.1} {}", UNITS[unit])
    } else {
        format!("{v:.0} {}", UNITS[unit])
    }
}

/// TC-style attribute string, for example `ra--` or `-ahs`.
pub fn attr_string(attrs: u32) -> String {
    let flag = |bit: u32, ch: char| if attrs & bit != 0 { ch } else { '-' };
    [
        flag(ATTR_READONLY, 'r'),
        flag(ATTR_ARCHIVE, 'a'),
        flag(ATTR_HIDDEN, 'h'),
        flag(ATTR_SYSTEM, 's'),
    ]
    .iter()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thousands() {
        assert_eq!(group_thousands(0), "0");
        assert_eq!(group_thousands(999), "999");
        assert_eq!(group_thousands(1000), "1,000");
        assert_eq!(group_thousands(1234567), "1,234,567");
    }

    #[test]
    fn short() {
        assert_eq!(short_size(0), "0 B");
        assert_eq!(short_size(1023), "1023 B");
        assert_eq!(short_size(1536), "1.50 KB");
        assert_eq!(short_size(20 * 1024 * 1024), "20.0 MB");
        assert_eq!(short_size(500 * 1024 * 1024 * 1024), "500 GB");
    }

    #[test]
    fn attrs() {
        assert_eq!(attr_string(0), "----");
        assert_eq!(attr_string(ATTR_READONLY | ATTR_ARCHIVE), "ra--");
        assert_eq!(
            attr_string(ATTR_HIDDEN | ATTR_SYSTEM | ATTR_ARCHIVE),
            "-ahs"
        );
    }
}
