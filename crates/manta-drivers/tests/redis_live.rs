//! Live Redis test. Run with:
//! `MANTA_TEST_REDIS_URL=redis://127.0.0.1:6379 cargo test -p manta-drivers --test redis_live -- --ignored`
//!
//! `MANTA_TEST_REDIS_ENGINE=Valkey` (or `KeyDB` or `Dragonfly`) runs them for another engine.
//!
//! The Sentinel and Cluster tests need the servers of `docker/redis-compose.yml`, which says how to
//! run them.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use manta_core::MantaError;
use manta_core::connection::{
    ConnectionConfig, EngineKind, EngineOptions, EnvTag, ResolvedSecrets,
};
use manta_core::driver::{
    CellEdit, DriverAdapter, PageRequest, ReadBatch, ReadSource, RowDelete, RowInsert, RowMutation,
    Value,
};
use manta_core::keyvalue::{
    KvApplyOutcome, KvBytes, KvDumpEntry, KvItems, KvKeyChange, KvOp, KvReadRequest, KvScanRequest,
    KvTopology, KvType, KvValuePage, MAYBE_SAVED, deleted_despite, parse_node,
};
use manta_drivers::redis::{RedisDriver, resolve_primary};
use manta_drivers::ssh::SshTunnelManager;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const DB: &str = "db1";

/// The engine of every connection.
fn engine() -> EngineKind {
    let name = std::env::var("MANTA_TEST_REDIS_ENGINE").unwrap_or_else(|_| "Redis".into());
    let mut engines = EngineKind::ALL.iter().copied();
    engines.find(|engine| engine.spec().label == name).expect("MANTA_TEST_REDIS_ENGINE is no engine")
}

fn address() -> (String, u16) {
    let url = std::env::var("MANTA_TEST_REDIS_URL").expect("MANTA_TEST_REDIS_URL is not set");
    let (host, port) = url
        .strip_prefix("redis://")
        .and_then(|rest| rest.trim_end_matches('/').rsplit_once(':'))
        .expect("MANTA_TEST_REDIS_URL must be redis://host:port");
    (host.into(), port.parse().expect("port"))
}

async fn connect() -> RedisDriver {
    connect_to(address(), None).await
}

/// `user` is the name of an ACL user that needs no password.
async fn connect_to((host, port): (String, u16), user: Option<&str>) -> RedisDriver {
    let mut cfg = ConnectionConfig::new("redis-live", engine(), EnvTag::Local);
    cfg.host = Some(host);
    cfg.port = Some(port);
    cfg.username = user.map(String::from);
    let secrets = ResolvedSecrets {
        password: user.map(|_| "any".into()),
        ..Default::default()
    };
    connect_with(&cfg, &secrets).await
}

async fn connect_with(cfg: &ConnectionConfig, secrets: &ResolvedSecrets) -> RedisDriver {
    try_connect(cfg, secrets).await.expect("connect")
}

async fn try_connect(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
) -> manta_core::Result<RedisDriver> {
    let ssh = Arc::new(SshTunnelManager::new(
        Vec::new(),
        std::env::temp_dir().join("manta-redis-live-kh"),
    ));
    RedisDriver::connect(cfg, secrets, ssh).await
}

/// What happens on the server while a save is under way.
#[derive(Clone)]
enum Meanwhile {
    /// Another client runs this command.
    Run(String),
    Wait(Duration),
    /// The connection ends as soon as the server has the command.
    Disconnect,
}

/// A driver whose connections let `meanwhile` happen right before they send the command `before`.
async fn connect_with_rival(before: &str, meanwhile: Meanwhile) -> RedisDriver {
    let rival = Arc::new(connect().await);
    let before = format!("${}\r\n{before}\r\n", before.len()).into_bytes();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let server = TcpStream::connect(address()).await.unwrap();
            let (mut from_client, mut to_client) = client.into_split();
            let (mut from_server, mut to_server) = server.into_split();
            let replies =
                tokio::spawn(async move { tokio::io::copy(&mut from_server, &mut to_client).await });
            let (rival, before, meanwhile) = (rival.clone(), before.clone(), meanwhile.clone());
            tokio::spawn(async move {
                let mut buffer = vec![0; 65536];
                while let Ok(n) = from_client.read(&mut buffer).await
                    && n > 0
                {
                    let sent = &buffer[..n];
                    if sent.windows(before.len()).any(|part| part == before) {
                        match &meanwhile {
                            Meanwhile::Run(command) => drop(run(&rival, command).await),
                            Meanwhile::Wait(time) => tokio::time::sleep(*time).await,
                            Meanwhile::Disconnect => {
                                replies.abort();
                                to_server.write_all(sent).await.unwrap();
                                // Until the server has read it.
                                tokio::time::sleep(Duration::from_millis(200)).await;
                                return;
                            }
                        }
                    }
                    if to_server.write_all(sent).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    connect_to(("127.0.0.1".into(), port), None).await
}

/// The start of key names that no other test uses.
fn unique_prefix() -> String {
    format!("manta-live-{}", uuid::Uuid::new_v4())
}

fn bytes(s: &str) -> KvBytes {
    KvBytes(s.into())
}

fn text(s: &str) -> Value {
    Value::Text(s.into())
}

async fn apply(
    drv: &RedisDriver,
    key: &str,
    expected: Option<KvType>,
    ops: Vec<KvOp>,
) -> manta_core::Result<KvApplyOutcome> {
    let change = KvKeyChange {
        key: bytes(key),
        expected,
        ops,
    };
    drv.kv_apply(DB, change).await
}

fn assert_conflict(outcome: manta_core::Result<KvApplyOutcome>, about: &str) {
    match outcome {
        Ok(KvApplyOutcome::Conflict { reason }) => assert!(reason.contains(about), "{reason}"),
        other => panic!("expected a conflict about '{about}': {other:?}"),
    }
}

fn set_field(field: &str, old: Option<&str>, new: &str) -> KvOp {
    KvOp::HashSet {
        field: bytes(field),
        old: old.map(bytes),
        new: bytes(new),
    }
}

fn delete_field(field: &str, old: &str) -> KvOp {
    KvOp::HashDel {
        field: bytes(field),
        old: bytes(old),
    }
}

fn set_string(old: Option<&str>, new: &str) -> KvOp {
    KvOp::SetString {
        old: old.map(bytes),
        new: bytes(new),
    }
}

fn rename(to: &str) -> KvOp {
    KvOp::Rename { to: bytes(to) }
}

async fn pttl(drv: &RedisDriver, key: &str) -> i64 {
    match one(drv, &format!("PTTL {key}")).await {
        Value::Int(ms) => ms,
        other => panic!("PTTL {key}: {other:?}"),
    }
}

/// The TTL, with the times right before and after the server read it.
async fn timed_pttl(drv: &RedisDriver, key: &str) -> (Instant, i64, Instant) {
    let sent = Instant::now();
    let ms = pttl(drv, key).await;
    (sent, ms, Instant::now())
}

/// Checks that the key still expires when it did `before`, within 50 ms and the time of the two
/// requests. `PEXPIRETIME` is simpler, but needs Redis 7.
async fn assert_same_expiry(drv: &RedisDriver, key: &str, before: (Instant, i64, Instant)) {
    let after = timed_pttl(drv, key).await;
    let ms = |from: Instant, to: Instant| (to - from).as_millis() as i64;
    let earliest = before.1 - ms(before.0, after.2) - 50;
    let latest = before.1 - ms(before.2, after.0) + 50;
    assert!(
        before.1 > 0 && (earliest..=latest).contains(&after.1),
        "{key}: {} is not in {earliest}..={latest}",
        after.1
    );
}

async fn assert_ttl_kept(drv: &RedisDriver, key: &str) {
    let ms = pttl(drv, key).await;
    assert!((500_000..=600_000).contains(&ms), "{key}: {ms}");
}

/// The column with the cells of every reply line.
async fn column(drv: &RedisDriver, command: &str, index: usize) -> Vec<String> {
    run(drv, command).await.iter().map(|row| row[index].to_string()).collect()
}

async fn run(drv: &RedisDriver, command: &str) -> Vec<Vec<Value>> {
    drv.execute_write(DB, command)
        .await
        .unwrap_or_else(|e| panic!("{command}: {e}"))
        .rows
}

async fn knows(drv: &RedisDriver, command: &str) -> bool {
    // The reply holds a nil for a command that the server does not know.
    run(drv, &format!("COMMAND INFO {command}")).await[0][1] != Value::Null
}

async fn one(drv: &RedisDriver, command: &str) -> Value {
    run(drv, command).await.remove(0).remove(0)
}

/// Sets the fields `f<from>` to `f<to>`. The values are too long for a compact hash.
async fn fill_hash(drv: &RedisDriver, key: &str, from: usize, to: usize) {
    let script = "for i = ARGV[1], ARGV[2] do \
                  redis.call('HSET', KEYS[1], string.format('f%d', i), string.rep('x', 100)) end";
    run_in_chunks(drv, script, key, from, to).await;
}

/// Runs `script` for the numbers from `from` to `to`, some at a time. After a script of 5 s, Redis
/// answers `BUSY` to all other tests.
async fn run_in_chunks(drv: &RedisDriver, script: &str, key: &str, from: usize, to: usize) {
    const CHUNK: usize = 2_000;
    for start in (from..=to).step_by(CHUNK) {
        let end = to.min(start + CHUNK - 1);
        run(drv, &format!("EVAL \"{script}\" 1 {key} {start} {end}")).await;
    }
}

fn update(key: &str, column: &str, value: &str) -> RowMutation {
    RowMutation::Update(CellEdit {
        primary_key: vec![("key".into(), Value::Text(key.into()))],
        column: column.into(),
        new_value: Value::Text(value.into()),
        extra_sets: Vec::new(),
        limit_one: false,
        unset_columns: Vec::new(),
    })
}

async fn set_value(drv: &RedisDriver, key: &str, value: &str) -> manta_core::Result<u64> {
    drv.apply_mutations(DB, "*", &[update(key, "value", value)]).await
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_edits_do_not_lose_data() {
    let drv = connect().await;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let prefix = format!("manta-live-{nanos}");
    let [text, hash, list, binary, missing, large, sparse] =
        ["text", "hash", "list", "binary", "missing", "large", "sparse"]
            .map(|k| format!("{prefix}:{k}"));

    run(&drv, &format!("SET {text} old EX 600")).await;
    run(&drv, &format!("HSET {hash} a 1")).await;
    run(&drv, &format!("EXPIRE {hash} 600")).await;
    let items = vec!["x"; 201].join(" ");
    run(&drv, &format!("RPUSH {list} {items}")).await;
    run(
        &drv,
        &format!("EVAL \"return redis.call('HSET', KEYS[1], 'f', string.char(255))\" 1 {binary}"),
    )
    .await;

    set_value(&drv, &text, "new").await.unwrap();
    assert_eq!(one(&drv, &format!("GET {text}")).await, Value::Text("new".into()));
    let err = set_value(&drv, &hash, r#"{"b":"2"}"#).await.unwrap_err();
    assert!(err.to_string().contains("HSET"), "{err}");
    assert_eq!(one(&drv, &format!("HGET {hash} a")).await, Value::Text("1".into()));
    for key in [&text, &hash] {
        let ttl = one(&drv, &format!("TTL {key}")).await;
        assert!(matches!(ttl, Value::Int(1..=600)), "{key}: {ttl:?}");
    }

    assert!(set_value(&drv, &list, r#"["y"]"#).await.is_err());
    assert_eq!(one(&drv, &format!("LLEN {list}")).await, Value::Int(201));

    fill_hash(&drv, &large, 1, 201).await;
    assert!(set_value(&drv, &large, r#"{"f1":"y"}"#).await.is_err());
    assert_eq!(one(&drv, &format!("HLEN {large}")).await, Value::Int(201));

    // The table of this hash stays large for a while after the deletes. `HSCAN` then returns only
    // some of the 150 fields at first, and saving a value with only those would drop the rest.
    fill_hash(&drv, &sparse, 1, 200_000).await;
    let delete = "for i = ARGV[1], ARGV[2] do redis.call('HDEL', KEYS[1], string.format('f%d', i)) end";
    run_in_chunks(&drv, delete, &sparse, 151, 200_000).await;
    let first = drv.execute_read(DB, &format!("HSCAN {sparse} 0 COUNT 200"), None).await.unwrap();
    let Value::Json(first) = &first.rows[1][1] else {
        panic!("not an HSCAN reply: {first:?}");
    };
    // Dragonfly returns the whole hash at once.
    let is_whole = drv.kv_capabilities().await.unwrap().server_name == "Dragonfly";
    assert!(first.as_array().unwrap().len() < 300 || is_whole, "the hash is not sparse");
    let page = PageRequest {
        object: sparse.clone(),
        limit: 10,
        ..Default::default()
    };
    let rows = drv.fetch_page(DB, page).await.unwrap().rows;
    assert!(matches!(&rows[0][3], Value::Json(j) if j.as_object().unwrap().len() == 150));

    assert!(set_value(&drv, &binary, r#"{"f":"y"}"#).await.is_err());
    assert_eq!(one(&drv, &format!("HGET {binary} f")).await, Value::Bytes(vec![0xff]));

    let row = RowInsert {
        values: vec![
            ("key".into(), Value::Text(text.clone())),
            ("value".into(), Value::Text("other".into())),
        ],
    };
    assert!(drv.apply_mutations(DB, "*", &[RowMutation::Insert(row)]).await.is_err());
    assert_eq!(one(&drv, &format!("GET {text}")).await, Value::Text("new".into()));

    assert!(set_value(&drv, &missing, "x").await.is_err());
    assert_eq!(one(&drv, &format!("EXISTS {missing}")).await, Value::Int(0));

    run(&drv, &format!("DEL {text} {hash} {list} {binary} {missing} {large} {sparse}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_replies_are_tables_without_secrets() {
    let drv = connect().await;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let prefix = format!("manta-live-{nanos}");
    let [stream, zset] = ["stream", "zset"].map(|k| format!("{prefix}:{k}"));
    run(&drv, &format!("XADD {stream} 1-0 a x b y")).await;
    run(&drv, &format!("ZADD {zset} 1 one 2.5 two")).await;
    // A key whose name is not valid UTF-8.
    run(&drv, &format!(r#"SET "{prefix}:\xff" old"#)).await;

    let read = async |command: &str| {
        let result = drv.execute_read(DB, command, None).await;
        let result = result.unwrap_or_else(|e| panic!("{command}: {e}"));
        let names: Vec<String> = result.columns.iter().map(|c| c.name.clone()).collect();
        (names.join("|"), result.rows)
    };
    let text = |s: &str| Value::Text(s.into());

    let (columns, rows) = read(&format!("XRANGE {stream} - +")).await;
    assert_eq!(columns, "id|fields");
    assert_eq!(rows[0][0], text("1-0"));
    assert_eq!(rows[0][1].to_string(), r#"{"a":"x","b":"y"}"#);
    let (columns, rows) = read(&format!("ZRANGE {zset} 0 -1 WITHSCORES")).await;
    assert_eq!(columns, "member|score");
    assert_eq!(rows, [[text("one"), text("1")], [text("two"), text("2.5")]]);

    for command in ["INFO", "INFO keyspace"] {
        let (columns, rows) = read(command).await;
        assert_eq!(columns, "section|name|value");
        assert!(rows.iter().any(|r| r[0] == text("Keyspace") && r[1] == text(DB)), "{command}");
    }
    let (_, config) = read("CONFIG GET *").await;
    let position = config.iter().position(|r| r[1] == text("requirepass")).expect("requirepass");
    assert_eq!(config[position + 1][1], text("<redacted>"));
    let (_, acl) = read("ACL LIST").await;
    assert!(acl[0][1].to_string().starts_with("user "), "{acl:?}");
    assert!(!drv.kv_capabilities().await.unwrap().server_version.is_empty());

    let page = PageRequest {
        object: format!("{prefix}:*"),
        limit: 10,
        ..Default::default()
    };
    let rows = drv.fetch_page(DB, page).await.unwrap().rows;
    let binary_key = Value::Bytes([prefix.as_bytes(), b":\xff"].concat());
    let row = rows.iter().find(|r| r[0] == binary_key).expect("the binary key");
    assert_eq!(row[3], text("old"));
    let delete = |key: Value| {
        RowMutation::Delete(RowDelete {
            primary_key: vec![("key".into(), key)],
            limit_one: false,
        })
    };
    let all = [binary_key, text(&stream), text(&zset)].map(delete);
    drv.apply_mutations(DB, "*", &all).await.unwrap();
    let (_, left) = read(&format!("KEYS {prefix}*")).await;
    assert!(left.is_empty(), "{left:?}");
}

/// Reads `key` page by page to the end.
async fn read_all(
    drv: &RedisDriver,
    key: &KvBytes,
    filter: Option<&str>,
    count: usize,
) -> Vec<KvValuePage> {
    let mut req = KvReadRequest {
        key: key.clone(),
        cursor: None,
        filter: filter.map(String::from),
        count,
    };
    let mut pages = Vec::new();
    loop {
        let page = drv.kv_read(DB, req.clone()).await.unwrap_or_else(|e| panic!("{key:?}: {e}"));
        req.cursor = page.next_cursor.clone();
        pages.push(page);
        if req.cursor.is_none() {
            return pages;
        }
    }
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_scan_and_read_every_type() {
    let drv = connect().await;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let prefix = format!("manta-live-{nanos}");
    let key = |name: &str| KvBytes(format!("{prefix}:{name}").into_bytes());
    let bytes = |s: &str| KvBytes(s.into());
    let features = drv.kv_capabilities().await.unwrap();

    let binary = KvBytes([prefix.as_bytes(), b":\xff\x00"].concat());
    run(&drv, &format!(r#"SET {} "\xfe\x00\x01" PX 600000"#, binary.to_token())).await;
    run(&drv, &format!(r#"HSET {prefix}:hash "\xff" "\x00" plain value"#)).await;
    fill_hash(&drv, &format!("{prefix}:large"), 1, 100_000).await;
    run(&drv, &format!("RPUSH {prefix}:list a b c d e")).await;
    run(&drv, &format!(r#"SADD {prefix}:set one "\xff""#)).await;
    run(&drv, &format!("ZADD {prefix}:zset 1.5 a 3 b 1e30 c inf d")).await;
    for id in ["1-0", "2-0", "2-1"] {
        run(&drv, &format!("XADD {prefix}:stream {id} f x f y")).await;
    }
    run(&drv, &format!("XGROUP CREATE {prefix}:stream g1 1-0")).await;
    let mut expected = vec![
        (binary.clone(), KvType::String),
        (key("hash"), KvType::Hash),
        (key("large"), KvType::Hash),
        (key("list"), KvType::List),
        (key("set"), KvType::Set),
        (key("zset"), KvType::ZSet),
        (key("stream"), KvType::Stream),
    ];
    if features.json {
        run(&drv, &format!(r#"JSON.SET {prefix}:json $ '{{"a":[1,2.50],"b":"tên"}}'"#)).await;
        expected.push((key("json"), KvType::Json));
    }

    let scan = async |type_filter: Option<KvType>| {
        let mut req = KvScanRequest {
            pattern: KvBytes(format!("{prefix}:*").into_bytes()),
            type_filter,
            cursor: None,
            target: 2,
        };
        let mut keys = Vec::new();
        loop {
            let page = drv.kv_scan(DB, req.clone()).await.unwrap();
            assert!(page.examined <= page.total_keys);
            keys.extend(page.keys);
            req.cursor = page.next_cursor;
            if req.cursor.is_none() {
                return keys;
            }
        }
    };
    let found = scan(None).await;
    for (key, kv_type) in &expected {
        let info = found.iter().find(|k| k.key == *key).unwrap_or_else(|| panic!("{key:?}"));
        assert_eq!(info.kv_type, *kv_type);
        assert_eq!(info.ttl_ms.is_some(), *key == binary, "{key:?}");
    }
    assert!(found.iter().all(|k| expected.iter().any(|(key, _)| k.key == *key)));
    let hashes = scan(Some(KvType::Hash)).await;
    assert!(hashes.len() >= 2 && hashes.iter().all(|k| k.kv_type == KvType::Hash));

    let page = read_all(&drv, &binary, None, 2).await;
    assert_eq!(page.len(), 2);
    assert_eq!(page[0].items, KvItems::String(KvBytes(vec![0xfe, 0])));
    assert_eq!(page[1].items, KvItems::String(KvBytes(vec![1])));
    assert_eq!(page[0].total_len, 3);
    assert!(matches!(page[0].ttl_ms, Some(1..=600_000)), "{:?}", page[0].ttl_ms);
    let encoding = drv.execute_read(DB, &format!("OBJECT ENCODING {}", binary.to_token()), None).await;
    assert_eq!(page[0].encoding.is_some(), encoding.is_ok(), "{encoding:?}");
    assert!(page[0].memory_bytes.is_some());

    if features.hash_field_ttl {
        run(&drv, &format!("HEXPIRE {prefix}:hash 600 FIELDS 1 plain")).await;
    }
    let page = read_all(&drv, &key("hash"), None, 0).await.remove(0);
    let KvItems::Hash(fields) = &page.items else {
        panic!("not a hash: {page:?}");
    };
    let field = |name: &KvBytes| fields.iter().find(|f| f.field == *name).unwrap();
    assert_eq!(field(&KvBytes(vec![0xff])).value, KvBytes(vec![0]));
    assert_eq!(field(&KvBytes(vec![0xff])).ttl_ms, None);
    assert_eq!(field(&bytes("plain")).value, bytes("value"));
    assert_eq!(field(&bytes("plain")).ttl_ms.is_some(), features.hash_field_ttl);

    let pages = read_all(&drv, &key("large"), None, 1000).await;
    assert!(pages.len() > 10, "{} pages", pages.len());
    let mut names = std::collections::HashSet::new();
    for page in pages {
        assert_eq!(page.total_len, 100_000);
        let KvItems::Hash(fields) = page.items else {
            panic!("not a hash");
        };
        names.extend(fields.into_iter().map(|f| f.field));
    }
    assert_eq!(names.len(), 100_000);
    let filtered = read_all(&drv, &key("large"), Some("f9999?"), 0).await;
    let filtered: usize = filtered
        .iter()
        .map(|p| if let KvItems::Hash(f) = &p.items { f.len() } else { 0 })
        .sum();
    assert_eq!(filtered, 10);

    let pages = read_all(&drv, &key("list"), None, 2).await;
    let parts: Vec<(u64, usize)> = pages
        .iter()
        .map(|p| match &p.items {
            KvItems::List { start, items } => (*start, items.len()),
            other => panic!("not a list: {other:?}"),
        })
        .collect();
    assert_eq!(parts, [(0, 2), (2, 2), (4, 1)]);

    let page = read_all(&drv, &key("set"), None, 0).await.remove(0);
    let KvItems::Set(mut members) = page.items else {
        panic!("not a set");
    };
    members.sort();
    assert_eq!(members, [bytes("one"), KvBytes(vec![0xff])]);

    let pages = read_all(&drv, &key("zset"), None, 3).await;
    let scores = |items: &[(&str, &str)]| {
        KvItems::ZSet(items.iter().map(|(m, s)| (bytes(m), s.to_string())).collect())
    };
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].items, scores(&[("a", "1.5"), ("b", "3"), ("c", "1e+30")]));
    assert_eq!(pages[1].items, scores(&[("d", "inf")]));
    let filtered = read_all(&drv, &key("zset"), Some("c"), 0).await;
    assert_eq!(filtered[0].items, scores(&[("c", "1e+30")]));

    let mut ids = Vec::new();
    for page in read_all(&drv, &key("stream"), None, 2).await {
        let KvItems::Stream { entries, groups } = page.items else {
            panic!("not a stream");
        };
        assert_eq!((groups[0].name.clone(), groups[0].last_id.as_str()), (bytes("g1"), "1-0"));
        // A repeated field name stays.
        assert!(entries.iter().all(|e| e.fields
            == [(bytes("f"), bytes("x")), (bytes("f"), bytes("y"))]));
        ids.extend(entries.into_iter().map(|e| e.id));
    }
    assert_eq!(ids, ["2-1", "2-0", "1-0"]);

    if features.json {
        let page = read_all(&drv, &key("json"), None, 0).await.remove(0);
        let KvItems::Json(text) = &page.items else {
            panic!("not a document");
        };
        assert!(text.contains("tên"), "{text}");
        assert_eq!(page.total_len, text.len() as u64);
    }

    let (tx, mut rx) = tokio::sync::mpsc::channel(1000);
    let source = ReadSource::Object {
        object: format!("{prefix}:*"),
        filter: None,
        sort: Vec::new(),
    };
    let sent = drv.stream_read(DB, source, 3, tx).await.unwrap();
    let mut rows = Vec::new();
    while let Some(batch) = rx.recv().await {
        if let ReadBatch::Rows(part) = batch {
            rows.extend(part);
        }
    }
    assert_eq!(rows.len() as u64, sent);
    let large = rows.iter().find(|r| r[0] == Value::Text(format!("{prefix}:large"))).unwrap();
    assert!(matches!(&large[3], Value::Json(j) if j.as_object().unwrap().len() == 100_000));

    let gone = KvReadRequest {
        key: key("missing"),
        cursor: None,
        filter: None,
        count: 0,
    };
    let err = drv.kv_read(DB, gone).await.unwrap_err();
    assert!(err.to_string().contains("no longer exists"), "{err}");

    let keys: Vec<String> = expected.iter().map(|(key, _)| key.to_token()).collect();
    run(&drv, &format!("DEL {}", keys.join(" "))).await;
    assert!(scan(None).await.is_empty());
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_listed_prefixes_match_their_own_keys() {
    let drv = connect().await;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let prefix = format!("manta-live-{nanos}");
    let names = ["[ab]", "a", "*", "?", r"\*", r"\", "^]"].map(|s| format!("{prefix}{s}:1"));
    let keys: Vec<String> = names.iter().map(|k| KvBytes(k.clone().into()).to_token()).collect();
    for key in &keys {
        run(&drv, &format!("SET {key} x")).await;
    }
    let schema = drv.get_schema(DB, None).await.unwrap();
    let listed: Vec<String> = schema
        .objects
        .into_iter()
        .map(|o| o.name)
        .filter(|name| name.starts_with(&prefix))
        .collect();
    let mut found = Vec::new();
    for object in &listed {
        let page = PageRequest {
            object: object.clone(),
            limit: 10,
            ..Default::default()
        };
        let rows = drv.fetch_page(DB, page).await.unwrap().rows;
        assert_eq!(rows.len(), 1, "{object}: {rows:?}");
        let (tx, _rx) = tokio::sync::mpsc::channel(10);
        let source = ReadSource::Object {
            object: object.clone(),
            filter: None,
            sort: Vec::new(),
        };
        assert_eq!(drv.stream_read(DB, source, 10, tx).await.unwrap(), 1, "{object}");
        let scan = KvScanRequest {
            pattern: KvBytes(object.clone().into()),
            type_filter: None,
            cursor: None,
            target: 500,
        };
        let page = drv.kv_scan(DB, scan).await.unwrap();
        assert_eq!(page.keys.len(), 1, "{object}");
        found.push(rows[0][0].to_string());
    }
    run(&drv, &format!("DEL {}", keys.join(" "))).await;
    found.sort();
    let mut names = names.to_vec();
    names.sort();
    assert_eq!(found, names);
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_list_edit_touches_one_item() {
    let drv = connect().await;
    let key = format!("{}:list", unique_prefix());
    let script = "for i = ARGV[1], ARGV[2] do redis.call('RPUSH', KEYS[1], string.format('item%d', i)) end";
    run_in_chunks(&drv, script, &key, 0, 9_999).await;
    run(&drv, &format!("PEXPIRE {key} 600000")).await;
    let ttl = timed_pttl(&drv, &key).await;

    let edit = KvOp::ListSet {
        index: 5000,
        old: bytes("item5000"),
        new: bytes("changed"),
    };
    let outcome = apply(&drv, &key, Some(KvType::List), vec![edit]).await;
    assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);

    let items = column(&drv, &format!("LRANGE {key} 0 -1"), 1).await;
    let mut expected: Vec<String> = (0..10_000).map(|i| format!("item{i}")).collect();
    expected[5000] = "changed".into();
    assert_eq!(items, expected);
    assert_same_expiry(&drv, &key, ttl).await;
    run(&drv, &format!("DEL {key}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_concurrent_change_is_a_conflict() {
    let (drv, other) = (connect().await, connect().await);
    let key = format!("{}:hash", unique_prefix());
    run(&drv, &format!("HSET {key} name old other 1")).await;
    run(&other, &format!("HSET {key} name theirs")).await;
    let edits = vec![set_field("name", Some("old"), "mine"), set_field("new", None, "x")];
    assert_conflict(apply(&drv, &key, Some(KvType::Hash), edits).await, "field 'name'");
    assert_eq!(
        column(&drv, &format!("HGETALL {key}"), 1).await,
        ["theirs", "1"]
    );

    // A change to a field that this save does not touch is no conflict, and it stays.
    run(&other, &format!("HSET {key} other 2")).await;
    let edit = vec![set_field("name", Some("theirs"), "mine")];
    let outcome = apply(&drv, &key, Some(KvType::Hash), edit).await;
    assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
    assert_eq!(column(&drv, &format!("HGETALL {key}"), 1).await, ["mine", "2"]);
    run(&drv, &format!("DEL {key}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_a_change_during_the_save_is_a_conflict() {
    let drv = connect().await;
    let prefix = unique_prefix();
    let [key, target] = ["hash", "target"].map(|name| format!("{prefix}:{name}"));
    let all = format!("HGETALL {key}");
    // Before the check, before the transaction, inside it, and before it runs.
    for before in ["WATCH", "MULTI", "HSET", "EXEC"] {
        for (command, left) in [
            (format!("HSET {key} f theirs"), vec!["f", "theirs", "g", "1"]),
            (format!("HDEL {key} f"), vec!["g", "1"]),
            (format!("DEL {key}"), vec![]),
            (format!("SET {key} text"), vec!["text"]),
        ] {
            run(&drv, &format!("DEL {key}")).await;
            run(&drv, &format!("HSET {key} f old g 1")).await;
            let rival = connect_with_rival(before, Meanwhile::Run(command.clone())).await;
            let edit = vec![set_field("f", Some("old"), "mine")];
            assert_conflict(apply(&rival, &key, Some(KvType::Hash), edit).await, "");
            let found = if left == ["text"] {
                vec![one(&drv, &format!("GET {key}")).await.to_string()]
            } else {
                run(&drv, &all).await.concat().iter().map(Value::to_string).collect()
            };
            assert_eq!(found, left, "{command} before {before}");
        }
    }
    for before in ["MULTI", "EXEC"] {
        // A new TTL from the other client must not be replaced with the one read before.
        run(&drv, &format!("DEL {key} {target}")).await;
        run(&drv, &format!("SET {key} old PX 600000")).await;
        let longer = Meanwhile::Run(format!("PEXPIRE {key} 9000000"));
        let rival = connect_with_rival(before, longer).await;
        let edit = vec![set_string(Some("old"), "mine")];
        assert_conflict(apply(&rival, &key, Some(KvType::String), edit).await, "");
        assert!(pttl(&drv, &key).await > 8_000_000);

        // The new name is taken after the check.
        let taken = Meanwhile::Run(format!("SET {target} theirs"));
        let rival = connect_with_rival(before, taken).await;
        let ops = vec![set_string(Some("old"), "mine"), rename(&target)];
        assert_conflict(apply(&rival, &key, Some(KvType::String), ops).await, "");
        assert_eq!(one(&drv, &format!("GET {key}")).await, text("old"));
        assert_eq!(one(&drv, &format!("GET {target}")).await, text("theirs"));

        // The key that this save creates appears after the check.
        run(&drv, &format!("DEL {key}")).await;
        let created = Meanwhile::Run(format!("SET {key} theirs"));
        let rival = connect_with_rival(before, created).await;
        assert_conflict(apply(&rival, &key, None, vec![set_string(None, "mine")]).await, "");
        assert_eq!(one(&drv, &format!("GET {key}")).await, text("theirs"));

        // One of several rows changes: none is saved.
        run(&drv, &format!("MSET {key} 1 {target} 2")).await;
        let changed = Meanwhile::Run(format!("SET {target} theirs"));
        let rival = connect_with_rival(before, changed).await;
        let rows = [&key, &target].map(|key| update(key, "value", "mine"));
        let err = rival.apply_mutations(DB, "*", &rows).await.unwrap_err();
        assert!(err.to_string().contains("Nothing was saved"), "{err}");
        assert_eq!(one(&drv, &format!("GET {key}")).await, text("1"));
        assert_eq!(one(&drv, &format!("GET {target}")).await, text("theirs"));
    }
    run(&drv, &format!("DEL {key} {target}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_a_save_whose_answer_is_lost_is_unknown_and_not_repeated() {
    let drv = connect().await;
    let key = format!("{}:list", unique_prefix());
    for (before, saved) in [("MULTI", false), ("EXEC", true)] {
        run(&drv, &format!("DEL {key}")).await;
        run(&drv, &format!("RPUSH {key} a")).await;
        let rival = connect_with_rival(before, Meanwhile::Disconnect).await;
        let push = KvOp::ListPush { value: bytes("b"), front: false };
        let err = apply(&rival, &key, Some(KvType::List), vec![push]).await.unwrap_err();
        assert_eq!(err.to_string().contains(MAYBE_SAVED), saved, "{before}: {err}");
        // Long enough for the server to run the command, and for a second attempt.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let length = Value::Int(1 + i64::from(saved));
        assert_eq!(one(&drv, &format!("LLEN {key}")).await, length, "{before}");
    }
    run(&drv, &format!("DEL {key}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_a_key_that_expires_during_the_save_stays_gone() {
    let drv = connect().await;
    let key = format!("{}:short", unique_prefix());
    let pause = Duration::from_millis(400);
    for before in ["WATCH", "MULTI", "EXEC"] {
        run(&drv, &format!("SET {key} old PX 300")).await;
        let rival = connect_with_rival(before, Meanwhile::Wait(pause)).await;
        let edit = vec![set_string(Some("old"), "mine")];
        assert_conflict(apply(&rival, &key, Some(KvType::String), edit).await, "");
        assert_eq!(one(&drv, &format!("EXISTS {key}")).await, Value::Int(0), "{before}");
    }
    if drv.kv_capabilities().await.unwrap().hash_field_ttl {
        let (expire, pause) = match knows(&drv, "HPEXPIRE").await {
            true => ("HPEXPIRE", pause),
            false => ("HEXPIRE", Duration::from_millis(2500)),
        };
        for before in ["WATCH", "MULTI", "EXEC"] {
            run(&drv, &format!("HSET {key} f old g 1")).await;
            let time = if expire == "HPEXPIRE" { 300 } else { 1 };
            run(&drv, &format!("{expire} {key} {time} FIELDS 1 f")).await;
            let rival = connect_with_rival(before, Meanwhile::Wait(pause)).await;
            let edit = vec![set_field("f", Some("old"), "mine")];
            // The server may notice the expiry only after the save. Then the field keeps the few
            // milliseconds it had.
            apply(&rival, &key, Some(KvType::Hash), edit).await.unwrap();
            tokio::time::sleep(pause).await;
            assert_eq!(column(&drv, &format!("HGETALL {key}"), 0).await, ["g"], "{before}");
        }
    }
    run(&drv, &format!("DEL {key}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_replacing_every_field_keeps_the_ttl() {
    let drv = connect().await;
    let key = format!("{}:hash", unique_prefix());
    for replacement in [set_field("b", None, "2"), set_field("a", None, "2")] {
        run(&drv, &format!("DEL {key}")).await;
        run(&drv, &format!("HSET {key} a 1")).await;
        run(&drv, &format!("PEXPIRE {key} 600000")).await;
        let ops = vec![replacement, delete_field("a", "1")];
        let outcome = apply(&drv, &key, Some(KvType::Hash), ops).await;
        assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
        assert_eq!(column(&drv, &format!("HGETALL {key}"), 1).await, ["2"]);
        assert_ttl_kept(&drv, &key).await;
    }
    run(&drv, &format!("DEL {key}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_replacing_the_only_element_keeps_the_ttl() {
    let drv = connect().await;
    let prefix = unique_prefix();
    let [list, set, zset] = ["list", "set", "zset"].map(|name| format!("{prefix}:{name}"));
    let zset_add = |member: &str| KvOp::ZSetAdd {
        member: bytes(member),
        old_score: None,
        score: "2".into(),
    };
    for (key, kv_type, create, read, ops) in [
        (
            &list,
            KvType::List,
            "RPUSH",
            "LRANGE",
            vec![
                KvOp::ListDel { index: 0, old: bytes("1") },
                KvOp::ListPush { value: bytes("new"), front: true },
            ],
        ),
        (
            &set,
            KvType::Set,
            "SADD",
            "SRANDMEMBER",
            vec![KvOp::SetDel { member: bytes("1") }, KvOp::SetAdd { member: bytes("new") }],
        ),
        (
            &zset,
            KvType::ZSet,
            "ZADD",
            "ZRANGE",
            vec![
                KvOp::ZSetDel { member: bytes("1"), old_score: "1".into() },
                zset_add("new"),
            ],
        ),
    ] {
        let score = if create == "ZADD" { "1 " } else { "" };
        run(&drv, &format!("{create} {key} {score}1")).await;
        run(&drv, &format!("PEXPIRE {key} 600000")).await;
        let outcome = apply(&drv, key, Some(kv_type), ops).await;
        assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
        let range = if read == "SRANDMEMBER" { "10" } else { "0 -1" };
        assert_eq!(column(&drv, &format!("{read} {key} {range}"), 1).await, ["new"]);
        assert_ttl_kept(&drv, key).await;
    }
    run(&drv, &format!("DEL {list} {set} {zset}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_expired_key_is_not_recreated() {
    let drv = connect().await;
    let key = format!("{}:gone", unique_prefix());
    let edit = || vec![set_field("a", Some("1"), "2")];
    assert_conflict(apply(&drv, &key, Some(KvType::Hash), edit()).await, "no longer exists");
    assert_conflict(
        apply(&drv, &key, Some(KvType::Hash), vec![set_field("a", None, "2")]).await,
        "no longer exists",
    );
    assert_eq!(one(&drv, &format!("EXISTS {key}")).await, Value::Int(0));
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_create_refuses_existing_key() {
    let drv = connect().await;
    let key = format!("{}:taken", unique_prefix());
    run(&drv, &format!("SET {key} theirs")).await;
    let create = || vec![set_string(None, "mine")];
    assert_conflict(apply(&drv, &key, None, create()).await, "already exists");
    assert_eq!(one(&drv, &format!("GET {key}")).await, text("theirs"));

    run(&drv, &format!("DEL {key}")).await;
    let mut ops = create();
    ops.push(KvOp::SetTtl { ttl_ms: Some(600_000) });
    assert_eq!(apply(&drv, &key, None, ops).await.unwrap(), KvApplyOutcome::Applied);
    assert_eq!(one(&drv, &format!("GET {key}")).await, text("mine"));
    assert_ttl_kept(&drv, &key).await;
    run(&drv, &format!("DEL {key}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_rename_onto_an_existing_key_changes_nothing() {
    let drv = connect().await;
    let prefix = unique_prefix();
    let [key, taken, free] = ["key", "taken", "free"].map(|name| format!("{prefix}:{name}"));
    run(&drv, &format!("SET {key} old PX 600000")).await;
    run(&drv, &format!("SET {taken} theirs")).await;
    let ops = |to: &str| vec![set_string(Some("old"), "new"), rename(to)];
    let outcome = apply(&drv, &key, Some(KvType::String), ops(&taken)).await;
    assert_conflict(outcome, "already exists");
    assert_eq!(one(&drv, &format!("GET {key}")).await, text("old"));
    assert_eq!(one(&drv, &format!("GET {taken}")).await, text("theirs"));
    assert_ttl_kept(&drv, &key).await;
    assert_eq!(pttl(&drv, &taken).await, -1);

    // The TTL moves with the key.
    let outcome = apply(&drv, &key, Some(KvType::String), ops(&free)).await;
    assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
    assert_eq!(one(&drv, &format!("GET {free}")).await, text("new"));
    assert_eq!(one(&drv, &format!("EXISTS {key}")).await, Value::Int(0));
    assert_ttl_kept(&drv, &free).await;
    run(&drv, &format!("DEL {taken} {free}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_ttl_of_zero_is_refused() {
    let drv = connect().await;
    let key = format!("{}:ttl", unique_prefix());
    run(&drv, &format!("SET {key} old PX 600000")).await;
    let ops = |ttl_ms| vec![set_string(Some("old"), "new"), KvOp::SetTtl { ttl_ms }];
    let limit = 9_000_000_000_000_000_000;
    for ttl in [0, limit + 1, u64::MAX] {
        let res = apply(&drv, &key, Some(KvType::String), ops(Some(ttl))).await;
        assert!(matches!(res, Err(MantaError::QueryRejected(_))), "{ttl}: {res:?}");
    }
    assert_eq!(one(&drv, &format!("GET {key}")).await, text("old"));
    assert_ttl_kept(&drv, &key).await;

    // The server accepts the limit itself.
    let outcome = apply(&drv, &key, Some(KvType::String), ops(Some(limit))).await;
    assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
    let persist = vec![set_string(Some("new"), "newer"), KvOp::SetTtl { ttl_ms: None }];
    let outcome = apply(&drv, &key, Some(KvType::String), persist).await;
    assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
    assert_eq!(pttl(&drv, &key).await, -1);
    run(&drv, &format!("DEL {key}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_hash_field_ttl_survives_edit() {
    let drv = connect().await;
    if !drv.kv_capabilities().await.unwrap().hash_field_ttl {
        return;
    }
    let key = format!("{}:fields", unique_prefix());
    run(&drv, &format!("HSET {key} a 1 b 2 c 3")).await;
    run(&drv, &format!("HEXPIRE {key} 600 FIELDS 2 a c")).await;
    let ops = vec![set_field("a", Some("1"), "10"), set_field("b", Some("2"), "20")];
    let outcome = apply(&drv, &key, Some(KvType::Hash), ops).await;
    assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
    let ttls = column(&drv, &format!("HTTL {key} FIELDS 3 a b c"), 1).await;
    let ttls: Vec<i64> = ttls.iter().map(|secs| secs.parse().unwrap()).collect();
    // Dragonfly says 601 for the 600 seconds that it was told.
    let kept = 500..=601;
    assert!(kept.contains(&ttls[0]) && ttls[1] == -1 && kept.contains(&ttls[2]), "{ttls:?}");
    assert_eq!(column(&drv, &format!("HMGET {key} a b c"), 1).await, ["10", "20", "3"]);
    run(&drv, &format!("DEL {key}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_duplicate_list_values_delete_by_index() {
    let drv = connect().await;
    let key = format!("{}:same", unique_prefix());
    run(&drv, &format!("RPUSH {key} x x x")).await;
    let delete = |index, old: &str| KvOp::ListDel { index, old: bytes(old) };
    let outcome = apply(&drv, &key, Some(KvType::List), vec![delete(1, "x")]).await;
    assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
    assert_eq!(column(&drv, &format!("LRANGE {key} 0 -1"), 1).await, ["x", "x"]);

    // Every index is the one from before the save.
    run(&drv, &format!("DEL {key}")).await;
    run(&drv, &format!("RPUSH {key} a b c d")).await;
    let set = KvOp::ListSet { index: 3, old: bytes("d"), new: bytes("D") };
    let push = |value: &str, front| KvOp::ListPush { value: bytes(value), front };
    let ops = vec![push("first", true), delete(0, "a"), set, delete(2, "c"), push("last", false)];
    let outcome = apply(&drv, &key, Some(KvType::List), ops).await;
    assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
    let items = || async { column(&drv, &format!("LRANGE {key} 0 -1"), 1).await };
    assert_eq!(items().await, ["first", "b", "D", "last"]);

    // The list moved on, or is shorter now.
    for op in [delete(1, "a"), delete(4, "x"), delete(99, "x")] {
        assert_conflict(apply(&drv, &key, Some(KvType::List), vec![op]).await, "item");
    }
    let same = vec![delete(1, "b"), KvOp::ListSet { index: 1, old: bytes("b"), new: bytes("B") }];
    let res = apply(&drv, &key, Some(KvType::List), same).await;
    assert!(matches!(res, Err(MantaError::QueryRejected(_))), "{res:?}");
    assert_eq!(items().await, ["first", "b", "D", "last"]);
    run(&drv, &format!("DEL {key}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_binary_dump_restore() {
    let drv = connect().await;
    let prefix = unique_prefix();
    let binary = KvBytes([prefix.as_bytes(), b":\xff\x00"].concat());
    let [plain, missing] = ["plain", "missing"].map(|name| bytes(&format!("{prefix}:{name}")));
    let token = binary.to_token();
    run(&drv, &format!(r#"SET {token} "\xfe\x00\x01" PX 600000"#)).await;
    run(&drv, &format!("RPUSH {} a b", plain.to_token())).await;

    let keys = [binary.clone(), missing, plain.clone()];
    let dump = drv.kv_dump(DB, &keys).await.unwrap();
    let dumped: Vec<_> = dump.iter().map(|e| (&e.key, e.expire_at_ms.is_some())).collect();
    assert_eq!(dumped, [(&binary, true), (&plain, false)]);
    let ttl = timed_pttl(&drv, &token).await;

    assert_eq!(drv.kv_delete(DB, &keys).await.unwrap(), 2);
    assert_eq!(one(&drv, &format!("EXISTS {token} {}", plain.to_token())).await, Value::Int(0));

    let restored = drv.kv_restore(DB, &dump, false).await.unwrap();
    assert_eq!((restored.restored, restored.skipped, restored.failed.len()), (2, 0, 0));
    let value = Value::Bytes(vec![0xfe, 0, 1]);
    assert_eq!(one(&drv, &format!("GET {token}")).await, value);
    assert_same_expiry(&drv, &token, ttl).await;
    assert_eq!(pttl(&drv, &plain.to_token()).await, -1);

    let again = drv.kv_restore(DB, &dump[..1], false).await.unwrap();
    assert_eq!((again.restored, again.skipped, again.failed.len()), (0, 1, 0));

    // An entry that expired since the dump does not touch the key that is there now.
    let expired = KvDumpEntry { expire_at_ms: Some(1), ..dump[0].clone() };
    let damaged = KvDumpEntry { payload: b"junk".to_vec(), ..dump[1].clone() };
    let mixed = [expired, damaged, dump[0].clone()];
    let outcome = drv.kv_restore(DB, &mixed, true).await.unwrap();
    assert_eq!((outcome.restored, outcome.skipped), (1, 1));
    assert_eq!(outcome.failed.len(), 1);
    assert_eq!(outcome.failed[0].0, plain);
    assert_eq!(one(&drv, &format!("GET {token}")).await, value);
    assert_eq!(column(&drv, &format!("LRANGE {} 0 -1", plain.to_token()), 1).await, ["a", "b"]);
    assert_eq!(drv.kv_delete(DB, &keys).await.unwrap(), 2);
}

/// A restore with "delete all keys" asks the server this way before it deletes them.
#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_restore_with_a_time_that_is_over_checks_the_data_and_stores_nothing() {
    let drv = connect().await;
    let prefix = unique_prefix();
    let key = bytes(&format!("{prefix}:source"));
    run(&drv, &format!("RPUSH {} a b", key.to_token())).await;
    let payload = drv.kv_dump(DB, std::slice::from_ref(&key)).await.unwrap().remove(0).payload;
    let ask = async |payload: Vec<u8>| {
        let command = format!("RESTORE {prefix}:new 1 {} ABSTTL", KvBytes(payload).to_token());
        drv.execute_write(DB, &command).await
    };
    ask(payload.clone()).await.unwrap();
    assert_eq!(one(&drv, &format!("EXISTS {prefix}:new")).await, Value::Int(0));

    let mut damaged = payload;
    *damaged.last_mut().unwrap() ^= 1;
    let error = ask(damaged).await.unwrap_err().to_string();
    assert!(error.contains("DUMP payload version or checksum are wrong"), "{error}");
    assert_eq!(drv.kv_delete(DB, &[key]).await.unwrap(), 1);
}

/// Runs `test` as a new ACL user with `rules`, then deletes the user, also after a panic.
async fn as_user<T>(admin: &RedisDriver, rules: &str, test: impl AsyncFnOnce(RedisDriver) -> T) -> T {
    let user = unique_prefix();
    run(admin, &format!("ACL SETUSER {user} on nopass ~* &* +@all {rules}")).await;
    let mut run_test = pin!(async { test(connect_to(address(), Some(&user)).await).await });
    let result = std::future::poll_fn(|cx| {
        match catch_unwind(AssertUnwindSafe(|| run_test.as_mut().poll(cx))) {
            Ok(poll) => poll.map(Ok),
            Err(panic) => Poll::Ready(Err(panic)),
        }
    })
    .await;
    let deleted = admin.execute_write(DB, &format!("ACL DELUSER {user}")).await;
    let result = result.unwrap_or_else(|panic| resume_unwind(panic));
    deleted.expect("ACL DELUSER");
    result
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_no_multi_permission_writes_nothing() {
    let admin = connect().await;
    let key = format!("{}:hash", unique_prefix());
    run(&admin, &format!("HSET {key} a 1")).await;
    // Without `MULTI` the server would run each command by itself.
    let mut commands = vec!["multi", "exec", "watch", "hset"];
    if admin.kv_capabilities().await.unwrap().hash_field_ttl {
        commands.push(if knows(&admin, "HPTTL").await { "hpttl" } else { "httl" });
    }
    for forbidden in commands {
        let res = as_user(&admin, &format!("-{forbidden}"), async |drv: RedisDriver| {
            let ops = vec![set_field("a", Some("1"), "2"), set_field("b", None, "3")];
            apply(&drv, &key, Some(KvType::Hash), ops).await
        })
        .await;
        let err = res.unwrap_err().to_string();
        // Dragonfly does not name the command.
        let named = err.contains(&format!("'{forbidden}'")) || err.contains("has no ACL permissions");
        assert!(err.contains("NOPERM") && named, "{err}");
        assert_eq!(run(&admin, &format!("HGETALL {key}")).await, [[text("a"), text("1")]]);
    }
    run(&admin, &format!("DEL {key}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_delete_goes_on_after_a_refused_key() {
    let admin = connect().await;
    let prefix = unique_prefix();
    let [a, b, c] = ["a", "b", "c"].map(|name| format!("{prefix}:{name}"));
    run(&admin, &format!("MSET {a} 1 {b} 2 {c} 3")).await;
    let rules = format!("resetkeys ~{a} ~{c}");
    let (deleted, dumped) = as_user(&admin, &rules, async |drv: RedisDriver| {
        let keys = [&a, &b, &c].map(|key| bytes(key));
        let dumped = drv.kv_dump(DB, &keys).await;
        (drv.kv_delete(DB, &keys).await, dumped)
    })
    .await;
    let err = deleted.unwrap_err();
    assert_eq!(deleted_despite(&err), 2);
    let err = err.to_string();
    assert!(err.contains(&b) && err.contains("NOPERM"), "{err}");
    // A dump that leaves a key out must not look complete.
    let err = dumped.unwrap_err().to_string();
    assert!(err.contains(&b) && err.contains("NOPERM"), "{err}");
    assert_eq!(column(&admin, &format!("KEYS {prefix}*"), 1).await, [b.as_str()]);
    run(&admin, &format!("DEL {b}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_the_operations_that_the_server_lacks_are_known() {
    let drv = connect().await;
    let found = drv.kv_capabilities().await.unwrap();
    let doctor = drv.execute_read(DB, "MEMORY DOCTOR", None).await;
    assert_eq!(found.memory_doctor, doctor.is_ok(), "{doctor:?}");
    assert_eq!(found.rewrite_aof, knows(&drv, "BGREWRITEAOF").await);
}

/// KeyDB answers 0 to `UNLINK` and keeps the key while another client scans. With
/// `lazyfree-lazy-user-del yes`, `DEL` does it too. The scans disturb the other tests in the same way.
#[tokio::test]
#[ignore = "needs a live Redis for itself"]
async fn live_a_delete_during_scans_is_saved_or_an_error() {
    if std::env::var("MANTA_TEST_REDIS_ALONE").is_err() {
        eprintln!("skipped: MANTA_TEST_REDIS_ALONE is not set");
        return;
    }
    let drv = connect().await;
    let prefix = unique_prefix();
    for chunk in (0..20_000).collect::<Vec<_>>().chunks(1000) {
        let pairs: String = chunk.iter().map(|i| format!(" {prefix}:fill:{i} x")).collect();
        run(&drv, &format!("MSET{pairs}")).await;
    }
    let scans: Vec<_> = (0..3)
        .map(|_| {
            tokio::spawn(async {
                let drv = connect().await;
                loop {
                    drv.execute_read(DB, "SCAN 0 MATCH no-such-key COUNT 20000", None).await.unwrap();
                }
            })
        })
        .collect();
    let (mut kept, mut lies) = (0, Vec::new());
    for i in 0..200 {
        let key = format!("{prefix}:list:{i}");
        run(&drv, &format!("RPUSH {key} a b")).await;
        let result = if i % 2 == 0 {
            apply(&drv, &key, Some(KvType::List), vec![KvOp::DeleteKey]).await.map(drop)
        } else {
            drv.kv_delete(DB, &[bytes(&key)]).await.map(drop)
        };
        let there = one(&drv, &format!("EXISTS {key}")).await == Value::Int(1);
        kept += usize::from(there);
        if there == result.is_ok() {
            lies.push((key, result));
        }
    }
    for scan in &scans {
        assert!(!scan.is_finished(), "a scan failed");
        scan.abort();
    }
    eprintln!("{kept} of 200 keys were kept by the server");
    let names = column(&drv, &format!("KEYS {prefix}*"), 1).await;
    for names in names.chunks(1000) {
        let names: Vec<_> = names.iter().map(|name| bytes(name)).collect();
        drv.kv_delete(DB, &names).await.unwrap();
    }
    assert!(lies.is_empty(), "{lies:?}");
}

/// The exact times come from `HPTTL`. `HTTL` is only for servers without it.
#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_a_user_without_httl_saves_a_field() {
    let admin = connect().await;
    if !knows(&admin, "HPTTL").await {
        return;
    }
    let key = format!("{}:fields", unique_prefix());
    run(&admin, &format!("HSET {key} a 1")).await;
    run(&admin, &format!("HEXPIRE {key} 600 FIELDS 1 a")).await;
    let (page, saved) = as_user(&admin, "-httl", async |drv: RedisDriver| {
        let page = read_all(&drv, &bytes(&key), None, 10).await;
        (page, apply(&drv, &key, Some(KvType::Hash), vec![set_field("a", Some("1"), "2")]).await)
    })
    .await;
    assert_eq!(saved.unwrap(), KvApplyOutcome::Applied);
    assert!(format!("{page:?}").contains("ttl_ms: Some("), "{page:?}");
    let ttl = column(&admin, &format!("HTTL {key} FIELDS 1 a"), 1).await;
    assert!((500..=600).contains(&ttl[0].parse::<i64>().unwrap()), "{ttl:?}");
    run(&admin, &format!("DEL {key}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_every_other_change_is_checked_and_saved() {
    let drv = connect().await;
    let prefix = unique_prefix();
    let [set, zset, stream, json] =
        ["set", "zset", "stream", "json"].map(|name| format!("{prefix}:{name}"));
    let applied = async |key: &str, kv_type: KvType, ops: Vec<KvOp>| {
        let outcome = apply(&drv, key, Some(kv_type), ops).await;
        assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
    };

    run(&drv, &format!("SADD {set} a b")).await;
    let add = |member: &str| KvOp::SetAdd { member: bytes(member) };
    let remove = |member: &str| KvOp::SetDel { member: bytes(member) };
    applied(&set, KvType::Set, vec![add("a"), add("c"), remove("b")]).await;
    let mut members = column(&drv, &format!("SMEMBERS {set}"), 1).await;
    members.sort();
    assert_eq!(members, ["a", "c"]);
    let gone = apply(&drv, &set, Some(KvType::Set), vec![add("d"), remove("b")]).await;
    assert_conflict(gone, "no longer in the set");
    assert_conflict(
        apply(&drv, &set, Some(KvType::Hash), vec![set_field("a", None, "1")]).await,
        "set",
    );
    assert_eq!(one(&drv, &format!("SCARD {set}")).await, Value::Int(2));

    run(&drv, &format!("ZADD {zset} 1e30 a 0.1 b inf c")).await;
    let score = |member: &str, old: Option<&str>, score: &str| KvOp::ZSetAdd {
        member: bytes(member),
        old_score: old.map(String::from),
        score: score.into(),
    };
    // Every way to write a score that the driver lets through.
    let ops = vec![
        score("a", Some("1000000000000000000000000000000"), "+.5e1"),
        score("b", Some("1e-1"), "-inf"),
        KvOp::ZSetDel { member: bytes("c"), old_score: "+Infinity".into() },
        score("d", None, "5e-324"),
        score("e", None, "1."),
        score("f", None, "0e-999"),
    ];
    applied(&zset, KvType::ZSet, ops).await;
    let members = column(&drv, &format!("ZRANGE {zset} 0 -1 WITHSCORES"), 0).await;
    assert_eq!(members, ["b", "f", "d", "e", "a"]);
    for op in [score("a", Some("6"), "1"), score("a", None, "1"), score("x", Some("1"), "1")] {
        assert_conflict(apply(&drv, &zset, Some(KvType::ZSet), vec![op]).await, "member");
    }

    run(&drv, &format!("XADD {stream} 5-1 f 1")).await;
    run(&drv, &format!("XADD {stream} 5-3 f 3")).await;
    run(&drv, &format!("XADD {stream} 9-0 f 9")).await;
    run(&drv, &format!("XDEL {stream} 9-0")).await;
    let entry = |id: Option<&str>| KvOp::StreamAdd {
        id: id.map(String::from),
        fields: vec![(bytes("f"), bytes("new"))],
    };
    let delete = |id: &str| KvOp::StreamDel { id: id.into() };
    let is_rejected = async |op: KvOp| {
        let res = apply(&drv, &stream, Some(KvType::Stream), vec![op, delete("5-1")]).await;
        assert!(matches!(res, Err(MantaError::QueryRejected(_))), "{res:?}");
    };
    // The ID of a deleted entry is used up.
    is_rejected(entry(Some("9-0"))).await;
    is_rejected(entry(Some("5-2"))).await;
    for id in ["5", "5-2", "7-0"] {
        // `XRANGE 5 5` finds `5-1`, but `XDEL 5` deletes only `5-0`.
        let res = apply(&drv, &stream, Some(KvType::Stream), vec![delete(id)]).await;
        assert_conflict(res, "no longer exists");
    }
    applied(&stream, KvType::Stream, vec![delete("5-1"), entry(Some("9-1")), entry(None)]).await;
    let ids = column(&drv, &format!("XRANGE {stream} - +"), 0).await;
    assert_eq!((ids.len(), &ids[..2]), (3, &["5-3".to_string(), "9-1".to_string()][..]));

    // After the largest ID the stream is full. One ID is left here.
    let max = u64::MAX;
    run(&drv, &format!("XADD {stream} {max}-{} f x", max - 1)).await;
    let full = async |ops: Vec<KvOp>| {
        let res = apply(&drv, &stream, Some(KvType::Stream), ops).await;
        assert!(matches!(res, Err(MantaError::QueryRejected(_))), "{res:?}");
        assert_eq!(one(&drv, &format!("XRANGE {stream} 5-3 5-3")).await, text("5-3"));
    };
    full(vec![delete("5-3"), entry(None), entry(None)]).await;
    applied(&stream, KvType::Stream, vec![entry(None)]).await;
    full(vec![delete("5-3"), entry(None)]).await;
    full(vec![delete("5-3"), entry(Some("*"))]).await;

    if drv.kv_capabilities().await.unwrap().json {
        run(&drv, &format!(r#"JSON.SET {json} $ '{{"a":1.0,"b":[1,2]}}'"#)).await;
        run(&drv, &format!("PEXPIRE {json} 600000")).await;
        let document = |old: &str, new: &str| {
            vec![KvOp::SetJson { old: Some(old.into()), new: new.into() }]
        };
        // Only the layout differs from the text of the server.
        let old = r#"{ "b": [1, 2], "a": 1.0 }"#;
        applied(&json, KvType::Json, document(old, r#"{"a":2}"#)).await;
        assert_eq!(one(&drv, &format!("JSON.GET {json}")).await, text(r#"{"a":2}"#));
        assert_ttl_kept(&drv, &json).await;
        let outcome = apply(&drv, &json, Some(KvType::Json), document(old, "1")).await;
        assert_conflict(outcome, "document");
    }
    let delete = apply(&drv, &set, Some(KvType::Set), vec![KvOp::DeleteKey]).await;
    assert_eq!(delete.unwrap(), KvApplyOutcome::Applied);
    assert_eq!(one(&drv, &format!("EXISTS {set}")).await, Value::Int(0));
    run(&drv, &format!("DEL {zset} {stream} {json}")).await;
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_a_key_that_loses_everything_is_not_renamed() {
    let drv = connect().await;
    let prefix = unique_prefix();
    let [key, target] = ["key", "target"].map(|name| format!("{prefix}:{name}"));
    run(&drv, &format!("HSET {key} a 1 b 2")).await;
    let all = || vec![delete_field("a", "1"), delete_field("b", "2")];
    let ops = [all(), vec![rename(&target)]].concat();
    let res = apply(&drv, &key, Some(KvType::Hash), ops).await;
    assert!(matches!(res, Err(MantaError::QueryRejected(_))), "{res:?}");
    assert_eq!(one(&drv, &format!("HLEN {key}")).await, Value::Int(2));

    let ops = [all(), vec![set_field("c", None, "3"), rename(&target)]].concat();
    let outcome = apply(&drv, &key, Some(KvType::Hash), ops).await;
    assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
    assert_eq!(column(&drv, &format!("HGETALL {target}"), 0).await, ["c"]);
    let outcome = apply(&drv, &target, Some(KvType::Hash), vec![delete_field("c", "3")]).await;
    assert_eq!(outcome.unwrap(), KvApplyOutcome::Applied);
    assert_eq!(one(&drv, &format!("EXISTS {key} {target}")).await, Value::Int(0));
}

#[tokio::test]
#[ignore = "needs a live Redis"]
async fn live_a_refused_transaction_does_not_reach_the_key() {
    let drv = connect().await;
    let prefix = unique_prefix();
    let key = format!("{prefix}:key");
    // Each of these fails only when it runs, after the commands before it.
    run(&drv, &format!("ZADD {key} 1 a")).await;
    let add = |score: &str| KvOp::ZSetAdd {
        member: bytes("b"),
        old_score: None,
        score: score.into(),
    };
    for score in ["", "abc", "nan", "1e400", "1e-400", " 1", "1 ", "1_0"] {
        let ops = vec![KvOp::ZSetDel { member: bytes("a"), old_score: "1".into() }, add(score)];
        let res = apply(&drv, &key, Some(KvType::ZSet), ops).await;
        assert!(matches!(res, Err(MantaError::QueryRejected(_))), "{score}: {res:?}");
    }
    assert_eq!(column(&drv, &format!("ZRANGE {key} 0 -1"), 1).await, ["a"]);
    run(&drv, &format!("DEL {key}")).await;
}

/// Waits until `found` gives a value.
async fn eventually<T>(what: &str, mut found: impl AsyncFnMut() -> Option<T>) -> T {
    for _ in 0..600 {
        if let Some(value) = found().await {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("waited 30 s: {what}");
}

/// One test, because a failover disturbs every other test on the same servers.
#[tokio::test]
#[ignore = "needs Redis Sentinel"]
async fn live_sentinel_failover() {
    let nodes = std::env::var("MANTA_TEST_REDIS_SENTINEL").unwrap_or_default();
    if nodes.is_empty() {
        eprintln!("skipped: MANTA_TEST_REDIS_SENTINEL is not set");
        return;
    }
    let nodes: Vec<String> = nodes.split(',').map(String::from).collect();
    let mut cfg = ConnectionConfig::new("sentinel-live", engine(), EnvTag::Local);
    // Nothing listens on the first one.
    cfg.host = Some("127.0.0.1".into());
    cfg.port = Some(1);
    cfg.engine_options = Some(EngineOptions::Redis {
        topology: KvTopology::Sentinel,
        extra_nodes: nodes.clone(),
        sentinel_master: Some("mymaster".into()),
        sentinel_uses_auth: false,
        key_separator: None,
    });
    let secrets = ResolvedSecrets::default();
    let drv = connect_with(&cfg, &secrets).await;
    let sentinel = connect_to(parse_node(&nodes[0], 26379).unwrap(), None).await;
    // Starts a failover and returns the old primary when Sentinel names the new one.
    let fail_over = async || {
        let old = resolve_primary(&cfg, &secrets).await.unwrap();
        let primary = connect_to(old.clone(), None).await;
        // Without this, the failover would lose data by itself.
        eventually("the replica is not up to date", async || {
            let info = primary.execute_read(DB, "INFO replication", None).await.unwrap();
            let value = |name: &str| {
                info.rows.iter().find(|row| row[1] == text(name)).map(|row| row[2].to_string())
            };
            let done = format!("state=online,offset={},", value("master_repl_offset")?);
            value("slave0")?.contains(&done).then_some(())
        })
        .await;
        // Sentinel sometimes gives up on a failover, after the 10 s of `failover-timeout`.
        for _ in 0..4 {
            eventually("no failover starts", async || {
                sentinel.execute_write("", "SENTINEL FAILOVER mymaster").await.ok()
            })
            .await;
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(12) {
                if resolve_primary(&cfg, &secrets).await.is_ok_and(|now| now != old) {
                    return old;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        panic!("the primary stays {old:?}");
    };
    let has_role = async |drv: &RedisDriver, role: &str| {
        let reply = drv.execute_read(DB, "ROLE", None).await;
        // The connection breaks at the moment of the demotion.
        reply.is_ok_and(|r| format!("{:?}", r.rows).contains(&format!("{role:?}")))
    };
    let becomes_replica = async |server: &(String, u16)| {
        let mut cfg = ConnectionConfig::new("redis-live", engine(), EnvTag::Local);
        (cfg.host, cfg.port) = (Some(server.0.clone()), Some(server.1));
        eventually("the old primary is not demoted", async || {
            // It drops new clients too at the moment of the demotion.
            let old = try_connect(&cfg, &ResolvedSecrets::default()).await.ok()?;
            has_role(&old, "slave").await.then_some(())
        })
        .await;
    };

    let prefix = unique_prefix();
    let key = format!("{prefix}:text");
    run(&drv, &format!("SET {key} before")).await;

    let old = fail_over().await;
    // The old primary still says that it is one, and accepts writes on the open connection.
    let refused = drv.execute_write(DB, &format!("SET {key} lost")).await.unwrap_err();
    assert!(refused.to_string().contains("was not written"), "{refused}");
    assert_eq!(one(&drv, &format!("GET {key}")).await, text("before"));
    let edit = vec![set_string(Some("before"), "after")];
    let saved = apply(&drv, &key, Some(KvType::String), edit).await.unwrap();
    assert_eq!(saved, KvApplyOutcome::Applied);
    becomes_replica(&old).await;
    assert_eq!(one(&drv, &format!("GET {key}")).await, text("after"));

    // The other way round, with a connection that nothing uses until the old primary is demoted.
    let old = fail_over().await;
    becomes_replica(&old).await;
    let read = drv.execute_read(DB, &format!("GET {key}"), None).await.unwrap();
    assert_eq!(read.rows[0][0], text("after"));
    assert!(has_role(&drv, "master").await);

    // A restore ends when the primary changes. Only the last keys that it counted can be lost: the
    // old primary accepts them for a second while the new one no longer copies from it.
    let dump = drv.kv_dump(DB, &[bytes(&key)]).await.unwrap().remove(0);
    let primary = drv.kv_primary(DB).await.unwrap();
    let restore = async {
        let mut restored = Vec::new();
        loop {
            let name = format!("{prefix}:restored:{}", restored.len());
            let entry = KvDumpEntry { key: bytes(&name), ..dump.clone() };
            match drv.kv_restore(DB, &[entry], false).await {
                Ok(outcome) if outcome.restored == 1 => restored.push(name),
                Ok(outcome) => panic!("{name}: {outcome:?}"),
                Err(error) => return (restored, error.to_string()),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let (old, (restored, error)) = tokio::join!(fail_over(), restore);
    // Refused by the old primary, sent to no server because none could be found (which the question
    // for the time tells without "nothing was written"), or sent without an answer.
    let known = ["was not written", "Sentinel led to no primary", MAYBE_SAVED];
    assert!(known.iter().any(|text| error.contains(text)), "{error}");
    assert_eq!(primary, Some(format!("{}:{}", old.0, old.1)));
    assert_ne!(drv.kv_primary(DB).await.unwrap(), primary);
    becomes_replica(&old).await;
    let Value::Int(found) = one(&drv, &format!("EXISTS {}", restored.join(" "))).await else {
        panic!("EXISTS gives no number");
    };
    println!("restored {} keys, of which {found} are there: {error}", restored.len());
    let first = one(&drv, &format!("EXISTS {}", restored[..found as usize].join(" "))).await;

    let all = format!("EVAL \"return redis.call('DEL', unpack(redis.call('KEYS', ARGV[1])))\" 0 {prefix}*");
    run(&drv, &all).await;
    assert!(found > 0);
    assert_eq!(first, Value::Int(found));
}

/// The tests on the cluster change its slots, so they run one after the other.
static CLUSTER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A driver for the cluster of `MANTA_TEST_REDIS_CLUSTER`, whose first seed does not answer.
async fn connect_to_cluster() -> Option<RedisDriver> {
    let nodes = std::env::var("MANTA_TEST_REDIS_CLUSTER").unwrap_or_default();
    if nodes.is_empty() {
        eprintln!("skipped: MANTA_TEST_REDIS_CLUSTER is not set");
        return None;
    }
    let mut cfg = ConnectionConfig::new("cluster-live", engine(), EnvTag::Local);
    cfg.host = Some("127.0.0.1".into());
    cfg.port = Some(1);
    cfg.engine_options = Some(EngineOptions::Redis {
        topology: KvTopology::Cluster,
        extra_nodes: nodes.split(',').map(String::from).collect(),
        sentinel_master: None,
        sentinel_uses_auth: false,
        key_separator: None,
    });
    let secrets = ResolvedSecrets::default();
    let first = resolve_primary(&cfg, &secrets).await.unwrap();
    assert_eq!(Ok(first), parse_node(nodes.split(',').next().unwrap(), 6379));
    Some(connect_with(&cfg, &secrets).await)
}

/// Runs a command in the only database of a cluster.
async fn run_db0(drv: &RedisDriver, command: &str) -> manta_core::Result<Vec<Vec<Value>>> {
    drv.execute_write("db0", command).await.map(|reply| reply.rows)
}

async fn one_db0(drv: &RedisDriver, command: &str) -> Value {
    let rows = run_db0(drv, command).await.unwrap_or_else(|e| panic!("{command}: {e}"));
    rows[0][0].clone()
}

fn scan_all(prefix: &str, cursor: Option<String>) -> KvScanRequest {
    let pattern = bytes(&format!("{prefix}*"));
    KvScanRequest { pattern, type_filter: None, cursor, target: 500 }
}

/// The names that a complete scan finds, with repeated ones, and how often it started again.
async fn scan_names(drv: &RedisDriver, prefix: &str) -> (Vec<KvBytes>, usize) {
    scan_names_from(drv, prefix, None).await
}

/// Like [`scan_names`], but goes on at `cursor`.
async fn scan_names_from(
    drv: &RedisDriver,
    prefix: &str,
    mut cursor: Option<String>,
) -> (Vec<KvBytes>, usize) {
    let (mut names, mut restarts) = (Vec::new(), 0);
    loop {
        let page = drv.kv_scan("db0", scan_all(prefix, cursor)).await.unwrap();
        if page.restart {
            restarts += 1;
            names.clear();
        }
        names.extend(page.keys.into_iter().map(|info| info.key));
        cursor = page.next_cursor;
        if cursor.is_none() && !page.restart {
            return (names, restarts);
        }
    }
}

async fn delete_all(drv: &RedisDriver, prefix: &str) -> u64 {
    let mut deleted = 0;
    let (names, _) = scan_names(drv, prefix).await;
    for keys in names.chunks(500) {
        deleted += drv.kv_delete("db0", keys).await.unwrap();
    }
    deleted
}

/// Creates `<prefix><n>` for each `n` below `count`, with the value `v<n>`.
async fn fill(drv: &RedisDriver, prefix: &str, count: usize) {
    let sets = |n: usize| async move { run_db0(drv, &format!("SET {prefix}{n} v{n}")).await };
    for start in (0..count).step_by(200) {
        let end = count.min(start + 200);
        for result in futures_util::future::join_all((start..end).map(sets)).await {
            result.unwrap();
        }
    }
}

#[tokio::test]
#[ignore = "needs Redis Cluster"]
async fn live_cluster_reads_and_writes_across_slots() {
    let _one = CLUSTER.lock().await;
    let Some(drv) = connect_to_cluster().await else { return };
    let prefix = format!("{}:", unique_prefix());
    fill(&drv, &prefix, 10_000).await;

    let (mut names, restarts) = scan_names(&drv, &prefix).await;
    let found = names.len();
    names.sort();
    names.dedup();
    println!("{found} names of 10,000 keys, {restarts} restarts");
    assert_eq!((names.len(), restarts), (10_000, 0));
    let page = drv.kv_scan("db0", scan_all(&prefix, None)).await.unwrap();
    assert!(page.total_keys >= 10_000);

    // Backup and restore: the same data comes back.
    let mut dumps = Vec::new();
    for keys in names.chunks(500) {
        dumps.extend(drv.kv_dump("db0", keys).await.unwrap());
    }
    assert_eq!(dumps.len(), 10_000);
    assert!(dumps.iter().zip(&names).all(|(dump, name)| dump.key == *name));
    assert_eq!(delete_all(&drv, &prefix).await, 10_000);
    assert_eq!(scan_names(&drv, &prefix).await.0, []);
    for entries in dumps.chunks(500) {
        let outcome = drv.kv_restore("db0", entries, false).await.unwrap();
        assert_eq!((outcome.restored, outcome.skipped, outcome.failed), (entries.len() as u64, 0, vec![]));
    }
    for keys in names.chunks(500).zip(dumps.chunks(500)) {
        assert_eq!(drv.kv_dump("db0", keys.0).await.unwrap(), keys.1);
    }

    // Edits on every node.
    for n in 0..30 {
        let key = format!("{prefix}{n}");
        let ops = vec![set_string(Some(&format!("v{n}")), "edited")];
        let change = KvKeyChange { key: bytes(&key), expected: Some(KvType::String), ops };
        assert_eq!(drv.kv_apply("db0", change).await.unwrap(), KvApplyOutcome::Applied);
        assert_eq!(one_db0(&drv, &format!("GET {key}")).await, text("edited"));
    }
    let rename = async |key: &str, to: &str| {
        let ops = vec![rename(to)];
        let change = KvKeyChange { key: bytes(key), expected: Some(KvType::String), ops };
        drv.kv_apply("db0", change).await
    };
    let key = format!("{prefix}1");
    let within = format!("{{{key}}}:renamed");
    assert_eq!(rename(&key, &within).await.unwrap(), KvApplyOutcome::Applied);
    let error = rename(&within, &format!("{prefix}other")).await.unwrap_err().to_string();
    assert!(error.contains("CROSSSLOT"), "{error}");
    assert_eq!(one_db0(&drv, &format!("GET {within}")).await, text("edited"));

    let update = |n: usize| update(&format!("{prefix}{n}"), "value", "grid");
    let error = drv.apply_mutations("db0", &prefix, &[update(3), update(4)]).await.unwrap_err();
    assert!(error.to_string().contains("one at a time"), "{error}");
    assert_eq!(one_db0(&drv, &format!("GET {prefix}3")).await, text("edited"));
    assert_eq!(drv.apply_mutations("db0", &prefix, &[update(3)]).await.unwrap(), 1);
    assert_eq!(one_db0(&drv, &format!("GET {prefix}3")).await, text("grid"));

    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let source =
        ReadSource::Object { object: format!("{prefix}*"), filter: None, sort: Vec::new() };
    let read = drv.stream_read("db0", source, 500, tx);
    let (rows, ()) = tokio::join!(read, async { while rx.recv().await.is_some() {} });
    // The renamed key starts with a brace.
    assert_eq!(rows.unwrap(), 9_999);
    assert_eq!(delete_all(&drv, &prefix).await, 9_999);
    assert_eq!(delete_all(&drv, &format!("{{{prefix}")).await, 1);
}

#[tokio::test]
#[ignore = "needs Redis Cluster"]
async fn live_cluster_commands_reach_the_right_nodes() {
    let _one = CLUSTER.lock().await;
    let Some(drv) = connect_to_cluster().await else { return };
    let prefix = format!("{}:", unique_prefix());
    fill(&drv, &prefix, 100).await;
    assert_eq!(drv.list_databases().await.unwrap(), ["db0"]);
    let read = async |command: &str| drv.execute_read("db0", command, None).await;

    let keys = read(&format!("KEYS {prefix}*")).await.unwrap();
    assert_eq!(keys.rows.len(), 100);
    let Value::Int(size) = read("DBSIZE").await.unwrap().rows[0][0] else { panic!("no number") };
    assert!(size >= 100);
    let mut lists = Vec::new();
    for command in ["INFO server", "CLIENT LIST", "ACL LIST", "CONFIG GET maxmemory"] {
        let table = read(command).await.unwrap();
        assert_eq!(table.columns.last().unwrap().name, "node", "{command}");
        let nodes = table.rows.iter().map(|row| row.last().unwrap().to_string());
        lists.push(nodes.collect::<std::collections::BTreeSet<_>>());
    }
    assert!(lists.iter().all(|nodes| nodes.len() == 3 && *nodes == lists[0]), "{lists:?}");

    // A setting reaches every primary.
    let old = read("CONFIG GET slowlog-max-len").await.unwrap().rows;
    let set = async |value: &str| run_db0(&drv, &format!("CONFIG SET slowlog-max-len {value}")).await;
    assert_eq!(set("77").await.unwrap().len(), 3);
    let now = read("CONFIG GET slowlog-max-len").await.unwrap().rows;
    assert_eq!(now.iter().filter(|row| row.contains(&text("77"))).count(), 3, "{now:?}");
    let old = old.iter().flatten().map(Value::to_string).find(|v| v.parse::<u64>().is_ok_and(|n| n > 2));
    set(&old.unwrap()).await.unwrap();

    let error = read(&format!("MGET {prefix}1 {prefix}2")).await.unwrap_err().to_string();
    assert!(error.contains("CROSSSLOT"), "{error}");
    run_db0(&drv, &format!("MSET {{{prefix}t}}a 1 {{{prefix}t}}b 2")).await.unwrap();
    let both = read(&format!("MGET {{{prefix}t}}a {{{prefix}t}}b")).await.unwrap();
    assert_eq!(both.rows.len(), 2);
    let script = format!("EVAL \"return redis.call('GET', KEYS[1])\" 1 {prefix}7");
    assert_eq!(one_db0(&drv, &script).await, text("v7"));
    for refused in ["CLIENT KILL ID 1", "EVAL \"return 1\" 0", "DEBUG SLEEP 0", "SHUTDOWN"] {
        let error = run_db0(&drv, refused).await.unwrap_err().to_string();
        assert!(error.contains("redis-cli"), "{refused}: {error}");
    }
    assert!(read("SCAN 0").await.unwrap_err().to_string().contains("key browser"));
    assert_eq!(delete_all(&drv, &prefix).await + delete_all(&drv, &format!("{{{prefix}")).await, 102);
}

/// A primary: address, ID, and a driver for this node alone.
type Primary = ((String, u16), String, RedisDriver);

/// Moves the first `limit` keys that `source` holds in `slot`, and returns their names. The slot can
/// also hold keys of other tests.
async fn migrate(source: &RedisDriver, slot: &str, to: &Primary, limit: usize) -> Vec<String> {
    let keys = run_db0(source, &format!("CLUSTER GETKEYSINSLOT {slot} {limit}")).await.unwrap();
    let keys: Vec<String> = keys.iter().map(|row| row.last().unwrap().to_string()).collect();
    if !keys.is_empty() {
        let (host, port) = &to.0;
        let line = format!("MIGRATE {host} {port} \"\" 0 5000 KEYS {}", keys.join(" "));
        run_db0(source, &line).await.unwrap();
    }
    keys
}

/// Gives `slot` to the primary `to`, with all keys that others still hold.
async fn hand_over(primaries: &[Primary], slot: &str, to: usize) {
    let target = &primaries[to];
    // After half a move back, the target sends clients to the other node.
    run_db0(&target.2, &format!("CLUSTER SETSLOT {slot} STABLE")).await.unwrap();
    let others = || primaries.iter().filter(|node| node.1 != target.1);
    for (_, id, source) in others() {
        // Refused if the slot is its own already.
        let _ = run_db0(&target.2, &format!("CLUSTER SETSLOT {slot} IMPORTING {id}")).await;
        while !migrate(source, slot, target, 1_000).await.is_empty() {}
    }
    for (.., node) in std::iter::once(target).chain(others()) {
        run_db0(node, &format!("CLUSTER SETSLOT {slot} NODE {}", target.1)).await.unwrap();
    }
    // A node that imported the slot goes on waiting for it.
    for (.., node) in others() {
        run_db0(node, &format!("CLUSTER SETSLOT {slot} STABLE")).await.unwrap();
    }
}

/// Moves one slot with keys from its node to another one, and back.
#[tokio::test]
#[ignore = "needs Redis Cluster"]
async fn live_cluster_slot_moves_while_a_scan_runs() {
    let _one = CLUSTER.lock().await;
    let Some(drv) = connect_to_cluster().await else { return };
    let prefix = format!("{}:", unique_prefix());
    fill(&drv, &prefix, 3_000).await;
    let tagged = format!("{{{prefix}tag}}");
    fill(&drv, &tagged, 300).await;
    let slot = one_db0(&drv, &format!("CLUSTER KEYSLOT {tagged}")).await.to_string();

    let mut primaries: Vec<Primary> = Vec::new();
    let view = connect_to(("127.0.0.1".into(), 17000), None).await;
    let nodes = one_db0(&view, "CLUSTER NODES").await.to_string();
    for line in nodes.lines().filter(|line| line.contains("master") && line.contains('-')) {
        let parts: Vec<&str> = line.split(' ').collect();
        let address = parse_node(parts[1].split('@').next().unwrap(), 0).unwrap();
        let node = connect_to(address.clone(), None).await;
        primaries.push((address, parts[0].to_string(), node));
    }
    assert_eq!(primaries.len(), 3, "{nodes}");
    let owner = {
        let mut owner = None;
        for (i, (.., node)) in primaries.iter().enumerate() {
            if run_db0(node, &format!("GET {tagged}1")).await.is_ok() {
                owner = Some(i);
            }
        }
        owner.expect("an owner")
    };

    let test = move_a_slot_and_back(&drv, &primaries, owner, &slot, &prefix, &tagged);
    let test = futures_util::FutureExt::catch_unwind(AssertUnwindSafe(test));
    if let Err(panic) = test.await {
        // The next run needs a cluster without a half moved slot.
        hand_over(&primaries, &slot, owner).await;
        resume_unwind(panic);
    }
    assert_eq!(delete_all(&drv, &tagged).await, 300);
    assert_eq!(delete_all(&drv, &prefix).await, 3_000);
}

async fn move_a_slot_and_back(
    drv: &RedisDriver,
    primaries: &[Primary],
    owner: usize,
    slot: &str,
    prefix: &str,
    tagged: &str,
) {
    let primary = drv.kv_primary("db0").await.unwrap();
    for (from, to) in [(owner, (owner + 1) % 3), ((owner + 1) % 3, owner)] {
        let ((_, from_id, source), (_, to_id, target)) = (&primaries[from], &primaries[to]);
        let first = drv.kv_scan("db0", scan_all(prefix, None)).await.unwrap();
        run_db0(target, &format!("CLUSTER SETSLOT {slot} IMPORTING {from_id}")).await.unwrap();
        run_db0(source, &format!("CLUSTER SETSLOT {slot} MIGRATING {to_id}")).await.unwrap();
        let moved = migrate(source, slot, &primaries[to], 150).await;
        // One key at each node.
        let name = |n: &usize| format!("{tagged}{n}");
        let there = (0..300).find(|n| moved.contains(&name(n))).expect("a moved key");
        let here = (0..300).find(|n| !moved.contains(&name(n))).expect("a key that stays");
        for n in [there, here] {
            let value = drv.execute_read("db0", &format!("GET {tagged}{n}"), None).await.unwrap();
            assert_eq!(value.rows[0][0], text(&format!("v{n}")));
        }
        let error = run_db0(drv, &format!("SET {tagged}{there} lost")).await.unwrap_err().to_string();
        assert!(error.contains("Try again"), "{error}");
        let keys = [there, here].map(|n| bytes(&name(&n)));
        assert_eq!(drv.kv_dump("db0", &keys).await.unwrap().len(), 2);
        let ops = vec![set_string(Some(&format!("v{there}")), "lost")];
        let change = KvKeyChange { key: keys[0].clone(), expected: Some(KvType::String), ops };
        let error = drv.kv_apply("db0", change).await.unwrap_err().to_string();
        assert!(error.contains("Try again"), "{error}");
        // A whole scan finds every key in the middle of the move.
        let (mut names, _) = scan_names(drv, tagged).await;
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 300);

        hand_over(primaries, slot, to).await;
        // The scan from before the move cannot go on. It learns that from one of the two nodes, so
        // maybe only on a later page.
        assert!(first.next_cursor.is_some());
        let later = scan_names_from(drv, prefix, first.next_cursor).await;
        assert!(later.1 > 0, "the scan did not start again");
        for (mut names, _) in [later, scan_names(drv, prefix).await] {
            names.sort();
            names.dedup();
            assert_eq!(names.len(), 3_000);
        }
        let key = name(&there);
        assert_eq!(one_db0(drv, &format!("GET {key}")).await, text(&format!("v{there}")));
        assert_eq!(run_db0(drv, &format!("SET {key} v{there}")).await.unwrap().len(), 1);
    }
    // No data was lost, so a restore may go on.
    assert_eq!(drv.kv_primary("db0").await.unwrap(), primary);
}

/// The replica of the first shard takes over during a restore, and gives its slots back.
#[tokio::test]
#[ignore = "needs Redis Cluster"]
async fn live_cluster_failover_is_noticed() {
    let _one = CLUSTER.lock().await;
    let Some(drv) = connect_to_cluster().await else { return };
    let prefix = format!("{}:", unique_prefix());
    run_db0(&drv, &format!("SET {prefix}one 1")).await.unwrap();
    let dump = drv.kv_dump("db0", &[bytes(&format!("{prefix}one"))]).await.unwrap().remove(0);
    let becomes_primary = async |port: u16| {
        let node = connect_to(("127.0.0.1".into(), port), None).await;
        eventually("no takeover", async || {
            // It refuses while it is still copying. A second command would start the takeover again.
            run_db0(&node, "CLUSTER FAILOVER").await.ok()?;
            for _ in 0..60 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let role = node.execute_read("db0", "ROLE", None).await.ok()?;
                if format!("{:?}", role.rows).contains("master") {
                    return Some(());
                }
            }
            None
        })
        .await;
    };
    let mut restored = 0;
    for port in [17003, 17000] {
        let primary = drv.kv_primary("db0").await.unwrap();
        let restore = async {
            loop {
                let name = |n| bytes(&format!("{prefix}{}", restored + n));
                let entries: Vec<KvDumpEntry> =
                    (0..50).map(|n| KvDumpEntry { key: name(n), ..dump.clone() }).collect();
                let outcome = drv.kv_restore("db0", &entries, false).await.unwrap();
                assert_eq!((outcome.restored, outcome.failed), (50, vec![]));
                restored += 50;
                if drv.kv_primary("db0").await.unwrap() != primary {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::join!(becomes_primary(port), restore);
    }
    let (mut names, _) = scan_names(&drv, &prefix).await;
    names.sort();
    names.dedup();
    println!("restored {restored} keys, of which {} are there", names.len() - 1);
    assert_eq!(names.len(), restored + 1);
    assert_eq!(delete_all(&drv, &prefix).await as usize, restored + 1);
}
