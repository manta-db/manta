//! FK-ordered 5-phase dialect DDL compiler for schema synchronization.

use std::collections::{BTreeSet, HashMap, HashSet};

use manta_core::connection::EngineKind;
use manta_core::driver::{ForeignKeyInfo, ObjectSchema};
use manta_drivers::sql_util::{quote_ident, quote_qualified};

use crate::compare::schema_diff::{
    DdlObjectDiff, DdlObjectKind, SchemaDiff, SchemaDiffItem, SchemaItemKind, SchemaItemPayload,
    TableSchemaDiff, normalize_type,
};
use crate::compare::{DiffStatus, engines_schema_sync_compatible};
use crate::grid::{object_ref, split_object_ref};
use crate::schema_edit::ddl::{build_ddl, build_drop_table_sql};
use crate::schema_edit::{FkAction, SchemaEditorState, validate};

const NOTE_TRANSACTIONAL: &str = "Runs atomically in one transaction";
const NOTE_MYSQL_IMPLICIT: &str = "MySQL/MariaDB DDL commits implicitly per statement";
const NOTE_CROSS_ENGINE: &str =
    "Cross-engine schema sync is read-only; write migration SQL manually";

/// Compiled multi-statement schema or row sync script ready for preview and execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledSyncScript {
    pub statements: Vec<String>,
    pub sql: String,
    pub wrap_tx: bool,
    pub note: &'static str,
    pub destructive_count: usize,
    pub skipped_unsupported: usize,
    /// Dependency or `schema_edit::validate` conflicts from the user's partial checkbox selection.
    /// Non-empty disables Apply Sync until the selection is resolved.
    pub validation_issues: Vec<String>,
}

impl CompiledSyncScript {
    /// Returns `true` when no executable SQL statements were produced.
    pub fn is_empty(&self) -> bool {
        self.statements.is_empty()
    }

    /// Formats up to `max_statements` statements for UI preview and returns the count of
    /// remaining truncated statements.
    pub fn preview_sql(&self, max_statements: usize) -> (String, usize) {
        let shown = max_statements.min(self.statements.len());
        let remaining = self.statements.len() - shown;
        (self.statements[..shown].join("\n"), remaining)
    }
}

/// Deferred foreign key queued from Phase 2 cycle breaking or Phase 4 `Different` additions.
struct PendingAddFk {
    table_name: String,
    table_schema: Option<String>,
    source_table_schema: Option<String>,
    fk: ForeignKeyInfo,
}

/// Compiles checked schema diff items into a 5-phase FK-safe DDL script for `target_engine`.
pub fn compile_schema_sync(
    diff: &SchemaDiff,
    target_engine: EngineKind,
    target_schema: Option<&str>,
) -> CompiledSyncScript {
    if !engines_schema_sync_compatible(diff.source_engine, target_engine) {
        return CompiledSyncScript {
            statements: Vec::new(),
            sql: String::new(),
            wrap_tx: false,
            note: NOTE_CROSS_ENGINE,
            destructive_count: 0,
            skipped_unsupported: 0,
            validation_issues: Vec::new(),
        };
    }

    let case_sensitive = target_engine == EngineKind::Postgres;
    let resolved_target_schema = resolve_target_schema(diff, target_engine, target_schema);

    let mut destructive_count = 0usize;
    let mut skipped_unsupported = 0usize;
    let mut validation_issues = Vec::new();

    for table in &diff.tables {
        if table.unsupported_reason.is_some() {
            skipped_unsupported += 1;
            continue;
        }
        match table.status {
            DiffStatus::OnlyTarget if table.checked => destructive_count += 1,
            DiffStatus::Different => {
                for item in &table.items {
                    if item.unsupported_reason.is_some() {
                        skipped_unsupported += 1;
                    } else if item.checked && item.destructive {
                        destructive_count += 1;
                    }
                }
            }
            _ => {}
        }
    }

    for obj in &diff.objects {
        if obj.unsupported_reason.is_some() {
            skipped_unsupported += 1;
            continue;
        }
        if obj.checked && obj.destructive {
            destructive_count += 1;
        }
    }

    // Index all tables by normalized key for dependency validation.
    let table_by_key: HashMap<String, &TableSchemaDiff> = diff
        .tables
        .iter()
        .map(|t| (ident_key(case_sensitive, &t.table_name), t))
        .collect();

    let create_tables: Vec<&TableSchemaDiff> = diff
        .tables
        .iter()
        .filter(|t| {
            t.status == DiffStatus::OnlySource && t.unsupported_reason.is_none() && t.checked
        })
        .collect();

    let drop_tables: Vec<&TableSchemaDiff> = diff
        .tables
        .iter()
        .filter(|t| {
            t.status == DiffStatus::OnlyTarget && t.unsupported_reason.is_none() && t.checked
        })
        .collect();

    let drop_table_keys: HashSet<String> = drop_tables
        .iter()
        .map(|t| ident_key(case_sensitive, &t.table_name))
        .collect();

    // Validate OnlySource parent dependencies & OnlyTarget incoming reference conflicts.
    validate_cross_table_dependencies(
        diff,
        case_sensitive,
        &table_by_key,
        &create_tables,
        &drop_tables,
        &drop_table_keys,
        &mut validation_issues,
    );

    let mut phase1_drop_fks = Vec::new();
    let mut phase2_create_tables = Vec::new();
    let mut phase3_alter_tables = Vec::new();
    let mut phase4_add_fks = Vec::new();
    let mut phase5_drop_tables = Vec::new();

    // Phase 1: Drop FKs on Different tables (OnlyTarget or Different FK items).
    for table in diff
        .tables
        .iter()
        .filter(|t| t.status == DiffStatus::Different && t.unsupported_reason.is_none())
    {
        let tbl_schema = effective_table_schema(
            target_engine,
            resolved_target_schema,
            table.target.as_ref().and_then(|t| t.schema.as_deref()),
        );
        for item in checked_supported_items(table) {
            if item.kind == SchemaItemKind::ForeignKey
                && matches!(item.status, DiffStatus::OnlyTarget | DiffStatus::Different)
                && let SchemaItemPayload::ForeignKey {
                    target: Some(tgt_fk),
                    ..
                } = &item.payload
            {
                emit_drop_fk(
                    target_engine,
                    tbl_schema,
                    target_table_name(table),
                    tgt_fk,
                    &mut phase1_drop_fks,
                    &mut validation_issues,
                );
            }
        }
    }

    // Phase 2: Create Tables (Kahn's topological sort with cycle breaking -> Phase 4).
    let create_order = topo_sort_creates(diff, case_sensitive, &create_tables);

    let mut pending_phase4_fks: Vec<PendingAddFk> = Vec::new();
    for (idx_in_list, deferred_fk_indices) in create_order {
        let table = create_tables[idx_in_list];
        let Some(src) = &table.source else {
            continue;
        };
        let tbl_schema = effective_table_schema(
            target_engine,
            resolved_target_schema,
            src.schema.as_deref(),
        );
        if !deferred_fk_indices.is_empty() && target_engine == EngineKind::Sqlite {
            validation_issues.push(format!(
                "Table \"{}\": cyclic foreign keys between new tables cannot be created on SQLite (ALTER TABLE ADD FOREIGN KEY is unsupported).",
                table.table_name
            ));
        }
        compile_create_table(
            diff,
            target_engine,
            tbl_schema,
            src,
            &deferred_fk_indices,
            &mut phase2_create_tables,
            &mut pending_phase4_fks,
            &mut validation_issues,
        );
    }

    // Phase 3: Alter Tables (and collect Phase 4 Add FKs from Different tables).
    for table in diff
        .tables
        .iter()
        .filter(|t| t.status == DiffStatus::Different && t.unsupported_reason.is_none())
    {
        let has_any_checked = table
            .items
            .iter()
            .any(|i| i.checked && i.unsupported_reason.is_none());
        if !has_any_checked {
            continue;
        }
        let Some(tgt) = &table.target else {
            continue;
        };
        let tbl_schema = effective_table_schema(
            target_engine,
            resolved_target_schema,
            tgt.schema.as_deref(),
        );
        compile_alter_table(
            diff,
            target_engine,
            case_sensitive,
            tbl_schema,
            table,
            tgt,
            &table_by_key,
            &drop_table_keys,
            &mut phase3_alter_tables,
            &mut pending_phase4_fks,
            &mut validation_issues,
        );
    }

    // Phase 4: Add FKs (deferred cyclic FKs from Phase 2 + Different table FK additions).
    for pending in pending_phase4_fks {
        emit_add_fk(
            target_engine,
            diff.source_schema.as_deref(),
            pending.source_table_schema.as_deref(),
            pending.table_schema.as_deref(),
            &pending.table_name,
            &pending.fk,
            &mut phase4_add_fks,
            &mut validation_issues,
        );
    }

    // Phase 5: Drop Tables (reverse topological child-before-parent, never CASCADE).
    let drop_order = topo_sort_drops(
        diff,
        target_engine,
        case_sensitive,
        resolved_target_schema,
        &drop_tables,
        &mut phase1_drop_fks,
        &mut validation_issues,
    );
    for idx in drop_order {
        let table = drop_tables[idx];
        let tbl_schema = effective_table_schema(
            target_engine,
            resolved_target_schema,
            table.target.as_ref().and_then(|t| t.schema.as_deref()),
        );
        let obj = object_ref(target_engine, tbl_schema, &table.table_name);
        phase5_drop_tables.push(build_drop_table_sql(target_engine, &obj));
    }

    let mut phase0_drop_routines_triggers = Vec::new();
    let mut phase0_drop_views = Vec::new();
    let mut phase6_create_views = Vec::new();
    let mut phase7_create_routines_triggers = Vec::new();

    // Drop triggers before functions/procedures, and all of those before views & tables.
    for kind_pass in [
        &[DdlObjectKind::Trigger][..],
        &[DdlObjectKind::Function, DdlObjectKind::Procedure][..],
    ] {
        for obj in diff.objects.iter().filter(|o| {
            o.status == DiffStatus::OnlyTarget
                && o.checked
                && o.unsupported_reason.is_none()
                && kind_pass.contains(&o.kind)
        }) {
            phase0_drop_routines_triggers.push(build_drop_ddl_object_sql(
                target_engine,
                resolved_target_schema,
                obj,
            ));
        }
    }

    for obj in diff.objects.iter().filter(|o| {
        o.status == DiffStatus::OnlyTarget
            && o.checked
            && o.unsupported_reason.is_none()
            && o.kind == DdlObjectKind::View
    }) {
        phase0_drop_views.push(build_drop_ddl_object_sql(
            target_engine,
            resolved_target_schema,
            obj,
        ));
    }

    // Create/replace views after tables are in place.
    for obj in diff.objects.iter().filter(|o| {
        matches!(o.status, DiffStatus::OnlySource | DiffStatus::Different)
            && o.checked
            && o.unsupported_reason.is_none()
            && o.kind == DdlObjectKind::View
    }) {
        let Some(src_ddl) = obj.source_ddl.as_deref() else {
            continue;
        };
        let has_or_replace = src_ddl
            .trim_start()
            .to_ascii_uppercase()
            .starts_with("CREATE OR REPLACE");
        if obj.status == DiffStatus::Different
            && (target_engine == EngineKind::Sqlite || !has_or_replace)
        {
            phase6_create_views.push(build_drop_ddl_object_sql(
                target_engine,
                resolved_target_schema,
                obj,
            ));
        }
        phase6_create_views.push(ensure_semicolon(src_ddl));
    }

    // Create/replace functions & procedures before triggers.
    for kind_pass in [
        &[DdlObjectKind::Function, DdlObjectKind::Procedure][..],
        &[DdlObjectKind::Trigger][..],
    ] {
        for obj in diff.objects.iter().filter(|o| {
            matches!(o.status, DiffStatus::OnlySource | DiffStatus::Different)
                && o.checked
                && o.unsupported_reason.is_none()
                && kind_pass.contains(&o.kind)
        }) {
            let Some(src_ddl) = obj.source_ddl.as_deref() else {
                continue;
            };
            let has_or_replace = src_ddl
                .trim_start()
                .to_ascii_uppercase()
                .starts_with("CREATE OR REPLACE");
            let needs_drop = obj.status == DiffStatus::Different
                && (obj.kind == DdlObjectKind::Trigger
                    || target_engine != EngineKind::Postgres
                    || !has_or_replace);
            if needs_drop {
                phase7_create_routines_triggers.push(build_drop_ddl_object_sql(
                    target_engine,
                    resolved_target_schema,
                    obj,
                ));
            }
            phase7_create_routines_triggers.push(ensure_semicolon(src_ddl));
        }
    }

    let mut statements = Vec::with_capacity(
        phase0_drop_routines_triggers.len()
            + phase0_drop_views.len()
            + phase1_drop_fks.len()
            + phase2_create_tables.len()
            + phase3_alter_tables.len()
            + phase4_add_fks.len()
            + phase5_drop_tables.len()
            + phase6_create_views.len()
            + phase7_create_routines_triggers.len(),
    );
    statements.extend(phase0_drop_routines_triggers);
    statements.extend(phase0_drop_views);
    statements.extend(phase1_drop_fks);
    statements.extend(phase2_create_tables);
    statements.extend(phase3_alter_tables);
    statements.extend(phase4_add_fks);
    statements.extend(phase5_drop_tables);
    statements.extend(phase6_create_views);
    statements.extend(phase7_create_routines_triggers);

    let wrap_tx = matches!(target_engine, EngineKind::Postgres | EngineKind::Sqlite);
    let note = match target_engine {
        EngineKind::Postgres | EngineKind::Sqlite => NOTE_TRANSACTIONAL,
        EngineKind::MySql | EngineKind::MariaDb => NOTE_MYSQL_IMPLICIT,
        _ => "",
    };
    let sql = if wrap_tx && statements.len() > 1 {
        format!("BEGIN;\n{}\nCOMMIT;", statements.join("\n"))
    } else {
        statements.join("\n")
    };

    CompiledSyncScript {
        statements,
        sql,
        wrap_tx,
        note,
        destructive_count,
        skipped_unsupported,
        validation_issues,
    }
}

fn ensure_semicolon(sql: &str) -> String {
    let trimmed = sql.trim();
    if trimmed.ends_with(';') {
        trimmed.to_string()
    } else {
        format!("{trimmed};")
    }
}

fn build_drop_ddl_object_sql(
    engine: EngineKind,
    resolved_target_schema: Option<&str>,
    obj: &DdlObjectDiff,
) -> String {
    let schema = effective_table_schema(engine, resolved_target_schema, obj.schema.as_deref());
    match obj.kind {
        DdlObjectKind::View => {
            format!(
                "DROP VIEW IF EXISTS {};",
                quote_qualified(engine, schema, &obj.name)
            )
        }
        DdlObjectKind::Trigger => {
            if engine == EngineKind::Postgres {
                let table_q = match obj.table.as_deref() {
                    Some(tbl) => {
                        let (t_schema, t_name) = split_object_ref(engine, tbl);
                        quote_qualified(engine, t_schema.or(schema), t_name)
                    }
                    None => quote_qualified(engine, schema, ""),
                };
                format!(
                    "DROP TRIGGER IF EXISTS {} ON {};",
                    quote_ident(engine, &obj.name),
                    table_q
                )
            } else {
                format!(
                    "DROP TRIGGER IF EXISTS {};",
                    quote_qualified(engine, schema, &obj.name)
                )
            }
        }
        DdlObjectKind::Function | DdlObjectKind::Procedure => {
            let kw = obj.kind.sql_keyword();
            if engine == EngineKind::Postgres {
                let (bare, sig) = match obj.name.find('(') {
                    Some(idx) => (&obj.name[..idx], &obj.name[idx..]),
                    None => (obj.name.as_str(), "()"),
                };
                format!(
                    "DROP {kw} IF EXISTS {}{sig};",
                    quote_qualified(engine, schema, bare)
                )
            } else {
                let bare = obj.name.split('(').next().unwrap_or(&obj.name);
                format!(
                    "DROP {kw} IF EXISTS {};",
                    quote_qualified(engine, schema, bare)
                )
            }
        }
    }
}

fn checked_supported_items(table: &TableSchemaDiff) -> impl Iterator<Item = &SchemaDiffItem> {
    table
        .items
        .iter()
        .filter(|i| i.checked && i.unsupported_reason.is_none())
}

fn ident_key(case_sensitive: bool, ident: &str) -> String {
    let trimmed = ident.trim();
    if case_sensitive {
        trimmed.to_string()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn names_equal(case_sensitive: bool, a: &str, b: &str) -> bool {
    if case_sensitive {
        a.trim() == b.trim()
    } else {
        a.trim().eq_ignore_ascii_case(b.trim())
    }
}

fn resolve_target_schema<'a>(
    diff: &'a SchemaDiff,
    target_engine: EngineKind,
    target_schema: Option<&'a str>,
) -> Option<&'a str> {
    if target_engine != EngineKind::Postgres {
        return None;
    }
    target_schema
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            diff.target_schema
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
}

fn effective_table_schema<'a>(
    target_engine: EngineKind,
    override_schema: Option<&'a str>,
    table_schema: Option<&'a str>,
) -> Option<&'a str> {
    if target_engine != EngineKind::Postgres {
        return None;
    }
    override_schema
        .or_else(|| table_schema.map(str::trim).filter(|s| !s.is_empty()))
        .or(Some("public"))
}

fn normalize_ref_table_key(
    case_sensitive: bool,
    table_schema: Option<&str>,
    active_schema: Option<&str>,
    referenced_table: &str,
) -> String {
    let trimmed = referenced_table.trim();
    let effective_schema = active_schema.or(table_schema);
    let stripped = if let Some(schema) = effective_schema
        && let Some((prefix, rest)) = trimmed.split_once('.')
    {
        if names_equal(case_sensitive, prefix, schema) {
            rest
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    ident_key(case_sensitive, stripped)
}

fn remap_fk_referenced_table(
    target_engine: EngineKind,
    source_schema: Option<&str>,
    table_schema: Option<&str>,
    target_schema: Option<&str>,
    referenced_table: &str,
) -> String {
    let trimmed = referenced_table.trim();
    if target_engine != EngineKind::Postgres {
        return trimmed.to_string();
    }
    let Some(ts) = target_schema.map(str::trim).filter(|s| !s.is_empty()) else {
        return trimmed.to_string();
    };
    let active_src = source_schema
        .or(table_schema)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some((prefix, rest)) = trimmed.split_once('.') {
        let p = prefix.trim();
        if active_src == Some(p) || p == ts {
            format!("{ts}.{}", rest.trim())
        } else {
            trimmed.to_string()
        }
    } else {
        format!("{ts}.{trimmed}")
    }
}

fn is_sqlite_autoindex(name: &str) -> bool {
    let bytes = name.trim().as_bytes();
    bytes.len() >= 17 && bytes[..17].eq_ignore_ascii_case(b"sqlite_autoindex_")
}

fn table_ident(engine: EngineKind, schema: Option<&str>, table: &str) -> String {
    let name = table.trim();
    match engine {
        EngineKind::Postgres => {
            let s = schema
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .unwrap_or("public");
            quote_qualified(engine, Some(s), name)
        }
        _ => quote_ident(engine, name),
    }
}

fn validate_cross_table_dependencies(
    diff: &SchemaDiff,
    case_sensitive: bool,
    table_by_key: &HashMap<String, &TableSchemaDiff>,
    create_tables: &[&TableSchemaDiff],
    drop_tables: &[&TableSchemaDiff],
    drop_table_keys: &HashSet<String>,
    validation_issues: &mut Vec<String>,
) {
    // 1. Checked OnlySource tables must not depend on unchecked/unsupported OnlySource tables
    //    or OnlyTarget tables being dropped.
    for table in create_tables {
        let Some(src) = &table.source else {
            continue;
        };
        let self_key = ident_key(case_sensitive, &table.table_name);
        for fk in &src.foreign_keys {
            let ref_key = normalize_ref_table_key(
                case_sensitive,
                src.schema.as_deref(),
                diff.source_schema.as_deref(),
                &fk.referenced_table,
            );
            if ref_key == self_key {
                continue;
            }
            let Some(&ref_table) = table_by_key.get(&ref_key) else {
                continue;
            };
            match ref_table.status {
                DiffStatus::OnlySource
                    if !ref_table.checked || ref_table.unsupported_reason.is_some() =>
                {
                    validation_issues.push(format!(
                        "Table \"{}\" cannot be created because referenced parent table \"{}\" is not selected.",
                        table.table_name, ref_table.table_name
                    ));
                }
                DiffStatus::OnlyTarget if ref_table.checked => {
                    validation_issues.push(format!(
                        "Table \"{}\" cannot be created because referenced parent table \"{}\" is marked to be dropped.",
                        table.table_name, ref_table.table_name
                    ));
                }
                _ => {}
            }
        }
    }

    // 2. Checked OnlyTarget tables must not still be referenced by remaining tables' active FKs.
    if drop_tables.is_empty() {
        return;
    }
    for other in &diff.tables {
        if other.status == DiffStatus::OnlySource {
            continue;
        }
        if other.status == DiffStatus::OnlyTarget && other.checked {
            continue;
        }
        let Some(tgt) = &other.target else {
            continue;
        };
        let dropped_fk_targets: Vec<&ForeignKeyInfo> = if other.status == DiffStatus::Different {
            checked_supported_items(other)
                .filter_map(|i| {
                    if i.kind == SchemaItemKind::ForeignKey
                        && matches!(i.status, DiffStatus::OnlyTarget | DiffStatus::Different)
                        && let SchemaItemPayload::ForeignKey {
                            target: Some(tfk), ..
                        } = &i.payload
                    {
                        Some(tfk)
                    } else {
                        None
                    }
                })
                .collect()
        } else {
            Vec::new()
        };

        for fk in &tgt.foreign_keys {
            if dropped_fk_targets
                .iter()
                .any(|dfk| fk_matches(case_sensitive, dfk, fk))
            {
                continue;
            }
            let ref_key = normalize_ref_table_key(
                case_sensitive,
                tgt.schema.as_deref(),
                diff.target_schema.as_deref(),
                &fk.referenced_table,
            );
            if drop_table_keys.contains(&ref_key)
                && let Some(&dropped_parent) = table_by_key.get(&ref_key)
            {
                validation_issues.push(format!(
                    "Table \"{}\" cannot be dropped because table \"{}\" still references it via a foreign key.",
                    dropped_parent.table_name, other.table_name
                ));
            }
        }
    }
}

fn topo_sort_creates(
    diff: &SchemaDiff,
    case_sensitive: bool,
    create_tables: &[&TableSchemaDiff],
) -> Vec<(usize, HashSet<usize>)> {
    let n = create_tables.len();
    if n == 0 {
        return Vec::new();
    }

    let key_to_idx: HashMap<String, usize> = create_tables
        .iter()
        .enumerate()
        .map(|(i, t)| (ident_key(case_sensitive, &t.table_name), i))
        .collect();

    let mut parents: Vec<HashSet<usize>> = vec![HashSet::new(); n];
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    // For each table i, map parent_idx -> Vec<fk_index> on src.foreign_keys.
    let mut fk_deps: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];

    for (i, table) in create_tables.iter().enumerate() {
        let Some(src) = &table.source else {
            continue;
        };
        for (fk_idx, fk) in src.foreign_keys.iter().enumerate() {
            let ref_key = normalize_ref_table_key(
                case_sensitive,
                src.schema.as_deref(),
                diff.source_schema.as_deref(),
                &fk.referenced_table,
            );
            if let Some(&p) = key_to_idx.get(&ref_key)
                && p != i
            {
                fk_deps[i].push((p, fk_idx));
                if parents[i].insert(p) {
                    children[p].push(i);
                }
            }
        }
    }

    let mut in_degree: Vec<usize> = parents.iter().map(HashSet::len).collect();
    let sort_key = |i: usize| {
        let name = &create_tables[i].table_name;
        (name.to_ascii_lowercase(), name.clone(), i)
    };

    let mut available: BTreeSet<(String, String, usize)> = (0..n)
        .filter(|&i| in_degree[i] == 0)
        .map(sort_key)
        .collect();
    let mut emitted = vec![false; n];
    let mut order = Vec::with_capacity(n);

    while order.len() < n {
        let (u, deferred_fks) = if let Some(entry) = available.pop_first() {
            (entry.2, HashSet::new())
        } else {
            // Cycle detected: pick un-emitted node with lowest in-degree, then alphabetical.
            let u = (0..n)
                .filter(|&i| !emitted[i])
                .min_by_key(|&i| (in_degree[i], sort_key(i)))
                .expect("remaining un-emitted nodes exist");
            let deferred: HashSet<usize> = fk_deps[u]
                .iter()
                .filter(|(p, _)| !emitted[*p])
                .map(|(_, fk_idx)| *fk_idx)
                .collect();
            in_degree[u] = 0;
            (u, deferred)
        };

        emitted[u] = true;
        order.push((u, deferred_fks));

        for &child in &children[u] {
            if emitted[child] || in_degree[child] == 0 {
                continue;
            }
            in_degree[child] -= 1;
            if in_degree[child] == 0 {
                available.insert(sort_key(child));
            }
        }
    }

    order
}

#[allow(clippy::too_many_arguments)]
fn compile_create_table(
    diff: &SchemaDiff,
    target_engine: EngineKind,
    tbl_schema: Option<&str>,
    src: &ObjectSchema,
    deferred_fk_indices: &HashSet<usize>,
    phase2_create_tables: &mut Vec<String>,
    pending_phase4_fks: &mut Vec<PendingAddFk>,
    validation_issues: &mut Vec<String>,
) {
    let mut full_state = SchemaEditorState::new_create(target_engine, tbl_schema.map(str::to_string));
    full_state.columns.clear();
    full_state.set_table_name(&src.name);

    for col in &src.columns {
        full_state.add_column();
        if let Some(draft) = full_state.columns.last_mut() {
            draft.name = col.name.clone();
            draft.data_type = col.data_type.clone();
            draft.nullable = col.nullable && !col.is_primary_key;
            draft.default_value = col.default_value.clone();
            draft.is_primary_key = col.is_primary_key;
            draft.is_auto_generated = col.is_auto_generated;
            draft.is_generated = col.is_generated;
            draft.on_update_expr = col.on_update_expr.clone();
        }
    }

    for idx in &src.indexes {
        if idx.is_primary {
            // Preserve the Source PK column order (e.g. composite `(b, a)`), which
            // per-column `is_primary_key` flags alone would reorder to table order.
            if !idx.columns.is_empty() {
                let id = full_state.add_index();
                if let Some(draft) = full_state.indexes.iter_mut().find(|i| i.id == id) {
                    draft.name = if idx.name.trim().is_empty() {
                        "PRIMARY".to_string()
                    } else {
                        idx.name.clone()
                    };
                    draft.name_custom = true;
                    draft.columns = idx.columns.clone();
                    draft.is_unique = true;
                    draft.is_primary = true;
                }
            }
            continue;
        }
        if target_engine == EngineKind::Sqlite && is_sqlite_autoindex(&idx.name) {
            continue;
        }
        full_state.add_index();
        if let Some(draft) = full_state.indexes.last_mut() {
            draft.name = idx.name.clone();
            draft.name_custom = true;
            draft.columns = idx.columns.clone();
            draft.is_unique = idx.is_unique;
            draft.constraint_name = idx.constraint_name.clone();
            draft.is_immutable = idx.is_immutable;
        }
    }

    // Validate all FKs (including deferred ones) before stripping deferred back-edges.
    let mut deferred_fk_draft_ids = HashSet::new();
    for (fk_idx, fk) in src.foreign_keys.iter().enumerate() {
        let fk_id = full_state.add_foreign_key();
        if deferred_fk_indices.contains(&fk_idx) {
            deferred_fk_draft_ids.insert(fk_id);
        }
        if let Some(draft) = full_state.foreign_keys.last_mut() {
            draft.name = fk.name.clone().unwrap_or_default();
            draft.name_custom = fk.name.is_some();
            draft.columns = fk.columns.clone();
            draft.referenced_table = remap_fk_referenced_table(
                target_engine,
                diff.source_schema.as_deref(),
                src.schema.as_deref(),
                tbl_schema,
                &fk.referenced_table,
            );
            draft.referenced_columns = fk.referenced_columns.clone();
            draft.referenced_database = fk.referenced_database.clone();
            draft.on_delete = FkAction::from_sql(fk.on_delete.as_deref());
            draft.on_update = FkAction::from_sql(fk.on_update.as_deref());
        }
    }

    if !deferred_fk_draft_ids.is_empty() {
        let full_issues = validate(&full_state);
        if !full_issues.is_empty() {
            for issue in full_issues {
                validation_issues.push(format!("{}: {}", src.name, issue.message));
            }
            return;
        }
        full_state
            .foreign_keys
            .retain(|f| !deferred_fk_draft_ids.contains(&f.id));
    }

    match build_ddl(&full_state) {
        Ok(compiled) => {
            phase2_create_tables.extend(compiled.statements);
            for fk_idx in 0..src.foreign_keys.len() {
                if deferred_fk_indices.contains(&fk_idx) {
                    pending_phase4_fks.push(PendingAddFk {
                        table_name: src.name.clone(),
                        table_schema: tbl_schema.map(str::to_string),
                        source_table_schema: src.schema.clone(),
                        fk: src.foreign_keys[fk_idx].clone(),
                    });
                }
            }
        }
        Err(issues) => {
            for issue in issues {
                validation_issues.push(format!("{}: {}", src.name, issue.message));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compile_alter_table(
    diff: &SchemaDiff,
    target_engine: EngineKind,
    case_sensitive: bool,
    tbl_schema: Option<&str>,
    table: &TableSchemaDiff,
    tgt: &ObjectSchema,
    table_by_key: &HashMap<String, &TableSchemaDiff>,
    drop_table_keys: &HashSet<String>,
    phase3_alter_tables: &mut Vec<String>,
    pending_phase4_fks: &mut Vec<PendingAddFk>,
    validation_issues: &mut Vec<String>,
) {
    let mut remapped_tgt = tgt.clone();
    if target_engine == EngineKind::Postgres {
        remapped_tgt.schema = tbl_schema.map(str::to_string);
    }
    let mut state = SchemaEditorState::new_alter(target_engine, remapped_tgt);

    // Strip checked Phase 1 FK drops from `state.foreign_keys` so Phase 3 neither re-emits
    // DROP CONSTRAINT nor falsely treats them as active when validating DropColumn.
    // Unchecked FKs remain in `state.foreign_keys` so DropColumn conflicts are caught!
    for item in checked_supported_items(table) {
        if item.kind == SchemaItemKind::ForeignKey
            && matches!(item.status, DiffStatus::OnlyTarget | DiffStatus::Different)
            && let SchemaItemPayload::ForeignKey {
                target: Some(tgt_fk),
                ..
            } = &item.payload
            && let Some(pos) = state
                .foreign_keys
                .iter()
                .position(|f| f.original.as_ref().is_some_and(|o| fk_matches(case_sensitive, o, tgt_fk)))
        {
            state.foreign_keys.remove(pos);
        }
    }

    // Apply checked column and index edits to `state`.
    for item in checked_supported_items(table) {
        match (item.kind, item.status) {
            (SchemaItemKind::Column, DiffStatus::OnlySource) => {
                if let SchemaItemPayload::Column {
                    source: Some(src_col),
                    ..
                } = &item.payload
                {
                    state.add_column();
                    if let Some(draft) = state.columns.last_mut() {
                        draft.name = src_col.name.clone();
                        draft.data_type = src_col.data_type.clone();
                        draft.nullable = src_col.nullable;
                        draft.default_value = src_col.default_value.clone();
                        draft.is_primary_key = src_col.is_primary_key;
                        draft.is_auto_generated = src_col.is_auto_generated;
                        draft.is_generated = src_col.is_generated;
                        draft.on_update_expr = src_col.on_update_expr.clone();
                    }
                }
            }
            (SchemaItemKind::Column, DiffStatus::OnlyTarget) => {
                if let SchemaItemPayload::Column {
                    target: Some(tgt_col),
                    ..
                } = &item.payload
                    && let Some(draft) = state.columns.iter_mut().find(|c| {
                        c.original
                            .as_ref()
                            .is_some_and(|o| names_equal(case_sensitive, &o.name, &tgt_col.name))
                    })
                {
                    draft.dropped = true;
                }
            }
            (SchemaItemKind::Column, DiffStatus::Different) => {
                if let SchemaItemPayload::Column {
                    source: Some(src_col),
                    target: Some(tgt_col),
                } = &item.payload
                    && let Some(draft) = state.columns.iter_mut().find(|c| {
                        c.original
                            .as_ref()
                            .is_some_and(|o| names_equal(case_sensitive, &o.name, &tgt_col.name))
                    })
                {
                    if normalize_type(diff.source_engine, &src_col.data_type)
                        != normalize_type(target_engine, &tgt_col.data_type)
                    {
                        draft.data_type = src_col.data_type.clone();
                    }
                    draft.nullable = src_col.nullable;
                    draft.default_value = src_col.default_value.clone();
                    draft.on_update_expr = src_col.on_update_expr.clone();
                }
            }
            (SchemaItemKind::Index, DiffStatus::OnlySource) => {
                if let SchemaItemPayload::Index {
                    source: Some(src_idx),
                    ..
                } = &item.payload
                {
                    state.add_index();
                    if let Some(draft) = state.indexes.last_mut() {
                        draft.name = src_idx.name.clone();
                        draft.name_custom = true;
                        draft.columns = src_idx.columns.clone();
                        draft.is_unique = src_idx.is_unique;
                    }
                }
            }
            (SchemaItemKind::Index, DiffStatus::OnlyTarget) => {
                if let SchemaItemPayload::Index {
                    target: Some(tgt_idx),
                    ..
                } = &item.payload
                    && let Some(draft) = state.indexes.iter_mut().find(|i| {
                        !i.dropped
                            && i.original
                                .as_ref()
                                .is_some_and(|o| names_equal(case_sensitive, &o.name, &tgt_idx.name))
                    })
                {
                    draft.dropped = true;
                }
            }
            (SchemaItemKind::Index, DiffStatus::Different) => {
                if let SchemaItemPayload::Index {
                    source: Some(src_idx),
                    target: Some(tgt_idx),
                } = &item.payload
                {
                    if let Some(draft) = state.indexes.iter_mut().find(|i| {
                        !i.dropped
                            && i.original
                                .as_ref()
                                .is_some_and(|o| names_equal(case_sensitive, &o.name, &tgt_idx.name))
                    }) {
                        draft.dropped = true;
                    }
                    state.add_index();
                    if let Some(draft) = state.indexes.last_mut() {
                        draft.name = src_idx.name.clone();
                        draft.name_custom = true;
                        draft.columns = src_idx.columns.clone();
                        draft.is_unique = src_idx.is_unique;
                    }
                }
            }
            _ => {}
        }
    }

    match build_ddl(&state) {
        Ok(compiled) => phase3_alter_tables.extend(compiled.statements),
        Err(issues) => {
            for issue in issues {
                validation_issues.push(format!("{}: {}", table.table_name, issue.message));
            }
        }
    }

    // Queue and validate Phase 4 Add FKs against effective post-Phase-3 columns and tables.
    let effective_cols = state.effective_column_names();
    for item in checked_supported_items(table) {
        if item.kind != SchemaItemKind::ForeignKey
            || !matches!(item.status, DiffStatus::OnlySource | DiffStatus::Different)
        {
            continue;
        }
        let SchemaItemPayload::ForeignKey {
            source: Some(src_fk),
            ..
        } = &item.payload
        else {
            continue;
        };

        let mut fk_valid = true;
        for local_col in &src_fk.columns {
            if !effective_cols
                .iter()
                .any(|c| names_equal(case_sensitive, c, local_col))
            {
                validation_issues.push(format!(
                    "{}: Foreign key \"{}\" references unknown or dropped column \"{}\".",
                    table.table_name, item.name, local_col
                ));
                fk_valid = false;
            }
        }

        let ref_key = normalize_ref_table_key(
            case_sensitive,
            table.source.as_ref().and_then(|s| s.schema.as_deref()),
            diff.source_schema.as_deref(),
            &src_fk.referenced_table,
        );
        if let Some(&ref_tbl) = table_by_key.get(&ref_key) {
            if ref_tbl.status == DiffStatus::OnlySource
                && (!ref_tbl.checked || ref_tbl.unsupported_reason.is_some())
            {
                validation_issues.push(format!(
                    "{}: Foreign key \"{}\" references unselected new table \"{}\".",
                    table.table_name, item.name, ref_tbl.table_name
                ));
                fk_valid = false;
            } else if drop_table_keys.contains(&ref_key) {
                validation_issues.push(format!(
                    "{}: Foreign key \"{}\" references table \"{}\" which is marked to be dropped.",
                    table.table_name, item.name, ref_tbl.table_name
                ));
                fk_valid = false;
            }
        }

        if fk_valid {
            pending_phase4_fks.push(PendingAddFk {
                table_name: target_table_name(table).to_string(),
                table_schema: tbl_schema.map(str::to_string),
                source_table_schema: table.source.as_ref().and_then(|s| s.schema.clone()),
                fk: src_fk.clone(),
            });
        }
    }
}

/// Name of the table as it exists on the Target (preserves Target casing for DDL).
fn target_table_name(table: &TableSchemaDiff) -> &str {
    table
        .target
        .as_ref()
        .map_or(table.table_name.as_str(), |t| t.name.as_str())
}

fn fk_matches(case_sensitive: bool, a: &ForeignKeyInfo, b: &ForeignKeyInfo) -> bool {
    match (&a.name, &b.name) {
        (Some(an), Some(bn)) if !an.trim().is_empty() && !bn.trim().is_empty() => {
            names_equal(case_sensitive, an, bn)
        }
        _ => {
            a.columns.len() == b.columns.len()
                && a.columns
                    .iter()
                    .zip(&b.columns)
                    .all(|(x, y)| names_equal(case_sensitive, x, y))
                && names_equal(case_sensitive, &a.referenced_table, &b.referenced_table)
        }
    }
}

fn emit_drop_fk(
    target_engine: EngineKind,
    tbl_schema: Option<&str>,
    table_name: &str,
    fk: &ForeignKeyInfo,
    phase1_drop_fks: &mut Vec<String>,
    validation_issues: &mut Vec<String>,
) {
    let Some(fk_name) = fk
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        validation_issues.push(format!(
            "{table_name}: Cannot drop foreign key on ({}) without a constraint name.",
            fk.columns.join(", ")
        ));
        return;
    };
    let table_sql = table_ident(target_engine, tbl_schema, table_name);
    let fk_q = quote_ident(target_engine, fk_name);
    match target_engine {
        EngineKind::Postgres => {
            phase1_drop_fks.push(format!("ALTER TABLE {table_sql} DROP CONSTRAINT {fk_q};"));
        }
        EngineKind::MySql | EngineKind::MariaDb => {
            phase1_drop_fks.push(format!("ALTER TABLE {table_sql} DROP FOREIGN KEY {fk_q};"));
        }
        _ => {
            validation_issues.push(format!(
                "{table_name}: Dropping foreign key \"{fk_name}\" is not supported on {target_engine:?}."
            ));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_add_fk(
    target_engine: EngineKind,
    source_schema: Option<&str>,
    source_table_schema: Option<&str>,
    tbl_schema: Option<&str>,
    table_name: &str,
    fk: &ForeignKeyInfo,
    phase4_add_fks: &mut Vec<String>,
    validation_issues: &mut Vec<String>,
) {
    if !matches!(
        target_engine,
        EngineKind::Postgres | EngineKind::MySql | EngineKind::MariaDb
    ) {
        validation_issues.push(format!(
            "{table_name}: Adding foreign key via ALTER TABLE is not supported on {target_engine:?}."
        ));
        return;
    }

    let table_sql = table_ident(target_engine, tbl_schema, table_name);
    let constraint = fk
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|n| format!("CONSTRAINT {} ", quote_ident(target_engine, n)))
        .unwrap_or_default();

    let remapped_ref = remap_fk_referenced_table(
        target_engine,
        source_schema,
        source_table_schema,
        tbl_schema,
        &fk.referenced_table,
    );
    let ref_sql = match target_engine {
        EngineKind::Postgres => {
            let (s, n) = split_object_ref(target_engine, remapped_ref.trim());
            quote_qualified(target_engine, s, n)
        }
        _ => quote_ident(target_engine, remapped_ref.trim()),
    };

    let join_cols = |cols: &[String]| -> String {
        cols.iter()
            .map(|c| quote_ident(target_engine, c.trim()))
            .collect::<Vec<_>>()
            .join(", ")
    };

    let mut clause = format!(
        "{constraint}FOREIGN KEY ({}) REFERENCES {ref_sql} ({})",
        join_cols(&fk.columns),
        join_cols(&fk.referenced_columns),
    );
    let on_delete = FkAction::from_sql(fk.on_delete.as_deref());
    let on_update = FkAction::from_sql(fk.on_update.as_deref());
    if on_delete != FkAction::NoAction {
        clause.push_str(&format!(" ON DELETE {}", on_delete.as_sql()));
    }
    if on_update != FkAction::NoAction {
        clause.push_str(&format!(" ON UPDATE {}", on_update.as_sql()));
    }

    phase4_add_fks.push(format!("ALTER TABLE {table_sql} ADD {clause};"));
}

fn topo_sort_drops(
    diff: &SchemaDiff,
    target_engine: EngineKind,
    case_sensitive: bool,
    resolved_target_schema: Option<&str>,
    drop_tables: &[&TableSchemaDiff],
    phase1_drop_fks: &mut Vec<String>,
    validation_issues: &mut Vec<String>,
) -> Vec<usize> {
    let m = drop_tables.len();
    if m == 0 {
        return Vec::new();
    }

    let key_to_idx: HashMap<String, usize> = drop_tables
        .iter()
        .enumerate()
        .map(|(i, t)| (ident_key(case_sensitive, &t.table_name), i))
        .collect();

    // Child c references parent p -> c must be dropped before p (edge c -> p).
    let mut parents_of: Vec<HashSet<usize>> = vec![HashSet::new(); m];
    let mut children_of: Vec<Vec<(usize, &ForeignKeyInfo)>> = vec![Vec::new(); m];
    let mut in_degree = vec![0usize; m];

    for (c, table) in drop_tables.iter().enumerate() {
        let Some(tgt) = &table.target else {
            continue;
        };
        for fk in &tgt.foreign_keys {
            let ref_key = normalize_ref_table_key(
                case_sensitive,
                tgt.schema.as_deref(),
                diff.target_schema.as_deref(),
                &fk.referenced_table,
            );
            if let Some(&p) = key_to_idx.get(&ref_key)
                && p != c
            {
                children_of[p].push((c, fk));
                if parents_of[c].insert(p) {
                    in_degree[p] += 1;
                }
            }
        }
    }

    let sort_key = |i: usize| {
        let name = &drop_tables[i].table_name;
        (name.to_ascii_lowercase(), name.clone(), i)
    };
    let mut available: BTreeSet<(String, String, usize)> = (0..m)
        .filter(|&i| in_degree[i] == 0)
        .map(sort_key)
        .collect();
    let mut emitted = vec![false; m];
    let mut order = Vec::with_capacity(m);

    while order.len() < m {
        let u = if let Some(entry) = available.pop_first() {
            entry.2
        } else {
            // Cycle among dropped tables: drop incoming FKs in Phase 1 to break cycle without CASCADE.
            let u = (0..m)
                .filter(|&i| !emitted[i])
                .min_by_key(|&i| (in_degree[i], sort_key(i)))
                .expect("remaining un-emitted nodes exist");
            if target_engine == EngineKind::Sqlite {
                validation_issues.push(format!(
                    "Table \"{}\": cyclic foreign keys between dropped tables cannot be resolved on SQLite without CASCADE.",
                    drop_tables[u].table_name
                ));
            } else {
                for &(c, fk) in &children_of[u] {
                    if !emitted[c] {
                        let c_table = drop_tables[c];
                        let c_schema = effective_table_schema(
                            target_engine,
                            resolved_target_schema,
                            c_table.target.as_ref().and_then(|t| t.schema.as_deref()),
                        );
                        emit_drop_fk(
                            target_engine,
                            c_schema,
                            &c_table.table_name,
                            fk,
                            phase1_drop_fks,
                            validation_issues,
                        );
                    }
                }
            }
            in_degree[u] = 0;
            u
        };

        emitted[u] = true;
        order.push(u);

        for &parent in &parents_of[u] {
            if emitted[parent] || in_degree[parent] == 0 {
                continue;
            }
            in_degree[parent] -= 1;
            if in_degree[parent] == 0 {
                available.insert(sort_key(parent));
            }
        }
    }

    order
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
    use manta_core::driver::{
        ColumnInfo, DriverAdapter, ForeignKeyInfo, IndexInfo, ObjectSchema,
    };
    use manta_drivers::sqlite::SqliteDriver;
    use tempfile::TempDir;

    use super::*;
    use crate::compare::DiffStatus;
    use crate::compare::schema_diff::{SchemaItemKind, diff_schemas};

    fn col(name: &str, data_type: &str, nullable: bool, is_pk: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.to_string(),
            data_type: data_type.to_string(),
            nullable,
            is_primary_key: is_pk,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }
    }

    fn fk(
        name: Option<&str>,
        columns: &[&str],
        ref_table: &str,
        ref_columns: &[&str],
    ) -> ForeignKeyInfo {
        ForeignKeyInfo {
            name: name.map(str::to_string),
            columns: columns.iter().map(|s| (*s).to_string()).collect(),
            referenced_table: ref_table.to_string(),
            referenced_columns: ref_columns.iter().map(|s| (*s).to_string()).collect(),
            referenced_database: None,
            on_delete: None,
            on_update: None,
        }
    }

    fn idx(name: &str, columns: &[&str], is_unique: bool) -> IndexInfo {
        IndexInfo {
            name: name.to_string(),
            columns: columns.iter().map(|s| (*s).to_string()).collect(),
            is_unique,
            is_primary: false,
            constraint_name: None,
            is_immutable: false,
        }
    }

    fn table(
        schema: Option<&str>,
        name: &str,
        columns: Vec<ColumnInfo>,
        indexes: Vec<IndexInfo>,
        foreign_keys: Vec<ForeignKeyInfo>,
    ) -> ObjectSchema {
        ObjectSchema {
            name: name.to_string(),
            schema: schema.map(str::to_string),
            kind: "table".to_string(),
            columns,
            indexes,
            foreign_keys,
        }
    }

    #[test]
    fn create_table_preserves_composite_primary_key_column_order() {
        let mut pk = idx("", &["b", "a"], true);
        pk.is_primary = true;
        let pairs = table(
            None,
            "pairs",
            vec![
                col("a", "integer", false, true),
                col("b", "integer", false, true),
                col("note", "text", true, false),
            ],
            vec![pk],
            vec![],
        );
        for engine in [EngineKind::Postgres, EngineKind::MySql, EngineKind::Sqlite] {
            let schema = (engine == EngineKind::Postgres).then_some("public");
            let mut src = pairs.clone();
            src.schema = schema.map(str::to_string);
            let diff = diff_schemas(engine, engine, &[src], &[], schema, schema);
            let script = compile_schema_sync(&diff, engine, schema);
            assert!(script.validation_issues.is_empty(), "{engine:?}: {:?}", script.validation_issues);
            let create = script
                .statements
                .iter()
                .find(|s| s.contains("CREATE TABLE"))
                .unwrap_or_else(|| panic!("{engine:?}: no CREATE TABLE in {:?}", script.statements));
            let pk_line = create
                .lines()
                .find(|l| l.contains("PRIMARY KEY"))
                .unwrap_or_else(|| panic!("{engine:?}: no PRIMARY KEY in {create}"));
            let b_pos = pk_line.find('b').unwrap();
            let a_pos = pk_line[pk_line.find('(').unwrap()..].find('a').unwrap()
                + pk_line.find('(').unwrap();
            assert!(b_pos < a_pos, "{engine:?}: PK order lost: {pk_line}");
            assert!(
                !script.statements.iter().any(|s| s.contains("INDEX") && s.contains("PRIMARY")),
                "{engine:?}: PK must not be emitted as a secondary index: {:?}",
                script.statements
            );
        }
    }

    #[test]
    fn mysql_fk_drop_and_add_use_target_table_casing() {
        let users = table(None, "users", vec![col("id", "int", false, true)], vec![], vec![]);
        let cols = || {
            vec![
                col("id", "int", false, true),
                col("user_id", "int", true, false),
                col("owner_id", "int", true, false),
            ]
        };
        let src_orders = table(
            None,
            "Orders",
            cols(),
            vec![],
            vec![fk(Some("fk_new"), &["user_id"], "users", &["id"])],
        );
        let tgt_orders = table(
            None,
            "orders",
            cols(),
            vec![],
            vec![fk(Some("fk_old"), &["owner_id"], "users", &["id"])],
        );
        let mut diff = diff_schemas(
            EngineKind::MySql,
            EngineKind::MySql,
            &[src_orders, users.clone()],
            &[tgt_orders, users],
            None,
            None,
        );
        diff.select_all();
        let script = compile_schema_sync(&diff, EngineKind::MySql, None);
        assert!(script.validation_issues.is_empty(), "{:?}", script.validation_issues);
        let drop = script
            .statements
            .iter()
            .find(|s| s.contains("DROP FOREIGN KEY"))
            .expect("phase 1 FK drop");
        let add = script
            .statements
            .iter()
            .find(|s| s.contains("ADD CONSTRAINT") && s.contains("fk_new"))
            .expect("phase 4 FK add");
        assert!(drop.contains("`orders`"), "{drop}");
        assert!(add.contains("`orders`"), "{add}");
        assert!(
            !script.statements.iter().any(|s| s.contains("`Orders`")),
            "{:?}",
            script.statements
        );
    }

    #[test]
    fn orders_creates_parent_before_child_and_drops_child_before_parent_without_cascade() {
        let users = table(
            Some("public"),
            "users",
            vec![col("id", "bigint", false, true)],
            vec![],
            vec![],
        );
        let orders = table(
            Some("public"),
            "orders",
            vec![
                col("id", "bigint", false, true),
                col("user_id", "bigint", false, false),
            ],
            vec![],
            vec![fk(Some("fk_orders_user"), &["user_id"], "users", &["id"])],
        );

        let create_diff = diff_schemas(
            EngineKind::Postgres,
            EngineKind::Postgres,
            &[orders.clone(), users.clone()],
            &[],
            Some("public"),
            Some("public"),
        );
        let create_script = compile_schema_sync(&create_diff, EngineKind::Postgres, Some("public"));
        assert!(create_script.validation_issues.is_empty());
        assert!(!create_script.is_empty());
        assert_eq!(create_script.destructive_count, 0);
        let users_pos = create_script
            .statements
            .iter()
            .position(|s| s.contains(r#"CREATE TABLE "public"."users""#))
            .expect("CREATE TABLE users missing");
        let orders_pos = create_script
            .statements
            .iter()
            .position(|s| s.contains(r#"CREATE TABLE "public"."orders""#))
            .expect("CREATE TABLE orders missing");
        assert!(users_pos < orders_pos, "parent users must precede child orders");

        let mut drop_diff = diff_schemas(
            EngineKind::Postgres,
            EngineKind::Postgres,
            &[],
            &[users, orders],
            Some("public"),
            Some("public"),
        );
        drop_diff.select_all();
        let drop_script = compile_schema_sync(&drop_diff, EngineKind::Postgres, Some("public"));
        assert!(drop_script.validation_issues.is_empty());
        assert_eq!(drop_script.destructive_count, 2);
        let drop_orders_pos = drop_script
            .statements
            .iter()
            .position(|s| s.contains(r#"DROP TABLE "public"."orders""#))
            .expect("DROP TABLE orders missing");
        let drop_users_pos = drop_script
            .statements
            .iter()
            .position(|s| s.contains(r#"DROP TABLE "public"."users""#))
            .expect("DROP TABLE users missing");
        assert!(
            drop_orders_pos < drop_users_pos,
            "child orders must be dropped before parent users"
        );
        assert!(
            !drop_script.sql.to_ascii_lowercase().contains("cascade"),
            "DROP TABLE must never emit CASCADE"
        );
        let (preview, remaining) = drop_script.preview_sql(1);
        assert!(preview.contains(r#"DROP TABLE "public"."orders""#));
        assert_eq!(remaining, 1);
    }

    #[test]
    fn defers_cyclic_new_table_fks_to_phase_4() {
        let a = table(
            Some("public"),
            "a",
            vec![
                col("id", "bigint", false, true),
                col("b_id", "bigint", true, false),
            ],
            vec![],
            vec![fk(Some("fk_a_b"), &["b_id"], "b", &["id"])],
        );
        let b = table(
            Some("public"),
            "b",
            vec![
                col("id", "bigint", false, true),
                col("a_id", "bigint", true, false),
            ],
            vec![],
            vec![fk(Some("fk_b_a"), &["a_id"], "a", &["id"])],
        );

        let diff = diff_schemas(
            EngineKind::Postgres,
            EngineKind::Postgres,
            &[b, a],
            &[],
            Some("public"),
            Some("public"),
        );
        let script = compile_schema_sync(&diff, EngineKind::Postgres, Some("public"));
        assert!(
            script.validation_issues.is_empty(),
            "unexpected validation issues: {:?}",
            script.validation_issues
        );

        let create_a_pos = script
            .statements
            .iter()
            .position(|s| s.contains(r#"CREATE TABLE "public"."a""#))
            .expect("CREATE TABLE a missing");
        let create_b_pos = script
            .statements
            .iter()
            .position(|s| s.contains(r#"CREATE TABLE "public"."b""#))
            .expect("CREATE TABLE b missing");
        assert!(!script.statements[create_a_pos].contains("FOREIGN KEY"));

        let alter_fk_pos = script
            .statements
            .iter()
            .position(|s| {
                s.contains(r#"ALTER TABLE "public"."a""#)
                    && s.contains("ADD CONSTRAINT")
                    && s.contains("FOREIGN KEY")
            })
            .expect("deferred Phase 4 ADD CONSTRAINT FOREIGN KEY missing");
        assert!(create_a_pos < alter_fk_pos && create_b_pos < alter_fk_pos);
    }

    #[test]
    fn remaps_pg_target_schema_and_sets_engine_wrap_tx() {
        let users = table(
            Some("public"),
            "users",
            vec![col("id", "bigint", false, true)],
            vec![],
            vec![],
        );
        let orders = table(
            Some("public"),
            "orders",
            vec![
                col("id", "bigint", false, true),
                col("user_id", "bigint", false, false),
            ],
            vec![],
            vec![fk(
                Some("fk_orders_user"),
                &["user_id"],
                "public.users",
                &["id"],
            )],
        );
        let pg_diff = diff_schemas(
            EngineKind::Postgres,
            EngineKind::Postgres,
            &[users, orders],
            &[],
            Some("public"),
            Some("v2"),
        );
        let pg_script = compile_schema_sync(&pg_diff, EngineKind::Postgres, Some("v2"));
        assert!(pg_script.validation_issues.is_empty());
        assert!(pg_script.wrap_tx);
        assert!(pg_script.sql.contains(r#"CREATE TABLE "v2"."orders""#));
        assert!(pg_script.sql.contains(r#"REFERENCES "v2"."users""#));

        let sq_table = table(
            None,
            "items",
            vec![col("id", "INTEGER", false, true)],
            vec![],
            vec![],
        );
        let sq_diff = diff_schemas(
            EngineKind::Sqlite,
            EngineKind::Sqlite,
            std::slice::from_ref(&sq_table),
            &[],
            None,
            None,
        );
        let sq_script = compile_schema_sync(&sq_diff, EngineKind::Sqlite, None);
        assert!(sq_script.wrap_tx);

        let my_diff = diff_schemas(
            EngineKind::MySql,
            EngineKind::MariaDb,
            &[table(
                None,
                "items",
                vec![col("id", "bigint", false, true)],
                vec![],
                vec![],
            )],
            &[],
            None,
            None,
        );
        let my_script = compile_schema_sync(&my_diff, EngineKind::MariaDb, None);
        assert!(!my_script.wrap_tx);
        assert_eq!(my_script.note, NOTE_MYSQL_IMPLICIT);

        let cross_diff = diff_schemas(
            EngineKind::Postgres,
            EngineKind::MySql,
            &[sq_table],
            &[],
            None,
            None,
        );
        let cross_script = compile_schema_sync(&cross_diff, EngineKind::MySql, None);
        assert!(cross_script.is_empty());
        assert!(!cross_script.wrap_tx);
        assert_eq!(cross_script.note, NOTE_CROSS_ENGINE);
    }

    #[test]
    fn surfaces_partial_selection_validation_issues() {
        // 1. DropColumn checked while an existing index on that column remains unchecked.
        let src_no_col = table(
            Some("public"),
            "items",
            vec![col("id", "bigint", false, true)],
            vec![],
            vec![],
        );
        let tgt_with_col_and_idx = table(
            Some("public"),
            "items",
            vec![
                col("id", "bigint", false, true),
                col("code", "text", true, false),
            ],
            vec![idx("idx_items_code", &["code"], false)],
            vec![],
        );
        let mut drop_col_diff = diff_schemas(
            EngineKind::Postgres,
            EngineKind::Postgres,
            &[src_no_col],
            &[tgt_with_col_and_idx],
            Some("public"),
            Some("public"),
        );
        let col_idx = drop_col_diff.tables[0]
            .items
            .iter()
            .position(|i| i.kind == SchemaItemKind::Column && i.status == DiffStatus::OnlyTarget)
            .unwrap();
        drop_col_diff.toggle_item(0, col_idx);
        let drop_col_script =
            compile_schema_sync(&drop_col_diff, EngineKind::Postgres, Some("public"));
        assert!(
            !drop_col_script.validation_issues.is_empty(),
            "dropping column with unchecked index must report validation issue"
        );

        // 2. AddIndex checked while its AddColumn is unchecked.
        let src_with_col_and_idx = table(
            Some("public"),
            "items",
            vec![
                col("id", "bigint", false, true),
                col("code", "text", true, false),
            ],
            vec![idx("idx_items_code", &["code"], false)],
            vec![],
        );
        let tgt_no_col = table(
            Some("public"),
            "items",
            vec![col("id", "bigint", false, true)],
            vec![],
            vec![],
        );
        let mut add_idx_diff = diff_schemas(
            EngineKind::Postgres,
            EngineKind::Postgres,
            &[src_with_col_and_idx],
            &[tgt_no_col],
            Some("public"),
            Some("public"),
        );
        let add_col_idx = add_idx_diff.tables[0]
            .items
            .iter()
            .position(|i| i.kind == SchemaItemKind::Column && i.status == DiffStatus::OnlySource)
            .unwrap();
        add_idx_diff.toggle_item(0, add_col_idx);
        let add_idx_script =
            compile_schema_sync(&add_idx_diff, EngineKind::Postgres, Some("public"));
        assert!(
            !add_idx_script.validation_issues.is_empty(),
            "adding index without its AddColumn must report validation issue"
        );

        // 3. Child OnlySource table checked while parent OnlySource table is unchecked.
        let parent = table(
            Some("public"),
            "users",
            vec![col("id", "bigint", false, true)],
            vec![],
            vec![],
        );
        let child = table(
            Some("public"),
            "orders",
            vec![
                col("id", "bigint", false, true),
                col("user_id", "bigint", false, false),
            ],
            vec![],
            vec![fk(Some("fk_orders_user"), &["user_id"], "users", &["id"])],
        );
        let mut missing_parent_diff = diff_schemas(
            EngineKind::Postgres,
            EngineKind::Postgres,
            &[parent, child],
            &[],
            Some("public"),
            Some("public"),
        );
        let users_idx = missing_parent_diff
            .tables
            .iter()
            .position(|t| t.table_name == "users")
            .unwrap();
        missing_parent_diff.toggle_table(users_idx);
        let missing_parent_script =
            compile_schema_sync(&missing_parent_diff, EngineKind::Postgres, Some("public"));
        assert!(
            missing_parent_script
                .validation_issues
                .iter()
                .any(|msg| msg.contains("users")),
            "expected validation issue naming missing parent 'users', got {:?}",
            missing_parent_script.validation_issues
        );

        // 4. DropColumn checked while an existing FK on that column remains unchecked.
        let src_no_fk_col = table(
            Some("public"),
            "orders",
            vec![col("id", "bigint", false, true)],
            vec![],
            vec![],
        );
        let tgt_with_fk_col = table(
            Some("public"),
            "orders",
            vec![
                col("id", "bigint", false, true),
                col("user_id", "bigint", false, false),
            ],
            vec![],
            vec![fk(Some("fk_orders_user"), &["user_id"], "users", &["id"])],
        );
        let mut drop_fk_col_diff = diff_schemas(
            EngineKind::Postgres,
            EngineKind::Postgres,
            &[src_no_fk_col],
            &[tgt_with_fk_col],
            Some("public"),
            Some("public"),
        );
        let fk_col_idx = drop_fk_col_diff.tables[0]
            .items
            .iter()
            .position(|i| i.kind == SchemaItemKind::Column && i.status == DiffStatus::OnlyTarget)
            .unwrap();
        drop_fk_col_diff.toggle_item(0, fk_col_idx);
        let drop_fk_col_script =
            compile_schema_sync(&drop_fk_col_diff, EngineKind::Postgres, Some("public"));
        assert!(
            !drop_fk_col_script.validation_issues.is_empty(),
            "dropping column with unchecked FK must report validation issue"
        );
    }

    #[test]
    fn five_phase_ordering_and_skipped_unsupported_counts() {
        let mut gen_col = col("full_name", "text", true, false);
        gen_col.is_generated = true;
        let gen_table = table(
            Some("public"),
            "gen_tbl",
            vec![col("id", "bigint", false, true), gen_col],
            vec![],
            vec![],
        );
        let new_tbl = table(
            Some("public"),
            "new_tbl",
            vec![col("id", "bigint", false, true)],
            vec![],
            vec![],
        );
        let src_alter = table(
            Some("public"),
            "orders",
            vec![
                col("id", "bigint", false, true),
                col("user_id", "bigint", true, false),
                col("note", "text", true, false),
            ],
            vec![],
            vec![fk(
                Some("fk_orders_new"),
                &["user_id"],
                "new_tbl",
                &["id"],
            )],
        );
        let tgt_alter = table(
            Some("public"),
            "orders",
            vec![
                col("id", "bigint", false, true),
                col("user_id", "bigint", true, false),
            ],
            vec![],
            vec![fk(
                Some("fk_orders_old"),
                &["user_id"],
                "old_tbl",
                &["id"],
            )],
        );
        let old_tbl = table(
            Some("public"),
            "old_tbl",
            vec![col("id", "bigint", false, true)],
            vec![],
            vec![],
        );

        let mut diff = diff_schemas(
            EngineKind::Postgres,
            EngineKind::Postgres,
            &[gen_table, new_tbl, src_alter],
            &[tgt_alter, old_tbl],
            Some("public"),
            Some("public"),
        );
        diff.select_all();

        let script = compile_schema_sync(&diff, EngineKind::Postgres, Some("public"));
        assert!(
            script.validation_issues.is_empty(),
            "unexpected validation issues: {:?}",
            script.validation_issues
        );
        assert_eq!(script.skipped_unsupported, 1);
        assert_eq!(script.destructive_count, 2); // fk_orders_old + old_tbl

        let p1 = script
            .statements
            .iter()
            .position(|s| s.contains(r#"DROP CONSTRAINT "fk_orders_old""#))
            .expect("phase 1 DROP CONSTRAINT missing");
        let p2 = script
            .statements
            .iter()
            .position(|s| s.contains(r#"CREATE TABLE "public"."new_tbl""#))
            .expect("phase 2 CREATE TABLE missing");
        let p3 = script
            .statements
            .iter()
            .position(|s| s.contains(r#"ADD COLUMN "note""#))
            .expect("phase 3 ADD COLUMN missing");
        let p4 = script
            .statements
            .iter()
            .position(|s| s.contains(r#"ADD CONSTRAINT "fk_orders_new""#))
            .expect("phase 4 ADD CONSTRAINT missing");
        let p5 = script
            .statements
            .iter()
            .position(|s| s.contains(r#"DROP TABLE "public"."old_tbl""#))
            .expect("phase 5 DROP TABLE missing");
        assert!(p1 < p2 && p2 < p3 && p3 < p4 && p4 < p5);
    }

    async fn open_sqlite(dir: &Path, filename: &str) -> SqliteDriver {
        let mut cfg = ConnectionConfig::new(filename, EngineKind::Sqlite, EnvTag::Local);
        cfg.file_path = Some(dir.join(filename));
        SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
            .await
            .expect("connect sqlite")
    }

    #[tokio::test]
    async fn sqlite_e2e_apply_schema_sync_makes_target_match_source() {
        let dir = TempDir::new().unwrap();
        let source_drv = open_sqlite(dir.path(), "source.db").await;
        let target_drv = open_sqlite(dir.path(), "target.db").await;

        let source_stmts = vec![
            "CREATE TABLE users (id INTEGER PRIMARY KEY NOT NULL, email TEXT NOT NULL, bio TEXT)"
                .to_string(),
            "CREATE UNIQUE INDEX idx_users_email ON users (email)".to_string(),
            "CREATE TABLE orders (id INTEGER PRIMARY KEY NOT NULL, user_id INTEGER NOT NULL REFERENCES users(id), total NUMERIC NOT NULL, note TEXT DEFAULT 'ok')"
                .to_string(),
            "CREATE INDEX idx_orders_user ON orders (user_id)".to_string(),
            "CREATE TABLE existing (id INTEGER PRIMARY KEY NOT NULL, keep_col TEXT, new_col TEXT DEFAULT 'hi')"
                .to_string(),
            "CREATE INDEX idx_existing_new ON existing (new_col)".to_string(),
        ];
        source_drv
            .execute_script("main", &source_stmts, true, None)
            .await
            .expect("seed source db");

        let target_stmts = vec![
            "CREATE TABLE existing (id INTEGER PRIMARY KEY NOT NULL, keep_col TEXT, old_col TEXT)"
                .to_string(),
            "CREATE INDEX idx_existing_old ON existing (old_col)".to_string(),
            "CREATE TABLE legacy_parent (id INTEGER PRIMARY KEY NOT NULL)".to_string(),
            "CREATE TABLE legacy_child (id INTEGER PRIMARY KEY NOT NULL, parent_id INTEGER REFERENCES legacy_parent(id))"
                .to_string(),
        ];
        target_drv
            .execute_script("main", &target_stmts, true, None)
            .await
            .expect("seed target db");

        let src_schema = source_drv.get_schema("main", None).await.unwrap();
        let tgt_schema = target_drv.get_schema("main", None).await.unwrap();
        let mut diff = diff_schemas(
            EngineKind::Sqlite,
            EngineKind::Sqlite,
            &src_schema.objects,
            &tgt_schema.objects,
            None,
            None,
        );
        diff.select_all();

        let script = compile_schema_sync(&diff, EngineKind::Sqlite, None);
        assert!(
            script.validation_issues.is_empty(),
            "unexpected validation issues: {:?}",
            script.validation_issues
        );
        assert!(script.wrap_tx);
        assert!(!script.is_empty());
        assert_eq!(script.skipped_unsupported, 0);
        assert_eq!(script.destructive_count, 4);

        target_drv
            .execute_write("main", "PRAGMA foreign_keys = ON")
            .await
            .expect("enable foreign_keys pragma");
        target_drv
            .execute_script("main", &script.statements, script.wrap_tx, None)
            .await
            .expect("apply schema sync script to target db");

        let src_after = source_drv.get_schema("main", None).await.unwrap();
        let tgt_after = target_drv.get_schema("main", None).await.unwrap();
        let post_diff = diff_schemas(
            EngineKind::Sqlite,
            EngineKind::Sqlite,
            &src_after.objects,
            &tgt_after.objects,
            None,
            None,
        );

        for t in &post_diff.tables {
            if t.status != DiffStatus::Identical {
                assert!(
                    t.unsupported_reason.is_some()
                        || (!t.items.is_empty()
                            && t.items.iter().all(|i| i.unsupported_reason.is_some())),
                    "unexpected remaining supported diff on table {}: {:?}",
                    t.table_name,
                    t
                );
            }
        }
    }

    #[test]
    fn compile_schema_sync_orders_drops_and_creates_across_tables_views_routines_triggers() {
        use crate::compare::schema_diff::{DdlObjectInput, diff_ddl_objects};

        let mut diff = diff_schemas(
            EngineKind::Postgres,
            EngineKind::Postgres,
            &[table(
                Some("public"),
                "users",
                vec![col("id", "integer", false, true)],
                vec![],
                vec![],
            )],
            &[table(
                Some("public"),
                "legacy",
                vec![col("id", "integer", false, true)],
                vec![],
                vec![],
            )],
            Some("public"),
            Some("public"),
        );
        diff.objects = diff_ddl_objects(
            &[
                DdlObjectInput {
                    kind: DdlObjectKind::View,
                    name: "v_users".into(),
                    schema: Some("public".into()),
                    table: None,
                    ddl: Some("CREATE OR REPLACE VIEW \"public\".\"v_users\" AS SELECT id FROM users".into()),
                },
                DdlObjectInput {
                    kind: DdlObjectKind::Function,
                    name: "fn_new(integer)".into(),
                    schema: Some("public".into()),
                    table: None,
                    ddl: Some("CREATE OR REPLACE FUNCTION \"public\".\"fn_new\"(x integer) RETURNS integer AS $$ SELECT x $$ LANGUAGE sql".into()),
                },
                DdlObjectInput {
                    kind: DdlObjectKind::Trigger,
                    name: "trg_new".into(),
                    schema: Some("public".into()),
                    table: Some("public.users".into()),
                    ddl: Some("CREATE TRIGGER trg_new AFTER INSERT ON \"public\".\"users\" FOR EACH ROW EXECUTE FUNCTION fn_new(1)".into()),
                },
            ],
            &[
                DdlObjectInput {
                    kind: DdlObjectKind::View,
                    name: "v_old".into(),
                    schema: Some("public".into()),
                    table: None,
                    ddl: Some("CREATE VIEW v_old AS SELECT 1".into()),
                },
                DdlObjectInput {
                    kind: DdlObjectKind::Trigger,
                    name: "trg_old".into(),
                    schema: Some("public".into()),
                    table: Some("public.legacy".into()),
                    ddl: Some("CREATE TRIGGER trg_old AFTER INSERT ON legacy FOR EACH ROW EXECUTE FUNCTION fn_old()".into()),
                },
            ],
            EngineKind::Postgres,
            EngineKind::Postgres,
        );
        diff.select_all();

        let script = compile_schema_sync(&diff, EngineKind::Postgres, Some("public"));
        assert!(script.validation_issues.is_empty());
        assert_eq!(script.destructive_count, 3); // legacy table + v_old + trg_old
        let pos = |needle: &str| {
            script
                .statements
                .iter()
                .position(|s| s.contains(needle))
                .unwrap_or_else(|| panic!("missing `{needle}` in {:?}", script.statements))
        };
        let p_drop_trg = pos("DROP TRIGGER IF EXISTS \"trg_old\" ON \"public\".\"legacy\"");
        let p_drop_view = pos("DROP VIEW IF EXISTS \"public\".\"v_old\"");
        let p_create_tbl = pos("CREATE TABLE \"public\".\"users\"");
        let p_drop_tbl = pos("DROP TABLE \"public\".\"legacy\"");
        let p_create_view = pos("CREATE OR REPLACE VIEW \"public\".\"v_users\"");
        let p_create_fn = pos("CREATE OR REPLACE FUNCTION \"public\".\"fn_new\"");
        let p_create_trg = pos("CREATE TRIGGER trg_new");

        assert!(p_drop_trg < p_drop_view);
        assert!(p_drop_view < p_create_tbl);
        assert!(p_drop_tbl < p_create_view);
        assert!(p_create_view < p_create_fn);
        assert!(p_create_fn < p_create_trg);
    }

    #[test]
    fn compile_schema_sync_sqlite_replaces_view_with_drop_then_create() {
        use crate::compare::schema_diff::{DdlObjectInput, diff_ddl_objects};

        let mut diff = diff_schemas(EngineKind::Sqlite, EngineKind::Sqlite, &[], &[], None, None);
        diff.objects = diff_ddl_objects(
            &[DdlObjectInput {
                kind: DdlObjectKind::View,
                name: "v_users".into(),
                schema: None,
                table: None,
                ddl: Some("CREATE VIEW v_users AS SELECT id, name FROM users".into()),
            }],
            &[DdlObjectInput {
                kind: DdlObjectKind::View,
                name: "v_users".into(),
                schema: None,
                table: None,
                ddl: Some("CREATE VIEW v_users AS SELECT id FROM users".into()),
            }],
            EngineKind::Sqlite,
            EngineKind::Sqlite,
        );
        let script = compile_schema_sync(&diff, EngineKind::Sqlite, None);
        assert_eq!(script.statements.len(), 2);
        assert_eq!(script.statements[0], "DROP VIEW IF EXISTS \"v_users\";");
        assert_eq!(
            script.statements[1],
            "CREATE VIEW v_users AS SELECT id, name FROM users;"
        );
    }

    #[test]
    fn compile_schema_sync_skips_hidden_routine_and_counts_destructive_drops() {
        use crate::compare::schema_diff::{DdlObjectInput, diff_ddl_objects};

        let mut diff = diff_schemas(EngineKind::MySql, EngineKind::MySql, &[], &[], None, None);
        diff.objects = diff_ddl_objects(
            &[DdlObjectInput {
                kind: DdlObjectKind::Procedure,
                name: "p_hidden".into(),
                schema: None,
                table: None,
                ddl: None,
            }],
            &[DdlObjectInput {
                kind: DdlObjectKind::Procedure,
                name: "p_old".into(),
                schema: None,
                table: None,
                ddl: Some("CREATE PROCEDURE p_old() SELECT 1".into()),
            }],
            EngineKind::MySql,
            EngineKind::MySql,
        );
        diff.select_all();
        let script = compile_schema_sync(&diff, EngineKind::MySql, None);
        assert_eq!(script.skipped_unsupported, 1);
        assert_eq!(script.destructive_count, 1);
        assert_eq!(script.statements, vec!["DROP PROCEDURE IF EXISTS `p_old`;"]);
    }
}
