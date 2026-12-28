use manta_app::form::{
    ConnectionForm, FormKind, PROFILES, default_port, engine_label, filter_profiles, form_kind,
    is_file_engine, profile,
};
use manta_core::connection::EngineKind;
use manta_core::engine_spec::ConnectionFormKind;

fn engines(profiles: Vec<&manta_app::form::EngineProfile>) -> Vec<EngineKind> {
    profiles.into_iter().map(|p| p.engine).collect()
}

#[test]
fn profiles_list_only_engines_with_drivers() {
    let listed: Vec<EngineKind> = PROFILES.iter().map(|p| p.engine).collect();
    assert_eq!(PROFILES.len(), EngineKind::ALL.len());
    assert_eq!(listed, EngineKind::ALL);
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
            EngineKind::Redshift,
            EngineKind::Doris,
            EngineKind::StarRocks,
            EngineKind::QuestDb,
            EngineKind::Trino,
            EngineKind::Presto,
            EngineKind::Druid,
            EngineKind::Pinot,
            EngineKind::Snowflake,
            EngineKind::BigQuery,
            EngineKind::Databricks,
            EngineKind::Athena,
            EngineKind::MongoDb,
            EngineKind::Redis,
            EngineKind::Valkey,
            EngineKind::KeyDb,
            EngineKind::Dragonfly,
        ]
    );
    for &engine in EngineKind::ALL {
        let spec = engine.spec();
        assert_eq!(engine_label(engine), spec.label);
        assert_eq!(default_port(engine), spec.default_port);
        assert_eq!(
            is_file_engine(engine),
            spec.form_kind == ConnectionFormKind::File
        );
        let p = profile(engine).expect("profile exists for every EngineKind::ALL");
        assert_eq!(p.aliases, spec.aliases);
    }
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
            EngineKind::Databricks,
        ]
    );
    assert_eq!(filter_profiles("  ").len(), 24);
    assert_eq!(engines(filter_profiles("duck")), [EngineKind::DuckDb]);
    assert_eq!(engines(filter_profiles("ch")), [EngineKind::ClickHouse]);
    assert_eq!(engines(filter_profiles("redshift")), [EngineKind::Redshift]);
    assert_eq!(engines(filter_profiles("doris")), [EngineKind::Doris]);
    assert_eq!(engines(filter_profiles("starrocks")), [EngineKind::StarRocks]);
    assert_eq!(engines(filter_profiles("quest")), [EngineKind::QuestDb]);
    assert_eq!(engines(filter_profiles("trino")), [EngineKind::Trino]);
    assert_eq!(engines(filter_profiles("presto")), [EngineKind::Presto]);
    assert_eq!(engines(filter_profiles("druid")), [EngineKind::Druid]);
    assert_eq!(engines(filter_profiles("pinot")), [EngineKind::Pinot]);
    assert_eq!(engines(filter_profiles("snowflake")), [EngineKind::Snowflake]);
    assert_eq!(engines(filter_profiles("bigquery")), [EngineKind::BigQuery]);
    assert_eq!(engines(filter_profiles("databricks")), [EngineKind::Databricks]);
    assert_eq!(engines(filter_profiles("athena")), [EngineKind::Athena]);
    assert_eq!(engines(filter_profiles("redis")), [EngineKind::Redis]);
    assert_eq!(engines(filter_profiles("keydb")), [EngineKind::KeyDb]);
    assert_eq!(engines(filter_profiles("dragonfly")), [EngineKind::Dragonfly]);
    assert_eq!(engines(filter_profiles("mongo")), [EngineKind::MongoDb]);
    assert!(filter_profiles("oracle").is_empty());
}

#[test]
fn valkey_alias_finds_valkey_not_redis() {
    assert_eq!(engines(filter_profiles("valkey")), [EngineKind::Valkey]);
}

#[test]
fn form_kind_per_engine() {
    assert_eq!(form_kind(EngineKind::Sqlite), FormKind::File);
    assert_eq!(form_kind(EngineKind::DuckDb), FormKind::File);
    assert_eq!(form_kind(EngineKind::Postgres), FormKind::Server);
    assert_eq!(form_kind(EngineKind::MsSql), FormKind::Server);
    assert_eq!(form_kind(EngineKind::Redis), FormKind::Server);
    assert_eq!(form_kind(EngineKind::Snowflake), FormKind::Cloud);
    assert_eq!(form_kind(EngineKind::BigQuery), FormKind::Cloud);
    assert_eq!(form_kind(EngineKind::Databricks), FormKind::Cloud);
    assert_eq!(form_kind(EngineKind::Athena), FormKind::Cloud);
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
