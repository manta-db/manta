//! MongoDB driver backed by the official `mongodb` crate (`rustls-tls`, `dns-resolver`),
//! with SRV/multi-host support, optional SSH tunnel, Canonical/Relaxed Extended JSON document
//! editing (`$set`/`$unset` patches and full replacement), expanded shell-style MQL execution,
//! and cursor-based streaming read/import.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::TryStreamExt;
use manta_core::classifier::mongo::{MqlChainCall, MqlTarget, parse_mql_call_and_chains};
use manta_core::classifier::mql_relax::normalize_relaxed_mql_json;
use manta_core::connection::{ConnectionConfig, EngineKind, EngineOptions, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, ColumnInfo, DataModel, DriverAdapter, DriverCapabilities, FailedRow, ImportBatchMsg,
    ImportedRow, IndexInfo, ObjectSchema, PageRequest, QueryResult, ReadBatch, ReadSource,
    RowErrorPolicy, RowImportOutcome, RowImportPlan, RowImportProgress, RowMutation,
    SchemaSummary, SortDirection, SortSpec, Value,
};
use manta_core::{MantaError, Result};
use mongodb::bson::{self, Bson, Document, doc};
use mongodb::error::{ErrorKind, InsertManyError};
use mongodb::options::{
    ClientOptions, Credential, IndexOptions, ReadPreference, ReturnDocument, SelectionCriteria,
    ServerAddress, Tls, TlsOptions,
};
use mongodb::{Client, IndexModel};

use crate::ssh::{ActiveTunnel, SshTunnelManager};

const DEFAULT_MONGO_PORT: u16 = 27017;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

const READ_ONLY_RUN_COMMANDS: &[&str] = &[
    "ping",
    "hello",
    "isMaster",
    "ismaster",
    "serverStatus",
    "dbStats",
    "collStats",
    "listCollections",
    "listDatabases",
    "buildInfo",
    "connectionStatus",
    "usersInfo",
    "rolesInfo",
    "listIndexes",
];

const READ_ONLY_ADMIN_COMMANDS: &[&str] = &[
    "ping",
    "hello",
    "isMaster",
    "ismaster",
    "serverStatus",
    "buildInfo",
    "hostInfo",
    "listDatabases",
    "currentOp",
    "connectionStatus",
    "usersInfo",
    "rolesInfo",
];

/// Parsed MongoDB shell-style MQL command (`db.<collection>.<op>(args...)`, `db.runCommand(...)`,
/// `db.adminCommand(...)`, or `db.createCollection(...)`).
#[derive(Debug, Clone, PartialEq)]
pub enum MqlCommand {
    Find {
        collection: String,
        filter: Document,
        projection: Option<Document>,
        sort: Option<Document>,
        skip: Option<u64>,
        limit: Option<i64>,
        max_time_ms: Option<u64>,
        explain: Option<String>,
        one: bool,
    },
    Count {
        collection: String,
        filter: Document,
        explain: Option<String>,
    },
    EstimatedCount {
        collection: String,
    },
    Aggregate {
        collection: String,
        pipeline: Vec<Document>,
        explain: Option<String>,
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
    FindOneAndUpdate {
        collection: String,
        filter: Document,
        update: Document,
        options: Option<Document>,
    },
    FindOneAndReplace {
        collection: String,
        filter: Document,
        replacement: Document,
        options: Option<Document>,
    },
    FindOneAndDelete {
        collection: String,
        filter: Document,
        options: Option<Document>,
    },
    CreateCollection {
        collection: String,
        options: Option<Document>,
    },
    DropCollection {
        collection: String,
    },
    RenameCollection {
        collection: String,
        new_name: String,
        drop_target: bool,
    },
    CreateIndex {
        collection: String,
        keys: Document,
        options: Option<Document>,
    },
    DropIndex {
        collection: String,
        index_name: String,
    },
    ListIndexes {
        collection: String,
    },
    CollStats {
        collection: String,
    },
    Validate {
        collection: String,
        options: Option<Document>,
    },
    AdminCommand {
        command: Document,
    },
    RunCommand {
        command: Document,
    },
}

impl MqlCommand {
    /// Returns true when the command performs no writes or side effects.
    ///
    /// Kept strictly aligned with `manta_core::classifier::mongo::classify_mongo`.
    pub fn is_read_only(&self) -> bool {
        match self {
            Self::Find { .. }
            | Self::Count { .. }
            | Self::EstimatedCount { .. }
            | Self::Distinct { .. }
            | Self::ListIndexes { .. }
            | Self::CollStats { .. } => true,
            // Write pipelines (`$out` / `$merge`) remain writes even when chained with `.explain(...)`.
            Self::Aggregate { pipeline, .. } => !pipeline
                .iter()
                .any(|stage| stage.contains_key("$out") || stage.contains_key("$merge")),
            Self::Validate { options, .. } => options
                .as_ref()
                .and_then(|o| o.get("repair"))
                .is_none_or(|v| matches!(v, Bson::Boolean(false))),
            Self::AdminCommand { command } => command
                .keys()
                .next()
                .map(|k| READ_ONLY_ADMIN_COMMANDS.contains(&k.as_str()))
                .unwrap_or(false),
            Self::RunCommand { command } => is_read_only_run_command_doc(command),
            Self::InsertOne { .. }
            | Self::InsertMany { .. }
            | Self::Update { .. }
            | Self::ReplaceOne { .. }
            | Self::Delete { .. }
            | Self::FindOneAndUpdate { .. }
            | Self::FindOneAndReplace { .. }
            | Self::FindOneAndDelete { .. }
            | Self::CreateCollection { .. }
            | Self::DropCollection { .. }
            | Self::RenameCollection { .. }
            | Self::CreateIndex { .. }
            | Self::DropIndex { .. } => false,
        }
    }
}

fn is_read_only_run_command_doc(command: &Document) -> bool {
    let Some(first_key) = command.keys().next() else {
        return false;
    };
    match first_key.as_str() {
        "explain" => {
            let Ok(inner) = command.get_document("explain") else {
                return false;
            };
            let Some(inner_cmd) = inner.keys().next() else {
                return false;
            };
            match inner_cmd.as_str() {
                "find" | "count" | "distinct" => true,
                "aggregate" => {
                    let Ok(stages) = inner.get_array("pipeline") else {
                        return false;
                    };
                    !stages.iter().any(|stage| {
                        stage
                            .as_document()
                            .is_some_and(|d| d.contains_key("$out") || d.contains_key("$merge"))
                    })
                }
                _ => false,
            }
        }
        "validate" => command
            .get("repair")
            .is_none_or(|v| matches!(v, Bson::Boolean(false))),
        other => READ_ONLY_RUN_COMMANDS.contains(&other),
    }
}

/// Parses a MongoDB shell-style query using the shared MQL call/chain parser and relaxed JSON
/// normalizer from `manta-core`.
pub fn parse_mql_command(input: &str) -> Result<MqlCommand> {
    let parsed = parse_mql_call_and_chains(input).map_err(MantaError::QueryRejected)?;

    match parsed.target {
        MqlTarget::RunCommand => {
            if !parsed.chains.is_empty() {
                return Err(MantaError::QueryRejected(
                    "cursor chains are not supported on `db.runCommand`".into(),
                ));
            }
            if parsed.args.len() != 1 {
                return Err(MantaError::QueryRejected(
                    "`db.runCommand` expects a single command object argument".into(),
                ));
            }
            let command = parse_extjson_doc(&parsed.args[0])?;
            Ok(MqlCommand::RunCommand { command })
        }
        MqlTarget::AdminCommand => {
            if !parsed.chains.is_empty() {
                return Err(MantaError::QueryRejected(
                    "cursor chains are not supported on `db.adminCommand`".into(),
                ));
            }
            if parsed.args.len() != 1 {
                return Err(MantaError::QueryRejected(
                    "`db.adminCommand` expects a single command object argument".into(),
                ));
            }
            let command = parse_extjson_doc(&parsed.args[0])?;
            Ok(MqlCommand::AdminCommand { command })
        }
        MqlTarget::CreateCollection => {
            if !parsed.chains.is_empty() {
                return Err(MantaError::QueryRejected(
                    "cursor chains are not supported on `db.createCollection`".into(),
                ));
            }
            let name = parse_mql_string_arg(
                parsed.args.first().map(String::as_str),
                "createCollection requires a collection name",
            )?;
            let options = match parsed.args.get(1) {
                Some(a) if !a.is_empty() => Some(parse_extjson_doc(a)?),
                _ => None,
            };
            Ok(MqlCommand::CreateCollection {
                collection: name,
                options,
            })
        }
        MqlTarget::Collection { collection, op } => {
            parse_collection_mql(collection, op, &parsed.args, &parsed.chains)
        }
    }
}

fn parse_collection_mql(
    collection: String,
    op: &str,
    args: &[String],
    chains: &[MqlChainCall<'_>],
) -> Result<MqlCommand> {
    match op {
        "find" | "findOne" => {
            let one = op == "findOne";
            if one && !chains.is_empty() {
                return Err(MantaError::QueryRejected(
                    "cursor chains are not supported on `findOne`".into(),
                ));
            }
            let filter = match args.first() {
                Some(a) if !a.is_empty() => parse_extjson_doc(a)?,
                _ => Document::new(),
            };
            let mut projection = match args.get(1) {
                Some(a) if !a.is_empty() => Some(parse_extjson_doc(a)?),
                _ => None,
            };
            let mut sort = None;
            let mut skip = None;
            let mut limit = None;
            let mut max_time_ms = None;
            let mut explain = None;

            for chain in chains {
                match chain.method {
                    "sort" => {
                        let arg = require_single_arg(chain)?;
                        sort = Some(parse_extjson_doc(arg)?);
                    }
                    "projection" => {
                        let arg = require_single_arg(chain)?;
                        projection = Some(parse_extjson_doc(arg)?);
                    }
                    "skip" => {
                        let arg = require_single_arg(chain)?;
                        skip = Some(parse_u64_arg(arg, "skip")?);
                    }
                    "limit" => {
                        let arg = require_single_arg(chain)?;
                        let n = parse_u64_arg(arg, "limit")?;
                        limit = Some(i64::try_from(n).map_err(|_| {
                            MantaError::QueryRejected("`.limit()` value out of range".into())
                        })?);
                    }
                    "maxTimeMS" => {
                        let arg = require_single_arg(chain)?;
                        max_time_ms = Some(parse_u64_arg(arg, "maxTimeMS")?);
                    }
                    "explain" => {
                        if chain.args.len() > 1 {
                            return Err(MantaError::QueryRejected(
                                "`.explain()` accepts at most one verbosity argument".into(),
                            ));
                        }
                        explain = Some(parse_explain_verbosity(
                            chain.args.first().map(String::as_str),
                        )?);
                    }
                    other => {
                        return Err(MantaError::QueryRejected(format!(
                            "unsupported cursor chain `.{other}()` on `{op}`"
                        )));
                    }
                }
            }

            Ok(MqlCommand::Find {
                collection,
                filter,
                projection,
                sort,
                skip,
                limit,
                max_time_ms,
                explain,
                one,
            })
        }
        "countDocuments" | "count" => {
            let filter = match args.first() {
                Some(a) if !a.is_empty() => parse_extjson_doc(a)?,
                _ => Document::new(),
            };
            let mut explain = None;
            for chain in chains {
                match chain.method {
                    "explain" => {
                        if chain.args.len() > 1 {
                            return Err(MantaError::QueryRejected(
                                "`.explain()` accepts at most one verbosity argument".into(),
                            ));
                        }
                        explain = Some(parse_explain_verbosity(
                            chain.args.first().map(String::as_str),
                        )?);
                    }
                    other => {
                        return Err(MantaError::QueryRejected(format!(
                            "unsupported cursor chain `.{other}()` on `{op}`"
                        )));
                    }
                }
            }
            Ok(MqlCommand::Count {
                collection,
                filter,
                explain,
            })
        }
        "estimatedDocumentCount" => {
            reject_chains(op, chains)?;
            Ok(MqlCommand::EstimatedCount { collection })
        }
        "aggregate" => {
            let raw = args.first().map(String::as_str).unwrap_or("[]");
            let pipeline = parse_extjson_doc_array(raw, "aggregate pipeline")?;
            let mut explain = None;
            for chain in chains {
                match chain.method {
                    "explain" => {
                        if chain.args.len() > 1 {
                            return Err(MantaError::QueryRejected(
                                "`.explain()` accepts at most one verbosity argument".into(),
                            ));
                        }
                        explain = Some(parse_explain_verbosity(
                            chain.args.first().map(String::as_str),
                        )?);
                    }
                    other => {
                        return Err(MantaError::QueryRejected(format!(
                            "unsupported cursor chain `.{other}()` on `aggregate`"
                        )));
                    }
                }
            }
            Ok(MqlCommand::Aggregate {
                collection,
                pipeline,
                explain,
            })
        }
        "distinct" => {
            reject_chains(op, chains)?;
            let field = parse_mql_string_arg(
                args.first().map(String::as_str),
                "distinct requires a field name",
            )?;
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
            reject_chains(op, chains)?;
            let doc = parse_extjson_doc(args.first().map(String::as_str).unwrap_or(""))?;
            Ok(MqlCommand::InsertOne { collection, doc })
        }
        "insertMany" => {
            reject_chains(op, chains)?;
            let raw = args.first().map(String::as_str).unwrap_or("[]");
            let docs = parse_extjson_doc_array(raw, "insertMany")?;
            Ok(MqlCommand::InsertMany { collection, docs })
        }
        "updateOne" | "updateMany" => {
            reject_chains(op, chains)?;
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
            reject_chains(op, chains)?;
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
            reject_chains(op, chains)?;
            let filter = parse_extjson_doc(args.first().map(String::as_str).unwrap_or(""))?;
            Ok(MqlCommand::Delete {
                collection,
                filter,
                many: op == "deleteMany",
            })
        }
        "findOneAndUpdate" => {
            reject_chains(op, chains)?;
            if args.len() < 2 {
                return Err(MantaError::QueryRejected(
                    "findOneAndUpdate requires (filter, update) JSON arguments".into(),
                ));
            }
            let options = match args.get(2) {
                Some(a) if !a.is_empty() => Some(parse_extjson_doc(a)?),
                _ => None,
            };
            Ok(MqlCommand::FindOneAndUpdate {
                collection,
                filter: parse_extjson_doc(&args[0])?,
                update: parse_extjson_doc(&args[1])?,
                options,
            })
        }
        "findOneAndReplace" => {
            reject_chains(op, chains)?;
            if args.len() < 2 {
                return Err(MantaError::QueryRejected(
                    "findOneAndReplace requires (filter, replacement) JSON arguments".into(),
                ));
            }
            let options = match args.get(2) {
                Some(a) if !a.is_empty() => Some(parse_extjson_doc(a)?),
                _ => None,
            };
            Ok(MqlCommand::FindOneAndReplace {
                collection,
                filter: parse_extjson_doc(&args[0])?,
                replacement: parse_extjson_doc(&args[1])?,
                options,
            })
        }
        "findOneAndDelete" => {
            reject_chains(op, chains)?;
            let filter = parse_extjson_doc(args.first().map(String::as_str).unwrap_or("{}"))?;
            let options = match args.get(1) {
                Some(a) if !a.is_empty() => Some(parse_extjson_doc(a)?),
                _ => None,
            };
            Ok(MqlCommand::FindOneAndDelete {
                collection,
                filter,
                options,
            })
        }
        "drop" => {
            reject_chains(op, chains)?;
            Ok(MqlCommand::DropCollection { collection })
        }
        "renameCollection" => {
            reject_chains(op, chains)?;
            let new_name = parse_mql_string_arg(
                args.first().map(String::as_str),
                "renameCollection requires a target collection name",
            )?;
            let drop_target = match args.get(1) {
                Some(a) if !a.is_empty() => {
                    let norm =
                        normalize_relaxed_mql_json(a).map_err(MantaError::QueryRejected)?;
                    serde_json::from_str::<bool>(&norm).map_err(|_| {
                        MantaError::QueryRejected(
                            "renameCollection dropTarget argument must be a boolean".into(),
                        )
                    })?
                }
                _ => false,
            };
            Ok(MqlCommand::RenameCollection {
                collection,
                new_name,
                drop_target,
            })
        }
        "createIndex" => {
            reject_chains(op, chains)?;
            let keys_raw = args.first().map(String::as_str).ok_or_else(|| {
                MantaError::QueryRejected("createIndex requires a key specification object".into())
            })?;
            let keys = parse_extjson_doc(keys_raw)?;
            let options = match args.get(1) {
                Some(a) if !a.is_empty() => Some(parse_extjson_doc(a)?),
                _ => None,
            };
            Ok(MqlCommand::CreateIndex {
                collection,
                keys,
                options,
            })
        }
        "dropIndex" => {
            reject_chains(op, chains)?;
            let index_name = parse_mql_string_arg(
                args.first().map(String::as_str),
                "dropIndex requires an index name string",
            )?;
            Ok(MqlCommand::DropIndex {
                collection,
                index_name,
            })
        }
        "getIndexes" | "listIndexes" => {
            reject_chains(op, chains)?;
            Ok(MqlCommand::ListIndexes { collection })
        }
        "stats" => {
            reject_chains(op, chains)?;
            Ok(MqlCommand::CollStats { collection })
        }
        "validate" => {
            reject_chains(op, chains)?;
            let options = match args.first() {
                Some(a) if !a.is_empty() => Some(parse_extjson_doc(a)?),
                _ => None,
            };
            Ok(MqlCommand::Validate {
                collection,
                options,
            })
        }
        other => Err(MantaError::QueryRejected(format!(
            "unsupported MQL operation `{other}`"
        ))),
    }
}

fn reject_chains(op: &str, chains: &[MqlChainCall<'_>]) -> Result<()> {
    if !chains.is_empty() {
        return Err(MantaError::QueryRejected(format!(
            "cursor chains are not supported on `{op}`"
        )));
    }
    Ok(())
}

fn require_single_arg<'a>(chain: &'a MqlChainCall<'a>) -> Result<&'a str> {
    if chain.args.len() != 1 || chain.args[0].is_empty() {
        return Err(MantaError::QueryRejected(format!(
            "`.{}()` requires a single argument",
            chain.method
        )));
    }
    Ok(&chain.args[0])
}

fn parse_u64_arg(raw: &str, name: &str) -> Result<u64> {
    let norm = normalize_relaxed_mql_json(raw).map_err(MantaError::QueryRejected)?;
    let val: serde_json::Value = serde_json::from_str(&norm).map_err(|_| {
        MantaError::QueryRejected(format!("`.{name}()` requires a non-negative integer"))
    })?;
    val.as_u64().ok_or_else(|| {
        MantaError::QueryRejected(format!("`.{name}()` requires a non-negative integer"))
    })
}

fn parse_explain_verbosity(arg: Option<&str>) -> Result<String> {
    let Some(raw) = arg.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok("queryPlanner".to_string());
    };
    let norm = normalize_relaxed_mql_json(raw).map_err(MantaError::QueryRejected)?;
    let val: serde_json::Value = serde_json::from_str(&norm).map_err(|_| {
        MantaError::QueryRejected("invalid `.explain(...)` verbosity argument".into())
    })?;
    match val {
        serde_json::Value::Bool(true) => Ok("executionStats".to_string()),
        serde_json::Value::Bool(false) => Ok("queryPlanner".to_string()),
        serde_json::Value::String(s)
            if matches!(
                s.as_str(),
                "queryPlanner" | "executionStats" | "allPlansExecution"
            ) =>
        {
            Ok(s)
        }
        _ => Err(MantaError::QueryRejected(
            "`.explain(...)` verbosity must be `queryPlanner`, `executionStats`, `allPlansExecution`, or boolean"
                .into(),
        )),
    }
}

fn parse_mql_string_arg(arg: Option<&str>, err_msg: &str) -> Result<String> {
    let raw = arg
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| MantaError::QueryRejected(err_msg.into()))?;
    let norm = normalize_relaxed_mql_json(raw).map_err(MantaError::QueryRejected)?;
    let val: serde_json::Value = serde_json::from_str(&norm)
        .map_err(|_| MantaError::QueryRejected(err_msg.into()))?;
    let s = val
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| MantaError::QueryRejected(err_msg.into()))?;
    Ok(s.to_string())
}

fn parse_extjson_doc_array(raw: &str, label: &str) -> Result<Vec<Document>> {
    let norm = normalize_relaxed_mql_json(raw).map_err(MantaError::QueryRejected)?;
    serde_json::from_str::<Vec<Document>>(&norm)
        .map_err(|e| MantaError::QueryRejected(format!("{label} must be a JSON array of objects: {e}")))
}

/// Returns `true` when `input` parses as a read-only MongoDB MQL command.
pub fn is_read_only_mql(input: &str) -> bool {
    parse_mql_command(input)
        .map(|cmd| cmd.is_read_only())
        .unwrap_or(false)
}

/// Parses a relaxed or strict Extended JSON object string into a BSON `Document`,
/// preserving exact source key order (critical for MongoDB command dispatch, compound
/// index specs, and multi-key sort documents).
pub fn parse_extjson_doc(raw: &str) -> Result<Document> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Document::new());
    }
    let normalized = normalize_relaxed_mql_json(trimmed).map_err(MantaError::QueryRejected)?;
    serde_json::from_str::<Document>(&normalized)
        .map_err(|e| MantaError::QueryRejected(format!("invalid Extended JSON document: {e}")))
}

fn json_value_to_doc(val: &serde_json::Value) -> Result<Document> {
    let bson = Bson::try_from(val.clone()).map_err(|e| {
        MantaError::QueryRejected(format!("invalid Extended JSON BSON value: {e}"))
    })?;
    bson.as_document()
        .cloned()
        .ok_or_else(|| MantaError::QueryRejected("expected a JSON object document".into()))
}

fn value_to_bson(val: &Value) -> Result<Bson> {
    match val {
        Value::Null => Ok(Bson::Null),
        Value::Bool(b) => Ok(Bson::Boolean(*b)),
        Value::Int(i) => Ok(Bson::Int64(*i)),
        Value::Float(f) => Ok(Bson::Double(*f)),
        Value::Text(s) => Ok(Bson::String(s.clone())),
        Value::Bytes(bytes) => Ok(Bson::Binary(bson::Binary {
            subtype: bson::spec::BinarySubtype::Generic,
            bytes: bytes.clone(),
        })),
        Value::Json(j) => Bson::try_from(j.clone()).map_err(|e| {
            MantaError::QueryRejected(format!("invalid Extended JSON BSON value: {e}"))
        }),
    }
}

/// Parses a document `_id` `Value` back into exact `Bson`.
///
/// Inspects `Value::Json` first without guessing `ObjectId` on plain JSON strings, so a
/// 24-hex string `_id` (`Value::Json(json!("507f..."))`) stays `Bson::String` while an
/// `ObjectId` (`Value::Json(json!({"$oid": "507f..."}))`) becomes `Bson::ObjectId`.
pub fn parse_extjson_id(val: &Value) -> Result<Bson> {
    match val {
        Value::Json(j) => Bson::try_from(j.clone())
            .map_err(|e| MantaError::QueryRejected(format!("invalid _id value: {e}"))),
        Value::Int(i) => Ok(Bson::Int64(*i)),
        Value::Float(f) => Ok(Bson::Double(*f)),
        Value::Bool(b) => Ok(Bson::Boolean(*b)),
        Value::Null => Ok(Bson::Null),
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

fn bson_id_to_canonical_value(id: Option<&Bson>) -> Value {
    match id {
        None => Value::Null,
        Some(other) => Value::Json(other.clone().into_canonical_extjson()),
    }
}

/// Update plan derived from a [`CellEdit`] for MongoDB `apply_mutations`.
#[derive(Debug, Clone, PartialEq)]
pub enum MongoMutationPlan {
    /// Whole-document replacement (`replace_one`) when editing the synthetic `document` column.
    Replace(Document),
    /// Field-level atomic patch (`update_one` with `$set` / `$unset`) for dot-path edits.
    Patch { set: Document, unset: Document },
}

/// Translates a [`CellEdit`] into either a full-document `Replace` or a field-level `$set`/`$unset`
/// `Patch`, preserving Canonical Extended JSON BSON types.
pub fn build_mongo_update_doc(edit: &CellEdit) -> Result<MongoMutationPlan> {
    if edit.column == "document" {
        if !edit.unset_columns.is_empty() || !edit.extra_sets.is_empty() {
            return Err(MantaError::QueryRejected(
                "cannot combine full-document `document` replacement with field-level `$set`/`$unset` edits"
                    .into(),
            ));
        }
        let replacement = match &edit.new_value {
            Value::Json(j) => json_value_to_doc(j)?,
            Value::Text(s) => parse_extjson_doc(s)?,
            other => parse_extjson_doc(&other.to_string())?,
        };
        return Ok(MongoMutationPlan::Replace(replacement));
    }

    let mut set = Document::new();
    let mut unset = Document::new();

    if !edit.column.is_empty() {
        if edit.column == "_id" {
            return Err(MantaError::QueryRejected(
                "cannot modify immutable `_id` field via `$set`".into(),
            ));
        }
        set.insert(edit.column.clone(), value_to_bson(&edit.new_value)?);
    }

    for (col, val) in &edit.extra_sets {
        if col == "document" {
            return Err(MantaError::QueryRejected(
                "cannot combine full-document `document` replacement with field-level `$set`/`$unset` edits"
                    .into(),
            ));
        }
        if col == "_id" {
            return Err(MantaError::QueryRejected(
                "cannot modify immutable `_id` field via `$set`".into(),
            ));
        }
        set.insert(col.clone(), value_to_bson(val)?);
    }

    for col in &edit.unset_columns {
        if col == "_id" {
            return Err(MantaError::QueryRejected(
                "cannot unset immutable `_id` field".into(),
            ));
        }
        set.remove(col);
        unset.insert(col.clone(), "");
    }

    if set.is_empty() && unset.is_empty() {
        return Err(MantaError::QueryRejected(
            "MongoDB patch update requires at least one field to `$set` or `$unset`".into(),
        ));
    }

    Ok(MongoMutationPlan::Patch { set, unset })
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

/// Converts MongoDB BSON documents into a 2-column `(_id, document)` [`QueryResult`].
///
/// When `canonical == true`, both `_id` and `document` use lossless Canonical Extended JSON
/// (`Value::Json(id.into_canonical_extjson())`) so 24-hex string `_id`s and numeric BSON types
/// (`Int32`, `Int64`, `Double`, `Decimal128`) round-trip faithfully.
pub fn docs_to_query_result_with_mode(
    docs: Vec<Document>,
    elapsed_ms: u64,
    total_count: Option<u64>,
    truncated: bool,
    canonical: bool,
) -> QueryResult {
    let rows: Vec<Vec<Value>> = docs
        .into_iter()
        .map(|d| {
            if canonical {
                let id = bson_id_to_canonical_value(d.get("_id"));
                let json = Bson::Document(d).into_canonical_extjson();
                vec![id, Value::Json(json)]
            } else {
                let id = bson_id_to_value(d.get("_id"));
                let json = Bson::Document(d).into_relaxed_extjson();
                vec![id, Value::Json(json)]
            }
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

fn docs_to_query_result(
    docs: Vec<Document>,
    elapsed_ms: u64,
    total_count: Option<u64>,
    truncated: bool,
) -> QueryResult {
    docs_to_query_result_with_mode(docs, elapsed_ms, total_count, truncated, false)
}

fn sort_specs_to_doc(sort: &[SortSpec]) -> Option<Document> {
    if sort.is_empty() {
        return None;
    }
    let mut sort_doc = Document::new();
    for s in sort {
        let dir = if s.direction == SortDirection::Desc {
            -1
        } else {
            1
        };
        sort_doc.insert(s.column.clone(), dir);
    }
    Some(sort_doc)
}

fn bson_as_u64(v: &Bson) -> Option<u64> {
    match v {
        Bson::Int32(i) if *i >= 0 => Some(*i as u64),
        Bson::Int64(i) if *i >= 0 => Some(*i as u64),
        _ => None,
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

#[derive(Debug, Clone)]
struct MongoConnectPlan {
    use_srv: bool,
    additional_hosts: Vec<ServerAddress>,
    auth_source: Option<String>,
    replica_set: Option<String>,
    read_preference: Option<ReadPreference>,
}

fn has_tunnel_or_proxy(cfg: &ConnectionConfig) -> bool {
    cfg.ssh.is_some()
        || cfg.ssh_profile_id.is_some()
        || cfg.tunnel_command.is_some()
        || cfg.socks5_proxy.is_some()
}

fn parse_read_preference(raw: &str) -> Result<ReadPreference> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "primary" => Ok(ReadPreference::Primary),
        "primarypreferred" | "primary_preferred" => {
            Ok(ReadPreference::PrimaryPreferred { options: None })
        }
        "secondary" => Ok(ReadPreference::Secondary { options: None }),
        "secondarypreferred" | "secondary_preferred" => {
            Ok(ReadPreference::SecondaryPreferred { options: None })
        }
        "nearest" => Ok(ReadPreference::Nearest { options: None }),
        other => Err(MantaError::Connection(format!(
            "unsupported MongoDB readPreference `{other}` (expected primary, primaryPreferred, secondary, secondaryPreferred, or nearest)"
        ))),
    }
}

fn parse_additional_hosts(entries: &[String]) -> Result<Vec<ServerAddress>> {
    let mut out = Vec::new();
    for raw in entries {
        for part in raw.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let addr = if let Some(rest) = trimmed.strip_prefix('[') {
                let Some(end) = rest.find(']') else {
                    return Err(MantaError::Connection(format!(
                        "invalid IPv6 host in additional_hosts: `{trimmed}`"
                    )));
                };
                let host = rest[..end].to_string();
                let after = &rest[end + 1..];
                let port = if let Some(p_str) = after.strip_prefix(':') {
                    p_str.parse::<u16>().map_err(|_| {
                        MantaError::Connection(format!(
                            "invalid port in additional_hosts entry `{trimmed}`"
                        ))
                    })?
                } else if after.is_empty() {
                    DEFAULT_MONGO_PORT
                } else {
                    return Err(MantaError::Connection(format!(
                        "invalid additional_hosts entry `{trimmed}`"
                    )));
                };
                ServerAddress::Tcp {
                    host,
                    port: Some(port),
                }
            } else if let Some((h, p_str)) = trimmed.rsplit_once(':') {
                if h.is_empty() {
                    return Err(MantaError::Connection(format!(
                        "missing host in additional_hosts entry `{trimmed}`"
                    )));
                }
                let port = p_str.parse::<u16>().map_err(|_| {
                    MantaError::Connection(format!(
                        "invalid port in additional_hosts entry `{trimmed}`"
                    ))
                })?;
                ServerAddress::Tcp {
                    host: h.to_string(),
                    port: Some(port),
                }
            } else {
                ServerAddress::Tcp {
                    host: trimmed.to_string(),
                    port: Some(DEFAULT_MONGO_PORT),
                }
            };
            out.push(addr);
        }
    }
    Ok(out)
}

fn validate_mongo_connect_options(cfg: &ConnectionConfig) -> Result<MongoConnectPlan> {
    let (use_srv, raw_additional, auth_source, replica_set, read_pref_raw) =
        match &cfg.engine_options {
            Some(EngineOptions::MongoDb {
                use_srv,
                additional_hosts,
                auth_source,
                replica_set,
                read_preference,
            }) => (
                *use_srv,
                additional_hosts.as_slice(),
                auth_source
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                replica_set
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                read_preference
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ),
            _ => (false, &[][..], None, None, None),
        };

    let additional_hosts = parse_additional_hosts(raw_additional)?;
    let read_preference = match read_pref_raw {
        Some(rp) => Some(parse_read_preference(rp)?),
        None => None,
    };

    if use_srv {
        if has_tunnel_or_proxy(cfg) {
            return Err(MantaError::Connection(
                "MongoDB SRV (`mongodb+srv://`) cannot be combined with an SSH tunnel or proxy"
                    .into(),
            ));
        }
        if !additional_hosts.is_empty() {
            return Err(MantaError::Connection(
                "MongoDB SRV (`mongodb+srv://`) cannot be combined with additional hosts".into(),
            ));
        }
        if cfg.port.is_some() {
            return Err(MantaError::Connection(
                "MongoDB SRV (`mongodb+srv://`) cannot specify an explicit port".into(),
            ));
        }
    } else if !additional_hosts.is_empty() && has_tunnel_or_proxy(cfg) {
        return Err(MantaError::Connection(
            "MongoDB multi-host seedlist cannot be combined with an SSH tunnel or proxy".into(),
        ));
    }

    Ok(MongoConnectPlan {
        use_srv,
        additional_hosts,
        auth_source,
        replica_set,
        read_preference,
    })
}

fn imported_row_to_bson_doc(columns: &[String], row: &ImportedRow) -> Result<Document> {
    if columns.len() == 1 && columns[0] == "document" {
        let val = row.values.first().ok_or_else(|| {
            MantaError::QueryRejected(format!("row {} missing `document` value", row.row_number))
        })?;
        return match val {
            Value::Json(j) => json_value_to_doc(j),
            Value::Text(s) => parse_extjson_doc(s),
            other => parse_extjson_doc(&other.to_string()),
        };
    }

    let mut doc = Document::new();
    for (col, val) in columns.iter().zip(row.values.iter()) {
        let bson_val = if col == "_id" {
            parse_extjson_id(val)?
        } else {
            value_to_bson(val)?
        };
        doc.insert(col.clone(), bson_val);
    }
    Ok(doc)
}

/// Async MongoDB adapter backed by `mongodb::Client`.
pub struct MongoDbDriver {
    client: Client,
    default_database: String,
    _tunnel: Option<ActiveTunnel>,
}

impl MongoDbDriver {
    /// Connects to MongoDB (SRV, multi-host, or single-host with optional SSH tunnel and/or TLS)
    /// and verifies connectivity with `ping`.
    pub async fn connect(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
    ) -> Result<Self> {
        let plan = validate_mongo_connect_options(cfg)?;

        let host = cfg
            .host
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .unwrap_or("127.0.0.1")
            .to_string();

        let (mut opts, tunnel) = if plan.use_srv {
            // Attach credentials programmatically below so secrets never appear in URI strings/logs.
            let srv_uri = format!("mongodb+srv://{host}/");
            let opts = ClientOptions::parse(&srv_uri).await.map_err(mongo_err)?;
            (opts, None)
        } else if !plan.additional_hosts.is_empty() {
            let port = cfg.port.unwrap_or(DEFAULT_MONGO_PORT);
            let mut hosts = Vec::with_capacity(1 + plan.additional_hosts.len());
            hosts.push(ServerAddress::Tcp {
                host,
                port: Some(port),
            });
            hosts.extend(plan.additional_hosts);
            let opts = ClientOptions::builder()
                .hosts(hosts)
                .direct_connection(false)
                .build();
            (opts, None)
        } else {
            let port = cfg.port.unwrap_or(DEFAULT_MONGO_PORT);
            let tunnel = ssh.open_for_connection(cfg, secrets, &host, port).await?;
            let (connect_host, connect_port) = match &tunnel {
                Some(t) => ("127.0.0.1".to_string(), t.local_port()),
                None => (host, port),
            };
            let opts = ClientOptions::builder()
                .hosts(vec![ServerAddress::Tcp {
                    host: connect_host,
                    port: Some(connect_port),
                }])
                .direct_connection(tunnel.is_some())
                .build();
            (opts, tunnel)
        };

        opts.connect_timeout = Some(CONNECT_TIMEOUT);
        opts.server_selection_timeout = Some(CONNECT_TIMEOUT);

        if let Some(rs) = plan.replica_set {
            opts.repl_set_name = Some(rs);
        }
        if let Some(rp) = plan.read_preference {
            opts.selection_criteria = Some(SelectionCriteria::ReadPreference(rp));
        }

        let username = cfg
            .username
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(str::to_string);
        if username.is_some() || secrets.password.is_some() {
            let source = plan
                .auth_source
                .or_else(|| opts.credential.as_ref().and_then(|c| c.source.clone()))
                .or_else(|| Some("admin".to_string()));
            opts.credential = Some(
                Credential::builder()
                    .username(username)
                    .password(secrets.password.clone())
                    .source(source)
                    .build(),
            );
        }

        if cfg.tls.enabled {
            let tls_opts = TlsOptions::builder()
                .ca_file_path(cfg.tls.ca_cert_path.clone())
                .cert_key_file_path(cfg.tls.client_cert_path.clone())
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

        // Ping `admin` first, falling back to `default_database` for restricted DB-scoped users.
        let admin_ping = client
            .database("admin")
            .run_command(doc! { "ping": 1 })
            .await;
        if let Err(admin_err) = admin_ping {
            if default_database == "admin" {
                return Err(mongo_err(admin_err));
            }
            client
                .database(&default_database)
                .run_command(doc! { "ping": 1 })
                .await
                .map_err(mongo_err)?;
        }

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
        let db_name = self.db_name(database);
        let db = self.client.database(db_name);
        match cmd {
            MqlCommand::Find {
                collection,
                filter,
                projection,
                sort,
                skip,
                limit: query_limit,
                max_time_ms,
                explain,
                one,
            } => {
                if let Some(verbosity) = explain {
                    let mut inner = doc! { "find": collection, "filter": filter };
                    if let Some(proj) = projection {
                        inner.insert("projection", proj);
                    }
                    if let Some(s) = sort {
                        inner.insert("sort", s);
                    }
                    if let Some(sk) = skip {
                        inner.insert("skip", sk as i64);
                    }
                    if let Some(lim) = query_limit {
                        inner.insert("limit", lim);
                    }
                    if let Some(ms) = max_time_ms {
                        inner.insert("maxTimeMS", ms as i64);
                    }
                    let res = db
                        .run_command(doc! { "explain": inner, "verbosity": verbosity })
                        .await
                        .map_err(mongo_err)?;
                    return Ok(docs_to_query_result(
                        vec![res],
                        start.elapsed().as_millis() as u64,
                        Some(1),
                        false,
                    ));
                }

                let coll = db.collection::<Document>(&collection);
                if one {
                    let mut action = coll.find_one(filter);
                    if let Some(proj) = projection {
                        action = action.projection(proj);
                    }
                    if let Some(s) = sort {
                        action = action.sort(s);
                    }
                    let found = action.await.map_err(mongo_err)?;
                    let docs = found.into_iter().collect();
                    return Ok(docs_to_query_result(
                        docs,
                        start.elapsed().as_millis() as u64,
                        None,
                        false,
                    ));
                }

                let default_cap = limit.unwrap_or(500);
                let effective_cap = match query_limit {
                    Some(ql) if ql > 0 => (ql as usize).min(default_cap),
                    _ => default_cap,
                };
                let mut action = coll.find(filter).limit((effective_cap + 1) as i64);
                if let Some(proj) = projection {
                    action = action.projection(proj);
                }
                if let Some(s) = sort {
                    action = action.sort(s);
                }
                if let Some(sk) = skip {
                    action = action.skip(sk);
                }
                if let Some(ms) = max_time_ms {
                    action = action.max_time(Duration::from_millis(ms));
                }
                let mut cursor = action.await.map_err(mongo_err)?;
                let mut docs = Vec::new();
                let mut truncated = false;
                while let Some(d) = cursor.try_next().await.map_err(mongo_err)? {
                    if docs.len() >= effective_cap {
                        truncated = query_limit
                            .map(|ql| ql <= 0 || (ql as usize) > effective_cap)
                            .unwrap_or(true);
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
            MqlCommand::Count {
                collection,
                filter,
                explain,
            } => {
                if let Some(verbosity) = explain {
                    let inner = doc! { "count": collection, "query": filter };
                    let res = db
                        .run_command(doc! { "explain": inner, "verbosity": verbosity })
                        .await
                        .map_err(mongo_err)?;
                    return Ok(docs_to_query_result(
                        vec![res],
                        start.elapsed().as_millis() as u64,
                        Some(1),
                        false,
                    ));
                }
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
            MqlCommand::EstimatedCount { collection } => {
                let count = db
                    .collection::<Document>(&collection)
                    .estimated_document_count()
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
                explain,
            } => {
                if let Some(verbosity) = explain {
                    let inner = doc! {
                        "aggregate": collection,
                        "pipeline": pipeline,
                        "cursor": {},
                    };
                    let res = db
                        .run_command(doc! { "explain": inner, "verbosity": verbosity })
                        .await
                        .map_err(mongo_err)?;
                    return Ok(docs_to_query_result(
                        vec![res],
                        start.elapsed().as_millis() as u64,
                        Some(1),
                        false,
                    ));
                }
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
            MqlCommand::FindOneAndUpdate {
                collection,
                filter,
                update,
                options,
            } => {
                let coll = db.collection::<Document>(&collection);
                let mut action = coll.find_one_and_update(filter, update);
                if let Some(opts) = options {
                    if let Ok(upsert) = opts.get_bool("upsert") {
                        action = action.upsert(upsert);
                    }
                    if let Ok(proj) = opts.get_document("projection") {
                        action = action.projection(proj.clone());
                    }
                    if let Ok(sort) = opts.get_document("sort") {
                        action = action.sort(sort.clone());
                    }
                    if let Some(rd) = parse_return_document_opt(&opts) {
                        action = action.return_document(rd);
                    }
                }
                let found = action.await.map_err(mongo_err)?;
                let affected = u64::from(found.is_some());
                let mut qr = docs_to_query_result(
                    found.into_iter().collect(),
                    start.elapsed().as_millis() as u64,
                    None,
                    false,
                );
                qr.rows_affected = affected;
                Ok(qr)
            }
            MqlCommand::FindOneAndReplace {
                collection,
                filter,
                replacement,
                options,
            } => {
                let coll = db.collection::<Document>(&collection);
                let mut action = coll.find_one_and_replace(filter, replacement);
                if let Some(opts) = options {
                    if let Ok(upsert) = opts.get_bool("upsert") {
                        action = action.upsert(upsert);
                    }
                    if let Ok(proj) = opts.get_document("projection") {
                        action = action.projection(proj.clone());
                    }
                    if let Ok(sort) = opts.get_document("sort") {
                        action = action.sort(sort.clone());
                    }
                    if let Some(rd) = parse_return_document_opt(&opts) {
                        action = action.return_document(rd);
                    }
                }
                let found = action.await.map_err(mongo_err)?;
                let affected = u64::from(found.is_some());
                let mut qr = docs_to_query_result(
                    found.into_iter().collect(),
                    start.elapsed().as_millis() as u64,
                    None,
                    false,
                );
                qr.rows_affected = affected;
                Ok(qr)
            }
            MqlCommand::FindOneAndDelete {
                collection,
                filter,
                options,
            } => {
                let coll = db.collection::<Document>(&collection);
                let mut action = coll.find_one_and_delete(filter);
                if let Some(opts) = options {
                    if let Ok(proj) = opts.get_document("projection") {
                        action = action.projection(proj.clone());
                    }
                    if let Ok(sort) = opts.get_document("sort") {
                        action = action.sort(sort.clone());
                    }
                }
                let found = action.await.map_err(mongo_err)?;
                let affected = u64::from(found.is_some());
                let mut qr = docs_to_query_result(
                    found.into_iter().collect(),
                    start.elapsed().as_millis() as u64,
                    None,
                    false,
                );
                qr.rows_affected = affected;
                Ok(qr)
            }
            MqlCommand::CreateCollection {
                collection,
                options,
            } => {
                let mut cmd = doc! { "create": collection };
                if let Some(opts) = options {
                    for (k, v) in opts {
                        cmd.insert(k, v);
                    }
                }
                let res = db.run_command(cmd).await.map_err(mongo_err)?;
                Ok(docs_to_query_result(
                    vec![res],
                    start.elapsed().as_millis() as u64,
                    Some(1),
                    false,
                ))
            }
            MqlCommand::DropCollection { collection } => {
                db.collection::<Document>(&collection)
                    .drop()
                    .await
                    .map_err(mongo_err)?;
                Ok(QueryResult {
                    rows_affected: 1,
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    ..Default::default()
                })
            }
            MqlCommand::RenameCollection {
                collection,
                new_name,
                drop_target,
            } => {
                let res = self
                    .client
                    .database("admin")
                    .run_command(doc! {
                        "renameCollection": format!("{db_name}.{collection}"),
                        "to": format!("{db_name}.{new_name}"),
                        "dropTarget": drop_target,
                    })
                    .await
                    .map_err(mongo_err)?;
                Ok(docs_to_query_result(
                    vec![res],
                    start.elapsed().as_millis() as u64,
                    Some(1),
                    false,
                ))
            }
            MqlCommand::CreateIndex {
                collection,
                keys,
                options,
            } => {
                let name = options
                    .as_ref()
                    .and_then(|o| o.get_str("name").ok())
                    .map(str::to_string);
                let unique = options.as_ref().and_then(|o| o.get_bool("unique").ok());
                let sparse = options.as_ref().and_then(|o| o.get_bool("sparse").ok());
                let expire_after = options
                    .as_ref()
                    .and_then(|o| o.get("expireAfterSeconds"))
                    .and_then(bson_as_u64)
                    .map(Duration::from_secs);
                let partial_filter_expression = options
                    .as_ref()
                    .and_then(|o| o.get_document("partialFilterExpression").ok())
                    .cloned();
                let idx_opts = IndexOptions::builder()
                    .name(name)
                    .unique(unique)
                    .sparse(sparse)
                    .expire_after(expire_after)
                    .partial_filter_expression(partial_filter_expression)
                    .build();
                let model = IndexModel::builder().keys(keys).options(idx_opts).build();
                let res = db
                    .collection::<Document>(&collection)
                    .create_index(model)
                    .await
                    .map_err(mongo_err)?;
                Ok(QueryResult {
                    columns: vec![ColumnInfo {
                        name: "index_name".into(),
                        data_type: "text".into(),
                        ..Default::default()
                    }],
                    rows: vec![vec![Value::Text(res.index_name)]],
                    rows_affected: 1,
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    ..Default::default()
                })
            }
            MqlCommand::DropIndex {
                collection,
                index_name,
            } => {
                db.collection::<Document>(&collection)
                    .drop_index(&index_name)
                    .await
                    .map_err(mongo_err)?;
                Ok(QueryResult {
                    rows_affected: 1,
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    ..Default::default()
                })
            }
            MqlCommand::ListIndexes { collection } => {
                let mut cur = db
                    .collection::<Document>(&collection)
                    .list_indexes()
                    .await
                    .map_err(mongo_err)?;
                let mut docs = Vec::new();
                while let Some(idx) = cur.try_next().await.map_err(mongo_err)? {
                    let mut d = doc! { "key": idx.keys };
                    if let Some(opts) = idx.options {
                        if let Some(name) = opts.name {
                            d.insert("name", name);
                        }
                        if let Some(unique) = opts.unique {
                            d.insert("unique", unique);
                        }
                        if let Some(sparse) = opts.sparse {
                            d.insert("sparse", sparse);
                        }
                        if let Some(ttl) = opts.expire_after {
                            d.insert("expireAfterSeconds", ttl.as_secs() as i64);
                        }
                        if let Some(pfe) = opts.partial_filter_expression {
                            d.insert("partialFilterExpression", pfe);
                        }
                    }
                    docs.push(d);
                }
                let total = Some(docs.len() as u64);
                Ok(docs_to_query_result(
                    docs,
                    start.elapsed().as_millis() as u64,
                    total,
                    false,
                ))
            }
            MqlCommand::CollStats { collection } => {
                let res = db
                    .run_command(doc! { "collStats": collection })
                    .await
                    .map_err(mongo_err)?;
                Ok(docs_to_query_result(
                    vec![res],
                    start.elapsed().as_millis() as u64,
                    Some(1),
                    false,
                ))
            }
            MqlCommand::Validate {
                collection,
                options,
            } => {
                let mut cmd = doc! { "validate": collection };
                if let Some(opts) = options {
                    for (k, v) in opts {
                        cmd.insert(k, v);
                    }
                }
                let res = db.run_command(cmd).await.map_err(mongo_err)?;
                Ok(docs_to_query_result(
                    vec![res],
                    start.elapsed().as_millis() as u64,
                    Some(1),
                    false,
                ))
            }
            MqlCommand::AdminCommand { command } => {
                let res = self
                    .client
                    .database("admin")
                    .run_command(command)
                    .await
                    .map_err(mongo_err)?;
                Ok(docs_to_query_result(
                    vec![res],
                    start.elapsed().as_millis() as u64,
                    Some(1),
                    false,
                ))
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

    async fn stream_cursor_batches(
        mut cursor: mongodb::Cursor<Document>,
        batch: usize,
        tx: &tokio::sync::mpsc::Sender<ReadBatch>,
    ) -> Result<u64> {
        let mut sent = 0u64;
        let mut buf: Vec<Vec<Value>> = Vec::with_capacity(batch);
        while let Some(d) = cursor.try_next().await.map_err(mongo_err)? {
            let id = bson_id_to_canonical_value(d.get("_id"));
            let json = Bson::Document(d).into_canonical_extjson();
            buf.push(vec![id, Value::Json(json)]);
            if buf.len() >= batch {
                let n = buf.len() as u64;
                let chunk = std::mem::replace(&mut buf, Vec::with_capacity(batch));
                if tx.send(ReadBatch::Rows(chunk)).await.is_err() {
                    return Ok(sent);
                }
                sent += n;
            }
        }
        if !buf.is_empty() {
            let n = buf.len() as u64;
            if tx.send(ReadBatch::Rows(buf)).await.is_ok() {
                sent += n;
            }
        }
        Ok(sent)
    }
}

fn parse_return_document_opt(opts: &Document) -> Option<ReturnDocument> {
    if let Ok(s) = opts.get_str("returnDocument") {
        return match s.to_ascii_lowercase().as_str() {
            "after" => Some(ReturnDocument::After),
            "before" => Some(ReturnDocument::Before),
            _ => None,
        };
    }
    if let Ok(return_new) = opts.get_bool("returnNewDocument") {
        return Some(if return_new {
            ReturnDocument::After
        } else {
            ReturnDocument::Before
        });
    }
    None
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
                    let is_sparse = idx
                        .options
                        .as_ref()
                        .and_then(|o| o.sparse)
                        .unwrap_or(false);
                    let ttl_seconds = idx
                        .options
                        .as_ref()
                        .and_then(|o| o.expire_after)
                        .map(|d| d.as_secs() as i64);
                    let partial_filter = idx
                        .options
                        .as_ref()
                        .and_then(|o| o.partial_filter_expression.as_ref())
                        .map(|d| Bson::Document(d.clone()).into_relaxed_extjson().to_string());
                    let key_spec = Some(Bson::Document(idx.keys).into_relaxed_extjson().to_string());

                    indexes.push(IndexInfo {
                        name: idx_name,
                        columns: cols,
                        is_unique,
                        is_primary,
                        constraint_name: None,
                        is_immutable: is_primary,
                        key_spec,
                        is_sparse,
                        ttl_seconds,
                        partial_filter,
                        size_bytes: None,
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
        let total = if filter.is_empty() {
            coll.estimated_document_count().await.ok()
        } else {
            coll.count_documents(filter.clone()).await.ok()
        };

        let mut action = coll
            .find(filter)
            .skip(req.offset)
            .limit(req.limit.max(1) as i64);
        if let Some(proj_raw) = req.projection.as_deref().filter(|p| !p.trim().is_empty()) {
            action = action.projection(parse_extjson_doc(proj_raw)?);
        }
        if let Some(sort_doc) = sort_specs_to_doc(&req.sort) {
            action = action.sort(sort_doc);
        }

        let mut cursor = action.await.map_err(mongo_err)?;
        let mut docs = Vec::new();
        while let Some(d) = cursor.try_next().await.map_err(mongo_err)? {
            docs.push(d);
        }
        Ok(docs_to_query_result_with_mode(
            docs,
            start.elapsed().as_millis() as u64,
            total,
            false,
            req.canonical_extjson,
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

    async fn stream_read(
        &self,
        database: &str,
        source: ReadSource,
        batch: usize,
        tx: tokio::sync::mpsc::Sender<ReadBatch>,
    ) -> Result<u64> {
        let batch = batch.max(1);
        let db = self.client.database(self.db_name(database));

        match source {
            ReadSource::Object {
                object,
                filter,
                sort,
            } => {
                if tx.send(ReadBatch::Columns(document_columns())).await.is_err() {
                    return Ok(0);
                }
                let filter_doc = match filter.as_deref() {
                    Some(f) if !f.trim().is_empty() => parse_extjson_doc(f)?,
                    _ => Document::new(),
                };
                let coll = db.collection::<Document>(&object);
                let mut action = coll.find(filter_doc).batch_size(batch as u32);
                if let Some(sort_doc) = sort_specs_to_doc(&sort) {
                    action = action.sort(sort_doc);
                }
                let cursor = action.await.map_err(mongo_err)?;
                Self::stream_cursor_batches(cursor, batch, &tx).await
            }
            ReadSource::Query(query) => {
                let cmd = parse_mql_command(&query)?;
                if !cmd.is_read_only() {
                    return Err(MantaError::QueryRejected(
                        "MongoDB MQL command is not read-only".into(),
                    ));
                }
                match cmd {
                    MqlCommand::Find {
                        collection,
                        filter,
                        projection,
                        sort,
                        skip,
                        limit,
                        max_time_ms,
                        explain: None,
                        one: false,
                    } => {
                        if tx.send(ReadBatch::Columns(document_columns())).await.is_err() {
                            return Ok(0);
                        }
                        let coll = db.collection::<Document>(&collection);
                        let mut action = coll.find(filter).batch_size(batch as u32);
                        if let Some(proj) = projection {
                            action = action.projection(proj);
                        }
                        if let Some(s) = sort {
                            action = action.sort(s);
                        }
                        if let Some(sk) = skip {
                            action = action.skip(sk);
                        }
                        if let Some(lim) = limit {
                            action = action.limit(lim);
                        }
                        if let Some(ms) = max_time_ms {
                            action = action.max_time(Duration::from_millis(ms));
                        }
                        let cursor = action.await.map_err(mongo_err)?;
                        Self::stream_cursor_batches(cursor, batch, &tx).await
                    }
                    MqlCommand::Aggregate {
                        collection,
                        pipeline,
                        explain: None,
                    } => {
                        if tx.send(ReadBatch::Columns(document_columns())).await.is_err() {
                            return Ok(0);
                        }
                        let cursor = db
                            .collection::<Document>(&collection)
                            .aggregate(pipeline)
                            .batch_size(batch as u32)
                            .await
                            .map_err(mongo_err)?;
                        Self::stream_cursor_batches(cursor, batch, &tx).await
                    }
                    other => {
                        let result = self.run_mql(database, other, None).await?;
                        if tx.send(ReadBatch::Columns(result.columns)).await.is_err() {
                            return Ok(0);
                        }
                        let mut sent = 0u64;
                        let mut rows = result.rows.into_iter();
                        loop {
                            let chunk: Vec<Vec<Value>> = rows.by_ref().take(batch).collect();
                            if chunk.is_empty() {
                                return Ok(sent);
                            }
                            let n = chunk.len() as u64;
                            if tx.send(ReadBatch::Rows(chunk)).await.is_err() {
                                return Ok(sent);
                            }
                            sent += n;
                        }
                    }
                }
            }
        }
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
                            MantaError::QueryRejected(
                                "MongoDB edit requires `_id` primary key".into(),
                            )
                        })?;
                    let id_bson = parse_extjson_id(id_val)?;
                    match build_mongo_update_doc(edit)? {
                        MongoMutationPlan::Replace(mut replacement) => {
                            replacement.insert("_id", id_bson.clone());
                            let res = coll
                                .replace_one(doc! { "_id": id_bson }, replacement)
                                .await
                                .map_err(mongo_err)?;
                            applied += res.modified_count.max(1);
                        }
                        MongoMutationPlan::Patch { set, unset } => {
                            let mut update = Document::new();
                            if !set.is_empty() {
                                update.insert("$set", set);
                            }
                            if !unset.is_empty() {
                                update.insert("$unset", unset);
                            }
                            let res = coll
                                .update_one(doc! { "_id": id_bson }, update)
                                .await
                                .map_err(mongo_err)?;
                            applied += res.modified_count.max(1);
                        }
                    }
                }
                RowMutation::Insert(ins) => {
                    let map: HashMap<&str, &Value> =
                        ins.values.iter().map(|(c, v)| (c.as_str(), v)).collect();
                    let doc = if let Some(doc_val) = map.get("document") {
                        match doc_val {
                            Value::Json(j) => json_value_to_doc(j)?,
                            Value::Text(s) => parse_extjson_doc(s)?,
                            other => parse_extjson_doc(&other.to_string())?,
                        }
                    } else {
                        let mut d = Document::new();
                        for (col, val) in &ins.values {
                            let b = if col == "_id" {
                                parse_extjson_id(val)?
                            } else {
                                value_to_bson(val)?
                            };
                            d.insert(col.clone(), b);
                        }
                        d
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

    async fn import_rows(
        &self,
        database: &str,
        plan: RowImportPlan,
        mut rx: tokio::sync::mpsc::Receiver<ImportBatchMsg>,
        progress_tx: tokio::sync::mpsc::Sender<RowImportProgress>,
    ) -> Result<RowImportOutcome> {
        if plan.columns.is_empty() {
            return Err(MantaError::QueryRejected(
                "import requires at least one column".into(),
            ));
        }

        let db = self.client.database(self.db_name(database));
        let coll = db.collection::<Document>(&plan.target_table);
        let ordered = !matches!(plan.on_error, RowErrorPolicy::Skip);

        let mut session = if plan.single_transaction {
            let mut s = self.client.start_session().await.map_err(mongo_err)?;
            s.start_transaction().await.map_err(mongo_err)?;
            Some(s)
        } else {
            None
        };

        let mut inserted = 0u64;
        let mut failed_count = 0u64;

        loop {
            match rx.recv().await {
                None => {
                    if let Some(ref mut s) = session {
                        let _ = s.abort_transaction().await;
                    }
                    return Ok(RowImportOutcome {
                        inserted: if plan.single_transaction { 0 } else { inserted },
                        failed_count,
                        rolled_back: plan.single_transaction,
                        fatal_error: None,
                    });
                }
                Some(ImportBatchMsg::Finish) => {
                    if let Some(ref mut s) = session {
                        s.commit_transaction().await.map_err(mongo_err)?;
                    }
                    return Ok(RowImportOutcome {
                        inserted,
                        failed_count,
                        rolled_back: false,
                        fatal_error: None,
                    });
                }
                Some(ImportBatchMsg::Batch(rows)) => {
                    if rows.is_empty() {
                        continue;
                    }
                    let last_row_number = rows.last().map(|r| r.row_number).unwrap_or(0);
                    let mut docs: Vec<Document> = Vec::with_capacity(rows.len());
                    let mut row_numbers: Vec<u64> = Vec::with_capacity(rows.len());
                    let mut batch_failed: Vec<FailedRow> = Vec::new();
                    let mut parse_fatal: Option<FailedRow> = None;

                    for row in &rows {
                        match imported_row_to_bson_doc(&plan.columns, row) {
                            Ok(doc) => {
                                docs.push(doc);
                                row_numbers.push(row.row_number);
                            }
                            Err(e) => {
                                let fr = FailedRow {
                                    row_number: row.row_number,
                                    error: e.to_string(),
                                };
                                match plan.on_error {
                                    RowErrorPolicy::Skip => {
                                        batch_failed.push(fr);
                                    }
                                    RowErrorPolicy::StopKeep => {
                                        parse_fatal = Some(fr);
                                        break;
                                    }
                                    RowErrorPolicy::Rollback => {
                                        if let Some(ref mut s) = session {
                                            let _ = s.abort_transaction().await;
                                        }
                                        return Ok(RowImportOutcome {
                                            inserted: if plan.single_transaction {
                                                0
                                            } else {
                                                inserted
                                            },
                                            failed_count: failed_count + 1,
                                            rolled_back: plan.single_transaction,
                                            fatal_error: Some(fr),
                                        });
                                    }
                                }
                            }
                        }
                    }

                    if !docs.is_empty() {
                        let res = if let Some(ref mut s) = session {
                            coll.insert_many(&docs)
                                .ordered(ordered)
                                .session(s)
                                .await
                        } else {
                            coll.insert_many(&docs).ordered(ordered).await
                        };

                        match res {
                            Ok(ok) => {
                                inserted += ok.inserted_ids.len() as u64;
                            }
                            Err(err) => match err.kind.as_ref() {
                                ErrorKind::InsertMany(InsertManyError {
                                    write_errors: Some(write_errs),
                                    ..
                                }) if !write_errs.is_empty() => match plan.on_error {
                                    RowErrorPolicy::Skip => {
                                        let err_count = write_errs.len() as u64;
                                        let ok_count =
                                            (docs.len() as u64).saturating_sub(err_count);
                                        inserted += ok_count;
                                        for we in write_errs {
                                            let row_number = row_numbers
                                                .get(we.index)
                                                .copied()
                                                .unwrap_or(last_row_number);
                                            batch_failed.push(FailedRow {
                                                row_number,
                                                error: we.message.clone(),
                                            });
                                        }
                                    }
                                    RowErrorPolicy::StopKeep => {
                                        let first = &write_errs[0];
                                        inserted += first.index as u64;
                                        failed_count += 1;
                                        let fr = FailedRow {
                                            row_number: row_numbers
                                                .get(first.index)
                                                .copied()
                                                .unwrap_or(last_row_number),
                                            error: first.message.clone(),
                                        };
                                        let _ = progress_tx
                                            .send(RowImportProgress {
                                                inserted,
                                                failed: vec![fr.clone()],
                                                last_row_number: fr.row_number,
                                            })
                                            .await;
                                        return Ok(RowImportOutcome {
                                            inserted,
                                            failed_count,
                                            rolled_back: false,
                                            fatal_error: Some(fr),
                                        });
                                    }
                                    RowErrorPolicy::Rollback => {
                                        if let Some(ref mut s) = session {
                                            let _ = s.abort_transaction().await;
                                        }
                                        let first = &write_errs[0];
                                        let fr = FailedRow {
                                            row_number: row_numbers
                                                .get(first.index)
                                                .copied()
                                                .unwrap_or(last_row_number),
                                            error: first.message.clone(),
                                        };
                                        return Ok(RowImportOutcome {
                                            inserted: if plan.single_transaction {
                                                0
                                            } else {
                                                inserted
                                            },
                                            failed_count: failed_count + 1,
                                            rolled_back: plan.single_transaction,
                                            fatal_error: Some(fr),
                                        });
                                    }
                                },
                                _ => {
                                    if let Some(ref mut s) = session {
                                        let _ = s.abort_transaction().await;
                                    }
                                    return Err(mongo_err(err));
                                }
                            },
                        }
                    }

                    if let Some(fr) = parse_fatal {
                        failed_count += 1;
                        let _ = progress_tx
                            .send(RowImportProgress {
                                inserted,
                                failed: vec![fr.clone()],
                                last_row_number: fr.row_number,
                            })
                            .await;
                        return Ok(RowImportOutcome {
                            inserted,
                            failed_count,
                            rolled_back: false,
                            fatal_error: Some(fr),
                        });
                    }

                    failed_count += batch_failed.len() as u64;
                    let _ = progress_tx
                        .send(RowImportProgress {
                            inserted,
                            failed: batch_failed,
                            last_row_number,
                        })
                        .await;
                }
            }
        }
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
        assert!(
            matches!(find, MqlCommand::Find { ref collection, one: false, .. } if collection == "users")
        );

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

    #[test]
    fn canonical_mode_preserves_24hex_string_id_and_bson_numbers() {
        let hex = "507f1f77bcf86cd799439011";
        let d_str = doc! { "_id": hex, "i32": 1_i32, "i64": 9_000_000_000_i64, "f": 1.5_f64 };
        let d_oid = doc! { "_id": bson::oid::ObjectId::parse_str(hex).unwrap() };
        let qr = docs_to_query_result_with_mode(vec![d_str, d_oid], 1, Some(2), false, true);

        assert_eq!(qr.rows[0][0], Value::Json(serde_json::json!(hex)));
        assert_eq!(qr.rows[1][0], Value::Json(serde_json::json!({"$oid": hex})));
        assert_eq!(
            parse_extjson_id(&qr.rows[0][0]).unwrap(),
            Bson::String(hex.into())
        );
        assert!(matches!(
            parse_extjson_id(&qr.rows[1][0]).unwrap(),
            Bson::ObjectId(_)
        ));
        let doc_json = match &qr.rows[0][1] {
            Value::Json(v) => v,
            _ => panic!("expected Value::Json"),
        };
        assert_eq!(doc_json["i32"], serde_json::json!({"$numberInt": "1"}));
        assert_eq!(
            doc_json["i64"],
            serde_json::json!({"$numberLong": "9000000000"})
        );
    }

    #[test]
    fn build_mongo_update_doc_separates_field_patches_from_full_replace() {
        let patch_edit = CellEdit {
            primary_key: vec![(
                "_id".into(),
                Value::Json(serde_json::json!({"$oid": "507f1f77bcf86cd799439011"})),
            )],
            column: "profile.name".into(),
            new_value: Value::Text("Alice".into()),
            extra_sets: vec![(
                "age".into(),
                Value::Json(serde_json::json!({"$numberInt": "30"})),
            )],
            unset_columns: vec!["legacy_flag".into()],
            limit_one: false,
        };
        let plan = build_mongo_update_doc(&patch_edit).unwrap();
        assert!(matches!(
            plan,
            MongoMutationPlan::Patch { ref set, ref unset }
                if set.get_str("profile.name").unwrap() == "Alice"
                    && set.get_i32("age").unwrap() == 30
                    && unset.contains_key("legacy_flag")
        ));

        let replace_edit = CellEdit {
            primary_key: vec![(
                "_id".into(),
                Value::Json(serde_json::json!({"$oid": "507f1f77bcf86cd799439011"})),
            )],
            column: "document".into(),
            new_value: Value::Json(serde_json::json!({"name": "Bob", "age": {"$numberInt": "42"}})),
            extra_sets: Vec::new(),
            unset_columns: Vec::new(),
            limit_one: false,
        };
        let plan = build_mongo_update_doc(&replace_edit).unwrap();
        assert!(matches!(
            plan,
            MongoMutationPlan::Replace(ref doc)
                if doc.get_str("name").unwrap() == "Bob" && doc.get_i32("age").unwrap() == 42
        ));
    }

    #[test]
    fn parses_expanded_mql_chains_ddl_and_admin_commands() {
        let cmd = parse_mql_command(
            "db.orders.find({ status: 'paid' }, { total: 1 }).sort({ total: -1 }).skip(5).limit(20).explain('executionStats')",
        )
        .unwrap();
        assert!(cmd.is_read_only());
        assert!(matches!(
            cmd,
            MqlCommand::Find {
                ref collection,
                skip: Some(5),
                limit: Some(20),
                explain: Some(ref verb),
                one: false,
                ..
            } if collection == "orders" && verb == "executionStats"
        ));

        let admin = parse_mql_command(r#"db.adminCommand({"currentOp": true})"#).unwrap();
        assert!(admin.is_read_only());

        let kill = parse_mql_command(r#"db.adminCommand({"killOp": 1, "op": 42})"#).unwrap();
        assert!(!kill.is_read_only());

        let idx = parse_mql_command(
            r#"db.users.createIndex({ email: 1 }, { unique: true, sparse: true })"#,
        )
        .unwrap();
        assert!(!idx.is_read_only());

        let create = parse_mql_command(
            r#"db.createCollection('events', { capped: true, size: 1048576 })"#,
        )
        .unwrap();
        assert!(!create.is_read_only());

        let rename = parse_mql_command(r#"db.old_coll.renameCollection('new_coll', true)"#).unwrap();
        assert!(!rename.is_read_only());

        // Write pipeline with explain must stay write (not read-only).
        let agg_out_explain = parse_mql_command(
            r#"db.orders.aggregate([{"$out": "x"}]).explain("executionStats")"#,
        )
        .unwrap();
        assert!(!agg_out_explain.is_read_only());

        // validate with repair: true must stay write.
        let val_repair =
            parse_mql_command(r#"db.runCommand({"validate": "users", "repair": true})"#).unwrap();
        assert!(!val_repair.is_read_only());

        let val_read = parse_mql_command(r#"db.runCommand({"validate": "users"})"#).unwrap();
        assert!(val_read.is_read_only());

        let coll_val_repair =
            parse_mql_command(r#"db.users.validate({ repair: true })"#).unwrap();
        assert!(!coll_val_repair.is_read_only());

        let coll_val_read = parse_mql_command(r#"db.users.validate()"#).unwrap();
        assert!(coll_val_read.is_read_only());

        // Statement smuggling & unrecognized chains must fail to parse.
        assert!(parse_mql_command("db.users.find({}).limit(1); db.users.drop()").is_err());
        assert!(parse_mql_command("db.users.find({}).evil()").is_err());

        // Document key order must be preserved for command dispatch and compound sort/index keys.
        let write_first = parse_mql_command(r#"db.runCommand({"z_write": 1, "ping": 1})"#).unwrap();
        assert!(!write_first.is_read_only());

        let sort_doc = parse_extjson_doc("{ z: -1, a: 1 }").unwrap();
        let sort_keys: Vec<&str> = sort_doc.keys().map(String::as_str).collect();
        assert_eq!(sort_keys, vec!["z", "a"]);

        // Extended JSON BSON types deserialize directly while preserving key order.
        let ext = parse_extjson_doc(
            r#"{ _id: ObjectId('507f1f77bcf86cd799439011'), n: {"$numberInt": "42"} }"#,
        )
        .unwrap();
        assert!(matches!(ext.get("_id"), Some(Bson::ObjectId(_))));
        assert_eq!(ext.get_i32("n").unwrap(), 42);
    }

    #[test]
    fn build_mongo_update_doc_supports_unset_only_patch() {
        let unset_only = CellEdit {
            primary_key: vec![(
                "_id".into(),
                Value::Json(serde_json::json!({"$oid": "507f1f77bcf86cd799439011"})),
            )],
            column: String::new(),
            new_value: Value::Null,
            extra_sets: Vec::new(),
            unset_columns: vec!["obsolete.field".into()],
            limit_one: false,
        };
        let plan = build_mongo_update_doc(&unset_only).unwrap();
        assert!(matches!(
            plan,
            MongoMutationPlan::Patch { ref set, ref unset }
                if set.is_empty() && unset.contains_key("obsolete.field")
        ));
    }

    #[test]
    fn validates_srv_multihost_and_read_preference() {
        assert!(parse_read_preference("secondaryPreferred").is_ok());
        assert!(parse_read_preference("primary").is_ok());
        assert!(parse_read_preference("invalidMode").is_err());

        let hosts = parse_additional_hosts(&["host2:27018".into(), "host3".into()]).unwrap();
        assert_eq!(hosts.len(), 2);

        let mut cfg = ConnectionConfig {
            id: "test".into(),
            name: "test".into(),
            engine: EngineKind::MongoDb,
            env_tag: Default::default(),
            host: Some("cluster0.example.mongodb.net".into()),
            port: None,
            username: None,
            default_database: None,
            file_path: None,
            secret_ref: None,
            tls: Default::default(),
            ssh: None,
            tunnel_command: None,
            project_repo_path: None,
            access_mode: Default::default(),
            group: None,
            tags: Vec::new(),
            favorite: false,
            agent_query_timeout_secs: 30,
            credential_source: None,
            credential_profile_id: None,
            ssh_profile_id: None,
            aws_iam: None,
            socks5_proxy: None,
            engine_options: Some(EngineOptions::MongoDb {
                use_srv: true,
                additional_hosts: vec!["host2:27017".into()],
                auth_source: None,
                replica_set: None,
                read_preference: None,
            }),
        };
        assert!(validate_mongo_connect_options(&cfg).is_err());

        // SRV with explicit port is rejected.
        cfg.port = Some(27017);
        cfg.engine_options = Some(EngineOptions::MongoDb {
            use_srv: true,
            additional_hosts: Vec::new(),
            auth_source: None,
            replica_set: None,
            read_preference: None,
        });
        assert!(validate_mongo_connect_options(&cfg).is_err());

        // Valid SRV without port/SSH/additional_hosts succeeds.
        cfg.port = None;
        let plan = validate_mongo_connect_options(&cfg).unwrap();
        assert!(plan.use_srv);

        // Multi-host with SSH profile is rejected.
        cfg.ssh_profile_id = Some("bastion".into());
        cfg.engine_options = Some(EngineOptions::MongoDb {
            use_srv: false,
            additional_hosts: vec!["host2:27017".into()],
            auth_source: None,
            replica_set: Some("rs0".into()),
            read_preference: Some("secondaryPreferred".into()),
        });
        assert!(validate_mongo_connect_options(&cfg).is_err());
    }

    #[test]
    fn imported_row_to_bson_doc_handles_document_and_tabular_modes() {
        let doc_row = ImportedRow {
            row_number: 1,
            values: vec![Value::Json(
                serde_json::json!({"_id": {"$oid": "507f1f77bcf86cd799439011"}, "name": "Alice"}),
            )],
        };
        let d = imported_row_to_bson_doc(&["document".into()], &doc_row).unwrap();
        assert_eq!(d.get_str("name").unwrap(), "Alice");
        assert!(matches!(d.get("_id"), Some(Bson::ObjectId(_))));

        let tab_row = ImportedRow {
            row_number: 2,
            values: vec![
                Value::Text("Bob".into()),
                Value::Int(42),
                Value::Json(serde_json::json!({"$date": "2025-01-15T10:30:00Z"})),
            ],
        };
        let d2 = imported_row_to_bson_doc(
            &["name".into(), "age".into(), "created_at".into()],
            &tab_row,
        )
        .unwrap();
        assert_eq!(d2.get_str("name").unwrap(), "Bob");
        assert_eq!(d2.get_i64("age").unwrap(), 42);
        assert!(
            matches!(d2.get("created_at"), Some(Bson::DateTime(_))),
            "expected Bson::DateTime, got {:?}",
            d2.get("created_at")
        );
    }
}
