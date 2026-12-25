//! Live Redis test. Run with:
//! `MANTA_TEST_REDIS_URL=redis://127.0.0.1:6379 cargo test -p manta-drivers --test redis_live -- --ignored`

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, DriverAdapter, PageRequest, ReadBatch, ReadSource, RowDelete, RowInsert, RowMutation,
    Value,
};
use manta_core::keyvalue::{KvBytes, KvItems, KvReadRequest, KvScanRequest, KvType, KvValuePage};
use manta_drivers::redis::RedisDriver;
use manta_drivers::ssh::SshTunnelManager;

const DB: &str = "db1";

async fn connect() -> RedisDriver {
    let url = std::env::var("MANTA_TEST_REDIS_URL").expect("MANTA_TEST_REDIS_URL is not set");
    let (host, port) = url
        .strip_prefix("redis://")
        .and_then(|rest| rest.trim_end_matches('/').rsplit_once(':'))
        .expect("MANTA_TEST_REDIS_URL must be redis://host:port");
    let mut cfg = ConnectionConfig::new("redis-live", EngineKind::Redis, EnvTag::Local);
    cfg.host = Some(host.into());
    cfg.port = Some(port.parse().expect("port"));
    let ssh = Arc::new(SshTunnelManager::new(
        Vec::new(),
        std::env::temp_dir().join("manta-redis-live-kh"),
    ));
    RedisDriver::connect(&cfg, &ResolvedSecrets::default(), ssh)
        .await
        .expect("connect")
}

async fn run(drv: &RedisDriver, command: &str) -> Vec<Vec<Value>> {
    drv.execute_write(DB, command)
        .await
        .unwrap_or_else(|e| panic!("{command}: {e}"))
        .rows
}

async fn one(drv: &RedisDriver, command: &str) -> Value {
    run(drv, command).await.remove(0).remove(0)
}

/// Sets the fields `f<from>` to `f<to>`. The values are too long for a compact hash.
async fn fill_hash(drv: &RedisDriver, key: &str, from: usize, to: usize) {
    let script = "for i = ARGV[1], ARGV[2] do \
                  redis.call('HSET', KEYS[1], 'f' .. i, string.rep('x', 100)) end";
    run(drv, &format!("EVAL \"{script}\" 1 {key} {from} {to}")).await;
}

async fn set_value(drv: &RedisDriver, key: &str, value: &str) -> manta_core::Result<u64> {
    let edit = CellEdit {
        primary_key: vec![("key".into(), Value::Text(key.into()))],
        column: "value".into(),
        new_value: Value::Text(value.into()),
        extra_sets: Vec::new(),
        limit_one: false,
        unset_columns: Vec::new(),
    };
    drv.apply_edits(DB, "*", &[edit]).await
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
    set_value(&drv, &hash, r#"{"b":"2"}"#).await.unwrap();
    assert_eq!(one(&drv, &format!("HGET {hash} b")).await, Value::Text("2".into()));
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
    let delete = "for i = 151, 200000 do redis.call('HDEL', KEYS[1], 'f' .. i) end";
    run(&drv, &format!("EVAL \"{delete}\" 1 {sparse}")).await;
    let first = drv.execute_read(DB, &format!("HSCAN {sparse} 0 COUNT 200"), None).await.unwrap();
    let Value::Json(first) = &first.rows[1][1] else {
        panic!("not an HSCAN reply: {first:?}");
    };
    assert!(first.as_array().unwrap().len() < 300, "the hash is not sparse");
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
    assert!(page[0].encoding.is_some() && page[0].memory_bytes.is_some());

    if features.hash_field_ttl {
        run(&drv, &format!("HPEXPIRE {prefix}:hash 600000 FIELDS 1 plain")).await;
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
