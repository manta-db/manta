//! Domain dialect trait and exhaustive 3-state registration for Server Dashboard & Maintenance.

use manta_core::connection::EngineKind;
use manta_core::driver::{QueryResult, Value};
use manta_core::engine_spec::DialectSupport;

use super::bigquery::BIGQUERY_DASHBOARD;
use super::clickhouse::CLICKHOUSE_DASHBOARD;
use super::databricks::DATABRICKS_DASHBOARD;
use super::druid::DRUID_DASHBOARD;
use super::duckdb::DUCKDB_DASHBOARD;
use super::mongo::MONGO_DASHBOARD;
use super::mysql::{MARIADB_DASHBOARD, MYSQL_DASHBOARD};
use super::olap_mysql::{DORIS_DASHBOARD, STARROCKS_DASHBOARD};
use super::postgres::POSTGRES_DASHBOARD;
use super::redis::{DRAGONFLY_DASHBOARD, KEYDB_DASHBOARD, REDIS_DASHBOARD, VALKEY_DASHBOARD};
use super::redshift::REDSHIFT_DASHBOARD;
use super::snowflake::SNOWFLAKE_DASHBOARD;
use super::sqlite::SQLITE_DASHBOARD;
use super::trino::TRINO_DASHBOARD;
use super::{
    GrantAction, GrantScopeKind, MaintenanceOp, MaintenanceScope, OpScopeKind, Privilege,
    ServerMetrics, ServerRole, ServerSession, SessionAction,
};

/// Builds baseline [`ServerMetrics`] from the parsed session list before adding engine metrics.
pub(super) fn base_metrics(sessions: &[ServerSession]) -> ServerMetrics {
    ServerMetrics {
        active_connections: sessions.iter().filter(|s| s.is_active).count() as u64,
        total_connections: sessions.len() as u64,
        ..Default::default()
    }
}

/// Engine-specific queries, parsers, maintenance operations, and privilege controls for the
/// Server Dashboard workspace tab.
pub trait DashboardDialect: Send + Sync {
    /// Returns `true` when the engine exposes live server sessions and summary metrics.
    fn supports_sessions(&self) -> bool {
        false
    }

    /// Returns `true` when the engine supports inspecting users/roles and building GRANT/REVOKE SQL.
    fn supports_users_roles(&self) -> bool {
        false
    }

    fn sessions_query(&self) -> Option<&'static str> {
        None
    }

    fn metrics_query(&self) -> Option<&'static str> {
        None
    }

    /// How many rows of [`Self::metrics_query`] to read. `None` reads all of them.
    fn metrics_row_limit(&self) -> Option<usize> {
        Some(1)
    }

    fn optional_status_query(&self) -> Option<&'static str> {
        None
    }

    fn parse_sessions(&self, _result: &QueryResult) -> Vec<ServerSession> {
        Vec::new()
    }

    fn parse_metrics(
        &self,
        sessions: &[ServerSession],
        _primary: Option<&QueryResult>,
        _status: Option<&QueryResult>,
    ) -> ServerMetrics {
        base_metrics(sessions)
    }

    fn build_session_action_sql(&self, _action: SessionAction, _id: &str) -> Option<String> {
        None
    }

    /// Why the reply to a session action means that nothing happened.
    fn session_action_problem(&self, _id: &str, _result: &QueryResult) -> Option<String> {
        None
    }

    fn available_ops(&self) -> &'static [MaintenanceOp];

    fn maintenance_scope_kind(&self, op: MaintenanceOp) -> OpScopeKind;

    fn build_maintenance_sql(
        &self,
        op: MaintenanceOp,
        scope: &MaintenanceScope,
        database: &str,
    ) -> Result<String, String>;

    fn format_output(&self, _op: MaintenanceOp, result: &QueryResult) -> Vec<String> {
        let line = |row: &Vec<Value>| {
            row.iter().map(Value::to_string).collect::<Vec<_>>().join(" | ")
        };
        result.rows.iter().map(line).collect()
    }

    fn roles_query(&self) -> Option<&'static str> {
        None
    }

    /// The text for an error from a query for users or their rights.
    fn users_error(&self, error: String) -> String {
        error
    }

    /// Optional fallback query for listing roles/users if [`Self::roles_query`] fails.
    fn fallback_roles_query(&self) -> Option<&'static str> {
        None
    }

    fn parse_roles(&self, _result: &QueryResult) -> Vec<ServerRole> {
        Vec::new()
    }

    fn role_grants_query(&self, _role: &ServerRole) -> Option<String> {
        None
    }

    /// Database-aware variant of [`Self::role_grants_query`]; defaults to [`Self::role_grants_query`].
    fn role_grants_query_for_db(&self, role: &ServerRole, _database: &str) -> Option<String> {
        self.role_grants_query(role)
    }

    fn parse_role_grants(&self, result: &QueryResult) -> Vec<String> {
        super::default_parse_role_grants(result)
    }

    fn available_privileges(&self, _scope: GrantScopeKind) -> &'static [Privilege] {
        &[]
    }

    /// Asks the server which user Manta is connected as.
    fn connected_user_query(&self) -> Option<&'static str> {
        None
    }

    /// The user in the reply to [`Self::connected_user_query`], written as [`ServerRole::name`].
    fn parse_connected_user(&self, _result: &QueryResult) -> Option<String> {
        None
    }

    /// Finds out if `role` still exists, where a change would create a missing one.
    fn role_check_query(&self, _role: &ServerRole) -> Option<String> {
        None
    }

    /// Reads the reply to [`Self::role_check_query`].
    fn role_exists(&self, _result: &QueryResult) -> bool {
        true
    }

    /// The nodes of a cluster without the role, if other nodes have it.
    fn role_missing_on(&self, _result: &QueryResult) -> Vec<String> {
        Vec::new()
    }

    /// Whether a grant or revoke can change what [`Self::parse_roles`] returns.
    fn grants_change_roles(&self) -> bool {
        false
    }

    /// What to know about every change that [`Self::build_grant_sql`] makes.
    fn grant_note(&self) -> Option<&'static str> {
        None
    }

    /// Why this change could shut Manta out. `connected_user` is `None` if it is not known.
    fn grant_warning(
        &self,
        _action: GrantAction,
        _role: &ServerRole,
        _connected_user: Option<&str>,
    ) -> Option<String> {
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn build_grant_sql(
        &self,
        _action: GrantAction,
        _role: &ServerRole,
        _scope: GrantScopeKind,
        _database: &str,
        _table: Option<&str>,
        _columns_csv: &str,
        _privileges: &[Privilege],
    ) -> Result<String, String> {
        Err("Users & Roles is not supported for this engine.".into())
    }
}

/// Resolves the [`DashboardDialect`] implementation or explicit gap state for `engine`.
pub fn dashboard_dialect(engine: EngineKind) -> DialectSupport<dyn DashboardDialect> {
    match engine {
        EngineKind::Postgres => DialectSupport::Supported(&POSTGRES_DASHBOARD),
        EngineKind::MySql => DialectSupport::Supported(&MYSQL_DASHBOARD),
        EngineKind::MariaDb => DialectSupport::Supported(&MARIADB_DASHBOARD),
        EngineKind::Sqlite => DialectSupport::Supported(&SQLITE_DASHBOARD),
        EngineKind::DuckDb => DialectSupport::Supported(&DUCKDB_DASHBOARD),
        EngineKind::MsSql => DialectSupport::Todo("MSSQL server dashboard and maintenance"),
        EngineKind::ClickHouse => DialectSupport::Supported(&CLICKHOUSE_DASHBOARD),
        EngineKind::Redshift => DialectSupport::Supported(&REDSHIFT_DASHBOARD),
        EngineKind::Doris => DialectSupport::Supported(&DORIS_DASHBOARD),
        EngineKind::StarRocks => DialectSupport::Supported(&STARROCKS_DASHBOARD),
        EngineKind::QuestDb => DialectSupport::NotApplicable(
            "QuestDB does not expose server session or workload dashboard system tables over PGWire",
        ),
        EngineKind::Trino | EngineKind::Presto => DialectSupport::Supported(&TRINO_DASHBOARD),
        EngineKind::Druid => DialectSupport::Supported(&DRUID_DASHBOARD),
        EngineKind::Pinot => DialectSupport::NotApplicable(
            "Apache Pinot brokers do not expose server session or cluster workload system tables over SQL",
        ),
        EngineKind::Snowflake => DialectSupport::Supported(&SNOWFLAKE_DASHBOARD),
        EngineKind::BigQuery => DialectSupport::Supported(&BIGQUERY_DASHBOARD),
        EngineKind::Databricks => DialectSupport::Supported(&DATABRICKS_DASHBOARD),
        EngineKind::Athena => DialectSupport::NotApplicable(
            "Amazon Athena does not expose SQL system tables for query sessions or cluster metrics",
        ),
        EngineKind::MongoDb => DialectSupport::Supported(&MONGO_DASHBOARD),
        EngineKind::Redis => DialectSupport::Supported(&REDIS_DASHBOARD),
        EngineKind::Valkey => DialectSupport::Supported(&VALKEY_DASHBOARD),
        EngineKind::KeyDb => DialectSupport::Supported(&KEYDB_DASHBOARD),
        EngineKind::Dragonfly => DialectSupport::Supported(&DRAGONFLY_DASHBOARD),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_dialect_three_state_registration_and_feature_parity() {
        let pg = dashboard_dialect(EngineKind::Postgres)
            .as_supported()
            .expect("Postgres dashboard supported");
        assert!(pg.supports_sessions());
        assert!(pg.supports_users_roles());
        assert!(pg.sessions_query().is_some());
        assert!(pg.roles_query().is_some());
        assert!(!pg.available_ops().is_empty());

        let my = dashboard_dialect(EngineKind::MySql)
            .as_supported()
            .expect("MySql dashboard supported");
        assert!(my.supports_sessions());
        assert!(my.supports_users_roles());
        assert!(
            my.optional_status_query()
                .unwrap()
                .contains("performance_schema.global_status")
        );

        let maria = dashboard_dialect(EngineKind::MariaDb)
            .as_supported()
            .expect("MariaDb dashboard supported");
        assert!(maria.supports_sessions());
        assert!(maria.supports_users_roles());
        assert!(
            maria
                .optional_status_query()
                .unwrap()
                .contains("information_schema.GLOBAL_STATUS")
        );

        let sqlite = dashboard_dialect(EngineKind::Sqlite)
            .as_supported()
            .expect("Sqlite dashboard supported");
        assert!(!sqlite.supports_sessions());
        assert!(!sqlite.supports_users_roles());
        assert!(sqlite.sessions_query().is_none());
        assert!(sqlite.roles_query().is_none());
        assert_eq!(
            sqlite.available_ops(),
            &[
                MaintenanceOp::Vacuum,
                MaintenanceOp::Analyze,
                MaintenanceOp::IntegrityCheck
            ]
        );

        let duckdb = dashboard_dialect(EngineKind::DuckDb)
            .as_supported()
            .expect("DuckDb dashboard supported");
        assert!(!duckdb.supports_sessions());
        assert!(!duckdb.supports_users_roles());
        assert!(duckdb.sessions_query().is_none());
        assert!(duckdb.roles_query().is_none());
        assert_eq!(
            duckdb.available_ops(),
            &[
                MaintenanceOp::Checkpoint,
                MaintenanceOp::Vacuum,
                MaintenanceOp::Analyze
            ]
        );

        let clickhouse = dashboard_dialect(EngineKind::ClickHouse)
            .as_supported()
            .expect("ClickHouse dashboard supported");
        assert!(clickhouse.supports_sessions());
        assert!(clickhouse.supports_users_roles());
        assert!(clickhouse.sessions_query().is_some());
        assert!(clickhouse.roles_query().is_some());
        assert_eq!(clickhouse.available_ops(), &[MaintenanceOp::OptimizeTable]);

        let redshift = dashboard_dialect(EngineKind::Redshift)
            .as_supported()
            .expect("Redshift dashboard supported");
        assert!(redshift.supports_sessions());
        assert!(redshift.supports_users_roles());
        assert!(redshift.sessions_query().is_some());
        assert!(redshift.roles_query().is_some());
        assert_eq!(
            redshift.available_ops(),
            &[MaintenanceOp::Vacuum, MaintenanceOp::Analyze]
        );

        for engine in [EngineKind::Doris, EngineKind::StarRocks] {
            let olap = dashboard_dialect(engine)
                .as_supported()
                .unwrap_or_else(|| panic!("{engine:?} dashboard supported"));
            assert!(olap.supports_sessions());
            assert!(olap.supports_users_roles());
            assert!(olap.sessions_query().is_some());
            assert!(olap.roles_query().is_some());
            assert_eq!(olap.available_ops(), &[MaintenanceOp::Analyze]);
        }

        assert!(
            matches!(
                dashboard_dialect(EngineKind::QuestDb),
                DialectSupport::NotApplicable(_)
            ),
            "QuestDb dashboard should be NotApplicable"
        );

        for engine in [EngineKind::Trino, EngineKind::Presto] {
            let trino = dashboard_dialect(engine)
                .as_supported()
                .unwrap_or_else(|| panic!("{engine:?} dashboard supported"));
            assert!(trino.supports_sessions());
            assert!(!trino.supports_users_roles());
            assert!(trino.sessions_query().is_some());
            assert!(trino.metrics_query().is_some());
            assert!(trino.available_ops().is_empty());
        }

        let druid = dashboard_dialect(EngineKind::Druid)
            .as_supported()
            .expect("Druid dashboard supported");
        assert!(druid.supports_sessions());
        assert!(!druid.supports_users_roles());
        assert!(druid.sessions_query().is_some());
        assert!(druid.metrics_query().is_some());
        assert!(druid.available_ops().is_empty());

        assert!(
            matches!(
                dashboard_dialect(EngineKind::Pinot),
                DialectSupport::NotApplicable(_)
            ),
            "Pinot dashboard should be NotApplicable"
        );

        let snowflake = dashboard_dialect(EngineKind::Snowflake)
            .as_supported()
            .expect("Snowflake dashboard supported");
        assert!(snowflake.supports_sessions());
        assert!(!snowflake.supports_users_roles());
        assert!(snowflake.available_ops().is_empty());

        let bigquery = dashboard_dialect(EngineKind::BigQuery)
            .as_supported()
            .expect("BigQuery dashboard supported");
        assert!(bigquery.supports_sessions());
        assert!(!bigquery.supports_users_roles());
        assert!(bigquery.available_ops().is_empty());

        let databricks = dashboard_dialect(EngineKind::Databricks)
            .as_supported()
            .expect("Databricks dashboard supported");
        assert!(databricks.supports_sessions());
        assert!(!databricks.supports_users_roles());
        assert!(databricks.available_ops().is_empty());

        assert!(
            matches!(
                dashboard_dialect(EngineKind::Athena),
                DialectSupport::NotApplicable(_)
            ),
            "Athena dashboard should be NotApplicable"
        );

        let mongo = dashboard_dialect(EngineKind::MongoDb)
            .as_supported()
            .expect("MongoDb dashboard supported");
        assert!(mongo.supports_sessions());
        assert!(mongo.supports_users_roles());
        assert!(mongo.sessions_query().is_some());
        assert!(mongo.metrics_query().is_some());
        assert!(mongo.optional_status_query().is_some());
        assert!(mongo.roles_query().is_some());
        assert!(mongo.fallback_roles_query().is_some());
        assert_eq!(
            mongo.available_ops(),
            &[
                MaintenanceOp::MongoValidate,
                MaintenanceOp::MongoCollStats,
                MaintenanceOp::MongoCompact,
            ]
        );

        let redis = dashboard_dialect(EngineKind::Redis)
            .as_supported()
            .expect("Redis dashboard supported");
        assert!(redis.supports_sessions());
        assert!(redis.supports_users_roles());
        assert!(redis.sessions_query().is_some());
        assert!(redis.metrics_query().is_some());
        assert!(redis.roles_query().is_some());
        assert_eq!(
            redis.available_ops(),
            &[
                MaintenanceOp::RedisSlowLog,
                MaintenanceOp::RedisMemoryDoctor,
                MaintenanceOp::RedisSlowLogReset,
                MaintenanceOp::RedisBgSave,
                MaintenanceOp::RedisRewriteAof,
            ]
        );

        assert!(
            matches!(dashboard_dialect(EngineKind::MsSql), DialectSupport::Todo(_)),
            "MsSql should be Todo"
        );

        for &engine in EngineKind::ALL {
            let features = engine.spec().features;
            let support = dashboard_dialect(engine);
            assert_eq!(
                support.is_supported(),
                features.supports_sessions || features.supports_maintenance,
                "{engine:?} dashboard support mismatch"
            );
            assert_eq!(
                support.as_supported().is_some_and(|d| d.supports_sessions()),
                features.supports_sessions,
                "{engine:?} sessions mismatch"
            );
            assert_eq!(
                support
                    .as_supported()
                    .is_some_and(|d| d.supports_users_roles()),
                features.supports_users_roles,
                "{engine:?} users_roles mismatch"
            );
            assert_eq!(
                support
                    .as_supported()
                    .is_some_and(|d| !d.available_ops().is_empty()),
                features.supports_maintenance,
                "{engine:?} maintenance mismatch"
            );
        }
    }

    #[test]
    fn todo_engines_and_mariadb_shared_dashboard_behave_safely() {
        for engine in [
            EngineKind::MsSql,
            EngineKind::QuestDb,
            EngineKind::Pinot,
            EngineKind::Athena,
        ] {
            assert!(!crate::server_dashboard::supports_sessions(engine));
            assert!(!crate::server_dashboard::supports_users_roles(engine));
            assert!(crate::server_dashboard::available_ops(engine).is_empty());
            assert!(crate::server_dashboard::sessions_query(engine).is_none());
            assert!(
                crate::server_dashboard::build_maintenance_sql(
                    engine,
                    MaintenanceOp::Vacuum,
                    &MaintenanceScope::Database,
                    "db"
                )
                .is_err()
            );
        }

        let maria = dashboard_dialect(EngineKind::MariaDb).as_supported().unwrap();
        let role = ServerRole {
            name: "app".into(),
            host: Some("localhost".into()),
            can_login: true,
            is_superuser: false,
            can_create_db: false,
            can_create_role: false,
            connection_limit: None,
            missing_on: 0,
        };
        assert_eq!(
            maria
                .build_grant_sql(
                    GrantAction::Grant,
                    &role,
                    GrantScopeKind::Database,
                    "shop",
                    None,
                    "",
                    &[Privilege::Select],
                )
                .unwrap(),
            "GRANT SELECT ON `shop`.* TO 'app'@'localhost';"
        );
    }
}
