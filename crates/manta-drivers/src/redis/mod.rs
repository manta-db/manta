//! Redis / Valkey driver on the `redis` crate, over TCP/TLS with optional SSH tunnel.
//!
//! Exposes `DataModel::KeyValue` through `DriverAdapter`:
//! - `list_databases`: `db0`..`dbN` (from `CONFIG GET databases`, fallback `db0..db15`).
//! - `get_schema`: scans up to 5,000 keys and groups them into `*` (all keys) plus the 64 largest
//!   `prefix:*` keyspaces.
//! - `fetch_page`: `SCAN` with glob/prefix filter + `TYPE` + `PTTL` + values of `string`, `hash`,
//!   `list`, `set`, `zset`, with at most 200 items per collection.
//! - `kv_scan` / `kv_read`: pages of keys and of one value. `stream_read`: all keys, whole values.
//! - `execute_read` / `execute_write`: Redis CLI command execution with strict read-only
//!   allowlist on `execute_read`.
//! - `apply_edits` / `apply_mutations`: inline value & TTL editing (`EXPIRE`/`PERSIST`),
//!   key creation, and `DEL`.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Instant;

use ::redis::aio::MultiplexedConnection;
use ::redis::{Pipeline, ServerError, Value as Reply, cmd, from_redis_value_ref};
use async_trait::async_trait;
use manta_core::classifier::redis::{parse_cli_args, session_block_reason};
use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, ColumnInfo, DataModel, DriverAdapter, DriverCapabilities, ObjectSchema, PageRequest,
    QueryResult, ReadBatch, ReadSource, RowMutation, SchemaSummary, SortDirection, Value,
};
use manta_core::keyvalue::{
    KvBytes, KvCapabilities, KvReadRequest, KvScanPage, KvScanRequest, KvTopology, KvValuePage,
};
use manta_core::{MantaError, Result};
use tokio::sync::OnceCell;
use tokio::sync::mpsc::Sender;

use crate::ssh::SshTunnelManager;

mod connect;
#[cfg(test)]
mod mock;
mod reply;
mod scan;

use connect::{Connector, Pool, command, hide_password, redis_error, write_error};
use reply::{info_rows, to_query_result};
use scan::VALUE_BATCH;

const SCAN_LIMIT: usize = 2_000;
const SCHEMA_KEYS: usize = 5_000;
const COLLECTION_ITEM_CAP: usize = 200;
const MAX_TTL_SECS: i64 = 9_000_000_000_000_000;

/// Refuses a value rewrite of `key` that would lose data.
async fn check_rewritable(
    conn: &mut MultiplexedConnection,
    key: &KvBytes,
    current_type: &str,
) -> Result<()> {
    let (length, mut read) = match current_type {
        "string" => return Ok(()),
        "hash" => ("HLEN", cmd("HGETALL")),
        "list" => ("LLEN", cmd("LRANGE")),
        "set" => ("SCARD", cmd("SMEMBERS")),
        "zset" => ("ZCARD", cmd("ZRANGE")),
        other => return Err(unwritable_type(key, other)),
    };
    read.arg(&key.0);
    if matches!(current_type, "list" | "zset") {
        read.arg(0).arg(-1);
    }
    let count: i64 = cmd(length).arg(&key.0).query_async(conn).await.map_err(redis_error)?;
    if count > COLLECTION_ITEM_CAP as i64 {
        return Err(MantaError::QueryRejected(format!(
            "'{}' holds {count} items and only {COLLECTION_ITEM_CAP} are loaded; \
             saving would drop the rest",
            key.display()
        )));
    }
    let items: Vec<Vec<u8>> = read.query_async(conn).await.map_err(redis_error)?;
    if items.iter().any(|item| std::str::from_utf8(item).is_err()) {
        return Err(MantaError::QueryRejected(format!(
            "'{}' holds binary data that the grid cannot show; saving would corrupt it",
            key.display()
        )));
    }
    Ok(())
}

fn unwritable_type(key: &KvBytes, key_type: &str) -> MantaError {
    MantaError::QueryRejected(format!(
        "cannot write '{}' as type '{key_type}'; only string, hash, list, set and zset can be edited",
        key.display()
    ))
}

fn missing_key(key: &KvBytes) -> MantaError {
    MantaError::QueryRejected(format!("key '{}' no longer exists: it may have expired", key.display()))
}

/// The exact bytes of a key cell.
fn key_bytes(cell: &Value) -> KvBytes {
    match cell {
        Value::Bytes(b) => KvBytes(b.clone()),
        other => KvBytes(other.to_string().into_bytes()),
    }
}

/// Parses a Redis database label (`"db0"`, `"0"`, `""`) into its numeric DB index.
pub fn parse_db_index(db: &str) -> u32 {
    let trimmed = db.trim();
    let num = trimmed
        .strip_prefix("db")
        .or_else(|| trimmed.strip_prefix("DB"))
        .unwrap_or(trimmed);
    num.parse::<u32>().unwrap_or(0)
}

/// Tokenizes a single Redis CLI command line respecting `'...'`, `"..."`, and backslash escapes.
pub fn parse_cli_tokens(input: &str) -> Result<Vec<String>> {
    manta_core::classifier::redis::parse_cli_tokens(input)
}

/// Strict allowlist of side-effect-free Redis commands permitted on `ReadOnly` connections.
pub fn is_read_only_redis_command(tokens: &[String]) -> bool {
    manta_core::classifier::redis::is_read_only_redis_tokens(tokens)
}

fn default_db_index(cfg: &ConnectionConfig) -> u32 {
    cfg.default_database
        .as_deref()
        .map(parse_db_index)
        .unwrap_or(0)
}

/// Async Redis / Valkey adapter.
pub struct RedisDriver {
    pool: Pool,
    default_db: u32,
    capabilities: OnceCell<KvCapabilities>,
}

impl RedisDriver {
    /// Connects to Redis over TCP (optionally TLS and/or SSH tunnel), authenticates, and `PING`s.
    pub async fn connect(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
    ) -> Result<Self> {
        let drv = Self {
            pool: Pool::new(Connector::new(cfg, secrets, &ssh).await?),
            default_db: default_db_index(cfg),
            capabilities: OnceCell::new(),
        };
        let ping = drv.pool.read(drv.default_db, &cmd("PING")).await;
        ping.map_err(|e| hide_password(e, secrets))?;
        Ok(drv)
    }

    fn db_index(&self, database: &str) -> u32 {
        if database.trim().is_empty() {
            self.default_db
        } else {
            parse_db_index(database)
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

/// Adds the commands that replace the value of `key`.
fn write_commands(pipe: &mut Pipeline, key: &KvBytes, key_type: &str, value: &Value) -> Result<()> {
    let text = match value {
        Value::Null => String::new(),
        Value::Text(s) => s.clone(),
        Value::Json(j) => j.to_string(),
        // Its text form is a `<N bytes>` placeholder, not the bytes.
        Value::Bytes(_) => {
            return Err(MantaError::QueryRejected(format!(
                "'{}' holds binary data that the grid cannot write",
                key.display()
            )));
        }
        other => other.to_string(),
    };
    match key_type {
        "hash" => {
            let parsed: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
                MantaError::QueryRejected(format!("hash value must be a JSON object: {e}"))
            })?;
            let obj = parsed.as_object().ok_or_else(|| {
                MantaError::QueryRejected("hash value must be a JSON object".into())
            })?;
            pipe.cmd("DEL").arg(&key.0);
            if !obj.is_empty() {
                pipe.cmd("HSET").arg(&key.0);
                for (f, v) in obj {
                    pipe.arg(f).arg(match v {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    });
                }
            }
        }
        "list" => {
            let parsed: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
                MantaError::QueryRejected(format!("list value must be a JSON array: {e}"))
            })?;
            let arr = parsed.as_array().ok_or_else(|| {
                MantaError::QueryRejected("list value must be a JSON array".into())
            })?;
            pipe.cmd("DEL").arg(&key.0);
            if !arr.is_empty() {
                pipe.cmd("RPUSH").arg(&key.0);
                for item in arr {
                    pipe.arg(match item {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    });
                }
            }
        }
        "set" => {
            let parsed: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
                MantaError::QueryRejected(format!("set value must be a JSON array: {e}"))
            })?;
            let arr = parsed.as_array().ok_or_else(|| {
                MantaError::QueryRejected("set value must be a JSON array".into())
            })?;
            pipe.cmd("DEL").arg(&key.0);
            if !arr.is_empty() {
                pipe.cmd("SADD").arg(&key.0);
                for item in arr {
                    pipe.arg(match item {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    });
                }
            }
        }
        "zset" => {
            let parsed: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
                MantaError::QueryRejected(format!(
                    "zset value must be a JSON array of {{\"member\",\"score\"}}: {e}"
                ))
            })?;
            let arr = parsed.as_array().ok_or_else(|| {
                MantaError::QueryRejected("zset value must be a JSON array".into())
            })?;
            pipe.cmd("DEL").arg(&key.0);
            if !arr.is_empty() {
                pipe.cmd("ZADD").arg(&key.0);
                for item in arr {
                    let member = item
                        .get("member")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| {
                            MantaError::QueryRejected("zset entry missing 'member'".into())
                        })?;
                    let score = item
                        .get("score")
                        .map(|v| match v {
                            serde_json::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        })
                        .unwrap_or_else(|| "0".into());
                    // Redis refuses a bad score only at `EXEC`, after the `DEL` has run.
                    let score = score
                        .parse::<f64>()
                        .ok()
                        .filter(|n| {
                            !n.is_nan()
                                && (n.is_finite() || score.to_ascii_lowercase().contains("inf"))
                        })
                        .ok_or_else(|| {
                            MantaError::QueryRejected(format!(
                                "zset score '{score}' is not a number"
                            ))
                        })?
                        .to_string();
                    pipe.arg(score).arg(member);
                }
            }
        }
        "string" => {
            pipe.cmd("SET").arg(&key.0).arg(text);
        }
        other => return Err(unwritable_type(key, other)),
    }
    Ok(())
}

/// Adds the command that sets the TTL of `key`. Null, empty text and negative numbers mean no
/// expiry.
fn ttl_command(pipe: &mut Pipeline, key: &KvBytes, ttl: &Value) -> Result<()> {
    let text = match ttl {
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let secs = match text.trim() {
        "" => -1,
        t => t
            .parse::<i64>()
            .ok()
            // `EXPIRE key 0` deletes the key, and Redis refuses a huge value only at `EXEC`.
            .filter(|&s| s != 0 && s <= MAX_TTL_SECS)
            .ok_or_else(|| {
                MantaError::QueryRejected(format!(
                    "TTL '{t}' must be a whole number of seconds from 1 to {MAX_TTL_SECS}, \
                     or empty for no expiry"
                ))
            })?,
    };
    if secs < 0 {
        pipe.cmd("PERSIST").arg(&key.0);
    } else {
        pipe.cmd("EXPIRE").arg(&key.0).arg(secs);
    }
    Ok(())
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
        EngineKind::Redis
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
        let db_idx = self.db_index(database);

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
        let (mut keys, _, _) = self.scan_names(db_idx, &scan).await?;
        keys.truncate(SCHEMA_KEYS);
        let mut prefixes: BTreeMap<String, usize> = BTreeMap::new();
        for key in &keys {
            if let Some(end) = key.0.iter().position(|&b| b == b':')
                && let Ok(prefix) = std::str::from_utf8(&key.0[..end])
                && !prefix.is_empty()
            {
                *prefixes.entry(format!("{}:*", glob_escape(prefix))).or_default() += 1;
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
        let db_idx = self.db_index(database);

        let mut scan = KvScanRequest {
            pattern: KvBytes(key_pattern(&req.object, req.filter.as_deref()).into()),
            type_filter: None,
            cursor: None,
            target: SCAN_LIMIT,
        };
        let mut keys = Vec::new();
        loop {
            let (found, next, _) = self.scan_names(db_idx, &scan).await?;
            keys.extend(found);
            scan.cursor = next;
            if scan.cursor.is_none() || keys.len() >= SCAN_LIMIT {
                break;
            }
        }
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

        let start = Instant::now();
        let reply = self.pool.read(self.db_index(database), &command(&args)).await?;
        Ok(to_query_result(
            &args,
            reply,
            start.elapsed().as_millis() as u64,
            limit,
        ))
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
                return self.stream_keys(self.db_index(database), pattern, batch, &tx).await;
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

        let start = Instant::now();
        let reply = self.pool.write(self.db_index(database), &command(&args)).await?;
        let mut qr = to_query_result(
            &args,
            reply,
            start.elapsed().as_millis() as u64,
            None,
        );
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
        let mut conn = self.pool.dedicated(self.db_index(database)).await?;

        // Pass 1 only reads: every change is checked and turned into commands before any write.
        let mut pipe = ::redis::pipe();
        pipe.atomic();
        // Whether a key exists after the earlier changes of this batch.
        let mut exists: HashMap<KvBytes, bool> = HashMap::new();
        let mut applied = 0u64;
        for m in mutations {
            match m {
                RowMutation::Update(edit) => {
                    let key = edit
                        .primary_key
                        .iter()
                        .find(|(c, _)| c == "key")
                        .map(|(_, v)| key_bytes(v))
                        .ok_or_else(|| {
                            MantaError::QueryRejected("Redis edit requires 'key' primary key".into())
                        })?;
                    let mut updates: HashMap<&str, &Value> = HashMap::new();
                    updates.insert(edit.column.as_str(), &edit.new_value);
                    for (c, v) in &edit.extra_sets {
                        updates.insert(c.as_str(), v);
                    }
                    let current: String =
                        cmd("TYPE").arg(&key.0).query_async(&mut conn).await.map_err(redis_error)?;
                    if current == "none" || exists.get(&key) == Some(&false) {
                        return Err(missing_key(&key));
                    }
                    if let Some(new_val) = updates.get("value") {
                        check_rewritable(&mut conn, &key, &current).await?;
                        let target_type = updates
                            .get("type")
                            .map(|v| v.to_string().to_ascii_lowercase())
                            .filter(|s| !s.is_empty())
                            .unwrap_or(current);
                        write_commands(&mut pipe, &key, &target_type, new_val)?;
                        if !updates.contains_key("ttl") {
                            let mut pttl = cmd("PTTL");
                            pttl.arg(&key.0);
                            match pttl.query_async::<i64>(&mut conn).await.map_err(redis_error)? {
                                -2 => return Err(missing_key(&key)),
                                // `PEXPIRE key 0` deletes the key.
                                ms if ms >= 0 => {
                                    pipe.cmd("PEXPIRE").arg(&key.0).arg(ms.max(1));
                                }
                                _ => {}
                            }
                        }
                    }
                    if let Some(new_ttl) = updates.get("ttl") {
                        ttl_command(&mut pipe, &key, new_ttl)?;
                    }
                    applied += 1;
                }
                RowMutation::Insert(ins) => {
                    let map: HashMap<&str, &Value> =
                        ins.values.iter().map(|(c, v)| (c.as_str(), v)).collect();
                    let key = map
                        .get("key")
                        .map(|v| key_bytes(v))
                        .filter(|k| !k.0.is_empty())
                        .ok_or_else(|| {
                            MantaError::QueryRejected("Redis insert requires a non-empty 'key'".into())
                        })?;
                    let key_type = map
                        .get("type")
                        .map(|v| v.to_string().to_ascii_lowercase())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "string".into());
                    let empty_val = Value::Text(String::new());
                    let val = map.get("value").copied().unwrap_or(&empty_val);
                    let taken = match exists.get(&key) {
                        Some(&known) => known,
                        None => {
                            let mut found = cmd("EXISTS");
                            found.arg(&key.0);
                            found.query_async(&mut conn).await.map_err(redis_error)?
                        }
                    };
                    if taken {
                        return Err(MantaError::QueryRejected(format!(
                            "key '{}' already exists",
                            key.display()
                        )));
                    }
                    write_commands(&mut pipe, &key, &key_type, val)?;
                    if let Some(ttl) = map.get("ttl") {
                        ttl_command(&mut pipe, &key, ttl)?;
                    }
                    exists.insert(key, true);
                    applied += 1;
                }
                RowMutation::Delete(del) => {
                    let key = del
                        .primary_key
                        .iter()
                        .find(|(c, _)| c == "key")
                        .map(|(_, v)| key_bytes(v))
                        .ok_or_else(|| {
                            MantaError::QueryRejected("Redis delete requires 'key' primary key".into())
                        })?;
                    pipe.cmd("DEL").arg(&key.0);
                    exists.insert(key, false);
                    applied += 1;
                }
            }
        }
        if pipe.is_empty() {
            return Ok(applied);
        }
        // The transaction is sent in one piece, so if only `MULTI` were refused, the writes would
        // still run, one by one. Find that out first.
        let mut multi = ::redis::pipe();
        multi.cmd("MULTI").cmd("DISCARD");
        multi.exec_async(&mut conn).await.map_err(redis_error)?;
        match pipe.query_async(&mut conn).await.map_err(write_error)? {
            Reply::Nil => Err(MantaError::Driver("Redis transaction was aborted".into())),
            _ => Ok(applied),
        }
    }

    async fn kv_capabilities(&self) -> Result<KvCapabilities> {
        let probe = async || {
            let mut pipe = ::redis::pipe();
            pipe.cmd("INFO").arg("server");
            pipe.cmd("COMMAND").arg("INFO").arg(&["ACL", "HPTTL", "JSON.GET", "MEMORY"]);
            let replies = self.pool.read_pipe(self.default_db, pipe.ignore_errors()).await?;
            // A server may refuse either command for good. Then the version or the features stay
            // unknown. Any other error can pass, so it must not be cached.
            let refused = |e: &ServerError| {
                let unknown = |d: &str| d.to_lowercase().starts_with("unknown ");
                e.code() == "NOPERM" || e.details().is_some_and(unknown)
            };
            for reply in &replies {
                if let Reply::ServerError(e) = reply
                    && !refused(e)
                {
                    return Err(redis_error(e.clone().into()));
                }
            }
            let version = match replies.first() {
                Some(Reply::BulkString(info)) => info_rows(info)
                    .into_iter()
                    .find_map(|[_, name, value]| (name == "redis_version").then_some(value)),
                _ => None,
            };
            let known = |i: usize| match replies.get(1) {
                Some(Reply::Array(commands)) => {
                    matches!(commands.get(i), Some(Reply::Array(info)) if !info.is_empty())
                }
                _ => false,
            };
            Ok(KvCapabilities {
                topology: KvTopology::Standalone,
                server_version: version.unwrap_or_default(),
                acl: known(0),
                hash_field_ttl: known(1),
                json: known(2),
                memory_usage: known(3),
            })
        };
        self.capabilities.get_or_try_init(probe).await.cloned()
    }

    async fn kv_scan(&self, database: &str, req: KvScanRequest) -> Result<KvScanPage> {
        self.scan_page(self.db_index(database), &req).await
    }

    async fn kv_read(&self, database: &str, req: KvReadRequest) -> Result<KvValuePage> {
        self.read_page(self.db_index(database), &req).await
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
    use manta_core::connection::EnvTag;
    use manta_core::driver::{RowDelete, RowInsert};

    use super::mock::{HASH, Mock, spawn_mock_redis};

    const PASSWORD: &str = "correct-horse-battery-staple";

    pub(super) async fn connect_mock() -> (RedisDriver, Mock, tokio::task::JoinHandle<()>) {
        let (port, mock, handle) = spawn_mock_redis().await;
        let drv = connect_to(port, ResolvedSecrets::default()).await.unwrap();
        (drv, mock, handle)
    }

    async fn connect_to(port: u16, secrets: ResolvedSecrets) -> Result<RedisDriver> {
        let mut cfg = ConnectionConfig::new("redis-test", EngineKind::Redis, EnvTag::Local);
        cfg.host = Some("127.0.0.1".into());
        cfg.port = Some(port);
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

    async fn update_value(drv: &RedisDriver, key: &str, value: &str) -> Result<u64> {
        drv.apply_mutations("db0", "*", &[update(key, "value", value)]).await
    }

    async fn insert_row(drv: &RedisDriver, key: &str, key_type: &str, value: &str) -> Result<u64> {
        drv.apply_mutations("db0", "*", &[insert(key, key_type, value)]).await
    }

    fn sent(mock: &Mock, command: &str) -> bool {
        mock.commands().iter().any(|c| c[0] == command)
    }

    #[tokio::test]
    async fn refuses_to_save_a_partly_loaded_collection() {
        let (drv, mock, _server) = connect_mock().await;
        let err = update_value(&drv, "big", r#"["a"]"#).await.unwrap_err();
        assert!(matches!(err, MantaError::QueryRejected(_)));
        assert!(!sent(&mock, "DEL"));
    }

    #[tokio::test]
    async fn refuses_to_save_a_partly_loaded_set_or_zset() {
        let (drv, mock, _server) = connect_mock().await;
        for (key, value) in [("big_set", r#"["a"]"#), ("big_zset", r#"[{"member":"a"}]"#)] {
            let err = update_value(&drv, key, value).await.unwrap_err();
            assert!(err.to_string().contains("201 items"), "{key}: {err}");
        }
        assert!(!sent(&mock, "DEL"));
    }

    #[tokio::test]
    async fn refuses_to_save_a_partly_loaded_hash() {
        let (drv, mock, _server) = connect_mock().await;
        let err = update_value(&drv, "big_hash", r#"{"a":"1"}"#).await.unwrap_err();
        assert!(matches!(&err, MantaError::QueryRejected(m) if m.contains("201 items")), "{err}");
        assert!(!sent(&mock, "DEL"));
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
    async fn refuses_to_rewrite_a_collection_with_binary_items() {
        let (drv, mock, _server) = connect_mock().await;
        assert!(update_value(&drv, "cfg", r#"{"a":"b"}"#).await.is_err());
        assert!(!sent(&mock, "DEL"));
    }

    #[tokio::test]
    async fn editing_a_missing_key_does_not_create_it() {
        let (drv, mock, _server) = connect_mock().await;
        assert!(update_value(&drv, "gone", "x").await.is_err());
        assert!(drv.apply_mutations("db0", "*", &[update("gone", "ttl", "5")]).await.is_err());
        let batch = [delete("user:1"), update("user:1", "value", "x")];
        assert!(drv.apply_mutations("db0", "*", &batch).await.is_err());
        assert!(!sent(&mock, "SET"));
        assert!(!sent(&mock, "DEL"));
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
    async fn a_bad_zset_entry_does_not_delete_the_key() {
        let (drv, mock, _server) = connect_mock().await;
        for value in [
            r#"[{"score":1}]"#,
            r#"[{"member":"a","score":"abc"}]"#,
            r#"[{"member":"a","score":"NaN"}]"#,
            r#"[{"member":"a","score":"1e400"}]"#,
        ] {
            let err = update_value(&drv, "board", value).await.unwrap_err();
            assert!(matches!(err, MantaError::QueryRejected(_)), "{value}: {err}");
        }
        assert!(!sent(&mock, "DEL"));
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
    async fn a_failed_rewrite_keeps_the_old_value() {
        let (drv, mock, _server) = connect_mock().await;
        mock.run_out_of_memory();
        let err = update_value(&drv, "user:2", r#"{"name":"x"}"#).await.unwrap_err();
        assert!(err.to_string().contains("OOM"), "{err}");
        // The server refused the whole transaction.
        assert!(sent(&mock, "EXEC"));
        assert_eq!(mock.kind("user:2"), "hash");
        assert_eq!(mock.value("user:2"), "name=bob");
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
        for cmd in ["SELECT 3", "MULTI", "WATCH a", "SUBSCRIBE c", "BLPOP q 0"] {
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
        tokio::time::sleep(Duration::from_millis(100)).await;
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
                    server_version: "8.0.1".into(),
                    acl: true,
                    hash_field_ttl: true,
                    json: false,
                    memory_usage: true,
                }
            );
        }
        assert_eq!(mock.times("INFO server"), 1);
    }

    #[tokio::test]
    async fn capabilities_are_probed_again_after_a_busy_server() {
        for command in ["INFO server", "COMMAND INFO ACL HPTTL JSON.GET MEMORY"] {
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
            mock.answer_once("COMMAND INFO ACL HPTTL JSON.GET MEMORY", refusal);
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
        let mut dedicated = drv.pool.dedicated(0).await.unwrap();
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
