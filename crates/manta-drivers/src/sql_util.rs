//! Engine-aware SQL identifier quoting and statement builders.

use std::fmt::Write;

use manta_core::connection::EngineKind;
use manta_core::driver::{
    CellEdit, PG_CTID_COL, PageRequest, QueryResult, RowDelete, RowInsert, SQLITE_ROWID_COL,
    SortDirection, SortSpec, Value,
};
use manta_core::engine_spec::{
    BindParamStyle, EmptyInsertSyntax, HiddenRowId, IdentQuoteStyle, PaginationStyle,
};
use manta_core::{MantaError, Result};

fn param_style(engine: EngineKind) -> BindParamStyle {
    engine
        .spec()
        .sql
        .map_or(BindParamStyle::QuestionMark, |s| s.param_style)
}

fn push_bind_placeholder(out: &mut String, style: BindParamStyle, index: usize) {
    match style {
        BindParamStyle::DollarNumbered => {
            let _ = write!(out, "${index}");
        }
        BindParamStyle::AtPNumbered => {
            let _ = write!(out, "@P{index}");
        }
        BindParamStyle::QuestionMark => out.push('?'),
    }
}

fn bind_placeholder(style: BindParamStyle, index: usize) -> String {
    let mut out = String::new();
    push_bind_placeholder(&mut out, style, index);
    out
}

/// Quotes an identifier for `engine`, doubling embedded quote characters.
pub fn quote_ident(engine: EngineKind, ident: &str) -> String {
    match engine
        .spec()
        .sql
        .map_or(IdentQuoteStyle::DoubleQuote, |s| s.quote_style)
    {
        IdentQuoteStyle::Backtick => format!("`{}`", ident.replace('`', "``")),
        IdentQuoteStyle::Bracket => format!("[{}]", ident.replace(']', "]]")),
        IdentQuoteStyle::DoubleQuote => format!("\"{}\"", ident.replace('"', "\"\"")),
    }
}

/// Quotes `name`, prefixed by `schema` when given.
pub fn quote_qualified(engine: EngineKind, schema: Option<&str>, name: &str) -> String {
    match schema {
        Some(s) => format!("{}.{}", quote_ident(engine, s), quote_ident(engine, name)),
        None => quote_ident(engine, name),
    }
}

/// Builds the page query and its matching count query.
///
/// `req.filter` is a raw boolean SQL expression supplied by the caller (it cannot be
/// bound); run these queries on a read-only connection.
pub fn build_page_sql(engine: EngineKind, req: &PageRequest) -> (String, String) {
    build_page_sql_in(engine, None, req)
}

/// Like [`build_page_sql`] with the object qualified by `schema`.
pub fn build_page_sql_in(
    engine: EngineKind,
    schema: Option<&str>,
    req: &PageRequest,
) -> (String, String) {
    let sql = build_select_sql_with_projection(
        engine,
        schema,
        &req.object,
        req.filter.as_deref(),
        &req.sort,
        req.include_row_id,
    );
    let count = format!(
        "SELECT COUNT(*) {}",
        from_clause(engine, schema, &req.object, req.filter.as_deref())
    );
    let pagination = engine
        .spec()
        .sql
        .map_or(PaginationStyle::LimitOffset, |s| s.pagination);
    let page = match pagination {
        PaginationStyle::OffsetFetch => {
            if req.sort.is_empty() {
                format!(
                    "{sql} ORDER BY (SELECT NULL) OFFSET {} ROWS FETCH NEXT {} ROWS ONLY",
                    req.offset, req.limit
                )
            } else {
                format!(
                    "{sql} OFFSET {} ROWS FETCH NEXT {} ROWS ONLY",
                    req.offset, req.limit
                )
            }
        }
        PaginationStyle::LimitOffset => {
            format!("{sql} LIMIT {} OFFSET {}", req.limit, req.offset)
        }
    };
    (page, count)
}

/// Builds `SELECT *` over the object with an optional filter and sort, without a limit.
///
/// `filter` is a raw boolean SQL expression supplied by the caller (it cannot be bound).
pub fn build_select_sql_in(
    engine: EngineKind,
    schema: Option<&str>,
    object: &str,
    filter: Option<&str>,
    sort: &[SortSpec],
) -> String {
    build_select_sql_with_projection(engine, schema, object, filter, sort, false)
}

fn build_select_sql_with_projection(
    engine: EngineKind,
    schema: Option<&str>,
    object: &str,
    filter: Option<&str>,
    sort: &[SortSpec],
    include_row_id: bool,
) -> String {
    let projection = if include_row_id {
        match engine
            .spec()
            .sql
            .map_or(HiddenRowId::None, |s| s.hidden_row_id)
        {
            HiddenRowId::SqliteRowId => format!(r#"_rowid_ AS "{SQLITE_ROWID_COL}", *"#),
            HiddenRowId::PostgresCtid => format!(r#"ctid::text AS "{PG_CTID_COL}", *"#),
            HiddenRowId::None => "*".to_string(),
        }
    } else {
        "*".to_string()
    };
    let mut sql = format!(
        "SELECT {projection} {}",
        from_clause(engine, schema, object, filter)
    );
    if !sort.is_empty() {
        let keys: Vec<String> = sort
            .iter()
            .map(|s| {
                let dir = match s.direction {
                    SortDirection::Asc => "ASC",
                    SortDirection::Desc => "DESC",
                };
                format!("{} {dir}", quote_ident(engine, &s.column))
            })
            .collect();
        sql.push_str(&format!(" ORDER BY {}", keys.join(", ")));
    }
    sql
}

fn from_clause(
    engine: EngineKind,
    schema: Option<&str>,
    object: &str,
    filter: Option<&str>,
) -> String {
    let mut from = format!("FROM {}", quote_qualified(engine, schema, object));
    if let Some(filter) = filter.filter(|f| !f.trim().is_empty()) {
        from.push_str(&format!(" WHERE ({filter})"));
    }
    from
}

/// Returns the values to bind, in exact placeholder order, for [`build_edit_sql_in`].
///
/// `SET` values are always bound (even when `Value::Null`); `WHERE` predicates with
/// `Value::Null` emit `IS NULL` and are omitted from the bind list.
pub fn edit_bind_values(edit: &CellEdit) -> Vec<&Value> {
    std::iter::once(&edit.new_value)
        .chain(edit.extra_sets.iter().map(|(_, v)| v))
        .chain(
            edit.primary_key
                .iter()
                .filter_map(|(_, v)| (!matches!(v, Value::Null)).then_some(v)),
        )
        .collect()
}

/// Returns the values to bind, in exact placeholder order, for [`build_delete_sql_in`].
///
/// `WHERE` predicates with `Value::Null` emit `IS NULL` and are omitted from the bind list.
pub fn delete_bind_values(delete: &RowDelete) -> Vec<&Value> {
    delete
        .primary_key
        .iter()
        .filter_map(|(_, v)| (!matches!(v, Value::Null)).then_some(v))
        .collect()
}

fn build_where_clauses(
    engine: EngineKind,
    predicate: &[(String, Value)],
    start_param: usize,
) -> Vec<String> {
    let hidden_row_id = engine
        .spec()
        .sql
        .map_or(HiddenRowId::None, |s| s.hidden_row_id);
    let style = param_style(engine);
    let mut param = start_param;
    let mut out = Vec::with_capacity(predicate.len());
    for (col, val) in predicate {
        if hidden_row_id == HiddenRowId::SqliteRowId && col == SQLITE_ROWID_COL {
            if matches!(val, Value::Null) {
                out.push("_rowid_ IS NULL".to_string());
            } else {
                let p = param;
                param += 1;
                out.push(format!("_rowid_ = {}", bind_placeholder(style, p)));
            }
            continue;
        }
        if hidden_row_id == HiddenRowId::PostgresCtid && col == PG_CTID_COL {
            if matches!(val, Value::Null) {
                out.push("ctid IS NULL".to_string());
            } else {
                let p = param;
                param += 1;
                out.push(format!("ctid = {}::tid", bind_placeholder(style, p)));
            }
            continue;
        }
        if matches!(val, Value::Null) {
            out.push(format!("{} IS NULL", quote_ident(engine, col)));
        } else {
            let p = param;
            param += 1;
            let ph = bind_placeholder(style, p);
            out.push(format!("{} = {ph}", quote_ident(engine, col)));
        }
    }
    out
}

/// Builds a parameterised `UPDATE` for one cell edit (plus any coalesced `extra_sets`).
///
/// Parameters, in order: [`edit_bind_values`].
///
/// Fails with `QueryRejected` when the edit has no row-identity predicate: the statement
/// would otherwise have no `WHERE` clause and update every row.
pub fn build_edit_sql(engine: EngineKind, table: &str, edit: &CellEdit) -> Result<String> {
    build_edit_sql_in(engine, None, table, edit)
}

/// Like [`build_edit_sql`] with the table qualified by `schema`.
pub fn build_edit_sql_in(
    engine: EngineKind,
    schema: Option<&str>,
    table: &str,
    edit: &CellEdit,
) -> Result<String> {
    if edit.primary_key.is_empty() {
        return Err(MantaError::QueryRejected(
            "cell edit without a primary key would update every row".into(),
        ));
    }
    let style = param_style(engine);
    let mut sets = Vec::with_capacity(1 + edit.extra_sets.len());
    sets.push(format!(
        "{} = {}",
        quote_ident(engine, &edit.column),
        bind_placeholder(style, 1)
    ));
    for (idx, (col, _)) in edit.extra_sets.iter().enumerate() {
        sets.push(format!(
            "{} = {}",
            quote_ident(engine, col),
            bind_placeholder(style, idx + 2)
        ));
    }
    let next_param = 2 + edit.extra_sets.len();
    let wheres = build_where_clauses(engine, &edit.primary_key, next_param);
    let supports_limit_one = engine.spec().sql.is_some_and(|s| s.supports_dml_limit_one);
    let limit = if edit.limit_one && supports_limit_one {
        " LIMIT 1"
    } else {
        ""
    };
    Ok(format!(
        "UPDATE {} SET {} WHERE {}{limit}",
        quote_qualified(engine, schema, table),
        sets.join(", "),
        wheres.join(" AND ")
    ))
}

/// Builds a parameterised `INSERT` for one row, qualified by `schema` when given.
///
/// Parameters, in order: each value in `insert.values`. When `insert.values` is empty,
/// emits `DEFAULT VALUES` (PostgreSQL/SQLite) or `() VALUES ()` (MySQL/MariaDB).
pub fn build_insert_sql_in(
    engine: EngineKind,
    schema: Option<&str>,
    table: &str,
    insert: &RowInsert,
) -> String {
    let target = quote_qualified(engine, schema, table);
    if insert.values.is_empty() {
        let empty_syntax = engine
            .spec()
            .sql
            .map_or(EmptyInsertSyntax::DefaultValues, |s| s.empty_insert_syntax);
        return match empty_syntax {
            EmptyInsertSyntax::EmptyParensValues => format!("INSERT INTO {target} () VALUES ()"),
            EmptyInsertSyntax::DefaultValues => format!("INSERT INTO {target} DEFAULT VALUES"),
        };
    }
    let style = param_style(engine);
    let cols: Vec<String> = insert
        .values
        .iter()
        .map(|(c, _)| quote_ident(engine, c))
        .collect();
    let placeholders: Vec<String> = (1..=insert.values.len())
        .map(|n| bind_placeholder(style, n))
        .collect();
    format!(
        "INSERT INTO {target} ({}) VALUES ({})",
        cols.join(", "),
        placeholders.join(", ")
    )
}

/// Builds a parameterised `DELETE` for one row, qualified by `schema` when given.
///
/// Parameters, in order: [`delete_bind_values`]. Fails with `QueryRejected` when
/// `delete.primary_key` is empty.
pub fn build_delete_sql_in(
    engine: EngineKind,
    schema: Option<&str>,
    table: &str,
    delete: &RowDelete,
) -> Result<String> {
    if delete.primary_key.is_empty() {
        return Err(MantaError::QueryRejected(
            "row delete without a primary key would delete every row".into(),
        ));
    }
    let wheres = build_where_clauses(engine, &delete.primary_key, 1);
    let supports_limit_one = engine.spec().sql.is_some_and(|s| s.supports_dml_limit_one);
    let limit = if delete.limit_one && supports_limit_one {
        " LIMIT 1"
    } else {
        ""
    };
    Ok(format!(
        "DELETE FROM {} WHERE {}{limit}",
        quote_qualified(engine, schema, table),
        wheres.join(" AND ")
    ))
}

/// Conservative bind-parameter limit per statement for `engine`.
pub fn max_bind_params(engine: EngineKind) -> usize {
    engine.spec().sql.map_or(60_000, |s| s.max_bind_params)
}

/// Clamps `desired` rows per multi-row `INSERT` so `rows * col_count <= max_bind_params(engine)`.
pub fn batch_row_cap(engine: EngineKind, col_count: usize, desired: usize) -> usize {
    if col_count == 0 {
        return 1;
    }
    let by_limit = max_bind_params(engine) / col_count;
    desired.min(by_limit).max(1)
}

/// Builds a parameterised multi-row `INSERT` for `row_count` rows over `columns`.
///
/// Parameters, in order: each row's values left-to-right. Fails with `QueryRejected` when
/// `columns` is empty or `row_count == 0`.
pub fn build_batch_insert_sql_in(
    engine: EngineKind,
    schema: Option<&str>,
    table: &str,
    columns: &[String],
    row_count: usize,
) -> Result<String> {
    if columns.is_empty() {
        return Err(MantaError::QueryRejected(
            "batch insert requires at least one column".into(),
        ));
    }
    if row_count == 0 {
        return Err(MantaError::QueryRejected(
            "batch insert requires at least one row".into(),
        ));
    }
    let target = quote_qualified(engine, schema, table);
    let style = param_style(engine);
    let cols: Vec<String> = columns.iter().map(|c| quote_ident(engine, c)).collect();
    let mut sql = format!("INSERT INTO {target} ({}) VALUES ", cols.join(", "));
    let mut param_idx = 1usize;
    for r in 0..row_count {
        if r > 0 {
            sql.push_str(", ");
        }
        sql.push('(');
        for c in 0..columns.len() {
            if c > 0 {
                sql.push_str(", ");
            }
            push_bind_placeholder(&mut sql, style, param_idx);
            param_idx += 1;
        }
        sql.push(')');
    }
    Ok(sql)
}

/// Strips a synthetic leading row-identity column (`__manta_rowid__` / `__manta_ctid__`)
/// out of `page.columns` / `page.rows` and stores its values in `page.row_ids`.
#[cfg_attr(
    not(any(
        feature = "sqlite",
        feature = "sqlcipher",
        feature = "postgres",
        feature = "redshift",
        feature = "questdb"
    )),
    allow(dead_code)
)]
pub(crate) fn strip_hidden_row_id(page: &mut QueryResult, hidden_col: &str) {
    if page.columns.first().is_some_and(|c| c.name == hidden_col) {
        page.columns.remove(0);
        let mut ids = Vec::with_capacity(page.rows.len());
        for row in &mut page.rows {
            if !row.is_empty() {
                ids.push(row.remove(0));
            }
        }
        page.row_ids = ids;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_ident_and_max_bind_params_never_panic_for_any_engine() {
        for &engine in EngineKind::ALL {
            assert!(quote_ident(engine, "users").contains("users"));
            assert!(max_bind_params(engine) > 0);
        }
    }

    #[test]
    fn mssql_and_non_sql_engines_use_expected_syntax() {
        let cols = vec!["id".into(), "name".into()];
        assert_eq!(
            build_batch_insert_sql_in(EngineKind::MsSql, Some("dbo"), "users", &cols, 2).unwrap(),
            "INSERT INTO [dbo].[users] ([id], [name]) VALUES (@P1, @P2), (@P3, @P4)"
        );
        assert_eq!(
            build_insert_sql_in(
                EngineKind::MsSql,
                Some("dbo"),
                "users",
                &RowInsert {
                    values: vec![("name".into(), Value::Text("a".into()))]
                }
            ),
            "INSERT INTO [dbo].[users] ([name]) VALUES (@P1)"
        );
        assert_eq!(
            build_insert_sql_in(
                EngineKind::MsSql,
                Some("dbo"),
                "users",
                &RowInsert { values: vec![] }
            ),
            "INSERT INTO [dbo].[users] DEFAULT VALUES"
        );
        let edit = CellEdit {
            primary_key: vec![("id".into(), Value::Int(1))],
            column: "name".into(),
            new_value: Value::Text("b".into()),
            extra_sets: vec![],
            limit_one: true,
            unset_columns: Vec::new(),
        };
        assert_eq!(
            build_edit_sql_in(EngineKind::MsSql, Some("dbo"), "users", &edit).unwrap(),
            "UPDATE [dbo].[users] SET [name] = @P1 WHERE [id] = @P2"
        );
        let del = RowDelete {
            primary_key: vec![("id".into(), Value::Int(1))],
            limit_one: true,
        };
        assert_eq!(
            build_delete_sql_in(EngineKind::MsSql, Some("dbo"), "users", &del).unwrap(),
            "DELETE FROM [dbo].[users] WHERE [id] = @P1"
        );
        assert_eq!(max_bind_params(EngineKind::MsSql), 2_000);
        assert_eq!(max_bind_params(EngineKind::Sqlite), 32_000);
        assert_eq!(max_bind_params(EngineKind::MongoDb), 60_000);
        assert_eq!(max_bind_params(EngineKind::Redis), 60_000);
    }

    #[test]
    fn batch_insert_sql_quotes_and_numbers_placeholders_per_engine() {
        let cols = vec!["id".into(), "name".into()];
        assert_eq!(
            build_batch_insert_sql_in(EngineKind::Postgres, Some("public"), "users", &cols, 2)
                .unwrap(),
            r#"INSERT INTO "public"."users" ("id", "name") VALUES ($1, $2), ($3, $4)"#
        );
        assert_eq!(
            build_batch_insert_sql_in(EngineKind::MySql, None, "users", &cols, 2).unwrap(),
            "INSERT INTO `users` (`id`, `name`) VALUES (?, ?), (?, ?)"
        );
        assert_eq!(
            build_batch_insert_sql_in(EngineKind::Sqlite, None, "users", &cols, 1).unwrap(),
            r#"INSERT INTO "users" ("id", "name") VALUES (?, ?)"#
        );
        assert!(build_batch_insert_sql_in(EngineKind::Sqlite, None, "users", &[], 1).is_err());
        assert!(build_batch_insert_sql_in(EngineKind::Sqlite, None, "users", &cols, 0).is_err());
    }

    #[test]
    fn batch_row_cap_clamps_wide_tables_under_engine_limit() {
        assert_eq!(batch_row_cap(EngineKind::Sqlite, 200, 500), 160);
        assert_eq!(batch_row_cap(EngineKind::Postgres, 200, 500), 300);
        assert_eq!(batch_row_cap(EngineKind::Sqlite, 5, 500), 500);
        assert_eq!(batch_row_cap(EngineKind::Sqlite, 50_000, 500), 1);
    }

    #[test]
    fn build_page_sql_orders_by_every_sort_key_in_priority() {
        let key = |column: &str, direction| SortSpec {
            column: column.into(),
            direction,
        };
        let req = PageRequest {
            object: "orders".into(),
            limit: 10,
            offset: 0,
            filter: None,
            sort: vec![
                key("status", SortDirection::Asc),
                key("total", SortDirection::Desc),
            ],
            include_row_id: false,
            ..Default::default()
        };
        let (my, _) = build_page_sql_in(EngineKind::MySql, None, &req);
        assert_eq!(
            my,
            "SELECT * FROM `orders` ORDER BY `status` ASC, `total` DESC LIMIT 10 OFFSET 0"
        );
    }

    #[test]
    fn build_page_sql_projects_hidden_row_id_only_on_sqlite_and_postgres() {
        let req = PageRequest {
            object: "notes".into(),
            limit: 50,
            offset: 0,
            filter: None,
            sort: Vec::new(),
            include_row_id: true,
            ..Default::default()
        };
        let (sq, _) = build_page_sql_in(EngineKind::Sqlite, None, &req);
        assert_eq!(
            sq,
            r#"SELECT _rowid_ AS "__manta_rowid__", * FROM "notes" LIMIT 50 OFFSET 0"#
        );
        let (pg, _) = build_page_sql_in(EngineKind::Postgres, Some("public"), &req);
        assert_eq!(
            pg,
            r#"SELECT ctid::text AS "__manta_ctid__", * FROM "public"."notes" LIMIT 50 OFFSET 0"#
        );
        let (my, _) = build_page_sql_in(EngineKind::MySql, Some("shop"), &req);
        assert_eq!(my, "SELECT * FROM `shop`.`notes` LIMIT 50 OFFSET 0");
    }

    #[test]
    fn build_edit_sql_handles_extra_sets_rowid_ctid_nulls_and_limit_one() {
        // Postgres ctid with coalesced multi-column update.
        let pg_edit = CellEdit {
            primary_key: vec![(PG_CTID_COL.into(), Value::Text("(0,3)".into()))],
            column: "title".into(),
            new_value: Value::Text("a".into()),
            extra_sets: vec![("body".into(), Value::Null)],
            limit_one: false,
            unset_columns: Vec::new(),
        };
        assert_eq!(
            build_edit_sql_in(EngineKind::Postgres, Some("public"), "notes", &pg_edit).unwrap(),
            r#"UPDATE "public"."notes" SET "title" = $1, "body" = $2 WHERE ctid = $3::tid"#
        );
        assert_eq!(
            edit_bind_values(&pg_edit),
            vec![
                &Value::Text("a".into()),
                &Value::Null,
                &Value::Text("(0,3)".into()),
            ]
        );

        // SQLite _rowid_.
        let sq_edit = CellEdit {
            primary_key: vec![(SQLITE_ROWID_COL.into(), Value::Int(42))],
            column: "title".into(),
            new_value: Value::Text("b".into()),
            extra_sets: vec![],
            limit_one: true, // ignored on SQLite
            unset_columns: Vec::new(),
        };
        assert_eq!(
            build_edit_sql_in(EngineKind::Sqlite, None, "notes", &sq_edit).unwrap(),
            r#"UPDATE "notes" SET "title" = ? WHERE _rowid_ = ?"#
        );
        assert_eq!(
            edit_bind_values(&sq_edit),
            vec![&Value::Text("b".into()), &Value::Int(42)]
        );

        // MySQL all-columns match with NULL predicate + LIMIT 1.
        let my_edit = CellEdit {
            primary_key: vec![
                ("title".into(), Value::Text("old".into())),
                ("body".into(), Value::Null),
                ("score".into(), Value::Int(7)),
            ],
            column: "title".into(),
            new_value: Value::Text("new".into()),
            extra_sets: vec![("score".into(), Value::Int(8))],
            limit_one: true,
            unset_columns: Vec::new(),
        };
        assert_eq!(
            build_edit_sql_in(EngineKind::MySql, Some("shop"), "notes", &my_edit).unwrap(),
            "UPDATE `shop`.`notes` SET `title` = ?, `score` = ? WHERE `title` = ? AND `body` IS NULL AND `score` = ? LIMIT 1"
        );
        assert_eq!(
            edit_bind_values(&my_edit),
            vec![
                &Value::Text("new".into()),
                &Value::Int(8),
                &Value::Text("old".into()),
                &Value::Int(7),
            ]
        );
    }

    #[test]
    fn build_delete_sql_handles_rowid_ctid_nulls_and_limit_one() {
        let pg_del = RowDelete {
            primary_key: vec![(PG_CTID_COL.into(), Value::Text("(1,2)".into()))],
            limit_one: false,
        };
        assert_eq!(
            build_delete_sql_in(EngineKind::Postgres, None, "notes", &pg_del).unwrap(),
            r#"DELETE FROM "notes" WHERE ctid = $1::tid"#
        );
        assert_eq!(
            delete_bind_values(&pg_del),
            vec![&Value::Text("(1,2)".into())]
        );

        let sq_del = RowDelete {
            primary_key: vec![(SQLITE_ROWID_COL.into(), Value::Int(9))],
            limit_one: false,
        };
        assert_eq!(
            build_delete_sql_in(EngineKind::Sqlite, None, "notes", &sq_del).unwrap(),
            r#"DELETE FROM "notes" WHERE _rowid_ = ?"#
        );
        assert_eq!(delete_bind_values(&sq_del), vec![&Value::Int(9)]);

        let my_del = RowDelete {
            primary_key: vec![
                ("a".into(), Value::Null),
                ("b".into(), Value::Text("x".into())),
            ],
            limit_one: true,
        };
        assert_eq!(
            build_delete_sql_in(EngineKind::MariaDb, None, "notes", &my_del).unwrap(),
            "DELETE FROM `notes` WHERE `a` IS NULL AND `b` = ? LIMIT 1"
        );
        assert_eq!(
            delete_bind_values(&my_del),
            vec![&Value::Text("x".into())]
        );
    }
}
