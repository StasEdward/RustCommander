//! Colors for logs of any program: not a format, but the things that logs are made of.
//! Times, levels (ERROR, WARN...), `[tags]`, paths, URLs, GUIDs, numbers, `key=value` and
//! quoted text get styles of their own; a line with an error or a warning in it has the
//! rest of its text in the color of that, so that it is found when the file is scrolled.
//!
//! A line is styled by itself (`style_line`), so the editor styles only what is shown.

use crate::syntax::Role;

/// The styles of the log lexer. 0 is plain text.
pub mod style {
    pub const DEFAULT: u8 = 0;
    pub const TIME: u8 = 1;
    pub const ERROR: u8 = 2;
    pub const WARN: u8 = 3;
    pub const INFO: u8 = 4;
    pub const DEBUG: u8 = 5;
    pub const TAG: u8 = 6;
    pub const PATH: u8 = 7;
    pub const ID: u8 = 8;
    pub const NUMBER: u8 = 9;
    pub const STRING: u8 = 10;
    pub const KEY: u8 = 11;
    pub const URL: u8 = 12;
    /// The text of a line with an error in it.
    pub const ERROR_TEXT: u8 = 13;
    pub const WARN_TEXT: u8 = 14;
}

/// What each style looks like, as a role of the common palette.
pub const ROLES: &[(u32, Role)] = &[
    (style::TIME as u32, Role::Comment),
    (style::ERROR as u32, Role::Error),
    (style::WARN as u32, Role::Changed),
    (style::INFO as u32, Role::Type),
    (style::DEBUG as u32, Role::Comment),
    (style::TAG as u32, Role::Tag),
    (style::PATH as u32, Role::Link),
    (style::ID as u32, Role::Variable),
    (style::NUMBER as u32, Role::Number),
    (style::STRING as u32, Role::String),
    (style::KEY as u32, Role::Attribute),
    (style::URL as u32, Role::Link),
    (style::ERROR_TEXT as u32, Role::Error),
    (style::WARN_TEXT as u32, Role::Changed),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Level {
    Error,
    Warn,
    Info,
    Debug,
}

/// The level a word names, by its letters only. `loud`: it was written in capitals, so it
/// is a level and not a word of the message.
fn level_of(word: &[u8], loud: bool, marked: bool) -> Option<Level> {
    let lower = word.to_ascii_lowercase();
    let level = match lower.as_slice() {
        b"error" | b"err" | b"fatal" | b"critical" | b"crit" | b"severe" | b"fail" | b"failed"
        | b"failure" | b"panic" | b"emerg" | b"alert" => Level::Error,
        b"exception" | b"traceback" | b"panicked" => return Some(Level::Error),
        b"warn" | b"warning" | b"wrn" => Level::Warn,
        b"info" | b"information" | b"notice" | b"inf" => Level::Info,
        b"debug" | b"trace" | b"verbose" | b"dbg" | b"dbug" => Level::Debug,
        _ => return None,
    };
    (loud || marked).then_some(level)
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_digit(b: u8) -> bool {
    b.is_ascii_digit()
}

/// How many bytes from `at` are digits.
fn digits(line: &[u8], at: usize) -> usize {
    line[at.min(line.len())..]
        .iter()
        .take_while(|b| is_digit(**b))
        .count()
}

/// A time (`19:01:22`, `19:01:22.452`, `19:01:22:452`, with a zone) or a date (`2026-12-16`,
/// `16/12/2026`, `16.12.2026`), with a time after it when there is one.
fn time_len(line: &[u8], at: usize) -> Option<usize> {
    let d = |p: usize| digits(line, p);
    let at_is = |p: usize, c: u8| line.get(p) == Some(&c);
    let mut end;
    let date = {
        let a = d(at);
        if a == 4 && at_is(at + 4, b'-') && d(at + 5) == 2 && at_is(at + 7, b'-') && d(at + 8) == 2
        {
            Some(at + 10)
        } else if (1..=2).contains(&a)
            && (at_is(at + a, b'/') || at_is(at + a, b'.'))
            && (1..=2).contains(&d(at + a + 1))
        {
            let sep = line[at + a];
            let m = d(at + a + 1);
            let p = at + a + 1 + m;
            (at_is(p, sep) && matches!(d(p + 1), 2 | 4)).then(|| p + 1 + d(p + 1))
        } else {
            None
        }
    };
    let time_at = |p: usize| -> Option<usize> {
        let h = d(p);
        if !(1..=2).contains(&h) || !at_is(p + h, b':') || d(p + h + 1) != 2 {
            return None;
        }
        let mut e = p + h + 3;
        if at_is(e, b':') && d(e + 1) == 2 {
            e += 3;
            // Milliseconds after a dot, a comma or a colon.
            if matches!(line.get(e), Some(b'.' | b',' | b':')) && d(e + 1) > 0 {
                e += 1 + d(e + 1);
            }
        }
        Some(e)
    };
    match date {
        Some(e) => {
            end = e;
            if matches!(line.get(end), Some(b'T' | b' '))
                && let Some(t) = time_at(end + 1)
            {
                end = t;
            }
        }
        None => end = time_at(at)?,
    }
    // A zone: Z, +02:00, +0200.
    match line.get(end) {
        Some(b'Z') if !line.get(end + 1).is_some_and(|b| is_word(*b)) => end += 1,
        Some(b'+' | b'-')
            if matches!(d(end + 1), 2 | 4) && !is_word_at(line, end + 1 + d(end + 1)) =>
        {
            end += 1 + d(end + 1);
        }
        Some(b'+' | b'-')
            if d(end + 1) == 2
                && at_is(end + 3, b':')
                && d(end + 4) == 2
                && !is_word_at(line, end + 6) =>
        {
            end += 6;
        }
        _ => {}
    }
    Some(end - at)
}

fn is_word_at(line: &[u8], at: usize) -> bool {
    line.get(at).is_some_and(|b| is_word(*b))
}

fn is_hex(b: u8) -> bool {
    b.is_ascii_hexdigit()
}

/// `8-4-4-4-12` hex digits, in braces or not.
fn guid_len(line: &[u8], at: usize) -> Option<usize> {
    let brace = line.get(at) == Some(&b'{');
    let s = at + usize::from(brace);
    for (i, group) in [8usize, 4, 4, 4, 12].iter().enumerate() {
        let from = s + [0, 9, 14, 19, 24][i];
        if i > 0 && line.get(from - 1) != Some(&b'-') {
            return None;
        }
        if !(0..*group).all(|k| line.get(from + k).is_some_and(|b| is_hex(*b))) {
            return None;
        }
    }
    let mut end = s + 36;
    if brace {
        if line.get(end) != Some(&b'}') {
            return None;
        }
        end += 1;
    }
    (!is_word_at(line, end)).then_some(end - at)
}

const URL_SCHEMES: [&[u8]; 6] = [
    b"http://",
    b"https://",
    b"ftp://",
    b"file://",
    b"ssh://",
    b"sftp://",
];

fn is_stop(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'<' | b'>' | b'|' | b'`')
}

/// The end of a path or URL that starts at `at` and runs to a space or a quote, without
/// the punctuation that ends a sentence.
fn token_end(line: &[u8], at: usize, spaces: bool) -> usize {
    let mut end = at;
    while line
        .get(end)
        .is_some_and(|b| !is_stop(*b) || (spaces && *b == b' '))
    {
        end += 1;
    }
    while end > at
        && matches!(
            line[end - 1],
            b'.' | b',' | b';' | b':' | b')' | b']' | b'}'
        )
    {
        end -= 1;
    }
    end
}

fn path_len(line: &[u8], at: usize, quoted: bool) -> Option<usize> {
    let b = line[at];
    let before_ok = at == 0 || !is_word(line[at - 1]);
    if !before_ok {
        return None;
    }
    let windows = b.is_ascii_alphabetic()
        && line.get(at + 1) == Some(&b':')
        && matches!(line.get(at + 2), Some(b'\\' | b'/'))
        && line.get(at + 3).is_some_and(|c| !is_stop(*c));
    let unc = b == b'\\'
        && line.get(at + 1) == Some(&b'\\')
        && line.get(at + 2).is_some_and(|c| is_word(*c));
    let unix = b == b'/'
        && line
            .get(at + 1)
            .is_some_and(|c| is_word(*c) || matches!(c, b'.' | b'~'))
        && (at == 0
            || matches!(
                line[at - 1],
                b' ' | b'\t' | b'(' | b'=' | b'"' | b'\'' | b'[' | b':' | b','
            ));
    if !(windows || unc || unix) {
        return None;
    }
    let end = token_end(line, at, quoted);
    // A unix "path" with no second part is more likely a fraction or a choice (`and/or`).
    if unix && !line[at + 1..end].contains(&b'/') && end - at < 5 {
        return None;
    }
    Some(end - at)
}

fn url_len(line: &[u8], at: usize) -> Option<usize> {
    if at > 0 && is_word(line[at - 1]) {
        return None;
    }
    let rest = &line[at..];
    URL_SCHEMES
        .iter()
        .any(|s| rest.len() > s.len() && rest[..s.len()].eq_ignore_ascii_case(s))
        .then(|| token_end(line, at, false) - at)
}

fn fill(out: &mut [u8], from: usize, len: usize, style: u8) {
    out[from..from + len].fill(style);
}

/// Styles the words of `line[from..to]`; `default` is the style of what is not a token.
/// `quoted`: inside quotes, where only the names of things stand out.
fn scan(line: &[u8], from: usize, to: usize, default: u8, quoted: bool, out: &mut [u8]) {
    let mut i = from;
    while i < to {
        let b = line[i];
        let line = &line[..to];
        // Things that stand out everywhere.
        if let Some(n) = url_len(line, i) {
            fill(out, i, n, style::URL);
            i += n;
            continue;
        }
        if let Some(n) = path_len(line, i, quoted) {
            fill(out, i, n, style::PATH);
            i += n;
            continue;
        }
        if (b == b'{' || is_hex(b))
            && (i == 0 || !is_word(line[i - 1]) || b == b'{')
            && let Some(n) = guid_len(line, i)
        {
            fill(out, i, n, style::ID);
            i += n;
            continue;
        }
        if quoted {
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => {
                // An apostrophe in a word (`don't`) is not a quote.
                let opens = b == b'"' || i == 0 || !is_word(line[i - 1]);
                if opens
                    && let Some(rel) = line[i + 1..to].iter().position(|c| *c == b)
                    && rel <= 300
                {
                    let end = i + 1 + rel + 1;
                    fill(out, i, end - i, style::STRING);
                    scan(line, i + 1, end - 1, style::STRING, true, out);
                    i = end;
                    continue;
                }
            }
            b'[' => {
                if let Some(rel) = line[i + 1..to].iter().take(60).position(|c| *c == b']') {
                    let inner = &line[i + 1..i + 1 + rel];
                    let end = i + rel + 2;
                    let word_len = inner.iter().take_while(|c| c.is_ascii_alphabetic()).count();
                    let level = (word_len == inner.len())
                        .then(|| level_of(inner, true, true))
                        .flatten();
                    if let Some(level) = level {
                        fill(out, i, end - i, style::TAG);
                        fill(out, i + 1, rel, level_style(level));
                    } else if inner.first().is_some_and(|c| is_digit(*c))
                        && time_len(inner, 0) == Some(inner.len())
                    {
                        fill(out, i, end - i, style::TIME);
                    } else if !inner.is_empty() {
                        fill(out, i, end - i, style::TAG);
                    }
                    if !inner.is_empty() {
                        i = end;
                        continue;
                    }
                }
            }
            _ => {}
        }
        if is_digit(b) && (i == 0 || !is_word(line[i - 1])) {
            if let Some(n) = time_len(line, i)
                && !is_word_at(line, i + n)
            {
                fill(out, i, n, style::TIME);
                i += n;
                continue;
            }
            // 0x1F, 1234, 3.14, 1.2.3, 15ms.
            let mut e = i;
            if b == b'0' && matches!(line.get(i + 1), Some(b'x' | b'X')) {
                e = i + 2;
                while line.get(e).is_some_and(|c| is_hex(*c)) {
                    e += 1;
                }
            } else {
                e += digits(line, i);
                while line.get(e) == Some(&b'.') && digits(line, e + 1) > 0 {
                    e += 1 + digits(line, e + 1);
                }
                let unit = line[e..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphabetic() || **c == b'%')
                    .count();
                if unit <= 3 && !is_word_at(line, e + unit) {
                    e += unit;
                }
            }
            if !is_word_at(line, e) {
                fill(out, i, e - i, style::NUMBER);
                i = e;
                continue;
            }
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let mut e = i;
            while line.get(e).is_some_and(|c| is_word(*c)) {
                e += 1;
            }
            let word = &line[i..e];
            // A level: in capitals, or marked (`error:`, `<warn>`).
            let letters = word.iter().all(u8::is_ascii_alphabetic);
            if letters {
                let loud = word.iter().all(u8::is_ascii_uppercase);
                let marked = line.get(e) == Some(&b':')
                    || (i > 0 && matches!(line[i - 1], b'<' | b'(' | b'['));
                if let Some(level) = level_of(word, loud, marked) {
                    fill(out, i, e - i, level_style(level));
                    i = e;
                    continue;
                }
            }
            // key=value.
            let mut k = e;
            while line.get(k).is_some_and(|c| matches!(c, b'.' | b'-')) && is_word_at(line, k + 1) {
                k += 1;
                while line.get(k).is_some_and(|c| is_word(*c)) {
                    k += 1;
                }
            }
            if line.get(k) == Some(&b'=') && line.get(k + 1) != Some(&b'=') && k > i {
                fill(out, i, k - i, style::KEY);
                i = k;
                continue;
            }
            fill(out, i, e - i, default);
            i = e;
            continue;
        }
        i += 1;
    }
}

fn level_style(level: Level) -> u8 {
    match level {
        Level::Error => style::ERROR,
        Level::Warn => style::WARN,
        Level::Info => style::INFO,
        Level::Debug => style::DEBUG,
    }
}

/// Which level the line as a whole has: the worst of the levels in it that matter.
fn line_level(line: &[u8]) -> Option<Level> {
    let mut worst: Option<Level> = None;
    let mut i = 0;
    while i < line.len() {
        if line[i].is_ascii_alphabetic() {
            let start = i;
            while line.get(i).is_some_and(|c| c.is_ascii_alphabetic()) {
                i += 1;
            }
            // `ErrorCode`, `error_count`, `warnings.txt` are not levels.
            if is_word_at(line, i) || (start > 0 && is_word(line[start - 1])) {
                while line.get(i).is_some_and(|c| is_word(*c)) {
                    i += 1;
                }
                continue;
            }
            let word = &line[start..i];
            let loud = word.iter().all(u8::is_ascii_uppercase);
            let marked =
                line.get(i) == Some(&b':') || (start > 0 && matches!(line[start - 1], b'<' | b'['));
            if let Some(level) = level_of(word, loud, marked)
                && matches!(level, Level::Error | Level::Warn)
                && worst != Some(Level::Error)
            {
                worst = Some(level);
            }
        } else {
            i += 1;
        }
    }
    worst
}

/// The style of each byte of `line` (a line with or without its end of line) in `out`.
pub fn style_line(line: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.resize(line.len(), style::DEFAULT);
    let default = match line_level(line) {
        Some(Level::Error) => style::ERROR_TEXT,
        Some(Level::Warn) => style::WARN_TEXT,
        _ => style::DEFAULT,
    };
    out.fill(default);
    scan(line, 0, line.len(), default, false, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styled(line: &str) -> Vec<(String, u8)> {
        let mut out = Vec::new();
        style_line(line.as_bytes(), &mut out);
        let mut runs: Vec<(String, u8)> = Vec::new();
        for (b, s) in line.bytes().zip(out) {
            match runs.last_mut() {
                Some((text, style)) if *style == s => text.push(b as char),
                _ => runs.push((String::from(b as char), s)),
            }
        }
        runs
    }

    fn style_of(line: &str, part: &str) -> u8 {
        let at = line.find(part).expect("part is in the line");
        let mut out = Vec::new();
        style_line(line.as_bytes(), &mut out);
        let s = out[at];
        assert!(
            out[at..at + part.len()].iter().all(|x| *x == s),
            "{part}: {:?}",
            styled(line)
        );
        s
    }

    #[test]
    fn times_and_dates_are_found_in_their_forms() {
        let l = "MSI (c) (F0:80) [19:01:22:452]: Resetting";
        assert_eq!(style_of(l, "[19:01:22:452]"), style::TIME);
        let l = "2026-12-16T19:01:22.123Z INFO started";
        assert_eq!(style_of(l, "2026-12-16T19:01:22.123Z"), style::TIME);
        assert_eq!(style_of(l, "INFO"), style::INFO);
        assert_eq!(style_of("16/12/2026 19:01:22 x", "16/12/2026"), style::TIME);
    }

    #[test]
    fn levels_color_themselves_and_the_text_of_their_line() {
        let l = "12:00:01 ERROR cannot open file";
        assert_eq!(style_of(l, "ERROR"), style::ERROR);
        assert_eq!(style_of(l, "cannot open file"), style::ERROR_TEXT);
        let l = "[warn] disk is nearly full";
        assert_eq!(style_of(l, "disk is nearly full"), style::WARN_TEXT);
        assert_eq!(style_of(l, "warn"), style::WARN);
        // Plain words of a message are not levels.
        let l = "no error was found";
        assert_eq!(style_of(l, "no error was found"), style::DEFAULT);
        let l = "ErrorCode=0 warnings.txt";
        assert_eq!(style_of(l, "ErrorCode"), style::KEY);
        assert_eq!(style_of(l, " warnings"), style::DEFAULT);
        assert_eq!(style_of("error: it failed", "error"), style::ERROR);
    }

    #[test]
    fn paths_urls_guids_and_numbers_stand_out() {
        let l = r"Product: C:\ProgramData\Package Cache\{B3040AC3-4248-4745-83E9-DD2B95B3CF73}v14.52.37029 done";
        assert_eq!(style_of(l, r"C:\ProgramData\Package"), style::PATH);
        let l = "GET https://example.com/a?b=1 took 15ms code 404";
        assert_eq!(style_of(l, "https://example.com/a?b=1"), style::URL);
        assert_eq!(style_of(l, "15ms"), style::NUMBER);
        assert_eq!(style_of(l, "404"), style::NUMBER);
        let l = "id {B3040AC3-4248-4745-83E9-DD2B95B3CF73} x";
        assert_eq!(
            style_of(l, "{B3040AC3-4248-4745-83E9-DD2B95B3CF73}"),
            style::ID
        );
        assert_eq!(
            style_of("opened /var/log/syslog now", "/var/log/syslog"),
            style::PATH
        );
        assert_eq!(style_of("this and/or that", "and/or"), style::DEFAULT);
        assert_eq!(style_of("value 0x1F00 end", "0x1F00"), style::NUMBER);
    }

    #[test]
    fn keys_strings_and_tags_are_found() {
        let l = r#"user=ivan path="C:\Temp\a b.txt" [main] don't"#;
        assert_eq!(style_of(l, "user"), style::KEY);
        assert_eq!(style_of(l, "[main]"), style::TAG);
        assert_eq!(style_of(l, "path"), style::KEY);
        assert_eq!(style_of(l, r"C:\Temp\a b.txt"), style::PATH);
        assert_eq!(style_of(l, "\""), style::STRING);
        assert_eq!(style_of(l, "don't"), style::DEFAULT);
    }

    #[test]
    fn odd_lines_do_not_panic() {
        let mut out = Vec::new();
        for l in [
            "",
            "[",
            "]",
            "\"",
            "'",
            "{",
            "0x",
            "1.",
            "a=",
            "=",
            "/",
            "\\\\",
            "C:",
            "99:99:99",
            "{1-2}",
            "[]",
            "é ж 日本",
        ] {
            style_line(l.as_bytes(), &mut out);
            assert_eq!(out.len(), l.len());
        }
        let long = "x [a] 12:00:00 ".repeat(5000);
        style_line(long.as_bytes(), &mut out);
        assert_eq!(out.len(), long.len());
    }
}
