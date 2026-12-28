//! Driver for Redis, Valkey, KeyDB and Dragonfly on the `redis` crate, over TCP/TLS with optional SSH tunnel.
//!
//! Exposes `DataModel::KeyValue` through `DriverAdapter`:
//! - `list_databases`: `db0`..`dbN` (from `CONFIG GET databases`, fallback `db0..db15`).
//! - `get_schema`: scans up to 5,000 keys and groups them into `*` (all keys) plus the 64 largest
//!   `prefix:*` keyspaces. The connection can set another separator than `:`.
//! - `fetch_page`: `SCAN` with glob/prefix filter + `TYPE` + `PTTL` + values of `string`, `hash`,
//!   `list`, `set`, `zset`, with at most 200 items per collection.
//! - `kv_scan` / `kv_read`: pages of keys and of one value. `stream_read`: all keys, whole values.
//! - `execute_read` / `execute_write`: Redis CLI command execution with strict read-only
//!   allowlist on `execute_read`.
//! - `kv_apply`: checked changes to single items of one key. `kv_delete`, `kv_dump`, `kv_restore`:
//!   whole keys.
//! - `apply_edits` / `apply_mutations`: string values, TTLs, new keys and deleted keys from the grid.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use ::redis::{ServerError, Value as Reply, cmd, from_redis_value_ref};
use async_trait::async_trait;
use manta_core::classifier::redis::{parse_cli_args, session_block_reason};
use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, ColumnInfo, DataModel, DriverAdapter, DriverCapabilities, ObjectSchema, PageRequest,
    QueryResult, ReadBatch, ReadSource, RowMutation, SchemaSummary, SortDirection, Value,
};
use manta_core::keyvalue::{
    KvApplyOutcome, KvBytes, KvCapabilities, KvDumpEntry, KvKeyChange, KvKeyInfo, KvReadRequest,
    KvRestoreOutcome, KvScanPage, KvScanRequest, KvTopology, KvValuePage, missing_key,
    server_identity,
};
use manta_core::{MantaError, Result};
use tokio::sync::mpsc::Sender;

use crate::ssh::SshTunnelManager;

mod apply;
mod cluster;
mod connect;
#[cfg(test)]
mod mock;
mod reply;
mod scan;

use cluster::Pool;
use connect::{Connector, Process, hide_password, redis_error};
use reply::info_rows;
use scan::{MAX_RESTARTS, VALUE_BATCH, scan_broken, parse};

const SCAN_LIMIT: usize = 2_000;
/// What `kv_capabilities` asks for. Only KeyDB knows the last one.
const PROBED_COMMANDS: [&str; 7] =
    ["ACL", "HPTTL", "JSON.GET", "MEMORY", "HTTL", "KEYDB.CRON", "BGREWRITEAOF"];
const SCHEMA_KEYS: usize = 5_000;
const COLLECTION_ITEM_CAP: usize = 200;

pub use connect::resolve_primary;
pub use manta_core::keyvalue::parse_db_index;

/// Tokenizes a single Redis CLI command line respecting `'...'`, `"..."`, and backslash escapes.
pub fn parse_cli_tokens(input: &str) -> Result<Vec<String>> {
    manta_core::classifier::redis::parse_cli_tokens(input)
}

/// Strict allowlist of side-effect-free Redis commands permitted on `ReadOnly` connections.
pub fn is_read_only_redis_command(tokens: &[String]) -> bool {
    manta_core::classifier::redis::is_read_only_redis_tokens(tokens)
}

fn db_index(name: &str) -> Result<u32> {
    parse_db_index(name).map_err(MantaError::QueryRejected)
}

/// Async adapter for Redis and the servers that speak its protocol.
pub struct RedisDriver {
    engine: EngineKind,
    pool: Pool,
    default_db: u32,
    topology: KvTopology,
    key_separator: String,
    /// With the server process that they belong to: after an upgrade, or at a new primary, another
    /// one answers.
    capabilities: tokio::sync::Mutex<Option<(Process, KvCapabilities)>>,
}

impl RedisDriver {
    /// Connects to Redis over TCP (optionally TLS and/or SSH tunnel), authenticates, and `PING`s.
    pub async fn connect(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
    ) -> Result<Self> {
        let default_db = db_index(cfg.default_database.as_deref().unwrap_or_default())?;
        let drv = Self {
            engine: cfg.engine,
            pool: Pool::new(Connector::new(cfg, secrets, &ssh).await?).await?,
            default_db,
            topology: cfg.kv_topology(),
            key_separator: cfg.key_separator().into(),
            capabilities: Default::default(),
        };
        let ping = drv.pool.read(drv.default_db, &cmd("PING")).await;
        match ping {
            // After a failed save the server refuses `PING` and writes, but not reads.
            Err(MantaError::Driver(m)) if m.starts_with("MISCONF") => {}
            ping => drop(ping.map_err(|e| hide_password(e, secrets))?),
        }
        Ok(drv)
    }

    fn db_index(&self, database: &str) -> Result<u32> {
        if database.trim().is_empty() {
            Ok(self.default_db)
        } else {
            db_index(database)
        }
    }
}

/// `text` as a glob that matches only itself.
fn glob_escape(text: &str) -> String {
    let mut glob = String::new();
    for c in text.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '\\') {
            glob.push('\\');
        }
        glob.push(c);
    }
    glob
}

/// The glob for a keyspace, whose name is one, or for the grid's filter. A filter without wildcards
/// matches anywhere.
fn key_pattern(object: &str, filter: Option<&str>) -> String {
    match filter.map(str::trim).filter(|f| !f.is_empty()) {
        Some(f) => {
            if f.contains('*') || f.contains('?') || f.contains('[') {
                f.to_string()
            } else {
                format!("*{f}*")
            }
        }
        None => {
            if object.trim().is_empty() {
                "*".to_string()
            } else {
                object.to_string()
            }
        }
    }
}

fn kv_columns() -> Vec<ColumnInfo> {
    vec![
        ColumnInfo {
            name: "key".into(),
            data_type: "string".into(),
            nullable: false,
            is_primary_key: true,
            ..Default::default()
        },
        ColumnInfo {
            name: "type".into(),
            data_type: "string".into(),
            nullable: false,
            ..Default::default()
        },
        ColumnInfo {
            name: "ttl".into(),
            data_type: "integer".into(),
            nullable: true,
            ..Default::default()
        },
        ColumnInfo {
            name: "value".into(),
            data_type: "json".into(),
            nullable: true,
            ..Default::default()
        },
    ]
}

#[async_trait]
impl DriverAdapter for RedisDriver {
    fn engine(&self) -> EngineKind {
        self.engine
    }

    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            data_model: DataModel::KeyValue,
            supports_schemas: false,
            supports_transactions: false,
            supports_explain: false,
            supports_cancel: false,
            supports_inline_edit: true,
            supports_pagination: true,
        }
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        if self.topology == KvTopology::Cluster {
            return Ok(vec!["db0".into()]);
        }
        let mut databases = cmd("CONFIG");
        databases.arg("GET").arg("databases");
        let count = match self.pool.read(self.default_db, &databases).await {
            Ok(Reply::Array(items)) if items.len() >= 2 => from_redis_value_ref::<u32>(&items[1])
                .ok()
                .filter(|&n| n > 0 && n <= 128)
                .unwrap_or(16),
            _ => 16,
        };
        Ok((0..count).map(|i| format!("db{i}")).collect())
    }

    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        let db_idx = self.db_index(database)?;

        if let Some(obj) = object {
            return Ok(SchemaSummary {
                database: format!("db{db_idx}"),
                objects: vec![ObjectSchema {
                    name: obj.to_string(),
                    schema: None,
                    kind: "keyspace".into(),
                    columns: kv_columns(),
                    indexes: Vec::new(),
                    foreign_keys: Vec::new(),
                }],
            });
        }

        let scan = KvScanRequest {
            pattern: KvBytes("*".into()),
            type_filter: None,
            cursor: None,
            target: SCHEMA_KEYS,
        };
        let mut restarts = 0;
        let mut keys = loop {
            let names = self.scan_names(db_idx, &scan).await?;
            if !names.restart {
                break names.keys;
            }
            restarts += 1;
            if restarts > MAX_RESTARTS {
                return Err(scan_broken());
            }
        };
        keys.truncate(SCHEMA_KEYS);
        let mut prefixes: BTreeMap<String, usize> = BTreeMap::new();
        let separator = self.key_separator.as_bytes();
        for key in &keys {
            if let Some(end) = key.0.windows(separator.len()).position(|part| part == separator)
                && let Ok(prefix) = std::str::from_utf8(&key.0[..end])
                && !prefix.is_empty()
            {
                let start = glob_escape(&format!("{prefix}{}", self.key_separator));
                *prefixes.entry(start + "*").or_default() += 1;
            }
        }

        let mut objects = vec![ObjectSchema {
            name: "*".into(),
            schema: None,
            kind: "keyspace".into(),
            columns: kv_columns(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        }];
        let mut largest: Vec<(String, usize)> = prefixes.into_iter().collect();
        largest.sort_by_key(|(_, keys)| Reverse(*keys));
        largest.truncate(64);
        largest.sort();
        for (prefix, _) in largest {
            objects.push(ObjectSchema {
                name: prefix,
                schema: None,
                kind: "keyspace".into(),
                columns: kv_columns(),
                indexes: Vec::new(),
                foreign_keys: Vec::new(),
            });
        }

        Ok(SchemaSummary {
            database: format!("db{db_idx}"),
            objects,
        })
    }

    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult> {
        let start = Instant::now();
        let db_idx = self.db_index(database)?;

        let pattern = key_pattern(&req.object, req.filter.as_deref());
        let mut keys = self.all_names(db_idx, &pattern, SCAN_LIMIT).await?;
        keys.truncate(SCAN_LIMIT);
        keys.sort();
        keys.dedup();
        let total = keys.len() as u64;

        let page = keys.into_iter().skip(req.offset as usize).take(req.limit.max(1)).collect();
        let (page, _) = self.describe(db_idx, page, false).await?;
        let mut rows = Vec::new();
        for keys in page.chunks(VALUE_BATCH) {
            rows.extend(self.load_rows(db_idx, keys, false).await?);
        }

        if let Some(sort) = req.sort.first() {
            let col_idx = match sort.column.as_str() {
                "key" => 0,
                "type" => 1,
                "ttl" => 2,
                "value" => 3,
                _ => 0,
            };
            rows.sort_by(|a, b| {
                let ord = a[col_idx].to_string().cmp(&b[col_idx].to_string());
                if sort.direction == SortDirection::Desc {
                    ord.reverse()
                } else {
                    ord
                }
            });
        }

        Ok(QueryResult {
            columns: kv_columns(),
            rows,
            rows_affected: 0,
            execution_time_ms: start.elapsed().as_millis() as u64,
            truncated: total as usize >= SCAN_LIMIT,
            total_count: Some(total),
            row_ids: Vec::new(),
        })
    }

    async fn execute_read(
        &self,
        database: &str,
        query: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        let tokens = parse_cli_tokens(query.trim())?;
        if tokens.is_empty() {
            return Err(MantaError::QueryRejected("empty Redis command".into()));
        }
        if !is_read_only_redis_command(&tokens) {
            return Err(MantaError::QueryRejected(format!(
                "Redis command '{}' is not read-only",
                tokens[0]
            )));
        }
        let args = parse_cli_args(query.trim())?;
        self.pool.typed(self.db_index(database)?, &args, false, limit).await
    }

    /// Rows come in the order of the scan: sorting them would need every row in memory.
    async fn stream_read(
        &self,
        database: &str,
        source: ReadSource,
        batch: usize,
        tx: Sender<ReadBatch>,
    ) -> Result<u64> {
        let result = match source {
            ReadSource::Object { object, filter, .. } => {
                if tx.send(ReadBatch::Columns(kv_columns())).await.is_err() {
                    return Ok(0);
                }
                let pattern = key_pattern(&object, filter.as_deref());
                return self.stream_keys(self.db_index(database)?, pattern, batch, &tx).await;
            }
            ReadSource::Query(command) => self.execute_read(database, &command, None).await?,
        };
        if tx.send(ReadBatch::Columns(result.columns)).await.is_err() {
            return Ok(0);
        }
        let mut sent = 0;
        let mut rows = result.rows.into_iter();
        loop {
            let chunk: Vec<Vec<Value>> = rows.by_ref().take(batch.max(1)).collect();
            let count = chunk.len() as u64;
            if count == 0 || tx.send(ReadBatch::Rows(chunk)).await.is_err() {
                return Ok(sent);
            }
            sent += count;
        }
    }

    async fn execute_write(&self, database: &str, statement: &str) -> Result<QueryResult> {
        let tokens = parse_cli_tokens(statement.trim())?;
        if tokens.is_empty() {
            return Err(MantaError::QueryRejected("empty Redis command".into()));
        }
        if let Some(reason) = session_block_reason(&tokens) {
            return Err(MantaError::SessionSwitchBlocked(reason));
        }
        let args = parse_cli_args(statement.trim())?;
        let mut qr = self.pool.typed(self.db_index(database)?, &args, true, None).await?;
        qr.rows_affected = 1;
        Ok(qr)
    }

    async fn apply_edits(&self, database: &str, table: &str, edits: &[CellEdit]) -> Result<u64> {
        let mutations: Vec<RowMutation> = edits.iter().cloned().map(RowMutation::Update).collect();
        self.apply_mutations(database, table, &mutations).await
    }

    async fn apply_mutations(
        &self,
        database: &str,
        _table: &str,
        mutations: &[RowMutation],
    ) -> Result<u64> {
        self.apply_rows(self.db_index(database)?, mutations).await
    }

    async fn kv_capabilities(&self) -> Result<KvCapabilities> {
        // Held during the probe, so that others wait for its answer.
        let mut cache = self.capabilities.lock().await;
        let process = self.pool.process(self.default_db).await?;
        if let Some((_, known)) = cache.as_ref().filter(|(of, _)| *of == process) {
            return Ok(known.clone());
        }
        let probe = async || {
            let mut pipe = ::redis::pipe();
            pipe.cmd("INFO").arg("server");
            pipe.cmd("COMMAND").arg("INFO").arg(&PROBED_COMMANDS);
            pipe.cmd("MEMORY").arg("HELP");
            let replies = self.pool.read_pipe_from(self.default_db, pipe.ignore_errors()).await?;
            let (replies, from): (Vec<Reply>, Vec<Process>) = replies.into_iter().unzip();
            let from = from.into_iter().next().unwrap_or_default();
            // A server may refuse either command for good. Then the version or the features stay
            // unknown. Any other error can pass, so it must not be cached.
            let refused = |e: &ServerError| {
                let unknown = |d: &str| d.to_lowercase().starts_with("unknown ");
                e.code() == "NOPERM" || e.details().is_some_and(unknown)
            };
            for reply in replies.iter().take(2) {
                if let Reply::ServerError(e) = reply
                    && !refused(e)
                {
                    return Err(redis_error(e.clone().into()));
                }
            }
            let info = match replies.first() {
                Some(Reply::BulkString(info)) => info_rows(info),
                _ => Vec::new(),
            };
            let field = |name: &str| info.iter().find(|row| row[1] == name).map(|row| row[2].clone());
            let engine = self.engine.spec().label;
            let (server_name, server_version) =
                server_identity(field, engine).unwrap_or_else(|| (engine.into(), String::new()));
            let commands = match replies.get(1) {
                Some(Reply::Array(commands)) => commands.as_slice(),
                _ => &[],
            };
            let known = |i: usize| {
                matches!(commands.get(i), Some(Reply::Array(info)) if !info.is_empty())
            };
            let found = KvCapabilities {
                topology: self.topology,
                server_name,
                server_version,
                acl: known(0),
                hash_field_ttl: known(1) || known(4),
                json: known(2),
                memory_usage: known(3),
                unlink: commands.len() == PROBED_COMMANDS.len() && !known(5),
                // Not from `COMMAND INFO`: Redis 6.2 and KeyDB do not know `MEMORY|DOCTOR` there.
                memory_doctor: match replies.get(2).cloned().map(parse::<Vec<String>>) {
                    Some(Ok(help)) => help.iter().any(|line| line.starts_with("DOCTOR")),
                    _ => true,
                },
                rewrite_aof: commands.len() != PROBED_COMMANDS.len() || known(6),
            };
            Ok((from, found))
        };
        Ok(cache.insert(probe().await?).1.clone())
    }

    async fn kv_scan(&self, database: &str, req: KvScanRequest) -> Result<KvScanPage> {
        self.scan_page(self.db_index(database)?, &req).await
    }

    async fn kv_read(&self, database: &str, req: KvReadRequest) -> Result<KvValuePage> {
        self.read_page(self.db_index(database)?, &req).await
    }

    async fn kv_describe(
        &self,
        database: &str,
        key: &KvBytes,
    ) -> Result<Option<(KvKeyInfo, Option<u64>)>> {
        self.describe_key(self.db_index(database)?, key).await
    }

    async fn kv_apply(&self, database: &str, change: KvKeyChange) -> Result<KvApplyOutcome> {
        self.apply_change(self.db_index(database)?, change).await
    }

    async fn kv_delete(&self, database: &str, keys: &[KvBytes]) -> Result<u64> {
        self.delete_keys(self.db_index(database)?, keys).await
    }

    async fn kv_dump(&self, database: &str, keys: &[KvBytes]) -> Result<Vec<KvDumpEntry>> {
        self.dump_keys(self.db_index(database)?, keys).await
    }

    async fn kv_restore(
        &self,
        database: &str,
        entries: &[KvDumpEntry],
        replace: bool,
    ) -> Result<KvRestoreOutcome> {
        self.restore_keys(self.db_index(database)?, entries, replace).await
    }

    async fn kv_primary(&self, database: &str) -> Result<Option<String>> {
        self.pool.current_primary(self.db_index(database)?).await
    }

    fn kv_server_changes(&self, database: &str) -> u64 {
        self.db_index(database).map_or(0, |db| self.pool.changes(db))
    }

    async fn kv_names_everywhere(
        &self,
        database: &str,
        name: KvBytes,
    ) -> Result<Vec<(KvBytes, Option<String>)>> {
        self.pool.names_everywhere(self.db_index(database)?, name).await
    }

    async fn close(&self) -> Result<()> {
        self.pool.close();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use manta_core::connection::{EngineOptions, EnvTag};
    use manta_core::driver::{RowDelete, RowInsert};

    use super::mock::{HASH, Mock, spawn_mock_redis};

    const PASSWORD: &str = "correct-horse-battery-staple";

    pub(super) async fn connect_mock() -> (RedisDriver, Mock, tokio::task::JoinHandle<()>) {
        let (port, mock, handle) = spawn_mock_redis().await;
        let drv = connect_to(port, ResolvedSecrets::default()).await.unwrap();
        (drv, mock, handle)
    }

    async fn connect_to(port: u16, secrets: ResolvedSecrets) -> Result<RedisDriver> {
        connect_with(port, secrets, None).await
    }

    pub(super) async fn connect_with(
        port: u16,
        secrets: ResolvedSecrets,
        options: Option<EngineOptions>,
    ) -> Result<RedisDriver> {
        let mut cfg = ConnectionConfig::new("redis-test", EngineKind::Redis, EnvTag::Local);
        cfg.port = Some(port);
        cfg.engine_options = options;
        connect_cfg(cfg, secrets).await
    }

    async fn connect_cfg(mut cfg: ConnectionConfig, secrets: ResolvedSecrets) -> Result<RedisDriver> {
        cfg.host = Some("127.0.0.1".into());
        let ssh = Arc::new(SshTunnelManager::new(
            Vec::new(),
            std::env::temp_dir().join("manta-redis-test-kh"),
        ));
        RedisDriver::connect(&cfg, &secrets, ssh).await
    }

    async fn get(drv: &RedisDriver, db: &str, key: &str) -> Result<Value> {
        let mut result = drv.execute_read(db, &format!("GET {key}"), None).await?;
        Ok(result.rows.remove(0).remove(0))
    }

    #[tokio::test]
    async fn redis_driver_end_to_end_key_browser_ttl_and_cli() {
        let (drv, _mock, handle) = connect_mock().await;

        assert_eq!(drv.engine(), EngineKind::Redis);
        assert_eq!(drv.capabilities().data_model, DataModel::KeyValue);
        assert_eq!(drv.list_databases().await.unwrap(), vec!["db0", "db1", "db2", "db3"]);

        let schema = drv.get_schema("db0", None).await.unwrap();
        let names: Vec<&str> = schema.objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, vec!["*", "session:*", "user:*"]);

        let page = drv
            .fetch_page(
                "db0",
                PageRequest {
                    object: "user:*".into(),
                    limit: 50,
                    offset: 0,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.total_count, Some(2));
        assert_eq!(page.rows[0][0], Value::Text("user:1".into()));
        assert_eq!(page.rows[0][2], Value::Int(120));
        assert_eq!(page.rows[0][3], Value::Text("alice".into()));

        // Read-only CLI allows GET, rejects SET.
        let get_res = drv.execute_read("db0", "GET user:1", None).await.unwrap();
        assert_eq!(get_res.rows[0][0], Value::Text("alice".into()));
        assert!(drv.execute_read("db0", "SET user:1 hacked", None).await.is_err());

        // Write CLI + inline mutations (update value + TTL, insert, delete).
        drv.execute_write("db0", "SET \"temp:1\" \"hello world\"")
            .await
            .unwrap();
        drv.apply_mutations(
            "db0",
            "*",
            &[
                RowMutation::Update(CellEdit {
                    primary_key: vec![("key".into(), Value::Text("user:1".into()))],
                    column: "value".into(),
                    new_value: Value::Text("alice-updated".into()),
                    extra_sets: vec![("ttl".into(), Value::Int(300))],
                    limit_one: false,
                    unset_columns: Vec::new(),
                }),
                RowMutation::Insert(RowInsert {
                    values: vec![
                        ("key".into(), Value::Text("user:3".into())),
                        ("value".into(), Value::Text("carol".into())),
                        ("ttl".into(), Value::Int(45)),
                    ],
                }),
                RowMutation::Delete(RowDelete {
                    primary_key: vec![("key".into(), Value::Text("temp:1".into()))],
                    limit_one: false,
                }),
            ],
        )
        .await
        .unwrap();

        let after = drv.execute_read("db0", "GET user:1", None).await.unwrap();
        assert_eq!(after.rows[0][0], Value::Text("alice-updated".into()));
        let ttl_after = drv.execute_read("db0", "TTL user:1", None).await.unwrap();
        assert_eq!(ttl_after.rows[0][0], Value::Int(300));
        let added = drv.execute_read("db0", "GET user:3", None).await.unwrap();
        assert_eq!(added.rows[0][0], Value::Text("carol".into()));

        handle.abort();
    }

    #[tokio::test]
    async fn an_interrupted_command_does_not_shift_later_replies() {
        let (drv, mock, _server) = connect_mock().await;
        mock.delay("GET user:2", Duration::from_secs(1));
        let dropped = tokio::time::timeout(
            Duration::from_millis(100),
            drv.execute_read("db0", "GET user:2", None),
        )
        .await;
        assert!(dropped.is_err());

        let got = drv.execute_read("db0", "GET user:1", None).await.unwrap();
        assert_eq!(got.rows[0][0], Value::Text("alice".into()));
        let sent = mock.log().iter().filter(|(_, c)| c.join(" ") == "GET user:2").count();
        assert_eq!(sent, 1);
    }

    #[tokio::test]
    async fn an_interrupted_select_does_not_leave_the_wrong_database() {
        let (drv, mock, _server) = connect_mock().await;
        mock.delay("SELECT 1", Duration::from_secs(1));
        let dropped = tokio::time::timeout(
            Duration::from_millis(100),
            drv.execute_write("db1", "SET a 1"),
        )
        .await;
        assert!(dropped.is_err());

        drv.execute_write("db0", "SET b 2").await.unwrap();
        let writes: Vec<(u32, String)> = mock
            .log()
            .into_iter()
            .filter(|(_, c)| c[0] == "SET")
            .map(|(db, c)| (db, c.join(" ")))
            .collect();
        assert_eq!(writes, vec![(0, "SET b 2".to_string())]);
    }

    fn key_of(key: &str) -> Vec<(String, Value)> {
        vec![("key".into(), Value::Text(key.into()))]
    }

    fn update(key: &str, column: &str, value: &str) -> RowMutation {
        RowMutation::Update(CellEdit {
            primary_key: key_of(key),
            column: column.into(),
            new_value: Value::Text(value.into()),
            extra_sets: Vec::new(),
            limit_one: false,
            unset_columns: Vec::new(),
        })
    }

    fn insert(key: &str, key_type: &str, value: &str) -> RowMutation {
        RowMutation::Insert(RowInsert {
            values: vec![
                ("key".into(), Value::Text(key.into())),
                ("type".into(), Value::Text(key_type.into())),
                ("value".into(), Value::Text(value.into())),
            ],
        })
    }

    fn delete(key: &str) -> RowMutation {
        RowMutation::Delete(RowDelete {
            primary_key: key_of(key),
            limit_one: false,
        })
    }

    #[tokio::test]
    async fn a_row_that_was_not_deleted_does_not_hide_the_saved_ones() {
        let (drv, mock, _server) = connect_mock().await;
        mock.answer_once("EXEC", "*3\r\n+OK\r\n:1\r\n:0");
        let rows = [insert("new", "string", "x"), delete("board"), delete("user:2")];
        let error = drv.apply_mutations("db0", "*", &rows).await.unwrap_err().to_string();
        assert!(error.contains("did not delete 'user:2'"), "{error}");
        assert!(error.contains("The other changes were saved"), "{error}");
        assert_eq!(mock.times("EXEC"), 1);
    }

    #[tokio::test]
    async fn every_row_that_was_not_deleted_is_named() {
        let (drv, mock, _server) = connect_mock().await;
        mock.answer_once("EXEC", "*3\r\n+OK\r\n:0\r\n:0");
        let rows = [insert("new", "string", "x"), delete("board"), delete("user:2")];
        let error = drv.apply_mutations("db0", "*", &rows).await.unwrap_err().to_string();
        for key in ["board", "user:2"] {
            assert!(error.contains(&format!("'{key}': it answered 0")), "{error}");
        }
        assert!(error.contains("The other changes were saved"), "{error}");

        mock.answer_once("EXEC", "*2\r\n:0\r\n:0");
        let error = drv.apply_mutations("db0", "*", &rows[1..]).await.unwrap_err().to_string();
        assert!(error.contains("'user:2'") && error.contains("Nothing was changed"), "{error}");
    }

    async fn update_value(drv: &RedisDriver, key: &str, value: &str) -> Result<u64> {
        drv.apply_mutations("db0", "*", &[update(key, "value", value)]).await
    }

    async fn insert_row(drv: &RedisDriver, key: &str, key_type: &str, value: &str) -> Result<u64> {
        drv.apply_mutations("db0", "*", &[insert(key, key_type, value)]).await
    }

    fn sent(mock: &Mock, command: &str) -> bool {
        mock.commands().iter().any(|c| c[0] == command)
    }

    /// The mock never saw the start of a transaction.
    fn assert_nothing_sent(mock: &Mock) {
        for command in ["MULTI", "SET", "HSET", "RPUSH", "DEL", "UNLINK"] {
            assert!(!sent(mock, command), "{command}");
        }
    }

    #[tokio::test]
    async fn a_collection_value_is_never_rewritten() {
        let (drv, mock, _server) = connect_mock().await;
        for (key, value, command) in [
            ("user:2", r#"{"name":"x"}"#, "HSET"),
            ("cfg", r#"{"a":"b"}"#, "HSET"),
            ("big_hash", r#"{"a":"1"}"#, "HSET"),
            ("session:abc", r#"["a"]"#, "LSET"),
            ("big", r#"["a"]"#, "LSET"),
            ("big_set", r#"["a"]"#, "SADD"),
            ("board", r#"[{"member":"a","score":1}]"#, "ZADD"),
            ("big_zset", r#"[{"member":"a"}]"#, "ZADD"),
        ] {
            let err = update_value(&drv, key, value).await.unwrap_err();
            assert!(
                matches!(&err, MantaError::QueryRejected(m) if m.contains(command)),
                "{key}: {err}"
            );
        }
        // Nor does an edit turn a value into another type.
        for (key, key_type, command) in [("user:1", "hash", "HSET"), ("user:2", "string", "HSET")] {
            let RowMutation::Update(mut edit) = update(key, "value", r#"{"a":"1"}"#) else {
                unreachable!()
            };
            edit.extra_sets.push(("type".into(), Value::Text(key_type.into())));
            let err = drv.apply_edits("db0", "*", &[edit]).await.unwrap_err();
            assert!(
                matches!(&err, MantaError::QueryRejected(m) if m.contains(command)),
                "{key}: {err}"
            );
        }
        assert_nothing_sent(&mock);
    }

    #[tokio::test]
    async fn a_binary_string_is_not_overwritten_from_the_grid() {
        let (drv, mock, _server) = connect_mock().await;
        mock.insert("bin", "string", "");
        let err = update_value(&drv, "bin", "<1 bytes>").await.unwrap_err();
        assert!(matches!(&err, MantaError::QueryRejected(m) if m.contains("binary")), "{err}");
        assert_nothing_sent(&mock);
    }

    #[tokio::test]
    async fn a_row_that_changes_nothing_is_not_counted() {
        let (drv, mock, _server) = connect_mock().await;
        let row = |key_type: &str, value: &str| {
            let RowMutation::Insert(mut row) = insert("new", key_type, value) else {
                unreachable!()
            };
            row.values.push(("ttl".into(), Value::Int(5)));
            RowMutation::Insert(row)
        };
        let batch = [
            update("user:1", "type", "hash"),
            delete("gone"),
            row("hash", "{}"),
            row("list", "[]"),
            row("set", "[]"),
            row("zset", "[]"),
        ];
        assert_eq!(drv.apply_mutations("db0", "*", &batch).await.unwrap(), 0);
        assert_eq!(drv.apply_mutations("db0", "*", &[]).await.unwrap(), 0);
        assert_nothing_sent(&mock);

        let batch = [delete("gone"), delete("user:2"), delete("user:2")];
        assert_eq!(drv.apply_mutations("db0", "*", &batch).await.unwrap(), 1);
        assert_eq!(mock.times("UNLINK user:2"), 1);
    }

    #[tokio::test]
    async fn a_second_update_does_not_bring_back_the_old_ttl() {
        for (ttl, expected) in [("300", 300), ("", -1)] {
            let value = |v: &str| update("user:1", "value", v);
            let set_ttl = || update("user:1", "ttl", ttl);
            for batch in [
                vec![set_ttl(), value("bob")],
                vec![value("x"), set_ttl(), value("bob")],
                vec![value("bob"), set_ttl()],
            ] {
                let (drv, mock, _server) = connect_mock().await;
                let count = drv.apply_mutations("db0", "*", &batch).await.unwrap();
                assert_eq!(count, batch.len() as u64);
                assert_eq!((mock.value("user:1").as_str(), mock.ttl("user:1")), ("bob", expected));
            }
        }
        // The new key does not get the TTL of the one that was deleted.
        let (drv, mock, _server) = connect_mock().await;
        let batch =
            [delete("user:1"), insert("user:1", "string", "a"), update("user:1", "value", "b")];
        assert_eq!(drv.apply_mutations("db0", "*", &batch).await.unwrap(), 3);
        assert_eq!((mock.value("user:1").as_str(), mock.ttl("user:1")), ("b", -1));
    }

    #[tokio::test]
    async fn a_batch_watches_every_key_before_it_reads() {
        let (drv, mock, _server) = connect_mock().await;
        let batch = [update("user:1", "value", "bob"), delete("user:2")];
        drv.apply_mutations("db0", "*", &batch).await.unwrap();
        let commands = mock.sessions().pop().unwrap();
        assert_eq!(commands[..2], ["CLIENT SETNAME manta", "WATCH user:1 user:2"]);
        assert_eq!(mock.times("MULTI"), 1);
        assert_eq!(mock.times("EXEC"), 1);
    }

    #[tokio::test]
    async fn restoring_an_almost_expired_ttl_never_sends_zero() {
        let (drv, mock, _server) = connect_mock().await;
        update_value(&drv, "expiring", "b").await.unwrap();
        let expires: Vec<String> = mock
            .commands()
            .into_iter()
            .filter(|c| c[0] == "PEXPIRE")
            .map(|c| c.join(" "))
            .collect();
        assert_eq!(expires, vec!["PEXPIRE expiring 1"]);
    }

    #[tokio::test]
    async fn binary_placeholders_are_never_written() {
        let (drv, mock, _server) = connect_mock().await;
        let row = RowInsert {
            values: vec![
                ("key".into(), Value::Text("copy".into())),
                ("value".into(), Value::Bytes(vec![0xff, 0x00, 0x01])),
            ],
        };
        let res = drv.apply_mutations("db0", "*", &[RowMutation::Insert(row)]).await;
        assert!(matches!(res, Err(MantaError::QueryRejected(_))), "{res:?}");
        assert!(!sent(&mock, "SET"));
    }

    #[tokio::test]
    async fn refuses_to_replace_a_stream_with_a_string() {
        let (drv, mock, _server) = connect_mock().await;
        assert!(update_value(&drv, "events", "x").await.is_err());
        assert!(!sent(&mock, "SET"));
    }

    #[tokio::test]
    async fn editing_a_missing_key_does_not_create_it() {
        let (drv, mock, _server) = connect_mock().await;
        assert!(update_value(&drv, "gone", "x").await.is_err());
        assert!(drv.apply_mutations("db0", "*", &[update("gone", "ttl", "5")]).await.is_err());
        let batch = [delete("user:1"), update("user:1", "value", "x")];
        assert!(drv.apply_mutations("db0", "*", &batch).await.is_err());
        assert_nothing_sent(&mock);
    }

    #[tokio::test]
    async fn adding_a_row_does_not_overwrite_an_existing_key() {
        let (drv, mock, _server) = connect_mock().await;
        assert!(insert_row(&drv, "user:1", "string", "x").await.is_err());
        let twice = [insert("new", "string", "1"), insert("new", "string", "2")];
        assert!(drv.apply_mutations("db0", "*", &twice).await.is_err());
        assert_eq!(mock.value("user:1"), "alice");
        assert!(!sent(&mock, "SET"));
    }

    #[tokio::test]
    async fn saving_a_value_keeps_the_ttl() {
        let (drv, mock, _server) = connect_mock().await;
        update_value(&drv, "user:1", "bob").await.unwrap();
        assert_eq!(mock.value("user:1"), "bob");
        assert!(mock.ttl("user:1") > 0);
    }

    #[tokio::test]
    async fn a_bad_zset_entry_adds_nothing() {
        let (drv, mock, _server) = connect_mock().await;
        for value in [
            r#"[{"score":1}]"#,
            r#"[{"member":"a","score":"abc"}]"#,
            r#"[{"member":"a","score":"NaN"}]"#,
            r#"[{"member":"a","score":"1e400"}]"#,
        ] {
            let err = insert_row(&drv, "new", "zset", value).await.unwrap_err();
            assert!(matches!(err, MantaError::QueryRejected(_)), "{value}: {err}");
        }
        assert_nothing_sent(&mock);
    }

    #[tokio::test]
    async fn one_refused_change_saves_nothing() {
        let (drv, mock, _server) = connect_mock().await;
        let batch = [update("user:1", "value", "bob"), update("big", "value", r#"["a"]"#)];
        assert!(drv.apply_mutations("db0", "*", &batch).await.is_err());
        assert_eq!(mock.value("user:1"), "alice");
    }

    #[tokio::test]
    async fn a_batch_can_delete_a_key_and_add_it_again() {
        let (drv, mock, _server) = connect_mock().await;
        let batch = [delete("user:1"), insert("user:1", "string", "again")];
        assert_eq!(drv.apply_mutations("db0", "*", &batch).await.unwrap(), 2);
        assert_eq!(mock.value("user:1"), "again");
    }

    #[tokio::test]
    async fn a_command_refused_in_the_queue_saves_nothing() {
        let (drv, mock, _server) = connect_mock().await;
        mock.run_out_of_memory();
        let batch = [update("user:1", "value", "bob"), insert("new", "hash", r#"{"name":"x"}"#)];
        let err = drv.apply_mutations("db0", "*", &batch).await.unwrap_err();
        assert!(err.to_string().contains("OOM"), "{err}");
        // The server drops the queue with the connection.
        assert!(!sent(&mock, "EXEC"));
        // Later commands are outside the transaction.
        let got = drv.execute_read("db0", "GET user:1", None).await.unwrap();
        assert_eq!(got.rows[0][0], Value::Text("alice".into()));
    }

    #[tokio::test]
    async fn an_edit_can_change_value_and_ttl_together() {
        let (drv, mock, _server) = connect_mock().await;
        let RowMutation::Update(mut edit) = update("user:1", "value", "bob") else {
            unreachable!()
        };
        edit.extra_sets.push(("ttl".into(), Value::Int(300)));
        drv.apply_edits("db0", "*", &[edit]).await.unwrap();
        assert_eq!(mock.value("user:1"), "bob");
        assert_eq!(mock.ttl("user:1"), 300);
    }

    #[tokio::test]
    async fn a_bad_ttl_changes_nothing() {
        let (drv, mock, _server) = connect_mock().await;
        for ttl in ["0", "12o", "9223372036854775807"] {
            let RowMutation::Update(mut edit) = update("user:1", "value", "bob") else {
                unreachable!()
            };
            edit.extra_sets.push(("ttl".into(), Value::Text(ttl.into())));
            let RowMutation::Insert(mut row) = insert("new", "string", "x") else {
                unreachable!()
            };
            row.values.push(("ttl".into(), Value::Text(ttl.into())));
            for change in [RowMutation::Update(edit), RowMutation::Insert(row)] {
                let res = drv.apply_mutations("db0", "*", &[change]).await;
                assert!(matches!(res, Err(MantaError::QueryRejected(_))), "{ttl}: {res:?}");
            }
        }
        assert_eq!(mock.value("user:1"), "alice");
        assert_eq!(mock.ttl("user:1"), 120);
        assert!(!sent(&mock, "MULTI"));
    }

    #[tokio::test]
    async fn execute_write_rejects_session_commands() {
        let (drv, _mock, _server) = connect_mock().await;
        for cmd in ["SELECT 3", "MULTI", "WATCH a", "SUBSCRIBE c", "BLPOP q 0", "PSYNC ? -1"] {
            assert!(
                matches!(
                    drv.execute_write("db0", cmd).await,
                    Err(MantaError::SessionSwitchBlocked(_))
                ),
                "{cmd}"
            );
        }
    }

    #[tokio::test]
    async fn nothing_runs_in_database_0_for_an_unknown_name() {
        let (drv, mock, _server) = connect_mock().await;
        let sent = mock.log().len();
        for name in ["orders", "Db3", "1 0", "db4294967296"] {
            let write = drv.execute_write(name, "SET a 1").await;
            assert!(matches!(write, Err(MantaError::QueryRejected(_))), "{name}: {write:?}");
            assert!(drv.kv_delete(name, &[KvBytes("a".into())]).await.is_err(), "{name}");
        }
        assert_eq!(mock.log().len(), sent);
    }

    #[tokio::test]
    async fn execute_write_sends_exact_bytes() {
        let (drv, mock, _server) = connect_mock().await;
        drv.execute_write("db0", r#"SET bin "\xff\x00""#).await.unwrap();
        drv.execute_write("db0", r#"SET nl "a\nb""#).await.unwrap();
        let values: Vec<Vec<u8>> = mock
            .raw()
            .iter()
            .filter(|c| c[0] == b"SET")
            .map(|c| c[2].clone())
            .collect();
        assert_eq!(values, [b"\xff\x00".to_vec(), b"a\nb".to_vec()]);
    }

    #[tokio::test]
    async fn cancelled_read_does_not_shift_replies() {
        let (drv, mock, _server) = connect_mock().await;
        mock.delay("GET slow", Duration::from_millis(200));
        let dropped =
            tokio::time::timeout(Duration::from_millis(20), get(&drv, "db0", "slow")).await;
        assert!(dropped.is_err());
        assert_eq!(get(&drv, "db0", "user:1").await.unwrap(), Value::Text("alice".into()));
    }

    #[tokio::test]
    async fn read_reconnects_once() {
        let (drv, mock, _server) = connect_mock().await;
        mock.hang_up_after("GET user:1");
        for _ in 0..2 {
            assert_eq!(get(&drv, "db0", "user:1").await.unwrap(), Value::Text("alice".into()));
        }
        assert_eq!(mock.connections(), 2);
    }

    #[tokio::test]
    async fn a_read_without_a_reply_is_sent_again_only_once() {
        let (drv, mock, _server) = connect_mock().await;
        mock.hang_up_instead_of_replying("GET user:1");
        assert_eq!(get(&drv, "db0", "user:1").await.unwrap(), Value::Text("alice".into()));
        assert_eq!(mock.times("GET user:1"), 2);

        for _ in 0..3 {
            mock.hang_up_instead_of_replying("GET user:2");
        }
        let err = get(&drv, "db0", "user:2").await.unwrap_err();
        assert!(matches!(err, MantaError::Connection(_)), "{err}");
        assert_eq!(mock.times("GET user:2"), 2);
    }

    #[tokio::test]
    async fn write_is_not_retried() {
        let (drv, mock, _server) = connect_mock().await;
        mock.hang_up_instead_of_replying("INCR n");
        let err = drv.execute_write("db0", "INCR n").await.unwrap_err();
        assert!(err.to_string().contains("result is unknown"), "{err}");
        assert_eq!(mock.value("n"), "1");
        // The next command gets a new connection.
        drv.execute_write("db0", "INCR n").await.unwrap();
        assert_eq!(mock.value("n"), "2");
    }

    #[tokio::test]
    async fn a_write_after_an_idle_disconnect_uses_a_new_connection() {
        let (drv, mock, _server) = connect_mock().await;
        mock.hang_up_after("GET user:1");
        get(&drv, "db0", "user:1").await.unwrap();
        let noticed = async {
            while drv.pool.is_connected(0) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(30), noticed).await.unwrap();
        drv.execute_write("db0", "INCR n").await.unwrap();
        assert_eq!((mock.connections(), mock.times("INCR n")), (2, 1));
    }

    #[tokio::test]
    async fn slow_replies_are_not_cut_off() {
        let (drv, mock, _server) = connect_mock().await;
        mock.delay("GET user:1", Duration::from_millis(700));
        assert_eq!(get(&drv, "db0", "user:1").await.unwrap(), Value::Text("alice".into()));
    }

    #[tokio::test]
    async fn a_command_that_times_out_is_not_sent_again() {
        let (drv, mock, _server) = connect_mock().await;
        for (command, unknown) in [("GET user:1", false), ("INCR n", true)] {
            mock.delay(command, Duration::from_secs(3600));
            let run = async {
                if unknown {
                    drv.execute_write("db0", command).await
                } else {
                    drv.execute_read("db0", command, None).await
                }
            };
            let skip_the_wait = async {
                while mock.times(command) == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                tokio::time::pause();
            };
            let (result, ()) = tokio::join!(run, skip_the_wait);
            tokio::time::resume();
            let err = result.unwrap_err();
            assert!(matches!(err, MantaError::Connection(_)), "{err}");
            assert_eq!(err.to_string().contains("result is unknown"), unknown, "{err}");
            assert_eq!(mock.times(command), 1);
        }
    }

    #[tokio::test]
    async fn databases_do_not_share_a_selection() {
        let (drv, _mock, _server) = connect_mock().await;
        for _ in 0..5 {
            let (a, b) = tokio::join!(get(&drv, "db0", "k"), get(&drv, "db3", "k"));
            assert_eq!(a.unwrap(), Value::Text("from db0".into()));
            assert_eq!(b.unwrap(), Value::Text("from db3".into()));
        }
    }

    #[tokio::test]
    async fn a_slow_database_does_not_block_another() {
        let (drv, mock, _server) = connect_mock().await;
        mock.delay("SELECT 3", Duration::from_secs(1));
        tokio::select! {
            biased;
            _ = get(&drv, "db3", "k") => panic!("db3 answered first"),
            got = async {
                while mock.times("SELECT 3") == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                get(&drv, "db0", "k").await
            } => assert_eq!(got.unwrap(), Value::Text("from db0".into())),
        }
    }

    #[tokio::test]
    async fn secrets_are_redacted() {
        let (drv, _mock, _server) = connect_mock().await;
        let config = drv.execute_read("db0", "CONFIG GET *", None).await.unwrap();
        let cells: Vec<String> = config.rows.iter().map(|r| r[1].to_string()).collect();
        assert_eq!(
            cells,
            [
                "requirepass",
                "<redacted>",
                "masterauth",
                "<redacted>",
                "primaryauth",
                "<redacted>",
                "tls-key-file-pass",
                "<redacted>",
                "maxmemory",
                "100"
            ]
        );
        let one = drv.execute_write("db0", "config get RequirePass").await.unwrap();
        assert_eq!(one.rows[1][1], Value::Text("<redacted>".into()));
        for command in ["ACL LIST", "acl getuser default"] {
            let acl = format!("{:?}", drv.execute_read("db0", command, None).await.unwrap());
            assert!(!acl.contains(HASH), "{command}: {acl}");
            assert!(acl.contains("<redacted>") && acl.contains("+@all"), "{command}: {acl}");
        }
    }

    #[tokio::test]
    async fn binary_reply_is_bytes() {
        let (drv, _mock, _server) = connect_mock().await;
        assert_eq!(get(&drv, "db0", "bin").await.unwrap(), Value::Bytes(vec![0xff]));
    }

    #[tokio::test]
    async fn a_wrong_password_is_an_auth_error() {
        let (port, mock, _server) = spawn_mock_redis().await;
        let secrets = |password: &str| ResolvedSecrets {
            password: Some(password.into()),
            ..Default::default()
        };
        let Err(err) = connect_to(port, secrets("wrong")).await else {
            panic!("connected with a wrong password");
        };
        assert!(
            matches!(&err, MantaError::Auth(m) if m.starts_with("WRONGPASS invalid")),
            "{err}"
        );
        connect_to(port, secrets("right")).await.unwrap();
        assert_eq!(mock.times("AUTH right"), 1);
    }

    #[tokio::test]
    async fn capabilities_are_probed_once() {
        let (drv, mock, _server) = connect_mock().await;
        for _ in 0..2 {
            assert_eq!(
                drv.kv_capabilities().await.unwrap(),
                KvCapabilities {
                    topology: KvTopology::Standalone,
                    server_name: "Redis".into(),
                    server_version: "8.0.1".into(),
                    acl: true,
                    hash_field_ttl: true,
                    json: false,
                    memory_usage: true,
                    unlink: true,
                    memory_doctor: true,
                    rewrite_aof: true,
                }
            );
        }
        assert_eq!(mock.times("INFO server"), 1);
    }

    #[tokio::test]
    async fn the_driver_reports_the_engine_of_the_connection_and_the_name_of_the_server() {
        let connect_as = async |engine: EngineKind| {
            let (port, mock, _server) = spawn_mock_redis().await;
            let info = "# Server\r\nredis_version:7.2.4\r\nvalkey_version:8.1.13\r\n";
            mock.script(move |c| {
                (c[0] == "INFO").then(|| (format!("${}\r\n{info}\r\n", info.len()).into(), std::time::Duration::ZERO))
            });
            let mut cfg = ConnectionConfig::new("c", engine, EnvTag::Local);
            cfg.port = Some(port);
            let drv = connect_cfg(cfg, ResolvedSecrets::default()).await.unwrap();
            let found = drv.kv_capabilities().await.unwrap();
            assert_eq!((&*found.server_name, &*found.server_version), ("Valkey", "8.1.13"));
            drv.engine()
        };
        for engine in
            [EngineKind::Redis, EngineKind::Valkey, EngineKind::KeyDb, EngineKind::Dragonfly]
        {
            assert_eq!(connect_as(engine).await, engine);
        }
    }

    #[tokio::test]
    async fn a_topology_that_the_engine_does_not_list_is_refused_before_connecting() {
        let (port, mock, _server) = spawn_mock_redis().await;
        let mut cfg = ConnectionConfig::new("c", EngineKind::Dragonfly, EnvTag::Local);
        cfg.port = Some(port);
        cfg.engine_options = Some(EngineOptions::Redis {
            topology: KvTopology::Cluster,
            extra_nodes: Vec::new(),
            sentinel_master: None,
            sentinel_uses_auth: false,
            key_separator: None,
        });
        let error = connect_cfg(cfg, ResolvedSecrets::default()).await.err().unwrap().to_string();
        assert!(error.contains("Cluster is not supported for this engine."), "{error}");
        assert_eq!(mock.commands().len(), 0);
    }

    const PROBE: &str = "COMMAND INFO ACL HPTTL JSON.GET MEMORY HTTL KEYDB.CRON BGREWRITEAOF";

    /// As Dragonfly answers, on a connection of the engine Redis.
    #[tokio::test]
    async fn a_missing_operation_is_known_from_the_server_and_a_refusal_hides_none() {
        let nil = "*-1\r\n";
        let without_aof = format!("*7\r\n{}", nil.repeat(7));
        for (commands, help, expected) in [
            (without_aof.trim_end(), "*2\r\n+MEMORY <subcommand>\r\n+USAGE <key>", (false, false)),
            ("-NOPERM no", "-NOPERM no", (true, true)),
            ("-ERR unknown command 'COMMAND'", "-ERR this service has no help", (true, true)),
        ] {
            let (drv, mock, _server) = connect_mock().await;
            mock.answer_once(PROBE, commands);
            mock.answer_once("MEMORY HELP", help);
            let found = drv.kv_capabilities().await.unwrap();
            assert_eq!((found.memory_doctor, found.rewrite_aof), expected, "{commands}");
        }
    }

    #[tokio::test]
    async fn capabilities_are_probed_again_after_a_busy_server() {
        for command in ["INFO server", PROBE] {
            let (drv, mock, _server) = connect_mock().await;
            mock.answer_once(command, "-BUSY Redis is busy running a script.");
            let err = drv.kv_capabilities().await.unwrap_err();
            assert!(err.to_string().contains("BUSY Redis is busy"), "{err}");
            let found = drv.kv_capabilities().await.unwrap();
            assert_eq!((found.server_version.as_str(), found.acl), ("8.0.1", true));
        }
    }

    #[tokio::test]
    async fn refused_probes_mean_unknown_capabilities() {
        for refusal in [
            "-NOPERM User x has no permissions to run this command",
            "-ERR unknown command 'INFO', with args beginning with: 'server'",
            "-ERR Unknown subcommand or wrong number of arguments for 'INFO'",
        ] {
            let (drv, mock, _server) = connect_mock().await;
            mock.answer_once("INFO server", refusal);
            mock.answer_once(PROBE, refusal);
            for _ in 0..2 {
                let found = drv.kv_capabilities().await.unwrap();
                assert_eq!((found.server_version.as_str(), found.acl), ("", false), "{refusal}");
            }
            assert_eq!(mock.times("INFO server"), 1);
        }
    }

    #[tokio::test]
    async fn connect_errors_never_contain_the_password() {
        let cut_off = &PASSWORD[..12];
        for (command, reply) in [
            (
                format!("AUTH {PASSWORD}"),
                format!("-ERR unknown command 'AUTH', with args beginning with: '{PASSWORD}' "),
            ),
            // Redis cuts long arguments off.
            (
                format!("AUTH {PASSWORD}"),
                format!("-ERR unknown command 'AUTH', with args beginning with: '{cut_off}' "),
            ),
            (format!("AUTH {PASSWORD}"), format!("-{PASSWORD}")),
            (format!("AUTH {PASSWORD}"), format!("-WRONGPASS {PASSWORD}")),
            (format!("AUTH {PASSWORD}"), format!("${PASSWORD}")),
            (format!("AUTH {PASSWORD}"), format!("+{PASSWORD}")),
            ("PING".into(), format!("-ERR last login used {PASSWORD}")),
        ] {
            let (port, mock, _server) = spawn_mock_redis().await;
            mock.answer_once(&command, &reply);
            let secrets = ResolvedSecrets {
                password: Some(PASSWORD.into()),
                ..Default::default()
            };
            let Err(err) = connect_to(port, secrets).await else {
                panic!("connected after {reply}");
            };
            assert!(matches!(err, MantaError::Auth(_)), "{reply}: {err}");
            for text in [err.to_string(), format!("{err:?}")] {
                assert!(!text.contains(cut_off), "{reply}: {text}");
            }
        }
    }

    #[tokio::test]
    async fn a_password_from_the_usual_refusal_does_not_hide_it() {
        let (port, mock, _server) = spawn_mock_redis().await;
        let refusal = "WRONGPASS invalid username-password pair or user is disabled";
        mock.answer_once("AUTH password", &format!("-{refusal}."));
        let secrets = ResolvedSecrets {
            password: Some("password".into()),
            ..Default::default()
        };
        let Err(err) = connect_to(port, secrets).await else {
            panic!("connected with a wrong password");
        };
        assert!(matches!(&err, MantaError::Auth(m) if m == refusal), "{err}");
    }

    #[tokio::test]
    async fn select_errors_never_contain_the_password() {
        let (port, mock, _server) = spawn_mock_redis().await;
        let secrets = ResolvedSecrets {
            password: Some(PASSWORD.into()),
            ..Default::default()
        };
        let drv = connect_to(port, secrets).await.unwrap();
        mock.answer_once("SELECT 99", "-ERR DB index is out of range");
        let err = get(&drv, "db99", "k").await.unwrap_err();
        assert!(err.to_string().contains("ERR DB index is out of range"), "{err}");
        mock.answer_once("SELECT 99", &format!("-ERR no {PASSWORD}"));
        let err = get(&drv, "db99", "k").await.unwrap_err();
        assert!(!err.to_string().contains(PASSWORD), "{err}");
    }

    #[tokio::test]
    async fn every_connection_has_a_name() {
        let (drv, mock, _server) = connect_mock().await;
        get(&drv, "db3", "k").await.unwrap();
        assert_eq!(
            mock.sessions(),
            [vec!["CLIENT SETNAME manta", "PING"], vec!["SELECT 3", "CLIENT SETNAME manta", "GET k"]]
        );
    }

    #[tokio::test]
    async fn a_refused_name_is_ignored_but_a_closed_connection_is_not() {
        const NAME: &str = "CLIENT SETNAME manta";
        let connect_after = async |plan: &dyn Fn(&Mock)| {
            let (port, mock, _server) = spawn_mock_redis().await;
            plan(&mock);
            connect_to(port, ResolvedSecrets::default()).await.err().map(|e| e.to_string())
        };
        for refusal in ["-NOPERM User x has no permissions", "-ERR unknown command 'CLIENT'"] {
            assert_eq!(connect_after(&|mock| mock.answer_once(NAME, refusal)).await, None);
        }
        // The server says this to a new connection, whatever it sends first, and closes it.
        for refusal in [
            "ERR max number of clients reached",
            "DENIED Redis is running in protected mode",
            "DENIED KeyDB is running in protected mode",
            "DENIED Running in protected mode",
        ] {
            let err = connect_after(&|mock| {
                mock.answer_once(NAME, &format!("-{refusal}"));
                mock.hang_up_after(NAME);
            })
            .await
            .unwrap();
            assert!(err.contains(refusal), "{err}");
        }
        let err = connect_after(&|mock| mock.hang_up_instead_of_replying(NAME)).await.unwrap();
        assert!(err.contains("Connection failed"), "{err}");
    }

    #[tokio::test]
    async fn a_server_that_cannot_save_can_still_be_opened() {
        let (port, mock, _server) = spawn_mock_redis().await;
        mock.answer_once("PING", "-MISCONF Redis is configured to save RDB snapshots, but");
        let drv = connect_to(port, ResolvedSecrets::default()).await.unwrap();
        assert_eq!(get(&drv, "db0", "k").await.unwrap(), Value::Text("from db0".into()));
    }

    #[tokio::test]
    async fn giving_up_on_a_read_does_not_block_later_ones() {
        let (drv, mock, _server) = connect_mock().await;
        let drv = Arc::new(drv);
        mock.delay("GET slow", Duration::from_secs(1));
        let gave_up = {
            let drv = drv.clone();
            tokio::spawn(async move { get(&drv, "db0", "slow").await })
        };
        while mock.times("GET slow") == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // This caller waits on the same connection.
        let other = {
            let drv = drv.clone();
            tokio::spawn(async move { get(&drv, "db0", "user:1").await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        gave_up.abort();
        assert!(gave_up.await.is_err());

        assert_eq!(get(&drv, "db0", "k").await.unwrap(), Value::Text("from db0".into()));
        assert!(!other.is_finished());
        assert_eq!(mock.connections(), 2);
        assert_eq!(other.await.unwrap().unwrap(), Value::Text("alice".into()));
        assert_eq!(mock.times("GET user:1"), 1);
    }

    #[tokio::test]
    async fn giving_up_on_a_write_keeps_the_order_of_writes() {
        let (drv, mock, _server) = connect_mock().await;
        mock.delay("SET a 1", Duration::from_millis(200));
        let gave_up =
            tokio::time::timeout(Duration::from_millis(50), drv.execute_write("db0", "SET a 1"));
        assert!(gave_up.await.is_err());
        drv.execute_write("db0", "SET a 2").await.unwrap();
        assert_eq!(mock.connections(), 1);
    }

    #[tokio::test]
    async fn close_ends_every_connection() {
        let (drv, mock, _server) = connect_mock().await;
        get(&drv, "db3", "k").await.unwrap();
        let mut dedicated = drv.pool.dedicated(0, &KvBytes("k".into())).await.unwrap();
        let open_connections = async |count| {
            while mock.open_connections() != count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let limit = Duration::from_secs(5);
        // The shared `db0` and `db3` connections, and the dedicated one.
        tokio::time::timeout(limit, open_connections(3)).await.unwrap();
        drv.close().await.unwrap();
        assert!(cmd("PING").exec_async(&mut dedicated).await.is_err());
        tokio::time::timeout(limit, open_connections(0)).await.unwrap();
    }

    #[tokio::test]
    async fn a_failed_transaction_is_an_error() {
        for (reply, expected) in [
            ("*-1", "aborted"),
            ("*-1", "Nothing was saved"),
            ("*1\r\n-WRONGTYPE wrong kind of value", "WRONGTYPE wrong kind of value"),
        ] {
            let (drv, mock, _server) = connect_mock().await;
            mock.answer_once("EXEC", reply);
            let err = update_value(&drv, "user:1", "bob").await.unwrap_err();
            assert!(err.to_string().contains(expected), "{err}");
        }
    }

    #[tokio::test]
    async fn a_transaction_without_a_reply_has_an_unknown_result() {
        let (drv, mock, _server) = connect_mock().await;
        mock.hang_up_instead_of_replying("EXEC");
        let err = update_value(&drv, "user:1", "bob").await.unwrap_err();
        assert!(err.to_string().contains("result is unknown"), "{err}");
        assert_eq!(mock.times("EXEC"), 1);
    }

    #[tokio::test]
    async fn a_refused_multi_writes_nothing() {
        let (drv, mock, _server) = connect_mock().await;
        mock.refuse_multi();
        let err = update_value(&drv, "user:1", "bob").await.unwrap_err();
        assert!(matches!(err, MantaError::Auth(_)), "{err}");
        assert_eq!(mock.value("user:1"), "alice");
    }

    #[test]
    fn cli_tokenizer_handles_quotes_and_escapes() {
        let toks = parse_cli_tokens(r#"SET "user:1" '{"name":"a b"}' EX 60"#).unwrap();
        assert_eq!(toks, vec!["SET", "user:1", r#"{"name":"a b"}"#, "EX", "60"]);
        assert!(parse_cli_tokens("SET \"unterminated").is_err());
    }
}
