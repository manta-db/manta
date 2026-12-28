use std::collections::{HashMap, HashSet};

use manta_app::backup::{backup_dialect, interactive_cli_dialect};
use manta_app::connection_url::{connection_url, parse_connection_url, parse_for_engine};
use manta_app::ddl::ddl_dialect;
use manta_app::explain::explain_dialect;
use manta_app::form::{self, ConnectionForm, FormKind, PROFILES, form_kind};
use manta_app::server_dashboard::dashboard_dialect;
use manta_app::transfer::type_mapper;
use manta_app::ui::brand::{BrandIcon, brand_fallback, engine_icon};
use manta_core::classifier::{QueryClassifier, StatementKind};
use manta_core::connection::{AccessMode, EngineKind};
use manta_core::engine_spec::{ClassifierKind, ConnectionFormKind, ReleaseStatus};
use manta_core::skill::render_skill;
use manta_drivers::sql_util::quote_ident;

#[test]
fn engine_kind_all_covers_every_variant() {
    let mut seen = HashSet::new();
    let mut counts = [0usize; 24];

    for &engine in EngineKind::ALL {
        let slot = match engine {
            EngineKind::Sqlite => 0,
            EngineKind::Postgres => 1,
            EngineKind::MySql => 2,
            EngineKind::MariaDb => 3,
            EngineKind::MsSql => 4,
            EngineKind::DuckDb => 5,
            EngineKind::ClickHouse => 6,
            EngineKind::Redshift => 7,
            EngineKind::Doris => 8,
            EngineKind::StarRocks => 9,
            EngineKind::QuestDb => 10,
            EngineKind::Trino => 11,
            EngineKind::Presto => 12,
            EngineKind::Druid => 13,
            EngineKind::Pinot => 14,
            EngineKind::Snowflake => 15,
            EngineKind::BigQuery => 16,
            EngineKind::Databricks => 17,
            EngineKind::Athena => 18,
            EngineKind::MongoDb => 19,
            EngineKind::Redis => 20,
            EngineKind::Valkey => 21,
            EngineKind::KeyDb => 22,
            EngineKind::Dragonfly => 23,
        };
        counts[slot] += 1;
        assert!(
            seen.insert(engine),
            "duplicate engine {engine:?} in EngineKind::ALL"
        );
    }

    assert_eq!(seen.len(), counts.len());
    assert_eq!(EngineKind::ALL.len(), counts.len());
    assert!(
        counts.iter().all(|&c| c == 1),
        "every EngineKind variant must appear in EngineKind::ALL exactly once: {counts:?}"
    );
}

#[test]
fn spec_features_match_domain_dialect_resolvers() {
    for &engine in EngineKind::ALL {
        match engine {
            EngineKind::Sqlite
            | EngineKind::Postgres
            | EngineKind::MySql
            | EngineKind::MariaDb
            | EngineKind::MsSql
            | EngineKind::DuckDb
            | EngineKind::ClickHouse
            | EngineKind::Redshift
            | EngineKind::Doris
            | EngineKind::StarRocks
            | EngineKind::QuestDb
            | EngineKind::Trino
            | EngineKind::Presto
            | EngineKind::Druid
            | EngineKind::Pinot
            | EngineKind::Snowflake
            | EngineKind::BigQuery
            | EngineKind::Databricks
            | EngineKind::Athena
            | EngineKind::MongoDb
            | EngineKind::Redis
            | EngineKind::Valkey
            | EngineKind::KeyDb
            | EngineKind::Dragonfly => {}
        }

        let spec = engine.spec();
        let features = spec.features;
        if let ConnectionFormKind::Cloud(cloud) = spec.form_kind {
            assert_eq!(
                cloud.supports_tunnel, features.supports_ssh_tunnel,
                "{engine:?} cloud.supports_tunnel drift"
            );
        }

        let explain = explain_dialect(engine);
        assert_eq!(
            features.supports_explain,
            explain.is_supported(),
            "{engine:?} supports_explain drift"
        );
        assert_eq!(
            features.supports_explain_analyze,
            explain.as_supported().is_some_and(|d| d.supports_analyze()),
            "{engine:?} supports_explain_analyze drift"
        );

        let dashboard = dashboard_dialect(engine);
        assert_eq!(
            features.supports_sessions || features.supports_maintenance,
            dashboard.is_supported(),
            "{engine:?} dashboard support drift"
        );
        assert_eq!(
            features.supports_sessions,
            dashboard
                .as_supported()
                .is_some_and(|d| d.supports_sessions()),
            "{engine:?} supports_sessions drift"
        );
        assert_eq!(
            features.supports_users_roles,
            dashboard
                .as_supported()
                .is_some_and(|d| d.supports_users_roles()),
            "{engine:?} supports_users_roles drift"
        );
        assert_eq!(
            features.supports_maintenance,
            dashboard
                .as_supported()
                .is_some_and(|d| !d.available_ops().is_empty()),
            "{engine:?} supports_maintenance drift"
        );

        let backup = backup_dialect(engine);
        assert_eq!(
            features.supports_backup_restore,
            backup.is_supported(),
            "{engine:?} supports_backup_restore drift"
        );
        if let Some(backup) = backup.as_supported() {
            assert_eq!(
                backup.strategy().is_built_in(),
                backup.backup_tool().is_none(),
                "{engine:?} backup tool drift"
            );
            let format = backup.default_backup_format();
            assert!(
                backup.supported_backup_formats().contains(&format),
                "{engine:?} cannot write its default format {format:?}"
            );
        }

        let cli = interactive_cli_dialect(engine);
        assert_eq!(
            features.supports_interactive_cli,
            cli.is_supported(),
            "{engine:?} supports_interactive_cli drift"
        );

        let ddl = ddl_dialect(engine);
        assert_eq!(
            features.supports_ddl_editor,
            ddl.is_supported(),
            "{engine:?} supports_ddl_editor drift"
        );
        assert_eq!(
            features.supports_schema_sync,
            ddl.is_supported() && spec.sql.and_then(|s| s.ddl_sync_group).is_some(),
            "{engine:?} supports_schema_sync drift"
        );
        assert_eq!(
            ddl.as_supported().and_then(|d| d.sync_group()),
            spec.sql.and_then(|s| s.ddl_sync_group),
            "{engine:?} ddl_sync_group drift"
        );

        let mapper = type_mapper(engine);
        assert_eq!(
            features.supports_transfer,
            mapper.is_supported(),
            "{engine:?} supports_transfer drift"
        );
    }
}

#[test]
fn release_complete_engines_have_zero_todo_dialects() {
    for expected_complete in [
        EngineKind::Postgres,
        EngineKind::MySql,
        EngineKind::MariaDb,
        EngineKind::Sqlite,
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
    ] {
        assert_eq!(
            expected_complete.spec().release_status,
            ReleaseStatus::ReleaseComplete,
            "{expected_complete:?} must remain ReleaseComplete"
        );
    }

    for &engine in EngineKind::ALL {
        match engine {
            EngineKind::Sqlite
            | EngineKind::Postgres
            | EngineKind::MySql
            | EngineKind::MariaDb
            | EngineKind::MsSql
            | EngineKind::DuckDb
            | EngineKind::ClickHouse
            | EngineKind::Redshift
            | EngineKind::Doris
            | EngineKind::StarRocks
            | EngineKind::QuestDb
            | EngineKind::Trino
            | EngineKind::Presto
            | EngineKind::Druid
            | EngineKind::Pinot
            | EngineKind::Snowflake
            | EngineKind::BigQuery
            | EngineKind::Databricks
            | EngineKind::Athena
            | EngineKind::MongoDb
            | EngineKind::Redis
            | EngineKind::Valkey
            | EngineKind::KeyDb
            | EngineKind::Dragonfly => {}
        }

        if engine.spec().release_status != ReleaseStatus::ReleaseComplete {
            continue;
        }

        assert!(
            !explain_dialect(engine).is_todo(),
            "{engine:?} is ReleaseComplete but explain_dialect is Todo"
        );
        assert!(
            !dashboard_dialect(engine).is_todo(),
            "{engine:?} is ReleaseComplete but dashboard_dialect is Todo"
        );
        assert!(
            !backup_dialect(engine).is_todo(),
            "{engine:?} is ReleaseComplete but backup_dialect is Todo"
        );
        assert!(
            !interactive_cli_dialect(engine).is_todo(),
            "{engine:?} is ReleaseComplete but interactive_cli_dialect is Todo"
        );
        assert!(
            !ddl_dialect(engine).is_todo(),
            "{engine:?} is ReleaseComplete but ddl_dialect is Todo"
        );
        assert!(
            !type_mapper(engine).is_todo(),
            "{engine:?} is ReleaseComplete but type_mapper is Todo"
        );
    }
}

#[test]
fn every_engine_has_brand_form_skill_url_and_safe_classifier() {
    assert_eq!(
        PROFILES.len(),
        EngineKind::ALL.len(),
        "form::PROFILES length must match EngineKind::ALL"
    );

    let mut seen_schemes: HashMap<&str, EngineKind> = HashMap::new();

    for &engine in EngineKind::ALL {
        match engine {
            EngineKind::Sqlite
            | EngineKind::Postgres
            | EngineKind::MySql
            | EngineKind::MariaDb
            | EngineKind::MsSql
            | EngineKind::DuckDb
            | EngineKind::ClickHouse
            | EngineKind::Redshift
            | EngineKind::Doris
            | EngineKind::StarRocks
            | EngineKind::QuestDb
            | EngineKind::Trino
            | EngineKind::Presto
            | EngineKind::Druid
            | EngineKind::Pinot
            | EngineKind::Snowflake
            | EngineKind::BigQuery
            | EngineKind::Databricks
            | EngineKind::Athena
            | EngineKind::MongoDb
            | EngineKind::Redis
            | EngineKind::Valkey
            | EngineKind::KeyDb
            | EngineKind::Dragonfly => {}
        }

        let spec = engine.spec();
        assert_eq!(spec.kind, engine);
        assert!(!spec.label.is_empty(), "{engine:?} has empty label");
        assert!(
            !spec.short_badge.is_empty(),
            "{engine:?} has empty short_badge"
        );
        assert!(!spec.aliases.is_empty(), "{engine:?} has empty aliases");
        assert_eq!(
            spec.sql.is_some(),
            spec.classifier == ClassifierKind::Sql,
            "{engine:?} sql/classifier mismatch"
        );

        let profile = form::profile(engine).unwrap_or_else(|| {
            panic!("{engine:?} missing from form::PROFILES");
        });
        assert_eq!(profile.engine, engine);

        match brand_fallback(engine) {
            BrandIcon::Letters { text, .. } => {
                assert!(!text.is_empty(), "{engine:?} empty brand_fallback letters");
            }
            other => panic!("{engine:?} brand_fallback must be Letters, got {other:?}"),
        }
        match engine_icon(engine) {
            BrandIcon::Mono { path, .. } | BrandIcon::Picture { path, .. } => {
                assert!(!path.is_empty(), "{engine:?} empty engine_icon path");
            }
            BrandIcon::Letters { text, .. } => {
                assert!(!text.is_empty(), "{engine:?} empty engine_icon letters");
            }
        }

        let db = spec.implicit_default_database.unwrap_or("app");
        let skill = render_skill(engine, db, AccessMode::ApprovalRequired);
        assert!(!skill.is_empty(), "{engine:?} empty skill output");
        assert!(
            skill.contains(&format!("- Engine: `{}`", spec.label)),
            "{engine:?} skill missing engine name"
        );
        assert!(
            skill.contains("## Engine dialect notes"),
            "{engine:?} skill missing dialect notes section"
        );

        assert!(
            !spec.url_schemes.is_empty(),
            "{engine:?} has empty url_schemes"
        );
        for &scheme in spec.url_schemes {
            assert!(!scheme.is_empty(), "{engine:?} has blank url scheme");
            if let Some(prev) = seen_schemes.insert(scheme, engine) {
                panic!("url scheme {scheme:?} collides between {prev:?} and {engine:?}");
            }
            let sample_url = match spec.form_kind {
                ConnectionFormKind::File => format!("{scheme}:///tmp/test.db"),
                ConnectionFormKind::Server | ConnectionFormKind::Cloud(_) => {
                    format!("{scheme}://db.internal/app")
                }
            };
            let parsed = parse_connection_url(&sample_url).unwrap_or_else(|e| {
                panic!("{engine:?} scheme {scheme:?} failed parse_connection_url({sample_url:?}): {e}")
            });
            assert_eq!(
                parsed.engine, engine,
                "{engine:?} scheme {scheme:?} resolved to {:?}",
                parsed.engine
            );
        }

        let mut form = ConnectionForm::new(engine);
        form.host = "db.internal".into();
        form.database = "app".into();
        form.file_path = "/tmp/test.db".into();
        if form_kind(engine) == FormKind::Server {
            let built = connection_url(&form).expect("server engine builds connection URL");
            let reparsed = parse_for_engine(&built, engine)
                .unwrap_or_else(|e| panic!("{engine:?} failed parse_for_engine({built:?}): {e}"));
            assert_eq!(reparsed.engine, engine);
        } else {
            assert_eq!(connection_url(&form), None);
        }

        let quoted = quote_ident(engine, "users");
        assert!(
            quoted.contains("users"),
            "{engine:?} quote_ident('users') = {quoted:?}"
        );

        match spec.classifier {
            ClassifierKind::Sql => {
                assert_eq!(
                    QueryClassifier::classify(engine, "SELECT 1").kind,
                    StatementKind::Read,
                    "{engine:?} failed SELECT 1 Read classification"
                );
            }
            ClassifierKind::MongoMql => {
                assert_eq!(
                    QueryClassifier::classify(engine, "db.users.find({})").kind,
                    StatementKind::Read,
                    "{engine:?} failed MQL find Read classification"
                );
            }
            ClassifierKind::RedisCli => {
                assert_eq!(
                    QueryClassifier::classify(engine, "PING").kind,
                    StatementKind::Read,
                    "{engine:?} failed Redis PING Read classification"
                );
            }
        }
        assert_eq!(
            QueryClassifier::classify(engine, "").kind,
            StatementKind::Unknown,
            "{engine:?} empty input must classify as Unknown"
        );
    }
}
