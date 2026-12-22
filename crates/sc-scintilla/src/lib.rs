//! Scintilla, built into the exe. See `build.rs`.
#![cfg(windows)]

pub mod log;
pub mod syntax;

use std::ffi::{CString, c_char, c_int, c_void};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

unsafe extern "C" {
    /// Registers the window class `Scintilla` for this module.
    fn Scintilla_RegisterClasses(hinstance: *mut c_void) -> c_int;
    /// A lexer by its name (`cpp`, `python`, ...); null when there is none. The object is
    /// handed to the control (`SCI_SETILEXER`), which owns it from then on.
    fn CreateLexer(name: *const c_char) -> *mut c_void;
}

/// Registers the class `Scintilla` (once is enough). `hinstance`: the module's handle.
pub fn register(hinstance: HINSTANCE) -> bool {
    // SAFETY: the function only registers a window class.
    unsafe { Scintilla_RegisterClasses(hinstance.0) != 0 }
}

/// A new lexer object by name, as `SCI_SETILEXER` takes it, or null.
pub fn create_lexer(name: &str) -> *mut c_void {
    let Ok(name) = CString::new(name) else {
        return std::ptr::null_mut();
    };
    // SAFETY: a NUL-terminated name that lives over the call.
    unsafe { CreateLexer(name.as_ptr()) }
}

/// Sends `msg` to a Scintilla control: the whole interface of the control is messages.
pub fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: the callers pass plain values, or pointers to data that outlive this
    // synchronous call and are what `msg` expects.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))).0 }
}

/// A color as Scintilla takes it: 0xBBGGRR, which is a Windows `COLORREF`.
pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

/// The colors and the font of an editing control.
#[derive(Debug, Clone)]
pub struct Appearance {
    /// A dark background: the syntax colors are the dark ones.
    pub dark: bool,
    pub back: u32,
    pub fore: u32,
    /// The numbers in the margin.
    pub margin_fore: u32,
    pub margin_back: u32,
    pub selection_back: u32,
    pub selection_fore: u32,
    /// The line of the caret.
    pub line_back: u32,
    pub font: String,
    /// In points.
    pub size: u32,
}

fn set_text(hwnd: HWND, msg: u32, wparam: usize, text: &str) {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    send(hwnd, msg, wparam, bytes.as_ptr() as isize);
}

/// An opaque color for the elements (`SCI_SETELEMENTCOLOUR` takes alpha too).
const fn opaque(color: u32) -> isize {
    (color | 0xFF00_0000) as isize
}

/// Sets how the control looks: colors, font, margin, and the lexer of `language` with its
/// styles and words. Call it again for a new theme or another language.
pub fn apply(sci: HWND, language: Option<&syntax::Language>, look: &Appearance) {
    use msg::*;
    let all = |m: u32, a: usize, l: isize| {
        send(sci, m, a, l);
    };
    let default = STYLE_DEFAULT as usize;
    set_text(sci, SCI_STYLESETFONT, default, &look.font);
    all(SCI_STYLESETSIZE, default, look.size as isize);
    all(SCI_STYLESETFORE, default, look.fore as isize);
    all(SCI_STYLESETBACK, default, look.back as isize);
    all(SCI_STYLECLEARALL, 0, 0);
    let number = STYLE_LINENUMBER as usize;
    all(SCI_STYLESETFORE, number, look.margin_fore as isize);
    all(SCI_STYLESETBACK, number, look.margin_back as isize);
    // Elements: 10 and 11 the selection, 17 the selection of a control without focus,
    // 40 the caret, 50 the line of the caret.
    all(SCI_SETELEMENTCOLOUR, 10, opaque(look.selection_fore));
    all(SCI_SETELEMENTCOLOUR, 11, opaque(look.selection_back));
    all(SCI_SETELEMENTCOLOUR, 16, opaque(look.selection_fore));
    all(SCI_SETELEMENTCOLOUR, 17, opaque(look.selection_back));
    all(SCI_SETELEMENTCOLOUR, 40, opaque(look.fore));
    all(SCI_SETELEMENTCOLOUR, 50, opaque(look.line_back));
    all(SCI_SETCARETLINEVISIBLE, 1, 0);
    // A lexer of the language, or none: the text stays plain.
    let lexer = language.map_or(std::ptr::null_mut(), |l| create_lexer(l.lexer));
    all(SCI_SETILEXER, 0, lexer as isize);
    let Some(language) = language else {
        return;
    };
    for (i, words) in language.keywords.iter().enumerate() {
        set_text(sci, SCI_SETKEYWORDS, i, words);
    }
    for (name, value) in [
        ("lexer.json.allow.comments", "1"),
        ("lexer.json.escape.sequence", "1"),
        ("lexer.cpp.backquoted.strings", "1"),
        ("lexer.cpp.escape.sequence", "1"),
        ("lexer.cpp.verbatim.strings.allow.escapes", "0"),
    ] {
        let mut n = name.as_bytes().to_vec();
        n.push(0);
        let mut v = value.as_bytes().to_vec();
        v.push(0);
        send(
            sci,
            SCI_SETPROPERTY,
            n.as_ptr() as usize,
            v.as_ptr() as isize,
        );
    }
    for (style, role) in syntax::roles_of(language.lexer) {
        let look = syntax::look_of(*role, look.dark);
        let style = *style as usize;
        all(SCI_STYLESETFORE, style, look.fore as isize);
        all(SCI_STYLESETBOLD, style, isize::from(look.bold));
        all(SCI_STYLESETITALIC, style, isize::from(look.italic));
    }
    // Colored at once: no flicker of plain text before the first paint.
    all(SCI_COLOURISE, 0, -1);
}

/// Messages of the control (`SCI_*`, from Scintilla.h) and the values they take.
pub mod msg {
    pub const SCI_SELECTIONDUPLICATE: u32 = 2469;
    pub const SCI_LINEDELETE: u32 = 2338;
    pub const SCI_MOVESELECTEDLINESUP: u32 = 2620;
    pub const SCI_MOVESELECTEDLINESDOWN: u32 = 2621;
    pub const SCI_LOWERCASE: u32 = 2340;
    pub const SCI_UPPERCASE: u32 = 2341;
    pub const SCI_SETVIEWEOL: u32 = 2356;
    pub const SCI_GETVIEWEOL: u32 = 2355;
    pub const SCI_GETVIEWWS: u32 = 2020;
    pub const SCI_BRACEMATCH: u32 = 2353;
    pub const SCI_BRACEHIGHLIGHT: u32 = 2351;
    pub const SCI_BRACEBADLIGHT: u32 = 2352;
    pub const SCI_REPLACETARGETRE: u32 = 2195;
    pub const SCI_SETZOOM: u32 = 2373;
    pub const SCI_GETZOOM: u32 = 2374;
    pub const SCI_SETTABINDENTS: u32 = 2260;
    pub const SCI_SETBACKSPACEUNINDENTS: u32 = 2262;
    pub const SCI_GETLINEINDENTATION: u32 = 2127;
    pub const SCI_SETLINEINDENTATION: u32 = 2126;
    pub const SCI_TARGETFROMSELECTION: u32 = 2287;
    pub const SCI_POSITIONAFTER: u32 = 2418;
    pub const SCI_GETLINEENDPOSITION: u32 = 2136;
    pub const SCI_GETINDENTATIONGUIDES: u32 = 2133;
    pub const SCI_CANPASTE: u32 = 2173;
    pub const SCI_GETSELECTIONEMPTY: u32 = 2650;
    pub const SCI_SETSTYLING: u32 = 2033;
    pub const SCI_STARTSTYLING: u32 = 2032;
    pub const SCI_GETENDSTYLED: u32 = 2028;
    pub const SCI_GETCURLINE: u32 = 2027;
    pub const SCI_LINESONSCREEN: u32 = 2370;
    pub const SCI_DOCLINEFROMVISIBLE: u32 = 2221;
    pub const SCI_SETSELECTIONSTART: u32 = 2142;
    pub const SCI_SETSELECTIONEND: u32 = 2144;
    pub const SCI_REPLACESEL: u32 = 2170;
    pub const SCI_GETTEXTRANGE: u32 = 2162;
    pub const SCI_GETUSETABS: u32 = 2125;
    pub const SCI_GETTABWIDTH: u32 = 2121;
    pub const SCI_GETLINESELSTARTPOSITION: u32 = 2424;
    pub const SCI_GETLINESELENDPOSITION: u32 = 2425;
    pub const STYLE_BRACELIGHT: u32 = 34;
    pub const STYLE_BRACEBAD: u32 = 35;
    pub const SCI_ADDTEXT: u32 = 2001;
    pub const SCI_INSERTTEXT: u32 = 2003;
    pub const SCI_DELETERANGE: u32 = 2645;
    pub const SCI_COUNTCHARACTERS: u32 = 2633;
    pub const SCI_GETLINEINDENTPOSITION: u32 = 2128;
    pub const SCI_POINTXFROMPOSITION: u32 = 2164;
    pub const SCI_POINTYFROMPOSITION: u32 = 2165;
    pub const SCI_TEXTHEIGHT: u32 = 2279;
    pub const SCI_GETLENGTH: u32 = 2006;
    pub const SCI_GETTEXT: u32 = 2182;
    pub const SCI_SETTEXT: u32 = 2181;
    pub const SCI_GETMODIFY: u32 = 2159;
    pub const SCI_SETSAVEPOINT: u32 = 2014;
    pub const SCI_SETREADONLY: u32 = 2171;
    pub const SCI_GETREADONLY: u32 = 2140;
    pub const SCI_EMPTYUNDOBUFFER: u32 = 2175;
    pub const SCI_STYLECLEARALL: u32 = 2050;
    pub const SCI_STYLESETFORE: u32 = 2051;
    pub const SCI_STYLESETBACK: u32 = 2052;
    pub const SCI_STYLESETBOLD: u32 = 2053;
    pub const SCI_STYLESETITALIC: u32 = 2054;
    pub const SCI_STYLESETFONT: u32 = 2056;
    pub const SCI_STYLESETSIZE: u32 = 2055;
    pub const STYLE_DEFAULT: u32 = 32;
    pub const STYLE_LINENUMBER: u32 = 33;
    pub const SCI_SETCODEPAGE: u32 = 2037;
    pub const SC_CP_UTF8: u32 = 65001;
    pub const SCI_SETTABWIDTH: u32 = 2036;
    pub const SCI_SETUSETABS: u32 = 2124;
    pub const SCI_SETWRAPMODE: u32 = 2268;
    pub const SC_WRAP_NONE: u32 = 0;
    pub const SC_WRAP_WORD: u32 = 1;
    pub const SCI_GETWRAPMODE: u32 = 2269;
    pub const SCI_SETSELFORE: u32 = 2067;
    pub const SCI_SETSELBACK: u32 = 2068;
    pub const SCI_SETCARETFORE: u32 = 2069;
    pub const SCI_SETCARETLINEVISIBLE: u32 = 2096;
    pub const SCI_SETCARETLINEBACK: u32 = 2098;
    pub const SCI_SETMARGINTYPEN: u32 = 2240;
    pub const SCI_SETMARGINWIDTHN: u32 = 2242;
    pub const SC_MARGIN_NUMBER: u32 = 1;
    pub const SCI_SETMARGINLEFT: u32 = 2155;
    pub const SCI_SETMARGINRIGHT: u32 = 2157;
    pub const SCI_COLOURISE: u32 = 4003;
    pub const SCI_GETSTYLEAT: u32 = 2010;
    pub const SCI_GOTOLINE: u32 = 2024;
    pub const SCI_GETCURRENTPOS: u32 = 2008;
    pub const SCI_GOTOPOS: u32 = 2025;
    pub const SCI_LINEFROMPOSITION: u32 = 2166;
    pub const SCI_GETCOLUMN: u32 = 2129;
    pub const SCI_SETSEL: u32 = 2160;
    pub const SCI_GETSELECTIONSTART: u32 = 2143;
    pub const SCI_GETSELECTIONEND: u32 = 2145;
    pub const SCI_GETLINECOUNT: u32 = 2154;
    pub const SCI_POSITIONFROMLINE: u32 = 2167;
    pub const SCI_SETTARGETSTART: u32 = 2190;
    pub const SCI_SETTARGETEND: u32 = 2192;
    pub const SCI_SETSEARCHFLAGS: u32 = 2198;
    pub const SCI_SEARCHINTARGET: u32 = 2197;
    pub const SCI_REPLACETARGET: u32 = 2194;
    pub const SCI_GETTARGETSTART: u32 = 2191;
    pub const SCI_GETTARGETEND: u32 = 2193;
    pub const SCI_SETTARGETRANGE: u32 = 2686;
    pub const SCI_SCROLLCARET: u32 = 2169;
    pub const SCI_SETFIRSTVISIBLELINE: u32 = 2613;
    pub const SCI_GETFIRSTVISIBLELINE: u32 = 2152;
    pub const SCFIND_WHOLEWORD: u32 = 0x2;
    pub const SCFIND_MATCHCASE: u32 = 0x4;
    pub const SCFIND_REGEXP: u32 = 0x00200000;
    pub const SCFIND_CXX11REGEX: u32 = 0x00800000;
    pub const SCI_GETEOLMODE: u32 = 2030;
    pub const SCI_SETEOLMODE: u32 = 2031;
    pub const SC_EOL_CRLF: u32 = 0;
    pub const SC_EOL_CR: u32 = 1;
    pub const SC_EOL_LF: u32 = 2;
    pub const SCI_CONVERTEOLS: u32 = 2029;
    pub const SCI_SETTECHNOLOGY: u32 = 2630;
    pub const SC_TECHNOLOGY_DEFAULT: u32 = 0;
    pub const SC_TECHNOLOGY_DIRECTWRITE: u32 = 1;
    pub const SCI_SETILEXER: u32 = 4033;
    pub const SCI_SETKEYWORDS: u32 = 4005;
    pub const SCI_SETPROPERTY: u32 = 4004;
    pub const SCI_SETFOCUS: u32 = 2380;
    pub const SCI_GETFOCUS: u32 = 2381;
    pub const SCI_GETTEXTLENGTH: u32 = 2183;
    pub const SCI_UNDO: u32 = 2176;
    pub const SCI_REDO: u32 = 2011;
    pub const SCI_CANUNDO: u32 = 2174;
    pub const SCI_CANREDO: u32 = 2016;
    pub const SCI_CUT: u32 = 2177;
    pub const SCI_COPY: u32 = 2178;
    pub const SCI_PASTE: u32 = 2179;
    pub const SCI_SELECTALL: u32 = 2013;
    pub const SCI_CLEAR: u32 = 2180;
    pub const SCI_SETMULTIPLESELECTION: u32 = 2563;
    pub const SCI_SETADDITIONALSELECTIONTYPING: u32 = 2565;
    pub const SCI_SETSCROLLWIDTH: u32 = 2274;
    pub const SCI_SETSCROLLWIDTHTRACKING: u32 = 2516;
    pub const SCI_SETVIRTUALSPACEOPTIONS: u32 = 2596;
    pub const SCI_GETSELTEXT: u32 = 2161;
    pub const SCI_GETCHARAT: u32 = 2007;
    pub const SCI_SETINDENTATIONGUIDES: u32 = 2132;
    pub const SC_IV_LOOKBOTH: u32 = 3;
    pub const SCI_SETWHITESPACEFORE: u32 = 2084;
    pub const SCI_SETVIEWWS: u32 = 2021;
    pub const SCI_SETELEMENTCOLOUR: u32 = 2753;
    pub const SCI_GETDIRECTFUNCTION: u32 = 2184;
    pub const SCI_GETDIRECTPOINTER: u32 = 2185;
    pub const SCI_BEGINUNDOACTION: u32 = 2078;
    pub const SCI_ENDUNDOACTION: u32 = 2079;
    pub const SCI_SETUNDOCOLLECTION: u32 = 2012;
    pub const SCI_SETSTATUS: u32 = 2382;
    pub const SCI_WORDPARTLEFT: u32 = 2390;
    pub const SCI_SETEXTRAASCENT: u32 = 2525;
    pub const SCI_SETEXTRADESCENT: u32 = 2527;
    pub const SCI_STYLESETSIZEFRACTIONAL: u32 = 2061;
    pub const SCI_LINELENGTH: u32 = 2350;
    pub const SCI_GETLINE: u32 = 2153;
    pub const SCI_POSITIONFROMPOINT: u32 = 2022;
    pub const SCI_FINDTEXT: u32 = 2150;
    pub const SCI_GETSELECTIONS: u32 = 2570;
    pub const SCI_SETCHARSDEFAULT: u32 = 2444;
    pub const SCI_SETFONTLOCALE: u32 = 2760;
    pub const SCI_STYLESETCHARACTERSET: u32 = 2066;
    pub const SCI_USEPOPUP: u32 = 2371;
    pub const SC_POPUP_NEVER: u32 = 0;
    pub const SCI_SETFOLDMARGINCOLOUR: u32 = 2290;
    pub const SCI_TEXTWIDTH: u32 = 2276;
    pub const SCI_SETEDGEMODE: u32 = 2363;
    pub const SCI_STYLERESETDEFAULT: u32 = 2058;
    pub const SCI_STYLESETUNDERLINE: u32 = 2059;
    pub const SCI_SETMOUSEDWELLTIME: u32 = 2264;
    pub const SCI_SETHSCROLLBAR: u32 = 2130;
    pub const SCI_SETVSCROLLBAR: u32 = 2280;
    pub const SCI_SETCARETWIDTH: u32 = 2188;
    pub const SCI_SETFOLDFLAGS: u32 = 2233;
    pub const SCI_SETMARGINMASKN: u32 = 2244;
    pub const SCI_SETMARGINSENSITIVEN: u32 = 2246;
    pub const SCI_SETAUTOMATICFOLD: u32 = 2663;
    pub const SCI_FOLDALL: u32 = 2662;
    pub const SCI_TOGGLEFOLD: u32 = 2231;
}

/// Codes of the notifications that come with `WM_NOTIFY` (the `code` of its header).
pub mod notify {
    pub const SCN_STYLENEEDED: u32 = 2000;
    pub const SCN_CHARADDED: u32 = 2001;
    pub const SCN_SAVEPOINTREACHED: u32 = 2002;
    pub const SCN_SAVEPOINTLEFT: u32 = 2003;
    pub const SCN_UPDATEUI: u32 = 2007;
    pub const SCN_MODIFIED: u32 = 2008;
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{PCWSTR, w};

    /// A real control in a window that is never shown.
    fn control() -> (HWND, HWND) {
        // SAFETY: plain window creation on the test thread.
        unsafe {
            let hinstance = GetModuleHandleW(None).unwrap();
            assert!(register(hinstance.into()));
            let parent = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR::null(),
                WS_OVERLAPPED,
                0,
                0,
                400,
                300,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
            .unwrap();
            let sci = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("Scintilla"),
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                400,
                300,
                Some(parent),
                None,
                Some(hinstance.into()),
                None,
            )
            .unwrap();
            (parent, sci)
        }
    }

    #[test]
    fn a_control_holds_text_and_a_lexer_styles_it() {
        let (_parent, sci) = control();
        send(sci, msg::SCI_SETCODEPAGE, msg::SC_CP_UTF8 as usize, 0);
        let text = b"int x = 42; // note\n";
        send(sci, msg::SCI_SETTEXT, 0, text.as_ptr() as isize);
        assert_eq!(send(sci, msg::SCI_GETLENGTH, 0, 0), 20);
        let lexer = create_lexer("cpp");
        assert!(!lexer.is_null(), "the cpp lexer is built in");
        send(sci, msg::SCI_SETILEXER, 0, lexer as isize);
        send(sci, msg::SCI_COLOURISE, 0, -1);
        let style = |pos: usize| send(sci, msg::SCI_GETSTYLEAT, pos, 0);
        // `int` / `42` / the comment get styles of their own, the space between none.
        let (kw, num, comment) = (style(0), style(8), style(14));
        assert_ne!(num, style(1), "a number is not an identifier");
        assert_ne!(comment, style(1));
        assert_ne!(num, comment);
        let _ = kw;
        for name in [
            "python",
            "json",
            "yaml",
            "toml",
            "hypertext",
            "xml",
            "css",
            "props",
            "bash",
        ] {
            assert!(!create_lexer(name).is_null(), "{name}");
        }
        assert!(create_lexer("no-such-language").is_null());
        for lang in syntax::languages().filter(|l| l.lexer != "log") {
            assert!(!create_lexer(lang.lexer).is_null(), "{}", lang.lexer);
        }
        let look = Appearance {
            dark: true,
            back: 0,
            fore: 0xFFFFFF,
            margin_fore: 0x808080,
            margin_back: 0x101010,
            selection_back: 0x804000,
            selection_fore: 0xFFFFFF,
            line_back: 0x181818,
            font: "Consolas".into(),
            size: 10,
        };
        apply(sci, syntax::language_for("a.py"), &look);
        apply(sci, None, &look);
    }
}
