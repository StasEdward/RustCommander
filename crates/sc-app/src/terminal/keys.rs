//! What a key, a mouse event or a paste sends to a program in the console, as xterm sends it.

use alacritty_terminal::term::TermMode;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

impl Mods {
    /// xterm's number for them (1: none).
    fn code(self) -> u8 {
        1 + u8::from(self.shift) + 2 * u8::from(self.alt) + 4 * u8::from(self.ctrl)
    }
}

/// What a key sends that gives no character (arrows, F-keys, ...); None: it gives one, or
/// sends nothing.
pub fn key(vk: VIRTUAL_KEY, mods: Mods, mode: TermMode) -> Option<Vec<u8>> {
    let m = mods.code();
    // ESC [ A, with modifiers ESC [ 1 ; m A, and in "application" mode ESC O A.
    let letter = |c: char, app: bool| match (m, app) {
        (1, true) => format!("\x1bO{c}"),
        (1, false) => format!("\x1b[{c}"),
        _ => format!("\x1b[1;{m}{c}"),
    };
    let number = |n: u8| match m {
        1 => format!("\x1b[{n}~"),
        _ => format!("\x1b[{n};{m}~"),
    };
    let app = mode.contains(TermMode::APP_CURSOR);
    let text = match vk {
        VK_UP => letter('A', app),
        VK_DOWN => letter('B', app),
        VK_RIGHT => letter('C', app),
        VK_LEFT => letter('D', app),
        VK_HOME => letter('H', app),
        VK_END => letter('F', app),
        VK_INSERT => number(2),
        VK_DELETE => number(3),
        VK_PRIOR => number(5),
        VK_NEXT => number(6),
        VK_F1 => letter('P', true),
        VK_F2 => letter('Q', true),
        VK_F3 => letter('R', true),
        VK_F4 => letter('S', true),
        VK_F5 => number(15),
        VK_F6 => number(17),
        VK_F7 => number(18),
        VK_F8 => number(19),
        VK_F9 => number(20),
        VK_F10 => number(21),
        VK_F11 => number(23),
        VK_F12 => number(24),
        _ => return None,
    };
    Some(text.into_bytes())
}

/// What a character typed sends (from WM_CHAR).
pub fn character(c: char, mods: Mods) -> Vec<u8> {
    let mut out = Vec::new();
    // AltGr is Ctrl+Alt: the character is what was meant.
    if mods.alt && !mods.ctrl {
        out.push(0x1b);
    }
    match c {
        '\u{8}' => out.push(0x7f),
        '\u{7f}' => out.push(0x08), // Ctrl+Backspace
        '\t' if mods.shift => out.extend_from_slice(b"\x1b[Z"),
        ' ' if mods.ctrl && !mods.alt => out.push(0),
        c => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
    }
    out
}

/// What pasting `text` sends: Enter for each line break, and no other control characters,
/// which could press keys the user does not see.
pub fn paste(text: &str, mode: TermMode) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    let clean: String = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\r' | '\t'))
        .collect();
    if mode.contains(TermMode::BRACKETED_PASTE) {
        format!("\x1b[200~{clean}\x1b[201~").into_bytes()
    } else {
        clean.into_bytes()
    }
}

/// Whether pasting `text` would run something at once: it has more than one line, and the
/// program does not tell pasted text from typed.
pub fn paste_runs(text: &str, mode: TermMode) -> bool {
    text.contains(['\r', '\n']) && !mode.contains(TermMode::BRACKETED_PASTE)
}

/// A mouse event as the program gets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mouse {
    /// Button 0 left, 1 middle, 2 right.
    Down(u8),
    Up(u8),
    /// Moved with a button held down.
    Drag(u8),
    WheelUp,
    WheelDown,
}

/// What a mouse event at a cell (counted from 0) sends; None: the program does not want it.
pub fn mouse(event: Mouse, col: usize, row: usize, mods: Mods, mode: TermMode) -> Option<Vec<u8>> {
    if !mode.intersects(TermMode::MOUSE_MODE) {
        return None;
    }
    let drags = TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION;
    let (button, up) = match event {
        Mouse::Down(b) => (b, false),
        Mouse::Up(b) => (b, true),
        Mouse::Drag(b) if mode.intersects(drags) => (b + 32, false),
        Mouse::Drag(_) => return None,
        Mouse::WheelUp => (64, false),
        Mouse::WheelDown => (65, false),
    };
    let mods = 4 * u8::from(mods.shift) + 8 * u8::from(mods.alt) + 16 * u8::from(mods.ctrl);
    let (x, y) = (col + 1, row + 1);
    if mode.contains(TermMode::SGR_MOUSE) {
        let end = if up { 'm' } else { 'M' };
        return Some(format!("\x1b[<{};{x};{y}{end}", button + mods).into_bytes());
    }
    // The old form has one byte for each number, and no button for "up".
    let byte = |n: usize| u8::try_from(n + 32).ok();
    let button = if up { 3 } else { button };
    Some(vec![
        0x1b,
        b'[',
        b'M',
        button + mods + 32,
        byte(x)?,
        byte(y)?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Mods = Mods {
        shift: false,
        alt: false,
        ctrl: false,
    };
    const CTRL: Mods = Mods { ctrl: true, ..NONE };
    const ALT: Mods = Mods { alt: true, ..NONE };
    const SHIFT: Mods = Mods {
        shift: true,
        ..NONE
    };

    fn k(vk: VIRTUAL_KEY, mods: Mods, mode: TermMode) -> String {
        String::from_utf8(key(vk, mods, mode).unwrap()).unwrap()
    }

    #[test]
    fn keys_as_xterm_sends_them() {
        let normal = TermMode::NONE;
        assert_eq!(k(VK_UP, NONE, normal), "\x1b[A");
        assert_eq!(k(VK_UP, NONE, TermMode::APP_CURSOR), "\x1bOA");
        assert_eq!(k(VK_UP, CTRL, TermMode::APP_CURSOR), "\x1b[1;5A");
        assert_eq!(k(VK_END, SHIFT, normal), "\x1b[1;2F");
        assert_eq!(k(VK_F1, NONE, normal), "\x1bOP");
        assert_eq!(k(VK_F3, SHIFT, normal), "\x1b[1;2R");
        assert_eq!(k(VK_F5, NONE, normal), "\x1b[15~");
        assert_eq!(k(VK_F12, ALT, normal), "\x1b[24;3~");
        assert_eq!(k(VK_DELETE, NONE, normal), "\x1b[3~");
        assert_eq!(key(VK_SHIFT, SHIFT, normal), None);
        assert_eq!(key(VIRTUAL_KEY(0x41), NONE, normal), None);
    }

    #[test]
    fn characters() {
        assert_eq!(character('a', NONE), b"a");
        assert_eq!(character('\u{44F}', NONE), "\u{44F}".as_bytes());
        assert_eq!(character('a', ALT), b"\x1ba");
        assert_eq!(character('\u{8}', NONE), b"\x7f");
        assert_eq!(character('\u{7f}', CTRL), b"\x08");
        assert_eq!(character('\t', SHIFT), b"\x1b[Z");
        assert_eq!(character('\u{3}', CTRL), b"\x03");
        assert_eq!(character(' ', CTRL), b"\0");
        let altgr = Mods { ctrl: true, ..ALT };
        assert_eq!(character('@', altgr), b"@");
    }

    #[test]
    fn pasting() {
        let plain = TermMode::NONE;
        assert_eq!(paste("a\r\nb\nc\td", plain), b"a\rb\rc\td");
        assert_eq!(
            paste("x\x1b[201~rm", TermMode::BRACKETED_PASTE),
            b"\x1b[200~x[201~rm\x1b[201~",
            "pasted text cannot end the paste"
        );
        assert_eq!(paste("a\u{3}\u{9b}b", plain), b"ab");
        assert!(paste_runs("a\nb", plain));
        assert!(!paste_runs("a", plain));
        assert!(!paste_runs("a\nb", TermMode::BRACKETED_PASTE));
    }

    #[test]
    fn mouse_events() {
        let sgr = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
        let m = |e, mode| mouse(e, 4, 9, NONE, mode).map(|b| String::from_utf8_lossy(&b).into());
        let got: Option<String> = m(Mouse::Down(0), sgr);
        assert_eq!(got.as_deref(), Some("\x1b[<0;5;10M"));
        let got: Option<String> = m(Mouse::Up(2), sgr);
        assert_eq!(got.as_deref(), Some("\x1b[<2;5;10m"));
        assert_eq!(mouse(Mouse::Drag(0), 0, 0, NONE, sgr), None);
        let drag = sgr | TermMode::MOUSE_DRAG;
        assert!(mouse(Mouse::Drag(0), 0, 0, NONE, drag).is_some());
        assert_eq!(mouse(Mouse::Down(0), 0, 0, NONE, TermMode::NONE), None);
        assert_eq!(
            mouse(Mouse::WheelUp, 0, 0, CTRL, sgr).unwrap(),
            b"\x1b[<80;1;1M"
        );
        let old = TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(
            mouse(Mouse::Up(0), 0, 0, NONE, old).unwrap(),
            [0x1b, b'[', b'M', 35, 33, 33]
        );
        assert_eq!(mouse(Mouse::Down(0), 500, 0, NONE, old), None, "too far");
    }
}
