//! GUI-free foreign-key navigation: jump/referencing targets, policy-checked filter text,
//! query-result column-origin resolution, and inline/popover peek state.

use crate::trf;
use std::collections::HashMap;

use manta_core::connection::{AccessMode, EngineKind};
use manta_core::driver::{
    ColumnInfo, ForeignKeyInfo, ObjectSchema, QueryResult, ReferencingKey, Value,
};
use manta_drivers::sql_util::quote_ident;

use crate::export::value_text::sql_literal;
use crate::grid::{check_filter, split_object_ref};

/// Where a jump or peek goes.
#[derive(Debug, Clone, PartialEq)]
pub struct FkTarget {
    /// Driver object reference of the target table (`schema.name` on schema-namespaced engines
    /// such as PostgreSQL and SQL Server, bare elsewhere).
    pub object: String,
    /// Bare table name for UI copy.
    pub table: String,
    /// Applied WHERE text, identifiers quoted per engine.
    pub filter: String,
    /// Human-readable predicate (`id = 42` / `a = 1 AND b = 'x'`), identifiers unquoted.
    pub display: String,
}

impl FkTarget {
    pub fn tooltip(&self) -> String {
        trf!("Open {table} where {condition}", table = self.table, condition = self.display)
    }

    pub fn tab_title(&self) -> String {
        format!("{} · {}", self.table, self.display)
    }
}

/// FKs of `schema` that include `column`, in schema order.
pub fn keys_for_column<'a>(schema: &'a ObjectSchema, column: &str) -> Vec<&'a ForeignKeyInfo> {
    schema
        .foreign_keys
        .iter()
        .filter(|fk| fk.columns.iter().any(|c| c == column))
        .collect()
}

fn build_target(
    engine: EngineKind,
    access: AccessMode,
    object: String,
    target_cols: &[String],
    source_cols: &[String],
    columns: &[ColumnInfo],
    row: &[Value],
) -> Option<FkTarget> {
    if target_cols.is_empty() || target_cols.len() != source_cols.len() {
        return None;
    }
    let mut filter_parts = Vec::with_capacity(target_cols.len());
    let mut display_parts = Vec::with_capacity(target_cols.len());
    for (src, dst) in source_cols.iter().zip(target_cols.iter()) {
        let idx = columns.iter().position(|c| {
            if engine
                .spec()
                .sql
                .is_none_or(|s| s.case_insensitive_unquoted_idents)
            {
                c.name.eq_ignore_ascii_case(src)
            } else {
                c.name == *src
            }
        })?;
        let val = row.get(idx)?;
        if matches!(val, Value::Null) {
            return None;
        }
        let lit = sql_literal(engine, val, false);
        filter_parts.push(format!("{} = {lit}", quote_ident(engine, dst)));
        display_parts.push(format!("{dst} = {lit}"));
    }
    let filter_raw = filter_parts.join(" AND ");
    let filter = check_filter(engine, access, &object, &filter_raw).ok()??;
    let (_, table) = split_object_ref(engine, &object);
    let table = table.to_string();
    Some(FkTarget {
        object,
        table,
        filter,
        display: display_parts.join(" AND "),
    })
}

/// Target of `fk` for one row. `columns`/`row` are the shown columns and values (staged
/// values already substituted).
pub fn fk_target(
    engine: EngineKind,
    access: AccessMode,
    database: &str,
    fk: &ForeignKeyInfo,
    columns: &[ColumnInfo],
    row: &[Value],
) -> Option<FkTarget> {
    if fk
        .referenced_database
        .as_deref()
        .is_some_and(|d| d != database)
    {
        return None;
    }
    build_target(
        engine,
        access,
        fk.referenced_table.clone(),
        &fk.referenced_columns,
        &fk.columns,
        columns,
        row,
    )
}

/// Target listing the child rows of `key` that point at `row` of the inspected table.
pub fn referencing_target(
    engine: EngineKind,
    access: AccessMode,
    database: &str,
    key: &ReferencingKey,
    columns: &[ColumnInfo],
    row: &[Value],
) -> Option<FkTarget> {
    if key.database.as_deref().is_some_and(|d| d != database) {
        return None;
    }
    build_target(
        engine,
        access,
        key.table.clone(),
        &key.columns,
        &key.referenced_columns,
        columns,
        row,
    )
}

/// Resolves a Query-tab result column to the FK it belongs to, given loaded schemas of the
/// origin tables keyed by object ref.
pub fn origin_key<'a>(
    columns: &[ColumnInfo],
    col: usize,
    database: &str,
    schemas: &'a HashMap<String, ObjectSchema>,
) -> Option<(&'a ForeignKeyInfo, Vec<usize>)> {
    let origin = columns.get(col)?.origin.as_ref()?;
    if origin.database.as_deref().is_some_and(|d| d != database) {
        return None;
    }
    let schema = schemas.get(&origin.table)?;
    for fk in keys_for_column(schema, &origin.column) {
        let mut indices = Vec::with_capacity(fk.columns.len());
        let mut all_present = true;
        for fk_col in &fk.columns {
            if *fk_col == origin.column {
                indices.push(col);
                continue;
            }
            if let Some(i) = columns
                .iter()
                .enumerate()
                .filter(|(_, c)| {
                    c.origin.as_ref().is_some_and(|o| {
                        o.database.as_deref().is_none_or(|d| d == database)
                            && o.table == origin.table
                            && o.column == *fk_col
                    })
                })
                .map(|(i, _)| i)
                .min_by_key(|&i| i.abs_diff(col))
            {
                indices.push(i);
            } else {
                all_present = false;
                break;
            }
        }
        if all_present {
            return Some((fk, indices));
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq)]
pub enum PeekState {
    Loading,
    Row(Vec<ColumnInfo>, Vec<Value>),
    Missing,
    Failed(String),
}

/// Peek reads keyed by an opaque slot (`usize`): which are open and their latest state.
#[derive(Default)]
pub struct PeekSet {
    generation: u64,
    entries: HashMap<usize, (u64, PeekState)>,
}

impl PeekSet {
    pub fn open(&mut self, slot: usize) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        let id = self.generation;
        self.entries.insert(slot, (id, PeekState::Loading));
        id
    }

    pub fn close(&mut self, slot: usize) {
        self.entries.remove(&slot);
    }

    pub fn is_open(&self, slot: usize) -> bool {
        self.entries.contains_key(&slot)
    }

    pub fn get(&self, slot: usize) -> Option<&PeekState> {
        self.entries.get(&slot).map(|(_, s)| s)
    }

    pub fn finish(&mut self, slot: usize, generation: u64, result: Result<QueryResult, String>) {
        let Some((current, state)) = self.entries.get_mut(&slot) else {
            return;
        };
        if *current != generation {
            return;
        }
        *state = match result {
            Ok(mut qr) => match qr.rows.drain(..).next() {
                Some(row) => PeekState::Row(qr.columns, row),
                None => PeekState::Missing,
            },
            Err(e) => PeekState::Failed(e),
        };
    }

    pub fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::driver::ColumnOrigin;

    fn col(name: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: "text".into(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }
    }

    fn fk(cols: &[&str], ref_table: &str, ref_cols: &[&str]) -> ForeignKeyInfo {
        ForeignKeyInfo {
            name: None,
            columns: cols.iter().map(|s| (*s).into()).collect(),
            referenced_table: ref_table.into(),
            referenced_columns: ref_cols.iter().map(|s| (*s).into()).collect(),
            referenced_database: None,
            on_delete: None,
            on_update: None,
        }
    }

    #[test]
    fn int_key_target() {
        let key = fk(&["customer_id"], "public.customers", &["id"]);
        let cols = [col("id"), col("customer_id")];
        let row = [Value::Int(1), Value::Int(42)];
        let t = fk_target(
            EngineKind::Postgres,
            AccessMode::ReadOnly,
            "shop",
            &key,
            &cols,
            &row,
        )
        .unwrap();
        assert_eq!(t.object, "public.customers");
        assert_eq!(t.table, "customers");
        assert_eq!(t.filter, "\"id\" = 42");
        assert_eq!(t.display, "id = 42");
        assert_eq!(t.tab_title(), "customers · id = 42");
        assert_eq!(t.tooltip(), "Open customers where id = 42");
    }

    #[test]
    fn text_key_is_always_quoted() {
        let key = fk(&["code"], "countries", &["code"]);
        let cols = [col("code")];
        let row = [Value::Text("00123".into())];
        let t = fk_target(
            EngineKind::Postgres,
            AccessMode::ReadOnly,
            "shop",
            &key,
            &cols,
            &row,
        )
        .unwrap();
        assert_eq!(t.filter, "\"code\" = '00123'");
        assert_eq!(t.display, "code = '00123'");
    }

    #[test]
    fn quote_in_text_is_doubled() {
        let key = fk(&["name"], "people", &["name"]);
        let cols = [col("name")];
        let row = [Value::Text("O'Brien".into())];
        let t = fk_target(
            EngineKind::Sqlite,
            AccessMode::ReadOnly,
            "main",
            &key,
            &cols,
            &row,
        )
        .unwrap();
        assert_eq!(t.filter, "\"name\" = 'O''Brien'");
    }

    #[test]
    fn mysql_backslash_is_escaped() {
        let mut key = fk(&["path"], "files", &["path"]);
        key.referenced_database = Some("shop".into());
        let cols = [col("path")];
        let row = [Value::Text(r"a\b".into())];
        let t = fk_target(
            EngineKind::MySql,
            AccessMode::ReadOnly,
            "shop",
            &key,
            &cols,
            &row,
        )
        .unwrap();
        assert_eq!(t.filter, r"`path` = 'a\\b'");
    }

    #[test]
    fn mssql_fk_target_preserves_schema_and_uses_bracket_quotes() {
        let key_dbo = fk(&["user_id"], "dbo.users", &["id"]);
        let key_sales = fk(&["user_id"], "sales.users", &["id"]);
        let cols = [col("ID"), col("User_Id")];
        let row = [Value::Int(1), Value::Int(42)];

        let t_dbo = fk_target(
            EngineKind::MsSql,
            AccessMode::ReadOnly,
            "app_db",
            &key_dbo,
            &cols,
            &row,
        )
        .unwrap();
        assert_eq!(t_dbo.object, "dbo.users");
        assert_eq!(t_dbo.table, "users");
        assert_eq!(t_dbo.filter, "[id] = 42");
        assert_eq!(t_dbo.display, "id = 42");

        let t_sales = fk_target(
            EngineKind::MsSql,
            AccessMode::ReadOnly,
            "app_db",
            &key_sales,
            &cols,
            &row,
        )
        .unwrap();
        assert_eq!(t_sales.object, "sales.users");
        assert_eq!(t_sales.table, "users");
        assert_eq!(t_sales.filter, "[id] = 42");
    }

    #[test]
    fn bytes_key_uses_hex_literal() {
        let key = fk(&["uid"], "public.users", &["uid"]);
        let cols = [col("uid")];
        let row = [Value::Bytes(vec![0x0a, 0x0b])];
        let pg = fk_target(
            EngineKind::Postgres,
            AccessMode::ReadOnly,
            "db",
            &key,
            &cols,
            &row,
        )
        .unwrap();
        assert_eq!(pg.filter, "\"uid\" = '\\x0a0b'::bytea");

        let mut mkey = fk(&["uid"], "users", &["uid"]);
        mkey.referenced_database = Some("db".into());
        let my = fk_target(
            EngineKind::MySql,
            AccessMode::ReadOnly,
            "db",
            &mkey,
            &cols,
            &row,
        )
        .unwrap();
        assert_eq!(my.filter, "`uid` = X'0a0b'");
    }

    #[test]
    fn composite_key_ands_pairs() {
        let key = fk(&["a", "b"], "public.parent", &["pa", "pb"]);
        let cols = [col("a"), col("b")];
        let row = [Value::Int(1), Value::Text("x".into())];
        let t = fk_target(
            EngineKind::Postgres,
            AccessMode::ReadOnly,
            "db",
            &key,
            &cols,
            &row,
        )
        .unwrap();
        assert_eq!(t.filter, "\"pa\" = 1 AND \"pb\" = 'x'");
        assert_eq!(t.display, "pa = 1 AND pb = 'x'");
    }

    #[test]
    fn null_component_gives_no_target() {
        let key = fk(&["a", "b"], "parent", &["pa", "pb"]);
        let cols = [col("a"), col("b")];
        let row = [Value::Int(1), Value::Null];
        assert!(
            fk_target(
                EngineKind::Sqlite,
                AccessMode::ReadOnly,
                "main",
                &key,
                &cols,
                &row
            )
            .is_none()
        );
    }

    #[test]
    fn staged_value_is_used() {
        let key = fk(&["customer_id"], "customers", &["id"]);
        let cols = [col("customer_id")];
        let substituted_row = [Value::Int(99)];
        let t = fk_target(
            EngineKind::Sqlite,
            AccessMode::ReadOnly,
            "main",
            &key,
            &cols,
            &substituted_row,
        )
        .unwrap();
        assert_eq!(t.filter, "\"id\" = 99");
    }

    #[test]
    fn cross_database_key_gives_no_target() {
        let mut key = fk(&["customer_id"], "customers", &["id"]);
        key.referenced_database = Some("other_db".into());
        let cols = [col("customer_id")];
        let row = [Value::Int(42)];
        assert!(
            fk_target(
                EngineKind::MySql,
                AccessMode::ReadOnly,
                "shop",
                &key,
                &cols,
                &row
            )
            .is_none()
        );
    }

    #[test]
    fn empty_referenced_columns_gives_no_target() {
        let key = fk(&["customer_id"], "customers", &[]);
        let cols = [col("customer_id")];
        let row = [Value::Int(42)];
        assert!(
            fk_target(
                EngineKind::Sqlite,
                AccessMode::ReadOnly,
                "main",
                &key,
                &cols,
                &row
            )
            .is_none()
        );
    }

    #[test]
    fn mixed_case_identifiers_are_quoted() {
        let key = fk(&["cid"], "sales.Customers", &["Customer Id"]);
        let cols = [col("cid")];
        let row = [Value::Int(7)];
        let t = fk_target(
            EngineKind::Postgres,
            AccessMode::ReadOnly,
            "db",
            &key,
            &cols,
            &row,
        )
        .unwrap();
        assert_eq!(t.object, "sales.Customers");
        assert_eq!(t.table, "Customers");
        assert_eq!(t.filter, "\"Customer Id\" = 7");
        assert_eq!(t.display, "Customer Id = 7");
    }

    #[test]
    fn column_in_two_keys_lists_both_in_order() {
        let k1 = fk(&["org_id"], "orgs", &["id"]);
        let k2 = fk(&["org_id", "user_id"], "members", &["org_id", "user_id"]);
        let schema = ObjectSchema {
            name: "tasks".into(),
            schema: None,
            kind: "table".into(),
            columns: vec![],
            indexes: vec![],
            foreign_keys: vec![k1.clone(), k2.clone()],
        };
        let found = keys_for_column(&schema, "org_id");
        assert_eq!(found, vec![&k1, &k2]);
    }

    #[test]
    fn referencing_target_filters_child_rows() {
        let key = ReferencingKey {
            name: Some("fk_items".into()),
            table: "public.order_items".into(),
            database: None,
            columns: vec!["order_id".into()],
            referenced_columns: vec!["id".into()],
        };
        let cols = [col("id"), col("total")];
        let row = [Value::Int(10), Value::Int(500)];
        let t = referencing_target(
            EngineKind::Postgres,
            AccessMode::ReadOnly,
            "shop",
            &key,
            &cols,
            &row,
        )
        .unwrap();
        assert_eq!(t.object, "public.order_items");
        assert_eq!(t.table, "order_items");
        assert_eq!(t.filter, "\"order_id\" = 10");
        assert_eq!(t.display, "order_id = 10");
    }

    #[test]
    fn origin_key_needs_every_component() {
        let mut schemas = HashMap::new();
        schemas.insert(
            "orders".into(),
            ObjectSchema {
                name: "orders".into(),
                schema: None,
                kind: "table".into(),
                columns: vec![],
                indexes: vec![],
                foreign_keys: vec![fk(&["a", "b"], "parent", &["pa", "pb"])],
            },
        );
        let mut c0 = col("x");
        c0.origin = Some(ColumnOrigin {
            database: Some("main".into()),
            table: "orders".into(),
            column: "a".into(),
        });
        assert!(origin_key(&[c0.clone()], 0, "main", &schemas).is_none());

        let mut c1 = col("y");
        c1.origin = Some(ColumnOrigin {
            database: Some("main".into()),
            table: "orders".into(),
            column: "b".into(),
        });
        let (found_fk, idxs) = origin_key(&[c0, c1], 0, "main", &schemas).unwrap();
        assert_eq!(found_fk.referenced_table, "parent");
        assert_eq!(idxs, vec![0, 1]);
    }

    #[test]
    fn origin_key_skips_other_database() {
        let mut schemas = HashMap::new();
        schemas.insert(
            "orders".into(),
            ObjectSchema {
                name: "orders".into(),
                schema: None,
                kind: "table".into(),
                columns: vec![],
                indexes: vec![],
                foreign_keys: vec![fk(&["customer_id"], "customers", &["id"])],
            },
        );
        let mut c0 = col("customer_id");
        c0.origin = Some(ColumnOrigin {
            database: Some("other".into()),
            table: "orders".into(),
            column: "customer_id".into(),
        });
        assert!(origin_key(&[c0], 0, "shop", &schemas).is_none());
    }

    #[test]
    fn stale_peek_result_is_dropped() {
        let mut set = PeekSet::default();
        let g1 = set.open(0);
        set.clear();
        let g2 = set.open(0);
        assert_ne!(g1, g2);
        set.finish(0, g1, Ok(QueryResult::default()));
        assert!(matches!(set.get(0), Some(PeekState::Loading)));
    }

    #[test]
    fn peek_finish_maps_states() {
        let mut set = PeekSet::default();
        let g = set.open(0);
        set.finish(0, g, Ok(QueryResult::default()));
        assert_eq!(set.get(0), Some(&PeekState::Missing));

        let g = set.open(1);
        set.finish(
            1,
            g,
            Ok(QueryResult {
                columns: vec![col("id")],
                rows: vec![vec![Value::Int(42)]],
                ..Default::default()
            }),
        );
        assert_eq!(
            set.get(1),
            Some(&PeekState::Row(vec![col("id")], vec![Value::Int(42)]))
        );

        let g = set.open(2);
        set.finish(2, g, Err("boom".into()));
        assert_eq!(set.get(2), Some(&PeekState::Failed("boom".into())));
    }

    #[test]
    fn sqlite_referencing_target_matches_column_case_insensitively() {
        let key = ReferencingKey {
            name: None,
            table: "child".into(),
            database: None,
            columns: vec!["pid".into()],
            referenced_columns: vec!["ID".into()],
        };
        let cols = [col("id")];
        let row = [Value::Int(7)];
        let t = referencing_target(
            EngineKind::Sqlite,
            AccessMode::ReadOnly,
            "main",
            &key,
            &cols,
            &row,
        )
        .unwrap();
        assert_eq!(t.filter, "\"pid\" = 7");
    }

    #[test]
    fn origin_key_uses_clicked_column_on_self_join() {
        let mut schemas = HashMap::new();
        schemas.insert(
            "orders".into(),
            ObjectSchema {
                name: "orders".into(),
                schema: None,
                kind: "table".into(),
                columns: vec![],
                indexes: vec![],
                foreign_keys: vec![fk(&["customer_id"], "customers", &["id"])],
            },
        );
        let mut c0 = col("c1");
        c0.origin = Some(ColumnOrigin {
            database: Some("main".into()),
            table: "orders".into(),
            column: "customer_id".into(),
        });
        let mut c1 = col("c2");
        c1.origin = Some(ColumnOrigin {
            database: Some("main".into()),
            table: "orders".into(),
            column: "customer_id".into(),
        });
        let (_, idxs0) = origin_key(&[c0.clone(), c1.clone()], 0, "main", &schemas).unwrap();
        let (_, idxs1) = origin_key(&[c0, c1], 1, "main", &schemas).unwrap();
        assert_eq!(idxs0, vec![0]);
        assert_eq!(idxs1, vec![1]);
    }
}
