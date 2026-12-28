//! The History drawer of a Query tab: under the editor, in place of the results. On the left the
//! runs of this database under day headers (newest first, loaded a page at a time); on the
//! right the selected run's whole SQL, its details and Load.

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _};
use chrono::Local;
use gpui_kit::assets::IconName;
use manta_app::ui::button::{ButtonSize, MantaButton};
use gpui_kit::component::input::{Editor, EditorState, Escape, Input, InputEvent, InputState};
use manta_app::ui::menu::{DropdownMenuExt as _, MenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::history::format::{
    clear_prompt, clock, fmt_duration, full_time, outcome_text, place, preview, source_tag,
};
use manta_app::history::insights::{
    InsightsSort, InsightsWindow, QueryInsights, compute_insights, fmt_period_delta_pct,
    sort_groups,
};
use manta_app::history::listing::{Item, Listing, Loads};
use manta_app::history::{
    Filter, FilterChoices, Outcome, OutcomeFilter, PAGE, RETENTION_RUNS, ScopeKind, TabStart,
    TimeRange, rerun_start,
};
use manta_app::license::{ProFeature, is_pro};
use manta_app::state::now_ms;
use manta_app::ui::chrome::{TypeStyleExt, empty_state, segmented_switch};
use manta_app::ui::components::{
    composite, focus_on_press, ghost_button, icon_button, primary_button, section_label,
};
use manta_app::ui::shortcuts::{
    CloseOverlay, ConfirmSelection, CopyHistoryRun, DeleteHistoryRun, HISTORY_DRAWER, HISTORY_LIST,
    SelectNext, SelectPrev,
};
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette};
use manta_app::ui::tokens::TypeRole;
use manta_core::connection::{EngineKind, WorktreeKey};

use crate::run_history::RunHistory;
use crate::views::pro_gate::pro_gate_panel;

/// What the drawer asks of its Query tab.
pub enum DrawerEvent {
    /// Put this SQL in the editor.
    Load(String),
    /// Hide the drawer.
    Close,
    /// Open a new Query tab of this database with this SQL, then start `start` there.
    OpenTab {
        sql: String,
        start: Option<TabStart>,
    },
    /// The selected run's SQL is on the clipboard.
    Copied,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum HistoryTab {
    #[default]
    Runs,
    Insights,
}

pub struct HistoryDrawer {
    key: WorktreeKey,
    engine: EngineKind,
    history: Entity<RunHistory>,
    tab: HistoryTab,
    insights_window: InsightsWindow,
    insights_sort: InsightsSort,
    insights: QueryInsights,
    insights_loaded: bool,
    insights_error: Option<String>,
    expanded_insight: Option<usize>,
    insights_gen: u64,
    insights_scroll: ScrollHandle,
    search: Entity<InputState>,
    /// What the user picked; the filter is rebuilt from it on every load (time ranges follow
    /// the clock).
    choices: FilterChoices,
    /// The filter of the list on screen (paging and Clear shown use exactly this).
    applied: Filter,
    listing: Listing,
    list: ListState,
    /// Runs matching the filter (not only the loaded ones).
    count: u64,
    /// A first page has arrived (until then the list shows nothing, not an empty state).
    loaded: bool,
    /// Read-only, highlighted SQL of the selected run.
    sql_view: Entity<EditorState>,
    /// The run whose SQL `sql_view` holds.
    shown: Option<i64>,
    /// The whole drawer (any control in it), for [`Self::has_focus`].
    focus: FocusHandle,
    list_focus: FocusHandle,
    /// The reload or page in flight; an older result never replaces a newer one.
    loads: Loads,
    /// Why the history could not be read (shown when there is nothing to list).
    load_error: Option<String>,
    visible: bool,
    /// The next reload selects the newest run (the drawer was just opened).
    select_first: bool,
    /// The header asks "Delete N runs shown?".
    confirm_clear: bool,
    /// The history revision the list reflects.
    revision: u64,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DrawerEvent> for HistoryDrawer {}

impl HistoryDrawer {
    pub fn new(
        key: WorktreeKey,
        engine: EngineKind,
        history: Entity<RunHistory>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sql_view = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .soft_wrap(true)
                .line_number(false)
        });
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Search history")));
        let list = ListState::new(0, ListAlignment::Top, px(200.));
        let this = cx.entity().downgrade();
        list.set_scroll_handler(move |event, _, cx| {
            let end = event.visible_range.end;
            this.update(cx, |drawer, cx| drawer.load_more(end, cx)).ok();
        });
        let subscriptions = vec![
            cx.subscribe_in(
                &search,
                window,
                |drawer: &mut Self, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => drawer.apply_filter(cx),
                    InputEvent::PressEnter { .. } => drawer.load_selected(cx),
                    _ => {}
                },
            ),
            cx.observe(&history, |drawer: &mut Self, history, cx| {
                let revision = history.read(cx).revision();
                if revision == drawer.revision {
                    // Something else changed (connection names): just repaint.
                    cx.notify();
                    return;
                }
                drawer.revision = revision;
                // A hidden drawer reloads when it is shown again.
                if drawer.visible {
                    drawer.reload(cx);
                    if drawer.tab == HistoryTab::Insights && is_pro(cx) {
                        drawer.reload_insights(cx);
                    }
                }
            }),
        ];
        let revision = history.read(cx).revision();
        Self {
            applied: Filter::new(ScopeKind::Database.scope(&key)),
            key,
            engine,
            history,
            tab: HistoryTab::Runs,
            insights_window: InsightsWindow::default(),
            insights_sort: InsightsSort::default(),
            insights: QueryInsights::default(),
            insights_loaded: false,
            insights_error: None,
            expanded_insight: None,
            insights_gen: 0,
            insights_scroll: ScrollHandle::new(),
            search,
            choices: FilterChoices::default(),
            listing: Listing::default(),
            list,
            count: 0,
            loaded: false,
            sql_view,
            shown: None,
            focus: cx.focus_handle(),
            list_focus: cx.focus_handle(),
            loads: Loads::default(),
            load_error: None,
            visible: false,
            select_first: false,
            confirm_clear: false,
            revision,
            _subscriptions: subscriptions,
        }
    }

    /// Shows the drawer, reloaded (new runs, the clock's time ranges and day headers) with the
    /// newest run selected; with `focus`, moves keyboard focus to the search field.
    pub fn show(&mut self, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.visible = true;
        self.select_first = true;
        self.reload(cx);
        if self.tab == HistoryTab::Insights && is_pro(cx) {
            self.reload_insights(cx);
        }
        if focus && self.tab == HistoryTab::Runs {
            self.search
                .update(cx, |search, cx| search.focus(window, cx));
        }
    }

    fn set_tab(&mut self, tab: HistoryTab, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.confirm_clear = false;
        if tab == HistoryTab::Insights && is_pro(cx) {
            self.reload_insights(cx);
        }
        cx.notify();
    }

    fn reload_insights(&mut self, cx: &mut Context<Self>) {
        self.insights_gen = self.insights_gen.wrapping_add(1);
        let generation = self.insights_gen;
        let store = self.history.read(cx).store();
        let now = now_ms();
        let window = self.insights_window;
        let sort = self.insights_sort;
        let filter = Filter {
            scope: self.choices.scope.scope(&self.key),
            outcome: OutcomeFilter::Any,
            since_ms: window.fetch_since_ms(now),
            words: Vec::new(),
        };
        let job = cx.background_executor().spawn(async move {
            let runs = store.query(&filter, RETENTION_RUNS, 0)?;
            Ok::<_, rusqlite::Error>(compute_insights(&runs, window, sort, now))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |drawer, cx| {
                if drawer.insights_gen != generation {
                    return;
                }
                drawer.insights_loaded = true;
                match result {
                    Ok(report) => {
                        drawer.insights = report;
                        drawer.insights_error = None;
                    }
                    Err(e) => {
                        log::warn!("cannot compute query insights: {e}");
                        drawer.insights_error = Some(e.to_string());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Rebuilds the filter from the search text and the three choices, then lists the newest
    /// matching runs from the top.
    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        self.choices.text = self.search.read(cx).value().to_string();
        self.select_first = true;
        self.reload(cx);
    }

    pub fn hide(&mut self) {
        self.visible = false;
    }

    /// Whether keyboard focus is inside the drawer (its Query tab takes it back before hiding it).
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    /// Reloads the list from the first page, keeping as many runs as are loaded now and the run
    /// at the top of the view where it was (unless the newest run is to be selected).
    fn reload(&mut self, cx: &mut Context<Self>) {
        let generation = self.loads.begin_reload();
        let store = self.history.read(cx).store();
        let filter = self.choices.filter(&self.key, now_ms(), &Local);
        // A fresh list (just opened, or a new filter) starts from one page.
        let limit = self.listing.reload_limit(self.select_first);
        let job = cx.background_executor().spawn(async move {
            let result = (store.query(&filter, limit, 0), store.count(&filter));
            (filter, result)
        });
        cx.spawn(async move |this, cx| {
            let (filter, (runs, count)) = job.await;
            this.update(cx, |drawer, cx| {
                if !drawer.loads.finish_reload(generation) {
                    return;
                }
                drawer.loaded = true;
                match (runs, count) {
                    (Ok(runs), Ok(count)) => {
                        drawer.load_error = None;
                        let top = drawer.list.logical_scroll_top();
                        let anchor = drawer.listing.run_at_item(top.item_ix);
                        drawer.applied = filter;
                        drawer.count = count;
                        drawer.listing.replace(runs, limit, now_ms(), &Local);
                        // `reset` forgets the scroll position and the row heights, so the
                        // view is put back by row index, not by revealing a row.
                        drawer.list.reset(drawer.listing.items().len());
                        if std::mem::take(&mut drawer.select_first) {
                            drawer.select_newest();
                        } else if let Some(item_ix) =
                            anchor.and_then(|id| drawer.listing.item_of_run(id))
                        {
                            drawer.list.scroll_to(ListOffset {
                                item_ix,
                                offset_in_item: top.offset_in_item,
                            });
                        }
                    }
                    (Err(e), _) | (_, Err(e)) => {
                        log::warn!("cannot read the query history: {e}");
                        drawer.load_error = Some(e.to_string());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Loads the next page once `visible_end` (the end of the rows on screen) nears the end.
    fn load_more(&mut self, visible_end: usize, cx: &mut Context<Self>) {
        if !self.listing.needs_more(visible_end.saturating_sub(1)) {
            return;
        }
        // Never while a reload is pending: the page would be cut from the old list.
        let Some(generation) = self.loads.begin_more() else {
            return;
        };
        let store = self.history.read(cx).store();
        let filter = self.applied.clone();
        let offset = self.listing.runs().len();
        let job = cx
            .background_executor()
            .spawn(async move { store.query(&filter, PAGE, offset) });
        cx.spawn(async move |this, cx| {
            let runs = job.await;
            this.update(cx, |drawer, cx| {
                if !drawer.loads.finish_more(generation) {
                    return;
                }
                match runs {
                    Ok(runs) => {
                        let before = drawer.listing.items().len();
                        drawer.listing.append(runs, PAGE, now_ms(), &Local);
                        let after = drawer.listing.items().len();
                        drawer.list.splice(before..before, after - before);
                    }
                    Err(e) => log::warn!("cannot read the query history: {e}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn select_newest(&mut self) {
        if let Some(id) = self.listing.runs().first().map(|run| run.id) {
            self.listing.select(id);
        }
        self.list.scroll_to(ListOffset::default());
    }

    fn reveal_selection(&self) {
        if let Some(item) = self.listing.selected_item() {
            self.list.scroll_to_reveal_item(item);
        }
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.listing.move_selection(delta);
        self.reveal_selection();
        // The keyboard pages in more runs the way scrolling does.
        if let Some(item) = self.listing.selected_item() {
            self.load_more(item + 1, cx);
        }
        cx.notify();
    }

    /// Opens the selected run in a new tab of this database: it runs there at once only when
    /// that is safe (see [`rerun_start`]); `name` starts saving it instead.
    fn open_selected(&mut self, name: bool, cx: &mut Context<Self>) {
        let Some(run) = self.listing.selected().filter(|run| run.is_of(&self.key)) else {
            return;
        };
        let start = if name {
            Some(TabStart::Name)
        } else {
            rerun_start(run.source, self.engine, &run.sql)
        };
        cx.emit(DrawerEvent::OpenTab {
            sql: run.sql.clone(),
            start,
        });
    }

    fn copy_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(run) = self.listing.selected() {
            cx.write_to_clipboard(ClipboardItem::new_string(run.sql.clone()));
            cx.emit(DrawerEvent::Copied);
        }
    }

    /// Deletes the selected run; its neighbour is selected instead.
    fn delete_selected(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.listing.selected().map(|run| run.id) else {
            return;
        };
        // Only the rows that went leave the list, so it keeps its scroll position.
        if let Some(rows) = self.listing.remove(id) {
            self.list.splice(rows, 0);
        }
        self.count = self.count.saturating_sub(1);
        self.reveal_selection();
        self.history
            .update(cx, |history, cx| history.delete(id, cx));
        cx.notify();
    }

    /// Answers "Delete N runs shown?": `yes` deletes every run matching the filter.
    fn finish_clear(&mut self, yes: bool, cx: &mut Context<Self>) {
        self.confirm_clear = false;
        if yes {
            let filter = self.applied.clone();
            self.history
                .update(cx, |history, cx| history.delete_matching(filter, cx));
        }
        cx.notify();
    }

    fn escape(&mut self, cx: &mut Context<Self>) {
        if self.confirm_clear {
            self.finish_clear(false, cx);
        } else {
            cx.emit(DrawerEvent::Close);
        }
    }

    fn load_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(run) = self.listing.selected() {
            cx.emit(DrawerEvent::Load(run.sql.clone()));
        }
    }

    fn render_item(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        match self.listing.items().get(ix) {
            Some(Item::Day(label)) => div()
                .px_3()
                .pt_2()
                .pb_1()
                .type_role(TypeRole::GroupLabel)
                .text_color(rgb(p.muted))
                .child(label.clone())
                .into_any_element(),
            Some(Item::Run(i)) => self.render_run(ix, *i, cx),
            None => div().into_any_element(),
        }
    }

    fn render_run(&mut self, ix: usize, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let mono = mono_font(cx);
        let mono_px = mono_font_size(cx);
        let run = &self.listing.runs()[i];
        let id = run.id;
        let selected = self.listing.selected().is_some_and(|r| r.id == id);
        let failed = matches!(run.outcome, Outcome::Error(_));
        let connection = self.history.read(cx).connection_name(run);
        let meta = format!(
            "{}{} · {} ·",
            place(run, &connection, &self.applied.scope)
                .map(|place| format!("{place} · "))
                .unwrap_or_default(),
            clock(run.at_ms, &Local),
            fmt_duration(run.duration_ms)
        );
        let row = div()
            .id(("history-run", ix))
            .w_full()
            .px_2()
            .py_1p5()
            .flex()
            .gap_2()
            .corner_md()
            .cursor_pointer()
            .when(selected, |d| {
                d.bg(rgb(p.selected))
                    .border_l_2()
                    .border_color(rgb(p.accent))
            })
            .when(!selected, |d| d.hover(|s| s.bg(rgb(p.hover))))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.listing.select(id);
                this.list_focus.focus(window, cx);
                if event.click_count() == 2 {
                    this.load_selected(cx);
                }
                cx.notify();
            }))
            .child(
                div()
                    .flex_none()
                    .mt(px(5.))
                    .size(px(7.))
                    .rounded_full()
                    .bg(rgb(if failed { p.danger } else { p.success })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .font_family(mono)
                            .text_size(px(mono_px))
                            .overflow_hidden()
                            .text_ellipsis()
                            .line_clamp(2)
                            .child(preview(&run.sql)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .mt_0p5()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(div().flex_none().child(meta))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .when(failed, |d| d.text_color(rgb(p.danger)))
                                    .child(own_error(outcome_text(&run.outcome))),
                            )
                            .when_some(source_tag(run.source), |d, tag| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .px_1()
                                        .corner_sm()
                                        .border_1()
                                        .border_color(rgb(p.border))
                                        .type_role(TypeRole::Micro)
                                        .child(tag),
                                )
                            }),
                    ),
            );
        div().w_full().px_1().child(row).into_any_element()
    }

    /// The search field and the scope, outcome and time menus.
    fn render_filters(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let this = cx.entity().downgrade();
        let scope_menu = {
            let (this, current) = (this.clone(), self.choices.scope);
            ghost_button(
                "history-scope",
                current.label(),
                Some(IconName::ChevronDown),
            )
            .dropdown_menu(move |mut m, _, _| {
                for choice in ScopeKind::ALL {
                    let this = this.clone();
                    m = m.item(
                        MenuItem::new(choice.label())
                            .checked(choice == current)
                            .on_click(move |_, _, cx| {
                                this.update(cx, |d, cx| {
                                    d.choices.scope = choice;
                                    d.apply_filter(cx);
                                })
                                .ok();
                            }),
                    );
                }
                m
            })
        };
        let outcome_menu = {
            let (this, current) = (this.clone(), self.choices.outcome);
            ghost_button(
                "history-outcome",
                current.label(),
                Some(IconName::ChevronDown),
            )
            .dropdown_menu(move |mut m, _, _| {
                for choice in OutcomeFilter::ALL {
                    let this = this.clone();
                    m = m.item(
                        MenuItem::new(choice.label())
                            .checked(choice == current)
                            .on_click(move |_, _, cx| {
                                this.update(cx, |d, cx| {
                                    d.choices.outcome = choice;
                                    d.apply_filter(cx);
                                })
                                .ok();
                            }),
                    );
                }
                m
            })
        };
        let range_menu = {
            let current = self.choices.range;
            ghost_button(
                "history-range",
                current.label(),
                Some(IconName::ChevronDown),
            )
            .dropdown_menu(move |mut m, _, _| {
                for choice in TimeRange::ALL {
                    let this = this.clone();
                    m = m.item(
                        MenuItem::new(choice.label())
                            .checked(choice == current)
                            .on_click(move |_, _, cx| {
                                this.update(cx, |d, cx| {
                                    d.choices.range = choice;
                                    d.apply_filter(cx);
                                })
                                .ok();
                            }),
                    );
                }
                m
            })
        };
        div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_2()
            .py_1p5()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .flex_1()
                    .min_w(px(120.))
                    .child(Input::new(&self.search).manta_input(InputSize::Regular)),
            )
            .child(scope_menu)
            .child(outcome_menu)
            .child(range_menu)
    }

    fn render_insights(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let mono = mono_font(cx);
        let this = cx.entity().downgrade();

        let scope_menu = {
            let current = self.choices.scope;
            let this = this.clone();
            ghost_button(
                "insights-scope",
                current.label(),
                Some(IconName::ChevronDown),
            )
            .dropdown_menu(move |mut m, _, _| {
                for choice in ScopeKind::ALL {
                    let this = this.clone();
                    m = m.item(
                        MenuItem::new(choice.label())
                            .checked(choice == current)
                            .on_click(move |_, _, cx| {
                                this.update(cx, |d, cx| {
                                    d.choices.scope = choice;
                                    d.reload(cx);
                                    d.reload_insights(cx);
                                })
                                .ok();
                            }),
                    );
                }
                m
            })
        };

        let window_menu = {
            let current = self.insights_window;
            let this = this.clone();
            ghost_button(
                "insights-window",
                current.label(),
                Some(IconName::ChevronDown),
            )
            .dropdown_menu(move |mut m, _, _| {
                for choice in InsightsWindow::ALL {
                    let this = this.clone();
                    m = m.item(
                        MenuItem::new(choice.label())
                            .checked(choice == current)
                            .on_click(move |_, _, cx| {
                                this.update(cx, |d, cx| {
                                    d.insights_window = choice;
                                    d.reload_insights(cx);
                                })
                                .ok();
                            }),
                    );
                }
                m
            })
        };

        let sort_menu = {
            let current = self.insights_sort;
            ghost_button(
                "insights-sort",
                current.label(),
                Some(IconName::ChevronDown),
            )
            .dropdown_menu(move |mut m, _, _| {
                for choice in InsightsSort::ALL {
                    let this = this.clone();
                    m = m.item(
                        MenuItem::new(choice.label())
                            .checked(choice == current)
                            .on_click(move |_, _, cx| {
                                this.update(cx, |d, cx| {
                                    d.insights_sort = choice;
                                    sort_groups(&mut d.insights.groups, choice);
                                    cx.notify();
                                })
                                .ok();
                            }),
                    );
                }
                m
            })
        };

        let controls = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(scope_menu)
            .child(window_menu)
            .child(sort_menu)
            .child(div().flex_1())
            .child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(tr("Local history only")),
            );

        let cur = &self.insights.current;
        let prev = self.insights.previous.as_ref();
        let mono_px = mono_font_size(cx);

        let stat_card = |label: &'static str,
                         value: String,
                         delta: Option<(String, bool)>,
                         higher_is_bad: bool| {
            div()
                .flex_1()
                .min_w(px(130.))
                .px_2p5()
                .py_1p5()
                .corner_md()
                .bg(rgb(p.sidebar2))
                .border_1()
                .border_color(rgb(p.border))
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .type_role(TypeRole::GroupLabel)
                        .text_color(rgb(p.muted))
                        .child(label),
                )
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap_1p5()
                        .child(
                            div()
                                .type_role(TypeRole::SectionTitle)
                                .font_family(mono.clone())
                                .child(value),
                        )
                        .when_some(delta, |d, (text, went_up)| {
                            let color = if higher_is_bad {
                                if went_up { p.danger } else { p.success }
                            } else {
                                p.muted
                            };
                            d.child(
                                div()
                                    .px_1()
                                    .corner_sm()
                                    .type_role(TypeRole::Micro)
                                    .font_family(mono.clone())
                                    .text_color(rgb(color))
                                    .bg(rgb(composite(color, 0.14, p.sidebar2)))
                                    .child(text),
                            )
                        }),
                )
        };

        let kpis = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(stat_card(
                tr("RUNS"),
                trf!("{total} ({unique} unique)", total = cur.total_runs, unique = cur.unique_queries),
                prev.and_then(|pr| fmt_period_delta_pct(pr.total_runs as f64, cur.total_runs as f64)),
                false,
            ))
            .child(stat_card(
                tr("ERROR RATE"),
                format!("{:.1}% ({})", cur.error_rate_pct(), cur.error_runs),
                prev.and_then(|pr| fmt_period_delta_pct(pr.error_rate_pct(), cur.error_rate_pct())),
                true,
            ))
            .child(stat_card(
                tr("AVG DURATION"),
                fmt_duration(cur.avg_ms.round() as u64),
                prev.and_then(|pr| fmt_period_delta_pct(pr.avg_ms, cur.avg_ms)),
                true,
            ))
            .child(stat_card(
                tr("P95 DURATION"),
                fmt_duration(cur.p95_ms),
                prev.and_then(|pr| fmt_period_delta_pct(pr.p95_ms as f64, cur.p95_ms as f64)),
                true,
            ));

        let body: AnyElement = if !self.insights_loaded {
            empty_state(&p, tr("Loading query insights…")).into_any_element()
        } else if let Some(err) = self.insights_error.clone() {
            manta_app::ui::components::error_state(
                trf!("Could not compute query insights: {err}", err = err),
                "insights-retry",
                cx.listener(|this, _: &ClickEvent, _, cx| this.reload_insights(cx)),
                cx,
            )
            .into_any_element()
        } else if self.insights.groups.is_empty() {
            empty_state(&p, tr("No recorded runs in this period")).into_any_element()
        } else {
            div()
                .id("insights-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.insights_scroll)
                .px_3()
                .py_1p5()
                .flex()
                .flex_col()
                .gap_1()
                .children(self.insights.groups.iter().enumerate().map(|(i, g)| {
                    let sample_for_load = g.sample_sql.clone();
                    let sample_for_copy = g.sample_sql.clone();
                    let delta = g.avg_ms_change_pct();
                    let expanded = self.expanded_insight == Some(i);
                    div()
                        .id(("insight-group", i))
                        .px_2p5()
                        .py_1p5()
                        .corner_md()
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.panel))
                        .hover(|s| s.bg(rgb(p.hover)))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.expanded_insight = if this.expanded_insight == Some(i) {
                                None
                            } else {
                                Some(i)
                            };
                            cx.notify();
                        }))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .when(!expanded, |d| d.truncate())
                                        .font_family(mono.clone())
                                        .text_size(px(mono_px))
                                        .child(if expanded {
                                            g.sample_sql.clone()
                                        } else {
                                            preview(&g.fingerprint)
                                        }),
                                )
                                .child(
                                    ghost_button(("insight-load", i), tr("Load"), None)
                                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                            cx.stop_propagation();
                                            cx.emit(DrawerEvent::Load(sample_for_load.clone()));
                                        })),
                                )
                                .child(
                                    icon_button(
                                        ("insight-copy", i),
                                        IconName::Copy,
                                        tr("Copy latest SQL"),
                                    )
                                    .size(ButtonSize::IconSm)
                                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            sample_for_copy.clone(),
                                        ));
                                        cx.emit(DrawerEvent::Copied);
                                    })),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_x_3()
                                .gap_y_0p5()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(trf!("{count} runs", count = g.run_count))
                                .child(trf!("avg {duration}", duration = fmt_duration(g.avg_ms.round() as u64)))
                                .child(trf!("p95 {duration}", duration = fmt_duration(g.p95_ms)))
                                .child(trf!("total {duration}", duration = fmt_duration(g.total_ms)))
                                .when(g.error_count > 0, |d| {
                                    d.child(
                                        div()
                                            .px_1()
                                            .corner_sm()
                                            .text_color(rgb(p.danger))
                                            .bg(rgb(composite(p.danger, 0.14, p.panel)))
                                            .child(trf!("{count} errors ({percent}%)", count = g.error_count, percent = format!("{:.0}", g.error_rate_pct()))),
                                    )
                                })
                                .when_some(delta, |d, pct| {
                                    let color = if pct > 0 { p.danger } else { p.success };
                                    let label = if pct > 0 {
                                        trf!("+{percent}% vs prev", percent = pct)
                                    } else {
                                        trf!("{percent}% vs prev", percent = pct)
                                    };
                                    d.child(
                                        div()
                                            .px_1()
                                            .corner_sm()
                                            .font_family(mono.clone())
                                            .text_color(rgb(color))
                                            .bg(rgb(composite(color, 0.14, p.panel)))
                                            .child(label),
                                    )
                                }),
                        )
                        .when_some(g.last_error.clone().map(own_error), |d, err| {
                            d.child(
                                div()
                                    .when(!expanded, |d| d.truncate())
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.danger))
                                    .child(if expanded {
                                        trf!("Last error: {err}", err = err)
                                    } else {
                                        trf!("Last error: {err}", err = err.lines().next().unwrap_or(&err))
                                    }),
                            )
                        })
                }))
                .into_any_element()
        };

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(controls)
            .child(kpis)
            .child(body)
            .into_any_element()
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        if !self.loaded {
            return div().into_any_element();
        }
        if self.listing.runs().is_empty() {
            if let Some(error) = &self.load_error {
                return empty_state(&p, trf!("Cannot read the history: {err}", err = error))
                    .into_any_element();
            }
            let default = self.choices == FilterChoices::default();
            return empty_state(
                &p,
                if default {
                    tr("Runs from this database show up here")
                } else {
                    tr("No run matches")
                },
            )
            .into_any_element();
        }
        list(
            self.list.clone(),
            cx.processor(|this, ix: usize, _window, cx| this.render_item(ix, cx)),
        )
        .size_full()
        .into_any_element()
    }

    fn render_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let Some(run) = self.listing.selected().cloned() else {
            // The SQL view is gone with the selection: keep the keyboard in the drawer.
            if self.sql_view.focus_handle(cx).is_focused(window) {
                let list = self.list_focus.clone();
                window.defer(cx, move |window, cx| list.focus(window, cx));
            }
            return empty_state(&p, tr("Select a run to see it whole")).into_any_element();
        };
        if self.shown != Some(run.id) {
            self.shown = Some(run.id);
            let sql = run.sql.clone();
            self.sql_view
                .update(cx, |editor, cx| editor.set_value(sql, window, cx));
        }
        let elsewhere = !run.is_of(&self.key);
        let database = if !elsewhere {
            run.database.clone()
        } else {
            let connection = self.history.read(cx).connection_name(&run);
            trf!("from {connection} · {database}", connection = connection, database = run.database)
        };
        let (result, failed) = match &run.outcome {
            Outcome::Error(message) => (own_error(message.clone()), true),
            outcome => (outcome_text(outcome), false),
        };
        let row = |label: &'static str, value: Div| {
            div()
                .flex()
                .gap_3()
                .type_role(TypeRole::Secondary)
                .child(
                    div()
                        .flex_none()
                        .w(px(64.))
                        .text_color(rgb(p.muted))
                        .child(label),
                )
                .child(value.flex_1().min_w_0())
        };
        // In a short drawer the SQL keeps a few lines and the column scrolls.
        div()
            .id("history-detail")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .overflow_y_scroll()
            .child(
                div()
                    .flex_1()
                    .min_h(px(64.))
                    .corner_md()
                    .border_1()
                    .border_color(rgb(p.border))
                    .overflow_hidden()
                    .child(
                        Editor::new(&self.sql_view)
                            .readonly(true)
                            .bordered(false)
                            .size_full(),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(row(tr("Database"), div().child(database)))
                    .child(row(tr("Ran"), div().child(full_time(run.at_ms, &Local))))
                    .child(row(tr("Duration"), div().child(fmt_duration(run.duration_ms))))
                    .child(row(
                        tr("Result"),
                        div()
                            .when(failed, |d| d.text_color(rgb(p.danger)))
                            .child(result),
                    )),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .gap_1p5()
                    .child(primary_button("history-load", tr("Load ↵"), None).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.load_selected(cx)),
                    ))
                    .child(
                        ghost_button(
                            "history-run-new",
                            tr("Run in new tab"),
                            Some(IconName::SquarePlus),
                        )
                        .disabled(elsewhere)
                        .when(elsewhere, |b| b.tooltip(tr("From another database")))
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.open_selected(false, cx)
                            }),
                        ),
                    )
                    .child(
                        ghost_button("history-copy", tr("Copy"), Some(IconName::Copy)).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.copy_selected(cx)),
                        ),
                    )
                    .child(
                        ghost_button("history-save", tr("Save…"), Some(IconName::Save))
                            .disabled(elsewhere)
                            .when(elsewhere, |b| b.tooltip(tr("From another database")))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.open_selected(true, cx)
                            })),
                    )
                    .child(
                        ghost_button("history-delete", tr("Delete"), Some(IconName::Trash)).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.delete_selected(cx)),
                        ),
                    ),
            )
            .into_any_element()
    }
}

impl Render for HistoryDrawer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let paused = self.history.read(cx).paused();
        let mode_switch = segmented_switch(
            &p,
            [
                MantaButton::new("history-mode-runs")
                    .label(tr("Runs"))
                    .ghost()
                    .selected(self.tab == HistoryTab::Runs)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.set_tab(HistoryTab::Runs, cx)
                    })),
                MantaButton::new("history-mode-insights")
                    .label(if is_pro(cx) { tr("Insights") } else { tr("Insights · Pro") })
                    .ghost()
                    .selected(self.tab == HistoryTab::Insights)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.set_tab(HistoryTab::Insights, cx)
                    })),
            ],
        );
        let on_runs = self.tab == HistoryTab::Runs;
        let header_count = if on_runs {
            Some(self.count as usize)
        } else {
            Some(self.insights.groups.len())
        };
        let header = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(section_label(tr("History"), header_count, cx))
            .child(mode_switch)
            .child(div().flex_1());
        let header = if on_runs && self.confirm_clear {
            header
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .child(clear_prompt(self.count)),
                )
                .child(primary_button("history-clear-yes", tr("Yes"), None).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| this.finish_clear(true, cx)),
                ))
                .child(ghost_button("history-clear-no", tr("No"), None).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| this.finish_clear(false, cx)),
                ))
        } else {
            header
                .child(
                    icon_button(
                        "history-pause",
                        if paused {
                            IconName::Play
                        } else {
                            IconName::Pause
                        },
                        if paused {
                            tr("Resume recording")
                        } else {
                            tr("Pause recording")
                        },
                    )
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.history
                                .update(cx, |history, cx| history.set_paused(!paused, cx));
                        },
                    )),
                )
                .when(on_runs, |d| {
                    d.child(
                        icon_button("history-clear", IconName::Trash, tr("Delete the runs shown"))
                            .disabled(self.count == 0)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.confirm_clear = true;
                                cx.notify();
                            })),
                    )
                })
                .child(
                    icon_button("history-close", IconName::Close, tr("Close (Esc)")).on_click(
                        cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(DrawerEvent::Close)),
                    ),
                )
        };
        let paused_line = paused.then(|| {
            div()
                .flex_none()
                .px_3()
                .py_1()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .border_b_1()
                .border_color(rgb(p.border))
                .child(tr("Paused — runs are not recorded"))
        });
        let list = div()
            .key_context(HISTORY_LIST)
            .track_focus(&self.list_focus)
            .flex_1()
            .min_h_0()
            .child(self.render_list(cx));
        div()
            .key_context(HISTORY_DRAWER)
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            // A press on the drawer keeps keyboard focus in it (the SQL view takes focus itself).
            .on_mouse_down(MouseButton::Left, focus_on_press(self.list_focus.clone()))
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| {
                if this.tab == HistoryTab::Runs {
                    this.move_selection(-1, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                if this.tab != HistoryTab::Runs {
                    return;
                }
                // From the search field, Down moves into the list.
                if this.search.focus_handle(cx).is_focused(window) {
                    this.list_focus.focus(window, cx);
                } else {
                    this.move_selection(1, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ConfirmSelection, _, cx| {
                if this.tab == HistoryTab::Runs {
                    this.load_selected(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CopyHistoryRun, _, cx| {
                if this.tab == HistoryTab::Runs {
                    this.copy_selected(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &DeleteHistoryRun, _, cx| {
                if this.tab == HistoryTab::Runs {
                    this.delete_selected(cx);
                }
            }))
            // Esc answers "No" to the clear prompt, else closes the drawer.
            .on_action(cx.listener(|this, _: &CloseOverlay, _, cx| this.escape(cx)))
            .on_action(cx.listener(|this, _: &Escape, _, cx| this.escape(cx)))
            .child(header)
            .children(paused_line)
            .child(match self.tab {
                HistoryTab::Runs => div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(
                        div()
                            .w(relative(0.45))
                            .min_w(px(240.))
                            .h_full()
                            .flex()
                            .flex_col()
                            .border_r_1()
                            .border_color(rgb(p.border))
                            .child(self.render_filters(cx))
                            .child(list),
                    )
                    .child(self.render_detail(window, cx))
                    .into_any_element(),
                HistoryTab::Insights if !is_pro(cx) => {
                    pro_gate_panel(ProFeature::QueryInsights, None, cx).into_any_element()
                }
                HistoryTab::Insights => {
                    // Pro may have been activated while this tab was open: load once.
                    if self.insights_gen == 0 {
                        let this = cx.entity();
                        cx.defer(move |cx| this.update(cx, |d, cx| d.reload_insights(cx)));
                    }
                    self.render_insights(cx)
                }
            })
    }
}

/// An error that Manta saved itself is English in the history.
fn own_error(text: String) -> String {
    match text.as_str() {
        "Cancelled" => tr("Cancelled").to_string(),
        "The delete did not finish." => tr("The delete did not finish.").to_string(),
        "The result is unknown." => tr("The result is unknown.").to_string(),
        _ => text,
    }
}
