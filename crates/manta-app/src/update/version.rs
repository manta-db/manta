//! Version constants and semver-lite comparison for the updater.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// True only for builds compiled with `MANTA_RELEASE=1`; other builds never check for updates.
pub fn is_release_build() -> bool {
    matches!(option_env!("MANTA_RELEASE"), Some("1"))
}

/// Version shown in the UI: `0.2.0`, or `0.2.0-dev` outside release builds.
pub fn display_version() -> String {
    if is_release_build() {
        VERSION.to_string()
    } else {
        format!("{VERSION}-dev")
    }
}

/// Parses `MAJOR.MINOR.PATCH[-rc.N]` into a sortable key. A release sorts after every rc of it.
fn parse(v: &str) -> (u64, u64, u64, u64) {
    let v = v.trim().trim_start_matches('v');
    let (core, pre) = match v.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (v, None),
    };
    let mut nums = core.split('.').map(|p| p.parse::<u64>().unwrap_or(0));
    let major = nums.next().unwrap_or(0);
    let minor = nums.next().unwrap_or(0);
    let patch = nums.next().unwrap_or(0);
    let rank = match pre {
        None => u64::MAX,
        Some(pre) => pre
            .strip_prefix("rc.")
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0),
    };
    (major, minor, patch, rank)
}

/// True when `a` is strictly later than `b`.
pub fn newer(a: &str, b: &str) -> bool {
    parse(a) > parse(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rc_orders_before_release() {
        assert!(newer("0.2.0", "0.2.0-rc.3"));
        assert!(!newer("0.2.0-rc.3", "0.2.0"));
    }
    #[test]
    fn rc_numbers_compare_numerically() {
        assert!(newer("0.2.0-rc.10", "0.2.0-rc.9"));
    }
    #[test]
    fn same_version_is_not_newer() {
        assert!(!newer("0.2.0", "0.2.0"));
        assert!(!newer("v0.2.0", "0.2.0"));
    }
    #[test]
    fn minor_and_patch() {
        assert!(newer("0.10.0", "0.9.9"));
        assert!(newer("0.2.1", "0.2.0-rc.1"));
    }
    #[test]
    fn display_version_marks_dev() {
        if !is_release_build() {
            assert_eq!(display_version(), format!("{VERSION}-dev"));
        }
    }
}
