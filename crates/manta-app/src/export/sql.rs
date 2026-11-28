//! Streaming SQL INSERT writer, batching rows per statement.

use std::io::{self, Write};

use manta_core::connection::EngineKind;
use manta_core::driver::{ColumnInfo, Value};
use manta_drivers::sql_util::quote_ident;

use super::options::SqlOptions;
use super::value_text::{exact_number_digits, is_exact_number_type, unique_names};

pub struct SqlWriter {
    engine: EngineKind,
    table: String,
    opts: SqlOptions,
    create_table: Option<String>,
    head: String,
    exact: Vec<bool>,
    /// Rows already written into the open statement.
    in_batch: usize,
}

impl SqlWriter {
    /// `table` is already quoted and qualified by the caller.
    pub fn new(
        engine: EngineKind,
        table: String,
        opts: SqlOptions,
        create_table: Option<String>,
    ) -> Self {
        Self {
            engine,
            table,
            opts,
            create_table,
            head: String::new(),
            exact: Vec::new(),
            in_batch: 0,
        }
    }

    pub fn begin(&mut self, w: &mut dyn Write, columns: &[ColumnInfo]) -> io::Result<()> {
        let cols: Vec<String> = unique_names(columns)
            .iter()
            .map(|name| quote_ident(self.engine, name))
            .collect();
        self.head = format!("INSERT INTO {} ({}) VALUES", self.table, cols.join(", "));
        self.exact = columns
            .iter()
            .map(|c| is_exact_number_type(&c.data_type))
            .collect();
        self.in_batch = 0;
        if let Some(ddl) = &self.create_table {
            w.write_all(ddl.as_bytes())?;
            w.write_all(b"\n\n")?;
        }
        Ok(())
    }

    pub fn rows(&mut self, w: &mut dyn Write, rows: &[Vec<Value>]) -> io::Result<()> {
        let per = usize::from(self.opts.rows_per_insert.max(1));
        for row in rows {
            if self.in_batch == 0 {
                write!(w, "{}\n  ", self.head)?;
            } else {
                w.write_all(b",\n  ")?;
            }
            w.write_all(b"(")?;
            for (i, v) in row.iter().enumerate() {
                if i > 0 {
                    w.write_all(b", ")?;
                }
                let exact = self.exact.get(i).copied().unwrap_or(false);
                w.write_all(self.literal(v, exact).as_bytes())?;
            }
            w.write_all(b")")?;
            self.in_batch += 1;
            if self.in_batch == per {
                w.write_all(b";\n")?;
                self.in_batch = 0;
            }
        }
        Ok(())
    }

    pub fn finish(&mut self, w: &mut dyn Write) -> io::Result<()> {
        if self.in_batch > 0 {
            w.write_all(b";\n")?;
            self.in_batch = 0;
        }
        w.flush()
    }

    fn literal(&self, v: &Value, exact: bool) -> String {
        let mysql = matches!(self.engine, EngineKind::MySql | EngineKind::MariaDb);
        let pg = self.engine == EngineKind::Postgres;
        match v {
            Value::Null => "NULL".into(),
            Value::Bool(b) => match (b, pg || mysql) {
                (true, true) => "TRUE".into(),
                (false, true) => "FALSE".into(),
                (true, false) => "1".into(),
                (false, false) => "0".into(),
            },
            Value::Int(i) => i.to_string(),
            Value::Float(f) if f.is_finite() => f.to_string(),
            Value::Float(f) if pg => {
                let s = if f.is_nan() {
                    "NaN"
                } else if *f > 0.0 {
                    "Infinity"
                } else {
                    "-Infinity"
                };
                format!("'{s}'")
            }
            // SQLite reads an out-of-range literal as ±Inf; it has no NaN (stored as NULL).
            Value::Float(f) if self.engine == EngineKind::Sqlite && f.is_infinite() => {
                if *f > 0.0 { "9e999" } else { "-9e999" }.into()
            }
            Value::Float(_) => "NULL".into(),
            Value::Text(t) if exact && exact_number_digits(t).is_some() => t.clone(),
            Value::Text(t) => quote_text(t, mysql),
            Value::Bytes(b) => {
                let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
                if pg {
                    format!("'\\x{hex}'::bytea")
                } else {
                    format!("X'{hex}'")
                }
            }
            Value::Json(j) => quote_text(&j.to_string(), mysql),
        }
    }
}

fn quote_text(t: &str, backslash_escapes: bool) -> String {
    let mut s = t.replace('\'', "''");
    if backslash_escapes {
        s = s.replace('\\', "\\\\");
    }
    format!("'{s}'")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(n: &str, ty: &str) -> ColumnInfo {
        ColumnInfo {
            name: n.into(),
            data_type: ty.into(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            origin: None,
        }
    }

    fn opts(n: u16) -> SqlOptions {
        SqlOptions {
            rows_per_insert: n,
            create_table: false,
        }
    }

    fn run_with(
        engine: EngineKind,
        n: u16,
        ddl: Option<&str>,
        cols: &[ColumnInfo],
        rows: &[Vec<Value>],
    ) -> String {
        let mut w = SqlWriter::new(engine, "\"t\"".into(), opts(n), ddl.map(String::from));
        let mut out = Vec::new();
        w.begin(&mut out, cols).unwrap();
        w.rows(&mut out, rows).unwrap();
        w.finish(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn ids(n: i64) -> Vec<Vec<Value>> {
        (1..=n).map(|i| vec![Value::Int(i)]).collect()
    }

    #[test]
    fn sql_batches_rows_per_insert() {
        let out = run_with(EngineKind::Postgres, 2, None, &[col("id", "int4")], &ids(5));
        assert_eq!(
            out,
            "INSERT INTO \"t\" (\"id\") VALUES\n  (1),\n  (2);\n\
             INSERT INTO \"t\" (\"id\") VALUES\n  (3),\n  (4);\n\
             INSERT INTO \"t\" (\"id\") VALUES\n  (5);\n"
        );
        let mut w = SqlWriter::new(EngineKind::Postgres, "\"t\"".into(), opts(2), None);
        let mut out = Vec::new();
        let rows = ids(5);
        w.begin(&mut out, &[col("id", "int4")]).unwrap();
        w.rows(&mut out, &rows[..3]).unwrap();
        w.rows(&mut out, &rows[3..]).unwrap();
        w.finish(&mut out).unwrap();
        let split = String::from_utf8(out).unwrap();
        assert_eq!(split.matches("INSERT INTO").count(), 3);
        assert_eq!(split.matches("VALUES\n  (1),\n  (2);").count(), 1);
        assert_eq!(split.matches("VALUES\n  (3),\n  (4);").count(), 1);
        assert!(split.ends_with("VALUES\n  (5);\n"));
    }

    fn lit(engine: EngineKind, v: Value) -> String {
        let out = run_with(engine, 1, None, &[col("a", "text")], &[vec![v]]);
        let start = out.find("VALUES\n  (").unwrap() + "VALUES\n  (".len();
        out[start..out.len() - ");\n".len()].to_string()
    }

    #[test]
    fn sql_literals_per_engine() {
        use EngineKind::{MySql, Postgres, Sqlite};
        let t = |s: &str| Value::Text(s.into());
        let cases: Vec<(Value, [&str; 3])> = vec![
            (t("O'Brien"), ["'O''Brien'"; 3]),
            (t("a\\b"), ["'a\\b'", "'a\\\\b'", "'a\\b'"]),
            (Value::Bool(true), ["TRUE", "TRUE", "1"]),
            (
                Value::Bytes(vec![0xde, 0xad]),
                ["'\\xdead'::bytea", "X'dead'", "X'dead'"],
            ),
            (Value::Json(serde_json::json!({"a":1})), ["'{\"a\":1}'"; 3]),
            (Value::Null, ["NULL"; 3]),
            (Value::Float(f64::NAN), ["'NaN'", "NULL", "NULL"]),
            (Value::Float(f64::INFINITY), ["'Infinity'", "NULL", "9e999"]),
            (
                Value::Float(f64::NEG_INFINITY),
                ["'-Infinity'", "NULL", "-9e999"],
            ),
        ];
        for (v, want) in cases {
            for (engine, want) in [Postgres, MySql, Sqlite].into_iter().zip(want) {
                assert_eq!(lit(engine, v.clone()), want, "{v:?} on {engine:?}");
            }
        }
    }

    #[test]
    fn sql_identifiers_quoted_per_engine() {
        for (engine, want) in [
            (EngineKind::Postgres, "(\"order\")"),
            (EngineKind::Sqlite, "(\"order\")"),
            (EngineKind::MySql, "(`order`)"),
        ] {
            let out = run_with(engine, 1, None, &[col("order", "int4")], &ids(1));
            assert!(out.contains(want), "{engine:?}: {out}");
        }
    }

    #[test]
    fn sql_duplicate_column_names_made_unique() {
        let cols = [col("id", "int4"), col("id", "int4"), col("id", "int4")];
        let out = run_with(EngineKind::Postgres, 1, None, &cols, &[]);
        assert_eq!(out, "");
        let rows = [vec![Value::Int(1), Value::Int(2), Value::Int(3)]];
        let out = run_with(EngineKind::Postgres, 1, None, &cols, &rows);
        assert!(
            out.starts_with("INSERT INTO \"t\" (\"id\", \"id_2\", \"id_3\") VALUES"),
            "{out}"
        );
    }

    #[test]
    fn sql_exact_numbers_unquoted() {
        let out = run_with(
            EngineKind::Postgres,
            1,
            None,
            &[col("p", "numeric")],
            &[vec![Value::Text("129.90".into())]],
        );
        assert!(out.contains("(129.90)"), "{out}");
    }

    #[test]
    fn sql_create_table_first() {
        let ddl = "CREATE TABLE t (id int);";
        let out = run_with(
            EngineKind::Postgres,
            1,
            Some(ddl),
            &[col("id", "int4")],
            &ids(1),
        );
        assert!(
            out.starts_with("CREATE TABLE t (id int);\n\nINSERT INTO"),
            "{out}"
        );
    }

    #[test]
    fn empty_sql() {
        let cols = [col("id", "int4")];
        assert_eq!(run_with(EngineKind::Postgres, 10, None, &cols, &[]), "");
        assert_eq!(
            run_with(EngineKind::Postgres, 10, Some("DDL;"), &cols, &[]),
            "DDL;\n\n"
        );
    }
}
