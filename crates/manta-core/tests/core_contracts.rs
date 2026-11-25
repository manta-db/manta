use std::sync::Arc;
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, EnvTag, WorktreeKey};
use manta_core::driver::{DataModel, DriverCapabilities, DriverRegistry};

#[test]
fn connection_config_defaults_to_approval_required_and_flags_prod_auto_approve() {
    let cfg = ConnectionConfig::new("prod-pg", EngineKind::Postgres, EnvTag::Prod);
    assert_eq!(cfg.access_mode, AccessMode::ApprovalRequired);
    assert!(!cfg.requires_prod_auto_approve_warning());

    let mut risky = cfg.clone();
    risky.access_mode = AccessMode::AutoApprove;
    assert!(risky.requires_prod_auto_approve_warning());
}

#[test]
fn engine_kind_maps_to_expected_data_model() {
    assert_eq!(EngineKind::Postgres.data_model(), DataModel::Tabular);
    assert_eq!(EngineKind::Sqlite.data_model(), DataModel::Tabular);
    assert_eq!(EngineKind::MongoDb.data_model(), DataModel::Document);
    assert_eq!(EngineKind::Redis.data_model(), DataModel::KeyValue);
}

#[test]
fn driver_registry_registers_and_resolves_factories_by_engine() {
    let mut reg = DriverRegistry::new();
    assert!(!reg.supports(EngineKind::Sqlite));
    reg.register(
        EngineKind::Sqlite,
        Arc::new(|_| Box::pin(async { Err(manta_core::MantaError::Unsupported("stub".into())) })),
    );
    assert!(reg.supports(EngineKind::Sqlite));
    assert_eq!(WorktreeKey::new("c1", "main").as_slug(), "c1:main");

    let caps = DriverCapabilities::default();
    assert_eq!(caps.data_model, DataModel::Tabular);
}
