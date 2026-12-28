//! Unified Backup & Restore modal dialog for PostgreSQL, MySQL, MariaDB, SQLite, DuckDB,
//! MongoDB, Redis, Valkey, KeyDB and Dragonfly.
//! Reuses each connection's saved SSH tunnel, TLS configuration, and keyring credentials.

use manta_app::i18n::{mark, tr};
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use manta_app::ui::button::{ButtonSize, MantaButton};
use chrono::Utc;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use manta_app::ui::switch::MantaSwitch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::backup::run::{BackupContext, run_backup, run_restore};
use manta_app::backup::tools::{ToolInfo, ToolKind, detect_tool};
use manta_app::backup::{
    BackupError, BackupFormat, BackupOptions, BackupProgress, BackupStrategy, BackupSummary,
    RestoreFileProbe, RestoreFormat, RestoreOptions, RestoreSummary, backup_dialect,
    default_backup_filename, format_bytes, probe_restore_file, rewrite_extension,
};
use manta_app::grid::{object_ref, thousands};
use manta_app::keyvalue::backup::{FileInfo, check_file, file_notice, server_time};
use manta_app::ui::chrome::{ModalKind, TypeStyleExt as _, modal_shell, modal_spec};
use manta_app::ui::components::{
    ACCESS_PILL_ALPHA, composite, danger_button, engine_badge, env_dot, ghost_button, pill,
    primary_button,
};
use manta_app::ui::theme_runtime::{
    current_ui_prefs, mono_font, mono_font_size, palette, save_ui_prefs, with_alpha,
};
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_core::connection::{AccessMode, ConnectionConfig, EnvTag, WorktreeKey};
use manta_core::driver::{DataModel, DriverProvider as _};
use manta_core::engine_spec::ConnectionFormKind;
use manta_drivers::manager::ConnectionManager;
use manta_drivers::ssh::SshTunnelManager;
use manta_drivers::store::ConnectionStore;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;

use crate::views::keyvalue_delete::fact_row;

const POLL_INTERVAL: Duration = Duration::from_millis(150);
const CANCELLED: &str = mark("Operation cancelled. No partial backup file was kept.");

/// Which tab the Backup & Restore modal opens on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupRestoreTab {
    Backup,
    Restore,
}

/// Events emitted by [`BackupRestoreDialog`] to the shell.
pub enum BackupRestoreEvent {
    BackupFinished,
    /// Of a key-value database also when the restore failed or was cancelled.
    RestoreFinished { worktree: WorktreeKey, connection: Box<ConnectionConfig> },
    Closed,
}

impl EventEmitter<BackupRestoreEvent> for BackupRestoreDialog {}

/// Services needed by [`BackupRestoreDialog`] to run backups, restores, and table loading.
pub struct BackupDialogServices {
    pub store: Arc<ConnectionStore>,
    pub manager: Arc<ConnectionManager>,
    pub ssh: Arc<SshTunnelManager>,
    pub data_dir: PathBuf,
    pub runtime: Handle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TableScope {
    All,
    Selected,
}

enum RunOutcome {
    BackupDone(BackupSummary),
    RestoreDone(RestoreSummary),
    Failed(String),
    Cancelled(String),
}

enum ToolStatus {
    BuiltIn(&'static str),
    Checking,
    Ready(ToolInfo),
    Missing { tool: String, hint: String },
}

pub struct BackupRestoreDialog {
    worktree: WorktreeKey,
    conn: ConnectionConfig,
    services: BackupDialogServices,
    tab: BackupRestoreTab,
    /// Backup options & UI inputs.
    backup_opts: BackupOptions,
    output_input: Entity<InputState>,
    table_scope: TableScope,
    available_tables: Vec<String>,
    selected_tables: HashSet<String>,
    loading_tables: bool,
    /// Restore options & UI inputs.
    restore_opts: RestoreOptions,
    input_file: Entity<InputState>,
    restore_probe: Option<Result<RestoreFileProbe, String>>,
    /// Of a key-value backup, once the whole file is checked.
    kv_file: Option<FileInfo>,
    kv_check: Option<AbortHandle>,
    /// The engine of the connection until the server has told its name.
    server_name: String,
    /// Of a key-value database, if it is known.
    server_version: String,
    prod_confirm: Entity<InputState>,
    /// Tool detection & optional custom path.
    show_custom_tool: bool,
    custom_tool_input: Entity<InputState>,
    last_tool_kind: Option<ToolKind>,
    tool_status: ToolStatus,
    tool_gen: u64,
    probe_gen: u64,
    /// Running state, live progress, cancel flag, and poll task.
    running: bool,
    started_at: Option<Instant>,
    progress: BackupProgress,
    cancel: Arc<AtomicBool>,
    _poll_task: Option<Task<()>>,
    outcome: Option<RunOutcome>,
    status_error: Option<String>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Drop for BackupRestoreDialog {
    fn drop(&mut self) {
        // Never leave a background pg_dump/mysqldump/psql/mysql process orphaned if the window closes.
        self.cancel.store(true, Ordering::Relaxed);
        self.stop_kv_check();
    }
}

impl BackupRestoreDialog {
    pub fn new(
        tab: BackupRestoreTab,
        worktree: WorktreeKey,
        conn: ConnectionConfig,
        available_tables: Vec<String>,
        services: BackupDialogServices,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let backup_opts = BackupOptions::default_for(conn.engine);
        let default_dir = current_ui_prefs(cx)
            .backup_dir
            .filter(|d| d.is_dir())
            .or_else(dirs::download_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let default_file = default_dir.join(default_backup_filename(
            &worktree.database,
            backup_opts.format,
        ));
        let default_file_str = default_file.display().to_string();

        let output_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(format!("/path/to/backup.{}", backup_opts.format.extension()))
                .default_value(default_file_str)
        });
        let input_file = cx.new(|cx| {
            let formats = BackupFormat::formats_for(conn.engine).iter();
            let extensions: Vec<_> = formats.map(|f| format!(".{}", f.extension())).collect();
            InputState::new(window, cx)
                .placeholder(format!("/path/to/backup-file ({})", extensions.join(", ")))
        });
        let prod_confirm = cx.new(|cx| {
            InputState::new(window, cx).placeholder(trf!("Type {database} to confirm", database = worktree.database))
        });
        let custom_tool_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("/path/to/cli-binary (optional)"))
        });

        let sub_input = cx.subscribe_in(&input_file, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                this.reprobe_restore_file(window, cx);
            }
        });
        let sub_prod = cx.subscribe_in(&prod_confirm, window, |_, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let sub_tool = cx.subscribe_in(&custom_tool_input, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.refresh_tool_detection(cx);
            }
        });
        let sub_out = cx.subscribe_in(&output_input, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.status_error = None;
                cx.notify();
            }
        });

        let server_name = conn.engine.spec().label.into();
        let mut dialog = Self {
            worktree,
            conn,
            services,
            tab,
            backup_opts,
            output_input,
            table_scope: TableScope::All,
            available_tables,
            selected_tables: HashSet::new(),
            loading_tables: false,
            restore_opts: RestoreOptions::default(),
            input_file,
            restore_probe: None,
            kv_file: None,
            kv_check: None,
            server_name,
            server_version: String::new(),
            prod_confirm,
            show_custom_tool: false,
            custom_tool_input,
            last_tool_kind: None,
            tool_status: ToolStatus::Checking,
            tool_gen: 0,
            probe_gen: 0,
            running: false,
            started_at: None,
            progress: BackupProgress::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            _poll_task: None,
            outcome: None,
            status_error: None,
            focus: cx.focus_handle(),
            _subscriptions: vec![sub_input, sub_prod, sub_tool, sub_out],
        };
        dialog.last_tool_kind = dialog.required_tool_kind();
        dialog.refresh_tool_detection(cx);
        dialog.load_server_version(cx);
        dialog
    }

    fn is_key_value(&self) -> bool {
        let dialect = backup_dialect(self.conn.engine).as_supported();
        dialect.is_some_and(|d| d.strategy() == BackupStrategy::BuiltInKeyValue)
    }

    fn load_server_version(&self, cx: &mut Context<Self>) {
        if !self.is_key_value() {
            return;
        }
        let (manager, id) = (self.services.manager.clone(), self.conn.id.clone());
        let job = self
            .services
            .runtime
            .spawn(async move { manager.driver(&id).await?.kv_capabilities().await });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(capabilities)) = job.await {
                this.update(cx, |dialog, cx| {
                    dialog.server_name = capabilities.server_name;
                    dialog.server_version = capabilities.server_version;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn stop_kv_check(&mut self) {
        if let Some(check) = self.kv_check.take() {
            check.abort();
        }
    }

    /// Reads the whole key-value backup at `path`. A restore starts only after that.
    fn check_kv_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let probe_gen = self.probe_gen;
        let (manager, worktree) = (self.services.manager.clone(), self.worktree.clone());
        let job = self.services.runtime.spawn(async move {
            let now = match manager.driver(&worktree.connection_id).await {
                Ok(driver) => server_time(&*driver, &worktree.database).await.ok(),
                Err(_) => None,
            };
            let now = now.unwrap_or_else(|| Utc::now().timestamp_millis().cast_unsigned());
            check_file(&path, now, &BackupProgress::new(), &AtomicBool::new(false)).await
        });
        self.kv_check = Some(job.abort_handle());
        cx.spawn(async move |this, cx| {
            let checked = match job.await {
                Ok(checked) => checked.map_err(|e| e.to_string()),
                // Another file was chosen, or the dialog is closed.
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(trf!("The file could not be checked: {err}", err = e)),
            };
            this.update(cx, |dialog, cx| {
                if dialog.probe_gen != probe_gen {
                    return;
                }
                match checked {
                    Ok(file) => dialog.kv_file = Some(file.info),
                    Err(why) => dialog.restore_probe = Some(Err(why)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn targets_connection(&self, id: &str) -> bool {
        self.worktree.connection_id == id
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        cx.emit(BackupRestoreEvent::Closed);
    }

    fn switch_tab(&mut self, tab: BackupRestoreTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.running || self.tab == tab {
            return;
        }
        self.tab = tab;
        self.outcome = None;
        self.status_error = None;
        self.sync_custom_tool_for_kind(window, cx);
        self.refresh_tool_detection(cx);
        cx.notify();
    }

    /// Clears `custom_tool_input` whenever the required CLI tool changes (e.g., `pg_dump` ->
    /// `psql` or `psql` -> `pg_restore`) so a stale override path never invokes the wrong tool.
    fn sync_custom_tool_for_kind(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.required_tool_kind();
        if next != self.last_tool_kind {
            self.last_tool_kind = next;
            self.show_custom_tool = false;
            self.custom_tool_input
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    fn required_tool_kind(&self) -> Option<ToolKind> {
        let dialect = backup_dialect(self.conn.engine).as_supported()?;
        match self.tab {
            BackupRestoreTab::Backup => dialect.backup_tool(),
            BackupRestoreTab::Restore => {
                let probe = self.restore_probe.as_ref().and_then(|r| r.as_ref().ok());
                match dialect.restore_tools(probe) {
                    [only] => Some(*only),
                    // Multi-tool restore (e.g. Postgres before probing) checks all candidates in refresh_tool_detection.
                    _ => None,
                }
            }
        }
    }

    fn refresh_tool_detection(&mut self, cx: &mut Context<Self>) {
        let Some(dialect) = backup_dialect(self.conn.engine).as_supported() else {
            self.tool_status = ToolStatus::Missing {
                tool: "backup".into(),
                hint: trf!("Backup & Restore is not supported for {engine}.", engine = self.conn.engine.spec().label),
            };
            return;
        };
        if dialect.strategy().is_built_in() {
            self.tool_status = ToolStatus::BuiltIn(
                dialect
                    .built_in_engine_label()
                    .unwrap_or(tr("Built-in database engine (no external CLI required)")),
            );
            return;
        }
        self.tool_gen += 1;
        let current_gen = self.tool_gen;
        self.tool_status = ToolStatus::Checking;
        let engine = self.conn.engine;
        let custom_raw = self.custom_tool_input.read(cx).value().trim().to_string();
        let custom = (!custom_raw.is_empty()).then(|| PathBuf::from(custom_raw));

        // When Restore supports multiple candidate tools before a file is probed (e.g. Postgres
        // `psql` + `pg_restore`), probe each candidate cleanly.
        let probe = self.restore_probe.as_ref().and_then(|r| r.as_ref().ok());
        let restore_candidates = dialect.restore_tools(probe);
        if self.tab == BackupRestoreTab::Restore && restore_candidates.len() > 1 {
            let candidates: Vec<ToolKind> = restore_candidates.to_vec();
            let job = self.services.runtime.spawn_blocking(move || {
                candidates
                    .into_iter()
                    .map(|k| (k, detect_tool(engine, k, None)))
                    .collect::<Vec<_>>()
            });
            cx.spawn(async move |this, cx| {
                let found = job.await.unwrap_or_default();
                this.update(cx, |dialog, cx| {
                    if dialog.tool_gen != current_gen {
                        return;
                    }
                    dialog.tool_status = summarize_multi_tool_status(engine, &found);
                    cx.notify();
                })
                .ok();
            })
            .detach();
            return;
        }

        let Some(kind) = self.required_tool_kind() else {
            self.tool_status = ToolStatus::Missing {
                tool: "restore".into(),
                hint: tr("No restore CLI tool is registered for this engine.").into(),
            };
            return;
        };
        let job = self
            .services
            .runtime
            .spawn_blocking(move || detect_tool(engine, kind, custom.as_deref()));
        cx.spawn(async move |this, cx| {
            let found = job.await.ok().flatten();
            this.update(cx, |dialog, cx| {
                if dialog.tool_gen != current_gen {
                    return;
                }
                dialog.tool_status = match found {
                    Some(info) => ToolStatus::Ready(info),
                    None => ToolStatus::Missing {
                        tool: kind.display_name(engine).to_string(),
                        hint: kind.install_hint(engine).to_string(),
                    },
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn set_backup_format(&mut self, fmt: BackupFormat, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        self.backup_opts.format = fmt;
        let cur = self.output_input.read(cx).value().trim().to_string();
        if !cur.is_empty() {
            let rewritten = rewrite_extension(std::path::Path::new(&cur), fmt);
            let text = rewritten.display().to_string();
            self.output_input
                .update(cx, |s, cx| s.set_value(text, window, cx));
        }
        self.status_error = None;
        cx.notify();
    }

    fn pick_backup_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let cur = self.output_input.read(cx).value().trim().to_string();
        let cur_path = PathBuf::from(&cur);
        let dir = cur_path
            .parent()
            .filter(|d| d.is_dir())
            .map(PathBuf::from)
            .or_else(|| current_ui_prefs(cx).backup_dir.filter(|d| d.is_dir()))
            .or_else(dirs::download_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let suggested = default_backup_filename(&self.worktree.database, self.backup_opts.format);
        let rx = cx.prompt_for_new_path(&dir, Some(&suggested));
        cx.spawn_in(window, async move |this, cx| {
            let chosen = match rx.await {
                Ok(Ok(Some(path))) => Some(path),
                _ => None,
            };
            let Some(path) = chosen else {
                return;
            };
            this.update_in(cx, |dialog, window, cx| {
                if dialog.running {
                    return;
                }
                if let Some(parent) = path.parent().filter(|d| d.is_dir()) {
                    let parent = parent.to_path_buf();
                    save_ui_prefs(cx, |prefs| prefs.backup_dir = Some(parent));
                }
                let text = path.display().to_string();
                dialog
                    .output_input
                    .update(cx, |s, cx| s.set_value(text, window, cx));
                dialog.status_error = None;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn pick_restore_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("Select backup file to restore").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let chosen = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(path) = chosen else {
                return;
            };
            this.update_in(cx, |dialog, window, cx| {
                if dialog.running {
                    return;
                }
                if let Some(parent) = path.parent().filter(|d| d.is_dir()) {
                    let parent = parent.to_path_buf();
                    save_ui_prefs(cx, |prefs| prefs.backup_dir = Some(parent));
                }
                let text = path.display().to_string();
                dialog
                    .input_file
                    .update(cx, |s, cx| s.set_value(text, window, cx));
                dialog.reprobe_restore_file(window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn pick_custom_tool(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("Select database CLI binary").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let chosen = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(path) = chosen else {
                return;
            };
            this.update_in(cx, |dialog, window, cx| {
                if dialog.running {
                    return;
                }
                let text = path.display().to_string();
                dialog
                    .custom_tool_input
                    .update(cx, |s, cx| s.set_value(text, window, cx));
                dialog.refresh_tool_detection(cx);
            })
            .ok();
        })
        .detach();
    }

    fn reprobe_restore_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.input_file.read(cx).value().trim().to_string();
        self.probe_gen += 1;
        let current_gen = self.probe_gen;
        self.stop_kv_check();
        self.kv_file = None;
        if raw.is_empty() {
            self.restore_probe = None;
            self.restore_opts.source_database = None;
            self.sync_custom_tool_for_kind(window, cx);
            self.refresh_tool_detection(cx);
            cx.notify();
            return;
        }
        let path = PathBuf::from(&raw);
        let engine = self.conn.engine;
        let job = self
            .services
            .runtime
            .spawn_blocking(move || probe_restore_file(&path, engine));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(probe) = job.await else {
                return;
            };
            this.update_in(cx, |dialog, window, cx| {
                if dialog.probe_gen != current_gen || dialog.running {
                    return;
                }
                dialog.restore_opts.source_database = match &probe {
                    Ok(p) if p.source_databases.len() == 1 => Some(p.source_databases[0].clone()),
                    Ok(p) if p.source_databases.len() > 1 => p
                        .source_databases
                        .contains(&dialog.worktree.database)
                        .then(|| dialog.worktree.database.clone()),
                    _ => None,
                };
                if let Ok(file) = &probe
                    && file.format == RestoreFormat::KeyValueDump
                {
                    dialog.check_kv_file(file.path.clone(), cx);
                }
                dialog.restore_probe = Some(probe);
                dialog.status_error = None;
                dialog.sync_custom_tool_for_kind(window, cx);
                dialog.refresh_tool_detection(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn load_tables_on_demand(&mut self, cx: &mut Context<Self>) {
        if self.loading_tables || self.running {
            return;
        }
        self.loading_tables = true;
        let manager = self.services.manager.clone();
        let conn_id = self.worktree.connection_id.clone();
        let db = self.worktree.database.clone();
        let engine = self.conn.engine;
        let job = self.services.runtime.spawn(async move {
            let driver = manager.driver(&conn_id).await?;
            let schema = driver.get_schema(&db, None).await?;
            let mut tables: Vec<String> = schema
                .objects
                .into_iter()
                .filter(|o| {
                    o.kind.eq_ignore_ascii_case("table")
                        || o.kind.eq_ignore_ascii_case("collection")
                })
                .map(|t| object_ref(engine, t.schema.as_deref(), &t.name))
                .collect();
            tables.sort();
            Ok::<_, manta_core::MantaError>(tables)
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |dialog, cx| {
                dialog.loading_tables = false;
                match res {
                    Ok(Ok(tables)) => dialog.available_tables = tables,
                    Ok(Err(err)) => {
                        dialog.status_error = Some(trf!("Could not load tables: {err}", err = err));
                    }
                    Err(err) => {
                        dialog.status_error = Some(trf!("Table load failed: {err}", err = err));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn spawn_poll_loop(&mut self, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let keep_going = this
                    .update(cx, |dialog, cx| {
                        cx.notify();
                        dialog.running
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        });
        self._poll_task = Some(task);
    }

    fn start_backup(&mut self, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let raw_path = self.output_input.read(cx).value().trim().to_string();
        if raw_path.is_empty() {
            self.status_error = Some(tr("Choose an output file path first.").into());
            cx.notify();
            return;
        }
        if !self.backup_opts.format.is_single_file_snapshot()
            && !self.backup_opts.include_schema
            && !self.backup_opts.include_data
        {
            self.status_error =
                Some(tr("Enable at least one of Include schema or Include data.").into());
            cx.notify();
            return;
        }
        if !self.backup_opts.format.is_single_file_snapshot()
            && self.table_scope == TableScope::Selected
            && self.selected_tables.is_empty()
        {
            let text = if self.conn.engine.spec().data_model == DataModel::Document {
                tr("Select at least one collection to back up.")
            } else {
                tr("Select at least one table to back up.")
            };
            self.status_error = Some(text.into());
            cx.notify();
            return;
        }

        let mut opts = self.backup_opts.clone();
        if !self.backup_opts.format.is_single_file_snapshot()
            && self.table_scope == TableScope::Selected
        {
            let mut list: Vec<String> = self.selected_tables.iter().cloned().collect();
            list.sort();
            let mut excluded: Vec<String> = self
                .available_tables
                .iter()
                .filter(|t| !self.selected_tables.contains(*t))
                .cloned()
                .collect();
            excluded.sort();
            opts.tables = list;
            opts.exclude_tables = excluded;
        } else {
            opts.tables = Vec::new();
            opts.exclude_tables = Vec::new();
        }
        let custom_tool = self.custom_tool_input.read(cx).value().trim().to_string();
        opts.custom_tool_path = (!custom_tool.is_empty()).then(|| PathBuf::from(custom_tool));

        let out_path = PathBuf::from(&raw_path);
        if let Some(parent) = out_path.parent().filter(|d| d.is_dir()) {
            let parent = parent.to_path_buf();
            save_ui_prefs(cx, |prefs| prefs.backup_dir = Some(parent));
        }

        self.running = true;
        self.started_at = Some(Instant::now());
        self.outcome = None;
        self.status_error = None;
        self.progress = BackupProgress::new();
        self.cancel = Arc::new(AtomicBool::new(false));
        self.spawn_poll_loop(cx);

        let ctx = BackupContext {
            worktree: self.worktree.clone(),
            store: self.services.store.clone(),
            manager: self.services.manager.clone(),
            ssh: self.services.ssh.clone(),
            data_dir: self.services.data_dir.clone(),
            progress: self.progress.clone(),
            cancel: self.cancel.clone(),
            connection: self.conn.clone(),
        };
        let job = self
            .services
            .runtime
            .spawn(async move { run_backup(ctx, out_path, opts).await });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |dialog, cx| {
                dialog.running = false;
                dialog._poll_task = None;
                match res {
                    Ok(Ok(summary)) => {
                        dialog.outcome = Some(RunOutcome::BackupDone(summary));
                        cx.emit(BackupRestoreEvent::BackupFinished);
                    }
                    Ok(Err(BackupError::Cancelled)) => {
                        dialog.outcome = Some(RunOutcome::Cancelled(tr(CANCELLED).into()));
                    }
                    Ok(Err(BackupError::Incomplete { cancelled: true, message })) => {
                        dialog.outcome = Some(RunOutcome::Cancelled(message));
                    }
                    Ok(Err(err)) => {
                        dialog.outcome = Some(RunOutcome::Failed(err.to_string()));
                    }
                    Err(err) => {
                        dialog.outcome = Some(RunOutcome::Failed(trf!("Backup task failed: {err}", err = err)));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn start_restore(&mut self, cx: &mut Context<Self>) {
        if self.running || self.conn.access_mode == AccessMode::ReadOnly {
            return;
        }
        let Some(Ok(probe)) = &self.restore_probe else {
            self.status_error = Some(tr("Select a valid backup file to restore.").into());
            cx.notify();
            return;
        };
        if probe.format == RestoreFormat::KeyValueDump && self.kv_file.is_none() {
            return;
        }
        if probe.source_databases.len() > 1 && self.restore_opts.source_database.is_none() {
            self.status_error =
                Some(tr("Select a source database from the archive before restoring.").into());
            cx.notify();
            return;
        }
        if self.conn.env_tag == EnvTag::Prod
            && self.prod_confirm.read(cx).value().trim() != self.worktree.database
        {
            self.status_error = Some(trf!("Type '{database}' to confirm restoring this production database.", database = self.worktree.database));
            cx.notify();
            return;
        }

        let in_path = PathBuf::from(self.input_file.read(cx).value().trim());
        let mut opts = self.restore_opts.clone();
        let custom_tool = self.custom_tool_input.read(cx).value().trim().to_string();
        opts.custom_tool_path = (!custom_tool.is_empty()).then(|| PathBuf::from(custom_tool));

        self.running = true;
        self.started_at = Some(Instant::now());
        self.outcome = None;
        self.status_error = None;
        self.progress = BackupProgress::new();
        self.cancel = Arc::new(AtomicBool::new(false));
        self.spawn_poll_loop(cx);

        let worktree = self.worktree.clone();
        let ctx = BackupContext {
            worktree: worktree.clone(),
            store: self.services.store.clone(),
            manager: self.services.manager.clone(),
            ssh: self.services.ssh.clone(),
            data_dir: self.services.data_dir.clone(),
            progress: self.progress.clone(),
            cancel: self.cancel.clone(),
            connection: self.conn.clone(),
        };
        let job = self
            .services
            .runtime
            .spawn(async move { run_restore(ctx, in_path, opts).await });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |dialog, cx| {
                dialog.running = false;
                dialog._poll_task = None;
                match res {
                    Ok(Ok(summary)) => {
                        dialog.outcome = Some(RunOutcome::RestoreDone(summary));
                    }
                    Ok(Err(BackupError::Cancelled)) => {
                        dialog.outcome = Some(RunOutcome::Cancelled(tr(CANCELLED).into()));
                    }
                    Ok(Err(BackupError::Incomplete { cancelled: true, message })) => {
                        dialog.outcome = Some(RunOutcome::Cancelled(message));
                    }
                    Ok(Err(err)) => {
                        dialog.outcome = Some(RunOutcome::Failed(err.to_string()));
                    }
                    Err(err) => {
                        let mut text = trf!("Restore task failed: {err}", err = err);
                        if dialog.is_key_value() {
                            text = format!("{text}. {}", tr("It may have deleted or restored keys before."));
                        }
                        dialog.outcome = Some(RunOutcome::Failed(text));
                    }
                }
                // A restore of keys that did not finish leaves what it has written.
                let done = matches!(dialog.outcome, Some(RunOutcome::RestoreDone(_)));
                if done || dialog.is_key_value() {
                    let connection = Box::new(dialog.conn.clone());
                    cx.emit(BackupRestoreEvent::RestoreFinished { worktree, connection });
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn cancel_running(&mut self, cx: &mut Context<Self>) {
        if self.running {
            self.cancel.store(true, Ordering::Relaxed);
            self.progress.push_log(tr("Cancelling operation…"), &[]);
            cx.notify();
        }
    }

    fn can_start_backup(&self, cx: &App) -> bool {
        if self.running {
            return false;
        }
        if matches!(self.tool_status, ToolStatus::Missing { .. } | ToolStatus::Checking) {
            return false;
        }
        if self.output_input.read(cx).value().trim().is_empty() {
            return false;
        }
        if !self.backup_opts.format.is_single_file_snapshot()
            && !self.backup_opts.include_schema
            && !self.backup_opts.include_data
        {
            return false;
        }
        if !self.backup_opts.format.is_single_file_snapshot()
            && self.table_scope == TableScope::Selected
            && self.selected_tables.is_empty()
        {
            return false;
        }
        true
    }

    fn can_start_restore(&self, cx: &App) -> bool {
        if self.running || self.conn.access_mode == AccessMode::ReadOnly {
            return false;
        }
        if matches!(self.tool_status, ToolStatus::Missing { .. } | ToolStatus::Checking) {
            return false;
        }
        let Some(Ok(probe)) = &self.restore_probe else {
            return false;
        };
        if probe.source_databases.len() > 1 && self.restore_opts.source_database.is_none() {
            return false;
        }
        if probe.format == RestoreFormat::KeyValueDump && self.kv_file.is_none() {
            return false;
        }
        if self.conn.env_tag == EnvTag::Prod
            && self.prod_confirm.read(cx).value().trim() != self.worktree.database
        {
            return false;
        }
        true
    }
}

impl Render for BackupRestoreDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::BackupRestore, self.running, false);
        let tab_idx = match self.tab {
            BackupRestoreTab::Backup => 0,
            BackupRestoreTab::Restore => 1,
        };
        let dialect = backup_dialect(self.conn.engine).as_supported();
        let read_only = self.conn.access_mode == AccessMode::ReadOnly;

        let target_subtitle = if self.conn.engine.spec().form_kind == ConnectionFormKind::File {
            self.conn
                .file_path
                .as_ref()
                .map(|fp| format!("· {}", fp.display()))
                .unwrap_or_else(|| format!("· {}", self.worktree.database))
        } else {
            format!("· {}", self.worktree.database)
        };

        // Tool status banner
        let tool_strip = match &self.tool_status {
            ToolStatus::BuiltIn(label) => div()
                .flex()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1p5()
                .corner_md()
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.panel))
                .child(div().size(px(7.)).rounded_full().bg(rgb(p.success)))
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.text))
                        .child(*label),
                ),
            ToolStatus::Checking => div()
                .px_2p5()
                .py_1p5()
                .corner_md()
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.panel))
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child(tr("Detecting database CLI tool…")),
            ToolStatus::Ready(info) => {
                let ver = info
                    .version_line
                    .clone()
                    .unwrap_or_else(|| info.path.display().to_string());
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py_1p5()
                    .corner_md()
                    .border_1()
                    .border_color(rgb(p.border))
                    .bg(rgb(p.panel))
                    .child(div().size(px(7.)).rounded_full().bg(rgb(p.success)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .type_role(TypeRole::Secondary)
                            .font_family(mono_font(cx))
                            .text_color(rgb(p.text))
                            .child(ver),
                    )
                    .child(
                        ghost_button("toggle-custom-tool", tr("Custom path…"), None)
                            .disabled(self.running)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.show_custom_tool = !this.show_custom_tool;
                                cx.notify();
                            })),
                    )
            }
            ToolStatus::Missing { tool, hint } => div()
                .flex()
                .flex_col()
                .gap_1()
                .px_2p5()
                .py_2()
                .corner_md()
                .border_1()
                .border_color(with_alpha(p.warning, 0.45))
                .bg(rgb(composite(p.warning, ACCESS_PILL_ALPHA, p.panel)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .size(px(13.))
                                .text_color(rgb(p.warning)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .type_role(TypeRole::Body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.warning))
                                .child(trf!("'{tool}' was not found on PATH", tool = tool)),
                        )
                        .child(
                            ghost_button("set-custom-tool-missing", tr("Set path…"), None)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.show_custom_tool = true;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.text))
                        .child(hint.clone()),
                ),
        };

        let custom_tool_row = self.show_custom_tool.then(|| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.custom_tool_input).manta_input(InputSize::Regular)),
                )
                .child(
                    ghost_button("browse-custom-tool", tr("Browse…"), Some(IconName::FolderOpen))
                        .disabled(self.running)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.pick_custom_tool(window, cx)
                        })),
                )
        });

        // Main body: running progress view OR tab form
        let body_content: AnyElement = if self.running {
            let bytes = format_bytes(self.progress.bytes());
            let keys = self.progress.keys_text();
            let keys = keys.map(|keys| format!("{keys} · ")).unwrap_or_default();
            let secs = self
                .started_at
                .map(|t| t.elapsed().as_secs_f32())
                .unwrap_or(0.0);
            let logs = self.progress.snapshot_logs();
            let heading = match self.tab {
                BackupRestoreTab::Backup => tr("Backing up database…"),
                BackupRestoreTab::Restore => tr("Restoring database…"),
            };
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .p_3()
                        .corner_md()
                        .border_1()
                        .border_color(with_alpha(p.accent, 0.45))
                        .bg(rgb(p.sidebar))
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .type_role(TypeRole::SectionTitle)
                                .child(heading),
                        )
                        .child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .font_family(mono_font(cx))
                                .text_color(rgb(p.muted))
                                .child(format!("{keys}{}", trf!("{size} processed · {secs} s elapsed", size = bytes, secs = format!("{secs:.1}")))),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .type_role(TypeRole::Body)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.muted))
                                .child(tr("Output log")),
                        )
                        .child(
                            div()
                                .id("backup-log-tail")
                                .h(px(160.))
                                .overflow_y_scroll()
                                .p_2p5()
                                .corner_md()
                                .border_1()
                                .border_color(rgb(p.border))
                                .bg(rgb(p.terminal_bg))
                                .font_family(mono_font(cx))
                                .text_size(px(mono_font_size(cx)))
                                .text_color(rgb(p.muted))
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .when(logs.is_empty(), |d| d.child(tr("Waiting for output…")))
                                .children(logs.into_iter().map(|line| div().child(line))),
                        ),
                )
                .into_any_element()
        } else {
            match self.tab {
                BackupRestoreTab::Backup => {
                    let formats = BackupFormat::formats_for(self.conn.engine);
                    let is_single_file_snapshot = self.backup_opts.format.is_single_file_snapshot();
                    let show_sql_opts = dialect.is_none_or(|d| d.supports_sql_dump_options());
                    let show_single_tx =
                        dialect.is_some_and(|d| d.supports_backup_single_transaction());
                    let show_routines = dialect.is_some_and(|d| d.supports_backup_routines());
                    let is_document = self.conn.engine.spec().data_model == DataModel::Document;
                    let obj_plural_cap = if is_document { tr("Collections") } else { tr("Tables") };
                    let scope = self.table_scope;
                    let selected_count = self.selected_tables.len();
                    let total_tables = self.available_tables.len();

                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(tool_strip)
                        .when_some(custom_tool_row, |d, row| d.child(row))
                        // Format selector
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .type_role(TypeRole::Body)
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(tr("File format")),
                                )
                                .child(div().flex().flex_wrap().gap_1p5().children(
                                    formats.iter().copied().map(|fmt| {
                                        let active = self.backup_opts.format == fmt;
                                        MantaButton::new(SharedString::from(format!("bk-fmt-{fmt:?}")))
                                            .label(fmt.label())
                                            .ghost()
                                            .selected(active)
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, window, cx| {
                                                    this.set_backup_format(fmt, window, cx)
                                                },
                                            ))
                                    }),
                                )),
                        )
                        // Output path
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .type_role(TypeRole::Body)
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(tr("Output file")),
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
                                                .child(
                                                    Input::new(&self.output_input)
                                                        .manta_input(InputSize::Regular),
                                                ),
                                        )
                                        .child(
                                            ghost_button(
                                                "backup-save-as",
                                                tr("Save as…"),
                                                Some(IconName::FolderOpen),
                                            )
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, window, cx| {
                                                    this.pick_backup_output(window, cx)
                                                },
                                            )),
                                        ),
                                ),
                        )
                        .when_some(dialect.and_then(|d| d.backup_note()), |d, note| {
                            d.child(
                                div()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.muted))
                                    .child(note),
                            )
                        })
                        // SQL / archive options (hidden for single-file binary database snapshots)
                        .when(!is_single_file_snapshot, |d| {
                            d.when(show_sql_opts, |d| {
                                d.child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap_3()
                                        .child(
                                            MantaSwitch::new("bk-schema")
                                                .checked(self.backup_opts.include_schema)
                                                .label(tr("Include schema (DDL)"))
                                                .on_click(cx.listener(|this, v: &bool, _, cx| {
                                                    this.backup_opts.include_schema = *v;
                                                    if !*v {
                                                        this.backup_opts.add_drop = false;
                                                    }
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            MantaSwitch::new("bk-data")
                                                .checked(self.backup_opts.include_data)
                                                .label(tr("Include data"))
                                                .on_click(cx.listener(|this, v: &bool, _, cx| {
                                                    this.backup_opts.include_data = *v;
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            MantaSwitch::new("bk-drop")
                                                .checked(self.backup_opts.add_drop)
                                                .disabled(!self.backup_opts.include_schema)
                                                .label(tr("Add DROP statements"))
                                                .on_click(cx.listener(|this, v: &bool, _, cx| {
                                                    this.backup_opts.add_drop = *v;
                                                    cx.notify();
                                                })),
                                        )
                                        .when(show_single_tx, |d| {
                                            d.child(
                                                MantaSwitch::new("bk-single-tx")
                                                    .checked(self.backup_opts.single_transaction)
                                                    .label(tr("Single transaction"))
                                                    .on_click(cx.listener(
                                                        |this, v: &bool, _, cx| {
                                                            this.backup_opts.single_transaction =
                                                                *v;
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                        })
                                        .when(show_routines, |d| {
                                            d.child(
                                                MantaSwitch::new("bk-routines")
                                                    .checked(self.backup_opts.include_routines)
                                                    .disabled(
                                                        !self.backup_opts.include_schema
                                                            || scope == TableScope::Selected,
                                                    )
                                                    .label(tr("Include routines"))
                                                    .on_click(cx.listener(
                                                        |this, v: &bool, _, cx| {
                                                            this.backup_opts.include_routines = *v;
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                        }),
                                )
                            })
                            // Table / collection scope selector
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .type_role(TypeRole::Body)
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(obj_plural_cap),
                                            )
                                            .child(
                                                MantaButton::new("scope-all-tables")
                                                    .label(if is_document { tr("All collections") } else { tr("All tables") })
                                                    .ghost()
                                                    .selected(scope == TableScope::All)
                                                    .on_click(cx.listener(
                                                        |this, _: &ClickEvent, _, cx| {
                                                            this.table_scope = TableScope::All;
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                            .child(
                                                MantaButton::new("scope-selected-tables")
                                                    .label(if total_tables > 0 {
                                                        trf!("Selected ({count}/{total})", count = selected_count, total = total_tables)
                                                    } else if is_document {
                                                        tr("Selected collections").to_string()
                                                    } else {
                                                        tr("Selected tables").to_string()
                                                    })
                                                    .ghost()
                                                    .selected(scope == TableScope::Selected)
                                                    .on_click(cx.listener(
                                                        |this, _: &ClickEvent, _, cx| {
                                                            this.table_scope = TableScope::Selected;
                                                            if this.available_tables.is_empty() {
                                                                this.load_tables_on_demand(cx);
                                                            }
                                                            cx.notify();
                                                        },
                                                    )),
                                            ),
                                    )
                                    .when(scope == TableScope::Selected, |d| {
                                        d.child(
                                            div()
                                                .id("backup-table-list")
                                                .max_h(px(110.))
                                                .overflow_y_scroll()
                                                .p_2()
                                                .corner_md()
                                                .border_1()
                                                .border_color(rgb(p.border))
                                                .bg(rgb(p.sidebar))
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .when(self.loading_tables, |d| {
                                                    d.child(
                                                        div()
                                                            .type_role(TypeRole::Secondary)
                                                            .text_color(rgb(p.muted))
                                                            .child(if is_document { tr("Loading collections…") } else { tr("Loading tables…") }),
                                                    )
                                                })
                                                .when(
                                                    !self.loading_tables
                                                        && self.available_tables.is_empty(),
                                                    |d| {
                                                        d.child(
                                                            div()
                                                                .flex()
                                                                .items_center()
                                                                .gap_2()
                                                                .child(
                                                                    div()
                                                                        .type_role(TypeRole::Secondary)
                                                                        .text_color(rgb(p.muted))
                                                                        .child(if is_document { tr("No collections loaded.") } else { tr("No tables loaded.") }),
                                                                )
                                                                .child(
                                                                    ghost_button(
                                                                        "reload-bk-tables",
                                                                        if is_document { tr("Load collections") } else { tr("Load tables") },
                                                                        Some(IconName::RefreshCw),
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        |this, _: &ClickEvent, _, cx| {
                                                                            this.load_tables_on_demand(cx)
                                                                        },
                                                                    )),
                                                                ),
                                                        )
                                                    },
                                                )
                                                .children(self.available_tables.iter().enumerate().map(
                                                    |(idx, name)| {
                                                        let checked =
                                                            self.selected_tables.contains(name);
                                                        let tbl = name.clone();
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "bk-tbl-{idx}"
                                                            )))
                                                            .flex()
                                                            .items_center()
                                                            .gap_2()
                                                            .px_1p5()
                                                            .py_0p5()
                                                            .corner_sm()
                                                            .cursor_pointer()
                                                            .hover(|s| s.bg(rgb(p.hover)))
                                                            .on_click(cx.listener(
                                                                move |this, _: &ClickEvent, _, cx| {
                                                                    if !this
                                                                        .selected_tables
                                                                        .remove(&tbl)
                                                                    {
                                                                        this.selected_tables
                                                                            .insert(tbl.clone());
                                                                    }
                                                                    cx.notify();
                                                                },
                                                            ))
                                                            .child(
                                                                div()
                                                                    .size(px(14.))
                                                                    .corner_sm()
                                                                    .border_1()
                                                                    .border_color(rgb(if checked {
                                                                        p.accent
                                                                    } else {
                                                                        p.border
                                                                    }))
                                                                    .when(checked, |d| {
                                                                        d.bg(rgb(p.accent))
                                                                    })
                                                                    .flex()
                                                                    .items_center()
                                                                    .justify_center()
                                                                    .when(checked, |d| {
                                                                        d.child(
                                                                            Icon::new(
                                                                                IconName::Check,
                                                                            )
                                                                            .size(px(10.))
                                                                            .text_color(rgb(p.bg)),
                                                                        )
                                                                    }),
                                                            )
                                                            .child(
                                                                div()
                                                                    .type_role(TypeRole::Body)
                                                                    .font_family(mono_font(cx))
                                                                    .truncate()
                                                                    .child(name.clone()),
                                                            )
                                                    },
                                                )),
                                        )
                                    }),
                            )
                        })
                        .into_any_element()
                }
                BackupRestoreTab::Restore => {
                    let probe_fmt = self
                        .restore_probe
                        .as_ref()
                        .and_then(|r| r.as_ref().ok())
                        .map(|p| p.format);
                    let clean_label =
                        probe_fmt.and_then(|f| dialect.and_then(|d| d.restore_clean_label(f)));
                    let show_stop = match probe_fmt {
                        Some(f) => dialect.is_none_or(|d| d.supports_restore_stop_on_error(f)),
                        None => dialect
                            .is_none_or(|d| d.supports_restore_stop_on_error(RestoreFormat::SqlPlain)),
                    };
                    let clean_note = dialect
                        .filter(|_| clean_label.is_some() && self.restore_opts.clean_before_restore)
                        .and_then(|d| d.restore_clean_note());
                    // After the delete there is nothing to replace.
                    let show_replace = probe_fmt.is_some()
                        && !self.restore_opts.clean_before_restore
                        && dialect.is_some_and(|d| d.supports_restore_replace());
                    let show_single = probe_fmt.is_some_and(|f| {
                        dialect.is_some_and(|d| d.supports_restore_single_transaction(f))
                    });

                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .when(read_only, |d| {
                            d.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .px_3()
                                    .py_2()
                                    .corner_md()
                                    .border_1()
                                    .border_color(with_alpha(p.danger, 0.45))
                                    .bg(rgb(composite(p.danger, ACCESS_PILL_ALPHA, p.panel)))
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.danger))
                                    .child(Icon::new(IconName::ShieldAlert).size(px(14.)))
                                    .child(
                                        tr("This connection is read-only. Change its access mode in Edit to allow restores."),
                                    ),
                            )
                        })
                        .child(tool_strip)
                        .when_some(custom_tool_row, |d, row| d.child(row))
                        // Input file row
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .type_role(TypeRole::Body)
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(tr("Backup file to restore")),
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
                                                .child(
                                                    Input::new(&self.input_file)
                                                        .manta_input(InputSize::Regular)
                                                        .disabled(read_only),
                                                ),
                                        )
                                        .child(
                                            ghost_button(
                                                "restore-choose-file",
                                                tr("Choose file…"),
                                                Some(IconName::FolderOpen),
                                            )
                                            .disabled(read_only)
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, window, cx| {
                                                    this.pick_restore_file(window, cx)
                                                },
                                            )),
                                        ),
                                )
                                .when_some(self.restore_probe.clone(), |d, res| match res {
                                    Ok(probe) => {
                                        let target_db = self.worktree.database.clone();
                                        let selected_src =
                                            self.restore_opts.source_database.clone();
                                        let multi_db = probe.source_databases.len() > 1;
                                        let single_src = (probe.source_databases.len() == 1)
                                            .then(|| probe.source_databases[0].clone());
                                        let active_src = selected_src.or(single_src);
                                        let remap_banner = active_src.as_deref().and_then(|src| {
                                            (src != target_db).then(|| {
                                                trf!("Remapping {source}.* → {target}.*", source = src, target = target_db)
                                            })
                                        });
                                        let src_dbs = probe.source_databases.clone();
                                        d.child(
                                            div()
                                                .type_role(TypeRole::Secondary)
                                                .text_color(rgb(p.success))
                                                .child(trf!("Detected: {format} · {size}", format = probe.format.label(), size = format_bytes(probe.file_size))),
                                        )
                                        .when(probe.format == RestoreFormat::KeyValueDump, |d| {
                                            d.child(self.render_kv_file(&p))
                                        })
                                        .when(multi_db, |d| {
                                            d.child(
                                                div()
                                                    .mt_1()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .type_role(TypeRole::Secondary)
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(p.text))
                                                            .child(tr("Source database in archive")),
                                                    )
                                                    .child(
                                                        div().flex().flex_wrap().gap_1p5().children(
                                                            src_dbs.into_iter().enumerate().map(
                                                                |(idx, db)| {
                                                                    let active = self
                                                                        .restore_opts
                                                                        .source_database
                                                                        .as_deref()
                                                                        == Some(db.as_str());
                                                                    let db_click = db.clone();
                                                                    MantaButton::new(
                                                                        SharedString::from(
                                                                            format!(
                                                                                "rs-src-db-{idx}"
                                                                            ),
                                                                        ),
                                                                    )
                                                                    .label(db)
                                                                    .ghost()
                                                                    .selected(active)
                                                                    .disabled(read_only)
                                                                    .on_click(cx.listener(
                                                                        move |this,
                                                                              _: &ClickEvent,
                                                                              _,
                                                                              cx| {
                                                                            this.restore_opts
                                                                                .source_database =
                                                                                Some(
                                                                                    db_click.clone(),
                                                                                );
                                                                            this.status_error =
                                                                                None;
                                                                            cx.notify();
                                                                        },
                                                                    ))
                                                                },
                                                            ),
                                                        ),
                                                    )
                                                    .when(
                                                        self.restore_opts.source_database.is_none(),
                                                        |d| {
                                                            d.child(
                                                                div()
                                                                    .type_role(TypeRole::Secondary)
                                                                    .text_color(rgb(p.warning))
                                                                    .child(trf!("Select which archive database to restore into '{target}'.", target = target_db)),
                                                            )
                                                        },
                                                    ),
                                            )
                                        })
                                        .when_some(remap_banner, |d, banner| {
                                            d.child(
                                                div()
                                                    .mt_1()
                                                    .px_2p5()
                                                    .py_1()
                                                    .corner_sm()
                                                    .border_1()
                                                    .border_color(with_alpha(p.accent, 0.4))
                                                    .bg(rgb(composite(
                                                        p.accent,
                                                        ACCESS_PILL_ALPHA,
                                                        p.panel,
                                                    )))
                                                    .type_role(TypeRole::Secondary)
                                                    .font_family(mono_font(cx))
                                                    .text_color(rgb(p.accent))
                                                    .child(banner),
                                            )
                                        })
                                    }
                                    Err(err) => d.child(
                                        div()
                                            .type_role(TypeRole::Secondary)
                                            .text_color(rgb(p.danger))
                                            .child(err),
                                    ),
                                }),
                        )
                        // Restore options
                        .when(clean_label.is_some() || show_stop, |d| {
                            d.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .when_some(clean_label, |d, label| {
                                        d.child(
                                            MantaSwitch::new("rs-clean")
                                                .checked(self.restore_opts.clean_before_restore)
                                                .disabled(read_only)
                                                .label(label)
                                                .on_click(cx.listener(|this, v: &bool, _, cx| {
                                                    this.restore_opts.clean_before_restore = *v;
                                                    cx.notify();
                                                })),
                                        )
                                    })
                                    .when_some(clean_note, |d, note| {
                                        d.child(
                                            div()
                                                .type_role(TypeRole::Secondary)
                                                .text_color(rgb(p.warning))
                                                .child(note),
                                        )
                                    })
                                    .when(show_replace, |d| {
                                        d.child(
                                            MantaSwitch::new("rs-replace")
                                                .checked(self.restore_opts.replace_existing)
                                                .disabled(read_only)
                                                .label(
                                                    tr("Replace keys that already exist (otherwise \
                                                     they are skipped)"),
                                                )
                                                .on_click(cx.listener(|this, v: &bool, _, cx| {
                                                    this.restore_opts.replace_existing = *v;
                                                    cx.notify();
                                                })),
                                        )
                                    })
                                    .when(show_stop, |d| {
                                        d.child(
                                            MantaSwitch::new("rs-stop")
                                                .checked(self.restore_opts.stop_on_error)
                                                .disabled(read_only)
                                                .label(tr("Stop on first error"))
                                                .on_click(cx.listener(|this, v: &bool, _, cx| {
                                                    this.restore_opts.stop_on_error = *v;
                                                    cx.notify();
                                                })),
                                        )
                                    })
                                    .when(show_single, |d| {
                                        d.child(
                                            MantaSwitch::new("rs-single")
                                                .checked(self.restore_opts.single_transaction)
                                                .disabled(read_only)
                                                .label(
                                                    tr("Single transaction (all-or-nothing; holds \
                                                     locks until done)"),
                                                )
                                                .on_click(cx.listener(|this, v: &bool, _, cx| {
                                                    this.restore_opts.single_transaction = *v;
                                                    cx.notify();
                                                })),
                                        )
                                    }),
                            )
                        })
                        // Prod safety confirmation card
                        .when(self.conn.env_tag == EnvTag::Prod && !read_only, |d| {
                            d.child(
                                div()
                                    .p_3()
                                    .corner_md()
                                    .border_1()
                                    .border_color(with_alpha(p.danger, 0.45))
                                    .bg(rgb(composite(p.danger, ACCESS_PILL_ALPHA, p.panel)))
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .type_role(TypeRole::Body)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(p.danger))
                                            .child(Icon::new(IconName::TriangleAlert).size(px(13.)))
                                            .child(tr("Production database restore")),
                                    )
                                    .child(
                                        div()
                                            .type_role(TypeRole::Secondary)
                                            .text_color(rgb(p.text))
                                            .child(trf!("Type '{database}' below to enable Restore:", database = self.worktree.database)),
                                    )
                                    .child(
                                        Input::new(&self.prod_confirm)
                                            .manta_input(InputSize::Regular),
                                    ),
                            )
                        })
                        .into_any_element()
                }
            }
        };

        // Outcome banner (shown after completion or failure)
        let outcome_banner = self.outcome.as_ref().map(|outcome| match outcome {
            RunOutcome::BackupDone(sum) => div()
                .p_2p5()
                .corner_md()
                .border_1()
                .border_color(with_alpha(p.success, 0.4))
                .bg(rgb(composite(p.success, ACCESS_PILL_ALPHA, p.panel)))
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .type_role(TypeRole::Body)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.success))
                        .child({
                            let size = format_bytes(sum.bytes_written);
                            let secs = format!("{:.1}", sum.elapsed_ms as f32 / 1000.0);
                            match sum.keys {
                                Some(k) => trf!(
                                    "Backup complete · {count} keys · {size} in {secs} s",
                                    count = thousands(k),
                                    size = size,
                                    secs = secs
                                ),
                                None => trf!("Backup complete · {size} in {secs} s", size = size, secs = secs),
                            }
                        }),
                )
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .font_family(mono_font(cx))
                        .text_color(rgb(p.muted))
                        .truncate()
                        .child(sum.output_path.display().to_string()),
                )
                .when_some(sum.notice.clone(), |d, notice| {
                    d.child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.warning))
                            .child(notice),
                    )
                }),
            RunOutcome::RestoreDone(sum) => div()
                .p_2p5()
                .corner_md()
                .border_1()
                .border_color(with_alpha(p.success, 0.4))
                .bg(rgb(composite(p.success, ACCESS_PILL_ALPHA, p.panel)))
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .type_role(TypeRole::Body)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.success))
                        .child(trf!("Restore complete · {size} in {secs} s", size = format_bytes(sum.bytes_read), secs = format!("{:.1}", sum.elapsed_ms as f32 / 1000.0))),
                )
                .when_some(sum.keys.clone(), |d, keys| {
                    d.child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.text))
                            .child(keys),
                    )
                })
                .when_some(sum.pre_restore_backup.as_ref(), |d, bak| {
                    d.child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .font_family(mono_font(cx))
                            .text_color(rgb(p.muted))
                            .truncate()
                            .child(trf!("Safety snapshot: {path}", path = bak.display())),
                    )
                }),
            RunOutcome::Cancelled(text) => div()
                .p_2p5()
                .corner_md()
                .border_1()
                .border_color(with_alpha(p.warning, 0.4))
                .bg(rgb(composite(p.warning, ACCESS_PILL_ALPHA, p.panel)))
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.warning))
                .child(text.clone()),
            RunOutcome::Failed(err) => div()
                .p_2p5()
                .corner_md()
                .border_1()
                .border_color(with_alpha(p.danger, 0.45))
                .bg(rgb(composite(p.danger, ACCESS_PILL_ALPHA, p.panel)))
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.danger))
                .child(err.clone()),
        });

        let can_backup = self.can_start_backup(cx);
        let can_restore = self.can_start_restore(cx);

        let header_extra = div()
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                Icon::new(IconName::DatabaseBackup)
                    .size(px(15.))
                    .text_color(rgb(p.accent)),
            )
            .child(env_dot(self.conn.env_tag, cx).flex_none())
            .when(read_only, |d| {
                d.child(pill(
                    tr("Read-only"),
                    None,
                    p.warning,
                    with_alpha(p.warning, 0.14),
                ))
            })
            .into_any_element();

        let body = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            // Target banner
            .child(
                div()
                    .flex_none()
                    .mx_4()
                    .mt_3()
                    .px_2p5()
                    .py_1p5()
                    .corner_md()
                    .border_1()
                    .border_color(rgb(p.border))
                    .bg(rgb(p.sidebar))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(engine_badge(self.conn.engine, px(18.), cx))
                    .child(
                        div()
                            .type_role(TypeRole::Body)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.conn.name.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(target_subtitle),
                    )
                    .when(self.conn.ssh.is_some(), |d| {
                        d.child(pill(
                            tr("SSH tunnel"),
                            None,
                            p.success,
                            with_alpha(p.success, 0.14),
                        ))
                    })
                    .when(self.conn.tunnel_command.is_some(), |d| {
                        d.child(pill(
                            tr("Tunnel cmd"),
                            None,
                            p.success,
                            with_alpha(p.success, 0.14),
                        ))
                    })
                    .when(self.conn.tls.enabled, |d| {
                        d.child(pill("TLS", None, p.success, with_alpha(p.success, 0.14)))
                    }),
            )
            // Mode tabs
            .child(
                div()
                    .flex_none()
                    .mt_2()
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .child(
                        TabBar::new("backup-restore-tabs")
                            .underline()
                            .small()
                            .px_4()
                            .selected_index(tab_idx)
                            .child(Tab::new().label(tr("Backup")).disabled(self.running))
                            .child(Tab::new().label(tr("Restore")).disabled(self.running))
                            .on_click(cx.listener(|this, idx: &usize, window, cx| {
                                let next = if *idx == 1 {
                                    BackupRestoreTab::Restore
                                } else {
                                    BackupRestoreTab::Backup
                                };
                                this.switch_tab(next, window, cx);
                            })),
                    ),
            )
            // Scrollable form body
            .child(
                div()
                    .id("backup-restore-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(body_content)
                    .when_some(outcome_banner, |d, b| d.child(b)),
            );

        let footer_left = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .type_role(TypeRole::Secondary)
            .text_color(rgb(if self.status_error.is_some() {
                p.danger
            } else {
                p.muted
            }))
            .child(self.status_error.clone().unwrap_or_else(|| {
                tr("Reuses saved SSH tunnel, TLS settings & keyring credentials").to_string()
            }))
            .into_any_element();

        let footer_right = div()
            .flex()
            .items_center()
            .gap_2()
            .when(self.running, |d| {
                d.child(
                    danger_button("cancel-backup-op", tr("Cancel operation"), None)
                        .size(ButtonSize::Dialog)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.cancel_running(cx)
                        })),
                )
            })
            .when(!self.running, |d| {
                d.child(
                    ghost_button("close-backup-footer", tr("Close"), None)
                        .size(ButtonSize::Dialog)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx))),
                )
                .when(self.tab == BackupRestoreTab::Backup, |d| {
                    d.child(
                        primary_button(
                            "start-backup",
                            tr("Start backup"),
                            Some(IconName::HardDriveDownload),
                        )
                        .size(ButtonSize::Dialog)
                        .disabled(!can_backup)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.start_backup(cx))),
                    )
                })
                .when(self.tab == BackupRestoreTab::Restore, |d| {
                    d.child(
                        danger_button(
                            "start-restore",
                            tr("Start restore"),
                            Some(IconName::HardDriveUpload),
                        )
                        .size(ButtonSize::Dialog)
                        .disabled(!can_restore)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.start_restore(cx))),
                    )
                })
            });

        let weak = cx.entity().downgrade();
        modal_shell(
            "backup-restore-dialog",
            size,
            window.viewport_size(),
            policy,
            allow_esc,
            move |_, cx| {
                if allow_esc {
                    weak.update(cx, |this, cx| this.close(cx)).ok();
                }
            },
            tr("Backup & Restore"),
            Some(header_extra),
            body,
            Some(footer_left),
            footer_right,
            cx,
        )
        .track_focus(&self.focus)
        .focus_trap("backup-restore-dialog", &self.focus)
    }
}

impl BackupRestoreDialog {
    /// Where the keys of the chosen file come from, and how many there are.
    fn render_kv_file(&self, p: &Palette) -> Div {
        let facts = div().mt_1().flex().flex_col().gap_1().type_role(TypeRole::Secondary);
        let Some(FileInfo { header, keys, expired, too_large }) = &self.kv_file else {
            return facts.text_color(rgb(p.muted)).child(tr("Checking the file…"));
        };
        let keys = match expired {
            0 => thousands(*keys),
            _ => trf!("{count} ({expired} expired)", count = thousands(*keys), expired = thousands(*expired)),
        };
        let notices = [file_notice(header, &self.server_name, &self.server_version), too_large.notice()];
        let target = &self.worktree.database;
        let database = match header.database == *target {
            true => target.clone(),
            false => trf!("{database} (restored into {target})", database = header.database, target = target),
        };
        facts
            .child(fact_row(tr("Made on"), format!("{} {}", header.engine, header.server_version), p))
            .child(fact_row(tr("Database"), database, p))
            .child(fact_row(tr("Keys"), keys, p))
            .children(notices.into_iter().flatten().map(|notice| {
                div().text_color(rgb(p.warning)).child(notice)
            }))
    }
}

fn summarize_multi_tool_status(
    engine: manta_core::connection::EngineKind,
    candidates: &[(ToolKind, Option<ToolInfo>)],
) -> ToolStatus {
    let names = candidates
        .iter()
        .map(|(k, _)| k.display_name(engine))
        .collect::<Vec<_>>();
    let present: Vec<&ToolInfo> = candidates.iter().filter_map(|(_, info)| info.as_ref()).collect();
    if present.len() == candidates.len() && !present.is_empty() {
        let ver = candidates
            .iter()
            .rev()
            .filter_map(|(_, info)| info.as_ref().and_then(|i| i.version_line.clone()))
            .next()
            .unwrap_or_else(|| tr("detected").into());
        return ToolStatus::Ready(ToolInfo {
            path: present[0].path.clone(),
            version_line: Some(trf!("{tools} ready ({version})", tools = names.join(" & "), version = ver)),
            mysql_flavor: None,
        });
    }
    if let Some((_, Some(first))) = candidates.iter().find(|(_, info)| info.is_some()) {
        let ready = candidates
            .iter()
            .filter_map(|(k, info)| info.as_ref().map(|_| k.display_name(engine)))
            .collect::<Vec<_>>()
            .join(" & ");
        let missing = candidates
            .iter()
            .filter_map(|(k, info)| info.is_none().then_some(k.display_name(engine)))
            .collect::<Vec<_>>()
            .join(", ");
        return ToolStatus::Ready(ToolInfo {
            path: first.path.clone(),
            version_line: Some(trf!("{ready} ready ({missing} not found)", ready = ready, missing = missing)),
            mysql_flavor: None,
        });
    }
    let hint = candidates
        .first()
        .map(|(k, _)| k.install_hint(engine).to_string())
        .unwrap_or_default();
    ToolStatus::Missing {
        tool: names.join(" / "),
        hint,
    }
}
