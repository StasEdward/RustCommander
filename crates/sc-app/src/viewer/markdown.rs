//! Markdown laid out as monospace text for the viewer.
//!
//! `render` turns the source into the lines the viewer shows (markup gone, bullets, boxes for
//! tables, paragraphs wrapped to a width) as UTF-8 text, so text mode can draw, scroll, select
//! and copy it like any file. Beside the text it keeps how each byte is to be drawn (`Style`)
//! and where in the source each line came from, to keep the place when the view switches.

use pulldown_cmark::{Alignment, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// Narrowest width laid out for: a narrower window scrolls sideways.
pub(super) const MIN_WIDTH: usize = 20;
/// Narrowest text column in a deeply nested block.
const MIN_COLUMN: usize = 10;

/// The colour a character is drawn in.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Ink {
    #[default]
    Text,
    Heading,
    Link,
    Code,
    Dim,
}

/// The background behind a character: code is drawn on a band, a code block's across the
/// whole row.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Band {
    #[default]
    None,
    Inline,
    Block,
}

/// How a character is drawn.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) struct Style {
    pub ink: Ink,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub band: Band,
}

const PLAIN: Style = Style {
    ink: Ink::Text,
    bold: false,
    italic: false,
    underline: false,
    strike: false,
    band: Band::None,
};
const DIM: Style = Style {
    ink: Ink::Dim,
    ..PLAIN
};
const CODE_BLOCK: Style = Style {
    ink: Ink::Code,
    band: Band::Block,
    ..PLAIN
};

/// Bytes `start..end` of the text are drawn in `style`.
#[derive(Clone, Copy, Debug)]
struct Run {
    start: usize,
    end: usize,
    style: Style,
}

/// Markdown laid out for a width.
pub(super) struct Rendered {
    /// The lines, each ending in `\n`.
    pub text: Vec<u8>,
    /// Styles other than plain, by byte range: sorted, not overlapping.
    runs: Vec<Run>,
    /// Each line's start in `text` and the source offset it came from, both never falling.
    lines: Vec<(usize, usize)>,
    /// The width laid out for, in columns (at least `MIN_WIDTH`).
    pub width: usize,
}

impl Rendered {
    /// How byte `off` of the text is drawn.
    pub fn style_at(&self, off: usize) -> Style {
        let i = self.runs.partition_point(|r| r.end <= off);
        match self.runs.get(i) {
            Some(r) if r.start <= off => r.style,
            _ => Style::default(),
        }
    }

    /// The source offset of the line that holds byte `off` of the text.
    pub fn source_of(&self, off: usize) -> usize {
        let i = self.lines.partition_point(|l| l.0 <= off);
        i.checked_sub(1).map_or(0, |i| self.lines[i].1)
    }

    /// The start of the last line that comes from source offset `src` or before it.
    pub fn at_source(&self, src: usize) -> usize {
        let i = self.lines.partition_point(|l| l.1 <= src);
        let Some(i) = i.checked_sub(1) else {
            return 0;
        };
        // The first of the lines from there.
        let s = self.lines[i].1;
        self.lines[self.lines.partition_point(|l| l.1 < s)].0
    }
}

/// Lays the Markdown `src` out for `width` columns (at least `MIN_WIDTH`).
pub(super) fn render(src: &str, width: usize) -> Rendered {
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let width = width.max(MIN_WIDTH);
    let mut l = Layout::new(width);
    for (event, range) in Parser::new_ext(src, opts).into_offset_iter() {
        l.event(event, range.start);
    }
    l.flush();
    Rendered {
        text: l.text.into_bytes(),
        runs: l.runs,
        lines: l.lines,
        width,
    }
}

type Chars = Vec<(char, Style)>;

fn chars(s: &str, style: Style) -> Chars {
    s.chars().map(|c| (c, style)).collect()
}

/// A block that puts a prefix in front of each of its lines.
struct Container {
    /// The prefix of the first line (a list item's bullet) until it is used.
    first: Option<Chars>,
    /// The prefix of the other lines.
    rest: Chars,
    item: bool,
}

impl Container {
    fn width(&self) -> usize {
        self.first.as_ref().unwrap_or(&self.rest).len()
    }
}

/// A code block's (or HTML block's) text, drawn as it is.
struct Verbatim {
    text: String,
    style: Style,
    /// Where each piece of `text` starts in it and in the source, so that each line keeps
    /// its own place.
    marks: Vec<(usize, usize)>,
}

impl Verbatim {
    fn push(&mut self, s: &str, at: usize) {
        self.marks.push((self.text.len(), at));
        self.text.push_str(s);
    }

    /// The source offset of byte `p` of `text`.
    fn source(&self, p: usize) -> Option<usize> {
        let i = self.marks.partition_point(|m| m.0 <= p).checked_sub(1)?;
        let (t, src) = self.marks[i];
        Some(src + (p - t))
    }
}

struct Table {
    aligns: Vec<Alignment>,
    rows: Vec<Vec<Chars>>,
    /// Where each row starts in the source.
    starts: Vec<usize>,
    row: Vec<Chars>,
    /// Rows that are the header.
    head: usize,
    in_head: bool,
}

struct Layout {
    width: usize,
    text: String,
    runs: Vec<Run>,
    lines: Vec<(usize, usize)>,
    containers: Vec<Container>,
    /// The paragraph (heading, list item, table cell) being collected.
    inline: Chars,
    /// An empty line goes before the next line: a block ended.
    gap: bool,
    /// Source offset of the block being laid out.
    src: usize,
    strong: u32,
    emphasis: u32,
    strike: u32,
    link: u32,
    image: u32,
    heading: Option<HeadingLevel>,
    /// A code block's (or HTML block's) text so far.
    verbatim: Option<Verbatim>,
    /// The next number of each list, None for bullets.
    lists: Vec<Option<u64>>,
    table: Option<Table>,
}

impl Layout {
    fn new(width: usize) -> Layout {
        Layout {
            width,
            text: String::new(),
            runs: Vec::new(),
            lines: Vec::new(),
            containers: Vec::new(),
            inline: Vec::new(),
            gap: false,
            src: 0,
            strong: 0,
            emphasis: 0,
            strike: 0,
            link: 0,
            image: 0,
            heading: None,
            verbatim: None,
            lists: Vec::new(),
            table: None,
        }
    }

    /// The style of inline text here.
    fn style(&self) -> Style {
        let in_head = self.table.as_ref().is_some_and(|t| t.in_head);
        Style {
            ink: if self.image > 0 {
                Ink::Dim
            } else if self.link > 0 {
                Ink::Link
            } else if self.heading.is_some() {
                Ink::Heading
            } else {
                Ink::Text
            },
            bold: self.strong > 0 || self.heading.is_some() || in_head,
            italic: self.emphasis > 0,
            underline: self.link > 0 && self.image == 0,
            strike: self.strike > 0,
            band: Band::None,
        }
    }

    fn push(&mut self, s: &str, style: Style) {
        self.inline.extend(s.chars().map(|c| (c, style)));
    }

    fn event(&mut self, event: Event, at: usize) {
        match event {
            Event::Start(tag) => self.start(tag, at),
            Event::End(tag) => self.end(tag),
            Event::Text(t) => match &mut self.verbatim {
                Some(v) => v.push(&t, at),
                None => self.push(&t, self.style()),
            },
            Event::Code(t) => {
                let style = Style {
                    ink: Ink::Code,
                    band: Band::Inline,
                    ..self.style()
                };
                self.push(&t, style);
            }
            Event::Html(t) => match &mut self.verbatim {
                Some(v) => v.push(&t, at),
                None => self.push(&t, DIM),
            },
            Event::InlineHtml(t) => self.push(&t, DIM),
            Event::SoftBreak => self.push(" ", self.style()),
            Event::HardBreak => self.push("\n", self.style()),
            Event::Rule => {
                self.flush();
                self.src = at;
                let w = self.width.saturating_sub(self.prefix_width());
                self.line(chars(&"─".repeat(w), DIM), PLAIN);
                self.gap = true;
            }
            Event::TaskListMarker(done) => {
                if let Some(c) = self.containers.last_mut()
                    && c.item
                    && c.first.is_some()
                {
                    c.first = Some(chars(if done { "☑ " } else { "☐ " }, PLAIN));
                }
            }
            Event::FootnoteReference(t) | Event::InlineMath(t) | Event::DisplayMath(t) => {
                self.push(&t, self.style());
            }
        }
    }

    fn start(&mut self, tag: Tag, at: usize) {
        match tag {
            Tag::Paragraph | Tag::Heading { .. } | Tag::Table(_) | Tag::Item => {
                self.flush();
                self.src = at;
                match tag {
                    Tag::Heading { level, .. } => self.heading = Some(level),
                    Tag::Table(aligns) => {
                        self.table = Some(Table {
                            aligns,
                            rows: Vec::new(),
                            starts: Vec::new(),
                            row: Vec::new(),
                            head: 0,
                            in_head: false,
                        })
                    }
                    Tag::Item => {
                        self.gap_line();
                        let marker = match self.lists.last_mut() {
                            Some(Some(n)) => {
                                *n += 1;
                                format!("{}. ", *n - 1)
                            }
                            _ => "• ".to_string(),
                        };
                        let w = marker.chars().count();
                        self.containers.push(Container {
                            first: Some(chars(&marker, PLAIN)),
                            rest: chars(&" ".repeat(w), PLAIN),
                            item: true,
                        });
                    }
                    _ => {}
                }
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.gap_line();
                let bar = chars("│ ", DIM);
                self.containers.push(Container {
                    first: None,
                    rest: bar,
                    item: false,
                });
            }
            Tag::CodeBlock(_) | Tag::HtmlBlock => {
                self.flush();
                self.src = at;
                let style = if matches!(tag, Tag::HtmlBlock) {
                    DIM
                } else {
                    CODE_BLOCK
                };
                self.verbatim = Some(Verbatim {
                    text: String::new(),
                    style,
                    marks: Vec::new(),
                });
            }
            Tag::List(first) => {
                self.flush();
                self.lists.push(first);
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.in_head |= matches!(tag, Tag::TableHead);
                    t.starts.push(at);
                }
            }
            Tag::Emphasis => self.emphasis += 1,
            Tag::Strong => self.strong += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Link { .. } => self.link += 1,
            Tag::Image { .. } => {
                self.image += 1;
                self.push("[image: ", DIM);
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush();
                self.gap = true;
            }
            TagEnd::Heading(level) => {
                let widest = self.flush();
                let rule = match level {
                    HeadingLevel::H1 => Some("═"),
                    HeadingLevel::H2 => Some("─"),
                    _ => None,
                };
                if let Some(rule) = rule {
                    let style = Style {
                        ink: Ink::Heading,
                        ..PLAIN
                    };
                    self.line(chars(&rule.repeat(widest.max(1)), style), PLAIN);
                }
                self.heading = None;
                self.gap = true;
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.containers.pop();
                self.gap = true;
            }
            TagEnd::CodeBlock | TagEnd::HtmlBlock => {
                if let Some(v) = self.verbatim.take() {
                    let text = v.text.strip_suffix('\n').unwrap_or(&v.text);
                    let mut p = 0;
                    for l in text.split('\n') {
                        if let Some(src) = v.source(p) {
                            self.src = src;
                        }
                        p += l.len() + 1;
                        let l = l.strip_suffix('\r').unwrap_or(l);
                        self.line(chars(l, v.style), v.style);
                    }
                }
                self.gap = true;
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
                // A list inside a list item is part of the item: no empty line after it.
                if !self.containers.iter().any(|c| c.item) {
                    self.gap = true;
                }
            }
            TagEnd::Item => {
                self.flush();
                self.containers.pop();
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.table_lines(t);
                }
                self.gap = true;
            }
            TagEnd::TableHead => {
                if let Some(t) = &mut self.table {
                    t.rows.push(std::mem::take(&mut t.row));
                    t.head = t.rows.len();
                    t.in_head = false;
                }
            }
            TagEnd::TableRow => {
                if let Some(t) = &mut self.table {
                    t.rows.push(std::mem::take(&mut t.row));
                }
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.inline);
                if let Some(t) = &mut self.table {
                    t.row.push(cell);
                }
            }
            TagEnd::Emphasis => self.emphasis = self.emphasis.saturating_sub(1),
            TagEnd::Strong => self.strong = self.strong.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link => self.link = self.link.saturating_sub(1),
            TagEnd::Image => {
                self.push("]", DIM);
                self.image = self.image.saturating_sub(1);
            }
            _ => {}
        }
    }

    fn prefix_width(&self) -> usize {
        self.containers.iter().map(Container::width).sum()
    }

    /// The prefix of the next line. A list item's bullet is used up by its first line; an
    /// empty line gets none (and no trailing spaces).
    fn prefix(&mut self, empty: bool) -> Chars {
        let mut p = Chars::new();
        for c in &mut self.containers {
            match c.first.take() {
                Some(first) if !empty => p.extend(first),
                first => {
                    c.first = first;
                    p.extend(c.rest.iter().copied());
                }
            }
        }
        if empty {
            while p.last().is_some_and(|(c, _)| *c == ' ') {
                p.pop();
            }
        }
        p
    }

    /// Writes a line of the current block: its prefix, then `content`. `nl` is the style of
    /// its line break.
    fn line(&mut self, content: Chars, nl: Style) {
        self.gap_line();
        let mut l = self.prefix(false);
        l.extend(content);
        let src = self.lines.last().map_or(self.src, |p| p.1.max(self.src));
        self.write(l, nl, src);
    }

    /// Writes the empty line a block that ended asked for, if any: before a container starts,
    /// so that it does not get the container's prefix.
    fn gap_line(&mut self) {
        if std::mem::take(&mut self.gap)
            && let Some(&(_, src)) = self.lines.last()
        {
            // From the same place as the line before it, so a place maps to the block's text.
            let p = self.prefix(true);
            self.write(p, PLAIN, src);
        }
    }

    fn write(&mut self, l: Chars, nl: Style, src: usize) {
        self.lines.push((self.text.len(), src));
        for (c, style) in l.into_iter().chain([('\n', nl)]) {
            let start = self.text.len();
            self.text.push(c);
            let end = self.text.len();
            if style == PLAIN {
                continue;
            }
            match self.runs.last_mut() {
                Some(r) if r.end == start && r.style == style => r.end = end,
                _ => self.runs.push(Run { start, end, style }),
            }
        }
    }

    /// Writes the paragraph collected so far, wrapped. Returns its widest line's width.
    fn flush(&mut self) -> usize {
        if self.inline.is_empty() {
            return 0;
        }
        let text = std::mem::take(&mut self.inline);
        let column = self
            .width
            .saturating_sub(self.prefix_width())
            .max(MIN_COLUMN);
        let mut widest = 0;
        for l in wrap(&text, column) {
            widest = widest.max(l.len());
            self.line(l, PLAIN);
        }
        widest
    }

    fn table_lines(&mut self, t: Table) {
        let cols = t.rows.iter().map(Vec::len).max().unwrap_or(0);
        if cols == 0 {
            return;
        }
        let widths: Vec<usize> = (0..cols)
            .map(|c| {
                t.rows
                    .iter()
                    .map(|r| r.get(c).map_or(0, Vec::len))
                    .max()
                    .unwrap_or(0)
                    .max(1)
            })
            .collect();
        let border = |l: &str, m: &str, r: &str| {
            let mut s = l.to_string();
            for (i, w) in widths.iter().enumerate() {
                if i > 0 {
                    s.push_str(m);
                }
                s.push_str(&"─".repeat(w + 2));
            }
            s.push_str(r);
            chars(&s, DIM)
        };
        self.line(border("┌", "┬", "┐"), PLAIN);
        for (i, row) in t.rows.iter().enumerate() {
            if i == t.head && i > 0 {
                self.line(border("├", "┼", "┤"), PLAIN);
            }
            if let Some(&src) = t.starts.get(i) {
                self.src = src;
            }
            let mut l = chars("│", DIM);
            for (c, w) in widths.iter().enumerate() {
                let cell = row.get(c).map_or(&[][..], Vec::as_slice);
                let pad = w - cell.len();
                let before = match t.aligns.get(c) {
                    Some(Alignment::Right) => pad,
                    Some(Alignment::Center) => pad / 2,
                    _ => 0,
                };
                l.extend(chars(&" ".repeat(1 + before), PLAIN));
                l.extend(cell.iter().copied());
                l.extend(chars(&" ".repeat(1 + pad - before), PLAIN));
                l.extend(chars("│", DIM));
            }
            self.line(l, PLAIN);
        }
        self.line(border("└", "┴", "┘"), PLAIN);
    }
}

/// `text` cut into lines of at most `column` characters: at spaces where it can be, through a
/// word longer than that, and at every `\n`.
fn wrap(text: &[(char, Style)], column: usize) -> Vec<Chars> {
    let mut out = Vec::new();
    for part in text.split(|(c, _)| *c == '\n') {
        let mut line = Chars::new();
        // The style of the last space before the word (a link's is underlined).
        let mut space = PLAIN;
        let mut i = 0;
        while i < part.len() {
            if part[i].0 == ' ' {
                space = part[i].1;
                i += 1;
                continue;
            }
            let end = part[i..]
                .iter()
                .position(|(c, _)| *c == ' ')
                .map_or(part.len(), |p| i + p);
            let word = &part[i..end];
            i = end;
            if !line.is_empty() && line.len() + 1 + word.len() <= column {
                line.push((' ', space));
                line.extend_from_slice(word);
            } else {
                if !line.is_empty() {
                    out.push(std::mem::take(&mut line));
                }
                let mut rest = word;
                while rest.len() > column {
                    out.push(rest[..column].to_vec());
                    rest = &rest[column..];
                }
                line.extend_from_slice(rest);
            }
        }
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rendered lines.
    fn lines(r: &Rendered) -> Vec<String> {
        let text = std::str::from_utf8(&r.text).unwrap();
        let mut v: Vec<String> = text.split('\n').map(str::to_string).collect();
        assert_eq!(
            v.pop().as_deref(),
            Some(""),
            "the text ends in a line break"
        );
        v
    }

    #[test]
    fn blocks() {
        let src = "# Title\n\nSome **bold** and *it* text.\n\n- one\n- two\n  - inner\n\n1. first\n2. second\n\n- [ ] todo\n- [x] done\n\n> quoted\n\n```rust\nfn x() {}\n```\n\n---\n";
        let rule = "─".repeat(30);
        assert_eq!(
            lines(&render(src, 30)),
            [
                "Title",
                "═════",
                "",
                "Some bold and it text.",
                "",
                "• one",
                "• two",
                "  • inner",
                "",
                "1. first",
                "2. second",
                "",
                "☐ todo",
                "☑ done",
                "",
                "│ quoted",
                "",
                "fn x() {}",
                "",
                rule.as_str(),
            ]
        );
    }

    #[test]
    fn wrapping() {
        assert_eq!(
            lines(&render("aaa bbb ccc ddd eee fff ggg hhh iii jjj kkk", 20)),
            ["aaa bbb ccc ddd eee", "fff ggg hhh iii jjj", "kkk"]
        );
        assert_eq!(
            lines(&render("- aaa bbb ccc ddd eee fff ggg hhh", 20)),
            ["• aaa bbb ccc ddd", "  eee fff ggg hhh"]
        );
        assert_eq!(
            lines(&render("> aaa bbb ccc ddd eee fff ggg hhh", 20)),
            ["│ aaa bbb ccc ddd", "│ eee fff ggg hhh"]
        );
        let long = "x".repeat(45);
        assert_eq!(
            lines(&render(&long, 20)),
            ["x".repeat(20), "x".repeat(20), "x".repeat(5)]
        );
    }

    #[test]
    fn tables() {
        let src = "| Name | Key |\n|:-----|----:|\n| Copy | F5 |\n| View | F3 |\n";
        assert_eq!(
            lines(&render(src, 40)),
            [
                "┌──────┬─────┐",
                "│ Name │ Key │",
                "├──────┼─────┤",
                "│ Copy │  F5 │",
                "│ View │  F3 │",
                "└──────┴─────┘",
            ]
        );
    }

    #[test]
    fn code_and_tables_are_not_wrapped() {
        let code = format!("```\n{}\n```\n", "y".repeat(50));
        assert_eq!(lines(&render(&code, 20)), ["y".repeat(50)]);
        let wide = format!("| {} |\n|---|\n| z |\n", "w".repeat(30));
        let rows = lines(&render(&wide, 20));
        assert_eq!(rows.len(), 5);
        assert!(rows.iter().all(|l| l.chars().count() == 34), "{rows:?}");
    }

    #[test]
    fn styles() {
        let r = render(
            "# H\n\nSome **bold** `code` [link](http://x) ~~gone~~\n\n```\nblock\n```\n",
            80,
        );
        let text = std::str::from_utf8(&r.text).unwrap();
        let at = |s: &str| text.find(s).unwrap();
        assert_eq!(
            r.style_at(at("H")),
            Style {
                ink: Ink::Heading,
                bold: true,
                ..Style::default()
            }
        );
        assert_eq!(r.style_at(at("Some")), Style::default());
        assert!(r.style_at(at("bold")).bold);
        assert_eq!(
            r.style_at(at("code")),
            Style {
                ink: Ink::Code,
                band: Band::Inline,
                ..Style::default()
            }
        );
        assert_eq!(
            r.style_at(at("link")),
            Style {
                ink: Ink::Link,
                underline: true,
                ..Style::default()
            }
        );
        assert!(r.style_at(at("gone")).strike);
        assert_eq!(r.style_at(at("block")).band, Band::Block);
        assert!(!text.contains("http"));
    }

    #[test]
    fn long_code_blocks_and_tables_keep_the_place_per_line() {
        let body: String = (0..300).map(|i| format!("line{i}\n")).collect();
        let src = format!("# T\n\n```\n{body}```\n\n| A |\n|---|\n| r1 |\n| r2 |\n");
        let r = render(&src, 80);
        let text = std::str::from_utf8(&r.text).unwrap().to_string();
        for needle in ["line150\n", "│ r2"] {
            let at = text.find(needle).unwrap();
            let in_src = src.find(needle.trim_start_matches("│ ")).unwrap();
            assert!(r.source_of(at) <= in_src, "{needle}");
            assert!(
                in_src - r.source_of(at) < 8,
                "{needle}: same line of the source"
            );
            assert_eq!(r.at_source(r.source_of(at)), at, "{needle}: and back");
        }
    }

    #[test]
    fn source_offsets() {
        let src = "# A\n\npara one\n\npara two\n";
        let r = render(src, 80);
        let text = std::str::from_utf8(&r.text).unwrap();
        let two = text.find("para two").unwrap();
        assert_eq!(r.source_of(two), src.find("para two").unwrap());
        assert_eq!(r.at_source(src.find("para two").unwrap()), two);
        assert_eq!(r.at_source(0), 0);
        assert_eq!(r.at_source(src.len()), two);
    }
}
