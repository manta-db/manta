//! Live Redis test. Run with:
//! `MANTA_TEST_REDIS_URL=redis://127.0.0.1:6379 cargo test -p manta-drivers --test redis_live -- --ignored`

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, DriverAdapter, PageRequest, RowDelete, RowInsert, RowMutation, Value,
};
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
    let [text, hash, list, binary, missing] =
        ["text", "hash", "list", "binary", "missing"].map(|k| format!("{prefix}:{k}"));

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

    run(&drv, &format!("DEL {text} {hash} {list} {binary} {missing}")).await;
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
