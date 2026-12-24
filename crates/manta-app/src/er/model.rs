//! GPUI-free Entity-Relationship (ER) graph model constructed from introspected database schemas.

use std::collections::{HashMap, HashSet, VecDeque};

use manta_core::connection::EngineKind;
use manta_core::driver::{ForeignKeyInfo, ObjectSchema};

use crate::grid::object_ref;
use crate::ui::tokens::ER_CLUSTER_SWATCHES;

/// Crow's-foot cardinality at one end of an [`ErRelation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cardinality {
    One,
    ZeroOrOne,
    OneOrMany,
    ZeroOrMany,
}

/// Column detail level rendered inside table cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DetailLevel {
    #[default]
    AllColumns,
    KeysOnly,
}

/// One column in an [`ErTable`], annotated with key/constraint roles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErColumn {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub is_pk: bool,
    pub is_fk: bool,
    pub is_fk_target: bool,
    pub is_unique: bool,
}

/// A foreign key referencing a table outside the current diagram scope
/// (another database or an excluded schema).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalFk {
    pub constraint_name: Option<String>,
    pub columns: Vec<String>,
    pub referenced_database: Option<String>,
    pub referenced_table: String,
    pub referenced_columns: Vec<String>,
}

/// A database table node in an [`ErGraph`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErTable {
    pub id: String,
    pub name: String,
    pub schema: Option<String>,
    pub columns: Vec<ErColumn>,
    pub external_fks: Vec<ExternalFk>,
    pub cluster_color_index: Option<usize>,
    pub isolated: bool,
}

impl ErTable {
    /// Returns `(original_column_index, &ErColumn)` pairs visible under `detail`.
    pub fn visible_columns(&self, detail: DetailLevel) -> Vec<(usize, &ErColumn)> {
        self.columns
            .iter()
            .enumerate()
            .filter(|(_, c)| match detail {
                DetailLevel::AllColumns => true,
                DetailLevel::KeysOnly => c.is_pk || c.is_fk || c.is_fk_target,
            })
            .collect()
    }
}

/// A resolved foreign-key edge between two in-scope [`ErTable`]s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErRelation {
    pub id: String,
    pub name: Option<String>,
    pub child_table: String,
    pub child_columns: Vec<String>,
    pub parent_table: String,
    pub parent_columns: Vec<String>,
    pub child_cardinality: Cardinality,
    pub parent_cardinality: Cardinality,
    pub is_self_ref: bool,
    pub on_delete: Option<String>,
    pub on_update: Option<String>,
}

/// Complete Entity-Relationship graph for a database (and optional schema filter).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ErGraph {
    pub tables: Vec<ErTable>,
    pub relations: Vec<ErRelation>,
    table_index: HashMap<String, usize>,
    relation_index: HashMap<String, usize>,
}

impl ErGraph {
    /// Looks up a table by its driver object reference (`id`).
    pub fn table(&self, id: &str) -> Option<&ErTable> {
        self.table_index.get(id).and_then(|&i| self.tables.get(i))
    }

    /// Looks up a relation by its unique `id`.
    pub fn relation(&self, id: &str) -> Option<&ErRelation> {
        self.relation_index
            .get(id)
            .and_then(|&i| self.relations.get(i))
    }

    /// Returns deduplicated, sorted IDs of other tables connected to `table_id`.
    pub fn neighbor_ids(&self, table_id: &str) -> Vec<String> {
        let mut neighbors = Vec::new();
        for rel in &self.relations {
            if rel.child_table == table_id && rel.parent_table != table_id {
                neighbors.push(rel.parent_table.clone());
            } else if rel.parent_table == table_id && rel.child_table != table_id {
                neighbors.push(rel.child_table.clone());
            }
        }
        neighbors.sort();
        neighbors.dedup();
        neighbors
    }
}

/// Collects sorted, deduplicated non-empty schema names across real tables in `objects`.
pub fn collect_available_schemas(objects: &[ObjectSchema]) -> Vec<String> {
    let mut schemas: Vec<String> = objects
        .iter()
        .filter(|o| o.kind == "table")
        .filter_map(|o| o.schema.as_ref().map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
        .collect();
    schemas.sort();
    schemas.dedup();
    schemas
}

/// Resolves the active schema filter for an ER diagram: explicit requests pass through,
/// schema-namespaced engines (PostgreSQL `public`, MSSQL `dbo`, or multi-schema objects)
/// default to the engine's `default_schema` when present else the first schema in
/// `available_schemas`, and single-schema engines resolve to `None`.
pub fn resolve_schema_filter(
    engine: EngineKind,
    schema_filter: Option<String>,
    available_schemas: &[String],
) -> Option<String> {
    if let Some(sf) = schema_filter {
        return Some(sf);
    }
    let spec = engine.spec();
    if available_schemas.len() > 1
        || (spec.uses_schema_namespace && !available_schemas.is_empty())
    {
        if let Some(default) = spec.default_schema
            && let Some(found) = available_schemas
                .iter()
                .find(|s| col_matches(engine, s, default))
        {
            return Some(found.clone());
        }
        return available_schemas.first().cloned();
    }
    None
}

/// Builds an [`ErGraph`] from introspected [`ObjectSchema`]s, including only real tables
/// (`kind == "table"`) and real foreign keys.
pub fn build_er_graph(
    engine: EngineKind,
    active_database: &str,
    objects: &[ObjectSchema],
    schema_filter: Option<&str>,
) -> ErGraph {
    let mut in_scope: Vec<(String, &ObjectSchema)> = objects
        .iter()
        .filter(|obj| obj.kind == "table")
        .filter(|obj| schema_filter.is_none_or(|sf| obj.schema.as_deref() == Some(sf)))
        .map(|obj| (object_ref(engine, obj.schema.as_deref(), &obj.name), obj))
        .collect();
    in_scope.sort_by(|a, b| a.0.cmp(&b.0));

    let mut tables = Vec::with_capacity(in_scope.len());
    let mut table_index = HashMap::with_capacity(in_scope.len());
    let mut ci_table_index = HashMap::with_capacity(in_scope.len());
    let mut scoped_objects = Vec::with_capacity(in_scope.len());

    for (id, obj) in in_scope {
        if table_index.contains_key(&id) {
            continue;
        }
        let idx = tables.len();
        table_index.insert(id.clone(), idx);
        ci_table_index.insert(id.to_ascii_lowercase(), idx);
        tables.push(build_er_table(engine, id, obj));
        scoped_objects.push(obj);
    }

    let mut relations = Vec::new();
    let mut relation_index = HashMap::new();

    for (child_idx, child_obj) in scoped_objects.iter().enumerate() {
        for fk in &child_obj.foreign_keys {
            mark_fk_columns(engine, &mut tables[child_idx], &fk.columns);

            if fk
                .referenced_database
                .as_deref()
                .is_some_and(|d| d != active_database)
            {
                tables[child_idx].external_fks.push(to_external_fk(fk));
                continue;
            }

            let Some(parent_idx) = resolve_target_table(
                engine,
                child_obj.schema.as_deref(),
                &fk.referenced_table,
                &table_index,
                &ci_table_index,
            ) else {
                tables[child_idx].external_fks.push(to_external_fk(fk));
                continue;
            };

            if fk.columns.is_empty() || fk.columns.len() != fk.referenced_columns.len() {
                continue;
            }

            let child_columns = resolve_column_names(engine, &tables[child_idx], &fk.columns);
            let parent_columns =
                resolve_column_names(engine, &tables[parent_idx], &fk.referenced_columns);
            mark_fk_target_columns(engine, &mut tables[parent_idx], &parent_columns);

            let (parent_cardinality, child_cardinality) = infer_cardinality(engine, child_obj, fk);
            let child_id = tables[child_idx].id.clone();
            let parent_id = tables[parent_idx].id.clone();
            let rel_idx = relations.len();
            let rel_id = format!("{child_id}->{parent_id}:{rel_idx}");

            relation_index.insert(rel_id.clone(), rel_idx);
            relations.push(ErRelation {
                id: rel_id,
                name: fk.name.clone(),
                child_table: child_id,
                child_columns,
                parent_table: parent_id,
                parent_columns,
                child_cardinality,
                parent_cardinality,
                is_self_ref: child_idx == parent_idx,
                on_delete: fk.on_delete.clone(),
                on_update: fk.on_update.clone(),
            });
        }
    }

    assign_clusters(&mut tables, &relations, &table_index);

    ErGraph {
        tables,
        relations,
        table_index,
        relation_index,
    }
}

fn build_er_table(engine: EngineKind, id: String, obj: &ObjectSchema) -> ErTable {
    let pk_count = obj.columns.iter().filter(|c| c.is_primary_key).count();
    let columns = obj
        .columns
        .iter()
        .map(|col| {
            let has_single_col_unique_idx = obj.indexes.iter().any(|idx| {
                idx.is_unique
                    && idx.columns.len() == 1
                    && col_matches(engine, &idx.columns[0], &col.name)
            });
            ErColumn {
                name: col.name.clone(),
                data_type: col.data_type.clone(),
                nullable: col.nullable,
                is_pk: col.is_primary_key,
                is_fk: false,
                is_fk_target: false,
                is_unique: (pk_count == 1 && col.is_primary_key) || has_single_col_unique_idx,
            }
        })
        .collect();

    ErTable {
        id,
        name: obj.name.clone(),
        schema: obj.schema.clone(),
        columns,
        external_fks: Vec::new(),
        cluster_color_index: None,
        isolated: true,
    }
}

fn to_external_fk(fk: &ForeignKeyInfo) -> ExternalFk {
    ExternalFk {
        constraint_name: fk.name.clone(),
        columns: fk.columns.clone(),
        referenced_database: fk.referenced_database.clone(),
        referenced_table: fk.referenced_table.clone(),
        referenced_columns: fk.referenced_columns.clone(),
    }
}

fn case_insensitive_idents(engine: EngineKind) -> bool {
    engine
        .spec()
        .sql
        .is_none_or(|s| s.case_insensitive_unquoted_idents)
}

fn col_matches(engine: EngineKind, a: &str, b: &str) -> bool {
    if case_insensitive_idents(engine) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

fn col_key(engine: EngineKind, name: &str) -> String {
    if case_insensitive_idents(engine) {
        name.to_ascii_lowercase()
    } else {
        name.to_string()
    }
}

fn resolve_target_table(
    engine: EngineKind,
    child_schema: Option<&str>,
    referenced_table: &str,
    table_index: &HashMap<String, usize>,
    ci_table_index: &HashMap<String, usize>,
) -> Option<usize> {
    if let Some(&idx) = table_index.get(referenced_table) {
        return Some(idx);
    }
    let ci = case_insensitive_idents(engine);
    if engine.spec().uses_schema_namespace
        && !referenced_table.contains('.')
        && let Some(schema) = child_schema
    {
        let qualified = format!("{schema}.{referenced_table}");
        if let Some(&idx) = table_index.get(&qualified) {
            return Some(idx);
        }
        if ci
            && let Some(&idx) = ci_table_index.get(&qualified.to_ascii_lowercase())
        {
            return Some(idx);
        }
    }
    if ci {
        return ci_table_index
            .get(&referenced_table.to_ascii_lowercase())
            .copied();
    }
    None
}

fn resolve_column_names(engine: EngineKind, table: &ErTable, names: &[String]) -> Vec<String> {
    names
        .iter()
        .map(|name| {
            table
                .columns
                .iter()
                .find(|c| col_matches(engine, &c.name, name))
                .map_or_else(|| name.clone(), |c| c.name.clone())
        })
        .collect()
}

fn mark_fk_columns(engine: EngineKind, table: &mut ErTable, fk_columns: &[String]) {
    for col in &mut table.columns {
        if fk_columns
            .iter()
            .any(|name| col_matches(engine, &col.name, name))
        {
            col.is_fk = true;
        }
    }
}

fn mark_fk_target_columns(engine: EngineKind, table: &mut ErTable, parent_columns: &[String]) {
    for col in &mut table.columns {
        if parent_columns
            .iter()
            .any(|name| col_matches(engine, &col.name, name))
        {
            col.is_fk_target = true;
        }
    }
}

fn infer_cardinality(
    engine: EngineKind,
    child_obj: &ObjectSchema,
    fk: &ForeignKeyInfo,
) -> (Cardinality, Cardinality) {
    let all_not_null = fk.columns.iter().all(|fk_col| {
        child_obj
            .columns
            .iter()
            .find(|c| col_matches(engine, &c.name, fk_col))
            .is_some_and(|c| !c.nullable)
    });
    let parent_cardinality = if all_not_null {
        Cardinality::One
    } else {
        Cardinality::ZeroOrOne
    };

    let fk_set: HashSet<String> = fk.columns.iter().map(|c| col_key(engine, c)).collect();
    let pk_set: HashSet<String> = child_obj
        .columns
        .iter()
        .filter(|c| c.is_primary_key)
        .map(|c| col_key(engine, &c.name))
        .collect();

    let covered_by_pk = !pk_set.is_empty() && pk_set.is_subset(&fk_set);
    let covered_by_unique_idx = child_obj.indexes.iter().any(|idx| {
        idx.is_unique
            && !idx.columns.is_empty()
            && idx
                .columns
                .iter()
                .all(|c| fk_set.contains(&col_key(engine, c)))
    });

    let child_cardinality = if covered_by_pk || covered_by_unique_idx {
        Cardinality::ZeroOrOne
    } else {
        Cardinality::ZeroOrMany
    };

    (parent_cardinality, child_cardinality)
}

fn assign_clusters(
    tables: &mut [ErTable],
    relations: &[ErRelation],
    table_index: &HashMap<String, usize>,
) {
    let n = tables.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut participates = vec![false; n];

    for rel in relations {
        let Some(&u) = table_index.get(&rel.child_table) else {
            continue;
        };
        let Some(&v) = table_index.get(&rel.parent_table) else {
            continue;
        };
        participates[u] = true;
        participates[v] = true;
        if u != v {
            adj[u].push(v);
            adj[v].push(u);
        }
    }

    let mut visited = vec![false; n];
    let mut components: Vec<Vec<usize>> = Vec::new();
    let mut queue = VecDeque::new();

    for start in 0..n {
        if !participates[start] || visited[start] {
            continue;
        }
        visited[start] = true;
        queue.push_back(start);
        let mut comp = Vec::new();
        while let Some(u) = queue.pop_front() {
            comp.push(u);
            for &v in &adj[u] {
                if !visited[v] {
                    visited[v] = true;
                    queue.push_back(v);
                }
            }
        }
        components.push(comp);
    }

    components.sort_by(|a, b| {
        let min_a = a
            .iter()
            .map(|&idx| tables[idx].id.as_str())
            .min()
            .unwrap_or("");
        let min_b = b
            .iter()
            .map(|&idx| tables[idx].id.as_str())
            .min()
            .unwrap_or("");
        b.len().cmp(&a.len()).then_with(|| min_a.cmp(min_b))
    });

    for (rank, comp) in components.into_iter().enumerate() {
        let color_idx = rank % ER_CLUSTER_SWATCHES.len();
        for idx in comp {
            tables[idx].isolated = false;
            tables[idx].cluster_color_index = Some(color_idx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::driver::{ColumnInfo, ForeignKeyInfo, IndexInfo};

    fn col(name: &str, data_type: &str, nullable: bool, is_primary_key: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: data_type.into(),
            nullable,
            is_primary_key,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }
    }

    fn unique_idx(name: &str, columns: &[&str]) -> IndexInfo {
        IndexInfo {
            name: name.into(),
            columns: columns.iter().map(|s| (*s).into()).collect(),
            is_unique: true,
            is_primary: false,
            constraint_name: None,
            is_immutable: false,
            ..Default::default()
        }
    }

    fn fk(
        name: Option<&str>,
        columns: &[&str],
        referenced_table: &str,
        referenced_columns: &[&str],
        referenced_database: Option<&str>,
    ) -> ForeignKeyInfo {
        ForeignKeyInfo {
            name: name.map(str::to_string),
            columns: columns.iter().map(|s| (*s).into()).collect(),
            referenced_table: referenced_table.into(),
            referenced_columns: referenced_columns.iter().map(|s| (*s).into()).collect(),
            referenced_database: referenced_database.map(str::to_string),
            on_delete: None,
            on_update: None,
        }
    }

    fn table(
        name: &str,
        schema: Option<&str>,
        columns: Vec<ColumnInfo>,
        indexes: Vec<IndexInfo>,
        foreign_keys: Vec<ForeignKeyInfo>,
    ) -> ObjectSchema {
        ObjectSchema {
            name: name.into(),
            schema: schema.map(str::to_string),
            kind: "table".into(),
            columns,
            indexes,
            foreign_keys,
        }
    }

    #[test]
    fn excludes_views_and_scopes_pg_schema() {
        let users = table(
            "users",
            Some("public"),
            vec![col("id", "int4", false, true)],
            vec![],
            vec![],
        );
        let orders = table(
            "orders",
            Some("public"),
            vec![
                col("id", "int4", false, true),
                col("user_id", "int4", false, false),
                col("event_id", "int4", true, false),
            ],
            vec![],
            vec![
                fk(
                    Some("fk_orders_user"),
                    &["user_id"],
                    "public.users",
                    &["id"],
                    None,
                ),
                fk(
                    Some("fk_orders_audit"),
                    &["event_id"],
                    "audit.events",
                    &["id"],
                    None,
                ),
            ],
        );
        let audit_events = table(
            "events",
            Some("audit"),
            vec![col("id", "int4", false, true)],
            vec![],
            vec![],
        );
        let orders_view = ObjectSchema {
            name: "order_summary".into(),
            schema: Some("public".into()),
            kind: "view".into(),
            columns: vec![col("id", "int4", false, false)],
            indexes: vec![],
            foreign_keys: vec![],
        };

        let graph = build_er_graph(
            EngineKind::Postgres,
            "app",
            &[users, orders, audit_events, orders_view],
            Some("public"),
        );

        assert_eq!(graph.tables.len(), 2);
        assert!(graph.table("public.users").is_some());
        assert!(graph.table("public.orders").is_some());
        assert!(graph.table("audit.events").is_none());
        assert!(graph.table("public.order_summary").is_none());

        assert_eq!(graph.relations.len(), 1);
        assert_eq!(graph.relations[0].child_table, "public.orders");
        assert_eq!(graph.relations[0].parent_table, "public.users");

        let orders_tbl = graph.table("public.orders").unwrap();
        assert_eq!(orders_tbl.external_fks.len(), 1);
        assert_eq!(orders_tbl.external_fks[0].referenced_table, "audit.events");
    }

    #[test]
    fn mysql_same_database_fk_is_in_scope_and_cross_db_is_external() {
        let users = table(
            "users",
            None,
            vec![col("id", "bigint", false, true)],
            vec![],
            vec![],
        );
        let orders = table(
            "orders",
            None,
            vec![
                col("id", "bigint", false, true),
                col("user_id", "bigint", false, false),
                col("campaign_id", "bigint", true, false),
            ],
            vec![],
            vec![
                fk(
                    Some("fk_orders_user"),
                    &["user_id"],
                    "users",
                    &["id"],
                    Some("shop"),
                ),
                fk(
                    Some("fk_orders_campaign"),
                    &["campaign_id"],
                    "campaigns",
                    &["id"],
                    Some("analytics"),
                ),
            ],
        );

        let graph = build_er_graph(EngineKind::MySql, "shop", &[users, orders], None);

        assert_eq!(graph.relations.len(), 1);
        let rel = &graph.relations[0];
        assert_eq!(rel.child_table, "orders");
        assert_eq!(rel.parent_table, "users");

        let orders_tbl = graph.table("orders").unwrap();
        assert_eq!(orders_tbl.external_fks.len(), 1);
        assert_eq!(
            orders_tbl.external_fks[0].referenced_database.as_deref(),
            Some("analytics")
        );
        assert_eq!(orders_tbl.external_fks[0].referenced_table, "campaigns");
    }

    #[test]
    fn infers_all_cardinality_combinations() {
        let parent = table(
            "parent",
            None,
            vec![col("id", "integer", false, true)],
            vec![],
            vec![],
        );
        let child_nn_non_unique = table(
            "c_nn_many",
            None,
            vec![
                col("id", "integer", false, true),
                col("p_id", "integer", false, false),
            ],
            vec![],
            vec![fk(None, &["p_id"], "parent", &["id"], None)],
        );
        let child_null_non_unique = table(
            "c_null_many",
            None,
            vec![
                col("id", "integer", false, true),
                col("p_id", "integer", true, false),
            ],
            vec![],
            vec![fk(None, &["p_id"], "parent", &["id"], None)],
        );
        let child_nn_unique_idx = table(
            "c_nn_one_idx",
            None,
            vec![
                col("id", "integer", false, true),
                col("p_id", "integer", false, false),
            ],
            vec![unique_idx("ux_p_id", &["p_id"])],
            vec![fk(None, &["p_id"], "parent", &["id"], None)],
        );
        let child_nn_pk = table(
            "c_nn_one_pk",
            None,
            vec![col("p_id", "integer", false, true)],
            vec![],
            vec![fk(None, &["p_id"], "parent", &["id"], None)],
        );
        let child_null_unique = table(
            "c_null_one",
            None,
            vec![
                col("id", "integer", false, true),
                col("p_id", "integer", true, false),
            ],
            vec![unique_idx("ux_p_id", &["p_id"])],
            vec![fk(None, &["p_id"], "parent", &["id"], None)],
        );

        let graph = build_er_graph(
            EngineKind::Sqlite,
            "main",
            &[
                parent,
                child_nn_non_unique,
                child_null_non_unique,
                child_nn_unique_idx,
                child_nn_pk,
                child_null_unique,
            ],
            None,
        );

        let rel_for = |child: &str| {
            graph
                .relations
                .iter()
                .find(|r| r.child_table == child)
                .unwrap()
        };

        let r1 = rel_for("c_nn_many");
        assert_eq!(r1.parent_cardinality, Cardinality::One);
        assert_eq!(r1.child_cardinality, Cardinality::ZeroOrMany);

        let r2 = rel_for("c_null_many");
        assert_eq!(r2.parent_cardinality, Cardinality::ZeroOrOne);
        assert_eq!(r2.child_cardinality, Cardinality::ZeroOrMany);

        let r3 = rel_for("c_nn_one_idx");
        assert_eq!(r3.parent_cardinality, Cardinality::One);
        assert_eq!(r3.child_cardinality, Cardinality::ZeroOrOne);

        let r4 = rel_for("c_nn_one_pk");
        assert_eq!(r4.parent_cardinality, Cardinality::One);
        assert_eq!(r4.child_cardinality, Cardinality::ZeroOrOne);

        let r5 = rel_for("c_null_one");
        assert_eq!(r5.parent_cardinality, Cardinality::ZeroOrOne);
        assert_eq!(r5.child_cardinality, Cardinality::ZeroOrOne);
    }

    #[test]
    fn unique_non_pk_target_marked_as_fk_target_and_kept_in_keys_only() {
        let users = table(
            "users",
            None,
            vec![
                col("id", "integer", false, true),
                col("email", "text", false, false),
                col("bio", "text", true, false),
            ],
            vec![unique_idx("ux_users_email", &["email"])],
            vec![],
        );
        let invites = table(
            "invites",
            None,
            vec![
                col("id", "integer", false, true),
                col("target_email", "text", false, false),
            ],
            vec![],
            vec![fk(None, &["target_email"], "users", &["email"], None)],
        );

        let graph = build_er_graph(EngineKind::Sqlite, "main", &[users, invites], None);

        let users_tbl = graph.table("users").unwrap();
        let email_col = users_tbl
            .columns
            .iter()
            .find(|c| c.name == "email")
            .unwrap();
        assert!(!email_col.is_pk);
        assert!(email_col.is_unique);
        assert!(email_col.is_fk_target);

        let keys_only: Vec<&str> = users_tbl
            .visible_columns(DetailLevel::KeysOnly)
            .into_iter()
            .map(|(_, c)| c.name.as_str())
            .collect();
        assert_eq!(keys_only, vec!["id", "email"]);

        let all_cols: Vec<&str> = users_tbl
            .visible_columns(DetailLevel::AllColumns)
            .into_iter()
            .map(|(_, c)| c.name.as_str())
            .collect();
        assert_eq!(all_cols, vec!["id", "email", "bio"]);
    }

    #[test]
    fn connected_components_deterministic_and_isolated_tables_flagged() {
        // Cluster 1 (size 3): a1 <- a2 <- a3
        let a1 = table(
            "a1",
            None,
            vec![col("id", "int", false, true)],
            vec![],
            vec![],
        );
        let a2 = table(
            "a2",
            None,
            vec![
                col("id", "int", false, true),
                col("a1_id", "int", false, false),
            ],
            vec![],
            vec![fk(None, &["a1_id"], "a1", &["id"], None)],
        );
        let a3 = table(
            "a3",
            None,
            vec![
                col("id", "int", false, true),
                col("a2_id", "int", false, false),
            ],
            vec![],
            vec![fk(None, &["a2_id"], "a2", &["id"], None)],
        );

        // Cluster 2 (size 2): b1 <- b2
        let b1 = table(
            "b1",
            None,
            vec![col("id", "int", false, true)],
            vec![],
            vec![],
        );
        let b2 = table(
            "b2",
            None,
            vec![
                col("id", "int", false, true),
                col("b1_id", "int", false, false),
            ],
            vec![],
            vec![fk(None, &["b1_id"], "b1", &["id"], None)],
        );

        // Self-referencing table (counts as connected, size 1)
        let categories = table(
            "categories",
            None,
            vec![
                col("id", "int", false, true),
                col("parent_id", "int", true, false),
            ],
            vec![],
            vec![fk(None, &["parent_id"], "categories", &["id"], None)],
        );

        // Two zero-FK isolated tables
        let iso1 = table(
            "iso1",
            None,
            vec![col("id", "int", false, true)],
            vec![],
            vec![],
        );
        let iso2 = table(
            "iso2",
            None,
            vec![col("id", "int", false, true)],
            vec![],
            vec![],
        );

        let graph = build_er_graph(
            EngineKind::Sqlite,
            "main",
            &[b2, iso1, a3, categories, a1, iso2, b1, a2],
            None,
        );

        for id in ["a1", "a2", "a3"] {
            let t = graph.table(id).unwrap();
            assert!(!t.isolated);
            assert_eq!(t.cluster_color_index, Some(0));
        }
        for id in ["b1", "b2"] {
            let t = graph.table(id).unwrap();
            assert!(!t.isolated);
            assert_eq!(t.cluster_color_index, Some(1));
        }

        let cat = graph.table("categories").unwrap();
        assert!(!cat.isolated);
        assert_eq!(cat.cluster_color_index, Some(2));
        let self_rel = graph
            .relations
            .iter()
            .find(|r| r.child_table == "categories")
            .unwrap();
        assert!(self_rel.is_self_ref);

        for id in ["iso1", "iso2"] {
            let t = graph.table(id).unwrap();
            assert!(t.isolated);
            assert_eq!(t.cluster_color_index, None);
        }

        assert_eq!(graph.neighbor_ids("a2"), vec!["a1", "a3"]);
        assert!(graph.neighbor_ids("categories").is_empty());
        assert!(graph.relation(&self_rel.id).is_some());
    }

    #[test]
    fn composite_fk_produces_single_relation_with_paired_columns() {
        let parent = table(
            "tenants_users",
            None,
            vec![
                col("tenant_id", "int", false, true),
                col("user_id", "int", false, true),
            ],
            vec![],
            vec![],
        );
        let child = table(
            "memberships",
            None,
            vec![
                col("id", "int", false, true),
                col("tenant_id", "int", false, false),
                col("user_id", "int", false, false),
            ],
            vec![],
            vec![fk(
                Some("fk_memberships_tu"),
                &["tenant_id", "user_id"],
                "tenants_users",
                &["tenant_id", "user_id"],
                None,
            )],
        );

        let graph = build_er_graph(EngineKind::Sqlite, "main", &[parent, child], None);

        assert_eq!(graph.relations.len(), 1);
        let rel = &graph.relations[0];
        assert_eq!(rel.child_columns.len(), 2);
        assert_eq!(rel.parent_columns.len(), 2);
        assert_eq!(rel.child_columns, vec!["tenant_id", "user_id"]);
        assert_eq!(rel.parent_columns, vec!["tenant_id", "user_id"]);

        let child_tbl = graph.table("memberships").unwrap();
        assert!(
            child_tbl
                .columns
                .iter()
                .find(|c| c.name == "tenant_id")
                .unwrap()
                .is_fk
        );
        assert!(
            child_tbl
                .columns
                .iter()
                .find(|c| c.name == "user_id")
                .unwrap()
                .is_fk
        );

        let parent_tbl = graph.table("tenants_users").unwrap();
        assert!(
            parent_tbl
                .columns
                .iter()
                .find(|c| c.name == "tenant_id")
                .unwrap()
                .is_fk_target
        );
        assert!(
            parent_tbl
                .columns
                .iter()
                .find(|c| c.name == "user_id")
                .unwrap()
                .is_fk_target
        );
    }

    #[test]
    fn collect_and_resolve_schema_filter_defaults_across_engines() {
        let pg_objs = vec![
            table("events", Some("audit"), vec![], vec![], vec![]),
            table("users", Some("public"), vec![], vec![], vec![]),
            ObjectSchema {
                name: "v_summary".into(),
                schema: Some("reporting".into()),
                kind: "view".into(),
                columns: vec![],
                indexes: vec![],
                foreign_keys: vec![],
            },
        ];
        let pg_schemas = collect_available_schemas(&pg_objs);
        assert_eq!(pg_schemas, vec!["audit".to_string(), "public".to_string()]);
        assert_eq!(
            resolve_schema_filter(EngineKind::Postgres, None, &pg_schemas),
            Some("public".to_string())
        );
        assert_eq!(
            resolve_schema_filter(EngineKind::Postgres, None, &["analytics".to_string()]),
            Some("analytics".to_string())
        );
        assert_eq!(
            resolve_schema_filter(EngineKind::Postgres, Some("audit".into()), &pg_schemas),
            Some("audit".to_string())
        );
        assert_eq!(resolve_schema_filter(EngineKind::Postgres, None, &[]), None);

        let sqlite_objs = vec![table("users", Some("main"), vec![], vec![], vec![])];
        let sqlite_schemas = collect_available_schemas(&sqlite_objs);
        assert_eq!(sqlite_schemas, vec!["main".to_string()]);
        assert_eq!(
            resolve_schema_filter(EngineKind::Sqlite, None, &sqlite_schemas),
            None
        );
        assert_eq!(
            resolve_schema_filter(EngineKind::MySql, None, &["shop".to_string()]),
            None
        );
        assert_eq!(
            resolve_schema_filter(EngineKind::MariaDb, None, &["shop".to_string()]),
            None
        );

        let mssql_schemas = vec!["audit".to_string(), "dbo".to_string()];
        assert_eq!(
            resolve_schema_filter(EngineKind::MsSql, None, &mssql_schemas),
            Some("dbo".to_string())
        );
        assert_eq!(
            resolve_schema_filter(EngineKind::MsSql, None, &["sales".to_string()]),
            Some("sales".to_string())
        );
        assert_eq!(resolve_schema_filter(EngineKind::MsSql, None, &[]), None);
    }

    #[test]
    fn mssql_graph_uses_dbo_schema_and_resolves_qualified_and_unqualified_fks() {
        let users = table(
            "users",
            Some("dbo"),
            vec![col("id", "int", false, true)],
            vec![],
            vec![],
        );
        let orders = table(
            "orders",
            Some("dbo"),
            vec![
                col("id", "int", false, true),
                col("user_id", "int", false, false),
            ],
            vec![],
            vec![fk(Some("FK_orders_users"), &["user_id"], "users", &["id"], None)],
        );
        let sales_orders = table(
            "invoices",
            Some("sales"),
            vec![
                col("id", "int", false, true),
                col("user_id", "int", false, false),
            ],
            vec![],
            vec![fk(
                Some("FK_inv_users"),
                &["user_id"],
                "dbo.users",
                &["id"],
                None,
            )],
        );

        let dbo_graph = build_er_graph(
            EngineKind::MsSql,
            "app_db",
            &[users.clone(), orders, sales_orders.clone()],
            Some("dbo"),
        );
        assert_eq!(dbo_graph.tables.len(), 2);
        assert!(dbo_graph.table("dbo.users").is_some());
        assert!(dbo_graph.table("dbo.orders").is_some());
        assert_eq!(dbo_graph.relations.len(), 1);
        assert_eq!(dbo_graph.relations[0].child_table, "dbo.orders");
        assert_eq!(dbo_graph.relations[0].parent_table, "dbo.users");

        let sales_graph = build_er_graph(
            EngineKind::MsSql,
            "app_db",
            &[users, sales_orders],
            Some("sales"),
        );
        let inv = sales_graph.table("sales.invoices").unwrap();
        assert_eq!(inv.external_fks.len(), 1);
        assert_eq!(inv.external_fks[0].referenced_table, "dbo.users");
    }
}
