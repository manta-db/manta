//! Root view: Explorer | Workspace (or ConnectionHub) | RightDock, in resizable panes.

pub(crate) mod database_panel;
mod db_tree_view;
mod explorer_pane;
mod flush;
mod sidebar;
pub(crate) mod workspace_pane;

use manta_app::i18n::tr;
use manta_app::trf;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::agent::{
    AgentBinaryCache, AgentLaunchRequest, LaunchedAgent, launch_agent, manta_cli_present,
    note_reported_session, numbered_agent_labels,
};
use manta_app::agent_status::{AgentState, StatusTracker};
use manta_app::compare::EndpointSpec;
use manta_app::connection_edit::{
    ApplyStep, ConnectionChange, DELETED_NOTE, DeleteImpact, DeleteOutcome, apply_steps,
    changed_connections, classify_change, delete_outcome,
};
use manta_app::connection_org::{
    ConnectionFilter, GroupBy, GroupError, GroupOrder, SectionView, SortBy,
    apply_connection_drop, create_group, delete_group, group_section_key, move_group,
    rename_group,
};
use manta_app::er::model::{collect_available_schemas, resolve_schema_filter};
use manta_app::explorer::{LoadError, Loadable, SchemaGroup, group_objects, shows_schema_level};
use manta_app::fk_nav::FkTarget;
use manta_app::form::{StoredSecrets, engine_label};
use manta_app::grid::object_ref;
use manta_app::history::{HistoryStore, NewRun, Outcome, Source, TabStart, migrate_legacy};
use manta_app::import::ImportFileKind;
use manta_app::import::detect::{probe_file, read_sql_preview};
use manta_app::import::dialog::{ImportDataModel, ImportSqlModel};
use manta_app::import::run::{
    DataImportRequest, ImportFailure, ImportProgress, ImportSuccessKind, SqlImportRequest,
    run_data_import, run_sql_import,
};
use manta_app::import::tabular::sample_file;
use manta_app::plus_menu::{
    PlusAction, PlusEntry, filter_plus_entries, plus_menu_entries, step_highlight,
};
use manta_app::mcp::{
    load_or_create_mcp_token, regenerate_mcp_token, workspace_connection_info,
};
use manta_app::sql_complete::CompletionSchema;
use manta_app::query_library::QueryLibrary;
use manta_app::keyvalue::dialogs::Dialogs;
use manta_app::keyvalue::keyspace_counts;
use manta_app::layout::{SplitAxis, SplitNode};
use manta_app::state::{
    ApprovalSheetUiState, Direction, DropAnchor, DropTarget, LayoutId, PaneDrop, RightDockState,
    RightDockTab, SplitSide, TabId, TabKind, Wake, WorkspaceState, active_docked_card_ids,
    docked_sheet_max_height, notification_body, now_ms,
};
use manta_app::table_ops::{TableOpKind, TableOpState};
use manta_app::table_prefs::default_table_prefs_path;
use manta_app::ui::brand::agent_icon;
use manta_app::ui::chrome::{
    CornerExt as _, TypeStyleExt as _, env_label, quiet_resize_handle,
};
use manta_app::ui::palette_search::{AppAction, PaletteItem, PaletteKind, PaletteTarget};
use manta_app::settings_state::{SettingsRoute, SettingsSection};
use manta_app::ui::window_chrome::CornerRadii;
use manta_app::ui::prefs::{
    AiUsagePrefs, ConnectionViewPrefs, HistoryRetentionDays, PageSize, ThemePref, UiPrefs, UsagePopoverDensity,
    default_ui_prefs_path,
};
use manta_app::settings_state::{UpdateStatusLine, status_text};
use manta_app::update::apply::{
    Prepared, SKIP_THIS_SESSION, install_now, install_on_quit, prepare,
};
use manta_app::star_prompt::{REPO_URL, gh_star, gh_star_status};
use manta_app::update::fetch::find_offer;
use manta_app::update::install::{InstallKind, asset_key};
use manta_app::update::model::{Phase, UpdateModel, effective_channel};
use manta_app::update::stage::{cleanup_after_update, cleanup_downloads, staged_version};
use manta_app::update::version::{VERSION, is_release_build};
use manta_app::usage_state::UsageStore;
use manta_app::workspace_store::{OpenError, Snapshot, WorkspaceStore};
use manta_app::ui::shortcuts::{
    self, CloseOverlay, ClosePane, ExportData, ImportFile, NewQuery, OpenApprovals, OpenCompareSync,
    OpenConnectionHub, OpenErDiagram, OpenLicenseSettings, OpenPalette, OpenSettings, OpenShortcuts, OpenTable,
    ToggleCompactDensity, ToggleExplorer, ToggleRightDock, ZoomIn, ZoomOut, ZoomReset,
    CloseTab, FocusPaneDown, FocusPaneLeft, FocusPaneRight, FocusPaneUp, NewTab, NextAgent, NextTab, PrevAgent, PrevTab, RenameTab, SelectTab1, SelectTab2, SelectTab3, SelectTab4, SelectTab5, SelectTab6, SelectTab7, SelectTab8, SelectTab9, SplitDown, SplitRight, SwapPaneDown, SwapPaneLeft, SwapPaneRight, SwapPaneUp, ZoomPane,
};
use manta_app::ui::theme_runtime::{
    ActiveTheme, clear_preview_theme, current_ui_prefs, palette, save_ui_prefs,
    cjk_font_fallbacks, set_language_pref, set_mono_font_size, set_theme_pref, set_theme_selection, set_ui_scale, themes_dir, ui_scale,
    ui_scale_factor,
};
use manta_app::ui::tokens::{
    CARD_GAP, EXPLORER_DEFAULT_WIDTH, EXPLORER_MAX_WIDTH, EXPLORER_MIN_WIDTH, GridDensity,
    RIGHT_DOCK_DEFAULT_WIDTH, RIGHT_DOCK_MAX_WIDTH, RIGHT_DOCK_MIN_WIDTH, TypeRole, UiScale,
    canvas_color,
};
use manta_core::agent::{AgentId, BuiltInAgent, SessionBundle};
use manta_app::account_login::{LOGIN_CANCELLED, LoginRun, LoginView, login_command};
use manta_core::agent_account::{
    ManagedAccount, SYSTEM_ACCOUNT_ID, create_managed_account_dir, current_user_home,
    managed_account_dir, read_local_account_metadata, remove_managed_account_dir,
    resolve_account_env, resolve_provider_accounts, sanitize_account_id, supports_multi_account,
};
use manta_core::agent_detect::parse_command_line;
use manta_core::agent_resume::{SessionStart, fresh_session, is_session_file, stale_session_files};
use manta_core::agent_usage::{collect_account_usage, now_unix_secs};
use manta_core::approval::{ApprovalEvent, ApprovalRecord, ApprovalState};
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, EnvTag, WorktreeKey};
use manta_core::driver::{
    DataModel, DriverProvider as _, ObjectSchema, RoutineDefinition, RoutineInfo, RoutineKind,
};
use manta_core::ipc::UiEvent;
use manta_core::keyvalue::KvTopology;
use manta_terminal::pty::PtySession;
use manta_terminal::view::{
    TerminalFooterChanged, TerminalInput, TerminalTitleChanged, TerminalView,
};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::{AbortHandle, JoinHandle};

use crate::Services;
use crate::library::Library;
use crate::run_history::RunHistory;
use crate::views::HoistedModalChanged;
use crate::views::agent_tab::{
    AgentStatus, AgentTab, CliStatus, CliTab, hook_coverage, style_terminal,
};
use crate::views::approval_drawer::{
    ApprovalCard, CardMeta, CardPresentation, DismissCard, SheetAction,
};
use crate::views::backup_restore_dialog::{
    BackupDialogServices, BackupRestoreDialog, BackupRestoreEvent, BackupRestoreTab,
};
use crate::views::command_palette::{self, PaletteState};
use crate::views::compare_sync::{CompareSyncEvent, CompareSyncView};
use crate::views::data_file_view::{DataFileEvent, DataFileView};
use crate::views::data_rewind_dialog::{DataRewindDialog, DataRewindEvent};
use crate::views::cloud_discovery_dialog::{CloudDiscoveryDialog, CloudDiscoveryEvent};
use crate::views::manta_bundle_dialog::{MantaBundleDialog, MantaBundleEvent};
use crate::views::profiles_dialog::{ProfilesDialog, ProfilesDialogEvent};
use crate::views::transfer_dialog::{TransferDialog, TransferEvent};
use crate::views::server_dashboard::{ServerDashboardEvent, ServerDashboardView};
use crate::views::pro_gate::{self, ProGateModal};
use crate::views::star_card::{self, StarCard};
use crate::views::update_card;
use manta_app::license::ProFeature;
use crate::views::confirm_dialog::{
    self, CloseExportConfirm, CloseReason, DeleteConfirm, GroupDeleteConfirm, NewCollectionDialog,
    TableOpConfirm, UpdateRestartConfirm, close_reason,
};
use crate::views::document_view::{DocumentView, DocumentViewEvent};
use crate::views::keyvalue_view::{KeyTabs, KeyValueView, KeyValueViewEvent};
use crate::views::keyvalue_writer::Writer;
use manta_app::document::DocumentSubTab;
use crate::views::connection_form::{ConnectionFormView, FormEvent, FormServices};
use crate::views::connection_import_dialog::{
    ConnectionImportEvent, ImportConnectionsDialog, ImportTab,
};
use crate::views::er_diagram::{ErDiagramEvent, ErDiagramView};
use crate::views::import_dialog::{ImportDialog, ImportDialogEvent};
use crate::views::import_sql_dialog::{ImportSqlDialog, ImportSqlDialogEvent};
use crate::views::import_status::{FailedArtifact, ImportRetry, ImportWorktreeState};
use crate::views::plus_menu::PlusMenuState;
use crate::views::query_editor::{
    AskAgentSql, DraftChanged, FileLinked, LinkedSaved, OpenQueryTab, QuerySeed, QueryStores,
    QueryView,
    file_label,
};
use crate::views::result_grid::ResultGrid;
use crate::views::right_dock;
use crate::views::status_bar;
use crate::views::routine_view::{RoutineEvent, RoutineView};
use crate::views::settings_page::{McpSectionProps, SettingsEvent, SettingsPage, SettingsPaths};
use crate::views::shell_slot::ShellSlot;
use crate::views::shortcuts_dialog::{ShortcutsDialog, ShortcutsDialogEvent};
use crate::views::structure_editor::{StructureEditor, StructureEvent};
use crate::views::tabular_grid::{
    OpenDataRewind, OpenImportData, OpenJump, OpenQueryFromStructure, RequestCompactDensity,
    RequestInspectorToggle, SchemaDirtyChanged, TableSchemaChanged, TableView,
};
use crate::views::window_frame;
use explorer_pane::{ConnDropTarget, DraggedConnection, DraggedGroup};
use flush::FlushConfirm;
use workspace_pane::{DraggedLayout, DraggedObject, DraggedTab, TabDrag};

/// Size of a new agent PTY until the terminal view lays out and resizes it.
const INITIAL_GRID: (u16, u16) = (80, 24);
const IMPORT_POLL_INTERVAL: Duration = Duration::from_millis(150);
const IMPORT_TOAST_AUTOHIDE: Duration = Duration::from_secs(6);

enum ImportModal {
    Data {
        view: Entity<ImportDialog>,
        _sub: Subscription,
    },
    Sql {
        view: Entity<ImportSqlDialog>,
        _sub: Subscription,
    },
}

struct ActiveImport {
    state: ImportWorktreeState,
    cancel: Arc<AtomicBool>,
    abort: Option<AbortHandle>,
    _poll: Option<Task<()>>,
    _hide: Option<Task<()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveInspectorKind {
    Table,
    Document,
    Query,
    Result,
    ErDiagram,
    ServerDashboard,
}

pub(crate) enum WeakInspectorHost {
    Table(WeakEntity<TableView>),
    Document(WeakEntity<DocumentView>),
    Query(WeakEntity<QueryView>),
    Result(WeakEntity<ResultGrid>),
    ErDiagram(WeakEntity<ErDiagramView>),
    ServerDashboard(WeakEntity<ServerDashboardView>),
}

/// The inline input renaming a tab in the tab row.
pub(crate) struct RenameLayout {
    pub key: WorktreeKey,
    pub id: LayoutId,
    pub input: Entity<InputState>,
    /// Set once the input has had focus; a Blur before that is a menu handing focus back.
    focused_once: bool,
    _sub: Subscription,
}

/// The inline input for a new or renamed sidebar group.
pub(crate) struct GroupEdit {
    /// The group being renamed; `None` for a new group.
    pub target: Option<String>,
    pub input: Entity<InputState>,
    pub error: Option<String>,
    /// Set once the input has had focus; a Blur before that is the popup menu handing
    /// focus back, not the user leaving.
    focused_once: bool,
    _sub: Subscription,
}

/// The agent card over the stage and what it was opened over (see `Shell::drop_stale_peek`).
pub(crate) struct Peek {
    pub(crate) session: String,
    key: WorktreeKey,
    layout: Option<LayoutId>,
}

/// Tab-row alignment state shared between render and the list's paint-time probe.
#[derive(Default)]
pub(crate) struct TabAlign {
    /// Set with each automatic scroll to the active tab: the next paint snaps the list so no
    /// tab is cut by its left edge.
    pub snap: Cell<bool>,
}

pub struct Shell {
    pub(crate) state: WorkspaceState,
    /// Saved connections, read from the store off the UI thread.
    pub(crate) connections: Loadable<Vec<ConnectionConfig>>,
    /// The sidebar tree's filter: connections, databases and the objects of loaded databases.
    pub(crate) conn_filter: Entity<InputState>,
    /// Whether the sidebar tree filter input is expanded under the Connections header.
    pub(crate) conn_filter_open: bool,
    /// Inline filename input for creating a new `.sql` file in a linked SQL folder, with the
    /// sidebar section it draws in.
    pub(crate) new_sql_input: Option<(WorktreeKey, String, Entity<InputState>, Subscription)>,
    /// Inline folder name input for creating a custom virtual table folder for an object
    /// (key, object, sidebar section it draws in, input).
    pub(crate) new_folder_input:
        Option<(WorktreeKey, String, String, Entity<InputState>, Subscription)>,
    /// Pending inline confirmation before deleting a non-empty virtual table folder.
    pub(crate) confirm_delete_folder: Option<(WorktreeKey, String)>,
    /// Tree row ids whose open state differs from `db_tree::default_open`.
    tree_toggled: HashSet<String>,
    /// Connection whose first activated database should be expanded in the tree: (section, conn).
    pending_tree_section: Option<(String, String)>,
    /// The sidebar tree's rows as of its last render, and the virtual list over them.
    tree_rows: Vec<manta_app::db_tree::TreeRow>,
    tree_list: ListState,
    /// The row filter `Enter` acts on, as of the tree's last render.
    tree_enter: Option<usize>,
    /// The tree's keyboard focus target and the id of its cursor row.
    pub(crate) tree_focus: FocusHandle,
    pub(crate) tree_cursor: Option<String>,
    /// Ids of the rows with the selection fill, as of the tree's last sync (`selection_fill`).
    pub(crate) tree_fill: HashSet<String>,
    /// The sidebar sections of the tree's last render by key: kind and connection count.
    tree_sections: HashMap<String, (manta_app::connection_org::SectionKind, usize)>,
    /// Whether the bottom-left Explorer Help popover is open.
    pub(crate) help_menu_open: bool,
    /// Whether the Connections header Display popover is open.
    pub(crate) display_menu_open: bool,
    /// Brief "Copied" feedback shown on the Explorer footer version label after copying info.
    pub(crate) version_copied: bool,
    /// Monotonic token so overlapping copy feedback timers only clear their own feedback.
    version_copied_seq: u64,
    /// Reconciled connection group names in manual order.
    pub(crate) connection_groups: Vec<String>,
    /// Connection IDs whose favorite toggle is currently writing to disk.
    favorite_in_flight: HashSet<String>,
    /// Databases (worktrees) per connection id, loaded when the connection is selected.
    databases: HashMap<String, Loadable<Vec<String>>>,
    /// Keys per database, by connection id. Only for key-value connections, and only while the
    /// server tells. A database that is missing has no keys.
    key_counts: HashMap<String, HashMap<String, u64>>,
    /// Object tree per database, loaded when the database is selected.
    objects: HashMap<WorktreeKey, Loadable<Vec<SchemaGroup>>>,
    /// Table and column names per database, from the same load, for Query-tab completion.
    completion_schemas: HashMap<WorktreeKey, CompletionSchema>,
    /// Full introspected schema objects per database, from the same load, for ER diagrams.
    schemas: HashMap<WorktreeKey, Arc<Vec<ObjectSchema>>>,
    /// Routines, triggers, sequences, events and macros per database, reloaded with `objects`.
    routines: HashMap<WorktreeKey, Loadable<Vec<RoutineInfo>>>,
    /// The open "new connection" or "edit connection" form, shown in place of the workspace.
    form: Option<(Entity<ConnectionFormView>, Subscription)>,
    /// Where keyboard focus goes back to when the connection dialog closes.
    form_restore_focus: Option<FocusHandle>,
    /// Active Import & Detect Connections modal, when open.
    connection_import_dialog: Option<(Entity<ImportConnectionsDialog>, Subscription)>,
    /// Where keyboard focus returns when `connection_import_dialog` closes.
    connection_import_restore_focus: Option<FocusHandle>,
    /// Active Backup & Restore modal, when open.
    backup_dialog: Option<(Entity<BackupRestoreDialog>, Subscription)>,
    /// Where keyboard focus returns when `backup_dialog` closes.
    backup_restore_focus: Option<FocusHandle>,
    /// Active Data Rewind modal, when open.
    rewind_dialog: Option<(Entity<DataRewindDialog>, Subscription)>,
    /// Active Copy / Transfer Table modal, when open.
    transfer_dialog: Option<(Entity<TransferDialog>, Subscription)>,
    transfer_restore_focus: Option<FocusHandle>,
    /// Active Team Sync / `.manta` bundle export/import modal, when open.
    manta_bundle_dialog: Option<(Entity<MantaBundleDialog>, Subscription)>,
    manta_bundle_restore_focus: Option<FocusHandle>,
    /// Active Credential & SSH Tunnel Profiles modal, when open.
    profiles_dialog: Option<(Entity<ProfilesDialog>, Subscription)>,
    profiles_restore_focus: Option<FocusHandle>,
    /// Active Cloud Auth & RDS Discovery modal, when open.
    cloud_discovery_dialog: Option<(Entity<CloudDiscoveryDialog>, Subscription)>,
    cloud_discovery_restore_focus: Option<FocusHandle>,
    /// Focus handle for the Right Dock so `Esc` works when the dock is focused.
    pub(crate) right_dock_focus: FocusHandle,
    /// The approval the user sent here with Review; cleared once it is decided.
    pub(crate) highlighted_approval: Option<String>,
    pub(crate) approvals_scroll: ScrollHandle,
    /// The tab row's scrolling tab list, kept scrolled to the active tab.
    pub(crate) tab_scroll: ScrollHandle,
    /// The worktree, focused layout (renamed, else active), shown count and whether a rename is
    /// open, as of the tab list's last scroll.
    pub(crate) tab_scrolled_for: Cell<Option<(WorktreeKey, LayoutId, usize, bool)>>,
    /// The tab list's width at its last paint; a change scrolls the active tab into view.
    pub(crate) tab_list_width: Rc<Cell<Pixels>>,
    /// Keeps the tab list starting at a whole tab (see `workspace_pane::align_tab_left`).
    pub(crate) tab_align: Rc<TabAlign>,
    /// Accumulates wheel deltas over the tab row into tab steps.
    tab_wheel: manta_app::tab_wheel::TabWheel,
    /// The tab being renamed inline in the tab row.
    pub(crate) rename_layout: Option<RenameLayout>,
    /// Standalone Data Files viewer (CSV/TSV/JSON/JSONL/XLSX without a DB connection).
    pub(crate) data_file_view: Option<(Entity<DataFileView>, Subscription)>,
    /// Deferred deep-link or CLI file launch target processed once connections load.
    pending_launch: Option<manta_app::deep_link::LaunchTarget>,
    /// Cached `.sql` files + Git status per linked worktree folder (`"<conn>::<db>"`).
    pub(crate) linked_sql_cache: HashMap<String, Vec<manta_app::workspace_folders::LinkedSqlFile>>,
    /// Where keyboard focus returns when `rewind_dialog` closes.
    rewind_restore_focus: Option<FocusHandle>,
    /// The open "delete connection" confirm dialog.
    delete_confirm: Option<DeleteConfirm>,
    pub(crate) pro_gate: Option<ProGateModal>,
    /// The open "delete group" confirm dialog (the group still has connections).
    group_delete_confirm: Option<GroupDeleteConfirm>,
    /// The inline new-group / rename-group input in the Connections sidebar.
    pub(crate) group_edit: Option<GroupEdit>,
    /// `apply_org_edit` rewrites still running; the lists settle from disk when it hits 0.
    org_edits_in_flight: usize,
    /// Where a dragged connection or group would land in the Connections sidebar.
    pub(crate) conn_drop: Option<ConnDropTarget>,
    /// The connection being dragged (dimmed in the list); stale once the drag ends, so it is
    /// read only while `has_active_drag`.
    pub(crate) conn_dragging: Option<String>,
    /// The open "close tab while exporting" confirm dialog.
    close_export_confirm: Option<CloseExportConfirm>,
    /// The open "restart to update while work runs?" confirm dialog.
    update_restart_confirm: Option<UpdateRestartConfirm>,
    /// The open table lifecycle confirm dialog (`Rename`, `Truncate`, `Drop`).
    table_confirm: Option<TableOpConfirm>,
    flush: Dialogs<FlushConfirm>,
    /// The open "New Collection…" modal (`DataModel::Document`).
    new_collection_dialog: Option<NewCollectionDialog>,
    /// Abort handle for an in-flight `db.createCollection(...)` job.
    new_collection_abort: Option<AbortHandle>,
    /// Generation counter for table lifecycle DDL jobs, so cancelled/superseded ops cannot
    /// touch dialog or workspace state on late completion.
    table_op_generation: u64,
    /// Abort handle for an in-flight table lifecycle DDL job on the tokio runtime.
    table_op_abort: Option<AbortHandle>,
    /// Why the last connection delete failed, shown above the connections list.
    delete_error: Option<String>,
    /// Every agent tab, keyed by `agent_session_id` and kept outside the per-worktree views so
    /// switching databases never drops a PTY.
    pub(crate) agents: HashMap<String, AgentTab>,
    /// Restored Agent and Cli tabs not started yet, with what starts them.
    asleep: HashMap<(WorktreeKey, TabId), Wake>,
    /// Asleep tabs whose start is under way, so each starts once.
    waking: HashSet<(WorktreeKey, TabId)>,
    /// Why an asleep tab did not start, shown in its pane with Retry; it stays asleep and
    /// waking until then.
    wake_failed: HashMap<(WorktreeKey, TabId), String>,
    /// A background workspace write is running; save ticks skip until it ends.
    saving_workspace: bool,
    /// The last workspace save error logged, so a failing disk logs once, not every second.
    save_error: Option<String>,
    /// Saved worktrees of missing connections were dropped (once, on the first connection list).
    pruned_saved_worktrees: bool,
    /// Interactive native DB CLI terminal tabs (`psql`, `mysql`, `sqlite3`, `duckdb`).
    cli_tabs: HashMap<(WorktreeKey, TabId), CliTab>,
    /// Views of Table and Schema tabs, with subscriptions for FK jumps, schema changes,
    /// SQLite `Open Query` requests, tab dirty indicators, table import, Data Rewind,
    /// RightDock inspector routing, and compact-density toggling.
    /// Tab ids are only unique per worktree.
    tables: HashMap<(WorktreeKey, TabId), (Entity<TableView>, Vec<Subscription>)>,
    /// Views of Document tabs (`TabKind::Document`, `DataModel::Document`), with event,
    /// inspector, density, and hoisted-modal subscriptions.
    pub(crate) documents: HashMap<(WorktreeKey, TabId), (Entity<DocumentView>, Vec<Subscription>)>,
    /// Views of KeyValue tabs (`TabKind::KeyValue`), with their event subscription.
    keyvalues: HashMap<(WorktreeKey, TabId), (Entity<KeyValueView>, [Subscription; 2])>,
    /// The views of `keyvalues`, shared with the Query tabs.
    key_tabs: KeyTabs,
    /// Sampled field names per `(WorktreeKey -> collection -> field_paths)` from `DocumentView`
    /// Schema Sampling, forwarded to `QueryView` for MQL autocomplete.
    sampled_fields: HashMap<WorktreeKey, HashMap<String, Vec<String>>>,
    /// Per-worktree active or recently completed import state.
    imports: HashMap<WorktreeKey, ActiveImport>,
    /// Currently open Import Data or Import SQL modal, if any.
    import_modal: Option<ImportModal>,
    /// Views of New Table tabs (`TabKind::NewTable`), with their `StructureEvent` subscription.
    new_tables: HashMap<(WorktreeKey, TabId), (Entity<StructureEditor>, Subscription)>,
    /// Views of ER Diagram tabs (`TabKind::ErDiagram`), with their `ErDiagramEvent` subscription.
    er_diagrams: HashMap<(WorktreeKey, TabId), (Entity<ErDiagramView>, Subscription)>,
    /// Views of Routine tabs (`TabKind::Routine`); their `RoutineEvent` subscriptions are
    /// detached and end when the view is dropped.
    routine_views: HashMap<(WorktreeKey, TabId), Entity<RoutineView>>,
    /// Views of Compare & Sync tabs (`TabKind::CompareSync`), with their event subscriptions.
    compare_syncs: HashMap<(WorktreeKey, TabId), (Entity<CompareSyncView>, Vec<Subscription>)>,
    /// Pre-filled source endpoint for a newly opened Compare & Sync tab until its view exists.
    pending_compare_source: HashMap<(WorktreeKey, TabId), EndpointSpec>,
    /// Views of Server Dashboard tabs (`TabKind::ServerDashboard`), with their event subscription.
    server_dashboards: HashMap<(WorktreeKey, TabId), (Entity<ServerDashboardView>, Subscription)>,
    /// Views of Query tabs, with subscriptions for drafts, links, opens, FK jumps, file links,
    /// RightDock inspector routing, and compact-density toggling.
    queries: HashMap<(WorktreeKey, TabId), (Entity<QueryView>, Vec<Subscription>)>,
    /// What a Query tab opened from the History drawer starts with, until its view exists.
    pending_starts: HashMap<(WorktreeKey, TabId), TabStart>,
    /// Saved queries of every database.
    library: Entity<Library>,
    /// Runs of every Query tab (`history.db`).
    run_history: Entity<RunHistory>,
    /// The saved query whose row asks "Delete?" in the worktree column.
    saved_delete: Option<(WorktreeKey, String)>,
    /// Views of Result tabs (`manta query --open-tab`), with inspector and density subscriptions.
    results: HashMap<(WorktreeKey, TabId), (Entity<ResultGrid>, Vec<Subscription>)>,
    /// Approval card views by approval id, with their dismiss and docked-sheet action subscriptions.
    pub(crate) cards: HashMap<String, (Entity<ApprovalCard>, [Subscription; 2])>,
    /// Per-session docked approval sheet pager, collapse state, and off-tab toast dismissals.
    pub(crate) approval_ui: ApprovalSheetUiState,
    /// Agent session IDs currently drawn on screen (visible pane or peek overlay) in this frame.
    pub(crate) docked_approval_sessions: HashSet<String>,
    /// Unified right dock visibility and active tab (`Inspector` | `Approvals`).
    pub(crate) right_dock: RightDockState,
    /// Unified left Explorer sidebar as a cached view, so a re-render of `Shell` caused by a
    /// child (a grid scroll) does not rebuild it; it re-renders when `Shell` notifies.
    explorer_slot: Entity<ShellSlot>,
    /// The session history in the drawer is unfolded.
    /// The tab strip's "+" menu.
    plus_menu: PlusMenuState,
    /// The tab row's settled-tabs menu is open.
    settled_menu_open: bool,
    /// The tab being dragged and where it would land (set by drag-move handlers).
    tab_drag: Option<TabDrag>,
    /// Where the table being dragged from the sidebar tree would land.
    object_drop: Option<DropTarget>,
    /// The command palette (Ctrl+K).
    palette: PaletteState,
    /// Keyboard focus of the shell itself, so the app shortcuts work while no control has
    /// focus; it takes focus back whenever the focused element leaves the screen.
    pub(crate) focus: FocusHandle,
    /// Why the last agent launch failed, shown above the workspace.
    agent_error: Option<String>,
    /// How many new CLI tabs wait until Sentinel names the primary, or a cluster node answers.
    finding_primary: usize,
    /// The account sign-in running in the background (Claude Code, Codex), if any.
    account_login: Option<(LoginView, LoginRun)>,
    /// Active Full-Page Settings view, when open.
    settings_page: Option<(Entity<SettingsPage>, Subscription)>,
    /// Where keyboard focus returns when `settings_page` closes.
    settings_restore_focus: Option<FocusHandle>,
    /// Live AI agent usage snapshots for the status bar's meters, the usage popover, and Settings.
    pub(crate) usage_store: UsageStore,
    /// Whether the status bar's usage popover is open.
    pub(crate) usage_popover_open: bool,
    /// Provider whose detail card the usage popover shows beside the overview.
    pub(crate) usage_popover_provider: Option<BuiltInAgent>,
    /// Active Keyboard Shortcuts modal, when open.
    shortcuts_dialog: Option<(Entity<ShortcutsDialog>, Subscription)>,
    /// Where keyboard focus returns when `shortcuts_dialog` closes.
    shortcuts_restore_focus: Option<FocusHandle>,
    /// Loaded workspace MCP token (kept in memory once MCP is enabled or dialog is opened).
    mcp_token: Option<String>,
    mcp_token_error: Option<String>,
    /// Column collapse flags as loaded at startup and toggled since (the theme lives in
    /// `ActiveTheme`). Never part of the workspace state: collapsing a column only hides it.
    pub(crate) ui_prefs: UiPrefs,
    pub(crate) services: Services,
    /// `MANTA_GRID_TIMING=1`: when this frame's render began, taken by a paint-time canvas
    /// that prints `frame_ms` to stderr.
    frame_timer: Option<Rc<Cell<Option<Instant>>>>,
    /// The window is the active one, for "looked at" (spec Call 4); updated on each render.
    window_active: bool,
    /// The agent shown in the peek card over the stage (spec Call 7). Per shell, not persisted.
    pub(crate) peek: Option<Peek>,
    /// The 500ms agent status tick is running (see [`Self::ensure_status_timer`]).
    status_timer: bool,
    /// Set while the status tick notifies, so panes that show no agent status skip it.
    pub(crate) status_tick: bool,
    /// Seconds of the once-a-second tick, modulo 30, for the sidebar's agent age refresh.
    age_ticks: u8,
    /// In-app update state, shown by the update card, the status-bar chip and Settings.
    pub(crate) update: UpdateModel,
    /// How this copy was installed, detected off the UI thread by `start_update_checks`;
    /// `Source` until then, and for good in builds that never check.
    update_kind: InstallKind,
    /// Bumped by each download, so an older download's progress timer stops.
    update_download_gen: u64,
    /// Restart to Update is under way: no second restart, and asleep tabs stay asleep.
    update_restarting: bool,
    /// The install kind is still being detected; Check now waits for it.
    update_detecting: bool,
    /// The "star us on GitHub" card.
    star: StarCard,
    /// Bridge event forwarding and the once-a-second card refresh.
    _tasks: Vec<Task<()>>,
    /// Search-field watches of the "+" menu and the palette, and the focus fallback.
    _watches: Vec<Subscription>,
}

/// A prepared CLI launch: tab label, command, tunnel, temp secrets, and the asleep tab it
/// starts in (`None` opens a new tab).
type PreparedCli = (
    String,
    manta_app::backup::tools::CommandSpec,
    Option<manta_drivers::ssh::ActiveTunnel>,
    manta_app::backup::temp_secrets::TempSecretDir,
    Option<TabId>,
);

impl Shell {
    pub fn new(
        mut services: Services,
        ui_prefs: UiPrefs,
        initial_launch: Option<manta_app::deep_link::LaunchTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let plus_menu = PlusMenuState::new(window, cx);
        let palette = PaletteState::new(window, cx);
        let conn_filter = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Filter connections, databases, tables…"))
                .clean_on_escape()
        });
        let focus = cx.focus_handle();
        let tree_focus = cx.focus_handle();
        let queries_path = services.data_dir.join("queries.json");
        let mut queries = QueryLibrary::load(&queries_path, now_ms());
        let store = HistoryStore::open(&services.data_dir.join("history.db"), now_ms());
        migrate_legacy(&store, &mut queries, &queries_path);
        if let Err(e) =
            store.prune_with_retention(now_ms(), ui_prefs.history_retention_days.retention_ms())
        {
            log::warn!("cannot prune the query history: {e}");
        }
        let library = cx.new(|_| Library::new(queries, queries_path));
        let run_history = cx.new(|_| RunHistory::new(store, &ui_prefs));
        let watches = vec![
            // Saved queries are listed in the worktree column.
            cx.observe(&library, |_, _, cx| cx.notify()),
            // Window activation changes which agents are looked at. Synced here too: a
            // minimized window may not render.
            cx.observe_window_activation(window, |shell, window, cx| {
                shell.sync_agent_status(window, cx);
                cx.notify();
            }),
            // Agent terminals follow the theme, including OS-driven changes under System.
            cx.observe_global::<ActiveTheme>(|shell, cx| {
                for agent in shell.agents.values() {
                    style_terminal(&agent.terminal, cx);
                }
                for cli in shell.cli_tabs.values() {
                    style_terminal(&cli.terminal, cx);
                }
            }),
            // Re-filter the "+" menu as its search text changes; the highlight restarts at
            // the first entry.
            cx.subscribe(&plus_menu.search, |shell, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    shell.plus_menu.highlight = 0;
                    cx.notify();
                }
            }),
            cx.subscribe_in(&plus_menu.custom, window, |shell, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. })
                    && !shell.plus_menu.custom.read(cx).value().trim().is_empty()
                {
                    shell.run_plus_action(PlusAction::CustomCommand, window, cx);
                }
            }),
            cx.subscribe(&palette.search, |shell, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    shell.palette.highlight = 0;
                    shell.palette.reveal_highlight.set(true);
                    cx.notify();
                }
            }),
            cx.subscribe(&conn_filter, |shell, _, event: &InputEvent, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => shell.activate_filter_target(cx),
                _ => {}
            }),
            // The tree's cursor ring shows only while it has focus; the sidebar is a cached view.
            cx.on_focus(&tree_focus, window, |_, _, cx| cx.notify()),
            cx.on_blur(&tree_focus, window, |_, _, cx| cx.notify()),
            // A closed tab or another worktree's hidden terminal leaves nothing focused. An
            // open modal keeps keyboard focus before ever falling back to the shell.
            cx.on_focus_lost(window, |shell, window, cx| {
                shell.reclaim_modal_focus(window, cx);
            }),
        ];
        focus.focus(window, cx);
        let ui_events = services
            .bridge
            .as_mut()
            .ok()
            .and_then(|bridge| bridge.ui_events.take());
        let (mcp_token, mcp_token_error) = if ui_prefs.mcp.enabled {
            match load_or_create_mcp_token(&services.data_dir) {
                Ok(tok) => (Some(tok), None),
                Err(err) => (None, Some(err)),
            }
        } else {
            (None, None)
        };
        let this = cx.entity();
        let explorer_slot = cx.new(|cx| ShellSlot::new(&this, sidebar::render, true, cx));
        let right_dock = RightDockState {
            open: ui_prefs.right_panel_open,
            tab: ui_prefs.right_panel_tab,
        };
        let loaded = services
            .workspace
            .as_ref()
            .ok()
            .and_then(|store| store.load());
        let sweep = loaded.is_some();
        let (state, asleep) = loaded.map(WorkspaceState::restore).unwrap_or_default();
        if sweep {
            sweep_session_files(&services, &asleep);
        }
        let workspace_notice = (services.workspace.as_ref().err() == Some(&OpenError::Locked))
            .then(|| {
                tr("Another Manta window is open. Tabs in this window won't be restored next time.")
                    .to_string()
            });
        let mut shell = Self {
            state,
            connections: Loadable::Loading,
            conn_filter,
            conn_filter_open: false,
            new_sql_input: None,
            new_folder_input: None,
            confirm_delete_folder: None,
            tree_toggled: HashSet::new(),
            pending_tree_section: None,
            tree_rows: Vec::new(),
            tree_list: ListState::new(0, ListAlignment::Top, px(200.)),
            tree_enter: None,
            tree_focus,
            tree_cursor: None,
            tree_fill: HashSet::new(),
            tree_sections: HashMap::new(),
            help_menu_open: false,
            display_menu_open: false,
            version_copied: false,
            version_copied_seq: 0,
            connection_groups: Vec::new(),
            favorite_in_flight: HashSet::new(),
            databases: HashMap::new(),
            key_counts: HashMap::new(),
            objects: HashMap::new(),
            completion_schemas: HashMap::new(),
            schemas: HashMap::new(),
            routines: HashMap::new(),
            form: None,
            form_restore_focus: None,
            connection_import_dialog: None,
            connection_import_restore_focus: None,
            backup_dialog: None,
            backup_restore_focus: None,
            rewind_dialog: None,
            transfer_dialog: None,
            transfer_restore_focus: None,
            manta_bundle_dialog: None,
            manta_bundle_restore_focus: None,
            profiles_dialog: None,
            profiles_restore_focus: None,
            cloud_discovery_dialog: None,
            cloud_discovery_restore_focus: None,
            right_dock_focus: cx.focus_handle(),
            highlighted_approval: None,
            approvals_scroll: ScrollHandle::new(),
            tab_scroll: ScrollHandle::new(),
            tab_scrolled_for: Cell::new(None),
            tab_list_width: Rc::new(Cell::new(px(0.))),
            tab_align: Rc::default(),
            tab_wheel: Default::default(),
            rename_layout: None,
            data_file_view: None,
            pending_launch: initial_launch,
            linked_sql_cache: HashMap::new(),
            rewind_restore_focus: None,
            delete_confirm: None,
            pro_gate: None,
            group_delete_confirm: None,
            group_edit: None,
            org_edits_in_flight: 0,
            conn_drop: None,
            conn_dragging: None,
            close_export_confirm: None,
            update_restart_confirm: None,
            table_confirm: None,
            flush: Dialogs::default(),
            new_collection_dialog: None,
            new_collection_abort: None,
            table_op_generation: 0,
            table_op_abort: None,
            delete_error: None,
            agents: HashMap::new(),
            asleep,
            waking: HashSet::new(),
            wake_failed: HashMap::new(),
            saving_workspace: false,
            save_error: None,
            pruned_saved_worktrees: false,
            cli_tabs: HashMap::new(),
            tables: HashMap::new(),
            documents: HashMap::new(),
            keyvalues: HashMap::new(),
            key_tabs: KeyTabs::default(),
            sampled_fields: HashMap::new(),
            imports: HashMap::new(),
            import_modal: None,
            new_tables: HashMap::new(),
            er_diagrams: HashMap::new(),
            routine_views: HashMap::new(),
            compare_syncs: HashMap::new(),
            pending_compare_source: HashMap::new(),
            server_dashboards: HashMap::new(),
            queries: HashMap::new(),
            pending_starts: HashMap::new(),
            library,
            run_history,
            saved_delete: None,
            results: HashMap::new(),
            cards: HashMap::new(),
            approval_ui: ApprovalSheetUiState::default(),
            docked_approval_sessions: HashSet::new(),
            right_dock,
            explorer_slot,
            plus_menu,
            settled_menu_open: false,
            tab_drag: None,
            object_drop: None,
            palette,
            focus,
            agent_error: workspace_notice,
            finding_primary: 0,
            account_login: None,
            settings_page: None,
            settings_restore_focus: None,
            usage_store: UsageStore::default(),
            usage_popover_open: false,
            usage_popover_provider: None,
            shortcuts_dialog: None,
            shortcuts_restore_focus: None,
            mcp_token,
            mcp_token_error,
            ui_prefs,
            services,
            frame_timer: (std::env::var("MANTA_GRID_TIMING").as_deref() == Ok("1"))
                .then(|| Rc::new(Cell::new(None))),
            window_active: window.is_window_active(),
            peek: None,
            status_timer: false,
            status_tick: false,
            age_ticks: 0,
            update: UpdateModel::default(),
            update_kind: InstallKind::Source,
            update_download_gen: 0,
            update_restarting: false,
            update_detecting: false,
            star: StarCard::Hidden,
            _tasks: Vec::new(),
            _watches: watches,
        };
        shell.reload_connections(cx);
        shell.sync_linked_connection_folders_on_startup(cx);
        shell.open_initial_data_file_if_requested(window, cx);
        shell.start_bridge_wiring(ui_events, window, cx);
        shell.start_usage_polling(window, cx);
        shell.start_workspace_saving(cx);
        shell.start_update_checks(cx);
        shell.start_star_prompt(cx);
        shell.schedule_license_validation(cx);
        shell
    }

    /// Saves the workspace every second when it changed, and once more on quit or when the
    /// shell is dropped. A second instance (no workspace lock) never saves.
    fn start_workspace_saving(&mut self, cx: &mut Context<Self>) {
        if self.services.workspace.is_err() {
            return;
        }
        self._tasks.push(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this
                    .update(cx, |shell, cx| shell.save_workspace(cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
        self._watches.push(cx.on_app_quit(|shell, _| {
            shell.save_workspace_now();
            shell.install_update_on_quit();
            async {}
        }));
        // Closing the last window (Linux, Windows) drops the shell before quit observers run.
        // Saving twice writes the same file once.
        self._watches.push(cx.on_release(|shell, _| {
            shell.save_workspace_now();
            shell.install_update_on_quit();
        }));
    }

    /// Quitting with an update staged installs it, without reopening. The phase becomes
    /// `Idle` (Restart to Update leaves it so too), so this never swaps twice.
    fn install_update_on_quit(&mut self) {
        if let Phase::Ready { prepared, .. } = &self.update.phase
            && matches!(prepared, Prepared::Swap { .. })
        {
            install_on_quit(prepared);
            self.update.phase = Phase::Idle;
        }
    }

    /// Captures the workspace (running agents only) and serializes it for `store`.
    fn workspace_snapshot(&self, store: &WorkspaceStore) -> std::io::Result<Snapshot> {
        let agents = &self.agents;
        let saved = self.state.capture(
            |_, _, session_id| {
                agents
                    .get(session_id)
                    .filter(|a| a.exit.is_none())
                    .map(|a| a.record.clone())
            },
            &self.asleep,
        );
        store.snapshot(&saved)
    }

    /// Writes the workspace on a background thread when it changed; one write at a time,
    /// so a tick during a write leaves the latest state to the next tick.
    fn save_workspace(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.services.workspace.as_ref().ok().cloned() else {
            return;
        };
        if self.saving_workspace {
            return;
        }
        let snap = match self.workspace_snapshot(&store) {
            Ok(snap) => snap,
            Err(e) => return self.note_save_result(Err(e)),
        };
        self.saving_workspace = true;
        let write = cx
            .background_executor()
            .spawn(async move { store.write(&snap) });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |shell, _| {
                shell.saving_workspace = false;
                shell.note_save_result(result);
            })
            .ok();
        })
        .detach();
    }

    /// Writes the workspace before returning (quit, window release), after any background
    /// write; the store never lets that older write replace this one.
    fn save_workspace_now(&mut self) {
        let Some(store) = self.services.workspace.as_ref().ok().cloned() else {
            return;
        };
        let result = self
            .workspace_snapshot(&store)
            .and_then(|snap| store.write(&snap));
        self.note_save_result(result);
    }

    /// Logs a failed save once per distinct error.
    fn note_save_result(&mut self, result: std::io::Result<()>) {
        match result {
            Ok(()) => self.save_error = None,
            Err(e) => {
                let error = e.to_string();
                if self.save_error.as_ref() != Some(&error) {
                    log::warn!("cannot save the workspace: {error}");
                }
                self.save_error = Some(error);
            }
        }
    }

    /// Forwards the bridge's UI events and the approval events into the workspace, seeds the
    /// cards from the approvals already pending, and refreshes the cards every second (wait
    /// and TTL countdowns, finished cards leaving).
    fn start_bridge_wiring(
        &mut self,
        ui_events: Option<UnboundedReceiver<UiEvent>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(mut rx) = ui_events {
            self._tasks.push(cx.spawn_in(window, async move |this, cx| {
                while let Some(event) = rx.recv().await {
                    if this
                        .update_in(cx, |shell, window, cx| {
                            if let UiEvent::Launch { args } = event {
                                shell.open_launch_args(args, window, cx);
                                return;
                            }
                            if let UiEvent::AgentStatus {
                                worktree,
                                agent_session_id,
                                status,
                                provider_session_id,
                                ..
                            } = event
                            {
                                shell.apply_agent_status(
                                    &worktree,
                                    &agent_session_id,
                                    status,
                                    provider_session_id,
                                    cx,
                                );
                                return;
                            }
                            let connections = &shell.connections;
                            shell
                                .state
                                .apply_ui_event(event, |id| connection_data_model(connections, id));
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }

        let approvals = self.services.approvals.clone();
        let mut rx = approvals.subscribe();
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let seed = approvals.all_pending().await;
            if this
                .update(cx, |shell, cx| shell.resync_approvals(seed, cx))
                .is_err()
            {
                return;
            }
            loop {
                let applied = match rx.recv().await {
                    Ok(ApprovalEvent::Changed(record)) => this
                        .update_in(cx, |shell, window, cx| {
                            shell.on_approval_changed(record, window, cx)
                        }),
                    Err(RecvError::Lagged(_)) => {
                        let pending = approvals.all_pending().await;
                        this.update(cx, |shell, cx| shell.resync_approvals(pending, cx))
                    }
                    Err(RecvError::Closed) => break,
                };
                if applied.is_err() {
                    break;
                }
            }
        }));

        self._tasks.push(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |shell, cx| shell.tick(cx)).is_err() {
                    break;
                }
                // Observers ran when the update above returned.
                this.update(cx, |shell, _| shell.status_tick = false).ok();
            }
        }));
    }

    fn schedule_license_validation(&mut self, cx: &mut Context<Self>) {
        self._tasks.push(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            loop {
                let Ok(req) = this.update(cx, |_, cx| {
                    let pk = manta_app::license::PUBLIC_KEY?;
                    let status = manta_app::license::current(cx);
                    let now = chrono::Utc::now().timestamp();
                    if !manta_app::license::should_revalidate(&status, now) {
                        return None;
                    }
                    let lease = match status {
                        manta_app::license::LicenseStatus::Pro(l)
                        | manta_app::license::LicenseStatus::Lapsed(l) => l,
                        manta_app::license::LicenseStatus::Free
                        | manta_app::license::LicenseStatus::Invalid(_) => return None,
                    };
                    let key = manta_app::license::current_key(cx)?;
                    Some((pk, key, lease.activation_id, lease.device_id))
                }) else {
                    break;
                };

                if let Some((pk, key, activation_id, device_id)) = req {
                    let api_base = manta_app::license::http::api_base();
                    let key_req = key.clone();
                    let act_req = activation_id.clone();
                    let outcome = cx
                        .background_executor()
                        .spawn(async move {
                            let dev_name = manta_app::license::device::device_name();
                            manta_app::license::http::request_validate(
                                &api_base,
                                &pk,
                                &key_req,
                                &act_req,
                                &device_id,
                                &dev_name,
                            )
                        })
                        .await;

                    let alive = this
                        .update(cx, |_, cx| {
                            let still_same = manta_app::license::current_key(cx).as_deref()
                                == Some(key.as_str())
                                && matches!(
                                    manta_app::license::current(cx),
                                    manta_app::license::LicenseStatus::Pro(cur)
                                        | manta_app::license::LicenseStatus::Lapsed(cur)
                                        if cur.activation_id == activation_id
                                );
                            match outcome {
                                manta_app::license::http::ValidateOutcome::Active {
                                    lease_token,
                                    lease,
                                } => {
                                    if still_same
                                        && let Err(e) = manta_app::license::apply_activated(
                                            &key,
                                            &lease_token,
                                            lease,
                                            cx,
                                        )
                                    {
                                        log::warn!("license re-check apply failed: {e}");
                                    }
                                }
                                manta_app::license::http::ValidateOutcome::RevokedOrDeactivated(
                                    msg,
                                ) => {
                                    if still_same {
                                        manta_app::license::apply_revoked(&msg, cx);
                                    }
                                }
                                manta_app::license::http::ValidateOutcome::TransientError(e) => {
                                    log::warn!("license re-check skipped: {e}");
                                }
                            }
                        })
                        .is_ok();
                    if !alive {
                        break;
                    }
                }

                cx.background_executor()
                    .timer(Duration::from_secs(86_400))
                    .await;
            }
        }));
    }

    fn resync_approvals(&mut self, pending: Vec<ApprovalRecord>, cx: &mut Context<Self>) {
        let existing_ids: HashSet<String> = self
            .state
            .all_cards()
            .map(|r| r.request.id.clone())
            .collect();
        for record in &pending {
            if record.state == ApprovalState::Pending
                && !existing_ids.contains(&record.request.id)
            {
                self.approval_ui
                    .on_new_pending(&record.request.agent_session_id);
            }
            if let Some((card, _)) = self.cards.get(&record.request.id) {
                let record = record.clone();
                card.update(cx, |card, cx| card.set_record(record, cx));
            }
        }
        self.state.resync_approvals(pending);
        self.drop_stale_cards();
        cx.notify();
    }

    /// Applies one approval change; a new pending approval raises an OS notification while
    /// the window is in the background. It never opens or switches the right panel.
    fn on_approval_changed(
        &mut self,
        record: ApprovalRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((card, _)) = self.cards.get(&record.request.id) {
            let record = record.clone();
            card.update(cx, |card, cx| card.set_record(record, cx));
        }
        let new = self
            .state
            .apply_approval_event(ApprovalEvent::Changed(record.clone()), now_ms());
        if new {
            self.approval_ui
                .on_new_pending(&record.request.agent_session_id);
        }
        if new && !window.is_window_active() {
            self.notify_os(&record);
        }
        self.drop_stale_cards();
        cx.notify();
    }

    /// Shows an OS notification without the SQL (see [`notification_body`]); failures are
    /// only logged.
    fn notify_os(&self, record: &ApprovalRecord) {
        let conn = &record.request.worktree.connection_id;
        let name = self
            .connection(conn)
            .map_or(conn.as_str(), |c| c.name.as_str());
        let body = notification_body(record, name);
        self.services.runtime.spawn_blocking(move || {
            if let Err(err) = notify_rust::Notification::new()
                .appname("Manta")
                .summary(tr("Manta: write approval needed"))
                .body(&body)
                .show()
            {
                log::debug!("approval notification failed: {err}");
            }
        });
    }

    /// Once a second: while cards are on screen, lets finished cards go and redraws the
    /// countdowns; every 30s, refreshes the sidebar's agent ages.
    fn tick(&mut self, cx: &mut Context<Self>) {
        let pruned = self.state.prune_finished(now_ms());
        if pruned {
            self.drop_stale_cards();
        }
        let cards = pruned || !self.cards.is_empty();
        if cards {
            for (card, _) in self.cards.values() {
                card.update(cx, |_, cx| cx.notify());
            }
            cx.notify();
        }
        // Every 30s the sidebar's agent ages move on; only the panes that show status re-render.
        self.age_ticks = (self.age_ticks + 1) % 30;
        if !cards && self.age_ticks == 0 && !self.agents.is_empty() {
            self.status_tick = true;
            cx.notify();
        }
    }

    /// Drops the views of cards no longer on screen in any worktree.
    fn drop_stale_cards(&mut self) {
        let live: HashSet<&str> = self
            .state
            .all_cards()
            .map(|r| r.request.id.as_str())
            .collect();
        let live_sessions: HashSet<&str> = self
            .agents
            .keys()
            .map(String::as_str)
            .chain(
                self.state
                    .all_cards()
                    .map(|r| r.request.agent_session_id.as_str()),
            )
            .collect();
        self.cards.retain(|id, _| live.contains(id.as_str()));
        self.approval_ui.prune(&live, &live_sessions);
    }

    /// Starts the active worktree's asleep Agent and Cli tabs, each once.
    fn ensure_woken_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.update_restarting {
            return;
        }
        // Waits for the connection list: both launches need the connection.
        let Some(key) = self
            .state
            .active_worktree_key()
            .filter(|k| self.connection(&k.connection_id).is_some())
            .cloned()
        else {
            return;
        };
        let due: Vec<(TabId, Option<AgentId>)> = self
            .asleep
            .iter()
            .filter(|(slot, _)| slot.0 == key && !self.waking.contains(*slot))
            .map(|((_, tab), wake)| match wake {
                Wake::Agent(rec) => (*tab, Some(rec.agent.clone())),
                Wake::Cli => (*tab, None),
            })
            .collect();
        for (tab, agent) in due {
            self.waking.insert((key.clone(), tab));
            match agent {
                Some(id) => self.launch_agent(id, Some(tab), window, cx),
                None => self.launch_db_cli(Some(tab), window, cx),
            }
        }
    }

    /// Forgets asleep tab `tab` of `key`; false when its start was not under way (it never
    /// began, or the tab was closed meanwhile).
    fn end_wake(&mut self, key: &WorktreeKey, tab: TabId) -> bool {
        let slot = (key.clone(), tab);
        self.asleep.remove(&slot);
        self.wake_failed.remove(&slot);
        self.waking.remove(&slot)
    }

    /// Shows in its pane why asleep tab `tab` of `key` did not start; it keeps its record
    /// (still saved). Nothing happens for a tab closed meanwhile.
    fn fail_wake(&mut self, key: &WorktreeKey, tab: TabId, error: String, cx: &mut Context<Self>) {
        let slot = (key.clone(), tab);
        if self.waking.contains(&slot) {
            self.wake_failed.insert(slot, error);
            cx.notify();
        }
    }

    /// A launch failed with `cause`: shown in the pane of restored tab `into`, else as
    /// `banner` above the workspace.
    fn launch_failed(
        &mut self,
        key: &WorktreeKey,
        into: Option<TabId>,
        banner: String,
        cause: String,
        cx: &mut Context<Self>,
    ) {
        match into {
            Some(tab) => self.fail_wake(key, tab, cause, cx),
            None => {
                self.agent_error = Some(banner);
                cx.notify();
            }
        }
    }

    /// Retry in a failed tab's pane: the next render starts it again.
    pub(crate) fn retry_wake(&mut self, key: &WorktreeKey, tab: TabId, cx: &mut Context<Self>) {
        let slot = (key.clone(), tab);
        self.wake_failed.remove(&slot);
        self.waking.remove(&slot);
        cx.notify();
    }

    /// Creates the views of any worktree's approval cards that have none yet.
    fn ensure_cards(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let missing: Vec<(WorktreeKey, ApprovalRecord)> = self
            .state
            .worktrees()
            .flat_map(|(key, wt)| {
                wt.cards()
                    .filter(|r| !self.cards.contains_key(&r.request.id))
                    .map(|r| (key.clone(), r.clone()))
            })
            .collect();
        for (key, record) in missing {
            let conn = self.connection(&key.connection_id);
            let access = conn.map_or(AccessMode::ApprovalRequired, |c| c.access_mode);
            let location: SharedString = format!(
                "{}/{}",
                conn.map_or(key.connection_id.as_str(), |c| c.name.as_str()),
                key.database
            )
            .into();
            let id = record.request.id.clone();
            let (approvals, runtime) = (
                self.services.approvals.clone(),
                self.services.runtime.clone(),
            );
            let meta = CardMeta {
                access,
                env_tag: conn.map_or(EnvTag::Local, |c| c.env_tag),
                agent_icon: self
                    .agents
                    .get(&record.request.agent_session_id)
                    .map_or(IconName::Bot.into(), |a| agent_icon(&a.id)),
                location,
            };
            let session_id = record.request.agent_session_id.clone();
            let card = cx.new(|cx| ApprovalCard::new(record, meta, approvals, runtime, window, cx));
            let target = key.clone();
            let dismissed = {
                let id = id.clone();
                cx.subscribe(&card, move |shell, _, _: &DismissCard, cx| {
                    shell.state.worktree_mut(&target).dismiss_card(&id);
                    shell.drop_stale_cards();
                    cx.notify();
                })
            };
            let sheet_action = cx.subscribe(&card, move |shell, _, action: &SheetAction, cx| {
                match action {
                    SheetAction::Collapse => {
                        shell.toggle_approval_sheet_collapse(session_id.clone(), cx);
                    }
                    SheetAction::StepPager(delta) => {
                        shell.step_approval_sheet(session_id.clone(), *delta, cx);
                    }
                }
            });
            self.cards.insert(id, (card, [dismissed, sheet_action]));
        }
    }

    pub(crate) fn connection_env_tag(&self, connection_id: &str) -> EnvTag {
        self.connection(connection_id)
            .map_or(EnvTag::Local, |c| c.env_tag)
    }

    /// Synchronizes which agent sessions are docked on screen in this frame and sets each
    /// `ApprovalCard`'s `CardPresentation` before `workspace_pane` and `right_dock` paint.
    fn sync_approval_sheets(&mut self, window: &Window, cx: &mut Context<Self>) {
        let mut docked_sessions = HashSet::new();
        if self.data_file_view.is_none() {
            for session_id in self.agents.keys() {
                if self.agent_pane_drawn(session_id) {
                    docked_sessions.insert(session_id.clone());
                }
            }
            if workspace_pane::shown_worktree(self).is_some()
                && let Some(peek) = &self.peek
                && self.agents.contains_key(&peek.session)
            {
                docked_sessions.insert(peek.session.clone());
            }
        }

        let viewport = window.viewport_size();
        let viewport_w = f32::from(viewport.width);
        let viewport_h = f32::from(viewport.height);
        let scale = ui_scale_factor(cx);
        let sidebar_w = if self.ui_prefs.explorer_collapsed {
            0.0
        } else {
            EXPLORER_DEFAULT_WIDTH * scale
        };
        let dock_w = if self.right_dock.open {
            RIGHT_DOCK_DEFAULT_WIDTH * scale
        } else {
            0.0
        };
        let stage_w = (viewport_w - sidebar_w - dock_w).max(0.0);
        let stage_h = (viewport_h - 64.0 * scale).max(200.0);

        let ordered = self.state.ordered_cards();
        let active_ids = active_docked_card_ids(&ordered, &docked_sessions, &self.approval_ui);
        let mut presentations: HashMap<String, CardPresentation> = HashMap::new();
        for session_id in &docked_sessions {
            if self.approval_ui.is_collapsed(session_id) {
                continue;
            }
            let Some((active, index, total)) =
                self.approval_ui.active_for_session(session_id, &ordered)
            else {
                continue;
            };
            let (pane_w, pane_h) = if self.peek.as_ref().is_some_and(|p| p.session == *session_id)
                && !self.agent_pane_drawn(session_id)
            {
                ((stage_w - 68.0).max(0.0), (stage_h - 86.0).max(200.0))
            } else if let Some(agent) = self.agents.get(session_id)
                && let Some((_, wt)) = workspace_pane::shown_worktree(self)
            {
                let root = wt
                    .layouts()
                    .active()
                    .and_then(|id| wt.layouts().visible_root(id));
                let w_share = root
                    .and_then(|r| Self::axis_share_of_tab(r, agent.tab, SplitAxis::Horizontal))
                    .unwrap_or(1.0);
                let h_share = root
                    .and_then(|r| Self::axis_share_of_tab(r, agent.tab, SplitAxis::Vertical))
                    .unwrap_or(1.0);
                (stage_w * w_share, (stage_h * h_share - 34.0).max(160.0))
            } else {
                (stage_w, stage_h)
            };
            presentations.insert(
                active.request.id.clone(),
                CardPresentation::Docked {
                    wide: pane_w >= 720.0,
                    max_h_px: docked_sheet_max_height(pane_h).round() as u16,
                    index,
                    total,
                    foreign: self
                        .agents
                        .get(session_id)
                        .is_some_and(|a| a.worktree != active.request.worktree),
                },
            );
        }

        for (id, (card, _)) in &self.cards {
            let presentation = if active_ids.contains(id) {
                presentations
                    .get(id)
                    .copied()
                    .unwrap_or(CardPresentation::Drawer)
            } else {
                CardPresentation::Drawer
            };
            card.update(cx, |c, _| c.set_presentation(presentation));
        }
        self.docked_approval_sessions = docked_sessions;
    }

    fn axis_share_of_tab(node: &SplitNode, tab: TabId, target_axis: SplitAxis) -> Option<f32> {
        match node {
            SplitNode::Leaf(t) => (*t == tab).then_some(1.0),
            SplitNode::Split {
                axis,
                sizes,
                children,
            } => {
                let fallback = 1.0 / children.len().max(1) as f32;
                for (i, child) in children.iter().enumerate() {
                    if let Some(sub) = Self::axis_share_of_tab(child, tab, target_axis) {
                        return Some(if *axis == target_axis {
                            sub * sizes.get(i).copied().unwrap_or(fallback)
                        } else {
                            sub
                        });
                    }
                }
                None
            }
        }
    }

    pub(crate) fn toggle_approval_sheet_collapse(
        &mut self,
        session_id: String,
        cx: &mut Context<Self>,
    ) {
        self.approval_ui.toggle_collapsed(&session_id);
        cx.notify();
    }

    pub(crate) fn step_approval_sheet(
        &mut self,
        session_id: String,
        delta: isize,
        cx: &mut Context<Self>,
    ) {
        let ordered = self.state.ordered_cards();
        self.approval_ui.step_session(&session_id, &ordered, delta);
        cx.notify();
    }

    pub(crate) fn focus_docked_approval(
        &mut self,
        session_id: String,
        approval_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.approval_ui.select_approval(&session_id, approval_id);
        let is_peeked = self.data_file_view.is_none()
            && workspace_pane::shown_worktree(self).is_some()
            && self.peek.as_ref().is_some_and(|p| p.session == session_id);
        if self.data_file_view.is_some() || (!self.agent_pane_drawn(&session_id) && !is_peeked) {
            self.focus_agent(&session_id, window, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn review_toast_approval(
        &mut self,
        approval_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session_id = self
            .state
            .ordered_cards()
            .into_iter()
            .find(|r| r.request.id == approval_id)
            .map(|r| r.request.agent_session_id.clone());
        let Some(session_id) = session_id else {
            return;
        };
        if self.data_file_view.is_some() || !self.agents.contains_key(&session_id) {
            self.review_approval(approval_id, cx);
        } else {
            self.focus_docked_approval(session_id, approval_id, window, cx);
        }
    }

    pub(crate) fn dismiss_approval_toast(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        self.approval_ui.dismiss_toast(ids);
        cx.notify();
    }

    /// Creates the views of the active worktree's Result tabs that have none yet.
    fn ensure_result_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let Some(worktree) = self.state.worktree(&key) else {
            return;
        };
        let conn = self.connection(&key.connection_id).cloned();
        let missing: Vec<(TabId, manta_core::driver::QueryResult)> = worktree
            .results
            .iter()
            .filter(|(id, _)| !self.results.contains_key(&(key.clone(), **id)))
            .map(|(id, result)| (*id, result.clone()))
            .collect();
        for (id, result) in missing {
            let view = cx.new(|cx| ResultGrid::new_tab(result, window, cx));
            view.update(cx, |rg, cx| {
                rg.set_export_context(key.clone(), conn.as_ref(), &self.services, cx);
            });
            let [insp_sub, density_sub] = self.subscribe_inspector_and_density(&view, cx);
            let modal_sub = self.subscribe_hoisted_modal(&view, cx);
            self.results
                .insert((key.clone(), id), (view, vec![insp_sub, density_sub, modal_sub]));
        }
    }

    fn subscribe_hoisted_modal<V>(&self, view: &Entity<V>, cx: &mut Context<Self>) -> Subscription
    where
        V: EventEmitter<HoistedModalChanged> + 'static,
    {
        cx.subscribe(view, |_, _, _: &HoistedModalChanged, cx| {
            cx.notify();
        })
    }

    fn subscribe_inspector_and_density<V>(
        &self,
        view: &Entity<V>,
        cx: &mut Context<Self>,
    ) -> [Subscription; 2]
    where
        V: EventEmitter<RequestInspectorToggle> + EventEmitter<RequestCompactDensity> + 'static,
    {
        let insp_sub = cx.subscribe(view, move |this, _, event: &RequestInspectorToggle, cx| {
            match event {
                RequestInspectorToggle::Toggle => {
                    if this.right_dock.open && this.right_dock.tab == RightDockTab::Inspector {
                        this.close_right_dock(cx);
                    } else {
                        this.open_right_dock_tab(RightDockTab::Inspector, cx);
                    }
                }
                RequestInspectorToggle::Open => {
                    this.open_right_dock_tab(RightDockTab::Inspector, cx);
                }
                RequestInspectorToggle::Close => {
                    this.close_right_dock(cx);
                }
                RequestInspectorToggle::SyncDock => {
                    this.sync_inspector_flags(cx);
                    cx.notify();
                }
            }
        });
        let density_sub = cx.subscribe(view, move |this, _, _: &RequestCompactDensity, cx| {
            this.toggle_compact_density(cx);
        });
        [insp_sub, density_sub]
    }

    /// The agent terminal's OSC title when non-blank, else the numbered agent name.
    pub(crate) fn agent_title(&self, session_id: &str) -> Option<String> {
        let name = self.agent_name(session_id)?;
        let osc = self.agents.get(session_id)?.title.as_deref();
        Some(manta_app::agent::display_title(
            osc.map(manta_app::agent_status::strip_status_mark),
            &name,
        ))
    }

    /// The agent's label, numbered among the same-kind agents of its worktree
    /// (`Claude Code 2`), with its exit status once it exited.
    fn agent_label(&self, session_id: &str) -> Option<String> {
        let name = self.agent_title(session_id)?;
        Some(self.agents.get(session_id)?.label(&name))
    }

    /// The agent's name, numbered among the same-kind agents of its worktree (`Claude Code 2`).
    fn agent_name(&self, session_id: &str) -> Option<String> {
        let agent = self.agents.get(session_id)?;
        let sessions = self
            .state
            .worktree(&agent.worktree)
            .map(|wt| wt.live_agents.as_slice())
            .unwrap_or_default();
        let named: Vec<(&str, &str)> = sessions
            .iter()
            .filter_map(|s| Some((s.as_str(), self.agents.get(s)?.agent_name.as_str())))
            .collect();
        let names: Vec<&str> = named.iter().map(|(_, name)| *name).collect();
        let name = named
            .iter()
            .zip(numbered_agent_labels(&names))
            .find_map(|((s, _), label)| (*s == session_id).then_some(label))
            .unwrap_or_else(|| agent.agent_name.to_string());
        Some(name)
    }

    /// Hands the connection names to the run history (it shows them for other connections).
    fn sync_history_names(&self, cx: &mut Context<Self>) {
        let Loadable::Ready(list) = &self.connections else {
            return;
        };
        let names = list
            .iter()
            .map(|c| (c.id.clone(), c.name.clone()))
            .collect();
        self.run_history
            .update(cx, |history, cx| history.set_connection_names(names, cx));
    }

    fn is_read_only(&self, key: &WorktreeKey) -> bool {
        self.connection(&key.connection_id)
            .is_some_and(|c| c.access_mode == AccessMode::ReadOnly)
    }

    fn active_read_only(&self) -> bool {
        self.state
            .active_worktree_key()
            .is_some_and(|k| self.is_read_only(k))
    }

    fn active_engine(&self) -> Option<EngineKind> {
        let key = self.state.active_worktree_key()?;
        self.connection(&key.connection_id).map(|c| c.engine)
    }

    /// Every agent across connections, for the sidebar's Agents section.
    pub(crate) fn agent_rows(&self) -> Vec<manta_app::sidebar::AgentRow> {
        self.agents
            .iter()
            .filter_map(|(session_id, agent)| {
                Some(manta_app::sidebar::AgentRow {
                    session_id: session_id.clone(),
                    worktree: agent.worktree.clone(),
                    title: self.agent_title(session_id)?,
                    connection_name: manta_app::sidebar::connection_label(
                        self.connection(&agent.worktree.connection_id)
                            .map(|c| c.name.as_str()),
                        &agent.worktree.connection_id,
                    ),
                    state: agent.tracker.state(),
                    changed_at_ms: agent.tracker.changed_at(),
                    pending: self.pending_approvals(session_id),
                    settled: self.state.worktree(&agent.worktree).is_some_and(|wt| {
                        wt.layouts()
                            .layout_of(agent.tab)
                            .and_then(|l| wt.layouts().get(l))
                            .is_some_and(|l| l.settled.is_some())
                    }),
                })
            })
            .collect()
    }

    /// Pending Manta approvals of agent `session_id`.
    fn pending_approvals(&self, session_id: &str) -> usize {
        if !self.agents.contains_key(session_id) {
            return 0;
        }
        self.state.session_pending_count(session_id)
    }

    pub(crate) fn agent_state(&self, session_id: &str) -> Option<AgentState> {
        Some(self.agents.get(session_id)?.tracker.state())
    }

    /// Whether the agent's pane is drawn in the shown worktree: its tab active and not hidden
    /// by another pane's zoom.
    pub(crate) fn agent_pane_drawn(&self, session_id: &str) -> bool {
        let Some(agent) = self.agents.get(session_id) else {
            return false;
        };
        self.tab_drawn(&agent.worktree, agent.tab)
    }

    fn tab_drawn(&self, worktree: &WorktreeKey, tab: TabId) -> bool {
        workspace_pane::shown_worktree(self).is_some_and(|(key, wt)| {
            let layouts = wt.layouts();
            key == worktree
                && !layouts.shown_tabs().is_empty()
                && layouts.active().is_some_and(|id| {
                    layouts.layout_of(tab) == Some(id)
                        && layouts
                            .get(id)
                            .is_some_and(|l| l.zoomed.is_none_or(|z| z == tab))
                })
        })
    }

    /// Spec Call 4: the window is active and the agent's pane is drawn or peeked (no settings
    /// page over it).
    pub(crate) fn agent_is_looked(&self, session_id: &str) -> bool {
        self.window_active
            && self.settings_page.is_none()
            && (self.agent_pane_drawn(session_id)
                || self.peek.as_ref().is_some_and(|p| p.session == session_id))
    }

    /// A sidebar row click: whether it opens a peek (spec Call 7) rather than going to the agent.
    pub(crate) fn click_peeks(&self, session_id: &str, secondary: bool, settled: bool) -> bool {
        let same_worktree = self.agents.get(session_id).is_some_and(|a| {
            workspace_pane::shown_worktree(self).is_some_and(|(key, _)| key == &a.worktree)
        });
        manta_app::sidebar::should_peek(
            secondary,
            settled,
            self.agent_pane_drawn(session_id),
            same_worktree,
        )
    }

    pub(crate) fn peek_agent(
        &mut self,
        session_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self.agents.get(session_id) else {
            return;
        };
        let Some((key, wt)) = workspace_pane::shown_worktree(self) else {
            return;
        };
        self.peek = Some(Peek {
            session: session_id.to_string(),
            key: key.clone(),
            layout: wt.layouts().active(),
        });
        agent.terminal.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Closes the peek and gives the keyboard back to the active layout's focused pane.
    pub(crate) fn close_peek(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(peek) = self.peek.take() else {
            return;
        };
        // Only when the user was typing in the peek; a dialog or palette keeps its focus.
        let in_peek = self.agents.get(&peek.session).is_some_and(|a| {
            a.terminal.focus_handle(cx).contains_focused(window, cx)
        });
        if !in_peek {
            cx.notify();
            return;
        }
        if let Some(pane) = self.state.worktree(&peek.key).and_then(|wt| wt.active_tab()) {
            self.activate_tab(&peek.key, pane, window, cx);
        }
        cx.notify();
    }

    /// The peek's `↗ Go To`: its tab returns to the row, is shown and focused.
    pub(crate) fn peek_go_to(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(peek) = self.peek.take() else {
            return;
        };
        if let Some(agent) = self.agents.get(&peek.session) {
            let (key, tab) = (agent.worktree.clone(), agent.tab);
            let worktree = self.state.worktree_mut(&key);
            if let Some(layout) = worktree.layouts().layout_of(tab) {
                worktree.unsettle_layout(layout);
            }
        }
        self.focus_agent(&peek.session, window, cx);
    }

    /// Drops a peek whose agent is gone, whose tab or worktree was switched, or whose pane is
    /// now drawn (its terminal is drawn in one place only).
    fn drop_stale_peek(&mut self) {
        let Some(peek) = &self.peek else {
            return;
        };
        let stale = !self.agents.contains_key(&peek.session)
            || workspace_pane::shown_worktree(self)
                .is_none_or(|(k, wt)| k != &peek.key || wt.layouts().active() != peek.layout)
            || self.agent_pane_drawn(&peek.session);
        if stale {
            self.peek = None;
        }
    }

    /// Hands each agent's tracker its pending approval and whether it is looked at, when they
    /// changed. Runs on every render, so tab, zoom, worktree, approval and window activation
    /// changes all reach it.
    fn sync_agent_status(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.window_active = window.is_window_active();
        self.drop_stale_peek();
        let now = now_ms();
        let inputs: Vec<(String, bool, bool)> = self
            .agents
            .keys()
            .map(|id| {
                let pending = self.pending_approvals(id) > 0;
                (id.clone(), self.agent_is_looked(id), pending)
            })
            .collect();
        for (id, looked, pending) in inputs {
            let Some(agent) = self.agents.get_mut(&id) else {
                continue;
            };
            if agent.looked != looked {
                agent.looked = looked;
                agent.tracker.set_looked(looked, now);
            }
            if agent.approval_pending != pending {
                agent.approval_pending = pending;
                self.track_status(&id, |tracker| tracker.set_approval_pending(pending, now));
            }
        }
        self.ensure_status_timer(cx);
    }

    /// Some agent's status can still change with time alone: Working (its title stops
    /// spinning) or a looked-at Done (it turns Idle).
    fn status_needs_time(&self) -> bool {
        self.agents.values().any(|a| match a.tracker.state() {
            AgentState::Working => true,
            AgentState::Done => a.looked,
            _ => false,
        })
    }

    /// Feeds a hook report to its agent tab's tracker. Unknown sessions are ignored. Moves no
    /// focus, tab or worktree; notifies like a title change so status-showing slots repaint.
    fn apply_agent_status(
        &mut self,
        worktree: &WorktreeKey,
        session_id: &str,
        status: manta_core::ipc::ReportedStatus,
        provider_session_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self
            .agents
            .get_mut(session_id)
            .filter(|a| &a.worktree == worktree)
        else {
            return;
        };
        note_reported_session(&mut agent.record, provider_session_id);
        self.track_status(session_id, |tracker| tracker.on_hook(status.into(), now_ms()));
        self.ensure_status_timer(cx);
        cx.notify();
    }

    /// Runs `change` on an agent's tracker. When that turns it NeedsYou, its layout leaves the
    /// settled set (a pending approval is never hidden); nothing is activated or focused.
    fn track_status(&mut self, session_id: &str, change: impl FnOnce(&mut StatusTracker)) {
        let Some(agent) = self.agents.get_mut(session_id) else {
            return;
        };
        let before = agent.tracker.state();
        change(&mut agent.tracker);
        if !manta_app::agent_status::turned_needs_you(before, agent.tracker.state()) {
            return;
        }
        let (key, tab) = (agent.worktree.clone(), agent.tab);
        let worktree = self.state.worktree_mut(&key);
        if let Some(layout) = worktree.layouts().layout_of(tab) {
            worktree.unsettle_layout(layout);
        }
    }

    /// Starts the 500ms status tick unless it runs or nothing needs it; it stops once nothing
    /// does. Its notify skips the panes that show no agent status (see `status_tick`).
    fn ensure_status_timer(&mut self, cx: &mut Context<Self>) {
        if self.status_timer || !self.status_needs_time() {
            return;
        }
        self.status_timer = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let Ok(more) = this.update(cx, |shell, cx| {
                    let now = now_ms();
                    let mut changed = false;
                    for agent in shell.agents.values_mut() {
                        changed |= agent.tracker.tick(now);
                    }
                    if changed {
                        shell.status_tick = true;
                        cx.notify();
                    }
                    shell.status_timer = shell.status_needs_time();
                    shell.status_timer
                }) else {
                    break;
                };
                // Observers ran when the update above returned.
                this.update(cx, |shell, _| shell.status_tick = false).ok();
                if !more {
                    break;
                }
            }
        })
        .detach();
    }

    pub(crate) fn connection(&self, id: &str) -> Option<&ConnectionConfig> {
        match &self.connections {
            Loadable::Ready(list) => list.iter().find(|c| c.id == id),
            _ => None,
        }
    }

    /// Hands the result of a background job to `done` on the UI thread, then re-renders.
    fn on_done<T: Send + 'static>(
        cx: &mut Context<Self>,
        job: JoinHandle<Result<T, LoadError>>,
        done: impl FnOnce(&mut Self, Result<T, LoadError>, &mut Context<Self>) + 'static,
    ) {
        cx.spawn(async move |this, cx| {
            let result = job
                .await
                .unwrap_or_else(|e| Err(LoadError::Other(trf!("background task failed: {err}", err = e))));
            this.update(cx, |shell, cx| {
                done(shell, result, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn reload_connections(&mut self, cx: &mut Context<Self>) {
        self.reload_overwritten(Vec::new(), cx);
    }

    /// Reads the saved connections again. One with other settings is treated like an edit in the
    /// form. `overwritten`: the ids whose secrets may be others too.
    fn reload_overwritten(&mut self, overwritten: Vec<String>, cx: &mut Context<Self>) {
        let store = self.services.store.clone();
        let job = self
            .services
            .runtime
            .spawn_blocking(move || {
                store.list().map_err(LoadError::from).map(|list| {
                    // A bad groups file must not hide the connections themselves.
                    let groups = store.list_groups().unwrap_or_else(|e| {
                        log::warn!("could not read connection groups: {e}");
                        manta_drivers::store::reconcile_groups(Vec::new(), &list)
                    });
                    (list, groups)
                })
            });
        Self::on_done(cx, job, move |shell, result, cx| {
            let changed = match (&shell.connections, &result) {
                (Loadable::Ready(old), Ok((new, _))) => changed_connections(old, new, &overwritten),
                _ => Vec::new(),
            };
            // Only a list that loaded proves a saved worktree's connection is gone.
            if let Ok((list, _)) = &result
                && let Some(ids) = first_prune_ids(
                    &mut shell.pruned_saved_worktrees,
                    list.iter().map(|c| c.id.clone()),
                )
            {
                let dropped = shell.state.retain_connections(&ids);
                shell.asleep.retain(|(key, _), _| !dropped.contains(key));
                shell.waking.retain(|(key, _)| !dropped.contains(key));
                shell
                    .wake_failed
                    .retain(|(key, _), _| !dropped.contains(key));
            }
            shell.connections = result
                .map(|(list, groups)| {
                    shell.connection_groups = groups;
                    list
                })
                .into();
            let connections = &shell.connections;
            shell.state.migrate_keyvalue_tabs(|id| {
                connection_data_model(connections, id) == DataModel::KeyValue
            });
            // The views of the table tabs that just became key-value tabs.
            shell.tables.retain(|(key, _), _| {
                connection_data_model(connections, &key.connection_id) != DataModel::KeyValue
            });
            for (old, new, change) in &changed {
                shell.apply_connection_change(old, new, *change, cx);
            }
            shell.sync_history_names(cx);
            shell.sync_mcp_workspace_connections(cx);
            shell.sync_compare_connections(cx);
            shell.sync_card_connections(cx);
            shell.apply_pending_launch(cx);
        });
    }

    fn sync_card_connections(&self, cx: &mut App) {
        let cards_to_sync: Vec<_> = self
            .state
            .all_cards()
            .filter_map(|r| {
                let conn = self.connection(&r.request.worktree.connection_id)?;
                let (card, _) = self.cards.get(&r.request.id)?;
                Some((card.clone(), conn.clone()))
            })
            .collect();
        for (card, conn) in cards_to_sync {
            card.update(cx, |card, cx| card.set_connection(&conn, cx));
        }
    }

    pub(crate) fn select_connection(&mut self, id: String, cx: &mut Context<Self>) {
        if self.has_modal_open(cx) {
            return;
        }
        if let Some((df, _)) = &self.data_file_view
            && df.read(cx).is_dirty()
        {
            df.update(cx, |v, cx| v.prompt_discard(cx));
            return;
        }
        self.dismiss_explorer_popovers();
        self.data_file_view = None;
        self.state.select_connection(id.clone());
        match self.databases.get(&id) {
            Some(Loadable::Ready(dbs)) => {
                let dbs = dbs.clone();
                self.maybe_activate_initial_worktree(&id, &dbs, cx);
            }
            Some(Loadable::Loading) => {}
            None | Some(Loadable::Failed(_)) => {
                self.load_databases(id, cx);
            }
        }
        cx.notify();
    }

    fn load_databases(&mut self, id: String, cx: &mut Context<Self>) {
        self.databases.insert(id.clone(), Loadable::Loading);
        // The sidebar columns are cached views: show `Loading` now, not on some later notify.
        cx.notify();
        let manager = self.services.manager.clone();
        let conn = id.clone();
        let job = self.services.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            Ok::<_, LoadError>(driver.list_databases().await?)
        });
        Self::on_done(cx, job, move |shell, result, cx| {
            shell.finish_load_databases(id, result, cx);
        });
    }

    fn finish_load_databases(
        &mut self,
        id: String,
        result: Result<Vec<String>, LoadError>,
        cx: &mut Context<Self>,
    ) {
        let ready = result.as_ref().ok().cloned();
        self.databases.insert(id.clone(), result.into());
        if let Some(dbs) = ready {
            self.load_key_counts(&id, cx);
            self.maybe_activate_initial_worktree(&id, &dbs, cx);
        }
        self.sync_mcp_dialog_view(cx); // refresh connected dots
    }

    /// Asks a key-value server how many keys its databases have. When it refuses, the sidebar
    /// shows no counts.
    fn load_key_counts(&self, id: &str, cx: &mut Context<Self>) {
        if connection_data_model(&self.connections, id) != DataModel::KeyValue {
            return;
        }
        let (manager, id) = (self.services.manager.clone(), id.to_string());
        let conn = id.clone();
        let job = self.services.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            Ok::<_, LoadError>(driver.execute_read("", "INFO keyspace", None).await?)
        });
        Self::on_done(cx, job, move |shell, result, _| {
            match result {
                Ok(info) => shell.key_counts.insert(id, keyspace_counts(&info)),
                Err(_) => shell.key_counts.remove(&id),
            };
        });
    }

    fn maybe_activate_initial_worktree(
        &mut self,
        id: &str,
        dbs: &[String],
        cx: &mut Context<Self>,
    ) {
        if self.state.selected_connection() != Some(id)
            || self.state.active_worktree_key().is_some()
        {
            return;
        }
        let default_db = self
            .connection(id)
            .and_then(|c| c.default_database.as_deref());
        if let Some(key) = self.state.resolve_initial_worktree(id, default_db, dbs) {
            self.apply_select_worktree(key, cx);
        }
    }

    /// Drops the connection's cached driver (closing it and any SSH tunnel), then connects
    /// afresh: reloads its databases and, once they load, the object trees shown for it.
    fn reconnect(&mut self, id: String, cx: &mut Context<Self>) {
        let manager = self.services.manager.clone();
        let conn = id.clone();
        self.reconnect_after(
            id,
            async move {
                // Closing a dead driver may fail; that must not stop the new connection.
                let _ = manager.disconnect(&conn).await;
            },
            cx,
        );
    }

    /// Runs `drop_driver` on the tokio runtime (it drops the connection's cached driver),
    /// then connects afresh as [`Self::reconnect`] does.
    fn reconnect_after(
        &mut self,
        id: String,
        drop_driver: impl Future<Output = ()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.databases.insert(id.clone(), Loadable::Loading);
        // The sidebar columns are cached views: show `Loading` now, not on some later notify.
        cx.notify();
        let manager = self.services.manager.clone();
        let conn = id.clone();
        let job = self.services.runtime.spawn(async move {
            drop_driver.await;
            let driver = manager.driver(&conn).await?;
            Ok::<_, LoadError>(driver.list_databases().await?)
        });
        Self::on_done(cx, job, move |shell, result, cx| {
            let ready = result.as_ref().ok().cloned();
            shell.databases.insert(id.clone(), result.into());
            shell.sync_mcp_dialog_view(cx); // refresh connected dots
            // Also after a failure: the tab then says why it has no keys.
            shell.views_reconnected(&id, cx);
            if let Some(dbs) = ready {
                shell.load_key_counts(&id, cx);
                shell.maybe_activate_initial_worktree(&id, &dbs, cx);
                let trees: Vec<WorktreeKey> = shell
                    .objects
                    .keys()
                    .filter(|k| k.connection_id == id)
                    .cloned()
                    .collect();
                for key in trees {
                    shell.load_objects(key, cx);
                }
            }
        });
        cx.notify();
    }

    /// Selects a database and loads its objects when not yet loaded.
    pub(crate) fn select_worktree(&mut self, key: WorktreeKey, cx: &mut Context<Self>) {
        if self.has_modal_open(cx) {
            return;
        }
        self.apply_select_worktree(key, cx);
    }

    fn apply_select_worktree(&mut self, key: WorktreeKey, cx: &mut Context<Self>) {
        if let Some((df, _)) = &self.data_file_view
            && df.read(cx).is_dirty()
        {
            df.update(cx, |v, cx| v.prompt_discard(cx));
            return;
        }
        self.data_file_view = None;
        if self.state.active_worktree_key() != Some(&key) {
            self.state.select_worktree(key.clone());
        }
        if let Some((section, conn)) = &self.pending_tree_section
            && *conn == key.connection_id
        {
            let (section, conn) = (section.clone(), conn.clone());
            self.set_tree_row_open(&format!("{section}|{conn}|{}", key.database), true);
            self.set_tree_row_open(&format!("{section}|{conn}"), true);
            self.pending_tree_section = None;
        }
        if !matches!(
            self.objects.get(&key),
            Some(Loadable::Loading | Loadable::Ready(_))
        ) {
            self.load_objects(key.clone(), cx);
        }
        self.refresh_linked_sql_folder(&key, cx);
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    pub(crate) fn set_help_menu_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.help_menu_open = open;
        cx.notify();
    }

    pub(crate) fn set_display_menu_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.display_menu_open = open;
        cx.notify();
    }

    pub(crate) fn copy_version_info(&mut self, cx: &mut Context<Self>) {
        let info = format!(
            "Manta v{} ({} {})",
            manta_app::update::version::display_version(),
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        cx.write_to_clipboard(ClipboardItem::new_string(info));
        self.help_menu_open = false;
        self.version_copied = true;
        self.version_copied_seq = self.version_copied_seq.wrapping_add(1);
        let seq = self.version_copied_seq;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1500))
                .await;
            this.update(cx, |this, cx| {
                if this.version_copied_seq == seq {
                    this.version_copied = false;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn dismiss_explorer_popovers(&mut self) {
        self.help_menu_open = false;
        self.display_menu_open = false;
        self.usage_popover_open = false;
        self.usage_popover_provider = None;
    }

    /// True when the Built-in MCP Server is enabled and the local bridge is running.
    pub(crate) fn mcp_active(&self) -> bool {
        self.ui_prefs.mcp.enabled && self.mcp_token.is_some() && self.services.bridge.is_ok()
    }

    pub(crate) fn load_objects(&mut self, key: WorktreeKey, cx: &mut Context<Self>) {
        self.objects.insert(key.clone(), Loadable::Loading);
        // The sidebar columns are cached views: show `Loading` now, not on some later notify.
        cx.notify();
        let manager = self.services.manager.clone();
        let (conn, db) = (key.connection_id.clone(), key.database.clone());
        self.load_routines(key.clone(), cx);
        let job = self.services.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            let summary = driver.get_schema(&db, None).await?;
            Ok::<_, LoadError>((
                group_objects(&summary.objects),
                CompletionSchema::from_objects(driver.engine(), &summary.objects),
                Arc::new(summary.objects),
            ))
        });
        Self::on_done(cx, job, move |shell, result, cx| {
            let result = result.map(|(groups, schema, objects)| {
                shell.set_completion_schema(&key, schema, cx);
                shell.schemas.insert(key.clone(), objects);
                groups
            });
            let ok = result.is_ok();
            shell.objects.insert(key.clone(), result.into());
            if ok {
                shell.sync_available_tables(&key, cx);
                shell.sync_er_diagrams(&key, cx);
            }
        });
    }

    /// Lists `key`'s routines off the UI thread. A failure only affects the routine rows.
    fn load_routines(&mut self, key: WorktreeKey, cx: &mut Context<Self>) {
        self.routines.insert(key.clone(), Loadable::Loading);
        let manager = self.services.manager.clone();
        let (conn, db) = (key.connection_id.clone(), key.database.clone());
        let job = self.services.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            Ok::<_, LoadError>(driver.list_routines(&db).await?)
        });
        Self::on_done(cx, job, move |shell, result, _| {
            shell.routines.insert(key, result.into());
        });
    }

    /// Returns schema names loaded for `key` (used by PostgreSQL New Table schema pickers).
    fn available_schemas(&self, key: &WorktreeKey) -> Vec<String> {
        let Some(Loadable::Ready(groups)) = self.objects.get(key) else {
            return Vec::new();
        };
        groups.iter().filter_map(|g| g.schema.clone()).collect()
    }

    /// Returns driver object references for all loaded tables in `key`.
    fn available_tables(&self, key: &WorktreeKey) -> Vec<String> {
        let Some(engine) = self.connection(&key.connection_id).map(|c| c.engine) else {
            return Vec::new();
        };
        let Some(Loadable::Ready(groups)) = self.objects.get(key) else {
            return Vec::new();
        };
        let mut tables = Vec::new();
        for group in groups {
            for kind_group in &group.kinds {
                if kind_group.kind == "table" || kind_group.kind == "collection" {
                    for name in &kind_group.objects {
                        tables.push(object_ref(engine, group.schema.as_deref(), name));
                    }
                }
            }
        }
        tables
    }

    /// Pushes `key`'s loaded table list to all open `TableView` and `NewTable` editors in `key`.
    fn sync_available_tables(&mut self, key: &WorktreeKey, cx: &mut App) {
        let tables = self.available_tables(key);
        for ((k, _), (view, _)) in &self.tables {
            if k == key {
                let tables = tables.clone();
                view.update(cx, |view, cx| view.set_available_tables(tables, cx));
            }
        }
        for ((k, _), (editor, _)) in &self.new_tables {
            if k == key {
                let tables = tables.clone();
                editor.update(cx, |editor, cx| editor.set_available_tables(tables, cx));
            }
        }
    }

    /// Reloads schema and data on any other open `TableView` in `key` targeting `object`.
    fn reload_sibling_table_views(
        &mut self,
        key: &WorktreeKey,
        source_tab: TabId,
        object: &str,
        cx: &mut Context<Self>,
    ) {
        for ((k, tab_id), (view, _)) in &self.tables {
            if k == key && *tab_id != source_tab && view.read(cx).object() == object {
                view.update(cx, |view, cx| view.refresh_after_external_schema_change(cx));
            }
        }
    }

    /// Caches `key`'s structured completion schema and hands it to its open Query tabs.
    fn set_completion_schema(
        &mut self,
        key: &WorktreeKey,
        schema: CompletionSchema,
        cx: &mut App,
    ) {
        for ((k, _), (view, _)) in &self.queries {
            if k == key {
                let schema = schema.clone();
                view.update(cx, |view, _| view.set_schema(schema));
            }
        }
        self.completion_schemas.insert(key.clone(), schema);
    }

    /// Pushes `key`'s cached schema objects to every open `ErDiagramView` in `key`.
    fn sync_er_diagrams(&mut self, key: &WorktreeKey, cx: &mut App) {
        let Some(objects) = self.schemas.get(key).cloned() else {
            return;
        };
        for ((k, _), (view, _)) in &self.er_diagrams {
            if k == key {
                let objects = objects.clone();
                view.update(cx, |view, cx| view.set_schema_objects(objects, cx));
            }
        }
    }

    /// Pushes the latest saved connections list to every open `CompareSyncView`.
    fn sync_compare_connections(&mut self, cx: &mut App) {
        let connections = match &self.connections {
            Loadable::Ready(list) => list.clone(),
            _ => return,
        };
        for (view, _) in self.compare_syncs.values() {
            let connections = connections.clone();
            view.update(cx, |view, cx| view.set_connections(connections, cx));
        }
        for ((key, _), (view, _)) in &self.server_dashboards {
            if let Some(conn) = connections.iter().find(|c| c.id == key.connection_id) {
                let name = conn.name.clone();
                let access = conn.access_mode;
                view.update(cx, |view, cx| view.set_connection_meta(name, access, cx));
            }
        }
    }

    /// Records the presented SSH host key in Manta's trust store, then reconnects.
    fn trust_host_key(
        &mut self,
        id: String,
        host: String,
        port: u16,
        public_key_openssh: String,
        cx: &mut Context<Self>,
    ) {
        self.databases.insert(id.clone(), Loadable::Loading);
        let ssh = self.services.ssh.clone();
        let job = self.services.runtime.spawn_blocking(move || {
            ssh.trust_host_key(&host, port, &public_key_openssh)
                .map_err(LoadError::from)
        });
        Self::on_done(cx, job, move |shell, result, cx| match result {
            Ok(()) => shell.load_databases(id, cx),
            Err(err) => {
                shell.databases.insert(id, Loadable::Failed(err));
            }
        });
        cx.notify();
    }

    fn cancel_host_key(&mut self, id: String, cx: &mut Context<Self>) {
        self.databases.insert(
            id,
            Loadable::Failed(LoadError::Other(
                tr("Not connected: the SSH host key was not trusted.").into(),
            )),
        );
        cx.notify();
    }

    /// Opens or closes the tab row's "+" menu; opening re-detects the agents and clears the
    /// search.
    pub(crate) fn set_plus_menu_open(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if open {
            let cached = self.services.agent_cache.read().ok().map(|c| c.clone());
            self.plus_menu.detected = cached
                .map(|c| c.plus_agent_items(&self.ui_prefs.ai_agents))
                .unwrap_or_default();
            self.plus_menu
                .search
                .update(cx, |search, cx| search.set_value("", window, cx));
            self.plus_menu.highlight = 0;
        }
        if !open {
            self.plus_menu.custom_open = false;
            self.clear_placement();
        }
        self.plus_menu.open = open;
        cx.notify();
    }

    pub(crate) fn set_settled_menu_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.settled_menu_open = open;
        cx.notify();
    }

    /// Settled tab picked from the menu: it returns to the row and becomes active, focused like
    /// a tab click.
    pub(crate) fn open_settled_layout(
        &mut self,
        key: &WorktreeKey,
        id: LayoutId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settled_menu_open = false;
        self.activate_layout(key, id, window, cx);
        cx.notify();
    }

    pub(crate) fn set_plus_custom_open(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.plus_menu.custom_open = open;
        if open {
            self.plus_menu.custom.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    /// Runs a "+" menu entry and closes the menu.
    pub(crate) fn run_plus_action(
        &mut self,
        action: PlusAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.plus_menu.open = false;
        self.plus_menu.custom_open = false;
        match action {
            PlusAction::NewQuery => self.open_query(cx),
            PlusAction::OpenTable => self.open_palette(Some(PaletteKind::Table), window, cx),
            PlusAction::NewTable => self.open_new_table_in_active(window, cx),
            PlusAction::Approvals => {
                self.clear_placement();
                self.toggle_approvals(cx)
            }
            PlusAction::OpenDbCli => self.launch_db_cli(None, window, cx),
            PlusAction::OpenErDiagram => self.open_er_diagram_in_active(window, cx),
            PlusAction::OpenCompareSync => self.open_compare_sync_in_active(window, cx),
            PlusAction::OpenServerDashboard => self.open_server_dashboard_in_active(window, cx),
            PlusAction::LaunchAgent { id } => self.launch_agent(id, None, window, cx),
            PlusAction::ConfigureAiAgents => {
                self.clear_placement();
                self.open_settings_route(SettingsRoute::section(SettingsSection::Agents), window, cx)
            }
            PlusAction::CustomCommand => self.launch_agent(AgentId::AdHocCustom, None, window, cx),
        }
        // Whatever the action did not consume (or hand to its launch) ends here; the palette
        // that "Open Table" shows keeps it until it closes.
        if !self.palette.open {
            self.clear_placement();
        }
        cx.notify();
    }

    /// Opens an interactive native database CLI (`psql`, `mysql`/`mariadb`, `sqlite3`, `duckdb`)
    /// in a PTY tab, routing automatically over the connection's SSH tunnel and TLS/credentials.
    /// `into` is an asleep Cli tab of the active worktree to start in; `None` opens a new tab.
    fn launch_db_cli(&mut self, into: Option<TabId>, window: &mut Window, cx: &mut Context<Self>) {
        let mut placement = None;
        if into.is_none() {
            self.plus_menu.open = false;
            // Applied only if the tab opens; every failure path below drops it.
            placement = self.take_placement();
            self.agent_error = None;
            cx.notify();
        }
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let Some(conn) = self.connection(&key.connection_id).cloned() else {
            return;
        };
        let Some(tool_kind) = manta_app::backup::tools::interactive_cli_tool(conn.engine) else {
            self.agent_error = Some(trf!("Interactive CLI terminal is not supported for {engine}", engine = format!("{:?}", conn.engine)));
            if let Some(tab) = into {
                self.end_wake(&key, tab);
            }
            cx.notify();
            return;
        };
        // Before the job asks for a password or opens a tunnel.
        if let Some(reason) =
            manta_app::backup::tools::interactive_cli_launch_refusal(&conn, Some(&conn))
        {
            self.launch_failed(&key, into, reason.into(), reason.into(), cx);
            return;
        }
        let tool_display = tool_kind.display_name(conn.engine).to_string();
        let install_hint = tool_kind.install_hint(conn.engine);

        let store = self.services.store.clone();
        let ssh = self.services.ssh.clone();
        let data_dir = self.services.data_dir.clone();
        let conn_for_job = conn.clone();
        let database = key.database.clone();
        // Where the CLI starts: the primary that Sentinel names, or a cluster node that answers.
        let not_found = match conn.kv_topology() {
            KvTopology::Standalone => None,
            KvTopology::Cluster => Some(tr("Could not find a node of the cluster")),
            KvTopology::Sentinel => Some(tr("Could not find the primary")),
        };
        // The pane of an asleep tab already says that it starts.
        let shows_wait = not_found.is_some() && into.is_none();
        let (asks, asked) = tokio::sync::oneshot::channel();

        let job = self.services.runtime.spawn(async move {
            let conn_for_cli = conn_for_job.clone();
            let tool = tokio::task::spawn_blocking(move || {
                manta_app::backup::tools::detect_interactive_cli(&conn_for_cli, tool_kind)
            })
            .await
            .map_err(|e| trf!("CLI detection task failed: {err}", err = e))?
            .ok_or_else(|| trf!("`{tool}` not found on PATH. {install_hint}", tool = tool_display, install_hint = install_hint))?;

            let (mut conn_for_job, secrets) = tokio::task::spawn_blocking(move || {
                let secrets = store.resolve_secrets(&conn_for_job.id)?;
                // The same tunnel profile, `$VAR` values and password source as the driver.
                manta_drivers::profiles::resolve_effective_connection(
                    conn_for_job,
                    secrets,
                    manta_drivers::profiles::default_profiles_path().as_deref(),
                )
            })
            .await
            .map_err(|e| trf!("Secret load task failed: {err}", err = e))?
            .map_err(|e| trf!("Could not prepare the connection: {err}", err = e))?;

            if let Some(not_found) = not_found {
                let _ = asks.send(());
                let (host, port) = manta_drivers::redis::resolve_primary(&conn_for_job, &secrets)
                    .await
                    .map_err(|e| format!("{not_found}: {e}"))?;
                (conn_for_job.host, conn_for_job.port) = (Some(host), Some(port));
            }

            let tunnel = if conn_for_job.ssh.is_some()
                || conn_for_job.tunnel_command.is_some()
                || conn_for_job.socks5_proxy.is_some()
            {
                let remote_host = conn_for_job.host.as_deref().unwrap_or("localhost");
                let remote_port = manta_app::backup::tools::interactive_cli_remote_port(&conn_for_job)
                    .unwrap_or(5432);
                ssh.open_for_connection(&conn_for_job, &secrets, remote_host, remote_port)
                    .await
                    .map_err(|e| trf!("Could not open tunnel: {err}", err = e))?
            } else {
                None
            };

            let tunnel_port = tunnel.as_ref().map(|t| t.local_port());
            let mut temp_dir = manta_app::backup::temp_secrets::TempSecretDir::new(&data_dir)?;
            let cmd_spec = manta_app::backup::tools::build_interactive_cli_command(
                &tool,
                &conn_for_job,
                &secrets,
                &database,
                tunnel_port,
                &mut temp_dir,
            )?;
            let label = tool
                .path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&tool_display)
                .to_string();
            Ok::<_, String>((label, cmd_spec, tunnel, temp_dir))
        });

        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            // An error means that the job ended before it asked.
            let shows_wait = shows_wait && asked.await.is_ok();
            if shows_wait {
                let _ = this.update(cx, |shell, cx| {
                    shell.finding_primary += 1;
                    cx.notify();
                });
            }
            let prepared = match job.await {
                Ok(res) => res,
                Err(e) => Err(trf!("CLI launch task failed: {err}", err = e)),
            };
            let _ = handle.update(cx, |_, window, cx| {
                this.update(cx, |shell, cx| {
                    shell.finding_primary -= usize::from(shows_wait);
                    cx.notify();
                    // A tab closed while its CLI started never gets it.
                    if into.is_some_and(|tab| !shell.waking.contains(&(key.clone(), tab))) {
                        return;
                    }
                    let prepared = match prepared {
                        Ok((l, spec, tunnel, temp)) => (l, spec, tunnel, temp, into),
                        Err(err) => return shell.launch_failed(&key, into, err.clone(), err, cx),
                    };
                    shell.finish_db_cli_launch(key, conn, prepared, placement, window, cx);
                })
                .ok();
            });
        })
        .detach();
    }

    /// Opens the prepared CLI in a new tab, or in asleep tab `into` (the tuple's last item).
    fn finish_db_cli_launch(
        &mut self,
        key: WorktreeKey,
        conn: ConnectionConfig,
        prepared: PreparedCli,
        placement: Option<(TabId, SplitSide)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (label, cmd_spec, tunnel, temp_dir, into) = prepared;
        // The password source and the tunnel can take so long that the settings change meanwhile.
        let refusal = match self.services.store.get(&conn.id) {
            Ok(now) => {
                manta_app::backup::tools::interactive_cli_launch_refusal(&conn, now.as_ref())
                    .map(String::from)
            }
            Err(e) => Some(trf!("Could not read the connection: {err}", err = e)),
        };
        if let Some(reason) = refusal {
            self.launch_failed(&key, into, reason.clone(), reason, cx);
            return;
        }
        let cwd = conn
            .project_repo_path
            .clone()
            .filter(|p| p.is_dir())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| self.services.data_dir.clone());
        let launch_spec = manta_core::agent::AgentLaunchSpec {
            program: cmd_spec.program.to_string_lossy().into_owned(),
            args: cmd_spec.args,
            cwd,
            env: cmd_spec.env_additions,
        };
        let session = match PtySession::spawn_with_env_removals(
            &launch_spec,
            &cmd_spec.env_removals,
            INITIAL_GRID.0,
            INITIAL_GRID.1,
        ) {
            Ok(session) => session,
            Err(err) => {
                let banner = trf!("Could not start `{label}`: {err}", label = label, err = err);
                self.launch_failed(&key, into, banner, err.to_string(), cx);
                return;
            }
        };
        if let Some(tab) = into {
            self.end_wake(&key, tab);
        }
        let terminal = cx.new(|cx| TerminalView::new(session, cx));
        style_terminal(&terminal, cx);
        let worktree = self.state.worktree_mut(&key);
        let tab = into.unwrap_or_else(|| {
            worktree.pending_placement = placement;
            worktree.open_tab(TabKind::Cli {
                label: label.clone(),
            })
        });
        let slot = (key.clone(), tab);
        let exit_watch = {
            let slot = slot.clone();
            cx.observe(&terminal, move |shell, terminal, cx| {
                let exit = terminal.read(cx).exit_status();
                if let Some(cli) = shell.cli_tabs.get_mut(&slot)
                    && cli.exit.is_none()
                    && exit.is_some()
                {
                    cli.exit = exit;
                    // Release temp secrets and SSH tunnel as soon as the CLI exits.
                    cli.temp_secrets = None;
                    cli.tunnel = None;
                    cx.notify();
                }
            })
        };
        if self.takes_focus(&key, into, cx) {
            terminal.focus_handle(cx).focus(window, cx);
        }
        let status = CliStatus {
            connection_name: conn.name.clone(),
            tool_name: label,
            tunneled: tunnel.is_some(),
        };
        self.cli_tabs.insert(
            slot,
            CliTab {
                terminal,
                status,
                exit: None,
                _exit_watch: exit_watch,
                tunnel,
                temp_secrets: Some(temp_dir),
            },
        );
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    /// Issues a scoped token and builds the launch spec on the tokio runtime, then spawns the
    /// PTY and opens the agent as a new tab in the worktree that was active when the user
    /// asked. `into` is an asleep Agent tab of the active worktree to start in, from its
    /// record; `None` opens a new tab.
    fn launch_agent(
        &mut self,
        id: AgentId,
        into: Option<TabId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut placement = None;
        if into.is_none() {
            self.plus_menu.open = false;
            // Applied only if the tab opens; every failure path below drops it.
            placement = self.take_placement();
            self.agent_error = None;
            cx.notify();
        }
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let Some(conn) = self.connection(&key.connection_id).cloned() else {
            return;
        };
        let bridge = match &self.services.bridge {
            Ok(bridge) => bridge.handle.clone(),
            Err(err) => {
                let cause = trf!("Agent bridge unavailable: {err}", err = err);
                self.launch_failed(&key, into, cause.clone(), cause, cx);
                return;
            }
        };
        let mut request = AgentLaunchRequest::new(
            id.clone(),
            conn,
            key.database.clone(),
            self.services.data_dir.clone(),
            self.services.cli_bin_dir.clone(),
        );
        request.into = into;
        // `resume` checks the disk, so it runs in the launch job, off the render path.
        let resume = into.and_then(|tab| match self.asleep.get(&(key.clone(), tab)) {
            Some(Wake::Agent(rec)) => {
                let config = std::env::var_os("CLAUDE_CONFIG_DIR")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from);
                let prefs = self.ui_prefs.ai_agents.clone();
                Some((rec.clone(), prefs, dirs::home_dir(), config))
            }
            _ => None,
        });
        match &id {
            _ if resume.is_some() => {}
            AgentId::BuiltIn(b) => {
                request.builtin_override = Some(self.ui_prefs.ai_agents.builtin_override(*b));
                request.permission_mode = self.ui_prefs.ai_agents.effective_permission_mode(*b);
                let active_id = self.ui_prefs.ai_agents.active_account_id(*b).to_string();
                request.account_env =
                    resolve_account_env(&self.services.data_dir, *b, &active_id);
                request.account_id = Some(active_id);
                request.session =
                    fresh_session(*b, &self.services.data_dir).map(SessionStart::Fresh);
            }
            AgentId::CustomProfile(profile_id) => {
                request.custom_profile = self
                    .ui_prefs
                    .ai_agents
                    .custom_profile(profile_id)
                    .cloned();
            }
            AgentId::AdHocCustom => {
                let text = self.plus_menu.custom.read(cx).value().to_string();
                match parse_command_line(&text) {
                    Ok(argv) => request.custom_command = Some(argv),
                    Err(err) => {
                        self.agent_error = Some(trf!("Invalid custom command: {err}", err = err));
                        cx.notify();
                        return;
                    }
                }
            }
        }
        if let Ok(cache) = self.services.agent_cache.read() {
            request.search_env = Some(cache.search_env.clone());
        }
        let registry = self.services.agents.clone();
        let name = request.display_name();
        let job = self.services.runtime.spawn(async move {
            let note = resume.and_then(|(rec, prefs, home, config)| {
                request.resume(&rec, &prefs, home.as_deref(), config.as_deref())
            });
            let launched = launch_agent(&bridge, &registry, &request).await;
            (request, note, launched)
        });
        cx.spawn_in(window, async move |this, cx| {
            let joined = job.await;
            this.update_in(cx, |shell, window, cx| match joined {
                Ok((request, note, launched)) => {
                    if note.is_some() {
                        shell.agent_error = note;
                    }
                    shell.open_agent_tab(key, request, launched, placement, window, cx);
                }
                Err(_) => {
                    let cause = tr("launch task failed").to_string();
                    let banner = trf!("Could not launch {name}: {cause}", name = name, cause = cause);
                    shell.launch_failed(&key, into, banner, cause, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn open_agent_tab(
        &mut self,
        key: WorktreeKey,
        request: AgentLaunchRequest,
        launched: manta_core::Result<LaunchedAgent>,
        placement: Option<(TabId, SplitSide)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fallback_name = request.display_name();
        // Until the PTY runs, a restored tab stays asleep (its record is still saved) and
        // waking (retried only from its pane); a tab closed meanwhile is no longer waking.
        let woke = request
            .into
            .is_none_or(|tab| self.waking.contains(&(key.clone(), tab)));
        let launched = match launched {
            Ok(launched) => launched,
            Err(err) => {
                let banner = trf!("Could not launch {name}: {err}", name = fallback_name, err = err);
                self.launch_failed(&key, request.into, banner, err.to_string(), cx);
                return;
            }
        };
        // A tab closed while its agent started never gets it.
        if let Some(tab) = request.into
            && !(woke
                && self
                    .state
                    .worktree_mut(&key)
                    .set_agent_session(tab, request.agent_session_id.clone()))
        {
            self.revoke(launched.token);
            SessionBundle::cleanup_dir(&launched.session_dir);
            return;
        }
        let session = match PtySession::spawn(&launched.spec, INITIAL_GRID.0, INITIAL_GRID.1) {
            Ok(session) => session,
            Err(err) => {
                self.revoke(launched.token);
                SessionBundle::cleanup_dir(&launched.session_dir);
                let banner = trf!("Could not start {name}: {err}", name = launched.display_name, err = err);
                self.launch_failed(&key, request.into, banner, err.to_string(), cx);
                return;
            }
        };
        if let Some(tab) = request.into {
            self.end_wake(&key, tab);
        }
        let terminal = cx.new(|cx| TerminalView::new(session, cx));
        style_terminal(&terminal, cx);
        let session_id = request.agent_session_id.clone();
        let exit_watch = {
            let session_id = session_id.clone();
            cx.observe(&terminal, move |shell, terminal, cx| {
                let exit = terminal.read(cx).exit_status();
                shell.agent_exited(&session_id, exit, cx);
            })
        };
        // Copied here so the cached sidebar never reads the per-frame-notifying terminal.
        let title_sub = {
            let session_id = session_id.clone();
            cx.subscribe(&terminal, move |shell, terminal, _: &TerminalTitleChanged, cx| {
                let title = terminal.read(cx).title();
                if let Some(title) = &title {
                    shell.track_status(&session_id, |tracker| tracker.on_title(title, now_ms()));
                }
                if let Some(agent) = shell.agents.get_mut(&session_id) {
                    agent.title = title;
                }
                shell.ensure_status_timer(cx);
                cx.notify();
            })
        };
        // Antigravity sets no terminal title: its footer says "esc to cancel" while it works.
        let footer_sub = matches!(request.id, AgentId::BuiltIn(BuiltInAgent::Antigravity)).then(|| {
            let session_id = session_id.clone();
            cx.subscribe(&terminal, move |shell, terminal, _: &TerminalFooterChanged, cx| {
                let working = manta_app::agent_status::footer_says_working(terminal.read(cx).footer());
                shell.track_status(&session_id, |tracker| tracker.on_screen_working(working, now_ms()));
                shell.ensure_status_timer(cx);
                cx.notify();
            })
        });
        // Typing into the agent ends a hook-reported Needs you (a denied prompt fires no hook).
        let input_sub = {
            let session_id = session_id.clone();
            cx.subscribe(&terminal, move |shell, _, _: &TerminalInput, cx| {
                let Some(before) = shell.agents.get(&session_id).map(|a| a.tracker.state()) else {
                    return;
                };
                shell.track_status(&session_id, |tracker| tracker.on_user_input(now_ms()));
                if shell.agents.get(&session_id).is_some_and(|a| a.tracker.state() != before) {
                    shell.ensure_status_timer(cx);
                    cx.notify();
                }
            })
        };
        let worktree = self.state.worktree_mut(&key);
        let tab = request.into.unwrap_or_else(|| {
            worktree.pending_placement = placement;
            worktree.open_tab(TabKind::Agent {
                agent_session_id: session_id.clone(),
            })
        });
        if self.takes_focus(&key, request.into, cx) {
            terminal.focus_handle(cx).focus(window, cx);
        }
        let conn = &request.connection;
        let account_label = match &request.id {
            AgentId::BuiltIn(b) if supports_multi_account(*b) => request
                .account_id
                .as_deref()
                .map(|id| self.ui_prefs.ai_agents.account_label(*b, id)),
            _ => None,
        };
        let status = AgentStatus {
            connection_name: conn.name.clone(),
            cli_missing: !manta_cli_present(&request.cli_bin_dir),
            account_label,
        };
        let tracker = StatusTracker::new(hook_coverage(&request.id, launched.status_hooks), now_ms());
        self.agents.insert(
            session_id,
            AgentTab {
                worktree: key,
                tab,
                record: request.session_record(launched.spec.cwd.clone()),
                id: request.id,
                agent_name: launched.display_name,
                token: launched.token,
                session_dir: launched.session_dir,
                terminal,
                status,
                exit: None,
                title: None,
                tracker,
                looked: false,
                approval_pending: false,
                _exit_watch: exit_watch,
                _title_sub: title_sub,
                _input_sub: input_sub,
                _footer_sub: footer_sub,
            },
        );
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    /// Whether a terminal just started in `key` takes keyboard focus: a new tab of the active
    /// worktree does, a restored tab only while it is that worktree's active pane, and never
    /// from under an open modal dialog.
    fn takes_focus(&self, key: &WorktreeKey, into: Option<TabId>, cx: &App) -> bool {
        self.state.active_worktree_key() == Some(key)
            && into.is_none_or(|tab| {
                self.state.worktree(key).and_then(|wt| wt.active_tab()) == Some(tab)
            })
            && !self.has_modal_open(cx)
    }

    /// Called whenever an agent terminal changes: on the first exit, records it for the tab
    /// label and revokes the token (the tab stays open until the user closes it).
    fn agent_exited(
        &mut self,
        session_id: &str,
        exit: Option<Option<i32>>,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self.agents.get_mut(session_id) else {
            return;
        };
        if agent.exit.is_some() || exit.is_none() {
            return;
        }
        agent.exit = exit;
        agent.tracker.on_exit(now_ms());
        let token = agent.token.clone();
        let session_dir = agent.session_dir.clone();
        self.revoke(token);
        SessionBundle::cleanup_dir(&session_dir);
        cx.notify();
    }

    /// Revokes an agent token on the tokio runtime (cancelling its pending approvals).
    fn revoke(&self, token: String) {
        if let Ok(bridge) = &self.services.bridge {
            let handle = bridge.handle.clone();
            self.services
                .runtime
                .spawn(async move { handle.revoke_token(&token).await });
        }
    }

    /// Returns `true` when `key`'s connection uses [`DataModel::Document`].
    fn is_document_worktree(&self, key: &WorktreeKey) -> bool {
        self.connection(&key.connection_id)
            .is_some_and(|c| c.engine.spec().data_model == DataModel::Document)
    }

    fn data_model(&self, key: &WorktreeKey) -> DataModel {
        connection_data_model(&self.connections, &key.connection_id)
    }

    /// Shows `object` (a driver object reference) of the active database in its Table,
    /// Document or KeyValue tab, opening one unless it is already open.
    fn open_object(&mut self, key: &WorktreeKey, object: String, cx: &mut Context<Self>) {
        let model = self.data_model(key);
        let worktree = self.state.worktree_mut(key);
        match model {
            DataModel::Tabular => worktree.open_object(object),
            DataModel::Document => worktree.open_document(object, None),
            DataModel::KeyValue => {
                let id = worktree.open_keyvalue(object.clone());
                if let Some((view, _)) = self.keyvalues.get(&(key.clone(), id)) {
                    view.update(cx, |view, cx| view.search_for(object, cx));
                }
                id
            }
        };
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    /// Opens `object` in a new pane on `side` of pane `target` (even when it is open
    /// elsewhere) and focuses it.
    pub(crate) fn open_object_beside(
        &mut self,
        key: &WorktreeKey,
        object: String,
        target: TabId,
        side: SplitSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let model = self.data_model(key);
        let kind = TabKind::for_object(model, object);
        self.state.worktree_mut(key).open_tab_beside(target, kind, side);
        if self.state.active_worktree_key() == Some(key) {
            match model {
                DataModel::Tabular => self.ensure_table_views(window, cx),
                DataModel::Document => self.ensure_document_views(window, cx),
                DataModel::KeyValue => self.ensure_keyvalue_views(window, cx),
            }
        }
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    /// Records where the dragged table of `key` would land; only a pane's edge is usable.
    pub(crate) fn set_object_drop(&mut self, key: &WorktreeKey, target: Option<DropTarget>, cx: &mut Context<Self>) {
        let target = target
            .filter(|t| matches!(t, DropTarget::Pane(pane, PaneDrop::Edge(_)) if self.state.worktree(key).is_some_and(|wt| wt.layouts().layout_of(*pane).is_some())));
        if self.object_drop != target {
            self.object_drop = target;
            cx.notify();
        }
    }

    pub(crate) fn leave_object_drop(&mut self, left: impl Fn(&DropTarget) -> bool, cx: &mut Context<Self>) {
        if self.object_drop.as_ref().is_some_and(left) {
            self.object_drop = None;
            cx.notify();
        }
    }

    /// Drops the dragged table: on a pane (`onto` must match the recorded target's anchor)
    /// splits beside it; on the tab row opens it like a click.
    pub(crate) fn drop_object(
        &mut self,
        dragged: &DraggedObject,
        onto: DropAnchor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self.object_drop.take();
        cx.notify();
        let key = &dragged.key;
        if self.state.active_worktree_key() != Some(key) {
            return;
        }
        match (onto, target) {
            (DropAnchor::Pane(_), Some(t @ DropTarget::Pane(pane, PaneDrop::Edge(side))))
                if t.anchor() == onto =>
            {
                self.open_object_beside(key, dragged.object.clone(), pane, side, window, cx);
            }
            (DropAnchor::TabRow, _) => self.open_object(key, dragged.object.clone(), cx),
            _ => {}
        }
    }

    /// Drops a table on a tab-row tab: opens it split-right of that layout's focused pane.
    pub(crate) fn drop_object_on_layout(
        &mut self,
        dragged: &DraggedObject,
        layout: LayoutId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.object_drop = None;
        let key = &dragged.key;
        if self.state.active_worktree_key() != Some(key) {
            return;
        }
        let Some(focused) = self.state.worktree(key).and_then(|wt| wt.layouts().get(layout)).map(|l| l.focused) else {
            return;
        };
        self.open_object_beside(key, dragged.object.clone(), focused, SplitSide::Right, window, cx);
    }

    /// Shows `routine` of `key` in its Routine tab, opening one unless it is already open.
    fn open_routine(&mut self, key: &WorktreeKey, routine: RoutineInfo, cx: &mut Context<Self>) {
        self.state.worktree_mut(key).open_routine(routine);
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    /// Fetches `routine`'s DDL off the UI thread, then hands it to `done`. A failed fetch, a
    /// vanished object or a hidden body does nothing: the shell has no error toast for it.
    fn with_routine_ddl(
        &mut self,
        key: &WorktreeKey,
        routine: RoutineInfo,
        done: impl FnOnce(&mut Self, String, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let manager = self.services.manager.clone();
        let (conn, db) = (key.connection_id.clone(), key.database.clone());
        let job = self.services.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            Ok::<_, LoadError>(driver.routine_definition(&db, &routine).await?)
        });
        Self::on_done(cx, job, move |shell, result, cx| {
            if let Ok(Some(RoutineDefinition { ddl: Some(ddl), .. })) = result {
                done(shell, ddl, cx);
            }
        });
    }

    /// Opens the function a trigger calls (`[schema.]name(args)`, as PostgreSQL prints it)
    /// when `key`'s loaded routines hold it. Trigger functions take no arguments. `trigger_schema`
    /// breaks the tie when the printed name has no schema.
    fn open_trigger_function(
        &mut self,
        key: &WorktreeKey,
        function: &str,
        trigger_schema: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let (schema, name) = parse_function_ref(function);
        let found = match self.routines.get(key) {
            Some(Loadable::Ready(list)) => {
                let mut matches = list.iter().filter(|r| {
                    r.kind == RoutineKind::Function
                        && r.signature.as_deref().unwrap_or_default().is_empty()
                        && r.name == name
                        && (schema.is_none() || r.schema == schema)
                });
                let first = matches.clone().next();
                matches
                    .find(|r| r.schema.as_deref() == trigger_schema)
                    .or(first)
                    .cloned()
            }
            _ => None,
        };
        if let Some(routine) = found {
            self.open_routine(key, routine, cx);
        }
    }

    /// Creates the views of the active worktree's Routine tabs that have none yet.
    fn ensure_routine_views(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let Some(worktree) = self.state.worktree(&key) else {
            return;
        };
        let missing: Vec<(TabId, RoutineInfo)> = worktree
            .tabs
            .iter()
            .filter_map(|t| match &t.kind {
                TabKind::Routine { routine } => Some((t.id, routine.clone())),
                _ => None,
            })
            .filter(|(id, _)| !self.routine_views.contains_key(&(key.clone(), *id)))
            .collect();
        for (id, routine) in missing {
            let routine_schema = routine.schema.clone();
            let view = cx.new(|cx| RoutineView::new(key.clone(), routine, &self.services, cx));
            let wk = key.clone();
            let trigger_schema = routine_schema;
            cx.subscribe(
                &view,
                move |this, _, event: &RoutineEvent, cx| match event {
                    RoutineEvent::OpenInQuery(ddl) => {
                        this.open_query_with(&wk, ddl.clone(), None, None, cx);
                    }
                    RoutineEvent::OpenTable(object) => this.open_object(&wk, object.clone(), cx),
                    RoutineEvent::OpenFunction(function) => {
                        this.open_trigger_function(&wk, function, trigger_schema.as_deref(), cx);
                    }
                    RoutineEvent::Close => this.close_tab(&wk, id, cx),
                },
            )
            .detach();
            self.routine_views.insert((key.clone(), id), view);
        }
    }

    /// Opens or activates `object` in `key` and switches its `TableView` to Structure mode
    /// (or its `DocumentView` to Indexes on `DataModel::Document` engines). Keys have no
    /// structure: `DataModel::KeyValue` engines open the keys.
    pub(crate) fn open_object_structure(
        &mut self,
        key: WorktreeKey,
        object: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.data_model(&key) {
            DataModel::Tabular => {}
            DataModel::Document => {
                self.open_document_sub_tab(key, object, DocumentSubTab::Indexes, window, cx);
                return;
            }
            DataModel::KeyValue => {
                self.open_object(&key, object, cx);
                return;
            }
        }
        let tab_id = self.state.worktree_mut(&key).open_object(object);
        if self.state.active_worktree_key() == Some(&key) {
            self.ensure_table_views(window, cx);
        }
        if let Some((view, _)) = self.tables.get(&(key, tab_id)) {
            view.update(cx, |v, cx| v.set_mode_structure(cx));
        }
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    /// Opens or activates `object`'s `DocumentView` tab and selects `sub_tab`.
    pub(crate) fn open_document_sub_tab(
        &mut self,
        key: WorktreeKey,
        object: String,
        sub_tab: DocumentSubTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.state.worktree_mut(&key).open_document(object, None);
        if self.state.active_worktree_key() == Some(&key) {
            self.ensure_document_views(window, cx);
        }
        if let Some((view, _)) = self.documents.get(&(key, tab_id)) {
            view.update(cx, |v, cx| v.set_sub_tab(sub_tab, window, cx));
        }
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    /// Creates the views of the active worktree's Document tabs (`TabKind::Document`) that
    /// have none yet.
    fn ensure_document_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let (Some(conn), Some(worktree)) = (
            self.connection(&key.connection_id).cloned(),
            self.state.worktree(&key),
        ) else {
            return;
        };
        let missing: Vec<(TabId, String, Option<String>)> = worktree
            .tabs
            .iter()
            .filter_map(|t| match &t.kind {
                TabKind::Document {
                    object,
                    initial_filter,
                } => Some((t.id, object.clone(), initial_filter.clone())),
                _ => None,
            })
            .filter(|(id, ..)| !self.documents.contains_key(&(key.clone(), *id)))
            .collect();
        if missing.is_empty() {
            return;
        }
        for (id, object, initial_filter) in missing {
            let view = cx.new(|cx| {
                DocumentView::new(
                    key.clone(),
                    &conn,
                    object,
                    initial_filter,
                    self.run_history.clone(),
                    &self.services,
                    window,
                    cx,
                )
            });
            let wk = key.clone();
            let doc_sub = cx.subscribe_in(
                &view,
                window,
                move |this, _, event: &DocumentViewEvent, window, cx| match event {
                    DocumentViewEvent::OpenInQuery(mql) => {
                        this.open_query_with(&wk, mql.clone(), None, None, cx);
                    }
                    DocumentViewEvent::OpenExplain(mql) => {
                        this.open_query_with(&wk, mql.clone(), Some(TabStart::Explain), None, cx);
                    }
                    DocumentViewEvent::CollectionSchemaChanged => {
                        this.load_objects(wk.clone(), cx);
                    }
                    DocumentViewEvent::OpenImportData(obj) => {
                        this.start_import_picker(wk.clone(), Some(obj.clone()), false, window, cx);
                    }
                    DocumentViewEvent::SampledFields(coll, fields) => {
                        let map = this.sampled_fields.entry(wk.clone()).or_default();
                        map.insert(coll.clone(), fields.clone());
                        let snapshot = map.clone();
                        for ((qk, _), (qv, _)) in &this.queries {
                            if qk == &wk {
                                qv.update(cx, |q, _| q.set_sampled_fields(snapshot.clone()));
                            }
                        }
                    }
                },
            );
            let [insp_sub, density_sub] = self.subscribe_inspector_and_density(&view, cx);
            let modal_sub = self.subscribe_hoisted_modal(&view, cx);
            self.documents.insert(
                (key.clone(), id),
                (view, vec![doc_sub, insp_sub, density_sub, modal_sub]),
            );
        }
        self.sync_inspector_flags(cx);
    }

    /// The views of `id` that load again when its connection has a new driver.
    fn views_reconnected(&self, id: &str, cx: &mut Context<Self>) {
        for ((key, _), (view, _)) in &self.server_dashboards {
            if key.connection_id == id {
                view.update(cx, |view, cx| view.reconnected(cx));
            }
        }
        for ((key, _), (view, _)) in &self.keyvalues {
            if key.connection_id == id {
                view.update(cx, |view, cx| view.reconnected(cx));
            }
        }
    }

    /// Tells every key browser whether a pane shows it: a hidden one does not scan.
    fn sync_shown_keyvalues(&self, cx: &mut Context<Self>) {
        for ((key, tab), (view, _)) in &self.keyvalues {
            let shown = self.tab_drawn(key, *tab);
            view.update(cx, |view, cx| view.set_shown(shown, cx));
        }
    }

    /// Creates the views of the active worktree's KeyValue tabs that have none yet.
    fn ensure_keyvalue_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let (Some(conn), Some(worktree)) = (
            self.connection(&key.connection_id).cloned(),
            self.state.worktree(&key),
        ) else {
            return;
        };
        let missing: Vec<(TabId, String, Option<String>)> = worktree
            .tabs
            .iter()
            .filter_map(|t| match &t.kind {
                TabKind::KeyValue {
                    pattern,
                    selected_key,
                } => Some((t.id, pattern.clone(), selected_key.clone())),
                _ => None,
            })
            .filter(|(id, ..)| !self.keyvalues.contains_key(&(key.clone(), *id)))
            .collect();
        for (id, pattern, selected) in missing {
            let view = cx.new(|cx| {
                KeyValueView::new(
                    key.clone(),
                    &conn,
                    pattern,
                    selected,
                    self.run_history.clone(),
                    &self.services,
                    window,
                    cx,
                )
            });
            let wk = key.clone();
            let sub = cx.subscribe(&view, move |this, _, event: &KeyValueViewEvent, cx| {
                match event {
                    KeyValueViewEvent::OpenInQuery(command) => {
                        this.open_query_with(&wk, command.clone(), None, None, cx);
                    }
                    KeyValueViewEvent::SelectionChanged(selected) => {
                        this.state
                            .worktree_mut(&wk)
                            .set_selected_key(id, selected.clone());
                    }
                    KeyValueViewEvent::KeyspaceChanged => {
                        this.load_key_counts(&wk.connection_id, cx);
                        this.load_objects(wk.clone(), cx);
                    }
                    KeyValueViewEvent::KeysChanged { keys, list } => {
                        for ((key, tab), (view, _)) in &this.keyvalues {
                            if *key == wk && *tab != id {
                                view.update(cx, |view, cx| view.keys_changed(keys, *list, cx));
                            }
                        }
                    }
                    KeyValueViewEvent::KeysDeleted(connection, delete) => {
                        this.show_deleted(&wk, connection, delete, cx);
                    }
                }
            });
            let modal_sub = self.subscribe_hoisted_modal(&view, cx);
            let mut key_tabs = self.key_tabs.borrow_mut();
            key_tabs.retain(|(_, view)| view.upgrade().is_some());
            key_tabs.push((key.clone(), view.downgrade()));
            drop(key_tabs);
            self.keyvalues
                .insert((key.clone(), id), (view, [sub, modal_sub]));
        }
    }

    /// Creates the views of the active worktree's Table and Schema tabs that have none yet.
    fn ensure_table_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let (Some(conn), Some(worktree)) = (
            self.connection(&key.connection_id).cloned(),
            self.state.worktree(&key),
        ) else {
            return;
        };
        let missing: Vec<(TabId, String, bool, Option<String>)> = worktree
            .tabs
            .iter()
            .filter_map(|t| match &t.kind {
                TabKind::Table { object, jump } => {
                    Some((t.id, object.clone(), false, jump.clone()))
                }
                TabKind::Schema { object } => Some((t.id, object.clone(), true, None)),
                _ => None,
            })
            .filter(|(id, ..)| !self.tables.contains_key(&(key.clone(), *id)))
            .collect();
        if missing.is_empty() {
            return;
        }
        let available_tables = self.available_tables(&key);
        for (id, object, inspector_only, initial_filter) in missing {
            let view = cx.new(|cx| {
                TableView::new(
                    key.clone(),
                    &conn,
                    object,
                    inspector_only,
                    initial_filter,
                    available_tables.clone(),
                    self.run_history.clone(),
                    &self.services,
                    window,
                    cx,
                )
            });
            let wk = key.clone();
            let jump_sub = cx.subscribe(&view, move |this, _, event: &OpenJump, cx| {
                this.open_jump(&wk, &event.0, cx);
            });
            let wk = key.clone();
            let schema_sub = cx.subscribe(&view, move |this, _, event: &TableSchemaChanged, cx| {
                this.load_objects(wk.clone(), cx);
                this.reload_sibling_table_views(&wk, id, &event.object, cx);
                cx.notify();
            });
            let wk = key.clone();
            let query_sub =
                cx.subscribe(&view, move |this, _, event: &OpenQueryFromStructure, cx| {
                    this.open_query_with(&wk, event.sql.clone(), None, None, cx);
                });
            let dirty_sub = cx.subscribe(&view, move |_, _, _: &SchemaDirtyChanged, cx| {
                cx.notify();
            });
            let wk = key.clone();
            let import_sub =
                cx.subscribe_in(&view, window, move |this, _, event: &OpenImportData, window, cx| {
                    this.start_import_picker(
                        wk.clone(),
                        Some(event.0.clone()),
                        false,
                        window,
                        cx,
                    );
                });
            let wk = key.clone();
            let rewind_sub =
                cx.subscribe_in(&view, window, move |this, _, event: &OpenDataRewind, window, cx| {
                    this.open_data_rewind_dialog(wk.clone(), event.0.clone(), window, cx);
                });
            let [insp_sub, density_sub] = self.subscribe_inspector_and_density(&view, cx);
            let modal_sub = self.subscribe_hoisted_modal(&view, cx);
            self.tables.insert(
                (key.clone(), id),
                (
                    view,
                    vec![
                        jump_sub,
                        schema_sub,
                        query_sub,
                        dirty_sub,
                        import_sub,
                        rewind_sub,
                        insp_sub,
                        density_sub,
                        modal_sub,
                    ],
                ),
            );
        }
        self.sync_inspector_flags(cx);
    }

    /// Creates the views of the active worktree's `NewTable` tabs that have none yet.
    fn ensure_new_table_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let (Some(conn), Some(worktree)) = (
            self.connection(&key.connection_id).cloned(),
            self.state.worktree(&key),
        ) else {
            return;
        };
        let missing: Vec<(TabId, Option<String>)> = worktree
            .tabs
            .iter()
            .filter_map(|t| match &t.kind {
                TabKind::NewTable { schema } => Some((t.id, schema.clone())),
                _ => None,
            })
            .filter(|(id, _)| !self.new_tables.contains_key(&(key.clone(), *id)))
            .collect();
        if missing.is_empty() {
            return;
        }
        let available_schemas = self.available_schemas(&key);
        let available_tables = self.available_tables(&key);
        for (id, schema) in missing {
            let editor = cx.new(|cx| {
                StructureEditor::new_create(
                    key.clone(),
                    conn.name.clone(),
                    conn.engine,
                    conn.access_mode,
                    schema,
                    available_schemas.clone(),
                    available_tables.clone(),
                    &self.services,
                    self.run_history.clone(),
                    window,
                    cx,
                )
            });
            let wk = key.clone();
            let sub = cx.subscribe_in(
                &editor,
                window,
                move |this, _, event: &StructureEvent, window, cx| match event {
                    StructureEvent::TableCreated { object } => {
                        this.new_tables.remove(&(wk.clone(), id));
                        this.state
                            .worktree_mut(&wk)
                            .replace_tab_with_table(id, object.clone());
                        this.load_objects(wk.clone(), cx);
                        if this.state.active_worktree_key() == Some(&wk) {
                            this.ensure_table_views(window, cx);
                        }
                        cx.notify();
                    }
                    StructureEvent::OpenQueryRequested { sql } => {
                        this.open_query_with(&wk, sql.clone(), None, None, cx);
                    }
                    StructureEvent::DirtyChanged(_) => {
                        cx.notify();
                    }
                    StructureEvent::SchemaCommitted { .. } => {}
                },
            );
            self.new_tables.insert((key.clone(), id), (editor, sub));
        }
    }

    /// Opens a Query tab of `key` holding `sql`; once its view exists it starts `start`.
    fn open_query_with(
        &mut self,
        key: &WorktreeKey,
        sql: String,
        start: Option<TabStart>,
        file: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let worktree = self.state.worktree_mut(key);
        let title = file.as_deref().map(file_label);
        let id = worktree.open_tab(TabKind::Query {
            draft: sql,
            saved: None,
            file,
        });
        if let Some(title) = title {
            worktree.set_title(id, title);
        }
        if let Some(start) = start {
            self.pending_starts.insert((key.clone(), id), start);
        }
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    /// Opens an empty Query tab in the active database.
    fn open_query(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        self.state.worktree_mut(&key).open_tab(TabKind::Query {
            draft: String::new(),
            saved: None,
            file: None,
        });
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    /// Opens a New Table tab in `key` (optionally pre-selecting `schema`) when the connection
    /// is not read-only.
    pub(crate) fn open_new_table(
        &mut self,
        key: WorktreeKey,
        schema: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_read_only(&key)
            || !self
                .connection(&key.connection_id)
                .is_some_and(|c| c.engine.spec().features.supports_ddl_editor)
        {
            return;
        }
        self.state.worktree_mut(&key).open_new_table(schema);
        if self.state.active_worktree_key() == Some(&key) {
            self.ensure_new_table_views(window, cx);
        }
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    /// Opens a New Table tab in the active database when not read-only.
    fn open_new_table_in_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.state.active_worktree_key().cloned() {
            self.open_new_table(key, None, window, cx);
        }
    }

    /// Creates the views of the active worktree's `ErDiagram` tabs that have none yet.
    fn ensure_er_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let (Some(conn), Some(worktree)) = (
            self.connection(&key.connection_id).cloned(),
            self.state.worktree(&key),
        ) else {
            return;
        };
        let missing: Vec<(TabId, Option<String>)> = worktree
            .tabs
            .iter()
            .filter_map(|t| match &t.kind {
                TabKind::ErDiagram { schema } => Some((t.id, schema.clone())),
                _ => None,
            })
            .filter(|(id, _)| !self.er_diagrams.contains_key(&(key.clone(), *id)))
            .collect();
        if missing.is_empty() {
            return;
        }
        let objects = self
            .schemas
            .get(&key)
            .cloned()
            .unwrap_or_else(|| Arc::new(Vec::new()));
        let available = collect_available_schemas(&objects);
        for (id, orig_schema) in missing {
            let resolved = resolve_schema_filter(conn.engine, orig_schema.clone(), &available);
            if resolved != orig_schema {
                self.state
                    .worktree_mut(&key)
                    .set_er_diagram_schema(id, resolved.clone());
            }
            let view = cx.new(|cx| {
                ErDiagramView::new(
                    key.connection_id.clone(),
                    key.database.clone(),
                    conn.engine,
                    resolved,
                    objects.clone(),
                    self.services.er_layouts.clone(),
                    self.services.runtime.clone(),
                    window,
                    cx,
                )
            });
            let wk = key.clone();
            let sub = cx.subscribe_in(
                &view,
                window,
                move |this, _, event: &ErDiagramEvent, window, cx| match event {
                    ErDiagramEvent::OpenTable(object) => {
                        this.open_object(&wk, object.clone(), cx);
                    }
                    ErDiagramEvent::OpenStructure(object) => {
                        this.open_object_structure(wk.clone(), object.clone(), window, cx);
                    }
                    ErDiagramEvent::RefreshRequested => {
                        this.load_objects(wk.clone(), cx);
                    }
                    ErDiagramEvent::SchemaChanged(new_schema) => {
                        this.state
                            .worktree_mut(&wk)
                            .set_er_diagram_schema(id, new_schema.clone());
                        cx.notify();
                    }
                    ErDiagramEvent::ToggleInspector => {
                        if this.right_dock.open && this.right_dock.tab == RightDockTab::Inspector {
                            this.close_right_dock(cx);
                        } else {
                            this.open_right_dock_tab(RightDockTab::Inspector, cx);
                        }
                    }
                    ErDiagramEvent::InspectorChanged => {
                        this.sync_inspector_flags(cx);
                        cx.notify();
                    }
                },
            );
            self.er_diagrams.insert((key.clone(), id), (view, sub));
        }
    }

    /// Opens or focuses the ER Diagram tab for `key`, optionally scoped to `schema`.
    pub(crate) fn open_er_diagram(
        &mut self,
        key: WorktreeKey,
        schema: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.connection(&key.connection_id).map(|c| c.engine) else {
            return;
        };
        if engine.spec().data_model != DataModel::Tabular {
            return;
        }
        if self.state.active_worktree_key() != Some(&key) {
            self.state.select_worktree(key.clone());
        }
        if !matches!(
            self.objects.get(&key),
            Some(Loadable::Loading | Loadable::Ready(_))
        ) {
            self.load_objects(key.clone(), cx);
        }
        let resolved_schema = match schema {
            Some(s) => Some(s),
            None => {
                let available = self
                    .schemas
                    .get(&key)
                    .map(|objs| collect_available_schemas(objs))
                    .unwrap_or_default();
                resolve_schema_filter(engine, None, &available)
            }
        };
        let tab_id = self.state.worktree_mut(&key).open_er_diagram(resolved_schema);
        if self.state.active_worktree_key() == Some(&key) {
            self.ensure_er_views(window, cx);
        }
        if let Some((view, _)) = self.er_diagrams.get(&(key, tab_id)) {
            view.focus_handle(cx).focus(window, cx);
        }
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    /// Opens or focuses the ER Diagram tab for the active database.
    fn open_er_diagram_in_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.state.active_worktree_key().cloned() {
            self.open_er_diagram(key, None, window, cx);
        }
    }

    fn on_open_er_diagram(
        &mut self,
        _: &OpenErDiagram,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_er_diagram_in_active(window, cx);
    }

    fn compare_endpoint_for(
        key: &WorktreeKey,
        conn: &ConnectionConfig,
        schema: Option<String>,
    ) -> EndpointSpec {
        EndpointSpec {
            connection_id: conn.id.clone(),
            connection_name: conn.name.clone(),
            engine: conn.engine,
            env_tag: conn.env_tag,
            access_mode: conn.access_mode,
            database: key.database.clone(),
            schema: conn.engine.spec().uses_schema_namespace.then(|| {
                schema.unwrap_or_else(|| {
                    conn.engine
                        .spec()
                        .default_schema
                        .unwrap_or("public")
                        .to_string()
                })
            }),
        }
    }

    /// Creates the views of the active worktree's `CompareSync` tabs that have none yet.
    fn ensure_compare_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !manta_app::license::is_pro(cx) {
            return;
        }
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let (Some(conn), Some(worktree)) = (
            self.connection(&key.connection_id).cloned(),
            self.state.worktree(&key),
        ) else {
            return;
        };
        let missing: Vec<TabId> = worktree
            .tabs
            .iter()
            .filter_map(|t| match t.kind {
                TabKind::CompareSync => Some(t.id),
                _ => None,
            })
            .filter(|id| !self.compare_syncs.contains_key(&(key.clone(), *id)))
            .collect();
        if missing.is_empty() {
            return;
        }
        let connections = match &self.connections {
            Loadable::Ready(list) => list.clone(),
            _ => Vec::new(),
        };
        for id in missing {
            let initial_source = self
                .pending_compare_source
                .remove(&(key.clone(), id))
                .or_else(|| Some(Self::compare_endpoint_for(&key, &conn, None)));
            let view = cx.new(|cx| {
                CompareSyncView::new(
                    connections.clone(),
                    initial_source,
                    self.services.manager.clone(),
                    self.services.runtime.clone(),
                    window,
                    cx,
                )
            });
            let sub = cx.subscribe_in(
                &view,
                window,
                move |this, _, event: &CompareSyncEvent, _, cx| match event {
                    CompareSyncEvent::OpenInQuery { target_key, sql } => {
                        this.open_compare_query(target_key.clone(), sql.clone(), cx);
                    }
                    CompareSyncEvent::TargetMutated(target_key) => {
                        this.handle_compare_target_mutated(target_key.clone(), cx);
                    }
                },
            );
            let modal_sub = self.subscribe_hoisted_modal(&view, cx);
            self.compare_syncs
                .insert((key.clone(), id), (view, vec![sub, modal_sub]));
        }
    }

    /// Opens or focuses the Compare & Sync tab for `key`, pre-filling Source with `key`
    /// (and optional PostgreSQL `initial_schema`).
    pub(crate) fn open_compare_sync(
        &mut self,
        key: WorktreeKey,
        initial_schema: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.connection(&key.connection_id).cloned() else {
            return;
        };
        let features = conn.engine.spec().features;
        if !(features.supports_schema_sync || features.supports_row_sync) {
            return;
        }
        if !manta_app::license::is_pro(cx) {
            self.show_pro_gate(ProFeature::CompareSync, window, cx);
            return;
        }
        if self.state.active_worktree_key() != Some(&key) {
            self.state.select_worktree(key.clone());
        }
        if !matches!(
            self.objects.get(&key),
            Some(Loadable::Loading | Loadable::Ready(_))
        ) {
            self.load_objects(key.clone(), cx);
        }
        let tab_id = self.state.worktree_mut(&key).open_compare_sync();
        if !self.compare_syncs.contains_key(&(key.clone(), tab_id)) {
            let spec = Self::compare_endpoint_for(&key, &conn, initial_schema);
            self.pending_compare_source
                .insert((key.clone(), tab_id), spec);
        }
        if self.state.active_worktree_key() == Some(&key) {
            self.ensure_compare_views(window, cx);
        self.ensure_server_dashboard_views(window, cx);
        }
        if let Some((view, _)) = self.compare_syncs.get(&(key, tab_id)) {
            view.focus_handle(cx).focus(window, cx);
        }
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    /// Opens or focuses the Compare & Sync tab for the active database.
    fn open_compare_sync_in_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.state.active_worktree_key().cloned() {
            self.open_compare_sync(key, None, window, cx);
        }
    }

    /// Creates the views of the active worktree's `ServerDashboard` tabs that have none yet.
    fn ensure_server_dashboard_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let (Some(conn), Some(worktree)) = (
            self.connection(&key.connection_id).cloned(),
            self.state.worktree(&key),
        ) else {
            return;
        };
        let missing: Vec<TabId> = worktree
            .tabs
            .iter()
            .filter_map(|t| match t.kind {
                TabKind::ServerDashboard => Some(t.id),
                _ => None,
            })
            .filter(|id| !self.server_dashboards.contains_key(&(key.clone(), *id)))
            .collect();
        if missing.is_empty() {
            return;
        }
        let tables: Vec<String> = self
            .schemas
            .get(&key)
            .map(|objs| {
                objs.iter()
                    .filter(|o| {
                        o.kind.eq_ignore_ascii_case("table")
                            || o.kind.eq_ignore_ascii_case("base table")
                            || o.kind.eq_ignore_ascii_case("collection")
                    })
                    .map(|o| match &o.schema {
                        Some(s) if !s.is_empty() => format!("{s}.{}", o.name),
                        _ => o.name.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        for id in missing {
            let tab_key = key.clone();
            let view = cx.new(|cx| {
                ServerDashboardView::new(
                    tab_key.clone(),
                    &conn,
                    tables.clone(),
                    &self.services,
                    window,
                    cx,
                )
            });
            let sub = cx.subscribe_in(
                &view,
                window,
                move |this, _, event: &ServerDashboardEvent, _, cx| match event {
                    ServerDashboardEvent::OpenInQuery(sql) => {
                        this.open_query_with(&tab_key, sql.clone(), None, None, cx);
                    }
                    ServerDashboardEvent::ToggleInspector => {
                        if this.right_dock.open && this.right_dock.tab == RightDockTab::Inspector {
                            this.close_right_dock(cx);
                        } else {
                            this.open_right_dock_tab(RightDockTab::Inspector, cx);
                        }
                    }
                    ServerDashboardEvent::InspectorChanged => {
                        this.sync_inspector_flags(cx);
                        cx.notify();
                    }
                },
            );
            self.server_dashboards.insert((key.clone(), id), (view, sub));
        }
    }

    /// Opens or focuses the Server Dashboard & Maintenance tab for `key`.
    pub(crate) fn open_server_dashboard(
        &mut self,
        key: WorktreeKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.connection(&key.connection_id) else {
            return;
        };
        let features = conn.engine.spec().features;
        if !(features.supports_sessions || features.supports_maintenance) {
            return;
        }
        if self.state.active_worktree_key() != Some(&key) {
            self.state.select_worktree(key.clone());
        }
        if !matches!(
            self.objects.get(&key),
            Some(Loadable::Loading | Loadable::Ready(_))
        ) {
            self.load_objects(key.clone(), cx);
        }
        let tab_id = self.state.worktree_mut(&key).open_server_dashboard();
        if self.state.active_worktree_key() == Some(&key) {
            self.ensure_server_dashboard_views(window, cx);
        }
        if let Some((view, _)) = self.server_dashboards.get(&(key, tab_id)) {
            view.focus_handle(cx).focus(window, cx);
        }
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    fn open_server_dashboard_in_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.state.active_worktree_key().cloned() {
            self.open_server_dashboard(key, window, cx);
        }
    }

    fn on_open_compare_sync(
        &mut self,
        _: &OpenCompareSync,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_compare_sync_in_active(window, cx);
    }

    fn open_compare_query(
        &mut self,
        target_key: WorktreeKey,
        sql: String,
        cx: &mut Context<Self>,
    ) {
        self.show_worktree(target_key.clone(), cx);
        self.open_query_with(&target_key, sql, None, None, cx);
    }

    fn handle_compare_target_mutated(
        &mut self,
        target_key: WorktreeKey,
        cx: &mut Context<Self>,
    ) {
        self.load_objects(target_key.clone(), cx);
        for ((k, _), (view, _)) in &self.tables {
            if k == &target_key {
                view.update(cx, |tv, cx| tv.refresh_after_external_schema_change(cx));
            }
        }
        cx.notify();
    }

    /// Creates the views of the active worktree's Query tabs that have none yet, seeded with
    /// the tab's draft. Every edit is written back as the draft.
    fn ensure_query_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let (Some(conn), Some(worktree)) = (
            self.connection(&key.connection_id).cloned(),
            self.state.worktree(&key),
        ) else {
            return;
        };
        let missing: Vec<(TabId, String, Option<String>, Option<PathBuf>)> = worktree
            .tabs
            .iter()
            .filter_map(|t| match &t.kind {
                TabKind::Query { draft, saved, file } => {
                    Some((t.id, draft.clone(), saved.clone(), file.clone()))
                }
                _ => None,
            })
            .filter(|(id, ..)| !self.queries.contains_key(&(key.clone(), *id)))
            .collect();
        for (id, draft, saved, file) in missing {
            let schema = self
                .completion_schemas
                .get(&key)
                .cloned()
                .unwrap_or_else(|| CompletionSchema {
                    engine: conn.engine,
                    objects: Vec::new(),
                });
            let view = cx.new(|cx| {
                QueryView::new(
                    key.clone(),
                    &conn,
                    QuerySeed {
                        draft,
                        saved,
                        schema,
                        key_tabs: self.key_tabs.clone(),
                        start: self.pending_starts.remove(&(key.clone(), id)),
                        file,
                    },
                    QueryStores {
                        library: self.library.clone(),
                        history: self.run_history.clone(),
                    },
                    &self.services,
                    window,
                    cx,
                )
            });
            if let Some(sampled) = self.sampled_fields.get(&key) {
                let sampled = sampled.clone();
                view.update(cx, |qv, _| qv.set_sampled_fields(sampled));
            }
            let target = key.clone();
            let drafts = cx.subscribe(&view, move |shell, _, event: &DraftChanged, _| {
                shell
                    .state
                    .worktree_mut(&target)
                    .set_draft(id, event.0.clone());
            });
            let target = key.clone();
            let links = cx.subscribe(&view, move |shell, _, event: &LinkedSaved, cx| {
                shell
                    .state
                    .worktree_mut(&target)
                    .link_query(id, &event.id, &event.name);
                cx.notify();
            });
            let target = key.clone();
            let opens = cx.subscribe(&view, move |shell, _, event: &OpenQueryTab, cx| {
                shell.open_query_with(
                    &target,
                    event.sql.clone(),
                    event.start,
                    event.file.clone(),
                    cx,
                );
            });
            let ask_key = key.clone();
            let ask_ai = cx.subscribe_in(&view, window, move |shell, _, event: &AskAgentSql, window, cx| {
                shell.send_prompt_to_agent(&ask_key, &event.prompt, window, cx);
            });
            let target = key.clone();
            let files = cx.subscribe(&view, move |shell, _, event: &FileLinked, cx| {
                let worktree = shell.state.worktree_mut(&target);
                worktree.set_title(id, file_label(&event.0));
                worktree.set_query_file(id, event.0.clone());
                cx.notify();
            });
            let target = key.clone();
            let jumps = cx.subscribe(&view, move |shell, _, event: &OpenJump, cx| {
                shell.open_jump(&target, &event.0, cx);
            });
            let [insp_sub, density_sub] = self.subscribe_inspector_and_density(&view, cx);
            let modal_sub = self.subscribe_hoisted_modal(&view, cx);
            self.queries.insert(
                (key.clone(), id),
                (
                    view,
                    vec![
                        drafts,
                        links,
                        opens,
                        ask_ai,
                        jumps,
                        files,
                        insp_sub,
                        density_sub,
                        modal_sub,
                    ],
                ),
            );
        }
        self.sync_inspector_flags(cx);
    }

    /// Opens saved query `id` of `key` in its Query tab (or shows the open one).
    pub(crate) fn open_saved_query(&mut self, key: &WorktreeKey, id: &str, cx: &mut Context<Self>) {
        let Some(query) = self.library.read(cx).data().saved_query(key, id).cloned() else {
            return;
        };
        self.state
            .worktree_mut(key)
            .open_saved_query(&query.id, &query.name, &query.sql);
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    /// Shows (or hides, with `None`) the "Delete?" prompt on a saved query's row.
    pub(crate) fn ask_delete_saved(
        &mut self,
        target: Option<(WorktreeKey, String)>,
        cx: &mut Context<Self>,
    ) {
        self.saved_delete = target;
        cx.notify();
    }

    /// Deletes saved query `id` of `key`; its open tabs keep their text, unlinked.
    pub(crate) fn delete_saved_query(
        &mut self,
        key: &WorktreeKey,
        id: &str,
        cx: &mut Context<Self>,
    ) {
        self.library.update(cx, |library, cx| {
            library.change(cx, |l| l.delete_saved(key, id))
        });
        self.state.worktree_mut(key).unlink_saved(id);
        for ((k, _), (view, _)) in &self.queries {
            if k == key {
                view.update(cx, |view, _| view.unlink(id));
            }
        }
        self.saved_delete = None;
        cx.notify();
    }

    /// A pane's close button and its menu's Close: asks first, as Ctrl+W does, when closing
    /// would lose live work (see [`Self::pane_close_reason`]), else closes it.
    pub(crate) fn request_close_tab(
        &mut self,
        key: &WorktreeKey,
        tab: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_close_panes(key, vec![tab], window, cx);
    }

    /// Why closing pane `tab` asks first, if it does: a running export, a live agent or
    /// terminal, or unsaved work (staged rows, schema edits, query text).
    fn pane_close_reason(&self, key: &WorktreeKey, tab: TabId, cx: &App) -> Option<CloseReason> {
        let tab = self.state.worktree(key)?.tabs.iter().find(|t| t.id == tab)?;
        let slot = (key.clone(), tab.id);
        let running_agent = match &tab.kind {
            TabKind::Agent { agent_session_id } => self
                .agents
                .get(agent_session_id)
                .is_some_and(|a| a.exit.is_none()),
            _ => false,
        };
        let running_terminal = self.cli_tabs.get(&slot).is_some_and(|c| c.exit.is_none());
        let keyvalue = self.keyvalues.get(&slot).map(|(v, _)| v.read(cx));
        if keyvalue.is_some_and(|v| v.saving(cx)) {
            return Some(CloseReason::Saving);
        }
        let dirty = workspace_pane::schema_dirty(self, key, tab, cx)
            || self
                .tables
                .get(&slot)
                .is_some_and(|(v, _)| v.read(cx).has_staged_rows())
            || self
                .documents
                .get(&slot)
                .is_some_and(|(v, _)| v.read(cx).has_staged_changes())
            || keyvalue.is_some_and(|v| v.has_edits(cx))
            || self
                .queries
                .get(&slot)
                .is_some_and(|(v, _)| v.read(cx).has_unsaved_text(cx));
        close_reason(self.exporting(&slot, cx), running_agent, running_terminal, dirty)
    }

    /// Closes `panes`, or asks once first when any of them would lose live work (see
    /// [`Self::pane_close_reason`]); confirming closes them all.
    fn request_close_panes(
        &mut self,
        key: &WorktreeKey,
        panes: Vec<TabId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut reasons: Vec<CloseReason> = panes
            .iter()
            .filter_map(|pane| self.pane_close_reason(key, *pane, cx))
            .collect();
        reasons.sort();
        reasons.dedup();
        if reasons.is_empty() {
            for pane in panes {
                self.close_tab(key, pane, cx);
            }
        } else {
            self.open_close_confirm(key, panes, reasons, window, cx);
        }
    }

    /// Ctrl+W: closes the active pane, but only when keys reach it from the workspace (no
    /// modal, Settings or data-file view; the sidebar and right panel swallow the action), and
    /// asks first when that stops a live agent or terminal, an export, or loses unsaved work.
    fn close_active_pane_from_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal_open(cx) || self.data_file_view.is_some() {
            return;
        }
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let Some(tab) = self.state.worktree(&key).and_then(|wt| wt.active_tab()) else {
            return;
        };
        self.request_close_panes(&key, vec![tab], window, cx);
    }

    /// Opens the "close this pane?" confirm, unless another confirm is up.
    fn open_close_confirm(
        &mut self,
        key: &WorktreeKey,
        tabs: Vec<TabId>,
        reasons: Vec<CloseReason>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.close_export_confirm.is_some()
            || self.delete_confirm.is_some()
            || self.table_confirm.is_some()
            || self.flush.is_open()
        {
            return;
        }
        self.dismiss_explorer_popovers();
        let keep_focus = cx.focus_handle();
        let restore_focus = window.focused(cx);
        keep_focus.focus(window, cx);
        self.close_export_confirm = Some(CloseExportConfirm {
            key: key.clone(),
            tabs,
            reasons,
            focus: cx.focus_handle(),
            keep_focus,
            restore_focus,
        });
        cx.notify();
    }

    /// Whether the Table, Document, KeyValue, Query, or Result tab at `slot` is running an export.
    fn exporting(&self, slot: &(WorktreeKey, TabId), cx: &App) -> bool {
        self.tables
            .get(slot)
            .is_some_and(|(v, _)| v.read(cx).exporting())
            || self
                .documents
                .get(slot)
                .is_some_and(|(v, _)| v.read(cx).exporting())
            || self
                .keyvalues
                .get(slot)
                .is_some_and(|(v, _)| v.read(cx).exporting())
            || self
                .queries
                .get(slot)
                .is_some_and(|(v, _)| v.read(cx).exporting())
            || self
                .results
                .get(slot)
                .is_some_and(|(v, _)| v.read(cx).exporting())
    }

    /// "Close Others": closes the other panes of `tab`'s layout, leaving any pane with a running
    /// export open (no confirm).
    /// Moves pane `tab` into a new layout at the end of the tab row and focuses it.
    pub(crate) fn move_to_new_tab(
        &mut self,
        key: &WorktreeKey,
        tab: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let wt = self.state.worktree_mut(key);
        let end = wt.layouts().tabs().len();
        if wt.move_to_new_layout(tab, end) {
            self.activate_tab(key, tab, window, cx);
        }
    }

    pub(crate) fn close_others(&mut self, key: &WorktreeKey, tab: TabId, cx: &mut Context<Self>) {
        let others = self
            .state
            .worktree(key)
            .map(|wt| wt.other_tabs(tab))
            .unwrap_or_default();
        for other in others {
            let slot = (key.clone(), other);
            let has_edits = self
                .keyvalues
                .get(&slot)
                .is_some_and(|(v, _)| v.read(cx).has_edits(cx));
            if !self.exporting(&slot, cx) && !has_edits {
                self.close_tab(key, other, cx);
            }
        }
    }

    /// A layout's `✕` and Ctrl+Shift+W: closes all its panes, asking once first when any of
    /// them would lose live work (as Ctrl+W asks for one pane).
    pub(crate) fn request_close_layout(
        &mut self,
        key: &WorktreeKey,
        layout: LayoutId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panes = self
            .state
            .worktree(key)
            .map(|wt| wt.layouts().panes(layout))
            .unwrap_or_default();
        self.request_close_panes(key, panes, window, cx);
    }

    /// "Close Other Tabs": closes every shown layout of `key` but `keep` (settled ones stay),
    /// asking once for the whole batch when any pane would lose live work.
    pub(crate) fn close_other_layouts(
        &mut self,
        key: &WorktreeKey,
        keep: LayoutId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panes: Vec<TabId> = self
            .state
            .worktree(key)
            .map(|wt| {
                (wt.layouts().shown_tabs().into_iter())
                    .filter(|id| *id != keep)
                    .flat_map(|id| wt.layouts().panes(id))
                    .collect()
            })
            .unwrap_or_default();
        self.request_close_panes(key, panes, window, cx);
    }

    /// "Settle": hides the tab from the row; the layout moves on if it was the active one.
    pub(crate) fn settle_layout(
        &mut self,
        key: &WorktreeKey,
        id: LayoutId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let worktree = self.state.worktree_mut(key);
        if !worktree.settle_layout(id, manta_app::state::now_ms()) {
            return;
        }
        // A menu left open when the last settled tab returned must not pop up again.
        self.settled_menu_open = false;
        if let Some(pane) = worktree.active_tab() {
            self.activate_tab(key, pane, window, cx);
        }
        cx.notify();
    }

    /// Records where the dragged `tab` of `key` would land; a target it cannot use (splitting
    /// beside itself, a pane's center, its own layout) shows nothing.
    pub(crate) fn set_drop_target(
        &mut self,
        key: &WorktreeKey,
        tab: TabId,
        target: Option<DropTarget>,
        cx: &mut Context<Self>,
    ) {
        let Some(worktree) = self.state.worktree(key) else {
            return;
        };
        let layouts = worktree.layouts();
        let target = target.filter(|t| match *t {
            DropTarget::Pane(pane, PaneDrop::Edge(_)) => worktree.can_split(tab, pane),
            DropTarget::Pane(_, PaneDrop::Center) => false,
            DropTarget::Layout(layout) => {
                layouts.get(layout).is_some() && layouts.layout_of(tab) != Some(layout)
            }
            DropTarget::NewLayout(_) => layouts.layout_of(tab).is_some(),
        });
        self.object_drop = None; // a stale table-drag target must not outlive a new drag
        let next = Some(TabDrag { tab, target });
        if self.tab_drag != next {
            self.tab_drag = next;
            cx.notify();
        }
    }

    /// Forgets the drop target when `left` says the pointer left it.
    pub(crate) fn leave_drop_target(
        &mut self,
        left: impl Fn(&DropTarget) -> bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(drag) = &mut self.tab_drag
            && drag.target.as_ref().is_some_and(left)
        {
            drag.target = None;
            cx.notify();
        }
    }

    /// Drops `dragged` on the recorded target, if that target belongs to `onto` (where it
    /// landed). Ignores another worktree's tab.
    pub(crate) fn drop_tab(
        &mut self,
        dragged: &DraggedTab,
        onto: DropAnchor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(TabDrag { tab, target }) = self.tab_drag.take() else {
            return;
        };
        cx.notify();
        if tab != dragged.tab || self.state.active_worktree_key() != Some(&dragged.key) {
            return;
        }
        let key = dragged.key.clone();
        let moved =
            target.is_some_and(|target| self.state.worktree_mut(&key).drop_tab(tab, target, onto));
        if moved {
            self.activate_tab(&key, tab, window, cx);
        }
    }

    /// Moves the dragged tab-row tab to `index` of its worktree's row.
    pub(crate) fn drop_layout(
        &mut self,
        dragged: &DraggedLayout,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        if self.state.active_worktree_key() != Some(&dragged.key) {
            return;
        }
        if self
            .state
            .worktree_mut(&dragged.key)
            .reorder_layout(dragged.layout, index)
        {
            cx.notify();
        }
    }

    /// Keep exporting / Keep open (or Esc) in the close confirm: closes it and gives focus back.
    pub(crate) fn keep_exporting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(confirm) = self.close_export_confirm.take() else {
            return;
        };
        confirm
            .restore_focus
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
        cx.notify();
    }

    /// The close button of the close confirm: closing the tab drops its view (cancelling an
    /// export and removing its `.part` file) or stops its agent or terminal.
    pub(crate) fn confirm_close_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(confirm) = self.close_export_confirm.take() else {
            return;
        };
        self.focus.focus(window, cx);
        for tab in confirm.tabs {
            // The tab may be gone already; closing it would resurrect an empty worktree.
            if self
                .state
                .worktree(&confirm.key)
                .is_some_and(|wt| wt.tabs.iter().any(|t| t.id == tab))
            {
                self.close_tab(&confirm.key, tab, cx);
            }
        }
    }

    /// Opens the Export dialog of the active Table, Document, KeyValue, Query, or Result tab, when its Export is enabled.
    fn export_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(slot) = self.active_export_slot(cx) else {
            return;
        };
        if let Some((view, _)) = self.tables.get(&slot) {
            view.update(cx, |v, cx| v.open_export(window, cx));
        } else if let Some((view, _)) = self.documents.get(&slot) {
            view.update(cx, |v, cx| v.request_export(window, cx));
        } else if let Some((view, _)) = self.keyvalues.get(&slot) {
            view.update(cx, |v, cx| v.request_export(None, window, cx));
        } else if let Some((view, _)) = self.queries.get(&slot) {
            view.update(cx, |v, cx| v.open_export(window, cx));
        } else if let Some((view, _)) = self.results.get(&slot) {
            view.update(cx, |v, cx| v.open_export(window, cx));
        }
    }

    /// Opens the Export dialog for `object` in `key` (activating or opening its Table, Document or
    /// KeyValue tab).
    pub(crate) fn export_table(
        &mut self,
        key: WorktreeKey,
        object: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.data_model(&key) {
            DataModel::Tabular => {}
            DataModel::Document => {
                let tab_id = self.state.worktree_mut(&key).open_document(object, None);
                self.sync_inspector_flags(cx);
                if self.state.active_worktree_key() == Some(&key) {
                    self.ensure_document_views(window, cx);
                }
                if let Some((view, _)) = self.documents.get(&(key, tab_id)) {
                    view.update(cx, |dv, cx| dv.request_export(window, cx));
                }
                cx.notify();
                return;
            }
            DataModel::KeyValue => {
                let tab_id = self.state.worktree_mut(&key).open_keyvalue(object.clone());
                self.sync_inspector_flags(cx);
                if self.state.active_worktree_key() == Some(&key) {
                    self.ensure_keyvalue_views(window, cx);
                }
                if let Some((view, _)) = self.keyvalues.get(&(key, tab_id)) {
                    view.update(cx, |v, cx| v.request_export(Some(object), window, cx));
                }
                cx.notify();
                return;
            }
        }
        let tab_id = self.state.worktree_mut(&key).open_object(object);
        self.sync_inspector_flags(cx);
        if self.state.active_worktree_key() == Some(&key) {
            self.ensure_table_views(window, cx);
        }
        if let Some((view, _)) = self.tables.get(&(key, tab_id)) {
            view.update(cx, |tv, cx| tv.request_export(window, cx));
        }
        cx.notify();
    }

    /// The active tab's key when it is a Table, Document, KeyValue, Query, or Result tab whose Export is enabled.
    fn active_export_slot(&self, cx: &App) -> Option<(WorktreeKey, TabId)> {
        let key = self.state.active_worktree_key()?;
        let slot = (key.clone(), self.state.worktree(key)?.active_tab()?);
        let enabled = self
            .tables
            .get(&slot)
            .is_some_and(|(v, _)| v.read(cx).can_export())
            || self
                .documents
                .get(&slot)
                .is_some_and(|(v, _)| v.read(cx).can_export())
            || self
                .keyvalues
                .get(&slot)
                .is_some_and(|(v, _)| v.read(cx).can_export())
            || self
                .queries
                .get(&slot)
                .is_some_and(|(v, _)| v.read(cx).can_export())
            || self
                .results
                .get(&slot)
                .is_some_and(|(v, _)| v.read(cx).can_export());
        enabled.then_some(slot)
    }

    /// Closes a tab of `key`. For an agent tab, revokes its token, then drops the PTY.
    fn close_tab(&mut self, key: &WorktreeKey, tab: TabId, cx: &mut Context<Self>) {
        // Dropping a table, document, structure editor, ER diagram, or query view cancels its running task.
        self.tables.remove(&(key.clone(), tab));
        self.documents.remove(&(key.clone(), tab));
        self.keyvalues.remove(&(key.clone(), tab));
        self.new_tables.remove(&(key.clone(), tab));
        self.er_diagrams.remove(&(key.clone(), tab));
        self.routine_views.remove(&(key.clone(), tab));
        self.compare_syncs.remove(&(key.clone(), tab));
        self.pending_compare_source.remove(&(key.clone(), tab));
        self.server_dashboards.remove(&(key.clone(), tab));
        self.cli_tabs.remove(&(key.clone(), tab));
        self.queries.remove(&(key.clone(), tab));
        self.results.remove(&(key.clone(), tab));
        let mut record = match self.asleep.get(&(key.clone(), tab)) {
            Some(Wake::Agent(rec)) => Some(rec.clone()),
            _ => None,
        };
        self.end_wake(key, tab);
        if let Some(session_id) = self.state.worktree_mut(key).close_tab(tab)
            && let Some(agent) = self.agents.remove(&session_id)
        {
            self.revoke(agent.token.clone());
            SessionBundle::cleanup_dir(&agent.session_dir);
            record = Some(agent.record.clone());
            drop(agent); // Kills the PTY, after the revoke was queued.
        }
        // The tab is gone for good, so is the session file Manta picked for it.
        if let Some(path) = record
            .and_then(|r| r.provider_session?.transcript_path)
            .filter(|p| is_session_file(&self.services.data_dir, p))
        {
            self.services.runtime.spawn_blocking(move || {
                let _ = std::fs::remove_file(path);
            });
        }
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    /// Makes `tab` of `key` active; an agent tab also gets keyboard focus.
    fn activate_tab(
        &mut self,
        key: &WorktreeKey,
        tab: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let worktree = self.state.worktree_mut(key);
        worktree.activate_tab(tab);
        let session = worktree.tabs.iter().find_map(|t| match &t.kind {
            TabKind::Agent { agent_session_id } if t.id == tab => Some(agent_session_id.clone()),
            _ => None,
        });
        if let Some(agent) = session.and_then(|s| self.agents.get(&s)) {
            agent.terminal.focus_handle(cx).focus(window, cx);
        } else if let Some(cli) = self.cli_tabs.get(&(key.clone(), tab)) {
            cli.terminal.focus_handle(cx).focus(window, cx);
        } else if let Some((er, _)) = self.er_diagrams.get(&(key.clone(), tab)) {
            er.focus_handle(cx).focus(window, cx);
        } else if let Some((cs, _)) = self.compare_syncs.get(&(key.clone(), tab)) {
            cs.focus_handle(cx).focus(window, cx);
        } else if let Some((sd, _)) = self.server_dashboards.get(&(key.clone(), tab)) {
            sd.focus_handle(cx).focus(window, cx);
        }
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    /// Activates `layout` of `key` (a tab-row click): its focused pane takes focus as with
    /// [`Self::activate_tab`], so a terminal left in the previous layout loses the keyboard.
    pub(crate) fn activate_layout(
        &mut self,
        key: &WorktreeKey,
        layout: LayoutId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let worktree = self.state.worktree_mut(key);
        if !worktree.activate_layout(layout) {
            return;
        }
        if let Some(pane) = worktree.active_tab() {
            self.activate_tab(key, pane, window, cx);
        }
    }

    /// From the explorer's live-agent list or command palette: selects the agent's database,
    /// shows its tab and focuses its terminal.
    pub(crate) fn focus_agent(&mut self, session_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent) = self.agents.get(session_id) else {
            return;
        };
        self.peek = None;
        let (key, tab) = (agent.worktree.clone(), agent.tab);
        self.show_worktree(key.clone(), cx);
        self.activate_tab(&key, tab, window, cx);
    }

    /// Collapses or reopens the unified Explorer sidebar; saved off the UI thread.
    pub(crate) fn toggle_explorer(&mut self, cx: &mut Context<Self>) {
        self.ui_prefs.toggle_explorer();
        self.help_menu_open = false;
        self.display_menu_open = false;
        let collapsed = self.ui_prefs.explorer_collapsed;
        save_ui_prefs(cx, |prefs| prefs.explorer_collapsed = collapsed);
        cx.notify();
    }

    fn sync_right_dock_pref(&mut self, cx: &mut Context<Self>) {
        let (open, tab) = (self.right_dock.open, self.right_dock.tab);
        if self.ui_prefs.right_panel_open != open || self.ui_prefs.right_panel_tab != tab {
            self.ui_prefs.right_panel_open = open;
            self.ui_prefs.right_panel_tab = tab;
            save_ui_prefs(cx, move |prefs| {
                prefs.right_panel_open = open;
                prefs.right_panel_tab = tab;
            });
        }
        self.sync_inspector_flags(cx);
    }

    /// Opens or closes the unified right dock; saved off the UI thread.
    pub(crate) fn toggle_right_dock(&mut self, cx: &mut Context<Self>) {
        self.right_dock.toggle();
        self.sync_right_dock_pref(cx);
        cx.notify();
    }

    pub(crate) fn open_right_dock_tab(&mut self, tab: RightDockTab, cx: &mut Context<Self>) {
        self.right_dock.open_tab(tab);
        self.sync_right_dock_pref(cx);
        cx.notify();
    }

    /// The strip's Review: opens the Approvals panel and brings the card into view, highlighted.
    pub(crate) fn review_approval(&mut self, approval_id: String, cx: &mut Context<Self>) {
        self.open_right_dock_tab(RightDockTab::Approvals, cx);
        if let Some(i) = self.state.review_target_index(&approval_id) {
            self.approvals_scroll.scroll_to_item(i);
        }
        self.highlighted_approval = Some(approval_id);
    }

    pub(crate) fn toggle_right_dock_tab(&mut self, tab: RightDockTab, cx: &mut Context<Self>) {
        self.right_dock.toggle_tab(tab);
        self.sync_right_dock_pref(cx);
        cx.notify();
    }

    pub(crate) fn close_right_dock(&mut self, cx: &mut Context<Self>) {
        self.right_dock.close();
        self.sync_right_dock_pref(cx);
        cx.notify();
    }

    fn active_inspector_slot(&self) -> Option<(WorktreeKey, TabId, ActiveInspectorKind)> {
        let key = self.state.active_worktree_key()?;
        let wt = self.state.worktree(key)?;
        let tab_id = wt.active_tab()?;
        let tab = wt.tabs.iter().find(|t| t.id == tab_id)?;
        let kind = match tab.kind {
            TabKind::Table { .. } => ActiveInspectorKind::Table,
            TabKind::Document { .. } => ActiveInspectorKind::Document,
            TabKind::Query { .. } => ActiveInspectorKind::Query,
            TabKind::Result { .. } => ActiveInspectorKind::Result,
            TabKind::ErDiagram { .. } => ActiveInspectorKind::ErDiagram,
            TabKind::ServerDashboard => ActiveInspectorKind::ServerDashboard,
            _ => return None,
        };
        Some((key.clone(), tab_id, kind))
    }

    fn open_jump(&mut self, key: &WorktreeKey, target: &FkTarget, cx: &mut Context<Self>) {
        let model = self.data_model(key);
        let worktree = self.state.worktree_mut(key);
        match model {
            DataModel::Tabular | DataModel::Document => worktree.open_jump(
                target.object.clone(),
                target.filter.clone(),
                target.tab_title(),
            ),
            DataModel::KeyValue => worktree.open_keyvalue(target.object.clone()),
        };
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    pub(crate) fn sync_inspector_flags(&self, cx: &mut Context<Self>) -> Vec<WeakInspectorHost> {
        let dock_inspector =
            self.right_dock.open && self.right_dock.tab == RightDockTab::Inspector;
        let active = dock_inspector
            .then(|| self.active_inspector_slot())
            .flatten();
        let active_table = active
            .as_ref()
            .filter(|(_, _, k)| *k == ActiveInspectorKind::Table)
            .map(|(wk, id, _)| (wk.clone(), *id));
        let active_document = active
            .as_ref()
            .filter(|(_, _, k)| *k == ActiveInspectorKind::Document)
            .map(|(wk, id, _)| (wk.clone(), *id));
        let active_query = active
            .as_ref()
            .filter(|(_, _, k)| *k == ActiveInspectorKind::Query)
            .map(|(wk, id, _)| (wk.clone(), *id));
        let active_result = active
            .as_ref()
            .filter(|(_, _, k)| *k == ActiveInspectorKind::Result)
            .map(|(wk, id, _)| (wk.clone(), *id));
        let active_er = active
            .as_ref()
            .filter(|(_, _, k)| *k == ActiveInspectorKind::ErDiagram)
            .map(|(wk, id, _)| (wk.clone(), *id));
        let active_sd = active
            .as_ref()
            .filter(|(_, _, k)| *k == ActiveInspectorKind::ServerDashboard)
            .map(|(wk, id, _)| (wk.clone(), *id));

        let mut changed = Vec::new();
        for (slot, (view, _)) in &self.tables {
            let open = active_table.as_ref() == Some(slot);
            if view.read(cx).is_inspector_open() != open {
                view.update(cx, |tv, cx| tv.set_inspector_open(open, cx));
                changed.push(WeakInspectorHost::Table(view.downgrade()));
            }
        }
        for (slot, (view, _)) in &self.documents {
            let open = active_document.as_ref() == Some(slot);
            if view.read(cx).is_inspector_open() != open {
                view.update(cx, |dv, cx| dv.set_inspector_open(open, cx));
                changed.push(WeakInspectorHost::Document(view.downgrade()));
            }
        }
        for (slot, (view, _)) in &self.queries {
            let open = active_query.as_ref() == Some(slot);
            if view.read(cx).is_inspector_open() != open {
                view.update(cx, |qv, cx| qv.set_inspector_open(open, cx));
                changed.push(WeakInspectorHost::Query(view.downgrade()));
            }
        }
        for (slot, (view, _)) in &self.results {
            let open = active_result.as_ref() == Some(slot);
            if view.read(cx).is_inspector_open() != open {
                view.update(cx, |rg, cx| rg.set_inspector_open(open, cx));
                changed.push(WeakInspectorHost::Result(view.downgrade()));
            }
        }
        for (slot, (view, _)) in &self.er_diagrams {
            let open = active_er.as_ref() == Some(slot);
            if view.read(cx).is_inspector_open() != open {
                view.update(cx, |er, cx| er.set_inspector_open(open, cx));
                changed.push(WeakInspectorHost::ErDiagram(view.downgrade()));
            }
        }
        for (slot, (view, _)) in &self.server_dashboards {
            let open = active_sd.as_ref() == Some(slot);
            if view.read(cx).is_inspector_open() != open {
                view.update(cx, |sd, cx| sd.set_inspector_open(open, cx));
                changed.push(WeakInspectorHost::ServerDashboard(view.downgrade()));
            }
        }
        changed
    }

    fn sync_active_inspector(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((key, id, kind)) = self.active_inspector_slot() else {
            return;
        };
        let slot = (key, id);
        match kind {
            ActiveInspectorKind::Table => {
                if let Some((view, _)) = self.tables.get(&slot)
                    && view.read(cx).is_data_mode()
                {
                    view.update(cx, |tv, cx| tv.sync_inspector_if_needed(window, cx));
                }
            }
            ActiveInspectorKind::Document => {
                if let Some((view, _)) = self.documents.get(&slot) {
                    view.update(cx, |dv, cx| dv.sync_inspector_if_needed(window, cx));
                }
            }
            ActiveInspectorKind::Query => {
                if let Some((view, _)) = self.queries.get(&slot) {
                    view.update(cx, |qv, cx| qv.sync_inspector_if_needed(window, cx));
                }
            }
            ActiveInspectorKind::Result => {
                if let Some((view, _)) = self.results.get(&slot) {
                    view.update(cx, |rg, cx| rg.sync_inspector_if_needed(window, cx));
                }
            }
            ActiveInspectorKind::ErDiagram | ActiveInspectorKind::ServerDashboard => {}
        }
    }

    /// Returns the active tab's inspector view for `RightDock` (`Inspector` tab).
    pub(crate) fn active_inspector_element(&self, cx: &App) -> Option<AnyElement> {
        let (key, id, kind) = self.active_inspector_slot()?;
        let slot = (key, id);
        match kind {
            ActiveInspectorKind::Table => {
                let (view, _) = self.tables.get(&slot)?;
                let tv = view.read(cx);
                tv.is_data_mode()
                    .then(|| tv.inspector().clone().into_any_element())
            }
            ActiveInspectorKind::Document => {
                let (view, _) = self.documents.get(&slot)?;
                Some(view.read(cx).inspector().clone().into_any_element())
            }
            ActiveInspectorKind::Query => {
                let (view, _) = self.queries.get(&slot)?;
                Some(view.read(cx).inspector().clone().into_any_element())
            }
            ActiveInspectorKind::Result => {
                let (view, _) = self.results.get(&slot)?;
                view.read(cx)
                    .inspector()
                    .map(|insp| insp.clone().into_any_element())
            }
            ActiveInspectorKind::ErDiagram => {
                let (view, _) = self.er_diagrams.get(&slot)?;
                view.read(cx).inspector_element(view, cx)
            }
            ActiveInspectorKind::ServerDashboard => {
                let (view, _) = self.server_dashboards.get(&slot)?;
                view.read(cx).inspector_element(view, cx)
            }
        }
    }

    /// Returns to the Connection Hub without closing open worktrees or agent sessions.
    pub(crate) fn open_connection_hub(&mut self, cx: &mut Context<Self>) {
        if self.has_modal_open(cx) {
            return;
        }
        if let Some((df, _)) = &self.data_file_view
            && df.read(cx).is_dirty()
        {
            df.update(cx, |v, cx| v.prompt_discard(cx));
            return;
        }
        self.dismiss_explorer_popovers();
        self.data_file_view = None;
        self.state.open_connection_hub();
        self.sync_inspector_flags(cx);
        cx.notify();
    }

    /// Toggles compact grid density; saved off the UI thread.
    pub(crate) fn toggle_compact_density(&mut self, cx: &mut Context<Self>) {
        self.ui_prefs.grid_density = self.ui_prefs.grid_density.toggled();
        let density = self.ui_prefs.grid_density;
        save_ui_prefs(cx, |prefs| prefs.grid_density = density);
        cx.refresh_windows();
        cx.notify();
    }

    fn apply_ui_scale(&mut self, scale: UiScale, window: &mut Window, cx: &mut Context<Self>) {
        self.ui_prefs.ui_scale = scale;
        set_ui_scale(scale, window, cx);
        cx.notify();
    }

    /// The "+" menu's entries for its current search.
    pub(crate) fn plus_entries(&self, cx: &App) -> Vec<PlusEntry> {
        let query = self.plus_menu.search.read(cx).value().to_string();
        filter_plus_entries(
            plus_menu_entries(
                &self.plus_menu.detected,
                self.active_read_only(),
                self.active_engine(),
            ),
            &query,
        )
    }

    /// Moves the "+" menu's keyboard highlight to the next (`delta` 1) or previous (-1)
    /// enabled entry.
    pub(crate) fn step_plus_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let entries = self.plus_entries(cx);
        let current = if entries
            .get(self.plus_menu.highlight)
            .is_some_and(|e| e.enabled)
        {
            self.plus_menu.highlight
        } else {
            usize::MAX
        };
        if let Some(next) = step_highlight(&entries, current, delta) {
            self.plus_menu.highlight = next;
            cx.notify();
        }
    }

    /// Enter in the "+" menu: runs the highlighted entry. An agent opens as a tab; the
    /// custom command runs only once its command line is filled in (in its submenu).
    pub(crate) fn confirm_plus_highlight(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.plus_entries(cx);
        let index = match entries.get(self.plus_menu.highlight) {
            Some(entry) if entry.enabled => self.plus_menu.highlight,
            _ => match step_highlight(&entries, usize::MAX, 1) {
                Some(index) => index,
                None => return,
            },
        };
        let action = entries[index].action.clone();
        if action == PlusAction::CustomCommand
            && self.plus_menu.custom.read(cx).value().trim().is_empty()
        {
            self.plus_menu.custom_open = true;
            self.plus_menu.custom.focus_handle(cx).focus(window, cx);
            cx.notify();
            return;
        }
        self.run_plus_action(action, window, cx);
    }

    /// Drops every worktree's pending placement: it must not outlive the menu that set it.
    fn clear_placement(&mut self) {
        self.state.clear_placements();
    }

    /// Takes the active worktree's pending placement for a launch that opens its pane later.
    fn take_placement(&mut self) -> Option<(TabId, SplitSide)> {
        let key = self.state.active_worktree_key().cloned()?;
        self.state.worktree_mut(&key).pending_placement.take()
    }

    /// Session ids in the sidebar's Agents display order.
    pub(crate) fn agent_order(&self) -> Vec<String> {
        manta_app::sidebar::group_agents(self.agent_rows())
            .into_iter()
            .flat_map(|(_, rows)| rows.into_iter().map(|r| r.session_id))
            .collect()
    }

    /// Alt+Up/Down: goes to the next (`by` = 1) or previous agent in sidebar order, wrapping,
    /// as a click on its row would, and brings its tab back to the row if settled.
    fn step_agent(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.agent_order();
        if order.is_empty() || self.has_modal_open(cx) {
            return;
        }
        let current = self
            .state
            .active_worktree()
            .and_then(|wt| wt.tabs.iter().find(|t| Some(t.id) == wt.active_tab()))
            .and_then(|t| match &t.kind {
                TabKind::Agent { agent_session_id } => {
                    order.iter().position(|s| s == agent_session_id)
                }
                _ => None,
            });
        let n = order.len() as isize;
        let next = match current {
            Some(i) => (i as isize + by).rem_euclid(n),
            None if by > 0 => 0,
            None => n - 1,
        } as usize;
        let session = order[next].clone();
        if let Some(agent) = self.agents.get(&session) {
            let (key, tab) = (agent.worktree.clone(), agent.tab);
            let worktree = self.state.worktree_mut(&key);
            if let Some(layout) = worktree.layouts().layout_of(tab) {
                worktree.unsettle_layout(layout);
            }
        }
        self.focus_agent(&session, window, cx);
    }

    /// Runs `change` on the active worktree's state, then re-focuses its focused pane the way
    /// a click does. `change` returns whether anything changed.
    fn change_active_layout(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut manta_app::state::WorktreeState) -> bool,
    ) {
        if self.has_modal_open(cx) {
            return;
        }
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let worktree = self.state.worktree_mut(&key);
        if change(worktree)
            && let Some(pane) = worktree.active_tab()
        {
            self.activate_tab(&key, pane, window, cx);
        }
    }

    /// Ctrl+1..9: the `n`th (0-based) shown tab.
    fn select_nth_tab(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.change_active_layout(window, cx, |wt| {
            (wt.layouts().nth_shown(n)).is_some_and(|id| wt.activate_layout(id))
        });
    }

    /// Opens the "+" menu; with `side`, the next pane opens on that side of the focused pane.
    pub(crate) fn split_with_plus_menu(
        &mut self,
        side: Option<SplitSide>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal_open(cx) {
            return;
        }
        if let Some(key) = self.state.active_worktree_key().cloned() {
            let worktree = self.state.worktree_mut(&key);
            worktree.pending_placement = worktree.active_tab().zip(side);
        }
        self.set_plus_menu_open(true, window, cx);
    }

    /// Ctrl+Shift+W: closes the active tab, asking first when it would lose live work.
    fn close_active_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal_open(cx) {
            return;
        }
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        if let Some(id) = self.state.worktree(&key).and_then(|wt| wt.layouts().active()) {
            self.request_close_layout(&key, id, window, cx);
        }
    }

    /// F2: renames the active tab.
    fn rename_active_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal_open(cx) {
            return;
        }
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        if let Some(id) = self.state.worktree(&key).and_then(|wt| wt.layouts().active()) {
            self.start_rename_layout(key, id, window, cx);
        }
    }

    /// Opens the command palette, filtered to `filter` (Ctrl+O: tables); the same shortcut
    /// again closes it. Focus returns where it was when the palette closes.
    pub(crate) fn open_palette(
        &mut self,
        filter: Option<PaletteKind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.palette.open && self.palette.filter == filter {
            self.close_palette(window, cx);
            return;
        }
        if !self.palette.open {
            // Focus that is gone by then (e.g. the closed "+" menu's search field) falls back
            // to the shell through the focus-lost watch.
            self.palette.restore_focus = window.focused(cx);
        }
        self.plus_menu.open = false;
        self.dismiss_explorer_popovers();
        self.palette.items = self.palette_items(cx);
        self.palette.filter = filter;
        self.palette.highlight = 0;
        self.palette.open = true;
        self.palette
            .search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.palette.search.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Closes the palette and gives focus back.
    pub(crate) fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.open {
            self.clear_placement();
        }
        self.dismiss_palette(window, cx);
    }

    /// Closes the palette without dropping a pending placement (an item is about to open).
    fn dismiss_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.palette.open {
            return;
        }
        self.palette.open = false;
        self.palette.items.clear();
        let focus = self
            .palette
            .restore_focus
            .take()
            .unwrap_or_else(|| self.focus.clone());
        focus.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn step_palette(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.palette.step(delta, cx);
        cx.notify();
    }

    /// Enter in the palette: runs the highlighted item.
    pub(crate) fn confirm_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(target) = self.palette.highlighted(cx) {
            self.run_palette_target(target, window, cx);
        }
    }

    /// Closes the palette, then jumps to or runs `target`.
    pub(crate) fn run_palette_target(
        &mut self,
        target: PaletteTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_palette(window, cx);
        match target {
            PaletteTarget::SelectConnection(id) => self.select_connection(id, cx),
            PaletteTarget::SelectWorktree(key) => self.show_worktree(key, cx),
            PaletteTarget::OpenObject(key, object) => {
                self.show_worktree(key.clone(), cx);
                self.open_object(&key, object, cx);
            }
            PaletteTarget::OpenRoutine(key, routine) => {
                self.show_worktree(key.clone(), cx);
                self.open_routine(&key, routine, cx);
            }
            PaletteTarget::ActivateTab(key, tab) => {
                self.show_worktree(key.clone(), cx);
                self.activate_tab(&key, tab, window, cx);
            }
            PaletteTarget::FocusAgent(session_id) => self.focus_agent(&session_id, window, cx),
            PaletteTarget::OpenSavedQuery(key, id) => {
                self.show_worktree(key.clone(), cx);
                self.open_saved_query(&key, &id, cx);
            }
            PaletteTarget::OpenLinkedSql(key, path) => {
                self.show_worktree(key.clone(), cx);
                self.open_linked_sql_file(&key, path, cx);
            }
            PaletteTarget::Action(action) => self.run_app_action(action, window, cx),
        }
        if !self.palette.open {
            self.clear_placement();
        }
        cx.notify();
    }

    /// Makes `key` the active worktree (with its connection selected) unless it already is.
    fn show_worktree(&mut self, key: WorktreeKey, cx: &mut Context<Self>) {
        if self.has_modal_open(cx) {
            return;
        }
        self.dismiss_explorer_popovers();
        if self.state.active_worktree_key() != Some(&key) {
            let conn_id = key.connection_id.clone();
            // Select the target worktree first so `select_connection` sees an active worktree
            // on `conn_id` and skips activating/loading the connection's default database.
            self.select_worktree(key, cx);
            self.select_connection(conn_id, cx);
            self.sync_inspector_flags(cx);
        }
    }

    fn run_app_action(&mut self, action: AppAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            AppAction::NewQuery => self.open_query(cx),
            AppAction::NewTable => self.open_new_table_in_active(window, cx),
            AppAction::NewConnection => self.open_form(window, cx),
            AppAction::LaunchAgent(id) => self.launch_agent(id, None, window, cx),
            AppAction::OpenAiAgentSettings => {
                self.open_settings_route(SettingsRoute::section(SettingsSection::Agents), window, cx)
            }
            AppAction::OpenApprovals => self.toggle_approvals(cx),
            AppAction::Reconnect => {
                if let Some(id) = self.state.selected_connection().map(str::to_string) {
                    self.reconnect(id, cx);
                }
            }
            AppAction::Refresh => {
                if let Some(key) = self.state.active_worktree_key().cloned() {
                    self.load_key_counts(&key.connection_id, cx);
                    self.load_objects(key, cx);
                }
            }
            AppAction::ThemeLight => set_theme_pref(ThemePref::Light, window, cx),
            AppAction::ThemeDark => set_theme_pref(ThemePref::Dark, window, cx),
            AppAction::ThemeSystem => set_theme_pref(ThemePref::System, window, cx),
            AppAction::SwitchTheme => self.open_settings_route(
                SettingsRoute::section(SettingsSection::Appearance),
                window,
                cx,
            ),
            AppAction::ImportTheme => {
                self.open_settings_route(
                    SettingsRoute::section(SettingsSection::Appearance),
                    window,
                    cx,
                );
                if let Some((page, _)) = &self.settings_page {
                    page.update(cx, |p, cx| p.trigger_import_theme(window, cx));
                }
            }
            AppAction::ZoomIn => self.apply_ui_scale(ui_scale(cx).step_up(), window, cx),
            AppAction::ZoomOut => self.apply_ui_scale(ui_scale(cx).step_down(), window, cx),
            AppAction::ZoomReset => self.apply_ui_scale(UiScale::S100, window, cx),
            AppAction::ToggleExplorer => self.toggle_explorer(cx),
            AppAction::ToggleRightDock => self.toggle_right_dock(cx),
            AppAction::OpenConnectionHub => self.open_connection_hub(cx),
            AppAction::ToggleCompactDensity => self.toggle_compact_density(cx),
            AppAction::Export => self.export_active(window, cx),
            AppAction::Import => self.import_active(window, cx),
            AppAction::OpenMcpServer => self.open_mcp_dialog(window, cx),
            AppAction::ImportConnections => {
                self.open_import_connections_dialog(ImportTab::Client, window, cx)
            }
            AppAction::DetectProjectConnections => {
                self.open_import_connections_dialog(ImportTab::Project, window, cx)
            }
            AppAction::BackupDatabase => {
                if let Some(wk) = self.state.active_worktree_key().cloned() {
                    self.open_backup_restore_dialog(wk, BackupRestoreTab::Backup, window, cx);
                }
            }
            AppAction::RestoreDatabase => {
                if let Some(wk) = self.state.active_worktree_key().cloned()
                    && !self.active_read_only()
                {
                    self.open_backup_restore_dialog(wk, BackupRestoreTab::Restore, window, cx);
                }
            }
            AppAction::OpenErDiagram => self.open_er_diagram_in_active(window, cx),
            AppAction::OpenCompareSync => self.open_compare_sync_in_active(window, cx),
            AppAction::OpenServerDashboard => self.open_server_dashboard_in_active(window, cx),
            AppAction::OpenDbCli => self.launch_db_cli(None, window, cx),
            AppAction::OpenDataFile => self.open_data_file_picker(window, cx),
            AppAction::OpenMantaBundle => self.open_manta_bundle_dialog(window, cx),
            AppAction::OpenProfiles => self.open_profiles_dialog(window, cx),
            AppAction::OpenCloudDiscovery => self.open_cloud_discovery_dialog(window, cx),
            AppAction::LinkSqlFolder => {
                if let Some(wk) = self.state.active_worktree_key().cloned() {
                    self.link_sql_folder_picker(wk, window, cx);
                }
            }
            AppAction::OpenSettings => self.open_settings_dialog(window, cx),
            AppAction::OpenShortcuts => self.open_shortcuts_dialog(window, cx),
            AppAction::ShowSettledTabs => self.settled_menu_open = true,
        }
        cx.notify();
    }

    /// `connection · database` for subtitles.
    fn location(&self, key: &WorktreeKey) -> String {
        let name = self
            .connection(&key.connection_id)
            .map_or(key.connection_id.as_str(), |c| c.name.as_str());
        format!("{name} · {}", key.database)
    }

    /// Everything the palette can jump to or run, in its browsing order: actions, open tabs
    /// and agents (active worktree first), connections, databases, then the tables and views
    /// of trees already loaded (nothing is loaded for the palette).
    fn palette_items(&self, cx: &App) -> Vec<PaletteItem> {
        let mut items = Vec::new();
        let active = self.state.active_worktree_key().cloned();
        let action = |title: &str, subtitle: Option<String>, action: AppAction| PaletteItem {
            title: title.to_string(),
            subtitle,
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(action),
        };

        // Actions.
        let active_spec = self.active_engine().map(EngineKind::spec);
        let active_features = active_spec.map(|s| s.features);
        let active_location = active.as_ref().map(|key| self.location(key));
        if active.is_some() {
            items.push(action(
                tr("New Query"),
                active_location.clone(),
                AppAction::NewQuery,
            ));
            if !self.active_read_only()
                && active_features.is_none_or(|f| f.supports_ddl_editor)
            {
                items.push(action(
                    tr("New Table"),
                    active_location.clone(),
                    AppAction::NewTable,
                ));
            }
            if active_spec.is_none_or(|s| s.data_model == DataModel::Tabular) {
                items.push(action(
                    tr("View ER Diagram"),
                    active_location.clone(),
                    AppAction::OpenErDiagram,
                ));
            }
            if active_features.is_none_or(|f| f.supports_schema_sync || f.supports_row_sync) {
                items.push(action(
                    if manta_app::license::is_pro(cx) {
                        tr("Compare & Sync Databases…")
                    } else {
                        tr("Compare & Sync Databases… · Pro")
                    },
                    active_location.clone(),
                    AppAction::OpenCompareSync,
                ));
            }
            if active_features.is_none_or(|f| f.supports_sessions || f.supports_maintenance) {
                items.push(action(
                    tr("Server Dashboard & Maintenance"),
                    active_location.clone(),
                    AppAction::OpenServerDashboard,
                ));
            }
            if active_features.is_none_or(|f| f.supports_interactive_cli)
                && !(self.active_read_only()
                    && self
                        .active_engine()
                        .is_some_and(manta_app::backup::tools::interactive_cli_refuses_read_only))
            {
                items.push(action(
                    tr("Open DB CLI Terminal"),
                    active_location.clone(),
                    AppAction::OpenDbCli,
                ));
            }
            items.push(action(
                tr("Link SQL Folder…"),
                active_location.clone(),
                AppAction::LinkSqlFolder,
            ));
        }
        items.push(action(tr("New Connection…"), None, AppAction::NewConnection));
        items.push(action(
            tr("Open Data File (CSV / JSON / XLSX)…"),
            None,
            AppAction::OpenDataFile,
        ));
        items.push(action(
            tr("Team Sync & .manta Bundles…"),
            None,
            AppAction::OpenMantaBundle,
        ));
        items.push(action(
            tr("Credential & SSH Tunnel Profiles…"),
            None,
            AppAction::OpenProfiles,
        ));
        items.push(action(
            tr("Cloud Auth & AWS RDS Discovery…"),
            None,
            AppAction::OpenCloudDiscovery,
        ));
        items.push(action(
            tr("Import Connections from Client…"),
            None,
            AppAction::ImportConnections,
        ));
        items.push(action(
            tr("Detect Connections from Project Folder…"),
            None,
            AppAction::DetectProjectConnections,
        ));
        if active.is_some()
            && let Ok(cache) = self.services.agent_cache.read()
        {
            for item in cache
                .plus_agent_items(&self.ui_prefs.ai_agents)
                .into_iter()
                .filter(|item| item.installed)
            {
                items.push(action(
                    &trf!("Launch {agent}", agent = item.label),
                    active_location.clone(),
                    AppAction::LaunchAgent(item.id),
                ));
            }
        }
        items.push(action(
            tr("Configure AI Agents…"),
            None,
            AppAction::OpenAiAgentSettings,
        ));
        items.push(action(tr("Open Approvals"), None, AppAction::OpenApprovals));
        if let Some(n) = active
            .as_ref()
            .and_then(|k| self.state.worktree(k))
            .map(|wt| wt.layouts().settled_count())
            .filter(|n| *n > 0)
        {
            items.push(action(
                tr("Show Settled Tabs"),
                Some(trf!("{n} settled", n = n)),
                AppAction::ShowSettledTabs,
            ));
        }
        items.push(action(tr("MCP Server…"), None, AppAction::OpenMcpServer));
        if self.active_export_slot(cx).is_some() {
            items.push(action(
                tr("Export…"),
                active_location.clone(),
                AppAction::Export,
            ));
        }
        if let Some(wk) = active.as_ref() {
            if active_features.is_none_or(|f| f.supports_backup_restore) {
                items.push(action(
                    tr("Backup Database…"),
                    active_location.clone(),
                    AppAction::BackupDatabase,
                ));
                if !self.active_read_only() {
                    items.push(action(
                        tr("Restore Database…"),
                        active_location.clone(),
                        AppAction::RestoreDatabase,
                    ));
                }
            }
            if !self.active_read_only()
                && !self.is_import_running(wk)
                && active_features.is_none_or(|f| f.supports_sql_import)
            {
                items.push(action(
                    tr("Import file…"),
                    active_location.clone(),
                    AppAction::Import,
                ));
            }
        }
        if let Some(conn) = self
            .state
            .selected_connection()
            .and_then(|id| self.connection(id))
        {
            items.push(action(
                tr("Reconnect"),
                Some(conn.name.clone()),
                AppAction::Reconnect,
            ));
        }
        if active.is_some() {
            items.push(action(
                tr("Refresh Tables and Views"),
                active_location.clone(),
                AppAction::Refresh,
            ));
        }
        let theme = cx.try_global::<ActiveTheme>().map(|t| t.pref);
        for (title, pref, act) in [
            (tr("Theme: Light"), ThemePref::Light, AppAction::ThemeLight),
            (tr("Theme: Dark"), ThemePref::Dark, AppAction::ThemeDark),
            (tr("Theme: System"), ThemePref::System, AppAction::ThemeSystem),
        ] {
            let current = (theme == Some(pref)).then(|| tr("current").to_string());
            items.push(action(title, current, act));
        }
        let active_theme_name = cx.try_global::<ActiveTheme>().map(|t| t.def.name.clone());
        items.push(action(
            tr("Appearance: Switch Theme…"),
            active_theme_name,
            AppAction::SwitchTheme,
        ));
        items.push(action(
            tr("Appearance: Import Theme…"),
            None,
            AppAction::ImportTheme,
        ));
        let scale = ui_scale(cx);
        let scale_label = Some(scale.label().to_string());
        items.push(action(
            tr("Zoom In (UI Scale)"),
            scale_label.clone(),
            AppAction::ZoomIn,
        ));
        items.push(action(
            tr("Zoom Out (UI Scale)"),
            scale_label,
            AppAction::ZoomOut,
        ));
        items.push(action(
            tr("Reset UI Scale (100%)"),
            (scale != UiScale::S100).then(|| scale.label().to_string()),
            AppAction::ZoomReset,
        ));
        items.push(action(tr("Toggle Explorer"), None, AppAction::ToggleExplorer));
        items.push(action(
            tr("Toggle Right Dock"),
            None,
            AppAction::ToggleRightDock,
        ));
        items.push(action(
            tr("Open Connection Hub"),
            None,
            AppAction::OpenConnectionHub,
        ));
        items.push(action(
            tr("Toggle Compact Grid Density"),
            None,
            AppAction::ToggleCompactDensity,
        ));
        items.push(action(tr("Settings…"), None, AppAction::OpenSettings));
        items.push(action(
            tr("Keyboard Shortcuts"),
            None,
            AppAction::OpenShortcuts,
        ));

        // Open tabs and agents, active worktree first, then the others by key.
        let mut worktrees: Vec<_> = self.state.worktrees().collect();
        worktrees.sort_by_key(|(key, _)| {
            (
                Some(*key) != active.as_ref(),
                key.connection_id.clone(),
                key.database.clone(),
            )
        });
        for (key, worktree) in worktrees {
            let location = self.location(key);
            for tab in &worktree.tabs {
                items.push(match &tab.kind {
                    TabKind::Agent { agent_session_id } => {
                        let running = self
                            .agents
                            .get(agent_session_id)
                            .is_some_and(|a| a.exit.is_none());
                        PaletteItem {
                            title: self
                                .agent_name(agent_session_id)
                                .unwrap_or_else(|| tab.shown_title()),
                            subtitle: Some(format!(
                                "{location} · {}",
                                if running {
                                    tr("running")
                                } else if self.asleep.contains_key(&(key.clone(), tab.id)) {
                                    tr("asleep")
                                } else {
                                    tr("exited")
                                }
                            )),
                            kind: PaletteKind::Agent,
                            target: PaletteTarget::agent_tab(
                                running,
                                key,
                                tab.id,
                                agent_session_id,
                            ),
                        }
                    }
                    _ => PaletteItem {
                        title: tab.shown_title(),
                        subtitle: Some(location.clone()),
                        kind: PaletteKind::Tab,
                        target: PaletteTarget::ActivateTab(key.clone(), tab.id),
                    },
                });
            }
        }

        // Connections, then their loaded databases.
        let connections = match &self.connections {
            Loadable::Ready(list) => list.as_slice(),
            _ => &[],
        };
        for conn in connections {
            items.push(PaletteItem {
                title: conn.name.clone(),
                subtitle: Some(format!("{} · {}", conn.engine.spec().label, env_label(conn.env_tag))),
                kind: PaletteKind::Connection,
                target: PaletteTarget::SelectConnection(conn.id.clone()),
            });
        }
        for conn in connections {
            if let Some(Loadable::Ready(dbs)) = self.databases.get(&conn.id) {
                for db in dbs {
                    items.push(PaletteItem {
                        title: db.clone(),
                        subtitle: Some(conn.name.clone()),
                        kind: PaletteKind::Database,
                        target: PaletteTarget::SelectWorktree(WorktreeKey::new(
                            conn.id.clone(),
                            db.clone(),
                        )),
                    });
                }
            }
        }

        // Tables and views of the loaded trees, active worktree first.
        let mut trees: Vec<_> = self
            .objects
            .iter()
            .filter_map(|(key, tree)| match tree {
                Loadable::Ready(groups) => Some((key, groups)),
                _ => None,
            })
            .collect();
        trees.sort_by_key(|(key, _)| {
            (
                Some(*key) != active.as_ref(),
                key.connection_id.clone(),
                key.database.clone(),
            )
        });
        for (key, groups) in trees {
            let Some(engine) = self.connection(&key.connection_id).map(|c| c.engine) else {
                continue;
            };
            let location = self.location(key);
            let with_schema = shows_schema_level(&key.database, groups);
            for group in groups {
                let subtitle = match &group.schema {
                    Some(schema) if with_schema => format!("{location} · {schema}"),
                    _ => location.clone(),
                };
                for kind_group in &group.kinds {
                    let kind = if kind_group.kind == "table" || kind_group.kind == "keyspace" {
                        PaletteKind::Table
                    } else if kind_group.kind.contains("view") {
                        PaletteKind::View
                    } else {
                        continue;
                    };
                    for name in &kind_group.objects {
                        items.push(PaletteItem {
                            title: name.clone(),
                            subtitle: Some(subtitle.clone()),
                            kind,
                            target: PaletteTarget::OpenObject(
                                key.clone(),
                                object_ref(engine, group.schema.as_deref(), name),
                            ),
                        });
                    }
                }
            }
            if let Some(Loadable::Ready(routines)) = self.routines.get(key) {
                for routine in routines {
                    let subtitle = match &routine.schema {
                        Some(schema) if with_schema => format!("{location} · {schema}"),
                        _ => location.clone(),
                    };
                    items.push(PaletteItem {
                        title: routine.display_name(),
                        subtitle: Some(subtitle),
                        kind: PaletteKind::Routine,
                        target: PaletteTarget::OpenRoutine(key.clone(), routine.clone()),
                    });
                }
            }
        }
        if let Some(wk) = active.as_ref() {
            let location = self.location(wk);
            for saved in self.library.read(cx).data().saved(wk) {
                items.push(PaletteItem {
                    title: saved.name.clone(),
                    subtitle: Some(trf!("{location} · Saved query", location = location)),
                    kind: PaletteKind::Tab,
                    target: PaletteTarget::OpenSavedQuery(wk.clone(), saved.id.clone()),
                });
            }
            let wk_id =
                manta_app::workspace_folders::worktree_folder_key(&wk.connection_id, &wk.database);
            if let Some(files) = self.linked_sql_cache.get(&wk_id) {
                for file in files {
                    items.push(PaletteItem {
                        title: file.rel_path.clone(),
                        subtitle: Some(trf!("{location} · Linked SQL", location = location)),
                        kind: PaletteKind::Tab,
                        target: PaletteTarget::OpenLinkedSql(wk.clone(), file.abs_path.clone()),
                    });
                }
            }
        }
        items
    }

    /// Returns `true` when any hoisted view modal is open in the active worktree.
    fn has_active_view_modal_open(&self, cx: &App) -> bool {
        let Some(active_key) = self.state.active_worktree_key() else {
            return false;
        };
        self.tables.iter().any(|((key, _), (view, _))| {
            key == active_key && {
                let tv = view.read(cx);
                tv.has_export_dialog() || tv.has_delete_commit_confirm()
            }
        }) || self
            .documents
            .iter()
            .any(|((key, _), (view, _))| key == active_key && view.read(cx).has_modal_open())
            || self
                .keyvalues
                .iter()
                .any(|((key, _), (view, _))| key == active_key && view.read(cx).has_dialog())
            || self
                .queries
                .iter()
                .any(|((key, _), (view, _))| key == active_key && view.read(cx).has_export_dialog())
            || self
                .results
                .iter()
                .any(|((key, _), (view, _))| key == active_key && view.read(cx).has_export_dialog())
            || self
                .compare_syncs
                .iter()
                .any(|((key, _), (view, _))| key == active_key && view.read(cx).has_confirm_open())
    }

    /// Returns `true` when any shell-level or active-worktree hoisted view modal is currently open.
    pub(crate) fn has_modal_open(&self, cx: &App) -> bool {
        self.form.is_some()
            || self.connection_import_dialog.is_some()
            || self.backup_dialog.is_some()
            || self.rewind_dialog.is_some()
            || self.transfer_dialog.is_some()
            || self.manta_bundle_dialog.is_some()
            || self.profiles_dialog.is_some()
            || self.cloud_discovery_dialog.is_some()
            || self.settings_page.is_some()
            || self.shortcuts_dialog.is_some()
            || self.import_modal.is_some()
            || self.delete_confirm.is_some()
            || self.pro_gate.is_some()
            || self.group_delete_confirm.is_some()
            || self.close_export_confirm.is_some()
            || self.update_restart_confirm.is_some()
            || self.table_confirm.is_some()
            || self.flush.is_open()
            || self.new_collection_dialog.is_some()
            || self.has_active_view_modal_open(cx)
    }

    fn reclaim_modal_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(gate) = &self.pro_gate {
            gate.focus.focus(window, cx);
            return;
        }
        if let Some(confirm) = &self.delete_confirm {
            confirm.cancel_focus.focus(window, cx);
            return;
        }
        if let Some(confirm) = &self.group_delete_confirm {
            confirm.cancel_focus.focus(window, cx);
            return;
        }
        if let Some(confirm) = &self.close_export_confirm {
            confirm.keep_focus.focus(window, cx);
            return;
        }
        if let Some(confirm) = &self.update_restart_confirm {
            confirm.keep_focus.focus(window, cx);
            return;
        }
        if let Some(confirm) = &self.table_confirm {
            confirm.cancel_focus.focus(window, cx);
            return;
        }
        if let Some(confirm) = self.flush.current() {
            confirm.focus_first(window, cx);
            return;
        }
        if let Some(dialog) = &self.new_collection_dialog {
            dialog.focus.focus(window, cx);
            return;
        }
        if let Some((dialog, _)) = &self.rewind_dialog {
            dialog.update(cx, |d, cx| d.focus_initial(window, cx));
            return;
        }
        if let Some((dialog, _)) = &self.transfer_dialog {
            dialog.update(cx, |d, cx| d.focus_initial(window, cx));
            return;
        }
        if let Some((dialog, _)) = &self.manta_bundle_dialog {
            dialog.update(cx, |d, cx| d.focus_initial(window, cx));
            return;
        }
        if let Some((dialog, _)) = &self.profiles_dialog {
            dialog.update(cx, |d, cx| d.focus_initial(window, cx));
            return;
        }
        if let Some((dialog, _)) = &self.cloud_discovery_dialog {
            dialog.update(cx, |d, cx| d.focus_initial(window, cx));
            return;
        }
        if let Some((dialog, _)) = &self.backup_dialog {
            dialog.update(cx, |d, cx| d.focus_initial(window, cx));
            return;
        }
        if let Some((dialog, _)) = &self.connection_import_dialog {
            dialog.update(cx, |d, cx| d.focus_initial(window, cx));
            return;
        }
        if let Some((page, _)) = &self.settings_page {
            page.update(cx, |p, cx| p.focus_initial(window, cx));
            return;
        }
        if let Some((dialog, _)) = &self.shortcuts_dialog {
            dialog.update(cx, |d, cx| d.focus_initial(window, cx));
            return;
        }
        if let Some(modal) = &self.import_modal {
            match modal {
                ImportModal::Data { view, .. } => view.update(cx, |d, cx| d.focus_initial(window, cx)),
                ImportModal::Sql { view, .. } => view.update(cx, |d, cx| d.focus_initial(window, cx)),
            }
            return;
        }
        if let Some((form, _)) = &self.form {
            form.update(cx, |f, cx| f.focus_initial(window, cx));
            return;
        }
        if self.reclaim_hoisted_modal_focus(window, cx) {
            return;
        }
        self.focus.focus(window, cx);
    }

    fn reclaim_hoisted_modal_focus(&self, window: &mut Window, cx: &mut App) -> bool {
        let Some(active_key) = self.state.active_worktree_key() else {
            return false;
        };
        let active_tab = self.state.worktree(active_key).and_then(|wt| wt.active_tab());
        for want_active in [true, false] {
            let matches_tab = |tab_id: TabId| (Some(tab_id) == active_tab) == want_active;
            for ((key, tab_id), (view, _)) in &self.compare_syncs {
                if key == active_key && matches_tab(*tab_id) && view.read(cx).has_confirm_open() {
                    view.update(cx, |v, cx| v.focus_confirm_overlay(window, cx));
                    return true;
                }
            }
            for ((key, tab_id), (view, _)) in &self.keyvalues {
                if key == active_key && matches_tab(*tab_id) && view.read(cx).has_dialog() {
                    view.update(cx, |v, cx| v.focus_dialog(window, cx));
                    return true;
                }
            }
            for ((key, tab_id), (view, _)) in &self.results {
                if key == active_key
                    && matches_tab(*tab_id)
                    && let Some(dialog) = view.read(cx).export_dialog()
                {
                    dialog.read(cx).first_focus().focus(window, cx);
                    return true;
                }
            }
            for ((key, tab_id), (view, _)) in &self.queries {
                if key == active_key
                    && matches_tab(*tab_id)
                    && let Some(dialog) = view.read(cx).export_dialog()
                {
                    dialog.read(cx).first_focus().focus(window, cx);
                    return true;
                }
            }
            for ((key, tab_id), (view, _)) in &self.tables {
                if key == active_key && matches_tab(*tab_id) {
                    let tv = view.read(cx);
                    if tv.has_delete_commit_confirm() {
                        view.update(cx, |tv, cx| tv.focus_delete_commit_confirm(window, cx));
                        return true;
                    }
                    if let Some(dialog) = tv.export_dialog() {
                        dialog.read(cx).first_focus().focus(window, cx);
                        return true;
                    }
                }
            }
            for ((key, tab_id), (view, _)) in &self.documents {
                if key == active_key && matches_tab(*tab_id) {
                    let dv = view.read(cx);
                    if dv.has_insert_modal() {
                        view.update(cx, |dv, cx| dv.focus_insert_modal(window, cx));
                        return true;
                    }
                    if let Some(dialog) = dv.export_dialog() {
                        dialog.read(cx).first_focus().focus(window, cx);
                        return true;
                    }
                }
            }
        }
        false
    }

    fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename_layout.is_some() {
            self.cancel_rename_layout(cx);
            self.focus.focus(window, cx);
        } else if self.group_edit.is_some() {
            self.cancel_group_edit(window, cx);
        } else if let Some((dialog, _)) = &self.rewind_dialog {
            if !dialog.read(cx).is_restoring() {
                self.close_data_rewind_dialog(window, cx);
            }
        } else if let Some((dialog, _)) = &self.transfer_dialog {
            if !dialog.read(cx).is_running() {
                self.close_transfer_dialog(window, cx);
            }
        } else if let Some((dialog, _)) = &self.manta_bundle_dialog {
            if !dialog.read(cx).is_busy() {
                self.close_manta_bundle_dialog(window, cx);
            }
        } else if self.profiles_dialog.is_some() {
            self.close_profiles_dialog(window, cx);
        } else if let Some((dialog, _)) = &self.cloud_discovery_dialog {
            if !dialog.read(cx).is_busy() {
                self.close_cloud_discovery_dialog(window, cx);
            }
        } else if let Some((dialog, _)) = &self.backup_dialog {
            if !dialog.read(cx).is_running() {
                self.close_backup_restore_dialog(window, cx);
            }
        } else if let Some((dialog, _)) = &self.connection_import_dialog {
            if !dialog.read(cx).is_saving() {
                self.close_import_connections_dialog(window, cx);
            }
        } else if let Some(page) = self.settings_page.as_ref().map(|(p, _)| p.clone()) {
            let consumed = page.update(cx, |p, cx| p.handle_escape(window, cx));
            if !consumed {
                self.close_settings_page(window, cx);
            }
        } else if self.usage_popover_open {
            self.set_usage_popover_open(false, cx);
        } else if self.shortcuts_dialog.is_some() {
            self.close_shortcuts_dialog(window, cx);
        } else if let Some(confirm) = &self.table_confirm {
            if !confirm.running {
                self.cancel_table_op(window, cx);
            }
        } else if self.flush.is_open() {
            self.close_flush(window, cx);
        } else if let Some(dialog) = &self.new_collection_dialog {
            if !dialog.running {
                self.cancel_new_collection(window, cx);
            }
        } else if self.update_restart_confirm.is_some() {
            self.cancel_update_restart(window, cx);
        } else if self.palette.open {
            self.close_palette(window, cx);
        } else if self.plus_menu.open {
            self.set_plus_menu_open(false, window, cx);
        } else if self.help_menu_open {
            self.set_help_menu_open(false, cx);
        } else if self.peek.is_some() {
            self.close_peek(window, cx);
        } else {
            cx.propagate();
        }
    }

    /// Toggles `RightDock` on the `Approvals` tab (`Ctrl+Shift+A` or the tab row's Approvals toggle).
    pub(crate) fn toggle_approvals(&mut self, cx: &mut Context<Self>) {
        self.right_dock.toggle_tab(RightDockTab::Approvals);
        self.sync_right_dock_pref(cx);
        cx.notify();
    }

    pub(crate) fn open_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal_open(cx) {
            return;
        }
        self.dismiss_explorer_popovers();
        let services = self.form_services();
        let form = cx.new(|cx| ConnectionFormView::new(services, window, cx));
        self.show_form(form, window, cx);
    }

    /// Opens the edit form of connection `id`. Its config and which secrets are stored are
    /// read off the UI thread (the keyring blocks); only those flags leave that thread,
    /// never the secret values.
    pub(crate) fn open_edit_form(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal_open(cx) {
            return;
        }
        self.dismiss_explorer_popovers();
        let store = self.services.store.clone();
        let job = self.services.runtime.spawn_blocking(move || {
            let cfg = store.get(&id)?;
            let stored = cfg.as_ref().map(|_| {
                store
                    .resolve_secrets(&id)
                    .map(|s| StoredSecrets::from_resolved(&s))
            });
            Ok::<_, manta_core::MantaError>(cfg.zip(stored))
        });
        cx.spawn_in(window, async move |this, cx| {
            let found = match job.await {
                Ok(Ok(found)) => found,
                Ok(Err(err)) => {
                    log::warn!("cannot open the connection for editing: {err}");
                    None
                }
                Err(err) => {
                    log::warn!("cannot open the connection for editing: {err}");
                    None
                }
            };
            let Some((cfg, stored)) = found else {
                return;
            };
            this.update_in(cx, |shell, window, cx| {
                if shell.has_modal_open(cx) {
                    return;
                }
                let services = shell.form_services();
                // Without the flags, empty secret fields still keep the stored values.
                let flags = stored.as_ref().copied().unwrap_or_default();
                let form = cx.new(|cx| {
                    let mut form = ConnectionFormView::edit(services, cfg, flags, window, cx);
                    if stored.is_err() {
                        // The error text is not shown: it could quote a stored value.
                        form.set_status(tr("Could not read the stored secrets.").into(), cx);
                    }
                    form
                });
                shell.show_form(form, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// What the connection dialog saves and tests through.
    fn form_services(&self) -> FormServices {
        FormServices {
            store: self.services.store.clone(),
            manager: self.services.manager.clone(),
            ssh: self.services.ssh.clone(),
            runtime: self.services.runtime.clone(),
            groups: self.connection_groups.clone(),
        }
    }

    /// Shows `form` as a modal dialog over the window and handles what it emits.
    fn show_form(
        &mut self,
        form: Entity<ConnectionFormView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subscription =
            cx.subscribe_in(&form, window, |shell, _, event: &FormEvent, window, cx| {
                match event {
                    FormEvent::Saved(id) => {
                        shell.close_form(window, cx);
                        shell.reload_connections(cx);
                        shell.select_connection(id.clone(), cx);
                    }
                    FormEvent::Updated {
                        old,
                        new,
                        secrets_edited,
                    } => {
                        shell.close_form(window, cx);
                        let change = classify_change(old, new, *secrets_edited);
                        shell.apply_connection_change(old, new, change, cx);
                        shell.reload_connections(cx);
                    }
                    FormEvent::DeleteRequested(id) => shell.request_delete(id.clone(), window, cx),
                    FormEvent::Cancelled => shell.close_form(window, cx),
                }
                cx.notify();
            });
        self.form_restore_focus = window.focused(cx);
        let first = form.read(cx).first_focus(cx);
        first.focus(window, cx);
        self.form = Some((form, subscription));
        cx.notify();
    }

    /// Drops the connection dialog and gives keyboard focus back to where it was (the shell
    /// when that is gone).
    fn close_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form = None;
        self.form_restore_focus
            .take()
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
        cx.notify();
    }

    /// Current sidebar connection filter snapshot.
    pub(crate) fn connection_filter(&self, cx: &App) -> ConnectionFilter {
        ConnectionFilter {
            query: self.conn_filter.read(cx).value().to_string(),
            favorites_only: self.ui_prefs.connection_view.favorites_only,
        }
    }

    /// Section view over the loaded groups using the persisted View options.
    pub(crate) fn section_view(&self, show_empty_groups: bool) -> SectionView<'_> {
        let v = &self.ui_prefs.connection_view;
        SectionView {
            groups: &self.connection_groups,
            group_by: v.group_by,
            sort_by: v.sort_by,
            group_order: v.group_order,
            show_empty_groups,
        }
    }

    /// Mutates the persisted sidebar View options and saves them.
    pub(crate) fn set_connection_view(
        &mut self,
        change: impl FnOnce(&mut ConnectionViewPrefs),
        cx: &mut Context<Self>,
    ) {
        change(&mut self.ui_prefs.connection_view);
        let next = self.ui_prefs.connection_view;
        save_ui_prefs(cx, |prefs| prefs.connection_view = next);
        cx.notify();
    }

    /// Applies an org edit (groups/order/membership) optimistically, then persists it.
    pub(crate) fn apply_org_edit<F>(&mut self, edit: F, cx: &mut Context<Self>)
    where
        F: Fn(&mut Vec<ConnectionConfig>, &mut Vec<String>) + Clone + Send + 'static,
    {
        self.delete_error = None;
        if let Loadable::Ready(list) = &mut self.connections {
            edit(list, &mut self.connection_groups);
        } else {
            let mut scratch = Vec::new();
            edit(&mut scratch, &mut self.connection_groups);
        }
        cx.notify();
        self.org_edits_in_flight += 1;
        let store = self.services.store.clone();
        let job = self
            .services
            .runtime
            .spawn_blocking(move || store.rewrite(edit));
        cx.spawn(async move |this, cx| {
            let outcome = job.await;
            this.update(cx, |shell, cx| {
                // Jobs finish in any order, so no single result is applied: once the last
                // one is done, both files are re-read.
                match outcome {
                    Ok(Ok(_)) => {}
                    Ok(Err(err)) => shell.delete_error = Some(trf!("Couldn't save: {err}", err = err)),
                    Err(err) => shell.delete_error = Some(trf!("Couldn't save: {err}", err = err)),
                }
                shell.org_edits_in_flight -= 1;
                if shell.org_edits_in_flight == 0 {
                    shell.reload_connections(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Connection rows can be dragged onto group headers: grouped by Group, no filter.
    pub(crate) fn can_drop_into_groups(&self, cx: &App) -> bool {
        self.ui_prefs.connection_view.group_by == GroupBy::Group
            && !self.connection_filter(cx).is_active()
    }

    /// Connection rows can also be reordered among each other: manual sort on top of
    /// `can_drop_into_groups`.
    pub(crate) fn can_drag_connections(&self, cx: &App) -> bool {
        self.can_drop_into_groups(cx) && self.ui_prefs.connection_view.sort_by == SortBy::Manual
    }

    /// Group headers can be dragged: manual group order on top of `can_drop_into_groups`.
    pub(crate) fn can_drag_groups(&self, cx: &App) -> bool {
        self.can_drop_into_groups(cx)
            && self.ui_prefs.connection_view.group_order == GroupOrder::Manual
    }

    /// A sidebar drag starts: `id` is the dragged connection (`None` for a group).
    pub(crate) fn start_conn_drag(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.conn_dragging = id;
        self.conn_drop = None;
        cx.notify();
    }

    /// Records where the sidebar drag would land.
    pub(crate) fn set_conn_drop(&mut self, target: Option<ConnDropTarget>, cx: &mut Context<Self>) {
        if self.conn_drop != target {
            self.conn_drop = target;
            cx.notify();
        }
    }

    /// Forgets the sidebar drop target when `left` says the pointer left it.
    pub(crate) fn leave_conn_drop(
        &mut self,
        left: impl Fn(&ConnDropTarget) -> bool,
        cx: &mut Context<Self>,
    ) {
        if self.conn_drop.as_ref().is_some_and(left) {
            self.conn_drop = None;
            cx.notify();
        }
    }

    /// Whether dropping group `name` on `target` changes the group order.
    pub(crate) fn group_drop_moves(&self, name: &str, target: &ConnDropTarget) -> bool {
        let before = match target {
            ConnDropTarget::GroupHeader(b) => Some(b.as_str()),
            ConnDropTarget::GroupEnd => None,
            ConnDropTarget::Row(_) => return false,
        };
        let mut groups = self.connection_groups.clone();
        move_group(&mut groups, name, before);
        groups != self.connection_groups
    }

    /// Drops `dragged` on the recorded row or group-header target.
    pub(crate) fn drop_connection(&mut self, dragged: &DraggedConnection, cx: &mut Context<Self>) {
        self.conn_dragging = None;
        cx.notify();
        let Some(ConnDropTarget::Row(pos)) = self.conn_drop.take() else {
            return;
        };
        let Loadable::Ready(list) = &self.connections else {
            return;
        };
        let id = dragged.id.clone();
        if !apply_connection_drop(&mut list.clone(), &id, &pos) {
            return;
        }
        self.apply_org_edit(
            move |conns, _| {
                apply_connection_drop(conns, &id, &pos);
            },
            cx,
        );
    }

    /// Drops the dragged group before the recorded group header, or at the end.
    pub(crate) fn drop_group(&mut self, dragged: &DraggedGroup, cx: &mut Context<Self>) {
        self.conn_dragging = None;
        cx.notify();
        let Some(target) = self.conn_drop.take() else {
            return;
        };
        if !self.group_drop_moves(&dragged.name, &target) {
            return;
        }
        let name = dragged.name.clone();
        let before = match target {
            ConnDropTarget::GroupHeader(b) => Some(b),
            _ => None,
        };
        self.apply_org_edit(
            move |_, groups| move_group(groups, &name, before.as_deref()),
            cx,
        );
    }

    /// Adds group `name` to the sidebar. The error is shown inline by the caller.
    pub(crate) fn create_connection_group(
        &mut self,
        name: String,
        cx: &mut Context<Self>,
    ) -> Result<(), GroupError> {
        let name = create_group(&mut self.connection_groups.clone(), &name)?;
        self.apply_org_edit(
            move |_, groups| {
                let _ = create_group(groups, &name);
            },
            cx,
        );
        Ok(())
    }

    /// Renames group `old` to `new` (merging into an existing group of that name) and moves
    /// its collapsed state along.
    pub(crate) fn rename_connection_group(
        &mut self,
        old: String,
        new: String,
        cx: &mut Context<Self>,
    ) -> Result<(), GroupError> {
        let target = rename_group(&mut [], &mut self.connection_groups.clone(), &old, &new)?;
        let (old_key, new_key) = (group_section_key(&old), group_section_key(&target));
        let collapsed = &mut self.ui_prefs.collapsed_connection_groups;
        if old_key != new_key
            && let Some(pos) = collapsed.iter().position(|k| k == &old_key)
        {
            collapsed.remove(pos);
            if !collapsed.contains(&new_key) {
                collapsed.push(new_key);
            }
            let next = collapsed.clone();
            save_ui_prefs(cx, |prefs| prefs.collapsed_connection_groups = next);
        }
        self.apply_org_edit(
            move |conns, groups| {
                let _ = rename_group(conns, groups, &old, &new);
            },
            cx,
        );
        Ok(())
    }

    /// Deletes group `name`; asks first when connections would move to Ungrouped.
    pub(crate) fn delete_connection_group(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal_open(cx) {
            return;
        }
        let lower = name.trim().to_lowercase();
        let count = match &self.connections {
            Loadable::Ready(list) => list
                .iter()
                .filter(|c| {
                    c.group
                        .as_deref()
                        .is_some_and(|g| g.trim().to_lowercase() == lower)
                })
                .count(),
            _ => 0,
        };
        if count == 0 {
            self.apply_org_edit(move |conns, groups| delete_group(conns, groups, &name), cx);
            return;
        }
        self.dismiss_explorer_popovers();
        let cancel_focus = cx.focus_handle();
        let restore_focus = window.focused(cx);
        cancel_focus.focus(window, cx);
        self.group_delete_confirm = Some(GroupDeleteConfirm {
            name,
            count,
            focus: cx.focus_handle(),
            cancel_focus,
            restore_focus,
        });
        cx.notify();
    }

    pub(crate) fn cancel_group_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(confirm) = self.group_delete_confirm.take() else {
            return;
        };
        confirm
            .restore_focus
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
        cx.notify();
    }

    pub(crate) fn confirm_group_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(confirm) = self.group_delete_confirm.take() else {
            return;
        };
        self.focus.focus(window, cx);
        let name = confirm.name;
        self.apply_org_edit(move |conns, groups| delete_group(conns, groups, &name), cx);
    }

    /// Opens the inline group-name input: a new group (`target` None) or a rename.
    pub(crate) fn start_group_edit(
        &mut self,
        target: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal_open(cx) {
            return;
        }
        self.dismiss_explorer_popovers();
        let initial = target.clone().unwrap_or_default();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Group name"))
                .default_value(initial)
        });
        let _sub = cx.subscribe_in(
            &input,
            window,
            |shell, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => shell.commit_group_edit(window, cx),
                InputEvent::Focus => {
                    if let Some(edit) = shell.group_edit.as_mut() {
                        edit.focused_once = true;
                    }
                }
                InputEvent::Blur => {
                    if shell.group_edit.as_ref().is_some_and(|e| e.focused_once) {
                        shell.cancel_group_edit(window, cx);
                    }
                }
                InputEvent::Change => {
                    if let Some(edit) = shell.group_edit.as_mut() {
                        edit.error = None;
                        cx.notify();
                    }
                }
            },
        );
        // Deferred: the popup menu that opened this restores its own focus as it closes.
        let handle = input.focus_handle(cx);
        window.defer(cx, move |window, cx| handle.focus(window, cx));
        self.group_edit = Some(GroupEdit {
            target,
            input,
            error: None,
            focused_once: false,
            _sub,
        });
        cx.notify();
    }

    fn commit_group_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.group_edit else {
            return;
        };
        let (target, name) = (edit.target.clone(), edit.input.read(cx).value().to_string());
        let result = match target {
            None => self.create_connection_group(name, cx),
            Some(old) => self.rename_connection_group(old, name, cx),
        };
        match result {
            Ok(()) => {
                self.group_edit = None;
                self.focus.focus(window, cx);
            }
            Err(err) => {
                if let Some(edit) = self.group_edit.as_mut() {
                    edit.error = Some(
                        match err {
                            GroupError::Empty => tr("Name can't be empty"),
                            GroupError::Duplicate => tr("A group with that name exists"),
                            GroupError::NotFound => tr("That group no longer exists"),
                        }
                        .into(),
                    );
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn cancel_group_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.group_edit.take().is_some() {
            self.focus.focus(window, cx);
            cx.notify();
        }
    }

    /// Starts renaming tab `id` in place, seeded with its current name.
    pub(crate) fn start_rename_layout(
        &mut self,
        key: WorktreeKey,
        id: LayoutId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Starts from the title the tab shows (its own name, else the automatic one), selected.
        let name = self
            .state
            .worktree(&key)
            .and_then(|wt| {
                let own = wt.layouts().get(id)?.name.clone();
                Some(own.unwrap_or_else(|| workspace_pane::layout_auto_title(self, &key, wt, id)))
            })
            .unwrap_or_default();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Tab name"))
                .default_value(name)
        });
        let sub = cx.subscribe_in(
            &input,
            window,
            |shell, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    shell.commit_rename_layout(cx);
                    shell.focus.focus(window, cx);
                }
                InputEvent::Focus => {
                    if let Some(r) = shell.rename_layout.as_mut() {
                        r.focused_once = true;
                    }
                }
                InputEvent::Blur => {
                    if shell.rename_layout.as_ref().is_some_and(|r| r.focused_once) {
                        shell.commit_rename_layout(cx);
                    }
                }
                InputEvent::Change => {}
            },
        );
        // Deferred: a context menu that started this restores its own focus as it closes.
        let handle = input.focus_handle(cx);
        let select = input.downgrade();
        window.defer(cx, move |window, cx| {
            handle.focus(window, cx);
            select
                .update(cx, |input, cx| input.select_all(window, cx))
                .ok();
        });
        self.rename_layout = Some(RenameLayout {
            key,
            id,
            input,
            focused_once: false,
            _sub: sub,
        });
        cx.notify();
    }

    /// Applies the typed name; an empty one restores the automatic title.
    pub(crate) fn commit_rename_layout(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.rename_layout.take() else {
            return;
        };
        let name = r.input.read(cx).value().trim().to_string();
        // Left at the automatic title: keep it automatic, so it still follows the lead pane.
        let auto = self
            .state
            .worktree(&r.key)
            .map(|wt| workspace_pane::layout_auto_title(self, &r.key, wt, r.id))
            .unwrap_or_default();
        self.state
            .worktree_mut(&r.key)
            .rename_layout(r.id, (!name.is_empty() && name != auto).then_some(name));
        cx.notify();
    }

    pub(crate) fn cancel_rename_layout(&mut self, cx: &mut Context<Self>) {
        if self.rename_layout.take().is_some() {
            cx.notify();
        }
    }

    /// A wheel over the tab row: one tab per notch (see [`manta_app::tab_wheel::TabWheel`]).
    pub(crate) fn wheel_tabs(
        &mut self,
        e: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A horizontal swipe or shift-wheel scrolls the list natively; only vertical steps tabs.
        let by = match e.delta {
            ScrollDelta::Lines(d) if d.y.abs() > d.x.abs() => self.tab_wheel.lines(d.y),
            ScrollDelta::Pixels(d) if d.y.abs() > d.x.abs() => self
                .tab_wheel
                .pixels(f32::from(d.y), manta_app::state::now_ms()),
            _ => 0,
        };
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        if by == 0 || !self.state.worktree_mut(&key).step_layout(by) {
            return;
        }
        if let Some(pane) = self.state.worktree_mut(&key).active_tab() {
            self.activate_tab(&key, pane, window, cx);
        }
    }

    /// Opens the new-connection form with its Group set to `group`.
    pub(crate) fn open_form_in_group(
        &mut self,
        group: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_form(window, cx);
        if let Some((form, _)) = &self.form {
            form.update(cx, |form, cx| form.set_group(Some(group), window, cx));
        }
    }

    pub(crate) fn clear_connection_filters(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.conn_filter
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.conn_filter_open = false;
        self.set_connection_view(|v| v.favorites_only = false, cx);
    }

    pub(crate) fn toggle_connection_filter(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let non_empty = !self.conn_filter.read(cx).value().is_empty();
        if self.conn_filter_open || non_empty {
            self.close_connection_filter(window, cx);
        } else {
            self.conn_filter_open = true;
            let input = self.conn_filter.clone();
            window.defer(cx, move |window, cx| {
                input.update(cx, |state, cx| state.focus(window, cx));
            });
            cx.notify();
        }
    }

    pub(crate) fn close_connection_filter(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.conn_filter.read(cx).value().is_empty() {
            self.conn_filter
                .update(cx, |state, cx| state.set_value("", window, cx));
        }
        self.conn_filter_open = false;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(crate) fn is_connection_group_collapsed(&self, key: &str) -> bool {
        self.ui_prefs
            .collapsed_connection_groups
            .iter()
            .any(|k| k == key)
    }

    pub(crate) fn toggle_connection_group(&mut self, key: String, cx: &mut Context<Self>) {
        if let Some(pos) = self
            .ui_prefs
            .collapsed_connection_groups
            .iter()
            .position(|k| k == &key)
        {
            self.ui_prefs.collapsed_connection_groups.remove(pos);
        } else {
            self.ui_prefs.collapsed_connection_groups.push(key);
        }
        let next = self.ui_prefs.collapsed_connection_groups.clone();
        save_ui_prefs(cx, |prefs| prefs.collapsed_connection_groups = next);
        cx.notify();
    }

    pub(crate) fn tree_node_open(&self, id: &str) -> bool {
        manta_app::db_tree::is_open(id, &self.tree_toggled)
    }

    pub(crate) fn toggle_tree_row(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.tree_toggled.remove(&id) {
            self.tree_toggled.insert(id);
        }
        cx.notify();
    }

    /// Makes `is_open(id) == open` by inserting/removing the override. Does not notify.
    pub(crate) fn set_tree_row_open(&mut self, id: &str, open: bool) {
        if manta_app::db_tree::default_open(id) == open {
            self.tree_toggled.remove(id);
        } else {
            self.tree_toggled.insert(id.to_string());
        }
    }

    /// A chevron press on tree row `id`, also `←` / `→`: opening a connection or database loads it.
    pub(crate) fn press_tree_chevron(&mut self, id: &str, cx: &mut Context<Self>) {
        use manta_app::db_tree::RowKind;
        let Some(r) = self.tree_rows.iter().find(|r| r.id == id) else {
            return;
        };
        match (r.kind.clone(), r.open) {
            (RowKind::Section { key, .. }, _) => self.toggle_connection_group(key, cx),
            (RowKind::Connection { section, conn_id }, Some(false)) => {
                self.expand_connection(&section, conn_id, cx)
            }
            (RowKind::Database { section, key }, Some(false)) => {
                self.expand_database(&section, key, cx)
            }
            _ => self.toggle_tree_row(id.to_string(), cx),
        }
    }

    pub(crate) fn expand_connection(&mut self, section: &str, conn_id: String, cx: &mut Context<Self>) {
        self.set_tree_row_open(&format!("{section}|{conn_id}"), true);
        if matches!(self.databases.get(&conn_id), None | Some(Loadable::Failed(_))) {
            self.load_databases(conn_id, cx);
        }
        cx.notify();
    }

    /// Shows `conn_id` in the sidebar tree: uncollapses the sidebar and the connection's first
    /// section, opens its row (loading its databases if never loaded) and scrolls it into view.
    pub(super) fn reveal_connection_in_tree(&mut self, conn_id: &str, cx: &mut Context<Self>) {
        if self.ui_prefs.explorer_collapsed {
            self.toggle_explorer(cx);
        }
        let Loadable::Ready(list) = &self.connections else {
            return;
        };
        let filter = ConnectionFilter {
            query: String::new(),
            favorites_only: self.ui_prefs.connection_view.favorites_only,
        };
        let Some((section, show_header)) =
            manta_app::connection_org::build_sections(list, &self.section_view(true), &filter)
                .into_iter()
                .find(|s| s.items.iter().any(|c| c.id == conn_id))
                .map(|s| (s.key, s.show_header))
        else {
            return;
        };
        if show_header && self.is_connection_group_collapsed(&section) {
            self.toggle_connection_group(section.clone(), cx);
        }
        let id = format!("{section}|{conn_id}");
        self.set_tree_row_open(&id, true);
        // A failed load stays as is: its prompt (Trust / Retry) is what the user came to see.
        if !self.databases.contains_key(conn_id) {
            self.load_databases(conn_id.to_string(), cx);
        }
        cx.notify();
        self.sync_tree_rows(cx);
        if let Some(ix) = self.tree_rows.iter().position(|r| r.id == id) {
            self.tree_list.scroll_to_reveal_item(ix);
        }
    }

    pub(crate) fn expand_database(&mut self, section: &str, key: WorktreeKey, cx: &mut Context<Self>) {
        self.set_tree_row_open(&format!("{section}|{}|{}", key.connection_id, key.database), true);
        if !matches!(
            self.objects.get(&key),
            Some(Loadable::Loading | Loadable::Ready(_))
        ) {
            self.load_objects(key.clone(), cx);
        }
        self.refresh_linked_sql_folder(&key, cx);
        cx.notify();
    }

    pub(crate) fn click_connection(&mut self, section: &str, conn_id: String, cx: &mut Context<Self>) {
        self.pending_tree_section = Some((section.to_string(), conn_id.clone()));
        self.select_connection(conn_id.clone(), cx);
        self.set_tree_row_open(&format!("{section}|{conn_id}"), true);
        // Already on one of its databases: no worktree switch will consume the pending section.
        if let Some(db) = self
            .state
            .active_worktree_key()
            .filter(|k| k.connection_id == conn_id)
            .map(|k| k.database.clone())
        {
            self.set_tree_row_open(&format!("{section}|{conn_id}|{db}"), true);
            self.pending_tree_section = None;
        }
        cx.notify();
    }

    /// A row click: collapses an open row of the selected connection, else `click_connection`.
    pub(crate) fn press_connection(&mut self, section: &str, conn_id: String, cx: &mut Context<Self>) {
        let row = format!("{section}|{conn_id}");
        if self.tree_node_open(&row) && self.state.selected_connection() == Some(conn_id.as_str()) {
            self.set_tree_row_open(&row, false);
            cx.notify();
        } else {
            self.click_connection(section, conn_id, cx);
        }
    }

    /// A row click: collapses an open row of the active database, else `click_database`.
    pub(crate) fn press_database(&mut self, section: &str, key: WorktreeKey, cx: &mut Context<Self>) {
        let row = format!("{section}|{}|{}", key.connection_id, key.database);
        if self.tree_node_open(&row) && self.state.active_worktree_key() == Some(&key) {
            self.set_tree_row_open(&row, false);
            cx.notify();
        } else {
            self.click_database(section, key, cx);
        }
    }

    pub(crate) fn click_database(&mut self, section: &str, key: WorktreeKey, cx: &mut Context<Self>) {
        self.select_worktree(key.clone(), cx);
        self.set_tree_row_open(&format!("{section}|{}|{}", key.connection_id, key.database), true);
        cx.notify();
    }

    pub(crate) fn collapse_all_tree(&mut self, cx: &mut Context<Self>) {
        self.tree_toggled.clear();
        cx.notify();
    }

    pub(crate) fn refresh_database(&mut self, key: WorktreeKey, cx: &mut Context<Self>) {
        self.load_key_counts(&key.connection_id, cx);
        self.load_objects(key.clone(), cx);
        self.refresh_linked_sql_folder(&key, cx);
    }

    /// Selects `key` unless already active; false when the select was refused (modal, dirty file).
    pub(crate) fn ensure_worktree_active(&mut self, key: &WorktreeKey, cx: &mut Context<Self>) -> bool {
        if self.state.active_worktree_key() != Some(key) {
            self.select_worktree(key.clone(), cx);
        }
        self.state.active_worktree_key() == Some(key)
    }

    /// Toggles the `favorite` flag on connection `id` without touching the OS keyring.
    pub(crate) fn toggle_favorite(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.favorite_in_flight.insert(id.clone()) {
            return;
        }
        let store = self.services.store.clone();
        let target_id = id.clone();
        let job = self.services.runtime.spawn_blocking(move || {
            store.update_metadata(&target_id, |cfg| {
                cfg.favorite = !cfg.favorite;
            })
        });
        cx.spawn(async move |this, cx| {
            let outcome = job.await;
            this.update(cx, |shell, cx| {
                shell.favorite_in_flight.remove(&id);
                if let Ok(Ok(Some(updated))) = outcome
                    && let Loadable::Ready(list) = &mut shell.connections
                    && let Some(slot) = list.iter_mut().find(|c| c.id == updated.id)
                {
                    // Other settings that differ are for `reload_connections`, which applies them.
                    slot.favorite = updated.favorite;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Copies the connection's URL (no credentials) or file path to the clipboard.
    pub(crate) fn copy_connection_url(&self, id: &str, cx: &mut Context<Self>) {
        if let Some(text) = self.connection(id).and_then(manta_app::connection_url::copy_text) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Saves a copy of connection `id` (own secrets copy, no favorite) and opens it for editing.
    pub(crate) fn duplicate_connection(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_error = None;
        let Loadable::Ready(list) = &self.connections else {
            return;
        };
        let Some(source) = list.iter().find(|c| c.id == id) else {
            return;
        };
        let mut copy = source.clone();
        copy.id = uuid::Uuid::new_v4().to_string();
        copy.name = manta_app::connection_org::duplicate_name(&source.name, list);
        copy.favorite = false;
        copy.secret_ref = None;
        let new_id = copy.id.clone();
        let store = self.services.store.clone();
        let job = self
            .services
            .runtime
            .spawn_blocking(move || store.duplicate(&id, copy));
        cx.spawn_in(window, async move |this, cx| {
            let outcome = job.await;
            this.update_in(cx, |shell, window, cx| match outcome {
                Ok(Ok(_)) => {
                    shell.reload_connections(cx);
                    shell.open_edit_form(new_id, window, cx);
                }
                Ok(Err(err)) => {
                    shell.delete_error = Some(trf!("Couldn't duplicate: {err}", err = err));
                    cx.notify();
                }
                Err(err) => {
                    shell.delete_error = Some(trf!("Couldn't duplicate: {err}", err = err));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Opens the unified Import & Detect Connections modal on `tab`.
    pub(crate) fn open_import_connections_dialog(
        &mut self,
        tab: ImportTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal_open(cx) {
            return;
        }
        if self.palette.open {
            self.close_palette(window, cx);
        }
        if self.plus_menu.open {
            self.set_plus_menu_open(false, window, cx);
        }
        self.dismiss_explorer_popovers();
        let existing = match &self.connections {
            Loadable::Ready(list) => list.clone(),
            _ => Vec::new(),
        };
        let store = self.services.store.clone();
        let runtime = self.services.runtime.clone();
        let dialog = cx.new(|cx| {
            ImportConnectionsDialog::new(tab, existing, store, runtime, window, cx)
        });
        let sub = cx.subscribe_in(
            &dialog,
            window,
            |shell, _, event: &ConnectionImportEvent, window, cx| match event {
                ConnectionImportEvent::Imported(saved) => {
                    shell.close_import_connections_dialog(window, cx);
                    let first_id = saved.first().map(|c| c.id.clone());
                    for cfg in saved {
                        if let Some(old) = shell.connection(&cfg.id).cloned() {
                            let change = classify_change(&old, cfg, true);
                            shell.apply_connection_change(&old, cfg, change, cx);
                        } else if let Loadable::Ready(list) = &mut shell.connections {
                            list.push(cfg.clone());
                        }
                    }
                    if let Some(id) = first_id {
                        shell.select_connection(id, cx);
                    }
                    shell.reload_connections(cx);
                }
                ConnectionImportEvent::Cancelled => {
                    shell.close_import_connections_dialog(window, cx);
                }
            },
        );
        self.connection_import_restore_focus = window.focused(cx);
        dialog.update(cx, |d, cx| d.focus_initial(window, cx));
        self.connection_import_dialog = Some((dialog, sub));
        cx.notify();
    }

    fn close_import_connections_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connection_import_dialog.take().is_some() {
            let restore = self
                .connection_import_restore_focus
                .take()
                .unwrap_or_else(|| self.focus.clone());
            restore.focus(window, cx);
            cx.notify();
        }
    }

    /// Opens the unified Backup & Restore modal for `worktree` on `tab`.
    pub(crate) fn open_backup_restore_dialog(
        &mut self,
        worktree: WorktreeKey,
        tab: BackupRestoreTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal_open(cx) {
            return;
        }
        let Some(conn) = self.connection(&worktree.connection_id).cloned() else {
            return;
        };
        if !conn.engine.spec().features.supports_backup_restore {
            return;
        }
        if self.palette.open {
            self.close_palette(window, cx);
        }
        if self.plus_menu.open {
            self.set_plus_menu_open(false, window, cx);
        }
        self.dismiss_explorer_popovers();

        let history = self.run_history.clone();
        let writer = Writer::new(&self.services, history, worktree.database.clone());
        let conn = writer.with_current_tag(conn);
        let tables = self.available_tables(&worktree);
        let services = BackupDialogServices {
            store: self.services.store.clone(),
            manager: self.services.manager.clone(),
            ssh: self.services.ssh.clone(),
            data_dir: self.services.data_dir.clone(),
            runtime: self.services.runtime.clone(),
        };
        let dialog = cx.new(|cx| {
            BackupRestoreDialog::new(tab, worktree, conn, tables, services, window, cx)
        });
        let sub = cx.subscribe_in(
            &dialog,
            window,
            |shell, _, event: &BackupRestoreEvent, window, cx| match event {
                BackupRestoreEvent::BackupFinished => {
                    cx.notify();
                }
                BackupRestoreEvent::RestoreFinished { worktree, connection }
                    if connection.engine.spec().data_model == DataModel::KeyValue =>
                {
                    shell.show_all_changed(worktree, connection, cx);
                }
                BackupRestoreEvent::RestoreFinished { worktree, .. } => {
                    shell.load_objects(worktree.clone(), cx);
                    for ((wk, _), (view, _)) in &shell.tables {
                        if wk == worktree {
                            view.update(cx, |tv, cx| {
                                tv.refresh_after_external_schema_change(cx);
                            });
                        }
                    }
                    cx.notify();
                }
                BackupRestoreEvent::Closed => {
                    shell.close_backup_restore_dialog(window, cx);
                }
            },
        );
        self.backup_restore_focus = window.focused(cx);
        dialog.update(cx, |d, cx| d.focus_initial(window, cx));
        self.backup_dialog = Some((dialog, sub));
        cx.notify();
    }

    fn close_backup_restore_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.backup_dialog.take().is_some() {
            let restore = self
                .backup_restore_focus
                .take()
                .unwrap_or_else(|| self.focus.clone());
            restore.focus(window, cx);
            cx.notify();
        }
    }

    fn open_data_rewind_dialog(
        &mut self,
        worktree: WorktreeKey,
        object: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal_open(cx) {
            return;
        }
        if !manta_app::license::is_pro(cx) {
            self.show_pro_gate(ProFeature::DataRewind, window, cx);
            return;
        }
        let Some(conn) = self.connection(&worktree.connection_id).cloned() else {
            return;
        };
        if !conn.engine.spec().features.supports_backup_restore {
            return;
        }
        self.dismiss_explorer_popovers();
        let dialog = cx.new(|cx| {
            DataRewindDialog::new(worktree, object, &conn, &self.services, cx)
        });
        let sub = cx.subscribe_in(
            &dialog,
            window,
            |shell, _, event: &DataRewindEvent, window, cx| match event {
                DataRewindEvent::Restored { worktree, object } => {
                    for ((wk, _), (view, _)) in &shell.tables {
                        if wk == worktree && view.read(cx).object() == object {
                            view.update(cx, |tv, cx| tv.reload_after_rewind(cx));
                        }
                    }
                    cx.notify();
                }
                DataRewindEvent::Closed => {
                    shell.close_data_rewind_dialog(window, cx);
                }
            },
        );
        self.rewind_restore_focus = window.focused(cx);
        dialog.update(cx, |d, cx| d.focus_initial(window, cx));
        self.rewind_dialog = Some((dialog, sub));
        cx.notify();
    }

    fn close_data_rewind_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rewind_dialog.take().is_some() {
            let restore = self
                .rewind_restore_focus
                .take()
                .unwrap_or_else(|| self.focus.clone());
            restore.focus(window, cx);
            cx.notify();
        }
    }

    /// Asks to delete connection `id` (row menu Delete…, the edit form's Delete): opens the
    /// confirm dialog with what the delete tears down, counted now.
    pub(crate) fn request_delete(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.delete_confirm.is_some()
            || self.group_delete_confirm.is_some()
            || self.close_export_confirm.is_some()
            || self.table_confirm.is_some()
            || self.flush.is_open()
            || self.import_modal.is_some()
            || self.settings_page.is_some()
            || self.shortcuts_dialog.is_some()
            || self.connection_import_dialog.is_some()
            || self.backup_dialog.is_some()
            || self.rewind_dialog.is_some()
            || self.transfer_dialog.is_some()
            || self.manta_bundle_dialog.is_some()
            || self.profiles_dialog.is_some()
            || self.cloud_discovery_dialog.is_some()
            || self.has_active_view_modal_open(cx)
            || self
                .form
                .as_ref()
                .is_some_and(|(form, _)| !form.read(cx).edits(&id))
            || self.edit_saving(&id, cx)
        {
            return;
        }
        let Some(conn) = self.connection(&id) else {
            return;
        };
        let (name, env_tag) = (conn.name.clone(), conn.env_tag);
        let impact = DeleteImpact {
            tabs: self
                .state
                .worktrees()
                .filter(|(key, _)| key.connection_id == id)
                .map(|(_, wt)| wt.tabs.len())
                .sum(),
            agents: self
                .agents
                .values()
                .filter(|a| a.worktree.connection_id == id && a.exit.is_none())
                .count(),
            pending: self
                .state
                .all_cards()
                .filter(|r| {
                    r.state == ApprovalState::Pending && r.request.worktree.connection_id == id
                })
                .count(),
        };
        self.plus_menu.open = false;
        self.dismiss_explorer_popovers();
        self.delete_error = None;
        let cancel_focus = cx.focus_handle();
        let restore_focus = window.focused(cx);
        cancel_focus.focus(window, cx);
        self.delete_confirm = Some(DeleteConfirm {
            id,
            name,
            env_tag,
            impact,
            focus: cx.focus_handle(),
            cancel_focus,
            restore_focus,
        });
        cx.notify();
    }

    /// Whether the open edit form of connection `id` is saving. A delete then waits: it
    /// would drop the form before its saved edit is applied live, and the save could put the
    /// deleted connection back.
    fn edit_saving(&self, id: &str, cx: &App) -> bool {
        self.form
            .as_ref()
            .is_some_and(|(form, _)| form.read(cx).edits(id) && form.read(cx).is_saving())
    }

    /// Cancel or Esc in the confirm dialog: closes it and gives focus back.
    pub(crate) fn cancel_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(confirm) = self.delete_confirm.take() else {
            return;
        };
        confirm
            .restore_focus
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
        cx.notify();
    }

    /// Opens the table lifecycle confirmation dialog (`Rename`, `Truncate`, `Drop`) for
    /// `object` in `key`.
    pub(crate) fn open_data_file_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal_open(cx) {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("Open Data File (CSV, TSV, JSON, JSONL, XLSX)").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let opened = cx
                .background_executor()
                .spawn(async move { manta_app::data_file::DataFileDoc::open(&path) })
                .await;
            let _ = this.update_in(cx, |shell, window, cx| match opened {
                Ok(doc) => {
                    shell.open_data_file_doc(doc, window, cx);
                    shell.agent_error = None;
                    cx.notify();
                }
                Err(err) => {
                    shell.agent_error = Some(trf!("Could not open data file: {err}", err = err));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn link_sql_folder_picker(
        &mut self,
        key: WorktreeKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal_open(cx) {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr("Link local SQL folder").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(dir) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |shell, cx| {
                let fkey = manta_app::workspace_folders::worktree_folder_key(
                    &key.connection_id,
                    &key.database,
                );
                shell
                    .ui_prefs
                    .linked_sql_folders
                    .insert(fkey.clone(), dir.clone());
                save_ui_prefs(cx, move |p| {
                    p.linked_sql_folders.insert(fkey, dir);
                });
                shell.refresh_linked_sql_folder(&key, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn refresh_linked_sql_folder(&mut self, key: &WorktreeKey, cx: &mut Context<Self>) {
        let fkey = manta_app::workspace_folders::worktree_folder_key(
            &key.connection_id,
            &key.database,
        );
        let Some(root) = self.ui_prefs.linked_sql_folders.get(&fkey).cloned() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let scanned = cx
                .background_executor()
                .spawn(async move { manta_app::workspace_folders::scan_linked_sql_folder(&root) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if let Ok(files) = scanned {
                    shell.linked_sql_cache.insert(fkey, files);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn unlink_sql_folder(&mut self, key: &WorktreeKey, cx: &mut Context<Self>) {
        let fkey = manta_app::workspace_folders::worktree_folder_key(
            &key.connection_id,
            &key.database,
        );
        self.ui_prefs.linked_sql_folders.remove(&fkey);
        self.linked_sql_cache.remove(&fkey);
        save_ui_prefs(cx, move |p| {
            p.linked_sql_folders.remove(&fkey);
        });
        cx.notify();
    }

    pub(crate) fn open_linked_sql_file(
        &mut self,
        key: &WorktreeKey,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            let read_res = cx
                .background_executor()
                .spawn({
                    let p = path.clone();
                    async move { std::fs::read_to_string(&p).map_err(|e| e.to_string()) }
                })
                .await;
            let _ = this.update(cx, |shell, cx| match read_res {
                Ok(sql) => {
                    shell.open_query_with(&key, sql, None, Some(path), cx);
                }
                Err(err) => {
                    shell.agent_error = Some(trf!("Could not read SQL file: {err}", err = err));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn start_new_linked_sql_file(
        &mut self,
        key: WorktreeKey,
        section: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("query_name.sql"));
        input.focus_handle(cx).focus(window, cx);
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.confirm_new_linked_sql_file(window, cx);
            }
        });
        self.new_sql_input = Some((key, section, input, sub));
        cx.notify();
    }

    pub(crate) fn cancel_new_linked_sql_file(&mut self, cx: &mut Context<Self>) {
        self.new_sql_input = None;
        cx.notify();
    }

    pub(crate) fn confirm_new_linked_sql_file(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((key, _, input, _)) = self.new_sql_input.take() else {
            return;
        };
        let raw_name = input.read(cx).value().trim().to_string();
        if raw_name.is_empty() {
            cx.notify();
            return;
        }
        let fkey = manta_app::workspace_folders::worktree_folder_key(
            &key.connection_id,
            &key.database,
        );
        let Some(root) = self.ui_prefs.linked_sql_folders.get(&fkey).cloned() else {
            cx.notify();
            return;
        };
        match manta_app::workspace_folders::create_linked_sql_file(&root, &raw_name) {
            Ok(abs_path) => {
                self.refresh_linked_sql_folder(&key, cx);
                // The input may outlive a switch to another database.
                if self.ensure_worktree_active(&key, cx) {
                    self.open_linked_sql_file(&key, abs_path, cx);
                }
            }
            Err(err) => {
                self.agent_error = Some(trf!("Could not create SQL file: {err}", err = err));
                cx.notify();
            }
        }
    }

    pub(crate) fn start_new_table_folder(
        &mut self,
        key: WorktreeKey,
        object: String,
        section: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Folder name…")));
        input.focus_handle(cx).focus(window, cx);
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.confirm_new_table_folder(window, cx);
            }
        });
        self.new_folder_input = Some((key, object, section, input, sub));
        cx.notify();
    }

    pub(crate) fn cancel_new_table_folder(&mut self, cx: &mut Context<Self>) {
        self.new_folder_input = None;
        cx.notify();
    }

    pub(crate) fn confirm_new_table_folder(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((key, object, _, input, _)) = self.new_folder_input.take() else {
            return;
        };
        let folder = input.read(cx).value().trim().to_string();
        if !folder.is_empty() {
            self.assign_table_folder(&key, folder, object, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn assign_table_folder(
        &mut self,
        key: &WorktreeKey,
        folder: String,
        object: String,
        cx: &mut Context<Self>,
    ) {
        let fkey = manta_app::workspace_folders::worktree_folder_key(
            &key.connection_id,
            &key.database,
        );
        manta_app::workspace_folders::assign_object_to_folder(
            &mut self.ui_prefs.table_folders,
            &fkey,
            &folder,
            &object,
        );
        save_ui_prefs(cx, move |p| {
            manta_app::workspace_folders::assign_object_to_folder(
                &mut p.table_folders,
                &fkey,
                &folder,
                &object,
            );
        });
        cx.notify();
    }

    pub(crate) fn remove_table_folder_object(
        &mut self,
        key: &WorktreeKey,
        object: String,
        cx: &mut Context<Self>,
    ) {
        let fkey = manta_app::workspace_folders::worktree_folder_key(
            &key.connection_id,
            &key.database,
        );
        manta_app::workspace_folders::remove_object_from_folder(
            &mut self.ui_prefs.table_folders,
            &fkey,
            &object,
        );
        save_ui_prefs(cx, move |p| {
            manta_app::workspace_folders::remove_object_from_folder(
                &mut p.table_folders,
                &fkey,
                &object,
            );
        });
        cx.notify();
    }

    pub(crate) fn delete_table_folder(
        &mut self,
        key: &WorktreeKey,
        folder: String,
        cx: &mut Context<Self>,
    ) {
        self.confirm_delete_folder = None;
        let fkey = manta_app::workspace_folders::worktree_folder_key(
            &key.connection_id,
            &key.database,
        );
        manta_app::workspace_folders::delete_table_folder(
            &mut self.ui_prefs.table_folders,
            &fkey,
            &folder,
        );
        save_ui_prefs(cx, move |p| {
            manta_app::workspace_folders::delete_table_folder(&mut p.table_folders, &fkey, &folder);
        });
        cx.notify();
    }

    fn sync_linked_connection_folders_on_startup(&mut self, cx: &mut Context<Self>) {
        if !manta_app::license::is_pro(cx) {
            log::info!("linked connection folders: skipped, Pro not active");
            return;
        }
        let folders = self.ui_prefs.linked_connection_folders.clone();
        if folders.is_empty() {
            return;
        }
        let store = self.services.store.clone();
        cx.spawn(async move |this, cx| {
            let changed = cx
                .background_executor()
                .spawn(async move {
                    let mut any = false;
                    for folder in folders {
                        if let Ok(rep) =
                            manta_app::manta_bundle::sync_linked_connection_folder(&folder, &store)
                            && rep.added == 0
                            && rep.updated == 0
                        {
                            continue;
                        }
                        // Also after an error: the connections before it are saved.
                        any = true;
                    }
                    any
                })
                .await;
            if changed {
                let _ = this.update(cx, |shell, cx| shell.reload_connections(cx));
            }
        })
        .detach();
    }

    /// Dismisses transient popovers/menus/palette before opening a modal dialog.
    pub(crate) fn dismiss_overlays_for_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.palette.open {
            self.close_palette(window, cx);
        }
        if self.plus_menu.open {
            self.set_plus_menu_open(false, window, cx);
        }
        self.dismiss_explorer_popovers();
    }

    pub(crate) fn open_manta_bundle_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal_open(cx) {
            return;
        }
        self.dismiss_overlays_for_modal(window, cx);
        let conns = match &self.connections {
            Loadable::Ready(list) => list.clone(),
            _ => Vec::new(),
        };
        let store = self.services.store.clone();
        let dlg = cx.new(|cx| MantaBundleDialog::new(store, conns, window, cx));
        let sub = cx.subscribe_in(&dlg, window, |this, _, event: &MantaBundleEvent, window, cx| {
            match event {
                MantaBundleEvent::ConnectionsChanged(overwritten) => {
                    this.reload_overwritten(overwritten.clone(), cx);
                }
                MantaBundleEvent::Closed => {
                    this.close_manta_bundle_dialog(window, cx);
                }
                MantaBundleEvent::OpenLicense => {
                    this.close_manta_bundle_dialog(window, cx);
                    this.open_settings_route(
                        SettingsRoute::section(SettingsSection::License),
                        window,
                        cx,
                    );
                }
            }
        });
        self.manta_bundle_restore_focus = window.focused(cx);
        dlg.update(cx, |d, cx| d.focus_initial(window, cx));
        self.manta_bundle_dialog = Some((dlg, sub));
        cx.notify();
    }

    fn close_manta_bundle_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.manta_bundle_dialog.take().is_some() {
            let restore = self
                .manta_bundle_restore_focus
                .take()
                .unwrap_or_else(|| self.focus.clone());
            restore.focus(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn open_profiles_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal_open(cx) {
            return;
        }
        self.dismiss_overlays_for_modal(window, cx);
        let mut ref_counts: HashMap<String, usize> = HashMap::new();
        if let Loadable::Ready(conns) = &self.connections {
            for c in conns {
                if let Some(id) = &c.credential_profile_id {
                    *ref_counts.entry(id.clone()).or_insert(0) += 1;
                }
                if let Some(id) = &c.ssh_profile_id {
                    *ref_counts.entry(id.clone()).or_insert(0) += 1;
                }
            }
        }
        let dlg = cx.new(|cx| ProfilesDialog::new(ref_counts, window, cx));
        let sub = cx.subscribe_in(
            &dlg,
            window,
            |this, _, event: &ProfilesDialogEvent, window, cx| match event {
                ProfilesDialogEvent::ProfileUpdated(profile_id) => {
                    this.retire_connections_using_profile(profile_id);
                }
                ProfilesDialogEvent::Closed => {
                    this.close_profiles_dialog(window, cx);
                }
            },
        );
        self.profiles_restore_focus = window.focused(cx);
        dlg.update(cx, |d, cx| d.focus_initial(window, cx));
        self.profiles_dialog = Some((dlg, sub));
        cx.notify();
    }

    fn retire_connections_using_profile(&self, profile_id: &str) {
        let Loadable::Ready(conns) = &self.connections else {
            return;
        };
        let ids: Vec<String> = conns
            .iter()
            .filter(|c| {
                c.credential_profile_id.as_deref() == Some(profile_id)
                    || c.ssh_profile_id.as_deref() == Some(profile_id)
            })
            .map(|c| c.id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        let manager = self.services.manager.clone();
        self.services.runtime.spawn(async move {
            for id in ids {
                manager.retire(&id);
            }
        });
    }

    fn close_profiles_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.profiles_dialog.take().is_some() {
            let restore = self
                .profiles_restore_focus
                .take()
                .unwrap_or_else(|| self.focus.clone());
            restore.focus(window, cx);
            cx.notify();
        }
    }

    fn send_prompt_to_agent(
        &mut self,
        key: &WorktreeKey,
        prompt: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_session = self
            .agents
            .iter()
            .find(|(_, a)| a.exit.is_none() && a.worktree == *key)
            .or_else(|| self.agents.iter().find(|(_, a)| a.exit.is_none()))
            .map(|(id, _)| id.clone());

        if let Some(session_id) = target_session {
            if let Some(agent) = self.agents.get(&session_id) {
                let mut payload = prompt.to_string();
                payload.push('\n');
                agent.terminal.read(cx).session().write_input(payload.as_bytes());
            }
            self.focus_agent(&session_id, window, cx);
            return;
        }

        cx.write_to_clipboard(ClipboardItem::new_string(prompt.to_string()));
        self.agent_error = Some(
            tr("No running AI agent terminal — copied AI SQL prompt to clipboard. Launch Claude Code / Codex from `+` and paste.")
                .into(),
        );
        cx.notify();
    }

    pub(crate) fn open_cloud_discovery_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal_open(cx) {
            return;
        }
        self.dismiss_overlays_for_modal(window, cx);
        let store = self.services.store.clone();
        let dlg = cx.new(|cx| CloudDiscoveryDialog::new(store, window, cx));
        let sub = cx.subscribe_in(
            &dlg,
            window,
            |this, _, event: &CloudDiscoveryEvent, window, cx| match event {
                CloudDiscoveryEvent::ConnectionsChanged => {
                    this.reload_connections(cx);
                }
                CloudDiscoveryEvent::Closed => {
                    this.close_cloud_discovery_dialog(window, cx);
                }
            },
        );
        self.cloud_discovery_restore_focus = window.focused(cx);
        dlg.update(cx, |d, cx| d.focus_initial(window, cx));
        self.cloud_discovery_dialog = Some((dlg, sub));
        cx.notify();
    }

    fn close_cloud_discovery_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cloud_discovery_dialog.take().is_some() {
            let restore = self
                .cloud_discovery_restore_focus
                .take()
                .unwrap_or_else(|| self.focus.clone());
            restore.focus(window, cx);
            cx.notify();
        }
    }

    fn open_initial_data_file_if_requested(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(manta_app::deep_link::LaunchTarget::OpenDataFile { path }) =
            self.pending_launch.as_ref().cloned()
        else {
            return;
        };
        self.pending_launch = None;
        cx.spawn_in(window, async move |this, cx| {
            let opened = cx
                .background_executor()
                .spawn(async move { manta_app::data_file::DataFileDoc::open(&path) })
                .await;
            let _ = this.update_in(cx, |shell, window, cx| match opened {
                Ok(doc) => {
                    shell.open_data_file_doc(doc, window, cx);
                    cx.notify();
                }
                Err(err) => {
                    shell.agent_error = Some(trf!("Could not open data file: {err}", err = err));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// A second launch of the app (Open with Manta, a `manta://` link) handed its arguments
    /// over the bridge: brings this window forward and opens what they name.
    fn open_launch_args(&mut self, args: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        window.activate_window();
        if let Some(target) = manta_app::deep_link::parse_launch_args(args) {
            self.pending_launch = Some(target);
            self.open_initial_data_file_if_requested(window, cx);
            self.apply_pending_launch(cx);
        }
        cx.notify();
    }

    fn apply_pending_launch(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.pending_launch.take() else {
            return;
        };
        let Loadable::Ready(list) = &self.connections else {
            self.pending_launch = Some(target);
            return;
        };
        match target {
            manta_app::deep_link::LaunchTarget::OpenConnection {
                connection,
                database,
                table,
                query,
            } => {
                let Some(found) = list
                    .iter()
                    .find(|c| c.id == connection || c.name.eq_ignore_ascii_case(&connection))
                    .cloned()
                else {
                    self.agent_error = Some(trf!("Deep link connection '{connection}' not found", connection = connection));
                    return;
                };
                let db = database
                    .or_else(|| found.default_database.clone())
                    .unwrap_or_else(|| "main".into());
                let wk = WorktreeKey::new(found.id.clone(), db);
                self.select_connection(found.id.clone(), cx);
                self.apply_select_worktree(wk.clone(), cx);
                if let Some(tbl) = table {
                    self.open_object(&wk, tbl, cx);
                }
                if let Some(sql) = query {
                    self.open_query_with(&wk, sql, None, None, cx);
                }
            }
            manta_app::deep_link::LaunchTarget::OpenDatabaseFile { engine, path } => {
                if let Some(existing) = list
                    .iter()
                    .find(|c| c.engine == engine && c.file_path.as_deref() == Some(path.as_path()))
                    .cloned()
                {
                    self.select_connection(existing.id, cx);
                    return;
                }
                let name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Local DB")
                    .to_string();
                let mut cfg = ConnectionConfig::new(name, engine, manta_core::connection::EnvTag::Local);
                cfg.file_path = Some(path);
                let store = self.services.store.clone();
                let job = self.services.runtime.spawn_blocking(move || {
                    store
                        .save(cfg, manta_core::connection::ResolvedSecrets::default())
                        .map_err(LoadError::from)
                });
                Self::on_done(cx, job, |shell, res, cx| {
                    if let Ok(saved) = res {
                        shell.pending_launch = Some(
                            manta_app::deep_link::LaunchTarget::OpenConnection {
                                connection: saved.id,
                                database: None,
                                table: None,
                                query: None,
                            },
                        );
                        shell.reload_connections(cx);
                    }
                });
            }
            manta_app::deep_link::LaunchTarget::OpenSqlFile { path } => {
                if let Some(first) = list.first().cloned() {
                    let db = first
                        .default_database
                        .clone()
                        .unwrap_or_else(|| "main".into());
                    let wk = WorktreeKey::new(first.id.clone(), db);
                    self.select_connection(first.id, cx);
                    self.apply_select_worktree(wk.clone(), cx);
                    self.open_linked_sql_file(&wk, path, cx);
                }
            }
            manta_app::deep_link::LaunchTarget::OpenDataFile { .. } => {}
        }
    }

    pub(crate) fn open_transfer_dialog(
        &mut self,
        src_key: WorktreeKey,
        src_object: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal_open(cx) {
            return;
        }
        self.dismiss_overlays_for_modal(window, cx);
        let Some(src_conn) = self.connection(&src_key.connection_id).cloned() else {
            return;
        };
        if !src_conn.engine.spec().features.supports_transfer {
            return;
        }
        let connections = match &self.connections {
            Loadable::Ready(list) => list.clone(),
            _ => vec![src_conn.clone()],
        };
        let manager = self.services.manager.clone();
        let runtime = self.services.runtime.clone();
        let dlg = cx.new(|cx| {
            TransferDialog::new(
                src_key,
                src_conn.name,
                src_conn.engine,
                src_object,
                connections,
                manager,
                runtime,
                window,
                cx,
            )
        });
        self.transfer_restore_focus = window.focused(cx);
        dlg.update(cx, |d, cx| d.focus_initial(window, cx));
        let sub = cx.subscribe_in(&dlg, window, |this, _, ev: &TransferEvent, window, cx| match ev {
            TransferEvent::Completed(target_key) => {
                this.load_objects(target_key.clone(), cx);
            }
            TransferEvent::Closed => {
                this.close_transfer_dialog(window, cx);
            }
        });
        self.transfer_dialog = Some((dlg, sub));
        cx.notify();
    }

    pub(crate) fn open_database_transfer_dialog(
        &mut self,
        src_key: WorktreeKey,
        src_schema_filter: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal_open(cx) {
            return;
        }
        self.dismiss_overlays_for_modal(window, cx);
        let Some(src_conn) = self.connection(&src_key.connection_id).cloned() else {
            return;
        };
        if !src_conn.engine.spec().features.supports_transfer {
            return;
        }
        let connections = match &self.connections {
            Loadable::Ready(list) => list.clone(),
            _ => vec![src_conn.clone()],
        };
        let manager = self.services.manager.clone();
        let runtime = self.services.runtime.clone();
        let dlg = cx.new(|cx| {
            TransferDialog::new_database(
                src_key,
                src_conn.name,
                src_conn.engine,
                src_schema_filter,
                connections,
                manager,
                runtime,
                window,
                cx,
            )
        });
        self.transfer_restore_focus = window.focused(cx);
        dlg.update(cx, |d, cx| d.focus_initial(window, cx));
        let sub = cx.subscribe_in(&dlg, window, |this, _, ev: &TransferEvent, window, cx| match ev {
            TransferEvent::Completed(target_key) => {
                this.load_objects(target_key.clone(), cx);
            }
            TransferEvent::Closed => {
                this.close_transfer_dialog(window, cx);
            }
        });
        self.transfer_dialog = Some((dlg, sub));
        cx.notify();
    }

    fn close_transfer_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.transfer_dialog.take().is_some() {
            let restore = self
                .transfer_restore_focus
                .take()
                .unwrap_or_else(|| self.focus.clone());
            restore.focus(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn open_table_op(
        &mut self,
        kind: TableOpKind,
        key: WorktreeKey,
        object: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal_open(cx) || self.is_read_only(&key) {
            return;
        }
        let Some(conn) = self.connection(&key.connection_id).cloned() else {
            return;
        };
        let existing_names = self.available_tables(&key);
        let state = TableOpState::new(
            kind,
            conn.engine,
            conn.env_tag,
            key,
            object,
            existing_names,
        );
        let bare_name = state.bare_name().to_string();
        let cancel_focus = cx.focus_handle();
        let restore_focus = window.focused(cx);

        let input = match kind {
            TableOpKind::Rename => {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(tr("New table name"))
                        .default_value(bare_name)
                });
                input.update(cx, |input, cx| {
                    input.focus(window, cx);
                    input.select_all(window, cx);
                });
                input
            }
            TableOpKind::Truncate | TableOpKind::Drop => {
                let input = if state.requires_name_confirm() {
                    cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(trf!("Type {table} to confirm", table = bare_name))
                    })
                } else {
                    cx.new(|cx| InputState::new(window, cx))
                };
                cancel_focus.focus(window, cx);
                input
            }
        };

        let _input_sub = cx.subscribe_in(
            &input,
            window,
            |shell, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    if let Some(confirm) = shell.table_confirm.as_mut() {
                        confirm.error = None;
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    let can = shell.table_confirm.as_ref().is_some_and(|c| {
                        !c.running && c.state.can_confirm(&input.read(cx).value())
                    });
                    if can {
                        shell.confirm_table_op(window, cx);
                    }
                }
                _ => {}
            },
        );

        self.plus_menu.open = false;
        self.dismiss_explorer_popovers();
        self.table_confirm = Some(TableOpConfirm {
            state,
            focus: cx.focus_handle(),
            input,
            _input_sub,
            running: false,
            error: None,
            cancel_focus,
            restore_focus,
        });
        cx.notify();
    }

    /// Cancel or Esc in the table lifecycle confirm dialog: aborts any in-flight DDL job,
    /// closes the dialog, and gives focus back.
    pub(crate) fn cancel_table_op(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = self.table_op_abort.take() {
            handle.abort();
        }
        self.table_op_generation = self.table_op_generation.wrapping_add(1);
        let Some(confirm) = self.table_confirm.take() else {
            return;
        };
        confirm
            .restore_focus
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
        cx.notify();
    }

    /// Confirms the open table lifecycle dialog when valid and idle, executing the DDL on
    /// tokio, recording the run in `RunHistory`, and synchronizing open tabs and object tree.
    pub(crate) fn confirm_table_op(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(confirm) = self.table_confirm.as_ref() else {
            return;
        };
        if confirm.running {
            return;
        }
        let input_val = confirm.input.read(cx).value().to_string();
        if !confirm.state.can_confirm(&input_val) {
            return;
        }
        let Some(sql) = confirm.state.preview_sql(&input_val) else {
            return;
        };
        let state = confirm.state.clone();
        if self.is_read_only(&state.key) {
            if let Some(confirm) = self.table_confirm.as_mut() {
                confirm.error = Some(tr("Connection is read-only.").into());
            }
            cx.notify();
            return;
        }
        let connection_name = self
            .connection(&state.key.connection_id)
            .map_or_else(|| state.key.connection_id.clone(), |c| c.name.clone());

        if let Some(confirm) = self.table_confirm.as_mut() {
            confirm.running = true;
            confirm.error = None;
        }
        self.table_op_generation = self.table_op_generation.wrapping_add(1);
        let generation = self.table_op_generation;
        let at_ms = now_ms();
        let started = Instant::now();

        let manager = self.services.manager.clone();
        let conn_id = state.key.connection_id.clone();
        let db = state.key.database.clone();
        let exec_sql = sql.clone();
        let job = self.services.runtime.spawn(async move {
            let driver = manager.driver(&conn_id).await.map_err(|e| e.to_string())?;
            driver
                .execute_write(&db, &exec_sql)
                .await
                .map_err(|e| e.to_string())
        });
        if let Some(prev) = self.table_op_abort.replace(job.abort_handle()) {
            prev.abort();
        }

        cx.spawn_in(window, async move |this, cx| {
            let result = match job.await {
                Ok(r) => r,
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(trf!("Background task failed: {err}", err = e)),
            };
            this.update_in(cx, |shell, window, cx| {
                if shell.table_op_generation != generation {
                    return;
                }
                shell.table_op_abort = None;

                let (outcome, duration_ms) = match &result {
                    Ok(qr) => (Outcome::Affected(qr.rows_affected), qr.execution_time_ms),
                    Err(err) => (
                        Outcome::Error(err.clone()),
                        started.elapsed().as_millis() as u64,
                    ),
                };
                let run = NewRun {
                    connection_id: state.key.connection_id.clone(),
                    connection_name,
                    database: state.key.database.clone(),
                    source: Source::Schema,
                    sql,
                    at_ms,
                    duration_ms,
                    outcome,
                };
                shell
                    .run_history
                    .update(cx, |history, cx| history.record(run, cx));

                match result {
                    Ok(_) => {
                        let Some(confirm) = shell.table_confirm.take() else {
                            return;
                        };
                        confirm
                            .restore_focus
                            .unwrap_or_else(|| shell.focus.clone())
                            .focus(window, cx);
                        shell.apply_table_op_success(&state, &input_val, cx);
                    }
                    Err(err) => {
                        if let Some(confirm) = shell.table_confirm.as_mut() {
                            confirm.running = false;
                            confirm.error = Some(err);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Reloads the object tree and synchronizes open tabs after a table op succeeds.
    fn apply_table_op_success(
        &mut self,
        state: &TableOpState,
        input_val: &str,
        cx: &mut Context<Self>,
    ) {
        self.load_objects(state.key.clone(), cx);
        match state.kind {
            TableOpKind::Drop => {
                let closed = self
                    .state
                    .worktree_mut(&state.key)
                    .close_object_tabs(&state.object);
                for tab_id in closed {
                    self.tables.remove(&(state.key.clone(), tab_id));
                    self.documents.remove(&(state.key.clone(), tab_id));
                }
                self.sync_inspector_flags(cx);
            }
            TableOpKind::Rename => {
                let new_ref = state.renamed_object_ref(input_val);
                let updated = self
                    .state
                    .worktree_mut(&state.key)
                    .rename_object_tabs(&state.object, &new_ref);
                for tab_id in updated {
                    if let Some((view, _)) = self.tables.get(&(state.key.clone(), tab_id)) {
                        let next = new_ref.clone();
                        view.update(cx, |v, cx| v.rename_object(next, cx));
                    }
                    if let Some((view, _)) = self.documents.get(&(state.key.clone(), tab_id)) {
                        let next = new_ref.clone();
                        view.update(cx, |v, cx| v.rename_object(next, cx));
                    }
                }
            }
            TableOpKind::Truncate => {
                for ((k, _), (view, _)) in &self.tables {
                    if k == &state.key && view.read(cx).object() == state.object {
                        view.update(cx, |v, cx| v.reload_after_truncate(cx));
                    }
                }
                for ((k, _), (view, _)) in &self.documents {
                    if k == &state.key && view.read(cx).object() == state.object {
                        view.update(cx, |v, cx| v.reload_after_truncate(cx));
                    }
                }
            }
        }
    }

    /// Opens the "New Collection…" modal (`DataModel::Document`) for `key`.
    pub(crate) fn open_new_collection_modal(
        &mut self,
        key: WorktreeKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal_open(cx) || self.is_read_only(&key) || !self.is_document_worktree(&key) {
            return;
        }
        let Some(conn) = self.connection(&key.connection_id).cloned() else {
            return;
        };
        let existing_names = self.available_tables(&key);
        let restore_focus = window.focused(cx);
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("e.g. orders")));
        name_input.update(cx, |s, cx| s.focus(window, cx));
        let size_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("5242880")
                .default_value("5242880")
        });
        let max_docs_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Optional")));

        let mut input_subs = Vec::new();
        for inp in [&name_input, &size_input, &max_docs_input] {
            input_subs.push(cx.subscribe_in(
                inp,
                window,
                |shell, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        if let Some(d) = shell.new_collection_dialog.as_mut() {
                            d.error = None;
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        let can = shell
                            .new_collection_dialog
                            .as_ref()
                            .is_some_and(|d| !d.running && d.build_mql(cx).is_ok());
                        if can {
                            shell.confirm_new_collection(window, cx);
                        }
                    }
                    _ => {}
                },
            ));
        }

        self.plus_menu.open = false;
        self.dismiss_explorer_popovers();
        self.new_collection_dialog = Some(NewCollectionDialog {
            key,
            env_tag: conn.env_tag,
            existing_names,
            focus: cx.focus_handle(),
            name_input,
            capped: false,
            size_input,
            max_docs_input,
            _input_subs: input_subs,
            running: false,
            error: None,
            restore_focus,
        });
        cx.notify();
    }

    pub(crate) fn toggle_new_collection_capped(&mut self, cx: &mut Context<Self>) {
        if let Some(d) = self.new_collection_dialog.as_mut() {
            d.capped = !d.capped;
            d.error = None;
            cx.notify();
        }
    }

    pub(crate) fn cancel_new_collection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = self.new_collection_abort.take() {
            handle.abort();
        }
        let Some(dialog) = self.new_collection_dialog.take() else {
            return;
        };
        dialog
            .restore_focus
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
        cx.notify();
    }

    pub(crate) fn confirm_new_collection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.new_collection_dialog.as_ref() else {
            return;
        };
        if dialog.running {
            return;
        }
        let mql = match dialog.build_mql(cx) {
            Ok(s) => s,
            Err(_) => return,
        };
        let key = dialog.key.clone();
        let coll_name = dialog.name_input.read(cx).value().trim().to_string();
        if self.is_read_only(&key) {
            if let Some(d) = self.new_collection_dialog.as_mut() {
                d.error = Some(tr("Connection is read-only.").into());
            }
            cx.notify();
            return;
        }
        let connection_name = self
            .connection(&key.connection_id)
            .map_or_else(|| key.connection_id.clone(), |c| c.name.clone());

        if let Some(d) = self.new_collection_dialog.as_mut() {
            d.running = true;
            d.error = None;
        }
        let manager = self.services.manager.clone();
        let conn_id = key.connection_id.clone();
        let db = key.database.clone();
        let exec_mql = mql.clone();
        let at_ms = now_ms();
        let started = Instant::now();

        let job = self.services.runtime.spawn(async move {
            let driver = manager.driver(&conn_id).await.map_err(|e| e.to_string())?;
            driver
                .execute_write(&db, &exec_mql)
                .await
                .map_err(|e| e.to_string())
        });
        if let Some(prev) = self.new_collection_abort.replace(job.abort_handle()) {
            prev.abort();
        }

        cx.spawn_in(window, async move |this, cx| {
            let result = match job.await {
                Ok(r) => r,
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(trf!("Create collection failed: {err}", err = e)),
            };
            this.update_in(cx, |shell, window, cx| {
                shell.new_collection_abort = None;
                let (outcome, duration_ms) = match &result {
                    Ok(qr) => (Outcome::Affected(qr.rows_affected), qr.execution_time_ms),
                    Err(err) => (
                        Outcome::Error(err.clone()),
                        started.elapsed().as_millis() as u64,
                    ),
                };
                shell.run_history.update(cx, |history, cx| {
                    history.record(
                        NewRun {
                            connection_id: key.connection_id.clone(),
                            connection_name,
                            database: key.database.clone(),
                            source: Source::Schema,
                            sql: mql,
                            at_ms,
                            duration_ms,
                            outcome,
                        },
                        cx,
                    );
                });
                match result {
                    Ok(_) => {
                        let Some(dialog) = shell.new_collection_dialog.take() else {
                            return;
                        };
                        dialog
                            .restore_focus
                            .unwrap_or_else(|| shell.focus.clone())
                            .focus(window, cx);
                        shell.load_objects(key.clone(), cx);
                        shell.open_object(&key, coll_name, cx);
                    }
                    Err(err) => {
                        if let Some(d) = shell.new_collection_dialog.as_mut() {
                            d.running = false;
                            d.error = Some(err);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Delete in the confirm dialog: closes it (and the connection's edit form) and deletes.
    /// Focus goes to the shell, never back to a terminal the delete is about to stop.
    pub(crate) fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .delete_confirm
            .as_ref()
            .is_some_and(|c| self.edit_saving(&c.id, cx))
        {
            return;
        }
        let Some(DeleteConfirm { id, .. }) = self.delete_confirm.take() else {
            return;
        };
        self.focus.focus(window, cx);
        if self
            .form
            .as_ref()
            .is_some_and(|(form, _)| form.read(cx).edits(&id))
        {
            self.form = None;
            self.form_restore_focus = None;
        }
        self.delete_connection(id, cx);
        cx.notify();
    }

    /// Deletes connection `id`, in order: rejects its pending approvals (note
    /// [`DELETED_NOTE`]), stops its agents, closes its tabs and worktrees (drafts discarded),
    /// retires its driver (work already using it finishes first), then removes it and its
    /// secrets from the store off the UI thread. Each step starts after the previous one is
    /// done. A store failure keeps the row and shows the error; the teardown already done
    /// stays done.
    pub(crate) fn delete_connection(&mut self, id: String, cx: &mut Context<Self>) {
        // Strip from the workspace MCP catalog immediately so no mid-delete MCP mutate can
        // submit an orphan approval while async deletion runs.
        if let Ok(bridge) = &self.services.bridge {
            bridge.handle.remove_workspace_connection(&id);
        }
        let approvals = self.services.approvals.clone();
        let conn = id.clone();
        // First: stopping an agent revokes its token, which would cancel its approvals
        // without the note.
        let reject = self.services.runtime.spawn(async move {
            approvals
                .reject_pending_for_connection(&conn, DELETED_NOTE)
                .await;
        });
        cx.spawn(async move |this, cx| {
            if let Err(err) = reject.await {
                log::warn!("rejecting the deleted connection's approvals failed: {err}");
            }
            let Ok(job) = this.update(cx, |shell, cx| {
                shell.close_connection_views(&id, cx);
                let manager = shell.services.manager.clone();
                let store = shell.services.store.clone();
                let conn = id.clone();
                shell.services.runtime.spawn(async move {
                    // Inside the runtime: retiring spawns the close task.
                    manager.retire(&conn);
                    let id = conn.clone();
                    let result = tokio::task::spawn_blocking(move || {
                        store.delete(&id).map_err(|e| e.to_string())
                    })
                    .await
                    .unwrap_or_else(|e| Err(trf!("background task failed: {err}", err = e)));
                    if result.is_ok() {
                        // Again: a driver cached from the still-listed config in between
                        // would stay open.
                        manager.retire(&conn);
                    }
                    result
                })
            }) else {
                return;
            };
            let result = job
                .await
                .unwrap_or_else(|e| Err(trf!("background task failed: {err}", err = e)));
            this.update(cx, |shell, cx| {
                shell.finish_delete(id, delete_outcome(result), cx)
            })
            .ok();
        })
        .detach();
    }

    /// Delete steps 2 and 3: stops the connection's agents (token revoked, then the PTY
    /// dropped, as closing their tab does), then closes every tab of its worktrees and
    /// forgets the worktrees (and the selection when it pointed there).
    fn close_connection_views(&mut self, id: &str, cx: &mut Context<Self>) {
        if self
            .close_export_confirm
            .as_ref()
            .is_some_and(|c| c.key.connection_id == id)
        {
            self.close_export_confirm = None;
        }
        if self
            .table_confirm
            .as_ref()
            .is_some_and(|c| c.state.key.connection_id == id)
        {
            if let Some(handle) = self.table_op_abort.take() {
                handle.abort();
            }
            self.table_op_generation = self.table_op_generation.wrapping_add(1);
            self.table_confirm = None;
        }
        // A flush that was sent goes on, and is recorded.
        if let Some(flush) = self.flush.id()
            && self.flush.current().is_some_and(|c| c.key.connection_id == id)
        {
            self.flush.close(flush);
        }
        if self
            .new_collection_dialog
            .as_ref()
            .is_some_and(|d| d.key.connection_id == id)
        {
            if let Some(handle) = self.new_collection_abort.take() {
                handle.abort();
            }
            self.new_collection_dialog = None;
        }
        self.sampled_fields.retain(|k, _| k.connection_id != id);
        let sessions: Vec<String> = self
            .agents
            .iter()
            .filter(|(_, a)| a.worktree.connection_id == id)
            .map(|(session, _)| session.clone())
            .collect();
        for session in sessions {
            if let Some(agent) = self.agents.remove(&session) {
                self.revoke(agent.token.clone());
                drop(agent); // Kills the PTY, after the revoke was queued.
            }
        }
        let tabs: Vec<(WorktreeKey, TabId)> = self
            .state
            .worktrees()
            .filter(|(key, _)| key.connection_id == id)
            .flat_map(|(key, wt)| wt.tabs.iter().map(move |t| (key.clone(), t.id)))
            .collect();
        for (key, tab) in tabs {
            self.close_tab(&key, tab, cx);
        }
        self.er_diagrams
            .retain(|(key, _), _| key.connection_id != id);
        self.routine_views
            .retain(|(key, _), _| key.connection_id != id);
        self.compare_syncs
            .retain(|(key, _), _| key.connection_id != id);
        self.pending_compare_source
            .retain(|(key, _), _| key.connection_id != id);
        self.server_dashboards
            .retain(|(key, _), _| key.connection_id != id);
        self.state.forget_connection(id);
        self.drop_stale_cards();
        cx.notify();
    }

    /// Applies how the store delete ended: a removed connection leaves the list and every
    /// cache; a failure keeps the row and shows why.
    fn finish_delete(&mut self, id: String, outcome: DeleteOutcome, cx: &mut Context<Self>) {
        match outcome {
            DeleteOutcome::Removed => {
                self.databases.remove(&id);
                self.key_counts.remove(&id);
                self.objects.retain(|key, _| key.connection_id != id);
                self.completion_schemas
                    .retain(|key, _| key.connection_id != id);
                self.schemas.retain(|key, _| key.connection_id != id);
                self.routines.retain(|key, _| key.connection_id != id);
                self.er_diagrams
                    .retain(|(key, _), _| key.connection_id != id);
                self.routine_views
                    .retain(|(key, _), _| key.connection_id != id);
                self.compare_syncs
                    .retain(|(key, _), _| key.connection_id != id);
                self.pending_compare_source
                    .retain(|(key, _), _| key.connection_id != id);
                self.library.update(cx, |library, cx| {
                    library.change(cx, |l| l.forget_connection(&id))
                });
                let forgotten = id.clone();
                self.run_history
                    .update(cx, |history, cx| history.forget_connection(forgotten, cx));
                if self
                    .saved_delete
                    .as_ref()
                    .is_some_and(|(key, _)| key.connection_id == id)
                {
                    self.saved_delete = None;
                }
                // Cancel & drop any per-worktree imports / modals belonging to the deleted connection.
                for (k, active) in &mut self.imports {
                    if k.connection_id == id {
                        active.cancel.store(true, Ordering::Relaxed);
                        if let Some(abort) = active.abort.take() {
                            abort.abort();
                        }
                    }
                }
                self.imports.retain(|k, _| k.connection_id != id);
                self.import_modal = None;
                if self
                    .backup_dialog
                    .as_ref()
                    .is_some_and(|(d, _)| d.read(cx).targets_connection(&id))
                {
                    self.backup_dialog = None;
                    self.backup_restore_focus = None;
                }
                if self
                    .rewind_dialog
                    .as_ref()
                    .is_some_and(|(d, _)| d.read(cx).targets_connection(&id))
                {
                    self.rewind_dialog = None;
                    self.rewind_restore_focus = None;
                }
                // Again: rejection events that landed after the teardown recreate worktrees.
                self.state.forget_connection(&id);
                self.services.table_prefs.prune_connection(&id);
                self.services.er_layouts.prune_connection(&id);
                self.services.rewind.forget_connection(&id);
                self.drop_stale_cards();
                self.reload_connections(cx);
            }
            DeleteOutcome::Failed(message) => {
                log::warn!("{message}");
                self.delete_error = Some(message);
                // Restore the connection in the workspace MCP catalog since deletion failed.
                self.sync_mcp_workspace_connections(cx);
            }
        }
        cx.notify();
    }

    /// Applies a saved edit of a connection to what already uses it. Labels and access checks
    /// of its open views, approval cards and agent status strips change right away; then,
    /// in order on the tokio runtime, the [`apply_steps`]: live agent scopes in the bridge
    /// (skipped without a bridge), pending approvals rejected, the cached driver retired, and
    /// its database list and object trees reloaded (only when they were loaded). Called after
    /// the store saved the edit, so a driver connected from here on uses the new config.
    pub(crate) fn apply_connection_change(
        &mut self,
        old: &ConnectionConfig,
        new: &ConnectionConfig,
        change: ConnectionChange,
        cx: &mut Context<Self>,
    ) {
        let id = old.id.clone();
        if let Loadable::Ready(list) = &mut self.connections
            && let Some(conn) = list.iter_mut().find(|c| c.id == id)
        {
            *conn = new.clone();
        }
        self.sync_history_names(cx);
        for ((key, _), (view, _)) in &self.tables {
            if key.connection_id == id {
                view.update(cx, |view, cx| view.set_connection(new, cx));
            }
        }
        for ((key, _), (view, _)) in &self.documents {
            if key.connection_id == id {
                view.update(cx, |view, cx| view.set_connection(new, cx));
            }
        }
        for ((key, _), (view, _)) in &self.keyvalues {
            if key.connection_id == id {
                view.update(cx, |view, cx| view.set_connection(new, cx));
            }
        }
        for ((key, _), (editor, _)) in &self.new_tables {
            if key.connection_id == id {
                editor.update(cx, |editor, cx| editor.set_connection(new, cx));
            }
        }
        for ((key, _), (view, _)) in &self.queries {
            if key.connection_id == id {
                view.update(cx, |view, cx| view.set_connection(new, cx));
            }
        }
        for ((key, _), (view, _)) in &self.results {
            if key.connection_id == id {
                view.update(cx, |view, cx| view.set_connection(new, cx));
            }
        }
        for ((key, _), (view, _)) in &self.server_dashboards {
            if key.connection_id == id && change.details {
                view.update(cx, |view, cx| view.connection_changed(cx));
            }
        }
        for agent in self.agents.values_mut() {
            if agent.worktree.connection_id == id {
                agent.set_connection(new);
            }
        }
        for ((key, _), cli) in &mut self.cli_tabs {
            if key.connection_id == id {
                cli.set_connection(new);
            }
        }
        for record in self.state.all_cards() {
            if record.request.worktree.connection_id == id
                && let Some((card, _)) = self.cards.get(&record.request.id)
            {
                card.update(cx, |card, cx| card.set_connection(new, cx));
            }
        }
        cx.notify();

        let steps = apply_steps(change);
        if steps.is_empty() {
            return;
        }
        let new_driver = steps.contains(&ApplyStep::RetireDriver);
        let reload = steps.contains(&ApplyStep::ReloadTrees) && self.databases.contains_key(&id);
        let bridge = self.services.bridge.as_ref().ok().map(|b| b.handle.clone());
        let approvals = self.services.approvals.clone();
        let manager = self.services.manager.clone();
        let (conn, name, env_tag, access, timeout) = (
            id.clone(),
            new.name.clone(),
            new.env_tag,
            new.access_mode,
            new.agent_query_timeout_secs,
        );
        let apply = async move {
            for step in steps {
                match step {
                    ApplyStep::UpdateScopes => {
                        if let Some(bridge) = &bridge {
                            bridge.update_connection(&conn, &name, env_tag, access, timeout);
                        }
                    }
                    ApplyStep::RejectPending(note) => {
                        approvals.reject_pending_for_connection(&conn, note).await;
                    }
                    // Inside the runtime: retiring spawns the close task.
                    ApplyStep::RetireDriver => manager.retire(&conn),
                    // Done by `reconnect_after` once these steps ran.
                    ApplyStep::ReloadTrees => {}
                }
            }
        };
        if reload {
            self.reconnect_after(id, apply, cx);
        } else {
            let job = self.services.runtime.spawn(async move {
                apply.await;
                Ok::<_, LoadError>(())
            });
            // A restored tab can be open while its connection's databases were never loaded.
            if new_driver {
                Self::on_done(cx, job, move |shell, _, cx| shell.views_reconnected(&id, cx));
            }
        }
    }

    pub(crate) fn import_state(&self, key: &WorktreeKey) -> Option<&ImportWorktreeState> {
        self.imports.get(key).map(|a| &a.state)
    }

    pub(crate) fn is_import_running(&self, key: &WorktreeKey) -> bool {
        self.imports.get(key).is_some_and(|a| a.state.running())
    }

    fn import_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        self.start_import_picker(key, None, true, window, cx);
    }

    pub(crate) fn start_import_picker(
        &mut self,
        key: WorktreeKey,
        initial_table: Option<String>,
        allow_sql: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.connection(&key.connection_id).cloned() else {
            return;
        };
        if conn.access_mode == AccessMode::ReadOnly {
            self.set_import_error(
                key,
                ImportFailure {
                    cancelled: false,
                    at_label: tr("Import blocked").into(),
                    reason: tr("Connection is read-only").into(),
                    rolled_back: false,
                },
                None,
                cx,
            );
            return;
        }
        if self.is_import_running(&key) {
            return;
        }

        let prompt = if allow_sql {
            tr("Select CSV, TSV, JSON, JSONL, XLSX, or SQL file to import")
        } else {
            tr("Select CSV, TSV, JSON, JSONL, or XLSX file to import")
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |shell, window, cx| {
                shell.start_import_from_path(key, path, initial_table, allow_sql, window, cx);
            });
        })
        .detach();
    }

    fn open_data_file_doc(
        &mut self,
        doc: manta_app::data_file::DataFileDoc,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let conns: Vec<(String, String, EngineKind)> = match &self.connections {
            Loadable::Ready(list) => list
                .iter()
                .filter(|c| {
                    c.access_mode != AccessMode::ReadOnly
                        && c.engine.spec().features.supports_sql_import
                })
                .map(|c| (c.id.clone(), c.name.clone(), c.engine))
                .collect(),
            _ => Vec::new(),
        };
        let view = cx.new(|cx| DataFileView::new(doc, conns, window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &DataFileEvent, window, cx| {
            match ev {
                DataFileEvent::Closed => {
                    this.data_file_view = None;
                    cx.notify();
                }
                DataFileEvent::ImportToConnection {
                    connection_id,
                    path,
                } => {
                    let Some(conn) = this.connection(connection_id).cloned() else {
                        return;
                    };
                    let default_db = conn
                        .default_database
                        .clone()
                        .filter(|d| !d.trim().is_empty())
                        .or_else(|| conn.engine.implicit_default_database().map(str::to_string));
                    let path = path.clone();
                    if let Some(db) = default_db {
                        let key = WorktreeKey::new(conn.id.clone(), db);
                        this.start_import_from_path(key, path, None, false, window, cx);
                    } else {
                        let manager = this.services.manager.clone();
                        let runtime = this.services.runtime.clone();
                        let cid = conn.id.clone();
                        cx.spawn_in(window, async move |this, cx| {
                            let dbs = runtime
                                .spawn(async move {
                                    let drv = manager.driver(&cid).await?;
                                    drv.list_databases().await
                                })
                                .await
                                .ok()
                                .and_then(|r| r.ok())
                                .unwrap_or_default();
                            if let Some(db) = dbs.into_iter().next() {
                                let key = WorktreeKey::new(conn.id.clone(), db);
                                let _ = this.update_in(cx, |shell, window, cx| {
                                    shell.start_import_from_path(
                                        key, path, None, false, window, cx,
                                    );
                                });
                            }
                        })
                        .detach();
                    }
                }
            }
        });
        self.data_file_view = Some((view, sub));
    }

    pub(crate) fn start_import_from_path(
        &mut self,
        key: WorktreeKey,
        path: PathBuf,
        initial_table: Option<String>,
        allow_sql: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.connection(&key.connection_id).cloned() else {
            return;
        };
        if conn.access_mode == AccessMode::ReadOnly {
            self.set_import_error(
                key,
                ImportFailure {
                    cancelled: false,
                    at_label: tr("Import blocked").into(),
                    reason: tr("Connection is read-only").into(),
                    rolled_back: false,
                },
                None,
                cx,
            );
            return;
        }
        if self.is_import_running(&key) {
            return;
        }
        let csv_defaults = current_ui_prefs(cx).import_csv;
        let manager = self.services.manager.clone();
        let runtime = self.services.runtime.clone();

        cx.spawn_in(window, async move |this, cx| {
            let probe_res = runtime
                .spawn_blocking(move || probe_file(&path, allow_sql))
                .await
                .unwrap_or_else(|e| Err(trf!("File inspection failed: {err}", err = e)));
            let probe = match probe_res {
                Ok(p) => p,
                Err(reason) => {
                    let _ = this.update(cx, |shell, cx| {
                        shell.set_import_error(
                            key.clone(),
                            ImportFailure {
                                cancelled: false,
                                at_label: tr("Unsupported file").into(),
                                reason,
                                rolled_back: false,
                            },
                            None,
                            cx,
                        );
                    });
                    return;
                }
            };

            match probe.kind {
                ImportFileKind::Data(fmt) => {
                    let opts = csv_defaults.with_delimiter(probe.detected_delimiter);
                    let sample_path = probe.path.clone();
                    let sample_fut = runtime
                        .spawn_blocking(move || sample_file(&sample_path, fmt, opts, 200));
                    let db_name = key.database.clone();
                    let conn_id = key.connection_id.clone();
                    let schema_fut = runtime.spawn(async move {
                        let drv = manager.driver(&conn_id).await?;
                        drv.get_schema(&db_name, None).await
                    });

                    let sample = match sample_fut
                        .await
                        .unwrap_or_else(|e| Err(trf!("Sampling failed: {err}", err = e)))
                    {
                        Ok(s) => s,
                        Err(reason) => {
                            let _ = this.update(cx, |shell, cx| {
                                shell.set_import_error(
                                    key.clone(),
                                    ImportFailure {
                                        cancelled: false,
                                        at_label: tr("Could not read file").into(),
                                        reason,
                                        rolled_back: false,
                                    },
                                    None,
                                    cx,
                                );
                            });
                            return;
                        }
                    };
                    let tables = match schema_fut.await {
                        Ok(Ok(summary)) => summary.objects,
                        Ok(Err(e)) => {
                            let _ = this.update(cx, |shell, cx| {
                                shell.set_import_error(
                                    key.clone(),
                                    ImportFailure {
                                        cancelled: false,
                                        at_label: tr("Could not read database schema").into(),
                                        reason: e.to_string(),
                                        rolled_back: false,
                                    },
                                    None,
                                    cx,
                                );
                            });
                            return;
                        }
                        Err(e) => {
                            let _ = this.update(cx, |shell, cx| {
                                shell.set_import_error(
                                    key.clone(),
                                    ImportFailure {
                                        cancelled: false,
                                        at_label: tr("Could not read database schema").into(),
                                        reason: e.to_string(),
                                        rolled_back: false,
                                    },
                                    None,
                                    cx,
                                );
                            });
                            return;
                        }
                    };
                    let model = ImportDataModel::new(
                        conn.engine,
                        conn.env_tag,
                        key.database.clone(),
                        probe,
                        opts,
                        sample,
                        tables,
                        initial_table.clone(),
                    );
                    let _ = this.update_in(cx, |shell, window, cx| {
                        shell.open_import_data_modal(key, model, initial_table, allow_sql, window, cx);
                    });
                }
                ImportFileKind::Sql { gzip } => {
                    let sql_path = probe.path.clone();
                    let preview = match runtime
                        .spawn_blocking(move || read_sql_preview(&sql_path, gzip, 30))
                        .await
                        .unwrap_or_else(|e| Err(trf!("Preview failed: {err}", err = e)))
                    {
                        Ok(text) => text,
                        Err(reason) => {
                            let _ = this.update(cx, |shell, cx| {
                                shell.set_import_error(
                                    key.clone(),
                                    ImportFailure {
                                        cancelled: false,
                                        at_label: tr("Could not read SQL file").into(),
                                        reason,
                                        rolled_back: false,
                                    },
                                    None,
                                    cx,
                                );
                            });
                            return;
                        }
                    };
                    let model = ImportSqlModel::new(
                        conn.engine,
                        conn.env_tag,
                        key.database.clone(),
                        probe,
                        preview,
                    );
                    let _ = this.update_in(cx, |shell, window, cx| {
                        shell.open_import_sql_modal(key, model, window, cx);
                    });
                }
            }
        })
        .detach();
    }

    fn open_import_data_modal(
        &mut self,
        key: WorktreeKey,
        model: ImportDataModel,
        initial_table: Option<String>,
        allow_sql: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subtitle = self.import_subtitle(&key);
        self.dismiss_explorer_popovers();
        let view = cx.new(|cx| ImportDialog::new(model, subtitle, window, cx));
        view.update(cx, |d, cx| d.focus_initial(window, cx));
        let wk = key.clone();
        let init_tbl = initial_table.clone();
        let sub = cx.subscribe_in(&view, window, move |this, _, ev: &ImportDialogEvent, window, cx| {
            match ev {
                ImportDialogEvent::Confirmed(req, snapshot) => {
                    this.import_modal = None;
                    this.launch_data_import(
                        wk.clone(),
                        req.clone(),
                        ImportRetry::Data(snapshot.clone()),
                        window,
                        cx,
                    );
                }
                ImportDialogEvent::ChangeFile => {
                    this.import_modal = None;
                    this.start_import_picker(wk.clone(), init_tbl.clone(), allow_sql, window, cx);
                }
                ImportDialogEvent::Cancelled => {
                    this.import_modal = None;
                    this.focus.focus(window, cx);
                }
            }
            cx.notify();
        });
        self.import_modal = Some(ImportModal::Data { view, _sub: sub });
        cx.notify();
    }

    fn open_import_sql_modal(
        &mut self,
        key: WorktreeKey,
        model: ImportSqlModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subtitle = self.import_subtitle(&key);
        self.dismiss_explorer_popovers();
        let view = cx.new(|cx| ImportSqlDialog::new(model, subtitle, window, cx));
        view.update(cx, |d, cx| d.focus_initial(window, cx));
        let wk = key.clone();
        let sub = cx.subscribe_in(&view, window, move |this, _, ev: &ImportSqlDialogEvent, window, cx| {
            match ev {
                ImportSqlDialogEvent::Confirmed(req, snapshot) => {
                    this.import_modal = None;
                    this.launch_sql_import(
                        wk.clone(),
                        req.clone(),
                        ImportRetry::Sql(snapshot.clone()),
                        window,
                        cx,
                    );
                }
                ImportSqlDialogEvent::ChangeFile => {
                    this.import_modal = None;
                    this.start_import_picker(wk.clone(), None, true, window, cx);
                }
                ImportSqlDialogEvent::Cancelled => {
                    this.import_modal = None;
                    this.focus.focus(window, cx);
                }
            }
            cx.notify();
        });
        self.import_modal = Some(ImportModal::Sql { view, _sub: sub });
        cx.notify();
    }

    fn import_subtitle(&self, key: &WorktreeKey) -> String {
        match self.connection(&key.connection_id) {
            Some(c) => format!("{} · {} ({})", key.database, c.name, engine_label(c.engine)),
            None => format!("{} · {}", key.database, key.connection_id),
        }
    }

    fn launch_data_import(
        &mut self,
        key: WorktreeKey,
        req: DataImportRequest,
        retry: ImportRetry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.connection(&key.connection_id).cloned() else {
            return;
        };
        let total_bytes = std::fs::metadata(&req.path).map_or(0, |m| m.len());
        let progress = ImportProgress::new(total_bytes);
        let cancel = Arc::new(AtomicBool::new(false));
        let file_name = req.file_name.clone();

        let manager = self.services.manager.clone();
        let conn_id = key.connection_id.clone();
        let db = key.database.clone();
        let access = conn.access_mode;
        let run_progress = progress.clone();
        let run_cancel = cancel.clone();

        let join = self.services.runtime.spawn(async move {
            let drv = manager.driver(&conn_id).await.map_err(|e| ImportFailure {
                cancelled: false,
                at_label: tr("Could not connect").into(),
                reason: e.to_string(),
                rolled_back: false,
            })?;
            run_data_import(drv, access, db, req, run_progress, run_cancel).await
        });
        let abort = join.abort_handle();
        let poll = self.spawn_import_poll(window, cx);

        self.imports.insert(
            key.clone(),
            ActiveImport {
                state: ImportWorktreeState::Running {
                    file_name,
                    is_sql: false,
                    progress,
                },
                cancel,
                abort: Some(abort),
                _poll: Some(poll),
                _hide: None,
            },
        );
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let outcome = match join.await {
                Ok(res) => res,
                Err(e) if e.is_cancelled() => Err(ImportFailure {
                    cancelled: true,
                    at_label: tr("Import cancelled").into(),
                    reason: tr("Cancelled").into(),
                    rolled_back: true,
                }),
                Err(e) => Err(ImportFailure {
                    cancelled: false,
                    at_label: tr("Import failed").into(),
                    reason: e.to_string(),
                    rolled_back: false,
                }),
            };
            let _ = this.update_in(cx, |shell, window, cx| {
                shell.finish_import(key, outcome, retry, window, cx);
            });
        })
        .detach();
    }

    fn launch_sql_import(
        &mut self,
        key: WorktreeKey,
        req: SqlImportRequest,
        retry: ImportRetry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.connection(&key.connection_id).cloned() else {
            return;
        };
        let total_bytes = std::fs::metadata(&req.path).map_or(0, |m| m.len());
        let progress = ImportProgress::new(total_bytes);
        let cancel = Arc::new(AtomicBool::new(false));
        let file_name = req.file_name.clone();

        let manager = self.services.manager.clone();
        let conn_id = key.connection_id.clone();
        let db = key.database.clone();
        let access = conn.access_mode;
        let run_progress = progress.clone();
        let run_cancel = cancel.clone();

        let join = self.services.runtime.spawn(async move {
            let drv = manager.driver(&conn_id).await.map_err(|e| ImportFailure {
                cancelled: false,
                at_label: tr("Could not connect").into(),
                reason: e.to_string(),
                rolled_back: false,
            })?;
            run_sql_import(drv, access, db, req, run_progress, run_cancel).await
        });
        let abort = join.abort_handle();
        let poll = self.spawn_import_poll(window, cx);

        self.imports.insert(
            key.clone(),
            ActiveImport {
                state: ImportWorktreeState::Running {
                    file_name,
                    is_sql: true,
                    progress,
                },
                cancel,
                abort: Some(abort),
                _poll: Some(poll),
                _hide: None,
            },
        );
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let outcome = match join.await {
                Ok(res) => res,
                Err(e) if e.is_cancelled() => Err(ImportFailure {
                    cancelled: true,
                    at_label: tr("SQL import cancelled").into(),
                    reason: tr("Cancelled").into(),
                    rolled_back: false,
                }),
                Err(e) => Err(ImportFailure {
                    cancelled: false,
                    at_label: tr("SQL import failed").into(),
                    reason: e.to_string(),
                    rolled_back: false,
                }),
            };
            let _ = this.update_in(cx, |shell, window, cx| {
                shell.finish_import(key, outcome, retry, window, cx);
            });
        })
        .detach();
    }

    fn spawn_import_poll(&self, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(IMPORT_POLL_INTERVAL).await;
                let keep_going = this
                    .update(cx, |shell, cx| {
                        let any = shell.imports.values().any(|a| a.state.running());
                        if any {
                            cx.notify();
                        }
                        any
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
    }

    fn finish_import(
        &mut self,
        key: WorktreeKey,
        outcome: Result<manta_app::import::run::ImportSuccess, ImportFailure>,
        retry: ImportRetry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            Ok(success) => {
                let auto_hide = match &success.kind {
                    ImportSuccessKind::Rows {
                        table,
                        failed,
                        created_table,
                        ..
                    } => {
                        if *created_table {
                            self.load_objects(key.clone(), cx);
                        }
                        self.refresh_tables_after_import(&key, Some(table), cx);
                        *failed == 0
                    }
                    ImportSuccessKind::Sql { failed, .. } => {
                        self.load_objects(key.clone(), cx);
                        self.refresh_tables_after_import(&key, None, cx);
                        *failed == 0
                    }
                };
                let hide = auto_hide.then(|| self.spawn_import_autohide(key.clone(), window, cx));
                self.imports.insert(
                    key,
                    ActiveImport {
                        state: ImportWorktreeState::Done(success),
                        cancel: Arc::new(AtomicBool::new(false)),
                        abort: None,
                        _poll: None,
                        _hide: hide,
                    },
                );
            }
            Err(failure) if failure.cancelled => {
                let hide = Some(self.spawn_import_autohide(key.clone(), window, cx));
                self.imports.insert(
                    key,
                    ActiveImport {
                        state: ImportWorktreeState::Cancelled,
                        cancel: Arc::new(AtomicBool::new(false)),
                        abort: None,
                        _poll: None,
                        _hide: hide,
                    },
                );
            }
            Err(failure) => {
                if !failure.rolled_back {
                    // Partial commit (StopKeep or non-transactional SQL) — refresh UI state.
                    self.load_objects(key.clone(), cx);
                    self.refresh_tables_after_import(&key, None, cx);
                }
                self.set_import_error(key, failure, Some(retry), cx);
                return;
            }
        }
        cx.notify();
    }

    fn set_import_error(
        &mut self,
        key: WorktreeKey,
        failure: ImportFailure,
        retry: Option<ImportRetry>,
        cx: &mut Context<Self>,
    ) {
        self.imports.insert(
            key,
            ActiveImport {
                state: ImportWorktreeState::Failed { failure, retry },
                cancel: Arc::new(AtomicBool::new(false)),
                abort: None,
                _poll: None,
                _hide: None,
            },
        );
        cx.notify();
    }

    fn spawn_import_autohide(
        &self,
        key: WorktreeKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(IMPORT_TOAST_AUTOHIDE).await;
            let _ = this.update(cx, |shell, cx| {
                if shell
                    .imports
                    .get(&key)
                    .is_some_and(|a| !a.state.running() && a.state.failed_artifact().is_none())
                {
                    shell.imports.remove(&key);
                    cx.notify();
                }
            });
        })
    }

    pub(crate) fn cancel_import(&mut self, key: &WorktreeKey, cx: &mut Context<Self>) {
        if let Some(active) = self.imports.get_mut(key) {
            // Cooperative cancellation: producer sees the flag and closes the stream without
            // `Finish`, letting the driver cleanly roll back (and drop MySQL new tables).
            active.cancel.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    pub(crate) fn dismiss_import_toast(&mut self, key: &WorktreeKey, cx: &mut Context<Self>) {
        if self.imports.get(key).is_some_and(|a| !a.state.running()) {
            self.imports.remove(key);
            cx.notify();
        }
    }

    pub(crate) fn retry_failed_import(
        &mut self,
        key: WorktreeKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let retry = match self.imports.get(&key) {
            Some(ActiveImport {
                state: ImportWorktreeState::Failed { retry: Some(r), .. },
                ..
            }) => r.clone(),
            _ => return,
        };
        self.imports.remove(&key);
        match retry {
            ImportRetry::Data(model) => {
                let init = model.existing_table.clone();
                self.open_import_data_modal(key, *model, init, true, window, cx);
            }
            ImportRetry::Sql(model) => {
                self.open_import_sql_modal(key, *model, window, cx);
            }
        }
    }

    pub(crate) fn save_failed_import_artifact(
        &mut self,
        key: WorktreeKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((suggested, artifact)) = self
            .imports
            .get(&key)
            .and_then(|a| a.state.failed_artifact())
        else {
            return;
        };
        let dir = self
            .ui_prefs
            .import_save_dir
            .clone()
            .or_else(|| self.ui_prefs.export_dir.clone())
            .or_else(dirs::download_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let rx = cx.prompt_for_new_path(&dir, Some(&suggested));
        let runtime = self.services.runtime.clone();

        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(dest))) = rx.await else {
                return;
            };
            let save_dest = dest.clone();
            let saved = runtime
                .spawn_blocking(move || match artifact {
                    FailedArtifact::RowsCsv(f) => f.save_to(&save_dest),
                    FailedArtifact::SqlLog(l) => l.save_to(&save_dest),
                })
                .await;
            if let Ok(Ok(())) = saved {
                let parent = dest.parent().map(PathBuf::from);
                let _ = this.update(cx, |shell, cx| {
                    if let Some(p) = parent {
                        shell.ui_prefs.import_save_dir = Some(p.clone());
                        save_ui_prefs(cx, move |prefs| prefs.import_save_dir = Some(p));
                    }
                    cx.reveal_path(&dest);
                });
            }
        })
        .detach();
    }

    fn sync_mcp_workspace_connections(&mut self, cx: &mut Context<Self>) {
        let conns: Vec<ConnectionConfig> = match &self.connections {
            Loadable::Ready(list) => list.clone(),
            _ => Vec::new(),
        };
        if let Ok(bridge) = &self.services.bridge {
            bridge.handle.set_workspace_connections(
                conns.iter().map(workspace_connection_info).collect(),
            );
        }
        self.sync_mcp_dialog_view(cx);
    }

    fn sync_mcp_config(&self) {
        if let Ok(bridge) = &self.services.bridge {
            bridge.handle.set_mcp_config(
                self.ui_prefs.mcp.enabled,
                self.mcp_token.clone(),
                self.ui_prefs.mcp.disabled_set(),
            );
            bridge
                .handle
                .set_agent_cross_connection(self.ui_prefs.mcp.agent_cross_connection);
        }
    }

    fn set_agent_cross_connection(&mut self, on: bool, cx: &mut Context<Self>) {
        self.ui_prefs.mcp.agent_cross_connection = on;
        save_ui_prefs(cx, move |p| p.mcp.agent_cross_connection = on);
        self.sync_mcp_config();
        self.sync_mcp_dialog_view(cx);
    }

    fn build_mcp_section_props(&mut self) -> McpSectionProps {
        if self.ui_prefs.mcp.enabled && self.mcp_token.is_none() {
            match load_or_create_mcp_token(&self.services.data_dir) {
                Ok(tok) => {
                    self.mcp_token = Some(tok);
                    self.mcp_token_error = None;
                    self.sync_mcp_config();
                }
                Err(err) => self.mcp_token_error = Some(err),
            }
        }
        let connections = match &self.connections {
            Loadable::Ready(list) => list.clone(),
            _ => Vec::new(),
        };
        let cli_path = self
            .services
            .cli_bin_dir
            .join(format!("manta{}", std::env::consts::EXE_SUFFIX));
        let connected_ids = connections
            .iter()
            .filter(|c| self.services.manager.is_connected(&c.id))
            .map(|c| c.id.clone())
            .collect();
        McpSectionProps {
            enabled: self.ui_prefs.mcp.enabled,
            bridge_error: self.services.bridge.as_ref().err().cloned(),
            socket_path: self
                .services
                .bridge
                .as_ref()
                .ok()
                .map(|b| b.handle.socket_path().to_string_lossy().into_owned()),
            cli_present: manta_cli_present(&self.services.cli_bin_dir),
            cli_path,
            token: self.mcp_token.clone(),
            token_error: self.mcp_token_error.clone(),
            connections,
            disabled_connections: self.ui_prefs.mcp.disabled_connections.clone(),
            agent_cross_connection: self.ui_prefs.mcp.agent_cross_connection,
            connected_ids,
        }
    }

    fn sync_mcp_dialog_view(&mut self, cx: &mut Context<Self>) {
        if self.settings_page.is_none() {
            return;
        }
        let props = self.build_mcp_section_props();
        if let Some((page, _)) = &self.settings_page {
            page.update(cx, |p, cx| p.sync_mcp(props, cx));
        }
    }

    pub(crate) fn open_mcp_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_route(
            SettingsRoute::section(SettingsSection::Mcp),
            window,
            cx,
        );
    }

    pub(crate) fn open_settings_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_route(
            SettingsRoute::section(SettingsSection::Appearance),
            window,
            cx,
        );
    }

    pub(crate) fn open_settings_route(
        &mut self,
        route: SettingsRoute,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(page) = self.settings_page.as_ref().map(|(p, _)| p.clone()) {
            page.update(cx, |p, cx| p.navigate(route, window, cx));
            page.update(cx, |p, cx| p.focus_initial(window, cx));
            cx.notify();
            return;
        }
        if self.has_modal_open(cx) {
            return;
        }
        if self.palette.open {
            self.close_palette(window, cx);
        }
        if self.plus_menu.open {
            self.set_plus_menu_open(false, window, cx);
        }
        self.usage_popover_open = false;
        self.usage_popover_provider = None;
        self.dismiss_explorer_popovers();

        let prefs = current_ui_prefs(cx);
        let paths = SettingsPaths {
            ui_prefs: default_ui_prefs_path(),
            themes_dir: themes_dir(cx),
            table_prefs: default_table_prefs_path(),
            history_db: self.services.data_dir.join("history.db"),
            data_dir: self.services.data_dir.clone(),
        };
        let detected = self
            .services
            .agent_cache
            .read()
            .map(|c| c.detected.clone())
            .unwrap_or_default();
        let mcp_props = self.build_mcp_section_props();
        let usage_snapshot = self.usage_store.clone();
        let page = cx.new(|cx| {
            SettingsPage::new(
                &prefs,
                paths,
                route,
                detected,
                usage_snapshot,
                mcp_props,
                window,
                cx,
            )
        });
        let sub = cx.subscribe_in(&page, window, |shell, _, ev: &SettingsEvent, window, cx| {
            shell.handle_settings_event(ev, window, cx);
        });
        self.settings_restore_focus = window.focused(cx);
        page.update(cx, |p, cx| p.focus_initial(window, cx));
        self.settings_page = Some((page, sub));
        self.sync_update_status_to_settings(cx);
        self.sync_login_to_settings(None, cx);
        cx.notify();
    }

    fn close_settings_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_page.take().is_some() {
            clear_preview_theme(window, cx);
            let restore = self
                .settings_restore_focus
                .take()
                .unwrap_or_else(|| self.focus.clone());
            restore.focus(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn set_usage_popover_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.usage_popover_open = open;
        if !open {
            self.usage_popover_provider = None;
        }
        cx.notify();
    }

    pub(crate) fn toggle_usage_display_mode(&mut self, cx: &mut Context<Self>) {
        self.ui_prefs.ai_usage.display_mode = self.ui_prefs.ai_usage.display_mode.toggle();
        let updated = self.ui_prefs.ai_usage;
        save_ui_prefs(cx, move |prefs| prefs.ai_usage = updated);
        if let Some((page, _)) = &self.settings_page {
            page.update(cx, |p, cx| p.sync_usage_prefs(updated, cx));
        }
        cx.notify();
    }

    pub(crate) fn set_usage_popover_density(
        &mut self,
        density: UsagePopoverDensity,
        cx: &mut Context<Self>,
    ) {
        self.ui_prefs.ai_usage.popover_density = density;
        let updated = self.ui_prefs.ai_usage;
        save_ui_prefs(cx, move |prefs| prefs.ai_usage = updated);
        if let Some((page, _)) = &self.settings_page {
            page.update(cx, |p, cx| p.sync_usage_prefs(updated, cx));
        }
        cx.notify();
    }

    pub(crate) fn usage_tracked_providers(&self) -> Vec<BuiltInAgent> {
        let detected = self
            .services
            .agent_cache
            .read()
            .map(|c| c.detected.clone())
            .unwrap_or_default();
        let mut out: Vec<BuiltInAgent> = BuiltInAgent::ALL
            .into_iter()
            .filter(|a| {
                matches!(
                    a,
                    BuiltInAgent::ClaudeCode | BuiltInAgent::Antigravity | BuiltInAgent::Codex
                ) && detected.get(a).and_then(Option::as_ref).is_some()
            })
            .collect();
        if out.is_empty() {
            out.extend([
                BuiltInAgent::ClaudeCode,
                BuiltInAgent::Antigravity,
                BuiltInAgent::Codex,
            ]);
        }
        out
    }

    fn start_usage_polling(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Run full login-shell PATH detection first so CLI tools installed in ~/.local/bin or
        // ~/.gemini/antigravity-cli/bin are detected before the initial usage poll fires.
        self.rescan_ai_agents_in_background(true, window, cx);
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(300))
                    .await;
                let ok = this
                    .update_in(cx, |shell, window, cx| {
                        shell.refresh_ai_usage(window, cx);
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        }));
    }

    /// Detects the install kind at launch, checks for updates 5 s later, then every 6 h.
    /// Release installs only, and only in the window holding the workspace lock.
    fn start_update_checks(&mut self, cx: &mut Context<Self>) {
        #[cfg(debug_assertions)]
        if fake_updates() {
            self.update.checked(Ok(Some(fake_update_manifest())), false);
            self.sync_update_status_to_settings(cx);
            return;
        }
        // A skipped session also skips `cleanup_after_update`, so `*.old` stays for recovery.
        // A second window (no workspace lock) neither checks nor restarts.
        if !is_release_build()
            || SKIP_THIS_SESSION.load(Ordering::Relaxed)
            || self.services.workspace.is_err()
        {
            self.update.disabled = true;
            self.sync_update_status_to_settings(cx);
            return;
        }
        self.update_detecting = true;
        self._tasks.push(cx.spawn(async move |this, cx| {
            // Detection may spawn package-manager probes on Linux: keep it off the UI thread.
            let kind = cx
                .background_executor()
                .spawn(async { manta_app::update::install::detect() })
                .await;
            // The old copy of a swapped-in update is kept until the next start.
            if let Some(root) = update_stage_root(&kind).map(std::path::Path::to_path_buf) {
                cx.background_executor()
                    .spawn(async move { cleanup_after_update(&root) })
                    .detach();
            } else if matches!(kind, InstallKind::WindowsInstaller { .. }) {
                // Nothing is prepared yet at startup, so an old setup can go.
                cx.background_executor().spawn(async { cleanup_downloads() }).detach();
            }
            // First run on an rc build saves Beta; afterwards the saved channel wins.
            let ok = this
                .update(cx, |shell, cx| {
                    shell.update_detecting = false;
                    shell.update_kind = kind;
                    // Source, or a system package of an unknown manager: nothing to apply.
                    if asset_key(std::env::consts::OS, std::env::consts::ARCH, &shell.update_kind)
                        .is_none()
                    {
                        shell.update.disabled = true;
                        shell.sync_update_status_to_settings(cx);
                        cx.notify();
                        return false;
                    }
                    let (channel, save) =
                        effective_channel(current_ui_prefs(cx).updates.channel, VERSION);
                    if save {
                        shell.ui_prefs.updates.channel = Some(channel);
                        save_ui_prefs(cx, move |p| p.updates.channel = Some(channel));
                    }
                    shell.sync_update_status_to_settings(cx);
                    true
                })
                .unwrap_or(false);
            if !ok {
                return;
            }
            cx.background_executor().timer(Duration::from_secs(5)).await;
            loop {
                let ok = this
                    .update(cx, |shell, cx| {
                        if current_ui_prefs(cx).updates.auto_check {
                            shell.check_for_updates(false, cx);
                        }
                    })
                    .is_ok();
                if !ok {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_secs(6 * 60 * 60))
                    .await;
            }
        }));
    }

    /// Pushes the checker's state into an open Settings page.
    fn sync_update_status_to_settings(&self, cx: &mut Context<Self>) {
        let Some((page, _)) = &self.settings_page else {
            return;
        };
        let u = &self.update;
        let available = match &u.phase {
            Phase::Available(m)
            | Phase::Downloading { m, .. }
            | Phase::Ready { m, .. }
            | Phase::Manual { m, .. }
            | Phase::Blocked { m, .. }
            | Phase::Error { m: Some(m), .. } => Some(m.version.as_str()),
            _ => None,
        };
        let last = u.last_checked.map(|t| t.format("%H:%M").to_string());
        let status = UpdateStatusLine {
            disabled: u.disabled,
            checking: u.phase == Phase::Checking || self.update_detecting,
            text: if self.update_detecting {
                tr("Checking…").to_string()
            } else {
                status_text(u.disabled, u.last_error.as_deref(), last.as_deref(), available)
            },
        };
        page.update(cx, |p, cx| p.sync_update_status(status, cx));
    }

    /// Looks for a newer release off the UI thread. `manual` (Check now) surfaces errors.
    pub fn check_for_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        #[cfg(debug_assertions)]
        if fake_updates() {
            self.update.checked(Ok(Some(fake_update_manifest())), manual);
            self.sync_update_status_to_settings(cx);
            cx.notify();
            return;
        }
        // `Source` also covers the first seconds, before detection has finished.
        if self.update.disabled
            || self.update_kind == InstallKind::Source
            || self.update.phase == Phase::Checking
        {
            return;
        }
        // Before any check has landed, a verified stage on disk is offered as Ready.
        let reuse_stage = self.update.phase == Phase::Idle;
        if matches!(
            self.update.phase,
            Phase::Idle | Phase::UpToDate | Phase::Error { m: None, .. }
        ) {
            self.update.phase = Phase::Checking;
            self.sync_update_status_to_settings(cx);
            cx.notify();
        }
        let kind = self.update_kind.clone();
        let channel = effective_channel(current_ui_prefs(cx).updates.channel, VERSION).0;
        let job = cx.background_executor().spawn(async move {
            let offer = find_offer(channel, VERSION);
            let staged = match &offer {
                Ok(Some(m))
                    if reuse_stage
                        && update_stage_root(&kind)
                            .and_then(|root| staged_version(root, &kind))
                            .as_deref()
                            == Some(m.version.as_str()) =>
                {
                    // The stage matches, so this skips the download.
                    prepare(&kind, m, &AtomicU64::new(0)).ok()
                }
                _ => None,
            };
            (offer, staged)
        });
        cx.spawn(async move |this, cx| {
            let (offer, staged) = job.await;
            this.update(cx, |shell, cx| {
                shell.update.checked(offer, manual);
                if let (Some(prepared), Phase::Available(m)) = (staged, &shell.update.phase) {
                    shell.update.phase = Phase::Ready {
                        m: m.clone(),
                        prepared,
                    };
                }
                shell.sync_update_status_to_settings(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Downloads (and stages) the offered update, with progress copied in every 250 ms.
    fn start_update_download(&mut self, cx: &mut Context<Self>) {
        let m = match &self.update.phase {
            Phase::Available(m) | Phase::Error { m: Some(m), .. } => m.clone(),
            _ => return,
        };
        #[cfg(debug_assertions)]
        let fake = fake_updates();
        #[cfg(not(debug_assertions))]
        let fake = false;
        let total = if fake {
            100
        } else {
            asset_key(std::env::consts::OS, std::env::consts::ARCH, &self.update_kind)
                .and_then(|key| m.assets.get(key))
                .map_or(0, |a| a.size)
        };
        self.update.phase = Phase::Downloading {
            m: m.clone(),
            received: 0,
            total,
        };
        cx.notify();
        let progress = Arc::new(AtomicU64::new(0));
        self.update_download_gen += 1;
        let generation = self.update_download_gen;
        let job = {
            let (kind, m, progress) = (self.update_kind.clone(), m.clone(), progress.clone());
            cx.background_executor().spawn(async move {
                if fake {
                    for _ in 0..10 {
                        std::thread::sleep(Duration::from_millis(400));
                        progress.fetch_add(10, Ordering::Relaxed);
                    }
                    return Err("fake update".to_string());
                }
                prepare(&kind, &m, &progress)
            })
        };
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let going = this
                    .update(cx, |shell, cx| match &mut shell.update.phase {
                        _ if shell.update_download_gen != generation => false,
                        Phase::Downloading { received, .. } => {
                            *received = progress.load(Ordering::Relaxed);
                            cx.notify();
                            true
                        }
                        _ => false,
                    })
                    .unwrap_or(false);
                if !going {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |shell, cx| {
                shell.update.phase = match result {
                    Ok(Prepared::Manual { file, command }) => Phase::Manual {
                        m,
                        file,
                        command,
                        copied: false,
                    },
                    Ok(prepared) => Phase::Ready { m, prepared },
                    Err(message) => {
                        // The error chip does not exist, so a minimised card comes back.
                        shell.update.hidden = false;
                        Phase::Error {
                            message,
                            m: Some(m),
                        }
                    }
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Counts this launch; when the star prompt is due, asks `gh` off the UI thread.
    fn start_star_prompt(&mut self, cx: &mut Context<Self>) {
        // A second window (no workspace lock) neither counts nor asks.
        if self.services.workspace.is_err() {
            return;
        }
        self.ui_prefs.star.record_launch();
        save_ui_prefs(cx, |p| p.star.record_launch());
        if !current_ui_prefs(cx).star.is_due() {
            return;
        }
        self._tasks.push(cx.spawn(async move |this, cx| {
            let status = cx
                .background_executor()
                .spawn(async { gh_star_status() })
                .await;
            this.update(cx, |shell, cx| {
                if let Some(gh) = shell.ui_prefs.star.check_result(status) {
                    shell.star = StarCard::Ask { gh };
                }
                save_ui_prefs(cx, move |p| {
                    p.star.check_result(status);
                });
                cx.notify();
            })
            .ok();
        }));
    }

    fn finish_star_prompt(&mut self, cx: &mut Context<Self>) {
        self.ui_prefs.star.finish();
        save_ui_prefs(cx, |p| p.star.finish());
    }

    /// Star: through `gh` when it works, else the repo page in the browser.
    pub(crate) fn star_card_star(&mut self, cx: &mut Context<Self>) {
        let StarCard::Ask { gh } = self.star else {
            return;
        };
        self.finish_star_prompt(cx);
        if !gh {
            cx.open_url(REPO_URL);
            self.star = StarCard::Hidden;
            cx.notify();
            return;
        }
        // Hidden while `gh` runs, so a second click cannot star twice.
        self.star = StarCard::Hidden;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let ok = cx.background_executor().spawn(async { gh_star() }).await;
            let shown = this
                .update(cx, |shell, cx| {
                    if ok {
                        shell.star = StarCard::Thanks;
                    } else {
                        cx.open_url(REPO_URL);
                    }
                    cx.notify();
                    ok
                })
                .unwrap_or(false);
            if !shown {
                return;
            }
            cx.background_executor().timer(Duration::from_secs(3)).await;
            this.update(cx, |shell, cx| {
                shell.star = StarCard::Hidden;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Later or ×: ask again after `LATER_GAP` more launches.
    pub(crate) fn star_card_later(&mut self, cx: &mut Context<Self>) {
        self.ui_prefs.star.later();
        save_ui_prefs(cx, |p| p.star.later());
        self.star = StarCard::Hidden;
        cx.notify();
    }

    pub(crate) fn star_card_never(&mut self, cx: &mut Context<Self>) {
        self.finish_star_prompt(cx);
        self.star = StarCard::Hidden;
        cx.notify();
    }

    /// × (or – while downloading): the status-bar chip takes over; × on an error clears it.
    pub(crate) fn hide_update_card(&mut self, cx: &mut Context<Self>) {
        self.update.dismiss();
        cx.notify();
    }

    pub(crate) fn show_update_card(&mut self, cx: &mut Context<Self>) {
        self.update.hidden = false;
        cx.notify();
    }

    fn copy_update_command(&mut self, cx: &mut Context<Self>) {
        if let Phase::Manual {
            command: Some(command),
            copied,
            ..
        } = &mut self.update.phase
        {
            cx.write_to_clipboard(ClipboardItem::new_string(command.clone()));
            *copied = true;
            cx.notify();
        }
    }

    /// The update card's one primary button, per phase.
    pub(crate) fn update_card_primary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.update.phase {
            Phase::Available(_) | Phase::Error { m: Some(_), .. } => {
                self.start_update_download(cx)
            }
            Phase::Error { m: None, .. } => self.check_for_updates(true, cx),
            Phase::Ready { .. } | Phase::Blocked { .. } => self.restart_to_update(window, cx),
            Phase::Manual { command: Some(_), .. } => self.copy_update_command(cx),
            Phase::Manual { file, .. } => cx.open_with_system(file),
            Phase::Idle | Phase::Checking | Phase::UpToDate | Phase::Downloading { .. } => {}
        }
    }

    /// What a restart would stop, as count phrases (`"2 agents are working"`).
    fn busy_reasons(&self, cx: &App) -> Vec<String> {
        let working = self
            .agents
            .values()
            .filter(|a| a.exit.is_none() && a.tracker.state() == AgentState::Working)
            .count();
        // The status bar's "needs you" count.
        let outside: HashSet<&str> = self
            .state
            .ordered_cards()
            .into_iter()
            .filter(|r| {
                r.state == ApprovalState::Pending
                    && !self.agents.contains_key(&r.request.agent_session_id)
            })
            .map(|r| r.request.agent_session_id.as_str())
            .collect();
        let waiting = outside.len()
            + self
                .agents
                .values()
                .filter(|a| a.tracker.state() == AgentState::NeedsYou)
                .count();
        let query = self
            .queries
            .values()
            .any(|(q, _)| q.read(cx).is_running())
            .then(|| tr("a query is running").to_string());
        [
            match working {
                0 => None,
                1 => Some(tr("1 agent is working").to_string()),
                n => Some(trf!("{n} agents are working", n = n)),
            },
            query,
            match waiting {
                0 => None,
                1 => Some(tr("1 approval is waiting").to_string()),
                n => Some(trf!("{n} approvals are waiting", n = n)),
            },
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// Restart to Update (and Try Again when blocked): asks first while work is running.
    pub fn restart_to_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.update_restarting {
            return;
        }
        let reasons = self.busy_reasons(cx);
        if reasons.is_empty() {
            return self.do_restart_to_update(cx);
        }
        if self.update_restart_confirm.is_some() {
            return;
        }
        let keep_focus = cx.focus_handle();
        keep_focus.focus(window, cx);
        self.update_restart_confirm = Some(UpdateRestartConfirm {
            reasons,
            focus: cx.focus_handle(),
            keep_focus,
        });
        cx.notify();
    }

    pub(crate) fn cancel_update_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.update_restart_confirm.take().is_some() {
            self.focus.focus(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn confirm_update_restart(&mut self, cx: &mut Context<Self>) {
        if self.update_restart_confirm.take().is_some() {
            self.do_restart_to_update(cx);
        }
    }

    /// Saves the workspace, stops running agents and terminals, then installs and quits.
    /// Stopped tabs go asleep: saved, so they resume on the next launch, and woken again
    /// if the install fails.
    fn do_restart_to_update(&mut self, cx: &mut Context<Self>) {
        if self.update_restarting {
            return;
        }
        let (Phase::Ready { m, prepared } | Phase::Blocked { m, prepared }) = &self.update.phase
        else {
            return;
        };
        let (m, prepared) = (m.clone(), prepared.clone());
        self.update_restarting = true;
        self.save_workspace_now();
        let running: Vec<String> = self
            .agents
            .iter()
            .filter(|(_, a)| a.exit.is_none())
            .map(|(session, _)| session.clone())
            .collect();
        for session in running {
            if let Some(agent) = self.agents.remove(&session) {
                self.asleep.insert(
                    (agent.worktree.clone(), agent.tab),
                    Wake::Agent(agent.record.clone()),
                );
                self.revoke(agent.token.clone());
                drop(agent); // Kills the PTY, after the revoke was queued.
            }
        }
        let running: Vec<(WorktreeKey, TabId)> = self
            .cli_tabs
            .iter()
            .filter(|(_, c)| c.exit.is_none())
            .map(|(slot, _)| slot.clone())
            .collect();
        for slot in running {
            self.cli_tabs.remove(&slot);
            self.asleep.insert(slot, Wake::Cli);
        }
        cx.notify();
        // The dropped terminals are released once this update returns; install after that,
        // so their processes no longer hold the install folder.
        cx.spawn(async move |this, cx| {
            this.update(cx, |shell, cx| {
                // Blocking but fast (a rename and a spawn), right before quitting.
                match install_now(&prepared, &m.version) {
                    Ok(()) => {
                        shell.update.phase = Phase::Idle;
                        cx.quit();
                    }
                    Err(e) if e == "in use" => {
                        shell.update_restarting = false;
                        shell.update.phase = Phase::Blocked { m, prepared };
                    }
                    Err(message) => {
                        shell.update_restarting = false;
                        shell.update.phase = Phase::Error {
                            message,
                            m: Some(m),
                        };
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn refresh_ai_usage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.usage_store.refreshing {
            return;
        }
        self.usage_store.refreshing = true;
        if let Some((page, _)) = &self.settings_page {
            let snap = self.usage_store.clone();
            page.update(cx, |p, cx| p.sync_usage_store(snap, cx));
        }
        cx.notify();

        let providers = self.usage_tracked_providers();
        let managed = self.ui_prefs.ai_agents.managed_accounts.clone();
        let data_dir = self.services.data_dir.clone();
        let detected = self
            .services
            .agent_cache
            .read()
            .map(|c| c.detected.clone())
            .unwrap_or_default();

        let job = self.services.runtime.spawn_blocking(move || {
            let now = now_unix_secs();
            let user_home = current_user_home();
            let mut snaps = Vec::new();
            let mut emails = Vec::new();
            for provider in providers {
                let bin = detected.get(&provider).and_then(Option::as_ref).cloned();
                let accounts =
                    resolve_provider_accounts(provider, &managed, &data_dir, user_home.as_deref());
                for acct in accounts {
                    if let (false, Some(email)) = (acct.is_system, acct.email.clone()) {
                        emails.push((provider, acct.id.clone(), email));
                    }
                    let iso_env = resolve_account_env(&data_dir, provider, &acct.id);
                    snaps.push(collect_account_usage(
                        provider,
                        &acct.id,
                        acct.home_dir.as_deref(),
                        bin.as_deref(),
                        &iso_env,
                        Some(&data_dir),
                        now,
                    ));
                }
            }
            (snaps, now, emails)
        });

        let started = std::time::Instant::now();
        cx.spawn_in(window, async move |this, cx| {
            let Ok((snaps, now, emails)) = job.await else {
                this.update(cx, |shell, cx| {
                    shell.usage_store.refreshing = false;
                    if let Some((page, _)) = &shell.settings_page {
                        let snap = shell.usage_store.clone();
                        page.update(cx, |p, cx| p.sync_usage_store(snap, cx));
                    }
                    cx.notify();
                })
                .ok();
                return;
            };
            // Ensure the spinning sync icon stays visibly animated for at least 350ms even on
            // instant local JSONL refreshes.
            let min_spin = Duration::from_millis(350);
            if let Some(remaining) = min_spin.checked_sub(started.elapsed()) {
                cx.background_executor().timer(remaining).await;
            }
            this.update(cx, |shell, cx| {
                shell.usage_store.replace_all(snaps, now);
                // A newly added account takes its email as its name once it has signed in.
                if shell.ui_prefs.ai_agents.name_unnamed_accounts(&emails) {
                    let updated = shell.ui_prefs.ai_agents.clone();
                    save_ui_prefs(cx, move |prefs| prefs.ai_agents = updated);
                    if let Some((page, _)) = &shell.settings_page {
                        let synced = shell.ui_prefs.ai_agents.clone();
                        page.update(cx, |p, cx| p.sync_ai_agents(synced, cx));
                    }
                }
                if let Some((page, _)) = &shell.settings_page {
                    let snap = shell.usage_store.clone();
                    page.update(cx, |p, cx| p.sync_usage_store(snap, cx));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn switch_ai_account(
        &mut self,
        provider: BuiltInAgent,
        account_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ui_prefs
            .ai_agents
            .set_active_account(provider, account_id);
        let updated = self.ui_prefs.ai_agents.clone();
        save_ui_prefs(cx, move |prefs| prefs.ai_agents = updated);
        if let Some((page, _)) = &self.settings_page {
            let synced = self.ui_prefs.ai_agents.clone();
            page.update(cx, |p, cx| p.sync_ai_agents(synced, cx));
        }
        self.refresh_ai_usage(window, cx);
        cx.notify();
    }

    fn add_ai_account(
        &mut self,
        provider: BuiltInAgent,
        label: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut id = sanitize_account_id(&label);
        while self
            .ui_prefs
            .ai_agents
            .managed_accounts
            .iter()
            .any(|a| a.provider == provider && a.id == id)
        {
            id = format!("{id}-{}", &uuid::Uuid::new_v4().simple().to_string()[..4]);
        }
        if let Err(err) = create_managed_account_dir(&self.services.data_dir, provider, &id) {
            self.agent_error = Some(trf!("Could not create account directory: {err}", err = err));
            cx.notify();
            return;
        }
        let created_at_ms = (now_unix_secs().max(0) as u64) * 1000;
        self.ui_prefs.ai_agents.add_managed_account(ManagedAccount {
            id: id.clone(),
            provider,
            label,
            created_at_ms,
        });
        self.ui_prefs
            .ai_agents
            .set_active_account(provider, id.clone());
        let updated = self.ui_prefs.ai_agents.clone();
        save_ui_prefs(cx, move |prefs| prefs.ai_agents = updated);
        if let Some((page, _)) = &self.settings_page {
            let synced = self.ui_prefs.ai_agents.clone();
            page.update(cx, |p, cx| p.sync_ai_agents(synced, cx));
        }
        self.launch_account_login(provider, id, window, cx);
    }

    /// Signs `account_id` in without a terminal when its CLI can (Claude Code, Codex): the CLI
    /// runs hidden, Manta opens the link it produces, and a new account is listed only once
    /// signed in. Returns `false` when the provider needs the terminal sign-in instead.
    fn start_account_login(
        &mut self,
        provider: BuiltInAgent,
        account_id: String,
        is_new: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let bin = self
            .ui_prefs
            .ai_agents
            .builtin_override(provider)
            .binary_path
            .or_else(|| {
                let cache = self.services.agent_cache.read().ok()?;
                cache.path_for(provider).cloned()
            });
        let data_dir = self.services.data_dir.clone();
        let dir = if is_new {
            create_managed_account_dir(&data_dir, provider, &account_id)
        } else {
            managed_account_dir(&data_dir, provider, &account_id)
        };
        let (Some(bin), Ok(dir)) = (bin, dir) else {
            return false;
        };
        let Some(command) = login_command(provider, &bin, &dir) else {
            return false;
        };
        if let Some((_, run)) = self.account_login.take() {
            run.cancel();
        }
        let run = match LoginRun::start(command) {
            Ok(run) => run,
            Err(err) => {
                if is_new {
                    let _ = remove_managed_account_dir(&data_dir, provider, &account_id);
                }
                self.sync_login_to_settings(Some((provider, trf!("Could not start sign-in: {err}", err = err))), cx);
                return true;
            }
        };
        let view = LoginView { provider, account_id, is_new, link: None };
        self.account_login = Some((view, run.clone()));
        self.sync_login_to_settings(None, cx);

        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let link = run.link();
                let outcome = run.outcome();
                let alive = this
                    .update_in(cx, |shell, window, cx| {
                        // A newer sign-in replaced this one.
                        let Some((view, current)) = &mut shell.account_login else {
                            return false;
                        };
                        if !current.same(&run) {
                            return false;
                        }
                        if view.link.is_none() && link.is_some() {
                            view.link = link.clone();
                            if let Some(link) = link.as_ref().filter(|_| run.opens_link()) {
                                cx.open_url(link);
                            }
                            shell.sync_login_to_settings(None, cx);
                        }
                        if let Some(outcome) = outcome.clone() {
                            shell.finish_account_login(outcome, window, cx);
                            return false;
                        }
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
        true
    }

    /// Lists, names or drops the account once its sign-in has ended.
    fn finish_account_login(
        &mut self,
        outcome: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((view, _)) = self.account_login.take() else {
            return;
        };
        let (provider, id) = (view.provider, view.account_id.clone());
        let data_dir = self.services.data_dir.clone();
        let result = outcome.and_then(|()| {
            let dir = managed_account_dir(&data_dir, provider, &id).map_err(|e| e.to_string())?;
            let email = read_local_account_metadata(provider, Some(&dir), false, None)
                .email
                .ok_or(tr("Signed in, but Manta could not read the account's email."))?;
            let user_home = current_user_home();
            let taken = resolve_provider_accounts(
                provider,
                &self.ui_prefs.ai_agents.managed_accounts,
                &data_dir,
                user_home.as_deref(),
            )
            .into_iter()
            .any(|a| a.id != id && a.email.as_deref() == Some(email.as_str()));
            if taken {
                return Err(if view.is_new {
                    tr("This account is already added.").to_string()
                } else {
                    trf!("You signed in as {email}, which another account already uses.", email = email)
                });
            }
            Ok(email)
        });
        let error = match result {
            Ok(email) => {
                let prefs = &mut self.ui_prefs.ai_agents;
                if view.is_new {
                    prefs.add_managed_account(ManagedAccount {
                        id: id.clone(),
                        provider,
                        label: email,
                        created_at_ms: (now_unix_secs().max(0) as u64) * 1000,
                    });
                    prefs.set_active_account(provider, id);
                } else {
                    prefs.name_unnamed_accounts(&[(provider, id, email)]);
                }
                let updated = prefs.clone();
                save_ui_prefs(cx, move |p| p.ai_agents = updated);
                if let Some((page, _)) = &self.settings_page {
                    let synced = self.ui_prefs.ai_agents.clone();
                    page.update(cx, |p, cx| p.sync_ai_agents(synced, cx));
                }
                self.refresh_ai_usage(window, cx);
                None
            }
            Err(err) => {
                if view.is_new {
                    let _ = remove_managed_account_dir(&data_dir, provider, &id);
                }
                (err != tr(LOGIN_CANCELLED)).then_some((provider, err))
            }
        };
        self.sync_login_to_settings(error, cx);
        cx.notify();
    }

    fn sync_login_to_settings(&self, error: Option<(BuiltInAgent, String)>, cx: &mut Context<Self>) {
        if let Some((page, _)) = &self.settings_page {
            let view = self.account_login.as_ref().map(|(v, _)| v.clone());
            page.update(cx, |p, cx| p.sync_account_login(view, error, cx));
        }
    }

    fn remove_ai_account(
        &mut self,
        provider: BuiltInAgent,
        account_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = remove_managed_account_dir(&self.services.data_dir, provider, &account_id)
        {
            self.agent_error = Some(trf!("Could not remove account directory: {err}", err = err));
            cx.notify();
            return;
        }
        self.ui_prefs
            .ai_agents
            .remove_managed_account(provider, &account_id);
        let updated = self.ui_prefs.ai_agents.clone();
        save_ui_prefs(cx, move |prefs| prefs.ai_agents = updated);
        if let Some((page, _)) = &self.settings_page {
            let synced = self.ui_prefs.ai_agents.clone();
            page.update(cx, |p, cx| p.sync_ai_agents(synced, cx));
        }
        self.refresh_ai_usage(window, cx);
        cx.notify();
    }

    fn launch_account_login(
        &mut self,
        provider: BuiltInAgent,
        account_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ui_prefs
            .ai_agents
            .set_active_account(provider, account_id);
        let updated = self.ui_prefs.ai_agents.clone();
        save_ui_prefs(cx, move |prefs| prefs.ai_agents = updated);
        self.close_settings_page(window, cx);
        if self.state.active_worktree_key().is_some() {
            self.launch_agent(AgentId::BuiltIn(provider), None, window, cx);
        } else {
            self.agent_error = Some(trf!("Open a connection first to launch {agent} and complete sign-in.", agent = provider.display_name()));
            cx.notify();
        }
    }

    fn handle_settings_event(
        &mut self,
        ev: &SettingsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            SettingsEvent::SetLanguage(choice) => {
                set_language_pref(*choice, cx);
                self.ui_prefs.language = *choice;
            }
            SettingsEvent::SetTheme(pref) => {
                self.ui_prefs.theme = *pref;
                set_theme_pref(*pref, window, cx);
            }
            SettingsEvent::SetThemeSelection { id, kind } => {
                set_theme_selection(id, *kind, window, cx);
                self.ui_prefs = current_ui_prefs(cx);
                cx.notify();
            }
            SettingsEvent::SetUiScale(scale) => {
                self.apply_ui_scale(*scale, window, cx);
            }
            SettingsEvent::SetMonoFontSize(size) => {
                set_mono_font_size(*size, window, cx);
                self.ui_prefs = current_ui_prefs(cx);
                cx.notify();
            }
            SettingsEvent::ThemeCatalogChanged => {
                self.ui_prefs = current_ui_prefs(cx);
                cx.notify();
            }
            SettingsEvent::SetGridDensity(density) => {
                if self.ui_prefs.grid_density != *density {
                    self.ui_prefs.grid_density = *density;
                    let d: GridDensity = *density;
                    save_ui_prefs(cx, move |prefs| prefs.grid_density = d);
                    cx.refresh_windows();
                    cx.notify();
                }
            }
            SettingsEvent::SetDefaultPageSize(page_size) => {
                if self.ui_prefs.default_page_size != *page_size {
                    self.ui_prefs.default_page_size = *page_size;
                    let ps: PageSize = *page_size;
                    save_ui_prefs(cx, move |prefs| prefs.default_page_size = ps);
                    cx.notify();
                }
            }
            SettingsEvent::SetQueryRowLimit(limit) => {
                if self.ui_prefs.query_row_limit != *limit {
                    self.ui_prefs.query_row_limit = *limit;
                    let l = *limit;
                    save_ui_prefs(cx, move |prefs| prefs.query_row_limit = l);
                    cx.notify();
                }
            }
            SettingsEvent::SetHistoryPaused(paused) => {
                let p = *paused;
                self.ui_prefs.history_paused = p;
                self.run_history.update(cx, |rh, cx| rh.set_paused(p, cx));
                cx.notify();
            }
            SettingsEvent::SetHistoryRetentionDays(days) => {
                let d: HistoryRetentionDays = *days;
                self.ui_prefs.history_retention_days = d;
                self.run_history.update(cx, |rh, cx| rh.set_retention_days(d, cx));
                save_ui_prefs(cx, move |prefs| prefs.history_retention_days = d);
                cx.notify();
            }
            SettingsEvent::ResetAllColumnLayouts => {
                self.services.table_prefs.reset_all_column_layouts();
                for (view, _) in self.tables.values() {
                    view.update(cx, |tv, cx| tv.reload_column_prefs(cx));
                }
                cx.notify();
            }
            SettingsEvent::UpdateAiAgents(ai_prefs) => {
                let updated = ai_prefs.clone();
                self.ui_prefs.ai_agents = updated.clone();
                let to_save = updated.clone();
                save_ui_prefs(cx, move |prefs| prefs.ai_agents = to_save);
                self.rescan_ai_agents_in_background(false, window, cx);
                cx.notify();
            }
            SettingsEvent::RescanAiAgents => {
                self.rescan_ai_agents_in_background(true, window, cx);
            }
            SettingsEvent::SetUsagePrefs(usage_prefs) => {
                let u: AiUsagePrefs = *usage_prefs;
                self.ui_prefs.ai_usage = u;
                save_ui_prefs(cx, move |prefs| prefs.ai_usage = u);
                cx.notify();
            }
            SettingsEvent::RefreshUsage => {
                self.refresh_ai_usage(window, cx);
            }
            SettingsEvent::SwitchAccount {
                provider,
                account_id,
            } => {
                self.switch_ai_account(*provider, account_id.clone(), window, cx);
            }
            SettingsEvent::AddAccount { provider, label } => {
                let id = sanitize_account_id(label);
                if !self.start_account_login(*provider, id, true, window, cx) {
                    self.add_ai_account(*provider, label.clone(), window, cx);
                }
            }
            SettingsEvent::LaunchAccountLogin {
                provider,
                account_id,
            } => {
                let background = account_id != SYSTEM_ACCOUNT_ID
                    && self.start_account_login(*provider, account_id.clone(), false, window, cx);
                if !background {
                    self.launch_account_login(*provider, account_id.clone(), window, cx);
                }
            }
            SettingsEvent::CancelAccountLogin => {
                if let Some((_, run)) = &self.account_login {
                    run.cancel();
                }
            }
            SettingsEvent::RemoveAccount {
                provider,
                account_id,
            } => {
                self.remove_ai_account(*provider, account_id.clone(), window, cx);
            }
            SettingsEvent::ToggleMcpEnabled(on) => self.set_mcp_enabled(*on, cx),
            SettingsEvent::ToggleMcpConnection(id) => self.toggle_mcp_connection(id.clone(), cx),
            SettingsEvent::ToggleAgentCrossConnection(on) => {
                self.set_agent_cross_connection(*on, cx)
            }
            SettingsEvent::RegenerateMcpToken => self.regenerate_mcp_token_now(cx),
            SettingsEvent::UpdateAutoCheck(v) => {
                let v = *v;
                self.ui_prefs.updates.auto_check = v;
                save_ui_prefs(cx, move |p| p.updates.auto_check = v);
                if v {
                    self.check_for_updates(false, cx);
                }
                cx.notify();
            }
            SettingsEvent::UpdateChannel(c) => {
                let c = *c;
                self.ui_prefs.updates.channel = Some(c);
                save_ui_prefs(cx, move |p| p.updates.channel = Some(c));
                self.check_for_updates(false, cx);
                cx.notify();
            }
            SettingsEvent::CheckForUpdates => self.check_for_updates(true, cx),
            SettingsEvent::Closed => self.close_settings_page(window, cx),
        }
    }

    fn rescan_ai_agents_in_background(
        &self,
        full_shell_probe: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cache = self.services.agent_cache.clone();
        let prefs = self.ui_prefs.ai_agents.clone();
        let job = self.services.runtime.spawn_blocking(move || {
            let next = if full_shell_probe {
                AgentBinaryCache::probe_full(&prefs)
            } else {
                let search = cache
                    .read()
                    .map(|c| c.search_env.clone())
                    .unwrap_or_else(|_| manta_core::agent_detect::AgentSearchEnv::from_process_env());
                AgentBinaryCache::scan_with_env(search, &prefs)
            };
            let detected = next.detected.clone();
            if let Ok(mut guard) = cache.write() {
                *guard = next;
            }
            detected
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(detected) = job.await else {
                return;
            };
            this.update_in(cx, |shell, window, cx| {
                if let Some((page, _)) = &shell.settings_page {
                    page.update(cx, |p, cx| p.sync_detected_agents(detected, cx));
                }
                shell.refresh_ai_usage(window, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn open_shortcuts_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal_open(cx) {
            return;
        }
        if self.palette.open {
            self.close_palette(window, cx);
        }
        if self.plus_menu.open {
            self.set_plus_menu_open(false, window, cx);
        }
        self.dismiss_explorer_popovers();

        let dialog = cx.new(|cx| ShortcutsDialog::new(window, cx));
        let sub = cx.subscribe_in(&dialog, window, |shell, _, ev: &ShortcutsDialogEvent, window, cx| {
            match ev {
                ShortcutsDialogEvent::Closed => shell.close_shortcuts_dialog(window, cx),
            }
        });
        self.shortcuts_restore_focus = window.focused(cx);
        dialog.update(cx, |d, cx| d.focus_initial(window, cx));
        self.shortcuts_dialog = Some((dialog, sub));
        cx.notify();
    }

    fn close_shortcuts_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shortcuts_dialog.take().is_some() {
            let restore = self
                .shortcuts_restore_focus
                .take()
                .unwrap_or_else(|| self.focus.clone());
            restore.focus(window, cx);
            cx.notify();
        }
    }

    fn set_mcp_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if enabled {
            match load_or_create_mcp_token(&self.services.data_dir) {
                Ok(tok) => {
                    self.mcp_token = Some(tok);
                    self.mcp_token_error = None;
                    self.ui_prefs.mcp.enabled = true;
                }
                Err(err) => {
                    self.mcp_token_error = Some(err);
                    self.ui_prefs.mcp.enabled = false;
                }
            }
        } else {
            self.ui_prefs.mcp.enabled = false;
        }
        let persisted = self.ui_prefs.mcp.enabled;
        save_ui_prefs(cx, move |prefs| prefs.mcp.enabled = persisted);
        // Disable in WorkspaceCatalog BEFORE revoking pending approvals so no concurrent
        // mutate can sneak in between revocation and config sync.
        self.sync_mcp_config();
        if !persisted && let Ok(bridge) = &self.services.bridge {
            let handle = bridge.handle.clone();
            self.services.runtime.spawn(async move {
                handle.revoke_mcp_session().await;
            });
        }
        self.sync_mcp_dialog_view(cx);
        cx.notify();
    }

    fn toggle_mcp_connection(&mut self, id: String, cx: &mut Context<Self>) {
        let now_enabled = self.ui_prefs.mcp.toggle_connection(&id);
        let disabled = self.ui_prefs.mcp.disabled_connections.clone();
        save_ui_prefs(cx, move |prefs| prefs.mcp.disabled_connections = disabled);
        self.sync_mcp_config();
        if !now_enabled
            && let Ok(bridge) = &self.services.bridge
        {
            let handle = bridge.handle.clone();
            self.services.runtime.spawn(async move {
                handle
                    .reject_mcp_connection(&id, "Connection disabled for MCP")
                    .await;
            });
        }
        self.sync_mcp_dialog_view(cx);
        cx.notify();
    }

    fn regenerate_mcp_token_now(&mut self, cx: &mut Context<Self>) {
        match regenerate_mcp_token(&self.services.data_dir) {
            Ok(tok) => {
                self.mcp_token = Some(tok);
                self.mcp_token_error = None;
                self.sync_mcp_config();
                if let Ok(bridge) = &self.services.bridge {
                    let handle = bridge.handle.clone();
                    self.services.runtime.spawn(async move {
                        handle.revoke_mcp_session().await;
                    });
                }
            }
            Err(err) => {
                self.mcp_token_error = Some(err);
            }
        }
        self.sync_mcp_dialog_view(cx);
        cx.notify();
    }

    fn refresh_tables_after_import(
        &mut self,
        key: &WorktreeKey,
        target_object: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some(wt) = self.state.worktree(key) else {
            return;
        };
        let tab_ids: Vec<TabId> = wt
            .tabs
            .iter()
            .filter_map(|t| match &t.kind {
                TabKind::Table { object, .. } | TabKind::Document { object, .. }
                    if target_object.is_none_or(|o| o.eq_ignore_ascii_case(object)) =>
                {
                    Some(t.id)
                }
                _ => None,
            })
            .collect();
        for tid in tab_ids {
            if let Some((view, _)) = self.tables.get(&(key.clone(), tid)) {
                view.update(cx, |tv, cx| tv.reload_after_import(cx));
            }
            if let Some((view, _)) = self.documents.get(&(key.clone(), tid)) {
                view.update(cx, |dv, cx| dv.reload_after_import(cx));
            }
        }
    }
    fn hoisted_view_modals(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        let mut out = Vec::new();
        let mut active_out = Vec::new();
        let Some(active_key) = self.state.active_worktree_key() else {
            return out;
        };
        let active_tab = self.state.worktree(active_key).and_then(|wt| wt.active_tab());

        for ((key, tab_id), (view, _)) in &self.tables {
            if key == active_key {
                let target = if Some(*tab_id) == active_tab {
                    &mut active_out
                } else {
                    &mut out
                };
                let tv = view.read(cx);
                if let Some(dialog) = tv.export_dialog() {
                    target.push(dialog.into_any_element());
                }
                if let Some(confirm) = tv.render_delete_commit_dialog(view, window, cx) {
                    target.push(confirm);
                }
            }
        }
        for ((key, tab_id), (view, _)) in &self.documents {
            if key == active_key {
                let target = if Some(*tab_id) == active_tab {
                    &mut active_out
                } else {
                    &mut out
                };
                let dv = view.read(cx);
                if let Some(dialog) = dv.export_dialog() {
                    target.push(dialog.into_any_element());
                }
                if let Some(insert_modal) = dv.render_insert_modal(view, window, cx) {
                    target.push(insert_modal);
                }
            }
        }
        for ((key, tab_id), (view, _)) in &self.keyvalues {
            if key == active_key
                && let Some(dialog) = view.read(cx).render_dialog(view, window, cx)
            {
                let target = if Some(*tab_id) == active_tab {
                    &mut active_out
                } else {
                    &mut out
                };
                target.push(dialog);
            }
        }
        for ((key, tab_id), (view, _)) in &self.queries {
            if key == active_key
                && let Some(dialog) = view.read(cx).export_dialog()
            {
                let target = if Some(*tab_id) == active_tab {
                    &mut active_out
                } else {
                    &mut out
                };
                target.push(dialog.into_any_element());
            }
        }
        for ((key, tab_id), (view, _)) in &self.results {
            if key == active_key
                && let Some(dialog) = view.read(cx).export_dialog()
            {
                let target = if Some(*tab_id) == active_tab {
                    &mut active_out
                } else {
                    &mut out
                };
                target.push(dialog.into_any_element());
            }
        }
        for ((key, tab_id), (view, _)) in &self.compare_syncs {
            if key == active_key
                && let Some(confirm) = view.read(cx).render_confirm_overlay(view, window, cx)
            {
                let target = if Some(*tab_id) == active_tab {
                    &mut active_out
                } else {
                    &mut out
                };
                target.push(confirm);
            }
        }
        out.extend(active_out);
        out
    }
}

/// Where a staged update for `kind` sits beside, for the kinds that swap.
fn update_stage_root(kind: &InstallKind) -> Option<&std::path::Path> {
    match kind {
        InstallKind::WindowsPortable { dir } | InstallKind::LinuxTarball { dir } => Some(dir),
        InstallKind::MacBundle { bundle } => Some(bundle),
        InstallKind::AppImage { file } => Some(file),
        _ => None,
    }
}

/// `MANTA_UPDATE_FAKE=1` (debug builds only): offer v9.9.9 without the network.
#[cfg(debug_assertions)]
fn fake_updates() -> bool {
    std::env::var("MANTA_UPDATE_FAKE").as_deref() == Ok("1")
}

#[cfg(debug_assertions)]
fn fake_update_manifest() -> manta_app::update::manifest::Manifest {
    manta_app::update::manifest::Manifest {
        version: "9.9.9".into(),
        prerelease: false,
        released: String::new(),
        key: "k1".into(),
        assets: Default::default(),
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(timer) = &self.frame_timer {
            timer.set(Some(Instant::now()));
        }
        let p = palette(cx);
        self.ensure_table_views(window, cx);
        self.ensure_document_views(window, cx);
        self.ensure_keyvalue_views(window, cx);
        self.sync_shown_keyvalues(cx);
        self.ensure_new_table_views(window, cx);
        self.ensure_er_views(window, cx);
        self.ensure_routine_views(cx);
        self.ensure_compare_views(window, cx);
        self.ensure_server_dashboard_views(window, cx);
        self.ensure_query_views(window, cx);
        self.ensure_result_views(window, cx);
        self.ensure_cards(window, cx);
        self.ensure_woken_tabs(window, cx);
        // Every input change notified first, so the cached sidebar, which renders after this,
        // is dirty too and reads the synced status. `sync_agent_status` also runs `drop_stale_peek`
        // before `sync_approval_sheets` partitions docked vs RightDock cards.
        self.sync_agent_status(window, cx);
        self.sync_approval_sheets(window, cx);
        let synced_inspectors = self.sync_inspector_flags(cx);
        if !synced_inspectors.is_empty() {
            window.on_next_frame(move |_, cx| {
                for host in synced_inspectors {
                    match host {
                        WeakInspectorHost::Table(w) => {
                            w.update(cx, |_, cx| cx.notify()).ok();
                        }
                        WeakInspectorHost::Document(w) => {
                            w.update(cx, |_, cx| cx.notify()).ok();
                        }
                        WeakInspectorHost::Query(w) => {
                            w.update(cx, |_, cx| cx.notify()).ok();
                        }
                        WeakInspectorHost::Result(w) => {
                            w.update(cx, |_, cx| cx.notify()).ok();
                        }
                        WeakInspectorHost::ErDiagram(w) => {
                            w.update(cx, |_, cx| cx.notify()).ok();
                        }
                        WeakInspectorHost::ServerDashboard(w) => {
                            w.update(cx, |_, cx| cx.notify()).ok();
                        }
                    }
                }
            });
        }
        let bridge_error = self.services.bridge.as_ref().err().cloned();
        let explorer_collapsed = self.ui_prefs.explorer_collapsed;
        let explorer_visible = !explorer_collapsed;
        let right_dock_visible = self.right_dock.open;
        let chrome = window_frame::chrome(window);
        let corners = chrome.corners;
        // Surfaces that touch a window corner follow the frame's rounding (GPUI clips to
        // rectangles, so each one rounds its own corner). The status bar owns the main column's
        // bottom edge; the sidebar owns the bottom-left corner while it is visible.
        let explorer_bl = px(if explorer_visible { corners.bottom_left } else { 0. });
        let main_tl = px(if explorer_visible { 0. } else { corners.top_left });
        let main_corners = CornerRadii {
            bottom_left: if explorer_visible { 0. } else { corners.bottom_left },
            ..corners
        };
        if right_dock_visible && self.right_dock.tab == RightDockTab::Inspector {
            self.sync_active_inspector(window, cx);
        }
        let inspector = (right_dock_visible && self.right_dock.tab == RightDockTab::Inspector)
            .then(|| self.active_inspector_element(cx))
            .flatten();
        let hoisted_modals = self.hoisted_view_modals(window, cx);
        // Before the center: its connect banner reads the rows (the sidebar slot renders after).
        if explorer_visible {
            self.sync_tree_rows(cx);
        }
        let center = workspace_pane::render(self, cx);
        let first_tab_joins = workspace_pane::first_tab_joins_surface(self);
        div()
            .when_some(cjk_font_fallbacks(), |mut d, fonts| {
                d.text_style().font_fallbacks = Some(fonts);
                d
            })
            .id("shell")
            .key_context(shortcuts::WORKSPACE)
            .track_focus(&self.focus)
            // A press on empty space (the tab-row gap, a drawer) leaves keyboard
            // focus where it is: this element's own listener runs before its `track_focus` one
            // in the bubble phase, so the root never takes focus from a press (`on_focus_lost`
            // still restores it when nothing has focus). Inputs, editors, buttons and the
            // agent/query panes are painted later, so they take focus first.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_action(
                cx.listener(|this, _: &OpenPalette, window, cx| {
                    this.open_palette(None, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &OpenTable, window, cx| {
                this.open_palette(Some(PaletteKind::Table), window, cx)
            }))
            .on_action(cx.listener(|this, _: &NewQuery, _, cx| this.open_query(cx)))
            .on_action(cx.listener(Self::on_open_er_diagram))
            .on_action(cx.listener(Self::on_open_compare_sync))
            .on_action(cx.listener(|this, _: &OpenApprovals, _, cx| this.toggle_approvals(cx)))
            .on_action(
                cx.listener(|this, _: &ExportData, window, cx| this.export_active(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ImportFile, window, cx| this.import_active(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleExplorer, _, cx| this.toggle_explorer(cx)))
            .on_action(cx.listener(|this, _: &ToggleRightDock, _, cx| this.toggle_right_dock(cx)))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                this.change_active_layout(window, cx, |wt| wt.step_layout(1))
            }))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| {
                this.change_active_layout(window, cx, |wt| wt.step_layout(-1))
            }))
            .on_action(cx.listener(|this, _: &NewTab, window, cx| {
                this.split_with_plus_menu(None, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SplitRight, window, cx| {
                this.split_with_plus_menu(Some(SplitSide::Right), window, cx)
            }))
            .on_action(cx.listener(|this, _: &SplitDown, window, cx| {
                this.split_with_plus_menu(Some(SplitSide::Down), window, cx)
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                this.close_active_layout(window, cx)
            }))
            .on_action(cx.listener(|this, _: &RenameTab, window, cx| {
                this.rename_active_layout(window, cx)
            }))
            .on_action(cx.listener(|this, _: &ZoomPane, window, cx| {
                this.change_active_layout(window, cx, |wt| {
                    wt.active_tab().is_some_and(|p| wt.toggle_zoom(p))
                })
            }))
            .on_action(cx.listener(|this, _: &NextAgent, window, cx| {
                this.step_agent(1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &PrevAgent, window, cx| {
                this.step_agent(-1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusPaneLeft, window, cx| {
                this.change_active_layout(window, cx, |wt| wt.focus_neighbour(Direction::Left))
            }))
            .on_action(cx.listener(|this, _: &SwapPaneLeft, window, cx| {
                this.change_active_layout(window, cx, |wt| wt.swap_neighbour(Direction::Left))
            }))
            .on_action(cx.listener(|this, _: &FocusPaneRight, window, cx| {
                this.change_active_layout(window, cx, |wt| wt.focus_neighbour(Direction::Right))
            }))
            .on_action(cx.listener(|this, _: &SwapPaneRight, window, cx| {
                this.change_active_layout(window, cx, |wt| wt.swap_neighbour(Direction::Right))
            }))
            .on_action(cx.listener(|this, _: &FocusPaneUp, window, cx| {
                this.change_active_layout(window, cx, |wt| wt.focus_neighbour(Direction::Up))
            }))
            .on_action(cx.listener(|this, _: &SwapPaneUp, window, cx| {
                this.change_active_layout(window, cx, |wt| wt.swap_neighbour(Direction::Up))
            }))
            .on_action(cx.listener(|this, _: &FocusPaneDown, window, cx| {
                this.change_active_layout(window, cx, |wt| wt.focus_neighbour(Direction::Down))
            }))
            .on_action(cx.listener(|this, _: &SwapPaneDown, window, cx| {
                this.change_active_layout(window, cx, |wt| wt.swap_neighbour(Direction::Down))
            }))
            .on_action(cx.listener(|this, _: &SelectTab1, window, cx| {
                this.select_nth_tab(0, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTab2, window, cx| {
                this.select_nth_tab(1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTab3, window, cx| {
                this.select_nth_tab(2, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTab4, window, cx| {
                this.select_nth_tab(3, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTab5, window, cx| {
                this.select_nth_tab(4, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTab6, window, cx| {
                this.select_nth_tab(5, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTab7, window, cx| {
                this.select_nth_tab(6, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTab8, window, cx| {
                this.select_nth_tab(7, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTab9, window, cx| {
                this.select_nth_tab(8, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ClosePane, window, cx| {
                this.close_active_pane_from_key(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &OpenConnectionHub, _, cx| this.open_connection_hub(cx)),
            )
            .on_action(
                cx.listener(|this, _: &ToggleCompactDensity, _, cx| {
                    this.toggle_compact_density(cx)
                }),
            )
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.open_settings_dialog(window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenLicenseSettings, window, cx| {
                this.open_settings_route(SettingsRoute::section(SettingsSection::License), window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenShortcuts, window, cx| {
                this.open_shortcuts_dialog(window, cx)
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, window, cx| {
                this.apply_ui_scale(ui_scale(cx).step_up(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, window, cx| {
                this.apply_ui_scale(ui_scale(cx).step_down(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &ZoomReset, window, cx| {
                this.apply_ui_scale(UiScale::S100, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &CloseOverlay, window, cx| this.close_overlay(window, cx)),
            )
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.bg))
            .text_color(rgb(p.text))
            .rounded_tl(px(corners.top_left))
            .rounded_tr(px(corners.top_right))
            .rounded_bl(px(corners.bottom_left))
            .rounded_br(px(corners.bottom_right))
            .child(div().flex_1().min_h_0().child({
                let scale = ui_scale_factor(cx);
                let tab_row = workspace_pane::tab_row(self, chrome, window, cx);
                // The main column sits on the canvas and rounds the window corners it touches.
                let main_column = div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .bg(rgb(canvas_color(&p)))
                    .rounded_tl(main_tl)
                    .rounded_tr(px(corners.top_right))
                    .rounded_bl(px(main_corners.bottom_left))
                    .rounded_br(px(main_corners.bottom_right))
                    .child(tab_row)
                    // One rounded surface under the tab row holds the panes and the right
                    // panel; the panel's divider is the only line inside it.
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .mr(px(CARD_GAP))
                            // The sheet wears the content colour so the active tab stands out
                            // from the tab row and joins it (herdr's program-coloured sheet).
                            .bg(rgb(p.panel))
                            .corner_lg()
                            .when(first_tab_joins, |d| d.rounded_tl(px(0.)))
                            .overflow_hidden()
                            .when_some(bridge_error, |d, err| {
                                d.child(
                                    div()
                                        .px_3()
                                        .py_1()
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(p.danger))
                                        .child(trf!("Agent bridge unavailable: {err}", err = err)),
                                )
                            })
                            .child(div().flex_1().min_h_0().child(
                                h_resizable("manta-panes")
                                    .child(resizable_panel().child(center))
                                    .child(
                                        resizable_panel()
                                            .size(px(RIGHT_DOCK_DEFAULT_WIDTH * scale))
                                            .size_range(
                                                px(RIGHT_DOCK_MIN_WIDTH * scale)
                                                    ..px(RIGHT_DOCK_MAX_WIDTH * scale),
                                            )
                                            .fixed()
                                            .visible(right_dock_visible)
                                            .children(right_dock_visible.then(|| {
                                                div()
                                                    .size_full()
                                                    // Ctrl+W typed in a right-panel field never
                                                    // closes the pane.
                                                    .on_action(|_: &ClosePane, _, _| {})
                                                    .child(right_dock::render(
                                                        self, inspector, cx,
                                                    ))
                                            })),
                                    ),
                            )),
                    )
                    .child(status_bar::render(self, main_corners, cx));
                // A collapsed column renders nothing; the group keeps its width for when it
                // reopens. `fixed` hands the freed space to the other column only.
                h_resizable("manta-shell")
                    .with_handle_appearance(quiet_resize_handle())
                    .child(
                        resizable_panel()
                            .size(px(EXPLORER_DEFAULT_WIDTH * scale))
                            .size_range(
                                px(EXPLORER_MIN_WIDTH * scale)..px(EXPLORER_MAX_WIDTH * scale),
                            )
                            .fixed()
                            .visible(explorer_visible)
                            .children(
                                explorer_visible
                                    .then(|| pane_slot(&self.explorer_slot, explorer_bl, cx)),
                            ),
                    )
                    .child(resizable_panel().child(main_column))
            }))
            .children(update_card::render(&self.update, cx))
            // The update card wins the corner.
            .when(!self.update.card_visible(), |d| {
                d.children(star_card::render(self.star, cx))
            })
            .when(self.palette.open, |d| {
                d.child(command_palette::render(&self.palette, cx))
            })
            .when_some(self.form.as_ref(), |d, (form, _)| d.child(form.clone()))
            .when_some(self.delete_confirm.as_ref(), |d, confirm| {
                d.child(confirm_dialog::render(confirm, window, cx))
            })
            .when_some(self.pro_gate.as_ref(), |d, gate| {
                d.child(pro_gate::render(gate, window, cx))
            })
            .when_some(self.group_delete_confirm.as_ref(), |d, confirm| {
                d.child(confirm_dialog::render_group_delete(confirm, window, cx))
            })
            .when_some(self.close_export_confirm.as_ref(), |d, confirm| {
                d.child(confirm_dialog::render_close_export(confirm, window, cx))
            })
            .when_some(self.update_restart_confirm.as_ref(), |d, confirm| {
                d.child(confirm_dialog::render_update_restart(confirm, window, cx))
            })
            .when_some(self.table_confirm.as_ref(), |d, confirm| {
                d.child(confirm_dialog::render_table_op(confirm, window, cx))
            })
            .children(self.render_flush(window, cx))
            .when_some(self.new_collection_dialog.as_ref(), |d, dialog| {
                d.child(confirm_dialog::render_new_collection(dialog, window, cx))
            })
            .when_some(self.import_modal.as_ref(), |d, modal| match modal {
                ImportModal::Data { view, .. } => d.child(view.clone()),
                ImportModal::Sql { view, .. } => d.child(view.clone()),
            })
            .when_some(self.settings_page.as_ref(), |d, (page, _)| {
                d.child(page.clone())
            })
            .when_some(self.shortcuts_dialog.as_ref(), |d, (dialog, _)| {
                d.child(dialog.clone())
            })
            .when_some(self.connection_import_dialog.as_ref(), |d, (dialog, _)| {
                d.child(dialog.clone())
            })
            .when_some(self.backup_dialog.as_ref(), |d, (dialog, _)| {
                d.child(dialog.clone())
            })
            .when_some(self.rewind_dialog.as_ref(), |d, (dialog, _)| {
                d.child(dialog.clone())
            })
            .when_some(self.transfer_dialog.as_ref(), |d, (dialog, _)| {
                d.child(dialog.clone())
            })
            .when_some(self.manta_bundle_dialog.as_ref(), |d, (dialog, _)| {
                d.child(dialog.clone())
            })
            .when_some(self.profiles_dialog.as_ref(), |d, (dialog, _)| {
                d.child(dialog.clone())
            })
            .when_some(self.cloud_discovery_dialog.as_ref(), |d, (dialog, _)| {
                d.child(dialog.clone())
            })
            .children(hoisted_modals)
            // Last child, so it paints after the rest of the frame.
            .when_some(self.frame_timer.clone(), |d, timer| {
                d.child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, _, _| {
                            if let Some(start) = timer.take() {
                                let elapsed_ms = start.elapsed().as_secs_f64() * 1000.;
                                eprintln!("frame_ms {elapsed_ms:.3}");
                            }
                        },
                    )
                    .size_0(),
                )
            })
    }
}

/// A sidebar pane's slot with its bottom-left rounding, as a cached view. When the rounding
/// changed it renders uncached this frame instead: a notify sent during render only takes
/// effect next frame, so the cached slot would keep the old corner.
fn pane_slot(slot: &Entity<ShellSlot>, rounded_bl: Pixels, cx: &mut App) -> AnyElement {
    if slot.read(cx).rounded_bl == rounded_bl {
        return slot
            .clone()
            .cached(StyleRefinement::default().size_full())
            .into_any_element();
    }
    slot.update(cx, |slot, _| slot.rounded_bl = rounded_bl);
    slot.clone().into_any_element()
}

/// Splits a PostgreSQL-printed function reference (`[schema.]name(args)`, identifiers possibly
/// double-quoted) into its optional schema and unquoted name.
fn parse_function_ref(s: &str) -> (Option<String>, String) {
    let mut parts = vec![String::new()];
    let mut quoted = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                parts.last_mut().unwrap().push('"');
            }
            '"' => quoted = !quoted,
            '(' if !quoted => break,
            '.' if !quoted => parts.push(String::new()),
            c => parts.last_mut().unwrap().push(c),
        }
    }
    let name = parts.pop().unwrap_or_default();
    (parts.pop(), name)
}

/// The data model of connection `id`; `Tabular` while it is not known (deleted, or the list is
/// not loaded yet).
fn connection_data_model(connections: &Loadable<Vec<ConnectionConfig>>, id: &str) -> DataModel {
    match connections {
        Loadable::Ready(list) => list
            .iter()
            .find(|c| c.id == id)
            .map_or(DataModel::Tabular, |c| c.engine.spec().data_model),
        Loadable::Loading | Loadable::Failed(_) => DataModel::Tabular,
    }
}

/// Connection ids to drop restored worktrees by: only the first loaded list, and only when it
/// is not empty (a missing connections file loads empty and must not wipe saved tabs). Later
/// reloads never prune: a connection deleted while running is handled by its delete.
fn first_prune_ids(
    pruned: &mut bool,
    ids: impl Iterator<Item = String>,
) -> Option<HashSet<String>> {
    if std::mem::replace(pruned, true) {
        return None;
    }
    let ids: HashSet<String> = ids.collect();
    (!ids.is_empty()).then_some(ids)
}

/// Deletes, off the UI thread, the session files no restored tab uses that were untouched
/// for 7 days (newer ones may belong to another instance).
fn sweep_session_files(services: &Services, asleep: &HashMap<(WorktreeKey, TabId), Wake>) {
    let keep: HashSet<PathBuf> = asleep
        .values()
        .filter_map(|wake| match wake {
            Wake::Agent(rec) => rec.provider_session.as_ref()?.transcript_path.clone(),
            Wake::Cli => None,
        })
        .collect();
    let data_dir = services.data_dir.clone();
    services.runtime.spawn_blocking(move || {
        let cutoff = SystemTime::now() - Duration::from_secs(7 * 24 * 60 * 60);
        for path in stale_session_files(&data_dir, &keep, cutoff) {
            if let Err(e) = std::fs::remove_file(&path) {
                log::debug!("cannot remove {}: {e}", path.display());
            }
        }
    });
}

#[cfg(test)]
mod data_model_tests {
    use super::connection_data_model;
    use manta_app::explorer::{LoadError, Loadable};
    use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag};
    use manta_core::driver::DataModel;

    #[test]
    fn unknown_connections_count_as_tabular() {
        let list = [EngineKind::Postgres, EngineKind::MongoDb, EngineKind::Redis]
            .map(|engine| ConnectionConfig::new("c", engine, EnvTag::Local));
        let ids = list.each_ref().map(|c| c.id.clone());
        let ready = Loadable::Ready(list.to_vec());
        assert_eq!(
            ids.each_ref().map(|id| connection_data_model(&ready, id)),
            [DataModel::Tabular, DataModel::Document, DataModel::KeyValue]
        );
        assert_eq!(connection_data_model(&ready, "gone"), DataModel::Tabular);
        let redis = &ids[2];
        for not_loaded in [
            Loadable::Loading,
            Loadable::Failed(LoadError::Other("no file".into())),
        ] {
            assert_eq!(connection_data_model(&not_loaded, redis), DataModel::Tabular);
        }
    }
}

#[cfg(test)]
mod prune_tests {
    use super::first_prune_ids;

    #[test]
    fn prunes_only_on_the_first_non_empty_list() {
        let mut pruned = false;
        let got = first_prune_ids(&mut pruned, ["a".to_string()].into_iter());
        assert_eq!(got, Some(["a".to_string()].into()));
        assert_eq!(
            first_prune_ids(&mut pruned, ["b".to_string()].into_iter()),
            None
        );

        let mut pruned = false;
        assert_eq!(first_prune_ids(&mut pruned, std::iter::empty()), None);
        assert!(pruned, "an empty first list still counts as the one load");
        assert_eq!(
            first_prune_ids(&mut pruned, ["a".to_string()].into_iter()),
            None
        );
    }
}

#[cfg(test)]
mod function_ref_tests {
    use super::parse_function_ref;

    #[test]
    fn parses_pg_function_refs() {
        let got = |s| parse_function_ref(s);
        assert_eq!(got("audit_fn()"), (None, "audit_fn".into()));
        assert_eq!(
            got("rv_check.\"Audit Fn\"()"),
            (Some("rv_check".into()), "Audit Fn".into())
        );
        assert_eq!(
            got("archive.audit_fn()"),
            (Some("archive".into()), "audit_fn".into())
        );
        assert_eq!(
            got("\"a\"\"b.c\".\"x(y\"()"),
            (Some("a\"b.c".into()), "x(y".into())
        );
    }
}
