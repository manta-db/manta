use manta_app::connection_url::{UrlError, UrlFill, parse_connection_url};
use manta_app::form::ConnectionForm;
use manta_core::connection::EngineKind;

fn ok(text: &str) -> UrlFill {
    match parse_connection_url(text) {
        Ok(fill) => fill,
        Err(e) => panic!("{text}: {e}"),
    }
}

fn err(text: &str) -> UrlError {
    match parse_connection_url(text) {
        Ok(_) => panic!("{text} parsed"),
        Err(e) => e,
    }
}

#[test]
fn postgres_url_fills_all() {
    let f = ok("postgres://harry:pw@db.internal:6543/analytics?sslmode=require");
    assert_eq!(f.engine, EngineKind::Postgres);
    assert_eq!(f.host.as_deref(), Some("db.internal"));
    assert_eq!(f.port, Some(6543));
    assert_eq!(f.username.as_deref(), Some("harry"));
    assert_eq!(f.password.as_deref(), Some("pw"));
    assert_eq!(f.database.as_deref(), Some("analytics"));
    assert!(f.tls);
}

#[test]
fn schemes_map_to_engines() {
    assert_eq!(ok("postgresql://h").engine, EngineKind::Postgres);
    assert_eq!(ok("mysql://h").engine, EngineKind::MySql);
    assert_eq!(ok("mariadb://h").engine, EngineKind::MariaDb);
    assert_eq!(ok("mssql://h").engine, EngineKind::MsSql);
    assert_eq!(ok("clickhouse://h").engine, EngineKind::ClickHouse);
    assert!(ok("clickhouses://h").tls);
    assert_eq!(ok("redshift://h/dev").engine, EngineKind::Redshift);
    assert!(ok("redshifts://h/dev").tls);
    assert_eq!(ok("doris://h/db").engine, EngineKind::Doris);
    assert_eq!(ok("starrocks://h/db").engine, EngineKind::StarRocks);
    assert_eq!(ok("questdb://h/qdb").engine, EngineKind::QuestDb);
    assert_eq!(ok("trino://h/hive").engine, EngineKind::Trino);
    assert!(ok("trinos://h/hive").tls);
    assert_eq!(ok("presto://h/hive").engine, EngineKind::Presto);
    assert!(ok("prestos://h/hive").tls);
    assert_eq!(ok("druid://h/druid").engine, EngineKind::Druid);
    assert!(ok("druids://h/druid").tls);
    assert_eq!(ok("pinot://h/default").engine, EngineKind::Pinot);
    assert!(ok("pinots://h/default").tls);
    assert_eq!(ok("snowflake://acct.snowflakecomputing.com/ANALYTICS").engine, EngineKind::Snowflake);
    assert!(ok("snowflake://acct.snowflakecomputing.com/ANALYTICS").tls);
    assert_eq!(ok("bigquery://my-proj/dataset").engine, EngineKind::BigQuery);
    assert!(ok("bq://my-proj/dataset").tls);
    assert_eq!(ok("databricks://adb-123.azuredatabricks.net/main").engine, EngineKind::Databricks);
    assert!(ok("databricks://adb-123.azuredatabricks.net/main").tls);
    assert_eq!(ok("athena://us-east-1/primary").engine, EngineKind::Athena);
    assert!(ok("athena://us-east-1/primary").tls);
    assert_eq!(ok("redis://h/0").engine, EngineKind::Redis);
    assert!(ok("rediss://h/2").tls);
    assert_eq!(ok("valkey://h/0").engine, EngineKind::Valkey);
    assert!(!ok("valkey://h/0").tls && ok("valkeys://h/0").tls);
    assert_eq!(ok("keydb://h/0").engine, EngineKind::KeyDb);
    assert!(ok("keydbs://h/0").tls);
    assert_eq!(ok("dragonfly://h/0").engine, EngineKind::Dragonfly);
    assert!(ok("dragonflys://h/0").tls);
    assert_eq!(ok("mongodb://h/app").engine, EngineKind::MongoDb);
    assert!(ok("mongodb+srv://cluster.example.net/app").tls);
    assert_eq!(ok("MYSQL://h").engine, EngineKind::MySql);
    assert!(ok("mysql://h?ssl=TRUE").tls);
    assert!(ok("postgres://h?sslmode=verify-full").tls);
    assert!(!ok("postgres://h?sslmode=disable").tls);
}

#[test]
fn trims_and_decodes() {
    let f = ok("  postgres://u%40x:p%3Aw@h/db%20x\n");
    assert_eq!(f.username.as_deref(), Some("u@x"));
    assert_eq!(f.password.as_deref(), Some("p:w"));
    assert_eq!(f.database.as_deref(), Some("db x"));
}

#[test]
fn ipv6_host_loses_brackets() {
    assert_eq!(ok("postgres://[::1]:5432/x").host.as_deref(), Some("::1"));
}

#[test]
fn missing_parts_are_none() {
    let f = ok("postgres://h");
    assert_eq!(f.host.as_deref(), Some("h"));
    assert_eq!(f.port, None);
    assert_eq!(f.username, None);
    assert_eq!(f.password, None);
    assert_eq!(f.database, None);
    assert!(!f.tls);
}

#[test]
fn sqlite_paths() {
    let f = ok("sqlite:///abs/a.db");
    assert_eq!(f.engine, EngineKind::Sqlite);
    assert_eq!(f.file_path.as_deref(), Some("/abs/a.db"));
    assert_eq!(ok("sqlite:rel.db").file_path.as_deref(), Some("rel.db"));
    assert_eq!(
        ok("file:/x/y.db?mode=ro").file_path.as_deref(),
        Some("/x/y.db")
    );
    assert_eq!(err("sqlite://"), UrlError::MissingPath);
}

#[test]
fn bad_input_errors() {
    assert_eq!(err("hello"), UrlError::NotAUrl);
    assert_eq!(err(""), UrlError::NotAUrl);
    assert_eq!(err("oracle://h"), UrlError::Unsupported("oracle".into()));
    assert_eq!(err("postgres://h:99999/x"), UrlError::BadPort);
    assert_eq!(err("postgres://h:0/x"), UrlError::BadPort);
}

#[test]
fn error_texts() {
    assert_eq!(
        UrlError::Unsupported("oracle".into()).to_string(),
        "“oracle” URLs are not supported — PostgreSQL, MySQL, MariaDB, SQLite, DuckDB, ClickHouse, MSSQL, Redis, Valkey, KeyDB, Dragonfly and MongoDB URLs are supported"
    );
    assert_eq!(UrlError::BadPort.to_string(), "Port must be 1-65535");
}

#[test]
fn errors_never_echo_password() {
    for text in ["postgres://u:s3cret@h:99999/x", "oracle://u:s3cret@h"] {
        assert!(!err(text).to_string().contains("s3cret"), "{text}");
    }
}

#[test]
fn apply_url_merges() {
    use manta_app::form::TunnelMode;
    let mut form = ConnectionForm::new(EngineKind::Postgres);
    form.name = "keep".into();
    form.password = "typed".into();
    form.tunnel_mode = TunnelMode::Ssh;
    form.tls_enabled = true;
    form.apply_url(&ok("mysql://u@h"));
    assert_eq!(form.engine, EngineKind::MySql);
    assert_eq!(form.port, "3306");
    assert_eq!(form.username, "u");
    assert_eq!(form.host, "h");
    assert_eq!(form.name, "keep");
    assert_eq!(form.password, "typed");
    assert_eq!(form.tunnel_mode, TunnelMode::Ssh);
    assert!(form.tls_enabled);
}

#[test]
fn apply_url_sets_given_port_and_file() {
    let mut form = ConnectionForm::new(EngineKind::Postgres);
    form.apply_url(&ok("postgres://h:6543"));
    assert_eq!(form.port, "6543");
    form.apply_url(&ok("sqlite:///tmp/x.db"));
    assert_eq!(form.engine, EngineKind::Sqlite);
    assert_eq!(form.file_path, "/tmp/x.db");
}

#[test]
fn jdbc_prefix_is_accepted() {
    let f = ok("jdbc:postgresql://h:5433/db");
    assert_eq!(f.engine, EngineKind::Postgres);
    assert_eq!(f.port, Some(5433));
    assert_eq!(ok("jdbc:mysql://h/db").engine, EngineKind::MySql);
    assert_eq!(
        ok("jdbc:sqlite:/x/y.db").file_path.as_deref(),
        Some("/x/y.db")
    );
    assert_eq!(
        ok("jdbc:sqlite:file:/x/y.db").file_path.as_deref(),
        Some("/x/y.db")
    );
    let dk = ok("jdbc:duckdb:/data/analytics.duckdb");
    assert_eq!(dk.engine, EngineKind::DuckDb);
    assert_eq!(dk.file_path.as_deref(), Some("/data/analytics.duckdb"));
}

#[test]
fn jdbc_query_credentials_and_use_ssl() {
    let pg = ok("jdbc:postgresql://db.internal:5432/app?user=alice&password=p%20w&ssl=true");
    assert_eq!(pg.username.as_deref(), Some("alice"));
    assert_eq!(pg.password.as_deref(), Some("p w"));
    assert!(pg.tls);

    let my = ok("jdbc:mysql://my.internal/shop?user=root&useSSL=true");
    assert_eq!(my.engine, EngineKind::MySql);
    assert_eq!(my.username.as_deref(), Some("root"));
    assert!(my.tls);
}

#[test]
fn plus_ssh_and_ssh_query_params_populate_form() {
    use manta_app::form::{SshAuth, TunnelMode};

    let fill = ok(
        "postgresql+ssh://app:dbpw@10.0.0.5:5432/prod?sshHost=bastion.example.com&sshPort=2222&sshUser=deploy&sshKey=~/.ssh/id_ed25519&sslmode=require",
    );
    assert_eq!(fill.engine, EngineKind::Postgres);
    assert!(fill.tls);
    let ssh = fill.ssh.as_ref().expect("ssh fill");
    assert_eq!(ssh.host.as_deref(), Some("bastion.example.com"));
    assert_eq!(ssh.port, Some(2222));
    assert_eq!(ssh.username.as_deref(), Some("deploy"));
    assert_eq!(ssh.key_path.as_deref(), Some("~/.ssh/id_ed25519"));

    let mut form = ConnectionForm::new(EngineKind::Postgres);
    form.apply_url(&fill);
    assert_eq!(form.tunnel_mode, TunnelMode::Ssh);
    assert_eq!(form.ssh_auth, SshAuth::PrivateKey);
    assert_eq!(form.ssh_host, "bastion.example.com");
    assert_eq!(form.ssh_port, "2222");
    assert_eq!(form.ssh_username, "deploy");
    assert_eq!(form.ssh_key_path, "~/.ssh/id_ed25519");

    // Compact `ssh=user@host:port` form works with `jdbc:` + `+ssh`.
    let compact = ok("jdbc:mysql+ssh://root@10.0.0.9/shop?ssh=ops@jump.internal:2200");
    let cssh = compact.ssh.as_ref().expect("compact ssh");
    assert_eq!(cssh.username.as_deref(), Some("ops"));
    assert_eq!(cssh.host.as_deref(), Some("jump.internal"));
    assert_eq!(cssh.port, Some(2200));

    // Invalid SSH port rejected cleanly.
    assert_eq!(
        err("postgres+ssh://h/db?sshHost=bastion&sshPort=0"),
        UrlError::BadPort
    );
    assert_eq!(
        err("postgres+ssh://h/db?sshHost=bastion&sshPort=70000"),
        UrlError::BadPort
    );
}

#[test]
fn server_scheme_without_slashes_is_not_a_url() {
    assert_eq!(err("user:pass@host/db"), UrlError::NotAUrl);
    assert_eq!(err("postgres:h"), UrlError::NotAUrl);
}

mod build {
    use manta_app::connection_url::{UrlError, connection_url, parse_for_engine};
    use manta_app::form::ConnectionForm;
    use manta_core::connection::EngineKind;

    fn form(engine: EngineKind, host: &str, port: &str, db: &str) -> ConnectionForm {
        let mut f = ConnectionForm::new(engine);
        f.host = host.into();
        f.port = port.into();
        f.database = db.into();
        f.username = "u".into();
        f.password = "secret".into();
        f
    }

    #[test]
    fn builds_url_without_credentials() {
        let f = form(EngineKind::Postgres, "db.internal", "5432", "analytics");
        assert_eq!(
            connection_url(&f).as_deref(),
            Some("postgresql://db.internal:5432/analytics")
        );
        let f = form(EngineKind::MariaDb, "h", "", "");
        assert_eq!(connection_url(&f).as_deref(), Some("mariadb://h"));
    }

    #[test]
    fn ipv6_and_odd_database_names() {
        let f = form(EngineKind::MySql, "::1", "3306", "my db/x");
        assert_eq!(
            connection_url(&f).as_deref(),
            Some("mysql://[::1]:3306/my%20db%2Fx")
        );
    }

    #[test]
    fn no_url_without_host_or_for_files() {
        assert_eq!(
            connection_url(&form(EngineKind::Postgres, "  ", "5432", "x")),
            None
        );
        let mut f = ConnectionForm::new(EngineKind::Sqlite);
        f.file_path = "/x.db".into();
        assert_eq!(connection_url(&f), None);
    }

    #[test]
    fn built_url_parses_back() {
        let f = form(EngineKind::Postgres, "::1", "6543", "my db");
        let fill = parse_for_engine(&connection_url(&f).unwrap(), EngineKind::Postgres)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(fill.host.as_deref(), Some("::1"));
        assert_eq!(fill.port, Some(6543));
        assert_eq!(fill.database.as_deref(), Some("my db"));
    }

    #[test]
    fn url_must_match_the_form_engine() {
        let wrong = match parse_for_engine("mysql://h", EngineKind::Postgres) {
            Ok(_) => panic!("accepted"),
            Err(e) => e,
        };
        assert_eq!(wrong, UrlError::WrongEngine(EngineKind::Postgres));
        assert_eq!(wrong.to_string(), "Not a PostgreSQL URL (postgresql://…)");
        let fill =
            parse_for_engine("mysql://h", EngineKind::MariaDb).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(fill.engine, EngineKind::MariaDb);
        let fill = parse_for_engine("jdbc:mariadb://h", EngineKind::MySql)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(fill.engine, EngineKind::MySql);
    }
}
