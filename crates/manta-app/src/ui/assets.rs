//! Embedded assets: brand logos and fonts (in this crate's `assets/`), and the
//! full Lucide icon catalog from `gpui-kit-assets`.

use std::borrow::Cow;

use gpui_kit::assets::AllAssets;
use gpui_kit::{App, AssetSource, Result, SharedString};

/// Embedded Manta app logo used in the sidebar header.
pub const APP_LOGO_ASSET: &str = "logo/manta.png";

const LOGO: &[(&str, &[u8])] = &[(
    APP_LOGO_ASSET,
    include_bytes!("../../assets/logo/desktop/manta-64.png"),
)];

macro_rules! brand {
    ($name:literal) => {
        (
            concat!("brand/", $name, ".svg"),
            include_bytes!(concat!("../../assets/brand/", $name, ".svg")) as &[u8],
        )
    };
}

/// Engine and agent logos (see `assets/brand/NOTICE.md`).
const BRAND: &[(&str, &[u8])] = &[
    brand!("postgresql"),
    brand!("mysql"),
    brand!("mariadb"),
    brand!("sqlite"),
    brand!("clickhouse"),
    brand!("duckdb"),
    brand!("mongodb"),
    brand!("redis"),
    brand!("claude-code"),
    brand!("codex"),
    brand!("codex-mono"),
    brand!("antigravity"),
    brand!("antigravity-mono"),
    brand!("gemini"),
    brand!("gemini-color"),
    brand!("opencode"),
    brand!("cursor"),
    brand!("goose"),
    brand!("pi"),
];

/// Concave feet beside the active tab (herdr `sheet-tabs`).
pub const TAB_FOOT_LEFT_ASSET: &str = "icons/tab-foot-left.svg";
pub const TAB_FOOT_RIGHT_ASSET: &str = "icons/tab-foot-right.svg";

const TAB_FEET: &[(&str, &[u8])] = &[
    (
        TAB_FOOT_LEFT_ASSET,
        include_bytes!("../../assets/icons/tab-foot-left.svg"),
    ),
    (
        TAB_FOOT_RIGHT_ASSET,
        include_bytes!("../../assets/icons/tab-foot-right.svg"),
    ),
];

/// Geist (UI) and JetBrains Mono (code), SIL OFL 1.1 (licences beside the files).
pub const FONTS: &[(&str, &[u8])] = &[
    (
        "Geist-Regular.ttf",
        include_bytes!("../../assets/fonts/Geist-Regular.ttf"),
    ),
    (
        "Geist-Medium.ttf",
        include_bytes!("../../assets/fonts/Geist-Medium.ttf"),
    ),
    (
        "Geist-SemiBold.ttf",
        include_bytes!("../../assets/fonts/Geist-SemiBold.ttf"),
    ),
    (
        "Geist-Italic.ttf",
        include_bytes!("../../assets/fonts/Geist-Italic.ttf"),
    ),
    (
        "Geist-MediumItalic.ttf",
        include_bytes!("../../assets/fonts/Geist-MediumItalic.ttf"),
    ),
    (
        "JetBrainsMono-Regular.ttf",
        include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf"),
    ),
    (
        "JetBrainsMono-Italic.ttf",
        include_bytes!("../../assets/fonts/JetBrainsMono-Italic.ttf"),
    ),
    (
        "JetBrainsMono-Medium.ttf",
        include_bytes!("../../assets/fonts/JetBrainsMono-Medium.ttf"),
    ),
    (
        "JetBrainsMono-Bold.ttf",
        include_bytes!("../../assets/fonts/JetBrainsMono-Bold.ttf"),
    ),
];

/// Asset source for the app: `brand/*` from this crate, everything else
/// (the `icons/*.svg` used by `IconName`) from the full Lucide catalog.
pub struct MantaAssets;

impl AssetSource for MantaAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path.starts_with("logo/") {
            return Ok(LOGO
                .iter()
                .find(|(p, _)| *p == path)
                .map(|(_, bytes)| Cow::Borrowed(*bytes)));
        }
        if path.starts_with("brand/") {
            return Ok(BRAND
                .iter()
                .find(|(p, _)| *p == path)
                .map(|(_, bytes)| Cow::Borrowed(*bytes)));
        }
        if let Some((_, bytes)) = TAB_FEET.iter().find(|(p, _)| *p == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        AllAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths: Vec<SharedString> = LOGO
            .iter()
            .chain(BRAND.iter())
            .chain(TAB_FEET.iter())
            .filter(|(p, _)| p.starts_with(path))
            .map(|(p, _)| SharedString::from(*p))
            .collect();
        paths.extend(AllAssets.list(path)?);
        Ok(paths)
    }
}

/// Registers the embedded fonts. On error the caller keeps the system fonts.
pub fn register_fonts(cx: &App) -> std::result::Result<(), String> {
    let text = cx.text_system();
    text.add_fonts(FONTS.iter().map(|(_, b)| Cow::Borrowed(*b)).collect())
        .map_err(|e| e.to_string())?;
    let names = text.all_font_names();
    for family in ["Geist", "JetBrains Mono"] {
        if !names.iter().any(|n| n == family) {
            return Err(format!(
                "font family {family:?} not available after loading"
            ));
        }
    }
    Ok(())
}
