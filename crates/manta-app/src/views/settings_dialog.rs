//! Settings modal dialog: Appearance & Grid preferences, Query History & Storage controls,
//! and inline 2-click Reset All Table Column Layouts.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::ui::chrome::{ModalKind, modal_shell, modal_spec, segmented_switch};
use manta_app::ui::components::{danger_button, ghost_button, section_label};
use manta_app::ui::prefs::{HistoryRetentionDays, PageSize, QueryRowLimit, ThemePref, UiPrefs};
use manta_app::ui::theme_runtime::{mono_font, palette};
use manta_app::ui::tokens::{GridDensity, Palette};

const LEFT_NAV_WIDTH: f32 = 190.;
const BODY_HEIGHT: f32 = 460.;

#[derive(Debug, Clone)]
pub struct SettingsPaths {
    pub ui_prefs: Option<PathBuf>,
    pub table_prefs: Option<PathBuf>,
    pub history_db: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    AppearanceAndGrid,
    HistoryAndStorage,
}

pub enum SettingsEvent {
    SetTheme(ThemePref),
    SetGridDensity(GridDensity),
    SetDefaultPageSize(PageSize),
    SetQueryRowLimit(QueryRowLimit),
    SetExplorerPinConnections(bool),
    SetHistoryPaused(bool),
    SetHistoryRetentionDays(HistoryRetentionDays),
    ResetAllColumnLayouts,
    Closed,
}

impl EventEmitter<SettingsEvent> for SettingsDialog {}

pub struct SettingsDialog {
    tab: SettingsTab,
    theme: ThemePref,
    grid_density: GridDensity,
    default_page_size: PageSize,
    query_row_limit: QueryRowLimit,
    explorer_pin_connections: bool,
    history_paused: bool,
    history_retention_days: HistoryRetentionDays,
    paths: SettingsPaths,
    confirm_reset_layouts: bool,
    layouts_reset_done: bool,
    nav_focus: [FocusHandle; 2],
    focus: FocusHandle,
}

impl SettingsDialog {
    pub fn new(prefs: &UiPrefs, paths: SettingsPaths, cx: &mut Context<Self>) -> Self {
        Self {
            tab: SettingsTab::AppearanceAndGrid,
            theme: prefs.theme,
            grid_density: prefs.grid_density,
            default_page_size: prefs.default_page_size,
            query_row_limit: prefs.query_row_limit,
            explorer_pin_connections: prefs.explorer_pin_connections,
            history_paused: prefs.history_paused,
            history_retention_days: prefs.history_retention_days,
            paths,
            confirm_reset_layouts: false,
            layouts_reset_done: false,
            nav_focus: [cx.focus_handle(), cx.focus_handle()],
            focus: cx.focus_handle(),
        }
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(SettingsEvent::Closed);
    }

    fn select_tab(&mut self, tab: SettingsTab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.confirm_reset_layouts = false;
            cx.notify();
        }
    }

    fn nav_item(
        &self,
        id: &'static str,
        tab: SettingsTab,
        icon: IconName,
        label: &'static str,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active = self.tab == tab;
        let nav_idx = match tab {
            SettingsTab::AppearanceAndGrid => 0,
            SettingsTab::HistoryAndStorage => 1,
        };
        div()
            .id(id)
            .track_focus(&self.nav_focus[nav_idx])
            .h(px(32.))
            .px_2p5()
            .rounded(px(6.))
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .cursor_pointer()
            .when(active, |d| {
                d.bg(rgb(p.selected))
                    .text_color(rgb(p.text))
                    .font_weight(FontWeight::MEDIUM)
            })
            .when(!active, |d| {
                d.text_color(rgb(p.muted))
                    .hover(|s| s.bg(rgb(p.hover)).text_color(rgb(p.text)))
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.select_tab(tab, cx);
            }))
            .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "enter" || ev.keystroke.key == "space" {
                    this.select_tab(tab, cx);
                    cx.stop_propagation();
                }
            }))
            .child(Icon::new(icon).size_4().flex_none())
            .child(div().flex_1().min_w_0().truncate().child(label))
    }

    fn setting_row(
        title: &'static str,
        description: &'static str,
        control: impl IntoElement,
        p: &Palette,
    ) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child(title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child(description),
                    ),
            )
            .child(div().flex_none().child(control))
    }

    fn path_row(label: &'static str, path: &str, mono: &SharedString, p: &Palette) -> Div {
        let full_path = path.to_string();
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(rgb(p.text))
                    .child(label),
            )
            .child(
                div()
                    .id(SharedString::from(format!("settings-path-{label}")))
                    .flex_1()
                    .min_w_0()
                    .text_right()
                    .truncate()
                    .font_family(mono.clone())
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .tooltip(move |window, cx| Tooltip::new(full_path.clone()).build(window, cx))
                    .child(path.to_string()),
            )
    }

    fn render_appearance_tab(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let theme_switch = segmented_switch(
            p,
            [
                (ThemePref::System, "settings-theme-system", "System"),
                (ThemePref::Light, "settings-theme-light", "Light"),
                (ThemePref::Dark, "settings-theme-dark", "Dark"),
            ]
            .into_iter()
            .map(|(pref, id, label)| {
                Button::new(id)
                    .label(label)
                    .xsmall()
                    .ghost()
                    .selected(self.theme == pref)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.theme = pref;
                        cx.emit(SettingsEvent::SetTheme(pref));
                        cx.notify();
                    }))
            }),
        );

        let density_switch = segmented_switch(
            p,
            [
                (GridDensity::Standard, "settings-density-standard", "Standard"),
                (GridDensity::Compact, "settings-density-compact", "Compact"),
            ]
            .into_iter()
            .map(|(density, id, label)| {
                Button::new(id)
                    .label(label)
                    .xsmall()
                    .ghost()
                    .selected(self.grid_density == density)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.grid_density = density;
                        cx.emit(SettingsEvent::SetGridDensity(density));
                        cx.notify();
                    }))
            }),
        );

        let page_size_switch = segmented_switch(
            p,
            PageSize::ALL.into_iter().map(|ps| {
                let id = SharedString::from(format!("settings-pagesize-{}", ps.as_usize()));
                let label = SharedString::from(ps.as_usize().to_string());
                Button::new(id)
                    .label(label)
                    .xsmall()
                    .ghost()
                    .selected(self.default_page_size == ps)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.default_page_size = ps;
                        cx.emit(SettingsEvent::SetDefaultPageSize(ps));
                        cx.notify();
                    }))
            }),
        );

        let query_limit_switch = segmented_switch(
            p,
            QueryRowLimit::ALL.into_iter().map(|limit| {
                let id = SharedString::from(format!("settings-query-limit-{}", limit.as_usize()));
                Button::new(id)
                    .label(limit.label())
                    .ghost()
                    .xsmall()
                    .selected(self.query_row_limit == limit)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.query_row_limit = limit;
                        cx.emit(SettingsEvent::SetQueryRowLimit(limit));
                        cx.notify();
                    }))
            }),
        );

        let pin_switch = Switch::new("settings-pin-connections")
            .small()
            .checked(self.explorer_pin_connections)
            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                this.explorer_pin_connections = *checked;
                cx.emit(SettingsEvent::SetExplorerPinConnections(*checked));
                cx.notify();
            }));

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(section_label("Appearance", None, cx))
            .child(Self::setting_row(
                "Theme",
                "Color palette for workspace, editors, and terminals",
                theme_switch,
                p,
            ))
            .child(Self::setting_row(
                "Grid Density",
                "Row height in data tables and query result grids",
                density_switch,
                p,
            ))
            .child(div().h(px(1.)).bg(rgb(p.border)))
            .child(section_label("Data Grid & Explorer", None, cx))
            .child(Self::setting_row(
                "Default Page Size",
                "Rows fetched per page when opening a table",
                page_size_switch,
                p,
            ))
            .child(Self::setting_row(
                "Query Result Row Limit",
                "Maximum rows fetched per SQL query run (up to 500K)",
                query_limit_switch,
                p,
            ))
            .child(Self::setting_row(
                "Pin Connections in Explorer",
                "Keep saved connections strip pinned above the object tree",
                pin_switch,
                p,
            ))
    }

    fn render_history_tab(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mono = mono_font(cx);

        let paused_switch = Switch::new("settings-history-paused")
            .small()
            .checked(self.history_paused)
            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                this.history_paused = *checked;
                cx.emit(SettingsEvent::SetHistoryPaused(*checked));
                cx.notify();
            }));

        let retention_switch = segmented_switch(
            p,
            HistoryRetentionDays::ALL.into_iter().map(|days| {
                let id = SharedString::from(format!("settings-retention-{}", days.days()));
                let label = SharedString::from(format!("{} days", days.days()));
                Button::new(id)
                    .label(label)
                    .xsmall()
                    .ghost()
                    .selected(self.history_retention_days == days)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.history_retention_days = days;
                        cx.emit(SettingsEvent::SetHistoryRetentionDays(days));
                        cx.notify();
                    }))
            }),
        );

        let reset_section = div()
            .p_3()
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.panel))
            .flex()
            .flex_col()
            .gap_2p5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child("Reset All Table Column Layouts"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child(
                                "Clears saved column widths, order, visibility, and pins across all tables. Saved filters and highlight rules are preserved.",
                            ),
                    ),
            )
            .child(if self.confirm_reset_layouts {
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.danger))
                            .child("Reset layouts for every table?"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                ghost_button("settings-reset-layouts-cancel", "Cancel", None)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.confirm_reset_layouts = false;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                danger_button(
                                    "settings-reset-layouts-confirm",
                                    "Confirm Reset",
                                    Some(IconName::Trash),
                                )
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, _, cx| {
                                        this.confirm_reset_layouts = false;
                                        this.layouts_reset_done = true;
                                        cx.emit(SettingsEvent::ResetAllColumnLayouts);
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
            } else {
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        danger_button(
                            "settings-reset-layouts",
                            "Reset All Table Column Layouts",
                            Some(IconName::RotateCcw),
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.confirm_reset_layouts = true;
                            this.layouts_reset_done = false;
                            cx.notify();
                        })),
                    )
                    .when(self.layouts_reset_done, |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(rgb(p.success))
                                .child("Column layouts reset."),
                        )
                    })
            });

        let ui_prefs_str = self
            .paths
            .ui_prefs
            .as_ref()
            .map_or_else(|| "Not persisted".to_string(), |p| p.display().to_string());
        let table_prefs_str = self
            .paths
            .table_prefs
            .as_ref()
            .map_or_else(|| "Not persisted".to_string(), |p| p.display().to_string());
        let history_db_str = self.paths.history_db.display().to_string();

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(section_label("Query History", None, cx))
            .child(Self::setting_row(
                "Pause Query History",
                "Stop recording executed queries into local history",
                paused_switch,
                p,
            ))
            .child(Self::setting_row(
                "History Retention",
                "Retention window before older query runs are pruned",
                retention_switch,
                p,
            ))
            .child(div().h(px(1.)).bg(rgb(p.border)))
            .child(section_label("Table Layouts", None, cx))
            .child(reset_section)
            .child(div().h(px(1.)).bg(rgb(p.border)))
            .child(section_label("Storage Paths", None, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(Self::path_row("UI Preferences", &ui_prefs_str, &mono, p))
                    .child(Self::path_row(
                        "Table Preferences",
                        &table_prefs_str,
                        &mono,
                        p,
                    ))
                    .child(Self::path_row(
                        "Query History DB",
                        &history_db_str,
                        &mono,
                        p,
                    )),
            )
    }
}

impl Render for SettingsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::Settings, false, false);

        let nav = div()
            .w(px(LEFT_NAV_WIDTH))
            .flex_none()
            .border_r_1()
            .border_color(rgb(p.border))
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .child(self.nav_item(
                "settings-nav-appearance",
                SettingsTab::AppearanceAndGrid,
                IconName::Palette,
                "Appearance & Grid",
                p,
                cx,
            ))
            .child(self.nav_item(
                "settings-nav-history",
                SettingsTab::HistoryAndStorage,
                IconName::Database,
                "History & Storage",
                p,
                cx,
            ));

        let content = div()
            .id("settings-content")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .p_5()
            .child(match self.tab {
                SettingsTab::AppearanceAndGrid => self.render_appearance_tab(p, cx),
                SettingsTab::HistoryAndStorage => self.render_history_tab(p, cx),
            });

        let body = div()
            .h(px(BODY_HEIGHT))
            .flex_shrink_1()
            .flex()
            .min_h_0()
            .child(nav)
            .child(content);

        let footer_left = div()
            .text_size(px(11.))
            .text_color(rgb(p.muted))
            .truncate()
            .child("Changes apply immediately and are saved automatically")
            .into_any_element();

        let footer_right = ghost_button("settings-done", "Done", None)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx)));

        let weak = cx.entity().downgrade();
        modal_shell(
            "settings-dialog",
            size,
            window.viewport_size(),
            policy,
            allow_esc,
            move |_, cx| {
                if allow_esc {
                    weak.update(cx, |this, cx| this.close(cx)).ok();
                }
            },
            "Settings",
            None,
            body,
            Some(footer_left),
            footer_right,
            cx,
        )
        .track_focus(&self.focus)
        .focus_trap("settings-dialog", &self.focus)
    }
}
