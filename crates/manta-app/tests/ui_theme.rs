use std::path::Path;

use gpui_kit::AssetSource;
use gpui_kit::assets::IconName;
use manta_app::ui::assets::{APP_LOGO_ASSET, FONTS, MantaAssets};
use gpui_kit::component::IconNamed as _;
use manta_app::ui::brand::{
    BrandIcon, IconRef, agent_brand, agent_icon, brand_fallback, engine_icon, resolve_engine_icon,
};
use manta_app::ui::prefs::ThemePref;
use manta_app::ui::theme_runtime::{component_colors, resolve_palette};
use manta_app::ui::tokens::{DARK, LIGHT, contrast};
use manta_core::agent::{AgentId, BuiltInAgent};
use manta_core::connection::EngineKind;

const ENGINES: &[EngineKind] = EngineKind::ALL;

#[test]
fn resolve_palette_follows_appearance() {
    assert_eq!(resolve_palette(ThemePref::System, true), &DARK);
    assert_eq!(resolve_palette(ThemePref::System, false), &LIGHT);
    for os_dark in [true, false] {
        assert_eq!(resolve_palette(ThemePref::Dark, os_dark), &DARK);
        assert_eq!(resolve_palette(ThemePref::Light, os_dark), &LIGHT);
    }
}

#[test]
fn component_colors_from_tokens() {
    for (name, p) in [("dark", DARK), ("light", LIGHT)] {
        let c = component_colors(&p);
        assert_eq!(c.background, p.bg, "{name}");
        assert_eq!(c.foreground, p.text, "{name}");
        assert_eq!(c.primary, p.accent_fill, "{name}");
        assert_eq!(c.primary_foreground, 0xffffff, "{name}");
        assert_eq!(c.border, p.border, "{name}");
        assert_eq!(c.muted_foreground, p.muted, "{name}");
        assert_eq!(c.ring, p.accent, "{name}");
        // Every filled button state keeps its label at AA.
        for (state, fg, bg) in [
            ("primary", c.primary_foreground, c.primary),
            ("primary_hover", c.primary_foreground, c.primary_hover),
            ("primary_active", c.primary_foreground, c.primary_active),
            ("danger", c.danger_foreground, c.danger),
            ("danger_hover", c.danger_foreground, c.danger_hover),
            ("danger_active", c.danger_foreground, c.danger_active),
            ("warning", c.warning_foreground, c.warning),
            ("warning_active", c.warning_foreground, c.warning_active),
            ("success", c.success_foreground, c.success),
            ("success_active", c.success_foreground, c.success_active),
            ("secondary", c.secondary_foreground, c.secondary),
            ("secondary_hover", c.secondary_foreground, c.secondary_hover),
            ("accent", c.accent_foreground, c.accent),
            ("popover", c.popover_foreground, c.popover),
            ("tab", c.tab_foreground, c.tab),
            ("tab_active", c.tab_active_foreground, c.tab_active),
        ] {
            let r = contrast(fg, bg);
            assert!(r >= 4.5, "{name} {state}: {fg:06x} on {bg:06x} = {r}");
        }
    }
}

#[test]
fn brand_icon_table() {
    assert_eq!(
        engine_icon(EngineKind::Postgres),
        BrandIcon::Mono {
            path: "brand/postgresql.svg",
            fg: 0xffffff,
            bg: 0x4169e1
        }
    );
    assert!(matches!(engine_icon(EngineKind::MsSql), BrandIcon::Letters { .. }));
    assert!(matches!(engine_icon(EngineKind::Redshift), BrandIcon::Letters { .. }));
    assert!(matches!(engine_icon(EngineKind::Doris), BrandIcon::Letters { .. }));
    assert!(matches!(engine_icon(EngineKind::StarRocks), BrandIcon::Letters { .. }));
    assert!(matches!(engine_icon(EngineKind::QuestDb), BrandIcon::Letters { .. }));
    assert!(matches!(engine_icon(EngineKind::Trino), BrandIcon::Letters { .. }));
    assert!(matches!(engine_icon(EngineKind::Presto), BrandIcon::Letters { .. }));
    assert!(matches!(engine_icon(EngineKind::Druid), BrandIcon::Letters { .. }));
    assert!(matches!(engine_icon(EngineKind::Pinot), BrandIcon::Letters { .. }));
    assert!(matches!(engine_icon(EngineKind::Snowflake), BrandIcon::Letters { .. }));
    assert!(matches!(engine_icon(EngineKind::BigQuery), BrandIcon::Letters { .. }));
    assert!(matches!(engine_icon(EngineKind::Databricks), BrandIcon::Letters { .. }));
    assert!(matches!(engine_icon(EngineKind::Athena), BrandIcon::Letters { .. }));
    // Every logo the tables name is embedded, and a one-colour logo stays visible on
    // its tile (WCAG 1.4.11 non-text contrast, 3:1).
    let tiles = ENGINES
        .iter()
        .copied()
        .map(engine_icon)
        .chain(BuiltInAgent::ALL.into_iter().filter_map(agent_brand));
    for icon in tiles {
        let path = match icon {
            BrandIcon::Mono { path, fg, bg } => {
                let r = contrast(fg, bg);
                assert!(r >= 3.0, "{path}: {fg:06x} on {bg:06x} = {r}");
                path
            }
            BrandIcon::Picture { path, .. } => path,
            BrandIcon::Letters { .. } => continue,
        };
        let bytes = MantaAssets.load(path).unwrap().expect(path);
        assert!(bytes.windows(4).any(|w| w == b"<svg"), "{path}");
    }
    // Agents: a logo glyph where one ships, else a Lucide icon; every path loads.
    assert_eq!(
        agent_icon(&AgentId::BuiltIn(BuiltInAgent::Codex)).path(),
        "brand/codex-mono.svg"
    );
    assert_eq!(
        agent_icon(&AgentId::BuiltIn(BuiltInAgent::Aider)),
        IconRef::Lucide(IconName::Bot)
    );
    for id in BuiltInAgent::ALL
        .into_iter()
        .map(AgentId::BuiltIn)
        .chain([
            AgentId::CustomProfile("p1".into()),
            AgentId::AdHocCustom,
        ])
    {
        let path = agent_icon(&id).path();
        assert!(MantaAssets.load(&path).unwrap().is_some(), "{id:?}: {path}");
    }
    // App logo asset is embedded as a valid PNG.
    let logo_bytes = MantaAssets
        .load(APP_LOGO_ASSET)
        .unwrap()
        .expect(APP_LOGO_ASSET);
    assert!(logo_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
}

#[test]
fn brand_icon_falls_back() {
    assert!(MantaAssets.load("brand/missing.svg").unwrap().is_none());
    // Icons still come from the Lucide catalog.
    assert!(
        MantaAssets
            .load(&IconName::Database.path())
            .unwrap()
            .is_some()
    );
    for &e in ENGINES {
        let fallback = brand_fallback(e);
        let BrandIcon::Letters { text, fg, bg } = fallback else {
            panic!("{e:?}: fallback must be letters");
        };
        assert_eq!(text.chars().count(), 2, "{e:?}");
        let r = contrast(fg, bg);
        assert!(r >= 4.5, "{e:?} letters {fg:06x} on {bg:06x}: {r}");
        // With no logo assets available, views get the letters.
        let expected = match engine_icon(e) {
            BrandIcon::Mono { .. } | BrandIcon::Picture { .. } => fallback,
            other => other,
        };
        assert_eq!(resolve_engine_icon(e, &()), expected, "{e:?}");
        assert_eq!(resolve_engine_icon(e, &MantaAssets), engine_icon(e));
    }
}

#[test]
fn fonts_register_or_fallback() {
    // The grid draws NULL in italic and headers in medium weight; GPUI never synthesises
    // either, so the real faces must be embedded.
    let names: Vec<&str> = FONTS.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        [
            "Geist-Regular.ttf",
            "Geist-Medium.ttf",
            "Geist-SemiBold.ttf",
            "Geist-Italic.ttf",
            "Geist-MediumItalic.ttf",
            "JetBrainsMono-Regular.ttf",
            "JetBrainsMono-Italic.ttf",
            "JetBrainsMono-Medium.ttf",
            "JetBrainsMono-Bold.ttf",
        ]
    );
    for (name, bytes) in FONTS {
        assert!(bytes.len() > 1024, "{name} is empty");
        let magic = &bytes[..4];
        assert!(
            magic == [0x00, 0x01, 0x00, 0x00] || magic == b"OTTO" || magic == b"true",
            "{name}: not TrueType/OpenType ({magic:02x?})"
        );
    }
}

#[test]
fn no_hardcoded_colours() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs(&src, &mut files);
    let mut offenders = Vec::new();
    for file in files {
        // `src/ui/` owns the tokens and colour helpers.
        if file.starts_with(src.join("ui")) {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for (i, line) in text.lines().enumerate() {
            if ["rgb(0x", "rgba(0x", "hsla("]
                .iter()
                .any(|pat| line.contains(pat))
            {
                offenders.push(format!("{}:{}: {}", file.display(), i + 1, line.trim()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "hard-coded colours:\n{}",
        offenders.join("\n")
    );
}

fn collect_rs(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_rs(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}
