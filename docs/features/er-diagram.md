# ER Diagram

Interactive Entity-Relationship diagram for one database, optionally scoped to one schema. Introspected `ObjectSchema`s become an `ErGraph` (tables, FK relations, inferred crow's-foot cardinality, cluster colours). A Sugiyama left-to-right layout runs per connected cluster. Column-to-column Bézier edges are routed from that layout. The view has a pannable and zoomable canvas with drag-to-move cards, search, focus mode and an inspector. Card positions and view prefs are saved per `(connection, database, schema)`. Export formats are SVG, 2x PNG and Mermaid. All model, layout, routing and export code is GPUI-free (`src/er/*`, lib crate). The view is `src/views/er_diagram.rs` in the binary crate.

## Key files
- `crates/manta-app/src/er/mod.rs`: card geometry constants `HEADER_H` 30, `ROW_H` 22, `FOOTER_H` 20, `CARD_PAD_B` 6, `MIN_CARD_W` 200, `MAX_CARD_W` 320.
- `crates/manta-app/src/er/model.rs`: `ErGraph` construction, FK resolution, cardinality inference, cluster assignment, schema filter resolution.
- `crates/manta-app/src/er/layout.rs`: card measuring, Sugiyama layout (crate `rust-sugiyama` 0.4), overlap resolution, shelf packing, isolated grid, saved-position merge, focus subgraph, `fit_zoom`.
- `crates/manta-app/src/er/routing.rs`: edge routing, crow's-foot geometry, incremental re-route on drag, hit-testing.
- `crates/manta-app/src/er/store.rs`: `er_layouts.json` persistence (`ErLayoutStore`, `ErLayoutHandle`, `er_layout_key`).
- `crates/manta-app/src/er/export.rs`: `render_svg`, `render_png` (resvg/tiny-skia with embedded `FONTS`), `render_mermaid`.
- `crates/manta-app/src/views/er_diagram.rs`: `ErDiagramView` GPUI entity, `ErDiagramEvent`, and the `helpers` module.
- `crates/manta-app/src/panes/mod.rs`: `open_er_diagram`, creation of missing ER views for `TabKind::ErDiagram { schema }`, event handling, `sync_er_diagrams`.
- `crates/manta-app/src/state.rs`: `TabKind::ErDiagram { schema }`, `WorktreeState::open_er_diagram` (one tab per schema), `set_er_diagram_schema`.
- `crates/manta-app/src/main.rs`: `Services.er_layouts = ErLayoutHandle::load(default_er_layouts_path())`.

## Core types & functions
- `Cardinality { One, ZeroOrOne, OneOrMany, ZeroOrMany }`; `DetailLevel { AllColumns (default), KeysOnly }`.
- `ErColumn { name, data_type, nullable, is_pk, is_fk, is_fk_target, is_unique }`.
- `ErTable { id, name, schema, columns, external_fks, cluster_color_index, isolated }`: `id` is the `grid::object_ref`. `visible_columns(detail)` returns `(original_idx, &col)` pairs. KeysOnly keeps PK, FK and FK-target columns.
- `ExternalFk`: an FK whose target is in another database, or not in scope (another schema or a missing table).
- `ErRelation { id = "{child}->{parent}:{idx}", name, child_table, child_columns, parent_table, parent_columns, child_cardinality, parent_cardinality, is_self_ref, on_delete, on_update }`.
- `ErGraph { tables, relations }`: `table(id)`, `relation(id)`, `neighbor_ids(table_id)`.
- `collect_available_schemas(objects)`; `resolve_schema_filter(engine, requested, available)`; `build_er_graph(engine, active_database, objects, schema_filter)`.
- `CardRect { table_id, x, y, w, h }` and `ErLayout { cards: HashMap<id, CardRect>, bounds }`: `ordered_cards`, `recompute_bounds`.
- `LayoutMetrics { measure_header, measure_col, measure_type }`: `monospace_estimate()` is used in tests and headless runs.
- `measure_card`, `compute_layout(graph, detail, show_isolated, metrics)`, `merge_saved_positions(auto, saved)`, `focus_subgraph(graph, anchor)`, `fit_zoom(bounds, viewport)`.
- Layout constants: `H_GAP` 88, `V_GAP` 32, `CLUSTER_GAP` 72, `CANVAS_PAD` 32, `ISOLATED_COLS` 4, `ZOOM_MIN` 0.25, `ZOOM_MAX` 2.0, `AUTO_FIT_MIN` 0.45.
- `Pt`, `EdgeSide { Left, Right }`, `PathSegment { Line, Cubic }`, `CircleMarker`, `RoutedEdge { relation_id, child_table, parent_table, child_side, parent_side, segments, circles, hit_polyline, bounds }`.
- `route_edges(graph, layout, detail)`, `update_edges_for_table(edges, graph, layout, detail, table_id)`, `hit_test_edge(edges, world_pt, tolerance)`, `crows_foot_geometry`, `eval_cubic`, `bounds_intersect`.
- `ErLayoutPrefs { positions: HashMap<id, [f32;2]>, detail_level, show_isolated, cluster_colors }` and `ErLayoutStore { version, layouts }`.
- `ErLayoutHandle::{load, store, get, update, prune_connection}`; `er_layout_key(conn, db, schema)`; `default_er_layouts_path()`.
- `ErExportOptions { detail_level, cluster_colors }`; `render_svg(graph, layout, edges, palette, opts)`; `render_png(svg)`; `render_mermaid(graph, visible_tables, detail)`; `MAX_PNG_DIM` 8192.
- `ErDiagramView::new(connection_id, database, engine, schema_filter, objects, layouts, runtime, window, cx)`, `set_schema_objects`, `is_inspector_open`, `set_inspector_open`, `inspector_element`, `header_controls`.
- `ErDiagramEvent::{OpenTable(ref), OpenStructure(ref), RefreshRequested, SchemaChanged(Option<String>), ToggleInspector, InspectorChanged}`.

## How it works
1. **Open.**
   1. `Shell::open_er_diagram(key, schema)` is called from the database header menu (`schema = None`) or the schema context menu (`Some(schema)`).
   2. It opens or focuses `TabKind::ErDiagram { schema }`.
   3. Missing views are created from `Shell.schemas[key]`, the raw `Arc<Vec<ObjectSchema>>` filled by `load_objects`.
   4. The schema is resolved with `resolve_schema_filter`. If the resolved value differs, it is written back to the tab with `set_er_diagram_schema`.
2. **Schema scope (`resolve_schema_filter`).** An explicit schema wins. Otherwise, when more than one schema exists, or on Postgres with any schema, the scope is `public` if present, else the first schema. Single-schema engines resolve to `None`.
3. **Graph (`build_er_graph`).**
   1. Keep only `kind == "table"` objects in scope, sorted by id.
   2. For each FK, mark the child columns `is_fk`.
   3. If `referenced_database` differs from the active database, or the target cannot be resolved, push an `ExternalFk`.
   4. Target resolution (`resolve_target_table`): exact id first. On Postgres, an unqualified name is retried as `child_schema.name`. On MySQL, MariaDB and SQLite the lookup is case-insensitive.
   5. FKs with an empty or mismatched column count are dropped.
   6. Parent columns are marked `is_fk_target`.
   7. Cardinality (`infer_cardinality`):
      - parent end: `One` if all FK columns are NOT NULL, else `ZeroOrOne`
      - child end: `ZeroOrOne` if the FK columns cover the PK or a unique index, else `ZeroOrMany`
   8. Clusters (`assign_clusters`): BFS over the relations. Components are ranked by size, then by smallest id, and coloured `rank % ER_CLUSTER_SWATCHES.len()`. Tables with no relation keep `isolated = true`.
4. **Layout (`compute_layout`).**
   1. `partition_graph` splits the graph into connected components and isolated tables.
   2. Each component goes through `layout_component`: card sizes come from `measure_card`.
   3. `rust_sugiyama::from_vertices_and_edges` runs top-to-bottom. The width and height are swapped going in and the coordinates swapped coming out, which gives left-to-right flow with parent before child.
   4. Then `resolve_overlaps` (12px gap) and `normalize_origin` run.
   5. Components are shelf-packed with target width `sqrt(total_area*1.6)`.
   6. Isolated tables, if shown, go in a 4-column grid to the right of the packed area.
5. **Merge saved positions (`merge_saved_positions`).** Tables with a finite saved `[x, y]` keep it. Tables without one are placed in columns right of the saved bounds, with a column height limit of max(saved bottom, 900). Positions of dropped tables are simply not used.
6. **Focus mode.** `focus_subgraph(anchor)` returns the anchor plus its 1-hop neighbours. `rebuild_layout` filters `cards` to that set after the merge. Isolated tables are included while focus is on. `pre_focus_positions` records the full layout first, so positions persist correctly while focused.
7. **Routing (`route_edges`).** For each relation with both cards present:
   - Sides (`choose_sides`): Left/Right when there is horizontal clearance of 24px or more. Otherwise both Right, which makes a C-curve offset by `C_CURVE_OFFSET`. Self-references use both Right.
   - Anchor Y: the column row centre `card.y + HEADER_H + (visible_idx+0.5)*ROW_H`. When the column is hidden (KeysOnly), it falls back to the card centre.
   - Composite FKs get a collector stub (`emit_collector`).
   - Parallel edges between the same pair get a stagger (`PARALLEL_HANDLE_STEP`/`STUB_STEP`).
   - During a card drag, `update_edges_for_table` re-routes only that table's edges.
8. **View rendering.** The view draws a dotted canvas (dots hidden below zoom 0.45). Cards outside the viewport plus a 280px margin are culled; the cull set rebuilds after 96px of scroll. Zoom below 0.30 uses a compact LOD (`is_compact_lod`). Non-highlighted cards dim to 0.42 when search or selection is active. `fit_zoom` with `auto_fit` runs on first show and after schema or focus changes. The inspector (260px) renders in the `RightDock` through `inspector_element`; `ToggleInspector` and `InspectorChanged` drive it.
9. **Refresh.** `RefreshRequested` triggers `Shell::load_objects`. When that finishes, `sync_er_diagrams` calls `set_schema_objects` on every view for the key. It rebuilds the graph, keeps dragged positions through the merge, drops a stale selection or focus anchor, and reloads prefs if the resolved schema changed.
10. **Export.**
    1. `start_export(Png|Svg)` opens `prompt_for_new_path`. The start directory is `ui_prefs.export_dir`, else Downloads, else home. The suggested name comes from `suggested_export_name(db, schema, ext)`.
    2. `run_export_to_path` saves `export_dir`, then on `spawn_blocking` runs `render_svg`, optionally `render_png`, then `helpers::atomic_write_bytes`.
    3. `atomic_write_bytes` writes a temp file `.{name}.tmp.{uuid}` with `create_new`, calls `sync_all`, then renames it into place.
    4. Exports include only the visible cards and edges. That respects focus and isolated filtering because they come from the current `layout` and `routed_edges`.
    5. Copy Mermaid: `render_mermaid(graph, Some(visible ids), detail)` goes to the clipboard.

## Persistence & config
- File: `<dirs::config_dir()>/manta/er_layouts.json` (`default_er_layouts_path`). Format:
  `{ "version": 1, "layouts": { "<conn>::<db>::<schema or empty>": { "positions": { "<object_ref>": [x, y] }, "detail_level": "all_columns"|"keys_only", "show_isolated": bool, "cluster_colors": bool } } }`.
- Key: `er_layout_key(conn, db, schema)` gives `"{conn}::{db}::{schema or ''}"`.
- Load: a missing or corrupt file gives an empty v1 store, and `version == 0` is upgraded to 1. An unknown `detail_level` string deserializes to `AllColumns`.
- Save: `ErLayoutHandle::update` mutates under a mutex, then `persist` writes atomically (`*.json.tmp`, mode 0600 on unix, `sync_all`, rename) under a write lock. Errors are only logged as `log::warn!`.
- First-open defaults when no entry exists for the key (`load_initial_prefs`):
  - `detail_level = KeysOnly` if there are more than 40 tables (`SMALL_SCHEMA_ISOLATED_THRESHOLD`).
  - `show_isolated = true` if there are 40 or fewer tables, or if no table is connected.
- `helpers::update_prefs_for_key` seeds these fallbacks into a new entry before the first mutation.
- Deleting a connection calls `er_layouts.prune_connection(id)`, which removes every key prefixed `"{id}::"`.
- The open ER tabs, with their schema, are part of the worktree tab state (`TabKind::ErDiagram`).

## Invariants & gotchas
- Table ids are `object_ref`s (schema-qualified only on Postgres). Saved positions, relation ids, `focus_anchor` and selection all use them. If the id format changes, saved layouts are orphaned.
- Only `kind == "table"` objects appear. Views are excluded, and so are FKs to views.
- A table whose only FK points at itself is **not** isolated: `assign_clusters` marks it as participating, so `isolated = false` and it gets a cluster colour. `partition_graph` skips `u == v` adjacency, so that table becomes a single-card component (not part of the isolated grid). The two functions agree only because `partition_graph` reads `isolated`. Keep them consistent if you change either.
- Sugiyama is top-to-bottom and the LR orientation depends on swapping dimensions twice in `layout_component`. Do not remove only one of the two swaps.
- `merge_saved_positions` ignores non-finite saved coordinates. Positions of dropped tables stay in the JSON; they are only unused.
- `commit_card_drag_positions` first copies **all** current positions from `pre_focus_positions` into saved (`or_insert`), then writes the dragged card. The first drag therefore pins the whole auto layout. `reset_auto_layout` clears `positions`.
- Changing `detail_level` changes card heights but not saved x/y, so overlaps can appear after a toggle. Only auto-layout resolves overlaps.
- Canvas coordinates can go negative after a drag. `compute_view_origin` shifts the scroll so they stay reachable. Keep the scroll-offset adjustment in `finish_card_drag`.
- PNG output is 2x scale, clamped so the largest side is 8192px or less. It uses only embedded fonts (font family `Geist`); system fonts are never loaded.
- Mermaid identifiers use `t.id` when bare names collide (multi-schema), and are sanitized by `sanitize_mermaid_ident`.
- Export and the PNG raster run on `runtime.spawn_blocking`. A newer job id wins, and dropping the view aborts the job.

## Tests
- Unit tests in each module: `src/er/model.rs`, `layout.rs` (`assert_no_overlaps`), `routing.rs`, `store.rs`, and `export.rs` (SVG/PNG/Mermaid output, colour parsing).
- View helpers: `src/views/er_diagram.rs` `mod tests` (search matches, zoom stepping, prefs seeding, drag commit, culling, schema dropdown, defaults).
- `src/state.rs` tests `open_er_diagram` tab dedup per schema.
- There are no integration tests under `crates/manta-app/tests` for ER.
- Run:
  - `cargo test -p manta-app --lib er::`
  - `cargo test -p manta-app --bin manta-app er_diagram`

## Common changes
- **New persisted pref:**
  1. Add a field to `ErLayoutPrefs` with `#[serde(default…)]`. Old files must still load.
  2. Add it to `Default`.
  3. Seed it in `helpers::update_prefs_for_key` and `load_initial_prefs`.
  4. Add a toggle method that calls `persist_prefs`.
  5. Bump `ER_LAYOUTS_VERSION` only for incompatible changes.
- **New detail level:**
  1. Extend `DetailLevel` and `ErTable::visible_columns`.
  2. Add the string mapping in `store::detail_level_serde`.
  3. Update `measure_card` (footer) and the toolbar menu in `header_controls`.
- **New export format:** add a pure `render_*` fn in `er/export.rs` that works from `(graph, layout, edges)`. Add an `ExportFormatKind` variant (`ext`, `done_label`). Add an entry to `build_er_export_menu`. Write through `atomic_write_bytes`.
- **Tune layout spacing:** constants in `er/layout.rs` (`H_GAP`, `V_GAP`, `CLUSTER_GAP`, Sugiyama `Config.vertex_spacing`). Re-run the layout tests (`assert_no_overlaps`).
- **Change cardinality rules:** edit `model::infer_cardinality`. Crow's-foot drawing follows automatically through `crows_foot_geometry`, Mermaid through `mermaid_left_card`/`right_card`, and the inspector text through `helpers::cardinality_phrase`.
