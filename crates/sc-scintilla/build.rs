//! Builds Scintilla and a chosen set of Lexilla lexers (third_party/) into a static library.
//! No DLL and nothing to install: the control is part of the exe.

use std::path::{Path, PathBuf};

fn sources(dir: &Path, skip: &[&str], out: &mut Vec<PathBuf>) {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "cxx"))
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            !skip.contains(&name)
        })
        .collect();
    found.sort();
    out.extend(found);
}

fn main() {
    let third = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party");
    let sci = third.join("scintilla");
    let lex = third.join("lexilla");
    let mut files = Vec::new();
    sources(&sci.join("src"), &[], &mut files);
    sources(&sci.join("win32"), &[], &mut files);
    sources(&lex.join("lexlib"), &[], &mut files);
    sources(&lex.join("lexers"), &[], &mut files);
    files.push(lex.join("Lexilla.cxx"));

    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++20")
        .warnings(false)
        .flag_if_supported("/utf-8")
        .flag_if_supported("/EHsc")
        // The built-in search instead of std::regex: less code, and what Scintilla's own
        // makefiles choose for a small build.
        .define("NO_CXX11_REGEX", None)
        // The lexers are linked in, not exported from a DLL.
        .define("LEXILLA_NO_EXPORT", None)
        .define("UNICODE", None)
        .define("_UNICODE", None)
        .include(sci.join("include"))
        .include(sci.join("src"))
        .include(sci.join("win32"))
        .include(lex.join("include"))
        .include(lex.join("lexlib"))
        .files(&files);
    build.compile("scintilla");
    for lib in [
        "imm32", "ole32", "oleaut32", "user32", "gdi32", "advapi32", "comctl32", "shell32",
    ] {
        println!("cargo:rustc-link-lib={lib}");
    }
    println!("cargo:rerun-if-changed=../../third_party");
    println!("cargo:rerun-if-changed=build.rs");
}
