//! GPUI-free connection organization: filtering, grouping, favorites, tags, and
//! deduplication fingerprints.

use crate::i18n::tr;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use manta_core::connection::{ConnectionConfig, EngineKind, EngineOptions, EnvTag, normalize_group};
use manta_core::engine_spec::{ConnectionFormKind, EngineSpec};
use manta_core::keyvalue::KvTopology;
use serde::{Deserialize, Serialize};

use crate::form::engine_label;

/// Reserved collapse key for the pinned Favorites section.
pub const FAVORITES_SECTION_KEY: &str = "__favorites__";
/// Reserved collapse key for the Ungrouped section.
pub const UNGROUPED_SECTION_KEY: &str = "__ungrouped__";
/// Reserved collapse key for the Untagged section.
pub const UNTAGGED_SECTION_KEY: &str = "__untagged__";

/// Namespaced collapse key for a user-named group so names like `"__favorites__"` never collide.
/// `|` becomes `¦`: the key starts sidebar tree row ids, which `db_tree::default_open` splits on `|`.
pub fn group_section_key(name: &str) -> String {
    format!("group:{}", name.replace('|', "¦"))
}

/// Namespaced collapse key for a tag section; `|` is sanitised like [`group_section_key`].
pub fn tag_section_key(name: &str) -> String {
    format!("tag:{}", name.replace('|', "¦"))
}

/// Sidebar filter state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectionFilter {
    pub query: String,
    pub favorites_only: bool,
}

impl ConnectionFilter {
    pub fn is_active(&self) -> bool {
        !self.query.trim().is_empty() || self.favorites_only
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

/// How sections are formed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupBy {
    #[default]
    None,
    Group,
    Tag,
    Engine,
}

/// Ordering of connections within a section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortBy {
    #[default]
    Manual,
    Name,
}

/// Ordering of group sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupOrder {
    #[default]
    Manual,
    Name,
}

/// View options for [`build_sections`].
#[derive(Debug, Clone, Copy)]
pub struct SectionView<'a> {
    /// Reconciled group names in manual order.
    pub groups: &'a [String],
    pub group_by: GroupBy,
    pub sort_by: SortBy,
    pub group_order: GroupOrder,
    /// False for the switcher / pinned strip.
    pub show_empty_groups: bool,
}

/// Kind of section rendered in the Connections sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SectionKind {
    Favorites,
    Group(String),
    Ungrouped,
    Engine(EngineKind),
    Tag(String),
}

/// Chips shown on a connection row; `more` holds the tags past the first two.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RowChips {
    pub group: Option<String>,
    pub tags: Vec<String>,
    pub more: Vec<String>,
}

/// Group and tag chips for `conn` under `section`, skipping the one the section header already shows.
pub fn row_chips(
    conn: &ConnectionConfig,
    section: &SectionKind,
    show_group: bool,
    show_tags: bool,
) -> RowChips {
    let group = conn
        .group
        .as_deref()
        .and_then(normalize_group)
        .filter(|_| show_group && !matches!(section, SectionKind::Group(_)));
    let mut tags: Vec<String> = if show_tags {
        conn.tags
            .iter()
            .filter(|t| match section {
                SectionKind::Tag(s) => t.to_lowercase() != s.to_lowercase(),
                _ => true,
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let more = tags.split_off(tags.len().min(2));
    RowChips { group, tags, more }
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

fn group_lower(conn: &ConnectionConfig) -> Option<String> {
    conn.group
        .as_deref()
        .and_then(normalize_group)
        .map(|g| g.to_lowercase())
}

/// Organizes `connections` into sidebar sections according to `view` and `filter`.
pub fn build_sections<'a>(
    connections: &'a [ConnectionConfig],
    view: &SectionView<'_>,
    filter: &ConnectionFilter,
) -> Vec<ConnectionSection<'a>> {
    let mut matched: Vec<&ConnectionConfig> = connections
        .iter()
        .filter(|c| matches_filter(c, filter))
        .collect();
    if view.sort_by == SortBy::Name {
        matched.sort_by_key(|c| c.name.to_lowercase());
    }
    if filter.favorites_only {
        if matched.is_empty() {
            return Vec::new();
        }
        return vec![ConnectionSection {
            key: UNGROUPED_SECTION_KEY.to_string(),
            title: tr("Favorites").to_string(),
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
            title: tr("Favorites").to_string(),
            kind: SectionKind::Favorites,
            show_header: true,
            items: favorites,
        });
    }

    match view.group_by {
        GroupBy::None => {
            if !matched.is_empty() {
                sections.push(ConnectionSection {
                    key: UNGROUPED_SECTION_KEY.to_string(),
                    title: tr("Ungrouped").to_string(),
                    kind: SectionKind::Ungrouped,
                    show_header: false,
                    items: matched,
                });
            }
        }
        GroupBy::Engine => {
            let mut by: BTreeMap<String, (EngineKind, Vec<&ConnectionConfig>)> = BTreeMap::new();
            for conn in matched {
                by.entry(engine_label(conn.engine).to_string())
                    .or_insert_with(|| (conn.engine, Vec::new()))
                    .1
                    .push(conn);
            }
            for (title, (engine, items)) in by {
                sections.push(ConnectionSection {
                    key: format!("engine:{title}"),
                    title,
                    kind: SectionKind::Engine(engine),
                    show_header: true,
                    items,
                });
            }
        }
        GroupBy::Tag => {
            let mut by: BTreeMap<String, (String, Vec<&ConnectionConfig>)> = BTreeMap::new();
            let mut untagged: Vec<&ConnectionConfig> = Vec::new();
            for conn in matched {
                let mut any = false;
                for tag in conn.tags.iter().map(|t| t.trim()).filter(|t| !t.is_empty()) {
                    let entry = by
                        .entry(tag.to_lowercase())
                        .or_insert_with(|| (tag.to_string(), Vec::new()));
                    // A connection repeating a tag in different case must not appear twice.
                    if !entry.1.iter().any(|c| std::ptr::eq(*c, conn)) {
                        entry.1.push(conn);
                    }
                    any = true;
                }
                if !any {
                    untagged.push(conn);
                }
            }
            for (lower, (name, items)) in by {
                sections.push(ConnectionSection {
                    key: tag_section_key(&lower),
                    title: format!("# {name}"),
                    kind: SectionKind::Tag(name),
                    show_header: true,
                    items,
                });
            }
            if !untagged.is_empty() {
                sections.push(ConnectionSection {
                    key: UNTAGGED_SECTION_KEY.to_string(),
                    title: tr("Untagged").to_string(),
                    kind: SectionKind::Ungrouped,
                    show_header: true,
                    items: untagged,
                });
            }
        }
        GroupBy::Group => {
            let mut named: Vec<(String, Vec<&ConnectionConfig>)> = view
                .groups
                .iter()
                .map(|g| (g.clone(), Vec::new()))
                .collect();
            let mut ungrouped: Vec<&ConnectionConfig> = Vec::new();
            for conn in matched {
                match conn.group.as_deref().and_then(normalize_group) {
                    Some(name) => {
                        let lower = name.to_lowercase();
                        match named.iter_mut().find(|(g, _)| g.to_lowercase() == lower) {
                            Some((_, items)) => items.push(conn),
                            None => named.push((name, vec![conn])),
                        }
                    }
                    None => ungrouped.push(conn),
                }
            }
            if view.group_order == GroupOrder::Name {
                named.sort_by_key(|(g, _)| g.to_lowercase());
            }
            let show_empty = view.show_empty_groups && !filter.is_active();
            let mut has_named_groups = false;
            for (name, items) in named {
                if items.is_empty() && !show_empty {
                    continue;
                }
                has_named_groups = true;
                sections.push(ConnectionSection {
                    key: group_section_key(&name),
                    title: name.clone(),
                    kind: SectionKind::Group(name),
                    show_header: true,
                    items,
                });
            }
            if !ungrouped.is_empty() {
                sections.push(ConnectionSection {
                    key: UNGROUPED_SECTION_KEY.to_string(),
                    title: tr("Ungrouped").to_string(),
                    kind: SectionKind::Ungrouped,
                    show_header: has_favorites || has_named_groups,
                    items: ungrouped,
                });
            }
        }
    }

    sections
}

/// Failure modes of group management.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupError {
    Empty,
    Duplicate,
    NotFound,
}

fn group_index(groups: &[String], name: &str) -> Option<usize> {
    let lower = name.trim().to_lowercase();
    groups.iter().position(|g| g.to_lowercase() == lower)
}

/// Appends a new group; returns its trimmed name.
pub fn create_group(groups: &mut Vec<String>, name: &str) -> Result<String, GroupError> {
    let name = normalize_group(name).ok_or(GroupError::Empty)?;
    if group_index(groups, &name).is_some() {
        return Err(GroupError::Duplicate);
    }
    groups.push(name.clone());
    Ok(name)
}

/// Renames `old` to `new` (case-insensitive match), rewriting connections. Renaming into an
/// existing other group merges into it. Returns the final group name.
pub fn rename_group(
    conns: &mut [ConnectionConfig],
    groups: &mut Vec<String>,
    old: &str,
    new: &str,
) -> Result<String, GroupError> {
    let new = normalize_group(new).ok_or(GroupError::Empty)?;
    let old_idx = group_index(groups, old).ok_or(GroupError::NotFound)?;
    let old_lower = groups[old_idx].to_lowercase();
    let target_idx = group_index(groups, &new).filter(|&j| j != old_idx);
    let final_name = match target_idx {
        Some(j) => {
            let name = groups[j].clone();
            groups.remove(old_idx);
            name
        }
        None => {
            groups[old_idx] = new.clone();
            new
        }
    };
    for c in conns.iter_mut() {
        if group_lower(c).as_deref() == Some(old_lower.as_str()) {
            c.group = Some(final_name.clone());
        }
    }
    Ok(final_name)
}

/// Removes a group; its connections become ungrouped. Unknown names are a no-op.
pub fn delete_group(conns: &mut [ConnectionConfig], groups: &mut Vec<String>, name: &str) {
    let Some(idx) = group_index(groups, name) else {
        return;
    };
    let lower = groups.remove(idx).to_lowercase();
    for c in conns.iter_mut() {
        if group_lower(c).as_deref() == Some(lower.as_str()) {
            c.group = None;
        }
    }
}

/// Moves `name` before `before` (or to the end when `None` or unknown).
pub fn move_group(groups: &mut Vec<String>, name: &str, before: Option<&str>) {
    let Some(from) = group_index(groups, name) else {
        return;
    };
    if before.is_some_and(|b| group_index(groups, b) == Some(from)) {
        return;
    }
    let item = groups.remove(from);
    let to = before
        .and_then(|b| group_index(groups, b))
        .unwrap_or(groups.len());
    groups.insert(to, item);
}

/// Where a dragged connection lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropPos {
    Before(String),
    After(String),
    /// Group name; `None` = Ungrouped.
    IntoGroup(Option<String>),
}

/// Moves `dragged` per `pos`, adopting the destination group. Returns false for a no-op.
pub fn apply_connection_drop(conns: &mut Vec<ConnectionConfig>, dragged: &str, pos: &DropPos) -> bool {
    let Some(from) = conns.iter().position(|c| c.id == dragged) else {
        return false;
    };
    if let DropPos::Before(t) | DropPos::After(t) = pos
        && (t == dragged || !conns.iter().any(|c| c.id == *t))
    {
        return false;
    }
    let mut item = conns.remove(from);
    let at = match pos {
        DropPos::Before(t) | DropPos::After(t) => {
            let i = conns.iter().position(|c| c.id == *t).expect("checked above");
            item.group = conns[i].group.clone();
            if matches!(pos, DropPos::After(_)) { i + 1 } else { i }
        }
        DropPos::IntoGroup(g) => {
            let g = g.as_deref().and_then(normalize_group);
            let lower = g.as_ref().map(|g| g.to_lowercase());
            let at = conns
                .iter()
                .rposition(|c| group_lower(c) == lower)
                .map_or(conns.len(), |i| i + 1);
            item.group = g;
            at
        }
    };
    conns.insert(at, item);
    true
}

/// Moves a connection into `group` (`None` = Ungrouped), after the group's last member.
pub fn set_connection_group(conns: &mut Vec<ConnectionConfig>, id: &str, group: Option<&str>) -> bool {
    apply_connection_drop(conns, id, &DropPos::IntoGroup(group.map(str::to_string)))
}

/// `"X copy"`, `"X copy 2"`, ... first name not already taken.
pub fn duplicate_name(base: &str, existing: &[ConnectionConfig]) -> String {
    let taken = |n: &str| existing.iter().any(|c| c.name == n);
    let first = format!("{base} copy");
    if !taken(&first) {
        return first;
    }
    (2..)
        .map(|i| format!("{base} copy {i}"))
        .find(|n| !taken(n))
        .expect("unbounded range")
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
        topology: KvTopology,
        /// Empty without Sentinel. One Sentinel can watch several masters.
        sentinel_master: String,
    },
    Cloud {
        engine: EngineKind,
        endpoint_key: String,
        namespace: String,
        identity: String,
    },
}

fn normalize_cloud_host(raw: &str) -> String {
    raw.trim()
        .strip_prefix("https://")
        .or_else(|| raw.trim().strip_prefix("http://"))
        .unwrap_or(raw.trim())
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn normalize_snowflake_endpoint(account: &str) -> String {
    let host = normalize_cloud_host(account);
    host.strip_suffix(".snowflakecomputing.com")
        .unwrap_or(&host)
        .to_string()
}

fn join_namespace(parts: &[Option<&str>]) -> String {
    parts
        .iter()
        .flatten()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(".")
}

fn cloud_fingerprint_parts(cfg: &ConnectionConfig) -> (String, String, String) {
    let db = cfg.default_database.as_deref();
    let user = cfg.username.as_deref().unwrap_or_default().trim();
    match &cfg.engine_options {
        Some(EngineOptions::Snowflake {
            account,
            role,
            schema,
            ..
        }) => {
            let endpoint_key = normalize_snowflake_endpoint(account);
            let namespace = join_namespace(&[db, schema.as_deref()]);
            let identity = match (
                (!user.is_empty()).then_some(user),
                role.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            ) {
                (Some(u), Some(r)) => format!("{u} ({r})"),
                (Some(u), None) => u.to_string(),
                (None, Some(r)) => r.to_string(),
                (None, None) => String::new(),
            };
            (endpoint_key, namespace, identity)
        }
        Some(EngineOptions::BigQuery {
            project_id,
            service_account_path,
            ..
        }) => {
            let endpoint_key = project_id.trim().to_ascii_lowercase();
            let namespace = join_namespace(&[db]);
            let identity = if !user.is_empty() {
                user.to_string()
            } else if let Some(path) = service_account_path {
                path.display().to_string()
            } else {
                String::new()
            };
            (endpoint_key, namespace, identity)
        }
        Some(EngineOptions::Databricks {
            workspace_host,
            http_path,
            catalog,
            schema,
            ..
        }) => {
            let host = normalize_cloud_host(workspace_host);
            let path = http_path.trim().trim_end_matches('/');
            let endpoint_key = if path.is_empty() {
                host
            } else {
                format!("{host}/{path}", path = path.trim_start_matches('/'))
            };
            let primary_ns = catalog.as_deref().or(db);
            let namespace = join_namespace(&[primary_ns, schema.as_deref()]);
            let identity = user.to_string();
            (endpoint_key, namespace, identity)
        }
        Some(EngineOptions::Athena {
            region,
            workgroup,
            catalog,
            aws_profile,
            ..
        }) => {
            let endpoint_key = format!(
                "{}:{}",
                region.trim().to_ascii_lowercase(),
                workgroup.trim()
            );
            let namespace = join_namespace(&[catalog.as_deref(), db]);
            let identity = if !user.is_empty() {
                user.to_string()
            } else {
                aws_profile
                    .as_deref()
                    .unwrap_or_default()
                    .trim()
                    .to_string()
            };
            (endpoint_key, namespace, identity)
        }
        Some(
            EngineOptions::ClickHouse { .. }
            | EngineOptions::Redshift { .. }
            | EngineOptions::TrinoPresto { .. }
            | EngineOptions::Druid { .. }
            | EngineOptions::Pinot { .. }
            | EngineOptions::MongoDb { .. }
            | EngineOptions::Redis { .. },
        )
        | None => (
            normalize_host(cfg.host.as_deref()),
            db.unwrap_or_default().trim().to_string(),
            user.to_string(),
        ),
    }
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
    fingerprint_for_spec(cfg, cfg.engine.spec())
}

/// Computes the deduplication fingerprint for `cfg` against an explicit [`EngineSpec`].
pub fn fingerprint_for_spec(cfg: &ConnectionConfig, spec: &EngineSpec) -> ConnectionFingerprint {
    match spec.form_kind {
        ConnectionFormKind::File => {
            let path = cfg
                .file_path
                .as_deref()
                .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| normalize_path_lexical(p)))
                .unwrap_or_default();
            ConnectionFingerprint::File {
                engine: cfg.engine,
                path,
            }
        }
        ConnectionFormKind::Server => ConnectionFingerprint::Server {
            engine: cfg.engine,
            host: normalize_host(cfg.host.as_deref()),
            port: cfg.port.or(spec.default_port).unwrap_or(0),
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
            topology: cfg.kv_topology(),
            sentinel_master: if let Some(EngineOptions::Redis {
                topology: KvTopology::Sentinel,
                sentinel_master: Some(name),
                ..
            }) = &cfg.engine_options
            {
                name.trim().to_string()
            } else {
                String::new()
            },
        },
        ConnectionFormKind::Cloud(_) => {
            let (endpoint_key, namespace, identity) = cloud_fingerprint_parts(cfg);
            ConnectionFingerprint::Cloud {
                engine: cfg.engine,
                endpoint_key,
                namespace,
                identity,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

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
        let sections = build_sections(&list, &view(&[]), &ConnectionFilter::default());
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].kind, SectionKind::Ungrouped);
        assert!(!sections[0].show_header);
        assert_eq!(sections[0].items.len(), 2);
    }

    #[test]
    fn sections_order_favorites_then_manual_groups_then_ungrouped() {
        let list = vec![
            pg("Plain", "h0", None, &[], false),
            pg("Zeta", "h1", Some("zeta"), &[], false),
            pg("Alpha Fav", "h2", Some("Alpha"), &["billing"], true),
            pg("Reserved", "h3", Some("__favorites__"), &[], false),
        ];
        let groups = vec!["zeta".to_string(), "Alpha".to_string(), "__favorites__".to_string()];
        let sections = build_sections(&list, &view(&groups), &ConnectionFilter::default());
        assert_eq!(sections.len(), 5);
        assert_eq!(sections[0].key, FAVORITES_SECTION_KEY);
        assert!(sections[0].show_header);
        assert_eq!(sections[0].items[0].name, "Alpha Fav");
        assert_eq!(sections[1].key, "group:zeta");
        assert_eq!(sections[2].key, "group:Alpha");
        assert_eq!(sections[3].key, "group:__favorites__");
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
        let sections = build_sections(&list, &view(&[]), &filter);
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
        assert_eq!(build_sections(&list, &view(&[]), &q)[0].items[0].name, "Orders");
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

    fn view(groups: &[String]) -> SectionView<'_> {
        SectionView {
            groups,
            group_by: GroupBy::Group,
            sort_by: SortBy::Manual,
            group_order: GroupOrder::Manual,
            show_empty_groups: true,
        }
    }

    fn names(groups: &[&str]) -> Vec<String> {
        groups.iter().map(|s| s.to_string()).collect()
    }

    fn with_id(mut c: ConnectionConfig, id: &str) -> ConnectionConfig {
        c.id = id.into();
        c
    }

    fn ids(list: &[ConnectionConfig]) -> Vec<&str> {
        list.iter().map(|c| c.id.as_str()).collect()
    }

    #[test]
    fn empty_group_shown_only_without_filter() {
        let list = vec![pg("x1", "h", Some("Work"), &[], false)];
        let groups = names(&["Work", "Empty"]);
        let s = build_sections(&list, &view(&groups), &ConnectionFilter::default());
        assert_eq!(s.len(), 2);
        assert_eq!(s[1].title, "Empty");
        assert!(s[1].items.is_empty());

        let f = ConnectionFilter { query: "x".into(), ..Default::default() };
        let s = build_sections(&list, &view(&groups), &f);
        assert!(s.iter().all(|s| s.title != "Empty"));

        let v = SectionView { show_empty_groups: false, ..view(&groups) };
        let s = build_sections(&list, &v, &ConnectionFilter::default());
        assert!(s.iter().all(|s| s.title != "Empty"));
    }

    #[test]
    fn group_order_name_sorts_case_insensitive() {
        let groups = names(&["b", "A", "c"]);
        let v = SectionView { group_order: GroupOrder::Name, ..view(&groups) };
        let s = build_sections(&[], &v, &ConnectionFilter::default());
        let t: Vec<_> = s.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(t, ["A", "b", "c"]);
    }

    #[test]
    fn sort_by_name_within_section() {
        let list = vec![
            pg("b", "h1", Some("Work"), &[], false),
            pg("A", "h2", Some("Work"), &[], false),
        ];
        let groups = names(&["Work"]);
        let s = build_sections(&list, &view(&groups), &ConnectionFilter::default());
        assert_eq!(s[0].items[0].name, "b");
        let v = SectionView { sort_by: SortBy::Name, ..view(&groups) };
        let s = build_sections(&list, &v, &ConnectionFilter::default());
        assert_eq!(s[0].items[0].name, "A");
        assert_eq!(s[0].items[1].name, "b");
    }

    #[test]
    fn case_variants_form_one_group() {
        let list = vec![
            pg("a", "h1", Some("Work"), &[], false),
            pg("b", "h2", Some("work"), &[], false),
        ];
        let groups = names(&["Work"]);
        let s = build_sections(&list, &view(&groups), &ConnectionFilter::default());
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].title, "Work");
        assert_eq!(s[0].items.len(), 2);
    }

    #[test]
    fn group_by_engine_sections() {
        let mut my = ConnectionConfig::new("m", EngineKind::MySql, EnvTag::Local);
        my.host = Some("h".into());
        let list = vec![pg("p", "h", None, &[], true), my];
        let v = SectionView { group_by: GroupBy::Engine, ..view(&[]) };
        let s = build_sections(&list, &v, &ConnectionFilter::default());
        let keys: Vec<_> = s.iter().map(|s| s.key.as_str()).collect();
        assert_eq!(keys, [FAVORITES_SECTION_KEY, "engine:MySQL", "engine:PostgreSQL"]);
        assert_eq!(s[1].kind, SectionKind::Engine(EngineKind::MySql));
    }

    fn tag_view(q: &str) -> (SectionView<'static>, ConnectionFilter) {
        (
            SectionView { group_by: GroupBy::Tag, ..view(&[]) },
            ConnectionFilter { query: q.into(), favorites_only: false },
        )
    }

    #[test]
    fn tag_sections_list_each_tag_then_untagged() {
        let list = vec![
            pg("a", "h", None, &["prod", "eu"], false),
            pg("b", "h", None, &["eu"], false),
            pg("c", "h", None, &[], false),
        ];
        let (v, f) = tag_view("");
        let s = build_sections(&list, &v, &f);
        let titles: Vec<_> = s.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["# eu", "# prod", "Untagged"]);
        let items = |i: usize| s[i].items.iter().map(|c| c.name.as_str()).collect::<Vec<_>>();
        assert_eq!(items(0), ["a", "b"]);
        assert_eq!(items(1), ["a"]);
        assert_eq!(items(2), ["c"]);
        assert_eq!(s[0].kind, SectionKind::Tag("eu".into()));
        assert_eq!(s[1].kind, SectionKind::Tag("prod".into()));
        assert_eq!(s[2].kind, SectionKind::Ungrouped);
        assert_eq!(s[2].key, UNTAGGED_SECTION_KEY);
    }

    #[test]
    fn tag_sections_merge_case_and_keep_first_spelling() {
        let list = vec![
            pg("a", "h", None, &["Prod"], false),
            pg("b", "h", None, &["prod"], false),
        ];
        let (v, f) = tag_view("");
        let s = build_sections(&list, &v, &f);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].title, "# Prod");
        assert_eq!(s[0].kind, SectionKind::Tag("Prod".into()));
        assert_eq!(s[0].key, "tag:prod");
        assert_eq!(s[0].items.len(), 2);
    }

    #[test]
    fn tag_sections_keep_favorites_first_and_respect_filter() {
        let list = vec![
            pg("a", "h", None, &["x"], true),
            pg("b", "h", None, &["x"], false),
        ];
        let (v, f) = tag_view("b");
        let s = build_sections(&list, &v, &f);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].title, "# x");
        assert_eq!(s[0].items.len(), 1);
        assert_eq!(s[0].items[0].name, "b");
    }

    #[test]
    fn tag_sections_without_query_keep_favorites_first() {
        let list = vec![
            pg("a", "h", None, &["x"], true),
            pg("b", "h", None, &["x"], false),
        ];
        let (v, f) = tag_view("");
        let s = build_sections(&list, &v, &f);
        assert_eq!(s[0].kind, SectionKind::Favorites);
        assert_eq!(s[1].kind, SectionKind::Tag("x".into()));
    }

    #[test]
    fn row_chips_hides_section_group() {
        let c = pg("a", "h", Some(" W "), &[], false);
        let r = row_chips(&c, &SectionKind::Group("W".into()), true, true);
        assert_eq!(r.group, None);
        let r = row_chips(&c, &SectionKind::Ungrouped, true, true);
        assert_eq!(r.group.as_deref(), Some("W"));
    }

    #[test]
    fn row_chips_hides_section_tag_case_insensitive() {
        let c = pg("a", "h", None, &["Prod", "eu"], false);
        let r = row_chips(&c, &SectionKind::Tag("prod".into()), true, true);
        assert_eq!(r.tags, ["eu"]);
    }

    #[test]
    fn row_chips_caps_two_tags_then_more() {
        let c = pg("a", "h", None, &["a", "b", "c", "d"], false);
        let r = row_chips(&c, &SectionKind::Ungrouped, true, true);
        assert_eq!(r.tags, ["a", "b"]);
        assert_eq!(r.more, ["c", "d"]);
    }

    #[test]
    fn row_chips_both_off_is_empty() {
        let c = pg("a", "h", Some("W"), &["a"], false);
        let r = row_chips(&c, &SectionKind::Ungrouped, false, false);
        assert_eq!((r.group, r.tags, r.more), (None, vec![], vec![]));
    }

    #[test]
    fn row_chips_favorites_shows_group_and_tags() {
        let c = pg("a", "h", Some("W"), &["a"], true);
        let r = row_chips(&c, &SectionKind::Favorites, true, true);
        assert_eq!(r.group.as_deref(), Some("W"));
        assert_eq!(r.tags, ["a"]);
    }

    #[test]
    fn tag_section_key_sanitises_pipe() {
        assert_eq!(tag_section_key("a|b"), "tag:a¦b");
    }

    #[test]
    fn group_by_none_flat_after_favorites() {
        let list = vec![pg("a", "h", Some("W"), &[], true), pg("b", "h", None, &[], false)];
        let v = SectionView { group_by: GroupBy::None, ..view(&[]) };
        let s = build_sections(&list, &v, &ConnectionFilter::default());
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].kind, SectionKind::Favorites);
        assert!(s[0].show_header);
        assert_eq!(s[1].key, UNGROUPED_SECTION_KEY);
        assert!(!s[1].show_header);
        assert_eq!(s[1].items.len(), 2);
    }

    #[test]
    fn create_group_rejects_blank_and_duplicate() {
        let mut g = names(&["Work"]);
        assert_eq!(create_group(&mut g, "  "), Err(GroupError::Empty));
        assert_eq!(create_group(&mut g, "work"), Err(GroupError::Duplicate));
        assert_eq!(create_group(&mut g, " New "), Ok("New".to_string()));
        assert_eq!(g, ["Work", "New"]);
    }

    #[test]
    fn rename_group_rewrites_connections() {
        let mut list = vec![pg("a", "h", Some("Work"), &[], false)];
        let mut g = names(&["X", "Work", "Y"]);
        assert_eq!(rename_group(&mut list, &mut g, "Work", "Prod"), Ok("Prod".to_string()));
        assert_eq!(g, ["X", "Prod", "Y"]);
        assert_eq!(list[0].group.as_deref(), Some("Prod"));
        assert_eq!(rename_group(&mut list, &mut g, "nope", "Z"), Err(GroupError::NotFound));
        assert_eq!(rename_group(&mut list, &mut g, "Prod", " "), Err(GroupError::Empty));
    }

    #[test]
    fn rename_into_existing_merges() {
        let mut list = vec![pg("a", "h", Some("A"), &[], false)];
        let mut g = names(&["A", "B"]);
        assert_eq!(rename_group(&mut list, &mut g, "A", "b"), Ok("B".to_string()));
        assert_eq!(g, ["B"]);
        assert_eq!(list[0].group.as_deref(), Some("B"));
    }

    #[test]
    fn rename_case_only_changes_casing() {
        let mut list = vec![pg("a", "h", Some("Work"), &[], false)];
        let mut g = names(&["Work"]);
        assert_eq!(rename_group(&mut list, &mut g, "Work", "work"), Ok("work".to_string()));
        assert_eq!(g, ["work"]);
        assert_eq!(list[0].group.as_deref(), Some("work"));
    }

    #[test]
    fn delete_group_moves_connections_to_ungrouped() {
        let mut list = vec![pg("a", "h", Some("Work"), &[], false)];
        let mut g = names(&["Work"]);
        delete_group(&mut list, &mut g, "work");
        assert!(g.is_empty());
        assert_eq!(list[0].group, None);
        delete_group(&mut list, &mut g, "missing");
    }

    #[test]
    fn move_group_before_and_to_end() {
        let mut g = names(&["a", "b", "c"]);
        move_group(&mut g, "c", Some("a"));
        assert_eq!(g, ["c", "a", "b"]);
        move_group(&mut g, "c", None);
        assert_eq!(g, ["a", "b", "c"]);
        move_group(&mut g, "a", Some("a"));
        move_group(&mut g, "zz", None);
        assert_eq!(g, ["a", "b", "c"]);
        move_group(&mut g, "a", Some("zz"));
        assert_eq!(g, ["b", "c", "a"]);
    }

    #[test]
    fn drop_before_after_sets_group_and_index() {
        let mut list = vec![
            with_id(pg("a", "h", Some("W"), &[], false), "a"),
            with_id(pg("b", "h", Some("W"), &[], false), "b"),
            with_id(pg("c", "h", None, &[], false), "c"),
        ];
        assert!(apply_connection_drop(&mut list, "c", &DropPos::After("a".into())));
        assert_eq!(ids(&list), ["a", "c", "b"]);
        assert_eq!(list[1].group.as_deref(), Some("W"));
        assert!(apply_connection_drop(&mut list, "b", &DropPos::Before("a".into())));
        assert_eq!(ids(&list), ["b", "a", "c"]);
    }

    #[test]
    fn drop_into_group_appends_after_last_member() {
        let mut list = vec![
            with_id(pg("a", "h", Some("W"), &[], false), "a"),
            with_id(pg("b", "h", Some("X"), &[], false), "b"),
            with_id(pg("c", "h", None, &[], false), "c"),
        ];
        assert!(apply_connection_drop(&mut list, "c", &DropPos::IntoGroup(Some("W".into()))));
        assert_eq!(ids(&list), ["a", "c", "b"]);
        assert!(set_connection_group(&mut list, "a", Some("Empty")));
        assert_eq!(ids(&list), ["c", "b", "a"]);
        assert_eq!(list[2].group.as_deref(), Some("Empty"));
    }

    #[test]
    fn drop_on_self_is_noop() {
        let mut list = vec![
            with_id(pg("a", "h", None, &[], false), "a"),
            with_id(pg("b", "h", None, &[], false), "b"),
        ];
        assert!(!apply_connection_drop(&mut list, "a", &DropPos::Before("a".into())));
        assert!(!apply_connection_drop(&mut list, "a", &DropPos::Before("zz".into())));
        assert!(!apply_connection_drop(&mut list, "zz", &DropPos::IntoGroup(None)));
        assert_eq!(ids(&list), ["a", "b"]);
    }

    #[test]
    fn duplicate_name_increments() {
        let list = vec![
            pg("A", "h", None, &[], false),
            pg("A copy", "h", None, &[], false),
        ];
        assert_eq!(duplicate_name("B", &list), "B copy");
        assert_eq!(duplicate_name("A", &list), "A copy 2");
    }

    #[test]
    fn connection_fingerprint_distinguishes_cloud_endpoints_and_namespaces() {
        use manta_core::connection::{
            AwsAuthMode, BigQueryAuthMode, DatabricksAuthMode, EngineOptions, SnowflakeAuthMode,
        };
        use manta_core::driver::DataModel;
        use manta_core::engine_spec::{
            ClassifierKind, CloudAuthModeSpec, CloudFieldKind, CloudFieldSpec, CloudFormSpec,
            ConnectionFormKind, EngineCategory, EngineFeatures, EngineOptionsKind, EngineSpec,
            FilterSyntax, ReleaseStatus,
        };

        static CLOUD_FIELDS: &[CloudFieldSpec] = &[CloudFieldSpec {
            id: "account",
            label: "Account",
            placeholder: "xy123",
            help: None,
            kind: CloudFieldKind::Text,
            required: true,
            default_value: None,
            file_picker: false,
        }];
        static CLOUD_MODES: &[CloudAuthModeSpec] = &[CloudAuthModeSpec {
            id: "pat",
            label: "PAT",
            visible_fields: &["account"],
            required_fields: &[],
            uses_interactive_oauth: false,
            description: None,
        }];
        static SYNTH_CLOUD_FORM: CloudFormSpec = CloudFormSpec {
            fields: CLOUD_FIELDS,
            auth_modes: CLOUD_MODES,
            supports_tunnel: false,
        };
        let cloud_spec = EngineSpec {
            kind: EngineKind::Postgres,
            release_status: ReleaseStatus::ReleaseComplete,
            label: "Synthetic Cloud",
            short_badge: "SC",
            category: EngineCategory::Analytics,
            aliases: &["sc"],
            data_model: DataModel::Tabular,
            classifier: ClassifierKind::Sql,
            form_kind: ConnectionFormKind::Cloud(&SYNTH_CLOUD_FORM),
            default_port: Some(443),
            default_host: None,
            implicit_default_database: None,
            uses_schema_namespace: false,
            default_schema: None,
            url_schemes: &["sc"],
            filter_syntax: FilterSyntax::SqlWhere,
            sql: None,
            server_extra_fields: &[],
            options_kind: EngineOptionsKind::Snowflake,
            kv_topologies: &[],
            features: EngineFeatures {
                supports_ddl_editor: false,
                supports_schema_sync: false,
                supports_row_sync: false,
                supports_explain: false,
                supports_explain_analyze: false,
                supports_sessions: false,
                supports_users_roles: false,
                supports_maintenance: false,
                supports_backup_restore: false,
                supports_interactive_cli: false,
                supports_sql_import: false,
                supports_transfer: false,
                supports_tls: false,
                supports_ssh_tunnel: false,
                supports_aws_iam: false,
                supports_file_encryption: false,
            },
        };

        let mut sf1 = ConnectionConfig::new("sf1", EngineKind::Postgres, EnvTag::Prod);
        sf1.username = Some("alice".into());
        sf1.default_database = Some("ANALYTICS".into());
        sf1.engine_options = Some(EngineOptions::Snowflake {
            account: "xy12345.us-east-1".into(),
            warehouse: Some("WH_S".into()),
            role: Some("ANALYST".into()),
            schema: Some("PUBLIC".into()),
            auth_mode: SnowflakeAuthMode::Pat,
            oauth_client_id: None,
            oauth_redirect_port: None,
            oauth_scope: None,
        });

        let mut sf2 = sf1.clone();
        sf2.name = "sf2".into();
        sf2.engine_options = Some(EngineOptions::Snowflake {
            account: "https://XY12345.us-east-1.snowflakecomputing.com/".into(),
            warehouse: Some("WH_L".into()),
            role: Some("ANALYST".into()),
            schema: Some("PUBLIC".into()),
            auth_mode: SnowflakeAuthMode::KeyPair,
            oauth_client_id: None,
            oauth_redirect_port: None,
            oauth_scope: None,
        });

        let fp1 = fingerprint_for_spec(&sf1, &cloud_spec);
        let fp2 = fingerprint_for_spec(&sf2, &cloud_spec);
        assert_eq!(fp1, fp2);
        assert!(matches!(fp1, ConnectionFingerprint::Cloud { .. }));

        let mut sf_diff_db = sf1.clone();
        sf_diff_db.default_database = Some("RAW".into());
        assert_ne!(fp1, fingerprint_for_spec(&sf_diff_db, &cloud_spec));

        let mut sf_diff_acct = sf1.clone();
        sf_diff_acct.engine_options = Some(EngineOptions::Snowflake {
            account: "other-acct.eu-west-1".into(),
            warehouse: None,
            role: Some("ANALYST".into()),
            schema: Some("PUBLIC".into()),
            auth_mode: SnowflakeAuthMode::Pat,
            oauth_client_id: None,
            oauth_redirect_port: None,
            oauth_scope: None,
        });
        assert_ne!(fp1, fingerprint_for_spec(&sf_diff_acct, &cloud_spec));

        let mut bq1 = ConnectionConfig::new("bq1", EngineKind::Postgres, EnvTag::Prod);
        bq1.default_database = Some("events".into());
        bq1.engine_options = Some(EngineOptions::BigQuery {
            project_id: "acme-analytics".into(),
            location: Some("US".into()),
            auth_mode: BigQueryAuthMode::GoogleAdc,
            service_account_path: None,
            oauth_client_id: None,
            max_bytes_billed: None,
        });
        let mut bq2 = bq1.clone();
        bq2.default_database = Some("billing".into());
        assert_ne!(
            fingerprint_for_spec(&bq1, &cloud_spec),
            fingerprint_for_spec(&bq2, &cloud_spec)
        );

        let mut dbx = ConnectionConfig::new("dbx", EngineKind::Postgres, EnvTag::Staging);
        dbx.engine_options = Some(EngineOptions::Databricks {
            workspace_host: "https://adb-123.azuredatabricks.net/".into(),
            http_path: "/sql/1.0/warehouses/wh1".into(),
            catalog: Some("main".into()),
            schema: Some("default".into()),
            auth_mode: DatabricksAuthMode::Pat,
            oauth_client_id: None,
            oauth_redirect_port: None,
        });
        let mut dbx2 = dbx.clone();
        dbx2.engine_options = Some(EngineOptions::Databricks {
            workspace_host: "adb-123.azuredatabricks.net".into(),
            http_path: "/sql/1.0/warehouses/wh1".into(),
            catalog: Some("main".into()),
            schema: Some("default".into()),
            auth_mode: DatabricksAuthMode::OAuthU2mPkce,
            oauth_client_id: Some("databricks-cli".into()),
            oauth_redirect_port: Some(8020),
        });
        assert_eq!(
            fingerprint_for_spec(&dbx, &cloud_spec),
            fingerprint_for_spec(&dbx2, &cloud_spec)
        );

        let mut ath1 = ConnectionConfig::new("ath1", EngineKind::Postgres, EnvTag::Prod);
        ath1.default_database = Some("logs".into());
        ath1.engine_options = Some(EngineOptions::Athena {
            region: "us-east-1".into(),
            workgroup: "primary".into(),
            s3_output_location: "s3://bucket/out/".into(),
            catalog: Some("AwsDataCatalog".into()),
            auth_mode: AwsAuthMode::Profile,
            aws_profile: Some("prod".into()),
        });
        let mut ath2 = ath1.clone();
        ath2.engine_options = Some(EngineOptions::Athena {
            region: "us-west-2".into(),
            workgroup: "primary".into(),
            s3_output_location: "s3://bucket/out/".into(),
            catalog: Some("AwsDataCatalog".into()),
            auth_mode: AwsAuthMode::Profile,
            aws_profile: Some("prod".into()),
        });
        assert_ne!(
            fingerprint_for_spec(&ath1, &cloud_spec),
            fingerprint_for_spec(&ath2, &cloud_spec)
        );
    }

    #[test]
    fn redis_fingerprints_differ_by_topology_and_master() {
        let of = |options: &str| {
            let mut cfg = ConnectionConfig::new("cache", EngineKind::Redis, EnvTag::Local);
            cfg.host = Some("h1".into());
            cfg.engine_options = serde_json::from_str(options).unwrap();
            fingerprint(&cfg)
        };
        let different = [
            of("null"),
            of(r#"{"kind":"redis","topology":"cluster"}"#),
            of(r#"{"kind":"redis","topology":"sentinel","sentinel_master":"a"}"#),
            of(r#"{"kind":"redis","topology":"sentinel","sentinel_master":"b"}"#),
        ];
        assert_eq!(different.iter().collect::<HashSet<_>>().len(), 4);
        // The same server with other names of folders, or found through another node.
        assert_eq!(of(r#"{"kind":"redis","key_separator":"/"}"#), different[0]);
        let nodes = of(r#"{"kind":"redis","topology":"cluster","extra_nodes":["h2"]}"#);
        assert_eq!(nodes, different[1]);
    }
}
