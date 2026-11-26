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
