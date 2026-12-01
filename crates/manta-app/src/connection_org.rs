//! GPUI-free connection organization: filtering, grouping, favorites, tags, and
//! deduplication fingerprints.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, normalize_group};

use crate::form::{default_port, engine_label, is_file_engine};

/// Reserved collapse key for the pinned Favorites section.
pub const FAVORITES_SECTION_KEY: &str = "__favorites__";
/// Reserved collapse key for the Ungrouped section.
pub const UNGROUPED_SECTION_KEY: &str = "__ungrouped__";

/// Namespaced collapse key for a user-named group so names like `"__favorites__"` never collide.
pub fn group_section_key(name: &str) -> String {
    format!("group:{name}")
}

/// Sidebar filter state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectionFilter {
    pub query: String,
    pub favorites_only: bool,
    pub tag: Option<String>,
}

impl ConnectionFilter {
    pub fn is_active(&self) -> bool {
        !self.query.trim().is_empty() || self.favorites_only || self.tag.is_some()
    }
}

fn env_label(tag: EnvTag) -> &'static str {
    match tag {
        EnvTag::Local => "local",
        EnvTag::Staging => "staging",
        EnvTag::Prod => "prod",
    }
}

/// Returns true when `conn` satisfies every active constraint in `filter`.
pub fn matches_filter(conn: &ConnectionConfig, filter: &ConnectionFilter) -> bool {
    if filter.favorites_only && !conn.favorite {
        return false;
    }
    if let Some(tag) = filter.tag.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        let wanted = tag.to_lowercase();
        if !conn.tags.iter().any(|t| t.to_lowercase() == wanted) {
            return false;
        }
    }
    let query = filter.query.trim();
    if query.is_empty() {
        return true;
    }
    let name_l = conn.name.to_lowercase();
    let group_l = conn
        .group
        .as_deref()
        .and_then(normalize_group)
        .map(|g| g.to_lowercase())
        .unwrap_or_default();
    let host_l = conn
        .host
        .as_deref()
        .map(str::to_lowercase)
        .unwrap_or_default();
    let db_l = conn
        .default_database
        .as_deref()
        .map(str::to_lowercase)
        .unwrap_or_default();
    let file_l = conn
        .file_path
        .as_deref()
        .map(|p| p.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let engine_l = engine_label(conn.engine).to_lowercase();
    let badge_l = conn.engine.short_badge().to_lowercase();
    let env_l = env_label(conn.env_tag);
    let tags_l: Vec<String> = conn.tags.iter().map(|t| t.to_lowercase()).collect();

    query.split_whitespace().all(|raw_tok| {
        let tok = raw_tok.to_lowercase();
        name_l.contains(&tok)
            || group_l.contains(&tok)
            || host_l.contains(&tok)
            || db_l.contains(&tok)
            || file_l.contains(&tok)
            || engine_l.contains(&tok)
            || badge_l.contains(&tok)
            || env_l.contains(&tok)
            || tags_l.iter().any(|t| t.contains(&tok))
    })
}

/// Kind of section rendered in the Connections sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SectionKind {
    Favorites,
    Group(String),
    Ungrouped,
}

/// One ordered section of the Connections sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionSection<'a> {
    pub key: String,
    pub title: String,
    pub kind: SectionKind,
    /// When false, items render flat with no collapsible header and MUST never be hidden by
    /// collapsed state.
    pub show_header: bool,
    pub items: Vec<&'a ConnectionConfig>,
}

/// Organizes `connections` into sidebar sections according to `filter`.
pub fn build_sections<'a>(
    connections: &'a [ConnectionConfig],
    filter: &ConnectionFilter,
) -> Vec<ConnectionSection<'a>> {
    let matched: Vec<&ConnectionConfig> = connections
        .iter()
        .filter(|c| matches_filter(c, filter))
        .collect();
    if matched.is_empty() {
        return Vec::new();
    }
    if filter.favorites_only {
        return vec![ConnectionSection {
            key: UNGROUPED_SECTION_KEY.to_string(),
            title: "Favorites".to_string(),
            kind: SectionKind::Ungrouped,
            show_header: false,
            items: matched,
        }];
    }

    let mut sections: Vec<ConnectionSection<'a>> = Vec::new();

    let favorites: Vec<&ConnectionConfig> = matched.iter().copied().filter(|c| c.favorite).collect();
    let has_favorites = !favorites.is_empty();
    if has_favorites {
        sections.push(ConnectionSection {
            key: FAVORITES_SECTION_KEY.to_string(),
            title: "Favorites".to_string(),
            kind: SectionKind::Favorites,
            show_header: true,
            items: favorites,
        });
    }

    let mut groups: BTreeMap<(String, String), Vec<&ConnectionConfig>> = BTreeMap::new();
    let mut ungrouped: Vec<&ConnectionConfig> = Vec::new();
    for conn in matched {
        match conn.group.as_deref().and_then(normalize_group) {
            Some(group_name) => {
                let sort_key = (group_name.to_lowercase(), group_name.clone());
                groups.entry(sort_key).or_default().push(conn);
            }
            None => ungrouped.push(conn),
        }
    }

    let has_named_groups = !groups.is_empty();
    for ((_, group_name), items) in groups {
        sections.push(ConnectionSection {
            key: group_section_key(&group_name),
            title: group_name.clone(),
            kind: SectionKind::Group(group_name),
            show_header: true,
            items,
        });
    }

    if !ungrouped.is_empty() {
        sections.push(ConnectionSection {
            key: UNGROUPED_SECTION_KEY.to_string(),
            title: "Ungrouped".to_string(),
            kind: SectionKind::Ungrouped,
            show_header: has_favorites || has_named_groups,
            items: ungrouped,
        });
    }

    sections
}

/// Unique tags across `connections`, sorted case-insensitively.
pub fn all_tags(connections: &[ConnectionConfig]) -> Vec<String> {
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    for conn in connections {
        for tag in &conn.tags {
            let trimmed = tag.trim();
            if trimmed.is_empty() {
                continue;
            }
            seen.entry(trimmed.to_lowercase())
                .or_insert_with(|| trimmed.to_string());
        }
    }
    seen.into_values().collect()
}

/// Canonical deduplication identity for a connection across importers, project detection,
/// and existing saved connections.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ConnectionFingerprint {
    File {
        engine: EngineKind,
        path: PathBuf,
    },
    Server {
        engine: EngineKind,
        host: String,
        port: u16,
        database: String,
        username: String,
    },
}

fn normalize_host(raw: Option<&str>) -> String {
    let h = raw
        .unwrap_or_default()
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    match h.as_str() {
        "localhost" | "::1" | "0.0.0.0" | "::" => "127.0.0.1".to_string(),
        _ => h,
    }
}

/// Lexical `.` / `..` path normalization when `fs::canonicalize` fails (e.g. non-existent file).
/// Preserves leading `..` segments on relative paths and never strips `RootDir`/`Prefix`.
pub fn normalize_path_lexical(path: &Path) -> PathBuf {
    let mut comps: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match comps.last() {
                Some(Component::Normal(_)) => {
                    comps.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {
                    // `/../x` normalizes to `/x` without popping root.
                }
                None | Some(Component::ParentDir) => {
                    comps.push(Component::ParentDir);
                }
                Some(Component::CurDir) => unreachable!(),
            },
            other => comps.push(other),
        }
    }
    comps.into_iter().collect()
}

/// Computes the deduplication fingerprint for `cfg`.
pub fn fingerprint(cfg: &ConnectionConfig) -> ConnectionFingerprint {
    if is_file_engine(cfg.engine) {
        let path = cfg
            .file_path
            .as_deref()
            .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| normalize_path_lexical(p)))
            .unwrap_or_default();
        return ConnectionFingerprint::File {
            engine: cfg.engine,
            path,
        };
    }
    ConnectionFingerprint::Server {
        engine: cfg.engine,
        host: normalize_host(cfg.host.as_deref()),
        port: cfg.port.or_else(|| default_port(cfg.engine)).unwrap_or(0),
        database: cfg
            .default_database
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_string(),
        username: cfg
            .username
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pg(name: &str, host: &str, group: Option<&str>, tags: &[&str], fav: bool) -> ConnectionConfig {
        let mut c = ConnectionConfig::new(name, EngineKind::Postgres, EnvTag::Local);
        c.host = Some(host.into());
        c.port = Some(5432);
        c.group = group.map(str::to_string);
        c.tags = tags.iter().map(|s| s.to_string()).collect();
        c.favorite = fav;
        c
    }

    #[test]
    fn sections_are_flat_unheaded_when_no_groups_or_favorites() {
        let list = vec![
            pg("One", "db1", None, &[], false),
            pg("Two", "db2", Some("   "), &[], false),
        ];
        let sections = build_sections(&list, &ConnectionFilter::default());
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].kind, SectionKind::Ungrouped);
        assert!(!sections[0].show_header);
        assert_eq!(sections[0].items.len(), 2);
    }

    #[test]
    fn sections_order_favorites_then_sorted_groups_then_ungrouped() {
        let list = vec![
            pg("Plain", "h0", None, &[], false),
            pg("Zeta", "h1", Some("zeta"), &[], false),
            pg("Alpha Fav", "h2", Some("Alpha"), &["billing"], true),
            pg("Reserved", "h3", Some("__favorites__"), &[], false),
        ];
        let sections = build_sections(&list, &ConnectionFilter::default());
        assert_eq!(sections.len(), 5);
        assert_eq!(sections[0].key, FAVORITES_SECTION_KEY);
        assert!(sections[0].show_header);
        assert_eq!(sections[0].items[0].name, "Alpha Fav");
        assert_eq!(sections[1].key, "group:__favorites__");
        assert_eq!(sections[2].key, "group:Alpha");
        assert_eq!(sections[3].key, "group:zeta");
        assert_eq!(sections[4].key, UNGROUPED_SECTION_KEY);
        assert!(sections[4].show_header);
        assert_eq!(sections[4].items[0].name, "Plain");
    }

    #[test]
    fn favorites_only_filter_renders_flat_without_duplicates() {
        let list = vec![
            pg("A", "h1", Some("Work"), &[], true),
            pg("B", "h2", Some("Work"), &[], false),
        ];
        let filter = ConnectionFilter {
            favorites_only: true,
            ..Default::default()
        };
        let sections = build_sections(&list, &filter);
        assert_eq!(sections.len(), 1);
        assert!(!sections[0].show_header);
        assert_eq!(sections[0].items.len(), 1);
        assert_eq!(sections[0].items[0].name, "A");
    }

    #[test]
    fn filter_matches_multi_token_query_and_tags() {
        let mut prod = pg("Orders", "orders.internal", Some("Commerce"), &["ReadOnly", "EU"], false);
        prod.env_tag = EnvTag::Prod;
        prod.default_database = Some("orders_db".into());
        let local = pg("Scratch", "localhost", None, &["dev"], true);
        let list = vec![prod, local];

        let q = ConnectionFilter {
            query: "commerce prod eu".into(),
            ..Default::default()
        };
        assert_eq!(build_sections(&list, &q)[0].items[0].name, "Orders");

        let by_tag = ConnectionFilter {
            tag: Some("readonly".into()),
            ..Default::default()
        };
        assert_eq!(build_sections(&list, &by_tag)[0].items[0].name, "Orders");
        assert_eq!(all_tags(&list), vec!["dev", "EU", "ReadOnly"]);
    }

    #[test]
    fn fingerprint_normalizes_localhost_default_port_and_paths() {
        let mut a = ConnectionConfig::new("a", EngineKind::Postgres, EnvTag::Local);
        a.host = Some("localhost".into());
        a.port = None;
        a.default_database = Some("app".into());

        let mut b = ConnectionConfig::new("b", EngineKind::Postgres, EnvTag::Prod);
        b.host = Some("127.0.0.1".into());
        b.port = Some(5432);
        b.default_database = Some("app".into());

        assert_eq!(fingerprint(&a), fingerprint(&b));

        let mut s1 = ConnectionConfig::new("s1", EngineKind::Sqlite, EnvTag::Local);
        s1.file_path = Some(PathBuf::from("/tmp/dir/./sub/../a.db"));
        let mut s2 = ConnectionConfig::new("s2", EngineKind::Sqlite, EnvTag::Local);
        s2.file_path = Some(PathBuf::from("/tmp/dir/a.db"));
        assert_eq!(fingerprint(&s1), fingerprint(&s2));

        // Regression: leading `..` and `/../` must not be corrupted or stripped.
        assert_eq!(
            normalize_path_lexical(Path::new("../../app.db")),
            PathBuf::from("../../app.db")
        );
        assert_eq!(
            normalize_path_lexical(Path::new("/../app.db")),
            PathBuf::from("/app.db")
        );
    }
}
