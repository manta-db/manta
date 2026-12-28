//! GUI-free model behind the Export dialog.

use crate::i18n::tr;
use crate::trf;
use manta_core::connection::EngineKind;
use manta_core::driver::{DataModel, ObjectSchema, ReadSource, SortDirection, SortSpec};
use manta_core::keyvalue::KvBytes;
use manta_drivers::sql_util::{quote_ident, quote_qualified};

use crate::grid::reconstruct_ddl;

use super::csv::CsvWriter;
use super::extra::{HtmlWriter, MarkdownWriter, ParquetWriter, XlsxWriter, XmlWriter};
use super::json::JsonWriter;
use super::options::{ExportFormat, ExportSettings};
use super::sql::SqlWriter;
use super::writer::RowWriter;

#[derive(Debug, Clone, PartialEq)]
pub enum ExportOrigin {
    Table {
        /// Bare name, for the title and the file name.
        object: String,
        /// Driver object reference: what is read, and the prefilled SQL table name.
        qualified: String,
        filter: Option<String>,
        sort: Vec<SortSpec>,
        total: Option<u64>,
        page_rows: usize,
        page_start: u64,
        staged_edits: usize,
    },
    Query {
        sql: String,
        shown_rows: usize,
        truncated: bool,
    },
    /// The keys of a key-value database that match, as the server finds them.
    Keys { pattern: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowsChoice {
    All,
    Loaded,
}

#[derive(Debug, Clone)]
pub struct ExportDialogModel {
    pub origin: ExportOrigin,
    pub engine: EngineKind,
    pub settings: ExportSettings,
    pub rows: RowsChoice,
    pub sql_table: String,
}

/// `48213` -> `48,213`.
pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Progress of a running export: `12,000 / 48,213`, or `12,000 rows` without a total.
pub fn progress_label(rows: u64, total: Option<u64>) -> String {
    match total {
        Some(total) => format!("{} / {}", thousands(rows), thousands(total)),
        None => trf!("{count} rows", count = thousands(rows)),
    }
}

/// File size for the toast: `900 B`, `6.2 MB`.
pub fn size_label(bytes: u64) -> String {
    if bytes < 1_000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1_000.;
    for unit in ["KB", "MB"] {
        // From 999.95 the label would round to `1000.0`: say it in the next unit.
        if value < 999.95 {
            return format!("{value:.1} {unit}");
        }
        value /= 1_000.;
    }
    format!("{value:.1} GB")
}

/// `1 row`, `48,213 rows`.
pub fn rows_word(n: u64) -> String {
    if n == 1 {
        tr("1 row").into()
    } else {
        progress_label(n, None)
    }
}

/// Title and detail of the Failed toast. With no row written there is no count and no
/// partial file worth mentioning.
pub fn failure_text(rows: Option<u64>, reason: &str) -> (String, String) {
    let reason = reason.trim_end_matches('.');
    match rows {
        Some(rows) if rows > 0 => (
            if rows == 1 {
                tr("Export failed after 1 row").to_string()
            } else {
                trf!("Export failed after {count} rows", count = thousands(rows))
            },
            trf!("{reason}. The partial file was removed.", reason = reason),
        ),
        _ => (tr("Export failed").to_string(), format!("{reason}.")),
    }
}

impl ExportDialogModel {
    pub fn new(origin: ExportOrigin, engine: EngineKind, mut settings: ExportSettings) -> Self {
        let spec = engine.spec();
        if spec.sql.is_none() && settings.format == ExportFormat::SqlInsert {
            settings.format = ExportFormat::Json;
        }
        settings.json.unwrap_document_column = spec.data_model == DataModel::Document;

        let sql_table = match &origin {
            ExportOrigin::Table { qualified, .. } => qualified.clone(),
            ExportOrigin::Query { .. } | ExportOrigin::Keys { .. } => String::new(),
        };
        // An untruncated result is all in memory: write it as shown, without running the
        // query again.
        let rows = match &origin {
            ExportOrigin::Query {
                truncated: false, ..
            } => RowsChoice::Loaded,
            _ => RowsChoice::All,
        };
        Self {
            origin,
            engine,
            settings,
            rows,
            sql_table,
        }
    }

    pub fn is_document_engine(&self) -> bool {
        self.engine.spec().data_model == DataModel::Document
    }

    pub fn is_sql_engine(&self) -> bool {
        self.engine.spec().sql.is_some()
    }

    /// Formats offered in the Export dialog for this engine (hides SQL INSERT on non-SQL engines).
    pub fn available_formats(&self) -> Vec<ExportFormat> {
        let all = [
            ExportFormat::Csv,
            ExportFormat::Json,
            ExportFormat::SqlInsert,
            ExportFormat::Xlsx,
            ExportFormat::Markdown,
            ExportFormat::Html,
            ExportFormat::Xml,
            ExportFormat::Parquet,
        ];
        all.into_iter()
            .filter(|f| *f != ExportFormat::SqlInsert || self.is_sql_engine())
            .collect()
    }

    /// Notice shown in the Export dialog when CSV is selected on a Document engine.
    pub fn csv_document_notice(&self) -> Option<&'static str> {
        if self.is_document_engine() && self.settings.format == ExportFormat::Csv {
            Some(
                tr("Columns are inferred in a single streaming pass from the first 500 documents. Nested objects and arrays are serialized as JSON."),
            )
        } else {
            None
        }
    }

    /// The dialog again after a failed run, for what the tab shows now (`origin`): the
    /// failed run's format, options and table name, and its Rows choice where both offer one.
    pub fn retry_from(failed: &Self, origin: ExportOrigin) -> Self {
        let mut model = Self::new(origin, failed.engine, failed.settings);
        if failed.rows_section().is_some() && model.rows_section().is_some() {
            model.rows = failed.rows;
        }
        model.sql_table = failed.sql_table.clone();
        model
    }

    pub fn title(&self) -> String {
        match &self.origin {
            ExportOrigin::Table { object, .. } => trf!("Export {table}", table = object),
            ExportOrigin::Query { .. } => tr("Export query result").to_string(),
            ExportOrigin::Keys { .. } => tr("Export keys").to_string(),
        }
    }

    /// Label and optional hint for each Rows choice; `None` when there is nothing to choose.
    pub fn rows_section(&self) -> Option<[(RowsChoice, String, Option<String>); 2]> {
        match &self.origin {
            ExportOrigin::Table {
                filter,
                sort,
                total,
                page_rows,
                page_start,
                ..
            } => {
                let label = match total {
                    Some(n) => trf!("All {count} matching rows", count = thousands(*n)),
                    None => tr("All matching rows").to_string(),
                };
                let mut parts = Vec::new();
                if let Some(f) = filter {
                    parts.push(format!("WHERE {f}"));
                }
                if !sort.is_empty() {
                    let keys: Vec<String> = sort
                        .iter()
                        .map(|s| {
                            let arrow = match s.direction {
                                SortDirection::Asc => "↑",
                                SortDirection::Desc => "↓",
                            };
                            format!("{} {arrow}", s.column)
                        })
                        .collect();
                    parts.push(trf!("sorted by {columns}", columns = keys.join(", ")));
                }
                let hint = (!parts.is_empty()).then(|| parts.join(" · "));
                let page_hint = trf!("Rows {first}–{last}", first = thousands(page_start + 1), last = thousands(page_start + *page_rows as u64));
                Some([
                    (RowsChoice::All, label, hint),
                    (
                        RowsChoice::Loaded,
                        tr("This page only").to_string(),
                        Some(page_hint),
                    ),
                ])
            }
            ExportOrigin::Query {
                shown_rows,
                truncated: true,
                ..
            } => Some([
                (
                    RowsChoice::All,
                    tr("All rows").to_string(),
                    Some(tr("Runs the query again, read-only, without the 1000-row limit").to_string()),
                ),
                (
                    RowsChoice::Loaded,
                    trf!("The {count} rows shown", count = thousands(*shown_rows as u64)),
                    None,
                ),
            ]),
            ExportOrigin::Query { .. } | ExportOrigin::Keys { .. } => None,
        }
    }

    /// The pattern of exported keys, and what the user must know about the file.
    pub fn keys_section(&self) -> Option<(String, [&'static str; 2])> {
        let ExportOrigin::Keys { pattern } = &self.origin else {
            return None;
        };
        let loss = match self.settings.format {
            ExportFormat::Csv
            | ExportFormat::Json
            | ExportFormat::SqlInsert
            | ExportFormat::Html => {
                tr("Bytes that are not text are written as 0x… or \\xHH, which the file does not mark.")
            }
            ExportFormat::Xlsx | ExportFormat::Xml => {
                tr("Bytes that are not text are written as 0x… or \\xHH, which the file does not mark. \
                 Control characters are left out.")
            }
            ExportFormat::Markdown => {
                tr("Bytes that are not text are written as 0x… or \\xHH, which the file does not mark. \
                 Line breaks become <br>.")
            }
            ExportFormat::Parquet => {
                tr("In a column with text, bytes that are not text are written as \\xHH, which the file \
                 does not mark.")
            }
        };
        let keys = tr("Every matching key of every type, in no order. Keys that expire during the \
                    export are left out. For a type that Manta cannot read, the value is only the \
                    name of the type.");
        Some((KvBytes(pattern.clone().into_bytes()).display(), [keys, loss]))
    }

    pub fn staged_hint(&self) -> Option<&'static str> {
        match &self.origin {
            ExportOrigin::Table { staged_edits, .. } if *staged_edits > 0 => {
                Some(tr("Staged edits are not included"))
            }
            _ => None,
        }
    }

    pub fn can_export(&self) -> Result<(), &'static str> {
        if self.settings.format == ExportFormat::SqlInsert && self.sql_table.trim().is_empty() {
            return Err(tr("Enter a table name"));
        }
        Ok(())
    }

    pub fn suggested_file_name(&self) -> String {
        let ext = match self.settings.format {
            ExportFormat::Csv => "csv",
            ExportFormat::Json => "json",
            ExportFormat::SqlInsert => "sql",
            ExportFormat::Xlsx => "xlsx",
            ExportFormat::Markdown => "md",
            ExportFormat::Html => "html",
            ExportFormat::Xml => "xml",
            ExportFormat::Parquet => "parquet",
        };
        let base = match &self.origin {
            ExportOrigin::Table { object, .. } => object.as_str(),
            ExportOrigin::Query { .. } => "query",
            ExportOrigin::Keys { .. } => "keys",
        };
        let base: String = base
            .chars()
            .map(|c| if "/\\:*?\"<>|".contains(c) { '_' } else { c })
            .collect();
        format!("{base}.{ext}")
    }

    /// What to stream from the driver; `None` when exporting the rows already loaded.
    pub fn source(&self) -> Option<ReadSource> {
        if self.rows == RowsChoice::Loaded {
            return None;
        }
        Some(match &self.origin {
            ExportOrigin::Table {
                qualified,
                filter,
                sort,
                ..
            } => ReadSource::Object {
                object: qualified.clone(),
                filter: filter.clone(),
                sort: sort.clone(),
            },
            ExportOrigin::Query { sql, .. } => ReadSource::Query(sql.clone()),
            ExportOrigin::Keys { pattern } => ReadSource::Object {
                object: pattern.clone(),
                filter: None,
                sort: Vec::new(),
            },
        })
    }

    pub fn writer(&self, ddl: Option<String>) -> RowWriter {
        match self.settings.format {
            ExportFormat::Csv => {
                if self.is_document_engine() {
                    RowWriter::Csv(CsvWriter::new_for_documents(self.settings.csv))
                } else {
                    RowWriter::Csv(CsvWriter::new(self.settings.csv))
                }
            }
            ExportFormat::Json => {
                let mut opts = self.settings.json;
                if self.is_document_engine() {
                    opts.unwrap_document_column = true;
                }
                RowWriter::Json(JsonWriter::new(opts))
            }
            ExportFormat::SqlInsert => {
                let table = match self.target() {
                    (Some(schema), name) => quote_qualified(self.engine, Some(schema), name),
                    (None, name) => quote_ident(self.engine, name),
                };
                // CREATE TABLE only for a table origin with the option on, whatever the caller passes.
                let ddl =
                    ddl.filter(|_| self.create_table_available() && self.settings.sql.create_table);
                RowWriter::Sql(SqlWriter::new(self.engine, table, self.settings.sql, ddl))
            }
            ExportFormat::Xlsx => RowWriter::Xlsx(XlsxWriter::new()),
            ExportFormat::Markdown => RowWriter::Markdown(MarkdownWriter),
            ExportFormat::Html => {
                let title = match &self.origin {
                    ExportOrigin::Table { object, .. } => object.clone(),
                    ExportOrigin::Query { .. } => "Query result".into(),
                    ExportOrigin::Keys { .. } => "Keys".into(),
                };
                RowWriter::Html(HtmlWriter::new(title))
            }
            ExportFormat::Xml => RowWriter::Xml(XmlWriter::new()),
            ExportFormat::Parquet => RowWriter::Parquet(ParquetWriter::new()),
        }
    }

    /// CREATE TABLE for the target table name, built from the source table's structure.
    pub fn create_table_ddl(&self, source: &ObjectSchema) -> String {
        let (schema, name) = self.target();
        let mut target = source.clone();
        target.schema = schema.map(Into::into);
        target.name = name.into();
        reconstruct_ddl(self.engine, &target)
    }

    /// The trimmed table name split on its first '.' into schema and name.
    fn target(&self) -> (Option<&str>, &str) {
        let t = self.sql_table.trim();
        match t.split_once('.') {
            Some((schema, name)) => (Some(schema), name),
            None => (None, t),
        }
    }

    pub fn create_table_available(&self) -> bool {
        matches!(self.origin, ExportOrigin::Table { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::writer::preview;
    use manta_core::driver::{ColumnInfo, ObjectSchema, Value};

    fn table(filter: Option<&str>, sort: Vec<SortSpec>, total: Option<u64>) -> ExportOrigin {
        ExportOrigin::Table {
            object: "orders".into(),
            qualified: "public.orders".into(),
            filter: filter.map(Into::into),
            sort,
            total,
            page_rows: 100,
            page_start: 0,
            staged_edits: 0,
        }
    }

    fn model(origin: ExportOrigin) -> ExportDialogModel {
        ExportDialogModel::new(origin, EngineKind::Postgres, ExportSettings::default())
    }

    fn query(truncated: bool) -> ExportOrigin {
        ExportOrigin::Query {
            sql: "SELECT 1".into(),
            shown_rows: 1000,
            truncated,
        }
    }

    #[test]
    fn table_rows_labels() {
        let sort = SortSpec {
            column: "created_at".into(),
            direction: SortDirection::Desc,
        };
        let m = model(table(Some("status = 'paid'"), vec![sort], Some(48213)));
        let [a, b] = m.rows_section().unwrap();
        assert_eq!(a.1, "All 48,213 matching rows");
        assert_eq!(
            a.2.as_deref(),
            Some("WHERE status = 'paid' · sorted by created_at ↓")
        );
        assert_eq!(b.1, "This page only");
        assert_eq!(b.2.as_deref(), Some("Rows 1–100"));

        let [a, _] = model(table(None, Vec::new(), None)).rows_section().unwrap();
        assert_eq!(a.1, "All matching rows");
        assert_eq!(a.2, None);
    }

    #[test]
    fn query_rows_only_when_truncated() {
        let [a, b] = model(query(true)).rows_section().unwrap();
        assert_eq!(a.1, "All rows");
        assert_eq!(
            a.2.as_deref(),
            Some("Runs the query again, read-only, without the 1000-row limit")
        );
        assert_eq!(b.1, "The 1,000 rows shown");
        assert!(model(query(false)).rows_section().is_none());
    }

    #[test]
    fn table_source_uses_applied_filter_not_box_text() {
        let sort = SortSpec {
            column: "id".into(),
            direction: SortDirection::Asc,
        };
        let m = model(table(Some("a = 1"), vec![sort.clone()], None));
        assert_eq!(
            m.source(),
            Some(ReadSource::Object {
                object: "public.orders".into(),
                filter: Some("a = 1".into()),
                sort: vec![sort],
            })
        );
    }

    #[test]
    fn query_source_is_bound_sql() {
        assert_eq!(
            model(query(true)).source(),
            Some(ReadSource::Query("SELECT 1".into()))
        );
    }

    #[test]
    fn loaded_has_no_source() {
        let mut m = model(query(true));
        m.rows = RowsChoice::Loaded;
        assert_eq!(m.source(), None);
    }

    #[test]
    fn sql_table_required_for_query() {
        let mut m = model(query(false));
        m.settings.format = ExportFormat::SqlInsert;
        assert_eq!(m.can_export(), Err("Enter a table name"));
        m.sql_table = "t".into();
        assert_eq!(m.can_export(), Ok(()));
    }

    #[test]
    fn staged_hint_shown_only_with_staged_edits() {
        let mut m = model(table(None, Vec::new(), None));
        assert_eq!(m.staged_hint(), None);
        if let ExportOrigin::Table { staged_edits, .. } = &mut m.origin {
            *staged_edits = 2;
        }
        assert_eq!(m.staged_hint(), Some("Staged edits are not included"));
    }

    fn keys(format: ExportFormat) -> ExportDialogModel {
        let settings = ExportSettings {
            format,
            ..ExportSettings::default()
        };
        let origin = ExportOrigin::Keys {
            pattern: "a\nb:*".into(),
        };
        ExportDialogModel::new(origin, EngineKind::Redis, settings)
    }

    #[test]
    fn keys_are_exported_by_pattern_alone() {
        let m = keys(ExportFormat::Csv);
        assert_eq!(m.title(), "Export keys");
        assert_eq!(m.suggested_file_name(), "keys.csv");
        assert!(m.rows_section().is_none(), "no count, sort or page");
        assert_eq!(
            m.source(),
            Some(ReadSource::Object {
                object: "a\nb:*".into(),
                filter: None,
                sort: Vec::new(),
            })
        );
        let (pattern, notes) = m.keys_section().unwrap();
        assert_eq!(pattern, r#""a\x0ab:*""#);
        assert!(notes[0].contains("expire") && notes[0].contains("cannot read"), "{notes:?}");
        assert!(model(query(false)).keys_section().is_none());
    }

    #[test]
    fn keys_have_no_sql_format() {
        let m = keys(ExportFormat::SqlInsert);
        assert_eq!(m.settings.format, ExportFormat::Json);
        assert!(!m.available_formats().contains(&ExportFormat::SqlInsert));
    }

    /// The value of a key can be text in one row and bytes in the next.
    #[test]
    fn every_key_format_writes_text_and_bytes() {
        let column = |name: &str, data_type: &str| ColumnInfo {
            name: name.into(),
            data_type: data_type.into(),
            ..Default::default()
        };
        let columns = [
            column("key", "string"),
            column("ttl", "integer"),
            column("value", "json"),
        ];
        let text = [
            Value::Text("tên \\x \u{1}\n".into()),
            Value::Int(-1),
            Value::Json(serde_json::json!({ "a": "\u{1}" })),
        ];
        let bytes = [
            Value::Bytes(vec![0xff, 0x00]),
            Value::Int(5),
            Value::Bytes(vec![0xfe]),
        ];
        // More rows than Parquet looks at to choose the type of a column.
        for (many, last) in [(&text, &bytes), (&bytes, &text)] {
            let mut rows = vec![many.to_vec(); 300];
            rows.push(last.to_vec());
            for format in keys(ExportFormat::Csv).available_formats() {
                let mut writer = keys(format).writer(None);
                let mut file = Vec::new();
                let written = writer
                    .begin(&mut file, &columns)
                    .and_then(|()| writer.rows(&mut file, &rows))
                    .and_then(|()| writer.finish(&mut file));
                assert!(written.is_ok(), "{format:?}: {written:?}");
            }
        }
    }

    #[test]
    fn suggested_names() {
        let mut m = model(table(None, Vec::new(), None));
        assert_eq!(m.suggested_file_name(), "orders.csv");
        m.settings.format = ExportFormat::Json;
        assert_eq!(m.suggested_file_name(), "orders.json");
        m.settings.format = ExportFormat::SqlInsert;
        assert_eq!(m.suggested_file_name(), "orders.sql");
        assert_eq!(model(query(false)).suggested_file_name(), "query.csv");
        let mut odd = model(table(None, Vec::new(), None));
        if let ExportOrigin::Table { object, .. } = &mut odd.origin {
            *object = "a/b\\c:d*e?f\"g<h>i|j".into();
        }
        assert_eq!(odd.suggested_file_name(), "a_b_c_d_e_f_g_h_i_j.csv");
    }

    fn insert_preview(engine: EngineKind, table: &str) -> String {
        let mut m = ExportDialogModel::new(query(false), engine, ExportSettings::default());
        m.settings.format = ExportFormat::SqlInsert;
        m.sql_table = table.into();
        let cols = vec![ColumnInfo {
            name: "id".into(),
            data_type: "int4".into(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }];
        preview(m.writer(None), &cols, &[vec![Value::Int(1)]])
    }

    #[test]
    fn sql_table_is_quoted_by_writer() {
        let out = insert_preview(EngineKind::Postgres, " public.orders ");
        assert!(out.contains("INSERT INTO \"public\".\"orders\" "), "{out}");
        let out = insert_preview(EngineKind::MySql, "orders");
        assert!(out.contains("INSERT INTO `orders` "), "{out}");
    }

    #[test]
    fn create_table_ddl_only_for_table_origin() {
        let cols = vec![ColumnInfo {
            name: "id".into(),
            data_type: "int4".into(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }];
        let rows = [vec![Value::Int(1)]];
        let ddl = || Some("CREATE TABLE t (id int4);".to_string());

        let mut q = model(query(false));
        q.settings.format = ExportFormat::SqlInsert;
        q.settings.sql.create_table = true;
        q.sql_table = "t".into();
        let out = preview(q.writer(ddl()), &cols, &rows);
        assert!(!out.contains("CREATE TABLE"), "{out}");

        let mut t = model(table(None, Vec::new(), None));
        t.settings.format = ExportFormat::SqlInsert;
        let out = preview(t.writer(ddl()), &cols, &rows);
        assert!(!out.contains("CREATE TABLE"), "option off: {out}");
        t.settings.sql.create_table = true;
        let out = preview(t.writer(ddl()), &cols, &rows);
        assert!(out.starts_with("CREATE TABLE t (id int4);"), "{out}");
    }

    #[test]
    fn postgres_table_names() {
        let m = model(table(None, Vec::new(), None));
        assert_eq!(m.title(), "Export orders");
        assert_eq!(m.suggested_file_name(), "orders.csv");
        assert!(matches!(
            m.source(),
            Some(ReadSource::Object { object, .. }) if object == "public.orders"
        ));
    }

    fn orders_schema() -> ObjectSchema {
        ObjectSchema {
            name: "orders".into(),
            schema: Some("public".into()),
            kind: "table".into(),
            columns: vec![ColumnInfo {
                name: "id".into(),
                data_type: "int4".into(),
                nullable: false,
                is_primary_key: true,
                default_value: None,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            }],
            indexes: vec![],
            foreign_keys: vec![],
        }
    }

    #[test]
    fn create_table_ddl_targets_typed_name() {
        let mut m = model(table(None, Vec::new(), None));
        m.sql_table = " orders_copy ".into();
        let ddl = m.create_table_ddl(&orders_schema());
        assert!(ddl.starts_with("CREATE TABLE \"orders_copy\" ("), "{ddl}");
        assert!(!ddl.contains("\"orders\""), "{ddl}");
        m.sql_table = "archive.orders_copy".into();
        let ddl = m.create_table_ddl(&orders_schema());
        assert!(
            ddl.starts_with("CREATE TABLE \"archive\".\"orders_copy\" ("),
            "{ddl}"
        );
    }

    #[test]
    fn progress_labels() {
        assert_eq!(progress_label(12_000, Some(48_213)), "12,000 / 48,213");
        assert_eq!(progress_label(12_000, None), "12,000 rows");
    }

    #[test]
    fn size_labels() {
        assert_eq!(size_label(6_200_000), "6.2 MB");
        assert_eq!(size_label(900), "900 B");
    }

    #[test]
    fn size_label_moves_up_a_unit_instead_of_reading_1000() {
        assert_eq!(size_label(999), "999 B");
        assert_eq!(size_label(1_000), "1.0 KB");
        assert_eq!(size_label(999_949), "999.9 KB");
        assert_eq!(size_label(999_950), "1.0 MB");
        assert_eq!(size_label(999_950_000), "1.0 GB");
        assert_eq!(size_label(2_500_000_000), "2.5 GB");
    }

    #[test]
    fn failure_copy() {
        assert_eq!(
            failure_text(Some(31_500), "No space left on device."),
            (
                "Export failed after 31,500 rows".to_string(),
                "No space left on device. The partial file was removed.".to_string()
            )
        );
        assert_eq!(
            failure_text(Some(1), "boom").0,
            "Export failed after 1 row".to_string()
        );
        // Nothing written: no row count and no partial file to speak of.
        let nothing = (
            "Export failed".to_string(),
            "Permission denied (os error 13).".to_string(),
        );
        assert_eq!(
            failure_text(Some(0), "Permission denied (os error 13)"),
            nothing
        );
        assert_eq!(
            failure_text(None, "Permission denied (os error 13)"),
            nothing
        );
    }

    #[test]
    fn rows_words() {
        assert_eq!(rows_word(1), "1 row");
        assert_eq!(rows_word(48_213), "48,213 rows");
    }

    #[test]
    fn title_and_create_table() {
        assert_eq!(model(table(None, Vec::new(), None)).title(), "Export orders");
        assert_eq!(model(query(false)).title(), "Export query result");
        assert!(model(table(None, Vec::new(), None)).create_table_available());
        assert!(!model(query(false)).create_table_available());
    }
    #[test]
    fn retry_takes_the_current_origin_and_keeps_the_choices() {
        let mut failed = model(table(Some("bad filter"), Vec::new(), Some(10)));
        failed.settings.format = ExportFormat::SqlInsert;
        failed.settings.sql.rows_per_insert = 1;
        failed.rows = RowsChoice::Loaded;
        failed.sql_table = "orders_copy".into();
        let r = ExportDialogModel::retry_from(&failed, table(Some("a = 1"), Vec::new(), Some(3)));
        assert_eq!(r.origin, table(Some("a = 1"), Vec::new(), Some(3)));
        assert_eq!(r.settings, failed.settings);
        assert_eq!(r.rows, RowsChoice::Loaded);
        assert_eq!(r.sql_table, "orders_copy");
        assert_eq!(r.engine, EngineKind::Postgres);
        assert_eq!(r.source(), None);
        let mut all = failed.clone();
        all.rows = RowsChoice::All;
        let r = ExportDialogModel::retry_from(&all, table(Some("a = 1"), Vec::new(), Some(3)));
        assert!(matches!(
            r.source(),
            Some(ReadSource::Object { filter: Some(f), .. }) if f == "a = 1"
        ));
    }

    #[test]
    fn retry_keeps_rows_only_where_there_is_a_choice() {
        let mut failed = model(query(true));
        failed.rows = RowsChoice::Loaded;
        let mut new_sql = query(true);
        if let ExportOrigin::Query { sql, .. } = &mut new_sql {
            *sql = "SELECT 2".into();
        }
        let r = ExportDialogModel::retry_from(&failed, new_sql.clone());
        assert_eq!(r.rows, RowsChoice::Loaded);
        assert_eq!(r.origin, new_sql);
        // No Rows choice was made on an untruncated result: the new one starts at All.
        let r = ExportDialogModel::retry_from(&model(query(false)), query(true));
        assert_eq!(r.rows, RowsChoice::All);
    }
    #[test]
    fn untruncated_query_writes_the_rows_shown() {
        let m = model(query(false));
        assert!(m.rows_section().is_none());
        assert_eq!(m.rows, RowsChoice::Loaded);
        // Nothing to run again: the file holds exactly what the user saw.
        assert_eq!(m.source(), None);
        assert_eq!(model(query(true)).rows, RowsChoice::All);
        assert_eq!(model(table(None, Vec::new(), None)).rows, RowsChoice::All);
    }

    #[test]
    fn document_export_dialog_hides_sql_sets_unwrap_and_shows_csv_notice() {
        let mut settings = ExportSettings::default();
        settings.format = ExportFormat::SqlInsert;
        let mut m = ExportDialogModel::new(
            table(None, Vec::new(), Some(10)),
            EngineKind::MongoDb,
            settings,
        );
        assert!(m.is_document_engine());
        assert!(!m.is_sql_engine());
        assert!(!m.available_formats().contains(&ExportFormat::SqlInsert));
        // Remembered SqlInsert from a SQL tab falls back to Json on Document engines.
        assert_eq!(m.settings.format, ExportFormat::Json);
        assert!(m.settings.json.unwrap_document_column);
        assert!(m.csv_document_notice().is_none());

        m.settings.format = ExportFormat::Csv;
        assert!(m.csv_document_notice().is_some());
    }
}
