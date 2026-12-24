//! Microsoft SQL Server (MSSQL) driver backed by `tiberius` (TDS 7.3+ over rustls),
//! with optional SSH tunnel.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::TryStreamExt;
use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, ColumnInfo, DataModel, DriverAdapter, DriverCapabilities, ForeignKeyInfo, IndexInfo,
    ObjectSchema, PageRequest, QueryResult, RowMutation, SchemaSummary, Value,
};
use manta_core::{MantaError, Result};
use tiberius::{AuthMethod, Client, ColumnData, Config, EncryptionLevel, Row};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use crate::sql_util::{build_page_sql_in, quote_ident, quote_qualified};
use crate::ssh::{ActiveTunnel, SshTunnelManager};

const DEFAULT_MSSQL_PORT: u16 = 1433;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Async SQL Server adapter using a serialized `tiberius` TDS client.
pub struct MsSqlDriver {
    client: Mutex<Client<Compat<TcpStream>>>,
    default_database: String,
    _tunnel: Option<ActiveTunnel>,
}

fn build_tds_config(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    connect_host: &str,
    connect_port: u16,
) -> Config {
    let mut tcfg = Config::new();
    tcfg.host(connect_host);
    tcfg.port(connect_port);
    if let Some(db) = cfg
        .default_database
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
    {
        tcfg.database(db);
    }
    let user = cfg.username.as_deref().unwrap_or("");
    let pass = secrets.password.as_deref().unwrap_or("");
    tcfg.authentication(AuthMethod::sql_server(user, pass));

    if cfg.tls.enabled {
        tcfg.encryption(EncryptionLevel::Required);
        if cfg.tls.danger_accept_invalid_certs {
            tcfg.trust_cert();
        }
    } else {
        tcfg.encryption(EncryptionLevel::NotSupported);
    }
    tcfg
}

fn mssql_err(e: tiberius::error::Error) -> MantaError {
    let msg = e.to_string();
    let lower = msg.to_ascii_lowercase();
    if lower.contains("login failed") || lower.contains("authentication") {
        MantaError::Auth(msg)
    } else if matches!(e, tiberius::error::Error::Io { .. }) {
        MantaError::Connection(msg)
    } else {
        MantaError::Driver(msg)
    }
}

fn split_schema_object(raw: &str) -> (Option<&str>, &str) {
    match raw.split_once('.') {
        Some((s, n)) if !s.is_empty() && !n.is_empty() => (Some(s), n),
        _ => (None, raw),
    }
}

fn sql_string_literal(s: &str) -> String {
    format!("N'{}'", s.replace('\'', "''"))
}

fn value_to_mssql_literal(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Bool(b) => if *b { "1" } else { "0" }.into(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => {
            if f.is_finite() {
                f.to_string()
            } else {
                "NULL".into()
            }
        }
        Value::Text(s) => sql_string_literal(s),
        Value::Bytes(b) => {
            let mut hex = String::with_capacity(b.len() * 2 + 2);
            hex.push_str("0x");
            for byte in b {
                hex.push_str(&format!("{byte:02x}"));
            }
            hex
        }
        Value::Json(j) => sql_string_literal(&j.to_string()),
    }
}

/// Renders a temporal value the way the other drivers do (`1980-01-02 01:00:00`),
/// not as tiberius' internal day/increment counters.
fn temporal_to_value(data: &ColumnData<'static>) -> Value {
    use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime};
    use tiberius::FromSql;

    let text = match data {
        ColumnData::Date(_) => NaiveDate::from_sql(data)
            .ok()
            .flatten()
            .map(|d| d.format("%Y-%m-%d").to_string()),
        ColumnData::Time(_) => NaiveTime::from_sql(data)
            .ok()
            .flatten()
            .map(|t| t.format("%H:%M:%S%.f").to_string()),
        ColumnData::DateTimeOffset(_) => DateTime::<FixedOffset>::from_sql(data)
            .ok()
            .flatten()
            .map(|t| t.format("%Y-%m-%d %H:%M:%S%.f %:z").to_string()),
        _ => NaiveDateTime::from_sql(data)
            .ok()
            .flatten()
            .map(|t| t.format("%Y-%m-%d %H:%M:%S%.f").to_string()),
    };
    text.map_or_else(|| Value::Text(format!("{data:?}")), Value::Text)
}

fn column_data_to_value(data: ColumnData<'static>) -> Value {
    match data {
        ColumnData::U8(Some(v)) => Value::Int(i64::from(v)),
        ColumnData::I16(Some(v)) => Value::Int(i64::from(v)),
        ColumnData::I32(Some(v)) => Value::Int(i64::from(v)),
        ColumnData::I64(Some(v)) => Value::Int(v),
        ColumnData::F32(Some(v)) => Value::Float(f64::from(v)),
        ColumnData::F64(Some(v)) => Value::Float(v),
        ColumnData::Bit(Some(b)) => Value::Bool(b),
        ColumnData::String(Some(s)) => Value::Text(s.into_owned()),
        ColumnData::Binary(Some(b)) => Value::Bytes(b.into_owned()),
        ColumnData::Guid(Some(u)) => Value::Text(u.to_string()),
        ColumnData::Numeric(Some(n)) => Value::Text(n.to_string()),
        ColumnData::Xml(Some(x)) => Value::Text(x.into_owned().into_string()),
        ColumnData::DateTime(Some(_))
        | ColumnData::SmallDateTime(Some(_))
        | ColumnData::DateTime2(Some(_))
        | ColumnData::DateTimeOffset(Some(_))
        | ColumnData::Date(Some(_))
        | ColumnData::Time(Some(_)) => temporal_to_value(&data),
        _ => Value::Null,
    }
}

fn row_to_values(row: Row) -> Vec<Value> {
    row.into_iter().map(column_data_to_value).collect()
}

impl MsSqlDriver {
    /// Connects to SQL Server over TCP (optionally via SSH tunnel) and runs `SELECT 1`.
    pub async fn connect(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
    ) -> Result<Self> {
        let host = cfg
            .host
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .unwrap_or("127.0.0.1")
            .to_string();
        let port = cfg.port.unwrap_or(DEFAULT_MSSQL_PORT);
        let tunnel = ssh.open_for_connection(cfg, secrets, &host, port).await?;
        let (connect_host, connect_port) = match &tunnel {
            Some(t) => ("127.0.0.1".to_string(), t.local_port()),
            None => (host, port),
        };
        let tcfg = build_tds_config(cfg, secrets, &connect_host, connect_port);
        let addr = format!("{connect_host}:{connect_port}");
        let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(&addr))
            .await
            .map_err(|_| MantaError::Connection(format!("SQL Server connect timed out: {addr}")))?
            .map_err(|e| MantaError::Connection(format!("SQL Server connect failed ({addr}): {e}")))?;
        let _ = tcp.set_nodelay(true);

        let mut client = Client::connect(tcfg, tcp.compat_write())
            .await
            .map_err(mssql_err)?;
        client
            .simple_query("SELECT 1")
            .await
            .map_err(mssql_err)?
            .into_first_result()
            .await
            .map_err(mssql_err)?;

        let default_database = cfg
            .default_database
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .unwrap_or("master")
            .to_string();

        Ok(Self {
            client: Mutex::new(client),
            default_database,
            _tunnel: tunnel,
        })
    }

    async fn use_database(
        client: &mut Client<Compat<TcpStream>>,
        database: &str,
    ) -> Result<()> {
        let db = database.trim();
        if db.is_empty() {
            return Ok(());
        }
        let sql = format!("USE {}", quote_ident(EngineKind::MsSql, db));
        client
            .simple_query(sql)
            .await
            .map_err(mssql_err)?
            .into_results()
            .await
            .map_err(mssql_err)?;
        Ok(())
    }

    async fn run_select(
        client: &mut Client<Compat<TcpStream>>,
        sql: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        let start = Instant::now();
        let mut stream = client.simple_query(sql).await.map_err(mssql_err)?;
        let mut columns: Vec<ColumnInfo> = Vec::new();
        let mut rows: Vec<Vec<Value>> = Vec::new();
        let mut truncated = false;

        while let Some(item) = stream.try_next().await.map_err(mssql_err)? {
            match item {
                tiberius::QueryItem::Metadata(meta) => {
                    if columns.is_empty() {
                        columns = meta
                            .columns()
                            .iter()
                            .map(|c| ColumnInfo {
                                name: c.name().to_string(),
                                data_type: format!("{:?}", c.column_type()),
                                nullable: true,
                                ..Default::default()
                            })
                            .collect();
                    }
                }
                tiberius::QueryItem::Row(row) => {
                    if let Some(cap) = limit
                        && rows.len() >= cap
                    {
                        truncated = true;
                        continue;
                    }
                    rows.push(row_to_values(row));
                }
            }
        }

        Ok(QueryResult {
            columns,
            rows,
            rows_affected: 0,
            execution_time_ms: start.elapsed().as_millis() as u64,
            truncated,
            total_count: None,
            row_ids: Vec::new(),
        })
    }

    fn build_where_literal(predicate: &[(String, Value)]) -> Result<String> {
        if predicate.is_empty() {
            return Err(MantaError::QueryRejected(
                "row mutation without a primary key predicate is not allowed".into(),
            ));
        }
        let parts: Vec<String> = predicate
            .iter()
            .map(|(col, val)| {
                let c = quote_ident(EngineKind::MsSql, col);
                if matches!(val, Value::Null) {
                    format!("{c} IS NULL")
                } else {
                    format!("{c} = {}", value_to_mssql_literal(val))
                }
            })
            .collect();
        Ok(parts.join(" AND "))
    }
}

#[async_trait]
impl DriverAdapter for MsSqlDriver {
    fn engine(&self) -> EngineKind {
        EngineKind::MsSql
    }

    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            data_model: DataModel::Tabular,
            supports_schemas: true,
            supports_transactions: true,
            supports_explain: true,
            supports_cancel: false,
            supports_inline_edit: true,
            supports_pagination: true,
        }
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        let mut client = self.client.lock().await;
        let res = Self::run_select(
            &mut client,
            "SELECT name FROM sys.databases WHERE state = 0 ORDER BY name",
            None,
        )
        .await?;
        Ok(res
            .rows
            .into_iter()
            .filter_map(|mut r| r.pop().map(|v| v.to_string()))
            .collect())
    }

    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        let mut client = self.client.lock().await;
        let db = if database.trim().is_empty() {
            self.default_database.as_str()
        } else {
            database
        };
        Self::use_database(&mut client, db).await?;

        let (filter_schema, filter_table) = match object {
            Some(obj) => {
                let (s, t) = split_schema_object(obj);
                (s.map(str::to_string), Some(t.to_string()))
            }
            None => (None, None),
        };

        let mut table_where = String::from("1 = 1");
        if let Some(ref s) = filter_schema {
            table_where.push_str(&format!(" AND TABLE_SCHEMA = {}", sql_string_literal(s)));
        }
        if let Some(ref t) = filter_table {
            table_where.push_str(&format!(" AND TABLE_NAME = {}", sql_string_literal(t)));
        }

        let tables = Self::run_select(
            &mut client,
            &format!(
                "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE \
                 FROM INFORMATION_SCHEMA.TABLES WHERE {table_where} \
                 ORDER BY TABLE_SCHEMA, TABLE_NAME"
            ),
            None,
        )
        .await?;

        let cols = Self::run_select(
            &mut client,
            &format!(
                "SELECT c.TABLE_SCHEMA, c.TABLE_NAME, c.COLUMN_NAME, c.DATA_TYPE, \
                        c.IS_NULLABLE, c.COLUMN_DEFAULT, \
                        COLUMNPROPERTY(OBJECT_ID(QUOTENAME(c.TABLE_SCHEMA) + '.' + QUOTENAME(c.TABLE_NAME)), c.COLUMN_NAME, 'IsIdentity') AS is_ident \
                 FROM INFORMATION_SCHEMA.COLUMNS c WHERE {table_where} \
                 ORDER BY c.TABLE_SCHEMA, c.TABLE_NAME, c.ORDINAL_POSITION"
            ),
            None,
        )
        .await?;

        let pks = Self::run_select(
            &mut client,
            "SELECT k.TABLE_SCHEMA, k.TABLE_NAME, k.COLUMN_NAME \
             FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS tc \
             JOIN INFORMATION_SCHEMA.KEY_COLUMN_USAGE k \
               ON tc.CONSTRAINT_NAME = k.CONSTRAINT_NAME AND tc.TABLE_SCHEMA = k.TABLE_SCHEMA \
             WHERE tc.CONSTRAINT_TYPE = 'PRIMARY KEY'",
            None,
        )
        .await
        .unwrap_or_default();

        let mut pk_set: std::collections::HashSet<(String, String, String)> =
            std::collections::HashSet::new();
        for r in pks.rows {
            if r.len() >= 3 {
                pk_set.insert((r[0].to_string(), r[1].to_string(), r[2].to_string()));
            }
        }

        let mut cols_by_table: HashMap<(String, String), Vec<ColumnInfo>> = HashMap::new();
        for r in cols.rows {
            if r.len() < 7 {
                continue;
            }
            let schema = r[0].to_string();
            let table = r[1].to_string();
            let name = r[2].to_string();
            let data_type = r[3].to_string();
            let nullable = r[4].to_string().eq_ignore_ascii_case("YES");
            let default_value = match &r[5] {
                Value::Null => None,
                v => Some(v.to_string()),
            };
            let is_auto = matches!(r[6], Value::Int(1));
            let is_primary_key = pk_set.contains(&(schema.clone(), table.clone(), name.clone()));
            cols_by_table
                .entry((schema, table))
                .or_default()
                .push(ColumnInfo {
                    name,
                    data_type,
                    nullable,
                    is_primary_key,
                    default_value,
                    is_auto_generated: is_auto,
                    ..Default::default()
                });
        }

        // Indexes & FKs (best-effort)
        let idx_rows = Self::run_select(
            &mut client,
            "SELECT s.name, t.name, i.name, i.is_unique, i.is_primary_key, c.name \
             FROM sys.indexes i \
             JOIN sys.tables t ON i.object_id = t.object_id \
             JOIN sys.schemas s ON t.schema_id = s.schema_id \
             JOIN sys.index_columns ic ON i.object_id = ic.object_id AND i.index_id = ic.index_id \
             JOIN sys.columns c ON ic.object_id = c.object_id AND ic.column_id = c.column_id \
             WHERE i.name IS NOT NULL \
             ORDER BY s.name, t.name, i.name, ic.key_ordinal",
            None,
        )
        .await
        .unwrap_or_default();

        let mut idx_map: HashMap<(String, String, String), IndexInfo> = HashMap::new();
        for r in idx_rows.rows {
            if r.len() < 6 {
                continue;
            }
            let key = (r[0].to_string(), r[1].to_string(), r[2].to_string());
            let entry = idx_map.entry(key).or_insert_with(|| IndexInfo {
                name: r[2].to_string(),
                columns: Vec::new(),
                is_unique: matches!(r[3], Value::Bool(true) | Value::Int(1)),
                is_primary: matches!(r[4], Value::Bool(true) | Value::Int(1)),
                constraint_name: None,
                is_immutable: false,
                ..Default::default()
            });
            entry.columns.push(r[5].to_string());
        }
        let mut idx_by_table: HashMap<(String, String), Vec<IndexInfo>> = HashMap::new();
        for ((s, t, _), idx) in idx_map {
            idx_by_table.entry((s, t)).or_default().push(idx);
        }

        let fk_rows = Self::run_select(
            &mut client,
            "SELECT ps.name, pt.name, fk.name, pc.name, rs.name, rt.name, rc.name \
             FROM sys.foreign_keys fk \
             JOIN sys.foreign_key_columns fkc ON fk.object_id = fkc.constraint_object_id \
             JOIN sys.tables pt ON fkc.parent_object_id = pt.object_id \
             JOIN sys.schemas ps ON pt.schema_id = ps.schema_id \
             JOIN sys.columns pc ON fkc.parent_object_id = pc.object_id AND fkc.parent_column_id = pc.column_id \
             JOIN sys.tables rt ON fkc.referenced_object_id = rt.object_id \
             JOIN sys.schemas rs ON rt.schema_id = rs.schema_id \
             JOIN sys.columns rc ON fkc.referenced_object_id = rc.object_id AND fkc.referenced_column_id = rc.column_id \
             ORDER BY ps.name, pt.name, fk.name, fkc.constraint_column_id",
            None,
        )
        .await
        .unwrap_or_default();

        let mut fk_map: HashMap<(String, String, String), ForeignKeyInfo> = HashMap::new();
        for r in fk_rows.rows {
            if r.len() < 7 {
                continue;
            }
            let fk_name = r[2].to_string();
            let key = (r[0].to_string(), r[1].to_string(), fk_name.clone());
            let ref_table = format!("{}.{}", r[4], r[5]);
            let entry = fk_map.entry(key).or_insert_with(|| ForeignKeyInfo {
                name: Some(fk_name),
                columns: Vec::new(),
                referenced_table: ref_table,
                referenced_columns: Vec::new(),
                referenced_database: None,
                on_delete: None,
                on_update: None,
            });
            entry.columns.push(r[3].to_string());
            entry.referenced_columns.push(r[6].to_string());
        }
        let mut fk_by_table: HashMap<(String, String), Vec<ForeignKeyInfo>> = HashMap::new();
        for ((s, t, _), fk) in fk_map {
            fk_by_table.entry((s, t)).or_default().push(fk);
        }

        let mut objects = Vec::with_capacity(tables.rows.len());
        for r in tables.rows {
            if r.len() < 3 {
                continue;
            }
            let schema = r[0].to_string();
            let name = r[1].to_string();
            let kind = if r[2].to_string().to_ascii_uppercase().contains("VIEW") {
                "view".to_string()
            } else {
                "table".to_string()
            };
            let key = (schema.clone(), name.clone());
            objects.push(ObjectSchema {
                name,
                schema: Some(schema),
                kind,
                columns: cols_by_table.remove(&key).unwrap_or_default(),
                indexes: idx_by_table.remove(&key).unwrap_or_default(),
                foreign_keys: fk_by_table.remove(&key).unwrap_or_default(),
            });
        }

        Ok(SchemaSummary {
            database: db.to_string(),
            objects,
        })
    }

    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult> {
        let mut client = self.client.lock().await;
        Self::use_database(&mut client, database).await?;
        let (schema, table) = split_schema_object(&req.object);
        let req_obj = PageRequest {
            object: table.to_string(),
            ..req
        };
        let (page_sql, count_sql) = build_page_sql_in(EngineKind::MsSql, schema, &req_obj);
        let mut page = Self::run_select(&mut client, &page_sql, None).await?;
        if let Ok(cnt) = Self::run_select(&mut client, &count_sql, None).await
            && let Some(Value::Int(n)) = cnt.rows.first().and_then(|r| r.first())
            && *n >= 0
        {
            page.total_count = Some(*n as u64);
        }
        Ok(page)
    }

    async fn execute_read(
        &self,
        database: &str,
        query: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        let mut client = self.client.lock().await;
        Self::use_database(&mut client, database).await?;
        // SQL Server has no read-only transaction: run inside one and always roll back, so a
        // write the classifier missed is undone. Weaker than PG/MySQL: a batch with its own
        // COMMIT escapes, so classification stays the primary guard.
        client
            .simple_query("BEGIN TRANSACTION")
            .await
            .map_err(mssql_err)?
            .into_results()
            .await
            .map_err(mssql_err)?;
        let result = Self::run_select(&mut client, query, limit).await;
        let rollback = match client
            .simple_query("IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION")
            .await
        {
            Ok(stream) => stream.into_results().await.map(|_| ()),
            Err(e) => Err(e),
        };
        let result = result?;
        rollback.map_err(mssql_err)?;
        Ok(result)
    }

    async fn execute_write(&self, database: &str, statement: &str) -> Result<QueryResult> {
        let mut client = self.client.lock().await;
        Self::use_database(&mut client, database).await?;
        let start = Instant::now();
        let res = client
            .execute(statement, &[])
            .await
            .map_err(mssql_err)?;
        let affected = res.total();
        Ok(QueryResult {
            rows_affected: affected,
            execution_time_ms: start.elapsed().as_millis() as u64,
            ..Default::default()
        })
    }

    async fn apply_edits(&self, database: &str, table: &str, edits: &[CellEdit]) -> Result<u64> {
        let mutations: Vec<RowMutation> = edits.iter().cloned().map(RowMutation::Update).collect();
        self.apply_mutations(database, table, &mutations).await
    }

    async fn apply_mutations(
        &self,
        database: &str,
        table: &str,
        mutations: &[RowMutation],
    ) -> Result<u64> {
        if mutations.is_empty() {
            return Ok(0);
        }
        let (schema, tbl) = split_schema_object(table);
        let target = quote_qualified(EngineKind::MsSql, schema, tbl);
        let mut client = self.client.lock().await;
        Self::use_database(&mut client, database).await?;

        client
            .simple_query("BEGIN TRANSACTION")
            .await
            .map_err(mssql_err)?
            .into_results()
            .await
            .map_err(mssql_err)?;

        let mut total = 0u64;
        for m in mutations {
            let sql = match m {
                RowMutation::Update(edit) => {
                    let mut sets = vec![format!(
                        "{} = {}",
                        quote_ident(EngineKind::MsSql, &edit.column),
                        value_to_mssql_literal(&edit.new_value)
                    )];
                    for (col, val) in &edit.extra_sets {
                        sets.push(format!(
                            "{} = {}",
                            quote_ident(EngineKind::MsSql, col),
                            value_to_mssql_literal(val)
                        ));
                    }
                    let wh = Self::build_where_literal(&edit.primary_key)?;
                    format!("UPDATE {target} SET {} WHERE {wh}", sets.join(", "))
                }
                RowMutation::Insert(ins) => {
                    if ins.values.is_empty() {
                        format!("INSERT INTO {target} DEFAULT VALUES")
                    } else {
                        let cols: Vec<String> = ins
                            .values
                            .iter()
                            .map(|(c, _)| quote_ident(EngineKind::MsSql, c))
                            .collect();
                        let vals: Vec<String> = ins
                            .values
                            .iter()
                            .map(|(_, v)| value_to_mssql_literal(v))
                            .collect();
                        format!(
                            "INSERT INTO {target} ({}) VALUES ({})",
                            cols.join(", "),
                            vals.join(", ")
                        )
                    }
                }
                RowMutation::Delete(del) => {
                    let wh = Self::build_where_literal(&del.primary_key)?;
                    format!("DELETE FROM {target} WHERE {wh}")
                }
            };

            match client.execute(sql, &[]).await {
                Ok(res) => total += res.total(),
                Err(e) => {
                    let _ = client.simple_query("ROLLBACK TRANSACTION").await;
                    return Err(mssql_err(e));
                }
            }
        }

        client
            .simple_query("COMMIT TRANSACTION")
            .await
            .map_err(mssql_err)?
            .into_results()
            .await
            .map_err(mssql_err)?;
        Ok(total)
    }

    async fn close(&self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::driver::{SortDirection, SortSpec};

    #[test]
    fn mssql_paging_and_quoting_use_tsql_syntax() {
        let (page, count) = build_page_sql_in(
            EngineKind::MsSql,
            Some("dbo"),
            &PageRequest {
                object: "Order]Items".into(),
                limit: 25,
                offset: 50,
                sort: vec![],
                filter: Some("total > 10".into()),
                include_row_id: false,
                ..Default::default()
            },
        );
        assert_eq!(
            page,
            "SELECT * FROM [dbo].[Order]]Items] WHERE (total > 10) ORDER BY (SELECT NULL) OFFSET 50 ROWS FETCH NEXT 25 ROWS ONLY"
        );
        assert_eq!(
            count,
            "SELECT COUNT(*) FROM [dbo].[Order]]Items] WHERE (total > 10)"
        );

        let (sorted, _) = build_page_sql_in(
            EngineKind::MsSql,
            Some("dbo"),
            &PageRequest {
                object: "users".into(),
                limit: 10,
                offset: 0,
                sort: vec![SortSpec {
                    column: "id".into(),
                    direction: SortDirection::Desc,
                }],
                filter: None,
                include_row_id: false,
                ..Default::default()
            },
        );
        assert_eq!(
            sorted,
            "SELECT * FROM [dbo].[users] ORDER BY [id] DESC OFFSET 0 ROWS FETCH NEXT 10 ROWS ONLY"
        );
    }

    #[test]
    fn mssql_value_literal_and_column_mapping() {
        assert_eq!(value_to_mssql_literal(&Value::Text("O'Brien".into())), "N'O''Brien'");
        assert_eq!(value_to_mssql_literal(&Value::Bytes(vec![0xde, 0xad])), "0xdead");
        assert_eq!(column_data_to_value(ColumnData::I32(Some(42))), Value::Int(42));
        assert_eq!(column_data_to_value(ColumnData::Bit(Some(true))), Value::Bool(true));
        assert_eq!(column_data_to_value(ColumnData::String(None)), Value::Null);
    }

    #[test]
    fn mssql_temporal_columns_render_as_readable_text() {
        use chrono::{FixedOffset, NaiveDate, TimeZone};
        use tiberius::IntoSql;

        let date = NaiveDate::from_ymd_opt(1980, 1, 2).unwrap();
        let dt = date.and_hms_opt(1, 0, 0).unwrap();
        let dt_frac = date.and_hms_milli_opt(13, 37, 42, 250).unwrap();
        let time = chrono::NaiveTime::from_hms_opt(13, 37, 42).unwrap();
        let dto = FixedOffset::east_opt(7 * 3600)
            .unwrap()
            .from_local_datetime(&dt)
            .unwrap();

        let text = |cd: ColumnData<'static>| column_data_to_value(cd);
        assert_eq!(text(date.into_sql()), Value::Text("1980-01-02".into()));
        assert_eq!(
            text(dt.into_sql()),
            Value::Text("1980-01-02 01:00:00".into())
        );
        assert_eq!(
            text(dt_frac.into_sql()),
            Value::Text("1980-01-02 13:37:42.250".into())
        );
        assert_eq!(text(time.into_sql()), Value::Text("13:37:42".into()));
        assert_eq!(
            text(dto.into_sql()),
            Value::Text("1980-01-02 01:00:00 +07:00".into())
        );
    }
}
