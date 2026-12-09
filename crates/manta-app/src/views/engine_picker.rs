//! Step 1 of the New connection dialog: a search field and a grid of engine tiles. The
//! state ([`manta_app::connection_dialog::Picker`]) lives on [`ConnectionFormView`].

use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::Input;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::form::{EngineProfile, engine_label};
use manta_app::ui::chrome::TypeStyleExt as _;
use manta_app::ui::components::{composite, engine_badge, ghost_button, primary_button};
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::TypeRole;

use crate::views::connection_form::ConnectionFormView;

/// Tiles per row.
const COLUMNS: usize = 4;

/// The picker body: search field, then the tiles (grouped when several categories show).
pub fn render_body(view: &ConnectionFormView, cx: &mut Context<ConnectionFormView>) -> Div {
    let p = palette(cx);
    let visible = view.picker.visible();
    let current = view.picker.current();
    let mut body = div().flex().flex_col().gap_3().child(
        Input::new(&view.search).manta_input(InputSize::Regular)
            .cleanable(true)
            .prefix(Icon::new(IconName::Search).size_4()),
    );
    if visible.is_empty() {
        return body.child(
            div()
                .py_3()
                .type_role(TypeRole::Body)
                .text_color(rgb(p.muted))
                .child(format!(
                    "No engine matches “{}”",
                    view.picker.query().trim()
                )),
        );
    }
    let headings = view.picker.show_headings();
    let mut groups: Vec<Vec<&'static EngineProfile>> = Vec::new();
    for profile in visible {
        match groups.last_mut() {
            Some(group) if group[0].category == profile.category => group.push(profile),
            _ => groups.push(vec![profile]),
        }
    }
    for group in groups {
        if headings {
            body = body.child(
                div()
                    .type_role(TypeRole::GroupLabel)
                    .text_color(rgb(p.muted))
                    .child(group[0].category.label().to_uppercase()),
            );
        }
        body = body.child(
            div()
                .grid()
                .grid_cols(COLUMNS as u16)
                .gap_2()
                .children(group.into_iter().map(|profile| tile(profile, current, cx))),
        );
    }
    body
}

fn tile(
    profile: &'static EngineProfile,
    current: Option<manta_core::connection::EngineKind>,
    cx: &mut Context<ConnectionFormView>,
) -> Stateful<Div> {
    let p = palette(cx);
    let engine = profile.engine;
    let selected = current == Some(engine);
    div()
        .id(SharedString::from(format!("engine-tile-{engine:?}")))
        .flex()
        .flex_col()
        .items_center()
        .gap_2()
        .py_3()
        .px_2()
        .corner_md()
        .border_1()
        .cursor_pointer()
        .when(selected, |d| {
            d.border_color(rgb(p.accent))
                .bg(rgb(composite(p.accent, 0.12, p.popover)))
        })
        .when(!selected, |d| {
            d.border_color(rgb(p.border)).hover(|s| s.bg(rgb(p.hover)))
        })
        .child(engine_badge(engine, px(28.), cx))
        .child(div().type_role(TypeRole::Body).child(engine_label(engine)))
        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
            this.picker.select(engine);
            if event.click_count() >= 2 {
                this.go_to_form(window, cx);
            }
            cx.notify();
        }))
}

/// The picker footer buttons: Cancel and Next.
pub fn render_footer(view: &ConnectionFormView, cx: &mut Context<ConnectionFormView>) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            ghost_button("cancel-connection", "Cancel", None)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
        )
        .child(
            primary_button("picker-next", "Next ›", None)
                .disabled(view.picker.current().is_none())
                .on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.go_to_form(window, cx)),
                ),
        )
}
