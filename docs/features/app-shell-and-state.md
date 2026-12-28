# App Shell and State

`manta-app` is split in two: a GPUI-free library (`crates/manta-app/src/lib.rs`, every `pub mod`) holding testable models, and a binary (`main.rs` plus the private `panes`, `views`, `library`, `run_history` modules) that boots backend services and renders the window. The shell (`panes::Shell`) is the single root view: Explorer sidebar | center workspace (tab row + split panes, or Connection Hub) | Right Dock, with a status bar under the main column. Workspace state is a per-(connection, database) "worktree" model with a tab row of layouts, each a split tree of panes. It is persisted to `workspace.json`.

## Key files

- `crates/manta-app/src/main.rs`: process entry, `Services` construction, bridge start, single-instance hand-off, window options, Linux desktop entry, post-update relaunch handling.
- `crates/manta-app/src/lib.rs`: library module list. New GPUI-free models go here.
- `crates/manta-app/src/state.rs`: `WorkspaceState`, `WorktreeState`, `TabKind`, save/restore types, approval-card model, `RightDockState`, `StagedEdits`.
- `crates/manta-app/src/layout.rs`: pure tab-row/split-tree model (`Layouts`, `LayoutTab`, `SplitNode`).
- `crates/manta-app/src/workspace_store.rs`: `workspace.json` persistence with an instance lock.
- `crates/manta-app/src/settings_state.rs`: GPUI-free Settings routing (`SettingsSection`, `SettingsRoute`), theme-editor draft state, update status caption.
- `crates/manta-app/src/plus_menu.rs`: GPUI-free "+" menu entries and filtering.
- `crates/manta-app/src/tab_wheel.rs`: mouse-wheel to tab-step conversion and overflow slot width.
- `crates/manta-app/src/ui/shortcuts.rs`: all GPUI actions, default key bindings, key contexts, user overrides.
- `crates/manta-app/src/ui/palette_search.rs`: command palette model (`PaletteItem`, `AppAction`, `search`).
- `crates/manta-app/src/panes/mod.rs`: `Shell` (about 11k lines). It holds all view entities, action handlers, palette items, workspace saving, update and license wiring.
- `crates/manta-app/src/panes/workspace_pane.rs`: center rendering: tab row, layout tree, pane cards, drop overlays, approval sheet/toast, connect banners.
- `crates/manta-app/src/panes/{sidebar.rs,explorer_pane.rs,db_tree_view.rs,database_panel.rs}`: Explorer sidebar pieces.
- `crates/manta-app/src/views/{keyvalue_view.rs,keyvalue_list.rs,keyvalue_editor.rs,keyvalue_grid.rs,keyvalue_dialogs.rs,keyvalue_delete.rs,keyvalue_writer.rs}`: key browser of a `KeyValue` tab, the editors of the value, the actions on a key, delete by pattern, and `Writer`, which sends every change.
- `crates/manta-app/src/panes/flush.rs`: Flush Database of the sidebar.
- `crates/manta-app/src/views/command_palette.rs`: palette view and `PaletteState`.
- `crates/manta-app/src/views/plus_menu.rs`: "+" menu popover and `PlusMenuState`.
- `crates/manta-app/src/views/shortcuts_dialog.rs`: Keyboard Shortcuts modal with search and click-to-rebind.
- `crates/manta-app/src/views/settings_page.rs`: Settings modal (`SettingsPage`, `SettingsEvent`).
- `crates/manta-app/src/views/status_bar.rs`: 28px status bar: location, access policy, agent/approval counts, usage meters, palette hint.
- `crates/manta-app/src/views/right_dock.rs`: right panel hosting Inspector / Approvals / History, plus the `panel_toggles` in the tab row.
- `crates/manta-app/src/views/window_frame.rs`: drag region, window controls, `chrome(window)`.
- `crates/manta-app/src/views/shell_slot.rs`: `ShellSlot`, a cached sub-view so grid-scroll re-renders skip the sidebar.
- `crates/manta-app/src/views/confirm_dialog.rs`: delete-connection, delete-group, close-while-exporting, restart-to-update, and table-op confirm modals.
- `crates/manta-app/src/ui/window_chrome.rs`: `ChromeOs`, `chrome_layout`, `CornerRadii`, `WINDOW_RADIUS`.

## Core types & functions

- `Services` (main.rs): runtime handle, `ConnectionStore`, `ConnectionManager`, `SshTunnelManager`, `ApprovalManager`, `bridge: Result<Bridge, String>`, agent registry/cache, `data_dir`, `cli_bin_dir`, table prefs, ER layouts, `RewindStore`, `workspace: Result<Arc<WorkspaceStore>, OpenError>`.
- `TabId(u64)`: unique per worktree only. Views are keyed by `(WorktreeKey, TabId)`.
- `TabKind`: `Table`, `Query`, `Schema`, `NewTable`, `Agent`, `Result`, `ErDiagram`, `Routine`, `CompareSync`, `ServerDashboard`, `Cli`, `Document`, `KeyValue`. `default_title()` gives the initial title. `TabKind::for_object(DataModel, object)` gives the kind an object opens in: `Table`, `Document` or `KeyValue`.
- `TabKind::KeyValue { pattern, selected_key }`: the key browser of a key-value connection (`KeyValueView`). `selected_key` is `KvBytes::display` text; read it with `KvBytes::parse_display`.
- `TabState { id, kind, title }`.
- `WorktreeState`: `tabs`, private `layouts: Layouts`, `live_agents`, approval cards, `session_history`, `results`, `pending_placement`. Open methods: `open_tab`, `open_tab_beside`, `open_object`, `open_keyvalue` (one tab per pattern, whatever its selected key), `open_jump`, `open_new_table`, `open_er_diagram`, `open_routine`, `open_compare_sync`, `open_server_dashboard`, `open_saved_query`, `open_tab_for_agent`. Close methods: `close_tab`, `close_layout`. Layout methods: `split_tab`, `drop_tab`, `toggle_zoom`, `focus_neighbour`, `swap_neighbour`, `step_layout`, `settle_layout`/`unsettle_layout`.
- `WorkspaceState`: `selected_connection`, `active_worktree`, `worktrees: HashMap<WorktreeKey, WorktreeState>`, `last_database_for_connection`. Also `select_connection`, `select_worktree`, `worktree_mut`, `apply_ui_event`, `apply_approval_event`, `capture`, `restore`, `migrate_keyvalue_tabs`, `retain_connections`.
- `SavedWorkspace { version, last_database_for_connection, worktrees }`, `SavedWorktree`, `SavedTab`.
- `SavedTabKind`: adjacently tagged (`kind`/`data`). Variants: `Plain(TabKind)`, `Agent(AgentSessionRecord)`, `Cli { label }`.
- `Wake::{Agent(rec), Cli}`: how a restored tab restarts lazily.
- `Layouts`: the tab row. `LayoutTab { id, root: SplitNode, focused, name, zoomed, before, settled }`. `SplitNode::{Leaf(TabId), Split { axis, sizes, children }}`. `MIN_PANE_RATIO = 0.1`.
- `DropTarget::{Pane(TabId, PaneDrop), Layout(LayoutId), NewLayout(usize)}`, `pane_drop_zone(x, y, w, h)`.
- `RightDockTab::{Inspector, Approvals, History}`. `key()`/`from_key()` give the `ui.json` keys. Legacy `"database"` and `"usage"` map to Inspector. `RightDockState { open, tab }`.
- `WorkspaceStore::{open, load, snapshot, write, save}`, `OpenError::{Locked, Unavailable}`, `default_workspace_path()`.
- `SettingsSection` (7: Appearance, Agents, Accounts, Mcp, Data, License, Updates), `SettingsRoute::{section, agent_detail, theme_editor}`, `step_back_on_escape`, `status_text`.
- `PlusAction`, `PlusEntry`, `plus_menu_entries(agents, read_only)`, `filter_plus_entries`, `step_highlight`.
- `TabWheel::{lines, pixels}`, `overflow_slot_width`.
- `PaletteKind`, `AppAction` (with `shortcut()` label), `PaletteTarget`, `PaletteItem`, `search(items, query, filter)`, `MAX_RESULTS = 50`.
- Shortcuts: `gpui_kit::actions!(manta, [...])`. Contexts: `WORKSPACE`, `TERMINAL`, `INPUT`, `COMMAND_PALETTE`, `PLUS_MENU`, `QUERY_VIEW`, `TABLE_GRID`, `QUERY_RESULT_GRID`, `CELL_INSPECTOR`, `ER_DIAGRAM`, and others. Functions: `key_bindings()`, `bind_keys`, `rebind_keys`, `effective_key_bindings`, `allowed_in_terminal`, `app_context`, `swallow_app_shortcuts`, `shortcut_reference_entries`, `find_shortcut_conflict`.

## How it works

Startup (`main`):
1. `--version` prints `manta-app <VERSION>` and exits.
2. `after_update_relaunch()` strips `update::apply::EXPECTED_ENV`. It sets `SKIP_THIS_SESSION` if the version differs. On Windows it leaves the install dir as cwd. It must run before any thread starts, because it calls `remove_var`.
3. Build a tokio multi-thread runtime. Resolve `dirs::data_dir()`, `connections.json`, and the exe dir (`cli_bin_dir`, where the `manta` CLI must sit). On Linux, `register_linux_desktop_entry`.
4. Create the connection store (keyring secrets), SSH manager, driver registry (`register_builtin_drivers`), `ConnectionManager`, and `ApprovalManager` (TTL 30 min).
5. `start_bridge` binds `bridge.sock` under `$XDG_RUNTIME_DIR/manta` or `<data_dir>/manta/run` (dir mode 0700 on Unix). If the error contains "already running", `hand_launch_to_running_app` sends `BridgeMethod::Launch { args }` with a 3 s timeout. On success the process exits, so a single instance owns the window.
6. Sweep stale agent session bundles. Load `UiPrefs`. Probe agent binaries in the background. Seed the bridge with workspace connections and the MCP token if MCP is enabled.
7. Load or create the rewind key (keyring; ephemeral fallback). Open `rewind.db`. Open `WorkspaceStore` (`Err(Locked)` when another instance holds it).
8. In `gpui_kit::application().with_assets(MantaAssets).run`: `gpui_kit::init`, `ui::menu::bind_keys`, `shortcuts::bind_keys`, `register_fonts`, `license::init`, `parse_launch_args`. Then `open_window(window_options())`. `init_theme` runs, then `rebind_keys` if overrides exist, then `Shell::new`.

Shell lifecycle:
- `Shell::new` restores the workspace (`WorkspaceState::restore`). It wires bridge events (`start_bridge_wiring`), starts saving (`start_workspace_saving`), starts update checks, and calls `schedule_license_validation`.
- `Render for Shell` first runs `ensure_*_views` (table, new-table, ER, routine, compare, server dashboard, query, result, cards, woken tabs). These lazily create one entity per tab of the active worktree that lacks one. Views live in `HashMap<(WorktreeKey, TabId), ...>` fields, so switching worktrees never drops them. Agents live in `agents` keyed by session id, so PTYs survive.
- The root div has `key_context(WORKSPACE)` and `on_action(cx.listener(...))` for every app action. Palette choices go through `run_palette_target` and `run_app_action(AppAction)`.
- `workspace_pane::render` draws the active layout only. Inactive layouts' views stay alive.

Tabs and layouts: each opened tab becomes a pane. `open_tab` pushes a new layout at the end of the tab row. Then `place_opened` moves the new pane beside the `pending_placement` anchor, if split chords set one, and clears it. `NewTab`/`SplitRight`/`SplitDown` call `split_with_plus_menu`, which opens the "+" menu to choose what goes into the new pane. Settled layouts leave the tab row and show in the settled-tabs menu (`AppAction::ShowSettledTabs`). Zoom shows one leaf (`visible_root`).

Persistence loop: every 1 s `save_workspace` captures (`WorkspaceState::capture`) and serializes on the UI thread (`store.snapshot`), then writes on the background executor. It also saves synchronously on `on_app_quit` and on `on_release` (Linux/Windows close the last window before quit observers run). A staged update installs on quit too (`install_update_on_quit`).

Restore: `Result` and `NewTable` tabs are dropped on capture. `Agent` tabs save their `AgentSessionRecord` (running only, or the asleep record). On restore they get a new uuid session id and a `Wake`. `Cli` tabs get `Wake::Cli`. Asleep tabs start when shown (`ensure_woken_tabs`). If a `Cli` tab cannot start (tool missing, or a Redis connection that is Read-Only now), its pane shows the reason and Retry. A Query tab whose `.sql` file is gone keeps the draft and drops the link. Inconsistent layouts are rebuilt as one layout per tab.

Tab for an object: every way to open an object (tree, palette, drag, deep link, `manta open`) picks the tab by the connection's `DataModel`. A connection that is not known (deleted, or the list is still loading) counts as `Tabular`. So `reload_overwritten` calls `migrate_keyvalue_tabs` after each load: it turns Table tabs on key-value connections, saved by an older version or opened before the list loaded, into KeyValue tabs. Ids, layouts and the active tab stay. It then drops the `tables` entries of key-value connections, so no `TableView` stays behind for those tabs.

Key browser: `KeyValueView` (`views/keyvalue_view.rs` has the scan, the search and the selected key; `views/keyvalue_list.rs` has the rows, the arrow keys and the footer) shows the `KeyList` of `manta_app::keyvalue::keys`. `KeyScan` (`manta_app::keyvalue::scan`) decides when a scan starts, stops or repeats, and what a page does to the list. The view only runs the request that `KeyScan::request` gives it.
- A scan calls `kv_scan` page by page and shows each page. It pauses after 500 new keys, and each Load more brings 5,000 more. The list stops at `MAX_LOADED_KEYS`. `ScanStatus::next_target` decides whether another page follows.
- A refresh keeps the loaded keys until its first page arrives, then replaces them and scrolls to the top. If it fails or is stopped, the old keys stay, and Load more continues after them. Retry repeats what failed: the refresh or the Load more. Another pattern or type clears the list at once.
- If another server process answers or the slots of a cluster change during a scan (`KvScanPage::restart`), the scan starts again by itself with the same search, until as many keys as before are loaded. The old keys stay until the first page arrives, the list does not scroll, and a note above the footer says "The server may have changed. Scanning again." It ends with "The server may have changed. The keys were scanned again." only if the new scan brought a page. After 5 times (`MAX_RESTARTS`) it ends with an error.
- Only a tab that a pane shows scans (`Shell::sync_shown_keyvalues`, on every render). A tab that gets hidden stops, keeps its keys and does not resume by itself. The first scan waits until the tab is shown, so a restart does not scan every restored tab.
- For half a second after a scan ends, a click on Scan does nothing: it was meant for Stop.
- The search box starts with the tab's pattern, or empty for `*`. An empty box searches `*`. The box has one line and drops tabs and line breaks, so a pattern with one is shown quoted, as in the key list (`"tab\x09here:*"`). `search_text` writes the text of the box and `search_pattern` reads it back; other text in quotes is searched as it is. The tab keeps the exact pattern, and its title shows the same form. Typing starts a scan after 300 ms, Enter at once. A typed search is not saved: the tab keeps its pattern and title.
- Stop, hiding the tab, a new search, a refresh, another type, edited connection details and closing the tab abort the job, which drops the driver call. The ticket of a request drops an answer that comes too late. An edit of only the name or color stops nothing.
- Edited connection details clear the list. It loads again after `KeyValueView::reconnected`, because only then the new driver is there. `apply_connection_change` calls it also when the databases of the connection were never loaded. A manual Reconnect without a change of the details does not repeat a finished or stopped scan (`KeyScan::wants_keys`). The capabilities of the server load only for a tab that is shown.
- `KeyList::set_separator` gives an open tab a new key separator. Its folders and the pattern of a folder delete both use `KeyList::separator`, never the setting of the connection.
- `cursor` is the row the arrow keys start from: a folder or a key. `selected` is the key on the right side. Both are names, not row numbers, so new pages do not move them.
- `KeyList::rows` is not cheap for 100,000 keys. Call `update_rows` after a change of the list, and never while painting.
- A TTL that counts down asks for one repaint a second later (`ttl_text`). A hidden tab is not painted, so it stops asking.
- `SelectionChanged` is sent only when the user selects another key, not while the view starts or loads.

Value editors: `KeyValueEditor` (`views/keyvalue_editor.rs`; `views/keyvalue_grid.rs` draws the rows and the JSON tree) shows the selected key. The model is `KeyValue` (`manta_app::keyvalue::value`) with `StagedKey` (`keyvalue::staged`). `KeyValueView` owns the editor and decides whether the user may leave the key.
- One text box edits every value as Text, JSON or Hex. Another format stages nothing. `fill` compares the text of the box with the value and shows Hex if they differ, so an edit cannot change line ends. A string over the first page is read-only until Load all. Values over 10 MiB are not editable.
- Text typed over a value becomes a staged edit when the box loses focus, when another row opens, and before Preview and Save. Text that is not valid JSON or hex stays in the box, counts as a change and blocks Save.
- The form for a new element is staged by Add. Preview and Save stage it only if it is complete (`KeyValue::add_new`): an empty value needs Add. Until then the form stays open, counts as a change, and refuses to make room for another row (`leave_input`). Enter goes to the next input.
- `JsonTree` (`keyvalue::json_tree`) edits the text of a RedisJSON document, not a `serde_json::Value`, so large numbers and duplicate names stay as they are. The id of a node is its path, with a number for members that share a name. The document is saved whole.
- The field TTL column appears only when `KvCapabilities::hash_field_ttl` is known to be true.
- Save: `KeyValue::start_save` checks `save_block`. `Writer::apply` is the one way in which the tab changes a key. Its `send` calls `check` right before `kv_apply`. `check` reads the connection from the store again and asks `refusal`: the connection must exist, allow writes and still point to the same server. Delete by pattern and Flush use the same `check`. For these two the connection must also not have become Prod since the dialog opened, because the dialog then did not ask for the typed confirmation. Saves and actions on one key never ask for it, so they go on. Editing and a second save are blocked while a save runs.
- `Applied` records `KvKeyChange::summary_lines` in the run history (names and sizes, no values or members), drops the edits, reads the value again and updates the row in the key list. A conflict or an error keeps the edits and offers only Discard and reload. A save is never sent again by itself, and failed saves are not recorded. If the save may have worked (`MAYBE_SAVED`), the notice warns about new list items and stream entries with an automatic ID, which a second save would add twice, and about deleted list items, because an equal item can have moved to their index (`KeyValue::save_failure`). That warning stays with later errors until the edits are saved or dropped.
- The task of `Writer::apply` is detached and holds the `RunHistory`. Another key, a hidden tab or a closed tab does not abort it.
- Selecting another key or refreshing the value with edits asks Save, Discard or Stay. Save goes on only after `Applied`. Closing the tab asks through `CloseReason::Unsaved`, or `CloseReason::Saving` while a save or an action runs. "Close others" keeps tabs with edits open. Another pattern or type and a refresh of the key list ask nothing: the key and its edits stay.
- When the details of the connection change, the value and its edits stay visible under a notice, but cannot be saved (`SaveBlock::ConnectionChanged`). `KeyValueEditor::reconnected` reads the value again if it has no edits. With edits, the notice stays until Discard or Reload. A save that is applied after that also reads it again.
- Ctrl+S and Ctrl+Z use the actions `CommitStaged` and `UndoStaged` in the key context `KeyValue`. A focused text box handles Ctrl+Z itself.

Key actions: `views/keyvalue_dialogs.rs` has the menu of a key (`key_menu`, for the `⋯` button and the context menu of a row) and the dialogs for New key, Rename, TTL and Delete. What the forms send, the commands of Copy as command and Open in Query, and the error texts are in `manta_app::keyvalue::action`. Which dialog is open and what waits for a save is in `manta_app::keyvalue::dialogs`.

- A menu acts on the key it was opened for, not on the selected key. `KeyValueView::action_block` says why a change is not possible. The menu, the click and `send_action` each check it. Copy and Open in Query always work.
- Each action is one `KvKeyChange` through `Writer::apply`. A new key has `expected: None`, so an existing key is a conflict. The others expect the type that the dialog shows. A rename uses `RENAMENX`.
- `KeyDialog` keeps the connection of the moment it opened, so a change of the server refuses the action. While it runs, the dialog cannot be closed or sent again. After a conflict or an error it stays open with the typed text. After an unknown result it says what a second press does (`action::failure`).
- Edits of the key come first: `Leave::Act` asks Save, Discard or Stay before the dialog opens. Delete offers only Discard and Stay.
- `Dialogs` holds at most one dialog and at most one `Leave`. A new dialog drops a waiting `Leave::Act`, and nothing opens over an open dialog. Each opening has a `DialogId`, and an answer goes only to the dialog with the same id.
- For a key that is not open on the right side, the dialog asks the server for the type, TTL and length (`kv_describe`, which never reads the value). The expected type stays the one that the user saw (`KeyFacts`). If the type differs or the key is gone, the dialog says so and offers Refresh instead of the action.
- Closing a dialog after an unknown result scans the key list again (`refresh_after`).
- Names are edited as Text or Hex. A name opens as Hex if it is not UTF-8 or has control characters, because the one-line box drops line breaks and tabs. For the same reason, the boxes for names and fields refuse a paste with these characters (`paste_refusal`). Names are never trimmed.
- After `Applied` the view changes the key list without a new scan (`show_change`). A new or renamed key is listed also when the pattern does not match it. `KeyScan::key_changed` drops a page that was read before the change. `KeyspaceChanged` updates the counts of the sidebar. Another open tab can stay old.

Delete by pattern: `views/keyvalue_delete.rs` has the dialog (`PatternDialog`) and the menu of a folder. `PatternDelete`, `delete_matching` and the texts of the results are in `manta_app::keyvalue`.
- It starts from a folder (`folder_pattern` escapes the name, so it matches exactly the keys of that folder) or from the toolbar for the current search. For `*` it is not offered: that is Flush Database.
- Pattern, connection and database are fixed when the dialog opens. The type filter of the list does not limit the delete, and the dialog says so when one is set. On Prod the pattern must be typed as the dialog shows it, without trimming. An open tab can have an old copy of the connection, so the dialog takes the environment tag from the store when it opens (`Writer::with_current_tag`), and only the tag. Flush does the same.
- `delete_matching` deletes the keys of a page before it asks for the next page. It calls `progress` and looks at `stop` before each scan and each batch. `run_delete` runs `check` in `progress`: a refusal sets `stop`, and the result is `DeleteEnd::Refused`.
- Stop, Escape, and closing the dialog or the tab let the current batch finish. The job is detached and records one entry in the run history with the pattern and the number. After Escape the number is only there.
- `deleted_despite` reads from the error of a batch how many of its keys are gone. If the answer was lost (`MAYBE_SAVED`), the dialog and the history say "at least N keys".
- If the pattern matches the selected key and it has edits, `Leave::DeleteMatching` asks Discard or Stay first.

Flush Database: `panes/flush.rs`, from the sidebar menu of a key-value database. The dialog shows the number of keys (`DBSIZE`). On Prod the name of the database must be typed. `Writer::flush` sends `FLUSHDB ASYNC` once. After a failure the dialog offers only Close. After a flush, or if its result is unknown, `show_deleted` scans the open key tabs of the database again and reads a selected key that matches if it has no edits. A delete by pattern does the same through `KeyValueViewEvent::KeysDeleted`.

One key: after a save, a rename, a new TTL or a delete, `KeyValueViewEvent::KeysChanged` tells the other tabs of the same database. A tab that shows the key reads it again if it has no edits. If a name or a TTL changed and the key matches the search of the tab, it also scans again.

A click in the sidebar on a pattern that has a tab goes to this tab. `KeyValueView::search_for` puts the pattern back into its search box and drops the type filter, because the user may have searched for something else there. The open key and its edits stay.

Command palette: `open_palette(filter)` gathers `palette_items` once (actions first, open tabs/agents, connections, databases, loaded tables/views/keyspaces, routines, saved queries). `search` ranks results: prefix, then word-start, then subsequence, then shorter title. Ctrl+O sets the filter to `PaletteKind::Table`.

Keyboard: chords that terminals use (Ctrl+K/N/O/B, Esc) are bound in `Workspace && !Terminal` and fall through to a focused terminal. Only chords where `allowed_in_terminal` is true are bound in plain `Workspace`. Ctrl+Shift+C/V are never bound. User overrides (`UiPrefs.shortcut_overrides`, id to gpui keystroke string) are applied by `rebind_keys`: baseline widget bindings (captured once in `BaselineKeyBindings`), then `default_bindings_filtered(overridden)`, then the overrides last (last bound wins).

Settings: `open_settings_route(SettingsRoute)` opens `SettingsPage`. The page emits `SettingsEvent`s that `Shell::handle_settings_event` applies (theme, scale, grid density, agents, updates, license...). Esc uses `step_back_on_escape` before closing.

Star prompt: `start_star_prompt` (primary window only) counts the launch in `UiPrefs.star` (`manta_app::star_prompt::StarPrefs`). Once `is_due` (launch 3, then 5 launches after each time it asks), it runs `gh api user/starred/manta-db/manta` off the UI thread. Already starred finishes silently. Otherwise `views/star_card.rs` shows in the update card's corner, and it is hidden while the update card is visible. Star goes through `gh api -X PUT`, or opens the repo page when `gh` is missing, logged out or fails. Star and "Don't ask again" set `done`.

## Persistence & config

- `<config_dir>/manta/workspace.json`: `SavedWorkspace` v1, pretty JSON, atomic temp+rename, mode 0600 on Unix. Lock: `workspace.json.lock` via `File::try_lock`. Unusable or newer-version files are renamed to `workspace.json.bad`.
- `<config_dir>/manta/ui.json`: `UiPrefs` (see `ui-and-themes.md`). Shell-relevant fields: `explorer_collapsed`, `right_panel_open`, `right_panel_tab`, `shortcut_overrides`, `updates`, `star`, `connection_view`.
- `<config_dir>/manta/connections.json` (manta-drivers), `table_prefs.json`, `er_layouts.json`, `themes/`.
- `<data_dir>/manta/`: `rewind.db`, agent scratch, MCP token, `run/bridge.sock` (fallback).
- Env vars: `XDG_RUNTIME_DIR` (socket dir), `APPIMAGE` and `XDG_DATA_DIRS` (desktop entry), `MANTA_GRID_TIMING=1` (prints frame ms), `MANTA_UPDATE_FAKE=1` (debug builds offer v9.9.9).

## Invariants & gotchas

- Every tab is a pane of exactly one layout. `Layouts::is_consistent` is checked on restore. Keep `WorktreeState.tabs` and `layouts` in sync only through `WorktreeState` methods (`layouts` is private).
- `TabId` is unique only per worktree. Always key view maps by `(WorktreeKey, TabId)`.
- Only one instance saves. With `services.workspace` = `Err(Locked)`, nothing is written. A `load` failure that cannot move the file aside disables saving for the run so restorable tabs are not overwritten.
- `WorkspaceStore::write` drops snapshots older than the last written (`seq`) and skips identical JSON. Don't bypass it with direct file writes.
- `workspace.json` v1 must stay loadable. `tests/fixtures/workspace_v1.json` is frozen; never regenerate it. Adding a field to a saved type needs `#[serde(default)]`. A breaking change needs a `WORKSPACE_VERSION` bump plus migration. Otherwise old builds rename the file to `.bad`.
- `SavedTabKind` uses adjacent tagging because `TabKind` has unit variants. Renaming a `TabKind` variant or field breaks saved files.
- Default key bindings are listed twice: `key_bindings()` and `default_bindings_filtered()` (used after a rebind). `effective_key_bindings` maps override ids to actions. `swallow_app_shortcuts` must list every app action, or modals leak shortcuts. Shortcut labels are also hard-coded in `AppAction::shortcut`, `plus_menu_entries`, and `shortcut_reference_entries`.
- `RenameTab` (F2) is bound with `outside_inputs`. On macOS, Option+letter chords are excluded from inputs (`app_context`).
- `after_update_relaunch` mutates env and must stay first in `main`.
- `Shell` root `on_mouse_down` calls `prevent_default` so clicks on empty space don't steal focus. `focus` is reclaimed when the focused element disappears.

## Tests

- Library model tests: `crates/manta-app/tests/` (`worktree_state.rs`, `layout_model.rs`, `workspace_v1.rs`, `command_palette.rs`, `shortcuts.rs`, `plus_menu.rs`, `tab_wheel.rs`, `window_chrome.rs`, `staged_edits.rs`, `sidebar_model.rs`), plus `#[cfg(test)]` modules in `workspace_store.rs`, `settings_state.rs`, `palette_search.rs`, `main.rs`, `panes/mod.rs` (`prune_tests`, `function_ref_tests`).
- Run: `cargo test -p manta-app` or a single file, e.g. `cargo test -p manta-app --test worktree_state`.

## Common changes

New tab type:
1. Add a `TabKind` variant and its `default_title` arm in `state.rs`. Add an `open_*` method on `WorktreeState` (see `open_server_dashboard`: reuse the existing tab or `open_tab` + `place_opened`).
2. Decide persistence in `WorkspaceState::capture`/`restore`: `Plain` by default, or drop it like `Result`/`NewTable`.
3. In `panes/mod.rs`, add a view map field keyed `(WorktreeKey, TabId)`, an `ensure_<x>_views` call in `Render for Shell`, `open_<x>` / `open_<x>_in_active`, and cleanup in `close_tab` / `close_connection_views`.
4. Render the pane in `workspace_pane.rs` (`pane_card`, `tab_icon`, `tab_label`).
5. Optionally add a `PlusAction` and `AppAction`. Add tests in `tests/worktree_state.rs`.

New palette command: add an `AppAction` variant (plus `shortcut()` label if any), push a `PaletteItem` in `Shell::palette_items`, and handle it in `Shell::run_app_action`. Test in `tests/command_palette.rs`.

New shortcut:
1. Add the action to `actions!` in `ui/shortcuts.rs`.
2. Bind it in `key_bindings()` and in `default_bindings_filtered()` (under an id) via `app_binding`, or `KeyBinding::new(.., Some(CONTEXT))` for view-scoped keys.
3. Map its id in `effective_key_bindings`. Add a `ShortcutEntry` to `shortcut_reference_entries`. Add it to `swallow_app_shortcuts` if app-wide.
4. Add `.on_action(cx.listener(...))` on the Shell root (or the owning view).
5. If it must work while a terminal has focus, update `allowed_in_terminal`. Test in `tests/shortcuts.rs`.

New "+" menu entry: add a `PlusAction` in `plus_menu.rs`, push it in `plus_menu_entries`, and handle it in `Shell::run_plus_action`. Test in `tests/plus_menu.rs`.
