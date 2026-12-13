# Charts and Maps

The Query tab's bottom pane (`QueryBottomTab::{Results, Charts, Map, Explain, History}`) has two read-only views of the last `QueryResult`. **Charts** draws Bar, Line, Area or Scatter plots, with PNG export. **Map** draws spatial data in Web-Mercator on a GPUI canvas, with GeoJSON export. The spatial data can be WKT/EWKT, GeoJSON, or lat/lng column pairs. The engines (`chart.rs`, `geo_map.rs`) have no GPUI dependency. The panels (`views/chart_panel.rs`, `views/map_panel.rs`) are thin GPUI wrappers.

## Key files
- `crates/manta-app/src/chart.rs`: auto-detects axes, extracts and downsamples points, computes Y ticks, renders SVG, and rasterizes PNG.
- `crates/manta-app/src/geo_map.rs`: detects spatial columns, parses WKT/EWKT/GeoJSON, computes bounds and padding, projects with Mercator, and serializes GeoJSON.
- `crates/manta-app/src/views/chart_panel.rs`: `ChartPanel` entity. Holds the kind and column pickers, canvas rendering and PNG export.
- `crates/manta-app/src/views/map_panel.rs`: `MapPanel` entity. Holds the column picker, canvas painting (quads and paths) and GeoJSON export.
- `crates/manta-app/src/views/query_editor.rs`: `QueryView::sync_chart` creates or updates both panels and gates the bottom tabs.
- `crates/manta-app/src/query.rs`: the `QueryBottomTab` enum.
- `crates/manta-app/src/er/export.rs`: `render_png(&svg)`, reused for chart PNGs (resvg with embedded fonts).

## Core types & functions
- `chart::MAX_CHART_ROWS` (50,000), `MAX_BAR_POINTS` (200), `MAX_SERIES_POINTS` (2,000).
- `chart::ChartKind` (`Bar` (default), `Line`, `Area`, `Scatter`), `ChartKind::ALL`, `label`.
- `chart::ChartSpec{kind, x_col, y_col}`, `ChartPoint{label, x_num, y}`, `ChartData{x_label, y_label, points, y_min, y_max, x_min, x_max, total_rows, downsampled}`.
- `chart::value_as_f64`: converts Int, finite Float, Bool (1 or 0) and numeric Text to `f64`. Data Files also uses it.
- `chart::is_numeric_column`: true when any of the first 100 rows parses as a number.
- `chart::default_chart_spec`: Y is the last numeric column. X is the first non-numeric column other than Y. Kind is `Line` above 40 rows, otherwise `Bar`.
- `chart::build_chart_data`: caps rows, skips rows without a numeric Y, downsamples by stride, and pads Y bounds.
- `chart::format_compact_num`, `y_ticks` (5 ticks), `scatter_x_ticks` (min, mid, max), `truncate_label`.
- `chart::render_chart_svg(data, kind, w, h, palette)` (minimum 320x200) and `render_chart_png` (SVG through `er::export::render_png`).
- `views::chart_panel::ChartPanel::{new, set_result, has_data}` and `ChartStatusMessage(is_error, text)`.
- `geo_map::MAX_MAP_FEATURES` (20,000).
- `geo_map::LonLat{lon, lat}` (WGS84 degrees).
- `geo_map::MapGeometry::{Point, LineString, Polygon}`, `MapFeature{row_index, label, geometry}`.
- `geo_map::SpatialSource::{GeometryColumn(name), LatLngColumns{lat_col, lon_col}}`.
- `geo_map::MapDataset{source, features, min_lon, max_lon, min_lat, max_lat, truncated}`.
- `MapDataset::spatial_columns`: columns where any of the first 25 rows parses as geometry.
- `MapDataset::from_result`: auto-detection, geometry columns first, then lat/lng pairs.
- `MapDataset::from_geometry_column`: uses an explicit column.
- `MapDataset::project`: Mercator projection to normalized `[0,1]²`, with y = 0 at the top (north).
- `MapDataset::to_geojson`: returns a `FeatureCollection`.
- `geo_map::project_uniform`: fits the normalized square into the pane while keeping the aspect ratio.
- `geo_map::parse_value_geometries`: parses one cell (Text WKT/EWKT or JSON GeoJSON).
- `views::map_panel::MapPanel::{new, set_result, has_features}`.

## How it works
### Charts
1. When a query result arrives, `QueryView` calls `sync_chart(result)`. This creates `ChartPanel::new(result)` (and subscribes to `ChartStatusMessage`) or calls `set_result`. The same call creates or updates `MapPanel`.
2. `ChartPanel::set_result` recomputes `columns: Vec<(name, is_numeric)>`. It keeps the previous `ChartSpec` if both indices are still in range and Y is still numeric. Otherwise it uses `default_chart_spec`. Then it sets `data = build_chart_data(...)`. If there is no numeric column, `data` is `Err("Query result has no numeric column to plot.")`.
3. `build_chart_data` reads at most `MAX_CHART_ROWS` rows.
   - A row's X label comes from `value_label`, and `x_num` is set when X is numeric.
   - In a single-column result, X is the row ordinal `#n`.
   - Points are stride-sampled down to `MAX_BAR_POINTS` (Bar) or `MAX_SERIES_POINTS` (other kinds). `downsampled` is set when sampling happened or the row cap was hit.
   - Bar and Area always include 0 in the Y range. A flat series gets padded.
   - Scatter uses a numeric X domain (`x_min`/`x_max`) only when every point has `x_num`.
4. Changing the kind or a column calls `update_spec`, which rebuilds `data` and notifies.
5. The UI paints on a native GPUI canvas. Export is separate: `export_png` prompts for a path (default `chart.png` in `ui_prefs.export_dir`, then Downloads, then home). It renders `render_chart_png(data, kind, 960, 520, palette)` on the background executor and writes the file. It saves the parent dir back to `export_dir` and emits `ChartStatusMessage`. `QueryView` shows that message in its status line.
6. `QueryView` passes `has_data()` to the Charts tab button.

### Maps
1. `MapPanel::new` / `set_result` compute `spatial_cols = MapDataset::spatial_columns(result)` and select the first one. The dataset comes from `MapDataset::from_result`.
2. `from_result` detection order:
   1. The first column where any of the first 25 rows yields a geometry from `parse_value_geometries`. Text cells are tried as WKT or EWKT: an optional `SRID=…;` prefix, then `POINT`, `MULTIPOINT`, `LINESTRING` or `POLYGON`. JSON cells are tried as GeoJSON: `Point`, `MultiPoint`, `LineString`, `Polygon`, `Feature`, `FeatureCollection`.
   2. Fallback: a lat/lng pair found by exact lower-case name. Lat names: `lat`, `latitude`, `geo_lat`, `y_lat`. Lon names: `lon`, `lng`, `long`, `longitude`, `geo_lon`, `geo_lng`. Rows outside ±90 or ±180 are skipped.
3. A label column is the first column named `name`, `title`, `label`, `city` or `id`. NULL labels are skipped.
4. Features stop at `MAX_MAP_FEATURES`, and `truncated` is set when the cap is hit.
5. `build_dataset` computes bounds and pads them by 8%, with a minimum of 0.05° on each axis. Longitude is clamped to ±180 and latitude to ±85.
6. `select_column(idx)` uses `from_geometry_column`. If that returns `None`, it falls back to `from_result`.
7. Rendering: a `canvas` paints the background and grid with `paint_quad`. Points are quads. LineStrings and Polygon outlines and fills are `paint_path`. Each coordinate goes through `project` and then `project_uniform`. There is no basemap or tile layer.
8. `export_geojson` writes `to_geojson()` to a user-picked path (default `query_map.geojson`), then updates `export_dir`.
9. `QueryView` passes `has_features()` to the Map tab button. With no dataset, the panel shows an empty-state hint.

## Persistence & config
- Nothing chart- or map-specific is persisted. `ChartSpec` and the map column choice live only in the panel entity and survive only while the Query tab exists.
- The only shared state is `ui_prefs.export_dir`. Both exports read it as the default folder and write the chosen folder back (`save_ui_prefs`).

## Invariants & gotchas
- The status-bool meaning differs between the two panels:
  - `ChartStatusMessage(bool, _)`: the bool is `is_error`. `QueryView` sets `status_is_error = msg.0`.
  - `MapPanel.status`: success is stored as `(false, "Exported …")` and failure as `(true, …)`, so the bool also means error.
  - `DataFileView.status` uses `true` = success. Do not copy that pattern into these panels.
- `ChartSpec` stores column **indices**, not names. `set_result` keeps it only when the indices are valid and Y is numeric. A new result with reordered columns can therefore keep a spec that points at different columns.
- `build_chart_data` returns `Err` with a user-facing message (`Column \`x\` has no numeric values to plot.`). The panel shows the error string, so keep messages user-friendly.
- Downsampling is a stride pick, not aggregation. Bars past 200 points drop data visually.
- `project` clamps output to `[0,1]`. Mercator latitude is clamped at ±85.0511°, so polar data flattens.
- WKT parsing upper-cases the type keyword. GeoJSON `Polygon` and WKT `POLYGON` use the outer ring only. MultiLineString and MultiPolygon are not parsed (the `parse_geojson` / `parse_wkt` match arms do not include them).
- Exports run on the background executor. The `exporting` flag (map) and the `export_prompt` task (chart) block re-entry.

## Tests
- `chart.rs` tests: `auto_detects_axes_and_renders_all_four_chart_kinds_plus_png`, `rejects_non_numeric_y_column`, `scatter_x_ticks_uses_numeric_domain_not_row_order`.
- `geo_map.rs` tests: `detects_wkt_ewkt_geojson_and_lat_lng_pairs`, `project_uniform_preserves_square_aspect_in_wide_canvas`.
- There are no view-level tests for `ChartPanel` or `MapPanel`.
- Run: `cargo test -p manta-app chart::` and `cargo test -p manta-app geo_map::`.

## Common changes
- **New chart kind:** add a variant to `ChartKind` and `ChartKind::ALL` and a `label`. Pick a point cap in `build_chart_data` (and decide whether 0 must be in the Y range). Draw it in `render_chart_svg` and in the `ChartPanel` canvas render. Extend the four-kinds test.
- **Change auto-axis heuristic:** edit `default_chart_spec` and/or `is_numeric_column` (the 100-row sample).
- **New geometry type:** add a `MapGeometry` variant, or map it onto the existing ones. Parse it in `parse_wkt` / `parse_geojson`, and handle it in `build_dataset`'s bounds visit, `to_geojson` and the `MapPanel` painter.
- **More lat/lng column names:** extend the `matches!` lists in `MapDataset::from_result`.
- **Bigger caps:** change `MAX_CHART_ROWS`, `MAX_BAR_POINTS`, `MAX_SERIES_POINTS` or `MAX_MAP_FEATURES`. Canvas paint cost grows linearly with these.
