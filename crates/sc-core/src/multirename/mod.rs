//! Renaming many items at once (Ctrl+M): new names made by rules, and what is wrong with
//! them. Pure; the renaming itself is in `run`.

use crate::filename::{NameProblem, check_name};
use crate::sort::fold;
use std::collections::{HashMap, HashSet};
use windows::Win32::UI::WindowsAndMessaging::CharUpperBuffW;

pub mod run;

/// A local date and time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

/// An item to rename.
#[derive(Debug, Clone)]
pub struct Source {
    pub name: Vec<u16>,
    pub is_dir: bool,
    /// When it was modified, if known.
    pub time: Option<Stamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Case {
    #[default]
    Keep,
    Upper,
    Lower,
    /// The first letter upper, the rest lower.
    First,
}

/// What makes the new names: masks, then find and replace, then the case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    pub name: String,
    pub ext: String,
    pub find: String,
    pub replace: String,
    pub case: Case,
    pub start: i64,
    pub step: i64,
    pub digits: u8,
}

impl Default for Rules {
    fn default() -> Self {
        Rules {
            name: "[N]".into(),
            ext: "[E]".into(),
            find: String::new(),
            replace: String::new(),
            case: Case::Keep,
            start: 1,
            step: 1,
            digits: 1,
        }
    }
}

/// What is wrong with a mask, in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaskError(pub String);

impl std::fmt::Display for MaskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Rename,
    Unchanged,
    Bad(NameProblem),
    /// Several items would get this name.
    Twice,
    /// An item that keeps its name has this one.
    Taken,
}

#[derive(Debug, Clone)]
pub struct Preview {
    /// The new name of each source, and what becomes of it.
    pub items: Vec<(Vec<u16>, Status)>,
    pub changes: usize,
    pub problems: usize,
}

impl Preview {
    /// There is something to rename and nothing in the way.
    pub fn ready(&self) -> bool {
        self.changes > 0 && self.problems == 0
    }
}

/// A name as the disk compares names: in capitals, each unit by itself. (`sort::fold` takes
/// more letters for the same, such as `İ` and `i`.)
pub(crate) fn key(name: &[u16]) -> Vec<u16> {
    let mut key = name.to_vec();
    // SAFETY: a valid buffer, changed in place.
    unsafe { CharUpperBuffW(&mut key) };
    key
}

/// A text as Find compares it: ignoring case, unit by unit.
fn folded(text: &[u16]) -> Vec<u32> {
    text.iter().map(|&c| fold(c)).collect()
}

/// The names of all items of the folder, the ones to rename included.
pub struct Neighbours(HashSet<Vec<u16>>);

impl Neighbours {
    pub fn new<'a>(all: impl Iterator<Item = &'a [u16]>) -> Self {
        Neighbours(all.map(key).collect())
    }
}

/// Characters `from` to `to` of a name, counted from 1.
#[derive(Clone, Copy)]
struct Part {
    from: usize,
    to: usize,
}

enum Token {
    Text(Vec<u16>),
    Name(Part),
    Ext(Part),
    Counter,
    /// The letters of a date mask.
    Time(&'static str),
}

const TIMES: [&str; 8] = ["YMD", "hms", "Y", "M", "D", "h", "m", "s"];

fn token(inside: &str) -> Option<Token> {
    if inside == "C" {
        return Some(Token::Counter);
    }
    if let Some(t) = TIMES.iter().find(|t| **t == inside) {
        return Some(Token::Time(t));
    }
    let number = |s: &str| {
        let digits = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        // A number too large is past every end.
        digits.then(|| s.parse().unwrap_or(usize::MAX))
    };
    let part = |s: &str| {
        let (from, to) = match s.split_once('-') {
            None if s.is_empty() => (1, usize::MAX),
            None => (number(s)?, number(s)?),
            Some((a, "")) => (number(a)?, usize::MAX),
            Some((a, b)) => (number(a)?, number(b)?),
        };
        (1 <= from && from <= to).then_some(Part { from, to })
    };
    match inside.strip_prefix('N') {
        Some(rest) => part(rest).map(Token::Name),
        None => part(inside.strip_prefix('E')?).map(Token::Ext),
    }
}

fn parse(mask: &str) -> Result<Vec<Token>, MaskError> {
    let mut out = Vec::new();
    let mut rest = mask;
    while let Some(at) = rest.find('[') {
        if at > 0 {
            out.push(Token::Text(rest[..at].encode_utf16().collect()));
        }
        let after = &rest[at + 1..];
        let end = after
            .find(']')
            .ok_or_else(|| MaskError("\"[\" without \"]\"".into()))?;
        let inside = &after[..end];
        out.push(token(inside).ok_or_else(|| MaskError(format!("unknown mask [{inside}]")))?);
        rest = &after[end + 1..];
    }
    if !rest.is_empty() {
        out.push(Token::Text(rest.encode_utf16().collect()));
    }
    Ok(out)
}

/// The characters of `name`; a lone surrogate counts as one.
fn chars(name: &[u16]) -> impl Iterator<Item = Result<char, u16>> + '_ {
    char::decode_utf16(name.iter().copied()).map(|c| c.map_err(|e| e.unpaired_surrogate()))
}

fn push(out: &mut Vec<u16>, c: Result<char, u16>) {
    match c {
        Ok(c) => out.extend_from_slice(c.encode_utf16(&mut [0; 2])),
        Err(unit) => out.push(unit),
    }
}

fn add_part(out: &mut Vec<u16>, name: &[u16], part: Part) {
    let count = (part.to - part.from).saturating_add(1);
    for c in chars(name).skip(part.from - 1).take(count) {
        push(out, c);
    }
}

fn add_time(out: &mut Vec<u16>, which: &str, t: &Stamp) {
    for letter in which.chars() {
        let text = match letter {
            'Y' => format!("{:04}", t.year),
            'M' => format!("{:02}", t.month),
            'D' => format!("{:02}", t.day),
            'h' => format!("{:02}", t.hour),
            'm' => format!("{:02}", t.minute),
            _ => format!("{:02}", t.second),
        };
        out.extend(text.encode_utf16());
    }
}

/// `source`'s name and extension (without the dot), as the panel shows them.
fn split(source: &Source) -> (&[u16], &[u16]) {
    let name = &source.name[..];
    let dot = name.iter().rposition(|&c| c == u16::from(b'.'));
    match dot {
        Some(at) if at > 0 && !source.is_dir => (&name[..at], &name[at + 1..]),
        _ => (name, &[]),
    }
}

fn fill(tokens: &[Token], source: &Source, counter: &str) -> Vec<u16> {
    let (stem, ext) = split(source);
    let mut out = Vec::new();
    for t in tokens {
        match t {
            Token::Text(t) => out.extend_from_slice(t),
            Token::Name(p) => add_part(&mut out, stem, *p),
            Token::Ext(p) => add_part(&mut out, ext, *p),
            Token::Counter => out.extend(counter.encode_utf16()),
            Token::Time(which) => {
                if let Some(t) = &source.time {
                    add_time(&mut out, which, t);
                }
            }
        }
    }
    out
}

fn replace_all(name: Vec<u16>, find: &[u32], with: &[u16]) -> Vec<u16> {
    if find.is_empty() {
        return name;
    }
    let folded = folded(&name);
    let mut out = Vec::with_capacity(name.len());
    let mut at = 0;
    while at < name.len() {
        if folded[at..].starts_with(find) {
            out.extend_from_slice(with);
            at += find.len();
        } else {
            out.push(name[at]);
            at += 1;
        }
    }
    out
}

fn with_case(name: Vec<u16>, case: Case) -> Vec<u16> {
    if case == Case::Keep {
        return name;
    }
    let mut out = Vec::with_capacity(name.len());
    for (i, c) in chars(&name).enumerate() {
        match c {
            Ok(c) if case == Case::Upper || (case == Case::First && i == 0) => {
                c.to_uppercase().for_each(|c| push(&mut out, Ok(c)));
            }
            Ok(c) => c.to_lowercase().for_each(|c| push(&mut out, Ok(c))),
            Err(unit) => out.push(unit),
        }
    }
    out
}

/// The new names of `sources` by `rules`, in their order.
pub fn preview(sources: &[Source], rules: &Rules, all: &Neighbours) -> Result<Preview, MaskError> {
    let (name, ext) = (parse(&rules.name)?, parse(&rules.ext)?);
    let find: Vec<u32> = folded(&rules.find.encode_utf16().collect::<Vec<_>>());
    let with: Vec<u16> = rules.replace.encode_utf16().collect();
    let mut number = rules.start;
    let new = sources
        .iter()
        .map(|s| {
            let sign = if number < 0 { "-" } else { "" };
            let width = usize::from(rules.digits);
            let counter = format!("{sign}{:0width$}", number.unsigned_abs());
            number = number.saturating_add(rules.step);
            let mut out = fill(&name, s, &counter);
            // A folder has no extension.
            let ext = if s.is_dir {
                Vec::new()
            } else {
                fill(&ext, s, &counter)
            };
            if !ext.is_empty() {
                out.push(u16::from(b'.'));
                out.extend(ext);
            }
            with_case(replace_all(out, &find, &with), rules.case)
        })
        .collect();
    Ok(judged(sources, new, all))
}

/// What becomes of `sources` if they are to be called `new`.
fn judged(sources: &[Source], new: Vec<Vec<u16>>, all: &Neighbours) -> Preview {
    let mut wanted: HashMap<Vec<u16>, usize> = HashMap::new();
    // The names that become free.
    let mut leaving: HashSet<Vec<u16>> = HashSet::new();
    let mut items = Vec::with_capacity(new.len());
    for (s, n) in sources.iter().zip(new) {
        let status = if n == s.name {
            Status::Unchanged
        } else if let Err(problem) = check_name(&n) {
            Status::Bad(problem)
        } else {
            *wanted.entry(key(&n)).or_default() += 1;
            leaving.insert(key(&s.name));
            Status::Rename
        };
        items.push((n, status));
    }
    let (mut changes, mut problems) = (0, 0);
    for (n, status) in &mut items {
        if *status == Status::Rename {
            let k = key(n);
            if wanted.get(&k).is_some_and(|&count| count > 1) {
                *status = Status::Twice;
            } else if all.0.contains(&k) && !leaving.contains(&k) {
                *status = Status::Taken;
            }
        }
        match status {
            Status::Rename => changes += 1,
            Status::Unchanged => {}
            _ => problems += 1,
        }
    }
    Preview {
        items,
        changes,
        problems,
    }
}

#[cfg(test)]
mod tests;
