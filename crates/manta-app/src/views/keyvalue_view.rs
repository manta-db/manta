//! Key browser of a key-value connection (`DataModel::KeyValue`), one per `TabKind::KeyValue`
//! tab: a search over the key names, the loaded keys (`keyvalue_list`) and the selected key.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::resizable::{ResizableState, h_resizable, resizable_panel};
use gpui_kit::*;
use manta_app::connection_edit::classify_change;
use manta_app::keyvalue::keys::{KeyList, KeyRow, KeyTtl, RowId};
use manta_app::keyvalue::{format_ttl, search_pattern, type_filters};
use manta_app::ui::button::{ButtonSize, MantaButton};
use manta_app::ui::chrome::{TypeStyleExt as _, segmented_switch, ui_rem};
use manta_app::ui::components::{
    InputSize, MantaInputExt as _, empty_view, icon_button, outline_button,
};
use manta_app::ui::menu::{DropdownMenuExt as _, MenuItem};
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette, ui_scale_factor};
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_core::connection::{ConnectionConfig, WorktreeKey};
use manta_core::driver::DriverProvider as _;
use manta_core::keyvalue::{KvBytes, KvScanPage, KvScanRequest, KvType};
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;

use crate::Services;
use crate::run_history::RunHistory;
use crate::views::keyvalue_list::type_badge;

/// New keys that a scan looks for before it pauses.
const SCAN_KEYS: usize = 500;
const SEARCH_DELAY: Duration = Duration::from_millis(300);
/// The separator of the sidebar's keyspaces.
const SEPARATOR: &str = ":";
/// Widths at 100% UI scale.
const LIST_WIDTH: f32 = 420.0;
const LIST_MIN_WIDTH: f32 = 220.0;
const DETAIL_MIN_WIDTH: f32 = 160.0;

/// Events emitted by [`KeyValueView`] to [`crate::panes::Shell`].
pub enum KeyValueViewEvent {
    #[expect(dead_code, reason = "sent by the key actions, which are not built yet")]
    OpenInQuery(String),
    /// The user selected another key. Not sent while the view starts or loads.
    SelectionChanged(Option<String>),
    KeysLoaded(#[expect(dead_code, reason = "for the completion of key names")] Vec<KvBytes>),
    #[expect(dead_code, reason = "sent by the key actions, which are not built yet")]
    KeyspaceChanged,
}

pub struct KeyValueView {
    pub(super) key: WorktreeKey,
    connection: ConnectionConfig,
    runtime: Handle,
    manager: Arc<ConnectionManager>,

    search: Entity<InputState>,
    /// Waits for the end of the typing.
    search_task: Option<Task<()>>,
    pub(super) pattern: String,
    pub(super) type_filter: Option<KvType>,
    has_json: bool,

    pub(super) list: KeyList,
    generation: u64,
    /// Where the next page starts; `None` for the start of the keyspace.
    next_cursor: Option<String>,
    /// How many loaded keys end the running scan.
    goal: usize,
    pub(super) scan_abort: Option<AbortHandle>,
    /// Receives the page of `scan_abort`. Dropped with it, so a stopped scan adds nothing.
    scan_task: Option<Task<()>>,
    pub(super) error: Option<String>,

    pub(super) tree: bool,
    /// `list.rows(tree)`, taken again only when the list changes.
    pub(super) rows: Arc<Vec<KeyRow>>,
    pub(super) row_height: Pixels,
    pub(super) scroll: UniformListScrollHandle,
    pub(super) list_focus: FocusHandle,
    /// The row that the arrow keys start from, and its place in `rows`.
    pub(super) cursor: Option<RowId>,
    pub(super) cursor_ix: Option<usize>,
    /// The key on the right side.
    pub(super) selected: Option<KvBytes>,
    pub(super) split: Entity<ResizableState>,
    /// Repaints a TTL that counts down.
    tick: Option<Task<()>>,
    _search_events: Subscription,
}

impl EventEmitter<KeyValueViewEvent> for KeyValueView {}

impl Drop for KeyValueView {
    fn drop(&mut self) {
        self.stop_scan();
    }
}

impl KeyValueView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        key: WorktreeKey,
        conn: &ConnectionConfig,
        pattern: String,
        selected: Option<String>,
        _history: Entity<RunHistory>,
        services: &Services,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search keys, e.g. user:*")
                .default_value(pattern)
        });
        let search_events = cx.subscribe(&search, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                this.search_task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SEARCH_DELAY).await;
                    this.update(cx, |this, cx| this.start_scan(cx)).ok();
                }));
            }
            InputEvent::PressEnter { .. } => this.start_scan(cx),
            InputEvent::Focus | InputEvent::Blur => {}
        });
        let selected = selected.and_then(|name| KvBytes::parse_display(&name).ok());
        let mut view = Self {
            key,
            connection: conn.clone(),
            runtime: services.runtime.clone(),
            manager: services.manager.clone(),
            search,
            search_task: None,
            pattern: String::new(),
            type_filter: None,
            has_json: true,
            list: KeyList::new(SEPARATOR.into()),
            generation: 0,
            next_cursor: None,
            goal: 0,
            scan_abort: None,
            scan_task: None,
            error: None,
            tree: true,
            rows: Arc::default(),
            row_height: px(0.),
            scroll: UniformListScrollHandle::new(),
            list_focus: cx.focus_handle().tab_stop(true),
            cursor: selected.clone().map(RowId::Key),
            cursor_ix: None,
            selected,
            split: cx.new(|_| ResizableState::default()),
            tick: None,
            _search_events: search_events,
        };
        view.load_capabilities(cx);
        view.start_scan(cx);
        view
    }

    pub fn set_connection(&mut self, conn: &ConnectionConfig, cx: &mut Context<Self>) {
        self.stop_scan();
        // Another server: its keys must not mix with the loaded ones.
        if classify_change(&self.connection, conn, false).details {
            self.clear_list();
        }
        self.connection = conn.clone();
        cx.notify();
    }

    /// The connection has a new driver. A list without keys, because the settings changed or the
    /// server was away, loads now.
    pub fn reconnected(&mut self, cx: &mut Context<Self>) {
        self.load_capabilities(cx);
        if self.list.status().loaded == 0 {
            self.start_scan(cx);
        }
    }

    fn load_capabilities(&mut self, cx: &mut Context<Self>) {
        let (manager, id) = (self.manager.clone(), self.key.connection_id.clone());
        let job = self
            .runtime
            .spawn(async move { manager.driver(&id).await?.kv_capabilities().await });
        cx.spawn(async move |this, cx| {
            let found = job.await;
            this.update(cx, |this, cx| {
                // An unknown server may have it.
                this.has_json = !matches!(found, Ok(Ok(features)) if !features.json);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // -------------------------------------------------------------------------
    // Scanning
    // -------------------------------------------------------------------------

    pub(super) fn stop_scan(&mut self) {
        if let Some(job) = self.scan_abort.take() {
            job.abort();
        }
        self.scan_task = None;
    }

    fn clear_list(&mut self) {
        self.generation = self.list.begin(&self.pattern);
        self.next_cursor = None;
        self.error = None;
        self.update_rows();
    }

    /// Scans from the start for what the search box and the type filter say.
    fn start_scan(&mut self, cx: &mut Context<Self>) {
        self.search_task = None;
        let pattern = search_pattern(&self.search.read(cx).value());
        if pattern != self.pattern {
            self.pattern = pattern;
            self.scroll_to_top();
        }
        self.clear_list();
        self.load_more(SCAN_KEYS, cx);
    }

    pub(super) fn load_more(&mut self, keys: usize, cx: &mut Context<Self>) {
        self.goal = self.list.status().loaded + keys;
        self.load_page(cx);
    }

    /// Loads the next page, unless the scan is at its goal. After an error it is the same page.
    pub(super) fn load_page(&mut self, cx: &mut Context<Self>) {
        self.stop_scan();
        self.error = None;
        cx.notify();
        let Some(target) = self.list.status().next_target(self.goal) else {
            return;
        };
        let request = KvScanRequest {
            pattern: KvBytes(self.pattern.clone().into_bytes()),
            type_filter: self.type_filter.clone(),
            cursor: self.next_cursor.clone(),
            target,
        };
        let manager = self.manager.clone();
        let (id, database) = (self.key.connection_id.clone(), self.key.database.clone());
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&id).await?;
            driver.kv_scan(&database, request).await
        });
        self.scan_abort = Some(job.abort_handle());
        let generation = self.generation;
        self.scan_task = Some(cx.spawn(async move |this, cx| {
            let page = match job.await {
                Ok(page) => page.map_err(|e| e.to_string()),
                Err(e) => Err(format!("Background scan failed: {e}")),
            };
            this.update(cx, |this, cx| this.finish_page(generation, page, cx))
                .ok();
        }));
    }

    fn finish_page(
        &mut self,
        generation: u64,
        page: Result<KvScanPage, String>,
        cx: &mut Context<Self>,
    ) {
        self.scan_abort = None;
        cx.notify();
        let page = match page {
            Ok(page) => page,
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };
        let names = page.keys.iter().map(|info| info.key.clone()).collect();
        let next_cursor = page.next_cursor.clone();
        if !self.list.push(generation, page, Instant::now()) {
            return;
        }
        self.next_cursor = next_cursor;
        self.update_rows();
        cx.emit(KeyValueViewEvent::KeysLoaded(names));
        self.load_page(cx);
    }

    // -------------------------------------------------------------------------
    // Selection
    // -------------------------------------------------------------------------

    pub(super) fn select_key(&mut self, key: KvBytes, cx: &mut Context<Self>) {
        if self.selected.as_ref() != Some(&key) {
            let name = key.display();
            self.selected = Some(key);
            cx.emit(KeyValueViewEvent::SelectionChanged(Some(name)));
        }
        cx.notify();
    }

    fn set_type_filter(&mut self, kv_type: Option<KvType>, cx: &mut Context<Self>) {
        self.type_filter = kv_type;
        self.scroll_to_top();
        self.start_scan(cx);
    }

    /// The TTL as text. One that counts down is painted again in a second: a hidden tab does not
    /// render, so it stops asking.
    pub(super) fn ttl_text(&mut self, ttl: KeyTtl, cx: &mut Context<Self>) -> String {
        match ttl {
            KeyTtl::Persistent => format_ttl(None),
            KeyTtl::Expired => "expired".into(),
            KeyTtl::Remaining(ms) => {
                if self.tick.is_none() {
                    self.tick = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_secs(1)).await;
                        this.update(cx, |this, cx| {
                            this.tick = None;
                            cx.notify();
                        })
                        .ok();
                    }));
                }
                format_ttl(Some(ms))
            }
        }
    }

    // -------------------------------------------------------------------------
    // Rendering
    // -------------------------------------------------------------------------

    fn render_toolbar(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let scanning = self.scan_abort.is_some();
        let filter = self.type_filter.clone();
        let filter_label = type_filters(true)
            .find(|(_, kv_type)| Some(kv_type) == filter.as_ref())
            .map_or("All types", |(label, _)| label);
        let (view, has_json) = (cx.entity().downgrade(), self.has_json);
        let type_menu = outline_button("kv-type", filter_label, None)
            .dropdown_caret(true)
            .accessibility_label(format!("Key type: {filter_label}"))
            .dropdown_menu(move |menu, _, _| {
                let item = |label: &'static str, kv_type: Option<KvType>| {
                    let view = view.clone();
                    MenuItem::new(label)
                        .checked(kv_type == filter)
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| this.set_type_filter(kv_type.clone(), cx))
                                .ok();
                        })
                };
                type_filters(has_json).fold(
                    menu.item(item("All types", None)),
                    |menu, (label, kv_type)| menu.item(item(label, Some(kv_type))),
                )
            });
        // One button with two states: it keeps its place, width and focus.
        let scan = MantaButton::new("kv-scan").w(ui_rem(78.));
        let scan = if scanning {
            scan.label("Stop").icon(IconName::Square).outline()
        } else {
            scan.label("Scan").icon(IconName::Play).primary()
        };
        let modes = [(true, "Tree"), (false, "List")].map(|(tree, label)| {
            MantaButton::new(label)
                .label(label)
                .ghost()
                .selected(self.tree == tree)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set_tree(tree, cx);
                }))
        });
        div()
            .flex_none()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.sidebar))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .flex_1()
                    .min_w(ui_rem(120.))
                    .font_family(mono_font(cx))
                    .child(
                        Input::new(&self.search)
                            .manta_input(InputSize::Regular)
                            .prefix(Icon::new(IconName::Search).size(ui_rem(14.))),
                    ),
            )
            .child(type_menu)
            .child(scan.on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if this.scan_abort.is_some() {
                    this.stop_scan();
                    cx.notify();
                } else {
                    this.start_scan(cx);
                }
            })))
            .child(
                icon_button("kv-refresh", IconName::RefreshCw, "Refresh")
                    .size(ButtonSize::IconSm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.start_scan(cx))),
            )
            .child(segmented_switch(p, modes))
    }

    /// The selected key. It may not be loaded: a saved tab restores it, a refresh drops it.
    fn render_detail(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(key) = self.selected.clone() else {
            return empty_view(IconName::Key, "Select a key", cx).into_any_element();
        };
        let kv_type = self.list.get(&key).map(|info| info.kv_type.clone());
        let facts = div()
            .flex()
            .items_center()
            .gap_2()
            .min_h(ui_rem(18.))
            .type_role(TypeRole::Secondary)
            .text_color(rgb(p.muted));
        let facts = match kv_type {
            Some(kv_type) => {
                let ttl = match self.list.ttl_at(&key, Instant::now()) {
                    KeyTtl::Persistent => "No expiry".into(),
                    KeyTtl::Expired => "Expired".into(),
                    left => format!("TTL {}", self.ttl_text(left, cx)),
                };
                facts.child(type_badge(&kv_type, p)).child(ttl)
            }
            None if self.scan_abort.is_some() => facts,
            None => facts.child("Not in the loaded keys"),
        };
        div()
            .id("kv-detail")
            .size_full()
            .overflow_y_scroll()
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .font_family(mono_font(cx))
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(px(mono_font_size(cx)))
                    .text_color(rgb(p.text))
                    .child(key.display()),
            )
            .child(facts)
            .into_any_element()
    }
}

impl Render for KeyValueView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let scale = ui_scale_factor(cx);
        let list = self.render_list(&p, window, cx);
        let detail = self.render_detail(&p, cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            .child(self.render_toolbar(&p, cx))
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("kv-split")
                        .with_state(&self.split)
                        .child(
                            resizable_panel()
                                .size(px(LIST_WIDTH * scale))
                                .size_range(px(LIST_MIN_WIDTH * scale)..Pixels::MAX)
                                .child(list),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(DETAIL_MIN_WIDTH * scale)..Pixels::MAX)
                                .child(detail),
                        ),
                ),
            )
    }
}
