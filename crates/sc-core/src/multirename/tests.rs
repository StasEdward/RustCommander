use super::*;

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn text(n: &[u16]) -> String {
    String::from_utf16_lossy(n)
}

fn file(name: &str) -> Source {
    Source {
        name: w(name),
        is_dir: false,
        time: Some(Stamp {
            year: 2026,
            month: 12,
            day: 22,
            hour: 17,
            minute: 16,
            second: 23,
        }),
    }
}

fn dir(name: &str) -> Source {
    Source {
        is_dir: true,
        ..file(name)
    }
}

fn masks(name: &str, ext: &str) -> Rules {
    Rules {
        name: name.into(),
        ext: ext.into(),
        ..Rules::default()
    }
}

/// Renames `sources` in a folder that also holds `others`.
fn judge(sources: &[Source], others: &[&str], rules: &Rules) -> Preview {
    let others: Vec<Vec<u16>> = others.iter().map(|o| w(o)).collect();
    let all = sources.iter().map(|s| &s.name[..]);
    let all = Neighbours::new(all.chain(others.iter().map(|o| &o[..])));
    preview(sources, rules, &all).unwrap()
}

fn new(rules: &Rules, name: &str) -> String {
    text(&judge(&[file(name)], &[], rules).items[0].0)
}

fn names(p: &Preview) -> Vec<String> {
    p.items.iter().map(|i| text(&i.0)).collect()
}

fn statuses(p: &Preview) -> Vec<Status> {
    p.items.iter().map(|i| i.1).collect()
}

#[test]
fn masks_make_names() {
    let photo = "IMG_0412.JPG";
    let counted = Rules {
        digits: 3,
        ..masks("[N]_[C]", "[E]")
    };
    assert_eq!(new(&counted, photo), "IMG_0412_001.JPG");
    for (name, want) in [
        ("[N5-]", "0412.JPG"),
        ("[N1]-[E2-3]", "I-PG.JPG"),
        ("[YMD]-[hms]", "20261222-171623.JPG"),
        ("[Y].[M].[D] [h][m][s]", "2026.12.22 171623.JPG"),
        ("[N20]x", "x.JPG"),
        ("[N6-99]", "412.JPG"),
        ("a]b", "a]b.JPG"),
    ] {
        assert_eq!(new(&masks(name, "[E]"), photo), want, "{name}");
    }
    assert_eq!(new(&masks("[N]", ""), photo), "IMG_0412");
    assert_eq!(new(&masks("[N]", "[C]"), photo), "IMG_0412.1");
    let mut old = file("a.b");
    old.time = None;
    assert_eq!(
        names(&judge(&[old], &[], &masks("[N]-[YMD][h]", "[E]"))),
        ["a-.b"]
    );
}

#[test]
fn names_without_an_extension() {
    let plain = [file(".gitignore"), file("README")];
    let p = judge(&plain, &[], &Rules::default());
    assert_eq!(names(&p), [".gitignore", "README"]);
    assert_eq!(statuses(&p), [Status::Unchanged; 2]);
    assert!(!p.ready());
    let p = judge(&[dir("a.b")], &[], &masks("[N]x", "txt"));
    assert_eq!(names(&p), ["a.bx"]);
}

#[test]
fn wrong_masks() {
    let all = Neighbours::new(std::iter::empty());
    for (mask, said) in [
        ("[X]", "unknown mask [X]"),
        ("[N0]", "unknown mask [N0]"),
        ("[N5-2]", "unknown mask [N5-2]"),
        ("[]", "unknown mask []"),
        ("[C2]", "unknown mask [C2]"),
        ("[N+1]", "unknown mask [N+1]"),
        ("a[N", "\"[\" without \"]\""),
    ] {
        for rules in [masks(mask, ""), masks("a", mask)] {
            let e = preview(&[file("a.txt")], &rules, &all).unwrap_err();
            assert_eq!(e.to_string(), said);
        }
    }
}

#[test]
fn find_ignores_case_and_replaces_all() {
    let run = |find: &str, replace: &str, name: &str| {
        let rules = Rules {
            find: find.into(),
            replace: replace.into(),
            ..Rules::default()
        };
        new(&rules, name)
    };
    assert_eq!(run("img", "a", "IMG_img.JPG"), "a_a.JPG");
    assert_eq!(run(".jpg", ".jpeg", "IMG_img.JPG"), "IMG_img.jpeg");
    assert_eq!(run(".", "-", "a.b.txt"), "a-b-txt");
    assert_eq!(run("привет", "x", "ПРИВЕТ.txt"), "x.txt");
    assert_eq!(run("aa", "a", "aaaa"), "aa", "not searched again");
    assert_eq!(run("longer than the name", "a", "b"), "b");
}

#[test]
fn case_of_the_whole_name() {
    for (case, want) in [
        (Case::Keep, "aB.TxT"),
        (Case::Upper, "AB.TXT"),
        (Case::Lower, "ab.txt"),
        (Case::First, "Ab.txt"),
    ] {
        let rules = Rules {
            case,
            ..Rules::default()
        };
        assert_eq!(new(&rules, "aB.TxT"), want);
    }
}

#[test]
fn the_counter_goes_on() {
    let rules = Rules {
        start: 10,
        step: -5,
        digits: 2,
        ..masks("[C]", "")
    };
    let files = [file("a"), file("05"), file("c"), file("d")];
    let p = judge(&files, &[], &rules);
    assert_eq!(names(&p), ["10", "05", "00", "-05"]);
    assert_eq!(p.items[1].1, Status::Unchanged);
    assert_eq!((p.changes, p.problems), (3, 0));
    // The ends of the numbers are no crash.
    let far = Rules {
        start: i64::MAX,
        step: i64::MAX,
        ..rules
    };
    judge(&files, &[], &far);
}

#[test]
fn parts_count_whole_characters() {
    assert_eq!(new(&masks("[N1-2]", ""), "😀ab"), "😀a");
    assert_eq!(new(&masks("[N2]", ""), "😀ab"), "a");
    let mut broken = file("");
    broken.name = vec![0x61, 0xD800, 0x62];
    let p = judge(&[broken], &[], &masks("x[N]", ""));
    assert_eq!(p.items[0].0, [0x78, 0x61, 0xD800, 0x62]);
}

/// Gives each source the name after it by the letters of its old name.
fn swap(pairs: &[(&str, &str)], others: &[&str]) -> Vec<Status> {
    let sources: Vec<Source> = pairs.iter().map(|p| file(p.0)).collect();
    let new: Vec<Vec<u16>> = pairs.iter().map(|p| w(p.1)).collect();
    let others: Vec<Vec<u16>> = others.iter().map(|o| w(o)).collect();
    let all = sources.iter().map(|s| &s.name[..]);
    let all = Neighbours::new(all.chain(others.iter().map(|o| &o[..])));
    judged(&sources, new, &all)
        .items
        .iter()
        .map(|i| i.1)
        .collect()
}

#[test]
fn problems() {
    use Status::*;
    assert_eq!(
        swap(&[("a", "a?"), ("c", "d")], &[]),
        [Bad(NameProblem::BadCharacter), Rename]
    );
    assert_eq!(swap(&[("a", "x.txt"), ("b", "X.TXT")], &[]), [Twice, Twice]);
    assert_eq!(swap(&[("a", "b")], &["B"]), [Taken]);
    assert_eq!(swap(&[("a", "b"), ("b", "a")], &[]), [Rename, Rename]);
    assert_eq!(swap(&[("a", "b"), ("b", "b")], &[]), [Taken, Unchanged]);
    assert_eq!(swap(&[("a.txt", "A.txt")], &[]), [Rename]);
    // An item that cannot be renamed keeps its name.
    assert_eq!(
        swap(&[("a", "b"), ("b", "c?")], &[]),
        [Taken, Bad(NameProblem::BadCharacter)]
    );
    let p = judge(&[file("a"), file("b")], &[], &masks("x", ""));
    assert_eq!((p.changes, p.problems, p.ready()), (0, 2, false));
}

#[test]
fn a_hidden_neighbour_takes_a_name() {
    let p = judge(&[file("a.txt")], &["Hidden.txt"], &masks("hidden", "[E]"));
    assert_eq!(statuses(&p), [Status::Taken]);
}

/// Two names are the same exactly when the disk takes them for one file.
#[test]
fn names_are_compared_as_the_disk_does() {
    let dir = std::env::temp_dir().join(format!("sc-rename-key-{}", std::process::id()));
    for (a, b) in [
        ("a", "A"),
        ("ж", "Ж"),
        ("é", "É"),
        ("i", "İ"),
        ("i", "ı"),
        ("k", "\u{212A}"),
        ("ß", "\u{1E9E}"),
        ("ss", "ß"),
        ("σ", "ς"),
        ("s", "ſ"),
        ("ω", "\u{2126}"),
        ("å", "\u{212B}"),
        ("µ", "μ"),
    ] {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(a), "").unwrap();
        let one = dir.join(b).exists();
        std::fs::remove_dir_all(&dir).unwrap();
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        assert_eq!(key(&w(a)) == key(&w(b)), one, "{a} and {b}");
    }
}
