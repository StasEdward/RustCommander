//! When to look for a new release, and which one the banner shows.

use super::Version;

/// The least time between two checks the app makes by itself. It makes them at start
/// only: a copy left running does not look again.
pub const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;

/// The `[Update]` settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateSettings {
    /// Look for a new release a few seconds after start (at most once a day).
    pub check_at_startup: bool,
    /// When the last successful check was, in Unix seconds.
    pub last_check: Option<u64>,
    /// The release whose banner the user closed: no banner for it, nor for older ones.
    pub dismissed: Option<Version>,
    /// The newest release the last check found, when it was newer than the app then: its
    /// banner is brought back after a restart (see [`check_at_start`]).
    pub found: Option<Version>,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            check_at_startup: true,
            last_check: None,
            dismissed: None,
            found: None,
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

/// Whether the first check after start is made: when one is due, or when the last check
/// found a release that would still get a banner (a restart must not hide it for a day).
pub fn check_at_start(
    last_check: Option<u64>,
    now: u64,
    found: Option<Version>,
    current: Version,
    dismissed: Option<Version>,
) -> bool {
    check_due(last_check, now) || banner_for(found, current, dismissed).is_some()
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
    fn a_known_update_is_looked_up_again_at_start() {
        let v = Version::parse;
        let cur = v("0.1.20").unwrap();
        let day = CHECK_INTERVAL_SECS;
        // Checked an hour ago and v0.1.23 was out: the banner comes back after a restart.
        assert!(check_at_start(
            Some(10 * day),
            10 * day + 3600,
            v("0.1.23"),
            cur,
            None
        ));
        // Nothing newer known, or it was dismissed, or the app was updated meanwhile.
        assert!(!check_at_start(
            Some(10 * day),
            10 * day + 3600,
            None,
            cur,
            None
        ));
        assert!(!check_at_start(
            Some(10 * day),
            10 * day + 3600,
            v("0.1.23"),
            cur,
            v("0.1.23")
        ));
        assert!(!check_at_start(
            Some(10 * day),
            10 * day + 3600,
            v("0.1.20"),
            cur,
            None
        ));
        // A due check happens anyway.
        assert!(check_at_start(Some(0), 2 * day, None, cur, None));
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
