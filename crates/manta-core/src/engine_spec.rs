//! Declarative engine metadata, SQL syntax parameters, static feature flags, and 3-state
//! domain dialect registration (`DialectSupport<T>`).

use std::fmt;

use crate::connection::EngineKind;
use crate::driver::DataModel;
use crate::keyvalue::KvTopology;

/// Explicit 3-state registration for every domain-scoped engine dialect.
///
/// Prevents conflating genuinely inapplicable features (`NotApplicable`) with unimplemented gaps
/// (`Todo`) so release-readiness tests can enforce 100% engine completeness.
pub enum DialectSupport<T: ?Sized + 'static> {
    /// Feature is implemented and active for this engine.
    Supported(&'static T),
    /// Feature does not apply to this engine's data model or architecture.
    NotApplicable(&'static str),
    /// Feature applies to this engine and must be implemented before release completion.
    Todo(&'static str),
}

// Manual impls avoid requiring `T: Copy` / `T: Clone`, so `DialectSupport<dyn Trait>` is Copy.
impl<T: ?Sized + 'static> Clone for DialectSupport<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: ?Sized + 'static> Copy for DialectSupport<T> {}

impl<T: ?Sized + 'static> fmt::Debug for DialectSupport<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Supported(_) => f.debug_tuple("Supported").field(&"..").finish(),
            Self::NotApplicable(reason) => f.debug_tuple("NotApplicable").field(reason).finish(),
            Self::Todo(reason) => f.debug_tuple("Todo").field(reason).finish(),
        }
    }
}

impl<T: ?Sized + 'static> DialectSupport<T> {
    /// Returns the dialect implementation when [`Self::Supported`].
    pub const fn as_supported(self) -> Option<&'static T> {
        match self {
            Self::Supported(d) => Some(d),
            Self::NotApplicable(_) | Self::Todo(_) => None,
        }
    }

    /// Returns `true` when the feature is supported for this engine.
    pub const fn is_supported(self) -> bool {
        matches!(self, Self::Supported(_))
    }

    /// Returns `true` when the feature is applicable but not yet implemented.
    pub const fn is_todo(self) -> bool {
        matches!(self, Self::Todo(_))
    }
}

/// High-level group used by the connection picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EngineCategory {
    Relational,
    Analytics,
    DocumentKeyValue,
}

/// Input widget and validation kind for a declarative cloud or server-extra form field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloudFieldKind {
    Text,
    Secret,
    MultilineSecret,
    FilePath,
    Port,
    Integer,
    /// One of these values, each with its label. An empty field means the first one.
    Select(&'static [(&'static str, &'static str)]),
    /// `true` or `false`. An empty field means `false`.
    Toggle,
}

impl CloudFieldKind {
    /// Returns `true` when values of this field kind belong in `ResolvedSecrets` rather than config.
    pub const fn is_secret(self) -> bool {
        matches!(self, Self::Secret | Self::MultilineSecret)
    }
}

/// Declarative specification of one field in a [`CloudFormSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CloudFieldSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub placeholder: &'static str,
    pub help: Option<&'static str>,
    pub kind: CloudFieldKind,
    pub required: bool,
    pub default_value: Option<&'static str>,
    pub file_picker: bool,
}

impl CloudFieldSpec {
    /// Returns `true` when values of this field hold secret material stored in `ResolvedSecrets`.
    pub const fn is_secret(&self) -> bool {
        self.kind.is_secret()
    }
}

/// Declarative specification of one authentication mode in a [`CloudFormSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CloudAuthModeSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub visible_fields: &'static [&'static str],
    pub required_fields: &'static [&'static str],
    pub uses_interactive_oauth: bool,
    pub description: Option<&'static str>,
}

/// Declarative form definition for a cloud warehouse / SaaS engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CloudFormSpec {
    pub fields: &'static [CloudFieldSpec],
    pub auth_modes: &'static [CloudAuthModeSpec],
    pub supports_tunnel: bool,
}

impl CloudFormSpec {
    /// Returns the default authentication mode (the first configured mode, if any).
    pub const fn default_auth_mode(&self) -> Option<&'static CloudAuthModeSpec> {
        if self.auth_modes.is_empty() {
            None
        } else {
            Some(&self.auth_modes[0])
        }
    }

    /// Finds an authentication mode by `id`.
    pub fn auth_mode(&self, id: &str) -> Option<&'static CloudAuthModeSpec> {
        self.auth_modes.iter().find(|m| m.id == id)
    }

    /// Returns `true` if any authentication mode uses interactive browser OAuth/SSO.
    pub fn supports_interactive_oauth(&self) -> bool {
        self.auth_modes.iter().any(|m| m.uses_interactive_oauth)
    }
}

/// Declarative specification of an engine-specific extra field on a server connection form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExtraFieldSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub placeholder: &'static str,
    pub help: Option<&'static str>,
    pub kind: CloudFieldKind,
    pub required: bool,
    pub default_value: Option<&'static str>,
}

/// Which [`crate::connection::EngineOptions`] variant (if any) a connection form persists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EngineOptionsKind {
    None,
    ClickHouse,
    Redshift,
    TrinoPresto,
    Druid,
    Pinot,
    Snowflake,
    BigQuery,
    Databricks,
    Athena,
    MongoDb,
    Redis,
}

/// Connection form shape: local database file, networked server, or declarative cloud form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConnectionFormKind {
    File,
    Server,
    Cloud(&'static CloudFormSpec),
}

/// Query language family used by the read/write safety classifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClassifierKind {
    Sql,
    MongoMql,
    RedisCli,
}

/// SQL identifier quoting delimiter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdentQuoteStyle {
    DoubleQuote,
    Backtick,
    Bracket,
}

/// SQL pagination clause syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaginationStyle {
    LimitOffset,
    OffsetFetch,
}

/// Engine-internal row identifier projected for editing keyless tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HiddenRowId {
    None,
    SqliteRowId,
    PostgresCtid,
}

/// Parameter placeholder syntax for prepared/parameterized SQL statements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BindParamStyle {
    DollarNumbered,
    AtPNumbered,
    QuestionMark,
}

/// Syntax emitted for an `INSERT` with zero explicit columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EmptyInsertSyntax {
    EmptyParensValues,
    DefaultValues,
}

/// SQL parser dialect family used by `manta_core::classifier`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SqlParserDialectKind {
    Postgres,
    Redshift,
    MySql,
    Sqlite,
    MsSql,
    ClickHouse,
    DuckDb,
    Trino,
    Snowflake,
    BigQuery,
    Databricks,
    Generic,
}

/// Filter expression syntax accepted by the grid filter bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FilterSyntax {
    SqlWhere,
    MongoJson,
    RedisGlob,
}

/// Dialect family governing schema diff/sync compatibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DdlSyncGroup {
    Postgres,
    MySql,
    Sqlite,
}

/// Native column type family used for cross-engine transfer short-circuiting and mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypeFamilyGroup {
    Postgres,
    Redshift,
    MySql,
    OlapMySql,
    Sqlite,
    DuckDb,
    MsSql,
    ClickHouse,
    QuestDb,
    Trino,
    Druid,
    Pinot,
    Snowflake,
    BigQuery,
    Databricks,
}

/// Release readiness state enforced by the dialect completeness contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReleaseStatus {
    /// Must have zero `DialectSupport::Todo` entries across all domains.
    ReleaseComplete,
    /// Existing partial engine with explicitly tracked `Todo` gaps scheduled before release.
    InProgress,
}

/// Declarative SQL dialect syntax and limit parameters for SQL engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqlSyntaxSpec {
    pub quote_style: IdentQuoteStyle,
    pub pagination: PaginationStyle,
    pub hidden_row_id: HiddenRowId,
    pub param_style: BindParamStyle,
    pub supports_dml_limit_one: bool,
    pub empty_insert_syntax: EmptyInsertSyntax,
    pub max_bind_params: usize,
    pub parser_dialect: SqlParserDialectKind,
    pub ddl_transactional: bool,
    pub ddl_sync_group: Option<DdlSyncGroup>,
    pub type_family_group: Option<TypeFamilyGroup>,
    pub case_insensitive_unquoted_idents: bool,
    /// True when JSON values are stored/committed as serialized text (e.g. SQLite).
    pub json_stored_as_text: bool,
    /// True when the engine supports `ILIKE` for case-insensitive filtering.
    pub supports_ilike: bool,
    /// True when statement splitting recognizes dollar-quoted strings (`$$...$$`).
    pub supports_dollar_quoting: bool,
    /// True when statement splitting recognizes MySQL `DELIMITER` directives.
    pub supports_delimiter_directive: bool,
    /// True when SQL comments include `#` line comments (MySQL/MariaDB).
    pub supports_hash_comments: bool,
    /// True when `TRUNCATE TABLE` is supported natively (false on SQLite).
    pub supports_truncate: bool,
    /// Additional engine-specific dangerous/side-effecting SQL functions layered on
    /// top of the parent `parser_dialect`'s security blocklist in `classifier`.
    pub extra_dangerous_functions: &'static [&'static str],
}

/// Static offline capability matrix governing UI surfaces and feature availability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineFeatures {
    pub supports_ddl_editor: bool,
    pub supports_schema_sync: bool,
    pub supports_row_sync: bool,
    pub supports_explain: bool,
    pub supports_explain_analyze: bool,
    pub supports_sessions: bool,
    pub supports_users_roles: bool,
    pub supports_maintenance: bool,
    pub supports_backup_restore: bool,
    pub supports_interactive_cli: bool,
    pub supports_sql_import: bool,
    pub supports_transfer: bool,
    pub supports_tls: bool,
    pub supports_ssh_tunnel: bool,
    pub supports_aws_iam: bool,
    pub supports_file_encryption: bool,
}

/// Single declarative specification of a database engine's static metadata and capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineSpec {
    pub kind: EngineKind,
    pub release_status: ReleaseStatus,
    pub label: &'static str,
    pub short_badge: &'static str,
    pub category: EngineCategory,
    pub aliases: &'static [&'static str],
    pub data_model: DataModel,
    pub classifier: ClassifierKind,
    pub form_kind: ConnectionFormKind,
    pub default_port: Option<u16>,
    pub default_host: Option<&'static str>,
    pub implicit_default_database: Option<&'static str>,
    pub uses_schema_namespace: bool,
    pub default_schema: Option<&'static str>,
    pub url_schemes: &'static [&'static str],
    pub filter_syntax: FilterSyntax,
    pub sql: Option<SqlSyntaxSpec>,
    pub server_extra_fields: &'static [ExtraFieldSpec],
    pub options_kind: EngineOptionsKind,
    /// What Manta can connect to. The form offers these, and the driver refuses the others. Empty for
    /// engines that are not key-value.
    pub kv_topologies: &'static [KvTopology],
    pub features: EngineFeatures,
}

const MYSQL_FAMILY_SQL: SqlSyntaxSpec = SqlSyntaxSpec {
    quote_style: IdentQuoteStyle::Backtick,
    pagination: PaginationStyle::LimitOffset,
    hidden_row_id: HiddenRowId::None,
    param_style: BindParamStyle::QuestionMark,
    supports_dml_limit_one: true,
    empty_insert_syntax: EmptyInsertSyntax::EmptyParensValues,
    max_bind_params: 60_000,
    parser_dialect: SqlParserDialectKind::MySql,
    ddl_transactional: false,
    ddl_sync_group: Some(DdlSyncGroup::MySql),
    type_family_group: Some(TypeFamilyGroup::MySql),
    case_insensitive_unquoted_idents: true,
    json_stored_as_text: false,
    supports_ilike: false,
    supports_dollar_quoting: false,
    supports_delimiter_directive: true,
    supports_hash_comments: true,
    supports_truncate: true,
    extra_dangerous_functions: &[],
};

const NON_SQL_SERVER_FEATURES: EngineFeatures = EngineFeatures {
    supports_ddl_editor: false,
    supports_schema_sync: false,
    supports_row_sync: false,
    supports_explain: false,
    supports_explain_analyze: false,
    supports_sessions: false,
    supports_users_roles: false,
    supports_maintenance: false,
    supports_backup_restore: false,
    supports_interactive_cli: false,
    supports_sql_import: false,
    supports_transfer: false,
    supports_tls: true,
    supports_ssh_tunnel: true,
    supports_aws_iam: false,
    supports_file_encryption: false,
};

const CLICKHOUSE_EXTRA_FIELDS: &[ExtraFieldSpec] = &[ExtraFieldSpec {
    id: "native_port",
    label: "Native TCP port (optional)",
    placeholder: "Auto (8123→9000, 8443→9440)",
    help: Some("Optional TCP port for clickhouse-client (defaults to 9000, or 9440 for TLS / 8443)."),
    kind: CloudFieldKind::Port,
    required: false,
    default_value: None,
}];

const REDSHIFT_EXTRA_FIELDS: &[ExtraFieldSpec] = &[
    ExtraFieldSpec {
        id: "aws_region",
        label: "AWS Region (optional)",
        placeholder: "us-east-1",
        help: Some(
            "AWS region for Redshift IAM GetClusterCredentials / Serverless GetCredentials.",
        ),
        kind: CloudFieldKind::Text,
        required: false,
        default_value: None,
    },
    ExtraFieldSpec {
        id: "aws_profile",
        label: "AWS Profile (optional)",
        placeholder: "default",
        help: Some("Named AWS CLI profile used for Redshift IAM credential lookup."),
        kind: CloudFieldKind::Text,
        required: false,
        default_value: None,
    },
    ExtraFieldSpec {
        id: "cluster_id",
        label: "Cluster identifier (optional)",
        placeholder: "my-redshift-cluster",
        help: Some("Provisioned Redshift cluster identifier for IAM GetClusterCredentials."),
        kind: CloudFieldKind::Text,
        required: false,
        default_value: None,
    },
    ExtraFieldSpec {
        id: "workgroup",
        label: "Serverless workgroup (optional)",
        placeholder: "default-workgroup",
        help: Some("Redshift Serverless workgroup name for IAM GetCredentials."),
        kind: CloudFieldKind::Text,
        required: false,
        default_value: None,
    },
];

const TRINO_PRESTO_EXTRA_FIELDS: &[ExtraFieldSpec] = &[
    ExtraFieldSpec {
        id: "catalog",
        label: "Catalog (optional)",
        placeholder: "hive",
        help: Some("Default catalog for queries (optional)."),
        kind: CloudFieldKind::Text,
        required: false,
        default_value: None,
    },
    ExtraFieldSpec {
        id: "schema",
        label: "Schema (optional)",
        placeholder: "default",
        help: Some("Default schema within the catalog (optional)."),
        kind: CloudFieldKind::Text,
        required: false,
        default_value: None,
    },
    ExtraFieldSpec {
        id: "access_token",
        label: "Bearer Token (optional)",
        placeholder: "",
        help: Some("Optional Bearer / JWT token (leave blank to use Basic password or no auth)."),
        kind: CloudFieldKind::Secret,
        required: false,
        default_value: None,
    },
];

const DRUID_EXTRA_FIELDS: &[ExtraFieldSpec] = &[ExtraFieldSpec {
    id: "access_token",
    label: "Bearer Token (optional)",
    placeholder: "",
    help: Some("Optional Bearer / JWT token (leave blank to use Basic password or no auth)."),
    kind: CloudFieldKind::Secret,
    required: false,
    default_value: None,
}];

const PINOT_EXTRA_FIELDS: &[ExtraFieldSpec] = &[
    ExtraFieldSpec {
        id: "controller_url",
        label: "Controller URL (optional)",
        placeholder: "http://localhost:9000",
        help: Some("Optional Pinot Controller HTTP base URL for richer schema/table discovery."),
        kind: CloudFieldKind::Text,
        required: false,
        default_value: None,
    },
    ExtraFieldSpec {
        id: "access_token",
        label: "Bearer Token (optional)",
        placeholder: "",
        help: Some("Optional Bearer / JWT token (leave blank to use Basic password or no auth)."),
        kind: CloudFieldKind::Secret,
        required: false,
        default_value: None,
    },
];

pub(crate) const SQLITE_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::Sqlite,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "SQLite",
    short_badge: "SQ",
    category: EngineCategory::Relational,
    aliases: &["sqlite", "sqlite3"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::File,
    default_port: None,
    default_host: None,
    implicit_default_database: Some("main"),
    uses_schema_namespace: false,
    default_schema: None,
    url_schemes: &["sqlite", "file"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(SqlSyntaxSpec {
        quote_style: IdentQuoteStyle::DoubleQuote,
        pagination: PaginationStyle::LimitOffset,
        hidden_row_id: HiddenRowId::SqliteRowId,
        param_style: BindParamStyle::QuestionMark,
        supports_dml_limit_one: false,
        empty_insert_syntax: EmptyInsertSyntax::DefaultValues,
        max_bind_params: 32_000,
        parser_dialect: SqlParserDialectKind::Sqlite,
        ddl_transactional: true,
        ddl_sync_group: Some(DdlSyncGroup::Sqlite),
        type_family_group: Some(TypeFamilyGroup::Sqlite),
        case_insensitive_unquoted_idents: true,
        json_stored_as_text: true,
        supports_ilike: false,
        supports_dollar_quoting: false,
        supports_delimiter_directive: false,
        supports_hash_comments: false,
        supports_truncate: false,
        extra_dangerous_functions: &[],
    }),
    server_extra_fields: &[],
    options_kind: EngineOptionsKind::None,
    kv_topologies: &[],
    features: EngineFeatures {
        supports_ddl_editor: true,
        supports_schema_sync: true,
        supports_row_sync: true,
        supports_explain: true,
        supports_explain_analyze: false,
        supports_sessions: false,
        supports_users_roles: false,
        supports_maintenance: true,
        supports_backup_restore: true,
        supports_interactive_cli: true,
        supports_sql_import: true,
        supports_transfer: true,
        supports_tls: false,
        supports_ssh_tunnel: true,
        supports_aws_iam: false,
        supports_file_encryption: true,
    },
};

pub(crate) const POSTGRES_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::Postgres,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "PostgreSQL",
    short_badge: "PG",
    category: EngineCategory::Relational,
    aliases: &["pg", "postgres", "psql"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Server,
    default_port: Some(5432),
    default_host: Some("localhost"),
    implicit_default_database: Some("postgres"),
    uses_schema_namespace: true,
    default_schema: Some("public"),
    url_schemes: &["postgresql", "postgres"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(SqlSyntaxSpec {
        quote_style: IdentQuoteStyle::DoubleQuote,
        pagination: PaginationStyle::LimitOffset,
        hidden_row_id: HiddenRowId::PostgresCtid,
        param_style: BindParamStyle::DollarNumbered,
        supports_dml_limit_one: false,
        empty_insert_syntax: EmptyInsertSyntax::DefaultValues,
        max_bind_params: 60_000,
        parser_dialect: SqlParserDialectKind::Postgres,
        ddl_transactional: true,
        ddl_sync_group: Some(DdlSyncGroup::Postgres),
        type_family_group: Some(TypeFamilyGroup::Postgres),
        case_insensitive_unquoted_idents: false,
        json_stored_as_text: false,
        supports_ilike: true,
        supports_dollar_quoting: true,
        supports_delimiter_directive: false,
        supports_hash_comments: false,
        supports_truncate: true,
        extra_dangerous_functions: &[],
    }),
    server_extra_fields: &[],
    options_kind: EngineOptionsKind::None,
    kv_topologies: &[],
    features: EngineFeatures {
        supports_ddl_editor: true,
        supports_schema_sync: true,
        supports_row_sync: true,
        supports_explain: true,
        supports_explain_analyze: true,
        supports_sessions: true,
        supports_users_roles: true,
        supports_maintenance: true,
        supports_backup_restore: true,
        supports_interactive_cli: true,
        supports_sql_import: true,
        supports_transfer: true,
        supports_tls: true,
        supports_ssh_tunnel: true,
        supports_aws_iam: true,
        supports_file_encryption: false,
    },
};

pub(crate) const MYSQL_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::MySql,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "MySQL",
    short_badge: "MY",
    category: EngineCategory::Relational,
    aliases: &["mysql"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Server,
    default_port: Some(3306),
    default_host: Some("localhost"),
    implicit_default_database: None,
    uses_schema_namespace: false,
    default_schema: None,
    url_schemes: &["mysql"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(MYSQL_FAMILY_SQL),
    server_extra_fields: &[],
    options_kind: EngineOptionsKind::None,
    kv_topologies: &[],
    features: EngineFeatures {
        supports_ddl_editor: true,
        supports_schema_sync: true,
        supports_row_sync: true,
        supports_explain: true,
        supports_explain_analyze: true,
        supports_sessions: true,
        supports_users_roles: true,
        supports_maintenance: true,
        supports_backup_restore: true,
        supports_interactive_cli: true,
        supports_sql_import: true,
        supports_transfer: true,
        supports_tls: true,
        supports_ssh_tunnel: true,
        supports_aws_iam: true,
        supports_file_encryption: false,
    },
};

pub(crate) const MARIADB_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::MariaDb,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "MariaDB",
    short_badge: "MA",
    category: EngineCategory::Relational,
    aliases: &["maria", "mariadb"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Server,
    default_port: Some(3306),
    default_host: Some("localhost"),
    implicit_default_database: None,
    uses_schema_namespace: false,
    default_schema: None,
    url_schemes: &["mariadb"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(MYSQL_FAMILY_SQL),
    server_extra_fields: &[],
    options_kind: EngineOptionsKind::None,
    kv_topologies: &[],
    features: EngineFeatures {
        supports_explain_analyze: false,
        ..MYSQL_SPEC.features
    },
};

pub(crate) const MSSQL_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::MsSql,
    release_status: ReleaseStatus::InProgress,
    label: "SQL Server",
    short_badge: "MS",
    category: EngineCategory::Relational,
    aliases: &["mssql", "sqlserver", "tsql"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Server,
    default_port: Some(1433),
    default_host: Some("127.0.0.1"),
    implicit_default_database: Some("master"),
    uses_schema_namespace: true,
    default_schema: Some("dbo"),
    url_schemes: &["mssql", "sqlserver"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(SqlSyntaxSpec {
        quote_style: IdentQuoteStyle::Bracket,
        pagination: PaginationStyle::OffsetFetch,
        hidden_row_id: HiddenRowId::None,
        param_style: BindParamStyle::AtPNumbered,
        supports_dml_limit_one: false,
        empty_insert_syntax: EmptyInsertSyntax::DefaultValues,
        max_bind_params: 2_000,
        parser_dialect: SqlParserDialectKind::MsSql,
        ddl_transactional: true,
        ddl_sync_group: None,
        type_family_group: Some(TypeFamilyGroup::MsSql),
        case_insensitive_unquoted_idents: true,
        json_stored_as_text: false,
        supports_ilike: false,
        supports_dollar_quoting: false,
        supports_delimiter_directive: false,
        supports_hash_comments: false,
        supports_truncate: true,
        extra_dangerous_functions: &[],
    }),
    server_extra_fields: &[],
    options_kind: EngineOptionsKind::None,
    kv_topologies: &[],
    features: EngineFeatures {
        supports_ddl_editor: false,
        supports_schema_sync: false,
        supports_row_sync: false,
        supports_explain: true,
        supports_explain_analyze: false,
        supports_sessions: false,
        supports_users_roles: false,
        supports_maintenance: false,
        supports_backup_restore: false,
        supports_interactive_cli: false,
        supports_sql_import: false,
        supports_transfer: true,
        supports_tls: true,
        supports_ssh_tunnel: true,
        supports_aws_iam: false,
        supports_file_encryption: false,
    },
};

pub(crate) const DUCKDB_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::DuckDb,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "DuckDB",
    short_badge: "DK",
    category: EngineCategory::Analytics,
    aliases: &["duckdb", "duck"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::File,
    default_port: None,
    default_host: None,
    implicit_default_database: Some("main"),
    uses_schema_namespace: false,
    default_schema: None,
    url_schemes: &["duckdb"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(SqlSyntaxSpec {
        quote_style: IdentQuoteStyle::DoubleQuote,
        pagination: PaginationStyle::LimitOffset,
        hidden_row_id: HiddenRowId::None,
        param_style: BindParamStyle::QuestionMark,
        supports_dml_limit_one: false,
        empty_insert_syntax: EmptyInsertSyntax::DefaultValues,
        max_bind_params: 60_000,
        parser_dialect: SqlParserDialectKind::DuckDb,
        ddl_transactional: false,
        ddl_sync_group: None,
        type_family_group: Some(TypeFamilyGroup::DuckDb),
        case_insensitive_unquoted_idents: true,
        json_stored_as_text: false,
        supports_ilike: true,
        supports_dollar_quoting: false,
        supports_delimiter_directive: false,
        supports_hash_comments: false,
        supports_truncate: true,
        extra_dangerous_functions: &[],
    }),
    server_extra_fields: &[],
    options_kind: EngineOptionsKind::None,
    kv_topologies: &[],
    features: EngineFeatures {
        supports_ddl_editor: true,
        supports_schema_sync: false,
        supports_row_sync: true,
        supports_explain: true,
        supports_explain_analyze: false,
        supports_sessions: false,
        supports_users_roles: false,
        supports_maintenance: true,
        supports_backup_restore: true,
        supports_interactive_cli: true,
        supports_sql_import: true,
        supports_transfer: true,
        supports_tls: false,
        supports_ssh_tunnel: false,
        supports_aws_iam: false,
        supports_file_encryption: false,
    },
};

pub(crate) const CLICKHOUSE_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::ClickHouse,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "ClickHouse",
    short_badge: "CH",
    category: EngineCategory::Analytics,
    aliases: &["clickhouse", "ch"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Server,
    default_port: Some(8123),
    default_host: Some("127.0.0.1"),
    implicit_default_database: Some("default"),
    uses_schema_namespace: false,
    default_schema: None,
    url_schemes: &["clickhouse", "clickhouses"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(SqlSyntaxSpec {
        quote_style: IdentQuoteStyle::Backtick,
        pagination: PaginationStyle::LimitOffset,
        hidden_row_id: HiddenRowId::None,
        param_style: BindParamStyle::QuestionMark,
        supports_dml_limit_one: false,
        empty_insert_syntax: EmptyInsertSyntax::DefaultValues,
        max_bind_params: 60_000,
        parser_dialect: SqlParserDialectKind::ClickHouse,
        ddl_transactional: false,
        ddl_sync_group: None,
        type_family_group: Some(TypeFamilyGroup::ClickHouse),
        case_insensitive_unquoted_idents: true,
        json_stored_as_text: false,
        supports_ilike: false,
        supports_dollar_quoting: false,
        supports_delimiter_directive: false,
        supports_hash_comments: false,
        supports_truncate: true,
        extra_dangerous_functions: &[],
    }),
    server_extra_fields: CLICKHOUSE_EXTRA_FIELDS,
    options_kind: EngineOptionsKind::ClickHouse,
    kv_topologies: &[],
    features: EngineFeatures {
        supports_ddl_editor: true,
        supports_schema_sync: false,
        supports_row_sync: false,
        supports_explain: true,
        supports_explain_analyze: false,
        supports_sessions: true,
        supports_users_roles: true,
        supports_maintenance: true,
        supports_backup_restore: false,
        supports_interactive_cli: true,
        supports_sql_import: false,
        supports_transfer: true,
        supports_tls: true,
        supports_ssh_tunnel: true,
        supports_aws_iam: false,
        supports_file_encryption: false,
    },
};

pub(crate) const REDSHIFT_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::Redshift,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "Redshift",
    short_badge: "RS",
    category: EngineCategory::Analytics,
    aliases: &["redshift", "amazon redshift", "rs"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Server,
    default_port: Some(5439),
    default_host: None,
    implicit_default_database: Some("dev"),
    uses_schema_namespace: true,
    default_schema: Some("public"),
    url_schemes: &["redshift", "redshifts"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(SqlSyntaxSpec {
        quote_style: IdentQuoteStyle::DoubleQuote,
        pagination: PaginationStyle::LimitOffset,
        hidden_row_id: HiddenRowId::None,
        param_style: BindParamStyle::DollarNumbered,
        supports_dml_limit_one: false,
        empty_insert_syntax: EmptyInsertSyntax::DefaultValues,
        max_bind_params: 60_000,
        parser_dialect: SqlParserDialectKind::Redshift,
        ddl_transactional: true,
        ddl_sync_group: None,
        type_family_group: Some(TypeFamilyGroup::Redshift),
        case_insensitive_unquoted_idents: true,
        json_stored_as_text: false,
        supports_ilike: true,
        supports_dollar_quoting: true,
        supports_delimiter_directive: false,
        supports_hash_comments: false,
        supports_truncate: true,
        extra_dangerous_functions: &[],
    }),
    server_extra_fields: REDSHIFT_EXTRA_FIELDS,
    options_kind: EngineOptionsKind::Redshift,
    kv_topologies: &[],
    // Redshift uses `REDSHIFT_EXTRA_FIELDS` / `EngineOptions::Redshift` (`aws_region`,
    // `aws_profile`, `cluster_id`, `workgroup`) for IAM credentials rather than RDS `AwsIamAuthConfig`.
    features: EngineFeatures {
        supports_ddl_editor: true,
        supports_schema_sync: false,
        supports_row_sync: false,
        supports_explain: true,
        supports_explain_analyze: false,
        supports_sessions: true,
        supports_users_roles: true,
        supports_maintenance: true,
        supports_backup_restore: false,
        supports_interactive_cli: true,
        supports_sql_import: true,
        supports_transfer: true,
        supports_tls: true,
        supports_ssh_tunnel: true,
        supports_aws_iam: false,
        supports_file_encryption: false,
    },
};

const OLAP_MYSQL_DANGEROUS_FUNCTIONS: &[&str] = &[
    "export",
    "outfile",
    "s3",
    "hdfs",
    "broker_load",
    "local",
    "files",
    "file",
];

pub(crate) const DORIS_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::Doris,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "Doris",
    short_badge: "DR",
    category: EngineCategory::Analytics,
    aliases: &["doris", "dr"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Server,
    default_port: Some(9030),
    default_host: Some("127.0.0.1"),
    implicit_default_database: None,
    uses_schema_namespace: false,
    default_schema: None,
    url_schemes: &["doris"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(SqlSyntaxSpec {
        supports_dml_limit_one: false,
        ddl_sync_group: None,
        type_family_group: Some(TypeFamilyGroup::OlapMySql),
        extra_dangerous_functions: OLAP_MYSQL_DANGEROUS_FUNCTIONS,
        ..MYSQL_FAMILY_SQL
    }),
    server_extra_fields: &[],
    options_kind: EngineOptionsKind::None,
    kv_topologies: &[],
    features: EngineFeatures {
        supports_ddl_editor: true,
        supports_schema_sync: false,
        supports_row_sync: false,
        supports_explain: true,
        supports_explain_analyze: false,
        supports_sessions: true,
        supports_users_roles: true,
        supports_maintenance: true,
        supports_backup_restore: false,
        supports_interactive_cli: true,
        supports_sql_import: true,
        supports_transfer: true,
        supports_tls: true,
        supports_ssh_tunnel: true,
        supports_aws_iam: false,
        supports_file_encryption: false,
    },
};

pub(crate) const STARROCKS_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::StarRocks,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "StarRocks",
    short_badge: "SR",
    category: EngineCategory::Analytics,
    aliases: &["starrocks", "sr"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Server,
    default_port: Some(9030),
    default_host: Some("127.0.0.1"),
    implicit_default_database: None,
    uses_schema_namespace: false,
    default_schema: None,
    url_schemes: &["starrocks"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(SqlSyntaxSpec {
        supports_dml_limit_one: false,
        ddl_sync_group: None,
        type_family_group: Some(TypeFamilyGroup::OlapMySql),
        extra_dangerous_functions: OLAP_MYSQL_DANGEROUS_FUNCTIONS,
        ..MYSQL_FAMILY_SQL
    }),
    server_extra_fields: &[],
    options_kind: EngineOptionsKind::None,
    kv_topologies: &[],
    features: DORIS_SPEC.features,
};

pub(crate) const QUESTDB_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::QuestDb,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "QuestDB",
    short_badge: "QD",
    category: EngineCategory::Analytics,
    aliases: &["questdb", "quest", "qd"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Server,
    default_port: Some(8812),
    default_host: Some("127.0.0.1"),
    implicit_default_database: Some("qdb"),
    uses_schema_namespace: false,
    default_schema: None,
    url_schemes: &["questdb"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(SqlSyntaxSpec {
        quote_style: IdentQuoteStyle::DoubleQuote,
        pagination: PaginationStyle::LimitOffset,
        hidden_row_id: HiddenRowId::None,
        param_style: BindParamStyle::DollarNumbered,
        supports_dml_limit_one: false,
        empty_insert_syntax: EmptyInsertSyntax::DefaultValues,
        max_bind_params: 60_000,
        parser_dialect: SqlParserDialectKind::Postgres,
        ddl_transactional: false,
        ddl_sync_group: None,
        type_family_group: Some(TypeFamilyGroup::QuestDb),
        case_insensitive_unquoted_idents: true,
        json_stored_as_text: false,
        supports_ilike: true,
        supports_dollar_quoting: false,
        supports_delimiter_directive: false,
        supports_hash_comments: false,
        supports_truncate: true,
        extra_dangerous_functions: &["backup", "copy"],
    }),
    server_extra_fields: &[],
    options_kind: EngineOptionsKind::None,
    kv_topologies: &[],
    features: EngineFeatures {
        supports_ddl_editor: true,
        supports_schema_sync: false,
        supports_row_sync: false,
        supports_explain: true,
        supports_explain_analyze: false,
        supports_sessions: false,
        supports_users_roles: false,
        supports_maintenance: false,
        supports_backup_restore: false,
        supports_interactive_cli: true,
        supports_sql_import: true,
        supports_transfer: true,
        supports_tls: true,
        supports_ssh_tunnel: true,
        supports_aws_iam: false,
        supports_file_encryption: false,
    },
};

const TRINO_PRESTO_SQL: SqlSyntaxSpec = SqlSyntaxSpec {
    quote_style: IdentQuoteStyle::DoubleQuote,
    pagination: PaginationStyle::LimitOffset,
    hidden_row_id: HiddenRowId::None,
    param_style: BindParamStyle::QuestionMark,
    supports_dml_limit_one: false,
    empty_insert_syntax: EmptyInsertSyntax::DefaultValues,
    max_bind_params: 60_000,
    parser_dialect: SqlParserDialectKind::Trino,
    ddl_transactional: false,
    ddl_sync_group: None,
    type_family_group: Some(TypeFamilyGroup::Trino),
    case_insensitive_unquoted_idents: true,
    json_stored_as_text: false,
    supports_ilike: false,
    supports_dollar_quoting: false,
    supports_delimiter_directive: false,
    supports_hash_comments: false,
    supports_truncate: true,
    extra_dangerous_functions: &[],
};

const TRINO_PRESTO_FEATURES: EngineFeatures = EngineFeatures {
    supports_ddl_editor: true,
    supports_schema_sync: false,
    supports_row_sync: false,
    supports_explain: true,
    supports_explain_analyze: true,
    supports_sessions: true,
    supports_users_roles: false,
    supports_maintenance: false,
    supports_backup_restore: false,
    supports_interactive_cli: true,
    supports_sql_import: true,
    supports_transfer: true,
    supports_tls: true,
    supports_ssh_tunnel: true,
    supports_aws_iam: false,
    supports_file_encryption: false,
};

pub(crate) const TRINO_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::Trino,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "Trino",
    short_badge: "TR",
    category: EngineCategory::Analytics,
    aliases: &["trino", "tr"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Server,
    default_port: Some(8080),
    default_host: Some("127.0.0.1"),
    implicit_default_database: None,
    uses_schema_namespace: true,
    default_schema: Some("default"),
    url_schemes: &["trino", "trinos"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(TRINO_PRESTO_SQL),
    server_extra_fields: TRINO_PRESTO_EXTRA_FIELDS,
    options_kind: EngineOptionsKind::TrinoPresto,
    kv_topologies: &[],
    features: TRINO_PRESTO_FEATURES,
};

pub(crate) const PRESTO_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::Presto,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "Presto",
    short_badge: "PR",
    category: EngineCategory::Analytics,
    aliases: &["presto", "prestodb", "pr"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Server,
    default_port: Some(8080),
    default_host: Some("127.0.0.1"),
    implicit_default_database: None,
    uses_schema_namespace: true,
    default_schema: Some("default"),
    url_schemes: &["presto", "prestos"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(TRINO_PRESTO_SQL),
    server_extra_fields: TRINO_PRESTO_EXTRA_FIELDS,
    options_kind: EngineOptionsKind::TrinoPresto,
    kv_topologies: &[],
    features: TRINO_PRESTO_FEATURES,
};

pub(crate) const DRUID_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::Druid,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "Druid",
    short_badge: "DU",
    category: EngineCategory::Analytics,
    aliases: &["druid", "du"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Server,
    default_port: Some(8888),
    default_host: Some("127.0.0.1"),
    implicit_default_database: Some("druid"),
    uses_schema_namespace: false,
    default_schema: None,
    url_schemes: &["druid", "druids"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(SqlSyntaxSpec {
        quote_style: IdentQuoteStyle::DoubleQuote,
        pagination: PaginationStyle::LimitOffset,
        hidden_row_id: HiddenRowId::None,
        param_style: BindParamStyle::QuestionMark,
        supports_dml_limit_one: false,
        empty_insert_syntax: EmptyInsertSyntax::DefaultValues,
        max_bind_params: 60_000,
        parser_dialect: SqlParserDialectKind::Generic,
        ddl_transactional: false,
        ddl_sync_group: None,
        type_family_group: Some(TypeFamilyGroup::Druid),
        case_insensitive_unquoted_idents: false,
        json_stored_as_text: false,
        supports_ilike: false,
        supports_dollar_quoting: false,
        supports_delimiter_directive: false,
        supports_hash_comments: false,
        supports_truncate: false,
        extra_dangerous_functions: &["extern"],
    }),
    server_extra_fields: DRUID_EXTRA_FIELDS,
    options_kind: EngineOptionsKind::Druid,
    kv_topologies: &[],
    features: EngineFeatures {
        supports_ddl_editor: false,
        supports_schema_sync: false,
        supports_row_sync: false,
        supports_explain: true,
        supports_explain_analyze: false,
        supports_sessions: true,
        supports_users_roles: false,
        supports_maintenance: false,
        supports_backup_restore: false,
        supports_interactive_cli: false,
        supports_sql_import: true,
        supports_transfer: true,
        supports_tls: true,
        supports_ssh_tunnel: true,
        supports_aws_iam: false,
        supports_file_encryption: false,
    },
};

pub(crate) const PINOT_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::Pinot,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "Pinot",
    short_badge: "PN",
    category: EngineCategory::Analytics,
    aliases: &["pinot", "pn"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Server,
    default_port: Some(8099),
    default_host: Some("127.0.0.1"),
    implicit_default_database: Some("default"),
    uses_schema_namespace: false,
    default_schema: None,
    url_schemes: &["pinot", "pinots"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(SqlSyntaxSpec {
        quote_style: IdentQuoteStyle::DoubleQuote,
        pagination: PaginationStyle::LimitOffset,
        hidden_row_id: HiddenRowId::None,
        param_style: BindParamStyle::QuestionMark,
        supports_dml_limit_one: false,
        empty_insert_syntax: EmptyInsertSyntax::DefaultValues,
        max_bind_params: 60_000,
        parser_dialect: SqlParserDialectKind::Generic,
        ddl_transactional: false,
        ddl_sync_group: None,
        type_family_group: Some(TypeFamilyGroup::Pinot),
        case_insensitive_unquoted_idents: false,
        json_stored_as_text: false,
        supports_ilike: false,
        supports_dollar_quoting: false,
        supports_delimiter_directive: false,
        supports_hash_comments: false,
        supports_truncate: false,
        extra_dangerous_functions: &[],
    }),
    server_extra_fields: PINOT_EXTRA_FIELDS,
    options_kind: EngineOptionsKind::Pinot,
    kv_topologies: &[],
    features: EngineFeatures {
        supports_ddl_editor: false,
        supports_schema_sync: false,
        supports_row_sync: false,
        supports_explain: true,
        supports_explain_analyze: false,
        supports_sessions: false,
        supports_users_roles: false,
        supports_maintenance: false,
        supports_backup_restore: false,
        supports_interactive_cli: false,
        supports_sql_import: false,
        supports_transfer: true,
        supports_tls: true,
        supports_ssh_tunnel: true,
        supports_aws_iam: false,
        supports_file_encryption: false,
    },
};

const SNOWFLAKE_FORM: CloudFormSpec = CloudFormSpec {
    fields: &[
        CloudFieldSpec {
            id: "account",
            label: "Account",
            placeholder: "myorg-myaccount",
            help: Some("Snowflake account identifier (e.g. myorg-myaccount or xy12345.us-east-1)."),
            kind: CloudFieldKind::Text,
            required: true,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "warehouse",
            label: "Warehouse (optional)",
            placeholder: "COMPUTE_WH",
            help: None,
            kind: CloudFieldKind::Text,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "database",
            label: "Database (optional)",
            placeholder: "ANALYTICS",
            help: None,
            kind: CloudFieldKind::Text,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "schema",
            label: "Schema (optional)",
            placeholder: "PUBLIC",
            help: None,
            kind: CloudFieldKind::Text,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "role",
            label: "Role (optional)",
            placeholder: "ANALYST",
            help: None,
            kind: CloudFieldKind::Text,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "username",
            label: "Username",
            placeholder: "ALICE",
            help: None,
            kind: CloudFieldKind::Text,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "password",
            label: "Password",
            placeholder: "",
            help: None,
            kind: CloudFieldKind::Secret,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "private_key_pem",
            label: "Private Key (PKCS#8 PEM)",
            placeholder: "-----BEGIN PRIVATE KEY-----",
            help: Some("Unencrypted PKCS#8 RSA private key PEM (`-----BEGIN PRIVATE KEY-----`)."),
            kind: CloudFieldKind::MultilineSecret,
            required: false,
            default_value: None,
            file_picker: true,
        },
        CloudFieldSpec {
            id: "private_key_passphrase",
            label: "Private Key Passphrase (optional)",
            placeholder: "",
            help: None,
            kind: CloudFieldKind::Secret,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "access_token",
            label: "Programmatic Access Token (PAT)",
            placeholder: "",
            help: None,
            kind: CloudFieldKind::Secret,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "oauth_client_id",
            label: "OAuth Client ID",
            placeholder: "",
            help: None,
            kind: CloudFieldKind::Text,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "client_secret",
            label: "OAuth Client Secret (optional)",
            placeholder: "",
            help: None,
            kind: CloudFieldKind::Secret,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "oauth_redirect_port",
            label: "Redirect Port (optional)",
            placeholder: "Auto (ephemeral)",
            help: None,
            kind: CloudFieldKind::Port,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "oauth_scope",
            label: "OAuth Scope (optional)",
            placeholder: "session:role:ANALYST",
            help: None,
            kind: CloudFieldKind::Text,
            required: false,
            default_value: None,
            file_picker: false,
        },
    ],
    auth_modes: &[
        CloudAuthModeSpec {
            id: "key_pair",
            label: "Key-Pair (RSA JWT)",
            visible_fields: &[
                "account",
                "username",
                "private_key_pem",
                "private_key_passphrase",
                "warehouse",
                "database",
                "schema",
                "role",
            ],
            required_fields: &["account", "username", "private_key_pem"],
            uses_interactive_oauth: false,
            description: Some("Signs a short-lived RS256 JWT using your Snowflake RSA key pair."),
        },
        CloudAuthModeSpec {
            id: "pat",
            label: "Programmatic Access Token (PAT)",
            visible_fields: &["account", "access_token", "warehouse", "database", "schema", "role"],
            required_fields: &["account", "access_token"],
            uses_interactive_oauth: false,
            description: None,
        },
        CloudAuthModeSpec {
            id: "browser_sso",
            label: "Browser SSO (ExternalBrowser)",
            visible_fields: &[
                "account",
                "username",
                "oauth_redirect_port",
                "warehouse",
                "database",
                "schema",
                "role",
            ],
            required_fields: &["account"],
            uses_interactive_oauth: true,
            description: Some("Authenticates in your system browser via Snowflake ExternalBrowser SSO."),
        },
        CloudAuthModeSpec {
            id: "oauth_pkce",
            label: "OAuth 2.0 (PKCE)",
            visible_fields: &[
                "account",
                "oauth_client_id",
                "client_secret",
                "oauth_redirect_port",
                "oauth_scope",
                "warehouse",
                "database",
                "schema",
                "role",
            ],
            required_fields: &["account", "oauth_client_id"],
            uses_interactive_oauth: true,
            description: None,
        },
        CloudAuthModeSpec {
            id: "password",
            label: "Password (Legacy)",
            visible_fields: &[
                "account",
                "username",
                "password",
                "warehouse",
                "database",
                "schema",
                "role",
            ],
            required_fields: &["account", "username", "password"],
            uses_interactive_oauth: false,
            description: Some(
                "Legacy password auth; prefer Key-Pair, PAT, or Browser SSO for MFA-enforced accounts.",
            ),
        },
    ],
    supports_tunnel: false,
};

pub(crate) const SNOWFLAKE_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::Snowflake,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "Snowflake",
    short_badge: "SF",
    category: EngineCategory::Analytics,
    aliases: &["snowflake", "sf"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Cloud(&SNOWFLAKE_FORM),
    default_port: Some(443),
    default_host: None,
    implicit_default_database: None,
    uses_schema_namespace: true,
    default_schema: Some("PUBLIC"),
    url_schemes: &["snowflake"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(SqlSyntaxSpec {
        quote_style: IdentQuoteStyle::DoubleQuote,
        pagination: PaginationStyle::LimitOffset,
        hidden_row_id: HiddenRowId::None,
        param_style: BindParamStyle::QuestionMark,
        supports_dml_limit_one: false,
        empty_insert_syntax: EmptyInsertSyntax::DefaultValues,
        max_bind_params: 60_000,
        parser_dialect: SqlParserDialectKind::Snowflake,
        ddl_transactional: false,
        ddl_sync_group: None,
        type_family_group: Some(TypeFamilyGroup::Snowflake),
        case_insensitive_unquoted_idents: true,
        json_stored_as_text: false,
        supports_ilike: true,
        supports_dollar_quoting: true,
        supports_delimiter_directive: false,
        supports_hash_comments: false,
        supports_truncate: true,
        extra_dangerous_functions: &[],
    }),
    server_extra_fields: &[],
    options_kind: EngineOptionsKind::Snowflake,
    kv_topologies: &[],
    features: EngineFeatures {
        supports_ddl_editor: true,
        supports_schema_sync: false,
        supports_row_sync: false,
        supports_explain: true,
        supports_explain_analyze: false,
        supports_sessions: true,
        supports_users_roles: false,
        supports_maintenance: false,
        supports_backup_restore: false,
        supports_interactive_cli: true,
        supports_sql_import: true,
        supports_transfer: true,
        supports_tls: true,
        supports_ssh_tunnel: false,
        supports_aws_iam: false,
        supports_file_encryption: false,
    },
};

const BIGQUERY_FORM: CloudFormSpec = CloudFormSpec {
    fields: &[
        CloudFieldSpec {
            id: "project_id",
            label: "Project ID",
            placeholder: "my-gcp-project",
            help: None,
            kind: CloudFieldKind::Text,
            required: true,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "location",
            label: "Location (optional)",
            placeholder: "US",
            help: Some("Processing location / region (e.g. US, EU, us-central1)."),
            kind: CloudFieldKind::Text,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "max_bytes_billed",
            label: "Max Bytes Billed (optional)",
            placeholder: "e.g. 1073741824 (1 GiB)",
            help: Some("Optional query scan guardrail in bytes (unset = no cap)"),
            kind: CloudFieldKind::Integer,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "service_account_path",
            label: "Service Account Key Path (optional)",
            placeholder: "/path/to/service-account.json",
            help: Some("Optional path to a local Google Service Account JSON file."),
            kind: CloudFieldKind::FilePath,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "service_account_json",
            label: "Service Account JSON",
            placeholder: "{\"type\": \"service_account\", ...}",
            help: Some("Paste Service Account JSON or load a key file with Browse…"),
            kind: CloudFieldKind::MultilineSecret,
            required: false,
            default_value: None,
            file_picker: true,
        },
        CloudFieldSpec {
            id: "oauth_client_id",
            label: "OAuth Client ID",
            placeholder: "123456.apps.googleusercontent.com",
            help: None,
            kind: CloudFieldKind::Text,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "client_secret",
            label: "OAuth Client Secret",
            placeholder: "",
            help: Some("Required by Google Desktop OAuth2 token endpoint."),
            kind: CloudFieldKind::Secret,
            required: false,
            default_value: None,
            file_picker: false,
        },
    ],
    auth_modes: &[
        CloudAuthModeSpec {
            id: "service_account_json",
            label: "Service Account JSON",
            visible_fields: &[
                "project_id",
                "service_account_json",
                "service_account_path",
                "location",
                "max_bytes_billed",
            ],
            required_fields: &["project_id"],
            uses_interactive_oauth: false,
            description: None,
        },
        CloudAuthModeSpec {
            id: "google_adc",
            label: "Google Application Default Credentials (ADC)",
            visible_fields: &["project_id", "location", "max_bytes_billed"],
            required_fields: &["project_id"],
            uses_interactive_oauth: false,
            description: Some(
                "Uses GOOGLE_APPLICATION_CREDENTIALS, gcloud ADC, or `gcloud auth print-access-token`.",
            ),
        },
        CloudAuthModeSpec {
            id: "oauth_pkce",
            label: "Google OAuth 2.0 (Browser PKCE)",
            visible_fields: &[
                "project_id",
                "oauth_client_id",
                "client_secret",
                "location",
                "max_bytes_billed",
            ],
            required_fields: &["project_id", "oauth_client_id", "client_secret"],
            uses_interactive_oauth: true,
            description: Some(
                "Google Desktop OAuth2 PKCE requires both Client ID and Client Secret (or use Google ADC / Service Account JSON).",
            ),
        },
    ],
    supports_tunnel: false,
};

pub(crate) const BIGQUERY_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::BigQuery,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "BigQuery",
    short_badge: "BQ",
    category: EngineCategory::Analytics,
    aliases: &["bigquery", "google bigquery", "bq"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Cloud(&BIGQUERY_FORM),
    default_port: Some(443),
    default_host: None,
    implicit_default_database: None,
    uses_schema_namespace: false,
    default_schema: None,
    url_schemes: &["bigquery", "bq"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(SqlSyntaxSpec {
        quote_style: IdentQuoteStyle::Backtick,
        pagination: PaginationStyle::LimitOffset,
        hidden_row_id: HiddenRowId::None,
        param_style: BindParamStyle::QuestionMark,
        supports_dml_limit_one: false,
        empty_insert_syntax: EmptyInsertSyntax::DefaultValues,
        max_bind_params: 60_000,
        parser_dialect: SqlParserDialectKind::BigQuery,
        ddl_transactional: false,
        ddl_sync_group: None,
        type_family_group: Some(TypeFamilyGroup::BigQuery),
        case_insensitive_unquoted_idents: true,
        json_stored_as_text: false,
        supports_ilike: false,
        supports_dollar_quoting: false,
        supports_delimiter_directive: false,
        supports_hash_comments: true,
        supports_truncate: true,
        extra_dangerous_functions: &[],
    }),
    server_extra_fields: &[],
    options_kind: EngineOptionsKind::BigQuery,
    kv_topologies: &[],
    features: EngineFeatures {
        supports_ddl_editor: true,
        supports_schema_sync: false,
        supports_row_sync: false,
        supports_explain: true,
        supports_explain_analyze: true,
        supports_sessions: true,
        supports_users_roles: false,
        supports_maintenance: false,
        supports_backup_restore: false,
        supports_interactive_cli: true,
        supports_sql_import: true,
        supports_transfer: true,
        supports_tls: true,
        supports_ssh_tunnel: false,
        supports_aws_iam: false,
        supports_file_encryption: false,
    },
};

const DATABRICKS_FORM: CloudFormSpec = CloudFormSpec {
    fields: &[
        CloudFieldSpec {
            id: "workspace_host",
            label: "Workspace Host",
            placeholder: "adb-1234567890.12.azuredatabricks.net",
            help: None,
            kind: CloudFieldKind::Text,
            required: true,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "http_path",
            label: "HTTP Path",
            placeholder: "/sql/1.0/warehouses/...",
            help: None,
            kind: CloudFieldKind::Text,
            required: true,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "catalog",
            label: "Catalog (optional)",
            placeholder: "main",
            help: None,
            kind: CloudFieldKind::Text,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "schema",
            label: "Schema (optional)",
            placeholder: "default",
            help: None,
            kind: CloudFieldKind::Text,
            required: false,
            default_value: Some("default"),
            file_picker: false,
        },
        CloudFieldSpec {
            id: "access_token",
            label: "Personal Access Token (PAT)",
            placeholder: "dapi...",
            help: None,
            kind: CloudFieldKind::Secret,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "oauth_client_id",
            label: "OAuth Client ID",
            placeholder: "",
            help: Some("Leave blank in U2M PKCE mode to use `databricks-cli`."),
            kind: CloudFieldKind::Text,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "client_secret",
            label: "OAuth Client Secret",
            placeholder: "",
            help: None,
            kind: CloudFieldKind::Secret,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "oauth_redirect_port",
            label: "Redirect Port (optional)",
            placeholder: "8020",
            help: None,
            kind: CloudFieldKind::Port,
            required: false,
            default_value: None,
            file_picker: false,
        },
    ],
    auth_modes: &[
        CloudAuthModeSpec {
            id: "pat",
            label: "Personal Access Token (PAT)",
            visible_fields: &["workspace_host", "http_path", "access_token", "catalog", "schema"],
            required_fields: &["workspace_host", "http_path", "access_token"],
            uses_interactive_oauth: false,
            description: None,
        },
        CloudAuthModeSpec {
            id: "oauth_m2m",
            label: "OAuth 2.0 Service Principal (M2M)",
            visible_fields: &[
                "workspace_host",
                "http_path",
                "oauth_client_id",
                "client_secret",
                "catalog",
                "schema",
            ],
            required_fields: &["workspace_host", "http_path", "oauth_client_id", "client_secret"],
            uses_interactive_oauth: false,
            description: None,
        },
        CloudAuthModeSpec {
            id: "oauth_u2m_pkce",
            label: "OAuth 2.0 User-to-Machine (Browser PKCE)",
            visible_fields: &[
                "workspace_host",
                "http_path",
                "oauth_client_id",
                "client_secret",
                "oauth_redirect_port",
                "catalog",
                "schema",
            ],
            required_fields: &["workspace_host", "http_path"],
            uses_interactive_oauth: true,
            description: Some(
                "Uses OIDC discovery on your Databricks workspace with loopback PKCE callback.",
            ),
        },
    ],
    supports_tunnel: false,
};

pub(crate) const DATABRICKS_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::Databricks,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "Databricks",
    short_badge: "DB",
    category: EngineCategory::Analytics,
    aliases: &["databricks", "databricks sql", "db"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Cloud(&DATABRICKS_FORM),
    default_port: Some(443),
    default_host: None,
    implicit_default_database: None,
    uses_schema_namespace: true,
    default_schema: Some("default"),
    url_schemes: &["databricks"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(SqlSyntaxSpec {
        quote_style: IdentQuoteStyle::Backtick,
        pagination: PaginationStyle::LimitOffset,
        hidden_row_id: HiddenRowId::None,
        param_style: BindParamStyle::QuestionMark,
        supports_dml_limit_one: false,
        empty_insert_syntax: EmptyInsertSyntax::DefaultValues,
        max_bind_params: 60_000,
        parser_dialect: SqlParserDialectKind::Databricks,
        ddl_transactional: false,
        ddl_sync_group: None,
        type_family_group: Some(TypeFamilyGroup::Databricks),
        case_insensitive_unquoted_idents: true,
        json_stored_as_text: false,
        supports_ilike: true,
        supports_dollar_quoting: false,
        supports_delimiter_directive: false,
        supports_hash_comments: false,
        supports_truncate: true,
        extra_dangerous_functions: &[],
    }),
    server_extra_fields: &[],
    options_kind: EngineOptionsKind::Databricks,
    kv_topologies: &[],
    features: EngineFeatures {
        supports_ddl_editor: true,
        supports_schema_sync: false,
        supports_row_sync: false,
        supports_explain: true,
        supports_explain_analyze: false,
        supports_sessions: true,
        supports_users_roles: false,
        supports_maintenance: false,
        supports_backup_restore: false,
        supports_interactive_cli: true,
        supports_sql_import: true,
        supports_transfer: true,
        supports_tls: true,
        supports_ssh_tunnel: false,
        supports_aws_iam: false,
        supports_file_encryption: false,
    },
};

const ATHENA_FORM: CloudFormSpec = CloudFormSpec {
    fields: &[
        CloudFieldSpec {
            id: "region",
            label: "AWS Region",
            placeholder: "us-east-1",
            help: None,
            kind: CloudFieldKind::Text,
            required: true,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "workgroup",
            label: "Workgroup",
            placeholder: "primary",
            help: None,
            kind: CloudFieldKind::Text,
            required: true,
            default_value: Some("primary"),
            file_picker: false,
        },
        CloudFieldSpec {
            id: "s3_output_location",
            label: "S3 Output Location",
            placeholder: "s3://my-athena-results/prefix/",
            help: Some("Optional when the WorkGroup enforces an output location (must start with s3://)"),
            kind: CloudFieldKind::Text,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "catalog",
            label: "Data Catalog (optional)",
            placeholder: "AwsDataCatalog",
            help: None,
            kind: CloudFieldKind::Text,
            required: false,
            default_value: Some("AwsDataCatalog"),
            file_picker: false,
        },
        CloudFieldSpec {
            id: "aws_profile",
            label: "AWS Profile",
            placeholder: "default",
            help: None,
            kind: CloudFieldKind::Text,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "aws_access_key_id",
            label: "AWS Access Key ID",
            placeholder: "AKIA...",
            help: None,
            kind: CloudFieldKind::Secret,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "aws_secret_access_key",
            label: "AWS Secret Access Key",
            placeholder: "",
            help: None,
            kind: CloudFieldKind::Secret,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "aws_session_token",
            label: "AWS Session Token (optional)",
            placeholder: "",
            help: None,
            kind: CloudFieldKind::Secret,
            required: false,
            default_value: None,
            file_picker: false,
        },
    ],
    auth_modes: &[
        CloudAuthModeSpec {
            id: "profile",
            label: "AWS Profile",
            visible_fields: &[
                "region",
                "workgroup",
                "s3_output_location",
                "catalog",
                "aws_profile",
            ],
            required_fields: &["region", "workgroup", "aws_profile"],
            uses_interactive_oauth: false,
            description: None,
        },
        CloudAuthModeSpec {
            id: "env",
            label: "Environment Variables",
            visible_fields: &["region", "workgroup", "s3_output_location", "catalog"],
            required_fields: &["region", "workgroup"],
            uses_interactive_oauth: false,
            description: Some(
                "Reads AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY, and optional AWS_SESSION_TOKEN from the environment.",
            ),
        },
        CloudAuthModeSpec {
            id: "static_keys",
            label: "Static Access Keys",
            visible_fields: &[
                "region",
                "workgroup",
                "s3_output_location",
                "catalog",
                "aws_access_key_id",
                "aws_secret_access_key",
                "aws_session_token",
            ],
            required_fields: &[
                "region",
                "workgroup",
                "aws_access_key_id",
                "aws_secret_access_key",
            ],
            uses_interactive_oauth: false,
            description: None,
        },
        CloudAuthModeSpec {
            id: "cli_sso",
            label: "AWS CLI SSO / Credential Process",
            visible_fields: &[
                "region",
                "workgroup",
                "s3_output_location",
                "catalog",
                "aws_profile",
            ],
            required_fields: &["region", "workgroup"],
            uses_interactive_oauth: false,
            description: Some(
                "Resolves temporary credentials via `aws configure export-credentials --format process`.",
            ),
        },
    ],
    supports_tunnel: false,
};

pub(crate) const ATHENA_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::Athena,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "Athena",
    short_badge: "AT",
    category: EngineCategory::Analytics,
    aliases: &["athena", "amazon athena", "at"],
    data_model: DataModel::Tabular,
    classifier: ClassifierKind::Sql,
    form_kind: ConnectionFormKind::Cloud(&ATHENA_FORM),
    default_port: Some(443),
    default_host: None,
    implicit_default_database: None,
    uses_schema_namespace: false,
    default_schema: None,
    url_schemes: &["athena"],
    filter_syntax: FilterSyntax::SqlWhere,
    sql: Some(SqlSyntaxSpec {
        quote_style: IdentQuoteStyle::DoubleQuote,
        pagination: PaginationStyle::LimitOffset,
        hidden_row_id: HiddenRowId::None,
        param_style: BindParamStyle::QuestionMark,
        supports_dml_limit_one: false,
        empty_insert_syntax: EmptyInsertSyntax::DefaultValues,
        max_bind_params: 60_000,
        parser_dialect: SqlParserDialectKind::Trino,
        ddl_transactional: false,
        ddl_sync_group: None,
        type_family_group: Some(TypeFamilyGroup::Trino),
        case_insensitive_unquoted_idents: true,
        json_stored_as_text: false,
        supports_ilike: false,
        supports_dollar_quoting: false,
        supports_delimiter_directive: false,
        supports_hash_comments: false,
        supports_truncate: false,
        extra_dangerous_functions: &["unload", "msck"],
    }),
    server_extra_fields: &[],
    options_kind: EngineOptionsKind::Athena,
    kv_topologies: &[],
    features: EngineFeatures {
        supports_ddl_editor: true,
        supports_schema_sync: false,
        supports_row_sync: false,
        supports_explain: true,
        supports_explain_analyze: false,
        supports_sessions: false,
        supports_users_roles: false,
        supports_maintenance: false,
        supports_backup_restore: false,
        supports_interactive_cli: false,
        supports_sql_import: true,
        supports_transfer: true,
        supports_tls: true,
        supports_ssh_tunnel: false,
        supports_aws_iam: false,
        supports_file_encryption: false,
    },
};

const MONGODB_EXTRA_FIELDS: &[ExtraFieldSpec] = &[
    ExtraFieldSpec {
        id: "use_srv",
        label: "SRV DNS discovery (mongodb+srv)",
        placeholder: "false",
        help: Some(
            "Set to true for mongodb+srv:// cluster hostnames (cannot combine with explicit port, additional hosts, or SSH tunnel).",
        ),
        kind: CloudFieldKind::Text,
        required: false,
        default_value: None,
    },
    ExtraFieldSpec {
        id: "additional_hosts",
        label: "Additional hosts (optional)",
        placeholder: "host2:27017, host3:27017",
        help: Some("Comma-separated replica set or mongos seed hosts (host:port)."),
        kind: CloudFieldKind::Text,
        required: false,
        default_value: None,
    },
    ExtraFieldSpec {
        id: "auth_source",
        label: "Auth source (optional)",
        placeholder: "admin",
        help: Some("Authentication database (defaults to target database or admin)."),
        kind: CloudFieldKind::Text,
        required: false,
        default_value: None,
    },
    ExtraFieldSpec {
        id: "replica_set",
        label: "Replica set (optional)",
        placeholder: "rs0",
        help: Some("Replica set name for multi-host or replica-set discovery."),
        kind: CloudFieldKind::Text,
        required: false,
        default_value: None,
    },
    ExtraFieldSpec {
        id: "read_preference",
        label: "Read preference (optional)",
        placeholder: "primary",
        help: Some("primary, primaryPreferred, secondary, secondaryPreferred, or nearest."),
        kind: CloudFieldKind::Text,
        required: false,
        default_value: None,
    },
];

pub(crate) const MONGODB_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::MongoDb,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "MongoDB",
    short_badge: "MG",
    category: EngineCategory::DocumentKeyValue,
    aliases: &["mongo", "mongodb", "document"],
    data_model: DataModel::Document,
    classifier: ClassifierKind::MongoMql,
    form_kind: ConnectionFormKind::Server,
    default_port: Some(27017),
    default_host: Some("127.0.0.1"),
    implicit_default_database: Some("test"),
    uses_schema_namespace: false,
    default_schema: None,
    url_schemes: &["mongodb", "mongodb+srv"],
    filter_syntax: FilterSyntax::MongoJson,
    sql: None,
    server_extra_fields: MONGODB_EXTRA_FIELDS,
    options_kind: EngineOptionsKind::MongoDb,
    kv_topologies: &[],
    features: EngineFeatures {
        supports_explain: true,
        supports_explain_analyze: true,
        supports_sessions: true,
        supports_users_roles: true,
        supports_maintenance: true,
        supports_backup_restore: true,
        supports_interactive_cli: true,
        ..NON_SQL_SERVER_FEATURES
    },
};

/// Which of them a form shows is up to `ConnectionForm::shows_extra_field` in `manta-app`.
const REDIS_EXTRA_FIELDS: &[ExtraFieldSpec] = &[
    ExtraFieldSpec {
        id: "topology",
        label: "Topology",
        placeholder: "",
        help: None,
        kind: CloudFieldKind::Select(&[
            ("standalone", "Standalone"),
            ("cluster", "Cluster"),
            ("sentinel", "Sentinel"),
        ]),
        required: false,
        default_value: None,
    },
    ExtraFieldSpec {
        id: "extra_nodes",
        label: "Other nodes (optional)",
        placeholder: "host2:port, host3:port",
        help: Some("Separate them with commas. They are tried when the first one does not answer."),
        kind: CloudFieldKind::Text,
        required: false,
        default_value: None,
    },
    ExtraFieldSpec {
        id: "sentinel_master",
        label: "Master name",
        placeholder: "mymaster",
        help: None,
        kind: CloudFieldKind::Text,
        required: false,
        default_value: None,
    },
    ExtraFieldSpec {
        id: "sentinel_uses_auth",
        label: "Sign in to the Sentinels with the same user and password",
        placeholder: "",
        help: None,
        kind: CloudFieldKind::Toggle,
        required: false,
        default_value: None,
    },
    ExtraFieldSpec {
        id: "key_separator",
        label: "Key separator (optional)",
        placeholder: ":",
        help: Some(
            "Splits key names into folders. Key tabs that are open keep the separator they started \
             with.",
        ),
        kind: CloudFieldKind::Text,
        required: false,
        default_value: None,
    },
];

pub(crate) const REDIS_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::Redis,
    release_status: ReleaseStatus::ReleaseComplete,
    label: "Redis",
    short_badge: "RD",
    category: EngineCategory::DocumentKeyValue,
    aliases: &["redis", "kv"],
    data_model: DataModel::KeyValue,
    classifier: ClassifierKind::RedisCli,
    form_kind: ConnectionFormKind::Server,
    default_port: Some(6379),
    default_host: Some("127.0.0.1"),
    implicit_default_database: Some("db0"),
    uses_schema_namespace: false,
    default_schema: None,
    url_schemes: &["redis", "rediss"],
    filter_syntax: FilterSyntax::RedisGlob,
    sql: None,
    server_extra_fields: REDIS_EXTRA_FIELDS,
    options_kind: EngineOptionsKind::Redis,
    kv_topologies: &[KvTopology::Standalone, KvTopology::Cluster, KvTopology::Sentinel],
    features: EngineFeatures {
        supports_sessions: true,
        supports_users_roles: true,
        supports_maintenance: true,
        supports_backup_restore: true,
        supports_interactive_cli: true,
        ..NON_SQL_SERVER_FEATURES
    },
};

pub(crate) const VALKEY_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::Valkey,
    label: "Valkey",
    short_badge: "VK",
    aliases: &["valkey"],
    url_schemes: &["valkey", "valkeys"],
    ..REDIS_SPEC
};

pub(crate) const KEYDB_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::KeyDb,
    label: "KeyDB",
    short_badge: "KD",
    aliases: &["keydb"],
    url_schemes: &["keydb", "keydbs"],
    // Its cluster fails the live tests: writes hang after a takeover (KeyDB 6.3.4).
    kv_topologies: &[KvTopology::Standalone, KvTopology::Sentinel],
    ..REDIS_SPEC
};

pub(crate) const DRAGONFLY_SPEC: EngineSpec = EngineSpec {
    kind: EngineKind::Dragonfly,
    label: "Dragonfly",
    short_badge: "DF",
    aliases: &["dragonfly"],
    url_schemes: &["dragonfly", "dragonflys"],
    kv_topologies: &[KvTopology::Standalone],
    ..REDIS_SPEC
};

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use crate::connection::EngineKind;
    use crate::driver::DataModel;
    use crate::keyvalue::KvTopology;
    use crate::engine_spec::{
        BindParamStyle, ClassifierKind, ConnectionFormKind, DdlSyncGroup, DialectSupport,
        EmptyInsertSyntax, EngineCategory, FilterSyntax, HiddenRowId, IdentQuoteStyle,
        PaginationStyle, ReleaseStatus, SqlParserDialectKind, TypeFamilyGroup,
    };

    #[test]
    fn all_engines_order_and_exhaustive_spec_parity() {
        assert_eq!(
            EngineKind::ALL,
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

        let mut seen_schemes = HashSet::new();
        let mut covered = 0usize;

        for &engine in EngineKind::ALL {
            match engine {
                EngineKind::Postgres
                | EngineKind::MySql
                | EngineKind::MariaDb
                | EngineKind::Sqlite
                | EngineKind::MsSql
                | EngineKind::ClickHouse
                | EngineKind::DuckDb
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
                | EngineKind::Dragonfly => covered += 1,
            }

            let spec = engine.spec();
            assert_eq!(spec.kind, engine);
            assert_eq!(spec.data_model, engine.data_model());
            assert_eq!(spec.short_badge, engine.short_badge());
            assert_eq!(
                spec.implicit_default_database,
                engine.implicit_default_database()
            );
            assert!(!spec.label.is_empty(), "{engine:?} has empty label");
            assert!(!spec.aliases.is_empty(), "{engine:?} has empty aliases");
            assert!(
                !spec.url_schemes.is_empty(),
                "{engine:?} has empty url_schemes"
            );
            for &scheme in spec.url_schemes {
                assert!(
                    seen_schemes.insert(scheme),
                    "duplicate url scheme {scheme} on {engine:?}"
                );
            }
            assert_eq!(
                spec.sql.is_some(),
                spec.classifier == ClassifierKind::Sql,
                "{engine:?} sql/classifier mismatch"
            );
        }

        assert_eq!(covered, 24);
    }

    #[test]
    fn engine_kind_serde_pascal_case_unchanged() {
        let cases = [
            (EngineKind::Postgres, "\"Postgres\""),
            (EngineKind::MySql, "\"MySql\""),
            (EngineKind::MariaDb, "\"MariaDb\""),
            (EngineKind::Sqlite, "\"Sqlite\""),
            (EngineKind::MsSql, "\"MsSql\""),
            (EngineKind::ClickHouse, "\"ClickHouse\""),
            (EngineKind::DuckDb, "\"DuckDb\""),
            (EngineKind::Redshift, "\"Redshift\""),
            (EngineKind::Doris, "\"Doris\""),
            (EngineKind::StarRocks, "\"StarRocks\""),
            (EngineKind::QuestDb, "\"QuestDb\""),
            (EngineKind::Trino, "\"Trino\""),
            (EngineKind::Presto, "\"Presto\""),
            (EngineKind::Druid, "\"Druid\""),
            (EngineKind::Pinot, "\"Pinot\""),
            (EngineKind::Snowflake, "\"Snowflake\""),
            (EngineKind::BigQuery, "\"BigQuery\""),
            (EngineKind::Databricks, "\"Databricks\""),
            (EngineKind::Athena, "\"Athena\""),
            (EngineKind::MongoDb, "\"MongoDb\""),
            (EngineKind::Redis, "\"Redis\""),
            (EngineKind::Valkey, "\"Valkey\""),
            (EngineKind::KeyDb, "\"KeyDb\""),
            (EngineKind::Dragonfly, "\"Dragonfly\""),
        ];
        for (engine, expected_json) in cases {
            let json = serde_json::to_string(&engine).unwrap();
            assert_eq!(json, expected_json);
            let round_trip: EngineKind = serde_json::from_str(&json).unwrap();
            assert_eq!(round_trip, engine);
        }
    }

    #[test]
    fn mssql_and_postgres_enable_schema_namespaces() {
        let pg = EngineKind::Postgres.spec();
        assert!(pg.uses_schema_namespace);
        assert_eq!(pg.default_schema, Some("public"));

        let rs = EngineKind::Redshift.spec();
        assert!(rs.uses_schema_namespace);
        assert_eq!(rs.default_schema, Some("public"));

        let mssql = EngineKind::MsSql.spec();
        assert!(mssql.uses_schema_namespace);
        assert_eq!(mssql.default_schema, Some("dbo"));

        for engine in [EngineKind::Trino, EngineKind::Presto] {
            let spec = engine.spec();
            assert!(spec.uses_schema_namespace, "{engine:?}");
            assert_eq!(spec.default_schema, Some("default"), "{engine:?}");
        }

        for engine in [
            EngineKind::MySql,
            EngineKind::MariaDb,
            EngineKind::Sqlite,
            EngineKind::DuckDb,
            EngineKind::ClickHouse,
            EngineKind::Doris,
            EngineKind::StarRocks,
            EngineKind::QuestDb,
            EngineKind::Druid,
            EngineKind::Pinot,
            EngineKind::MongoDb,
            EngineKind::Redis,
            EngineKind::Valkey,
            EngineKind::KeyDb,
            EngineKind::Dragonfly,
        ] {
            let spec = engine.spec();
            assert!(!spec.uses_schema_namespace, "{engine:?}");
            assert_eq!(spec.default_schema, None, "{engine:?}");
        }
    }

    #[test]
    fn dialect_support_helpers_distinguish_three_states() {
        trait DummyDialect {
            fn id(&self) -> &'static str;
        }
        struct PgDummy;
        impl DummyDialect for PgDummy {
            fn id(&self) -> &'static str {
                "pg"
            }
        }
        static PG_DUMMY: PgDummy = PgDummy;

        fn assert_copy_clone<C: Copy + Clone>(v: C) -> C {
            v
        }

        let supported: DialectSupport<dyn DummyDialect> = DialectSupport::Supported(&PG_DUMMY);
        let copied = assert_copy_clone(supported);
        assert!(copied.is_supported());
        assert!(!copied.is_todo());
        assert_eq!(copied.as_supported().unwrap().id(), "pg");
        assert!(format!("{supported:?}").contains("Supported"));

        let na: DialectSupport<dyn DummyDialect> = DialectSupport::NotApplicable("non-relational");
        assert!(!na.is_supported());
        assert!(!na.is_todo());
        assert!(na.as_supported().is_none());
        assert!(format!("{na:?}").contains("non-relational"));

        let todo: DialectSupport<dyn DummyDialect> = DialectSupport::Todo("pending impl");
        assert!(!todo.is_supported());
        assert!(todo.is_todo());
        assert!(todo.as_supported().is_none());
        assert!(format!("{todo:?}").contains("pending impl"));
    }

    #[test]
    fn spec_values_match_existing_engine_contracts() {
        // Release statuses
        for e in [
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
            assert_eq!(e.spec().release_status, ReleaseStatus::ReleaseComplete);
        }
        assert_eq!(EngineKind::MsSql.spec().release_status, ReleaseStatus::InProgress);

        // Categories, forms, ports, data models, filters
        let pg = EngineKind::Postgres.spec();
        assert_eq!(pg.label, "PostgreSQL");
        assert_eq!(pg.category, EngineCategory::Relational);
        assert_eq!(pg.form_kind, ConnectionFormKind::Server);
        assert_eq!(pg.default_port, Some(5432));
        assert_eq!(pg.data_model, DataModel::Tabular);
        assert_eq!(pg.filter_syntax, FilterSyntax::SqlWhere);
        let pg_sql = pg.sql.unwrap();
        assert_eq!(pg_sql.quote_style, IdentQuoteStyle::DoubleQuote);
        assert_eq!(pg_sql.pagination, PaginationStyle::LimitOffset);
        assert_eq!(pg_sql.hidden_row_id, HiddenRowId::PostgresCtid);
        assert_eq!(pg_sql.param_style, BindParamStyle::DollarNumbered);
        assert!(!pg_sql.supports_dml_limit_one);
        assert_eq!(pg_sql.empty_insert_syntax, EmptyInsertSyntax::DefaultValues);
        assert_eq!(pg_sql.max_bind_params, 60_000);
        assert_eq!(pg_sql.parser_dialect, SqlParserDialectKind::Postgres);
        assert!(pg_sql.ddl_transactional);
        assert_eq!(pg_sql.ddl_sync_group, Some(DdlSyncGroup::Postgres));
        assert_eq!(pg_sql.type_family_group, Some(TypeFamilyGroup::Postgres));
        assert!(!pg_sql.case_insensitive_unquoted_idents);
        assert!(!pg_sql.json_stored_as_text);
        assert!(pg_sql.supports_ilike);
        assert!(pg_sql.supports_dollar_quoting);
        assert!(!pg_sql.supports_delimiter_directive);
        assert!(!pg_sql.supports_hash_comments);
        assert!(pg_sql.supports_truncate);
        assert!(pg_sql.extra_dangerous_functions.is_empty());
        assert!(pg.features.supports_explain_analyze);
        assert!(pg.features.supports_aws_iam);
        assert!(pg.features.supports_sessions);
        assert!(pg.features.supports_users_roles);

        // MySQL & MariaDB
        for e in [EngineKind::MySql, EngineKind::MariaDb] {
            let s = e.spec();
            let sql = s.sql.unwrap();
            assert_eq!(s.default_port, Some(3306));
            assert_eq!(sql.quote_style, IdentQuoteStyle::Backtick);
            assert_eq!(sql.param_style, BindParamStyle::QuestionMark);
            assert!(sql.supports_dml_limit_one);
            assert_eq!(
                sql.empty_insert_syntax,
                EmptyInsertSyntax::EmptyParensValues
            );
            assert_eq!(sql.parser_dialect, SqlParserDialectKind::MySql);
            assert!(!sql.ddl_transactional);
            assert_eq!(sql.ddl_sync_group, Some(DdlSyncGroup::MySql));
            assert_eq!(sql.type_family_group, Some(TypeFamilyGroup::MySql));
            assert!(sql.supports_delimiter_directive);
            assert!(sql.supports_hash_comments);
            assert!(s.features.supports_aws_iam);
        }
        assert!(EngineKind::MySql.spec().features.supports_explain_analyze);
        assert!(!EngineKind::MariaDb.spec().features.supports_explain_analyze);

        // SQLite
        let sq = EngineKind::Sqlite.spec();
        assert_eq!(sq.form_kind, ConnectionFormKind::File);
        assert!(!sq.features.supports_tls);
        assert!(sq.features.supports_ssh_tunnel);
        assert!(sq.features.supports_backup_restore);
        assert!(sq.features.supports_interactive_cli);
        let sq_sql = sq.sql.unwrap();
        assert_eq!(sq_sql.hidden_row_id, HiddenRowId::SqliteRowId);
        assert_eq!(sq_sql.max_bind_params, 32_000);
        assert!(sq_sql.ddl_transactional);
        assert!(sq_sql.json_stored_as_text);
        assert!(!sq_sql.supports_truncate);

        // MSSQL
        let ms = EngineKind::MsSql.spec();
        let ms_sql = ms.sql.unwrap();
        assert_eq!(ms_sql.quote_style, IdentQuoteStyle::Bracket);
        assert_eq!(ms_sql.pagination, PaginationStyle::OffsetFetch);
        assert_eq!(ms_sql.param_style, BindParamStyle::AtPNumbered);
        assert_eq!(ms_sql.max_bind_params, 2_000);
        assert_eq!(ms_sql.ddl_sync_group, None);
        assert_eq!(ms_sql.type_family_group, Some(TypeFamilyGroup::MsSql));
        assert!(!ms.features.supports_sql_import);

        // DuckDB
        let dk = EngineKind::DuckDb.spec();
        assert_eq!(dk.form_kind, ConnectionFormKind::File);
        assert!(!dk.features.supports_tls);
        assert!(!dk.features.supports_ssh_tunnel);
        assert!(dk.features.supports_ddl_editor);
        assert!(!dk.features.supports_schema_sync);
        assert!(dk.features.supports_maintenance);
        assert!(dk.features.supports_backup_restore);
        assert!(dk.features.supports_interactive_cli);
        assert!(dk.sql.unwrap().supports_ilike);

        // ClickHouse
        let ch = EngineKind::ClickHouse.spec();
        assert_eq!(ch.sql.unwrap().quote_style, IdentQuoteStyle::Backtick);
        assert_eq!(
            ch.sql.unwrap().type_family_group,
            Some(TypeFamilyGroup::ClickHouse)
        );
        assert!(ch.features.supports_explain);
        assert!(ch.features.supports_transfer);
        assert!(ch.features.supports_ddl_editor);
        assert!(!ch.features.supports_schema_sync);
        assert!(ch.features.supports_sessions);
        assert!(ch.features.supports_users_roles);
        assert!(ch.features.supports_maintenance);
        assert!(!ch.features.supports_backup_restore);
        assert!(ch.features.supports_interactive_cli);
        assert!(!ch.features.supports_sql_import);

        // SQL import matches drivers implementing DriverAdapter::import_sql
        for e in [
            EngineKind::Sqlite,
            EngineKind::Postgres,
            EngineKind::MySql,
            EngineKind::MariaDb,
            EngineKind::DuckDb,
            EngineKind::Redshift,
            EngineKind::Doris,
            EngineKind::StarRocks,
            EngineKind::QuestDb,
            EngineKind::Trino,
            EngineKind::Presto,
            EngineKind::Druid,
            EngineKind::Snowflake,
            EngineKind::BigQuery,
            EngineKind::Databricks,
            EngineKind::Athena,
        ] {
            assert!(e.spec().features.supports_sql_import, "{e:?}");
        }
        assert!(!EngineKind::Pinot.spec().features.supports_sql_import);

        // MongoDB & Redis
        assert_eq!(
            EngineKind::MongoDb.spec().filter_syntax,
            FilterSyntax::MongoJson
        );
        assert_eq!(
            EngineKind::Redis.spec().filter_syntax,
            FilterSyntax::RedisGlob
        );
        assert!(EngineKind::MongoDb.spec().sql.is_none());
        assert!(EngineKind::Redis.spec().sql.is_none());
        assert!(EngineKind::MongoDb.spec().features.supports_explain);
        assert!(EngineKind::MongoDb.spec().features.supports_explain_analyze);
        assert!(EngineKind::MongoDb.spec().features.supports_sessions);
        assert!(EngineKind::MongoDb.spec().features.supports_users_roles);
        assert!(EngineKind::MongoDb.spec().features.supports_maintenance);
        assert!(EngineKind::MongoDb.spec().features.supports_backup_restore);
        assert!(EngineKind::MongoDb.spec().features.supports_interactive_cli);
        assert!(EngineKind::Redis.spec().features.supports_sessions);
        assert!(EngineKind::Redis.spec().features.supports_users_roles);
        assert!(EngineKind::Redis.spec().features.supports_maintenance);
        assert!(EngineKind::Redis.spec().features.supports_backup_restore);
        assert!(EngineKind::Redis.spec().features.supports_interactive_cli);
        assert!(!EngineKind::Redis.spec().features.supports_transfer);

        // Only key-value engines have a topology. A connection without one is to a single server.
        for &engine in EngineKind::ALL {
            let spec = engine.spec();
            assert_eq!(
                spec.kv_topologies.first() == Some(&KvTopology::Standalone),
                spec.data_model == DataModel::KeyValue,
                "{engine:?}"
            );
        }

        // ClickHouse native_port extra field and SQLite file encryption flag
        assert_eq!(ch.options_kind, crate::engine_spec::EngineOptionsKind::ClickHouse);
        assert_eq!(ch.server_extra_fields.len(), 1);
        assert_eq!(ch.server_extra_fields[0].id, "native_port");
        assert_eq!(
            ch.server_extra_fields[0].kind,
            crate::engine_spec::CloudFieldKind::Port
        );
        assert!(!ch.server_extra_fields[0].required);
        assert!(sq.features.supports_file_encryption);
        assert!(!dk.features.supports_file_encryption);
    }

    #[test]
    fn cloud_form_spec_helpers_report_modes_and_secrets() {
        use crate::engine_spec::{
            CloudAuthModeSpec, CloudFieldKind, CloudFieldSpec, CloudFormSpec,
        };

        assert!(CloudFieldKind::Secret.is_secret());
        assert!(CloudFieldKind::MultilineSecret.is_secret());
        assert!(!CloudFieldKind::Text.is_secret());
        assert!(!CloudFieldKind::FilePath.is_secret());
        assert!(!CloudFieldKind::Port.is_secret());
        assert!(!CloudFieldKind::Integer.is_secret());

        static FIELDS: &[CloudFieldSpec] = &[CloudFieldSpec {
            id: "token",
            label: "Token",
            placeholder: "",
            help: None,
            kind: CloudFieldKind::Secret,
            required: true,
            default_value: None,
            file_picker: false,
        }];
        static MODES: &[CloudAuthModeSpec] = &[
            CloudAuthModeSpec {
                id: "pat",
                label: "PAT",
                visible_fields: &["token"],
                required_fields: &["token"],
                uses_interactive_oauth: false,
                description: None,
            },
            CloudAuthModeSpec {
                id: "oauth_pkce",
                label: "OAuth",
                visible_fields: &[],
                required_fields: &[],
                uses_interactive_oauth: true,
                description: None,
            },
        ];
        static CLOUD: CloudFormSpec = CloudFormSpec {
            fields: FIELDS,
            auth_modes: MODES,
            supports_tunnel: false,
        };
        assert!(FIELDS[0].is_secret());
        assert_eq!(CLOUD.default_auth_mode().map(|m| m.id), Some("pat"));
        assert_eq!(CLOUD.auth_mode("oauth_pkce").map(|m| m.label), Some("OAuth"));
        assert!(CLOUD.supports_interactive_oauth());
    }

    #[test]
    fn wave1_engine_specs_have_unique_url_schemes_and_correct_namespaces() {
        let rs = EngineKind::Redshift.spec();
        assert_eq!(rs.category, EngineCategory::Analytics);
        assert_eq!(rs.short_badge, "RS");
        assert_eq!(rs.form_kind, ConnectionFormKind::Server);
        assert_eq!(rs.default_port, Some(5439));
        assert!(rs.uses_schema_namespace);
        assert_eq!(rs.default_schema, Some("public"));
        assert_eq!(rs.url_schemes, &["redshift", "redshifts"]);
        assert_eq!(rs.aliases, &["redshift", "amazon redshift", "rs"]);
        assert!(!rs.aliases.contains(&"aws"));
        assert_eq!(
            rs.options_kind,
            crate::engine_spec::EngineOptionsKind::Redshift
        );
        let rs_extra_ids: Vec<&str> = rs.server_extra_fields.iter().map(|f| f.id).collect();
        assert_eq!(
            rs_extra_ids,
            ["aws_region", "aws_profile", "cluster_id", "workgroup"]
        );
        assert_eq!(rs.release_status, ReleaseStatus::ReleaseComplete);
        assert!(rs.features.supports_tls);
        assert!(rs.features.supports_ssh_tunnel);
        assert!(!rs.features.supports_aws_iam);
        assert!(rs.features.supports_ddl_editor);
        assert!(!rs.features.supports_schema_sync);
        assert!(!rs.features.supports_row_sync);
        assert!(rs.features.supports_explain);
        assert!(!rs.features.supports_explain_analyze);
        assert!(rs.features.supports_sessions);
        assert!(rs.features.supports_users_roles);
        assert!(rs.features.supports_maintenance);
        assert!(!rs.features.supports_backup_restore);
        assert!(rs.features.supports_interactive_cli);
        assert!(rs.features.supports_sql_import);
        assert!(rs.features.supports_transfer);
        let rs_sql = rs.sql.unwrap();
        assert_eq!(rs_sql.parser_dialect, SqlParserDialectKind::Redshift);
        assert_eq!(rs_sql.quote_style, IdentQuoteStyle::DoubleQuote);
        assert_eq!(rs_sql.param_style, BindParamStyle::DollarNumbered);
        assert_eq!(rs_sql.ddl_sync_group, None);
        assert_eq!(rs_sql.type_family_group, Some(TypeFamilyGroup::Redshift));

        for (engine, badge, scheme) in [
            (EngineKind::Doris, "DR", "doris"),
            (EngineKind::StarRocks, "SR", "starrocks"),
        ] {
            let spec = engine.spec();
            assert_eq!(spec.release_status, ReleaseStatus::ReleaseComplete);
            assert_eq!(spec.category, EngineCategory::Analytics);
            assert_eq!(spec.short_badge, badge);
            assert_eq!(spec.form_kind, ConnectionFormKind::Server);
            assert_eq!(spec.default_port, Some(9030));
            assert!(!spec.uses_schema_namespace);
            assert_eq!(spec.default_schema, None);
            assert_eq!(spec.url_schemes, &[scheme]);
            assert!(spec.features.supports_tls);
            assert!(spec.features.supports_ssh_tunnel);
            assert!(!spec.features.supports_aws_iam);
            assert!(spec.features.supports_ddl_editor);
            assert!(!spec.features.supports_schema_sync);
            assert!(!spec.features.supports_row_sync);
            assert!(spec.features.supports_explain);
            assert!(!spec.features.supports_explain_analyze);
            assert!(spec.features.supports_sessions);
            assert!(spec.features.supports_users_roles);
            assert!(spec.features.supports_maintenance);
            assert!(!spec.features.supports_backup_restore);
            assert!(spec.features.supports_interactive_cli);
            assert!(spec.features.supports_sql_import);
            assert!(spec.features.supports_transfer);
            let sql = spec.sql.unwrap();
            assert_eq!(sql.parser_dialect, SqlParserDialectKind::MySql);
            assert_eq!(sql.quote_style, IdentQuoteStyle::Backtick);
            assert_eq!(sql.param_style, BindParamStyle::QuestionMark);
            assert_eq!(sql.ddl_sync_group, None);
            assert_eq!(sql.type_family_group, Some(TypeFamilyGroup::OlapMySql));
            assert_eq!(
                sql.extra_dangerous_functions,
                &[
                    "export",
                    "outfile",
                    "s3",
                    "hdfs",
                    "broker_load",
                    "local",
                    "files",
                    "file",
                ]
            );
        }

        let qd = EngineKind::QuestDb.spec();
        assert_eq!(qd.release_status, ReleaseStatus::ReleaseComplete);
        assert_eq!(qd.category, EngineCategory::Analytics);
        assert_eq!(qd.short_badge, "QD");
        assert_eq!(qd.form_kind, ConnectionFormKind::Server);
        assert_eq!(qd.default_port, Some(8812));
        assert!(!qd.uses_schema_namespace);
        assert_eq!(qd.default_schema, None);
        assert_eq!(qd.url_schemes, &["questdb"]);
        assert!(qd.features.supports_tls);
        assert!(qd.features.supports_ssh_tunnel);
        assert!(!qd.features.supports_aws_iam);
        assert!(qd.features.supports_ddl_editor);
        assert!(!qd.features.supports_schema_sync);
        assert!(!qd.features.supports_row_sync);
        assert!(qd.features.supports_explain);
        assert!(!qd.features.supports_explain_analyze);
        assert!(!qd.features.supports_sessions);
        assert!(!qd.features.supports_users_roles);
        assert!(!qd.features.supports_maintenance);
        assert!(!qd.features.supports_backup_restore);
        assert!(qd.features.supports_interactive_cli);
        assert!(qd.features.supports_sql_import);
        assert!(qd.features.supports_transfer);
        let qd_sql = qd.sql.unwrap();
        assert_eq!(qd_sql.parser_dialect, SqlParserDialectKind::Postgres);
        assert_eq!(qd_sql.quote_style, IdentQuoteStyle::DoubleQuote);
        assert_eq!(qd_sql.param_style, BindParamStyle::DollarNumbered);
        assert_eq!(qd_sql.ddl_sync_group, None);
        assert_eq!(qd_sql.type_family_group, Some(TypeFamilyGroup::QuestDb));
        assert_eq!(qd_sql.extra_dangerous_functions, &["backup", "copy"]);

        let mut seen = HashSet::new();
        for &engine in EngineKind::ALL {
            for &scheme in engine.spec().url_schemes {
                assert!(
                    seen.insert(scheme),
                    "duplicate url scheme {scheme} on {engine:?}"
                );
            }
        }
    }

    #[test]
    fn wave2_specs_configure_namespaces_ports_and_extra_fields() {
        use crate::engine_spec::{CloudFieldKind, EngineOptionsKind};

        for (engine, label, badge, schemes) in [
            (
                EngineKind::Trino,
                "Trino",
                "TR",
                &["trino", "trinos"][..],
            ),
            (
                EngineKind::Presto,
                "Presto",
                "PR",
                &["presto", "prestos"][..],
            ),
        ] {
            let spec = engine.spec();
            assert_eq!(spec.release_status, ReleaseStatus::ReleaseComplete);
            assert_eq!(spec.category, EngineCategory::Analytics);
            assert_eq!(spec.label, label);
            assert_eq!(spec.short_badge, badge);
            assert_eq!(spec.form_kind, ConnectionFormKind::Server);
            assert_eq!(spec.default_port, Some(8080));
            assert!(spec.uses_schema_namespace);
            assert_eq!(spec.default_schema, Some("default"));
            assert_eq!(spec.implicit_default_database, None);
            assert_eq!(spec.url_schemes, schemes);
            assert_eq!(spec.options_kind, EngineOptionsKind::TrinoPresto);
            let extra_ids: Vec<&str> = spec.server_extra_fields.iter().map(|f| f.id).collect();
            assert_eq!(extra_ids, ["catalog", "schema", "access_token"]);
            assert_eq!(spec.server_extra_fields[2].kind, CloudFieldKind::Secret);
            assert_eq!(
                spec.server_extra_fields[2].label,
                "Bearer Token (optional)"
            );
            assert!(spec.features.supports_tls);
            assert!(spec.features.supports_ssh_tunnel);
            assert!(!spec.features.supports_aws_iam);
            assert!(spec.features.supports_ddl_editor);
            assert!(!spec.features.supports_schema_sync);
            assert!(!spec.features.supports_row_sync);
            assert!(spec.features.supports_explain);
            assert!(spec.features.supports_explain_analyze);
            assert!(spec.features.supports_sessions);
            assert!(!spec.features.supports_users_roles);
            assert!(!spec.features.supports_maintenance);
            assert!(!spec.features.supports_backup_restore);
            assert!(spec.features.supports_interactive_cli);
            assert!(spec.features.supports_sql_import);
            assert!(spec.features.supports_transfer);
            let sql = spec.sql.unwrap();
            assert_eq!(sql.parser_dialect, SqlParserDialectKind::Trino);
            assert_eq!(sql.quote_style, IdentQuoteStyle::DoubleQuote);
            assert_eq!(sql.param_style, BindParamStyle::QuestionMark);
            assert_eq!(sql.ddl_sync_group, None);
            assert_eq!(sql.type_family_group, Some(TypeFamilyGroup::Trino));
            assert!(!sql.supports_ilike);
        }

        let du = EngineKind::Druid.spec();
        assert_eq!(du.release_status, ReleaseStatus::ReleaseComplete);
        assert_eq!(du.category, EngineCategory::Analytics);
        assert_eq!(du.label, "Druid");
        assert_eq!(du.short_badge, "DU");
        assert_eq!(du.form_kind, ConnectionFormKind::Server);
        assert_eq!(du.default_port, Some(8888));
        assert!(!du.uses_schema_namespace);
        assert_eq!(du.default_schema, None);
        assert_eq!(du.implicit_default_database, Some("druid"));
        assert_eq!(du.url_schemes, &["druid", "druids"]);
        assert!(!du.aliases.iter().any(|a| a.contains("ch")));
        assert_eq!(du.options_kind, EngineOptionsKind::Druid);
        let du_extra_ids: Vec<&str> = du.server_extra_fields.iter().map(|f| f.id).collect();
        assert_eq!(du_extra_ids, ["access_token"]);
        assert_eq!(du.server_extra_fields[0].kind, CloudFieldKind::Secret);
        assert_eq!(du.server_extra_fields[0].label, "Bearer Token (optional)");
        assert!(du.features.supports_tls);
        assert!(du.features.supports_ssh_tunnel);
        assert!(!du.features.supports_ddl_editor);
        assert!(!du.features.supports_schema_sync);
        assert!(du.features.supports_explain);
        assert!(!du.features.supports_explain_analyze);
        assert!(du.features.supports_sessions);
        assert!(!du.features.supports_users_roles);
        assert!(!du.features.supports_maintenance);
        assert!(!du.features.supports_backup_restore);
        assert!(!du.features.supports_interactive_cli);
        assert!(du.features.supports_sql_import);
        assert!(du.features.supports_transfer);
        let du_sql = du.sql.unwrap();
        assert_eq!(du_sql.parser_dialect, SqlParserDialectKind::Generic);
        assert_eq!(du_sql.quote_style, IdentQuoteStyle::DoubleQuote);
        assert_eq!(du_sql.param_style, BindParamStyle::QuestionMark);
        assert_eq!(du_sql.ddl_sync_group, None);
        assert_eq!(du_sql.type_family_group, Some(TypeFamilyGroup::Druid));
        assert_eq!(du_sql.extra_dangerous_functions, &["extern"]);

        let pn = EngineKind::Pinot.spec();
        assert_eq!(pn.release_status, ReleaseStatus::ReleaseComplete);
        assert_eq!(pn.category, EngineCategory::Analytics);
        assert_eq!(pn.label, "Pinot");
        assert_eq!(pn.short_badge, "PN");
        assert_eq!(pn.form_kind, ConnectionFormKind::Server);
        assert_eq!(pn.default_port, Some(8099));
        assert!(!pn.uses_schema_namespace);
        assert_eq!(pn.default_schema, None);
        assert_eq!(pn.implicit_default_database, Some("default"));
        assert_eq!(pn.url_schemes, &["pinot", "pinots"]);
        assert!(!pn.aliases.iter().any(|a| a.contains("ch")));
        assert_eq!(pn.options_kind, EngineOptionsKind::Pinot);
        let pn_extra_ids: Vec<&str> = pn.server_extra_fields.iter().map(|f| f.id).collect();
        assert_eq!(pn_extra_ids, ["controller_url", "access_token"]);
        assert_eq!(pn.server_extra_fields[0].kind, CloudFieldKind::Text);
        assert_eq!(
            pn.server_extra_fields[0].placeholder,
            "http://localhost:9000"
        );
        assert_eq!(pn.server_extra_fields[1].kind, CloudFieldKind::Secret);
        assert_eq!(pn.server_extra_fields[1].label, "Bearer Token (optional)");
        assert!(pn.features.supports_tls);
        assert!(pn.features.supports_ssh_tunnel);
        assert!(!pn.features.supports_ddl_editor);
        assert!(!pn.features.supports_schema_sync);
        assert!(pn.features.supports_explain);
        assert!(!pn.features.supports_explain_analyze);
        assert!(!pn.features.supports_sessions);
        assert!(!pn.features.supports_users_roles);
        assert!(!pn.features.supports_maintenance);
        assert!(!pn.features.supports_backup_restore);
        assert!(!pn.features.supports_interactive_cli);
        assert!(!pn.features.supports_sql_import);
        assert!(pn.features.supports_transfer);
        let pn_sql = pn.sql.unwrap();
        assert_eq!(pn_sql.parser_dialect, SqlParserDialectKind::Generic);
        assert_eq!(pn_sql.quote_style, IdentQuoteStyle::DoubleQuote);
        assert_eq!(pn_sql.param_style, BindParamStyle::QuestionMark);
        assert_eq!(pn_sql.ddl_sync_group, None);
        assert_eq!(pn_sql.type_family_group, Some(TypeFamilyGroup::Pinot));
    }

    #[test]
    fn wave3_cloud_specs_and_forms_match_contracts() {
        for (engine, badge, schemes, uses_schema, default_schema, dialect) in [
            (
                EngineKind::Snowflake,
                "SF",
                &["snowflake"][..],
                true,
                Some("PUBLIC"),
                SqlParserDialectKind::Snowflake,
            ),
            (
                EngineKind::BigQuery,
                "BQ",
                &["bigquery", "bq"][..],
                false,
                None,
                SqlParserDialectKind::BigQuery,
            ),
            (
                EngineKind::Databricks,
                "DB",
                &["databricks"][..],
                true,
                Some("default"),
                SqlParserDialectKind::Databricks,
            ),
            (
                EngineKind::Athena,
                "AT",
                &["athena"][..],
                false,
                None,
                SqlParserDialectKind::Trino,
            ),
        ] {
            let spec = engine.spec();
            assert_eq!(
                spec.release_status,
                ReleaseStatus::ReleaseComplete,
                "{engine:?}"
            );
            assert_eq!(spec.category, EngineCategory::Analytics, "{engine:?}");
            assert_eq!(spec.short_badge, badge, "{engine:?}");
            assert_eq!(spec.default_port, Some(443), "{engine:?}");
            assert_eq!(spec.url_schemes, schemes, "{engine:?}");
            assert_eq!(spec.uses_schema_namespace, uses_schema, "{engine:?}");
            assert_eq!(spec.default_schema, default_schema, "{engine:?}");
            assert!(spec.features.supports_tls, "{engine:?}");
            assert!(!spec.features.supports_ssh_tunnel, "{engine:?}");
            let sql = spec.sql.expect("cloud engine has SqlSyntaxSpec");
            assert_eq!(sql.parser_dialect, dialect, "{engine:?}");
            let ConnectionFormKind::Cloud(cloud) = spec.form_kind else {
                panic!("{engine:?} must use ConnectionFormKind::Cloud");
            };
            assert!(!cloud.supports_tunnel, "{engine:?}");
        }
    }

    #[test]
    fn mongodb_spec_exposes_options_and_extra_fields() {
        let spec = EngineKind::MongoDb.spec();
        assert_eq!(spec.options_kind, crate::engine_spec::EngineOptionsKind::MongoDb);
        let ids: Vec<&str> = spec.server_extra_fields.iter().map(|f| f.id).collect();
        assert_eq!(
            ids,
            [
                "use_srv",
                "additional_hosts",
                "auth_source",
                "replica_set",
                "read_preference",
            ]
        );
    }
}
