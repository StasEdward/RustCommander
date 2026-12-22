//! Hotkeys: key combinations, the ones the user changed (`[Hotkeys]` in the settings file)
//! and the map from keys to commands that the defaults and those changes give.
//!
//! Commands are known here by name only (`cm_Copy`). What they do, and their default keys,
//! is the app's.

use crate::ini::Ini;
use std::fmt;

/// A key with its modifiers. `vk` is a Windows virtual key code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub vk: u16,
}

const ESC: u16 = 0x1B;
const TAB: u16 = 0x09;
const SPACE: u16 = 0x20;
const INSERT: u16 = 0x2D;
const F1: u16 = 0x70;
const F4: u16 = 0x73;
const F24: u16 = 0x87;

/// The names of the keys other than letters, digits and function keys. Those of the
/// punctuation keys are what they type on a US keyboard, whatever the layout.
const KEYS: [(&str, u16); 42] = [
    ("Enter", 0x0D),
    ("Space", SPACE),
    ("Backspace", 0x08),
    ("Esc", ESC),
    ("Tab", TAB),
    ("Insert", INSERT),
    ("Del", 0x2E),
    ("Home", 0x24),
    ("End", 0x23),
    ("PgUp", 0x21),
    ("PgDn", 0x22),
    ("Up", 0x26),
    ("Down", 0x28),
    ("Left", 0x25),
    ("Right", 0x27),
    ("Menu", 0x5D),
    ("Num 0", 0x60),
    ("Num 1", 0x61),
    ("Num 2", 0x62),
    ("Num 3", 0x63),
    ("Num 4", 0x64),
    ("Num 5", 0x65),
    ("Num 6", 0x66),
    ("Num 7", 0x67),
    ("Num 8", 0x68),
    ("Num 9", 0x69),
    ("Num *", 0x6A),
    ("Num +", 0x6B),
    ("Num -", 0x6D),
    ("Num .", 0x6E),
    ("Num /", 0x6F),
    (";", 0xBA),
    ("=", 0xBB),
    (",", 0xBC),
    ("-", 0xBD),
    (".", 0xBE),
    ("/", 0xBF),
    ("`", 0xC0),
    ("[", 0xDB),
    ("\\", 0xDC),
    ("]", 0xDD),
    ("'", 0xDE),
];

fn key_from(name: &str) -> Option<u16> {
    let name: String = name.chars().filter(|c| !c.is_whitespace()).collect();
    if let [c] = name.as_bytes()
        && c.is_ascii_alphanumeric()
    {
        return Some(u16::from(c.to_ascii_uppercase()));
    }
    if let Some(n) = name.strip_prefix(['F', 'f'])
        && let Ok(n @ 1..=24) = n.parse::<u16>()
    {
        return Some(F1 + n - 1);
    }
    let same = |known: &str| known.replace(' ', "").eq_ignore_ascii_case(&name);
    KEYS.iter().find(|(known, _)| same(known)).map(|k| k.1)
}

/// `text` without a leading `modifier` and the plus after it.
fn after_modifier<'a>(text: &'a str, modifier: &str) -> Option<&'a str> {
    let head = text.get(..modifier.len())?;
    if !head.eq_ignore_ascii_case(modifier) {
        return None;
    }
    let rest = text[modifier.len()..].trim_start().strip_prefix('+')?;
    Some(rest.trim_start())
}

impl Chord {
    /// Reads `Ctrl+Shift+F3`: modifiers in any order, any case. None for a key without a
    /// name here and for a modifier alone or given twice.
    pub fn parse(text: &str) -> Option<Chord> {
        let mut chord = Chord {
            ctrl: false,
            alt: false,
            shift: false,
            vk: 0,
        };
        let mut rest = text.trim();
        loop {
            let (flag, after) = if let Some(after) = after_modifier(rest, "Ctrl") {
                (&mut chord.ctrl, after)
            } else if let Some(after) = after_modifier(rest, "Alt") {
                (&mut chord.alt, after)
            } else if let Some(after) = after_modifier(rest, "Shift") {
                (&mut chord.shift, after)
            } else {
                break;
            };
            if std::mem::replace(flag, true) {
                return None;
            }
            rest = after;
        }
        chord.vk = key_from(rest)?;
        Some(chord)
    }

    /// Why no command can have this key; None: one can.
    pub fn refusal(self) -> Option<&'static str> {
        // Letters, digits and the punctuation keys.
        let types = matches!(self.vk, 0x30..=0x39 | 0x41..=0x5A | 0xBA..=0xC0 | 0xDB..=0xDE);
        let num_digit = matches!(self.vk, 0x60..=0x69);
        let windows = self.alt && (matches!(self.vk, F4 | TAB | ESC | SPACE) || num_digit)
            || self.ctrl && self.vk == ESC;
        if windows {
            return Some("Used by Windows");
        }
        if self.alt && types {
            return Some(if self.ctrl {
                "Quick search by name"
            } else {
                "Opens the menus"
            });
        }
        if self.ctrl || self.alt {
            return None;
        }
        match self.vk {
            _ if types || num_digit => Some("Types into the command line"),
            0x6E | 0x6F => Some("Types into the command line"), // Num . and Num /
            INSERT if !self.shift => Some("Used by the file list"),
            // Backspace, Tab, Enter, Esc, Space, PgUp to Down.
            0x08 | TAB | 0x0D | ESC | SPACE..=0x28 => Some("Used by the file list"),
            _ => None,
        }
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (on, name) in [
            (self.ctrl, "Ctrl+"),
            (self.alt, "Alt+"),
            (self.shift, "Shift+"),
        ] {
            if on {
                f.write_str(name)?;
            }
        }
        match self.vk {
            0x30..=0x39 | 0x41..=0x5A => write!(f, "{}", char::from(self.vk as u8)),
            F1..=F24 => write!(f, "F{}", self.vk - F1 + 1),
            vk => match KEYS.iter().find(|k| k.1 == vk) {
                Some((name, _)) => f.write_str(name),
                None => write!(f, "?{vk:02X}"), // not from `parse`; it does not read this either
            },
        }
    }
}

/// The commands and their default keys (`F8 | Del`; empty: none), in the order of the page.
pub type Defaults = [(&'static str, &'static str)];

/// Between the keys of a command, in the file too: a comma is a key (`Ctrl+,`).
const SEPARATOR: &str = " | ";
const SECTION: &str = "Hotkeys";

/// The keys of a line, without those that cannot be read or assigned.
fn read_keys(text: &str) -> Vec<Chord> {
    let mut keys = Vec::new();
    for chord in text.split(SEPARATOR.trim()).filter_map(Chord::parse) {
        if chord.refusal().is_none() && !keys.contains(&chord) {
            keys.push(chord);
        }
    }
    keys
}

/// What the user changed: a command and all the keys it has instead of its default ones.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hotkeys {
    /// In the order of the file. Commands that are not known stay, and do nothing.
    lines: Vec<(String, Vec<Chord>)>,
    /// Lines with text that cannot be used, as they are in the file: a newer version may know
    /// it, and a slip of the pen can be put right. Each stays until its command changes.
    kept: Vec<(String, String)>,
}

impl Hotkeys {
    /// A line that names keys of which none can be used is as if it were not there; an empty
    /// one says that the command has no keys.
    pub fn read(ini: &Ini) -> Hotkeys {
        let mut own = Hotkeys::default();
        for (name, text) in ini.entries(SECTION) {
            let keys = read_keys(text);
            let named = text
                .split(SEPARATOR.trim())
                .filter(|k| !k.trim().is_empty());
            if named.count() != keys.len() {
                own.kept.push((name.to_string(), text.to_string()));
            }
            if !keys.is_empty() || text.trim().is_empty() {
                own.lines.push((name.to_string(), keys));
            }
        }
        own
    }

    /// Replaces the section; with nothing changed there is none.
    pub fn write(&self, ini: &mut Ini) {
        ini.remove_section(SECTION);
        for (name, keys) in &self.lines {
            let keys: Vec<String> = keys.iter().map(Chord::to_string).collect();
            ini.set(SECTION, name, &keys.join(SEPARATOR));
        }
        for (name, text) in &self.kept {
            // Not when `settle` took a key from the line.
            if self.line(name).is_none_or(|keys| *keys == read_keys(text)) {
                ini.set(SECTION, name, text);
            }
        }
    }

    fn line(&self, name: &str) -> Option<&Vec<Chord>> {
        let line = self.lines.iter().find(|l| l.0.eq_ignore_ascii_case(name));
        line.map(|l| &l.1)
    }

    /// Gives `chord` to the command `name`, after the keys it has, and takes it from the
    /// command that had it.
    pub fn assign(&mut self, defaults: &Defaults, name: &str, chord: Chord) {
        let map = self.settle(defaults);
        if let Found::Command(owner) = map.find(chord) {
            self.set(defaults, owner, without(map.keys(owner), chord));
        }
        let mut keys = without(map.keys(name), chord);
        keys.push(chord);
        self.set(defaults, name, keys);
    }

    /// Takes `chord` from the command `name`.
    pub fn remove(&mut self, defaults: &Defaults, name: &str, chord: Chord) {
        let map = self.settle(defaults);
        self.set(defaults, name, without(map.keys(name), chord));
    }

    /// Leaves in each line only the keys its command really has: a key that a second line
    /// names as well would come to that one once the first gives it up.
    fn settle(&mut self, defaults: &Defaults) -> Keymap {
        let map = Keymap::new(defaults, self);
        for (name, keys) in &mut self.lines {
            if defaults.iter().any(|d| d.0.eq_ignore_ascii_case(name)) {
                *keys = map.keys(name).to_vec();
            }
        }
        map
    }

    /// The keys of a command from now on. The same as its default ones: no line.
    fn set(&mut self, defaults: &Defaults, name: &str, keys: Vec<Chord>) {
        self.kept.retain(|k| !k.0.eq_ignore_ascii_case(name));
        let default = defaults.iter().find(|d| d.0.eq_ignore_ascii_case(name));
        let default = default.map_or_else(Vec::new, |d| read_keys(d.1));
        let same = keys.len() == default.len() && keys.iter().all(|k| default.contains(k));
        let at = self
            .lines
            .iter()
            .position(|l| l.0.eq_ignore_ascii_case(name));
        match at {
            Some(at) if same => drop(self.lines.remove(at)),
            Some(at) => self.lines[at].1 = keys,
            None if same => {}
            None => self.lines.push((name.to_string(), keys)),
        }
    }
}

fn without(keys: &[Chord], chord: Chord) -> Vec<Chord> {
    keys.iter().copied().filter(|k| *k != chord).collect()
}

/// What a key does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    Command(&'static str),
    /// It is a default key that the user took off: it does nothing.
    Freed,
    /// It never was a hotkey.
    None,
}

/// Which command has which keys.
#[derive(Clone, Debug)]
pub struct Keymap {
    commands: Vec<(&'static str, Vec<Chord>)>,
    freed: Vec<Chord>,
}

impl Keymap {
    /// The user's lines come first, in their order, then the defaults of the commands
    /// without one. A key that is taken is not given a second time.
    pub fn new(defaults: &Defaults, own: &Hotkeys) -> Keymap {
        let mut taken: Vec<Chord> = Vec::new();
        let mut claim = |keys: &[Chord]| {
            let mut got = Vec::new();
            for key in keys {
                if !taken.contains(key) {
                    taken.push(*key);
                    got.push(*key);
                }
            }
            got
        };
        let mut commands: Vec<_> = defaults.iter().map(|d| (d.0, Vec::new())).collect();
        for (name, keys) in &own.lines {
            let known = commands.iter_mut().find(|c| c.0.eq_ignore_ascii_case(name));
            if let Some(command) = known {
                command.1 = claim(keys);
            }
        }
        let mut freed = Vec::new();
        for (command, (name, text)) in commands.iter_mut().zip(defaults) {
            let keys = read_keys(text);
            if own.line(name).is_none() {
                command.1 = claim(&keys);
            }
            freed.extend(keys);
        }
        freed.retain(|key| !taken.contains(key));
        Keymap { commands, freed }
    }

    pub fn find(&self, chord: Chord) -> Found {
        match self.commands.iter().find(|c| c.1.contains(&chord)) {
            Some((name, _)) => Found::Command(name),
            None if self.freed.contains(&chord) => Found::Freed,
            None => Found::None,
        }
    }

    /// The keys of a command, the one to show first.
    pub fn keys(&self, name: &str) -> &[Chord] {
        let command = self
            .commands
            .iter()
            .find(|c| c.0.eq_ignore_ascii_case(name));
        command.map_or(&[], |c| &c.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: &Defaults = &[
        ("cm_Copy", "F5"),
        ("cm_PackFiles", "Alt+F5"),
        ("cm_Delete", "F8 | Del"),
        ("cm_MatchSrc", ""),
    ];
    fn c(s: &str) -> Chord {
        Chord::parse(s).unwrap()
    }
    fn from(text: &str) -> Hotkeys {
        Hotkeys::read(&Ini::parse(text))
    }

    #[test]
    fn chords_read_back_as_written() {
        for s in [
            "F5",
            "Alt+F5",
            "Ctrl+Shift+F3",
            "Ctrl+,",
            "Ctrl+\\",
            "Ctrl+-",
            "Num +",
            "Num -",
            "Num *",
            "Ctrl+Num +",
            "Alt+Shift+Enter",
            "Shift+Del",
            "Menu",
            "Ctrl+PgDn",
            "Alt+Left",
        ] {
            assert_eq!(c(s).to_string(), s);
        }
        assert_eq!(c("shift + ctrl+f3"), c("Ctrl+Shift+F3"));
        assert_eq!(c("Ctrl+Num+"), c("Ctrl+Num +"));
        for s in ["", "Ctrl", "Ctrl+", "F25", "Hyper+A", "Ctrl+Ctrl+A"] {
            assert_eq!(Chord::parse(s), None, "{s}");
        }
    }

    #[test]
    fn text_that_cannot_be_read_stays_in_the_file() {
        let saved = |own: &Hotkeys| {
            let mut ini = Ini::default();
            own.write(&mut ini);
            let text = |name| ini.get("Hotkeys", name).map(str::to_string);
            ["cm_Future", "cm_Copy", "cm_Delete"].map(text)
        };
        let some = |s: &str| Some(s.to_string());
        let mut own =
            from("[Hotkeys]\ncm_Future=Win+F5\ncm_Copy=F9 | Crtl+F5\ncm_Delete=nonsense\n");
        let all = [some("Win+F5"), some("F9 | Crtl+F5"), some("nonsense")];
        assert_eq!(saved(&own), all);
        // Another command changes: the lines are as they were.
        own.assign(D, "cm_MatchSrc", c("F11"));
        assert_eq!(saved(&own), all);
        // Its own keys change: the line is written anew, or goes.
        own.assign(D, "cm_Copy", c("F12"));
        own.remove(D, "cm_Delete", c("Del"));
        assert_eq!(saved(&own), [some("Win+F5"), some("F9 | F12"), some("F8")]);
        own.assign(D, "cm_Delete", c("Del"));
        assert_eq!(saved(&own), [some("Win+F5"), some("F9 | F12"), None]);
    }

    #[test]
    fn fixed_keys_say_why() {
        for (s, why) in [
            ("A", "Types into the command line"),
            ("Shift+7", "Types into the command line"),
            ("Num 5", "Types into the command line"),
            ("Num /", "Types into the command line"),
            ("Enter", "Used by the file list"),
            ("Shift+Up", "Used by the file list"),
            ("Insert", "Used by the file list"),
            ("Alt+F", "Opens the menus"),
            ("Ctrl+Alt+K", "Quick search by name"),
            ("Alt+F4", "Used by Windows"),
            ("Ctrl+Esc", "Used by Windows"),
            ("Alt+Num 5", "Used by Windows"),
            ("Alt+Shift+Tab", "Used by Windows"),
        ] {
            assert_eq!(c(s).refusal(), Some(why), "{s}");
        }
        for s in [
            "Num +",
            "Alt+Left",
            "Alt+Enter",
            "Ctrl+Tab",
            "Shift+Insert",
            "Del",
            "Ctrl+7",
            "F10",
            "Menu",
        ] {
            assert_eq!(c(s).refusal(), None, "{s}");
        }
    }

    #[test]
    fn assigning_takes_the_key_from_its_owner() {
        let mut h = Hotkeys::default();
        h.assign(D, "cm_PackFiles", c("F5"));
        let m = Keymap::new(D, &h);
        assert_eq!(m.find(c("F5")), Found::Command("cm_PackFiles"));
        assert_eq!(m.keys("cm_PackFiles"), [c("Alt+F5"), c("F5")]);
        assert!(m.keys("cm_Copy").is_empty());
        let mut ini = Ini::new();
        h.write(&mut ini);
        assert_eq!(ini.get("Hotkeys", "cm_PackFiles"), Some("Alt+F5 | F5"));
        assert_eq!(ini.get("Hotkeys", "cm_Copy"), Some(""));
        assert_eq!(
            Keymap::new(D, &Hotkeys::read(&ini)).find(c("F5")),
            Found::Command("cm_PackFiles")
        );
    }

    #[test]
    fn back_to_the_default_is_no_difference() {
        let mut h = Hotkeys::default();
        h.assign(D, "cm_PackFiles", c("F8"));
        h.assign(D, "cm_Delete", c("F8")); // now "Del | F8": the same keys in another order
        assert_eq!(h, Hotkeys::default());
    }

    #[test]
    fn a_default_key_taken_off_is_freed() {
        let mut h = Hotkeys::default();
        h.remove(D, "cm_Delete", c("F8"));
        let m = Keymap::new(D, &h);
        assert_eq!(m.find(c("F8")), Found::Freed);
        assert_eq!(m.find(c("Del")), Found::Command("cm_Delete"));
        assert_eq!(m.find(c("Ctrl+F8")), Found::None);
    }

    #[test]
    fn bad_lines_do_no_harm() {
        let h = from(
            "[Hotkeys]\ncm_Copy=nonsense\ncm_MatchSrc=A | F9\ncm_Future=F5\ncm_PackFiles=F9 | F8\n",
        );
        let m = Keymap::new(D, &h);
        assert_eq!(m.find(c("F5")), Found::Command("cm_Copy")); // unknown command claims nothing
        assert_eq!(m.keys("cm_MatchSrc"), [c("F9")]); // the first line has it
        assert_eq!(m.keys("cm_PackFiles"), [c("F8")]); // beats the default of Delete
        assert_eq!(m.keys("cm_Delete"), [c("Del")]);
        let mut ini = Ini::new();
        h.write(&mut ini);
        assert_eq!(ini.get("Hotkeys", "cm_Future"), Some("F5"));
        Hotkeys::default().write(&mut ini);
        assert!(ini.entries("Hotkeys").is_empty());
    }
}
