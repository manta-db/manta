use manta_app::table_ops::{TableOpKind, TableOpState};
use manta_core::connection::{EngineKind, EnvTag, WorktreeKey};

fn key() -> WorktreeKey {
    WorktreeKey::new("conn-1", "app_db")
}

fn existing_pg() -> Vec<String> {
    vec![
        "orders".to_string(),
        "users".to_string(),
        "audit.archive".to_string(),
        "public.invoices_old".to_string(),
    ]
}

fn existing_simple() -> Vec<String> {
    vec!["orders".to_string(), "users".to_string()]
}

#[test]
fn prod_drop_and_truncate_require_exact_bare_name_confirmation() {
    for kind in [TableOpKind::Drop, TableOpKind::Truncate] {
        let state = TableOpState::new(
            kind,
            EngineKind::Postgres,
            EnvTag::Prod,
            key(),
            "public.orders",
            existing_pg(),
        );
        assert_eq!(state.bare_name(), "orders");
        assert!(state.requires_name_confirm());
        assert!(!state.can_confirm(""));
        assert!(!state.can_confirm("   "));
        assert!(!state.can_confirm("wrong"));
        assert!(!state.can_confirm("ORDERS"));
        assert!(!state.can_confirm("public.orders"));
        assert!(state.validation_error("").is_some());
        assert!(state.validation_error("wrong").is_some());

        assert!(state.can_confirm("orders"));
        assert!(state.can_confirm(" orders "));
        assert_eq!(state.validation_error(" orders "), None);
    }
}

#[test]
fn non_prod_drop_and_truncate_do_not_require_name_confirmation() {
    for env_tag in [EnvTag::Local, EnvTag::Staging] {
        for kind in [TableOpKind::Drop, TableOpKind::Truncate] {
            let state = TableOpState::new(
                kind,
                EngineKind::Sqlite,
                env_tag,
                key(),
                "orders",
                existing_simple(),
            );
            assert!(!state.requires_name_confirm());
            assert!(state.can_confirm(""));
            assert_eq!(state.validation_error(""), None);
        }
    }
}

#[test]
fn rename_rejects_empty_unchanged_and_duplicate_names_per_dialect() {
    let pg = TableOpState::new(
        TableOpKind::Rename,
        EngineKind::Postgres,
        EnvTag::Prod,
        key(),
        "public.orders",
        existing_pg(),
    );
    assert!(!pg.requires_name_confirm());
    assert!(!pg.can_confirm(""));
    assert!(!pg.can_confirm("   "));
    assert!(pg.validation_error("").is_some());
    assert!(pg.preview_sql("").is_none());
    assert!(pg.preview_sql("   ").is_none());

    assert!(!pg.can_confirm("orders"));
    assert!(!pg.can_confirm(" orders "));
    assert!(pg.validation_error("orders").is_some());

    // Duplicate in same schema (bare or qualified) is rejected, exact case on PG.
    assert!(!pg.can_confirm("users"));
    assert!(pg.validation_error("users").is_some());
    assert!(!pg.can_confirm("invoices_old"));
    assert!(pg.validation_error("invoices_old").is_some());

    // Different casing on PG is allowed; different schema (`audit.archive`) does not collide.
    assert!(pg.can_confirm("Users"));
    assert_eq!(pg.validation_error("Users"), None);
    assert!(pg.can_confirm("archive"));
    assert_eq!(pg.validation_error("archive"), None);
    assert!(pg.can_confirm("invoices"));

    // Case-insensitive duplicates and unchanged check on SQLite, MySQL, MariaDB.
    for engine in [EngineKind::Sqlite, EngineKind::MySql, EngineKind::MariaDb] {
        let state = TableOpState::new(
            TableOpKind::Rename,
            engine,
            EnvTag::Local,
            key(),
            "orders",
            existing_simple(),
        );
        assert!(!state.can_confirm("orders"));
        assert!(!state.can_confirm("ORDERS"));
        assert!(!state.can_confirm("users"));
        assert!(!state.can_confirm("Users"));
        assert!(state.validation_error("Users").is_some());
        assert!(state.can_confirm("invoices"));
        assert_eq!(state.validation_error("invoices"), None);
    }
}

#[test]
fn renamed_object_ref_preserves_pg_schema_prefix() {
    let pg = TableOpState::new(
        TableOpKind::Rename,
        EngineKind::Postgres,
        EnvTag::Local,
        key(),
        "public.orders",
        existing_pg(),
    );
    assert_eq!(pg.renamed_object_ref("invoices"), "public.invoices");
    assert_eq!(pg.renamed_object_ref(" invoices "), "public.invoices");

    let pg_unqualified = TableOpState::new(
        TableOpKind::Rename,
        EngineKind::Postgres,
        EnvTag::Local,
        key(),
        "orders",
        existing_simple(),
    );
    assert_eq!(pg_unqualified.renamed_object_ref("invoices"), "invoices");

    let sqlite = TableOpState::new(
        TableOpKind::Rename,
        EngineKind::Sqlite,
        EnvTag::Local,
        key(),
        "orders",
        existing_simple(),
    );
    assert_eq!(sqlite.renamed_object_ref("invoices"), "invoices");
}

#[test]
fn preview_sql_matches_exact_dialect_without_cascade() {
    let pg_rename = TableOpState::new(
        TableOpKind::Rename,
        EngineKind::Postgres,
        EnvTag::Local,
        key(),
        "public.orders",
        existing_pg(),
    );
    assert_eq!(
        pg_rename.preview_sql("invoices").as_deref(),
        Some("ALTER TABLE \"public\".\"orders\" RENAME TO \"invoices\";")
    );

    for engine in [EngineKind::MySql, EngineKind::MariaDb] {
        let mysql_rename = TableOpState::new(
            TableOpKind::Rename,
            engine,
            EnvTag::Local,
            key(),
            "orders",
            existing_simple(),
        );
        assert_eq!(
            mysql_rename.preview_sql("invoices").as_deref(),
            Some("RENAME TABLE `orders` TO `invoices`;")
        );
    }

    let sqlite_rename = TableOpState::new(
        TableOpKind::Rename,
        EngineKind::Sqlite,
        EnvTag::Local,
        key(),
        "orders",
        existing_simple(),
    );
    assert_eq!(
        sqlite_rename.preview_sql("invoices").as_deref(),
        Some("ALTER TABLE \"orders\" RENAME TO \"invoices\";")
    );

    let sqlite_truncate = TableOpState::new(
        TableOpKind::Truncate,
        EngineKind::Sqlite,
        EnvTag::Prod,
        key(),
        "orders",
        existing_simple(),
    );
    assert_eq!(
        sqlite_truncate.preview_sql("").as_deref(),
        Some("DELETE FROM \"orders\";")
    );

    let pg_truncate = TableOpState::new(
        TableOpKind::Truncate,
        EngineKind::Postgres,
        EnvTag::Prod,
        key(),
        "public.orders",
        existing_pg(),
    );
    let pg_truncate_sql = pg_truncate.preview_sql("").unwrap();
    assert_eq!(pg_truncate_sql, "TRUNCATE TABLE \"public\".\"orders\";");
    assert!(!pg_truncate_sql.to_ascii_uppercase().contains("CASCADE"));

    let mysql_truncate = TableOpState::new(
        TableOpKind::Truncate,
        EngineKind::MySql,
        EnvTag::Local,
        key(),
        "orders",
        existing_simple(),
    );
    assert_eq!(
        mysql_truncate.preview_sql("").as_deref(),
        Some("TRUNCATE TABLE `orders`;")
    );

    let pg_drop = TableOpState::new(
        TableOpKind::Drop,
        EngineKind::Postgres,
        EnvTag::Prod,
        key(),
        "public.orders",
        existing_pg(),
    );
    let pg_drop_sql = pg_drop.preview_sql("").unwrap();
    assert_eq!(pg_drop_sql, "DROP TABLE \"public\".\"orders\";");
    assert!(!pg_drop_sql.to_ascii_uppercase().contains("CASCADE"));

    let mysql_drop = TableOpState::new(
        TableOpKind::Drop,
        EngineKind::MySql,
        EnvTag::Local,
        key(),
        "orders",
        existing_simple(),
    );
    assert_eq!(
        mysql_drop.preview_sql("").as_deref(),
        Some("DROP TABLE `orders`;")
    );

    let sqlite_drop = TableOpState::new(
        TableOpKind::Drop,
        EngineKind::Sqlite,
        EnvTag::Local,
        key(),
        "orders",
        existing_simple(),
    );
    assert_eq!(
        sqlite_drop.preview_sql("").as_deref(),
        Some("DROP TABLE \"orders\";")
    );
}

#[test]
fn document_collection_ops_emit_mql_and_enforce_prod_confirm() {
    let key = WorktreeKey::new("c1", "shop");
    let drop = TableOpState::new(
        TableOpKind::Drop,
        EngineKind::MongoDb,
        EnvTag::Prod,
        key.clone(),
        "orders",
        vec!["orders".into()],
    );
    assert!(drop.requires_name_confirm());
    assert!(!drop.can_confirm(""));
    assert!(!drop.can_confirm("wrong"));
    assert!(drop.can_confirm("orders"));
    assert_eq!(
        drop.preview_sql("").as_deref(),
        Some(r#"db.getCollection("orders").drop()"#)
    );

    let empty = TableOpState::new(
        TableOpKind::Truncate,
        EngineKind::MongoDb,
        EnvTag::Prod,
        key.clone(),
        "orders",
        vec!["orders".into()],
    );
    assert!(empty.requires_name_confirm());
    assert_eq!(
        empty.preview_sql("").as_deref(),
        Some(r#"db.getCollection("orders").deleteMany({})"#)
    );

    let rename = TableOpState::new(
        TableOpKind::Rename,
        EngineKind::MongoDb,
        EnvTag::Local,
        key,
        "orders",
        vec!["orders".into()],
    );
    assert!(!rename.requires_name_confirm());
    assert_eq!(
        rename.preview_sql("orders_v2").as_deref(),
        Some(r#"db.getCollection("orders").renameCollection("orders_v2")"#)
    );
}
