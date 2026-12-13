//! When to look for a new release, and which one the banner shows.

use super::Version;

/// How often the app looks for a new release by itself.
pub const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;

/// The `[Update]` settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateSettings {
    /// Look for a new release a few seconds after start (and daily while running).
    pub check_at_startup: bool,
    /// When the last successful check was, in Unix seconds.
    pub last_check: Option<u64>,
    /// The release whose banner the user closed: no banner for it, nor for older ones.
    pub dismissed: Option<Version>,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            check_at_startup: true,
            last_check: None,
            dismissed: None,
        }
    }
}

/// Whether a check is due at `now` (Unix seconds). A last check in the future (a clock
/// that was wrong, a copied settings file) counts as never.
pub fn check_due(last_check: Option<u64>, now: u64) -> bool {
    match last_check {
        Some(last) if last <= now => now - last >= CHECK_INTERVAL_SECS,
        _ => true,
    }
}

/// The release the banner offers: the newest one, when it is newer than the running
/// version and than the one the user dismissed.
pub fn banner_for(
    newest: Option<Version>,
    current: Version,
    dismissed: Option<Version>,
) -> Option<Version> {
    newest.filter(|&n| n > current && dismissed.is_none_or(|d| n > d))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_check_is_due_once_a_day() {
        let day = CHECK_INTERVAL_SECS;
        assert!(check_due(None, 1_000));
        assert!(!check_due(Some(1_000), 1_000 + day - 1));
        assert!(check_due(Some(1_000), 1_000 + day));
        assert!(
            check_due(Some(5_000), 1_000),
            "a LastCheck in the future counts as never"
        );
    }

    #[test]
    fn the_banner_skips_a_dismissed_release_only() {
        let v = Version::parse;
        let cur = v("0.1.20").unwrap();
        assert_eq!(banner_for(v("0.1.23"), cur, None), v("0.1.23"));
        assert_eq!(banner_for(v("0.1.23"), cur, v("0.1.23")), None);
        assert_eq!(banner_for(v("0.1.24"), cur, v("0.1.23")), v("0.1.24"));
        assert_eq!(banner_for(v("0.1.20"), cur, None), None);
        assert_eq!(banner_for(v("0.1.19"), cur, None), None);
        assert_eq!(banner_for(None, cur, None), None);
    }
}
