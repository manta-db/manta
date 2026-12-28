use crate::trf;
use super::dialect::DashboardDialect;
use super::{MaintenanceOp, MaintenanceScope, OpScopeKind};

pub struct SqliteDashboard;

pub(crate) static SQLITE_DASHBOARD: SqliteDashboard = SqliteDashboard;

const SQLITE_OPS: &[MaintenanceOp] = &[
    MaintenanceOp::Vacuum,
    MaintenanceOp::Analyze,
    MaintenanceOp::IntegrityCheck,
];

impl DashboardDialect for SqliteDashboard {
    fn available_ops(&self) -> &'static [MaintenanceOp] {
        SQLITE_OPS
    }

    fn maintenance_scope_kind(&self, _op: MaintenanceOp) -> OpScopeKind {
        OpScopeKind::DatabaseOnly
    }

    fn build_maintenance_sql(
        &self,
        op: MaintenanceOp,
        _scope: &MaintenanceScope,
        _database: &str,
    ) -> Result<String, String> {
        match op {
            MaintenanceOp::Vacuum => Ok("VACUUM;".into()),
            MaintenanceOp::Analyze => Ok("ANALYZE;".into()),
            MaintenanceOp::IntegrityCheck => Ok("PRAGMA integrity_check;".into()),
            MaintenanceOp::VacuumAnalyze
            | MaintenanceOp::Reindex
            | MaintenanceOp::OptimizeTable
            | MaintenanceOp::CheckTable
            | MaintenanceOp::Checkpoint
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
