# UI Foundation and Themes

`crates/manta-app/src/ui/` is the design system for the app. It holds the design tokens (palette struct, sizes, type roles, UI scale), the theme catalog (14 built-in presets) and its runtime, which applies the active theme to `gpui-component`. It also covers custom theme storage, Manta/VS Code theme import, persisted UI prefs (`ui.json`), embedded assets (fonts, logos), and ported widgets (button, switch, menus). The GPUI-free modules are `tokens`, `prefs`, `palette_search`, `theme_catalog`, `theme_store` and `theme_vscode`, and they are unit-tested directly. `theme_runtime`, `assets`, `brand`, `button`, `chrome`, `components`, `switch` and `menu` wire them into GPUI.

## Key files

- `ui/mod.rs`: module list and a GPUI-free vs GPUI split note.
- `ui/tokens.rs`: `Palette` (u32 `0xRRGGBB` fields), `DARK`/`LIGHT` constants, size constants (`TAB_ROW_HEIGHT`, `ROW_HEIGHT`, `RADIUS_*`, `MODAL_*_WIDTH`, ...), `TypeRole`, `UiScale`, `GridDensity`/`GridMetrics`, colour math (`blend_rgb`, `luminance`, `contrast`), fill helpers (`field_fill`, `dialog_fill`, ...), `env_color`.
- `ui/theme_catalog.rs`: `ThemeDefinition`, `CoreThemeColors` (12 editable tokens), `ThemeOverrides`, `ThemeKind`, `built_in_themes()` (9 dark + 5 light), `derive_palette`, `derive_terminal_palette`, `ensure_aa_contrast`, `apply_core_edit`.
- `ui/theme_runtime.rs`: GPUI globals `ActiveTheme` and private `ThemeSettings`. Contains `init_theme`, the setters, `apply`, `component_colors`/`apply_component_colors`, `build_highlight_theme`, and `save_ui_prefs`/`current_ui_prefs`.
- `ui/theme_store.rs`: custom theme JSON files under `<config_dir>/manta/themes/`.
- `ui/theme_vscode.rs`: `import_theme_json` (Manta export JSON or VS Code JSONC), `strip_jsonc`, `parse_hex_color`.
- `ui/prefs.rs`: `UiPrefs` and nested prefs, `UiPrefs::load` (tolerant per field), `save` (atomic), `PrefsWriter`.
- `ui/assets.rs`: `MantaAssets` (`AssetSource`), embedded `FONTS`, logo, brand SVGs, tab-foot SVGs. `register_fonts`.
- `ui/brand.rs`: `BrandIcon`, `IconRef`, `engine_icon`, `resolve_engine_icon`, `agent_icon`, `agent_brand`, `agent_accent_color`.
- `ui/button.rs`: `MantaButton` (ported from gpui-component 0.11.0, Apache-2.0), `ButtonSize`, `ButtonMetrics`.
- `ui/switch.rs`: `MantaSwitch`, `SWITCH_METRICS`.
- `ui/components.rs`: shared helpers (`primary_button`, `ghost_button`, `outline_button`, `danger_button`, `icon_button`, `tab_row_button`, `MantaInputExt`/`InputSize`, `popover_frame`, `kbd`, `card`, `pill`, `access_pill`, `env_dot`, `engine_badge`, `logo_or`, `empty_view`, `error_state`, `section_label`, `focus_on_press`).
- `ui/chrome.rs`: `CornerExt`, `TypeStyleExt`, `ui_rem`, `ModalSize`/`ModalKind`/`modal_spec`, `modal_shell`, `card_frame`, `pane_header_frame`, `segmented_switch`, `section_tab_item`, `prod_safety_strip`, `env_label`, `access_mode_label`.
- `ui/window_chrome.rs`: `ChromeOs`, `chrome_layout`, `CornerRadii`, `WINDOW_RADIUS = 10`.
- `ui/menu/`: `Menu` (popup), `ContextMenu`/`ContextMenuExt`, `DropdownMenuExt`, `MenuItem`, `nav` (GPUI-free highlight stepping and placement), `menu::bind_keys`, context `"MantaMenu"`.
- `ui/shortcuts.rs`, `ui/palette_search.rs`: see `app-shell-and-state.md`.
- `crates/manta-app/assets/`: `fonts/` (Geist, JetBrains Mono, OFL), `brand/` (engine/agent SVGs, `NOTICE.md`, LobeHub licence), `logo/` (desktop PNGs 16..512, `manta.desktop`), `icons/tab-foot-*.svg`.

## Core types & functions

- `Palette`: 24 `u32` colour fields plus `staged_bg_alpha`/`staged_border_alpha`. `is_dark()` returns true when bg luminance is below 0.5.
- `TypeRole`: `PageTitle`, `ModalTitle`, `SectionTitle`, `Body`, `Menu`, `Control`, `ColHeader`, `Secondary`, `GroupLabel`, `Micro`. Px are given at 100% scale (Body 13.0), with weight per role.
- `UiScale::{S90, S100, S110, S120, S130}`: `factor()`, `step_up()`, `step_down()`, `from_percent()`. Serialized as an integer percent.
- `BASE_REM_PX = 13.0`. Mono font size defaults to 14.0 and is clamped to 12.0..=18.0 (`clamp_mono_font_size`).
- `ThemeDefinition { id, name, kind, built_in, core: CoreThemeColors, overrides: ThemeOverrides }`.
- `CoreThemeColors`: `bg`, `sidebar`, `panel`, `border`, `text`, `muted`, `accent`, `success`, `warning`, `danger`, `sql_keyword`, `sql_string`.
- `ThemeOverrides`: optional finer slots (`sidebar2`, `tabbar`, `terminal_bg`, `grid_line`, `selected`, `hover`, `zebra`, `thead`, `popover*`, `sql_comment`/`number`/`function`/`type`/`operator`, `terminal_ansi: [[u8;3];16]`).
- `DEFAULT_DARK_THEME_ID = "manta-dark"`, `DEFAULT_LIGHT_THEME_ID = "manta-light"`. Other built-in ids: `catppuccin-mocha`, `tokyo-night`, `dracula`, `one-dark-pro`, `nord`, `gruvbox-dark`, `rose-pine`, `github-dark`, `catppuccin-latte`, `github-light`, `solarized-light`, `gruvbox-light`.
- `resolve_theme_for_prefs(prefs, os_dark, custom) -> ThemeDefinition`.
- `ActiveTheme { pref, def, palette, terminal_palette, ui_scale, mono_font_size }` (GPUI global).
- Read accessors: `palette(cx)` (returns `DARK` before init), `terminal_palette`, `ui_scale`, `ui_scale_factor`, `mono_font_size`, `mono_font`, `terminal_font`, `active_theme_def`, `all_themes`, `themes_dir`, `with_alpha`, `hsla_from_rgb`.
- Mutators: `set_theme_pref`, `set_theme_selection`, `set_ui_scale`, `set_mono_font_size`, `apply_preview_theme`, `clear_preview_theme`, `save_custom_theme_and_activate`, `adopt_custom_theme`, `delete_custom_theme_and_fallback`, `forget_custom_theme`.
- `UiPrefs`: `language` (see [app-languages](app-languages.md)), `theme`, `dark_theme_id`, `light_theme_id`, `ui_scale`, `mono_font_size`, `explorer_collapsed`, `right_panel_open`/`_tab`, `grid_density`, `default_page_size`, `query_row_limit`, `editor_share`, history fields, `export`, `import_*`, `backup_dir`, `mcp`, `collapsed_connection_groups`, `linked_sql_folders`, `table_folders`, `vim_mode`, `shortcut_overrides`, `linked_connection_folders`, `ai_agents`, `ai_usage`, `updates`, `connection_view`.
- `ThemePref::{System, Light, Dark}`.
- `PrefsWriter::{new, current, update, flush, flush_with}`.
- `load_custom_themes(dir)`, `save_custom_theme(dir, theme)`, `delete_custom_theme(dir, id)`, `export_theme_json`, `slugify_theme_id(name, existing_ids)`.
- `import_theme_json(input, fallback_name, existing_ids) -> Result<ThemeDefinition, String>`.
- Settings theme editor (in `settings_state.rs`): `ThemeEditorDraftState::{clone_as_new, from_customize, autosave_def, should_autosave, set_core_color, revert, prepared_for_save}`, `step_ui_scale`, `step_mono_font_size`, `parse_hex_rgb`, `format_hex_rgb`.

## How it works

1. `main` calls `register_fonts(cx)`. On failure `embedded_fonts = false` and system fonts stay (GPUI panics on an unknown family). Then `init_theme(default_ui_prefs_path(), embedded_fonts, window, cx)` runs in the window-open closure, before the shell renders.
2. `init_theme` loads `UiPrefs`, picks the themes dir (`<prefs dir>/themes` or `default_themes_dir`), loads custom themes, and stores `ThemeSettings` (with a `PrefsWriter`, the sole writer of `ui.json`). It then calls `apply` and observes OS appearance; when the pref is `System`, it re-applies on change. It returns the prefs so the shell does not reread the file.
3. `apply`: resolves the definition (the live preview wins, else `resolve_theme_for_prefs`). Then `derive_palette`, `derive_terminal_palette`, and `build_highlight_theme` (SQL syntax colours map from core/overrides). It sets `ActiveTheme`, then calls `Theme::change(mode)` and `Theme::update`. The update applies `component_colors`, the Geist/JetBrains Mono fonts, `font_size = BASE_REM_PX * scale`, mono size, highlight theme, and radii. On Linux only it sets `window_radius = WINDOW_RADIUS`. Finally `cx.refresh_windows()`.
4. Resolution: the pref picks dark or light (`System` follows `os_dark`). A built-in id is tried first, then a custom id, filtered to the wanted kind. Missing or opposite-kind ids fall back to `manta-dark`/`manta-light`.
5. Selection under `System` updates `dark_theme_id` or `light_theme_id` by the theme's kind. Under explicit Dark/Light it activates immediately and may switch the mode (`set_theme_selection`).
6. Prefs writes: `save_ui_prefs(cx, |p| ...)` mutates the `PrefsWriter` state under a short lock. It then spawns `writer.flush(path)` on the background executor. Flush holds a separate write lock and writes only when dirty, so the newest value always lands last.
7. Import (Settings → Appearance, or `AppAction::ImportTheme`): `import_theme_json` strips JSONC comments and trailing commas. It accepts a Manta `ThemeDefinition` (with `core`) first. Otherwise it maps VS Code `colors` keys (`editor.background`, `sideBar.background`, `editor.foreground`, `button.background`/`focusBorder`, `terminal.background`, `terminal.ansi*`, ...) and `tokenColors`, and enforces WCAG AA (4.5) contrast on key foregrounds. The result gets a slug id that avoids built-in and existing ids.
8. Theme editor: edits go to a `ThemeEditorDraftState`. Each change is previewed (`apply_preview_theme`) and autosaved as a custom theme. `apply_core_edit` clears overrides that the edited core slot feeds.
9. Widgets: views use `MantaButton`/`components::*_button` and `MantaSwitch` instead of gpui-component's. Sizes come from `ButtonSize::metrics()` (herdr metrics), scaled by `ui_rem`. Text styles come from `TypeStyleExt` with a `TypeRole`.

## Persistence & config

- `<config_dir>/manta/ui.json`: `UiPrefs`, pretty JSON, atomic temp (`ui.json.tmp`) + rename. `load` never fails: an invalid file gives defaults, and each field falls back on its own (`export` is merged leaf by leaf by `tolerant_export`). Non-UTF-8 dirs are skipped on save. `import_mappings` is capped at 100 tables.
- `<config_dir>/manta/themes/<id>.json`: custom themes, `built_in` forced false, atomic via `<id>.json.tmp`. Corrupt files are skipped with `log::warn`. Ids that collide with built-ins get `-custom` appended on load.
- No env vars. Assets are compiled in (`include_bytes!`); nothing is read from disk at runtime.

## Invariants & gotchas

- Colours are `u32` `0xRRGGBB` everywhere in the GPUI-free code. Convert with `with_alpha` / `hsla_from_rgb` only at render time.
- Read colours via `palette(cx)` at render. Never cache a `Palette` across theme switches. Never hard-code `DARK`/`LIGHT` in views.
- `ui.json` has a single writer: `ThemeSettings.writer`. Calling `UiPrefs::save` directly races with it and can lose changes. Use `save_ui_prefs`.
- Adding a `UiPrefs` field: give it a `Default` value and parse it in `UiPrefs::load`, which reads field by field from a `serde_json::Value`. Serde derive alone is not enough. Old or invalid values must fall back silently.
- `validate_theme_id` rejects empty ids, `.`, `..`, and ids with `/`, `\` or NUL (path traversal into the themes dir). Keep every write and delete going through `theme_store`.
- Built-in presets are tested for AA contrast. A preset edit must keep `tests/ui_theme.rs` and the `theme_catalog` unit tests passing.
- `RightDockTab::from_key` maps the legacy `"database"`/`"usage"` keys. Keep such aliases when renaming prefs keys.
- `button.rs`, `switch.rs` and `menu/` are ported Apache-2.0 code. Keep the header attribution.
- New brand SVGs must be added to the `BRAND` table in `assets.rs` (served under `brand/`). `resolve_engine_icon` falls back to letters when an asset is missing. Record sources in `assets/brand/NOTICE.md`.
- `window_radius` is set only on Linux (the only platform drawing a client frame). The macOS traffic lights sit in the 42px top row (`window_options` in `main.rs`).

## Tests

- `crates/manta-app/tests/ui_tokens.rs`, `ui_theme.rs`, `ui_prefs.rs`, `ui_chrome.rs`, `ui_components.rs`, `ui_menu.rs`, `window_chrome.rs`.
- Unit tests live in `theme_catalog.rs`, `theme_store.rs`, `theme_vscode.rs`, `prefs.rs`, `settings_state.rs`.
- Run: `cargo test -p manta-app --test ui_theme` (or another `--test ui_*` file), or `cargo test -p manta-app ui::` for the in-crate unit tests.

## Common changes

- **New built-in theme**: append a `ThemeDefinition` to `built_in_themes()` with a unique kebab id and `built_in: true`. Update the count comment ("14 presets"). Run the AA contrast tests.
- **New palette token**: add the field to `Palette`, `DARK`, `LIGHT`, and `derive_palette` (from core, with an optional `ThemeOverrides` slot). If gpui-component widgets need it, map it in `component_colors`/`apply_component_colors`.
- **New editable core colour**: extend `CoreThemeColors`, `CoreColorField` (label/set), `apply_core_edit`, and the VS Code mapping in `theme_vscode.rs`. Old theme files lack the field and then fail to deserialize, so give it a default.
- **New UI pref**: add the field and its default to `UiPrefs`, parse it in `load`, write it with `save_ui_prefs(cx, |p| p.x = v)`, and read it with `current_ui_prefs(cx)`. Test in `tests/ui_prefs.rs`.
- **New size constant**: add it to `tokens.rs` and use it via `ui_rem(px)` so it scales with `UiScale`.
- **New icon**: Lucide icons come from `gpui_kit::assets::IconName` (no file needed). Custom SVGs go in `assets/` and a table in `assets.rs`.
