//! Unified theme importer supporting both Manta exported `ThemeDefinition` JSON and
//! VS Code color theme `.json` / JSONC files (`colors`, `tokenColors`, `terminal.ansi*`).
//! Kept GPUI-free for direct unit testing.

use crate::i18n::tr;
use crate::trf;
use manta_terminal::colors::{TERMINAL_DARK, TERMINAL_LIGHT};
use serde_json::{Map, Value};

use crate::ui::theme_catalog::{
    CoreThemeColors, DEFAULT_DARK_THEME_ID, DEFAULT_LIGHT_THEME_ID, ThemeDefinition, ThemeKind,
    ThemeOverrides, ensure_aa_contrast, find_built_in, mix_rgb,
};
use crate::ui::theme_store::slugify_theme_id;
use crate::ui::tokens::{blend_rgb, contrast, luminance};

const AA_MIN_CONTRAST: f32 = 4.5;

const VSCODE_ANSI_KEYS: [&str; 16] = [
    "terminal.ansiBlack",
    "terminal.ansiRed",
    "terminal.ansiGreen",
    "terminal.ansiYellow",
    "terminal.ansiBlue",
    "terminal.ansiMagenta",
    "terminal.ansiCyan",
    "terminal.ansiWhite",
    "terminal.ansiBrightBlack",
    "terminal.ansiBrightRed",
    "terminal.ansiBrightGreen",
    "terminal.ansiBrightYellow",
    "terminal.ansiBrightBlue",
    "terminal.ansiBrightMagenta",
    "terminal.ansiBrightCyan",
    "terminal.ansiBrightWhite",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanState {
    Normal,
    InString { escaped: bool },
    LineComment,
    BlockComment,
}

fn strip_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut state = ScanState::Normal;

    while let Some(ch) = chars.next() {
        match state {
            ScanState::Normal => match ch {
                '"' => {
                    out.push(ch);
                    state = ScanState::InString { escaped: false };
                }
                '/' if chars.peek() == Some(&'/') => {
                    chars.next();
                    state = ScanState::LineComment;
                }
                '/' if chars.peek() == Some(&'*') => {
                    chars.next();
                    state = ScanState::BlockComment;
                }
                _ => out.push(ch),
            },
            ScanState::InString { escaped } => {
                out.push(ch);
                if escaped {
                    state = ScanState::InString { escaped: false };
                } else if ch == '\\' {
                    state = ScanState::InString { escaped: true };
                } else if ch == '"' {
                    state = ScanState::Normal;
                }
            }
            ScanState::LineComment => {
                if ch == '\n' {
                    out.push('\n');
                    state = ScanState::Normal;
                }
            }
            ScanState::BlockComment => {
                if ch == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    state = ScanState::Normal;
                } else if ch == '\n' {
                    out.push('\n');
                }
            }
        }
    }
    out
}

fn strip_trailing_commas(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_string = false;
    let mut escaped = false;

    for (idx, ch) in input.char_indices() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                out.push(ch);
            }
            ',' => {
                let rest = &input[idx + ch.len_utf8()..];
                let next_sig = rest
                    .chars()
                    .find(|c| !matches!(c, ' ' | '\t' | '\n' | '\r'));
                if !matches!(next_sig, Some('}' | ']')) {
                    out.push(ch);
                }
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Strips `//` line comments, `/* ... */` block comments (preserving comments inside
/// string literals), and trailing commas before `}` and `]`.
pub fn strip_jsonc(input: &str) -> String {
    let without_bom = input.trim_start_matches('\u{feff}');
    let without_comments = strip_comments(without_bom);
    strip_trailing_commas(&without_comments)
}

fn parse_hex_with_alpha(raw: &str, fallback_bg: u32) -> Option<(u32, u8)> {
    let hex = raw.trim().strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let bg = fallback_bg & 0x00ff_ffff;
    match hex.len() {
        3 => {
            let v = u32::from_str_radix(hex, 16).ok()?;
            let r = ((v >> 8) & 0xf) * 17;
            let g = ((v >> 4) & 0xf) * 17;
            let b = (v & 0xf) * 17;
            Some(((r << 16) | (g << 8) | b, 0xff))
        }
        4 => {
            let v = u32::from_str_radix(hex, 16).ok()?;
            let r = ((v >> 12) & 0xf) * 17;
            let g = ((v >> 8) & 0xf) * 17;
            let b = ((v >> 4) & 0xf) * 17;
            let a = ((v & 0xf) * 17) as u8;
            let rgb = (r << 16) | (g << 8) | b;
            Some((blend_rgb(rgb, bg, a as f32 / 255.0), a))
        }
        6 => {
            let rgb = u32::from_str_radix(hex, 16).ok()?;
            Some((rgb & 0x00ff_ffff, 0xff))
        }
        8 => {
            let rgba = u32::from_str_radix(hex, 16).ok()?;
            let rgb = (rgba >> 8) & 0x00ff_ffff;
            let a = (rgba & 0xff) as u8;
            Some((blend_rgb(rgb, bg, a as f32 / 255.0), a))
        }
        _ => None,
    }
}

/// Parses `#RGB`, `#RGBA`, `#RRGGBB`, or `#RRGGBBAA`, alpha-blending translucent colors
/// over `fallback_bg` (`0xRRGGBB`).
pub fn parse_hex_color(raw: &str, fallback_bg: u32) -> Option<u32> {
    parse_hex_with_alpha(raw, fallback_bg).map(|(rgb, _)| rgb)
}

fn normalized_fallback_name(fallback_name: &str) -> String {
    let trimmed = fallback_name.trim();
    if trimmed.is_empty() {
        "Imported Theme".to_string()
    } else {
        trimmed.to_string()
    }
}

fn try_import_manta_theme(
    root: &Value,
    obj: &Map<String, Value>,
    fallback_name: &str,
    existing_ids: &[String],
) -> Option<Result<ThemeDefinition, String>> {
    obj.get("core")?;

    if let Ok(mut def) = serde_json::from_value::<ThemeDefinition>(root.clone()) {
        let trimmed = def.name.trim();
        if trimmed.is_empty() {
            def.name = normalized_fallback_name(fallback_name);
        } else {
            def.name = trimmed.to_string();
        }
        def.built_in = false;
        def.id = slugify_theme_id(&def.name, existing_ids);
        return Some(Ok(def));
    }

    let core: CoreThemeColors = match serde_json::from_value(obj["core"].clone()) {
        Ok(core) => core,
        Err(err) => {
            return Some(Err(trf!("Invalid Manta theme 'core' definition: {err}", err = err)));
        }
    };

    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| normalized_fallback_name(fallback_name));

    let kind = match obj.get("kind") {
        Some(v) => match serde_json::from_value::<ThemeKind>(v.clone()) {
            Ok(kind) => kind,
            Err(err) => return Some(Err(trf!("Invalid Manta theme 'kind': {err}", err = err))),
        },
        None => {
            if luminance(core.panel) < 0.5 {
                ThemeKind::Dark
            } else {
                ThemeKind::Light
            }
        }
    };

    let overrides = match obj.get("overrides") {
        Some(v) => match serde_json::from_value::<ThemeOverrides>(v.clone()) {
            Ok(overrides) => overrides,
            Err(err) => return Some(Err(trf!("Invalid Manta theme 'overrides': {err}", err = err))),
        },
        None => ThemeOverrides::default(),
    };

    let id = slugify_theme_id(&name, existing_ids);
    Some(Ok(ThemeDefinition {
        id,
        name,
        kind,
        built_in: false,
        core,
        overrides,
    }))
}

fn lookup_color(colors: Option<&Map<String, Value>>, keys: &[&str], fallback_bg: u32) -> Option<u32> {
    let map = colors?;
    for key in keys {
        let Some(raw) = map.get(*key).and_then(Value::as_str) else {
            continue;
        };
        if let Some((rgb, alpha)) = parse_hex_with_alpha(raw, fallback_bg)
            && alpha > 0
        {
            return Some(rgb);
        }
    }
    None
}

fn detect_vscode_kind(
    obj: &Map<String, Value>,
    colors: Option<&Map<String, Value>>,
) -> ThemeKind {
    if let Some(kind_str) = obj.get("type").and_then(Value::as_str) {
        match kind_str.trim().to_ascii_lowercase().as_str() {
            "dark" | "hcdark" => return ThemeKind::Dark,
            "light" | "hclight" => return ThemeKind::Light,
            _ => {}
        }
    }
    if let Some(bg) = lookup_color(
        colors,
        &["editor.background", "background", "sideBar.background"],
        0x1e1e1e,
    ) {
        return if luminance(bg) < 0.5 {
            ThemeKind::Dark
        } else {
            ThemeKind::Light
        };
    }
    ThemeKind::Dark
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SqlToken {
    Keyword,
    String,
    Comment,
    Number,
    Function,
    Type,
    Operator,
}

impl SqlToken {
    const ALL: [Self; 7] = [
        Self::Keyword,
        Self::String,
        Self::Comment,
        Self::Number,
        Self::Function,
        Self::Type,
        Self::Operator,
    ];
}

#[derive(Default)]
struct SqlTokenMatches {
    best: [Option<(u16, usize, u32)>; 7],
    default_fg: Option<u32>,
}

impl SqlTokenMatches {
    fn color(&self, token: SqlToken) -> Option<u32> {
        self.best[token as usize].map(|(_, _, rgb)| rgb)
    }
}

fn score_from_table(
    scope: &str,
    exact: &[(&str, u16)],
    prefixes: &[(&str, u16)],
    excluded_prefix: Option<&str>,
) -> u16 {
    if excluded_prefix.is_some_and(|ex| scope.starts_with(ex)) {
        return 0;
    }
    if let Some((_, score)) = exact.iter().find(|(pat, _)| *pat == scope) {
        return *score;
    }
    prefixes
        .iter()
        .find(|(pat, _)| scope.starts_with(pat))
        .map_or(0, |(_, score)| *score)
}

fn score_scope_for_token(token: SqlToken, leaf_scope: &str) -> u16 {
    let s = leaf_scope.trim().to_ascii_lowercase();
    match token {
        SqlToken::Keyword => score_from_table(
            &s,
            &[
                ("keyword", 100),
                ("keyword.control", 90),
                ("storage.type", 85),
                ("storage", 80),
            ],
            &[
                ("keyword.control.", 70),
                ("storage.type.", 65),
                ("keyword.", 50),
                ("storage.", 50),
            ],
            Some("keyword.operator"),
        ),
        SqlToken::String => score_from_table(
            &s,
            &[
                ("string", 100),
                ("string.quoted", 90),
                ("string.quoted.single", 85),
                ("string.quoted.double", 85),
            ],
            &[("string.", 70)],
            None,
        ),
        SqlToken::Comment => score_from_table(
            &s,
            &[
                ("comment", 100),
                ("comment.line", 90),
                ("comment.block", 90),
            ],
            &[("comment.", 70)],
            None,
        ),
        SqlToken::Number => score_from_table(
            &s,
            &[("constant.numeric", 100), ("constant", 60)],
            &[("constant.numeric.", 90)],
            None,
        ),
        SqlToken::Function => score_from_table(
            &s,
            &[("entity.name.function", 100), ("support.function", 90)],
            &[("entity.name.function.", 80), ("support.function.", 70)],
            None,
        ),
        SqlToken::Type => score_from_table(
            &s,
            &[
                ("entity.name.type", 100),
                ("support.type", 95),
                ("entity.name.class", 80),
                ("support.class", 75),
            ],
            &[("entity.name.type.", 70), ("support.type.", 70)],
            None,
        ),
        SqlToken::Operator => score_from_table(
            &s,
            &[("keyword.operator", 100)],
            &[("keyword.operator.", 80)],
            None,
        ),
    }
}

fn score_selector(token: SqlToken, selector: &str) -> u16 {
    let mut parts = selector.split_whitespace();
    let Some(first) = parts.next() else {
        return 0;
    };
    let last = parts.last().unwrap_or(first);
    let base = score_scope_for_token(token, last);
    if base == 0 {
        return 0;
    }
    let has_descendant_prefix = last != first;
    if !has_descendant_prefix || first.eq_ignore_ascii_case("source.sql") {
        base
    } else {
        base.saturating_sub(5)
    }
}

fn push_comma_separated_scopes(raw: &str, out: &mut Vec<String>) {
    for part in raw.split(',') {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
}

fn extract_rule_scopes(scope_val: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    match scope_val {
        Some(Value::String(s)) => push_comma_separated_scopes(s, &mut out),
        Some(Value::Array(items)) => {
            for item in items.iter().filter_map(Value::as_str) {
                push_comma_separated_scopes(item, &mut out);
            }
        }
        _ => {}
    }
    out
}

fn scan_token_colors(tokens: Option<&Vec<Value>>, panel: u32) -> SqlTokenMatches {
    let mut matches = SqlTokenMatches::default();
    let Some(rules) = tokens else {
        return matches;
    };

    for (rule_idx, rule) in rules.iter().enumerate() {
        let Some(fg_raw) = rule
            .get("settings")
            .and_then(|s| s.get("foreground"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let Some((fg, alpha)) = parse_hex_with_alpha(fg_raw, panel) else {
            continue;
        };
        if alpha == 0 {
            continue;
        }

        let scopes = extract_rule_scopes(rule.get("scope"));
        if scopes.is_empty() {
            matches.default_fg = Some(fg);
            continue;
        }

        for selector in &scopes {
            for (slot_idx, token) in SqlToken::ALL.iter().enumerate() {
                let score = score_selector(*token, selector);
                if score == 0 {
                    continue;
                }
                let replace = match matches.best[slot_idx] {
                    None => true,
                    Some((best_score, best_idx, _)) => {
                        score > best_score || (score == best_score && rule_idx >= best_idx)
                    }
                };
                if replace {
                    matches.best[slot_idx] = Some((score, rule_idx, fg));
                }
            }
        }
    }

    matches
}

fn parse_terminal_ansi(
    colors: Option<&Map<String, Value>>,
    dark: bool,
    fallback_bg: u32,
) -> Option<[[u8; 3]; 16]> {
    let mut ansi = if dark {
        TERMINAL_DARK.ansi
    } else {
        TERMINAL_LIGHT.ansi
    };
    let mut any_present = false;

    for (idx, key) in VSCODE_ANSI_KEYS.iter().enumerate() {
        if let Some(rgb) = lookup_color(colors, &[key], fallback_bg) {
            ansi[idx] = [
                ((rgb >> 16) & 0xff) as u8,
                ((rgb >> 8) & 0xff) as u8,
                (rgb & 0xff) as u8,
            ];
            any_present = true;
        }
    }

    any_present.then_some(ansi)
}

fn nudge_keeping_panel_aa(fg: u32, secondary_bg: u32, panel: u32) -> u32 {
    if contrast(fg, secondary_bg) >= AA_MIN_CONTRAST {
        return fg;
    }
    let nudged = ensure_aa_contrast(fg, secondary_bg, AA_MIN_CONTRAST);
    if contrast(nudged, panel) >= AA_MIN_CONTRAST {
        nudged
    } else {
        fg
    }
}

fn enforce_aa_on_vscode_core(core: &mut CoreThemeColors, selected_override: Option<u32>, dark: bool) {
    core.text = ensure_aa_contrast(core.text, core.panel, AA_MIN_CONTRAST);
    let selected_surface = selected_override
        .unwrap_or_else(|| mix_rgb(core.panel, core.text, if dark { 0.11 } else { 0.09 }));
    for surf in [selected_surface, core.sidebar, core.bg] {
        if (luminance(surf) < 0.5) == dark {
            core.text = nudge_keeping_panel_aa(core.text, surf, core.panel);
        }
    }

    core.muted = ensure_aa_contrast(core.muted, core.panel, AA_MIN_CONTRAST);
    core.muted = nudge_keeping_panel_aa(core.muted, selected_surface, core.panel);

    core.success = ensure_aa_contrast(core.success, core.panel, AA_MIN_CONTRAST);
    core.warning = ensure_aa_contrast(core.warning, core.panel, AA_MIN_CONTRAST);
    core.danger = ensure_aa_contrast(core.danger, core.panel, AA_MIN_CONTRAST);
}

fn import_vscode_theme(
    obj: &Map<String, Value>,
    colors: Option<&Map<String, Value>>,
    token_colors: Option<&Vec<Value>>,
    fallback_name: &str,
    existing_ids: &[String],
) -> ThemeDefinition {
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| normalized_fallback_name(fallback_name));
    let kind = detect_vscode_kind(obj, colors);
    let dark = matches!(kind, ThemeKind::Dark);
    let base_core = find_built_in(if dark {
        DEFAULT_DARK_THEME_ID
    } else {
        DEFAULT_LIGHT_THEME_ID
    })
    .expect("built-in default theme must exist")
    .core;

    let panel = lookup_color(colors, &["editor.background"], base_core.panel)
        .unwrap_or(base_core.panel);
    let sidebar = lookup_color(
        colors,
        &["sideBar.background", "activityBar.background"],
        panel,
    )
    .unwrap_or_else(|| {
        if dark {
            if luminance(panel) < 0.005 {
                mix_rgb(panel, 0xffffff, 0.04)
            } else {
                mix_rgb(panel, 0x000000, 0.14)
            }
        } else {
            mix_rgb(panel, 0x000000, 0.06)
        }
    });
    let bg = lookup_color(
        colors,
        &[
            "titleBar.activeBackground",
            "activityBar.background",
            "sideBar.background",
        ],
        panel,
    )
    .unwrap_or(panel);
    let tabbar = lookup_color(
        colors,
        &["editorGroupHeader.tabsBackground", "tab.inactiveBackground"],
        bg,
    )
    .unwrap_or(sidebar);

    let tokens = scan_token_colors(token_colors, panel);
    let text = lookup_color(colors, &["editor.foreground", "foreground"], panel)
        .or(tokens.default_fg)
        .unwrap_or(base_core.text);
    let border = lookup_color(
        colors,
        &["panel.border", "sideBar.border", "editorGroup.border"],
        panel,
    )
    .unwrap_or_else(|| mix_rgb(panel, text, if dark { 0.10 } else { 0.13 }));
    let muted = lookup_color(
        colors,
        &[
            "descriptionForeground",
            "tab.inactiveForeground",
            "editorLineNumber.foreground",
        ],
        panel,
    )
    .unwrap_or_else(|| mix_rgb(text, panel, 0.38));
    let accent = lookup_color(
        colors,
        &[
            "button.background",
            "focusBorder",
            "textLink.foreground",
            "activityBarBadge.background",
        ],
        panel,
    )
    .unwrap_or(base_core.accent);

    let selected_override = lookup_color(
        colors,
        &[
            "list.activeSelectionBackground",
            "list.inactiveSelectionBackground",
        ],
        panel,
    );
    let hover = lookup_color(colors, &["list.hoverBackground"], panel);
    let popover = lookup_color(
        colors,
        &["editorWidget.background", "menu.background"],
        panel,
    );
    let terminal_bg = lookup_color(colors, &["terminal.background", "panel.background"], bg);

    let danger = lookup_color(
        colors,
        &["editorError.foreground", "terminal.ansiRed"],
        panel,
    )
    .unwrap_or(base_core.danger);
    let warning = lookup_color(
        colors,
        &["editorWarning.foreground", "terminal.ansiYellow"],
        panel,
    )
    .unwrap_or(base_core.warning);
    let success = lookup_color(
        colors,
        &["gitDecoration.addedResourceForeground", "terminal.ansiGreen"],
        panel,
    )
    .unwrap_or(base_core.success);

    let mut core = CoreThemeColors {
        bg,
        sidebar,
        panel,
        border,
        text,
        muted,
        accent,
        success,
        warning,
        danger,
        sql_keyword: tokens.color(SqlToken::Keyword).unwrap_or(base_core.sql_keyword),
        sql_string: tokens.color(SqlToken::String).unwrap_or(base_core.sql_string),
    };
    enforce_aa_on_vscode_core(&mut core, selected_override, dark);

    let overrides = ThemeOverrides {
        tabbar: Some(tabbar),
        terminal_bg,
        selected: selected_override,
        hover,
        popover,
        sql_comment: tokens.color(SqlToken::Comment),
        sql_number: tokens.color(SqlToken::Number),
        sql_function: tokens.color(SqlToken::Function),
        sql_type: tokens.color(SqlToken::Type),
        sql_operator: tokens.color(SqlToken::Operator),
        terminal_ansi: parse_terminal_ansi(colors, dark, terminal_bg.unwrap_or(panel)),
        ..ThemeOverrides::default()
    };

    ThemeDefinition {
        id: slugify_theme_id(&name, existing_ids),
        name,
        kind,
        built_in: false,
        core,
        overrides,
    }
}

/// Imports a Manta exported `ThemeDefinition` JSON or VS Code JSONC color theme,
/// enforcing WCAG AA (`>= 4.5`) contrast on key foreground colors for VS Code imports.
pub fn import_theme_json(
    input: &str,
    fallback_name: &str,
    existing_ids: &[String],
) -> Result<ThemeDefinition, String> {
    let stripped = strip_jsonc(input);
    let root: Value =
        serde_json::from_str(&stripped).map_err(|err| trf!("Invalid theme JSON/JSONC: {err}", err = err))?;
    let obj = root
        .as_object()
        .ok_or_else(|| tr("Theme JSON root must be a JSON object").to_string())?;

    if let Some(manta_result) = try_import_manta_theme(&root, obj, fallback_name, existing_ids) {
        return manta_result;
    }

    let colors = obj.get("colors").and_then(Value::as_object);
    let token_colors = obj.get("tokenColors").and_then(Value::as_array);
    let has_colors = colors.is_some_and(|c| !c.is_empty());
    let has_tokens = token_colors.is_some_and(|t| !t.is_empty());
    if !has_colors && !has_tokens {
        return Err(
            tr("Theme JSON does not contain a Manta 'core' definition or VS Code 'colors'/'tokenColors'")
                .to_string(),
        );
    }

    Ok(import_vscode_theme(
        obj,
        colors,
        token_colors,
        fallback_name,
        existing_ids,
    ))
}

#[cfg(test)]
mod tests {
    use crate::ui::theme_catalog::{
        CoreThemeColors, ThemeDefinition, ThemeKind, ThemeOverrides, derive_palette,
        find_built_in,
    };
    use crate::ui::theme_store::export_theme_json;
    use crate::ui::tokens::contrast;

    use super::*;

    #[test]
    fn strip_jsonc_preserves_urls_in_strings_and_strips_comments_and_trailing_commas() {
        let jsonc = r#"{
            // Top-level line comment
            "$schema": "https://example.com//foo",
            "block_in_str": "http://example.com/*keep*/bar",
            "escaped": "say \"hello // world\", /* stay */",
            /* Multi-line
               block comment */
            "arr": [
                1, // trailing item comment
                2, /* comment before comma close */
            ], // trailing array comma
            "nested": {
                "a": true,
            },
        }"#;

        let stripped = strip_jsonc(jsonc);
        let parsed: serde_json::Value = serde_json::from_str(&stripped)
            .unwrap_or_else(|e| panic!("failed to parse stripped JSONC ({e}):\n{stripped}"));

        assert_eq!(parsed["$schema"], "https://example.com//foo");
        assert_eq!(parsed["block_in_str"], "http://example.com/*keep*/bar");
        assert_eq!(parsed["escaped"], "say \"hello // world\", /* stay */");
        assert_eq!(parsed["arr"], serde_json::json!([1, 2]));
        assert_eq!(parsed["nested"]["a"], true);
    }

    #[test]
    fn parse_hex_supports_3_6_8_digit_and_blends_alpha() {
        assert_eq!(parse_hex_color("#fff", 0x000000), Some(0xffffff));
        assert_eq!(parse_hex_color(" #ABC ", 0x000000), Some(0xaabbcc));
        assert_eq!(parse_hex_color("#1a2b3c", 0x000000), Some(0x1a2b3c));
        assert_eq!(parse_hex_color("#ffffff80", 0x000000), Some(0x808080));
        assert_eq!(parse_hex_color("#00000000", 0x123456), Some(0x123456));
        assert_eq!(parse_hex_color("#f008", 0x000000), Some(0x880000));

        for bad in ["", "#", "fff", "1a2b3c", "#12", "#12345", "#gggggg", "red"] {
            assert_eq!(parse_hex_color(bad, 0x000000), None, "input {bad:?}");
        }
    }

    #[test]
    fn import_vscode_theme_maps_ui_sql_ansi_and_enforces_aa() {
        let fixture = r##"{
            // Fixture VS Code dark theme
            "$schema": "vscode://schemas/color-theme",
            "name": "Midnight Fixture",
            "type": "dark",
            "colors": {
                "editor.background": "#1a1b26",
                "sideBar.background": "#16161e",
                "titleBar.activeBackground": "#13131a",
                "editor.foreground": "#c0caf5",
                "descriptionForeground": "#3a3d52", // Deliberately too dark (AA fail)
                "button.background": "#7aa2f7",
                "panel.border": "#292e42",
                "editorError.foreground": "#f7768e",
                "editorWarning.foreground": "#e0af68",
                "gitDecoration.addedResourceForeground": "#9ece6a",
                "terminal.ansiRed": "#f7768e",
                "terminal.ansiBlue": "#7aa2f7",
            },
            "tokenColors": [
                {
                    "scope": "keyword",
                    "settings": { "foreground": "#bb9af7" }
                },
                {
                    "scope": ["string", "string.quoted"],
                    "settings": { "foreground": "#9ece6a" }
                },
                {
                    "scope": ["comment", "punctuation.definition.comment"],
                    "settings": { "foreground": "#565f89", "fontStyle": "italic" }
                },
                {
                    "scope": "constant.numeric",
                    "settings": { "foreground": "#ff9e64" }
                },
                {
                    "scope": ["entity.name.function", "support.function"],
                    "settings": { "foreground": "#7dcfff" }
                },
                {
                    "scope": "entity.name.type",
                    "settings": { "foreground": "#2ac3de" }
                },
                {
                    "scope": "keyword.operator",
                    "settings": { "foreground": "#89ddff" }
                },
            ],
        }"##;

        let def = import_theme_json(fixture, "Fallback Name", &[]).unwrap();
        assert_eq!(def.name, "Midnight Fixture");
        assert_eq!(def.id, "midnight-fixture");
        assert_eq!(def.kind, ThemeKind::Dark);
        assert!(!def.built_in);

        assert_eq!(def.core.bg, 0x13131a);
        assert_eq!(def.core.sidebar, 0x16161e);
        assert_eq!(def.core.panel, 0x1a1b26);
        assert_eq!(def.core.border, 0x292e42);
        assert_eq!(def.core.text, 0xc0caf5);
        assert_eq!(def.core.accent, 0x7aa2f7);
        assert_eq!(def.core.success, 0x9ece6a);
        assert_eq!(def.core.warning, 0xe0af68);
        assert_eq!(def.core.danger, 0xf7768e);
        assert_eq!(def.core.sql_keyword, 0xbb9af7);
        assert_eq!(def.core.sql_string, 0x9ece6a);
        assert_ne!(
            def.core.muted, 0x3a3d52,
            "low-contrast descriptionForeground should be nudged for AA"
        );

        assert_eq!(def.overrides.sql_comment, Some(0x565f89));
        assert_eq!(def.overrides.sql_number, Some(0xff9e64));
        assert_eq!(def.overrides.sql_function, Some(0x7dcfff));
        assert_eq!(def.overrides.sql_type, Some(0x2ac3de));
        assert_eq!(def.overrides.sql_operator, Some(0x89ddff));

        let ansi = def
            .overrides
            .terminal_ansi
            .expect("terminal_ansi should be populated when ansi keys exist");
        assert_eq!(ansi[1], [0xf7, 0x76, 0x8e]);
        assert_eq!(ansi[4], [0x7a, 0xa2, 0xf7]);

        let pal = derive_palette(&def);
        assert!(contrast(pal.text, pal.panel) >= 4.5);
        assert!(contrast(pal.muted, pal.panel) >= 4.5);
        assert!(contrast(pal.muted, pal.selected) >= 4.5);
        assert!(contrast(pal.staged_text, pal.panel) >= 4.5);
        assert!(contrast(pal.staged_text, pal.selected) >= 4.5);
        assert!(contrast(pal.on_accent, pal.accent_fill) >= 4.5);
        assert!(contrast(pal.success, pal.panel) >= 4.5);
        assert!(contrast(pal.warning, pal.panel) >= 4.5);
        assert!(contrast(pal.danger, pal.panel) >= 4.5);
    }

    #[test]
    fn import_vscode_infers_light_mode_and_uses_fallback_chains() {
        let fixture = r##"{
            "colors": {
                "editor.background": "#ffffff",
                "foreground": "#24292f",
                "activityBar.background": "#f3f4f6",
                "tab.inactiveBackground": "#e8eaed",
                "focusBorder": "#0969da",
                "editorWarning.foreground": "#f0d000"
            },
            "tokenColors": [
                {
                    "scope": "keyword, storage.type",
                    "settings": { "foreground": "#cf222e" }
                },
                {
                    "scope": "string",
                    "settings": { "foreground": "#0a3069" }
                }
            ]
        }"##;

        let def = import_theme_json(fixture, "Light Fallback", &[]).unwrap();
        assert_eq!(def.name, "Light Fallback");
        assert_eq!(def.id, "light-fallback");
        assert_eq!(def.kind, ThemeKind::Light);
        assert_eq!(def.core.sidebar, 0xf3f4f6);
        assert_eq!(def.core.bg, 0xf3f4f6);
        assert_eq!(def.core.accent, 0x0969da);
        assert_eq!(def.overrides.tabbar, Some(0xe8eaed));
        assert_eq!(def.core.sql_keyword, 0xcf222e);
        assert_eq!(def.core.sql_string, 0x0a3069);
        assert!(def.overrides.terminal_ansi.is_none());

        let pal = derive_palette(&def);
        assert!(contrast(pal.warning, pal.panel) >= 4.5);
        assert!(contrast(pal.text, pal.panel) >= 4.5);
        assert!(contrast(pal.muted, pal.panel) >= 4.5);
        assert!(contrast(pal.muted, pal.selected) >= 4.5);
    }

    #[test]
    fn import_manta_exported_json_round_trips() {
        let orig = ThemeDefinition {
            id: "custom-aurora".to_string(),
            name: "Custom Aurora".to_string(),
            kind: ThemeKind::Dark,
            built_in: true,
            core: CoreThemeColors {
                bg: 0x10141d,
                sidebar: 0x151a26,
                panel: 0x19202e,
                border: 0x2a3447,
                text: 0xe2e8f0,
                muted: 0x94a3b8,
                accent: 0x38bdf8,
                success: 0x34d399,
                warning: 0xfbbf24,
                danger: 0xf87171,
                sql_keyword: 0xc084fc,
                sql_string: 0x34d399,
            },
            overrides: ThemeOverrides {
                sql_comment: Some(0x64748b),
                sql_function: Some(0x60a5fa),
                ..ThemeOverrides::default()
            },
        };

        let exported = export_theme_json(&orig).unwrap();
        let imported = import_theme_json(&exported, "Fallback", std::slice::from_ref(&orig.id)).unwrap();

        assert_eq!(imported.core, orig.core);
        assert_eq!(imported.overrides, orig.overrides);
        assert_eq!(imported.kind, orig.kind);
        assert_eq!(imported.name, orig.name);
        assert!(!imported.built_in);
        assert_ne!(imported.id, orig.id);
        assert_eq!(imported.id, "custom-aurora-2");

        // Built-in theme export also imports cleanly without colliding with built-in ID.
        let dracula = find_built_in("dracula").unwrap();
        let dracula_json = export_theme_json(&dracula).unwrap();
        let dracula_imported = import_theme_json(&dracula_json, "Fallback", &[]).unwrap();
        assert_eq!(dracula_imported.core, dracula.core);
        assert_eq!(dracula_imported.overrides, dracula.overrides);
        assert!(!dracula_imported.built_in);
        assert_ne!(dracula_imported.id, "dracula");
    }

    #[test]
    fn import_manta_json_trims_name_on_full_round_trip() {
        let mut orig = find_built_in("dracula").unwrap();
        orig.name = "  Spaced Dracula  ".to_string();
        let exported = export_theme_json(&orig).unwrap();
        let imported = import_theme_json(&exported, "Fallback", &[]).unwrap();
        assert_eq!(imported.name, "Spaced Dracula");
        assert_eq!(imported.id, "spaced-dracula");

        orig.name = "   ".to_string();
        let blank_exported = export_theme_json(&orig).unwrap();
        let blank_imported = import_theme_json(&blank_exported, "My Fallback", &[]).unwrap();
        assert_eq!(blank_imported.name, "My Fallback");
        assert_eq!(blank_imported.id, "my-fallback");
    }

    #[test]
    fn import_rejects_invalid_or_empty_json() {
        for bad in [
            "",
            "{ not valid json",
            "[]",
            "{}",
            r#"{"name": "Empty", "colors": {}, "tokenColors": []}"#,
            r#"{"name": "Broken Manta", "core": {"bg": 123}}"#,
        ] {
            assert!(
                import_theme_json(bad, "Fallback", &[]).is_err(),
                "expected Err for input {bad:?}"
            );
        }
    }
}
