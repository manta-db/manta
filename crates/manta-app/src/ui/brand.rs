//! Engine and agent icons. Each brand sits behind one table entry, so switching
//! between an official logo and a neutral icon is a one-line change.
//!
//! PostgreSQL and MariaDB use their official, unmodified logos. SQLite uses the
//! letters fallback (its logo is a wide wordmark, unreadable at badge size). MySQL
//! uses the Lucide database glyph on MySQL orange (no dolphin: Oracle restricts
//! the logo). Agents use neutral Lucide icons (no third-party logos).

use gpui_kit::AssetSource;
use gpui_kit::assets::IconName;
use manta_core::agent::{AgentId, BuiltInAgent};
use manta_core::connection::EngineKind;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BrandIcon {
    /// Multi-colour SVG served by `MantaAssets` at this path.
    Svg(&'static str),
    /// A Lucide icon in `fg` on a rounded `bg` square.
    Glyph { icon: IconName, fg: u32, bg: u32 },
    /// A two-letter code in `fg` on a rounded `bg` square.
    Letters {
        text: &'static str,
        fg: u32,
        bg: u32,
    },
}

const WHITE: u32 = 0xffffff;
const INK: u32 = 0x1d1d1f;
const MYSQL_ORANGE: u32 = 0xe48e00;

pub fn engine_icon(e: EngineKind) -> BrandIcon {
    match e {
        EngineKind::Postgres => BrandIcon::Svg("brand/postgresql.svg"),
        EngineKind::MariaDb => BrandIcon::Svg("brand/mariadb.svg"),
        EngineKind::MySql => BrandIcon::Glyph {
            icon: IconName::Database,
            fg: INK,
            bg: MYSQL_ORANGE,
        },
        _ => brand_fallback(e),
    }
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
        EngineKind::MongoDb => ("MG", WHITE, 0x00684a),
        EngineKind::Redis => ("RD", WHITE, 0xa41e11),
    };
    BrandIcon::Letters { text, fg, bg }
}

/// [`engine_icon`], falling back to [`brand_fallback`] when the logo is not in
/// `assets`. Views pass `cx.asset_source()`.
pub fn resolve_engine_icon(e: EngineKind, assets: &dyn AssetSource) -> BrandIcon {
    match engine_icon(e) {
        BrandIcon::Svg(path) if !matches!(assets.load(path), Ok(Some(_))) => brand_fallback(e),
        icon => icon,
    }
}

pub fn agent_icon(id: &AgentId) -> IconName {
    match id {
        AgentId::BuiltIn(BuiltInAgent::ClaudeCode) => IconName::Bot,
        AgentId::BuiltIn(BuiltInAgent::Codex) => IconName::SquareTerminal,
        AgentId::BuiltIn(BuiltInAgent::GeminiCli) => IconName::Sparkles,
        AgentId::BuiltIn(BuiltInAgent::Antigravity) => IconName::Rocket,
        AgentId::BuiltIn(_) => IconName::Bot,
        AgentId::CustomProfile(_) | AgentId::AdHocCustom => IconName::Terminal,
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
