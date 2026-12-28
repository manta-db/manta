//! Redis / Valkey CLI command tokenizer and read/write/session classifier.

use std::ops::Range;
use std::str::Chars;

use crate::keyvalue::KvBytes;
use crate::{MantaError, Result};

use super::{Classification, StatementKind};

pub const READ_ONLY_COMMANDS: &[&str] = &[
    "PING",
    "ECHO",
    "EXISTS",
    "TYPE",
    "TTL",
    "PTTL",
    "EXPIRETIME",
    "PEXPIRETIME",
    "DBSIZE",
    "KEYS",
    "SCAN",
    "RANDOMKEY",
    "DUMP",
    "GET",
    "MGET",
    "GETRANGE",
    "STRLEN",
    "SUBSTR",
    "GETBIT",
    "BITCOUNT",
    "BITPOS",
    "HEXISTS",
    "HGET",
    "HGETALL",
    "HKEYS",
    "HLEN",
    "HMGET",
    "HRANDFIELD",
    "HSCAN",
    "HSTRLEN",
    "HVALS",
    "LINDEX",
    "LLEN",
    "LPOS",
    "LRANGE",
    "SCARD",
    "SDIFF",
    "SINTER",
    "SINTERCARD",
    "SISMEMBER",
    "SMEMBERS",
    "SMISMEMBER",
    "SRANDMEMBER",
    "SSCAN",
    "SUNION",
    "ZCARD",
    "ZCOUNT",
    "ZDIFF",
    "ZINTER",
    "ZINTERCARD",
    "ZLEXCOUNT",
    "ZMSCORE",
    "ZRANGE",
    "ZRANGEBYLEX",
    "ZRANGEBYSCORE",
    "ZRANK",
    "ZREVRANGE",
    "ZREVRANGEBYLEX",
    "ZREVRANGEBYSCORE",
    "ZREVRANK",
    "ZSCAN",
    "ZSCORE",
    "ZUNION",
    "XINFO",
    "XLEN",
    "XPENDING",
    "XRANGE",
    "XREVRANGE",
    "PFCOUNT",
    "GEODIST",
    "GEOHASH",
    "GEOPOS",
    "INFO",
    "TIME",
    "ROLE",
    "LASTSAVE",
    "LOLWUT",
    "XREAD",
    "GEOSEARCH",
    "SORT_RO",
    "BITFIELD_RO",
    "LCS",
    "HTTL",
    "HPTTL",
    "JSON.GET",
    "JSON.TYPE",
    "JSON.OBJKEYS",
    "JSON.ARRLEN",
];

const SESSION_SWITCH_COMMANDS: &[&str] = &[
    // A replica or another node of a cluster sends these. After them the replies are no replies.
    "SYNC",
    "PSYNC",
    "REPLCONF",
    "ASKING",
    "SELECT",
    "AUTH",
    "HELLO",
    "READONLY",
    "READWRITE",
    "SUBSCRIBE",
    "PSUBSCRIBE",
    "SSUBSCRIBE",
    "UNSUBSCRIBE",
    "PUNSUBSCRIBE",
    "SUNSUBSCRIBE",
    "MONITOR",
    "QUIT",
    "RESET",
];

pub const WRITE_COMMANDS: &[&str] = &[
    "SET",
    "SETNX",
    "SETEX",
    "PSETEX",
    "MSET",
    "MSETNX",
    "APPEND",
    "INCR",
    "INCRBY",
    "INCRBYFLOAT",
    "DECR",
    "DECRBY",
    "GETSET",
    "GETDEL",
    "GETEX",
    "SETRANGE",
    "SETBIT",
    "DEL",
    "UNLINK",
    "EXPIRE",
    "PEXPIRE",
    "EXPIREAT",
    "PEXPIREAT",
    "PERSIST",
    "RENAME",
    "RENAMENX",
    "COPY",
    "MOVE",
    "RESTORE",
    "HSET",
    "HSETNX",
    "HMSET",
    "HINCRBY",
    "HINCRBYFLOAT",
    "HDEL",
    "LPUSH",
    "RPUSH",
    "LPUSHX",
    "RPUSHX",
    "LPOP",
    "RPOP",
    "LINSERT",
    "LSET",
    "LREM",
    "LTRIM",
    "LMOVE",
    "RPOPLPUSH",
    "SADD",
    "SREM",
    "SPOP",
    "SMOVE",
    "SDIFFSTORE",
    "SINTERSTORE",
    "SUNIONSTORE",
    "ZADD",
    "ZINCRBY",
    "ZREM",
    "ZREMRANGEBYRANK",
    "ZREMRANGEBYSCORE",
    "ZREMRANGEBYLEX",
    "ZPOPMIN",
    "ZPOPMAX",
    "ZDIFFSTORE",
    "ZINTERSTORE",
    "ZUNIONSTORE",
    "ZRANGESTORE",
    "XADD",
    "XDEL",
    "XTRIM",
    "XGROUP",
    "XACK",
    "XCLAIM",
    "XAUTOCLAIM",
    "PFADD",
    "PFMERGE",
    "GEOADD",
    "PUBLISH",
    "SPUBLISH",
    "EVAL",
    "EVALSHA",
    "FCALL",
    "XREADGROUP",
    "SORT",
    "BITFIELD",
    "BITOP",
    "GEOSEARCHSTORE",
    "LMPOP",
    "ZMPOP",
    "HEXPIRE",
    "HPEXPIRE",
    "HEXPIREAT",
    "HPEXPIREAT",
    "HPERSIST",
    "JSON.SET",
    "JSON.DEL",
];

pub const DDL_ADMIN_COMMANDS: &[&str] = &[
    "FLUSHDB",
    "FLUSHALL",
    "SWAPDB",
    "BGSAVE",
    "SAVE",
    "BGREWRITEAOF",
    "SHUTDOWN",
    "FAILOVER",
    "REPLICAOF",
    "SLAVEOF",
    "CLUSTER",
    "MODULE",
];

/// Commands without a key, besides [`DDL_ADMIN_COMMANDS`].
const KEYLESS_COMMANDS: &[&str] = &[
    "PING",
    "ECHO",
    "DBSIZE",
    "KEYS",
    "SCAN",
    "RANDOMKEY",
    "INFO",
    "TIME",
    "ROLE",
    "LASTSAVE",
    "LOLWUT",
    "PUBLISH",
    "CONFIG",
    "LATENCY",
    "CLIENT",
    "SLOWLOG",
    "COMMAND",
    "ACL",
    "PUBSUB",
    "FUNCTION",
    "SCRIPT",
];

/// The first key of a typed command. In Redis Cluster, it decides which node gets the command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstKey {
    /// Its index in the arguments.
    At(usize),
    /// The command has none.
    None,
    /// An argument before it is missing or wrong, so every server refuses the command.
    Incomplete,
    /// The classifier does not know the command.
    Unknown,
}

/// Finds the first key of a command, whose name is the first of `args`.
pub fn first_key(args: &[KvBytes]) -> FirstKey {
    let word = |i: usize| args.get(i).map_or(String::new(), |a| a.display().to_ascii_uppercase());
    let at = |i: usize| if i < args.len() { FirstKey::At(i) } else { FirstKey::Incomplete };
    // The number at `i` says how many keys follow.
    let counted = |i: usize, without: FirstKey| {
        match args.get(i).and_then(|n| n.as_utf8()?.parse::<u64>().ok()) {
            Some(0) => without,
            Some(_) => at(i + 1),
            None => FirstKey::Incomplete,
        }
    };
    let tokens: Vec<String> = args.iter().take(3).map(KvBytes::display).collect();
    if classify_tokens(&tokens).kind == StatementKind::Unknown {
        return FirstKey::Unknown;
    }
    match (word(0).as_str(), word(1).as_str()) {
        ("EVAL" | "EVALSHA" | "FCALL", _) => counted(2, FirstKey::None),
        ("LMPOP" | "ZMPOP" | "SINTERCARD" | "ZDIFF" | "ZINTER" | "ZINTERCARD" | "ZUNION", _) => {
            counted(1, FirstKey::Incomplete)
        }
        ("XREAD" | "XREADGROUP", _) => {
            let mut i = 1;
            while i < args.len() && word(i) != "STREAMS" {
                // `GROUP <group> <consumer>`: the names may spell `STREAMS`.
                i += if word(i) == "GROUP" { 3 } else { 1 };
            }
            at(i + 1)
        }
        ("BITOP" | "OBJECT" | "XINFO" | "XGROUP", _)
        | ("MEMORY", "USAGE")
        | ("CLUSTER", "KEYSLOT") => at(2),
        ("MEMORY", _) => FirstKey::None,
        (name, _) if KEYLESS_COMMANDS.contains(&name) || DDL_ADMIN_COMMANDS.contains(&name) => {
            FirstKey::None
        }
        // Also the channel of `SPUBLISH`, which has a slot like a key.
        _ => at(1),
    }
}

/// [`parse_cli_args`] as text, for classification and display only. An argument that is not valid
/// UTF-8 comes back in its [`KvBytes::display`] form, so never send these to the server.
pub fn parse_cli_tokens(input: &str) -> Result<Vec<String>> {
    Ok(parse_cli_args(input)?
        .into_iter()
        .map(|arg| {
            String::from_utf8(arg.0).unwrap_or_else(|e| KvBytes(e.into_bytes()).display())
        })
        .collect())
}

/// Appends what `\` followed by `ch` stands for. `\a`, `\b` and `\xHH` exist only in double quotes.
pub(crate) fn push_escape(out: &mut Vec<u8>, ch: char, rest: &mut Chars<'_>, in_double: bool) {
    match ch {
        'n' => out.push(b'\n'),
        'r' => out.push(b'\r'),
        't' => out.push(b'\t'),
        'a' if in_double => out.push(0x07),
        'b' if in_double => out.push(0x08),
        'x' if in_double => {
            let byte = rest
                .as_str()
                .get(..2)
                .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
                .and_then(|hex| u8::from_str_radix(hex, 16).ok());
            match byte {
                Some(byte) => {
                    out.push(byte);
                    rest.nth(1);
                }
                None => out.push(b'x'),
            }
        }
        other => push_char(out, other),
    }
}

fn push_char(out: &mut Vec<u8>, ch: char) {
    out.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
}

/// One argument of a command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliArg {
    pub value: KvBytes,
    /// Its place in the text, with its quotes.
    pub range: Range<usize>,
    /// Whether the text ends inside a quote of this argument.
    pub open: bool,
}

/// Tokenizes a single Redis CLI command line respecting `'...'`, `"..."`, and backslash escapes.
/// Rejects unquoted newlines (`\r` / `\n`) to prevent multi-command batch smuggling.
pub fn parse_cli_args(input: &str) -> Result<Vec<KvBytes>> {
    match scan_cli_args(input) {
        (args, None) => Ok(args.into_iter().map(|arg| arg.value).collect()),
        (_, Some(error)) => Err(MantaError::QueryRejected(error.into())),
    }
}

/// [`parse_cli_args`] for text that is still being typed: the arguments up to the first error, and
/// that error. An argument with an unclosed quote is included.
pub fn scan_cli_args(input: &str) -> (Vec<CliArg>, Option<&'static str>) {
    let mut args = Vec::new();
    let mut cur = Vec::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut start = None;
    let mut error = None;

    let mut chars = input.chars();
    let end = loop {
        let at = input.len() - chars.as_str().len();
        let Some(ch) = chars.next() else { break at };
        if escaped {
            push_escape(&mut cur, ch, &mut chars, in_double);
            escaped = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                push_char(&mut cur, ch);
            }
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            } else {
                push_char(&mut cur, ch);
            }
            continue;
        }
        match ch {
            '\n' | '\r' => {
                error = Some("multi-line Redis command batches are not allowed");
                break at;
            }
            c if c.is_whitespace() => {
                if let Some(start) = start.take() {
                    args.push(CliArg {
                        value: KvBytes(std::mem::take(&mut cur)),
                        range: start..at,
                        open: false,
                    });
                }
                continue;
            }
            '\\' => escaped = true,
            '\'' => in_single = true,
            '"' => in_double = true,
            c => push_char(&mut cur, c),
        }
        start.get_or_insert(at);
    };
    let open = in_single || in_double;
    if open {
        error = Some("unterminated quote in Redis command");
    }
    if let Some(start) = start {
        args.push(CliArg {
            value: KvBytes(cur),
            range: start..end,
            open,
        });
    }
    (args, error)
}

/// Returns `true` when `tokens` represents a strictly read-only Redis command.
pub fn is_read_only_redis_tokens(tokens: &[String]) -> bool {
    classify_tokens(tokens).kind.is_read_only()
}

/// Commands that block, or that change the session and are not in `SESSION_SWITCH_COMMANDS`.
fn blocks_or_holds_session(tokens: &[String]) -> bool {
    let is = |t: &String, word: &str| t.eq_ignore_ascii_case(word);
    let Some(cmd) = tokens.first().map(|t| t.to_ascii_uppercase()) else {
        return false;
    };
    match cmd.as_str() {
        "MULTI" | "EXEC" | "DISCARD" | "WATCH" | "UNWATCH" | "BLPOP" | "BRPOP" | "BRPOPLPUSH"
        | "BLMOVE" | "BLMPOP" | "BZPOPMIN" | "BZPOPMAX" | "BZMPOP" | "WAIT" | "WAITAOF" => true,
        "CLIENT" => tokens.get(1).is_some_and(|t| is(t, "REPLY")),
        "SCRIPT" => tokens.get(1).is_some_and(|t| is(t, "DEBUG")),
        "XREAD" | "XREADGROUP" => {
            // Options come in any order and end at `STREAMS`.
            let mut options = tokens.iter().skip(1);
            loop {
                match options.next() {
                    Some(t) if is(t, "BLOCK") => break true,
                    // `GROUP <group> <consumer>`: the names may spell `BLOCK` or `STREAMS`.
                    Some(t) if is(t, "GROUP") => {
                        options.nth(1);
                    }
                    Some(t) if !is(t, "STREAMS") => {}
                    _ => break false,
                }
            }
        }
        _ => false,
    }
}

/// Why `tokens` cannot run on the shared connection: it changes the session, or it blocks.
pub fn session_block_reason(tokens: &[String]) -> Option<String> {
    let cmd = tokens.first()?.to_ascii_uppercase();
    (classify_tokens(tokens).kind == StatementKind::SessionSwitch).then(|| {
        format!(
            "`{cmd}` changes the connection session or blocks it. Use the database CLI tab for this command."
        )
    })
}

/// Classifies a Redis CLI command string.
pub fn classify_redis(input: &str) -> Classification {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: "empty Redis command".into(),
        };
    }
    let tokens = match parse_cli_tokens(trimmed) {
        Ok(t) if !t.is_empty() => t,
        Ok(_) => {
            return Classification {
                kind: StatementKind::Unknown,
                statement_count: 0,
                reason: "empty Redis command".into(),
            };
        }
        Err(e) => {
            return Classification {
                kind: StatementKind::Unknown,
                statement_count: 0,
                reason: e.to_string(),
            };
        }
    };
    classify_tokens(&tokens)
}

fn classify_tokens(tokens: &[String]) -> Classification {
    let Some(first) = tokens.first() else {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: "empty Redis command".into(),
        };
    };
    let cmd = first.to_ascii_uppercase();
    let sub = tokens.get(1).map(|s| s.to_ascii_uppercase());

    match cmd.as_str() {
        _ if blocks_or_holds_session(tokens) => {
            session("Redis command blocks the connection or holds session state")
        }
        "CONFIG" => match sub.as_deref() {
            Some("GET") => read("read-only Redis `CONFIG GET`"),
            Some("SET" | "RESETSTAT" | "REWRITE") => {
                ddl("Redis `CONFIG` mutation modifies server configuration")
            }
            _ => unknown("unclassified Redis `CONFIG` subcommand"),
        },
        "MEMORY" => match sub.as_deref() {
            Some("USAGE" | "STATS" | "DOCTOR" | "MALLOC-STATS") => {
                read("read-only Redis `MEMORY` inspection")
            }
            Some("PURGE") => ddl("Redis `MEMORY PURGE` frees allocator memory"),
            _ => unknown("unclassified Redis `MEMORY` subcommand"),
        },
        "LATENCY" => match sub.as_deref() {
            Some("LATEST" | "HISTORY") => read("read-only Redis `LATENCY` inspection"),
            _ => unknown("unclassified Redis `LATENCY` subcommand"),
        },
        "OBJECT" => match sub.as_deref() {
            Some("ENCODING" | "FREQ" | "IDLETIME" | "REFCOUNT" | "HELP") => {
                read("read-only Redis `OBJECT` inspection")
            }
            _ => unknown("unclassified Redis `OBJECT` subcommand"),
        },
        "CLIENT" => match sub.as_deref() {
            Some("LIST" | "ID" | "INFO" | "GETNAME") => read("read-only Redis `CLIENT` inspection"),
            Some("KILL") => ddl("Redis `CLIENT KILL` drops other connections"),
            Some("SETNAME" | "TRACKING" | "CACHING" | "PAUSE" | "UNPAUSE" | "NO-EVICT" | "NO-TOUCH") => {
                session("Redis `CLIENT` subcommand mutates connection session state")
            }
            _ => unknown("unclassified Redis `CLIENT` subcommand"),
        },
        "SLOWLOG" => match sub.as_deref() {
            Some("GET" | "LEN") => read("read-only Redis `SLOWLOG` inspection"),
            Some("RESET") => ddl("Redis `SLOWLOG RESET` clears server log"),
            _ => unknown("unclassified Redis `SLOWLOG` subcommand"),
        },
        "COMMAND" => match sub.as_deref() {
            None | Some("COUNT" | "INFO" | "DOCS" | "LIST" | "GETKEYS") => {
                read("read-only Redis `COMMAND` introspection")
            }
            _ => unknown("unclassified Redis `COMMAND` subcommand"),
        },
        "ACL" => match sub.as_deref() {
            Some("LOG") if tokens.get(2).is_some_and(|t| t.eq_ignore_ascii_case("RESET")) => {
                ddl("Redis `ACL LOG RESET` clears server log")
            }
            Some("WHOAMI" | "LIST" | "GETUSER" | "USERS" | "CAT" | "LOG") => {
                read("read-only Redis `ACL` inspection")
            }
            Some("SETUSER" | "DELUSER" | "LOAD" | "SAVE") => {
                ddl("Redis `ACL` mutation modifies server access control")
            }
            _ => unknown("unclassified Redis `ACL` subcommand"),
        },
        "PUBSUB" => match sub.as_deref() {
            Some("CHANNELS" | "NUMSUB" | "NUMPAT" | "SHARDCHANNELS" | "SHARDNUMSUB") => {
                read("read-only Redis `PUBSUB` inspection")
            }
            _ => unknown("unclassified Redis `PUBSUB` subcommand"),
        },
        "FUNCTION" => match sub.as_deref() {
            Some("LIST" | "STATS") => read("read-only Redis `FUNCTION` inspection"),
            Some("LOAD" | "DELETE" | "FLUSH" | "RESTORE") => {
                ddl("Redis `FUNCTION` mutation modifies server library")
            }
            _ => unknown("unclassified Redis `FUNCTION` subcommand"),
        },
        "SCRIPT" => match sub.as_deref() {
            Some("EXISTS") => read("read-only Redis `SCRIPT EXISTS`"),
            Some("FLUSH" | "KILL" | "LOAD") => ddl("Redis `SCRIPT` modifies server script cache"),
            _ => unknown("unclassified Redis `SCRIPT` subcommand"),
        },
        c if READ_ONLY_COMMANDS.contains(&c) => read("read-only Redis command"),
        c if SESSION_SWITCH_COMMANDS.contains(&c) => {
            session("Redis command mutates connection session state")
        }
        c if WRITE_COMMANDS.contains(&c) => Classification {
            kind: StatementKind::Write,
            statement_count: 1,
            reason: format!("Redis `{c}` mutates data"),
        },
        c if DDL_ADMIN_COMMANDS.contains(&c) => ddl("Redis administrative/storage mutation"),
        _ => unknown("unclassified Redis command"),
    }
}

fn read(reason: &str) -> Classification {
    Classification {
        kind: StatementKind::Read,
        statement_count: 1,
        reason: reason.into(),
    }
}

fn session(reason: &str) -> Classification {
    Classification {
        kind: StatementKind::SessionSwitch,
        statement_count: 1,
        reason: reason.into(),
    }
}

fn ddl(reason: &str) -> Classification {
    Classification {
        kind: StatementKind::Ddl,
        statement_count: 1,
        reason: reason.into(),
    }
}

fn unknown(reason: &str) -> Classification {
    Classification {
        kind: StatementKind::Unknown,
        statement_count: 0,
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocked(input: &str) -> bool {
        session_block_reason(&parse_cli_tokens(input).unwrap()).is_some()
    }

    #[test]
    fn session_block_reason_covers_session_and_blocking_commands() {
        for cmd in [
            "select 3",
            "AUTH p",
            "MULTI",
            "exec",
            "DISCARD",
            "WATCH a",
            "UNWATCH",
            "SUBSCRIBE c",
            "UNSUBSCRIBE a b",
            "punsubscribe",
            "SUNSUBSCRIBE c",
            "CLIENT SETNAME x",
            "client reply off",
            "BLPOP q 0",
            "BRPOP q 0",
            "BRPOPLPUSH a b 0",
            "BLMOVE a b LEFT RIGHT 0",
            "BLMPOP 0 1 q LEFT",
            "BZPOPMIN z 0",
            "BZPOPMAX z 0",
            "BZMPOP 0 1 z MIN",
            "XREAD block 0 STREAMS s $",
            "XREADGROUP GROUP streams c COUNT 1 BLOCK 0 STREAMS s >",
            "XREADGROUP BLOCK 1500 GROUP g c STREAMS k >",
            "XREADGROUP COUNT 1 BLOCK 1500 GROUP g c STREAMS k >",
            "script debug yes",
            "SYNC",
            "psync ? -1",
            "REPLCONF listening-port 1",
            "ASKING",
            "WAIT 1 0",
            "WAITAOF 1 0 0",
        ] {
            assert!(blocked(cmd), "{cmd}");
        }
        for cmd in [
            "GET a",
            "SET a 1",
            "LPOP q",
            "CLIENT LIST",
            "XREAD COUNT 1 STREAMS s 0",
            "XREAD STREAMS block 0",
            "XREADGROUP GROUP block c STREAMS s >",
            "XREADGROUP COUNT 1 GROUP g block STREAMS s >",
            "SCRIPT EXISTS abc",
        ] {
            assert!(!blocked(cmd), "{cmd}");
        }
        assert!(session_block_reason(&[]).is_none());
    }

    /// KeyDB says that `KEYDB.NHSET` only reads, but it writes.
    #[test]
    fn commands_of_related_servers_are_not_taken_for_reads() {
        for command in [
            "KEYDB.NHSET k f v", "KEYDB.HRENAME k a b", "KEYDB.CRON job single 1 s", "KEYDB.MVCCRESTORE k 0 0 x",
            "EXPIREMEMBER k f 5", "EXPIREMEMBERAT k f 5", "PEXPIREMEMBERAT k f 5", "EXPDEL k", "REPLPING",
            "RREPLAY a b", "COMMANDLOG RESET slow", "FIELDEXPIRE k 5 f", "PREPEND k v", "STICK k", "RM a*",
            "CL.THROTTLE k 1 1 1", "SHRINK", "DFLY LOAD f", "SADDEX k 5 m", "GAT 5 k", "ADDREPLICAOF h 1",
            "REPLTAKEOVER 5",
        ] {
            assert_ne!(classify_redis(command).kind, StatementKind::Read, "{command}");
            assert!(!is_read_only_redis_tokens(&parse_cli_tokens(command).unwrap()), "{command}");
        }
    }

    #[test]
    fn redis_command_classes_cover_spec_additions() {
        let cases: [(StatementKind, &[&str]); 4] = [
            (
                StatementKind::Read,
                &[
                    "XREAD STREAMS s 0",
                    "GEOSEARCH g FROMMEMBER m BYRADIUS 1 km",
                    "SORT_RO k",
                    "BITFIELD_RO k GET u8 0",
                    "LCS a b",
                    "HTTL h FIELDS 1 f",
                    "HPTTL h FIELDS 1 f",
                    "JSON.GET k",
                    "JSON.TYPE k",
                    "JSON.OBJKEYS k",
                    "json.arrlen k",
                    "LATENCY LATEST",
                    "LATENCY HISTORY command",
                ],
            ),
            (
                StatementKind::Write,
                &[
                    "XREADGROUP GROUP g c STREAMS s >",
                    "SORT k",
                    "SORT k STORE d",
                    "BITFIELD k SET u8 0 1",
                    "BITOP AND d a b",
                    "GEOSEARCHSTORE d s FROMMEMBER m BYRADIUS 1 km",
                    "LMPOP 1 q LEFT",
                    "ZMPOP 1 z MIN",
                    "HEXPIRE h 1 FIELDS 1 f",
                    "HPEXPIRE h 1 FIELDS 1 f",
                    "HEXPIREAT h 1 FIELDS 1 f",
                    "HPEXPIREAT h 1 FIELDS 1 f",
                    "HPERSIST h FIELDS 1 f",
                    "JSON.SET k $ 1",
                    "JSON.DEL k",
                ],
            ),
            (StatementKind::Ddl, &["CLIENT KILL ID 1", "MEMORY PURGE"]),
            (StatementKind::SessionSwitch, &["XREAD BLOCK 0 STREAMS s 0"]),
        ];
        for (kind, commands) in cases {
            for cmd in commands {
                assert_eq!(classify_redis(cmd).kind, kind, "{cmd}");
            }
        }
        assert_eq!(classify_redis("LATENCY RESET").kind, StatementKind::Unknown);
    }

    #[test]
    fn acl_log_is_a_read_unless_it_clears_the_log() {
        for cmd in ["ACL LOG", "ACL LOG 10", "acl log 1"] {
            assert_eq!(classify_redis(cmd).kind, StatementKind::Read, "{cmd}");
        }
        for cmd in ["ACL LOG RESET", "acl log reset", "ACL LOG \"Reset\"", "'ACL' \"LOG\" 'RESET'"] {
            assert_eq!(classify_redis(cmd).kind, StatementKind::Ddl, "{cmd}");
        }
    }

    #[test]
    fn blocked_commands_classify_as_session_switch() {
        for cmd in [
            "MULTI",
            "EXEC",
            "DISCARD",
            "WATCH a",
            "UNWATCH",
            "BLPOP q 0",
            "BRPOP q 0",
            "BRPOPLPUSH a b 0",
            "BLMOVE a b LEFT RIGHT 0",
            "BLMPOP 0 1 q LEFT",
            "BZPOPMIN z 0",
            "BZPOPMAX z 0",
            "BZMPOP 0 1 z MIN",
            "WAIT 1 0",
            "WAITAOF 1 0 0",
            "CLIENT REPLY OFF",
            "SCRIPT DEBUG YES",
            "XREADGROUP GROUP g c BLOCK 0 STREAMS s >",
            "SELECT 1",
            "SYNC",
            "PSYNC ? -1",
            "REPLCONF ACK 0",
            "ASKING",
        ] {
            assert!(blocked(cmd), "{cmd}");
            assert_eq!(classify_redis(cmd).kind, StatementKind::SessionSwitch, "{cmd}");
        }
    }

    #[test]
    fn first_key_of_each_shape_of_command() {
        for (line, expected) in [
            ("get k", FirstKey::At(1)),
            ("DEL a b", FirstKey::At(1)),
            ("SORT k STORE d", FirstKey::At(1)),
            ("ZDIFFSTORE d 2 a b", FirstKey::At(1)),
            ("SPUBLISH ch m", FirstKey::At(1)),
            ("eval s 2 a b", FirstKey::At(3)),
            ("FCALL f 0 x", FirstKey::None),
            ("EVAL s -1 a", FirstKey::Incomplete),
            ("EVAL s 1", FirstKey::Incomplete),
            ("ZINTER 2 a b", FirstKey::At(2)),
            ("ZINTER 0 a", FirstKey::Incomplete),
            ("LMPOP 1 k LEFT", FirstKey::At(2)),
            ("XREAD COUNT 1 streams a b 0 0", FirstKey::At(4)),
            ("XREADGROUP GROUP streams STREAMS COUNT 1 STREAMS a >", FirstKey::At(7)),
            ("XREAD COUNT 1", FirstKey::Incomplete),
            ("BITOP AND d a", FirstKey::At(2)),
            ("OBJECT encoding k", FirstKey::At(2)),
            ("OBJECT HELP", FirstKey::Incomplete),
            ("XINFO STREAM k", FirstKey::At(2)),
            ("XGROUP CREATE k g $", FirstKey::At(2)),
            ("MEMORY usage k", FirstKey::At(2)),
            ("MEMORY DOCTOR", FirstKey::None),
            ("CLUSTER KEYSLOT k", FirstKey::At(2)),
            ("CLUSTER NODES", FirstKey::None),
            ("DBSIZE", FirstKey::None),
            ("FLUSHALL", FirstKey::None),
            ("PUBLISH ch m", FirstKey::None),
            ("GET", FirstKey::Incomplete),
            ("FOO k", FirstKey::Unknown),
            ("DEBUG OBJECT k", FirstKey::Unknown),
            ("ACL FOO", FirstKey::Unknown),
            ("", FirstKey::Unknown),
        ] {
            assert_eq!(first_key(&parse_cli_args(line).unwrap()), expected, "{line}");
        }
    }

    #[test]
    fn tokens_keep_valid_text_unchanged() {
        assert_eq!(parse_cli_tokens(r#"SET k "a\nb""#).unwrap()[2], "a\nb");
        assert_eq!(parse_cli_tokens(r#"SET k '"hi"'"#).unwrap()[2], r#""hi""#);
    }

    #[test]
    fn scan_gives_the_place_of_each_argument() {
        let scan = |input: &str| {
            let (args, error) = scan_cli_args(input);
            let args: Vec<_> = args
                .into_iter()
                .map(|a| (input[a.range].to_string(), a.value.display(), a.open))
                .collect();
            (args, error.is_some())
        };
        let arg = |raw: &str, value: &str, open| (raw.to_string(), value.to_string(), open);
        assert_eq!(
            scan(r#" SET  "đơn 🦀"'x' a\ b "" "#),
            (
                vec![
                    arg("SET", "SET", false),
                    arg(r#""đơn 🦀"'x'"#, "đơn 🦀x", false),
                    arg(r"a\ b", "a b", false),
                    arg(r#""""#, "", false),
                ],
                false
            )
        );
        assert_eq!(
            scan(r#"GET "a b"#),
            (
                vec![arg("GET", "GET", false), arg(r#""a b"#, "a b", true)],
                true
            )
        );
        assert_eq!(
            scan("GET a\nGET b"),
            (
                vec![arg("GET", "GET", false), arg("a", "a", false)],
                true
            )
        );
        assert_eq!(scan(r"a\"), (vec![arg(r"a\", "a", false)], false));
    }
}
