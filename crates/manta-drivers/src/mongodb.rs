//! MongoDB driver backed by the official `mongodb` crate (`rustls-tls`), with optional SSH tunnel,
//! Extended JSON document editing, and shell-style MQL query execution.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::TryStreamExt;
use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, ColumnInfo, DataModel, DriverAdapter, DriverCapabilities, IndexInfo, ObjectSchema,
    PageRequest, QueryResult, RowMutation, SchemaSummary, SortDirection, Value,
};
use manta_core::{MantaError, Result};
use mongodb::bson::{self, Bson, Document, doc};
use mongodb::options::{ClientOptions, Credential, ServerAddress, Tls, TlsOptions};
use mongodb::Client;

use crate::ssh::{ActiveTunnel, SshTunnelManager};

const DEFAULT_MONGO_PORT: u16 = 27017;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Parsed MongoDB shell-style MQL command (`db.<collection>.<op>(args...)` or `db.runCommand(doc)`).
#[derive(Debug, Clone, PartialEq)]
pub enum MqlCommand {
    Find {
        collection: String,
        filter: Document,
        projection: Option<Document>,
        one: bool,
    },
    Count {
        collection: String,
        filter: Document,
    },
    Aggregate {
        collection: String,
        pipeline: Vec<Document>,
    },
    Distinct {
        collection: String,
        field: String,
        filter: Document,
    },
    InsertOne {
        collection: String,
        doc: Document,
    },
    InsertMany {
        collection: String,
        docs: Vec<Document>,
    },
    Update {
        collection: String,
        filter: Document,
        update: Document,
        many: bool,
    },
    ReplaceOne {
        collection: String,
        filter: Document,
        replacement: Document,
    },
    Delete {
        collection: String,
        filter: Document,
        many: bool,
    },
    RunCommand {
        command: Document,
    },
}

impl MqlCommand {
    /// Returns true when the command performs no writes or side effects.
    pub fn is_read_only(&self) -> bool {
        match self {
            Self::Find { .. } | Self::Count { .. } | Self::Distinct { .. } => true,
            Self::Aggregate { pipeline, .. } => !pipeline
                .iter()
                .any(|stage| stage.contains_key("$out") || stage.contains_key("$merge")),
            Self::RunCommand { command } => command
                .keys()
                .next()
                .map(|k| {
                    matches!(
                        k.as_str(),
                        "ping"
                            | "hello"
                            | "isMaster"
                            | "serverStatus"
                            | "dbStats"
                            | "collStats"
                            | "listCollections"
                            | "listDatabases"
                            | "buildInfo"
                            | "explain"
                    )
                })
                .unwrap_or(false),
            Self::InsertOne { .. }
            | Self::InsertMany { .. }
            | Self::Update { .. }
            | Self::ReplaceOne { .. }
            | Self::Delete { .. } => false,
        }
    }
}

/// Parses a MongoDB shell-style query (`db.users.find({"active": true})` or `db.runCommand({"ping": 1})`).
pub fn parse_mql_command(input: &str) -> Result<MqlCommand> {
    let trimmed = input.trim().trim_end_matches(';').trim();
    let rest = trimmed.strip_prefix("db.").ok_or_else(|| {
        MantaError::QueryRejected(
            "MongoDB query must start with `db.<collection>.<op>(...)` or `db.runCommand(...)`"
                .into(),
        )
    })?;

    let open = rest
        .find('(')
        .ok_or_else(|| MantaError::QueryRejected("missing `(` in MQL command".into()))?;
    let close = rest
        .rfind(')')
        .filter(|&c| c > open)
        .ok_or_else(|| MantaError::QueryRejected("missing closing `)` in MQL command".into()))?;

    let target = rest[..open].trim();
    let args_raw = rest[open + 1..close].trim();
    let args = split_top_level_args(args_raw)?;

    if target == "runCommand" {
        let doc = parse_extjson_doc(args.first().map(String::as_str).unwrap_or("{}"))?;
        return Ok(MqlCommand::RunCommand { command: doc });
    }

    let (collection, op) = if let Some(after_get) = target.strip_prefix("getCollection(") {
        let close_col = after_get
            .find(").")
            .ok_or_else(|| MantaError::QueryRejected("invalid `db.getCollection(...)` syntax".into()))?;
        let col_raw = after_get[..close_col].trim();
        let col = col_raw
            .trim_matches('"')
            .trim_matches('\'')
            .to_string();
        let op = after_get[close_col + 2..].trim();
        (col, op)
    } else {
        let dot = target.rfind('.').ok_or_else(|| {
            MantaError::QueryRejected(format!(
                "expected `db.<collection>.<operation>(...)`, got `db.{target}`"
            ))
        })?;
        (target[..dot].trim().to_string(), target[dot + 1..].trim())
    };

    if collection.is_empty() {
        return Err(MantaError::QueryRejected(
            "collection name cannot be empty".into(),
        ));
    }

    match op {
        "find" | "findOne" => {
            let filter = match args.first() {
                Some(a) if !a.is_empty() => parse_extjson_doc(a)?,
                _ => Document::new(),
            };
            let projection = match args.get(1) {
                Some(a) if !a.is_empty() => Some(parse_extjson_doc(a)?),
                _ => None,
            };
            Ok(MqlCommand::Find {
                collection,
                filter,
                projection,
                one: op == "findOne",
            })
        }
        "countDocuments" | "count" => {
            let filter = match args.first() {
                Some(a) if !a.is_empty() => parse_extjson_doc(a)?,
                _ => Document::new(),
            };
            Ok(MqlCommand::Count { collection, filter })
        }
        "aggregate" => {
            let raw = args.first().map(String::as_str).unwrap_or("[]");
            let val: serde_json::Value = serde_json::from_str(raw).map_err(|e| {
                MantaError::QueryRejected(format!("aggregate pipeline must be a JSON array: {e}"))
            })?;
            let arr = val.as_array().ok_or_else(|| {
                MantaError::QueryRejected("aggregate pipeline must be a JSON array".into())
            })?;
            let mut pipeline = Vec::with_capacity(arr.len());
            for item in arr {
                let bson = Bson::try_from(item.clone()).map_err(|e| {
                    MantaError::QueryRejected(format!("invalid BSON stage in aggregate: {e}"))
                })?;
                let doc = bson.as_document().cloned().ok_or_else(|| {
                    MantaError::QueryRejected("aggregate stage must be a JSON object".into())
                })?;
                pipeline.push(doc);
            }
            Ok(MqlCommand::Aggregate {
                collection,
                pipeline,
            })
        }
        "distinct" => {
            let field_raw = args.first().ok_or_else(|| {
                MantaError::QueryRejected("distinct requires a field name".into())
            })?;
            let field = field_raw.trim().trim_matches('"').trim_matches('\'').to_string();
            let filter = match args.get(1) {
                Some(a) if !a.is_empty() => parse_extjson_doc(a)?,
                _ => Document::new(),
            };
            Ok(MqlCommand::Distinct {
                collection,
                field,
                filter,
            })
        }
        "insertOne" => {
            let doc = parse_extjson_doc(args.first().map(String::as_str).unwrap_or(""))?;
            Ok(MqlCommand::InsertOne { collection, doc })
        }
        "insertMany" => {
            let raw = args.first().map(String::as_str).unwrap_or("[]");
            let val: serde_json::Value = serde_json::from_str(raw).map_err(|e| {
                MantaError::QueryRejected(format!("insertMany expects a JSON array: {e}"))
            })?;
            let arr = val.as_array().ok_or_else(|| {
                MantaError::QueryRejected("insertMany expects a JSON array".into())
            })?;
            let mut docs = Vec::with_capacity(arr.len());
            for item in arr {
                let doc = json_value_to_doc(item)?;
                docs.push(doc);
            }
            Ok(MqlCommand::InsertMany { collection, docs })
        }
        "updateOne" | "updateMany" => {
            if args.len() < 2 {
                return Err(MantaError::QueryRejected(format!(
                    "{op} requires (filter, update) JSON arguments"
                )));
            }
            Ok(MqlCommand::Update {
                collection,
                filter: parse_extjson_doc(&args[0])?,
                update: parse_extjson_doc(&args[1])?,
                many: op == "updateMany",
            })
        }
        "replaceOne" => {
            if args.len() < 2 {
                return Err(MantaError::QueryRejected(
                    "replaceOne requires (filter, replacement) JSON arguments".into(),
                ));
            }
            Ok(MqlCommand::ReplaceOne {
                collection,
                filter: parse_extjson_doc(&args[0])?,
                replacement: parse_extjson_doc(&args[1])?,
            })
        }
        "deleteOne" | "deleteMany" => {
            let filter = parse_extjson_doc(args.first().map(String::as_str).unwrap_or(""))?;
            Ok(MqlCommand::Delete {
                collection,
                filter,
                many: op == "deleteMany",
            })
        }
        other => Err(MantaError::QueryRejected(format!(
            "unsupported MQL operation `{other}`"
        ))),
    }
}

/// Returns `true` when `input` parses as a read-only MongoDB MQL command.
pub fn is_read_only_mql(input: &str) -> bool {
    parse_mql_command(input)
        .map(|cmd| cmd.is_read_only())
        .unwrap_or(false)
}

fn split_top_level_args(s: &str) -> Result<Vec<String>> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut in_str: Option<char> = None;
    let mut escaped = false;

    for (idx, ch) in trimmed.char_indices() {
        if let Some(q) = in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_str = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_str = Some(ch),
            '{' | '[' | '(' => depth += 1,
            '}' | ']' | ')' => depth -= 1,
            ',' if depth == 0 => {
                args.push(trimmed[start..idx].trim().to_string());
                start = idx + 1;
            }
            _ => {}
        }
    }
    if in_str.is_some() || depth != 0 {
        return Err(MantaError::QueryRejected(
            "unbalanced braces or quotes in MQL arguments".into(),
        ));
    }
    args.push(trimmed[start..].trim().to_string());
    Ok(args)
}

/// Parses an Extended JSON object string into a BSON `Document`.
pub fn parse_extjson_doc(raw: &str) -> Result<Document> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Document::new());
    }
    let val: serde_json::Value = serde_json::from_str(trimmed)
        .map_err(|e| MantaError::QueryRejected(format!("invalid Extended JSON document: {e}")))?;
    json_value_to_doc(&val)
}

fn json_value_to_doc(val: &serde_json::Value) -> Result<Document> {
    let bson = Bson::try_from(val.clone())
        .map_err(|e| MantaError::QueryRejected(format!("invalid Extended JSON BSON value: {e}")))?;
    bson.as_document()
        .cloned()
        .ok_or_else(|| MantaError::QueryRejected("expected a JSON object document".into()))
}

fn parse_extjson_id(val: &Value) -> Result<Bson> {
    match val {
        Value::Json(j) => Bson::try_from(j.clone())
            .map_err(|e| MantaError::QueryRejected(format!("invalid _id value: {e}"))),
        Value::Int(i) => Ok(Bson::Int64(*i)),
        Value::Text(s) => {
            let trimmed = s.trim();
            if trimmed.starts_with('{')
                && let Ok(j) = serde_json::from_str::<serde_json::Value>(trimmed)
                && let Ok(b) = Bson::try_from(j)
            {
                return Ok(b);
            }
            if let Ok(oid) = bson::oid::ObjectId::parse_str(trimmed) {
                return Ok(Bson::ObjectId(oid));
            }
            Ok(Bson::String(s.clone()))
        }
        other => Ok(Bson::String(other.to_string())),
    }
}

fn bson_id_to_value(id: Option<&Bson>) -> Value {
    match id {
        None => Value::Null,
        Some(Bson::ObjectId(oid)) => Value::Text(oid.to_hex()),
        Some(Bson::String(s)) => Value::Text(s.clone()),
        Some(Bson::Int32(i)) => Value::Int(i64::from(*i)),
        Some(Bson::Int64(i)) => Value::Int(*i),
        Some(other) => Value::Json(other.clone().into_relaxed_extjson()),
    }
}

fn document_columns() -> Vec<ColumnInfo> {
    vec![
        ColumnInfo {
            name: "_id".into(),
            data_type: "ObjectId".into(),
            nullable: false,
            is_primary_key: true,
            ..Default::default()
        },
        ColumnInfo {
            name: "document".into(),
            data_type: "json".into(),
            nullable: false,
            ..Default::default()
        },
    ]
}

fn docs_to_query_result(
    docs: Vec<Document>,
    elapsed_ms: u64,
    total_count: Option<u64>,
    truncated: bool,
) -> QueryResult {
    let rows: Vec<Vec<Value>> = docs
        .into_iter()
        .map(|d| {
            let id = bson_id_to_value(d.get("_id"));
            let json = Bson::Document(d).into_relaxed_extjson();
            vec![id, Value::Json(json)]
        })
        .collect();
    QueryResult {
        columns: document_columns(),
        rows,
        rows_affected: 0,
        execution_time_ms: elapsed_ms,
        truncated,
        total_count,
        row_ids: Vec::new(),
    }
}

fn mongo_err(e: mongodb::error::Error) -> MantaError {
    let msg = e.to_string();
    let lower = msg.to_ascii_lowercase();
    if lower.contains("authentication failed") || lower.contains("unauthorized") {
        MantaError::Auth(msg)
    } else if lower.contains("timed out") || lower.contains("connection refused") {
        MantaError::Connection(msg)
    } else {
        MantaError::Driver(msg)
    }
}

/// Async MongoDB adapter backed by `mongodb::Client`.
pub struct MongoDbDriver {
    client: Client,
    default_database: String,
    _tunnel: Option<ActiveTunnel>,
}

impl MongoDbDriver {
    /// Connects to MongoDB (optionally via SSH tunnel and/or TLS) and verifies with `ping`.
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
        let port = cfg.port.unwrap_or(DEFAULT_MONGO_PORT);
        let tunnel = ssh.open_for_connection(cfg, secrets, &host, port).await?;
        let (connect_host, connect_port) = match &tunnel {
            Some(t) => ("127.0.0.1".to_string(), t.local_port()),
            None => (host, port),
        };

        let mut opts = ClientOptions::builder()
            .hosts(vec![ServerAddress::Tcp {
                host: connect_host,
                port: Some(connect_port),
            }])
            .connect_timeout(CONNECT_TIMEOUT)
            .server_selection_timeout(CONNECT_TIMEOUT)
            .direct_connection(tunnel.is_some())
            .build();

        let username = cfg
            .username
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(str::to_string);
        if username.is_some() || secrets.password.is_some() {
            opts.credential = Some(
                Credential::builder()
                    .username(username)
                    .password(secrets.password.clone())
                    .build(),
            );
        }

        if cfg.tls.enabled {
            let tls_opts = TlsOptions::builder()
                .ca_file_path(cfg.tls.ca_cert_path.clone())
                .allow_invalid_certificates(Some(cfg.tls.danger_accept_invalid_certs))
                .build();
            opts.tls = Some(Tls::Enabled(tls_opts));
        }

        let default_database = cfg
            .default_database
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .unwrap_or("admin")
            .to_string();
        opts.default_database = Some(default_database.clone());

        let client = Client::with_options(opts).map_err(mongo_err)?;
        client
            .database(&default_database)
            .run_command(doc! { "ping": 1 })
            .await
            .map_err(mongo_err)?;

        Ok(Self {
            client,
            default_database,
            _tunnel: tunnel,
        })
    }

    fn db_name<'a>(&'a self, database: &'a str) -> &'a str {
        let trimmed = database.trim();
        if trimmed.is_empty() {
            self.default_database.as_str()
        } else {
            trimmed
        }
    }

    async fn run_mql(
        &self,
        database: &str,
        cmd: MqlCommand,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        let start = Instant::now();
        let db = self.client.database(self.db_name(database));
        match cmd {
            MqlCommand::Find {
                collection,
                filter,
                projection,
                one,
            } => {
                let coll = db.collection::<Document>(&collection);
                if one {
                    let found = coll.find_one(filter).await.map_err(mongo_err)?;
                    let docs = found.into_iter().collect();
                    return Ok(docs_to_query_result(
                        docs,
                        start.elapsed().as_millis() as u64,
                        None,
                        false,
                    ));
                }
                let cap = limit.unwrap_or(500);
                let mut action = coll.find(filter).limit((cap + 1) as i64);
                if let Some(proj) = projection {
                    action = action.projection(proj);
                }
                let mut cursor = action.await.map_err(mongo_err)?;
                let mut docs = Vec::new();
                let mut truncated = false;
                while let Some(d) = cursor.try_next().await.map_err(mongo_err)? {
                    if docs.len() >= cap {
                        truncated = true;
                        break;
                    }
                    docs.push(d);
                }
                Ok(docs_to_query_result(
                    docs,
                    start.elapsed().as_millis() as u64,
                    None,
                    truncated,
                ))
            }
            MqlCommand::Count { collection, filter } => {
                let count = db
                    .collection::<Document>(&collection)
                    .count_documents(filter)
                    .await
                    .map_err(mongo_err)?;
                Ok(QueryResult {
                    columns: vec![ColumnInfo {
                        name: "count".into(),
                        data_type: "int64".into(),
                        ..Default::default()
                    }],
                    rows: vec![vec![Value::Int(count as i64)]],
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    ..Default::default()
                })
            }
            MqlCommand::Aggregate {
                collection,
                pipeline,
            } => {
                let cap = limit.unwrap_or(500);
                let mut cursor = db
                    .collection::<Document>(&collection)
                    .aggregate(pipeline)
                    .await
                    .map_err(mongo_err)?;
                let mut docs = Vec::new();
                let mut truncated = false;
                while let Some(d) = cursor.try_next().await.map_err(mongo_err)? {
                    if docs.len() >= cap {
                        truncated = true;
                        break;
                    }
                    docs.push(d);
                }
                Ok(docs_to_query_result(
                    docs,
                    start.elapsed().as_millis() as u64,
                    None,
                    truncated,
                ))
            }
            MqlCommand::Distinct {
                collection,
                field,
                filter,
            } => {
                let vals = db
                    .collection::<Document>(&collection)
                    .distinct(&field, filter)
                    .await
                    .map_err(mongo_err)?;
                let rows = vals
                    .into_iter()
                    .map(|b| vec![Value::Json(b.into_relaxed_extjson())])
                    .collect();
                Ok(QueryResult {
                    columns: vec![ColumnInfo {
                        name: field,
                        data_type: "json".into(),
                        ..Default::default()
                    }],
                    rows,
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    ..Default::default()
                })
            }
            MqlCommand::InsertOne { collection, doc } => {
                let res = db
                    .collection::<Document>(&collection)
                    .insert_one(doc)
                    .await
                    .map_err(mongo_err)?;
                Ok(QueryResult {
                    columns: vec![ColumnInfo {
                        name: "inserted_id".into(),
                        data_type: "ObjectId".into(),
                        ..Default::default()
                    }],
                    rows: vec![vec![bson_id_to_value(Some(&res.inserted_id))]],
                    rows_affected: 1,
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    ..Default::default()
                })
            }
            MqlCommand::InsertMany { collection, docs } => {
                let res = db
                    .collection::<Document>(&collection)
                    .insert_many(docs)
                    .await
                    .map_err(mongo_err)?;
                Ok(QueryResult {
                    rows_affected: res.inserted_ids.len() as u64,
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    ..Default::default()
                })
            }
            MqlCommand::Update {
                collection,
                filter,
                update,
                many,
            } => {
                let coll = db.collection::<Document>(&collection);
                let res = if many {
                    coll.update_many(filter, update).await.map_err(mongo_err)?
                } else {
                    coll.update_one(filter, update).await.map_err(mongo_err)?
                };
                Ok(QueryResult {
                    rows_affected: res.modified_count,
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    ..Default::default()
                })
            }
            MqlCommand::ReplaceOne {
                collection,
                filter,
                replacement,
            } => {
                let res = db
                    .collection::<Document>(&collection)
                    .replace_one(filter, replacement)
                    .await
                    .map_err(mongo_err)?;
                Ok(QueryResult {
                    rows_affected: res.modified_count,
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    ..Default::default()
                })
            }
            MqlCommand::Delete {
                collection,
                filter,
                many,
            } => {
                let coll = db.collection::<Document>(&collection);
                let res = if many {
                    coll.delete_many(filter).await.map_err(mongo_err)?
                } else {
                    coll.delete_one(filter).await.map_err(mongo_err)?
                };
                Ok(QueryResult {
                    rows_affected: res.deleted_count,
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    ..Default::default()
                })
            }
            MqlCommand::RunCommand { command } => {
                let res = db.run_command(command).await.map_err(mongo_err)?;
                Ok(docs_to_query_result(
                    vec![res],
                    start.elapsed().as_millis() as u64,
                    Some(1),
                    false,
                ))
            }
        }
    }
}

#[async_trait]
impl DriverAdapter for MongoDbDriver {
    fn engine(&self) -> EngineKind {
        EngineKind::MongoDb
    }

    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            data_model: DataModel::Document,
            supports_schemas: false,
            supports_transactions: true,
            supports_explain: true,
            supports_cancel: false,
            supports_inline_edit: true,
            supports_pagination: true,
        }
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        let mut names = self.client.list_database_names().await.map_err(mongo_err)?;
        names.sort();
        Ok(names)
    }

    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        let db_name = self.db_name(database);
        let db = self.client.database(db_name);
        let mut names = match object {
            Some(name) => vec![name.to_string()],
            None => db.list_collection_names().await.map_err(mongo_err)?,
        };
        names.sort();

        let mut objects = Vec::with_capacity(names.len());
        for name in names {
            let mut indexes = Vec::new();
            if let Ok(mut idx_cur) = db.collection::<Document>(&name).list_indexes().await {
                while let Ok(Some(idx)) = idx_cur.try_next().await {
                    let cols: Vec<String> = idx.keys.keys().cloned().collect();
                    let is_primary = cols == ["_id"];
                    let idx_name = idx
                        .options
                        .as_ref()
                        .and_then(|o| o.name.clone())
                        .unwrap_or_else(|| cols.join("_"));
                    let is_unique = idx
                        .options
                        .as_ref()
                        .and_then(|o| o.unique)
                        .unwrap_or(is_primary);
                    indexes.push(IndexInfo {
                        name: idx_name,
                        columns: cols,
                        is_unique,
                        is_primary,
                        constraint_name: None,
                        is_immutable: is_primary,
                        ..Default::default()
                    });
                }
            }
            objects.push(ObjectSchema {
                name,
                schema: None,
                kind: "collection".into(),
                columns: document_columns(),
                indexes,
                foreign_keys: Vec::new(),
            });
        }

        Ok(SchemaSummary {
            database: db_name.to_string(),
            objects,
        })
    }

    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult> {
        let start = Instant::now();
        let db = self.client.database(self.db_name(database));
        let coll = db.collection::<Document>(&req.object);
        let filter = match req.filter.as_deref() {
            Some(f) if !f.trim().is_empty() => parse_extjson_doc(f)?,
            _ => Document::new(),
        };
        let total = coll.count_documents(filter.clone()).await.ok();

        let mut action = coll
            .find(filter)
            .skip(req.offset)
            .limit(req.limit.max(1) as i64);
        if !req.sort.is_empty() {
            let mut sort_doc = Document::new();
            for s in &req.sort {
                let dir = if s.direction == SortDirection::Desc {
                    -1
                } else {
                    1
                };
                sort_doc.insert(s.column.clone(), dir);
            }
            action = action.sort(sort_doc);
        }

        let mut cursor = action.await.map_err(mongo_err)?;
        let mut docs = Vec::new();
        while let Some(d) = cursor.try_next().await.map_err(mongo_err)? {
            docs.push(d);
        }
        Ok(docs_to_query_result(
            docs,
            start.elapsed().as_millis() as u64,
            total,
            false,
        ))
    }

    async fn execute_read(
        &self,
        database: &str,
        query: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        let cmd = parse_mql_command(query)?;
        if !cmd.is_read_only() {
            return Err(MantaError::QueryRejected(
                "MongoDB MQL command is not read-only".into(),
            ));
        }
        self.run_mql(database, cmd, limit).await
    }

    async fn execute_write(&self, database: &str, statement: &str) -> Result<QueryResult> {
        let cmd = parse_mql_command(statement)?;
        self.run_mql(database, cmd, None).await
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
        let db = self.client.database(self.db_name(database));
        let coll = db.collection::<Document>(table);
        let mut applied = 0u64;

        for m in mutations {
            match m {
                RowMutation::Update(edit) => {
                    let id_val = edit
                        .primary_key
                        .iter()
                        .find(|(c, _)| c == "_id")
                        .map(|(_, v)| v)
                        .ok_or_else(|| {
                            MantaError::QueryRejected("MongoDB edit requires `_id` primary key".into())
                        })?;
                    let id_bson = parse_extjson_id(id_val)?;
                    let doc_val = if edit.column == "document" {
                        &edit.new_value
                    } else {
                        edit.extra_sets
                            .iter()
                            .find(|(c, _)| c == "document")
                            .map(|(_, v)| v)
                            .ok_or_else(|| {
                                MantaError::QueryRejected(
                                    "MongoDB inline edit updates the `document` Extended JSON field"
                                        .into(),
                                )
                            })?
                    };
                    let mut replacement = match doc_val {
                        Value::Json(j) => json_value_to_doc(j)?,
                        Value::Text(s) => parse_extjson_doc(s)?,
                        other => parse_extjson_doc(&other.to_string())?,
                    };
                    replacement.insert("_id", id_bson.clone());
                    let res = coll
                        .replace_one(doc! { "_id": id_bson }, replacement)
                        .await
                        .map_err(mongo_err)?;
                    applied += res.modified_count.max(1);
                }
                RowMutation::Insert(ins) => {
                    let map: HashMap<&str, &Value> =
                        ins.values.iter().map(|(c, v)| (c.as_str(), v)).collect();
                    let doc = match map.get("document") {
                        Some(Value::Json(j)) => json_value_to_doc(j)?,
                        Some(Value::Text(s)) => parse_extjson_doc(s)?,
                        _ => Document::new(),
                    };
                    coll.insert_one(doc).await.map_err(mongo_err)?;
                    applied += 1;
                }
                RowMutation::Delete(del) => {
                    let id_val = del
                        .primary_key
                        .iter()
                        .find(|(c, _)| c == "_id")
                        .map(|(_, v)| v)
                        .ok_or_else(|| {
                            MantaError::QueryRejected(
                                "MongoDB delete requires `_id` primary key".into(),
                            )
                        })?;
                    let id_bson = parse_extjson_id(id_val)?;
                    let res = coll
                        .delete_one(doc! { "_id": id_bson })
                        .await
                        .map_err(mongo_err)?;
                    applied += res.deleted_count;
                }
            }
        }
        Ok(applied)
    }

    async fn close(&self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mql_parser_classifies_read_and_write_commands() {
        let find = parse_mql_command(r#"db.users.find({"active": true}, {"name": 1})"#).unwrap();
        assert!(find.is_read_only());
        assert!(matches!(find, MqlCommand::Find { ref collection, one: false, .. } if collection == "users"));

        let agg_read =
            parse_mql_command(r#"db.orders.aggregate([{"$match": {"paid": true}}, {"$limit": 10}])"#)
                .unwrap();
        assert!(agg_read.is_read_only());

        let agg_out =
            parse_mql_command(r#"db.orders.aggregate([{"$out": "archive"}])"#).unwrap();
        assert!(!agg_out.is_read_only());

        let ins = parse_mql_command(r#"db.users.insertOne({"name": "Alice"})"#).unwrap();
        assert!(!ins.is_read_only());

        let upd = parse_mql_command(
            r#"db.users.updateMany({"role": "guest"}, {"$set": {"role": "member"}})"#,
        )
        .unwrap();
        assert!(!upd.is_read_only());

        let ping = parse_mql_command(r#"db.runCommand({"ping": 1})"#).unwrap();
        assert!(ping.is_read_only());
        assert!(is_read_only_mql(r#"db.users.countDocuments({})"#));
        assert!(!is_read_only_mql(r#"db.users.deleteOne({"_id": 1})"#));
    }

    #[test]
    fn extjson_id_parses_objectid_and_string() {
        let oid_hex = "507f1f77bcf86cd799439011";
        let parsed = parse_extjson_id(&Value::Text(oid_hex.into())).unwrap();
        assert!(matches!(parsed, Bson::ObjectId(_)));
        assert_eq!(bson_id_to_value(Some(&parsed)), Value::Text(oid_hex.into()));

        let str_id = parse_extjson_id(&Value::Text("custom-key".into())).unwrap();
        assert_eq!(str_id, Bson::String("custom-key".into()));
    }
}
