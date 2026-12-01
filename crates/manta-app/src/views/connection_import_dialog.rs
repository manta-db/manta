//! Unified modal dialog for importing connections from external database clients
//! (TablePlus, DBeaver, DataGrip, Sequel Ace, Beekeeper, Navicat) and auto-detecting
//! connections from a local project folder.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Disableable as _, Icon, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::connection_import::{
    ClientKind, ImportCandidate, ScanReport, import_from_file, scan_client_default_paths,
};
use manta_app::project_detect::detect_project_connections;
use manta_app::ui::components::{
    ACCESS_PILL_ALPHA, composite, engine_badge, env_dot, ghost_button, icon_button, pill,
    primary_button,
};
use manta_app::ui::shortcuts::{CloseOverlay, swallow_app_shortcuts};
use manta_app::ui::theme_runtime::{palette, with_alpha};
use manta_core::connection::{ConnectionConfig, EngineKind, normalize_group};
use manta_drivers::store::ConnectionStore;
use tokio::runtime::Handle;

const WIDTH: f32 = 660.;
const LIST_HEIGHT: f32 = 280.;

/// Which tab the Import & Detect dialog opens on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportTab {
    Client,
    Project,
}

/// Events emitted by [`ImportConnectionsDialog`] to the shell.
pub enum ConnectionImportEvent {
    Imported(Vec<ConnectionConfig>),
    Cancelled,
}

impl EventEmitter<ConnectionImportEvent> for ImportConnectionsDialog {}

struct CandidateRow {
    candidate: ImportCandidate,
    selected: bool,
}

impl CandidateRow {
    fn from_candidate(candidate: ImportCandidate) -> Self {
        let selected = !candidate.already_exists;
        Self {
            candidate,
            selected,
        }
    }
}

struct ClientScanCache {
    report: ScanReport,
}

pub struct ImportConnectionsDialog {
    tab: ImportTab,
    client: ClientKind,
    /// Per-client cached default-path scan reports.
    client_reports: HashMap<ClientKind, ClientScanCache>,
    /// True once the user clicked a client pill or browsed a file manually.
    user_interacted: bool,
    /// Monotonic generation counter to drop stale background scans.
    scan_gen: u64,
    scanning: bool,
    saving: bool,
    /// Currently visible rows for the active tab/client.
    rows: Vec<CandidateRow>,
    skipped_summary: Option<String>,
    warnings: Vec<String>,
    scanned_paths: Vec<PathBuf>,
    status: Option<String>,
    /// Existing saved connections used to mark `already_exists`.
    existing: Arc<Vec<ConnectionConfig>>,
    store: Arc<ConnectionStore>,
    runtime: Handle,
    folder_input: Entity<InputState>,
    group_override: Entity<InputState>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl ImportConnectionsDialog {
    pub fn new(
        initial_tab: ImportTab,
        existing: Vec<ConnectionConfig>,
        store: Arc<ConnectionStore>,
        runtime: Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let folder_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("/path/to/your/project")
        });
        let group_override = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Optional group name for imported connections")
        });
        let folder_sub = cx.subscribe_in(&folder_input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) && this.tab == ImportTab::Project {
                this.scan_project_folder(window, cx);
            }
        });
        let mut dialog = Self {
            tab: initial_tab,
            client: ClientKind::TablePlus,
            client_reports: HashMap::new(),
            user_interacted: false,
            scan_gen: 0,
            scanning: false,
            saving: false,
            rows: Vec::new(),
            skipped_summary: None,
            warnings: Vec::new(),
            scanned_paths: Vec::new(),
            status: None,
            existing: Arc::new(existing),
            store,
            runtime,
            folder_input,
            group_override,
            focus: cx.focus_handle(),
            _subscriptions: vec![folder_sub],
        };
        if initial_tab == ImportTab::Client {
            dialog.start_initial_client_scan(cx);
        }
        dialog
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.tab {
            ImportTab::Project => self.folder_input.focus_handle(cx).focus(window, cx),
            ImportTab::Client => self.focus.focus(window, cx),
        }
    }

    pub fn is_saving(&self) -> bool {
        self.saving
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        cx.emit(ConnectionImportEvent::Cancelled);
    }

    fn switch_tab(&mut self, tab: ImportTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab == tab || self.saving {
            return;
        }
        self.tab = tab;
        self.scan_gen += 1;
        self.scanning = false;
        self.status = None;
        self.rows.clear();
        self.skipped_summary = None;
        self.warnings.clear();
        self.scanned_paths.clear();
        // Reset group override when switching tabs so Project folder names never overwrite
        // Client-imported groups (or vice versa).
        self.group_override
            .update(cx, |s, cx| s.set_value("", window, cx));
        match tab {
            ImportTab::Client => {
                if self.client_reports.is_empty() {
                    self.start_initial_client_scan(cx);
                } else {
                    self.load_cached_client(self.client);
                }
                self.focus.focus(window, cx);
            }
            ImportTab::Project => {
                self.folder_input.focus_handle(cx).focus(window, cx);
            }
        }
        cx.notify();
    }

    fn start_initial_client_scan(&mut self, cx: &mut Context<Self>) {
        self.scan_gen += 1;
        let current_gen = self.scan_gen;
        self.scanning = true;
        self.status = None;
        let existing = self.existing.clone();
        let job = self.runtime.spawn_blocking(move || {
            ClientKind::ALL
                .into_iter()
                .map(|client| (client, scan_client_default_paths(client, &existing)))
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let Ok(results) = job.await else {
                return;
            };
            this.update(cx, |dialog, cx| {
                for (client, report) in results {
                    // Never clobber a client report that was manually browsed while initial scan ran.
                    if dialog.scan_gen == current_gen {
                        dialog
                            .client_reports
                            .insert(client, ClientScanCache { report });
                    } else {
                        dialog
                            .client_reports
                            .entry(client)
                            .or_insert(ClientScanCache { report });
                    }
                }
                // Only update the visible rows if this scan wasn't superseded by user action.
                if dialog.scan_gen == current_gen {
                    dialog.scanning = false;
                    if dialog.tab == ImportTab::Client {
                        if !dialog.user_interacted
                            && let Some(first_with_data) = ClientKind::ALL.into_iter().find(|c| {
                                dialog
                                    .client_reports
                                    .get(c)
                                    .is_some_and(|r| !r.report.candidates.is_empty())
                            })
                        {
                            dialog.client = first_with_data;
                        }
                        dialog.load_cached_client(dialog.client);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn select_client(&mut self, client: ClientKind, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.user_interacted = true;
        self.client = client;
        self.status = None;
        self.load_cached_client(client);
        cx.notify();
    }

    fn load_cached_client(&mut self, client: ClientKind) {
        if let Some(cached) = self.client_reports.get(&client) {
            let rows = cached
                .report
                .candidates
                .iter()
                .cloned()
                .map(CandidateRow::from_candidate)
                .collect();
            let skipped_summary = format_skipped_summary(&cached.report.skipped);
            let warnings = cached.report.warnings.clone();
            let scanned_paths = cached.report.scanned_paths.clone();
            self.rows = rows;
            self.skipped_summary = skipped_summary;
            self.warnings = warnings;
            self.scanned_paths = scanned_paths;
        } else {
            self.rows.clear();
            self.skipped_summary = None;
            self.warnings.clear();
            self.scanned_paths.clear();
        }
    }

    fn apply_report_clone(&mut self, report: &ScanReport) {
        self.rows = report
            .candidates
            .iter()
            .cloned()
            .map(CandidateRow::from_candidate)
            .collect();
        self.skipped_summary = format_skipped_summary(&report.skipped);
        self.warnings = report.warnings.clone();
        self.scanned_paths = report.scanned_paths.clone();
    }

    fn browse_client_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let client = self.client;
        let prompt = format!("Select {} file ({})", client.label(), client.file_hint());
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let path = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(path) = path else {
                return;
            };
            this.update(cx, |dialog, cx| {
                if dialog.tab != ImportTab::Client || dialog.saving {
                    return;
                }
                dialog.user_interacted = true;
                dialog.scan_gen += 1;
                let current_gen = dialog.scan_gen;
                dialog.scanning = true;
                dialog.status = None;
                let existing = dialog.existing.clone();
                let job = dialog
                    .runtime
                    .spawn_blocking(move || import_from_file(client, &path, &existing));
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let outcome = job.await;
                    this.update(cx, |dialog, cx| {
                        if dialog.scan_gen != current_gen || dialog.tab != ImportTab::Client {
                            return;
                        }
                        dialog.scanning = false;
                        match outcome {
                            Ok(Ok(report)) => {
                                dialog.apply_report_clone(&report);
                                dialog
                                    .client_reports
                                    .insert(client, ClientScanCache { report });
                            }
                            Ok(Err(err)) => {
                                dialog.status = Some(err);
                            }
                            Err(err) => {
                                dialog.status = Some(format!("Import scan failed: {err}"));
                            }
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            })
            .ok();
        })
        .detach();
    }

    fn choose_project_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Select project folder to scan".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let path = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(path) = path else {
                return;
            };
            this.update_in(cx, |dialog, window, cx| {
                if dialog.tab != ImportTab::Project || dialog.saving {
                    return;
                }
                let text = path.display().to_string();
                dialog
                    .folder_input
                    .update(cx, |s, cx| s.set_value(text, window, cx));
                if let Some(name) = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .and_then(|s| normalize_group(&s))
                {
                    dialog
                        .group_override
                        .update(cx, |s, cx| s.set_value(name, window, cx));
                }
                dialog.scan_project_folder(window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn scan_project_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let raw = self.folder_input.read(cx).value().trim().to_string();
        if raw.is_empty() {
            self.status = Some("Choose or enter a project folder path first.".into());
            cx.notify();
            return;
        }
        let root = PathBuf::from(&raw);
        let group_blank = self.group_override.read(cx).value().trim().is_empty();
        self.scan_gen += 1;
        let current_gen = self.scan_gen;
        self.scanning = true;
        self.status = None;
        let existing = self.existing.clone();
        let job = self
            .runtime
            .spawn_blocking(move || detect_project_connections(&root, &existing));
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = job.await;
            this.update_in(cx, |dialog, window, cx| {
                if dialog.scan_gen != current_gen || dialog.tab != ImportTab::Project {
                    return;
                }
                dialog.scanning = false;
                match outcome {
                    Ok(report) => {
                        if group_blank
                            && let Some(folder) = report
                                .scanned_paths
                                .first()
                                .and_then(|p| p.file_name())
                                .map(|n| n.to_string_lossy().into_owned())
                                .and_then(|s| normalize_group(&s))
                        {
                            dialog
                                .group_override
                                .update(cx, |s, cx| s.set_value(folder, window, cx));
                        }
                        dialog.apply_report_clone(&report);
                    }
                    Err(err) => {
                        dialog.status = Some(format!("Project scan failed: {err}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn selected_count(&self) -> usize {
        self.rows.iter().filter(|r| r.selected).count()
    }

    fn set_all_selected(&mut self, selected: bool, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        for row in &mut self.rows {
            row.selected = selected;
        }
        cx.notify();
    }

    fn toggle_row(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        if let Some(row) = self.rows.get_mut(idx) {
            row.selected = !row.selected;
            cx.notify();
        }
    }

    fn import_selected(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let group_override = normalize_group(self.group_override.read(cx).value().as_ref());
        let is_project = self.tab == ImportTab::Project;
        let batch: Vec<_> = self
            .rows
            .iter()
            .filter(|r| r.selected)
            .map(|r| {
                let mut cfg = r.candidate.config.clone();
                if is_project {
                    cfg.group = group_override.clone();
                } else if let Some(ref g) = group_override {
                    cfg.group = Some(g.clone());
                }
                (cfg, r.candidate.secrets.clone())
            })
            .collect();
        if batch.is_empty() {
            return;
        }

        self.saving = true;
        self.status = None;
        let store = self.store.clone();
        let job = self
            .runtime
            .spawn_blocking(move || store.save_batch(batch));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = job.await;
            this.update(cx, |dialog, cx| {
                dialog.saving = false;
                match outcome {
                    Ok(Ok(saved)) => {
                        cx.emit(ConnectionImportEvent::Imported(saved));
                    }
                    Ok(Err(err)) => {
                        dialog.status = Some(format!("Could not save connections: {err}"));
                    }
                    Err(err) => {
                        dialog.status = Some(format!("Import task failed: {err}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

fn format_skipped_summary(skipped: &[manta_app::connection_import::SkippedEntry]) -> Option<String> {
    if skipped.is_empty() {
        return None;
    }
    let count = skipped.len();
    let sample: Vec<&str> = skipped.iter().take(3).map(|s| s.name.as_str()).collect();
    let more = if count > 3 {
        format!(", +{} more", count - 3)
    } else {
        String::new()
    };
    Some(format!(
        "Skipped {count} unsupported or incomplete {} ({}{more})",
        if count == 1 { "entry" } else { "entries" },
        sample.join(", ")
    ))
}

fn target_summary(cfg: &ConnectionConfig) -> String {
    if cfg.engine == EngineKind::Sqlite {
        return cfg
            .file_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "SQLite".into());
    }
    let host = cfg.host.as_deref().unwrap_or("localhost");
    let port = cfg
        .port
        .map(|p| format!(":{p}"))
        .unwrap_or_default();
    let db = cfg
        .default_database
        .as_deref()
        .map(|d| format!("/{d}"))
        .unwrap_or_default();
    format!("{host}{port}{db}")
}

impl Render for ImportConnectionsDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let selected = self.selected_count();
        let tab_idx = match self.tab {
            ImportTab::Client => 0,
            ImportTab::Project => 1,
        };
        let import_label: SharedString = if selected == 1 {
            "Import 1 connection".into()
        } else {
            format!("Import {selected} connections").into()
        };

        let backdrop_bg = with_alpha(p.bg, 0.65);

        let body_controls: AnyElement = match self.tab {
            ImportTab::Client => {
                let path_note = if self.scanning {
                    "Scanning default client locations…".to_string()
                } else if self.scanned_paths.is_empty() {
                    format!(
                        "No default {} file found on this machine — browse to import an export ({}).",
                        self.client.label(),
                        self.client.file_hint()
                    )
                } else {
                    format!(
                        "Source: {}",
                        self.scanned_paths
                            .iter()
                            .map(|p| p.display().to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1p5()
                            .children(ClientKind::ALL.into_iter().map(|kind| {
                                let active = self.client == kind;
                                let count = self
                                    .client_reports
                                    .get(&kind)
                                    .map(|r| r.report.candidates.len())
                                    .unwrap_or(0);
                                let label = if count > 0 {
                                    format!("{} ({count})", kind.label())
                                } else {
                                    kind.label().to_string()
                                };
                                Button::new(SharedString::from(format!("client-{kind:?}")))
                                    .label(label)
                                    .xsmall()
                                    .ghost()
                                    .selected(active)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.select_client(kind, cx)
                                    }))
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child(path_note),
                            )
                            .child(
                                ghost_button(
                                    "browse-client-file",
                                    "Browse file…",
                                    Some(IconName::FolderOpen),
                                )
                                .disabled(self.saving)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.browse_client_file(window, cx)
                                })),
                            ),
                    )
                    .into_any_element()
            }
            ImportTab::Project => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.folder_input).small()),
                        )
                        .child(
                            ghost_button(
                                "choose-project-folder",
                                "Choose folder…",
                                Some(IconName::FolderOpen),
                            )
                            .disabled(self.saving)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.choose_project_folder(window, cx)
                            })),
                        )
                        .child(
                            primary_button("scan-project-folder", "Scan", Some(IconName::FolderSearch))
                                .loading(self.scanning)
                                .disabled(self.saving)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.scan_project_folder(window, cx)
                                })),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(
                            "Scans .env*, docker-compose*.yml, prisma/schema.prisma, config/database.yml, and SQLite files.",
                        ),
                )
                .into_any_element(),
        };

        let list_view: AnyElement = if self.scanning {
            div()
                .h(px(LIST_HEIGHT))
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(rgb(p.muted))
                .child("Scanning…")
                .into_any_element()
        } else if self.rows.is_empty() {
            let empty_msg = match self.tab {
                ImportTab::Client => format!(
                    "No importable connections found for {}.",
                    self.client.label()
                ),
                ImportTab::Project => {
                    if self.scanned_paths.is_empty() {
                        "Choose a project folder to detect local database configs.".into()
                    } else {
                        "No supported database configurations detected in this folder.".into()
                    }
                }
            };
            div()
                .h(px(LIST_HEIGHT))
                .flex()
                .items_center()
                .justify_center()
                .px_4()
                .text_xs()
                .text_color(rgb(p.muted))
                .child(empty_msg)
                .into_any_element()
        } else {
            div()
                .id("import-candidates-list")
                .h(px(LIST_HEIGHT))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_1()
                .children(self.rows.iter().enumerate().map(|(idx, row)| {
                    let cfg = &row.candidate.config;
                    let checked = row.selected;
                    let summary = target_summary(cfg);
                    let source = row.candidate.source_label.clone();
                    let needs_pw = row.candidate.needs_password;
                    let exists = row.candidate.already_exists;
                    let group_label = cfg.group.clone();
                    div()
                        .id(SharedString::from(format!("cand-row-{idx}")))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2p5()
                        .py_1p5()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(rgb(if checked { p.accent } else { p.border }))
                        .bg(rgb(if checked {
                            composite(p.accent, 0.08, p.panel)
                        } else {
                            p.panel
                        }))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toggle_row(idx, cx)
                        }))
                        .child(
                            div()
                                .size(px(15.))
                                .flex_none()
                                .rounded(px(4.))
                                .border_1()
                                .border_color(rgb(if checked { p.accent } else { p.border }))
                                .when(checked, |d| d.bg(rgb(p.accent)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(checked, |d| {
                                    d.child(
                                        Icon::new(IconName::Check)
                                            .size(px(11.))
                                            .text_color(rgb(p.bg)),
                                    )
                                }),
                        )
                        .child(engine_badge(cfg.engine, px(18.), cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .truncate()
                                                .child(cfg.name.clone()),
                                        )
                                        .child(env_dot(cfg.env_tag, cx).flex_none()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(p.muted))
                                        .truncate()
                                        .child(summary),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_1()
                                .when_some(group_label, |d, grp| {
                                    d.child(pill(grp, None, p.muted, rgb(p.hover)))
                                })
                                .when(needs_pw, |d| {
                                    d.child(pill(
                                        "Needs password",
                                        None,
                                        p.warning,
                                        rgb(composite(p.warning, ACCESS_PILL_ALPHA, p.panel)),
                                    ))
                                })
                                .when(exists, |d| {
                                    d.child(pill("Already saved", None, p.muted, rgb(p.hover)))
                                })
                                .child(pill(source, None, p.muted, rgb(p.hover))),
                        )
                }))
                .into_any_element()
        };

        swallow_app_shortcuts(
            div()
                .id("import-connections-backdrop")
                .track_focus(&self.focus)
                .focus_trap("import-connections-dialog", &self.focus)
                .on_action(cx.listener(|this, _: &CloseOverlay, _, cx| this.cancel(cx)))
                .on_action(cx.listener(|this, _: &Escape, _, cx| this.cancel(cx)))
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .bg(backdrop_bg)
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| this.cancel(cx)),
                ),
        )
        .child(
            div()
                .id("import-connections-panel")
                .w(px(WIDTH))
                .max_w_full()
                .rounded(px(12.))
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.popover))
                .shadow_lg()
                .text_color(rgb(p.text))
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                // Header
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .h(px(42.))
                        .pl_4()
                        .pr_2()
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .child(
                            Icon::new(IconName::Import)
                                .size(px(15.))
                                .text_color(rgb(p.accent)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Import & Detect Connections"),
                        )
                        .child(
                            icon_button("close-import-connections", IconName::Close, "Close")
                                .disabled(self.saving)
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx)),
                                ),
                        ),
                )
                // Mode tabs
                .child(
                    div()
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .child(
                            TabBar::new("import-conn-tabs")
                                .underline()
                                .small()
                                .px_4()
                                .selected_index(tab_idx)
                                .child(Tab::new().label("From Database Client"))
                                .child(Tab::new().label("Detect from Project"))
                                .on_click(cx.listener(|this, index: &usize, window, cx| {
                                    let tab = if *index == 1 {
                                        ImportTab::Project
                                    } else {
                                        ImportTab::Client
                                    };
                                    this.switch_tab(tab, window, cx);
                                })),
                        ),
                )
                // Body
                .child(
                    div()
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(body_controls)
                        .when(!self.rows.is_empty(), |d| {
                            d.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(p.muted))
                                            .child(format!(
                                                "{} found · {} selected",
                                                self.rows.len(),
                                                selected
                                            )),
                                    )
                                    .child(div().flex_1())
                                    .child(
                                        ghost_button("import-select-all", "Select all", None)
                                            .xsmall()
                                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                                this.set_all_selected(true, cx)
                                            })),
                                    )
                                    .child(
                                        ghost_button("import-select-none", "Select none", None)
                                            .xsmall()
                                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                                this.set_all_selected(false, cx)
                                            })),
                                    ),
                            )
                        })
                        .child(
                            div()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(rgb(p.border))
                                .bg(rgb(p.sidebar))
                                .p_2()
                                .child(list_view),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(p.muted))
                                        .child("Group:"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(&self.group_override).small()),
                                ),
                        )
                        .when_some(self.skipped_summary.clone(), |d, summary| {
                            d.child(div().text_xs().text_color(rgb(p.muted)).child(summary))
                        })
                        .when(!self.warnings.is_empty(), |d| {
                            d.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .children(self.warnings.iter().take(3).cloned().map(|w| {
                                        div().text_xs().text_color(rgb(p.warning)).child(w)
                                    })),
                            )
                        }),
                )
                // Footer
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_4()
                        .py_2p5()
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(rgb(p.danger))
                                .children(self.status.clone()),
                        )
                        .child(
                            ghost_button("cancel-import-connections", "Cancel", None)
                                .disabled(self.saving)
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx)),
                                ),
                        )
                        .child(
                            primary_button("confirm-import-connections", import_label, None)
                                .loading(self.saving)
                                .disabled(selected == 0 || self.scanning || self.saving)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.import_selected(cx)
                                })),
                        ),
                ),
        )
    }
}
