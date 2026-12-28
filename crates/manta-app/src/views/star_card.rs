//! The "star us on GitHub" card in the bottom-right corner, where the update card sits.

use manta_app::i18n::tr;
use gpui_kit::assets::IconName;
use gpui_kit::*;
use manta_app::ui::chrome::{CornerExt as _, TypeStyleExt as _, ui_rem};
use manta_app::ui::components::{ghost_button, icon_button, primary_button};
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::{STATUS_BAR_HEIGHT, TypeRole};

use crate::panes::Shell;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum StarCard {
    #[default]
    Hidden,
    /// `gh` stars in-app; otherwise the button opens the browser.
    Ask {
        gh: bool,
    },
    Thanks,
}

/// The card; `None` when hidden.
pub fn render(card: StarCard, cx: &mut Context<Shell>) -> Option<Stateful<Div>> {
    let p = palette(cx);
    let (title, body, star_color) = match card {
        StarCard::Hidden => return None,
        StarCard::Ask { gh: true } => (
            tr("Enjoying Manta?"),
            tr("A star on GitHub helps more people find Manta. It takes one click."),
            p.warning,
        ),
        StarCard::Ask { gh: false } => (
            tr("Enjoying Manta?"),
            tr("A star on GitHub helps more people find Manta."),
            p.warning,
        ),
        StarCard::Thanks => (
            tr("Thanks for the star!"),
            tr("It means a lot. This card closes by itself."),
            p.success,
        ),
    };
    let ask = matches!(card, StarCard::Ask { .. });
    let mut header = div()
        .flex()
        .items_center()
        .gap(ui_rem(8.))
        .child(div().text_color(rgb(star_color)).child("★"))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        );
    if ask {
        header = header.child(
            icon_button("star-card-close", IconName::Close, tr("Dismiss"))
                .flex_none()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.star_card_later(cx))),
        );
    }
    let mut root = div()
        .id("star-card")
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
        .child(header)
        .child(div().text_color(rgb(p.muted)).child(body));
    if let StarCard::Ask { gh } = card {
        let label = if gh {
            tr("★ Star on GitHub")
        } else {
            tr("★ Star on GitHub ↗")
        };
        root =
            root.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(ui_rem(6.))
                    .child(primary_button("star-card-star", label, None).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.star_card_star(cx)),
                    ))
                    .child(ghost_button("star-card-later", tr("Later"), None).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.star_card_later(cx)),
                    ))
                    .child(
                        ghost_button("star-card-never", tr("Don't ask again"), None).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.star_card_never(cx)),
                        ),
                    ),
            );
    }
    Some(root)
}
