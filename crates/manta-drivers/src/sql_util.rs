//! Engine-aware SQL identifier quoting and statement builders.

use manta_core::connection::EngineKind;
use manta_core::driver::{CellEdit, PageRequest, RowDelete, RowInsert, SortDirection, SortSpec};
use manta_core::{MantaError, Result};

/// Quotes an identifier for `engine`, doubling embedded quote characters.
pub fn quote_ident(engine: EngineKind, ident: &str) -> String {
    match engine {
        EngineKind::MySql | EngineKind::MariaDb => format!("`{}`", ident.replace('`', "``")),
        _ => format!("\"{}\"", ident.replace('"', "\"\"")),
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
    let sql = build_select_sql_in(
        engine,
        schema,
        &req.object,
        req.filter.as_deref(),
        req.sort.as_ref(),
    );
    let count = format!(
        "SELECT COUNT(*) {}",
        from_clause(engine, schema, &req.object, req.filter.as_deref())
    );
    (
        format!("{sql} LIMIT {} OFFSET {}", req.limit, req.offset),
        count,
    )
}

/// Builds `SELECT *` over the object with an optional filter and sort, without a limit.
///
/// `filter` is a raw boolean SQL expression supplied by the caller (it cannot be bound).
pub fn build_select_sql_in(
    engine: EngineKind,
    schema: Option<&str>,
    object: &str,
    filter: Option<&str>,
    sort: Option<&SortSpec>,
) -> String {
    let mut sql = format!("SELECT * {}", from_clause(engine, schema, object, filter));
    if let Some(sort) = sort {
        let dir = match sort.direction {
            SortDirection::Asc => "ASC",
            SortDirection::Desc => "DESC",
        };
        sql.push_str(&format!(
            " ORDER BY {} {dir}",
            quote_ident(engine, &sort.column)
        ));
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

/// Builds a parameterised `UPDATE` for one cell edit.
///
/// Parameters, in order: the new value, then each primary-key value.
///
/// Fails with `QueryRejected` when the edit has no primary key: the statement would
/// otherwise have no predicate and update every row.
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
    let placeholder = |n: usize| match engine {
        EngineKind::Postgres => format!("${n}"),
        _ => "?".to_string(),
    };
    let wheres: Vec<String> = edit
        .primary_key
        .iter()
        .enumerate()
        .map(|(i, (col, _))| format!("{} = {}", quote_ident(engine, col), placeholder(i + 2)))
        .collect();
    Ok(format!(
        "UPDATE {} SET {} = {} WHERE {}",
        quote_qualified(engine, schema, table),
        quote_ident(engine, &edit.column),
        placeholder(1),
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
        return match engine {
            EngineKind::MySql | EngineKind::MariaDb => format!("INSERT INTO {target} () VALUES ()"),
            _ => format!("INSERT INTO {target} DEFAULT VALUES"),
        };
    }
    let cols: Vec<String> = insert
        .values
        .iter()
        .map(|(c, _)| quote_ident(engine, c))
        .collect();
    let placeholders: Vec<String> = (1..=insert.values.len())
        .map(|n| match engine {
            EngineKind::Postgres => format!("${n}"),
            _ => "?".to_string(),
        })
        .collect();
    format!(
        "INSERT INTO {target} ({}) VALUES ({})",
        cols.join(", "),
        placeholders.join(", ")
    )
}

/// Builds a parameterised `DELETE` for one row, qualified by `schema` when given.
///
/// Parameters, in order: each primary-key value. Fails with `QueryRejected` when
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
    let wheres: Vec<String> = delete
        .primary_key
        .iter()
        .enumerate()
        .map(|(i, (col, _))| {
            let ph = match engine {
                EngineKind::Postgres => format!("${}", i + 1),
                _ => "?".to_string(),
            };
            format!("{} = {ph}", quote_ident(engine, col))
        })
        .collect();
    Ok(format!(
        "DELETE FROM {} WHERE {}",
        quote_qualified(engine, schema, table),
        wheres.join(" AND ")
    ))
}
