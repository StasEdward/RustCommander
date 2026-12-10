//! SSH servers: the list the user keeps, the hosts of `~/.ssh/config`, and the command line
//! of `ssh.exe` for one of them.
//!
//! Passwords are never part of this: ssh asks for them.

use crate::ini::Ini;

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
            },
            Server {
                from_config: true,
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
    fn labels() {
        assert_eq!(server("nas").label(), "nas");
        let mut s = server("nas");
        s.name = " Home ".into();
        assert_eq!(s.label(), "Home");
    }
}
