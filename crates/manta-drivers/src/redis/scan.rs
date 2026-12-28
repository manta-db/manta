//! Cursor scans of the keyspace, and values read in parts.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use ::redis::{Cmd, FromRedisValue, Value as Reply, cmd, from_redis_value, pipe};
use manta_core::driver::{DriverAdapter, ReadBatch, Value};
use manta_core::keyvalue::{
    KvBytes, KvHashField, KvItems, KvKeyInfo, KvReadRequest, KvScanPage, KvScanRequest,
    KvStreamEntry, KvStreamGroup, KvType, KvValuePage,
};
use manta_core::{MantaError, Result};
use tokio::sync::mpsc::Sender;

use super::apply::{FIELD_TTL_COMMANDS, field_ttl_command, field_ttls};
use super::cluster::{Pool, only_db_0};
use super::connect::{Process, other_server, redis_error};
use super::reply::{bytes_cell, json, object};
use super::{COLLECTION_ITEM_CAP, RedisDriver, missing_key};

/// `SCAN` looks at this many keys at first.
pub(super) const SCAN_COUNT: usize = 500;
/// `COUNT` doubles up to this while rounds find fewer than [`FEW_MATCHES`] items.
const MAX_SCAN_COUNT: usize = 10_000;
const FEW_MATCHES: usize = 50;
/// A page ends with the first round trip that finishes after this. The rest is for that round trip:
/// a scan has to report its progress each second.
pub(super) const TIME_BUDGET: Duration = Duration::from_millis(850);
/// The longest JSON text that is opened.
const MAX_JSON_TEXT: u64 = 10 * 1024 * 1024;
/// A document that needs more memory on the server is refused without loading it. The text can be
/// several times larger or smaller than this number.
const MAX_JSON_MEMORY: u64 = 100 * 1024 * 1024;
/// The reply to `PTTL` for a key that does not exist.
pub(super) const GONE: i64 = -2;
/// The reply of KeyDB to `TYPE` for its nested hashes and cron jobs.
pub(super) const UNKNOWN_TYPE: &str = "unknown";
/// How many values one pipeline reads.
pub(super) const VALUE_BATCH: usize = 100;
/// Items per command when a whole collection is read.
const WHOLE_COUNT: usize = 1000;

type Pair = (Vec<u8>, Vec<u8>);
/// A reply and the process that sent it.
type Sent = (Reply, Process);

/// What one round of a scan found.
#[derive(Default)]
pub(super) struct Names {
    pub keys: Vec<KvBytes>,
    /// Where the next round goes on.
    pub next: Option<String>,
    /// How many keys the server looked at.
    pub examined: u64,
    /// Another server process answered, or the slots of the cluster changed. The scan must start
    /// again, because it could miss keys.
    pub restart: bool,
}

/// A position on the server and the size of the next step.
pub(super) struct Cursor {
    pub at: u64,
    pub count: usize,
    /// Names already returned: a `SCAN` command may repeat one.
    seen: HashSet<Vec<u8>>,
    /// The server process that the position belongs to, or `None` before its first reply. Each has
    /// its own order of keys, so a position means nothing to another one.
    pub process: Option<Process>,
}

/// The two parts of a `next_cursor`: the position, and the process that it belongs to.
fn split(cursor: &str) -> Result<(&str, Process)> {
    let parts = cursor.split_once('@').map(|(at, process)| (at, process.into()));
    parts.ok_or_else(|| not_a_position(cursor))
}

pub(super) fn not_a_position(text: &str) -> MantaError {
    MantaError::QueryRejected(format!("'{text}' is not a position to read from"))
}

impl Cursor {
    /// `cursor` comes from [`Self::text`].
    pub fn new(cursor: Option<&str>, count: usize) -> Result<Self> {
        let Some(cursor) = cursor else { return Ok(Self::at(0, None, count)) };
        let (at, process) = split(cursor)?;
        Ok(Self::at(at.parse().map_err(|_| not_a_position(at))?, Some(process), count))
    }

    pub fn at(at: u64, process: Option<Process>, count: usize) -> Self {
        Self { at, count, seen: HashSet::new(), process }
    }

    /// Whether a reply from `process` belongs to this position. The first reply decides.
    pub fn accepts(&mut self, process: &Process) -> bool {
        self.process.get_or_insert_with(|| process.clone()) == process
    }

    /// `at` as the position for a later read.
    fn text(&self, at: impl std::fmt::Display) -> String {
        format!("{at}@{}", self.process.as_deref().unwrap_or_default())
    }

    /// The `SCAN` for the next names that `req` asks for.
    pub fn scan_command(&self, req: &KvScanRequest) -> Cmd {
        let mut scan = cmd("SCAN");
        self.scan_args(&mut scan, Some(&req.pattern.0));
        if let Some(kv_type) = &req.type_filter {
            scan.arg("TYPE").arg(kv_type.as_redis());
        }
        scan
    }

    /// Adds the arguments after the name and key of a `SCAN`, `HSCAN`, `SSCAN` or `ZSCAN`.
    fn scan_args(&self, cmd: &mut Cmd, pattern: Option<&[u8]>) {
        cmd.arg(self.at);
        if let Some(pattern) = pattern {
            cmd.arg("MATCH").arg(pattern);
        }
        cmd.arg("COUNT").arg(self.count);
    }

    /// The new items in the reply to such a command. Moves to the next round.
    pub fn scanned<T: FromRedisValue>(
        &mut self,
        reply: Reply,
        name: impl Fn(&T) -> &Vec<u8>,
    ) -> Result<Vec<T>> {
        let (next, mut items): (u64, Vec<T>) = parse(reply)?;
        self.at = next;
        if items.len() < FEW_MATCHES && self.count < MAX_SCAN_COUNT {
            self.count = (self.count * 2).min(MAX_SCAN_COUNT);
        }
        items.retain(|item| self.seen.insert(name(item).clone()));
        Ok(items)
    }
}

/// Reads one string or collection in parts.
struct Loader<'a> {
    key: &'a KvBytes,
    filter: Option<&'a str>,
    cursor: Cursor,
    /// The last stream entry that was read.
    last_id: Option<String>,
    items: KvItems,
    /// Whether another part may follow.
    more: bool,
}

impl<'a> Loader<'a> {
    /// `count` is the size of a part, or 0 for the usual size.
    fn new(
        key: &'a KvBytes,
        kv_type: &KvType,
        cursor: Option<&str>,
        filter: Option<&'a str>,
        count: usize,
    ) -> Result<Self> {
        let (items, usual) = match kv_type {
            KvType::String => (KvItems::String(KvBytes(Vec::new())), 1024 * 1024),
            KvType::Hash => (KvItems::Hash(Vec::new()), 200),
            KvType::List => (KvItems::List { start: 0, items: Vec::new() }, 200),
            KvType::Set => (KvItems::Set(Vec::new()), 200),
            KvType::ZSet => (KvItems::ZSet(Vec::new()), 200),
            KvType::Stream => (KvItems::Stream { entries: Vec::new(), groups: Vec::new() }, 100),
            KvType::Json => (KvItems::Json(String::new()), 1),
            KvType::Other(_) => (KvItems::Unsupported, 1),
        };
        let count = if count == 0 { usual } else { count };
        let (cursor, last_id) = match cursor {
            Some(cursor) if *kv_type == KvType::Stream => {
                let (id, process) = split(cursor)?;
                (Cursor::at(0, Some(process), count), Some(id.to_string()))
            }
            cursor => (Cursor::new(cursor, count)?, None),
        };
        let mut loader = Self { key, filter, cursor, last_id, items, more: false };
        if let KvItems::List { start, .. } = &mut loader.items {
            *start = loader.cursor.at;
        }
        Ok(loader)
    }

    /// The command that reads the next part. JSON documents and unknown types have none.
    fn command(&self) -> Option<Cmd> {
        let on_key = |name: &str| {
            let mut cmd = cmd(name);
            cmd.arg(&self.key.0);
            cmd
        };
        let range = |name: &str| {
            let mut cmd = on_key(name);
            let end = self.cursor.at.saturating_add(self.cursor.count as u64 - 1);
            cmd.arg(self.cursor.at).arg(end);
            cmd
        };
        let scan = |name: &str| {
            let mut cmd = on_key(name);
            self.cursor.scan_args(&mut cmd, self.filter.map(str::as_bytes));
            cmd
        };
        Some(match &self.items {
            KvItems::String(_) => range("GETRANGE"),
            KvItems::Hash(_) => scan("HSCAN"),
            KvItems::List { .. } => range("LRANGE"),
            KvItems::Set(_) => scan("SSCAN"),
            KvItems::ZSet(_) if self.filter.is_some() => scan("ZSCAN"),
            KvItems::ZSet(_) => {
                let mut cmd = range("ZRANGE");
                cmd.arg("WITHSCORES");
                cmd
            }
            KvItems::Stream { .. } => {
                let mut cmd = on_key("XREVRANGE");
                match &self.last_id {
                    Some(id) => cmd.arg(format!("({id}")),
                    None => cmd.arg("+"),
                };
                cmd.arg("-").arg("COUNT").arg(self.cursor.count);
                cmd
            }
            KvItems::Json(_) | KvItems::Unsupported => return None,
        })
    }

    /// Whether the position is a cursor of the server, not an index.
    fn scans(&self) -> bool {
        match self.items {
            KvItems::Hash(_) | KvItems::Set(_) => true,
            KvItems::ZSet(_) => self.filter.is_some(),
            KvItems::String(_)
            | KvItems::List { .. }
            | KvItems::Stream { .. }
            | KvItems::Json(_)
            | KvItems::Unsupported => false,
        }
    }

    /// Adds the reply to [`Self::command`], unless the reply to a `PTTL` sent after it says that the
    /// key is gone. Returns whether the key is still there. Without this check, a key that expires
    /// between two parts looks complete: the server answers with an empty last part.
    fn accept_if_alive(&mut self, part: Sent, pttl: Sent) -> Result<bool> {
        if parse::<i64>(pttl.0)? == GONE {
            return Ok(false);
        }
        self.accept(part)?;
        Ok(true)
    }

    /// All parts must come from the same process.
    fn accept(&mut self, (reply, from): Sent) -> Result<()> {
        let reply: Reply = parse(reply)?;
        if !self.cursor.accepts(&from) {
            return Err(other_server());
        }
        let (before, scans) = (self.len(), self.scans());
        match &mut self.items {
            KvItems::String(value) => value.0 = parse(reply)?,
            KvItems::Hash(fields) => {
                let new = self.cursor.scanned(reply, |(field, _): &Pair| field)?;
                fields.extend(new.into_iter().map(|(field, value)| KvHashField {
                    field: KvBytes(field),
                    value: KvBytes(value),
                    ttl_ms: None,
                }));
            }
            KvItems::List { items, .. } => {
                items.extend(parse::<Vec<Vec<u8>>>(reply)?.into_iter().map(KvBytes));
            }
            KvItems::Set(members) => {
                members.extend(self.cursor.scanned(reply, |m| m)?.into_iter().map(KvBytes));
            }
            KvItems::ZSet(members) => {
                let new: Vec<(Vec<u8>, String)> = if scans {
                    self.cursor.scanned(reply, |(member, _)| member)?
                } else {
                    parse(reply)?
                };
                members.extend(new.into_iter().map(|(member, score)| (KvBytes(member), score)));
            }
            KvItems::Stream { entries, .. } => {
                let new: Vec<(String, Vec<Pair>)> = parse(reply)?;
                entries.extend(new.into_iter().map(|(id, fields)| KvStreamEntry {
                    id,
                    fields: fields.into_iter().map(|(f, v)| (KvBytes(f), KvBytes(v))).collect(),
                }));
                self.last_id = entries.last().map(|e| e.id.clone());
            }
            KvItems::Json(_) | KvItems::Unsupported => {}
        }
        if scans {
            self.more = self.cursor.at != 0;
        } else {
            let new = self.len() - before;
            self.cursor.at += new as u64;
            self.more = new == self.cursor.count;
        }
        Ok(())
    }

    fn len(&self) -> usize {
        match &self.items {
            KvItems::String(value) => value.0.len(),
            KvItems::Hash(fields) => fields.len(),
            KvItems::List { items, .. } => items.len(),
            KvItems::Set(members) => members.len(),
            KvItems::ZSet(members) => members.len(),
            KvItems::Stream { entries, .. } => entries.len(),
            KvItems::Json(_) | KvItems::Unsupported => 0,
        }
    }

    fn next_cursor(&self) -> Option<String> {
        self.more.then(|| match &self.last_id {
            Some(id) => self.cursor.text(id),
            None => self.cursor.text(self.cursor.at),
        })
    }
}

pub(super) fn parse<T: FromRedisValue>(reply: Reply) -> Result<T> {
    match reply {
        Reply::ServerError(e) => Err(redis_error(e.into())),
        reply => from_redis_value(reply).map_err(|e| redis_error(e.into())),
    }
}

/// The command that counts the items of a key.
pub(super) fn length_command(kv_type: &KvType) -> Option<&'static str> {
    match kv_type {
        KvType::String => Some("STRLEN"),
        KvType::Hash => Some("HLEN"),
        KvType::List => Some("LLEN"),
        KvType::Set => Some("SCARD"),
        KvType::ZSet => Some("ZCARD"),
        KvType::Stream => Some("XLEN"),
        KvType::Json | KvType::Other(_) => None,
    }
}

/// Refused for this user, by the ACL.
fn is_forbidden(reply: &Reply) -> bool {
    matches!(reply, Reply::ServerError(e) if e.code() == "NOPERM")
}

fn check_json_size(key: &KvBytes, size: u64, limit: u64, of: &str) -> Result<()> {
    if size <= limit {
        return Ok(());
    }
    Err(MantaError::QueryRejected(format!(
        "the JSON document '{}' has {size} bytes of {of}; the limit is {} MiB of {of}",
        key.display(),
        limit / (1024 * 1024)
    )))
}

/// The groups in an `XINFO GROUPS` reply.
fn stream_groups(reply: Reply) -> Result<Vec<KvStreamGroup>> {
    let groups: Vec<HashMap<String, Reply>> = parse(reply)?;
    let group = |mut group: HashMap<String, Reply>| {
        let mut take = |name: &str| group.remove(name).unwrap_or(Reply::Nil);
        Ok(KvStreamGroup {
            name: KvBytes(parse(take("name"))?),
            consumers: parse(take("consumers"))?,
            pending: parse(take("pending"))?,
            last_id: parse(take("last-delivered-id"))?,
        })
    };
    groups.into_iter().map(group).collect()
}

/// At most `cap` items as a grid cell.
fn grid_cell(items: KvItems, cap: usize) -> Value {
    let bulk = |b: KvBytes| Reply::BulkString(b.0);
    match items {
        KvItems::Hash(fields) => {
            let fields = fields.into_iter().take(cap);
            Value::Json(object(fields.flat_map(|f| [bulk(f.field), bulk(f.value)]).collect()))
        }
        KvItems::List { items, .. } | KvItems::Set(items) => {
            Value::Json(items.into_iter().take(cap).map(|item| json(bulk(item))).collect())
        }
        KvItems::ZSet(members) => {
            let entries = members.into_iter().take(cap).map(|(member, score)| {
                serde_json::json!({ "member": json(bulk(member)), "score": score })
            });
            Value::Json(entries.collect())
        }
        KvItems::Stream { entries, .. } => {
            let entries = entries.into_iter().take(cap).map(|entry| {
                let fields = entry.fields.into_iter().flat_map(|(f, v)| [bulk(f), bulk(v)]);
                serde_json::json!({ "id": entry.id, "fields": object(fields.collect()) })
            });
            Value::Json(entries.collect())
        }
        // Not collections.
        KvItems::String(_) | KvItems::Json(_) | KvItems::Unsupported => Value::Null,
    }
}

/// How often a list or an export starts again because another process answered, or the slots of a
/// cluster changed.
pub(super) const MAX_RESTARTS: usize = 3;

pub(super) fn scan_broken() -> MantaError {
    MantaError::Connection(
        "another server may have answered, the server was restarted, or the cluster moved slots to \
         other nodes, so this scan could miss keys. Start again when that has ended"
            .into(),
    )
}

impl RedisDriver {
    /// The names of at least `req.target` keys, unless the scan ends or its time is up.
    pub(super) async fn scan_names(
        &self,
        db: u32,
        req: &KvScanRequest,
    ) -> Result<Names> {
        let server = match &self.pool {
            Pool::One(server) => server,
            Pool::Cluster(cluster) => return only_db_0(db, cluster)?.scan_names(req).await,
        };
        let start = Instant::now();
        let mut begins = req.cursor.is_none();
        'scan: loop {
            let mut cursor = Cursor::new(req.cursor.as_deref(), SCAN_COUNT)?;
            let (mut keys, mut examined) = (Vec::new(), 0);
            loop {
                let (reply, from) = server.read_from(db, &cursor.scan_command(req)).await?;
                if !cursor.accepts(&from) {
                    // Nobody has seen the first keys yet, so they are looked for again without a
                    // word.
                    if std::mem::take(&mut begins) {
                        continue 'scan;
                    }
                    return Ok(Names { restart: true, ..Names::default() });
                }
                examined += cursor.count as u64;
                keys.extend(cursor.scanned(reply, |key| key)?.into_iter().map(KvBytes));
                if cursor.at == 0 || keys.len() >= req.target || start.elapsed() >= TIME_BUDGET {
                    let next = (cursor.at != 0).then(|| cursor.text(cursor.at));
                    return Ok(Names { keys, next, examined, restart: false });
                }
            }
        }
    }

    /// Every name that matches, up to `limit`, or a few more. A scan that must start again does so.
    pub(super) async fn all_names(
        &self,
        db: u32,
        pattern: &str,
        limit: usize,
    ) -> Result<Vec<KvBytes>> {
        let mut req = KvScanRequest {
            pattern: KvBytes(pattern.into()),
            type_filter: None,
            cursor: None,
            target: limit,
        };
        let (mut keys, mut restarts) = (Vec::new(), 0);
        loop {
            let names = self.scan_names(db, &req).await?;
            if names.restart {
                restarts += 1;
                if restarts > MAX_RESTARTS {
                    return Err(scan_broken());
                }
                keys.clear();
                req.cursor = None;
                continue;
            }
            keys.extend(names.keys);
            req.cursor = names.next;
            if req.cursor.is_none() || keys.len() >= limit {
                return Ok(keys);
            }
        }
    }

    /// Type and TTL of `keys`, without the keys that are gone, and the size of the database if the
    /// user may see it. For a cluster, the size is always `None`. With `strict`, a key that the user
    /// may not read is an error. Otherwise its type is `unknown`.
    pub(super) async fn describe(
        &self,
        db: u32,
        keys: Vec<KvBytes>,
        strict: bool,
    ) -> Result<(Vec<KvKeyInfo>, Option<u64>)> {
        let mut pipe = pipe();
        pipe.ignore_errors();
        let has_size = matches!(self.pool, Pool::One(_));
        if has_size {
            pipe.cmd("DBSIZE");
        } else if keys.is_empty() {
            return Ok((Vec::new(), None));
        }
        for key in &keys {
            pipe.cmd("TYPE").arg(&key.0).cmd("PTTL").arg(&key.0);
        }
        let mut replies = self.pool.read_pipe(db, &pipe).await?.into_iter();
        let size = if has_size { replies.next() } else { None };
        let total = size.filter(|r| !is_forbidden(r)).map(parse).transpose()?;
        let mut next = || replies.next().filter(|reply| strict || !is_forbidden(reply));
        let mut found = Vec::new();
        for key in keys {
            let kv_type = next().map_or(Ok(UNKNOWN_TYPE.into()), parse::<String>)?;
            let ttl = next().map_or(Ok(-1), parse::<i64>)?;
            if let Some(kv_type) = KvType::from_reply(&kv_type).filter(|_| ttl != GONE) {
                found.push(KvKeyInfo { key, kv_type, ttl_ms: ttl.try_into().ok() });
            }
        }
        Ok((found, total))
    }

    /// The type, TTL and length of `key`, or `None` if it is gone. The length is `None` for a type
    /// without a command for it, and if the server refuses the command.
    pub(super) async fn describe_key(
        &self,
        db: u32,
        key: &KvBytes,
    ) -> Result<Option<(KvKeyInfo, Option<u64>)>> {
        let (found, _) = self.describe(db, vec![key.clone()], true).await?;
        let Some(info) = found.into_iter().next() else {
            return Ok(None);
        };
        let Some(length) = length_command(&info.kv_type) else {
            return Ok(Some((info, None)));
        };
        let mut pipe = pipe();
        pipe.ignore_errors().cmd(length).arg(&key.0);
        let reply = self.pool.read_pipe(db, &pipe).await?.pop();
        Ok(Some((info, reply.and_then(|reply| parse(reply).ok()))))
    }

    pub(super) async fn scan_page(&self, db: u32, req: &KvScanRequest) -> Result<KvScanPage> {
        let Names { keys, next: mut next_cursor, examined, mut restart } =
            self.scan_names(db, req).await?;
        let changes = self.pool.changes(db);
        let (keys, mut total) = self.describe(db, keys, false).await?;
        // A process that lacks some of the keys leaves them out, and after the last page no later
        // scan notices it.
        if self.pool.changes(db) != changes {
            (next_cursor, restart) = (None, true);
        }
        if let Pool::Cluster(cluster) = &self.pool {
            total = cluster.key_count().await;
        }
        Ok(KvScanPage {
            keys,
            next_cursor,
            examined: examined.min(total.unwrap_or(examined)),
            total_keys: total.unwrap_or(0),
            restart,
        })
    }

    pub(super) async fn read_page(&self, db: u32, req: &KvReadRequest) -> Result<KvValuePage> {
        let start = Instant::now();
        let key = &req.key;
        let mut type_of = cmd("TYPE");
        type_of.arg(&key.0);
        let (kv_type, features) =
            tokio::join!(self.pool.read(db, &type_of), self.kv_capabilities());
        let kv_type = parse::<String>(kv_type?)?;
        let kv_type = KvType::from_reply(&kv_type).ok_or_else(|| missing_key(key))?;
        // A failed probe counts as a server without optional features.
        let (has_memory, has_field_ttl) =
            features.map_or((false, false), |f| (f.memory_usage, f.hash_field_ttl));
        // The question crashes KeyDB 6.3.4.
        let has_memory = has_memory && kv_type.as_redis() != UNKNOWN_TYPE;

        let mut loader = Loader::new(
            key,
            &kv_type,
            req.cursor.as_deref(),
            req.filter.as_deref(),
            req.count,
        )?;
        let target = loader.cursor.count;
        let page = loader.command();
        let length = length_command(&kv_type);
        let mut pipe = pipe();
        pipe.ignore_errors().cmd("OBJECT").arg("ENCODING").arg(&key.0);
        if has_memory {
            pipe.cmd("MEMORY").arg("USAGE").arg(&key.0);
        }
        if let Some(length) = length {
            pipe.cmd(length).arg(&key.0);
        }
        if let Some(page) = &page {
            pipe.add_command(page.clone());
        }
        if kv_type == KvType::Stream {
            pipe.cmd("XINFO").arg("GROUPS").arg(&key.0);
        }
        // Last, so that a key that is still there was there for the whole pipeline.
        pipe.cmd("PTTL").arg(&key.0);
        let mut replies = self.pool.read_pipe_from(db, &pipe).await?;
        let ttl: i64 = parse(replies.pop().unwrap_or_default().0)?;
        if ttl == GONE {
            return Err(missing_key(key));
        }
        let mut replies = replies.into_iter();
        let mut next = || replies.next().unwrap_or_default();
        let encoding = parse(next().0).ok();
        let memory_bytes = if has_memory { parse(next().0).ok() } else { None };
        let mut total_len = if length.is_some() { parse(next().0)? } else { 0 };
        if page.is_some() {
            loader.accept(next())?;
        }
        if let KvItems::Stream { groups, .. } = &mut loader.items {
            *groups = stream_groups(next().0).unwrap_or_default();
        }

        if loader.scans() {
            while loader.more && loader.len() < target && start.elapsed() < TIME_BUDGET {
                if !self.load_next(db, &mut loader).await? {
                    return Err(missing_key(key));
                }
            }
        } else {
            loader.more &= loader.cursor.at < total_len;
        }
        match &mut loader.items {
            KvItems::Hash(fields) if has_field_ttl => self.load_field_ttls(db, key, fields).await?,
            KvItems::Json(text) => {
                check_json_size(key, memory_bytes.unwrap_or(0), MAX_JSON_MEMORY, "memory")?;
                let reply = self.pool.read(db, cmd("JSON.GET").arg(&key.0)).await?;
                *text = parse::<Option<String>>(reply)?.ok_or_else(|| missing_key(key))?;
                total_len = text.len() as u64;
                check_json_size(key, total_len, MAX_JSON_TEXT, "text")?;
            }
            _ => {}
        }
        Ok(KvValuePage {
            ttl_ms: ttl.try_into().ok(),
            total_len,
            encoding,
            memory_bytes,
            next_cursor: loader.next_cursor(),
            items: loader.items,
            kv_type,
        })
    }

    /// Reads the next part. Returns whether the key is still there.
    async fn load_next(&self, db: u32, loader: &mut Loader<'_>) -> Result<bool> {
        let Some(command) = loader.command() else {
            return Ok(true);
        };
        let mut pipe = pipe();
        pipe.ignore_errors().add_command(command).cmd("PTTL").arg(&loader.key.0);
        let mut replies = self.pool.read_pipe_from(db, &pipe).await?.into_iter();
        let mut next = || replies.next().unwrap_or_default();
        loader.accept_if_alive(next(), next())
    }

    async fn load_field_ttls(
        &self,
        db: u32,
        key: &KvBytes,
        fields: &mut [KvHashField],
    ) -> Result<()> {
        if fields.is_empty() {
            return Ok(());
        }
        let mut pipe = pipe();
        pipe.ignore_errors();
        for command in FIELD_TTL_COMMANDS {
            pipe.add_command(field_ttl_command(command, key, fields.iter().map(|f| &f.field)));
        }
        let replies = self.pool.read_pipe(db, &pipe).await?;
        for (reply, ms) in replies.into_iter().zip([1, 1000]) {
            // The times are left out if the server refuses to tell them.
            let ttls = field_ttls(reply).ok().flatten().unwrap_or_default();
            for (field, ttl) in fields.iter_mut().zip(ttls) {
                let ttl = u64::try_from(ttl).ok().map(|ttl| ttl.saturating_mul(ms));
                field.ttl_ms = field.ttl_ms.or(ttl);
            }
        }
        Ok(())
    }

    /// The grid rows of `keys`, without the keys that are gone. With `whole`, collections of any
    /// size are complete, and a value that cannot be read is an error. Otherwise collections are cut
    /// after [`COLLECTION_ITEM_CAP`] items, and such an error is shown in its cell.
    ///
    /// There is no time limit: a collection up to the cap must be complete, and `HSCAN` can return a
    /// few fields of a small hash and a cursor for the rest.
    pub(super) async fn load_rows(
        &self,
        db: u32,
        keys: &[KvKeyInfo],
        whole: bool,
    ) -> Result<Vec<Vec<Value>>> {
        let (cap, count) = if whole {
            (usize::MAX, WHOLE_COUNT)
        } else {
            (COLLECTION_ITEM_CAP, COLLECTION_ITEM_CAP)
        };
        let mut pipe = pipe();
        pipe.ignore_errors();
        let mut reads = Vec::new();
        for info in keys {
            let loader = Loader::new(&info.key, &info.kv_type, None, None, count)?;
            let replies = match (&info.kv_type, loader.command()) {
                (KvType::String, _) => {
                    pipe.cmd("GET").arg(&info.key.0);
                    1
                }
                (KvType::Json, _) if whole => {
                    pipe.cmd("JSON.GET").arg(&info.key.0);
                    1
                }
                (KvType::Stream, _) if !whole => 0,
                (_, Some(command)) => {
                    pipe.add_command(command).cmd("PTTL").arg(&info.key.0);
                    2
                }
                (_, None) => 0,
            };
            reads.push((info, loader, replies));
        }
        let replies =
            if pipe.is_empty() { Vec::new() } else { self.pool.read_pipe_from(db, &pipe).await? };
        let mut replies = replies.into_iter();
        let mut rows = Vec::new();
        for (info, loader, count) in reads {
            let first: Vec<Sent> = replies.by_ref().take(count).collect();
            let value = if first.is_empty() {
                Value::Text(format!("<{}>", info.kv_type.as_redis()))
            } else {
                match self.load_value(db, loader, first, cap).await {
                    Ok(Some(value)) => value,
                    Ok(None) => continue,
                    // The user may not read this key, or its type changed since the scan.
                    Err(MantaError::Auth(m) | MantaError::Driver(m))
                        if !whole && (m.starts_with("NOPERM") || m.starts_with("WRONGTYPE")) =>
                    {
                        Value::Text(format!("<{m}>"))
                    }
                    Err(e) => return Err(e),
                }
            };
            // Rounded like the reply to `TTL`.
            let ttl = info.ttl_ms.map_or(-1, |ms| ((ms + 500) / 1000) as i64);
            rows.push(vec![
                bytes_cell(info.key.0.clone()),
                Value::Text(info.kv_type.as_redis().into()),
                Value::Int(ttl),
                value,
            ]);
        }
        Ok(rows)
    }

    /// The value that starts with the replies `first`, or `None` if the key is gone. They are the
    /// whole value, or one part of a collection and a `PTTL`.
    async fn load_value(
        &self,
        db: u32,
        mut loader: Loader<'_>,
        first: Vec<Sent>,
        cap: usize,
    ) -> Result<Option<Value>> {
        let mut first = first.into_iter();
        let value = first.next().unwrap_or_default();
        let Some(pttl) = first.next() else {
            return Ok(parse::<Option<Vec<u8>>>(value.0)?.map(bytes_cell));
        };
        let mut alive = loader.accept_if_alive(value, pttl)?;
        while alive && loader.more && loader.len() < cap {
            alive = self.load_next(db, &mut loader).await?;
        }
        Ok(alive.then(|| grid_cell(loader.items, cap)))
    }

    /// Sends the rows of every key that matches `pattern`, in the order of the scan.
    // shortcut: a key comes twice if the server returns it on two pages, which happens when it
    // shrinks its key table. Remember the sent keys if that matters more than the memory they need.
    pub(super) async fn stream_keys(
        &self,
        db: u32,
        pattern: String,
        batch: usize,
        tx: &Sender<ReadBatch>,
    ) -> Result<u64> {
        let mut req = KvScanRequest {
            pattern: KvBytes(pattern.into()),
            type_filter: None,
            cursor: None,
            target: SCAN_COUNT,
        };
        // A cluster tells whether a replica took over since the last question.
        let takeovers = async || match self.pool {
            Pool::Cluster(_) => self.pool.current_primary(db).await,
            Pool::One(_) => Ok(None),
        };
        let before = takeovers().await?;
        let (mut sent, mut restarts) = (0, 0);
        loop {
            let scan = async {
                let names = self.scan_names(db, &req).await?;
                // Before `describe`, which leaves out the keys that another process lacks.
                let changes = self.pool.changes(db);
                let keys = self.describe(db, names.keys, true).await?.0;
                Ok::<_, MantaError>((keys, names.next, names.restart, changes))
            };
            let (keys, next, restart, changes) = tokio::select! {
                _ = tx.closed() => return Ok(sent),
                page = scan => page?,
            };
            if restart {
                restarts += 1;
                // The rows that were sent cannot be taken back.
                if sent > 0 || restarts > MAX_RESTARTS {
                    return Err(scan_broken());
                }
                req.cursor = None;
                continue;
            }
            for keys in keys.chunks(batch.clamp(1, VALUE_BATCH)) {
                let rows = tokio::select! {
                    _ = tx.closed() => return Ok(sent),
                    rows = self.load_rows(db, keys, true) => rows?,
                };
                let count = rows.len() as u64;
                if count > 0 && tx.send(ReadBatch::Rows(rows)).await.is_err() {
                    return Ok(sent);
                }
                sent += count;
            }
            req.cursor = next;
            // Without a cursor, no later scan notices that the last values came from another
            // process, which may lack some of the keys.
            if self.pool.changes(db) != changes || takeovers().await? != before {
                return Err(other_server());
            }
            if req.cursor.is_none() {
                return Ok(sent);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use manta_core::MantaError;
    use manta_core::driver::{DriverAdapter, PageRequest, ReadBatch, ReadSource, Value};
    use manta_core::keyvalue::{
        KvBytes, KvHashField, KvItems, KvReadRequest, KvScanRequest, KvStreamEntry, KvStreamGroup,
        KvType, KvValuePage, is_missing_key,
    };
    use tokio::sync::mpsc;

    use crate::redis::RedisDriver;
    use crate::redis::mock::{Mock, scan_reply, spawn_mock_redis};
    use crate::redis::tests::{connect_mock, connect_with};

    const NO_DELAY: Duration = Duration::ZERO;
    const MIB: usize = 1024 * 1024;

    fn bytes(s: &str) -> KvBytes {
        KvBytes(s.into())
    }

    fn scan(pattern: &str) -> KvScanRequest {
        KvScanRequest { pattern: bytes(pattern), type_filter: None, cursor: None, target: 500 }
    }

    fn read(key: &str) -> KvReadRequest {
        KvReadRequest { key: bytes(key), cursor: None, filter: None, count: 0 }
    }

    /// The `COUNT` of every `command` that the mock received.
    fn counts(mock: &Mock, command: &str) -> Vec<usize> {
        let count = |c: &Vec<String>| {
            let at = c.iter().position(|a| a == "COUNT").unwrap();
            c[at + 1].parse().unwrap()
        };
        mock.commands().iter().filter(|c| c[0] == command).map(count).collect()
    }

    /// Answers each `command` with the next of `replies`, and with the last one from then on.
    fn answer_in_turn(mock: &Mock, command: &'static str, replies: Vec<Vec<u8>>) {
        let mut turn = 0;
        mock.script(move |c| {
            (c[0] == command).then(|| {
                turn += 1;
                (replies[turn.min(replies.len()) - 1].clone(), NO_DELAY)
            })
        });
    }

    fn assert_no_whole_reads(mock: &Mock) {
        for command in mock.commands() {
            let line = command.join(" ");
            assert!(!["HGETALL", "SMEMBERS", "KEYS"].contains(&command[0].as_str()), "{line}");
            assert!(command[0] != "LRANGE" || command[3] != "-1", "{line}");
        }
    }

    async fn stream(drv: &RedisDriver, object: &str, batch: usize) -> (u64, Vec<Vec<Value>>) {
        let (tx, mut rx) = mpsc::channel(100);
        let source = ReadSource::Object { object: object.into(), filter: None, sort: Vec::new() };
        let sent = drv.stream_read("db0", source, batch, tx).await.unwrap();
        assert!(matches!(rx.recv().await, Some(ReadBatch::Columns(c)) if c.len() == 4));
        let mut rows = Vec::new();
        while let Some(message) = rx.recv().await {
            let ReadBatch::Rows(part) = message else {
                panic!("the columns came twice");
            };
            assert!((1..=batch).contains(&part.len()));
            rows.extend(part);
        }
        (sent, rows)
    }

    async fn fetch(drv: &RedisDriver, object: &str) -> Vec<Vec<Value>> {
        let req = PageRequest { object: object.into(), limit: 100, ..Default::default() };
        drv.fetch_page("db0", req).await.unwrap().rows
    }

    #[tokio::test]
    async fn scan_uses_one_pipeline_for_metadata() {
        let (drv, mock, _server) = connect_mock().await;
        for i in 0..500 {
            mock.insert(&format!("many:{i}"), "hash", "a");
        }
        mock.hold_metadata_until(1000);
        let page = tokio::time::timeout(Duration::from_secs(5), drv.kv_scan("db0", scan("many:*")));
        let page = page.await.expect("the commands were not sent together").unwrap();
        assert_eq!(page.keys.len(), 500);
        assert!(page.keys.iter().all(|k| k.kv_type == KvType::Hash && k.ttl_ms.is_none()));
        assert_eq!(page.next_cursor, None);
        assert!(page.total_keys > 500);
        assert_eq!(page.examined, 500);
    }

    #[tokio::test]
    async fn scan_returns_within_the_time_budget() {
        let (drv, mock, _server) = connect_mock().await;
        mock.script(|c| {
            ["SCAN", "HSCAN"]
                .contains(&c[0].as_str())
                .then(|| (scan_reply(1, &[]), Duration::from_millis(50)))
        });
        let start = Instant::now();
        let mut filtered = read("user:2");
        filtered.filter = Some("rare*".into());
        // Two databases, so that neither waits for the other.
        let (page, value) =
            tokio::join!(drv.kv_scan("db0", scan("rare:*")), drv.kv_read("db1", filtered));
        assert!(start.elapsed() < Duration::from_millis(1500), "{:?}", start.elapsed());
        let page = page.unwrap();
        assert_eq!(page.next_cursor, mock.cursor("1"));
        assert!(page.examined > 0);
        assert!(page.examined <= page.total_keys);
        assert_eq!(value.unwrap().next_cursor, mock.cursor("1"));
    }

    #[tokio::test]
    async fn scan_page_has_no_duplicate_keys() {
        let (drv, mock, _server) = connect_mock().await;
        let replies = vec![
            scan_reply(5, &[b"user:1", b"user:2", b"user:1"]),
            scan_reply(0, &[b"user:2", b"board"]),
        ];
        answer_in_turn(&mock, "SCAN", replies);
        let page = drv.kv_scan("db0", scan("*")).await.unwrap();
        let keys: Vec<String> = page.keys.iter().map(|k| k.key.display()).collect();
        assert_eq!(keys, ["user:1", "user:2", "board"]);
        assert_eq!(page.keys[0].ttl_ms, Some(120_000));
    }

    #[tokio::test]
    async fn sparse_scan_raises_the_count() {
        let (drv, mock, _server) = connect_mock().await;
        let mut replies = vec![scan_reply(9, &[]); 7];
        replies.push(scan_reply(0, &[]));
        answer_in_turn(&mock, "SCAN", replies);
        drv.kv_scan("db0", scan("rare:*")).await.unwrap();
        assert_eq!(counts(&mock, "SCAN"), [500, 1000, 2000, 4000, 8000, 10_000, 10_000, 10_000]);
    }

    #[tokio::test]
    async fn a_scan_stops_at_its_target_and_goes_on_from_its_cursor() {
        let (drv, mock, _server) = connect_mock().await;
        answer_in_turn(&mock, "SCAN", vec![scan_reply(77, &[b"user:1", b"user:2"])]);
        let mut req = scan("user:*");
        req.target = 2;
        req.type_filter = Some(KvType::Hash);
        let page = drv.kv_scan("db0", req.clone()).await.unwrap();
        assert_eq!(page.next_cursor, mock.cursor("77"));
        req.cursor = page.next_cursor;
        drv.kv_scan("db0", req).await.unwrap();
        for cursor in [0, 77] {
            let line = format!("SCAN {cursor} MATCH user:* COUNT 500 TYPE hash");
            assert_eq!(mock.times(&line), 1, "{line}");
        }
    }

    #[tokio::test]
    async fn a_scan_drops_expired_keys_and_keeps_forbidden_ones() {
        let (drv, mock, _server) = connect_mock().await;
        mock.insert("secret", "string", "x");
        let keys: [&[u8]; 4] = [b"gone", b"secret", b"board", b"user:1"];
        answer_in_turn(&mock, "SCAN", vec![scan_reply(0, &keys)]);
        mock.answer_once("TYPE secret", "-NOPERM No permissions to access a key");
        mock.answer_once("PTTL secret", "-NOPERM No permissions to access a key");
        mock.answer_once("DBSIZE", "-NOPERM no permissions");
        // This key expired after its `TYPE`.
        mock.answer_once("PTTL board", ":-2");
        let page = drv.kv_scan("db0", scan("*")).await.unwrap();
        assert_eq!((page.examined, page.total_keys), (500, 0));
        let keys: Vec<_> = page.keys.iter().map(|k| (k.key.display(), k.kv_type.clone())).collect();
        assert_eq!(
            keys,
            [
                ("secret".to_string(), KvType::Other("unknown".into())),
                ("user:1".to_string(), KvType::String),
            ]
        );
        mock.answer_once("TYPE secret", "-BUSY Redis is busy running a script.");
        let err = drv.kv_scan("db0", scan("*")).await.unwrap_err();
        assert!(err.to_string().contains("BUSY"), "{err}");
    }

    #[tokio::test]
    async fn a_broken_cursor_is_an_error() {
        let (drv, mock, _server) = connect_mock().await;
        for cursor in [Some("7".into()), mock.cursor("x1")] {
            let mut req = scan("*");
            req.cursor = cursor;
            let Err(MantaError::QueryRejected(m)) = drv.kv_scan("db0", req).await else {
                panic!("not refused");
            };
            assert!(!m.contains("run-"), "{m}");
        }
        assert_eq!(counts(&mock, "SCAN"), [0; 0]);
        for key in ["user:1", "user:2", "session:abc", "big_set", "board"] {
            let mut req = read(key);
            req.cursor = mock.cursor("-1");
            let res = drv.kv_read("db0", req).await;
            assert!(matches!(res, Err(MantaError::QueryRejected(_))), "{key}: {res:?}");
        }
    }

    #[tokio::test]
    async fn reads_never_load_whole_collections() {
        let (drv, mock, _server) = connect_mock().await;
        for key in ["user:1", "user:2", "session:abc", "big_set", "board", "events", "doc"] {
            drv.kv_read("db0", read(key)).await.unwrap();
        }
        fetch(&drv, "*").await;
        stream(&drv, "*", 10).await;
        assert_no_whole_reads(&mock);
    }

    #[tokio::test]
    async fn every_type_is_read_with_its_metadata() {
        let (drv, mock, _server) = connect_mock().await;
        let page = async |key: &str| {
            let page = drv.kv_read("db0", read(key)).await.unwrap();
            assert_eq!(page.encoding.as_deref(), Some("raw"), "{key}");
            assert_eq!(page.memory_bytes, Some(64), "{key}");
            assert_eq!(page.next_cursor, None, "{key}");
            page
        };
        let text = page("user:1").await;
        assert_eq!((text.total_len, text.ttl_ms), (5, Some(120_000)));
        assert_eq!(text.items, KvItems::String(bytes("alice")));
        let hash = page("user:2").await;
        assert_eq!((hash.total_len, hash.ttl_ms), (2, None));
        let field = KvHashField { field: bytes("name"), value: bytes("bob"), ttl_ms: Some(5000) };
        assert_eq!(hash.items, KvItems::Hash(vec![field]));
        assert_eq!(mock.times("HPTTL user:2 FIELDS 1 name"), 1);
        let items = vec![bytes("a"), bytes("b")];
        let list = KvItems::List { start: 0, items: items.clone() };
        assert_eq!(page("session:abc").await.items, list);
        mock.insert("tags", "set", "a");
        assert_eq!(page("tags").await.items, KvItems::Set(items));
        mock.script(|c| {
            (c[0] == "ZRANGE").then(|| (b"*2\r\n$1\r\na\r\n$5\r\n1e+30\r\n".to_vec(), NO_DELAY))
        });
        assert_eq!(page("board").await.items, KvItems::ZSet(vec![(bytes("a"), "1e+30".into())]));
        let events = page("events").await;
        assert_eq!(events.total_len, 2);
        assert_eq!(
            events.items,
            KvItems::Stream {
                entries: vec![KvStreamEntry {
                    id: "1-0".into(),
                    fields: vec![(bytes("a"), bytes("x"))],
                }],
                groups: vec![KvStreamGroup {
                    name: bytes("g1"),
                    consumers: 1,
                    pending: 3,
                    last_id: "1-0".into(),
                }],
            }
        );
        let doc = page("doc").await;
        assert_eq!((doc.kv_type, doc.total_len), (KvType::Json, 7));
        assert_eq!(doc.items, KvItems::Json(r#"{"a":1}"#.into()));
        mock.insert("bloom", "MBbloom--", "x");
        assert_eq!(page("bloom").await.items, KvItems::Unsupported);
        for line in [
            "GETRANGE user:1 0 1048575",
            "HSCAN user:2 0 COUNT 200",
            "LRANGE session:abc 0 199",
            "SSCAN tags 0 COUNT 200",
            "ZRANGE board 0 199 WITHSCORES",
            "XREVRANGE events + - COUNT 100",
        ] {
            assert_eq!(mock.times(line), 1, "{line}");
        }
    }

    #[tokio::test]
    async fn a_key_is_described_without_its_value() {
        let (drv, mock, _server) = connect_mock().await;
        // Above the limit for reading.
        mock.insert("doc", "ReJSON-RL", &format!("\"{}\"", "x".repeat(10 * MIB)));
        let describe = async |key: &str| {
            let found = drv.kv_describe("db0", &bytes(key)).await.unwrap();
            found.map(|(info, length)| (info.kv_type, info.ttl_ms, length))
        };
        assert_eq!(describe("user:1").await, Some((KvType::String, Some(120_000), Some(5))));
        assert_eq!(describe("user:2").await, Some((KvType::Hash, None, Some(2))));
        assert_eq!(describe("doc").await, Some((KvType::Json, None, None)));
        assert_eq!(describe("missing").await, None);
        for command in mock.commands() {
            assert!(
                !["JSON.GET", "GETRANGE", "GET", "HSCAN"].contains(&command[0].as_str()),
                "{command:?}"
            );
        }
    }

    #[tokio::test]
    async fn cancelled_scan_leaves_the_connection_usable() {
        let (drv, mock, _server) = connect_mock().await;
        mock.script(|c| {
            (c[0] == "SCAN").then(|| (scan_reply(0, &[b"user:2"]), Duration::from_millis(300)))
        });
        let dropped =
            tokio::time::timeout(Duration::from_millis(20), drv.kv_scan("db0", scan("*"))).await;
        assert!(dropped.is_err());
        let page = drv.kv_read("db0", read("user:1")).await.unwrap();
        assert_eq!(page.items, KvItems::String(bytes("alice")));
    }

    #[tokio::test]
    async fn string_read_is_capped() {
        let (drv, mock, _server) = connect_mock().await;
        mock.insert("large", "string", &"x".repeat(3 * MIB));
        let mut req = read("large");
        let mut sizes = Vec::new();
        loop {
            let page = drv.kv_read("db0", req.clone()).await.unwrap();
            assert_eq!(page.total_len, 3 * 1024 * 1024);
            let KvItems::String(part) = page.items else {
                panic!("not a string: {:?}", page.items);
            };
            sizes.push(part.0.len());
            if sizes.len() == 1 {
                assert_eq!(page.next_cursor, mock.cursor("1048576"));
            }
            req.cursor = page.next_cursor;
            if req.cursor.is_none() {
                break;
            }
        }
        assert_eq!(sizes, [MIB; 3]);
    }

    #[tokio::test]
    async fn field_ttls_in_seconds_are_read_too() {
        let (drv, mock, _server) = connect_mock().await;
        mock.script(|c| {
            (c[0] == "HPTTL").then(|| (b"-ERR unknown command `HPTTL`\r\n".to_vec(), NO_DELAY))
        });
        let page = drv.kv_read("db0", read("user:2")).await.unwrap();
        assert!(matches!(&page.items, KvItems::Hash(f) if f[0].ttl_ms == Some(5000)), "{page:?}");
    }

    #[tokio::test]
    async fn expired_key_reads_as_not_found() {
        let (drv, mock, _server) = connect_mock().await;
        let gone = |res: Result<KvValuePage, MantaError>| match res {
            Err(MantaError::QueryRejected(m)) => assert!(m.contains("no longer exists"), "{m}"),
            other => panic!("{other:?}"),
        };
        let error = drv.kv_read("db0", read("missing")).await.unwrap_err();
        assert!(is_missing_key(&error, &KvBytes("missing".into())), "{error}");
        assert!(!is_missing_key(&error, &KvBytes("another".into())));
        // The key expires after its `TYPE`.
        for key in ["user:1", "user:2", "events", "doc"] {
            mock.answer_once(&format!("PTTL {key}"), ":-2");
            gone(drv.kv_read("db0", read(key)).await);
        }
        mock.answer_once("JSON.GET doc", "$-1");
        gone(drv.kv_read("db0", read("doc")).await);
    }

    #[tokio::test]
    async fn a_failed_probe_does_not_fail_a_read() {
        let (drv, mock, _server) = connect_mock().await;
        mock.script(|c| (c[0] == "INFO").then(|| (b"-BUSY Redis is busy.\r\n".to_vec(), NO_DELAY)));
        let page = drv.kv_read("db0", read("user:2")).await.unwrap();
        let KvItems::Hash(fields) = page.items else {
            panic!("not a hash: {:?}", page.items);
        };
        assert_eq!((fields.len(), fields[0].ttl_ms, page.memory_bytes), (1, None, None));
        drv.kv_read("db0", read("doc")).await.unwrap();
        drv.kv_scan("db0", scan("*")).await.unwrap();
        for command in mock.commands() {
            let measured = command[0] == "MEMORY" && command[1] == "USAGE";
            assert!(!measured && command[0] != "HPTTL", "{command:?}");
        }
    }

    #[tokio::test]
    async fn refused_extras_are_left_out_but_a_refused_page_is_an_error() {
        let (drv, mock, _server) = connect_mock().await;
        mock.script(|c| {
            ["OBJECT", "MEMORY", "HPTTL", "HTTL", "XINFO"]
                .contains(&c[0].as_str())
                .then(|| (b"-NOPERM no permissions\r\n".to_vec(), NO_DELAY))
        });
        let hash = drv.kv_read("db0", read("user:2")).await.unwrap();
        assert_eq!((hash.encoding, hash.memory_bytes), (None, None));
        assert!(
            matches!(&hash.items, KvItems::Hash(f) if f[0].ttl_ms.is_none()),
            "{:?}",
            hash.items
        );
        let events = drv.kv_read("db0", read("events")).await.unwrap();
        let KvItems::Stream { entries, groups } = events.items else {
            panic!("not a stream: {:?}", events.items);
        };
        assert_eq!((entries.len(), groups.len()), (1, 0));
        for (key, line) in [
            ("user:2", "HSCAN user:2 0 COUNT 200"),
            ("user:2", "HLEN user:2"),
            ("doc", "JSON.GET doc"),
        ] {
            mock.answer_once(line, "-NOPERM no permissions for this");
            let err = drv.kv_read("db0", read(key)).await.unwrap_err();
            assert!(err.to_string().contains("NOPERM no permissions for this"), "{line}: {err}");
        }
    }

    #[tokio::test]
    async fn a_filtered_page_goes_on_until_it_is_full() {
        let (drv, mock, _server) = connect_mock().await;
        let replies = vec![
            scan_reply(3, &[]),
            scan_reply(5, &[b"a", b"1", b"a", b"1"]),
            scan_reply(8, &[b"b", b"2", b"c", b"3"]),
        ];
        answer_in_turn(&mock, "ZSCAN", replies);
        let mut req = read("board");
        req.filter = Some("*x*".into());
        req.count = 2;
        let page = drv.kv_read("db0", req).await.unwrap();
        let members = [("a", "1"), ("b", "2"), ("c", "3")];
        // The third item came in the same reply as the second.
        assert_eq!(
            page.items,
            KvItems::ZSet(members.map(|(m, s)| (bytes(m), s.to_string())).to_vec())
        );
        assert_eq!(page.next_cursor, mock.cursor("8"));
        assert_eq!(mock.times("ZSCAN board 0 MATCH *x* COUNT 2"), 1);
    }

    #[tokio::test]
    async fn lists_and_sorted_sets_go_on_by_index_and_streams_by_id() {
        let (drv, mock, _server) = connect_mock().await;
        let mut req = read("big");
        req.count = 2;
        req.cursor = mock.cursor("4");
        let page = drv.kv_read("db0", req).await.unwrap();
        assert!(matches!(page.items, KvItems::List { start: 4, ref items } if items.len() == 2));
        assert_eq!(page.next_cursor, mock.cursor("6"));
        assert_eq!(mock.times("LRANGE big 4 5"), 1);

        let mut req = read("events");
        req.count = 1;
        let page = drv.kv_read("db0", req.clone()).await.unwrap();
        assert_eq!(page.next_cursor, mock.cursor("1-0"));
        req.cursor = page.next_cursor;
        drv.kv_read("db0", req).await.unwrap();
        assert_eq!(mock.times("XREVRANGE events (1-0 - COUNT 1"), 1);
    }

    #[tokio::test]
    async fn documents_are_limited_by_their_text_and_only_huge_ones_by_memory() {
        let (drv, mock, _server) = connect_mock().await;
        let refusal = |res: Result<KvValuePage, MantaError>| match res {
            Err(MantaError::QueryRejected(m)) => m,
            other => panic!("not refused: {:?}", other.map(|page| page.total_len)),
        };
        // Little text that needs much memory.
        mock.answer_once("MEMORY USAGE doc", &format!(":{}", 100 * MIB));
        assert_eq!(drv.kv_read("db0", read("doc")).await.unwrap().total_len, 7);
        assert_eq!(mock.times("JSON.GET doc"), 1);
        mock.answer_once("MEMORY USAGE doc", &format!(":{}", 100 * MIB + 1));
        let message = refusal(drv.kv_read("db0", read("doc")).await);
        assert!(message.contains("104857601 bytes of memory"), "{message}");
        assert_eq!(mock.times("JSON.GET doc"), 1);
        // Much text that needs little memory, or an unknown amount. The two quotes count.
        mock.insert("doc", "ReJSON-RL", &format!("\"{}\"", "x".repeat(10 * MIB - 1)));
        for memory in [":64", "-NOPERM no permissions"] {
            mock.answer_once("MEMORY USAGE doc", memory);
            let message = refusal(drv.kv_read("db0", read("doc")).await);
            assert!(message.contains("10485761 bytes of text"), "{message}");
        }
    }

    /// Answers `command` for `key` with `parts`, and lets the key expire before the last one.
    fn expire_before_the_last_part(
        mock: &Mock,
        command: &'static str,
        key: &'static str,
        parts: Vec<Vec<u8>>,
    ) {
        let mut turn = 0;
        mock.script(move |c| {
            if c.get(1).is_none_or(|k| k != key) {
                return None;
            }
            if c[0] == command {
                turn += 1;
                return Some((parts[turn.min(parts.len()) - 1].clone(), NO_DELAY));
            }
            (c[0] == "PTTL" && turn >= parts.len()).then(|| (b":-2\r\n".to_vec(), NO_DELAY))
        });
    }

    fn list_reply(items: usize) -> Vec<u8> {
        format!("*{items}\r\n{}", "$1\r\na\r\n".repeat(items)).into_bytes()
    }

    #[tokio::test]
    async fn a_key_that_expires_between_two_parts_is_not_a_row() {
        let (drv, mock, _server) = connect_mock().await;
        for (command, kind, first) in [
            ("HSCAN", "hash", Some(scan_reply(7, &[b"a", b"1"]))),
            ("SSCAN", "set", Some(scan_reply(7, &[b"a"]))),
            ("LRANGE", "list", Some(list_reply(1000))),
            ("ZRANGE", "zset", Some(list_reply(2000))),
            // Gone right after its `TYPE`.
            ("HSCAN", "hash", None),
            ("XREVRANGE", "stream", None),
        ] {
            mock.insert("x:1", kind, "a");
            let is_scan = command.ends_with("SCAN");
            let end = if is_scan { scan_reply(0, &[]) } else { list_reply(0) };
            let parts: Vec<Vec<u8>> = first.into_iter().chain([end]).collect();
            expire_before_the_last_part(&mock, command, "x:1", parts.clone());
            assert_eq!(stream(&drv, "x:*", 10).await, (0, vec![]), "{command}");
            if is_scan {
                expire_before_the_last_part(&mock, command, "x:1", parts);
                assert_eq!(fetch(&drv, "x:*").await, Vec::<Vec<Value>>::new(), "{command}");
            }
        }
    }

    #[tokio::test]
    async fn a_key_that_expires_between_two_parts_reads_as_not_found() {
        let (drv, mock, _server) = connect_mock().await;
        let parts = vec![scan_reply(7, &[b"a", b"1"]), scan_reply(0, &[])];
        expire_before_the_last_part(&mock, "HSCAN", "user:2", parts);
        let mut req = read("user:2");
        req.filter = Some("*a*".into());
        let res = drv.kv_read("db0", req).await;
        assert!(
            matches!(&res, Err(MantaError::QueryRejected(m)) if m.contains("no longer exists")),
            "{res:?}"
        );
    }

    #[tokio::test]
    async fn an_export_fails_on_a_key_that_the_user_may_not_read() {
        let (drv, mock, _server) = connect_mock().await;
        for line in ["TYPE user:1", "PTTL user:1", "GET user:1", "HSCAN user:2 0 COUNT 1000"] {
            mock.answer_once(line, "-NOPERM No permissions to access a key");
            let (tx, _rx) = mpsc::channel(100);
            let source =
                ReadSource::Object { object: "user:*".into(), filter: None, sort: Vec::new() };
            let err = drv.stream_read("db0", source, 10, tx).await.unwrap_err();
            assert!(err.to_string().contains("NOPERM No permissions"), "{line}: {err}");
        }
        // The size of the database is not part of the export.
        mock.answer_once("DBSIZE", "-NOPERM no permissions");
        assert_eq!(stream(&drv, "user:*", 10).await.0, 2);
    }

    #[tokio::test]
    async fn a_key_that_changes_its_type_does_not_hide_the_others() {
        let (drv, mock, _server) = connect_mock().await;
        let refusal = "-WRONGTYPE Operation against a key holding the wrong kind of value";
        mock.answer_once("HSCAN user:2 0 COUNT 200", refusal);
        let rows = fetch(&drv, "user:*").await;
        assert_eq!(rows[0][3], Value::Text("alice".into()));
        assert!(rows[1][3].to_string().starts_with("<WRONGTYPE "), "{:?}", rows[1]);
        mock.answer_once("HSCAN user:2 0 COUNT 1000", refusal);
        let (tx, _rx) = mpsc::channel(100);
        let source = ReadSource::Object { object: "user:*".into(), filter: None, sort: Vec::new() };
        let err = drv.stream_read("db0", source, 10, tx).await.unwrap_err();
        assert!(err.to_string().contains("WRONGTYPE"), "{err}");
        // Other errors do not belong to one key.
        mock.answer_once("HSCAN user:2 0 COUNT 200", "-BUSY Redis is busy running a script.");
        let req = PageRequest { object: "user:*".into(), limit: 100, ..Default::default() };
        assert!(drv.fetch_page("db0", req).await.is_err());
    }

    #[tokio::test]
    async fn listed_prefixes_are_patterns_for_their_own_keys() {
        let (drv, mock, _server) = connect_mock().await;
        let keys: [&[u8]; 3] = [b"t4[ab]:1", br"a\*?:1", b" pad:1"];
        answer_in_turn(&mock, "SCAN", vec![scan_reply(0, &keys)]);
        let schema = drv.get_schema("db0", None).await.unwrap();
        let objects: Vec<&str> = schema.objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(objects, ["*", " pad:*", r"a\\\*\?:*", r"t4\[ab\]:*"]);
        for object in &objects[1..] {
            fetch(&drv, object).await;
            stream(&drv, object, 10).await;
            assert_eq!(mock.times(&format!("SCAN 0 MATCH {object} COUNT 500")), 2, "{object}");
        }
    }

    #[tokio::test]
    async fn prefixes_end_at_the_separator_of_the_connection() {
        let keys: [&[u8]; 7] =
            [b"a::1", b"a::b::2", b"b:c::1", b"x/1", b"*[1", b"::1", b"plain:1"];
        for (separator, expected) in [
            ("::", vec!["*", "a::*", "b:c::*"]),
            ("/", vec!["*", "x/*"]),
            // Part of a pattern would match keys of other prefixes.
            ("*[", vec!["*"]),
            ("[", vec!["*", r"\*\[*"]),
            ("  ", vec!["*", "a:*", "b:*", "plain:*"]),
        ] {
            let (port, mock, _server) = spawn_mock_redis().await;
            let options = serde_json::json!({"kind": "redis", "key_separator": separator});
            let options = serde_json::from_value(options).unwrap();
            let drv = connect_with(port, Default::default(), Some(options)).await.unwrap();
            answer_in_turn(&mock, "SCAN", vec![scan_reply(0, &keys)]);
            let schema = drv.get_schema("db0", None).await.unwrap();
            let objects: Vec<&str> = schema.objects.iter().map(|o| o.name.as_str()).collect();
            assert_eq!(objects, expected, "{separator:?}");
        }
    }

    #[tokio::test]
    async fn fetch_page_loads_a_small_collection_whole() {
        let (drv, mock, _server) = connect_mock().await;
        mock.insert("tags", "set", "a");
        // After many deletes, the first reply can hold only some of the fields.
        let mut turn = 0;
        mock.script(move |c| {
            ["HSCAN", "SSCAN"].contains(&c[0].as_str()).then(|| {
                turn += 1;
                match turn {
                    1 => (scan_reply(7, &[b"a", b"1"]), Duration::from_millis(1100)),
                    2 => (scan_reply(0, &[b"b", b"2"]), NO_DELAY),
                    3 => (scan_reply(7, &[b"x"]), NO_DELAY),
                    _ => (scan_reply(0, &[b"y"]), NO_DELAY),
                }
            })
        });
        let hash = fetch(&drv, "user:2").await.remove(0);
        assert_eq!(hash[1], Value::Text("hash".into()));
        assert_eq!(hash[2], Value::Int(-1));
        assert_eq!(hash[3], Value::Json(serde_json::json!({"a": "1", "b": "2"})));
        let set = fetch(&drv, "tags").await.remove(0);
        assert_eq!(set[3], Value::Json(serde_json::json!(["x", "y"])));
    }

    #[tokio::test]
    async fn fetch_page_loads_at_most_200_items() {
        let (drv, mock, _server) = connect_mock().await;
        let names: Vec<String> = (0..300).map(|i| format!("m{i}")).collect();
        let items: Vec<&[u8]> = names.iter().map(|n| n.as_bytes()).collect();
        answer_in_turn(&mock, "SSCAN", vec![scan_reply(0, &items)]);
        let row = fetch(&drv, "big_set").await.remove(0);
        assert!(matches!(&row[3], Value::Json(j) if j.as_array().unwrap().len() == 200));
        // A stream keeps its placeholder.
        assert_eq!(fetch(&drv, "events").await[0][3], Value::Text("<stream>".into()));
    }

    #[tokio::test]
    async fn one_unreadable_key_does_not_hide_the_others() {
        let (drv, mock, _server) = connect_mock().await;
        mock.answer_once("HSCAN user:2 0 COUNT 200", "-NOPERM no permissions");
        // This key expires before its value is read.
        mock.insert("user:3", "string", "x");
        mock.answer_once("GET user:3", "$-1");
        let rows = fetch(&drv, "user:*").await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][3], Value::Text("alice".into()));
        assert!(rows[1][3].to_string().contains("NOPERM"), "{:?}", rows[1]);
    }

    #[tokio::test]
    async fn schema_lists_the_64_largest_prefixes() {
        let (drv, mock, _server) = connect_mock().await;
        let mut names: Vec<String> = (0..70).map(|i| format!("a{i:02}:x")).collect();
        names.extend((0..6000).map(|i| format!("z:{i}")));
        let replies = names
            .chunks(1000)
            .enumerate()
            .map(|(i, part)| {
                let items: Vec<&[u8]> = part.iter().map(|n| n.as_bytes()).collect();
                scan_reply(i as u64 + 1, &items)
            })
            .collect();
        answer_in_turn(&mock, "SCAN", replies);
        let schema = drv.get_schema("db0", None).await.unwrap();
        let objects: Vec<&str> = schema.objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(objects.len(), 65);
        assert_eq!((objects[0], objects[1], objects[64]), ("*", "a00:*", "z:*"));
        assert_eq!(counts(&mock, "SCAN").len(), 5);
        assert!(mock.commands().iter().all(|c| c[0] != "TYPE"));
    }

    #[tokio::test]
    async fn stream_read_sends_every_key_and_whole_collections() {
        let (drv, mock, _server) = connect_mock().await;
        mock.insert("s:text", "string", "hello");
        mock.insert("s:hash", "hash", "a");
        mock.insert("s:events", "stream", "a");
        mock.insert("s:json", "ReJSON-RL", r#"{"a":1}"#);
        mock.insert("s:other", "MBbloom--", "a");
        let mut scans = 0;
        let mut turn = 0;
        mock.script(move |c| match c[0].as_str() {
            "SCAN" => {
                scans += 1;
                let reply = match scans {
                    1 => scan_reply(4, &[b"s:text", b"s:hash"]),
                    2 => scan_reply(6, &[]),
                    _ => scan_reply(0, &[b"s:events", b"s:json", b"s:other"]),
                };
                Some((reply, NO_DELAY))
            }
            "HSCAN" => {
                turn += 1;
                let fields: Vec<String> = (0..300).map(|i| format!("{turn}-{i}")).collect();
                let items: Vec<&[u8]> =
                    fields.iter().flat_map(|f| [f.as_bytes(), b"v".as_slice()]).collect();
                Some((scan_reply(if turn < 3 { turn } else { 0 }, &items), NO_DELAY))
            }
            "XREVRANGE" if c[2] != "+" => Some((b"*0\r\n".to_vec(), NO_DELAY)),
            _ => None,
        });
        let (sent, rows) = stream(&drv, "s:*", 2).await;
        assert_eq!(sent, 5);
        let cells: Vec<(String, String)> =
            rows.iter().map(|r| (r[0].to_string(), r[3].to_string())).collect();
        assert_eq!(cells[0], ("s:text".into(), "hello".into()));
        assert!(matches!(&rows[1][3], Value::Json(j) if j.as_object().unwrap().len() == 900));
        assert_eq!(
            rows[2][3],
            Value::Json(serde_json::json!([{"id": "1-0", "fields": {"a": "x"}}]))
        );
        assert_eq!(cells[3], ("s:json".into(), r#"{"a":1}"#.into()));
        assert_eq!(cells[4].1, "<MBbloom-->");
        assert_no_whole_reads(&mock);
    }

    #[tokio::test]
    async fn stream_read_stops_when_the_receiver_is_gone() {
        let (drv, mock, _server) = connect_mock().await;
        // Without an end, and without a row to send.
        mock.script(|c| (c[0] == "SCAN").then(|| (scan_reply(1, &[]), Duration::from_millis(5))));
        let (tx, mut rx) = mpsc::channel(1);
        let source = ReadSource::Object { object: "*".into(), filter: None, sort: Vec::new() };
        let receive = async {
            rx.recv().await.unwrap();
            drop(rx);
        };
        let read = drv.stream_read("db0", source, 10, tx);
        let both = async { tokio::join!(read, receive) };
        let (sent, ()) = tokio::time::timeout(Duration::from_secs(5), both).await.unwrap();
        assert_eq!(sent.unwrap(), 0);
    }

    #[tokio::test]
    async fn stream_read_still_runs_commands() {
        let (drv, _mock, _server) = connect_mock().await;
        let (tx, mut rx) = mpsc::channel(10);
        let source = ReadSource::Query("LRANGE session:abc 0 5".into());
        assert_eq!(drv.stream_read("db0", source, 1, tx).await.unwrap(), 2);
        assert!(matches!(rx.recv().await, Some(ReadBatch::Columns(_))));
        for i in 0..2 {
            assert!(
                matches!(rx.recv().await, Some(ReadBatch::Rows(r)) if r[0][0] == Value::Int(i))
            );
        }
    }

    /// The connection ends without a reply to `line`, and `process` answers from then on.
    fn restart_at(mock: &Mock, line: &str, process: Option<&str>) {
        mock.set_process(process);
        mock.hang_up_instead_of_replying(line);
    }

    async fn export(drv: &RedisDriver, object: &str) -> Result<u64, MantaError> {
        let (tx, mut rx) = mpsc::channel(100);
        let source = ReadSource::Object { object: object.into(), filter: None, sort: Vec::new() };
        let read = drv.stream_read("db0", source, 10, tx);
        tokio::join!(read, async { while rx.recv().await.is_some() {} }).0
    }

    /// Each process has its own order of keys, so the rest of the scan would lack some of them.
    #[tokio::test]
    async fn a_scan_starts_again_when_another_process_answers() {
        for (process, restarts) in [(None, true), (Some("another"), true), (Some("same"), false)] {
            let (drv, mock, _server) = connect_mock().await;
            mock.set_process(Some("same"));
            answer_in_turn(&mock, "SCAN", vec![scan_reply(7, &[b"user:1"])]);
            let mut req = scan("*");
            req.target = 1;
            // The first connection was opened before the name of the process was set.
            mock.hang_up_instead_of_replying("SCAN 0 MATCH * COUNT 500");
            req.cursor = drv.kv_scan("db0", req.clone()).await.unwrap().next_cursor;
            assert!(req.cursor.is_some());
            restart_at(&mock, "SCAN 7 MATCH * COUNT 500", process);
            let page = drv.kv_scan("db0", req.clone()).await.unwrap();
            assert_eq!((page.restart, page.next_cursor.is_none()), (restarts, restarts));
            // From the start, it works.
            req.cursor = None;
            let page = drv.kv_scan("db0", req.clone()).await.unwrap();
            assert!(!page.restart);
            // Without a name, the same connection still counts as the same process.
            req.cursor = page.next_cursor;
            assert!(!drv.kv_scan("db0", req).await.unwrap().restart);
        }
    }

    #[tokio::test]
    async fn the_first_page_starts_again_without_a_word() {
        let (drv, mock, _server) = connect_mock().await;
        let replies = vec![
            scan_reply(7, &[b"board"]),
            scan_reply(9, &[b"cfg"]),
            scan_reply(9, &[b"user:1"]),
            scan_reply(0, &[b"user:2"]),
        ];
        answer_in_turn(&mock, "SCAN", replies);
        restart_at(&mock, "SCAN 7 MATCH * COUNT 1000", Some("another"));
        let page = drv.kv_scan("db0", scan("*")).await.unwrap();
        let keys: Vec<String> = page.keys.iter().map(|k| k.key.display()).collect();
        // The second reply was lost, and the third belongs to the old position.
        assert_eq!((page.restart, keys), (false, vec!["user:2".to_string()]));
    }

    /// The names are complete, but a process without the last writes would leave some of them out.
    #[tokio::test]
    async fn keys_are_not_described_by_another_process() {
        let (drv, mock, _server) = connect_mock().await;
        restart_at(&mock, "TYPE user:1", Some("another"));
        assert!(drv.kv_scan("db0", scan("user:1")).await.unwrap().restart);
        assert_eq!(drv.kv_scan("db0", scan("user:1")).await.unwrap().keys.len(), 1);
    }

    #[tokio::test]
    async fn a_value_is_not_read_from_two_processes() {
        for (key, kind, line) in [
            ("h", "hash", "HSCAN h 7 COUNT 2"),
            ("s", "set", "SSCAN s 7 COUNT 2"),
            ("big", "list", "LRANGE big 2 3"),
        ] {
            let (drv, mock, _server) = connect_mock().await;
            mock.insert(key, kind, "a");
            mock.script(|c| {
                ["HSCAN", "SSCAN"]
                    .contains(&c[0].as_str())
                    .then(|| (scan_reply(7, &[b"a", b"b", b"c", b"d"]), NO_DELAY))
            });
            let mut req = read(key);
            req.count = 2;
            req.cursor = drv.kv_read("db0", req.clone()).await.unwrap().next_cursor;
            assert!(req.cursor.is_some(), "{key}");
            restart_at(&mock, line, Some("another"));
            let error = drv.kv_read("db0", req.clone()).await.unwrap_err().to_string();
            assert!(error.contains("Refresh to start again"), "{key}: {error}");
            assert!(!error.contains("another\"") && !error.contains("run-"), "{error}");
            req.cursor = None;
            drv.kv_read("db0", req).await.unwrap();
        }
    }

    #[tokio::test]
    async fn an_export_fails_when_another_process_answers() {
        // At the second part of a value, and at the only one of the last key.
        for (object, line) in
            [("user:2", "HSCAN user:2 7 COUNT 2000"), ("user:1", "GET user:1")]
        {
            let (drv, mock, _server) = connect_mock().await;
            answer_in_turn(
                &mock,
                "HSCAN",
                vec![scan_reply(7, &[b"a", b"b"]), scan_reply(0, &[b"c", b"d"])],
            );
            restart_at(&mock, line, Some("another"));
            let error = export(&drv, object).await.unwrap_err().to_string();
            assert!(error.contains("start again"), "{object}: {error}");
            assert_eq!(export(&drv, object).await.unwrap(), 1);
        }
    }

    /// Only the shared connection of a database counts, not each new one.
    #[tokio::test]
    async fn changes_of_the_process_are_counted_for_each_database() {
        let (drv, mock, _server) = connect_mock().await;
        assert_eq!(drv.kv_server_changes("db0"), 0);
        mock.hang_up_instead_of_replying("GET a");
        drv.execute_read("db0", "GET a", None).await.unwrap();
        assert_eq!(drv.kv_server_changes("db0"), 0);
        restart_at(&mock, "GET a", None);
        drv.execute_read("db0", "GET a", None).await.unwrap();
        drv.execute_read("db1", "GET a", None).await.unwrap();
        assert_eq!((drv.kv_server_changes("db0"), drv.kv_server_changes("db1")), (1, 0));
    }

    /// A server can have been updated, or be another one.
    #[tokio::test]
    async fn another_process_is_asked_for_its_features() {
        let (drv, mock, _server) = connect_mock().await;
        let version = async || drv.kv_capabilities().await.unwrap().server_version;
        mock.answer_once("INFO server", "$19\r\nredis_version:6.2.0");
        assert_eq!(version().await, "6.2.0");
        mock.hang_up_instead_of_replying("GET a");
        drv.execute_read("db0", "GET a", None).await.unwrap();
        assert_eq!(version().await, "6.2.0");
        restart_at(&mock, "GET a", Some("another"));
        drv.execute_read("db0", "GET a", None).await.unwrap();
        assert_eq!(version().await, "8.0.1");
    }

    #[tokio::test]
    async fn a_closed_driver_opens_no_connection() {
        let (drv, mock, _server) = connect_mock().await;
        drv.close().await.unwrap();
        let errors = [
            drv.execute_write("db0", "SET a 1").await.map(drop),
            drv.execute_read("db1", "GET a", None).await.map(drop),
            drv.kv_delete("db0", &[bytes("user:1")]).await.map(drop),
        ];
        for error in errors {
            assert!(error.unwrap_err().to_string().contains("was closed"));
        }
        assert_eq!((mock.connections(), mock.holds("a"), mock.holds("user:1")), (1, false, true));
    }
}
