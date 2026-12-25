use manta_core::MantaError;
use manta_core::classifier::{QueryClassifier, StatementKind::*};
use manta_core::connection::{AccessMode, EngineKind::*};
use manta_core::policy::{ExecutionIntent, PolicyDecision, check_execution};

#[test]
fn side_effecting_functions_are_not_read() {
    let k = |e, q| QueryClassifier::classify(e, q).kind;
    assert_eq!(k(Postgres, "SELECT pg_terminate_backend(123)"), Write);
    assert_eq!(k(Postgres, "SELECT pg_catalog.pg_cancel_backend(1)"), Write);
    assert_eq!(
        k(
            Postgres,
            "SELECT dblink_exec('host=x', 'DELETE FROM users')"
        ),
        Write
    );
    assert_eq!(
        k(
            Postgres,
            "SELECT * FROM dblink('host=x', 'SELECT 1') AS t(a int)"
        ),
        Write
    );
    assert_eq!(k(Postgres, "SELECT lo_unlink(1)"), Write);
    assert_eq!(k(Postgres, "SELECT nextval('s')"), Write);
    assert_eq!(
        k(Postgres, "SELECT set_config('search_path','evil',false)"),
        SessionSwitch
    );
    assert_eq!(k(Postgres, "SELECT PG_ADVISORY_LOCK(1)"), SessionSwitch);
    assert_eq!(
        k(
            Postgres,
            "SELECT 1 WHERE EXISTS (SELECT pg_try_advisory_lock(2))"
        ),
        SessionSwitch
    );
    assert_eq!(k(MySql, "SELECT GET_LOCK('a', 10)"), SessionSwitch);
    assert_eq!(k(MySql, "SELECT LOAD_FILE('/etc/passwd')"), Write);
    assert_eq!(k(Sqlite, "SELECT load_extension('/tmp/evil.so')"), Write);
    // ordinary functions stay Read
    assert_eq!(
        k(Postgres, "SELECT count(*), now(), lower(name) FROM users"),
        Read
    );
    assert_eq!(k(MySql, "SELECT CONCAT(a, b) FROM t"), Read);
}

#[test]
fn transaction_scoped_set_is_write_session_set_is_blocked() {
    let k = |e, q| QueryClassifier::classify(e, q).kind;
    assert_eq!(k(Postgres, "SET LOCAL lock_timeout = '5s'"), Write);
    assert_eq!(
        k(Postgres, "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE"),
        Write
    );
    assert_eq!(
        k(
            Postgres,
            "BEGIN; SET LOCAL lock_timeout = '5s'; UPDATE t SET a = 1; COMMIT;"
        ),
        Write
    );
    assert_eq!(k(Postgres, "SET search_path TO evil"), SessionSwitch);
    assert_eq!(k(MySql, "SET FOREIGN_KEY_CHECKS = 0"), SessionSwitch);
}

#[test]
fn policy_matrix() {
    use AccessMode::*;
    use ExecutionIntent::*;
    assert!(matches!(
        check_execution(Postgres, ApprovalRequired, Read, "SELECT 1").unwrap(),
        PolicyDecision::Allow(_)
    ));
    assert!(matches!(
        check_execution(Postgres, ApprovalRequired, Read, "DELETE FROM t"),
        Err(MantaError::QueryRejected(_))
    ));
    assert!(matches!(
        check_execution(Postgres, ApprovalRequired, Read, "USE x"),
        Err(MantaError::SessionSwitchBlocked(_))
    ));
    assert!(matches!(
        check_execution(MySql, AutoApprove, Mutate, "USE other_db"),
        Err(MantaError::SessionSwitchBlocked(_))
    ));
    assert!(matches!(
        check_execution(Postgres, ReadOnly, Mutate, "DELETE FROM t"),
        Err(MantaError::ReadOnlyBlocked(_))
    ));
    assert!(matches!(
        check_execution(Postgres, ApprovalRequired, Mutate, "DELETE FROM t").unwrap(),
        PolicyDecision::NeedsApproval(_)
    ));
    assert!(matches!(
        check_execution(Postgres, ApprovalRequired, Mutate, "NOT SQL ;;").unwrap(),
        PolicyDecision::NeedsApproval(_)
    ));
    assert!(matches!(
        check_execution(Postgres, AutoApprove, Mutate, "DELETE FROM t").unwrap(),
        PolicyDecision::AutoApprove(_)
    ));
    // A pure read sent to mutate is rejected with a hint to use `manta query`.
    assert!(matches!(
        check_execution(Postgres, ApprovalRequired, Mutate, "SELECT 1"),
        Err(MantaError::QueryRejected(_))
    ));
}

#[test]
fn blocked_redis_commands_get_redis_advice() {
    for (command, reason) in [
        ("SELECT 3", "mutates connection session state"),
        ("BLPOP q 0", "blocks the connection"),
        ("MULTI", "holds session state"),
    ] {
        for intent in [ExecutionIntent::Read, ExecutionIntent::Mutate] {
            let err = check_execution(Redis, AccessMode::AutoApprove, intent, command).unwrap_err();
            assert!(matches!(err, MantaError::SessionSwitchBlocked(_)), "{command}: {err}");
            let text = err.to_string();
            assert!(text.contains(reason) && text.contains("worktree"), "{command}: {text}");
            assert!(!text.contains("USE") && !text.contains("redis-cli"), "{command}: {text}");
        }
    }
}

#[test]
fn postgres_admin_and_sql_executing_functions_are_write() {
    let k = |q| QueryClassifier::classify(Postgres, q).kind;
    for q in [
        "SELECT pg_stat_reset()",
        "SELECT pg_stat_reset_shared('bgwriter')",
        "SELECT pg_stat_reset_single_table_counters(1)",
        "SELECT pg_stat_statements_reset()",
        "SELECT pg_wal_replay_pause()",
        "SELECT pg_wal_replay_resume()",
        "SELECT pg_backup_start('l')",
        "SELECT * FROM pg_backup_stop()",
        "SELECT pg_start_backup('l')",
        "SELECT pg_stop_backup()",
        "SELECT pg_log_backend_memory_contexts(123)",
        "SELECT query_to_xml('select pg_terminate_backend(1)', true, false, '')",
        "SELECT query_to_xmlschema('select 1', true, false, '')",
        "SELECT query_to_xml_and_xmlschema('select 1', true, false, '')",
        "SELECT pg_catalog.QUERY_TO_XML('select 1', true, false, '')",
        "SELECT cursor_to_xml('c', 10, true, false, '')",
        "SELECT cursor_to_xmlschema('c', true, false, '')",
    ] {
        assert_eq!(k(q), Write, "{q}");
    }
    // Neighbouring read-only functions stay Read.
    assert_eq!(k("SELECT table_to_xml('t', true, false, '')"), Read);
    assert_eq!(k("SELECT pg_stat_get_numscans(1)"), Read);
}

#[test]
fn mongo_mql_classifies_reads_writes_and_rejects_out_merge_and_trailing_commands() {
    assert_eq!(
        QueryClassifier::classify(MongoDb, r#"db.users.find({"active": true})"#).kind,
        Read
    );
    assert_eq!(
        QueryClassifier::classify(
            MongoDb,
            r#"db.getCollection("audit.logs").countDocuments({})"#
        )
        .kind,
        Read
    );
    assert_eq!(
        QueryClassifier::classify(
            MongoDb,
            r#"db.orders.aggregate([{"$match": {"total": {"$gt": 10}}}])"#
        )
        .kind,
        Read
    );
    assert_eq!(
        QueryClassifier::classify(
            MongoDb,
            r#"db.orders.aggregate([{"$match": {}}, {"$out": "pwned"}])"#
        )
        .kind,
        Write
    );
    assert_eq!(
        QueryClassifier::classify(
            MongoDb,
            r#"db.orders.aggregate([{"$merge": {"into": "pwned"}}])"#
        )
        .kind,
        Write
    );
    assert_eq!(
        QueryClassifier::classify(MongoDb, r#"db.runCommand({"ping": 1})"#).kind,
        Read
    );
    assert_eq!(
        QueryClassifier::classify(MongoDb, r#"db.runCommand({"drop": "users"})"#).kind,
        Write
    );
    assert_eq!(
        QueryClassifier::classify(
            MongoDb,
            r#"db.users.updateOne({"_id": "1"}, {"$set": {"ok": true}})"#
        )
        .kind,
        Write
    );
    assert_eq!(
        QueryClassifier::classify(MongoDb, "use admin").kind,
        SessionSwitch
    );
    assert_eq!(
        QueryClassifier::classify(MongoDb, r#"db.a.find({}); db.b.deleteMany({})"#).kind,
        Unknown
    );
}

#[test]
fn redis_classifier_blocks_batches_session_switch_and_mutating_subcommands() {
    assert_eq!(
        QueryClassifier::classify(Redis, "SCAN 0 MATCH user:* COUNT 50").kind,
        Read
    );
    assert_eq!(
        QueryClassifier::classify(Redis, "CONFIG GET maxmemory").kind,
        Read
    );
    assert_eq!(
        QueryClassifier::classify(Redis, "MEMORY USAGE session:1").kind,
        Read
    );
    assert_eq!(
        QueryClassifier::classify(Redis, "SET user:1 \"alice\" EX 60").kind,
        Write
    );
    assert_eq!(
        QueryClassifier::classify(Redis, "CONFIG SET dir /tmp").kind,
        Ddl
    );
    assert_eq!(QueryClassifier::classify(Redis, "FLUSHALL").kind, Ddl);
    assert_eq!(
        QueryClassifier::classify(Redis, "SELECT 2").kind,
        SessionSwitch
    );
    assert_eq!(
        QueryClassifier::classify(Redis, "GET a\nSET a 1").kind,
        Unknown
    );
}

#[test]
fn clickhouse_mssql_duckdb_side_effects_are_gated() {
    assert_eq!(
        QueryClassifier::classify(
            ClickHouse,
            "SELECT * FROM url('http://169.254.169.254/latest', 'CSV')"
        )
        .kind,
        Write
    );
    assert_eq!(
        QueryClassifier::classify(ClickHouse, "SELECT 1 INTO OUTFILE '/tmp/leak.csv'").kind,
        Write
    );
    assert_eq!(
        QueryClassifier::classify(
            MsSql,
            "SELECT * FROM OPENROWSET('SQLNCLI', 'Server=evil;', 'SELECT 1')"
        )
        .kind,
        Write
    );
    assert_eq!(
        QueryClassifier::classify(MsSql, "EXEC xp_cmdshell 'whoami'").kind,
        Write
    );
    assert_eq!(
        QueryClassifier::classify(DuckDb, "SUMMARIZE orders").kind,
        Read
    );
    assert_eq!(
        QueryClassifier::classify(
            DuckDb,
            "SELECT postgres_execute('db', 'DROP TABLE x')"
        )
        .kind,
        Write
    );
}

#[test]
fn implicit_default_database_matches_all_nine_engines() {
    assert_eq!(Sqlite.implicit_default_database(), Some("main"));
    assert_eq!(DuckDb.implicit_default_database(), Some("main"));
    assert_eq!(ClickHouse.implicit_default_database(), Some("default"));
    assert_eq!(Redis.implicit_default_database(), Some("db0"));
    assert_eq!(MsSql.implicit_default_database(), Some("master"));
    assert_eq!(Postgres.implicit_default_database(), Some("postgres"));
    assert_eq!(MongoDb.implicit_default_database(), Some("test"));
    assert_eq!(MySql.implicit_default_database(), None);
    assert_eq!(MariaDb.implicit_default_database(), None);
}
