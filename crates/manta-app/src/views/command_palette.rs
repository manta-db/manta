//! The command palette (Ctrl+K / Ctrl+Shift+P, the title-bar search, Ctrl+O for tables only):
//! a search field over connections, databases, the tables and views of loaded trees, open
//! tabs, live agents and app actions. ↑/↓ move the highlight, Enter or a click runs it, Esc or
//! a click outside closes. Items and ranking come from [`manta_app::ui::palette_search`]; the
//! shell gathers the items when the palette opens.

use manta_app::i18n::tr;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::tokens::LIST_ROW_HEIGHT;
use manta_app::ui::components::{InputSize, MantaInputExt as _};
use std::cell::Cell;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::ui::brand::{IconRef, agent_icon};
use manta_app::ui::chrome::{TypeStyleExt as _, ui_rem};
use manta_app::ui::components::{kbd, logo_or};
use manta_app::ui::palette_search::{AppAction, PaletteItem, PaletteKind, PaletteTarget, search};
use manta_app::ui::shortcuts::{
    COMMAND_PALETTE, CloseOverlay, ConfirmSelection, SelectNext, SelectPrev, swallow_app_shortcuts,
};
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::TypeRole;

use crate::panes::Shell;
use crate::views::routine_view::routine_icon;

const WIDTH: f32 = 620.;
const LIST_MAX_HEIGHT: f32 = 380.;

/// Open state, search field and gathered items of the palette; owned by the shell.
pub struct PaletteState {
    pub open: bool,
    pub search: Entity<InputState>,
    /// Only items of this kind take part (Ctrl+O: tables).
    pub filter: Option<PaletteKind>,
    /// Gathered when the palette opened.
    pub items: Vec<PaletteItem>,
    /// Highlighted row, as a position in [`Self::results`].
    pub highlight: usize,
    /// Where keyboard focus goes back to when the palette closes.
    pub restore_focus: Option<FocusHandle>,
    pub scroll: ScrollHandle,
    /// Scroll the highlighted row into view on the next render (set when it moves by key).
    pub reveal_highlight: Cell<bool>,
}

impl PaletteState {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            open: false,
            search: cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr("Search tables, queries, agents, actions…"))
            }),
            filter: None,
            items: Vec::new(),
            highlight: 0,
            restore_focus: None,
            scroll: ScrollHandle::new(),
            reveal_highlight: Cell::new(false),
        }
    }

    /// Indices into [`Self::items`] matching the current search, best first.
    pub fn results(&self, cx: &App) -> Vec<usize> {
        search(&self.items, &self.search.read(cx).value(), self.filter)
    }

    /// The highlighted item's target, if any row matches.
    pub fn highlighted(&self, cx: &App) -> Option<PaletteTarget> {
        let results = self.results(cx);
        let i = *results.get(self.highlight).or(results.first())?;
        Some(self.items[i].target.clone())
    }

    /// Moves the highlight by `delta` rows, wrapping around.
    pub fn step(&mut self, delta: isize, cx: &App) {
        let len = self.results(cx).len();
        if len > 0 {
            self.highlight = (self.highlight as isize + delta).rem_euclid(len as isize) as usize;
            self.reveal_highlight.set(true);
        }
    }
}

fn kind_heading(kind: PaletteKind) -> &'static str {
    match kind {
        PaletteKind::Connection => tr("Connections"),
        PaletteKind::Database => tr("Databases"),
        PaletteKind::Table => tr("Tables"),
        PaletteKind::View => tr("Views"),
        PaletteKind::Routine => tr("Routines"),
        PaletteKind::Tab => tr("Tabs"),
        PaletteKind::Agent => tr("Agents"),
        PaletteKind::Action => tr("Actions"),
    }
}

fn item_icon(item: &PaletteItem) -> IconRef {
    let icon = match (&item.kind, &item.target) {
        (_, PaletteTarget::Action(action)) => match action {
            AppAction::NewQuery => IconName::SquareCode,
            AppAction::NewTable => IconName::TableProperties,
            AppAction::NewConnection => IconName::Plus,
            AppAction::LaunchAgent(id) => return agent_icon(id),
            AppAction::OpenAiAgentSettings => IconName::Bot,
            AppAction::OpenApprovals => IconName::Shield,
            AppAction::Reconnect => IconName::PlugZap,
            AppAction::Refresh => IconName::RefreshCw,
            AppAction::ThemeLight => IconName::Sun,
            AppAction::ThemeDark => IconName::Moon,
            AppAction::ThemeSystem => IconName::Monitor,
            AppAction::SwitchTheme => IconName::Palette,
            AppAction::ImportTheme => IconName::Import,
            AppAction::ZoomIn => IconName::ZoomIn,
            AppAction::ZoomOut => IconName::ZoomOut,
            AppAction::ZoomReset => IconName::RotateCcw,
            AppAction::ToggleExplorer => IconName::PanelLeftClose,
            AppAction::ToggleRightDock => IconName::PanelRightClose,
            AppAction::OpenConnectionHub => IconName::Server,
            AppAction::ToggleCompactDensity => IconName::TableProperties,
            AppAction::Export => IconName::Download,
            AppAction::Import => IconName::Upload,
            AppAction::OpenMcpServer => IconName::Plug,
            AppAction::ImportConnections => IconName::Import,
            AppAction::DetectProjectConnections => IconName::FolderSearch,
            AppAction::BackupDatabase => IconName::HardDriveDownload,
            AppAction::RestoreDatabase => IconName::HardDriveUpload,
            AppAction::OpenErDiagram => IconName::Network,
            AppAction::OpenCompareSync => IconName::GitCompare,
            AppAction::OpenServerDashboard => IconName::Server,
            AppAction::OpenDbCli => IconName::Terminal,
            AppAction::OpenDataFile => IconName::File,
            AppAction::OpenMantaBundle => IconName::Folder,
            AppAction::OpenProfiles => IconName::KeyRound,
            AppAction::OpenCloudDiscovery => IconName::Globe,
            AppAction::LinkSqlFolder => IconName::Folder,
            AppAction::OpenSettings => IconName::Settings,
            AppAction::OpenShortcuts => IconName::Keyboard,
            AppAction::ShowSettledTabs => IconName::Archive,
        },
        (PaletteKind::Connection, _) => IconName::Server,
        (PaletteKind::Database, _) => IconName::Database,
        (PaletteKind::Table, _) => IconName::Table,
        (PaletteKind::View, _) => IconName::Eye,
        (_, PaletteTarget::OpenRoutine(_, routine)) => routine_icon(routine.kind),
        (PaletteKind::Routine, _) => IconName::SquareCode,
        (PaletteKind::Tab, _) => IconName::AppWindow,
        (PaletteKind::Agent, _) => IconName::Bot,
        (PaletteKind::Action, _) => IconName::Command,
    };
    icon.into()
}

/// The palette over the whole window: a click outside the panel closes it.
pub fn render(state: &PaletteState, cx: &mut Context<Shell>) -> Stateful<Div> {
    let p = palette(cx);
    let query_empty = state.search.read(cx).value().trim().is_empty();
    let results = state.results(cx);
    let highlight = state.highlight.min(results.len().saturating_sub(1));

    let mut rows: Vec<AnyElement> = Vec::new();
    let mut previous_kind = None;
    for (pos, &i) in results.iter().enumerate() {
        let item = &state.items[i];
        // Headings only while browsing; ranked matches mix kinds, so each row's icon names it.
        if query_empty && previous_kind != Some(item.kind) {
            rows.push(
                div()
                    .h(ui_rem(26.))
                    .px(ui_rem(14.))
                    .pb(ui_rem(4.))
                    .flex()
                    .items_center()
                    .type_role(TypeRole::Micro)
                    .font_weight(FontWeight(600.))
                    .text_color(rgb(p.muted))
                    .child(kind_heading(item.kind))
                    .into_any_element(),
            );
            previous_kind = Some(item.kind);
        }
        if pos == highlight && state.reveal_highlight.take() {
            state.scroll.scroll_to_item(rows.len());
        }
        rows.push(row(pos, item, pos == highlight, cx).into_any_element());
    }
    if results.is_empty() {
        rows.push(
            div()
                .px_2()
                .py_3()
                .type_role(TypeRole::Body)
                .text_color(rgb(p.muted))
                .child(tr("No matches"))
                .into_any_element(),
        );
    }

    let search_focus = state.search.focus_handle(cx);
    let panel = swallow_app_shortcuts(
        div()
            .id("command-palette")
            .key_context(COMMAND_PALETTE),
    )
        .on_action(cx.listener(|this, _: &SelectPrev, _, cx| this.step_palette(-1, cx)))
        .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step_palette(1, cx)))
        .on_action(
            cx.listener(|this, _: &ConfirmSelection, window, cx| this.confirm_palette(window, cx)),
        )
        .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| this.close_palette(window, cx)))
        // A press inside the panel keeps typing in the search field and never reaches the
        // backdrop (which closes the palette).
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            search_focus.focus(window, cx);
            window.prevent_default();
            cx.stop_propagation();
        })
        .w(ui_rem(WIDTH))
        .max_w(relative(0.9))
        .flex()
        .flex_col()
        .p(ui_rem(18.))
        .gap(ui_rem(10.))
        .corner_popover()
        .border_1()
        .border_color(rgb(p.popover_border))
        .bg(rgb(p.popover))
        .shadow_lg()
        .text_color(rgb(p.text))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&state.search).manta_input(InputSize::Large)
                            .cleanable(true)
                            .prefix(Icon::new(IconName::Search).size(ui_rem(16.))),
                    ),
                )
                .when(state.filter == Some(PaletteKind::Table), |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py_0p5()
                            .corner_md()
                            .bg(rgb(p.selected))
                            .type_role(TypeRole::Micro)
                            .child(Icon::new(IconName::Table).size_3())
                            .child(tr("Tables")),
                    )
                }),
        )
        .child(
            div()
                .id("command-palette-list")
                .track_scroll(&state.scroll)
                .overflow_y_scroll()
                .max_h(ui_rem(LIST_MAX_HEIGHT))
                .flex()
                .flex_col()
                .children(rows),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .px(ui_rem(10.))
                .pt(ui_rem(10.))
                .border_t_1()
                .border_color(rgb(p.border))
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child(hint("↑↓", tr("move"), cx))
                .child(hint("Enter", tr("open"), cx))
                .child(hint("Esc", tr("close"), cx)),
        );

    div()
        .id("command-palette-backdrop")
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .flex()
        .flex_col()
        .items_center()
        .pt(px(48.))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _: &MouseDownEvent, window, cx| this.close_palette(window, cx)),
        )
        .child(panel)
}

fn hint(keys: &str, what: &'static str, cx: &App) -> Div {
    div()
        .flex()
        .items_center()
        .gap_1()
        .child(kbd(keys, cx))
        .child(what)
}

/// Kind icon, title, muted subtitle on the right, and the shortcut of an action.
fn row(
    pos: usize,
    item: &PaletteItem,
    highlighted: bool,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let p = palette(cx);
    let shortcut = match &item.target {
        PaletteTarget::Action(action) => action.shortcut(),
        _ => None,
    };
    let target = item.target.clone();
    div()
        .id(("palette-row", pos))
        .flex()
        .items_center()
        .gap(ui_rem(10.))
        .h(ui_rem(LIST_ROW_HEIGHT))
        .mx(ui_rem(6.))
        .px(ui_rem(10.))
        .corner_md()
        .type_role(TypeRole::Menu)
        .cursor_pointer()
        .when(highlighted, |d| d.bg(rgb(p.selected)))
        .when(!highlighted, |d| d.hover(|s| s.bg(rgb(p.hover))))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.run_palette_target(target.clone(), window, cx);
        }))
        .child(logo_or(item_icon(item), 13., cx, |i| {
            i.size_4().flex_none().text_color(rgb(p.muted))
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(item.title.clone()),
        )
        .children(item.subtitle.clone().map(|s| {
            div()
                .flex_none()
                .max_w(px(220.))
                .truncate()
                .text_role(TypeRole::GroupLabel)
                .text_color(rgb(p.muted))
                .child(s)
        }))
        .children(shortcut.map(|s| kbd(s, cx).flex_none()))
}
