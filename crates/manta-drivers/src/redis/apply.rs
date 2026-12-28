//! Writes to keys. A change is checked under `WATCH` and saved in one transaction, or not at all.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

use ::redis::aio::MultiplexedConnection;
use ::redis::{Cmd, Value as Reply, cmd, pipe};
use manta_core::driver::{DriverAdapter, RowMutation, Value};
use manta_core::keyvalue::{
    KvApplyOutcome, KvBytes, KvDumpEntry, KvKeyChange, KvOp, KvRestoreOutcome, KvType,
    MAX_TTL_SECS, MAYBE_SAVED, partly_deleted,
};
use manta_core::{MantaError, Result};

use super::connect::{command, redis_error, run, server_message, write_error};
use super::scan::{GONE, UNKNOWN_TYPE, length_command, parse};
use super::{RedisDriver, missing_key};

type Commands = Vec<Vec<KvBytes>>;

fn rejected(why: String) -> MantaError {
    MantaError::QueryRejected(why)
}

fn word(text: &str) -> KvBytes {
    KvBytes(text.into())
}

fn unreadable(key: &KvBytes, why: &str) -> MantaError {
    MantaError::Driver(format!("'{}' could not be read: {why}", key.display()))
}

/// The server's words, if it refused the command.
fn refusal(reply: &Reply) -> Option<String> {
    match reply {
        Reply::ServerError(e) => Some(server_message(e.code(), e.details())),
        _ => None,
    }
}

/// Whether the command does not fit the type of the key. RedisJSON has its own words for that.
fn is_wrong_type(reply: &Reply) -> bool {
    refusal(reply).is_some_and(|why| {
        why.starts_with("WRONGTYPE") || why.starts_with("Existing key has wrong Redis type")
    })
}

/// Gives `key` the time back that it had left. Zero would delete it.
fn expire_in(key: &KvBytes, ms: u64) -> Vec<KvBytes> {
    vec![word("PEXPIRE"), key.clone(), word(&ms.max(1).to_string())]
}

/// Written over deleted list items. No other item has this value.
fn marker() -> KvBytes {
    KvBytes(uuid::Uuid::new_v4().into_bytes().into())
}

fn type_name(kv_type: &KvType) -> &str {
    match kv_type {
        KvType::Json => "JSON document",
        other => other.as_redis(),
    }
}

/// The type of key that `op` fits, or `None` if it fits every type.
fn type_for(op: &KvOp) -> Option<KvType> {
    match op {
        KvOp::SetString { .. } => Some(KvType::String),
        KvOp::HashSet { .. } | KvOp::HashDel { .. } => Some(KvType::Hash),
        KvOp::ListSet { .. } | KvOp::ListDel { .. } | KvOp::ListPush { .. } => Some(KvType::List),
        KvOp::SetAdd { .. } | KvOp::SetDel { .. } => Some(KvType::Set),
        KvOp::ZSetAdd { .. } | KvOp::ZSetDel { .. } => Some(KvType::ZSet),
        KvOp::StreamAdd { .. } | KvOp::StreamDel { .. } => Some(KvType::Stream),
        KvOp::SetJson { .. } => Some(KvType::Json),
        KvOp::SetTtl { .. } | KvOp::Rename { .. } | KvOp::DeleteKey => None,
    }
}

/// Whether the key exists after `op`, even if it did not before.
fn creates(op: &KvOp) -> bool {
    matches!(
        op,
        KvOp::SetString { .. }
            | KvOp::HashSet { .. }
            | KvOp::ListPush { .. }
            | KvOp::SetAdd { .. }
            | KvOp::ZSetAdd { .. }
            | KvOp::StreamAdd { .. }
            | KvOp::SetJson { .. }
    )
}

/// What `op` changes, if a second op must not change it too. An item that one op deletes may be
/// added again by another.
fn target(op: &KvOp) -> Option<(&'static str, Cow<'_, [u8]>)> {
    fn name(name: &KvBytes) -> Cow<'_, [u8]> {
        Cow::Borrowed(&name.0)
    }
    let whole = Cow::Borrowed(&[][..]);
    Some(match op {
        KvOp::HashSet { field, old: None, .. } => ("added", name(field)),
        KvOp::HashSet { field, .. } | KvOp::HashDel { field, .. } => ("loaded", name(field)),
        KvOp::ZSetAdd { member, old_score: None, .. } => ("added", name(member)),
        KvOp::ZSetAdd { member, .. } | KvOp::ZSetDel { member, .. } | KvOp::SetDel { member } => {
            ("loaded", name(member))
        }
        KvOp::ListSet { index, .. } | KvOp::ListDel { index, .. } => {
            ("loaded", Cow::Owned(index.to_string().into()))
        }
        KvOp::SetString { .. } | KvOp::SetJson { .. } => ("loaded", whole),
        KvOp::SetTtl { .. } => ("ttl", whole),
        KvOp::Rename { .. } => ("name", whole),
        KvOp::ListPush { .. }
        | KvOp::SetAdd { .. }
        | KvOp::StreamAdd { .. }
        | KvOp::StreamDel { .. }
        | KvOp::DeleteKey => return None,
    })
}

/// Whether Redis reads `text` as a score. It refuses numbers that do not fit a double.
fn is_score(text: &str) -> bool {
    let Ok(number) = text.parse::<f64>() else {
        return false;
    };
    let digits = text.split(['e', 'E']).next().unwrap_or_default();
    if number.is_infinite() {
        text.to_ascii_lowercase().contains("inf")
    } else if number == 0.0 {
        !digits.contains(|c| ('1'..='9').contains(&c))
    } else {
        !number.is_nan()
    }
}

/// Reads `ms-seq`, or `ms` for `ms-0`.
fn stream_id(id: &str) -> Result<(u64, u64)> {
    let (ms, seq) = id.split_once('-').unwrap_or((id, "0"));
    let number = |s: &str| s.starts_with(|c: char| c.is_ascii_digit()).then(|| s.parse().ok())?;
    number(ms).zip(number(seq)).ok_or_else(|| {
        rejected(format!("'{id}' is not the ID of a stream entry, such as 1700000000000-0"))
    })
}

/// Refuses IDs that are not larger than the `last` one of the stream, and an entry with an
/// automatic ID if there is no larger one.
fn check_new_ids(change: &KvKeyChange, mut last: (u64, u64)) -> Result<()> {
    let mut automatic = false;
    for op in &change.ops {
        let KvOp::StreamAdd { id, .. } = op else {
            continue;
        };
        let Some(id) = id.as_deref().filter(|id| *id != "*") else {
            automatic = true;
            // The smallest ID that the server can choose.
            last = match last {
                (u64::MAX, u64::MAX) => {
                    let why = "the stream is full: its last entry has the largest possible ID";
                    return Err(rejected(why.into()));
                }
                (ms, u64::MAX) => (ms + 1, 0),
                (ms, seq) => (ms, seq + 1),
            };
            continue;
        };
        let new = stream_id(id)?;
        if automatic {
            return Err(rejected(format!(
                "the entry with the ID {id} must come before the entries with an automatic ID"
            )));
        }
        if new <= last {
            return Err(rejected(format!(
                "the ID {id} must be larger than {}-{}, the last one of the stream",
                last.0, last.1
            )));
        }
        last = new;
    }
    Ok(())
}

/// Refuses what the server would refuse only while it runs the transaction, after it has run the
/// commands before it. Also refuses two changes to one item.
fn validate(change: &KvKeyChange) -> Result<()> {
    let key = change.key.display();
    if change.ops.len() > 1 && change.ops.contains(&KvOp::DeleteKey) {
        return Err(rejected(format!("'{key}' cannot be deleted and changed in one save")));
    }
    let mut kv_type = change.expected.clone();
    let mut targets = HashSet::new();
    for op in &change.ops {
        if let Some(needed) = type_for(op) {
            let kv_type = kv_type.get_or_insert_with(|| needed.clone());
            if *kv_type != needed {
                return Err(rejected(format!(
                    "'{key}' is a {}, and one of the changes is for a {}",
                    type_name(kv_type),
                    type_name(&needed)
                )));
            }
        }
        if let Some(target) = target(op)
            && !targets.insert(target)
        {
            return Err(rejected(format!("two of the changes to '{key}' are for the same item")));
        }
        match op {
            KvOp::ZSetAdd { score, .. } if !is_score(score) => {
                return Err(rejected(format!("zset score '{score}' is not a number")));
            }
            KvOp::StreamAdd { fields, .. } if fields.is_empty() => {
                return Err(rejected("a stream entry needs at least one field".into()));
            }
            KvOp::StreamDel { id } => drop(stream_id(id)?),
            KvOp::SetJson { new, .. } => {
                serde_json::from_str::<serde_json::Value>(new)
                    .map_err(|e| rejected(format!("the new value is not valid JSON: {e}")))?;
            }
            KvOp::SetTtl { ttl_ms: Some(ms) } if !(1..=MAX_TTL_SECS * 1000).contains(ms) => {
                return Err(rejected(format!(
                    "a TTL must be from 1 ms to {MAX_TTL_SECS} seconds, not {ms} ms"
                )));
            }
            _ => {}
        }
    }
    check_new_ids(change, (0, 0))?;
    if change.expected.is_none() && !change.ops.iter().any(creates) {
        return Err(rejected(format!("the new key '{key}' needs a value")));
    }
    Ok(())
}

/// What the server must still hold, because it is what the user saw.
enum Loaded<'a> {
    Bytes(Option<&'a KvBytes>),
    Score(Option<&'a str>),
    Json(Option<&'a str>),
    /// A member or an entry, whatever it contains.
    Present,
}

impl Loaded<'_> {
    /// Compares with the reply of the command that reads it.
    fn is(&self, reply: Reply) -> Result<bool> {
        Ok(match self {
            Self::Bytes(old) => parse::<Option<Vec<u8>>>(reply)?.as_ref() == old.map(|b| &b.0),
            Self::Score(old) => match (parse::<Option<String>>(reply)?, old) {
                (Some(now), Some(old)) => {
                    let number = |s: &str| s.parse::<f64>().ok();
                    number(&now).is_some_and(|now| number(old) == Some(now))
                }
                (now, old) => now.is_none() && old.is_none(),
            },
            Self::Json(old) => match (parse::<Option<String>>(reply)?, old) {
                (Some(now), Some(old)) => {
                    let document = |s: &str| serde_json::from_str::<serde_json::Value>(s).ok();
                    now == *old || document(&now).is_some_and(|now| document(old) == Some(now))
                }
                (now, old) => now.is_none() && old.is_none(),
            },
            Self::Present => match parse(reply)? {
                Reply::Array(entries) => !entries.is_empty(),
                found => found == Reply::Int(1),
            },
        })
    }
}

/// The command that reads what `op` relies on, what it must find, and what to tell the user
/// otherwise. `deleted` holds the fields and members that the same change deletes first.
fn check_for<'a>(
    key: &KvBytes,
    op: &'a KvOp,
    deleted: &HashSet<&KvBytes>,
) -> Result<Option<(Cmd, Loaded<'a>, String)>> {
    let read = |name: &str, args: &[&[u8]]| {
        let mut cmd = cmd(name);
        cmd.arg(&key.0).arg(args);
        cmd
    };
    let has_changed = |what: String| format!("{what} is not the one that was loaded");
    Ok(Some(match op {
        KvOp::SetString { old, .. } => {
            (read("GET", &[]), Loaded::Bytes(old.as_ref()), has_changed("the value".into()))
        }
        KvOp::HashSet { field, old: None, .. } => {
            if deleted.contains(field) {
                return Ok(None);
            }
            let reason = format!("the field '{}' already exists", field.display());
            (read("HGET", &[&field.0]), Loaded::Bytes(None), reason)
        }
        KvOp::HashSet { field, old: Some(old), .. } | KvOp::HashDel { field, old } => {
            let reason = has_changed(format!("the value of field '{}'", field.display()));
            (read("HGET", &[&field.0]), Loaded::Bytes(Some(old)), reason)
        }
        KvOp::ListSet { index, old, .. } | KvOp::ListDel { index, old } => {
            let read = read("LINDEX", &[index.to_string().as_bytes()]);
            (read, Loaded::Bytes(Some(old)), has_changed(format!("the item at index {index}")))
        }
        KvOp::SetDel { member } => {
            let reason = "a member to delete is no longer in the set".into();
            (read("SISMEMBER", &[&member.0]), Loaded::Present, reason)
        }
        KvOp::ZSetAdd { member, old_score: None, .. } => {
            if deleted.contains(member) {
                return Ok(None);
            }
            let reason = "a member to add is already in the sorted set".into();
            (read("ZSCORE", &[&member.0]), Loaded::Score(None), reason)
        }
        KvOp::ZSetAdd { member, old_score: Some(old), .. }
        | KvOp::ZSetDel { member, old_score: old } => {
            let reason = has_changed("the score of a member".into());
            (read("ZSCORE", &[&member.0]), Loaded::Score(Some(old)), reason)
        }
        KvOp::StreamDel { id } => {
            // `XDEL` reads `5` as `5-0`, and `XRANGE` as every entry of that millisecond.
            let (ms, seq) = stream_id(id)?;
            let exact = format!("{ms}-{seq}");
            let read = read("XRANGE", &[exact.as_bytes(), exact.as_bytes()]);
            (read, Loaded::Present, format!("the entry {id} no longer exists"))
        }
        KvOp::SetJson { old, .. } => {
            let reason = has_changed("the document".into());
            (read("JSON.GET", &[]), Loaded::Json(old.as_deref()), reason)
        }
        KvOp::ListPush { .. }
        | KvOp::SetAdd { .. }
        | KvOp::StreamAdd { .. }
        | KvOp::SetTtl { .. }
        | KvOp::Rename { .. }
        | KvOp::DeleteKey => return Ok(None),
    }))
}

/// Watches the key and compares it with what the user loaded. Returns the commands that save
/// `change`, or in the inner error why it no longer fits.
async fn check(
    conn: &mut MultiplexedConnection,
    change: &KvKeyChange,
) -> Result<std::result::Result<Commands, String>> {
    let KvKeyChange { key, expected, ops } = change;
    let on_key = |name: &str| {
        let mut cmd = cmd(name);
        cmd.arg(&key.0);
        cmd
    };
    let new_name = ops.iter().find_map(|op| match op {
        KvOp::Rename { to } => Some(to),
        _ => None,
    });
    let edited: Vec<&KvBytes> = ops
        .iter()
        .filter_map(|op| match op {
            KvOp::HashSet { field, old: Some(_), .. } => Some(field),
            _ => None,
        })
        .collect();
    let deleted: HashSet<&KvBytes> = ops
        .iter()
        .filter_map(|op| match op {
            KvOp::HashDel { field: name, .. } | KvOp::ZSetDel { member: name, .. } => Some(name),
            _ => None,
        })
        .collect();
    let is_delete = |op: &&KvOp| {
        matches!(
            op,
            KvOp::HashDel { .. }
                | KvOp::ListDel { .. }
                | KvOp::SetDel { .. }
                | KvOp::ZSetDel { .. }
        )
    };
    let deletes = ops.iter().filter(is_delete).count();
    let length = expected.as_ref().and_then(length_command).filter(|_| deletes > 0);
    let adds_entries =
        expected.is_some() && ops.iter().any(|op| matches!(op, KvOp::StreamAdd { .. }));

    // The reads go out together. The server runs them after `WATCH`, so a later change by another
    // client aborts the transaction.
    let mut reads = pipe();
    let mut watch = on_key("WATCH");
    if let Some(to) = new_name {
        watch.arg(&to.0);
    }
    reads.ignore_errors().add_command(watch).add_command(on_key("TYPE"));
    let mut checks = Vec::new();
    for op in ops {
        if let Some((read, loaded, reason)) = check_for(key, op, &deleted)? {
            reads.add_command(read);
            checks.push((loaded, reason));
        }
    }
    if let Some(length) = length {
        reads.add_command(on_key(length));
    }
    if !edited.is_empty() {
        // After `HGET`, to notice a field that expires in between.
        for command in FIELD_TTL_COMMANDS {
            reads.add_command(field_ttl_command(command, key, edited.iter().copied()));
        }
    }
    if let Some(to) = new_name {
        reads.cmd("EXISTS").arg(&to.0);
    }
    if adds_entries {
        reads.cmd("XINFO").arg("STREAM").arg(&key.0);
    }
    // Last, so that a key that is still there was there for every read.
    reads.add_command(on_key("PTTL"));

    let replies: Vec<Reply> = reads.query_async(conn).await.map_err(redis_error)?;
    let type_changed = replies.iter().any(is_wrong_type);
    let mut replies = replies.into_iter();
    let ttl = replies.next_back().unwrap_or(Reply::Nil);
    let mut next = || replies.next().unwrap_or(Reply::Nil);
    parse::<Reply>(next())?;
    let found = KvType::from_reply(&parse::<String>(next())?);
    let ttl: i64 = parse(ttl)?;
    match (expected, found) {
        (Some(expected), Some(found)) if ttl != GONE => {
            if *expected != found {
                let (found, expected) = (type_name(&found), type_name(expected));
                return Ok(Err(format!("the key is now a {found}, not a {expected}")));
            }
        }
        (Some(_), _) => {
            return Ok(Err("the key no longer exists: it was deleted or has expired".into()));
        }
        (None, Some(_)) => return Ok(Err("a key with this name already exists".into())),
        (None, None) => {}
    }
    if type_changed {
        return Ok(Err("another client has just changed the type of the key".into()));
    }
    for (loaded, reason) in checks {
        if !loaded.is(next())? {
            return Ok(Err(reason));
        }
    }
    let emptied = length.is_some() && parse::<usize>(next())? == deletes;

    let mut commands = change.commands(&marker());
    let mut restored = Commands::new();
    if !edited.is_empty() {
        // Dragonfly ends a time of n seconds during the second after it, and tells it as n + 1.
        let (ms, seconds) = (next(), next());
        let (expire, extra, ttls) = match field_ttls(ms)? {
            Some(ms) => ("HPEXPIRE", 0, ms),
            None => ("HEXPIRE", 1, field_ttls(seconds)?.unwrap_or_default()),
        };
        for (field, ttl) in edited.iter().zip(ttls) {
            if ttl == GONE {
                return Ok(Err(format!("the field '{}' has expired", field.display())));
            }
            if let Ok(ttl) = u64::try_from(ttl) {
                let ttl = word(&ttl.saturating_sub(extra).max(1).to_string());
                let field = KvBytes::clone(field);
                restored.push(vec![
                    word(expire),
                    key.clone(),
                    ttl,
                    word("FIELDS"),
                    word("1"),
                    field,
                ]);
            }
        }
    }
    if let Some(to) = new_name {
        if parse::<u64>(next())? > 0 {
            return Ok(Err(format!("a key named '{}' already exists", to.display())));
        }
        if emptied && !ops.iter().any(creates) {
            return Err(rejected(format!(
                "'{}' cannot be renamed: without its items it no longer exists",
                key.display()
            )));
        }
    }
    if adds_entries {
        let mut info: HashMap<String, Reply> = parse(next())?;
        let last: String = parse(info.remove("last-generated-id").unwrap_or(Reply::Nil))?;
        check_new_ids(change, stream_id(&last)?)?;
    }
    // `SET` drops the TTL, and so does the last delete from a collection. `JSON.SET` keeps it on
    // Redis but not on Valkey.
    let dropped =
        emptied || ops.iter().any(|op| matches!(op, KvOp::SetString { .. } | KvOp::SetJson { .. }));
    if dropped
        && !ops.iter().any(|op| matches!(op, KvOp::SetTtl { .. }))
        && let Ok(ms) = u64::try_from(ttl)
    {
        restored.push(expire_in(key, ms));
    }
    let end = commands.len() - usize::from(new_name.is_some());
    commands.splice(end..end, restored);
    Ok(Ok(commands))
}

/// Both are asked, because Dragonfly has field TTLs but knows only the second.
pub(super) const FIELD_TTL_COMMANDS: [&str; 2] = ["HPTTL", "HTTL"];

pub(super) fn field_ttl_command<'a>(
    command: &str,
    key: &KvBytes,
    fields: impl ExactSizeIterator<Item = &'a KvBytes>,
) -> Cmd {
    let mut ttls = cmd(command);
    ttls.arg(&key.0).arg("FIELDS").arg(fields.len());
    for field in fields {
        ttls.arg(&field.0);
    }
    ttls
}

/// The reply to one of [`FIELD_TTL_COMMANDS`], or `None` if the server does not know the command.
/// Redis before 7.4 knows neither, and has no field TTLs.
pub(super) fn field_ttls(reply: Reply) -> Result<Option<Vec<i64>>> {
    match &reply {
        Reply::ServerError(e)
            if e.details().is_some_and(|d| d.to_lowercase().starts_with("unknown command")) =>
        {
            Ok(None)
        }
        _ => parse(reply).map(Some),
    }
}

/// Runs `commands` in one transaction on a connection that watches their keys. Returns the reply to
/// each, or `None` if a watched key has changed: then none of them was saved.
async fn commit(
    mut conn: MultiplexedConnection,
    commands: &Commands,
) -> Result<Option<Vec<Reply>>> {
    // On its own, because behind a refused `MULTI` the server would run every command alone.
    run(conn.clone(), &cmd("MULTI")).await.map_err(redis_error)?;
    let mut queue = pipe();
    queue.ignore_errors();
    for args in commands {
        queue.add_command(command(args));
    }
    let queued: Vec<Reply> = queue.query_async(&mut conn).await.map_err(redis_error)?;
    for reply in queued {
        // Returning closes the connection, and the server then forgets the queue.
        parse::<Reply>(reply)?;
    }
    let why = match run(conn, &cmd("EXEC")).await.map_err(write_error)? {
        Reply::Nil => return Ok(None),
        Reply::Array(replies) => match replies.iter().find_map(refusal) {
            None => return Ok(Some(replies)),
            Some(why) => why,
        },
        _ => "the reply to EXEC is unexpected".into(),
    };
    Err(MantaError::Driver(format!(
        "{why}. Some of the change {MAYBE_SAVED}. Refresh to check before you try again"
    )))
}

/// A key as the server holds it, or as the earlier rows of the same save leave it.
#[derive(Default)]
struct RowState {
    kv_type: Option<KvType>,
    ttl_ms: Option<u64>,
    /// Read only if a row changes it.
    text: Option<KvBytes>,
}

/// The exact bytes of the key cell of a row.
fn row_key(row: &RowMutation) -> Result<KvBytes> {
    let (cells, missing) = match row {
        RowMutation::Update(edit) => (&edit.primary_key, "Redis edit requires 'key' primary key"),
        RowMutation::Insert(row) => (&row.values, "Redis insert requires a non-empty 'key'"),
        RowMutation::Delete(row) => (&row.primary_key, "Redis delete requires 'key' primary key"),
    };
    let key = cells.iter().find(|(column, _)| column == "key").map(|(_, cell)| match cell {
        Value::Bytes(b) => KvBytes(b.clone()),
        other => KvBytes(other.to_string().into_bytes()),
    });
    key.filter(|key| !matches!(row, RowMutation::Insert(_)) || !key.0.is_empty())
        .ok_or_else(|| rejected(missing.into()))
}

/// The new cells of a row by column.
fn row_cells(row: &RowMutation) -> HashMap<&str, &Value> {
    let named = |(column, cell)| (String::as_str(column), cell);
    match row {
        RowMutation::Update(edit) => std::iter::once((&edit.column, &edit.new_value))
            .chain(edit.extra_sets.iter().map(|(column, cell)| (column, cell)))
            .map(named)
            .collect(),
        RowMutation::Insert(row) => {
            row.values.iter().map(|(column, cell)| (column, cell)).map(named).collect()
        }
        RowMutation::Delete(_) => HashMap::new(),
    }
}

/// The type in the `type` cell, if there is one.
fn cell_type(cells: &HashMap<&str, &Value>) -> Option<KvType> {
    let name = cells.get("type")?.to_string().to_ascii_lowercase();
    (!name.is_empty()).then(|| KvType::from_reply(&name).unwrap_or(KvType::Other(name)))
}

fn cell_text(key: &KvBytes, cell: Option<&&Value>) -> Result<String> {
    Ok(match cell {
        None | Some(Value::Null) => String::new(),
        Some(Value::Text(s)) => s.clone(),
        // Its text form is a `<N bytes>` placeholder, not the bytes.
        Some(Value::Bytes(_)) => return Err(binary_value(key)),
        Some(other) => other.to_string(),
    })
}

/// Reads a TTL cell. Null, empty text and negative numbers mean no expiry.
fn cell_ttl(cell: &Value) -> Result<Option<u64>> {
    let text = match cell {
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let secs = match text.trim() {
        "" => -1,
        t => t
            .parse::<i64>()
            .ok()
            // `PEXPIRE key 0` deletes the key.
            .filter(|&s| s != 0 && s <= MAX_TTL_SECS as i64)
            .ok_or_else(|| {
                rejected(format!(
                    "TTL '{t}' must be a whole number of seconds from 1 to {MAX_TTL_SECS}, \
                     or empty for no expiry"
                ))
            })?,
    };
    Ok(u64::try_from(secs).ok().map(|secs| secs * 1000))
}

fn binary_value(key: &KvBytes) -> MantaError {
    rejected(format!("'{}' holds binary data that the grid cannot write", key.display()))
}

fn unwritable_type(key: &KvBytes, kv_type: &KvType) -> MantaError {
    rejected(format!(
        "cannot write '{}' as type '{}'; only string, hash, list, set and zset are supported",
        key.display(),
        kv_type.as_redis()
    ))
}

/// Refuses to replace the whole value of a collection: that would drop the items that the grid did
/// not load, and changes by other clients.
fn check_is_string(key: &KvBytes, kv_type: &KvType) -> Result<()> {
    let command = match kv_type {
        KvType::String => return Ok(()),
        KvType::Hash => "HSET",
        KvType::List => "LSET",
        KvType::Set => "SADD",
        KvType::ZSet => "ZADD",
        KvType::Stream | KvType::Json | KvType::Other(_) => {
            return Err(unwritable_type(key, kv_type));
        }
    };
    Err(rejected(format!(
        "the value of '{}' cannot be saved as a whole {}, because that could drop items. \
         Change single items with {command} instead",
        key.display(),
        kv_type.as_redis()
    )))
}

/// The ops that give a new key the value in `text`. An empty collection has none, because Redis
/// cannot store it.
fn creation(key: &KvBytes, kv_type: &KvType, text: &str) -> Result<Vec<KvOp>> {
    use serde_json::Value as Json;
    let not = |what: &str, e: serde_json::Error| {
        rejected(format!("{} value must be a JSON {what}: {e}", kv_type.as_redis()))
    };
    let array = || serde_json::from_str::<Vec<Json>>(text).map_err(|e| not("array", e));
    let plain = |item: &Json| match item {
        Json::String(s) => s.clone(),
        other => other.to_string(),
    };
    let item = |item: &Json| KvBytes(plain(item).into());
    Ok(match kv_type {
        KvType::String => vec![KvOp::SetString { old: None, new: word(text) }],
        KvType::Hash => serde_json::from_str::<serde_json::Map<String, Json>>(text)
            .map_err(|e| not("object", e))?
            .iter()
            .map(|(field, value)| KvOp::HashSet { field: word(field), old: None, new: item(value) })
            .collect(),
        KvType::List => array()?
            .iter()
            .map(|value| KvOp::ListPush { value: item(value), front: false })
            .collect(),
        KvType::Set => {
            array()?.iter().map(|member| KvOp::SetAdd { member: item(member) }).collect()
        }
        KvType::ZSet => array()?
            .iter()
            .map(|entry| {
                let member = entry.get("member").and_then(Json::as_str);
                Ok(KvOp::ZSetAdd {
                    member: word(
                        member.ok_or_else(|| rejected("zset entry missing 'member'".into()))?,
                    ),
                    old_score: None,
                    score: entry.get("score").map_or_else(|| "0".into(), plain),
                })
            })
            .collect::<Result<_>>()?,
        KvType::Stream | KvType::Json | KvType::Other(_) => {
            return Err(unwritable_type(key, kv_type));
        }
    })
}

/// The commands that save one row of the grid, or none if there is nothing to change. Updates
/// `state` to what they leave behind.
fn row_commands(row: &RowMutation, key: &KvBytes, state: &mut RowState) -> Result<Commands> {
    let cells = row_cells(row);
    let expected = state.kv_type.clone();
    let mut ops = Vec::new();
    match row {
        RowMutation::Update(_) => {
            let current = expected.as_ref().ok_or_else(|| missing_key(key))?;
            if let Some(cell) = cells.get("value") {
                check_is_string(key, current)?;
                cell_type(&cells).map_or(Ok(()), |asked| check_is_string(key, &asked))?;
                if state.text.as_ref().is_some_and(|text| text.as_utf8().is_none()) {
                    return Err(binary_value(key));
                }
                let new = KvBytes(cell_text(key, Some(cell))?.into());
                let old = state.text.replace(new.clone());
                ops.push(KvOp::SetString { old, new });
            }
        }
        RowMutation::Insert(_) => {
            if expected.is_some() {
                return Err(rejected(format!("key '{}' already exists", key.display())));
            }
            let kv_type = cell_type(&cells).unwrap_or(KvType::String);
            ops = creation(key, &kv_type, &cell_text(key, cells.get("value"))?)?;
            if ops.is_empty() {
                return Ok(Commands::new());
            }
            *state = RowState { kv_type: Some(kv_type), ..Default::default() };
        }
        RowMutation::Delete(_) => {
            if expected.is_some() {
                ops.push(KvOp::DeleteKey);
            }
            *state = RowState::default();
        }
    }
    let mut kept = None;
    if let Some(cell) = cells.get("ttl") {
        state.ttl_ms = cell_ttl(cell)?;
        ops.push(KvOp::SetTtl { ttl_ms: state.ttl_ms });
    } else if !ops.is_empty() {
        kept = state.ttl_ms.map(|ms| expire_in(key, ms));
    }
    if ops.is_empty() {
        return Ok(Commands::new());
    }
    let change = KvKeyChange { key: key.clone(), expected, ops };
    validate(&change)?;
    let mut commands = change.commands(&marker());
    commands.extend(kept);
    Ok(commands)
}

/// The keys that a save did not delete, each with the reason. Of many, only the number.
fn named(kept: &[(&KvBytes, String)]) -> String {
    const NAMES: usize = 5;
    let mut names: Vec<String> = kept
        .iter()
        .take(NAMES)
        .map(|(key, why)| format!("'{}': {why}", key.display()))
        .collect();
    match kept.len().saturating_sub(NAMES) {
        0 => {}
        1 => names.push("and 1 more key".into()),
        more => names.push(format!("and {more} more keys")),
    }
    names.join("; ")
}

impl RedisDriver {
    /// Runs `commands`, which delete only keys that `conn` watches and that exist. Returns whether
    /// they were saved.
    async fn commit(
        &self,
        db: u32,
        conn: MultiplexedConnection,
        mut commands: Commands,
    ) -> Result<bool> {
        let mut deletes = Vec::new();
        for (i, command) in commands.iter_mut().enumerate() {
            if command[0] == word("UNLINK") {
                command[0] = word(self.delete_command().await?);
                deletes.push(i);
            }
        }
        let replies = commit(conn, &commands).await.map_err(|e| self.pool.after_demotion(e))?;
        let Some(replies) = replies else {
            return Ok(false);
        };
        deletes.retain(|i| replies.get(*i) == Some(&Reply::Int(0)));
        let kept = self.still_there(db, deletes.iter().map(|i| &commands[*i][1]).collect()).await;
        if kept.is_empty() {
            return Ok(true);
        }
        let rest = match commands.len() > kept.len() {
            true => "The other changes were saved. Refresh before you try again",
            false => "Nothing was changed. Try again",
        };
        Err(MantaError::Driver(format!("the server did not delete {}. {rest}", named(&kept))))
    }

    /// Which of `keys` a delete left there although the server answered 0 instead of an error, and
    /// what to tell the user. KeyDB does that while another client scans. Most such keys were gone
    /// before the delete.
    async fn still_there<'a>(
        &self,
        db: u32,
        keys: Vec<&'a KvBytes>,
    ) -> Vec<(&'a KvBytes, String)> {
        if keys.is_empty() {
            return Vec::new();
        }
        let mut types = pipe();
        types.ignore_errors();
        for key in &keys {
            types.cmd("TYPE").arg(&key.0);
        }
        let unknown = |why: String| {
            format!("it answered 0, and Manta could not check whether the key is still there: {why}")
        };
        let replies = match self.pool.read_pipe(db, &types).await {
            Ok(replies) => replies,
            Err(e) => {
                let why = unknown(e.to_string());
                return keys.into_iter().map(|key| (key, why.clone())).collect();
            }
        };
        let why = |reply: Reply| match refusal(&reply) {
            Some(why) => Some(unknown(why)),
            None => KvType::from_reply(&parse::<String>(reply).unwrap_or_default())
                .map(|_| "it answered 0, and the key is still there".into()),
        };
        keys.into_iter().zip(replies).filter_map(|(key, r)| Some((key, why(r)?))).collect()
    }

    pub(super) async fn apply_change(
        &self,
        db: u32,
        change: KvKeyChange,
    ) -> Result<KvApplyOutcome> {
        if change.ops.is_empty() {
            return Ok(KvApplyOutcome::Applied);
        }
        validate(&change)?;
        let result = match self.save_change(db, &change).await {
            // The key belongs to another node of the cluster now, and nothing was saved.
            Err(e) if self.pool.moved(&change.key, &e).await? => {
                self.save_change(db, &change).await
            }
            result => result,
        };
        result.map_err(|e| self.pool.explain(e))
    }

    async fn save_change(&self, db: u32, change: &KvKeyChange) -> Result<KvApplyOutcome> {
        let mut conn = self.pool.dedicated(db, &change.key).await?;
        let reason = match check(&mut conn, change).await? {
            Ok(commands) => {
                if self.commit(db, conn, commands).await? {
                    return Ok(KvApplyOutcome::Applied);
                }
                "the key was changed or has expired while it was being saved".into()
            }
            Err(reason) => reason,
        };
        Ok(KvApplyOutcome::Conflict { reason })
    }

    /// Saves every row in one transaction, or none. Returns how many rows changed something.
    pub(super) async fn apply_rows(&self, db: u32, rows: &[RowMutation]) -> Result<u64> {
        if rows.is_empty() {
            return Ok(0);
        }
        let row_keys = rows.iter().map(row_key).collect::<Result<Vec<_>>>()?;
        // Each key, and whether a row changes its value.
        let mut keys: BTreeMap<&KvBytes, bool> = BTreeMap::new();
        for (row, key) in rows.iter().zip(&row_keys) {
            let changes_value =
                matches!(row, RowMutation::Update(_)) && row_cells(row).contains_key("value");
            *keys.entry(key).or_default() |= changes_value;
        }
        if !self.pool.share_a_slot(&row_keys) {
            return Err(rejected(
                "these rows belong to different slots of the cluster, which cannot be saved in one \
                 transaction. Nothing was saved. Save them one at a time"
                    .into(),
            ));
        }
        let result = match self.save_rows(db, rows, &row_keys, &keys).await {
            Err(e) if self.pool.moved(&row_keys[0], &e).await? => {
                self.save_rows(db, rows, &row_keys, &keys).await
            }
            result => result,
        };
        result.map_err(|e| self.pool.explain(e))
    }

    async fn save_rows(
        &self,
        db: u32,
        rows: &[RowMutation],
        row_keys: &[KvBytes],
        keys: &BTreeMap<&KvBytes, bool>,
    ) -> Result<u64> {
        let mut conn = self.pool.dedicated(db, &row_keys[0]).await?;
        let mut reads = pipe();
        reads.ignore_errors().cmd("WATCH");
        for key in keys.keys() {
            reads.arg(&key.0);
        }
        for (key, changes_value) in keys {
            reads.cmd("TYPE").arg(&key.0).cmd("PTTL").arg(&key.0);
            if *changes_value {
                reads.cmd("GET").arg(&key.0);
            }
        }
        let replies: Vec<Reply> = reads.query_async(&mut conn).await.map_err(redis_error)?;
        let mut replies = replies.into_iter();
        let mut next = || replies.next().unwrap_or(Reply::Nil);
        parse::<Reply>(next())?;
        let mut states = HashMap::new();
        for (key, changes_value) in keys {
            let kv_type = KvType::from_reply(&parse::<String>(next())?);
            let ttl: i64 = parse(next())?;
            let text = if *changes_value { next() } else { Reply::Nil };
            let state = match kv_type {
                Some(kv_type) if ttl != GONE => RowState {
                    // `GET` is an error for other types.
                    text: if kv_type == KvType::String {
                        parse::<Option<Vec<u8>>>(text)?.map(KvBytes)
                    } else {
                        None
                    },
                    kv_type: Some(kv_type),
                    ttl_ms: ttl.try_into().ok(),
                },
                _ => RowState::default(),
            };
            states.insert(*key, state);
        }

        let mut commands = Commands::new();
        let mut changed = 0;
        for (row, key) in rows.iter().zip(row_keys) {
            let row = row_commands(row, key, states.entry(key).or_default())?;
            changed += u64::from(!row.is_empty());
            commands.extend(row);
        }
        if commands.is_empty() || self.commit(db, conn, commands).await? {
            return Ok(changed);
        }
        Err(MantaError::Driver(
            "The transaction was aborted: another client changed one of the keys, or it has \
             expired. Nothing was saved. Refresh and try again"
                .into(),
        ))
    }

    async fn delete_command(&self) -> Result<&'static str> {
        Ok(self.kv_capabilities().await?.delete_command())
    }

    pub(super) async fn delete_keys(&self, db: u32, keys: &[KvBytes]) -> Result<u64> {
        if keys.is_empty() {
            return Ok(0);
        }
        let command = self.delete_command().await?;
        let mut pipe = pipe();
        pipe.ignore_errors();
        for key in keys {
            pipe.cmd(command).arg(&key.0);
        }
        let (mut deleted, mut failed) = (0, None::<(&KvBytes, String)>);
        let mut not_deleted = Vec::new();
        for (key, reply) in keys.iter().zip(self.pool.write_pipe(db, &pipe).await?) {
            match refusal(&reply) {
                // An unknown result matters more than a refusal: it changes what the count means.
                Some(why)
                    if failed.as_ref().is_none_or(|(_, first)| {
                        why.contains(MAYBE_SAVED) && !first.contains(MAYBE_SAVED)
                    }) =>
                {
                    failed = Some((key, why));
                }
                Some(_) => {}
                None => match parse::<u64>(reply)? {
                    0 => not_deleted.push(key),
                    count => deleted += count,
                },
            }
        }
        if failed.is_none() {
            failed = self.still_there(db, not_deleted).await.into_iter().next();
        }
        match failed {
            None => Ok(deleted),
            Some((key, why)) => Err(partly_deleted(deleted, keys.len(), key, &why)),
        }
    }

    pub(super) async fn dump_keys(&self, db: u32, keys: &[KvBytes]) -> Result<Vec<KvDumpEntry>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        // shortcut: a key that becomes a nested hash after this question still crashes KeyDB, no
        // command dumps only a known type.
        let mut types = pipe();
        types.ignore_errors();
        for key in keys {
            types.cmd("TYPE").arg(&key.0);
        }
        for (key, reply) in keys.iter().zip(self.pool.read_pipe(db, &types).await?) {
            let why = match refusal(&reply) {
                Some(why) => why,
                None if parse::<String>(reply)? == UNKNOWN_TYPE => {
                    "the server does not say what type it has. Manta does not ask for its data, \
                     because that can crash KeyDB"
                        .into()
                }
                None => continue,
            };
            return Err(unreadable(key, &why));
        }
        let mut pipe = pipe();
        pipe.ignore_errors();
        for key in keys {
            // The clock is read for each key, because large values take their time.
            // shortcut: a key that another client replaces between `DUMP` and `PTTL` gets its old
            // value with its new TTL, use `MULTI` for each key when a dump must be exact.
            pipe.cmd("DUMP").arg(&key.0).cmd("PTTL").arg(&key.0).cmd("TIME");
        }
        let mut replies = self.pool.read_pipe(db, &pipe).await?.into_iter();
        let mut entries = Vec::new();
        for key in keys {
            let mut next = || {
                let reply = replies.next().unwrap_or(Reply::Nil);
                match refusal(&reply) {
                    None => Ok(reply),
                    Some(why) => Err(unreadable(key, &why)),
                }
            };
            let payload: Option<Vec<u8>> = parse(next()?)?;
            let ttl: i64 = parse(next()?)?;
            let now = milliseconds(next()?)?;
            if let Some(payload) = payload.filter(|_| ttl != GONE) {
                entries.push(KvDumpEntry {
                    key: key.clone(),
                    expire_at_ms: u64::try_from(ttl).ok().map(|ttl| now + ttl),
                    payload,
                });
            }
        }
        Ok(entries)
    }

    pub(super) async fn restore_keys(
        &self,
        db: u32,
        entries: &[KvDumpEntry],
        replace: bool,
    ) -> Result<KvRestoreOutcome> {
        let now = milliseconds(self.pool.read(db, &cmd("TIME")).await?)?;
        // With `REPLACE`, an entry from the past would delete the key that is there now.
        let live: Vec<&KvDumpEntry> =
            entries.iter().filter(|e| e.expire_at_ms.is_none_or(|at| at > now)).collect();
        let mut outcome = KvRestoreOutcome {
            restored: 0,
            skipped: (entries.len() - live.len()) as u64,
            failed: Vec::new(),
        };
        if live.is_empty() {
            return Ok(outcome);
        }
        let mut pipe = pipe();
        pipe.ignore_errors();
        for entry in &live {
            pipe.cmd("RESTORE").arg(&entry.key.0).arg(entry.expire_at_ms.unwrap_or(0));
            pipe.arg(&entry.payload).arg("ABSTTL");
            if replace {
                pipe.arg("REPLACE");
            }
        }
        for (entry, reply) in live.into_iter().zip(self.pool.write_pipe(db, &pipe).await?) {
            match refusal(&reply) {
                None => outcome.restored += 1,
                Some(why) if why.starts_with("BUSYKEY") => outcome.skipped += 1,
                Some(why) => {
                    let why = self.pool.refused_at(&entry.key, why);
                    outcome.failed.push((entry.key.clone(), why));
                }
            }
        }
        Ok(outcome)
    }
}

/// The reply to `TIME`.
fn milliseconds(reply: Reply) -> Result<u64> {
    let (secs, micros): (u64, u64) = parse(reply)?;
    Ok(secs * 1000 + micros / 1000)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use manta_core::driver::DriverAdapter;
    use manta_core::keyvalue::{
        KvApplyOutcome, KvBytes, KvDumpEntry, KvKeyChange, KvOp, KvType, MAYBE_SAVED,
        deleted_despite,
    };
    use manta_core::{MantaError, Result};

    use crate::redis::RedisDriver;
    use crate::redis::PROBED_COMMANDS;
    use crate::redis::mock::Mock;
    use crate::redis::tests::connect_mock;

    const NO_DELAY: Duration = Duration::ZERO;

    fn bytes(s: &str) -> KvBytes {
        KvBytes(s.into())
    }

    async fn apply(
        drv: &RedisDriver,
        key: &str,
        expected: Option<KvType>,
        ops: Vec<KvOp>,
    ) -> Result<KvApplyOutcome> {
        drv.kv_apply("db0", KvKeyChange { key: bytes(key), expected, ops }).await
    }

    fn set_string(old: &str, new: &str) -> KvOp {
        KvOp::SetString { old: Some(bytes(old)), new: bytes(new) }
    }

    fn set_field(old: Option<&str>) -> KvOp {
        KvOp::HashSet { field: bytes("f"), old: old.map(bytes), new: bytes("new") }
    }

    async fn rename_alice(drv: &RedisDriver) -> Result<KvApplyOutcome> {
        apply(drv, "user:1", Some(KvType::String), vec![set_string("alice", "bob")]).await
    }

    /// Answers `HGET` with `old`, and `HPTTL` with `ttl`.
    fn answer_field(mock: &Mock, ttl: &'static str) {
        mock.script(move |command| {
            let reply = match command[0].as_str() {
                "HGET" => "$3\r\nold\r\n",
                "HPTTL" => ttl,
                _ => return None,
            };
            Some((reply.into(), NO_DELAY))
        });
    }

    #[tokio::test]
    async fn apply_uses_a_dedicated_connection() {
        let (drv, mock, _server) = connect_mock().await;
        mock.delay("EXEC", Duration::from_millis(100));
        let others = async {
            for _ in 0..20 {
                drv.execute_read("db0", "GET user:2", None).await.unwrap();
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let (outcome, ()) = tokio::join!(rename_alice(&drv), others);
        assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
        rename_alice(&drv).await.unwrap();
        let sessions = mock.sessions();
        let watching: Vec<_> =
            sessions.iter().filter(|s| s.iter().any(|c| c.starts_with("WATCH"))).collect();
        assert_eq!(
            watching[0],
            &[
                "CLIENT SETNAME manta",
                "WATCH user:1",
                "TYPE user:1",
                "GET user:1",
                "PTTL user:1",
                "MULTI",
                "SET user:1 bob",
                "PEXPIRE user:1 120000",
                "EXEC",
            ]
        );
        // The second change found `bob`, and did not reuse the first connection.
        assert_eq!(watching.len(), 2);
        assert_eq!(watching[1].len(), 5);
        assert_eq!((mock.value("user:1").as_str(), mock.ttl("user:1")), ("bob", 120));
    }

    #[tokio::test]
    async fn a_rename_comes_after_the_ttl() {
        let (drv, mock, _server) = connect_mock().await;
        let ops = vec![KvOp::Rename { to: bytes("new") }, set_string("alice", "bob")];
        let outcome = apply(&drv, "user:1", Some(KvType::String), ops).await;
        assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
        let commands = mock.sessions().pop().unwrap();
        assert_eq!(commands[..2], ["CLIENT SETNAME manta", "WATCH user:1 new"]);
        let saved = commands.iter().skip_while(|c| *c != "MULTI").skip(1);
        assert_eq!(
            saved.collect::<Vec<_>>(),
            ["SET user:1 bob", "PEXPIRE user:1 120000", "RENAMENX user:1 new", "EXEC"]
        );
        assert_eq!((mock.value("new").as_str(), mock.ttl("new")), ("bob", 120));
    }

    #[tokio::test]
    async fn an_untouched_ttl_is_not_sent_again() {
        let (drv, mock, _server) = connect_mock().await;
        let push = KvOp::ListPush { value: bytes("c"), front: false };
        let outcome = apply(&drv, "session:abc", Some(KvType::List), vec![push]).await;
        assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
        assert!(!mock.commands().iter().any(|c| c[0] == "PEXPIRE"));
        assert_eq!(mock.ttl("session:abc"), 60);
    }

    #[tokio::test]
    async fn a_change_without_ops_sends_nothing() {
        let (drv, mock, _server) = connect_mock().await;
        let before = (mock.commands().len(), mock.connections());
        let outcome = apply(&drv, "user:1", Some(KvType::Hash), vec![]).await;
        assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
        assert_eq!((mock.commands().len(), mock.connections()), before);
    }

    #[tokio::test]
    async fn a_change_the_server_would_refuse_is_never_sent() {
        let (drv, mock, _server) = connect_mock().await;
        let before = mock.commands().len();
        let score = |old: Option<&str>, score: &str| KvOp::ZSetAdd {
            member: bytes("m"),
            old_score: old.map(String::from),
            score: score.into(),
        };
        let entry = |id: Option<&str>, fields: usize| KvOp::StreamAdd {
            id: id.map(String::from),
            fields: vec![(bytes("f"), bytes("v")); fields],
        };
        let json = |new: &str| KvOp::SetJson { old: None, new: new.into() };
        let ttl = |ms| KvOp::SetTtl { ttl_ms: Some(ms) };
        let index = |index| KvOp::ListDel { index, old: bytes("a") };
        let set_index = KvOp::ListSet { index: 1, old: bytes("a"), new: bytes("b") };
        let rename = || KvOp::Rename { to: bytes("new") };
        let add = || KvOp::SetAdd { member: bytes("m") };
        use KvType::{Hash, Json, List, Set, Stream, String as Text, ZSet};
        let mut cases = vec![
            // Values that cannot be read.
            (Some(Stream), vec![entry(None, 0)]),
            (Some(Stream), vec![entry(Some("x"), 1)]),
            (Some(Stream), vec![entry(Some("+1-1"), 1)]),
            (Some(Stream), vec![entry(Some("1-*"), 1)]),
            (Some(Stream), vec![entry(Some("0-0"), 1)]),
            (Some(Stream), vec![entry(Some("2-0"), 1), entry(Some("1-0"), 1)]),
            (Some(Stream), vec![entry(None, 1), entry(Some("1-0"), 1)]),
            (Some(Stream), vec![entry(Some(&format!("{0}-{0}", u64::MAX)), 1), entry(None, 1)]),
            (Some(Stream), vec![KvOp::StreamDel { id: "-".into() }]),
            (Some(Json), vec![json("{")]),
            (Some(Json), vec![json("")]),
            (Some(Json), vec![json("1e400")]),
            (Some(Json), vec![json(r#""\ud800""#)]),
            (Some(Text), vec![ttl(0)]),
            (Some(Text), vec![ttl(u64::MAX)]),
            // Changes for another type.
            (Some(Hash), vec![add()]),
            (Some(Text), vec![set_field(None)]),
            (None, vec![add(), set_field(None)]),
            // Two changes to one item.
            (Some(List), vec![index(1), index(1)]),
            (Some(List), vec![set_index, index(1)]),
            (Some(Hash), vec![set_field(Some("a")), set_field(Some("a"))]),
            (Some(Text), vec![ttl(1), ttl(2)]),
            (Some(Set), vec![rename(), rename()]),
            // A new key without a value.
            (None, vec![ttl(5)]),
            (None, vec![rename()]),
            (None, vec![KvOp::DeleteKey]),
            // A delete next to changes that it would drop.
            (Some(Text), vec![set_string("alice", "bob"), KvOp::DeleteKey]),
            (Some(Text), vec![KvOp::DeleteKey, ttl(5)]),
        ];
        for text in ["", "abc", "NaN", "1e400", "-1e400", "1e-400", " 1", "1 ", "0x10"] {
            cases.push((Some(ZSet), vec![score(None, text)]));
            cases.push((None, vec![score(None, text)]));
        }
        for (expected, ops) in cases {
            let res = apply(&drv, "user:1", expected, ops.clone()).await;
            assert!(matches!(res, Err(MantaError::QueryRejected(_))), "{ops:?}: {res:?}");
        }
        assert_eq!(mock.commands().len(), before);
    }

    #[tokio::test]
    async fn a_reason_never_shows_values() {
        let (drv, _mock, _server) = connect_mock().await;
        let ops = vec![set_string("secret-old", "secret-new")];
        let outcome = apply(&drv, "user:1", Some(KvType::String), ops).await.unwrap();
        let KvApplyOutcome::Conflict { reason } = outcome else {
            panic!("the value was not compared");
        };
        assert!(!reason.contains("secret") && !reason.contains("alice"), "{reason}");
    }

    #[tokio::test]
    async fn a_type_change_during_the_check_is_a_conflict() {
        let wrong_type = "-WRONGTYPE Operation against a key holding the wrong kind of value\r\n";
        let field = || vec![set_field(Some("old"))];
        let delete_field = vec![KvOp::HashDel { field: bytes("f"), old: bytes("old") }];
        let delete_item = vec![KvOp::ListDel { index: 0, old: bytes("a") }];
        let entry = KvOp::StreamAdd { id: None, fields: vec![(bytes("f"), bytes("v"))] };
        let document = vec![KvOp::SetJson { old: Some(r#"{"a":1}"#.into()), new: "1".into() }];
        for (refused, reply, key, kv_type, ops) in [
            ("HGET", wrong_type, "user:2", Some(KvType::Hash), field()),
            ("HPTTL", wrong_type, "user:2", Some(KvType::Hash), field()),
            ("HLEN", wrong_type, "user:2", Some(KvType::Hash), delete_field),
            ("LINDEX", wrong_type, "session:abc", Some(KvType::List), delete_item),
            ("XINFO", wrong_type, "events", Some(KvType::Stream), vec![entry]),
            // Another client creates the key after `TYPE`.
            ("HGET", wrong_type, "new", None, vec![set_field(None)]),
            // RedisJSON has its own words.
            (
                "JSON.GET",
                "-Existing key has wrong Redis type\r\n",
                "doc",
                Some(KvType::Json),
                document,
            ),
        ] {
            let (drv, mock, _server) = connect_mock().await;
            mock.script(move |command| {
                let reply = match command[0].as_str() {
                    name if name == refused => reply,
                    "HGET" => "$3\r\nold\r\n",
                    _ => return None,
                };
                Some((reply.into(), NO_DELAY))
            });
            let outcome = apply(&drv, key, kv_type, ops).await;
            assert!(
                matches!(&outcome, Ok(KvApplyOutcome::Conflict { reason }) if reason.contains("type")),
                "{refused}: {outcome:?}"
            );
            assert!(!mock.commands().iter().any(|c| c[0] == "MULTI"));
        }
        // Any other refusal is still an error.
        let (drv, mock, _server) = connect_mock().await;
        mock.answer_once("HGET user:2 f", "-NOPERM No permissions to access a key");
        let err = apply(&drv, "user:2", Some(KvType::Hash), field()).await.unwrap_err();
        assert!(err.to_string().contains("NOPERM"), "{err}");
    }

    #[tokio::test]
    async fn an_unreadable_old_value_never_matches() {
        let (drv, mock, _server) = connect_mock().await;
        for (current, old) in [("$-1", "abc"), ("$3\r\nnan", "nan"), ("$3\r\nabc", "abc")] {
            mock.answer_once("ZSCORE board m", current);
            let delete = KvOp::ZSetDel { member: bytes("m"), old_score: old.into() };
            let outcome = apply(&drv, "board", Some(KvType::ZSet), vec![delete]).await.unwrap();
            assert!(matches!(outcome, KvApplyOutcome::Conflict { .. }), "{old}: {outcome:?}");
        }
        assert!(!mock.commands().iter().any(|c| c[0] == "MULTI"));
    }

    #[tokio::test]
    async fn a_connection_lost_before_exec_saved_nothing() {
        for command in ["WATCH user:1", "MULTI", "SET user:1 bob"] {
            let (drv, mock, _server) = connect_mock().await;
            mock.hang_up_instead_of_replying(command);
            let err = rename_alice(&drv).await.unwrap_err();
            assert!(matches!(err, MantaError::Connection(_)), "{command}: {err}");
            assert!(!err.to_string().contains("unknown"), "{command}: {err}");
            assert_eq!(mock.value("user:1"), "alice");
            assert_eq!(mock.times(command), 1);
        }
    }

    #[tokio::test]
    async fn a_connection_lost_after_exec_has_an_unknown_result() {
        let (drv, mock, _server) = connect_mock().await;
        mock.hang_up_instead_of_replying("EXEC");
        let err = rename_alice(&drv).await.unwrap_err();
        assert!(err.to_string().contains("result is unknown"), "{err}");
        assert_eq!(mock.times("EXEC"), 1);
    }

    #[tokio::test]
    async fn a_transaction_without_a_reply_in_time_has_an_unknown_result() {
        let (drv, mock, _server) = connect_mock().await;
        mock.delay("EXEC", Duration::from_secs(3600));
        let skip_the_wait = async {
            while mock.times("EXEC") == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            tokio::time::pause();
        };
        let (result, ()) = tokio::join!(rename_alice(&drv), skip_the_wait);
        tokio::time::resume();
        let err = result.unwrap_err();
        assert!(err.to_string().contains("result is unknown"), "{err}");
        assert_eq!(mock.times("EXEC"), 1);
    }

    #[tokio::test]
    async fn only_a_clean_exec_reply_means_applied() {
        for (reply, expected) in [
            // Two results, one of them an error: the other command ran.
            ("*2\r\n+OK\r\n-WRONGTYPE wrong kind of value", "WRONGTYPE wrong kind of value"),
            ("*2\r\n+OK\r\n-WRONGTYPE wrong kind of value", "may have been saved"),
            ("*2\r\n+OK\r\n-WRONGTYPE wrong kind of value", "Refresh"),
            ("-NOPERM User x may not run 'exec'", "NOPERM User x may not run 'exec'"),
            ("-EXECABORT Transaction discarded because of: OOM", "because of: OOM"),
            ("+OK", "unexpected"),
        ] {
            let (drv, mock, _server) = connect_mock().await;
            mock.answer_once("EXEC", reply);
            let err = rename_alice(&drv).await.unwrap_err();
            assert!(err.to_string().contains(expected), "{reply}: {err}");
        }
        let (drv, mock, _server) = connect_mock().await;
        mock.answer_once("EXEC", "*-1");
        let outcome = rename_alice(&drv).await.unwrap();
        assert!(matches!(outcome, KvApplyOutcome::Conflict { .. }), "{outcome:?}");
    }

    #[tokio::test]
    async fn a_field_ttl_is_kept_or_the_field_is_left_alone() {
        for (ttl, sent) in [
            ("*1\r\n:5000\r\n", Some("HPEXPIRE user:2 5000 FIELDS 1 f")),
            // Zero would delete the field.
            ("*1\r\n:0\r\n", Some("HPEXPIRE user:2 1 FIELDS 1 f")),
            ("*1\r\n:-1\r\n", None),
            // Servers before 7.4.
            ("-ERR unknown command 'HPTTL', with args beginning with: 'user:2'\r\n", None),
        ] {
            let (drv, mock, _server) = connect_mock().await;
            answer_field(&mock, ttl);
            let ops = vec![set_field(Some("old"))];
            let outcome = apply(&drv, "user:2", Some(KvType::Hash), ops).await;
            assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
            let commands: Vec<String> = mock.commands().iter().map(|c| c.join(" ")).collect();
            assert_eq!(commands.iter().find(|c| c.starts_with("HPEXPIRE")).map(|c| &**c), sent);
        }
        // Dragonfly knows field TTLs only in seconds.
        for (ttl, sent) in [
            ("*1\r\n:5\r\n", Some("HEXPIRE user:2 4 FIELDS 1 f")),
            ("*1\r\n:0\r\n", Some("HEXPIRE user:2 1 FIELDS 1 f")),
            ("*1\r\n:-1\r\n", None),
            ("-ERR unknown command `HTTL`\r\n", None),
        ] {
            let (drv, mock, _server) = connect_mock().await;
            mock.script(move |c| {
                let reply = match c[0].as_str() {
                    "HGET" => "$3\r\nold\r\n",
                    "HPTTL" => "-ERR unknown command `HPTTL`\r\n",
                    "HTTL" => ttl,
                    _ => return None,
                };
                Some((reply.into(), NO_DELAY))
            });
            let ops = vec![set_field(Some("old"))];
            let outcome = apply(&drv, "user:2", Some(KvType::Hash), ops).await;
            assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
            let commands: Vec<String> = mock.commands().iter().map(|c| c.join(" ")).collect();
            assert_eq!(commands.iter().find(|c| c.contains("EXPIRE")).map(|c| &**c), sent);
        }
        // `HPTTL` told the exact time, so `HTTL` does not matter.
        let (drv, mock, _server) = connect_mock().await;
        mock.script(|c| {
            let reply = match c[0].as_str() {
                "HGET" => "$3\r\nold\r\n",
                "HTTL" => "-NOPERM User x has no permissions to run the 'httl' command\r\n",
                _ => return None,
            };
            Some((reply.into(), NO_DELAY))
        });
        let ops = vec![set_field(Some("old"))];
        let outcome = apply(&drv, "user:2", Some(KvType::Hash), ops).await;
        assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
        assert_eq!(mock.times("HPEXPIRE user:2 5000 FIELDS 1 f"), 1);
        // The field expired after `HGET`. `HSET` would bring it back for good.
        let (drv, mock, _server) = connect_mock().await;
        answer_field(&mock, "*1\r\n:-2\r\n");
        let outcome = apply(&drv, "user:2", Some(KvType::Hash), vec![set_field(Some("old"))]).await;
        assert!(matches!(outcome.unwrap(), KvApplyOutcome::Conflict { .. }));
        // The TTL cannot be read, so it could not be restored either.
        answer_field(&mock, "-NOPERM User x may not run 'hpttl'\r\n");
        let res = apply(&drv, "user:2", Some(KvType::Hash), vec![set_field(Some("old"))]).await;
        assert!(res.unwrap_err().to_string().contains("NOPERM"));
        assert!(!mock.commands().iter().any(|c| c[0] == "MULTI"));
    }

    #[tokio::test]
    async fn delete_reports_what_was_deleted() {
        let (drv, mock, _server) = connect_mock().await;
        assert_eq!(drv.kv_delete("db0", &[]).await.unwrap(), 0);
        let keys = ["user:1", "gone", "user:1", "user:2"].map(bytes);
        assert_eq!(drv.kv_delete("db0", &keys).await.unwrap(), 2);

        mock.answer_once("UNLINK big", "-NOPERM No permissions to access a key");
        mock.answer_once("UNLINK board", "-NOPERM something else");
        let keys = ["big", "board", "cfg", "doc"].map(bytes);
        let err = drv.kv_delete("db0", &keys).await.unwrap_err();
        assert_eq!(deleted_despite(&err), 2);
        let err = err.to_string();
        assert!(err.contains("of 4") && err.contains("'big'"), "{err}");
        assert!(err.contains("NOPERM No permissions to access a key"), "{err}");

        mock.hang_up_instead_of_replying("UNLINK events");
        let err = drv.kv_delete("db0", &[bytes("events")]).await.unwrap_err();
        assert!(err.to_string().contains("result is unknown"), "{err}");
        assert_eq!(mock.times("UNLINK events"), 1);
    }

    #[tokio::test]
    async fn a_delete_uses_unlink_only_where_that_is_safe() {
        let known = "*1\r\n$1\r\nx\r\n";
        let probe = format!("COMMAND INFO {}", PROBED_COMMANDS.join(" "));
        let keydb = format!("*7\r\n{}{known}{known}", "*-1\r\n".repeat(5));
        let other = format!("*7\r\n{}*-1\r\n{known}", known.repeat(5));
        for (reply, sent, not_sent) in [
            (keydb.as_str(), "DEL", "UNLINK"),
            ("-NOPERM no\r\n", "DEL", "UNLINK"),
            (other.as_str(), "UNLINK", "DEL"),
        ] {
            let (drv, mock, _server) = connect_mock().await;
            mock.answer_once(&probe, reply.trim_end());
            assert_eq!(drv.kv_delete("db0", &[bytes("user:1")]).await.unwrap(), 1);
            let outcome = apply(&drv, "user:2", Some(KvType::Hash), vec![KvOp::DeleteKey]).await;
            assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
            for key in ["user:1", "user:2"] {
                assert_eq!(mock.times(&format!("{sent} {key}")), 1, "{reply}");
                assert_eq!(mock.times(&format!("{not_sent} {key}")), 0, "{reply}");
            }
        }
    }

    #[test]
    fn a_long_list_of_keys_that_were_not_deleted_ends_with_a_number() {
        let key = bytes("k");
        let kept = |count: usize| super::named(&vec![(&key, "why".into()); count]);
        assert_eq!(kept(2), "'k': why; 'k': why");
        assert_eq!(kept(5).matches("'k'").count(), 5);
        assert!(kept(6).ends_with("'k': why; and 1 more key"));
        assert!(kept(1_005).ends_with("'k': why; and 1000 more keys"));
    }

    /// KeyDB answers 0 and keeps the key while another client scans, for `DEL` too if
    /// `lazyfree-lazy-user-del` is on.
    #[tokio::test]
    async fn a_delete_that_the_server_did_not_do_is_an_error() {
        // With 1 the scripted `EXEC` empties the database: the key went away by itself.
        for goes_away in [false, true] {
            let (drv, mock, _server) = connect_mock().await;
            let store = mock.clone();
            mock.script(move |c| {
                (c[0] == "EXEC").then(|| {
                    if goes_away {
                        store.clear();
                    }
                    (b"*1\r\n:0\r\n".to_vec(), NO_DELAY)
                })
            });
            let outcome = apply(&drv, "user:2", Some(KvType::Hash), vec![KvOp::DeleteKey]).await;
            if goes_away {
                assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
            } else {
                let error = outcome.unwrap_err().to_string();
                assert!(error.contains("did not delete 'user:2'"), "{error}");
                assert!(error.contains("Nothing was changed"), "{error}");
                assert!(!error.contains(MAYBE_SAVED), "{error}");
            }
            assert_eq!((mock.times("EXEC"), mock.times("UNLINK user:2")), (1, 1));
        }

        let (drv, mock, _server) = connect_mock().await;
        assert_eq!(drv.kv_delete("db0", &[bytes("nope")]).await.unwrap(), 0);
        mock.answer_once("UNLINK user:1", ":0");
        let keys = ["nope", "user:1", "board"].map(bytes);
        let error = drv.kv_delete("db0", &keys).await.unwrap_err();
        assert_eq!(deleted_despite(&error), 1, "{error}");
        assert!(error.to_string().contains("'user:1' was not"), "{error}");
        assert_eq!(mock.times("UNLINK user:1"), 1);

        // Nobody can tell whether the key is still there.
        mock.answer_once("UNLINK user:1", ":0");
        mock.answer_once("TYPE user:1", "-NOPERM no");
        let error = drv.kv_delete("db0", &[bytes("user:1")]).await.unwrap_err().to_string();
        assert!(error.contains("NOPERM") && error.contains("'user:1' was not"), "{error}");
    }

    /// `alive` has a TTL of 5 s, `forever` has none, `dying` expires after its `DUMP`.
    fn script_dump(mock: &Mock) {
        mock.script(|command| {
            let reply = match (command[0].as_str(), command.get(1).map(String::as_str)) {
                ("DUMP", Some("alive" | "forever" | "dying")) => "$1\r\nx\r\n",
                ("DUMP", Some("secret")) => "-NOPERM No permissions to access a key\r\n",
                ("DUMP", _) => "$-1\r\n",
                ("PTTL", Some("alive")) => ":5000\r\n",
                ("PTTL", Some("forever")) => ":-1\r\n",
                ("PTTL", _) => ":-2\r\n",
                ("RESTORE", Some("taken")) => "-BUSYKEY Target key name already exists.\r\n",
                ("RESTORE", Some("bad")) => "-ERR Bad data format\r\n",
                ("RESTORE", _) => "+OK\r\n",
                _ => return None,
            };
            Some((reply.into(), NO_DELAY))
        });
    }

    fn entry(key: &str, expire_at_ms: Option<u64>) -> KvDumpEntry {
        KvDumpEntry { key: bytes(key), expire_at_ms, payload: b"x".to_vec() }
    }

    #[tokio::test]
    async fn a_key_of_an_unknown_type_is_never_dumped_or_measured() {
        let (drv, mock, _server) = connect_mock().await;
        mock.insert("nested", "unknown", "");
        let keys = ["user:1", "nested"].map(bytes);
        let error = drv.kv_dump("db0", &keys).await.unwrap_err().to_string();
        assert!(error.contains("'nested' could not be read") && error.contains("KeyDB"), "{error}");
        let request = manta_core::keyvalue::KvReadRequest {
            key: bytes("nested"),
            cursor: None,
            filter: None,
            count: 10,
        };
        let page = drv.kv_read("db0", request).await.unwrap();
        assert_eq!((page.kv_type, page.memory_bytes), (KvType::Other("unknown".into()), None));
        assert_eq!((mock.times("DUMP nested"), mock.times("MEMORY USAGE nested")), (0, 0));
    }

    #[tokio::test]
    async fn dump_leaves_out_keys_that_are_gone_but_never_a_refused_one() {
        let (drv, mock, _server) = connect_mock().await;
        script_dump(&mock);
        assert_eq!(drv.kv_dump("db0", &[]).await.unwrap(), []);
        let keys = ["alive", "gone", "dying", "forever"].map(bytes);
        let dump = drv.kv_dump("db0", &keys).await.unwrap();
        // The clock of the mock stands at 1000.5 s.
        assert_eq!(dump, [entry("alive", Some(1_005_500)), entry("forever", None)]);

        let err = drv.kv_dump("db0", &["alive", "secret"].map(bytes)).await.unwrap_err();
        assert!(err.to_string().contains("'secret'"), "{err}");
        assert!(err.to_string().contains("NOPERM"), "{err}");
    }

    #[tokio::test]
    async fn restore_reports_every_key() {
        let (drv, mock, _server) = connect_mock().await;
        script_dump(&mock);
        // `RESTORE … REPLACE` with a past expiry would delete the key that is there now.
        let past = [entry("old", Some(1_000_500)), entry("older", Some(0))];
        for replace in [false, true] {
            let outcome = drv.kv_restore("db0", &past, replace).await.unwrap();
            assert_eq!((outcome.restored, outcome.skipped, outcome.failed), (0, 2, vec![]));
        }
        assert!(!mock.commands().iter().any(|c| c[0] == "RESTORE"));

        let entries = [
            entry("new", Some(1_000_501)),
            entry("taken", None),
            entry("bad", None),
            entry("forever", None),
        ];
        let outcome = drv.kv_restore("db0", &entries, false).await.unwrap();
        assert_eq!((outcome.restored, outcome.skipped), (2, 1));
        assert_eq!(outcome.failed, [(bytes("bad"), "ERR Bad data format".to_string())]);
        assert_eq!(mock.times("RESTORE new 1000501 x ABSTTL"), 1);
        assert_eq!(mock.times("RESTORE forever 0 x ABSTTL"), 1);
        drv.kv_restore("db0", &entries[..1], true).await.unwrap();
        assert_eq!(mock.times("RESTORE new 1000501 x ABSTTL REPLACE"), 1);

        mock.hang_up_instead_of_replying("RESTORE lost 0 x ABSTTL");
        let err = drv.kv_restore("db0", &[entry("lost", None)], false).await.unwrap_err();
        assert!(err.to_string().contains("result is unknown"), "{err}");
        assert_eq!(mock.times("RESTORE lost 0 x ABSTTL"), 1);
    }
}
