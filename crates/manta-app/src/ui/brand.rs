//! Engine and agent icons, herdr style: a one-colour logo in `fg` on a tile in
//! the brand colour, or a multi-colour logo on a dark tile. Each brand sits
//! behind one table entry. Sources and terms: `assets/brand/NOTICE.md`.
//!
//! MS SQL and the engines related to Redis keep the letters fallback (no clean logo source). Aider and Devin keep
//! neutral Lucide icons.

use gpui_kit::assets::IconName;
use gpui_kit::component::IconNamed;
use gpui_kit::{AssetSource, SharedString};
use manta_core::agent::{AgentId, BuiltInAgent};
use manta_core::connection::EngineKind;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BrandIcon {
    /// One-colour SVG served by `MantaAssets`, drawn in `fg` on a rounded `bg` square.
    Mono {
        path: &'static str,
        fg: u32,
        bg: u32,
    },
    /// Multi-colour SVG served by `MantaAssets`, drawn as-is on a rounded `bg` square.
    Picture { path: &'static str, bg: u32 },
    /// A two-letter code in `fg` on a rounded `bg` square.
    Letters {
        text: &'static str,
        fg: u32,
        bg: u32,
    },
}

/// A Lucide icon or an agent logo. `Icon::new` draws either in one colour (the
/// logo's `glyph`); `components::logo_or` draws a multi-colour logo in its colours.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IconRef {
    Lucide(IconName),
    Logo {
        glyph: &'static str,
        tile: BrandIcon,
    },
}

impl From<IconName> for IconRef {
    fn from(icon: IconName) -> Self {
        Self::Lucide(icon)
    }
}

impl IconNamed for IconRef {
    fn path(self) -> SharedString {
        match self {
            Self::Lucide(icon) => icon.path(),
            Self::Logo { glyph, .. } => glyph.into(),
        }
    }
}

const WHITE: u32 = 0xffffff;
const INK: u32 = 0x1d1d1f;
const MYSQL_ORANGE: u32 = 0xe48e00;
/// herdr's tile behind agent logos.
const AGENT_TILE: u32 = 0x1c1d21;

pub fn engine_icon(e: EngineKind) -> BrandIcon {
    let (path, fg, bg) = match e {
        EngineKind::Postgres => ("brand/postgresql.svg", WHITE, 0x4169e1),
        EngineKind::MySql => ("brand/mysql.svg", WHITE, 0x4479a1),
        EngineKind::MariaDb => ("brand/mariadb.svg", WHITE, 0x003545),
        EngineKind::Sqlite => ("brand/sqlite.svg", WHITE, 0x003b57),
        EngineKind::ClickHouse => ("brand/clickhouse.svg", INK, 0xffcc01),
        EngineKind::DuckDb => ("brand/duckdb.svg", INK, 0xfff000),
        EngineKind::MongoDb => ("brand/mongodb.svg", WHITE, 0x47a248),
        EngineKind::Redis => ("brand/redis.svg", WHITE, 0xff4438),
        EngineKind::MsSql
        | EngineKind::Redshift
        | EngineKind::Doris
        | EngineKind::StarRocks
        | EngineKind::QuestDb
        | EngineKind::Trino
        | EngineKind::Presto
        | EngineKind::Druid
        | EngineKind::Pinot
        | EngineKind::Snowflake
        | EngineKind::BigQuery
        | EngineKind::Databricks
        | EngineKind::Athena
        | EngineKind::Valkey
        | EngineKind::KeyDb
        | EngineKind::Dragonfly => return brand_fallback(e),
    };
    BrandIcon::Mono { path, fg, bg }
}

/// Letter badge for any engine; used when a logo asset is absent.
/// Every `fg`/`bg` pair meets WCAG AA (4.5:1).
pub fn brand_fallback(e: EngineKind) -> BrandIcon {
    let (text, fg, bg) = match e {
        EngineKind::Postgres => ("PG", WHITE, 0x336791),
        // SQLite's dark navy: white on its light blue #0f80cc is only 4.2:1.
        EngineKind::Sqlite => ("SQ", WHITE, 0x003b57),
        EngineKind::MySql => ("My", INK, MYSQL_ORANGE),
        EngineKind::MariaDb => ("Ma", INK, MYSQL_ORANGE),
        EngineKind::MsSql => ("MS", WHITE, 0xcc2927),
        EngineKind::ClickHouse => ("CH", INK, 0xfaff69),
        EngineKind::DuckDb => ("DD", INK, 0xfff000),
        EngineKind::Redshift => ("RS", WHITE, 0x6d28d9),
        EngineKind::Doris => ("DR", WHITE, 0x0f766e),
        EngineKind::StarRocks => ("SR", WHITE, 0x1d4ed8),
        EngineKind::QuestDb => ("QD", WHITE, 0xbe185d),
        EngineKind::Trino => ("TR", WHITE, 0x9d174d),
        EngineKind::Presto => ("PR", WHITE, 0x1e40af),
        EngineKind::Druid => ("DU", WHITE, 0x0e7490),
        EngineKind::Pinot => ("PN", WHITE, 0x9a3412),
        EngineKind::Snowflake => ("SF", WHITE, 0x0369a1),
        EngineKind::BigQuery => ("BQ", WHITE, 0x1967d2),
        EngineKind::Databricks => ("DB", WHITE, 0xb91c1c),
        EngineKind::Athena => ("AT", WHITE, 0x5b21b6),
        EngineKind::MongoDb => ("MG", WHITE, 0x00684a),
        EngineKind::Redis => ("RD", WHITE, 0xa41e11),
        EngineKind::Valkey => ("VK", WHITE, 0x4338ca),
        EngineKind::KeyDb => ("KD", WHITE, 0x374151),
        EngineKind::Dragonfly => ("DF", WHITE, 0x7e22ce),
    };
    BrandIcon::Letters { text, fg, bg }
}

/// [`engine_icon`], falling back to [`brand_fallback`] when the logo is not in
/// `assets`. Views pass `cx.asset_source()`.
pub fn resolve_engine_icon(e: EngineKind, assets: &dyn AssetSource) -> BrandIcon {
    match engine_icon(e) {
        BrandIcon::Mono { path, .. } | BrandIcon::Picture { path, .. }
            if !matches!(assets.load(path), Ok(Some(_))) =>
        {
            brand_fallback(e)
        }
        icon => icon,
    }
}

/// An agent's logo tile and its one-colour glyph; `None` for agents without a logo.
fn agent_logo(agent: BuiltInAgent) -> Option<(BrandIcon, &'static str)> {
    let mono = |path, bg| {
        (
            BrandIcon::Mono {
                path,
                fg: WHITE,
                bg,
            },
            path,
        )
    };
    let picture = |path, glyph| {
        (
            BrandIcon::Picture {
                path,
                bg: AGENT_TILE,
            },
            glyph,
        )
    };
    Some(match agent {
        BuiltInAgent::ClaudeCode => picture("brand/claude-code.svg", "brand/claude-code.svg"),
        BuiltInAgent::Codex => picture("brand/codex.svg", "brand/codex-mono.svg"),
        BuiltInAgent::Antigravity => picture("brand/antigravity.svg", "brand/antigravity-mono.svg"),
        BuiltInAgent::GeminiCli => picture("brand/gemini-color.svg", "brand/gemini.svg"),
        BuiltInAgent::OpenCode => mono("brand/opencode.svg", AGENT_TILE),
        BuiltInAgent::CursorAgent => mono("brand/cursor.svg", AGENT_TILE),
        BuiltInAgent::Goose => mono("brand/goose.svg", AGENT_TILE),
        BuiltInAgent::Pi => mono("brand/pi.svg", AGENT_TILE),
        BuiltInAgent::Aider | BuiltInAgent::Devin => return None,
    })
}

/// The agent's logo tile, if it has a logo.
pub fn agent_brand(agent: BuiltInAgent) -> Option<BrandIcon> {
    agent_logo(agent).map(|(tile, _)| tile)
}

/// Icon for rows, tabs and menus: the agent's logo, else a Lucide icon.
pub fn agent_icon(id: &AgentId) -> IconRef {
    match id {
        AgentId::BuiltIn(agent) => match agent_logo(*agent) {
            Some((tile, glyph)) => IconRef::Logo { glyph, tile },
            None => IconRef::Lucide(IconName::Bot),
        },
        AgentId::CustomProfile(_) | AgentId::AdHocCustom => IconRef::Lucide(IconName::Terminal),
    }
}

/// Subtle accent hue (`0xRRGGBB`) for each built-in CLI agent's icon tile and badges.
pub const fn agent_accent_color(agent: BuiltInAgent) -> u32 {
    match agent {
        BuiltInAgent::ClaudeCode => 0xd97757,  // warm terracotta coral
        BuiltInAgent::Antigravity => 0x4f9cf9, // sky blue
        BuiltInAgent::Codex => 0x10b981,       // emerald
        BuiltInAgent::GeminiCli => 0x8b5cf6,   // violet
        BuiltInAgent::OpenCode => 0x38bdf8,    // cyan
        BuiltInAgent::CursorAgent => 0x60a5fa, // blue
        BuiltInAgent::Aider => 0x22c55e,       // green
        BuiltInAgent::Goose => 0xf59e0b,       // amber
        BuiltInAgent::Devin => 0x6366f1,       // indigo
        BuiltInAgent::Pi => 0xec4899,          // pink
    }
}
