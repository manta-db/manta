use manta_app::ui::tokens::{
    RADIUS_LG, RADIUS_MD, RADIUS_SM, canvas_color, field_fill, field_hover_fill, TAB_ROW_HEIGHT, TAB_FOOT, TAB_PAD_X, TAB_RADIUS, PANE_HEADER_HEIGHT,
    PANE_FOOTER_HEIGHT, STATUS_BAR_HEIGHT, SIDEBAR_HEADER_HEIGHT, CARD_GAP,
    BASE_REM_PX, DARK, DEFAULT_MONO_FONT_SIZE, EXPLORER_DEFAULT_WIDTH, EXPLORER_MAX_WIDTH,
    EXPLORER_MIN_WIDTH, GridDensity, LIGHT, MAX_MONO_FONT_SIZE, MIN_MONO_FONT_SIZE,
    MODAL_FOOTER_HEIGHT, MODAL_HEADER_HEIGHT, MODAL_LG_WIDTH, MODAL_MD_WIDTH, MODAL_SM_WIDTH,
    RIGHT_DOCK_DEFAULT_WIDTH, RIGHT_DOCK_MAX_WIDTH, RIGHT_DOCK_MIN_WIDTH,
    SUB_STRIP_HEIGHT, TypeRole, TAB_HEIGHT, SIDEBAR_FOOTER_HEIGHT, ROW_HEIGHT, SUB_ROW_HEIGHT,
    MENU_ITEM_HEIGHT, LIST_ROW_HEIGHT, INPUT_HEIGHT, INPUT_LARGE_HEIGHT, COMPACT_HEIGHT, CONTROL_HEIGHT,
    DIALOG_BUTTON_HEIGHT, ICON_BUTTON, ICON_BUTTON_SM, RADIUS_POPOVER, RADIUS_TAB, UiScale,
    blend_rgb, clamp_mono_font_size, contrast, control_fill, dialog_border, dialog_fill,
    dialog_hover, env_color, luminance, ui_rem_factor,
};
use manta_core::connection::EnvTag;

#[test]
fn tokens_match_spec() {
    assert_eq!(DARK.bg, 0x161618);
    assert_eq!(DARK.accent, 0xd97757);
    assert_eq!(DARK.accent_fill, 0xb4532f);
    assert_eq!(LIGHT.panel, 0xffffff);
    assert_eq!(LIGHT.accent_fill, 0xa94f2c);
    assert_eq!(env_color(EnvTag::Local), 0x22c55e);
    assert_eq!(env_color(EnvTag::Staging), 0xf59e0b);
    assert_eq!(env_color(EnvTag::Prod), 0xef4444);
}

#[test]
fn text_pairs_meet_aa() {
    for (name, p) in [("dark", DARK), ("light", LIGHT)] {
        let surfaces = [
            p.bg, p.sidebar, p.sidebar2, p.panel, p.tabbar, p.selected, p.hover, p.zebra, p.thead,
            p.popover,
        ];
        for s in surfaces {
            let r = contrast(p.text, s);
            assert!(r >= 4.5, "{name} text on {s:06x}: {r}");
        }
        // Secondary and status text sits on every surface (rows, headers, popovers,
        // selected/hovered rows), so each must pass on all of them.
        for (fg_name, fg) in [
            ("muted", p.muted),
            ("success", p.success),
            ("warning", p.warning),
            ("danger", p.danger),
        ] {
            for s in surfaces {
                let r = contrast(fg, s);
                assert!(r >= 4.5, "{name} {fg_name} on {s:06x}: {r}");
            }
        }
        // Staged cells: normal text on the accent tint over every row fill (plain, zebra,
        // hovered, selected) and over the row-detail panel (`sidebar`).
        for s in [p.panel, p.zebra, p.hover, p.selected, p.sidebar] {
            let tint = blend(p.staged, s, p.staged_bg_alpha);
            let r = contrast(p.text, tint);
            assert!(r >= 4.5, "{name} text on staged tint {tint:06x}: {r}");
        }
        let r = contrast(p.on_accent, p.accent_fill);
        assert!(r >= 4.5, "{name} on_accent/accent_fill: {r}");
        let r = contrast(0x1d1d1f, 0xe48e00);
        assert!(r >= 4.5, "mysql badge: {r}");
        let r = contrast(p.danger, p.panel);
        assert!(r >= 4.5, "{name} danger: {r}");
        for (surf_name, surf) in [("panel", p.panel), ("tabbar", p.tabbar)] {
            let r = contrast(p.staged_text, surf);
            assert!(r >= 4.5, "{name} staged_text on {surf_name}: {r}");
        }
    }
}

#[test]
fn unified_chrome_surfaces_meet_wcag_aa() {
    for (name, p) in [("dark", DARK), ("light", LIGHT)] {
        let chrome_surfaces = [
            ("tabbar", p.tabbar),
            ("sidebar", p.sidebar),
            ("sidebar2", p.sidebar2),
            ("panel", p.panel),
            ("thead", p.thead),
            ("popover", p.popover),
        ];
        for (surf_name, surface) in chrome_surfaces {
            let text_ratio = contrast(p.text, surface);
            assert!(
                text_ratio >= 4.5,
                "{name} text on {surf_name} ({surface:06x}): {text_ratio:.2}"
            );
            let muted_ratio = contrast(p.muted, surface);
            assert!(
                muted_ratio >= 4.5,
                "{name} muted on {surf_name} ({surface:06x}): {muted_ratio:.2}"
            );
        }
        for (surf_name, surface) in [("panel", p.panel), ("tabbar", p.tabbar)] {
            let staged_ratio = contrast(p.staged_text, surface);
            assert!(
                staged_ratio >= 4.5,
                "{name} staged_text on {surf_name} ({surface:06x}): {staged_ratio:.2}"
            );
        }
        let accent_ratio = contrast(p.on_accent, p.accent_fill);
        assert!(
            accent_ratio >= 4.5,
            "{name} on_accent on accent_fill: {accent_ratio:.2}"
        );
    }
}

#[test]
fn export_choice_marks_meet_non_text_contrast() {
    // The Export dialog's check boxes and radios sit on `popover`: their edge (`muted`
    // off, `accent` / `accent_fill` on) needs 3:1 there (the kit's `border` edge has 1.2:1).
    for (name, p) in [("dark", DARK), ("light", LIGHT)] {
        for (mark, c) in [
            ("muted", p.muted),
            ("accent", p.accent),
            ("accent_fill", p.accent_fill),
        ] {
            let r = contrast(c, p.popover);
            assert!(r >= 3.0, "{name} {mark} mark on popover: {r}");
        }
        let r = contrast(p.on_accent, p.accent_fill);
        assert!(r >= 3.0, "{name} check on accent_fill: {r}");
    }
}

#[test]
fn hover_differs_from_the_surfaces_it_lights() {
    // Connection rows sit on `sidebar` and inactive tabs on `tabbar`: hover must show there.
    for (name, p) in [("dark", DARK), ("light", LIGHT)] {
        assert_ne!(p.hover, p.sidebar, "{name}");
        assert_ne!(p.hover, p.tabbar, "{name}");
    }
}

#[test]
fn layout_dimension_tokens_match_spec() {
    assert_eq!((RADIUS_SM, RADIUS_MD, RADIUS_POPOVER, RADIUS_TAB, RADIUS_LG), (4.0, 7.0, 8.0, 9.0, 11.0));
    assert_eq!(SUB_STRIP_HEIGHT, 34.0);
    assert_eq!(MODAL_HEADER_HEIGHT, 44.0);
    assert_eq!(MODAL_FOOTER_HEIGHT, 46.0);
    assert_eq!(MODAL_SM_WIDTH, 420.0);
    assert_eq!(MODAL_MD_WIDTH, 560.0);
    assert_eq!(MODAL_LG_WIDTH, 760.0);
    assert_eq!((EXPLORER_DEFAULT_WIDTH, EXPLORER_MIN_WIDTH, EXPLORER_MAX_WIDTH), (268.0, 180.0, 480.0));
    assert_eq!(RIGHT_DOCK_DEFAULT_WIDTH, 320.0);
    assert_eq!(
        (TAB_ROW_HEIGHT, TAB_HEIGHT, PANE_HEADER_HEIGHT, PANE_FOOTER_HEIGHT, STATUS_BAR_HEIGHT,
         SIDEBAR_HEADER_HEIGHT, SIDEBAR_FOOTER_HEIGHT, CARD_GAP),
        (46.0, 35.0, 32.0, 26.0, 28.0, 46.0, 32.0, 8.0)
    );
    assert_eq!(
        (ROW_HEIGHT, SUB_ROW_HEIGHT, MENU_ITEM_HEIGHT, LIST_ROW_HEIGHT, INPUT_HEIGHT, INPUT_LARGE_HEIGHT),
        (30.0, 26.0, 31.0, 32.0, 32.0, 36.0)
    );
    assert_eq!(
        (COMPACT_HEIGHT, CONTROL_HEIGHT, DIALOG_BUTTON_HEIGHT, ICON_BUTTON, ICON_BUTTON_SM),
        (22.0, 28.0, 32.0, 26.0, 20.0)
    );
    assert_eq!(RIGHT_DOCK_MIN_WIDTH, 280.0);
    assert_eq!(RIGHT_DOCK_MAX_WIDTH, 560.0);
}

#[test]
fn canvas_is_darker_than_bg_and_keeps_text_aa_on_every_builtin_theme() {
    for def in manta_app::ui::theme_catalog::built_in_themes() {
        let p = manta_app::ui::theme_catalog::derive_palette(&def);
        let c = canvas_color(&p);
        assert_ne!(c, p.bg, "{}", def.name);
        assert!(luminance(c) < luminance(p.bg), "{}", def.name);
        assert!(contrast(p.text, c) >= 4.5 && contrast(p.muted, c) >= 4.5, "{}", def.name);
    }
}

#[test]
fn text_keeps_aa_on_settings_group_fill_on_every_builtin_theme() {
    // Settings cards fill with `bg` inside the `dialog_fill` dialog.
    for def in manta_app::ui::theme_catalog::built_in_themes() {
        let p = manta_app::ui::theme_catalog::derive_palette(&def);
        let (t, m) = (contrast(p.text, p.bg), contrast(p.muted, p.bg));
        assert!(t >= 4.5 && m >= 4.5, "{}: text {t} / muted {m} on bg", def.name);
    }
}

#[test]
fn dialog_tokens_derive_from_bg() {
    assert_eq!(dialog_fill(&DARK), blend_rgb(0xffffff, DARK.bg, 0.06));
    assert_eq!(control_fill(&DARK), blend_rgb(0xffffff, DARK.bg, 0.09));
    assert_eq!(dialog_fill(&LIGHT), LIGHT.bg);
    assert_eq!(control_fill(&LIGHT), blend_rgb(0x000000, LIGHT.bg, 0.035));
    for p in [&DARK, &LIGHT] {
        assert_ne!(dialog_hover(p), dialog_fill(p));
        assert_ne!(dialog_border(p), dialog_hover(p));
    }
}

#[test]
fn text_keeps_aa_on_dialog_fills_on_every_builtin_theme() {
    for def in manta_app::ui::theme_catalog::built_in_themes() {
        let p = manta_app::ui::theme_catalog::derive_palette(&def);
        for (name, fill) in [
            ("dialog", dialog_fill(&p)),
            ("control", control_fill(&p)),
            ("hover", dialog_hover(&p)),
        ] {
            let (t, m) = (contrast(p.text, fill), contrast(p.muted, fill));
            assert!(t >= 4.5 && m >= 4.5, "{} {name}: text {t} / muted {m}", def.name);
        }
    }
}

#[test]
fn muted_text_keeps_aa_on_search_field_fills_on_every_builtin_theme() {
    for def in manta_app::ui::theme_catalog::built_in_themes() {
        let p = manta_app::ui::theme_catalog::derive_palette(&def);
        for (name, fill) in [("fill", field_fill(&p)), ("hover", field_hover_fill(&p))] {
            let c = contrast(p.muted, fill);
            assert!(c >= 4.5, "{} {name}: muted/field contrast {c}", def.name);
        }
    }
}

#[test]
fn grid_density_metrics_and_toggle() {
    assert_eq!(GridDensity::default(), GridDensity::Standard);
    assert_eq!(
        (
            GridDensity::Standard.row_height(),
            GridDensity::Standard.mono_size(),
            GridDensity::Standard.cell_px(),
        ),
        (32.0, 14.0, 10.0)
    );
    assert_eq!(
        (
            GridDensity::Compact.row_height(),
            GridDensity::Compact.mono_size(),
            GridDensity::Compact.cell_px(),
        ),
        (26.0, 13.0, 8.0)
    );
    assert_eq!(GridDensity::Standard.toggled(), GridDensity::Compact);
    assert_eq!(GridDensity::Compact.toggled(), GridDensity::Standard);
}

#[test]
fn type_role_scale_floor_and_ordering() {
    assert_eq!(BASE_REM_PX, 13.0);
    assert!((ui_rem_factor(BASE_REM_PX) - 1.0).abs() < 1e-6);
    for role in TypeRole::ALL {
        assert!(role.px_at_100() >= 11.0, "{role:?} below 11px floor");
        assert!((role.rem_factor() * BASE_REM_PX - role.px_at_100()).abs() < 1e-4);
    }
    assert!(TypeRole::PageTitle.px_at_100() > TypeRole::ModalTitle.px_at_100());
    assert_eq!(TypeRole::ModalTitle.px_at_100(), 15.0);
    assert!(TypeRole::ModalTitle.px_at_100() > TypeRole::SectionTitle.px_at_100());
    assert!(TypeRole::SectionTitle.px_at_100() > TypeRole::Body.px_at_100());
    assert_eq!(TypeRole::Menu.px_at_100(), 12.8);
    assert_eq!(TypeRole::Control.px_at_100(), 12.5);
    assert!(TypeRole::Body.px_at_100() > TypeRole::Menu.px_at_100());
    assert!(TypeRole::Menu.px_at_100() > TypeRole::Control.px_at_100());
    assert!(TypeRole::Control.px_at_100() > TypeRole::Secondary.px_at_100());
    assert!(TypeRole::Secondary.px_at_100() > TypeRole::GroupLabel.px_at_100());
    assert_eq!(TypeRole::GroupLabel.px_at_100(), 11.5);
    assert_eq!(TypeRole::Micro.px_at_100(), 11.0);
    assert_eq!(TypeRole::ALL.len(), 10);
}

#[test]
fn type_role_weights_follow_herdr() {
    use TypeRole::*;
    for r in [Body, Secondary, Menu, Control] {
        assert_eq!(r.weight(), 400, "{r:?}");
    }
    for r in [GroupLabel, Micro] {
        assert_eq!(r.weight(), 500, "{r:?}");
    }
    for r in [PageTitle, ModalTitle, SectionTitle, ColHeader] {
        assert_eq!(r.weight(), 600, "{r:?}");
    }
}

#[test]
fn ui_scale_stepping_and_factors() {
    assert_eq!(UiScale::default(), UiScale::S100);
    assert_eq!(UiScale::ALL.len(), 5);
    assert_eq!(UiScale::S90.step_down(), UiScale::S90);
    assert_eq!(UiScale::S100.step_up(), UiScale::S110);
    assert_eq!(UiScale::S130.step_up(), UiScale::S130);
    assert_eq!(UiScale::S110.percent(), 110);
    assert_eq!(UiScale::S110.label(), "110%");
    assert!((UiScale::S130.factor() - 1.3).abs() < 1e-5);
    assert_eq!(UiScale::from_percent(120), Some(UiScale::S120));
    assert_eq!(UiScale::from_percent(500), None);
    assert_eq!(serde_json::from_str::<UiScale>("120").unwrap(), UiScale::S120);
    assert_eq!(serde_json::from_str::<UiScale>("\"s120\"").unwrap(), UiScale::S120);
    assert_eq!(serde_json::to_string(&UiScale::S110).unwrap(), "\"s110\"");
    assert!(serde_json::from_str::<UiScale>("500").is_err());
}

#[test]
fn mono_font_size_clamping() {
    assert_eq!(DEFAULT_MONO_FONT_SIZE, 14.0);
    assert_eq!(MIN_MONO_FONT_SIZE, 12.0);
    assert_eq!(MAX_MONO_FONT_SIZE, 18.0);
    assert_eq!(clamp_mono_font_size(f32::NAN), 14.0);
    assert_eq!(clamp_mono_font_size(f32::INFINITY), 14.0);
    assert_eq!(clamp_mono_font_size(8.0), 12.0);
    assert_eq!(clamp_mono_font_size(24.0), 18.0);
    assert_eq!(clamp_mono_font_size(14.3), 14.5);
}

#[test]
fn palette_is_dark_and_metrics_at_extremes() {
    let std_def = GridDensity::Standard.metrics(13.0, 1.0);
    assert_eq!((std_def.mono_px, std_def.row_height, std_def.cell_px), (13.0, 32.0, 10.0));
    assert_eq!(std_def.row_num_px, 11.5);
    let cmp_def = GridDensity::Compact.metrics(13.0, 1.0);
    assert_eq!((cmp_def.mono_px, cmp_def.row_height, cmp_def.cell_px), (12.0, 26.0, 8.0));
    let max_m = GridDensity::Standard.metrics(18.0, 1.3);
    assert_eq!(max_m.row_height, 39.0);
    assert!(max_m.header_height >= 37.0);
    assert!(max_m.char_px > std_def.char_px);
    assert!(max_m.type_char_px > std_def.type_char_px);
    assert!(DARK.is_dark() && !LIGHT.is_dark());
    assert!(luminance(DARK.bg) < 0.5);
    assert!(luminance(LIGHT.bg) >= 0.5);
    assert_eq!(blend_rgb(0xffffff, 0x000000, 0.5), 0x808080);
}

#[test]
fn no_sub_11px_hardcoded_text_outside_zoomed_canvases() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let zoomed_canvases = [
        src.join("views/er_diagram.rs"),
        src.join("views/plan_panel.rs"),
    ];
    let mut files = Vec::new();
    collect_rs(&src, &mut files);
    files.sort();

    let mut offenders = Vec::new();
    for file in files {
        let is_zoomed_canvas = zoomed_canvases.iter().any(|p| p == &file);
        let text = std::fs::read_to_string(&file).unwrap();
        for (i, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if !is_zoomed_canvas
                && [".text_size(px(9", ".text_size(px(10", ".text_size(px(11"]
                    .iter()
                    .any(|pat| line.contains(pat))
            {
                offenders.push(format!("{}:{}: {trimmed}", file.display(), i + 1));
            }
            if [".text_xs()", ".text_sm()", ".text_base()", "FontWeight::BOLD"]
                .iter()
                .any(|pat| line.contains(pat))
            {
                offenders.push(format!("{}:{}: {trimmed}", file.display(), i + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "disallowed legacy typography or sub-11px hardcoded text:\n{}",
        offenders.join("\n")
    );
}

/// gpui-component's XSmall renders text at 0.75rem (9.75px at the 13px base),
/// under the 11px floor. `.xsmall()` stays legal only on chains that carry no
/// text: bare `Icon::new(..)`. Buttons take a `ButtonSize` instead.
#[test]
fn no_xsmall_on_text_bearing_widgets() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs(&src, &mut files);
    files.sort();

    let mut offenders = Vec::new();
    let mut allowed = 0;
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        let masked = mask_strings_and_comments(&text);
        for (at, _) in masked.match_indices(".xsmall()") {
            let head = chain_head(&masked, at);
            if head.starts_with("Icon::new(") {
                allowed += 1;
            } else {
                let line = text[..at].matches('\n').count() + 1;
                offenders.push(format!("{}:{line}", file.display()));
            }
        }
    }
    assert!(allowed > 0, "chain_head no longer finds Icon::new chains");
    assert!(
        offenders.is_empty(),
        ".xsmall() renders text under 11px; use .small():\n{}",
        offenders.join("\n")
    );
}

/// Every button is a `MantaButton`. The library's buttons stay inside
/// `ui/button.rs` and `ui/menu/`.
#[test]
fn no_library_button_outside_ui() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let button_rs = src.join("ui/button.rs");
    let menu_dir = src.join("ui/menu");
    let mut files = Vec::new();
    collect_rs(&src, &mut files);
    files.sort();

    let mut offenders = Vec::new();
    for file in files {
        if file == button_rs || file.starts_with(&menu_dir) {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for (i, line) in text.lines().enumerate() {
            if !line.contains("component::button::") {
                continue;
            }
            offenders.push(format!("{}:{}: {}", file.display(), i + 1, line.trim()));
        }
    }
    assert!(
        offenders.is_empty(),
        "use ui::button::MantaButton, not the library button:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn no_library_menu_outside_ui() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let menu_dir = src.join("ui/menu");
    let mut files = Vec::new();
    collect_rs(&src, &mut files);
    files.sort();

    let mut offenders = Vec::new();
    for file in files {
        if file.starts_with(&menu_dir) {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for (i, line) in text.lines().enumerate() {
            if line.contains("component::menu::") {
                offenders.push(format!("{}:{}: {}", file.display(), i + 1, line.trim()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "use ui::menu::Menu, not the library menu:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn chain_head_finds_the_receiver_of_a_call() {
    let m = |s: &str| chain_head(s, s.find(".xsmall()").unwrap()).to_string();
    assert!(m("x.child(icon_button(\"a\", I, \"b\")\n  .xsmall())").starts_with("icon_button("));
    assert!(m("Button::new(\"a\").child(Icon::new(I)).xsmall()").starts_with("Button::new("));
    assert!(m("_ => icon_button(a).xsmall()").starts_with("icon_button("));
    let masked = mask_strings_and_comments("Button::new(\"(\").xsmall() // )");
    assert!(m(&masked).starts_with("Button::new("));
}

/// Blanks string literal contents and `//` comments so brackets inside them
/// don't unbalance `chain_head`. Byte offsets are preserved.
fn mask_strings_and_comments(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = b.to_vec();
    let mut i = 0;
    while i < b.len() {
        if b[i..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                out[i] = b' ';
                i += 1;
            }
        } else if b[i] == b'"' {
            i += 1;
            while i < b.len() && b[i] != b'"' {
                let step = if b[i] == b'\\' { 2 } else { 1 };
                for k in i..(i + step).min(b.len()) {
                    if b[k] != b'\n' {
                        out[k] = b' ';
                    }
                }
                i += step;
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    // Every byte of a blanked char becomes a space, so this stays valid UTF-8.
    String::from_utf8(out).unwrap()
}

/// Start of the method chain whose call sits at byte `at`: walks back over
/// balanced brackets to the enclosing `(`, `,`, `;`, `=` or `=>`.
fn chain_head(s: &str, at: usize) -> &str {
    let b = s.as_bytes();
    let (mut depth, mut i) = (0, at);
    while i > 0 {
        match b[i - 1] {
            b')' | b']' | b'}' => depth += 1,
            b'(' | b'[' | b'{' if depth == 0 => break,
            b'(' | b'[' | b'{' => depth -= 1,
            b',' | b';' | b'=' if depth == 0 => break,
            _ => {}
        }
        i -= 1;
    }
    s[i..at].trim_start().trim_start_matches('>').trim_start()
}

#[test]
fn no_literal_corner_radii_outside_zoomed_canvases() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let zoomed_canvases = [
        src.join("views/er_diagram.rs"),
        src.join("views/plan_panel.rs"),
    ];
    let mut files = Vec::new();
    collect_rs(&src, &mut files);
    files.sort();

    let mut offenders = Vec::new();
    for file in files {
        let is_zoomed_canvas = zoomed_canvases.iter().any(|p| p == &file);
        let text = std::fs::read_to_string(&file).unwrap();
        for (i, line) in text.lines().enumerate() {
            let literal = !is_zoomed_canvas
                && line.match_indices(".rounded(px(").any(|(at, pat)| {
                    line[at + pat.len()..].starts_with(|c: char| c.is_ascii_digit())
                });
            let legacy = [
                ".rounded_sm()",
                ".rounded_md()",
                ".rounded_lg()",
                ".rounded_xl()",
            ]
            .iter()
            .any(|pat| line.contains(pat));
            if literal || legacy {
                offenders.push(format!("{}:{}: {}", file.display(), i + 1, line.trim()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "use CornerExt (corner_sm/md/lg) or rounded_full():\n{}",
        offenders.join("\n")
    );
}

fn collect_rs(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_rs(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// `fg` composited at `alpha` over the opaque `bg`.
fn blend(fg: u32, bg: u32, alpha: f32) -> u32 {
    let ch = |shift: u32| {
        let f = ((fg >> shift) & 0xff) as f32;
        let b = ((bg >> shift) & 0xff) as f32;
        ((f * alpha + b * (1.0 - alpha)).round() as u32) << shift
    };
    ch(16) | ch(8) | ch(0)
}

#[test]
fn sheet_tab_metrics_match_herdr() {
    assert_eq!((TAB_HEIGHT, TAB_FOOT, TAB_PAD_X, TAB_RADIUS), (35., 9., 13., 9.));
    // Manta's row is 46 (it lines up with the sidebar header), 4 taller than herdr's 42.
    assert_eq!(TAB_ROW_HEIGHT - TAB_HEIGHT, 11.);
}
