//! The "star us on GitHub" prompt: when to ask, and starring through the `gh` CLI.

use serde::{Deserialize, Serialize};

use crate::update::fetch::command;

pub const REPO_URL: &str = "https://github.com/manta-db/manta";
// No leading slash: Git Bash-launched `gh` would read it as a file path.
const STAR_PATH: &str = "user/starred/manta-db/manta";
/// The first launch that asks.
pub const FIRST_ASK: u32 = 3;
/// Launches to wait after "Later".
pub const LATER_GAP: u32 = 5;

/// Persisted in `ui.json` under `star`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StarPrefs {
    pub launches: u32,
    /// Launch number that asks again; `0` means `FIRST_ASK`.
    pub next_ask: u32,
    /// Starred, sent to the browser, or "Don't ask again".
    pub done: bool,
}

impl StarPrefs {
    pub fn record_launch(&mut self) {
        self.launches = self.launches.saturating_add(1);
    }

    pub fn is_due(&self) -> bool {
        !self.done && self.launches >= self.next_ask.max(FIRST_ASK)
    }

    pub fn later(&mut self) {
        self.next_ask = self.launches.saturating_add(LATER_GAP);
    }

    pub fn finish(&mut self) {
        self.done = true;
    }

    /// Applies the `gh` check. `Some(gh)` shows the card; it already counts as "Later",
    /// so a card that is ignored (or hidden by the update card) waits too.
    pub fn check_result(&mut self, status: GhStatus) -> Option<bool> {
        if status == GhStatus::Starred {
            self.finish();
            return None;
        }
        self.later();
        Some(status == GhStatus::NotStarred)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GhStatus {
    Starred,
    NotStarred,
    /// `gh` missing, logged out, or failing: fall back to the browser.
    Unavailable,
}

/// `None` when `gh` could not be spawned, else `(exit success, stderr)`.
pub fn classify(output: Option<(bool, &str)>) -> GhStatus {
    match output {
        Some((true, _)) => GhStatus::Starred,
        Some((false, stderr)) if stderr.contains("HTTP 404") => GhStatus::NotStarred,
        _ => GhStatus::Unavailable,
    }
}

/// Blocking: asks GitHub through `gh` whether the user starred the repo.
pub fn gh_star_status() -> GhStatus {
    let out = command("gh").args(["api", STAR_PATH]).output().ok();
    let stderr = out
        .as_ref()
        .map(|o| String::from_utf8_lossy(&o.stderr).into_owned());
    classify(
        out.as_ref()
            .zip(stderr.as_deref())
            .map(|(o, s)| (o.status.success(), s)),
    )
}

/// Blocking: stars the repo through `gh`; `true` on success.
pub fn gh_star() -> bool {
    command("gh")
        .args(["api", "-X", "PUT", STAR_PATH])
        .output()
        .is_ok_and(|o| o.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_from_third_launch_until_finished() {
        let mut s = StarPrefs::default();
        s.record_launch();
        s.record_launch();
        assert!(!s.is_due());
        s.record_launch();
        assert!(s.is_due());
        s.finish();
        assert!(!s.is_due());
    }

    #[test]
    fn later_waits_five_more_launches() {
        let mut s = StarPrefs {
            launches: 3,
            ..Default::default()
        };
        s.later();
        assert_eq!(s.next_ask, 8);
        for _ in 0..4 {
            s.record_launch();
        }
        assert!(!s.is_due()); // launch 7
        s.record_launch();
        assert!(s.is_due()); // launch 8
    }

    #[test]
    fn ignored_card_waits_like_later() {
        let mut s = StarPrefs {
            launches: 3,
            ..Default::default()
        };
        assert_eq!(s.check_result(GhStatus::NotStarred), Some(true));
        assert!(!s.is_due());
        assert_eq!(s.next_ask, 8);

        let mut s = StarPrefs {
            launches: 3,
            ..Default::default()
        };
        assert_eq!(s.check_result(GhStatus::Unavailable), Some(false));
        assert_eq!(s.next_ask, 8);

        let mut s = StarPrefs {
            launches: 3,
            ..Default::default()
        };
        assert_eq!(s.check_result(GhStatus::Starred), None);
        assert!(s.done);
    }

    #[test]
    fn classify_gh_results() {
        assert_eq!(classify(Some((true, ""))), GhStatus::Starred);
        assert_eq!(
            classify(Some((false, "gh: Not Found (HTTP 404)"))),
            GhStatus::NotStarred
        );
        assert_eq!(
            classify(Some((
                false,
                "To get started with GitHub CLI, please run:  gh auth login"
            ))),
            GhStatus::Unavailable
        );
        assert_eq!(classify(None), GhStatus::Unavailable);
    }
}
