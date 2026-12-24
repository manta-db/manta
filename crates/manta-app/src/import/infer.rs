//! Schema inference for New Table imports and DDL generation via `schema_edit`.

use chrono::{DateTime, NaiveDate, NaiveDateTime};
use manta_core::connection::EngineKind;
use manta_core::driver::DataModel;

use crate::schema_edit::{EditorMode, SchemaEditorState, ddl::build_live_create_ddl};

use super::{InferredColumn, RawCell, SampledData};

/// Field type choices offered when importing tabular data (CSV/TSV/XLSX) into a Document collection.
pub const DOCUMENT_FIELD_TYPES: [&str; 6] = ["String", "Int", "Float", "Bool", "Date", "Json"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Empty,
    Bool,
    Int,
    Float,
    Date,
    Timestamp,
    Json,
    Text,
}

fn classify_cell(cell: &RawCell) -> Kind {
    match cell {
        RawCell::Null => Kind::Empty,
        RawCell::Bool(_) => Kind::Bool,
        RawCell::Int(_) => Kind::Int,
        RawCell::Float(_) => Kind::Float,
        RawCell::Json(_) => Kind::Json,
        RawCell::Text(s) => {
            let t = s.trim();
            if t.is_empty() {
                return Kind::Empty;
            }
            if t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("false") {
                return Kind::Bool;
            }
            if t.parse::<i64>().is_ok() {
                return Kind::Int;
            }
            if t.parse::<f64>().is_ok_and(|f| f.is_finite()) {
                return Kind::Float;
            }
            if t.len() == 10 && NaiveDate::parse_from_str(t, "%Y-%m-%d").is_ok() {
                return Kind::Date;
            }
            if DateTime::parse_from_rfc3339(t).is_ok()
                || NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M:%S").is_ok()
                || NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M:%S%.f").is_ok()
                || NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M:%S").is_ok()
            {
                return Kind::Timestamp;
            }
            if ((t.starts_with('{') && t.ends_with('}'))
                || (t.starts_with('[') && t.ends_with(']')))
                && serde_json::from_str::<serde_json::Value>(t).is_ok()
            {
                return Kind::Json;
            }
            Kind::Text
        }
    }
}

fn merge_kind(a: Kind, b: Kind) -> Kind {
    if a == Kind::Empty {
        return b;
    }
    if b == Kind::Empty || a == b {
        return a;
    }
    match (a, b) {
        (Kind::Int, Kind::Float) | (Kind::Float, Kind::Int) => Kind::Float,
        (Kind::Date, Kind::Timestamp) | (Kind::Timestamp, Kind::Date) => Kind::Timestamp,
        _ => Kind::Text,
    }
}

fn dialect_type(engine: EngineKind, kind: Kind) -> &'static str {
    if engine.spec().data_model == DataModel::Document {
        return match kind {
            Kind::Bool => "Bool",
            Kind::Int => "Int",
            Kind::Float => "Float",
            Kind::Date | Kind::Timestamp => "Date",
            Kind::Json => "Json",
            Kind::Empty | Kind::Text => "String",
        };
    }
    match engine {
        EngineKind::Postgres => match kind {
            Kind::Bool => "BOOLEAN",
            Kind::Int => "BIGINT",
            Kind::Float => "DOUBLE PRECISION",
            Kind::Date => "DATE",
            Kind::Timestamp => "TIMESTAMPTZ",
            Kind::Json => "JSONB",
            Kind::Empty | Kind::Text => "TEXT",
        },
        EngineKind::MySql | EngineKind::MariaDb => match kind {
            Kind::Bool => "BOOLEAN",
            Kind::Int => "BIGINT",
            Kind::Float => "DOUBLE",
            Kind::Date => "DATE",
            Kind::Timestamp => "DATETIME",
            Kind::Json => "JSON",
            Kind::Empty | Kind::Text => "TEXT",
        },
        // DuckDB's TIMESTAMP silently drops a UTC offset and JSON needs an extension: keep both
        // as text. INTEGER/REAL would be 32-bit here, so widen.
        EngineKind::DuckDb => match kind {
            Kind::Bool => "BOOLEAN",
            Kind::Int => "BIGINT",
            Kind::Float => "DOUBLE",
            Kind::Date => "DATE",
            Kind::Timestamp | Kind::Json | Kind::Empty | Kind::Text => "TEXT",
        },
        _ => match kind {
            Kind::Bool | Kind::Int => "INTEGER",
            Kind::Float => "REAL",
            Kind::Date | Kind::Timestamp | Kind::Json | Kind::Empty | Kind::Text => "TEXT",
        },
    }
}

/// Infers dialect-specific column definitions from sampled rows (all default `nullable = true`,
/// strings default to `TEXT`).
pub fn infer_columns(engine: EngineKind, sample: &SampledData) -> Vec<InferredColumn> {
    let mut used_names: Vec<String> = Vec::new();
    sample
        .columns
        .iter()
        .enumerate()
        .map(|(col_idx, source_name)| {
            let mut acc = Kind::Empty;
            for row in &sample.rows {
                if let Some(cell) = row.get(col_idx) {
                    acc = merge_kind(acc, classify_cell(cell));
                    if acc == Kind::Text {
                        break;
                    }
                }
            }
            let base = sanitize_ident(source_name, &format!("col_{}", col_idx + 1));
            let mut candidate = base.clone();
            let mut n = 2usize;
            while used_names.iter().any(|u| u.eq_ignore_ascii_case(&candidate)) {
                candidate = format!("{base}_{n}");
                n += 1;
            }
            used_names.push(candidate.clone());
            InferredColumn {
                source_name: source_name.clone(),
                name: candidate,
                data_type: dialect_type(engine, acc).to_string(),
                nullable: true,
            }
        })
        .collect()
}

fn sanitize_ident(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut prev_us = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_us = false;
        } else if !prev_us && !out.is_empty() {
            out.push('_');
            prev_us = true;
        }
    }
    let out = out.trim_matches('_').to_string();
    if out.is_empty() {
        fallback.to_string()
    } else if out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("t_{out}")
    } else {
        out
    }
}

/// Converts a file stem into a safe default table name.
pub fn sanitize_table_name(file_stem: &str) -> String {
    sanitize_ident(file_stem, "imported_table")
}

/// Generates a dialect-correct `CREATE TABLE` DDL string via `schema_edit::ddl::build_live_create_ddl`.
pub fn build_create_table_sql(
    engine: EngineKind,
    schema: Option<&str>,
    table: &str,
    cols: &[InferredColumn],
) -> String {
    let mut state = SchemaEditorState::new_create(engine, schema.map(str::to_string));
    state.columns.clear();
    state.mode = EditorMode::Create {
        schema: schema.map(str::to_string),
        table_name: table.to_string(),
    };
    for col in cols {
        let id = state.add_column();
        if let Some(draft) = state.columns.iter_mut().find(|c| c.id == id) {
            draft.name = col.name.clone();
            draft.data_type = col.data_type.clone();
            draft.nullable = col.nullable;
        }
    }
    build_live_create_ddl(&state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::RawCell;

    #[test]
    fn infers_types_per_dialect_and_defaults_strings_to_text_nullable() {
        let sample = SampledData {
            columns: vec![
                "ok".into(),
                "cnt".into(),
                "price".into(),
                "day".into(),
                "ts".into(),
                "meta".into(),
                "note".into(),
            ],
            rows: vec![
                vec![
                    RawCell::Text("true".into()),
                    RawCell::Text("42".into()),
                    RawCell::Text("12.50".into()),
                    RawCell::Text("2026-11-30".into()),
                    RawCell::Text("2026-11-30T10:20:30Z".into()),
                    RawCell::Json(serde_json::json!({"a": 1})),
                    RawCell::Text("hello".into()),
                ],
                vec![
                    RawCell::Text("false".into()),
                    RawCell::Text("-7".into()),
                    RawCell::Text("10".into()),
                    RawCell::Text("2026-12-01".into()),
                    RawCell::Text("2026-12-01 08:00:00".into()),
                    RawCell::Null,
                    RawCell::Text("".into()),
                ],
            ],
            malformed_in_sample: Vec::new(),
        };

        let pg = infer_columns(EngineKind::Postgres, &sample);
        let types: Vec<&str> = pg.iter().map(|c| c.data_type.as_str()).collect();
        assert_eq!(
            types,
            vec![
                "BOOLEAN",
                "BIGINT",
                "DOUBLE PRECISION",
                "DATE",
                "TIMESTAMPTZ",
                "JSONB",
                "TEXT"
            ]
        );
        assert!(pg.iter().all(|c| c.nullable));

        let sq = infer_columns(EngineKind::Sqlite, &sample);
        let sq_types: Vec<&str> = sq.iter().map(|c| c.data_type.as_str()).collect();
        assert_eq!(
            sq_types,
            vec!["INTEGER", "INTEGER", "REAL", "TEXT", "TEXT", "TEXT", "TEXT"]
        );

        let duck = infer_columns(EngineKind::DuckDb, &sample);
        let duck_types: Vec<&str> = duck.iter().map(|c| c.data_type.as_str()).collect();
        assert_eq!(
            duck_types,
            vec!["BOOLEAN", "BIGINT", "DOUBLE", "DATE", "TEXT", "TEXT", "TEXT"]
        );
        let duck_ddl = build_create_table_sql(EngineKind::DuckDb, Some("analytics"), "ev", &duck);
        assert!(duck_ddl.contains("CREATE TABLE \"ev\""), "{duck_ddl}");
        assert!(duck_ddl.contains("\"cnt\" BIGINT"), "{duck_ddl}");

        let ddl = build_create_table_sql(EngineKind::Postgres, Some("public"), "orders_new", &pg);
        assert!(ddl.contains("CREATE TABLE \"public\".\"orders_new\""));
        assert!(ddl.contains("\"meta\" JSONB"));
        assert_eq!(
            sanitize_table_name("2026 Orders (Export)!"),
            "t_2026_orders_export"
        );
    }

    #[test]
    fn non_json_braced_strings_infer_as_text_not_json() {
        let sample = SampledData {
            columns: vec!["pg_arr".into(), "braced".into()],
            rows: vec![vec![
                RawCell::Text("{1,2,3}".into()),
                RawCell::Text("{not json}".into()),
            ]],
            malformed_in_sample: Vec::new(),
        };
        let pg = infer_columns(EngineKind::Postgres, &sample);
        assert_eq!(pg[0].data_type, "TEXT");
        assert_eq!(pg[1].data_type, "TEXT");
    }
}
