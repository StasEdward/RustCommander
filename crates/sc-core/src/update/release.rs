//! Releases as GitHub's REST API lists them, version numbers and release notes.
//!
//! The answer comes from the network and is not trusted: it is bounded in size, and a
//! release is used only when its tag is `vX.Y.Z`, it is neither a draft nor a pre-release.

use serde_json::Value;
use std::fmt;

/// The repository the app updates from.
pub const REPO: &str = "StasEdward/RustCommander";

/// Largest API answer read, in bytes.
pub const MAX_ANSWER: usize = 2 << 20;

/// The release list: newest first, enough of them for the notes of skipped releases.
pub fn releases_url() -> String {
    format!("https://api.github.com/repos/{REPO}/releases?per_page=30")
}

/// A release version `major.minor.patch`, ordered numerically.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    /// `0.1.20` or `v0.1.20`; nothing else (no pre-release suffix, no spaces).
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.strip_prefix('v').unwrap_or(s);
        let mut parts = s.split('.');
        let mut num = || -> Option<u32> {
            let p = parts.next()?;
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            p.parse().ok()
        };
        let v = Version {
            major: num()?,
            minor: num()?,
            patch: num()?,
        };
        parts.next().is_none().then_some(v)
    }

    /// The release tag, `v0.1.20`.
    pub fn tag(&self) -> String {
        format!("v{self}")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// One usable release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// Release notes (Markdown, as CI generates them).
    pub notes: String,
}

/// Parses the API's release list. Unusable releases are left out; an answer that is not a
/// JSON array (an error object, an HTML page, a cut-off answer) is an error.
pub fn parse_releases(json: &str) -> Result<Vec<Release>, String> {
    if json.len() > MAX_ANSWER {
        return Err("GitHub's answer is too large".into());
    }
    let root: Value =
        serde_json::from_str(json).map_err(|e| format!("GitHub's answer is not readable: {e}"))?;
    let Some(items) = root.as_array() else {
        let msg = root.get("message").and_then(Value::as_str).unwrap_or("");
        return Err(format!("GitHub did not list the releases. {msg}")
            .trim()
            .to_string());
    };
    let mut out: Vec<Release> = items.iter().filter_map(release_of).collect();
    out.sort_by_key(|r| std::cmp::Reverse(r.version));
    Ok(out)
}

fn release_of(item: &Value) -> Option<Release> {
    let flag = |k: &str| item.get(k).and_then(Value::as_bool).unwrap_or(false);
    if flag("draft") || flag("prerelease") {
        return None;
    }
    let tag = item.get("tag_name")?.as_str()?;
    if !tag.starts_with('v') {
        return None;
    }
    let version = Version::parse(tag)?;
    if tag != version.tag() {
        return None;
    }
    Some(Release {
        version,
        notes: item
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

/// The releases newer than `current`, newest first (`releases` as `parse_releases` gives).
pub fn newer_than(releases: &[Release], current: Version) -> Vec<&Release> {
    releases.iter().filter(|r| r.version > current).collect()
}

/// The notes of `newer` (newest first) as one Markdown document for the viewer.
pub fn notes_markdown(newer: &[&Release], current: Version) -> String {
    let mut md = format!("# What's new since {}\n", current.tag());
    for r in newer {
        md.push_str(&format!("\n## {}\n\n", r.version.tag()));
        let notes = r.notes.trim();
        md.push_str(if notes.is_empty() {
            "(no notes)"
        } else {
            notes
        });
        md.push('\n');
    }
    md
}

/// Construct the browser URL from the repository and parsed version only.
pub fn release_page(version: Version) -> String {
    format!("https://github.com/{REPO}/releases/tag/{}", version.tag())
}

/// Whether the app may connect to `url`: HTTPS to GitHub (the API, release pages and the
/// download hosts it redirects to), on the default port, with no user name.
pub fn allowed_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains(['@', ':']) {
        return false;
    }
    let host = authority.to_ascii_lowercase();
    host == "github.com" || host == "api.github.com" || host.ends_with(".githubusercontent.com")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../tests/data/update/releases.json");

    #[test]
    fn versions_parse_and_order() {
        assert_eq!(
            Version::parse("v0.1.20"),
            Some(Version {
                major: 0,
                minor: 1,
                patch: 20
            })
        );
        assert_eq!(Version::parse("0.1.20"), Version::parse("v0.1.20"));
        for bad in [
            "",
            "v1.2",
            "1.2.3.4",
            "v1.2.x",
            "V1.2.3",
            " 1.2.3",
            "1.2.3-rc1",
            "+1.2.3",
            "1.2.99999999999",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
        assert!(Version::parse("0.1.10") > Version::parse("0.1.9"));
        assert!(Version::parse("0.2.0") > Version::parse("0.1.99"));
        assert_eq!(Version::parse("v0.1.9").unwrap().tag(), "v0.1.9");
        assert_eq!(Version::parse("v0.1.9").unwrap().to_string(), "0.1.9");
    }

    #[test]
    fn releases_parse_newest_first_skipping_unusable() {
        let r = parse_releases(FIXTURE).unwrap();
        let tags: Vec<String> = r.iter().map(|r| r.version.tag()).collect();
        assert_eq!(tags, ["v0.1.21", "v0.1.20", "v0.1.19"]);
        assert!(r[1].notes.contains("Separate hidden/system"));
    }

    #[test]
    fn release_without_assets_links_to_the_project() {
        let r =
            parse_releases(r#"[{"tag_name":"v1.2.3","html_url":"https://example.com"}]"#).unwrap();
        assert_eq!(
            release_page(r[0].version),
            "https://github.com/StasEdward/RustCommander/releases/tag/v1.2.3"
        );
    }

    /// RUSTSEC-2026-0650: nested RawValue markers made serde_json overflow the stack while
    /// parsing a `Value`, past its depth limit. This answer (1.7 MB) fits under MAX_ANSWER.
    #[test]
    fn a_hostile_deeply_nested_answer_is_an_error_not_a_crash() {
        fn payload(layers: usize) -> String {
            let mut nested = "1".to_string();
            for _ in 0..layers {
                let text = format!("{}{nested}{}", "[".repeat(120), "]".repeat(120))
                    .replace('\\', "\\u005c")
                    .replace('"', "\\u0022");
                nested = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
            }
            nested
        }
        let hostile = payload(400);
        assert!(hostile.len() <= MAX_ANSWER);
        assert!(parse_releases(&hostile).is_err());
    }

    #[test]
    fn garbage_and_error_answers_are_errors() {
        for s in [
            "",
            "<html>rate limited</html>",
            "{\"message\":\"API rate limit exceeded\"}",
            "[{\"tag_name\":",
        ] {
            assert!(parse_releases(s).is_err(), "{s}");
        }
        assert_eq!(parse_releases("[]").unwrap(), vec![]);
        let huge = format!("[{}]", " ".repeat(MAX_ANSWER + 1));
        assert!(parse_releases(&huge).is_err());
    }

    #[test]
    fn newer_releases_and_their_notes() {
        let r = parse_releases(FIXTURE).unwrap();
        let cur = Version::parse("0.1.18").unwrap();
        let newer = newer_than(&r, cur);
        assert_eq!(newer.len(), 3);
        let md = notes_markdown(&newer, cur);
        assert!(md.starts_with("# What's new since v0.1.18"));
        assert!(md.find("## v0.1.20").unwrap() < md.find("## v0.1.19").unwrap());
        assert!(newer_than(&r, Version::parse("0.1.21").unwrap()).is_empty());
        assert_eq!(newer_than(&r, Version::parse("0.1.19").unwrap()).len(), 2);
    }

    #[test]
    fn only_github_https_urls_are_allowed() {
        assert!(allowed_url("https://api.github.com/repos/x/y/releases"));
        assert!(allowed_url(
            "https://github.com/x/y/releases/download/v1.0.0/a.zip"
        ));
        assert!(allowed_url(
            "https://release-assets.githubusercontent.com/a?b=c"
        ));
        assert!(allowed_url("https://GitHub.com/x"));
        for bad in [
            "http://github.com/x",
            "https://github.com.evil.io/x",
            "https://evilgithubusercontent.com/x",
            "https://user@github.com/x",
            "https://example.com/x",
            "ftp://github.com/x",
            "https://github.com:8443/x",
            "https://",
        ] {
            assert!(!allowed_url(bad), "{bad}");
        }
    }

    #[test]
    fn the_api_url_names_the_repository() {
        assert_eq!(
            releases_url(),
            "https://api.github.com/repos/StasEdward/RustCommander/releases?per_page=30"
        );
    }
}
