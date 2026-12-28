# Schema Explorer

The left sidebar tree (sections, then connections, databases, schemas, kind headings, objects and routines) that loads database metadata off the UI thread. It opens objects in Table, Structure, Routine and ER tabs, and runs table lifecycle operations (Rename / Truncate / Drop). The logic is split in two layers. GPUI-free models live in the `manta_app` lib crate (`db_tree`, `explorer`, `table_ops`, `sidebar`). The GPUI rendering and `Shell` methods live in the binary crate (`src/panes/*`, `src/views/*`).

## Key files
- `crates/manta-app/src/db_tree.rs`: pure model of the whole sidebar tree. Flattens sections, connections, databases and objects into `TreeRow`s, and handles filtering, keyboard navigation and the selection fill.
- `crates/manta-app/src/explorer.rs`: load states (`Loadable`, `LoadError`, `ConnStatus`), grouping of objects and routines by schema and kind, and the legacy `filter_explorer_tree`.
- `crates/manta-app/src/table_ops.rs`: `TableOpState`, the validation and SQL preview model for the Rename/Truncate/Drop confirm dialog.
- `crates/manta-app/src/schema_edit/ddl.rs`: `build_rename_table_sql`, `build_truncate_table_sql`, `build_drop_table_sql`, used by `table_ops`.
- `crates/manta-app/src/grid.rs`: `object_ref` and `split_object_ref`, the canonical object reference format.
- `crates/manta-app/src/sidebar.rs`: **Agents list** model only (`AgentRow`, `group_agents`, `elapsed_label`, `should_peek`). It does not hold the DB tree.
- `crates/manta-app/src/panes/sidebar.rs`: renders the whole left sidebar: header, Connections tree, Agents list with a draggable divider, and footer.
- `crates/manta-app/src/panes/db_tree_view.rs`: `impl Shell` for the virtual tree list: `sync_tree_rows`, `db_extras`, `on_tree_key`, `activate_tree_row`, and the per-row renderers.
- `crates/manta-app/src/panes/database_panel.rs`: row builders and context menus for database children: `saved_queries`, `object_row`, `object_context_menu`, `routine_row`, `routine_context_menu`, `schema_context_menu`, `linked_sql_folder_section`, `table_folders_section`, `kind_icon`.
- `crates/manta-app/src/panes/explorer_pane.rs`: Connections list pieces: section headers (Favorites/Groups/Ungrouped), connection rows, drag-and-drop (`DraggedConnection`, `DraggedGroup`, `ConnDropTarget`), `connection_menu`, `render_header_menu`, `status_mark`, `database_error`.
- `crates/manta-app/src/panes/mod.rs`: `Shell` state and loaders: `load_databases`, `load_key_counts`, `load_objects`, `load_routines`, `open_object`, `open_object_structure`, `open_routine`, `open_table_op`, `confirm_table_op`, `cancel_table_op`, `apply_table_op_success`, `available_tables`, `available_schemas`.
- `crates/manta-app/src/views/routine_view.rs`: `RoutineView`, a read-only DDL tab for function/procedure/trigger/sequence/event/macro.
- `crates/manta-app/src/views/schema_inspector.rs`: only `highlighted_sql(sql, cx)`, a shared SQL syntax highlighter for DDL previews. It is not an inspector panel.

## Core types & functions
- `db_tree::TreeInput`: input snapshot: `sections`, plus `databases`, `objects`, `routines` and `extras` maps borrowed from `Shell`.
- `db_tree::SectionInput`: one sidebar section: `key`, `title`, `show_header`, `collapsed`, `conns`.
- `db_tree::DbExtras`: non-driver rows per database: `saved` queries, `linked_files`, table `folders`.
- `db_tree::RowKind`: Section, Connection, Connecting, ConnError, Database, LoadingObjects, ObjectsError, NoObjects, RoutinesError, SavedQueries, LinkedSql, TableFolders, Schema, Kind, Object, RoutineKind, Routine, Footnote.
- `db_tree::TreeRow { id, depth, kind, open: Option<bool>, focusable }`: `open == None` means a leaf, block or note row.
- `db_tree::build_rows(input, toggled, query) -> TreeRows`: builds the flattened rows. While filtering, it sets `enter_target` (first Object, else Database, else Connection) and appends a `Footnote`.
- `db_tree::default_open(id)` / `is_open(id, toggled)`: open state is `default_open(id) XOR toggled.contains(id)`.
- `db_tree::navigate(rows, cursor, NavKey) -> NavOutcome`: arrow-key semantics (Focus / Toggle / ToFilter / Stay).
- `db_tree::match_range`: case-insensitive highlight range. `selection_fill`: fills the deepest visible row on the selection path. `changed_span`: minimal list splice range.
- `explorer::Loadable<T>`: `Loading | Ready(T) | Failed(LoadError)`. It has `From<Result<T, LoadError>>`.
- `explorer::LoadError`: has a typed `HostKeyUnknown { .. }` variant so the UI can offer to trust the host.
- `explorer::conn_status(Option<&Loadable<T>>) -> ConnStatus`: derives the connection dot state from its database-list load.
- `explorer::group_objects(&[ObjectSchema]) -> Vec<SchemaGroup>`: groups by schema (sorted), then kind (table, view, then others alphabetically), then name.
- `explorer::group_routines`: groups by schema, then `RoutineKind` order. Items are sorted by `(name, signature)`.
- `explorer::tree_schemas`: sorted union of schemas from objects and routines. `shows_schema_level`: hides the schema level when there is a single schema named like the database, or none.
- `explorer::kind_heading("table") == "Tables"`.
- `grid::object_ref(engine, schema, name)`: returns `schema.name` only for Postgres with a schema, otherwise `name`. `split_object_ref` is the inverse.
- `table_ops::TableOpKind { Rename, Truncate, Drop }` and `TableOpState { kind, engine, env_tag, key, object, existing_names }`.
- `TableOpState::requires_name_confirm`: true for Drop/Truncate on `EnvTag::Prod`. Other methods: `validation_error`, `can_confirm`, `preview_sql`, `renamed_object_ref`, `bare_name`.
- `RoutineView::new(key, routine, services, cx)`, `refresh`, `header_controls`. Events: `RoutineEvent::{OpenInQuery, OpenTable, OpenFunction, Close}`.

## How it works
1. **Databases.** Expanding a connection calls `Shell::load_databases(id)`. It inserts `Loadable::Loading`, then `cx.notify()`. On the tokio runtime it runs `manager.driver(&conn).await?.list_databases()`. The result lands in `Shell.databases: HashMap<conn_id, Loadable<Vec<String>>>`.
2. **Objects.** `Shell::load_objects(key: WorktreeKey)` sets `objects[key] = Loading` and calls `load_routines(key)` in parallel. Then it runs `driver.get_schema(&db, None)`. On success it stores:
   - `objects[key] = Ready(group_objects(..))`
   - `schemas[key] = Arc<Vec<ObjectSchema>>`, the raw metadata used by ER and FK pickers
   - the completion schema via `set_completion_schema`

   After that it calls `sync_available_tables` (pushes the table list to StructureEditors) and `sync_er_diagrams` (pushes objects to open ER views).
   For a key-value connection, `load_key_counts` runs `INFO keyspace` next to this, when the database list loads, on a refresh and on `KeyspaceChanged`. The parsed counts (`keyvalue::keyspace_counts`) go to `key_counts[connection]`. A database row shows its count, and a database without keys is dimmed. When the server refuses, there is no entry: no counts, nothing dimmed.
3. **Routines.** `load_routines` runs `driver.list_routines(&db)` into `routines[key]`. A failure only produces a `RoutinesError` note row after the object rows.
4. **Rows.** `Shell::sync_tree_rows` (`db_tree_view.rs`) builds sections from the connection list (`build_sections`), collects `db_extras` (library saved queries, linked SQL files, table folders), and calls `build_rows`. It splices `tree_list` only over `changed_span`, so scroll position survives. It then recomputes `tree_fill` and `tree_enter`.
5. **Row ids.** Ids are hierarchical and `|`-separated:
   - section: `sec:{key}`
   - connection: `{section}|{conn_id}`
   - database: `{conn_row}|{db}`
   - database children: `{db_id}|saved`, `|linked`, `|folders`
   - schema: `{db_id}|s:{schema}`
   - kind heading: `{sid}|k:{schema}:{kind}`
   - object: `{sid}|o:{object_ref}`
   - routine kind: `{sid}|r:{schema}:{kind}`
   - routine: `{sid}|f:{kind}:{name}`
   - notes: `{parent}|note`
6. **Activation.** `activate_tree_row` maps a row kind to an action:
   - Section: toggles its group.
   - Connection or Database: `press_*` normally, `click_*` while filtering. While filtering, Enter navigates and does not toggle.
   - Object: `open_object` creates or focuses a Table, Document or KeyValue tab, by the connection's `DataModel`.
   - Routine: `open_routine` opens `TabKind::Routine`.
   - Schema, Kind and RoutineKind headings: toggle, but only when not filtering.
7. **Object context menu** (`database_panel::object_context_menu`): Open Data, Open Beside Focused Pane, Open Structure (`open_object_structure`: opens the table tab, then `set_mode_structure`), New Query, Export Table…, Import data…, Copy table to…, folder actions, then Rename / Truncate / Drop through `open_table_op`. A keyspace of a key-value connection has only Open Keys, Open Beside Focused Pane, New Query (a `SCAN` of its pattern) and Export… (opens the export dialog in its key tab). Its row shows the pattern as `KvBytes::display` writes it, so a line break takes no second line. The schema context menu has an ER Diagram entry (`open_er_diagram(key, Some(schema))`). The connection/database header menu in `explorer_pane.rs` has New Table and ER Diagram. For a key-value database it has Flush Database… instead, disabled on a read-only connection (`panes/flush.rs`).
8. **Table ops.**
   1. `open_table_op` returns early when a modal is open or the connection is read-only. Otherwise it builds `TableOpState` with `existing_names = available_tables(key)` (Postgres refs are schema-qualified). It creates the input (Rename pre-fills the bare name; Prod Drop/Truncate asks you to type the name) and stores `Shell.table_confirm`.
   2. `confirm_table_op` re-checks `can_confirm` and read-only, then runs `driver.execute_write(db, preview_sql)` on tokio.
   3. A generation counter (`table_op_generation`) and an abort handle discard stale results.
   4. Every run is recorded in `RunHistory` with `Source::Schema`.
   5. On success, `apply_table_op_success` reloads objects, then:
      - Drop: closes the object's tabs.
      - Rename: `rename_object_tabs` and `TableView::rename_object`.
      - Truncate: `reload_after_truncate` on matching views.
9. **Routine view.** `RoutineView::refresh` fetches `driver.routine_definition(db, routine)` into `Loadable<Option<RoutineDefinition>>`. Replacing the `load: Task` drops any stale fetch. The DDL renders with `highlighted_sql`. The header offers Open in Query, Copy and Refresh, and links (open table, or the trigger's function) through `RoutineEvent`.

## Persistence & config
- Tree expand state is the in-memory `Shell.tree_toggled: HashSet<String>`. It holds only ids whose state differs from `default_open`. `collapse_all_tree` clears it. It is not written to disk (only `panes/mod.rs` and `db_tree_view.rs` touch it).
- Loaded metadata (`databases`, `key_counts`, `objects`, `routines`, `schemas`) is an in-memory cache on `Shell`. It is refreshed by `refresh_database(key)` or by `load_objects` after DDL.
- Section grouping, favorites, and tags come from `connection_org` and `ui_prefs.connection_view`, which are outside this doc's scope.
- Saved queries, linked SQL files, and table folders come from the library (`self.library`) and are surfaced through `DbExtras`.

## Invariants & gotchas
- `object_ref` qualifies with a schema **only for Postgres**. `split_object_ref` splits at the first `.`, so a Postgres object name that contains `.` is misparsed. Use these two helpers everywhere; never hand-format refs.
- `default_open` classifies ids by counting `|` (1–2 pipes = connection/database, closed by default). The code has a `shortcut:` comment for this. A database name containing `|` misclassifies. Group/tag section keys must not add `|` to deeper ids.
- Sequence routine headings (`|r:…:sequence`) and `|saved` start closed. All other headings start open.
- The same connection can appear in several sections (Favorites plus a group). Ids are prefixed by the section, so rows stay distinct. Keep that prefix when you add row kinds.
- `RowKind::Object.object` is the `object_ref`. `name` is the bare display name.
- `load_objects` calls `cx.notify()` immediately because the sidebar columns are cached views. Keep that call, or the Loading state will not show.
- `TableOpState` SQL never emits `CASCADE`. SQLite truncate is `DELETE FROM`. MySQL/MariaDB rename is `RENAME TABLE … TO …`.
- Rename duplicate check: for Postgres, names only clash within the same schema. Comparison uses `names_equal` (case-sensitive on Postgres, ASCII case-insensitive elsewhere).
- Prod confirmation compares the trimmed input with the bare name **case-sensitively**.
- `crate::sidebar` is the Agents list, not the DB tree. Do not put tree logic there.
- `views/schema_inspector.rs` is only a highlighter helper.

## Tests
- `crates/manta-app/tests/object_tree.rs`: `group_objects`, `kind_heading`, `LoadError` display, `shows_schema_level`, `filter_explorer_tree`.
- `crates/manta-app/tests/table_ops.rs`: Prod confirmation, rename validation per dialect, `renamed_object_ref`, exact preview SQL.
- `crates/manta-app/tests/sidebar_model.rs`: Agents grouping and `elapsed_label`.
- Unit tests: `src/db_tree.rs` `mod tests` (row ids, filtering, navigation, a 5×500 size check), `src/explorer.rs` `mod tests`, `src/panes/db_tree_view.rs` `mod tests`, `src/panes/database_panel.rs` `mod tests`.
- Run:
  - `cargo test -p manta-app --test object_tree --test table_ops --test sidebar_model`
  - `cargo test -p manta-app --lib db_tree explorer`
  - `cargo test -p manta-app --bin manta-app db_tree_view` (pane tests live in the binary crate)

## Common changes
- **New row kind under a database:**
  1. Add a variant to `RowKind`.
  2. Emit it in `Builder::database` or `Builder::schemas` (`db_tree.rs`) with a `|`-suffixed id under `db_id`.
  3. Handle it in `activate_tree_row` and `tree_row_body` (`db_tree_view.rs`).
  4. Add a builder in `database_panel.rs`.
  5. If it must start closed, update `default_open`.
- **New object context-menu action:** extend `database_panel::object_context_menu` and call a `Shell` method in `panes/mod.rs`. Respect `is_read_only(&key)` for writes.
- **New table op (for example Duplicate):**
  1. Add a `TableOpKind` variant.
  2. Add a SQL builder in `schema_edit/ddl.rs`.
  3. Extend `validation_error` and `preview_sql`.
  4. Handle it in `open_table_op`'s input setup and in `apply_table_op_success`.
  5. Add cases to `tests/table_ops.rs`.
- **Change grouping/sort of kinds:** `explorer::kind_rank`. Update `tests/object_tree.rs`.
- **New routine kind:** the `RoutineKind` enum lives in `manta_core::driver`. Update `routine_view::routine_icon` and the `routine_*` builders.
