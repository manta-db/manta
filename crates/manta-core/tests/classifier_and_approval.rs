use manta_core::classifier::{QueryClassifier, StatementKind};
use manta_core::connection::EngineKind;

#[test]
fn read_queries_classify_as_read() {
    for engine in [
        EngineKind::Postgres,
        EngineKind::MySql,
        EngineKind::MariaDb,
        EngineKind::Sqlite,
        EngineKind::MsSql,
        EngineKind::ClickHouse,
        EngineKind::DuckDb,
    ] {
        let simple = QueryClassifier::classify(engine, "SELECT 1");
        assert_eq!(simple.kind, StatementKind::Read, "engine={engine:?}");
        assert_eq!(simple.statement_count, 1);

        let cte =
            QueryClassifier::classify(engine, "WITH cte AS (SELECT 1 AS n) SELECT * FROM cte");
        assert_eq!(cte.kind, StatementKind::Read, "engine={engine:?}");

        let explain = QueryClassifier::classify(engine, "EXPLAIN SELECT * FROM users");
        assert_eq!(explain.kind, StatementKind::Read, "engine={engine:?}");
    }

    let pg_show = QueryClassifier::classify(EngineKind::Postgres, "SHOW search_path");
    assert_eq!(pg_show.kind, StatementKind::Read);

    let mysql_show = QueryClassifier::classify(EngineKind::MySql, "SHOW TABLES");
    assert_eq!(mysql_show.kind, StatementKind::Read);

    let mysql_desc = QueryClassifier::classify(EngineKind::MySql, "DESCRIBE orders");
    assert_eq!(mysql_desc.kind, StatementKind::Read);

    let pg_desc = QueryClassifier::classify(EngineKind::Postgres, "DESCRIBE orders");
    assert_eq!(pg_desc.kind, StatementKind::Read);
}

#[test]
fn cte_write_smuggling_classifies_as_write() {
    let cte_delete = QueryClassifier::classify(
        EngineKind::Postgres,
        "WITH deleted AS (DELETE FROM users RETURNING *) SELECT * FROM deleted;",
    );
    assert_eq!(cte_delete.kind, StatementKind::Write);

    let cte_update = QueryClassifier::classify(
        EngineKind::Postgres,
        "WITH u AS (UPDATE orders SET total = 0 RETURNING id) SELECT * FROM u;",
    );
    assert_eq!(cte_update.kind, StatementKind::Write);

    let nested_cte_insert = QueryClassifier::classify(
        EngineKind::Sqlite,
        "WITH outer_cte AS (WITH inner_cte AS (INSERT INTO audit_log (msg) VALUES ('x') RETURNING id) SELECT * FROM inner_cte) SELECT * FROM outer_cte;",
    );
    assert_eq!(nested_cte_insert.kind, StatementKind::Write);

    let subquery_cte_delete = QueryClassifier::classify(
        EngineKind::Postgres,
        "SELECT * FROM (WITH d AS (DELETE FROM sessions RETURNING id) SELECT * FROM d) sub;",
    );
    assert_eq!(subquery_cte_delete.kind, StatementKind::Write);

    let select_into = QueryClassifier::classify(
        EngineKind::Postgres,
        "SELECT * INTO users_backup FROM users;",
    );
    assert_eq!(select_into.kind, StatementKind::Write);

    let explain_analyze_write = QueryClassifier::classify(
        EngineKind::Postgres,
        "EXPLAIN ANALYZE DELETE FROM users WHERE id = 1;",
    );
    assert_eq!(explain_analyze_write.kind, StatementKind::Write);
}

#[test]
fn multi_statement_mixed_read_and_write_classifies_as_write_or_ddl() {
    let mixed_ddl = QueryClassifier::classify(EngineKind::Postgres, "SELECT 1; DROP TABLE users;");
    assert_eq!(mixed_ddl.kind, StatementKind::Ddl);
    assert_eq!(mixed_ddl.statement_count, 2);

    let mixed_write =
        QueryClassifier::classify(EngineKind::Postgres, "SELECT 1; DELETE FROM orders;");
    assert_eq!(mixed_write.kind, StatementKind::Write);
    assert_eq!(mixed_write.statement_count, 2);

    let write_then_ddl = QueryClassifier::classify(
        EngineKind::MySql,
        "INSERT INTO logs (msg) VALUES ('hi'); TRUNCATE TABLE logs;",
    );
    assert_eq!(write_then_ddl.kind, StatementKind::Ddl);
}

#[test]
fn session_switch_commands_classify_as_session_switch() {
    let mysql_use = QueryClassifier::classify(EngineKind::MySql, "USE other_db;");
    assert_eq!(mysql_use.kind, StatementKind::SessionSwitch);

    let pg_set = QueryClassifier::classify(EngineKind::Postgres, "SET search_path TO evil;");
    assert_eq!(pg_set.kind, StatementKind::SessionSwitch);

    let mixed_session = QueryClassifier::classify(EngineKind::MySql, "SELECT 1; USE other_db;");
    assert_eq!(mixed_session.kind, StatementKind::SessionSwitch);
}

#[test]
fn unparseable_or_empty_sql_classifies_conservatively_as_unknown() {
    let garbage = QueryClassifier::classify(EngineKind::Postgres, "DEFINITELY NOT SQL ;;;");
    assert_eq!(garbage.kind, StatementKind::Unknown);
    assert_eq!(garbage.statement_count, 0);

    let empty = QueryClassifier::classify(EngineKind::Sqlite, "   ;  \n  ");
    assert_eq!(empty.kind, StatementKind::Unknown);
    assert_eq!(empty.statement_count, 0);

    let comment_only = QueryClassifier::classify(EngineKind::MySql, "-- just a comment");
    assert_eq!(comment_only.kind, StatementKind::Unknown);
}
