use crate::trf;
use manta_core::connection::EngineKind;

use super::dialect::DashboardDialect;
use super::{MaintenanceOp, MaintenanceScope, OpScopeKind, resolve_table_ref};

pub struct DuckDbDashboard;

pub(crate) static DUCKDB_DASHBOARD: DuckDbDashboard = DuckDbDashboard;

const DUCKDB_OPS: &[MaintenanceOp] = &[
    MaintenanceOp::Checkpoint,
    MaintenanceOp::Vacuum,
    MaintenanceOp::Analyze,
];

impl DashboardDialect for DuckDbDashboard {
    fn available_ops(&self) -> &'static [MaintenanceOp] {
        DUCKDB_OPS
    }

    fn maintenance_scope_kind(&self, op: MaintenanceOp) -> OpScopeKind {
        match op {
            MaintenanceOp::Vacuum | MaintenanceOp::Analyze => OpScopeKind::DatabaseOrTable,
            MaintenanceOp::Checkpoint
            | MaintenanceOp::VacuumAnalyze
            | MaintenanceOp::Reindex
            | MaintenanceOp::OptimizeTable
            | MaintenanceOp::CheckTable
            | MaintenanceOp::IntegrityCheck
            | MaintenanceOp::MongoValidate
            | MaintenanceOp::MongoCollStats
            | MaintenanceOp::MongoCompact
            | MaintenanceOp::RedisSlowLog
            | MaintenanceOp::RedisMemoryDoctor
            | MaintenanceOp::RedisSlowLogReset
            | MaintenanceOp::RedisBgSave
            | MaintenanceOp::RedisRewriteAof => OpScopeKind::DatabaseOnly,
        }
    }

    fn build_maintenance_sql(
        &self,
        op: MaintenanceOp,
        scope: &MaintenanceScope,
        _database: &str,
    ) -> Result<String, String> {
        let table_ref = resolve_table_ref(EngineKind::DuckDb, scope);
        match op {
            MaintenanceOp::Checkpoint => Ok("CHECKPOINT;".into()),
            MaintenanceOp::Vacuum => Ok(match table_ref {
                Some(t) => format!("VACUUM {t};"),
                None => "VACUUM;".into(),
            }),
            MaintenanceOp::Analyze => Ok(match table_ref {
                Some(t) => format!("ANALYZE {t};"),
                None => "ANALYZE;".into(),
            }),
            MaintenanceOp::VacuumAnalyze
            | MaintenanceOp::Reindex
            | MaintenanceOp::OptimizeTable
            | MaintenanceOp::CheckTable
            | MaintenanceOp::IntegrityCheck
            | MaintenanceOp::MongoValidate
            | MaintenanceOp::MongoCollStats
            | MaintenanceOp::MongoCompact
            | MaintenanceOp::RedisSlowLog
            | MaintenanceOp::RedisMemoryDoctor
            | MaintenanceOp::RedisSlowLogReset
            | MaintenanceOp::RedisBgSave
            | MaintenanceOp::RedisRewriteAof => {
                Err(trf!("{operation} is not supported on this engine.", operation = op.label()))
            }
        }
    }
}
