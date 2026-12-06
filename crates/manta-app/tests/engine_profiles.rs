use manta_app::form::{ConnectionForm, FormKind, PROFILES, filter_profiles, form_kind};
use manta_core::connection::EngineKind;

fn engines(profiles: Vec<&manta_app::form::EngineProfile>) -> Vec<EngineKind> {
    profiles.into_iter().map(|p| p.engine).collect()
}

#[test]
fn profiles_list_only_engines_with_drivers() {
    let listed: Vec<EngineKind> = PROFILES.iter().map(|p| p.engine).collect();
    assert_eq!(
        listed,
        [
            EngineKind::Sqlite,
            EngineKind::Postgres,
            EngineKind::MySql,
            EngineKind::MariaDb,
            EngineKind::MsSql,
            EngineKind::DuckDb,
            EngineKind::ClickHouse,
            EngineKind::MongoDb,
            EngineKind::Redis,
        ]
    );
}

#[test]
fn filter_matches_label_and_alias() {
    assert_eq!(engines(filter_profiles("pg")), [EngineKind::Postgres]);
    assert_eq!(engines(filter_profiles("POST")), [EngineKind::Postgres]);
    assert_eq!(engines(filter_profiles("maria")), [EngineKind::MariaDb]);
    assert_eq!(
        engines(filter_profiles("sql")),
        [
            EngineKind::Sqlite,
            EngineKind::Postgres,
            EngineKind::MySql,
            EngineKind::MsSql,
        ]
    );
    assert_eq!(filter_profiles("  ").len(), 9);
    assert_eq!(engines(filter_profiles("duck")), [EngineKind::DuckDb]);
    assert_eq!(engines(filter_profiles("ch")), [EngineKind::ClickHouse]);
    assert_eq!(engines(filter_profiles("redis")), [EngineKind::Redis]);
    assert_eq!(engines(filter_profiles("mongo")), [EngineKind::MongoDb]);
    assert!(filter_profiles("oracle").is_empty());
}

#[test]
fn form_kind_per_engine() {
    assert_eq!(form_kind(EngineKind::Sqlite), FormKind::File);
    assert_eq!(form_kind(EngineKind::DuckDb), FormKind::File);
    assert_eq!(form_kind(EngineKind::Postgres), FormKind::Server);
    assert_eq!(form_kind(EngineKind::MsSql), FormKind::Server);
    assert_eq!(form_kind(EngineKind::Redis), FormKind::Server);
}

#[test]
fn switch_engine_moves_default_port_only() {
    let mut form = ConnectionForm::new(EngineKind::Sqlite);
    assert_eq!(form.port, "");
    form.switch_engine(EngineKind::Postgres);
    assert_eq!(form.engine, EngineKind::Postgres);
    assert_eq!(form.port, "5432");
    form.switch_engine(EngineKind::MySql);
    assert_eq!(form.port, "3306");
    form.port = "6543".into();
    form.switch_engine(EngineKind::Postgres);
    assert_eq!(form.port, "6543");
}
