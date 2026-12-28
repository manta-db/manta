//! The tab row's "+" menu (Orca style): a search field, then New Query / Open Table… /
//! Approvals with their shortcut labels, a separator, and the agents. Choosing an agent opens
//! it as a tab; "Custom command" opens a submenu asking for the command line first.
//! ↑/↓ move a highlight over the enabled entries and Enter runs it.
//! Entries and filtering come from [`manta_app::plus_menu`].

use manta_app::i18n::tr;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _, popover_frame, tooltip_sized};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Selectable};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::state::SplitSide;
use manta_app::plus_menu::{PlusAction, PlusAgentItem, PlusEntry};
use manta_app::ui::brand::{IconRef, agent_icon};
use manta_app::ui::chrome::{TypeStyleExt as _, ui_rem};
use manta_app::ui::components::{kbd, logo_or, tab_row_button};
use manta_app::ui::shortcuts::{ConfirmSelection, PLUS_MENU, SelectNext, SelectPrev};
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::{MENU_ITEM_HEIGHT, TypeRole};
use manta_core::agent::AgentId;

use crate::panes::Shell;
use crate::views::pro_gate::pro_badge;
use manta_app::license::is_pro;

/// Open state, inputs and agent detection of the "+" menu; owned by the shell.
pub struct PlusMenuState {
    pub open: bool,
    /// Filters the entries by label.
    pub search: Entity<InputState>,
    /// "Custom command" text, split on whitespace (no quoting).
    pub custom: Entity<InputState>,
    /// Cached agent availability snapshot refreshed from `AgentBinaryCache`.
    pub detected: Vec<PlusAgentItem>,
    /// Keyboard highlight: a position in the filtered entries.
    pub highlight: usize,
    /// Controlled open state of the "Custom command" submenu popover so Enter can open it.
    pub custom_open: bool,
}

impl PlusMenuState {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            open: false,
            search: cx.new(|cx| InputState::new(window, cx).placeholder(tr("Search…"))),
            custom: cx.new(|cx| InputState::new(window, cx).placeholder("aider --model sonnet")),
            detected: Vec::new(),
            highlight: 0,
            custom_open: false,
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

/// Icon + label row; enabled rows get the hover fill and a pointer, and the keyboard
/// highlight (`highlighted`) the `selected` fill.
fn menu_row(
    id: impl Into<ElementId>,
    icon: IconRef,
    label: &str,
    enabled: bool,
    highlighted: bool,
    cx: &App,
) -> MenuRow {
    let p = palette(cx);
    let base = div()
        .id(id.into())
        .flex()
        .items_center()
        .gap(ui_rem(9.))
        .h(ui_rem(MENU_ITEM_HEIGHT))
        .px(ui_rem(8.))
        .corner_md()
        .type_role(TypeRole::Menu)
        .text_color(rgb(if enabled { p.text } else { p.muted }))
        .when(enabled, |d| {
            d.cursor_pointer().hover(|s| s.bg(rgb(p.hover)))
        })
        .when(highlighted, |d| d.bg(rgb(p.selected)))
        .child(logo_or(icon, 14., cx, |i| {
            i.size(ui_rem(14.)).flex_none().text_color(rgb(p.muted))
        }))
        .child(div().flex_1().min_w_0().truncate().child(label.to_string()));
    MenuRow {
        base,
        selected: false,
    }
}

/// An enabled icon + label row, for the other popover menus (the connection row menu).
pub(crate) fn menu_item(
    id: impl Into<ElementId>,
    icon: impl Into<IconRef>,
    label: &str,
    cx: &App,
) -> Stateful<Div> {
    menu_row(id, icon.into(), label, true, false, cx).base
}

fn entry_icon(action: &PlusAction) -> IconRef {
    let icon = match action {
        PlusAction::NewQuery => IconName::SquareCode,
        PlusAction::OpenTable => IconName::Table,
        PlusAction::NewTable => IconName::TableProperties,
        PlusAction::Approvals => IconName::Shield,
        PlusAction::OpenDbCli => IconName::Terminal,
        PlusAction::OpenErDiagram => IconName::Network,
        PlusAction::OpenCompareSync => IconName::ArrowLeftRight,
        PlusAction::OpenServerDashboard => IconName::Activity,
        PlusAction::LaunchAgent { id } => return agent_icon(id),
        PlusAction::ConfigureAiAgents => IconName::Settings,
        PlusAction::CustomCommand => return agent_icon(&AgentId::AdHocCustom),
    };
    icon.into()
}

fn separator(cx: &App) -> Div {
    div().my_1().h(px(1.)).bg(rgb(palette(cx).border))
}

/// The "+" button and its menu.
pub fn plus_menu(shell: &Shell, menu: &PlusMenuState, cx: &mut Context<Shell>) -> Popover {
    let open = menu.open;
    let id = SharedString::from("plus-menu");
    let weak = cx.entity().downgrade();
    let entries = shell.plus_entries(cx);
    let highlight = entries
        .get(menu.highlight)
        .filter(|e| e.enabled)
        .map(|_| menu.highlight)
        .or_else(|| entries.iter().position(|e| e.enabled));
    let placement_header = shell
        .state
        .active_worktree()
        .and_then(|wt| wt.pending_placement)
        .map(|(_, side)| {
            div()
                .px_2()
                .pb_1p5()
                .type_role(TypeRole::GroupLabel)
                .text_color(rgb(palette(cx).muted))
                .child(match side {
                    SplitSide::Right => tr("Open Right of Focused Pane"),
                    SplitSide::Down => tr("Open Below Focused Pane"),
                    _ => tr("Open Beside Focused Pane"),
                })
        });
    let rows: Vec<AnyElement> = if entries.is_empty() {
        vec![
            div()
                .px_2()
                .py_1p5()
                .type_role(TypeRole::Body)
                .text_color(rgb(palette(cx).muted))
                .child(tr("No matches"))
                .into_any_element(),
        ]
    } else {
        entries
            .into_iter()
            .enumerate()
            .flat_map(|(i, entry)| {
                let sep = entry
                    .separator_before
                    .then(|| separator(cx).into_any_element());
                sep.into_iter()
                    .chain([entry_row(menu, entry, highlight == Some(i), cx)])
            })
            .collect()
    };
    Popover::new(id.clone())
        .anchor(Anchor::TopLeft)
        .open(open)
        .track_focus(&menu.search.focus_handle(cx))
        .on_open_change(move |open, window, cx| {
            weak.update(cx, |shell, cx| {
                shell.set_plus_menu_open(*open, window, cx)
            })
            .ok();
        })
        .trigger(tab_row_button(id, IconName::Plus, tr("New tab…")).selected(open))
        .map(|pop| popover_frame(pop, cx))
        .child(
            div()
                .key_context(PLUS_MENU)
                .on_action(
                    cx.listener(|this, _: &SelectPrev, _, cx| this.step_plus_highlight(-1, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &SelectNext, _, cx| this.step_plus_highlight(1, cx)),
                )
                .on_action(cx.listener(|this, _: &ConfirmSelection, window, cx| {
                    this.confirm_plus_highlight(window, cx)
                }))
                .w(ui_rem(MENU_WIDTH))
                .flex()
                .flex_col()
                .children(placement_header)
                .child(
                    div().pb_1p5().child(
                        Input::new(&menu.search)
                            .manta_input(InputSize::Large)
                            .cleanable(true)
                            .prefix(Icon::new(IconName::Search).size(ui_rem(14.))),
                    ),
                )
                .children(rows),
        )
}

fn entry_row(
    menu: &PlusMenuState,
    entry: PlusEntry,
    highlighted: bool,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let id = SharedString::from(format!("plus-{}", entry.label));
    let row = menu_row(
        id,
        entry_icon(&entry.action),
        &entry.label,
        entry.enabled,
        highlighted,
        cx,
    );
    match entry.action {
        PlusAction::CustomCommand => custom_submenu(&entry.label, row, menu, cx).into_any_element(),
        action => {
            let hint = entry.disabled_hint.filter(|_| !entry.enabled);
            let pro_mark = matches!(action, PlusAction::OpenCompareSync) && !is_pro(cx);
            row.base
                .when(pro_mark, |d| d.child(pro_badge(cx)))
                // "not found" sits where an agent's chevron would; a shortcut keeps its place.
                .when(entry.shortcut.is_none(), |d| {
                    d.children(hint.map(|h| div().flex_none().type_role(TypeRole::Micro).child(h)))
                })
                .children(entry.shortcut.map(|s| kbd(s, cx)))
                .when_some(hint, |d, hint| {
                    d.tooltip(move |window, cx| tooltip_sized(Tooltip::new(hint)).build(window, cx))
                })
                .when(entry.enabled, |d| {
                    d.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.run_plus_action(action.clone(), window, cx);
                    }))
                })
                .into_any_element()
        }
    }
}

/// The custom command row with a chevron; it opens the command line input and an
/// "Open as tab" button to its right.
fn custom_submenu(
    label: &str,
    row: MenuRow,
    menu: &PlusMenuState,
    cx: &mut Context<Shell>,
) -> Popover {
    let p = palette(cx);
    let trigger = MenuRow {
        base: row.base.child(
            Icon::new(IconName::ChevronRight)
                .size(ui_rem(14.))
                .flex_none()
                .text_color(rgb(p.muted)),
        ),
        selected: row.selected,
    };
    let as_tab = menu_row(
        SharedString::from(format!("plus-sub-{label}-tab")),
        IconName::SquarePlus.into(),
        tr("Open as tab"),
        true,
        false,
        cx,
    )
    .base
    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
        this.run_plus_action(PlusAction::CustomCommand, window, cx);
    }));
    Popover::new(SharedString::from(format!("plus-sub-{label}")))
        .anchor(Anchor::LeftCenter)
        .offset(px(6.))
        .open(menu.custom_open)
        .on_open_change(cx.listener(|this, open: &bool, window, cx| {
            this.set_plus_custom_open(*open, window, cx);
        }))
        .trigger(trigger)
        .map(|pop| popover_frame(pop, cx))
        .track_focus(&menu.custom.focus_handle(cx))
        .child(
            div()
                .w(ui_rem(SUBMENU_WIDTH))
                .flex()
                .flex_col()
                .child(
                    div()
                        .pb_1p5()
                        .child(Input::new(&menu.custom).manta_input(InputSize::Regular)),
                )
                .child(as_tab),
        )
}
