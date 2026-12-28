//! Byte-exact key-value types shared by the drivers and the UI.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::classifier::redis::push_escape;
use crate::{MantaError, Result};

/// A key, field, member or value exactly as the server holds it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct KvBytes(pub Vec<u8>);

impl KvBytes {
    /// Plain text when that is unambiguous, otherwise a quoted form with `\xHH` escapes.
    pub fn display(&self) -> String {
        match self.as_utf8() {
            Some(s) if !s.starts_with('"') && !s.chars().any(char::is_control) => s.to_string(),
            _ => self.quoted(),
        }
    }

    /// Reads [`Self::display`] output back to the same bytes.
    pub fn parse_display(s: &str) -> Result<Self> {
        let Some(body) = s.strip_prefix('"') else {
            return Ok(Self(s.as_bytes().to_vec()));
        };
        let mut chars = body.chars();
        let mut out = Vec::new();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => {
                    let Some(next) = chars.next() else { break };
                    push_escape(&mut out, next, &mut chars, true);
                }
                '"' if chars.as_str().is_empty() => return Ok(Self(out)),
                '"' => break,
                c => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
            }
        }
        Err(MantaError::QueryRejected(
            "a value that starts with a quote must be one complete quoted string".into(),
        ))
    }

    pub fn as_utf8(&self) -> Option<&str> {
        std::str::from_utf8(&self.0).ok()
    }

    /// The value as one command line argument.
    pub fn to_token(&self) -> String {
        match self.as_utf8() {
            Some(s)
                if !s.is_empty()
                    && !s.chars().any(|c| {
                        c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '\\')
                    }) =>
            {
                s.to_string()
            }
            _ => self.quoted(),
        }
    }

    fn quoted(&self) -> String {
        let hex = |out: &mut String, bytes: &[u8]| {
            out.extend(bytes.iter().map(|b| format!("\\x{b:02x}")));
        };
        let mut out = String::from('"');
        for chunk in self.0.utf8_chunks() {
            for c in chunk.valid().chars() {
                match c {
                    '"' | '\\' => out.extend(['\\', c]),
                    c if c.is_control() => hex(&mut out, c.encode_utf8(&mut [0; 4]).as_bytes()),
                    c => out.push(c),
                }
            }
            hex(&mut out, chunk.invalid());
        }
        out.push('"');
        out
    }
}

impl AsRef<[u8]> for KvBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Serialize for KvBytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.display())
    }
}

impl<'de> Deserialize<'de> for KvBytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse_display(&s).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum KvType {
    String,
    Hash,
    List,
    Set,
    ZSet,
    Stream,
    Json,
    Other(String),
}

impl KvType {
    /// Reads a `TYPE` reply. `none` means the key does not exist.
    pub fn from_reply(s: &str) -> Option<Self> {
        Some(match s {
            "none" => return None,
            "string" => Self::String,
            "hash" => Self::Hash,
            "list" => Self::List,
            "set" => Self::Set,
            "zset" => Self::ZSet,
            "stream" => Self::Stream,
            "ReJSON-RL" => Self::Json,
            other => Self::Other(other.to_string()),
        })
    }

    pub fn as_redis(&self) -> &str {
        match self {
            Self::String => "string",
            Self::Hash => "hash",
            Self::List => "list",
            Self::Set => "set",
            Self::ZSet => "zset",
            Self::Stream => "stream",
            Self::Json => "ReJSON-RL",
            Self::Other(name) => name,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct KvScanRequest {
    pub pattern: KvBytes,
    pub type_filter: Option<KvType>,
    pub cursor: Option<String>,
    pub target: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KvKeyInfo {
    pub key: KvBytes,
    pub kv_type: KvType,
    pub ttl_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KvScanPage {
    pub keys: Vec<KvKeyInfo>,
    pub next_cursor: Option<String>,
    pub examined: u64,
    pub total_keys: u64,
    pub restart: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KvReadRequest {
    pub key: KvBytes,
    pub cursor: Option<String>,
    pub filter: Option<String>,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KvHashField {
    pub field: KvBytes,
    pub value: KvBytes,
    pub ttl_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KvStreamEntry {
    pub id: String,
    pub fields: Vec<(KvBytes, KvBytes)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KvStreamGroup {
    pub name: KvBytes,
    pub consumers: u64,
    pub pending: u64,
    pub last_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum KvItems {
    String(KvBytes),
    Hash(Vec<KvHashField>),
    List {
        start: u64,
        items: Vec<KvBytes>,
    },
    Set(Vec<KvBytes>),
    ZSet(Vec<(KvBytes, String)>),
    Stream {
        entries: Vec<KvStreamEntry>,
        groups: Vec<KvStreamGroup>,
    },
    Json(String),
    Unsupported,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KvValuePage {
    pub kv_type: KvType,
    pub ttl_ms: Option<u64>,
    pub total_len: u64,
    pub encoding: Option<String>,
    pub memory_bytes: Option<u64>,
    pub items: KvItems,
    pub next_cursor: Option<String>,
}

/// One staged change to a key. `old` is what the user loaded.
#[derive(Debug, Clone, PartialEq)]
pub enum KvOp {
    SetString {
        old: Option<KvBytes>,
        new: KvBytes,
    },
    HashSet {
        field: KvBytes,
        old: Option<KvBytes>,
        new: KvBytes,
    },
    HashDel {
        field: KvBytes,
        old: KvBytes,
    },
    ListSet {
        index: u64,
        old: KvBytes,
        new: KvBytes,
    },
    ListDel {
        index: u64,
        old: KvBytes,
    },
    ListPush {
        value: KvBytes,
        front: bool,
    },
    SetAdd {
        member: KvBytes,
    },
    SetDel {
        member: KvBytes,
    },
    ZSetAdd {
        member: KvBytes,
        old_score: Option<String>,
        score: String,
    },
    ZSetDel {
        member: KvBytes,
        old_score: String,
    },
    StreamAdd {
        id: Option<String>,
        fields: Vec<(KvBytes, KvBytes)>,
    },
    StreamDel {
        id: String,
    },
    SetJson {
        old: Option<String>,
        new: String,
    },
    SetTtl {
        ttl_ms: Option<u64>,
    },
    Rename {
        to: KvBytes,
    },
    DeleteKey,
}

/// `expected: None` creates the key and conflicts if it exists.
#[derive(Debug, Clone, PartialEq)]
pub struct KvKeyChange {
    pub key: KvBytes,
    pub expected: Option<KvType>,
    pub ops: Vec<KvOp>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum KvApplyOutcome {
    Applied,
    Conflict { reason: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct KvDumpEntry {
    pub key: KvBytes,
    pub expire_at_ms: Option<u64>,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KvRestoreOutcome {
    pub restored: u64,
    pub skipped: u64,
    pub failed: Vec<(KvBytes, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KvTopology {
    #[default]
    Standalone,
    Cluster,
    Sentinel,
}

impl KvTopology {
    /// The name in files, form fields and URLs.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Standalone => "standalone",
            Self::Cluster => "cluster",
            Self::Sentinel => "sentinel",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        [Self::Standalone, Self::Cluster, Self::Sentinel].into_iter().find(|t| t.id() == id)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Standalone => "Standalone",
            Self::Cluster => "Cluster",
            Self::Sentinel => "Sentinel",
        }
    }

    /// The port of a node that is given without one.
    pub const fn default_port(self) -> u16 {
        match self {
            Self::Standalone | Self::Cluster => 6379,
            Self::Sentinel => 26379,
        }
    }

    /// Why Manta cannot connect to it, for an engine with these `EngineSpec::kv_topologies`.
    pub fn unsupported(self, offered: &[Self]) -> Option<&'static str> {
        if offered.contains(&self) {
            return None;
        }
        match self {
            Self::Standalone => None,
            Self::Cluster => Some("Cluster is not supported for this engine."),
            Self::Sentinel => Some("Sentinel is not supported for this engine."),
        }
    }
}

/// Splits `host`, `host:port`, `[ipv6]` or `[ipv6]:port`.
pub fn parse_node(node: &str, default_port: u16) -> std::result::Result<(String, u16), String> {
    if node.contains('@') {
        return Err("A node cannot have its own user or password. Use host:port".into());
    }
    let parts = match node.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
        Some((host, port)) => host.contains(':').then_some((host, port)),
        None => match node.split_once(':') {
            Some((host, _)) => Some((host, &node[host.len()..])),
            None => Some((node, "")),
        },
    };
    let wrong_in_host =
        |c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | ',' | '[' | ']');
    parts
        .filter(|(host, _)| !host.is_empty() && !host.contains(wrong_in_host))
        .and_then(|(host, port)| {
            let port = match port {
                "" => default_port,
                port => port.strip_prefix(':')?.parse().ok().filter(|port| *port != 0)?,
            };
            Some((host.to_string(), port))
        })
        .ok_or_else(|| {
            format!(
                "“{node}” is not a node. Use host:port with a port from 1 to 65535, and put an \
                 IPv6 address in brackets"
            )
        })
}

/// Parses a Redis database label (`"db0"`, `"0"`, `""`) into its numeric DB index. Any other name
/// is an error, so that nothing meant for it runs in database 0.
pub fn parse_db_index(db: &str) -> std::result::Result<u32, String> {
    let trimmed = db.trim();
    let num = trimmed
        .strip_prefix("db")
        .or_else(|| trimmed.strip_prefix("DB"))
        .unwrap_or(trimmed);
    if trimmed.is_empty() {
        return Ok(0);
    }
    let digits = num.bytes().all(|b| b.is_ascii_digit());
    num.parse().ok().filter(|_| digits).ok_or_else(|| {
        format!("“{trimmed}” is not a database here. Use a number, or db and a number, such as db0")
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct KvCapabilities {
    pub topology: KvTopology,
    /// See [`server_identity`].
    pub server_name: String,
    pub server_version: String,
    pub acl: bool,
    pub hash_field_ttl: bool,
    pub json: bool,
    pub memory_usage: bool,
    /// Whether `UNLINK` is safe. KeyDB 6.3.4 answers 0 and keeps the key while another client scans.
    pub unlink: bool,
    /// `false` only if the server says that it has no `MEMORY DOCTOR`.
    pub memory_doctor: bool,
    /// `false` only if the server says that it has no `BGREWRITEAOF`.
    pub rewrite_aof: bool,
}

impl KvCapabilities {
    /// The command that deletes a key.
    pub fn delete_command(&self) -> &'static str {
        if self.unlink { "UNLINK" } else { "DEL" }
    }
}

/// Name and version of the server that sent `INFO`, of which `field` gives the fields. Servers that
/// speak the protocol of Redis have their own version next to `redis_version`. One that does not say
/// its name gets `engine`, the engine of the connection.
pub fn server_identity(
    field: impl Fn(&str) -> Option<String>,
    engine: &str,
) -> Option<(String, String)> {
    let own = [("valkey_version", "Valkey"), ("dragonfly_version", "Dragonfly")];
    let own = own.into_iter().find_map(|(name, server)| Some((server, field(name)?)));
    let (server, version) = own.or_else(|| Some((engine, field("redis_version")?)))?;
    Some((server.into(), version.trim_start_matches("df-v").into()))
}

/// The longest TTL that can be set. Redis refuses one that is not much larger.
pub const MAX_TTL_SECS: u64 = 9_000_000_000_000_000;

/// Part of the error of a save that may have worked: then the screen warns before a second one.
pub const MAYBE_SAVED: &str = "may have been saved";

/// What a driver answers when it should read or change a key that is not there.
pub fn missing_key(key: &KvBytes) -> MantaError {
    MantaError::QueryRejected(missing_key_text(key))
}

pub fn is_missing_key(error: &MantaError, key: &KvBytes) -> bool {
    matches!(error, MantaError::QueryRejected(text) if *text == missing_key_text(key))
}

fn missing_key_text(key: &KvBytes) -> String {
    format!(
        "key '{}' no longer exists: it may have expired",
        key.display()
    )
}

/// What a driver answers when it deleted only some of the `count` keys of a batch.
pub fn partly_deleted(deleted: u64, count: usize, key: &KvBytes, why: &str) -> MantaError {
    MantaError::Driver(format!(
        "{deleted}{OF_A_BATCH}{count} keys were deleted. '{}' was not: {why}",
        key.display()
    ))
}

const OF_A_BATCH: &str = " of a batch of ";

/// How many keys a batch deleted that ended with `error`. A lost answer says nothing about it.
pub fn deleted_despite(error: &MantaError) -> u64 {
    match error {
        MantaError::Driver(text) => text
            .split_once(OF_A_BATCH)
            .and_then(|(deleted, _)| deleted.parse().ok())
            .unwrap_or(0),
        _ => 0,
    }
}

/// Stands for a list item between `LSET` and the `LREM` that removes it, in previews.
pub const LIST_DELETE_MARKER: &str = "__manta_deleted__";

impl KvKeyChange {
    /// The data commands of this change: edits, deletes, adds, TTL, then rename. `marker` is
    /// written over deleted list items, which `LREM` then removes. A deleted key gets `UNLINK`: a
    /// driver replaces it where [`KvCapabilities::unlink`] is not set.
    pub fn commands(&self, marker: &KvBytes) -> Vec<Vec<KvBytes>> {
        self.render(marker, "UNLINK", KvBytes::clone, KvBytes::clone)
    }

    /// The commands as shown before a commit. A deleted key gets `UNLINK`, see [`Self::commands`].
    pub fn preview_lines(&self) -> Vec<String> {
        self.lines("UNLINK", KvBytes::to_token)
    }

    /// [`Self::preview_lines`] without values or members, for the run history. `delete_command`: see
    /// [`KvCapabilities::delete_command`]. No server has a command `#`, so running a line again
    /// does not write `<6 bytes>`.
    pub fn summary_lines(&self, delete_command: &str) -> Vec<String> {
        let mut lines = self.lines(delete_command, |v| format!("<{} bytes>", v.0.len()));
        lines.iter_mut().for_each(|line| line.insert_str(0, "# "));
        lines
    }

    fn lines(&self, delete_command: &str, data: impl Fn(&KvBytes) -> String) -> Vec<String> {
        let marker = KvBytes(LIST_DELETE_MARKER.into());
        let commands = self.render(&marker, delete_command, KvBytes::to_token, data);
        commands.into_iter().map(|c| c.join(" ")).collect()
    }

    /// `name` renders command words, keys and positions; `data` renders values and members.
    fn render<T>(
        &self,
        marker: &KvBytes,
        delete_command: &str,
        name: impl Fn(&KvBytes) -> T,
        data: impl Fn(&KvBytes) -> T,
    ) -> Vec<Vec<T>> {
        let word = |s: &str| name(&KvBytes(s.into()));
        let line = |cmd: &str, args: Vec<T>| {
            let mut out = vec![word(cmd), name(&self.key)];
            out.extend(args);
            out
        };
        if self.ops.contains(&KvOp::DeleteKey) {
            return vec![line(delete_command, vec![])];
        }
        let (mut edits, mut deletes, mut adds) = (Vec::new(), Vec::new(), Vec::new());
        let (mut ttl, mut rename) = (Vec::new(), Vec::new());
        let mut list_deleted = false;
        for op in &self.ops {
            match op {
                KvOp::SetString { new, .. } => edits.push(line("SET", vec![data(new)])),
                KvOp::HashSet { field, old, new } => {
                    let phase = if old.is_some() { &mut edits } else { &mut adds };
                    phase.push(line("HSET", vec![name(field), data(new)]));
                }
                KvOp::HashDel { field, .. } => deletes.push(line("HDEL", vec![name(field)])),
                KvOp::ListSet { index, new, .. } => {
                    edits.push(line("LSET", vec![word(&index.to_string()), data(new)]));
                }
                KvOp::ListDel { index, .. } => {
                    list_deleted = true;
                    deletes.push(line("LSET", vec![word(&index.to_string()), name(marker)]));
                }
                KvOp::ListPush { value, front } => {
                    let cmd = if *front { "LPUSH" } else { "RPUSH" };
                    adds.push(line(cmd, vec![data(value)]));
                }
                KvOp::SetAdd { member } => adds.push(line("SADD", vec![data(member)])),
                KvOp::SetDel { member } => deletes.push(line("SREM", vec![data(member)])),
                KvOp::ZSetAdd {
                    member,
                    old_score,
                    score,
                } => {
                    let phase = if old_score.is_some() {
                        &mut edits
                    } else {
                        &mut adds
                    };
                    // Dragonfly refuses a plus sign, but only when it already runs the transaction.
                    let score = score.strip_prefix('+').unwrap_or(score);
                    phase.push(line("ZADD", vec![word(score), data(member)]));
                }
                KvOp::ZSetDel { member, .. } => deletes.push(line("ZREM", vec![data(member)])),
                KvOp::StreamAdd { id, fields } => {
                    let mut args = vec![word(id.as_deref().unwrap_or("*"))];
                    for (field, v) in fields {
                        args.extend([name(field), data(v)]);
                    }
                    adds.push(line("XADD", args));
                }
                KvOp::StreamDel { id } => deletes.push(line("XDEL", vec![word(id)])),
                KvOp::SetJson { new, .. } => {
                    edits.push(line(
                        "JSON.SET",
                        vec![word("$"), data(&KvBytes(new.as_str().into()))],
                    ));
                }
                KvOp::SetTtl { ttl_ms } => ttl.push(match ttl_ms {
                    Some(ms) => line("PEXPIRE", vec![word(&ms.to_string())]),
                    None => line("PERSIST", vec![]),
                }),
                KvOp::Rename { to } => rename.push(line("RENAMENX", vec![name(to)])),
                // Returned above.
                KvOp::DeleteKey => {}
            }
        }
        if list_deleted {
            deletes.push(line("LREM", vec![word("0"), name(marker)]));
        }
        [edits, deletes, adds, ttl, rename]
            .into_iter()
            .flatten()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::classifier::redis::parse_cli_args;

    fn bytes(s: &str) -> KvBytes {
        KvBytes(s.as_bytes().to_vec())
    }

    fn change(key: &str, ops: Vec<KvOp>) -> KvKeyChange {
        KvKeyChange {
            key: bytes(key),
            expected: None,
            ops,
        }
    }

    #[test]
    fn an_unknown_database_name_is_not_database_0() {
        for (name, index) in [("", 0), (" ", 0), ("0", 0), ("db0", 0), ("DB3", 3), (" db15 ", 15)] {
            assert_eq!(parse_db_index(name), Ok(index), "{name:?}");
        }
        for name in ["orders", "Db3", "1 0", "db", "db-1", "db+1", "db4294967296", "3x"] {
            let error = parse_db_index(name).unwrap_err();
            assert!(error.contains(&format!("“{name}”")), "{error}");
        }
    }

    #[test]
    fn display_round_trips_and_never_collides() {
        let cases: [&[u8]; 6] = [
            b"user:1",
            b"\xff",
            br#""\xff""#,
            b"a b",
            b"\x07\x08\n",
            "tên".as_bytes(),
        ];
        let shown: Vec<String> = cases
            .iter()
            .map(|c| KvBytes(c.to_vec()).display())
            .collect();
        for (c, s) in cases.iter().zip(&shown) {
            assert_eq!(KvBytes::parse_display(s).unwrap().0, c.to_vec());
            let cmd = format!("GET {}", KvBytes(c.to_vec()).to_token());
            assert_eq!(parse_cli_args(&cmd).unwrap()[1].0, c.to_vec());
        }
        assert_eq!(shown.iter().collect::<HashSet<_>>().len(), cases.len());
        assert_eq!(shown[1], r#""\xff""#);
        assert_eq!(shown[4], r#""\x07\x08\x0a""#);
        assert_eq!(bytes("tên\n").display(), r#""tên\x0a""#);
    }

    #[test]
    fn every_byte_round_trips() {
        let all: Vec<u8> = (0..=255).collect();
        for case in [
            all,
            b"".to_vec(),
            b"\\".to_vec(),
            b"a\\".to_vec(),
            b"ok\xc3(\xe2\x80".to_vec(),
        ] {
            let value = KvBytes(case);
            assert_eq!(KvBytes::parse_display(&value.display()).unwrap(), value);
            let cmd = format!("GET {}", value.to_token());
            assert_eq!(parse_cli_args(&cmd).unwrap()[1..], [value]);
        }
    }

    #[test]
    fn parse_display_refuses_a_broken_quoted_form() {
        for text in [
            r#"""#,
            r#""a"#,
            r#""a\""#,
            r#""a\"#,
            r#""a"b"#,
            r#""a" "#,
            r#""a" "b""#,
        ] {
            assert!(KvBytes::parse_display(text).is_err(), "{text}");
        }
    }

    #[test]
    fn tokenizer_reads_redis_cli_escapes() {
        assert_eq!(
            parse_cli_args(r#"SET k "\x00\a\b\n""#).unwrap()[2].0,
            vec![0, 7, 8, 10]
        );
        // Unfinished `\x` and escapes outside double quotes behave as before.
        assert_eq!(
            parse_cli_args(r#""\x4" "\xg1" "\x+f" \x41 \a '\x41'"#).unwrap(),
            [
                bytes("x4"),
                bytes("xg1"),
                bytes("x+f"),
                bytes("x41"),
                bytes("a"),
                bytes(r"\x41"),
            ]
        );
    }

    #[test]
    fn to_token_quotes_what_the_tokenizer_would_split() {
        for text in ["", r"a\b", "it's", "a\u{a0}b", "tên 1", "a\u{2028}b"] {
            let cmd = format!("GET {}", bytes(text).to_token());
            assert_eq!(
                parse_cli_args(&cmd).unwrap()[1..],
                [bytes(text)],
                "{text:?}"
            );
        }
    }

    #[test]
    fn serde_uses_the_display_form() {
        let value = KvBytes(vec![0xff]);
        let json = serde_json::to_string(&value).unwrap();
        assert_eq!(json, r#""\"\\xff\"""#);
        assert_eq!(serde_json::from_str::<KvBytes>(&json).unwrap(), value);
    }

    #[test]
    fn a_server_is_named_by_its_own_version_field() {
        let identity = |info: &'static [(&str, &str)], engine: &str| {
            let field = |name: &str| info.iter().find(|(n, _)| *n == name).map(|(_, v)| v.to_string());
            server_identity(field, engine).map(|(name, version)| format!("{name} {version}"))
        };
        let valkey = &[("redis_version", "7.2.4"), ("valkey_version", "8.1.13")];
        let dragonfly = &[("redis_version", "7.4.0"), ("dragonfly_version", "df-v2.2.1")];
        for engine in ["Redis", "Valkey"] {
            assert_eq!(identity(valkey, engine).as_deref(), Some("Valkey 8.1.13"));
            assert_eq!(identity(dragonfly, engine).as_deref(), Some("Dragonfly 2.2.1"));
        }
        assert_eq!(identity(&[("redis_version", "6.3.4")], "KeyDB").as_deref(), Some("KeyDB 6.3.4"));
        assert_eq!(identity(&[], "Redis"), None);
    }

    #[test]
    fn a_score_is_sent_without_a_plus_sign() {
        for (typed, sent) in [("+5", "5"), ("+.5", ".5"), ("+inf", "inf"), ("-1", "-1"), ("1e+30", "1e+30")] {
            let op = KvOp::ZSetAdd { member: KvBytes("m".into()), old_score: None, score: typed.into() };
            let change = KvKeyChange {
                key: KvBytes("k".into()),
                expected: Some(KvType::ZSet),
                ops: vec![op],
            };
            let commands = change.commands(&KvBytes("marker".into()));
            assert_eq!(commands[0][2], KvBytes(sent.into()), "{typed}");
        }
    }

    #[test]
    fn kv_type_reads_type_replies() {
        for name in [
            "string",
            "hash",
            "list",
            "set",
            "zset",
            "stream",
            "ReJSON-RL",
            "other",
        ] {
            assert_eq!(KvType::from_reply(name).unwrap().as_redis(), name);
        }
        assert_eq!(KvType::from_reply("ReJSON-RL"), Some(KvType::Json));
        assert_eq!(KvType::from_reply("none"), None);
    }

    #[test]
    fn commands_run_edits_then_deletes_then_adds_then_rename() {
        let change = change(
            "q",
            vec![
                KvOp::Rename { to: bytes("q2") },
                KvOp::ListPush {
                    value: bytes("z"),
                    front: false,
                },
                KvOp::ListDel {
                    index: 1,
                    old: bytes("b"),
                },
                KvOp::ListSet {
                    index: 0,
                    old: bytes("a"),
                    new: bytes("A"),
                },
            ],
        );
        assert_eq!(
            change.preview_lines(),
            [
                "LSET q 0 A",
                "LSET q 1 __manta_deleted__",
                "LREM q 0 __manta_deleted__",
                "RPUSH q z",
                "RENAMENX q q2",
            ]
        );
    }

    #[test]
    fn a_field_or_member_replaced_in_one_change_is_removed_before_it_is_added() {
        let change = change(
            "k",
            vec![
                KvOp::HashSet {
                    field: bytes("f"),
                    old: None,
                    new: bytes("2"),
                },
                KvOp::SetAdd { member: bytes("m") },
                KvOp::HashDel {
                    field: bytes("f"),
                    old: bytes("1"),
                },
                KvOp::SetDel { member: bytes("m") },
                KvOp::SetTtl { ttl_ms: Some(5) },
            ],
        );
        assert_eq!(
            change.preview_lines(),
            [
                "HDEL k f",
                "SREM k m",
                "HSET k f 2",
                "SADD k m",
                "PEXPIRE k 5",
            ]
        );
    }

    #[test]
    fn the_ttl_is_set_before_the_rename() {
        let ops = vec![KvOp::Rename { to: bytes("k2") }, KvOp::SetTtl { ttl_ms: Some(5) }];
        assert_eq!(change("k", ops).preview_lines(), ["PEXPIRE k 5", "RENAMENX k k2"]);
    }

    #[test]
    fn a_changed_score_is_an_edit() {
        let add = |member: &str, old_score: Option<&str>| KvOp::ZSetAdd {
            member: bytes(member),
            old_score: old_score.map(String::from),
            score: "2".into(),
        };
        let delete = KvOp::ZSetDel {
            member: bytes("gone"),
            old_score: "1".into(),
        };
        assert_eq!(
            change("z", vec![add("new", None), delete, add("old", Some("1"))]).preview_lines(),
            ["ZADD z 2 old", "ZREM z gone", "ZADD z 2 new"]
        );
    }

    #[test]
    fn delete_key_stands_alone() {
        let change = change(
            "k",
            vec![
                KvOp::SetString {
                    old: None,
                    new: bytes("v"),
                },
                KvOp::DeleteKey,
            ],
        );
        assert_eq!(change.preview_lines(), ["UNLINK k"]);
    }

    #[test]
    fn the_history_names_the_delete_command_that_is_sent() {
        let mut server = KvCapabilities {
            topology: KvTopology::Standalone,
            server_name: "KeyDB".into(),
            server_version: "6.3.4".into(),
            acl: true,
            hash_field_ttl: false,
            json: false,
            memory_usage: true,
            unlink: false,
            memory_doctor: true,
            rewrite_aof: true,
        };
        let change = change("k", vec![KvOp::DeleteKey]);
        assert_eq!(change.summary_lines(server.delete_command()), ["# DEL k"]);
        server.unlink = true;
        assert_eq!(change.summary_lines(server.delete_command()), ["# UNLINK k"]);
    }

    #[test]
    fn summary_hides_values() {
        let change = change(
            "user:42",
            vec![KvOp::HashSet {
                field: bytes("email"),
                old: Some(bytes("a")),
                new: bytes("a@x.com"),
            }],
        );
        assert_eq!(change.summary_lines("UNLINK"), ["# HSET user:42 email <7 bytes>"]);
    }

    #[test]
    fn a_partly_failed_batch_says_how_many_keys_it_deleted() {
        let error = partly_deleted(3, 500, &bytes("5 of a batch of 9"), "NOPERM");
        assert_eq!(deleted_despite(&error), 3);
        for error in [
            MantaError::Driver("NOPERM 7 keys".into()),
            MantaError::Connection("3 of a batch of 5".into()),
        ] {
            assert_eq!(deleted_despite(&error), 0);
        }
    }

    #[test]
    fn summary_hides_list_set_and_stream_values() {
        let secret = || bytes("secret");
        let change = change(
            "my key",
            vec![
                KvOp::ListPush {
                    value: secret(),
                    front: true,
                },
                KvOp::ListSet {
                    index: 3,
                    old: secret(),
                    new: secret(),
                },
                KvOp::ListDel {
                    index: 4,
                    old: secret(),
                },
                KvOp::SetAdd { member: secret() },
                KvOp::SetDel { member: secret() },
                KvOp::ZSetAdd {
                    member: secret(),
                    old_score: None,
                    score: "1.5".into(),
                },
                KvOp::ZSetDel {
                    member: secret(),
                    old_score: "2".into(),
                },
                KvOp::StreamAdd {
                    id: None,
                    fields: vec![(bytes("user"), secret())],
                },
                KvOp::StreamDel { id: "1-0".into() },
                KvOp::SetJson {
                    old: Some("secret".into()),
                    new: r#""secret""#.into(),
                },
                KvOp::SetString {
                    old: Some(secret()),
                    new: secret(),
                },
                KvOp::SetTtl { ttl_ms: None },
            ],
        );
        assert_eq!(
            change.summary_lines("UNLINK"),
            [
                r#"# LSET "my key" 3 <6 bytes>"#,
                r#"# JSON.SET "my key" $ <8 bytes>"#,
                r#"# SET "my key" <6 bytes>"#,
                r#"# LSET "my key" 4 __manta_deleted__"#,
                r#"# SREM "my key" <6 bytes>"#,
                r#"# ZREM "my key" <6 bytes>"#,
                r#"# XDEL "my key" 1-0"#,
                r#"# LREM "my key" 0 __manta_deleted__"#,
                r#"# LPUSH "my key" <6 bytes>"#,
                r#"# SADD "my key" <6 bytes>"#,
                r#"# ZADD "my key" 1.5 <6 bytes>"#,
                r#"# XADD "my key" * user <6 bytes>"#,
                r#"# PERSIST "my key""#,
            ]
        );
    }
}
