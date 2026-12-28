//! Pure update state: what the card, the status-bar chip and Settings show.

use crate::trf;
use std::path::PathBuf;

use super::apply::Prepared;
use super::fetch::Channel;
use super::manifest::Manifest;

/// Channel to use and whether to persist it. First run on an rc build opts into Beta.
pub fn effective_channel(saved: Option<Channel>, running: &str) -> (Channel, bool) {
    match saved {
        Some(c) => (c, false),
        None if running.contains('-') => (Channel::Beta, true),
        None => (Channel::Stable, false),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Idle,
    Checking,
    UpToDate,
    Available(Manifest),
    Downloading {
        m: Manifest,
        received: u64,
        total: u64,
    },
    Ready {
        m: Manifest,
        prepared: Prepared,
    },
    Manual {
        m: Manifest,
        file: PathBuf,
        command: Option<String>,
        copied: bool,
    },
    Blocked {
        m: Manifest,
        prepared: Prepared,
    },
    Error {
        message: String,
        m: Option<Manifest>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct UpdateModel {
    pub phase: Phase,
    pub hidden: bool,
    pub last_checked: Option<chrono::DateTime<chrono::Local>>,
    pub last_error: Option<String>,
    pub disabled: bool,
}

impl Default for UpdateModel {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            hidden: false,
            last_checked: None,
            last_error: None,
            disabled: false,
        }
    }
}

impl UpdateModel {
    /// True while an offer (or its download/install state) is on screen.
    fn offer_showing(&self) -> bool {
        matches!(
            self.phase,
            Phase::Available(_)
                | Phase::Downloading { .. }
                | Phase::Ready { .. }
                | Phase::Manual { .. }
                | Phase::Blocked { .. }
                | Phase::Error { m: Some(_), .. }
        )
    }

    pub fn checked(&mut self, r: Result<Option<Manifest>, String>, manual: bool) {
        match r {
            Err(message) => {
                // Background failures are silent: only Check now records the error.
                if manual {
                    self.last_error = Some(message.clone());
                }
                if self.phase == Phase::Checking {
                    self.phase = Phase::Idle;
                }
                if manual && !self.offer_showing() {
                    self.phase = Phase::Error { message, m: None };
                }
            }
            Ok(found) => {
                self.last_checked = Some(chrono::Local::now());
                self.last_error = None;
                match found {
                    // Never disturb a download or a staged install.
                    _ if self.offer_showing() && !matches!(self.phase, Phase::Available(_)) => {}
                    Some(m) => {
                        // A hidden card stays hidden for the version it was hidden on.
                        let same =
                            matches!(&self.phase, Phase::Available(o) if o.version == m.version);
                        self.phase = Phase::Available(m);
                        if !same {
                            self.hidden = false;
                        }
                    }
                    None => self.phase = Phase::UpToDate,
                }
            }
        }
    }

    /// The card's × (or –). An error has no chip, so dismissing it goes back to
    /// `Idle` and the next check offers again; anything else hides behind the chip.
    pub fn dismiss(&mut self) {
        if matches!(self.phase, Phase::Error { .. }) {
            self.phase = Phase::Idle;
            self.hidden = false;
        } else {
            self.hidden = true;
        }
    }

    pub fn percent(&self) -> Option<u8> {
        match &self.phase {
            Phase::Downloading {
                received, total, ..
            } => Some(if *total == 0 {
                0
            } else {
                (received.saturating_mul(100) / total).min(100) as u8
            }),
            _ => None,
        }
    }

    pub fn card_visible(&self) -> bool {
        !self.hidden && self.offer_showing()
    }

    pub fn chip_label(&self) -> Option<String> {
        if !self.hidden {
            return None;
        }
        match &self.phase {
            Phase::Downloading { .. } => Some(trf!("Downloading {percent}%", percent = self.percent()?)),
            Phase::Available(m)
            | Phase::Ready { m, .. }
            | Phase::Manual { m, .. }
            | Phase::Blocked { m, .. } => Some(trf!("Update {version}", version = m.version)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn man(v: &str) -> Manifest {
        Manifest {
            version: v.into(),
            prerelease: false,
            released: String::new(),
            key: "k1".into(),
            assets: BTreeMap::new(),
        }
    }

    #[test]
    fn rc_first_run_saves_beta() {
        assert_eq!(effective_channel(None, "0.2.0-rc.1"), (Channel::Beta, true));
        assert_eq!(effective_channel(None, "0.2.0"), (Channel::Stable, false));
    }

    #[test]
    fn saved_channel_wins() {
        assert_eq!(
            effective_channel(Some(Channel::Stable), "0.2.0-rc.1"),
            (Channel::Stable, false)
        );
    }

    #[test]
    fn background_error_is_silent() {
        let mut m = UpdateModel::default();
        m.checked(Err("offline".into()), false);
        assert_eq!(m.phase, Phase::Idle);
        assert_eq!(m.last_error, None);
    }

    #[test]
    fn background_error_keeps_manual_message() {
        let mut m = UpdateModel::default();
        m.checked(Err("manual".into()), true);
        m.checked(Err("background".into()), false);
        assert_eq!(m.last_error.as_deref(), Some("manual"));
    }

    #[test]
    fn manual_error_shows() {
        let mut m = UpdateModel::default();
        m.checked(Err("offline".into()), true);
        assert!(matches!(m.phase, Phase::Error { .. }));
        // An offer on screen keeps its phase.
        let mut m = UpdateModel {
            phase: Phase::Available(man("0.3.0")),
            ..Default::default()
        };
        m.checked(Err("offline".into()), true);
        assert!(matches!(m.phase, Phase::Available(_)));
        assert_eq!(m.last_error.as_deref(), Some("offline"));
    }

    #[test]
    fn check_does_not_interrupt_download() {
        let mut m = UpdateModel {
            phase: Phase::Downloading {
                m: man("0.3.0"),
                received: 1,
                total: 2,
            },
            ..Default::default()
        };
        m.checked(Ok(None), true);
        m.checked(Ok(Some(man("0.4.0"))), false);
        assert!(matches!(m.phase, Phase::Downloading { .. }));
        assert!(m.last_checked.is_some());
    }

    #[test]
    fn new_offer_unhides_card() {
        let mut m = UpdateModel {
            hidden: true,
            ..Default::default()
        };
        m.checked(Ok(Some(man("0.3.0"))), false);
        assert!(!m.hidden);
        assert!(m.card_visible());
        m.checked(Ok(None), false);
        assert_eq!(m.phase, Phase::UpToDate);
        assert!(!m.card_visible());
    }

    fn err_card() -> Phase {
        Phase::Error {
            message: "boom".into(),
            m: Some(man("0.3.0")),
        }
    }

    #[test]
    fn error_card_survives_manual_error() {
        let mut m = UpdateModel {
            phase: err_card(),
            ..Default::default()
        };
        m.checked(Err("offline".into()), true);
        assert_eq!(m.phase, err_card());
    }

    #[test]
    fn error_card_survives_ok_none() {
        let mut m = UpdateModel {
            phase: err_card(),
            ..Default::default()
        };
        m.checked(Ok(None), false);
        assert_eq!(m.phase, err_card());
    }

    #[test]
    fn error_card_survives_ok_some() {
        let mut m = UpdateModel {
            phase: err_card(),
            ..Default::default()
        };
        m.checked(Ok(Some(man("0.4.0"))), false);
        assert_eq!(m.phase, err_card());
    }

    #[test]
    fn background_error_leaves_checking() {
        let mut m = UpdateModel {
            phase: Phase::Checking,
            ..Default::default()
        };
        m.checked(Err("offline".into()), false);
        assert_eq!(m.phase, Phase::Idle);
    }

    #[test]
    fn same_version_keeps_card_hidden() {
        let mut m = UpdateModel {
            phase: Phase::Available(man("0.3.0")),
            hidden: true,
            ..Default::default()
        };
        m.checked(Ok(Some(man("0.3.0"))), false);
        assert!(m.hidden);
        m.checked(Ok(Some(man("0.4.0"))), false);
        assert!(!m.hidden);
    }

    #[test]
    fn dismissed_error_lets_next_offer_show() {
        let mut m = UpdateModel {
            phase: err_card(),
            ..Default::default()
        };
        m.dismiss();
        assert_eq!(m.phase, Phase::Idle);
        assert!(!m.hidden);
        m.checked(Ok(Some(man("0.3.0"))), false);
        assert_eq!(m.phase, Phase::Available(man("0.3.0")));
        assert!(m.card_visible());
        // Dismissing an offer only hides it behind the chip.
        m.dismiss();
        assert!(m.hidden);
        assert_eq!(m.phase, Phase::Available(man("0.3.0")));
    }

    #[test]
    fn chip_when_hidden_downloading() {
        let mut m = UpdateModel {
            phase: Phase::Downloading {
                m: man("0.3.0"),
                received: 42,
                total: 100,
            },
            ..Default::default()
        };
        assert_eq!(m.chip_label(), None);
        m.hidden = true;
        assert_eq!(m.percent(), Some(42));
        assert_eq!(m.chip_label().as_deref(), Some("Downloading 42%"));
        m.phase = Phase::Available(man("0.3.0"));
        assert_eq!(m.chip_label().as_deref(), Some("Update 0.3.0"));
    }
}
