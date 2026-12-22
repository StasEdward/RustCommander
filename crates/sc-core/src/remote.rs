//! SSH servers: the list the user keeps, the hosts of `~/.ssh/config`, and the command line
//! of `ssh.exe` for one of them.
//!
//! Passwords are never part of this: ssh asks for them.

use crate::entry::{ATTR_DIRECTORY, ATTR_HIDDEN, Entry};
use crate::ini::Ini;
use crate::path::WPath;
use crate::sftp::{Attrs, DirEntry};

/// Most servers kept; also what a corrupt count in the settings is cut to.
pub const MAX_SERVERS: usize = 200;

/// A server to connect to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Server {
    /// What it is called in the menu and on its tabs.
    pub name: String,
    /// Address, or a host of `~/.ssh/config`.
    pub host: String,
    /// Empty: as ssh decides.
    pub user: String,
    /// None: as ssh decides (22).
    pub port: Option<u16>,
    /// Private key file; empty: the usual ones.
    pub key: String,
    /// From `~/.ssh/config`, not from our list.
    pub from_config: bool,
    /// An Android device reached through ADB, not an SSH server: `host` is its key (see
    /// `adb::Device::key`) and the other fields are not used.
    pub adb: bool,
}

impl Server {
    /// The name, or the host when there is none.
    pub fn label(&self) -> &str {
        let name = self.name.trim();
        if name.is_empty() {
            self.host.trim()
        } else {
            name
        }
    }

    /// Why ssh could not be given this server; None when it can.
    pub fn problem(&self) -> Option<&'static str> {
        let host = self.host.trim();
        if host.is_empty() {
            return Some("Give the server's address");
        }
        if host.contains(char::is_whitespace) || host.contains(char::is_control) {
            return Some("An address has no spaces");
        }
        if self.user.trim().contains(char::is_whitespace) {
            return Some("A user name has no spaces");
        }
        None
    }

    /// The arguments of ssh that say where to connect. The host comes last, after `--`, so
    /// that none is taken for an option.
    pub fn ssh_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        let mut option = |flag: &str, value: &str| {
            args.push(flag.to_string());
            args.push(value.to_string());
        };
        if let Some(port) = self.port {
            option("-p", &port.to_string());
        }
        if !self.user.trim().is_empty() {
            option("-l", self.user.trim());
        }
        if !self.key.trim().is_empty() {
            option("-i", self.key.trim());
        }
        args.push("--".to_string());
        args.push(self.host.trim().to_string());
        args
    }
}

/// The hosts named in the text of an ssh configuration file, in order: those of its `Host`
/// lines that are no patterns.
pub fn config_hosts(text: &str) -> Vec<Server> {
    let mut out: Vec<Server> = Vec::new();
    for line in text.lines() {
        let line = line.trim().trim_start_matches('\u{feff}');
        let Some((word, rest)) = line.split_once(|c: char| c.is_whitespace() || c == '=') else {
            continue;
        };
        if !word.eq_ignore_ascii_case("host") {
            continue;
        }
        let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=');
        for host in rest.split_whitespace() {
            // A comment at the end of the line.
            if host.starts_with('#') {
                break;
            }
            let host = host.trim_matches('"');
            if host.is_empty()
                || host.contains(['*', '?', '!'])
                || out.iter().any(|s| s.host == host)
            {
                continue;
            }
            if out.len() >= MAX_SERVERS {
                return out;
            }
            out.push(Server {
                name: host.to_string(),
                host: host.to_string(),
                from_config: true,
                ..Server::default()
            });
        }
    }
    out
}

/// `arg` as one argument of a Windows command line, the way programs take it apart again
/// (`CommandLineToArgvW`).
pub fn quote_windows(arg: &str) -> String {
    let plain = !arg.is_empty() && !arg.contains(|c: char| c.is_whitespace() || c == '"');
    if plain {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                // The backslashes in front of a quote count double, and it needs its own.
                out.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                slashes = 0;
                out.push('"');
                continue;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', slashes));
                slashes = 0;
                out.push(c);
                continue;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}

/// The command line starting `program` with `args`.
pub fn command_line(program: &str, args: &[String]) -> String {
    // The program is always quoted: a path with spaces would be ambiguous otherwise.
    let mut out = format!("\"{program}\"");
    for a in args {
        out.push(' ');
        out.push_str(&quote_windows(a));
    }
    out
}

// ----- places on a server -------------------------------------------------------------------

// A panel shows folders by their `WPath`. A place on a server gets one too, of a form no
// Windows folder has: `\\sftp:nas\root\home\me` is `/home/me` on the server called `nas`.
// A server's names are bytes, nearly always UTF-8; what is not, and a backslash, which
// would look like a separator, is kept in code units that text does not use, so every name
// comes back as it was.

const ROOT: &str = "root";
/// Stands for a backslash in a name.
const BACKSLASH: char = '\u{F05C}';
/// A byte that is not UTF-8 is this much higher: half of a surrogate pair.
const ODD_BYTE: u16 = 0xDC00;

/// A name of the server as a panel keeps it.
pub fn name_to_wide(name: &[u8]) -> Vec<u16> {
    let mut out = Vec::with_capacity(name.len());
    for chunk in name.utf8_chunks() {
        for c in chunk.valid().chars() {
            let c = if c == '\\' { BACKSLASH } else { c };
            out.extend_from_slice(c.encode_utf16(&mut [0; 2]));
        }
        out.extend(chunk.invalid().iter().map(|b| ODD_BYTE + u16::from(*b)));
    }
    out
}

/// The name of the server that `name_to_wide` made `wide` from.
pub fn name_to_bytes(wide: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(wide.len());
    for c in char::decode_utf16(wide.iter().copied()) {
        let c = match c {
            Ok(BACKSLASH) => '\\',
            Ok(c) => c,
            Err(e) => match e.unpaired_surrogate().checked_sub(ODD_BYTE) {
                Some(b @ 0x80..=0xFF) => {
                    out.push(b as u8);
                    continue;
                }
                _ => char::REPLACEMENT_CHARACTER,
            },
        };
        out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
    }
    out
}

/// The part of a place that says which server: its label, without what a path cannot hold.
pub fn server_key(label: &str) -> String {
    label.replace(['\\', '/'], "_")
}

/// The place `path` (absolute) on the server with this key.
pub fn place(key: &str, path: &[u8]) -> WPath {
    let root = WPath::parse(&format!(r"\\sftp:{key}\{ROOT}")).unwrap_or_else(WPath::network);
    path.split(|b| *b == b'/')
        .filter(|p| !p.is_empty() && *p != b".")
        .fold(root, |at, part| at.join(&name_to_wide(part)))
}

/// The server's key and the path on it, if `place` is one on a server.
pub fn split_place(place: &WPath) -> Option<(String, Vec<u8>)> {
    if !place.is_remote() {
        return None;
    }
    let mut parts = place.as_wide().split(|c| *c == u16::from(b'\\')).skip(2);
    let server = String::from_utf16_lossy(parts.next()?);
    let key = server.strip_prefix("sftp:")?.to_string();
    parts.next()?; // the root
    let mut path = Vec::new();
    for part in parts {
        path.push(b'/');
        path.extend(name_to_bytes(part));
    }
    if path.is_empty() {
        path.push(b'/');
    }
    Some((key, path))
}

/// A place as the user sees it: `nas:/home/me`.
pub fn place_text(place: &WPath) -> Option<String> {
    let (key, path) = split_place(place)?;
    Some(format!("{key}:{}", String::from_utf8_lossy(&path)))
}

/// An entry of a server's folder as a panel lists it. `target`: what a link leads to. The
/// permissions are kept where a reparse tag would be, which such an entry has none of.
pub fn entry(e: &DirEntry, target: Option<Attrs>) -> Entry {
    let a = target.unwrap_or(e.attrs);
    let mut attrs = 0;
    if a.is_dir() {
        attrs |= ATTR_DIRECTORY;
    }
    if e.name.starts_with(b".") {
        attrs |= ATTR_HIDDEN;
    }
    let size = if a.is_dir() { 0 } else { a.size };
    let mut out = Entry::new(&name_to_wide(&e.name), size, filetime(a.mtime), attrs);
    out.reparse_tag = a.mode;
    out
}

/// A time of the server (seconds since 1970) as a Windows one; 0 stays 0: not known.
pub fn filetime(unix: u32) -> u64 {
    const EPOCH: u64 = 11_644_473_600;
    match unix {
        0 => 0,
        s => (u64::from(s) + EPOCH) * 10_000_000,
    }
}

/// The line for the shell of a server that goes to the folder `path` and starts the user's
/// own shell there. The path is quoted: whatever it holds, the shell takes it as a name.
pub fn shell_in(path: &[u8]) -> String {
    let path = String::from_utf8_lossy(path).replace('\'', r"'\''");
    format!("cd -- '{path}' && exec \"${{SHELL:-/bin/sh}}\" -l")
}
// ----- settings file ---------------------------------------------------------------------

const SECTION: &str = "Servers";

/// The servers saved in `ini`.
pub fn read(ini: &Ini) -> Vec<Server> {
    let count = ini
        .get(SECTION, "Count")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0)
        .min(MAX_SERVERS);
    (0..count)
        .filter_map(|i| {
            let get = |key: &str| {
                ini.get(SECTION, &format!("{key}{i}"))
                    .unwrap_or_default()
                    .trim()
                    .to_string()
            };
            let s = Server {
                name: get("Name"),
                host: get("Host"),
                user: get("User"),
                port: get("Port").parse().ok().filter(|p| *p != 0),
                key: get("Key"),
                from_config: false,
                adb: false,
            };
            s.problem().is_none().then_some(s)
        })
        .collect()
}

pub fn write(ini: &mut Ini, servers: &[Server]) {
    ini.clear_section(SECTION);
    let own: Vec<&Server> = servers
        .iter()
        .filter(|s| !s.from_config)
        .take(MAX_SERVERS)
        .collect();
    ini.set(SECTION, "Count", &own.len().to_string());
    for (i, s) in own.into_iter().enumerate() {
        let port = s.port.map(|p| p.to_string()).unwrap_or_default();
        for (key, value) in [
            ("Name", s.name.as_str()),
            ("Host", &s.host),
            ("User", &s.user),
            ("Port", &port),
            ("Key", &s.key),
        ] {
            if !value.is_empty() {
                ini.set(SECTION, &format!("{key}{i}"), value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(host: &str) -> Server {
        Server {
            host: host.into(),
            ..Server::default()
        }
    }

    #[test]
    fn hosts_of_a_configuration() {
        let text = "\u{feff}# mine\nHost nas home-server # local\n  HostName 10.0.0.2\n\
            host = web\nHOST\tdb\nHost *.example.com !bad ok?\nHost *\n  User me\n\
            HostName not.this.one\nHost nas\nHost \"quoted\"\nHost\n";
        let names: Vec<String> = config_hosts(text).into_iter().map(|s| s.host).collect();
        assert_eq!(names, ["nas", "home-server", "web", "db", "quoted"]);
        assert!(config_hosts(text).iter().all(|s| s.from_config));
        assert!(config_hosts("").is_empty());
    }

    #[test]
    fn arguments_of_ssh() {
        assert_eq!(server("nas").ssh_args(), ["--", "nas"]);
        let s = Server {
            name: "Work".into(),
            host: " 10.0.0.5 ".into(),
            user: "me".into(),
            port: Some(2222),
            key: r"C:\My Keys\id".into(),
            from_config: false,
            adb: false,
        };
        assert_eq!(
            s.ssh_args(),
            [
                "-p",
                "2222",
                "-l",
                "me",
                "-i",
                r"C:\My Keys\id",
                "--",
                "10.0.0.5"
            ]
        );
        // No option can be smuggled in as a host.
        assert_eq!(server("-oProxyCommand=calc").ssh_args()[0], "--");
    }

    #[test]
    fn what_is_wrong_with_a_server() {
        assert!(server(" ").problem().is_some());
        assert!(server("a b").problem().is_some());
        assert!(server("a\nb").problem().is_some());
        assert!(server("nas").problem().is_none());
        let mut s = server("nas");
        s.user = "two words".into();
        assert!(s.problem().is_some());
    }

    #[test]
    fn windows_quoting() {
        assert_eq!(quote_windows("abc"), "abc");
        assert_eq!(quote_windows(""), "\"\"");
        assert_eq!(quote_windows("a b"), "\"a b\"");
        assert_eq!(quote_windows(r"C:\a b\"), r#""C:\a b\\""#);
        assert_eq!(quote_windows(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote_windows(r#"a\"b c"#), r#""a\\\"b c""#);
        assert_eq!(quote_windows(r"a\b"), r"a\b");
        assert_eq!(
            command_line(r"C:\x\ssh.exe", &["-i".into(), r"C:\My Keys\id".into()]),
            r#""C:\x\ssh.exe" -i "C:\My Keys\id""#
        );
    }

    #[test]
    fn saved_and_read_back() {
        let servers = vec![
            Server {
                name: "Дом".into(),
                host: "10.0.0.5".into(),
                user: "me".into(),
                port: Some(2222),
                key: r"C:\keys\id".into(),
                from_config: false,
                adb: false,
            },
            Server {
                from_config: true,
                adb: false,
                ..server("nas")
            },
            server("web"),
        ];
        let mut ini = Ini::new();
        ini.set("Servers", "Host7", "stale");
        write(&mut ini, &servers);
        let back = Ini::parse(&ini.to_string());
        assert_eq!(read(&back), [servers[0].clone(), servers[2].clone()]);
        assert_eq!(back.get("Servers", "Host7"), None);
    }

    #[test]
    fn a_corrupt_section_is_bounded() {
        let ini = Ini::parse("[Servers]\nCount=4000000000\nHost1=x\nPort1=99999\nHost2=a b\n");
        assert_eq!(read(&ini), [server("x")]);
        assert!(read(&Ini::new()).is_empty());
    }

    #[test]
    fn places_round_trip() {
        for path in [
            "/",
            "/home/me",
            "/a b/\u{44F}.txt",
            "/back\\slash/x",
            "/\u{1F600}",
        ] {
            let p = place("nas", path.as_bytes());
            assert!(p.is_remote(), "{path}");
            let want = ("nas".to_string(), path.as_bytes().to_vec());
            assert_eq!(split_place(&p), Some(want));
            assert_eq!(place_text(&p), Some(format!("nas:{path}")));
        }
        // Not UTF-8.
        let odd = b"/x\xFFy\xC3/\x80";
        assert_eq!(split_place(&place("nas", odd)).unwrap().1, odd);
        assert_eq!(place("nas", b"//a/./b/"), place("nas", b"/a/b"));
        let local = WPath::parse(r"\\nas\share\x").unwrap();
        assert!(!local.is_remote());
        assert_eq!(split_place(&local), None);
        assert_eq!(server_key(r"a\b/c"), "a_b_c");
    }

    #[test]
    fn going_up_stops_at_the_servers_root() {
        let p = place("nas", b"/home/me");
        let (up, name) = p.up().unwrap();
        assert_eq!(up, place("nas", b"/home"));
        assert_eq!(String::from_utf16_lossy(&name), "me");
        let root = place("nas", b"/");
        assert_eq!(up.up().unwrap().0, root);
        assert!(root.is_root());
        assert_eq!(root.up(), None);
        assert_eq!(p.root(), root);
        assert_eq!(p.net_level(), None);
        // Saved and read back as text.
        assert_eq!(WPath::parse(&p.to_string()), Some(p));
    }

    #[test]
    fn places_as_the_user_types_them() {
        let at = |t| WPath::parse(t);
        assert_eq!(at(" nas:/home/me/ "), Some(place("nas", b"/home/me")));
        assert_eq!(at("nas:/"), Some(place("nas", b"/")));
        assert_eq!(at(r"nas:\home\.\x\..\me"), Some(place("nas", b"/home/me")));
        assert_eq!(at("nas:/../.."), Some(place("nas", b"/")));
        assert_eq!(at("my server:/x"), Some(place("my server", b"/x")));
        assert_eq!(at("nas:x"), None);
        assert!(!at(r"C:\x").unwrap().is_remote());
        assert!(!at("C:/x").unwrap().is_remote(), "a drive");
        assert_eq!(at("https://host/x"), None, "a link");
        assert!(!at(r"\\srv\share\a:/b").unwrap().is_remote());
        // The command line's cd, from a folder of the server.
        use crate::command::resolve_dir;
        let here = place("nas", b"/home/me");
        assert_eq!(resolve_dir(&here, ".."), Some(place("nas", b"/home")));
        assert_eq!(
            resolve_dir(&here, "a b/c"),
            Some(place("nas", b"/home/me/a b/c"))
        );
        assert_eq!(resolve_dir(&here, "/etc"), Some(place("nas", b"/etc")));
        assert_eq!(resolve_dir(&here, "web:/x"), Some(place("web", b"/x")));
    }

    #[test]
    fn entries_of_a_server() {
        let e = |name: &str, mode| DirEntry {
            name: name.into(),
            attrs: Attrs {
                size: 7,
                mode,
                mtime: 1_000_000_000,
            },
        };
        let f = entry(&e(".profile", 0o100_644), None);
        assert!(!f.is_dir() && !f.is_link());
        assert_eq!((f.size, f.attrs), (7, ATTR_HIDDEN));
        assert_eq!(f.mtime, 126_444_736_000_000_000);
        let link = e("www", 0o120_777);
        let dir = Attrs {
            mode: 0o040_755,
            ..Attrs::default()
        };
        assert!(
            entry(&link, Some(dir)).is_dir(),
            "a link to a folder is one"
        );
        assert!(!entry(&link, None).is_dir(), "a broken one is a file");
        assert_eq!(filetime(0), 0);
    }

    #[test]
    fn a_shell_in_a_folder() {
        assert_eq!(
            shell_in(b"/a b/it's; rm -rf ~"),
            r#"cd -- '/a b/it'\''s; rm -rf ~' && exec "${SHELL:-/bin/sh}" -l"#
        );
    }

    #[test]
    fn labels() {
        assert_eq!(server("nas").label(), "nas");
        let mut s = server("nas");
        s.name = " Home ".into();
        assert_eq!(s.label(), "Home");
    }
}
