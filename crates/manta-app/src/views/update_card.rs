//! The update card in the bottom-right corner, above the status bar.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::ui::chrome::{CornerExt as _, TypeStyleExt as _, ui_rem};
use manta_app::ui::components::{icon_button, primary_button};
use manta_app::ui::theme_runtime::{mono_font, palette};
use manta_app::ui::tokens::{STATUS_BAR_HEIGHT, TypeRole};
use manta_app::update::model::{Phase, UpdateModel};

use crate::panes::Shell;

/// Text of the update card for the model's phase.
#[derive(Debug, PartialEq)]
pub struct CardCopy {
    pub title: &'static str,
    pub lines: Vec<String>,
    pub primary: Option<&'static str>,
}

/// The card's text, or `None` when the card is not shown.
pub fn card_copy(model: &UpdateModel) -> Option<CardCopy> {
    if !model.card_visible() {
        return None;
    }
    let (title, lines, primary) = match &model.phase {
        Phase::Available(m) => (
            "Update Available",
            vec![format!("Manta v{} is ready.", m.version)],
            Some("Update"),
        ),
        Phase::Downloading { .. } => (
            "Downloading Update",
            vec![format!("Downloading… {}%", model.percent().unwrap_or(0))],
            None,
        ),
        Phase::Ready { m, .. } => (
            "Ready to Install",
            vec![
                format!("Manta v{} is downloaded. Restart when you're ready.", m.version),
                "Your tabs and drafts come back after the restart.".into(),
            ],
            Some("Restart to Update"),
        ),
        Phase::Manual {
            m, command, copied, ..
        } => match (command, copied) {
            // Only the macOS disk image comes without a command.
            (None, _) => (
                "Manual Install Required",
                vec![
                    "Manta can't replace itself in this folder. Open the downloaded disk image and drag Manta to Applications."
                        .into(),
                ],
                Some("Open Disk Image"),
            ),
            (Some(_), false) => (
                "Manual Install Required",
                vec![
                    "Manta downloaded the system package. Quit Manta, then run this in a terminal."
                        .into(),
                ],
                Some("Copy Install Command"),
            ),
            (Some(_), true) => (
                "Manual Install Required",
                vec![format!(
                    "Command copied. Quit Manta, run it in a terminal to install v{}, then reopen Manta.",
                    m.version
                )],
                Some("Copy Install Command"),
            ),
        },
        Phase::Blocked { .. } => (
            "Update Error",
            vec!["Close programs using Manta, then try again.".into()],
            Some("Try Again"),
        ),
        Phase::Error { message, .. } => ("Update Error", vec![message.clone()], Some("Try Again")),
        Phase::Idle | Phase::Checking | Phase::UpToDate => return None,
    };
    Some(CardCopy {
        title,
        lines,
        primary,
    })
}

/// The card, window-wide in the bottom-right corner; `None` when hidden.
pub fn render(model: &UpdateModel, cx: &mut Context<Shell>) -> Option<Stateful<Div>> {
    let copy = card_copy(model)?;
    let p = palette(cx);
    let downloading = matches!(model.phase, Phase::Downloading { .. });
    let command = match &model.phase {
        Phase::Manual {
            command: Some(c), ..
        } => Some(c.clone()),
        _ => None,
    };
    let close = if downloading {
        icon_button(
            "update-card-close",
            IconName::WindowMinimize,
            "Minimize to status bar",
        )
    } else {
        icon_button("update-card-close", IconName::Close, "Dismiss")
    }
    .flex_none()
    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.hide_update_card(cx)));
    let primary = copy.primary.map(|label| {
        primary_button("update-card-primary", label, None)
            .w_full()
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.update_card_primary(window, cx)
            }))
    });
    let mut lines = copy.lines.into_iter();
    let body = lines.next();
    Some(
        div()
            .id("update-card")
            .occlude()
            .absolute()
            .right(ui_rem(14.))
            .bottom(ui_rem(STATUS_BAR_HEIGHT + 12.))
            .w(ui_rem(340.))
            .max_w(relative(0.9))
            .flex()
            .flex_col()
            .gap(ui_rem(10.))
            .px(ui_rem(18.))
            .py(ui_rem(12.))
            .corner_popover()
            .border_1()
            .border_color(rgb(p.popover_border))
            .bg(rgb(p.popover))
            .shadow_lg()
            .type_role(TypeRole::Body)
            .text_color(rgb(p.text))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(ui_rem(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(copy.title),
                    )
                    .child(close),
            )
            .when_some(model.percent(), |d, pct| {
                d.child(
                    div()
                        .h(ui_rem(4.))
                        .w_full()
                        .rounded_full()
                        .overflow_hidden()
                        .bg(rgb(p.border))
                        .child(
                            div()
                                .h_full()
                                .w(relative(pct as f32 / 100.))
                                .bg(rgb(p.accent)),
                        ),
                )
            })
            .children(body.map(|b| div().text_color(rgb(p.muted)).child(b)))
            .children(lines.map(|l| {
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(l)
            }))
            .when_some(command, |d, c| {
                d.child(
                    div()
                        .px(ui_rem(10.))
                        .py(ui_rem(8.))
                        .corner_md()
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.bg))
                        .font_family(mono_font(cx))
                        .type_role(TypeRole::Secondary)
                        .child(c),
                )
            })
            .children(primary),
    )
}

#[cfg(test)]
mod tests {
    use super::{CardCopy, card_copy};
    use manta_app::update::apply::Prepared;
    use manta_app::update::manifest::Manifest;
    use manta_app::update::model::Phase;
    use manta_app::update::model::UpdateModel;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn man(v: &str) -> Manifest {
        Manifest {
            version: v.into(),
            prerelease: false,
            released: String::new(),
            key: "k1".into(),
            assets: BTreeMap::new(),
        }
    }

    fn copy(phase: Phase) -> CardCopy {
        card_copy(&UpdateModel {
            phase,
            ..Default::default()
        })
        .unwrap()
    }

    fn swap() -> Prepared {
        Prepared::Swap {
            root: PathBuf::from("a"),
            relaunch: PathBuf::from("a/manta-app"),
            bundle: false,
        }
    }

    #[test]
    fn card_copy_matches_spec() {
        assert_eq!(
            copy(Phase::Available(man("0.2.0"))),
            CardCopy {
                title: "Update Available",
                lines: vec!["Manta v0.2.0 is ready.".into()],
                primary: Some("Update"),
            }
        );
        assert_eq!(
            copy(Phase::Downloading {
                m: man("0.2.0"),
                received: 42,
                total: 100,
            }),
            CardCopy {
                title: "Downloading Update",
                lines: vec!["Downloading… 42%".into()],
                primary: None,
            }
        );
        assert_eq!(
            copy(Phase::Ready {
                m: man("0.2.0"),
                prepared: swap(),
            }),
            CardCopy {
                title: "Ready to Install",
                lines: vec![
                    "Manta v0.2.0 is downloaded. Restart when you're ready.".into(),
                    "Your tabs and drafts come back after the restart.".into(),
                ],
                primary: Some("Restart to Update"),
            }
        );
        let manual = |copied| Phase::Manual {
            m: man("0.2.0"),
            file: PathBuf::from("/home/u/Downloads/manta.deb"),
            command: Some("sudo apt install /home/u/Downloads/manta.deb".into()),
            copied,
        };
        assert_eq!(
            copy(manual(false)),
            CardCopy {
                title: "Manual Install Required",
                lines: vec![
                    "Manta downloaded the system package. Quit Manta, then run this in a terminal."
                        .into()
                ],
                primary: Some("Copy Install Command"),
            }
        );
        assert_eq!(
            copy(manual(true)),
            CardCopy {
                title: "Manual Install Required",
                lines: vec![
                    "Command copied. Quit Manta, run it in a terminal to install v0.2.0, then reopen Manta."
                        .into()
                ],
                primary: Some("Copy Install Command"),
            }
        );
        assert_eq!(
            copy(Phase::Manual {
                m: man("0.2.0"),
                file: PathBuf::from("/Users/u/Library/Caches/manta/updates/Manta.dmg"),
                command: None,
                copied: false,
            }),
            CardCopy {
                title: "Manual Install Required",
                lines: vec![
                    "Manta can't replace itself in this folder. Open the downloaded disk image and drag Manta to Applications."
                        .into()
                ],
                primary: Some("Open Disk Image"),
            }
        );
        assert_eq!(
            copy(Phase::Error {
                message: "bad signature".into(),
                m: Some(man("0.2.0")),
            }),
            CardCopy {
                title: "Update Error",
                lines: vec!["bad signature".into()],
                primary: Some("Try Again"),
            }
        );
        assert_eq!(
            copy(Phase::Blocked {
                m: man("0.2.0"),
                prepared: swap(),
            }),
            CardCopy {
                title: "Update Error",
                lines: vec!["Close programs using Manta, then try again.".into()],
                primary: Some("Try Again"),
            }
        );
    }

    #[test]
    fn no_card_when_hidden_or_idle() {
        let mut m = UpdateModel {
            phase: Phase::Available(man("0.2.0")),
            hidden: true,
            ..Default::default()
        };
        assert_eq!(card_copy(&m), None);
        m.hidden = false;
        m.phase = Phase::UpToDate;
        assert_eq!(card_copy(&m), None);
    }

    #[test]
    fn chip_hidden_when_card_visible() {
        let mut m = UpdateModel {
            phase: Phase::Available(man("0.2.0")),
            ..Default::default()
        };
        assert!(card_copy(&m).is_some());
        assert_eq!(m.chip_label(), None);
        m.hidden = true;
        assert!(card_copy(&m).is_none());
        assert_eq!(m.chip_label().as_deref(), Some("Update 0.2.0"));
    }
}
