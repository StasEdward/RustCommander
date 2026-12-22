//! Which lexer and which colors a file gets: by its name, the language; by the lexer, what
//! each style of it is (a comment, a string, a keyword...); by the role, a color.
//!
//! Plain data and lookups, so they are tested without a window.

mod styles;

/// What a run of text is, in whatever language. A lexer has many styles of its own; most
/// of them are one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Comment,
    String,
    Escape,
    Number,
    Keyword,
    /// Types, classes, built-in names.
    Type,
    Operator,
    /// Preprocessor lines, directives, document markers.
    Preproc,
    /// Markup tags.
    Tag,
    /// Attributes, keys, decorators.
    Attribute,
    Variable,
    Heading,
    Link,
    Added,
    Removed,
    Changed,
    Error,
}

/// A language: the lexer that lexes it and the words it knows (a list for each set the
/// lexer has, in order; a set is words split by spaces).
#[derive(Debug)]
pub struct Language {
    /// For the status line.
    pub name: &'static str,
    /// Lexilla's name of the lexer.
    pub lexer: &'static str,
    pub keywords: &'static [&'static str],
}

const C_WORDS: &str = "auto break case const continue default do else enum extern for goto if inline register restrict return sizeof static struct switch typedef union volatile while _Alignas _Alignof _Atomic _Bool _Complex _Generic _Noreturn _Static_assert _Thread_local";
const C_TYPES: &str = "char double float int long short signed unsigned void bool size_t ssize_t ptrdiff_t intptr_t uintptr_t int8_t int16_t int32_t int64_t uint8_t uint16_t uint32_t uint64_t wchar_t FILE NULL true false";
const CPP_WORDS: &str = "alignas alignof and and_eq asm break case catch class compl concept const consteval constexpr constinit const_cast continue co_await co_return co_yield decltype default delete do dynamic_cast else enum explicit export extern for friend goto if inline mutable namespace new noexcept not not_eq operator or or_eq private protected public register reinterpret_cast requires return sizeof static static_assert static_cast struct switch template this thread_local throw try typedef typeid typename union using virtual volatile while xor xor_eq override final";
const CPP_TYPES: &str = "auto bool char char8_t char16_t char32_t double float int long short signed unsigned void wchar_t size_t nullptr true false string vector map set unique_ptr shared_ptr optional variant";
const CS_WORDS: &str = "abstract as base break case catch checked class const continue default delegate do else enum event explicit extern finally fixed for foreach goto if implicit in interface internal is lock namespace new operator out override params private protected public readonly ref return sealed sizeof stackalloc static struct switch this throw try typeof unchecked unsafe using virtual volatile while async await var yield record init required get set where when nameof";
const CS_TYPES: &str = "bool byte char decimal double dynamic float int long nint nuint object sbyte short string uint ulong ushort void null true false";
const JAVA_WORDS: &str = "abstract assert break case catch class const continue default do else enum extends final finally for goto if implements import instanceof interface native new package private protected public return static strictfp super switch synchronized this throw throws transient try volatile while record sealed permits var yield";
const JAVA_TYPES: &str = "boolean byte char double float int long short void null true false String Object Integer Long List Map Set";
const JS_WORDS: &str = "async await break case catch class const continue debugger default delete do else enum export extends finally for from function get if implements import in instanceof interface let new of package private protected public return set static super switch this throw try typeof var void while with yield as abstract declare namespace type readonly keyof infer satisfies is override";
const JS_TYPES: &str = "any boolean number string symbol bigint object never unknown undefined null true false NaN Infinity Array Map Set Promise Date Error RegExp JSON Math console window document";
const GO_WORDS: &str = "break case chan const continue default defer else fallthrough for func go goto if import interface map package range return select struct switch type var";
const GO_TYPES: &str = "bool byte complex64 complex128 error float32 float64 int int8 int16 int32 int64 rune string uint uint8 uint16 uint32 uint64 uintptr any comparable true false iota nil";
const KOTLIN_WORDS: &str = "as break class continue do else for fun if in interface is object package return super this throw try typealias typeof val var when while by catch constructor delegate dynamic field file finally get import init param property receiver set setparam value where abstract actual annotation companion const crossinline data enum expect external final infix inline inner internal lateinit noinline open operator out override private protected public reified sealed suspend tailrec vararg";
const KOTLIN_TYPES: &str = "Any Boolean Byte Char Double Float Int Long Nothing Short String Unit List Map Set Array null true false";
const SWIFT_WORDS: &str = "associatedtype class deinit enum extension fileprivate func import init inout internal let open operator private precedencegroup protocol public rethrows static struct subscript typealias var break case catch continue default defer do else fallthrough for guard if in repeat return throw switch where while as await is super self try async actor some any";
const SWIFT_TYPES: &str =
    "Int Double Float Bool String Character Array Dictionary Set Optional Void Any nil true false";
const PY_WORDS: &str = "False None True and as assert async await break class continue def del elif else except finally for from global if import in is lambda nonlocal not or pass raise return try while with yield match case";
const PY_TYPES: &str = "int float str bool list dict set tuple bytes object type range print len self cls super isinstance open";
const RUST_WORDS: &str = "as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while abstract become box do final macro override priv try typeof unsized virtual yield union";
const RUST_TYPES: &str = "bool char f32 f64 i8 i16 i32 i64 i128 isize str u8 u16 u32 u64 u128 usize String Vec Option Result Box Rc Arc HashMap HashSet BTreeMap Some None Ok Err";
const SH_WORDS: &str = "if then else elif fi case esac for select while until do done in function time coproc break continue return exit export local readonly declare typeset unset shift source alias echo printf read cd pwd test eval exec trap set";
const BAT_WORDS: &str = "if else for in do goto call exit not exist defined errorlevel equ neq lss leq gtr geq set setlocal endlocal echo pause rem cd chdir md mkdir rd rmdir del erase copy xcopy move ren rename type cls title start shift pushd popd findstr find choice timeout";
const PS_WORDS: &str = "begin break catch class continue data do dynamicparam else elseif end enum exit filter finally for foreach from function if in param process return switch throw trap try until using var while workflow parallel sequence inlinescript";
const PS_CMDLETS: &str = "Get-ChildItem Get-Content Set-Content Get-Item Set-Item Get-Process Start-Process Stop-Process Write-Host Write-Output Write-Error Write-Verbose Select-Object Where-Object ForEach-Object Sort-Object Format-Table Format-List Out-File Out-Null Invoke-Command Invoke-WebRequest Invoke-RestMethod Import-Module Export-ModuleMember New-Item Remove-Item Copy-Item Move-Item Test-Path Join-Path Split-Path ConvertTo-Json ConvertFrom-Json";
const SQL_WORDS: &str = "add all alter and any as asc backup between by case check column constraint create database default delete desc distinct drop exec exists foreign from full group having in index inner insert into is join key left like limit not null offset on or order outer primary procedure right rownum select set table top truncate union unique update values view where with begin end commit rollback transaction declare if else while return returns function trigger grant revoke cascade";
const SQL_TYPES: &str = "int integer bigint smallint tinyint decimal numeric float real double char varchar nchar nvarchar text blob date datetime timestamp time boolean bit";
const LUA_WORDS: &str = "and break do else elseif end false for function goto if in local nil not or repeat return then true until while";
const LUA_STD: &str = "assert collectgarbage dofile error getmetatable ipairs load loadfile next pairs pcall print rawequal rawget rawlen rawset require select setmetatable tonumber tostring type xpcall string table math io os coroutine utf8 debug";
const RUBY_WORDS: &str = "BEGIN END alias and begin break case class def defined? do else elsif end ensure false for if in module next nil not or redo rescue retry return self super then true undef unless until when while yield require require_relative include extend attr_accessor attr_reader attr_writer private protected public lambda proc puts print raise";
const PERL_WORDS: &str = "my our local sub package use no require if elsif else unless while until for foreach do last next redo goto return and or not xor eq ne lt gt le ge cmp print printf say die warn eval defined undef ref bless shift unshift push pop splice keys values each delete exists scalar wantarray open close chomp chop lc uc length substr index join split map grep sort reverse sprintf";
const CMAKE_WORDS: &str = "add_compile_options add_custom_command add_custom_target add_definitions add_executable add_library add_subdirectory cmake_minimum_required cmake_policy configure_file else elseif endforeach endfunction endif endmacro endwhile execute_process file find_package find_library find_path foreach function get_property if include include_directories install link_directories link_libraries list macro mark_as_advanced message option project return set set_property set_target_properties string target_compile_definitions target_compile_options target_include_directories target_link_libraries target_sources while";
const ASM_CPU: &str = "mov push pop lea add sub mul div imul idiv inc dec and or xor not neg shl shr sal sar rol ror cmp test jmp je jne jz jnz ja jae jb jbe jg jge jl jle call ret nop int syscall leave enter loop cld std rep movsb movsw movsd stosb stosw stosd lodsb lodsw lodsd";
const ASM_REG: &str = "al ah ax eax rax bl bh bx ebx rbx cl ch cx ecx rcx dl dh dx edx rdx si esi rsi di edi rdi sp esp rsp bp ebp rbp r8 r9 r10 r11 r12 r13 r14 r15 cs ds es fs gs ss";
const VB_WORDS: &str = "addhandler addressof alias and andalso as boolean byref byte byval call case catch cbool cbyte cchar cdate cdbl cdec char cint class clng cobj const continue csbyte cshort csng cstr ctype cuint culng cushort date decimal declare default delegate dim directcast do double each else elseif end endif enum erase error event exit false finally for friend function get gettype global gosub goto handles if implements imports in inherits integer interface is isnot let lib like long loop me mod module mustinherit mustoverride mybase myclass namespace narrowing new next not nothing notinheritable notoverridable object of on operator option optional or orelse overloads overridable overrides paramarray partial private property protected public raiseevent readonly redim rem removehandler resume return sbyte select set shadows shared short single static step stop string structure sub synclock then throw to true try trycast typeof uinteger ulong ushort using variant wend when while widening with withevents writeonly xor";
const CSS_PROPS: &str = "align-content align-items align-self all animation animation-delay animation-direction animation-duration animation-fill-mode animation-iteration-count animation-name animation-play-state animation-timing-function appearance aspect-ratio backdrop-filter backface-visibility background background-attachment background-blend-mode background-clip background-color background-image background-origin background-position background-repeat background-size border border-bottom border-bottom-color border-bottom-left-radius border-bottom-right-radius border-bottom-style border-bottom-width border-collapse border-color border-image border-left border-left-color border-left-style border-left-width border-radius border-right border-right-color border-right-style border-right-width border-spacing border-style border-top border-top-color border-top-left-radius border-top-right-radius border-top-style border-top-width border-width bottom box-shadow box-sizing break-after break-before break-inside caption-side caret-color clear clip clip-path color column-count column-gap column-rule column-width columns content counter-increment counter-reset cursor direction display empty-cells filter flex flex-basis flex-direction flex-flow flex-grow flex-shrink flex-wrap float font font-family font-feature-settings font-kerning font-size font-size-adjust font-stretch font-style font-variant font-weight gap grid grid-area grid-auto-columns grid-auto-flow grid-auto-rows grid-column grid-column-end grid-column-start grid-gap grid-row grid-row-end grid-row-start grid-template grid-template-areas grid-template-columns grid-template-rows height hyphens inset isolation justify-content justify-items justify-self left letter-spacing line-height list-style list-style-image list-style-position list-style-type margin margin-bottom margin-left margin-right margin-top mask max-height max-width min-height min-width mix-blend-mode object-fit object-position opacity order orphans outline outline-color outline-offset outline-style outline-width overflow overflow-wrap overflow-x overflow-y padding padding-bottom padding-left padding-right padding-top page-break-after page-break-before page-break-inside perspective perspective-origin place-content place-items place-self pointer-events position quotes resize right row-gap scroll-behavior scroll-snap-align scroll-snap-type table-layout text-align text-align-last text-decoration text-decoration-color text-decoration-line text-decoration-style text-indent text-overflow text-shadow text-transform top transform transform-origin transform-style transition transition-delay transition-duration transition-property transition-timing-function unicode-bidi user-select vertical-align visibility white-space widows width will-change word-break word-spacing word-wrap writing-mode z-index";
const HTML_TAGS: &str = "a abbr address area article aside audio b base bdi bdo blockquote body br button canvas caption cite code col colgroup data datalist dd del details dfn dialog div dl dt em embed fieldset figcaption figure footer form h1 h2 h3 h4 h5 h6 head header hgroup hr html i iframe img input ins kbd label legend li link main map mark menu meta meter nav noscript object ol optgroup option output p param picture pre progress q rp rt ruby s samp script section select slot small source span strong style sub summary sup table tbody td template textarea tfoot th thead time title tr track u ul var video wbr svg path g rect circle line polygon polyline text defs use symbol";
const ZIG_WORDS: &str = "addrspace align allowzero and anyframe anytype asm async await break callconv catch comptime const continue defer else enum errdefer error export extern fn for if inline linksection noalias noinline nosuspend opaque or orelse packed pub resume return struct suspend switch test threadlocal try union unreachable usingnamespace var volatile while";
const YAML_WORDS: &str = "true false null yes no on off True False Null";
const TOML_WORDS: &str = "true false inf nan";

macro_rules! lang {
    ($name:expr, $lexer:expr, [$($kw:expr),*]) => {
        Language { name: $name, lexer: $lexer, keywords: &[$($kw),*] }
    };
}

static C: Language = lang!("C", "cpp", [C_WORDS, C_TYPES]);
static CPP: Language = lang!("C++", "cpp", [CPP_WORDS, CPP_TYPES]);
static CSHARP: Language = lang!("C#", "cpp", [CS_WORDS, CS_TYPES]);
static JAVA: Language = lang!("Java", "cpp", [JAVA_WORDS, JAVA_TYPES]);
static JS: Language = lang!("JavaScript", "cpp", [JS_WORDS, JS_TYPES]);
static GO: Language = lang!("Go", "cpp", [GO_WORDS, GO_TYPES]);
static KOTLIN: Language = lang!("Kotlin", "cpp", [KOTLIN_WORDS, KOTLIN_TYPES]);
static SWIFT: Language = lang!("Swift", "cpp", [SWIFT_WORDS, SWIFT_TYPES]);
static PYTHON: Language = lang!("Python", "python", [PY_WORDS, PY_TYPES]);
static RUST: Language = lang!("Rust", "rust", [RUST_WORDS, RUST_TYPES]);
static SHELL: Language = lang!("Shell", "bash", [SH_WORDS]);
static BATCH: Language = lang!("Batch", "batch", [BAT_WORDS]);
static POWERSHELL: Language = lang!("PowerShell", "powershell", [PS_WORDS, PS_CMDLETS]);
static SQL: Language = lang!("SQL", "sql", [SQL_WORDS, SQL_TYPES]);
static LUA: Language = lang!("Lua", "lua", [LUA_WORDS, LUA_STD]);
static RUBY: Language = lang!("Ruby", "ruby", [RUBY_WORDS]);
static PERL: Language = lang!("Perl", "perl", [PERL_WORDS]);
static CMAKE: Language = lang!("CMake", "cmake", [CMAKE_WORDS]);
static ASM: Language = lang!("Assembly", "asm", [ASM_CPU, ASM_REG]);
static VB: Language = lang!("Visual Basic", "vb", [VB_WORDS]);
static VBSCRIPT: Language = lang!("VBScript", "vbscript", [VB_WORDS]);
static CSS: Language = lang!("CSS", "css", [CSS_PROPS]);
static HTML: Language = lang!("HTML", "hypertext", [HTML_TAGS, JS_WORDS]);
static XML: Language = lang!("XML", "xml", []);
static JSON: Language = lang!("JSON", "json", []);
static YAML: Language = lang!("YAML", "yaml", [YAML_WORDS]);
static TOML: Language = lang!("TOML", "toml", [TOML_WORDS]);
static INI: Language = lang!("INI", "props", []);
static CONF: Language = lang!("Config", "conf", []);
static MARKDOWN: Language = lang!("Markdown", "markdown", []);
static DIFF: Language = lang!("Diff", "diff", []);
static MAKE: Language = lang!("Makefile", "makefile", []);
static REGISTRY: Language = lang!("Registry", "registry", []);
/// Logs of any program: a container lexer, styled by `log::style_line`.
static LOG: Language = lang!("Log", "log", []);
static ZIG: Language = lang!("Zig", "zig", [ZIG_WORDS]);
static DART: Language = lang!("Dart", "dart", [JAVA_WORDS, JAVA_TYPES]);
static LATEX: Language = lang!("LaTeX", "latex", []);
static PASCAL: Language = lang!(
    "Pascal",
    "pascal",
    [
        "begin end if then else for to do while repeat until case of var const type procedure function program unit uses interface implementation class record and or not div mod in nil true false"
    ]
);
static TCL: Language = lang!(
    "Tcl",
    "tcl",
    [
        "if else elseif for foreach while switch proc return break continue set puts expr incr list lappend lindex llength string array global upvar namespace"
    ]
);

/// The file extensions (lower case, no dot) of each language.
static BY_EXTENSION: &[(&[&str], &Language)] = &[
    (&["log", "out", "trace"], &LOG),
    (&["c", "h"], &C),
    (
        &[
            "cpp", "cc", "cxx", "c++", "hpp", "hh", "hxx", "h++", "ino", "ipp", "inl", "tpp", "cu",
            "cuh", "mm", "m",
        ],
        &CPP,
    ),
    (&["cs", "csx"], &CSHARP),
    (&["java", "groovy", "gradle", "scala", "sbt"], &JAVA),
    (
        &[
            "js", "mjs", "cjs", "jsx", "ts", "tsx", "mts", "cts", "jsonc", "json5",
        ],
        &JS,
    ),
    (&["go"], &GO),
    (&["kt", "kts"], &KOTLIN),
    (&["swift"], &SWIFT),
    (&["py", "pyw", "pyi", "gyp", "gypi", "bzl", "sc"], &PYTHON),
    (&["rs"], &RUST),
    (
        &[
            "sh", "bash", "zsh", "ksh", "fish", "profile", "bashrc", "zshrc", "envrc",
        ],
        &SHELL,
    ),
    (&["bat", "cmd", "nt"], &BATCH),
    (&["ps1", "psm1", "psd1", "ps1xml"], &POWERSHELL),
    (&["sql", "ddl", "dml", "psql"], &SQL),
    (&["lua"], &LUA),
    (&["rb", "rbw", "rake", "gemspec", "ru", "podspec"], &RUBY),
    (&["pl", "pm", "t", "pod"], &PERL),
    (&["cmake"], &CMAKE),
    (&["asm", "s", "inc", "nasm", "masm"], &ASM),
    (&["vb", "bas", "frm", "cls"], &VB),
    (&["vbs", "vbe", "wsf"], &VBSCRIPT),
    (&["css", "scss", "less"], &CSS),
    (
        &[
            "html", "htm", "xhtml", "shtml", "php", "php3", "php4", "php5", "phtml", "asp", "aspx",
            "jsp", "vue", "svelte",
        ],
        &HTML,
    ),
    (
        &[
            "xml",
            "xsd",
            "xsl",
            "xslt",
            "svg",
            "xaml",
            "csproj",
            "vbproj",
            "fsproj",
            "vcxproj",
            "props",
            "targets",
            "sln",
            "config",
            "resx",
            "plist",
            "wsdl",
            "rss",
            "atom",
            "kml",
            "manifest",
            "nuspec",
            "storyboard",
            "axml",
            "ui",
            "dtd",
            "fxml",
            "gml",
        ],
        &XML,
    ),
    (
        &[
            "json",
            "geojson",
            "webmanifest",
            "har",
            "ipynb",
            "babelrc",
            "eslintrc",
            "prettierrc",
        ],
        &JSON,
    ),
    (&["yml", "yaml"], &YAML),
    (&["toml"], &TOML),
    (
        &[
            "ini",
            "cfg",
            "inf",
            "properties",
            "prefs",
            "editorconfig",
            "gitconfig",
            "gitmodules",
            "desktop",
            "service",
            "socket",
            "timer",
            "mount",
            "target",
            "url",
            "lnk",
            "env",
            "reg_ini",
            "npmrc",
            "pylintrc",
            "flake8",
            "tox",
        ],
        &INI,
    ),
    (&["conf", "htaccess", "htpasswd", "cnf", "rc"], &CONF),
    (&["md", "markdown", "mdown", "mkd"], &MARKDOWN),
    (&["diff", "patch", "rej"], &DIFF),
    (&["mk", "mak", "make"], &MAKE),
    (&["reg"], &REGISTRY),
    (&["zig"], &ZIG),
    (&["dart"], &DART),
    (&["tex", "sty", "bib", "latex"], &LATEX),
    (&["pas", "pp", "dpr", "lpr", "inc_pas"], &PASCAL),
    (&["tcl", "tk"], &TCL),
];

/// Files known by their whole name (lower case).
static BY_NAME: &[(&str, &Language)] = &[
    ("makefile", &MAKE),
    ("gnumakefile", &MAKE),
    ("cmakelists.txt", &CMAKE),
    ("dockerfile", &SHELL),
    ("containerfile", &SHELL),
    (".bashrc", &SHELL),
    (".bash_profile", &SHELL),
    (".bash_aliases", &SHELL),
    (".zshrc", &SHELL),
    (".profile", &SHELL),
    (".gitignore", &INI),
    (".gitattributes", &INI),
    (".dockerignore", &INI),
    (".env", &INI),
    ("gemfile", &RUBY),
    ("rakefile", &RUBY),
    ("vagrantfile", &RUBY),
    ("pipfile", &TOML),
    ("cargo.lock", &TOML),
    ("poetry.lock", &TOML),
    ("go.mod", &GO),
    ("fstab", &CONF),
    ("hosts", &CONF),
    ("sshd_config", &CONF),
    ("ssh_config", &CONF),
    ("nginx.conf", &CONF),
];

/// The language of a file by its name (no folder), None for plain text.
pub fn language_for(file_name: &str) -> Option<&'static Language> {
    let lower = file_name.to_ascii_lowercase();
    if let Some((_, lang)) = BY_NAME.iter().find(|(n, _)| *n == lower) {
        return Some(lang);
    }
    // `.env.local`, `Dockerfile.dev`: the first part names it.
    let ext = lower.rsplit_once('.').map(|(_, e)| e)?;
    let found = BY_EXTENSION
        .iter()
        .find(|(exts, _)| exts.contains(&ext))
        .map(|(_, lang)| *lang);
    // A log that was rotated or kept: `app.log.1`, `install.log.old`, `x.log.2026-01-01`.
    found.or_else(|| lower.contains(".log.").then_some(&LOG))
}

/// Every language, for the tests and for listing.
pub fn languages() -> impl Iterator<Item = &'static Language> {
    BY_EXTENSION
        .iter()
        .map(|(_, l)| *l)
        .chain(BY_NAME.iter().map(|(_, l)| *l))
}

/// The styles of a lexer: (style number, role). The roles of other styles are none.
pub fn roles_of(lexer: &str) -> &'static [(u32, Role)] {
    if lexer == "log" {
        return crate::log::ROLES;
    }
    styles::STYLES
        .iter()
        .find(|(name, _)| *name == lexer)
        .map_or(&[], |(_, rows)| rows)
}

/// A color and a look for a role: `0xBBGGRR`, bold, italic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    pub fore: u32,
    pub bold: bool,
    pub italic: bool,
}

const fn look(r: u8, g: u8, b: u8) -> Look {
    Look {
        fore: crate::rgb(r, g, b),
        bold: false,
        italic: false,
    }
}

impl Look {
    const fn bold(self) -> Look {
        Look { bold: true, ..self }
    }
    const fn italic(self) -> Look {
        Look {
            italic: true,
            ..self
        }
    }
}

/// How a role looks on a dark or a light background.
pub fn look_of(role: Role, dark: bool) -> Look {
    use Role::*;
    if dark {
        match role {
            Comment => look(106, 153, 85).italic(),
            String => look(206, 145, 120),
            Escape => look(215, 186, 125),
            Number => look(181, 206, 168),
            Keyword => look(86, 156, 214).bold(),
            Type => look(78, 201, 176),
            Operator => look(212, 212, 212),
            Preproc => look(197, 134, 192),
            Tag => look(86, 156, 214),
            Attribute => look(156, 220, 254),
            Variable => look(156, 220, 254),
            Heading => look(86, 156, 214).bold(),
            Link => look(79, 193, 255),
            Added => look(129, 199, 132),
            Removed => look(229, 115, 115),
            Changed => look(255, 213, 79),
            Error => look(244, 71, 71),
        }
    } else {
        match role {
            Comment => look(0, 128, 0).italic(),
            String => look(163, 21, 21),
            Escape => look(238, 153, 0),
            Number => look(9, 134, 88),
            Keyword => look(0, 0, 255).bold(),
            Type => look(38, 127, 153),
            Operator => look(60, 60, 60),
            Preproc => look(175, 0, 219),
            Tag => look(128, 0, 0),
            Attribute => look(255, 0, 0),
            Variable => look(0, 16, 128),
            Heading => look(0, 0, 255).bold(),
            Link => look(6, 69, 173),
            Added => look(27, 94, 32),
            Removed => look(183, 28, 28),
            Changed => look(130, 119, 23),
            Error => look(205, 49, 49),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_get_languages_by_extension_and_name() {
        let name = |f: &str| language_for(f).map(|l| l.name);
        assert_eq!(name("main.rs"), Some("Rust"));
        assert_eq!(name("MAIN.CPP"), Some("C++"));
        assert_eq!(name("a.json"), Some("JSON"));
        assert_eq!(name("docker-compose.yml"), Some("YAML"));
        assert_eq!(name("Cargo.toml"), Some("TOML"));
        assert_eq!(name("Makefile"), Some("Makefile"));
        assert_eq!(name("CMakeLists.txt"), Some("CMake"));
        assert_eq!(name(".gitignore"), Some("INI"));
        assert_eq!(name("sshd_config"), Some("Config"));
        assert_eq!(name("install.log"), Some("Log"));
        assert_eq!(name("app.log.1"), Some("Log"));
        assert_eq!(name("notes.txt"), None);
        assert_eq!(name("noext"), None);
    }

    #[test]
    fn every_extension_is_in_one_language_only() {
        let mut seen = std::collections::HashMap::new();
        for (exts, lang) in BY_EXTENSION {
            for e in *exts {
                if let Some(other) = seen.insert(*e, lang.name) {
                    panic!("{e} is {other} and {}", lang.name);
                }
            }
        }
    }

    #[test]
    fn every_language_has_styles_to_color() {
        for lang in languages() {
            let plain = matches!(lang.lexer, "makefile");
            assert!(
                plain || !roles_of(lang.lexer).is_empty(),
                "{} has no style table",
                lang.name
            );
        }
    }

    #[test]
    fn colors_differ_between_comment_and_string() {
        for dark in [false, true] {
            assert_ne!(
                look_of(Role::Comment, dark).fore,
                look_of(Role::String, dark).fore
            );
        }
    }
}
