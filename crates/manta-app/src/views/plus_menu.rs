//! The tab strip's "+" menu (Orca style): a search field, then New Query / Open Table… /
//! Approvals with their shortcut labels, a separator, and the agents. Each agent opens a
//! submenu ("Open as tab" / "Split right"); "Custom command" adds the command line.
//! Entries and filtering come from [`manta_app::plus_menu`].

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Selectable, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::plus_menu::{PlusAction, PlusEntry, filter_plus_entries, plus_menu_entries};
use manta_app::ui::brand::agent_icon;
use manta_app::ui::components::{icon_button, kbd};
use manta_app::ui::theme_runtime::palette;
use manta_core::agent::AgentKind;

use crate::panes::Shell;

/// Open state, inputs and agent detection of the "+" menu; owned by the shell.
pub struct PlusMenuState {
    pub open: bool,
    /// Filters the entries by label.
    pub search: Entity<InputState>,
    /// "Custom command" text, split on whitespace (no quoting).
    pub custom: Entity<InputState>,
    /// Built-in agents and whether their binary is on `PATH`, refreshed on every open.
    pub detected: Vec<(AgentKind, bool)>,
}

impl PlusMenuState {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            open: false,
            search: cx.new(|cx| InputState::new(window, cx).placeholder("Search…")),
            custom: cx.new(|cx| InputState::new(window, cx).placeholder("aider --model sonnet")),
            detected: Vec::new(),
        }
    }
}

const MENU_WIDTH: f32 = 300.;
const SUBMENU_WIDTH: f32 = 220.;

/// A menu row that can trigger a submenu popover (which needs a `Selectable` trigger).
#[derive(IntoElement)]
struct MenuRow {
    base: Stateful<Div>,
    selected: bool,
}

impl Selectable for MenuRow {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl RenderOnce for MenuRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        self.base.when(self.selected, |d| d.bg(rgb(p.hover)))
    }
}

/// Icon + label row; enabled rows get the hover fill and a pointer.
fn menu_row(
    id: impl Into<ElementId>,
    icon: IconName,
    label: &str,
    enabled: bool,
    cx: &App,
) -> MenuRow {
    let p = palette(cx);
    let base = div()
        .id(id.into())
        .flex()
        .items_center()
        .gap_2()
        .h(px(28.))
        .px_2()
        .rounded(px(6.))
        .text_sm()
        .text_color(rgb(if enabled { p.text } else { p.muted }))
        .when(enabled, |d| {
            d.cursor_pointer().hover(|s| s.bg(rgb(p.hover)))
        })
        .child(
            Icon::new(icon)
                .size_4()
                .flex_none()
                .text_color(rgb(p.muted)),
        )
        .child(div().flex_1().min_w_0().truncate().child(label.to_string()));
    MenuRow {
        base,
        selected: false,
    }
}

fn entry_icon(action: PlusAction) -> IconName {
    match action {
        PlusAction::NewQuery => IconName::SquareCode,
        PlusAction::OpenTable => IconName::Table,
        PlusAction::Approvals => IconName::Shield,
        PlusAction::LaunchAgent { kind, .. } => agent_icon(kind),
        PlusAction::CustomCommand => agent_icon(AgentKind::Custom),
    }
}

fn separator(cx: &App) -> Div {
    div().my_1().h(px(1.)).bg(rgb(palette(cx).border))
}

/// The "+" button and its menu.
pub fn plus_menu(menu: &PlusMenuState, cx: &mut Context<Shell>) -> Popover {
    let weak = cx.entity().downgrade();
    let query = menu.search.read(cx).value().to_string();
    let entries = filter_plus_entries(plus_menu_entries(&menu.detected), &query);
    let rows: Vec<AnyElement> = if entries.is_empty() {
        vec![
            div()
                .px_2()
                .py_1p5()
                .text_sm()
                .text_color(rgb(palette(cx).muted))
                .child("No matches")
                .into_any_element(),
        ]
    } else {
        entries
            .into_iter()
            .flat_map(|entry| {
                let sep = entry
                    .separator_before
                    .then(|| separator(cx).into_any_element());
                sep.into_iter().chain([entry_row(menu, entry, cx)])
            })
            .collect()
    };
    Popover::new("plus-menu")
        .anchor(Anchor::TopLeft)
        .open(menu.open)
        .track_focus(&menu.search.focus_handle(cx))
        .on_open_change(move |open, window, cx| {
            weak.update(cx, |shell, cx| shell.set_plus_menu_open(*open, window, cx))
                .ok();
        })
        .trigger(icon_button("plus-menu", IconName::Plus, "New tab…").selected(menu.open))
        .p_1p5()
        .child(
            div()
                .w(px(MENU_WIDTH))
                .flex()
                .flex_col()
                .child(
                    div().pb_1p5().child(
                        Input::new(&menu.search)
                            .small()
                            .cleanable(true)
                            .prefix(Icon::new(IconName::Search).size_3p5()),
                    ),
                )
                .children(rows),
        )
}

fn entry_row(menu: &PlusMenuState, entry: PlusEntry, cx: &mut Context<Shell>) -> AnyElement {
    let id = SharedString::from(format!("plus-{}", entry.label));
    let row = menu_row(id, entry_icon(entry.action), entry.label, entry.enabled, cx);
    match entry.action {
        PlusAction::LaunchAgent { kind, .. } if entry.enabled => {
            agent_submenu(entry.label, kind, row, None, cx).into_any_element()
        }
        PlusAction::CustomCommand => {
            agent_submenu(entry.label, AgentKind::Custom, row, Some(menu), cx).into_any_element()
        }
        action => {
            let hint = entry.disabled_hint.filter(|_| !entry.enabled);
            row.base
                // "not found" sits where an agent's chevron would; a shortcut keeps its place.
                .when(entry.shortcut.is_none(), |d| {
                    d.children(hint.map(|h| div().flex_none().text_xs().child(h)))
                })
                .children(entry.shortcut.map(|s| kbd(s, cx)))
                .when_some(hint, |d, hint| {
                    d.tooltip(move |window, cx| Tooltip::new(hint).build(window, cx))
                })
                .when(entry.enabled, |d| {
                    d.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.run_plus_action(action, window, cx);
                    }))
                })
                .into_any_element()
        }
    }
}

/// An agent row with a chevron; clicking it opens "Open as tab" / "Split right" to its
/// right. The custom command (`custom = Some`) also asks for the command line there.
fn agent_submenu(
    label: &'static str,
    kind: AgentKind,
    row: MenuRow,
    custom: Option<&PlusMenuState>,
    cx: &mut Context<Shell>,
) -> Popover {
    let p = palette(cx);
    let trigger = MenuRow {
        base: row.base.child(
            Icon::new(IconName::ChevronRight)
                .size_3p5()
                .flex_none()
                .text_color(rgb(p.muted)),
        ),
        selected: row.selected,
    };
    let choice = |split: bool| {
        let (id, icon, text) = if split {
            ("split", IconName::Columns2, "Split right")
        } else {
            ("tab", IconName::SquarePlus, "Open as tab")
        };
        let id = SharedString::from(format!("plus-sub-{label}-{id}"));
        menu_row(id, icon, text, true, cx)
            .base
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.run_plus_action(PlusAction::LaunchAgent { kind, split }, window, cx);
            }))
    };
    let (as_tab, split) = (choice(false), choice(true));
    let popover = Popover::new(SharedString::from(format!("plus-sub-{label}")))
        .anchor(Anchor::LeftCenter)
        .offset(px(6.))
        .trigger(trigger)
        .p_1p5();
    let popover = match custom {
        Some(menu) => popover.track_focus(&menu.custom.focus_handle(cx)),
        None => popover,
    };
    popover.child(
        div()
            .w(px(SUBMENU_WIDTH))
            .flex()
            .flex_col()
            .when_some(custom, |d, menu| {
                d.child(div().pb_1p5().child(Input::new(&menu.custom).small()))
            })
            .child(as_tab)
            .child(split),
    )
}
