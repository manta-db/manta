//! Redis / Valkey CLI command tokenizer and read/write/session classifier.

use crate::{MantaError, Result};

use super::{Classification, StatementKind};

const READ_ONLY_COMMANDS: &[&str] = &[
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
];

const SESSION_SWITCH_COMMANDS: &[&str] = &[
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

const WRITE_COMMANDS: &[&str] = &[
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
];

const DDL_ADMIN_COMMANDS: &[&str] = &[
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

/// Tokenizes a single Redis CLI command line respecting `'...'`, `"..."`, and backslash escapes.
/// Rejects unquoted newlines (`\r` / `\n`) to prevent multi-command batch smuggling.
pub fn parse_cli_tokens(input: &str) -> Result<Vec<String>> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut has_token = false;

    for ch in input.chars() {
        if escaped {
            match ch {
                'n' => cur.push('\n'),
                'r' => cur.push('\r'),
                't' => cur.push('\t'),
                other => cur.push(other),
            }
            escaped = false;
            has_token = true;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                cur.push(ch);
            }
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            } else {
                cur.push(ch);
            }
            continue;
        }
        match ch {
            '\n' | '\r' => {
                return Err(MantaError::QueryRejected(
                    "multi-line Redis command batches are not allowed".into(),
                ));
            }
            '\\' => {
                escaped = true;
                has_token = true;
            }
            '\'' => {
                in_single = true;
                has_token = true;
            }
            '"' => {
                in_double = true;
                has_token = true;
            }
            c if c.is_whitespace() => {
                if has_token {
                    tokens.push(std::mem::take(&mut cur));
                    has_token = false;
                }
            }
            c => {
                cur.push(c);
                has_token = true;
            }
        }
    }
    if in_single || in_double {
        return Err(MantaError::QueryRejected(
            "unterminated quote in Redis command".into(),
        ));
    }
    if has_token {
        tokens.push(cur);
    }
    Ok(tokens)
}

/// Returns `true` when `tokens` represents a strictly read-only Redis command.
pub fn is_read_only_redis_tokens(tokens: &[String]) -> bool {
    classify_tokens(tokens).kind.is_read_only()
}

/// Why `tokens` cannot run on the shared connection: it changes the session, or it blocks.
pub fn session_block_reason(tokens: &[String]) -> Option<String> {
    let cmd = tokens.first()?.to_ascii_uppercase();
    let is = |t: &String, word: &str| t.eq_ignore_ascii_case(word);
    let blocked = classify_tokens(tokens).kind == StatementKind::SessionSwitch
        || match cmd.as_str() {
            "MULTI" | "EXEC" | "DISCARD" | "WATCH" | "UNWATCH" | "BLPOP" | "BRPOP"
            | "BRPOPLPUSH" | "BLMOVE" | "BLMPOP" | "BZPOPMIN" | "BZPOPMAX" | "BZMPOP" | "WAIT"
            | "WAITAOF" => true,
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
        };
    blocked.then(|| {
        format!(
            "`{cmd}` changes the connection session or blocks it. Run it in redis-cli instead."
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
            _ => unknown("unclassified Redis `MEMORY` subcommand"),
        },
        "OBJECT" => match sub.as_deref() {
            Some("ENCODING" | "FREQ" | "IDLETIME" | "REFCOUNT" | "HELP") => {
                read("read-only Redis `OBJECT` inspection")
            }
            _ => unknown("unclassified Redis `OBJECT` subcommand"),
        },
        "CLIENT" => match sub.as_deref() {
            Some("LIST" | "ID" | "INFO" | "GETNAME") => read("read-only Redis `CLIENT` inspection"),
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
}
