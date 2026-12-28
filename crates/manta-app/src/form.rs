//! GPUI-free model of the connection form: field values, validation, and conversion into a
//! [`ConnectionConfig`] plus the [`ResolvedSecrets`] that go to the secret store.
//!
//! Secrets (password, SSH password/passphrase, SQLCipher key, mTLS client key) only ever land in
//! `ResolvedSecrets`; the config never carries them.

use crate::i18n::tr;
use crate::trf;
use std::collections::BTreeMap;
use std::path::PathBuf;

use manta_core::connection::{
    AccessMode, AwsAuthMode, AwsIamAuthConfig, BigQueryAuthMode, ConnectionConfig,
    DEFAULT_AGENT_QUERY_TIMEOUT_SECS, DEFAULT_KEY_SEPARATOR, DEFAULT_TUNNEL_READY_TIMEOUT_SECS,
    DatabricksAuthMode, EngineKind, EngineOptions, EnvTag, HttpAuthMode, RedshiftAuthMode,
    ResolvedSecrets, SnowflakeAuthMode, Socks5ProxyConfig, SshAuthMethod, SshConfig, SshJumpConfig,
    TlsConfig, TunnelCommandConfig, normalize_group, parse_tags_csv,
};
use manta_core::driver::{DataModel, OAuthTokenSet};
use manta_core::engine_spec::{
    CloudAuthModeSpec, CloudFieldKind, CloudFieldSpec, CloudFormSpec, ConnectionFormKind,
    EngineCategory, EngineOptionsKind, EngineSpec, ExtraFieldSpec,
};
use manta_core::keyvalue::{KvTopology, parse_node};
use manta_drivers::oauth::{OAuthProviderConfig, SnowflakeExternalBrowserConfig};
use manta_drivers::store::{SecretEdit, SecretEdits};

/// Group of engines in the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    Relational,
    Analytics,
    DocumentKeyValue,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Self::Relational => tr("Relational"),
            Self::Analytics => tr("Analytics"),
            Self::DocumentKeyValue => tr("Document & key-value"),
        }
    }
}

const fn from_spec_category(c: EngineCategory) -> Category {
    match c {
        EngineCategory::Relational => Category::Relational,
        EngineCategory::Analytics => Category::Analytics,
        EngineCategory::DocumentKeyValue => Category::DocumentKeyValue,
    }
}

/// Which form an engine uses: a local file, a server reached over the network, or a cloud form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormKind {
    File,
    Server,
    Cloud,
}

const fn from_spec_form_kind(k: ConnectionFormKind) -> FormKind {
    match k {
        ConnectionFormKind::File => FormKind::File,
        ConnectionFormKind::Server => FormKind::Server,
        ConnectionFormKind::Cloud(_) => FormKind::Cloud,
    }
}

/// What the engine picker knows about an engine. Its name is [`engine_label`].
#[derive(Debug, Clone, Copy)]
pub struct EngineProfile {
    pub engine: EngineKind,
    pub category: Category,
    /// Extra words the picker search matches (besides the label).
    pub aliases: &'static [&'static str],
}

const fn profile_for(engine: EngineKind) -> EngineProfile {
    let spec = engine.spec();
    EngineProfile {
        engine,
        category: from_spec_category(spec.category),
        aliases: spec.aliases,
    }
}

const fn build_profiles() -> [EngineProfile; EngineKind::ALL.len()] {
    let mut profiles = [profile_for(EngineKind::ALL[0]); EngineKind::ALL.len()];
    let mut i = 1;
    while i < EngineKind::ALL.len() {
        profiles[i] = profile_for(EngineKind::ALL[i]);
        i += 1;
    }
    profiles
}

/// Engines the app can connect to (those with a built-in driver), in picker order.
pub const PROFILES: [EngineProfile; EngineKind::ALL.len()] = build_profiles();

const DEFAULT_SSH_PORT: &str = "22";

/// The form an engine uses.
pub fn form_kind(engine: EngineKind) -> FormKind {
    from_spec_form_kind(engine.spec().form_kind)
}

/// True for engines whose database is a local file rather than a server.
pub fn is_file_engine(engine: EngineKind) -> bool {
    form_kind(engine) == FormKind::File
}

/// The picker profile of `engine`, when it has a driver.
pub fn profile(engine: EngineKind) -> Option<&'static EngineProfile> {
    PROFILES.iter().find(|p| p.engine == engine)
}

/// Profiles whose label or an alias contains `query` (ignoring case and surrounding
/// spaces), by category then picker order. A blank query lists them all.
pub fn filter_profiles(query: &str) -> Vec<&'static EngineProfile> {
    let q = query.trim().to_lowercase();
    let mut found: Vec<&'static EngineProfile> = PROFILES
        .iter()
        .filter(|p| {
            q.is_empty()
                || engine_label(p.engine).to_lowercase().contains(&q)
                || p.aliases.iter().any(|a| a.contains(&q))
        })
        .collect();
    // Stable: keeps picker order inside a category.
    found.sort_by_key(|p| p.category);
    found
}

/// The engine's usual server port, prefilled in the form.
pub fn default_port(engine: EngineKind) -> Option<u16> {
    engine.spec().default_port
}

/// Human-readable engine name for the engine picker.
pub fn engine_label(engine: EngineKind) -> &'static str {
    engine.spec().label
}

/// Tunnel transport selected on a server connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TunnelMode {
    #[default]
    Off,
    Ssh,
    Command,
}

/// SSH tunnel authentication method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SshAuth {
    #[default]
    Password,
    PrivateKey,
    Agent,
}

impl From<SshAuthMethod> for SshAuth {
    fn from(m: SshAuthMethod) -> Self {
        match m {
            SshAuthMethod::Password => Self::Password,
            SshAuthMethod::PrivateKey => Self::PrivateKey,
            SshAuthMethod::Agent => Self::Agent,
        }
    }
}

/// A form field that can carry a validation error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Name,
    Host,
    Port,
    Database,
    FilePath,
    SshHost,
    SshPort,
    SshUsername,
    SshKeyPath,
    JumpHost,
    JumpPort,
    JumpUsername,
    JumpKeyPath,
    TunnelCommand,
    TunnelLocalPort,
    TunnelReadyTimeout,
    TlsClientCert,
    TlsClientKey,
    AgentQueryTimeout,
    ExtraField(&'static str),
    CloudField(&'static str),
}

/// A validation problem on one field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    pub field: Field,
    pub message: String,
}

impl FieldError {
    fn new(field: Field, message: impl Into<String>) -> Self {
        Self {
            field,
            message: message.into(),
        }
    }
}

/// One flag per secret of a connection (edit mode): which secrets are stored, or which the
/// user marked to be removed on save, depending on the field it is used for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StoredSecrets {
    pub password: bool,
    pub sqlcipher_key: bool,
    pub ssh_password: bool,
    pub ssh_passphrase: bool,
    pub jump_ssh_password: bool,
    pub jump_ssh_passphrase: bool,
    pub tls_client_key: bool,
    pub access_token: bool,
    pub private_key_pem: bool,
    pub private_key_passphrase: bool,
    pub service_account_json: bool,
    pub client_secret: bool,
    pub aws_access_key_id: bool,
    pub aws_secret_access_key: bool,
    pub aws_session_token: bool,
    pub oauth_access_token: bool,
    pub oauth_refresh_token: bool,
    pub oauth_expires_at: Option<i64>,
}

impl StoredSecrets {
    /// Summarizes which secrets exist in a resolved secret bundle without retaining values.
    pub fn from_resolved(s: &ResolvedSecrets) -> Self {
        Self {
            password: s.password.is_some(),
            sqlcipher_key: s.sqlcipher_key.is_some(),
            ssh_password: s.ssh_password.is_some(),
            ssh_passphrase: s.ssh_passphrase.is_some(),
            jump_ssh_password: s.jump_ssh_password.is_some(),
            jump_ssh_passphrase: s.jump_ssh_passphrase.is_some(),
            tls_client_key: s.tls_client_key_pem.is_some(),
            access_token: s.access_token.is_some(),
            private_key_pem: s.private_key_pem.is_some(),
            private_key_passphrase: s.private_key_passphrase.is_some(),
            service_account_json: s.service_account_json.is_some(),
            client_secret: s.client_secret.is_some(),
            aws_access_key_id: s.aws_access_key_id.is_some(),
            aws_secret_access_key: s.aws_secret_access_key.is_some(),
            aws_session_token: s.aws_session_token.is_some(),
            oauth_access_token: s.oauth_access_token.is_some(),
            oauth_refresh_token: s.oauth_refresh_token.is_some(),
            oauth_expires_at: s.oauth_expires_at,
        }
    }

    /// Returns whether the stored/cleared flag for declarative field `id` is set.
    pub fn has_field(&self, id: &str) -> bool {
        match id {
            "password" => self.password,
            "sqlcipher_key" => self.sqlcipher_key,
            "access_token" => self.access_token,
            "private_key_pem" => self.private_key_pem,
            "private_key_passphrase" => self.private_key_passphrase,
            "service_account_json" => self.service_account_json,
            "client_secret" => self.client_secret,
            "aws_access_key_id" => self.aws_access_key_id,
            "aws_secret_access_key" => self.aws_secret_access_key,
            "aws_session_token" => self.aws_session_token,
            "oauth_access_token" => self.oauth_access_token,
            "oauth_refresh_token" => self.oauth_refresh_token,
            _ => false,
        }
    }

    /// Sets or clears the flag for declarative field `id`.
    pub fn set_field(&mut self, id: &str, value: bool) {
        match id {
            "password" => self.password = value,
            "sqlcipher_key" => self.sqlcipher_key = value,
            "access_token" => self.access_token = value,
            "private_key_pem" => self.private_key_pem = value,
            "private_key_passphrase" => self.private_key_passphrase = value,
            "service_account_json" => self.service_account_json = value,
            "client_secret" => self.client_secret = value,
            "aws_access_key_id" => self.aws_access_key_id = value,
            "aws_secret_access_key" => self.aws_secret_access_key = value,
            "aws_session_token" => self.aws_session_token = value,
            "oauth_access_token" => self.oauth_access_token = value,
            "oauth_refresh_token" => self.oauth_refresh_token = value,
            _ => {}
        }
    }
}

/// Interactive browser OAuth session state displayed by the connection form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OAuthUiStatus {
    NotSignedIn,
    SignedIn { expires_at: Option<i64> },
}

/// Formats the status pill label for an interactive browser OAuth section.
pub fn format_oauth_status_pill(
    status: &OAuthUiStatus,
    in_progress: bool,
    now_unix: i64,
) -> String {
    if in_progress {
        return tr("Waiting for browser sign-in…").into();
    }
    match status {
        OAuthUiStatus::NotSignedIn => tr("Not signed in").into(),
        OAuthUiStatus::SignedIn { expires_at: None } => tr("Signed in").into(),
        OAuthUiStatus::SignedIn {
            expires_at: Some(ts),
        } => {
            let remaining = ts.saturating_sub(now_unix);
            if remaining <= 0 {
                tr("Signed in · session expired (will refresh)").into()
            } else if remaining >= 3600 {
                let hours = remaining / 3600;
                let mins = (remaining % 3600) / 60;
                trf!("Signed in · expires in {hours}h {mins}m", hours = hours, mins = mins)
            } else if remaining >= 60 {
                trf!("Signed in · expires in {mins}m", mins = remaining / 60)
            } else {
                trf!("Signed in · expires in {secs}s", secs = remaining)
            }
        }
    }
}

/// Resolved browser OAuth flow request ready for execution off the UI thread.
#[derive(Debug, Clone)]
pub enum CloudOAuthLaunch {
    Pkce(OAuthProviderConfig),
    SnowflakeExternalBrowser(SnowflakeExternalBrowserConfig),
    DatabricksPkce {
        workspace_host: String,
        client_id: Option<String>,
        client_secret: Option<String>,
        redirect_port: Option<u16>,
    },
}

impl CloudOAuthLaunch {
    /// Returns the primary HTTPS remote host for initializing `MantaHttpClient`.
    pub fn remote_host(&self) -> String {
        match self {
            Self::Pkce(cfg) => extract_https_host(&cfg.token_url)
                .unwrap_or_else(|| "oauth2.googleapis.com".to_string()),
            Self::SnowflakeExternalBrowser(cfg) => snowflake_host(&cfg.account),
            Self::DatabricksPkce { workspace_host, .. } => strip_url_scheme_host(workspace_host),
        }
    }
}

fn strip_url_scheme_host(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

fn extract_https_host(url: &str) -> Option<String> {
    let host = strip_url_scheme_host(url);
    (!host.is_empty()).then_some(host)
}

fn snowflake_host(account: &str) -> String {
    let host = strip_url_scheme_host(account);
    if host.to_ascii_lowercase().contains(".snowflakecomputing.") {
        host
    } else if host.is_empty() {
        "snowflakecomputing.com".to_string()
    } else {
        format!("{host}.snowflakecomputing.com")
    }
}

/// Raw values of the connection form. Text fields hold exactly what the user typed.
///
/// Deliberately not `Debug`: it holds secrets in plain text.
#[derive(Clone)]
pub struct ConnectionForm {
    pub name: String,
    pub engine: EngineKind,
    pub env_tag: EnvTag,
    pub access_mode: AccessMode,
    pub host: String,
    pub port: String,
    pub username: String,
    pub password: String,
    pub database: String,
    pub file_path: String,
    pub sqlcipher_key: String,
    pub tunnel_mode: TunnelMode,
    pub ssh_host: String,
    pub ssh_port: String,
    pub ssh_username: String,
    pub ssh_auth: SshAuth,
    pub ssh_password: String,
    pub ssh_key_path: String,
    pub ssh_passphrase: String,
    pub jump_enabled: bool,
    pub jump_host: String,
    pub jump_port: String,
    pub jump_username: String,
    pub jump_auth: SshAuth,
    pub jump_password: String,
    pub jump_key_path: String,
    pub jump_passphrase: String,
    pub tunnel_command: String,
    pub tunnel_local_port: String,
    pub tunnel_ready_timeout: String,
    pub tls_enabled: bool,
    pub tls_ca_cert_path: String,
    pub tls_client_cert_path: String,
    /// Path of the PEM client key; its contents are read into `ResolvedSecrets` on save.
    pub tls_client_key_path: String,
    pub tls_accept_invalid_certs: bool,
    pub project_repo_path: Option<PathBuf>,
    pub group: String,
    pub tags: String,
    pub favorite: bool,
    /// Seconds an agent read may run (`0` = no limit), as typed.
    pub agent_query_timeout: String,
    /// Optional reusable CredentialProfile id.
    pub credential_profile_id: Option<String>,
    /// Optional reusable SshTunnelProfile id (when `tunnel_mode == TunnelMode::Off`).
    pub ssh_profile_id: Option<String>,
    /// Optional AWS RDS IAM auth region (non-empty enables AWS IAM SigV4 auth).
    pub aws_iam_region: String,
    /// Optional AWS CLI profile name for AWS IAM auth.
    pub aws_iam_profile: String,
    /// Optional SOCKS5 proxy host (used when `tunnel_mode == TunnelMode::Off` and no SSH profile).
    pub socks5_host: String,
    /// Optional SOCKS5 proxy port (defaults to 1080 when host is set).
    pub socks5_port: String,
    /// Engine-specific server extra fields keyed by [`ExtraFieldSpec::id`].
    pub extra_fields: BTreeMap<String, String>,
    /// Cloud form fields keyed by [`CloudFieldSpec::id`].
    pub cloud_fields: BTreeMap<String, String>,
    /// Selected [`CloudAuthModeSpec::id`] when `engine.spec().form_kind` is `Cloud`.
    pub cloud_auth_mode: String,
    /// Pending OAuth tokens acquired via interactive browser sign-in (never stored in config).
    pub oauth_tokens: Option<OAuthTokenSet>,
}

fn trimmed(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// Secrets are kept verbatim (leading/trailing spaces may be meaningful); empty means none.
fn secret(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

/// A trimmed path with a leading `~` / `~/` expanded to the home directory (as the
/// `~/.ssh/id_ed25519` placeholder suggests); other paths are kept as typed.
fn user_path(s: &str) -> Option<PathBuf> {
    let s = trimmed(s)?;
    let home = || dirs::home_dir().filter(|h| !h.as_os_str().is_empty());
    let expanded = match s.strip_prefix('~') {
        Some("") => home(),
        Some(rest) if rest.starts_with('/') => home().map(|h| h.join(&rest[1..])),
        _ => None,
    };
    Some(expanded.unwrap_or_else(|| PathBuf::from(s)))
}

fn path_text(p: Option<&std::path::Path>) -> String {
    p.map(|p| p.display().to_string()).unwrap_or_default()
}

fn agent_query_timeout(s: &str) -> Option<u32> {
    s.trim().parse::<u32>().ok()
}

fn tunnel_ready_timeout(s: &str) -> Option<u32> {
    s.trim().parse::<u32>().ok().filter(|v| *v >= 1)
}

fn port(s: &str) -> Option<u16> {
    s.trim().parse::<u16>().ok().filter(|p| *p != 0)
}

fn uint_u64(s: &str) -> Option<u64> {
    s.trim().parse::<u64>().ok()
}

/// Parses an optional boolean text field (`""`, `"true"`/`"false"`, `"1"`/`"0"`, `"yes"`/`"no"`).
pub(crate) fn parse_bool_extra(raw: Option<&str>) -> Result<bool, ()> {
    match raw.map(str::trim).unwrap_or("") {
        "" => Ok(false),
        v if v.eq_ignore_ascii_case("true") || v == "1" || v.eq_ignore_ascii_case("yes") => {
            Ok(true)
        }
        v if v.eq_ignore_ascii_case("false") || v == "0" || v.eq_ignore_ascii_case("no") => {
            Ok(false)
        }
        _ => Err(()),
    }
}

/// Parses a comma-separated list of additional `host[:port]` entries.
pub(crate) fn parse_additional_hosts(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn set_opt_field(map: &mut BTreeMap<String, String>, key: &str, value: Option<&str>) {
    match value {
        Some(v) if !v.is_empty() => {
            map.insert(key.to_string(), v.to_string());
        }
        _ => {
            map.remove(key);
        }
    }
}

fn snowflake_auth_id(mode: SnowflakeAuthMode) -> &'static str {
    match mode {
        SnowflakeAuthMode::KeyPair => "key_pair",
        SnowflakeAuthMode::Pat => "pat",
        SnowflakeAuthMode::BrowserSso => "browser_sso",
        SnowflakeAuthMode::OAuthPkce => "oauth_pkce",
        SnowflakeAuthMode::Password => "password",
    }
}

fn parse_snowflake_auth_mode(id: &str) -> SnowflakeAuthMode {
    match id.trim() {
        "key_pair" => SnowflakeAuthMode::KeyPair,
        "pat" => SnowflakeAuthMode::Pat,
        "browser_sso" => SnowflakeAuthMode::BrowserSso,
        "oauth_pkce" => SnowflakeAuthMode::OAuthPkce,
        "password" => SnowflakeAuthMode::Password,
        _ => SnowflakeAuthMode::default(),
    }
}

fn bigquery_auth_id(mode: BigQueryAuthMode) -> &'static str {
    match mode {
        BigQueryAuthMode::ServiceAccountJson => "service_account_json",
        BigQueryAuthMode::GoogleAdc => "google_adc",
        BigQueryAuthMode::OAuthPkce => "oauth_pkce",
    }
}

fn parse_bigquery_auth_mode(id: &str) -> BigQueryAuthMode {
    match id.trim() {
        "service_account_json" => BigQueryAuthMode::ServiceAccountJson,
        "google_adc" => BigQueryAuthMode::GoogleAdc,
        "oauth_pkce" => BigQueryAuthMode::OAuthPkce,
        _ => BigQueryAuthMode::default(),
    }
}

fn databricks_auth_id(mode: DatabricksAuthMode) -> &'static str {
    match mode {
        DatabricksAuthMode::Pat => "pat",
        DatabricksAuthMode::OAuthM2m => "oauth_m2m",
        DatabricksAuthMode::OAuthU2mPkce => "oauth_u2m_pkce",
    }
}

fn parse_databricks_auth_mode(id: &str) -> DatabricksAuthMode {
    match id.trim() {
        "pat" => DatabricksAuthMode::Pat,
        "oauth_m2m" => DatabricksAuthMode::OAuthM2m,
        "oauth_u2m_pkce" => DatabricksAuthMode::OAuthU2mPkce,
        _ => DatabricksAuthMode::default(),
    }
}

fn aws_auth_id(mode: AwsAuthMode) -> &'static str {
    match mode {
        AwsAuthMode::Profile => "profile",
        AwsAuthMode::Env => "env",
        AwsAuthMode::StaticKeys => "static_keys",
        AwsAuthMode::CliSso => "cli_sso",
    }
}

fn parse_aws_auth_mode(id: &str) -> AwsAuthMode {
    match id.trim() {
        "profile" => AwsAuthMode::Profile,
        "env" => AwsAuthMode::Env,
        "static_keys" => AwsAuthMode::StaticKeys,
        "cli_sso" => AwsAuthMode::CliSso,
        _ => AwsAuthMode::default(),
    }
}

fn redshift_auth_id(mode: RedshiftAuthMode) -> &'static str {
    match mode {
        RedshiftAuthMode::Password => "password",
        RedshiftAuthMode::AwsIam => "aws_iam",
    }
}

fn parse_redshift_auth_mode(id: &str) -> RedshiftAuthMode {
    match id.trim() {
        "aws_iam" => RedshiftAuthMode::AwsIam,
        _ => RedshiftAuthMode::Password,
    }
}

fn http_auth_id(mode: HttpAuthMode) -> &'static str {
    match mode {
        HttpAuthMode::None => "none",
        HttpAuthMode::Basic => "basic",
        HttpAuthMode::BearerToken => "bearer_token",
    }
}

fn parse_http_auth_mode(id: &str) -> HttpAuthMode {
    match id.trim() {
        "basic" => HttpAuthMode::Basic,
        "bearer_token" => HttpAuthMode::BearerToken,
        _ => HttpAuthMode::None,
    }
}

fn assign_secret_by_id(secrets: &mut ResolvedSecrets, id: &str, val: Option<String>) {
    let Some(v) = val else {
        return;
    };
    match id {
        "password" => secrets.password = Some(v),
        "sqlcipher_key" => secrets.sqlcipher_key = Some(v),
        "access_token" => secrets.access_token = Some(v),
        "private_key_pem" => secrets.private_key_pem = Some(v),
        "private_key_passphrase" => secrets.private_key_passphrase = Some(v),
        "service_account_json" => secrets.service_account_json = Some(v),
        "client_secret" => secrets.client_secret = Some(v),
        "aws_access_key_id" => secrets.aws_access_key_id = Some(v),
        "aws_secret_access_key" => secrets.aws_secret_access_key = Some(v),
        "aws_session_token" => secrets.aws_session_token = Some(v),
        _ => {}
    }
}

struct DeclarativeFieldCheck<'a> {
    field: Field,
    id: &'static str,
    label: &'static str,
    kind: CloudFieldKind,
    required: bool,
    raw: &'a str,
}

fn validate_declarative_field(
    errors: &mut Vec<FieldError>,
    check: DeclarativeFieldCheck<'_>,
    stored: &StoredSecrets,
    cleared: &StoredSecrets,
) {
    let DeclarativeFieldCheck {
        field,
        id,
        label,
        kind,
        required,
        raw,
    } = check;
    let is_secret = kind.is_secret();
    if required {
        if is_secret {
            let kept = stored.has_field(id) && !cleared.has_field(id);
            if secret(raw).is_none() && !kept {
                errors.push(FieldError::new(field, trf!("{label} is required", label = tr(label))));
            }
        } else if trimmed(raw).is_none() {
            errors.push(FieldError::new(field, trf!("{label} is required", label = tr(label))));
        }
    }
    if !raw.trim().is_empty() {
        match kind {
            CloudFieldKind::Port => {
                if port(raw).is_none() {
                    errors.push(FieldError::new(field, trf!("{label} must be 1-65535", label = tr(label))));
                }
            }
            CloudFieldKind::Integer => {
                if uint_u64(raw).is_none() {
                    errors.push(FieldError::new(
                        field,
                        trf!("{label} must be a whole number", label = tr(label)),
                    ));
                }
            }
            CloudFieldKind::Select(values) => {
                if !values.iter().any(|(value, _)| *value == raw.trim()) {
                    let labels: Vec<_> = values.iter().map(|(_, label)| tr(label)).collect();
                    let message = trf!("{label} must be one of {labels}", label = tr(label), labels = labels.join(", "));
                    errors.push(FieldError::new(field, message));
                }
            }
            CloudFieldKind::Toggle => {
                if parse_bool_extra(Some(raw)).is_err() {
                    errors.push(FieldError::new(field, trf!("{label} must be true or false", label = tr(label))));
                }
            }
            CloudFieldKind::Text
            | CloudFieldKind::Secret
            | CloudFieldKind::MultilineSecret
            | CloudFieldKind::FilePath => {}
        }
    }
}

impl ConnectionForm {
    /// An empty form for `engine`, with its default port and declarative defaults prefilled.
    pub fn new(engine: EngineKind) -> Self {
        Self::new_for_spec(engine.spec())
    }

    /// An empty form initialized from an explicit [`EngineSpec`].
    pub fn new_for_spec(spec: &EngineSpec) -> Self {
        let mut extra_fields = BTreeMap::new();
        for ef in spec.server_extra_fields {
            if let Some(default_val) = ef.default_value {
                extra_fields.insert(ef.id.to_string(), default_val.to_string());
            }
        }
        let (cloud_auth_mode, cloud_fields) = match spec.form_kind {
            ConnectionFormKind::Cloud(cloud) => {
                let mode = cloud
                    .default_auth_mode()
                    .map(|m| m.id.to_string())
                    .unwrap_or_default();
                let mut map = BTreeMap::new();
                for cf in cloud.fields {
                    if let Some(default_val) = cf.default_value {
                        map.insert(cf.id.to_string(), default_val.to_string());
                    }
                }
                (mode, map)
            }
            ConnectionFormKind::File | ConnectionFormKind::Server => {
                (String::new(), BTreeMap::new())
            }
        };
        Self {
            name: String::new(),
            engine: spec.kind,
            env_tag: EnvTag::Local,
            access_mode: AccessMode::ApprovalRequired,
            host: String::new(),
            port: spec.default_port.map(|p| p.to_string()).unwrap_or_default(),
            username: String::new(),
            password: String::new(),
            database: String::new(),
            file_path: String::new(),
            sqlcipher_key: String::new(),
            tunnel_mode: TunnelMode::Off,
            ssh_host: String::new(),
            ssh_port: DEFAULT_SSH_PORT.into(),
            ssh_username: String::new(),
            ssh_auth: SshAuth::Password,
            ssh_password: String::new(),
            ssh_key_path: String::new(),
            ssh_passphrase: String::new(),
            jump_enabled: false,
            jump_host: String::new(),
            jump_port: DEFAULT_SSH_PORT.into(),
            jump_username: String::new(),
            jump_auth: SshAuth::Password,
            jump_password: String::new(),
            jump_key_path: String::new(),
            jump_passphrase: String::new(),
            tunnel_command: String::new(),
            tunnel_local_port: String::new(),
            tunnel_ready_timeout: DEFAULT_TUNNEL_READY_TIMEOUT_SECS.to_string(),
            tls_enabled: false,
            tls_ca_cert_path: String::new(),
            tls_client_cert_path: String::new(),
            tls_client_key_path: String::new(),
            tls_accept_invalid_certs: false,
            project_repo_path: None,
            group: String::new(),
            tags: String::new(),
            favorite: false,
            agent_query_timeout: DEFAULT_AGENT_QUERY_TIMEOUT_SECS.to_string(),
            credential_profile_id: None,
            ssh_profile_id: None,
            aws_iam_region: String::new(),
            aws_iam_profile: String::new(),
            socks5_host: String::new(),
            socks5_port: "1080".into(),
            extra_fields,
            cloud_fields,
            cloud_auth_mode,
            oauth_tokens: None,
        }
    }

    /// Switches to `engine`. The port follows it when blank or still the old engine's
    /// default; a port the user typed is kept.
    pub fn switch_engine(&mut self, engine: EngineKind) {
        let mut old_defaults: Vec<u16> = default_port(self.engine).into_iter().collect();
        if self.engine.data_model() == DataModel::KeyValue {
            old_defaults.push(self.kv_topology().default_port());
        }
        let current = self.port.trim();
        if current.is_empty() || old_defaults.iter().any(|port| current == port.to_string()) {
            self.port = default_port(engine)
                .map(|p| p.to_string())
                .unwrap_or_default();
        }
        self.engine = engine;
        self.oauth_tokens = None;
        let spec = engine.spec();
        self.extra_fields.clear();
        for ef in spec.server_extra_fields {
            if let Some(default_val) = ef.default_value {
                self.extra_fields
                    .insert(ef.id.to_string(), default_val.to_string());
            }
        }
        match spec.form_kind {
            ConnectionFormKind::Cloud(cloud) => {
                self.cloud_auth_mode = cloud
                    .default_auth_mode()
                    .map(|m| m.id.to_string())
                    .unwrap_or_default();
                self.cloud_fields.clear();
                for cf in cloud.fields {
                    if let Some(default_val) = cf.default_value {
                        self.cloud_fields
                            .insert(cf.id.to_string(), default_val.to_string());
                    }
                }
            }
            ConnectionFormKind::File | ConnectionFormKind::Server => {
                self.cloud_auth_mode.clear();
                self.cloud_fields.clear();
            }
        }
    }

    /// Returns the active [`CloudAuthModeSpec`] for `cloud`, falling back to its default mode.
    pub fn active_cloud_auth_mode<'a>(
        &self,
        cloud: &'a CloudFormSpec,
    ) -> Option<&'a CloudAuthModeSpec> {
        cloud
            .auth_mode(&self.cloud_auth_mode)
            .or_else(|| cloud.default_auth_mode())
    }

    /// Switches `cloud_auth_mode` to `mode_id` and drops any pending OAuth tokens.
    ///
    /// When edit flags are provided and the store currently holds OAuth tokens, those flags are
    /// marked cleared so `oauth_status` drops to `NotSignedIn` and Save removes stale tokens
    /// unless the user signs in again under the new mode.
    pub fn switch_cloud_auth_mode(
        &mut self,
        mode_id: &str,
        stored: Option<&StoredSecrets>,
        cleared: Option<&mut StoredSecrets>,
    ) -> bool {
        if self.cloud_auth_mode == mode_id {
            return false;
        }
        self.cloud_auth_mode = mode_id.to_string();
        self.oauth_tokens = None;
        if let (Some(stored), Some(cleared)) = (stored, cleared)
            && (stored.oauth_access_token
                || stored.oauth_refresh_token
                || stored.oauth_expires_at.is_some())
        {
            cleared.oauth_access_token = true;
            cleared.oauth_refresh_token = true;
        }
        true
    }

    /// Returns `true` when `field_id` is visible under the active authentication mode.
    pub fn is_cloud_field_visible(&self, cloud: &CloudFormSpec, field_id: &str) -> bool {
        match self.active_cloud_auth_mode(cloud) {
            Some(mode) => mode.visible_fields.contains(&field_id),
            None => true,
        }
    }

    /// Returns `true` when `field` is visible and required under the active authentication mode.
    pub fn is_cloud_field_required(&self, cloud: &CloudFormSpec, field: &CloudFieldSpec) -> bool {
        self.is_cloud_field_visible(cloud, field.id)
            && (field.required
                || self
                    .active_cloud_auth_mode(cloud)
                    .is_some_and(|m| m.required_fields.contains(&field.id)))
    }

    /// Computes the UI OAuth sign-in state from pending form tokens and stored/cleared flags.
    pub fn oauth_status(
        &self,
        stored: &StoredSecrets,
        cleared: &StoredSecrets,
    ) -> OAuthUiStatus {
        if let Some(tokens) = &self.oauth_tokens {
            return OAuthUiStatus::SignedIn {
                expires_at: Some(tokens.expires_at),
            };
        }
        let has_stored = stored.oauth_access_token || stored.oauth_refresh_token;
        let is_cleared = cleared.oauth_access_token && cleared.oauth_refresh_token;
        if has_stored && !is_cleared {
            OAuthUiStatus::SignedIn {
                expires_at: stored.oauth_expires_at,
            }
        } else {
            OAuthUiStatus::NotSignedIn
        }
    }

    /// Prepares the browser OAuth flow request for the form's current engine and auth mode.
    pub fn build_oauth_launch(
        &self,
        stored_client_secret: Option<&str>,
    ) -> manta_core::Result<CloudOAuthLaunch> {
        self.build_oauth_launch_for_spec(self.engine.spec(), stored_client_secret)
    }

    /// Prepares the browser OAuth flow request against an explicit [`EngineSpec`].
    pub fn build_oauth_launch_for_spec(
        &self,
        spec: &EngineSpec,
        stored_client_secret: Option<&str>,
    ) -> manta_core::Result<CloudOAuthLaunch> {
        let ConnectionFormKind::Cloud(cloud) = spec.form_kind else {
            return Err(manta_core::MantaError::Unsupported(
                tr("Browser OAuth is only supported for cloud engines").into(),
            ));
        };
        let active_mode = self.active_cloud_auth_mode(cloud);
        if !active_mode.is_some_and(|m| m.uses_interactive_oauth) {
            return Err(manta_core::MantaError::Unsupported(
                tr("Selected authentication mode does not use browser OAuth").into(),
            ));
        }

        let cloud_val = |id: &str| {
            self.cloud_fields
                .get(id)
                .and_then(|s| trimmed(s))
        };
        let typed_client_secret = self
            .cloud_fields
            .get("client_secret")
            .and_then(|s| secret(s));
        let effective_secret_owned = typed_client_secret.or_else(|| {
            stored_client_secret
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
        let effective_secret = effective_secret_owned.as_deref();
        let redirect_port = self
            .cloud_fields
            .get("oauth_redirect_port")
            .and_then(|s| port(s));

        match spec.options_kind {
            EngineOptionsKind::Snowflake => {
                let account = cloud_val("account").ok_or_else(|| {
                    manta_core::MantaError::Auth(
                        tr("Snowflake account identifier is required before signing in").into(),
                    )
                })?;
                let mode_id = active_mode.map(|m| m.id).unwrap_or("");
                if mode_id == "browser_sso" {
                    Ok(CloudOAuthLaunch::SnowflakeExternalBrowser(
                        SnowflakeExternalBrowserConfig {
                            account,
                            username: cloud_val("username"),
                            warehouse: cloud_val("warehouse"),
                            role: cloud_val("role"),
                            database: cloud_val("database"),
                            schema: cloud_val("schema"),
                            redirect_port,
                            base_url_override: None,
                        },
                    ))
                } else {
                    let client_id = cloud_val("oauth_client_id").ok_or_else(|| {
                        manta_core::MantaError::Auth(
                            tr("OAuth Client ID is required before signing in").into(),
                        )
                    })?;
                    let scope = cloud_val("oauth_scope");
                    let cfg = OAuthProviderConfig::snowflake(
                        &account,
                        &client_id,
                        effective_secret,
                        scope.as_deref(),
                        redirect_port,
                    )?;
                    Ok(CloudOAuthLaunch::Pkce(cfg))
                }
            }
            EngineOptionsKind::BigQuery => {
                let client_id = cloud_val("oauth_client_id");
                let cfg = OAuthProviderConfig::bigquery(client_id.as_deref(), effective_secret)?;
                Ok(CloudOAuthLaunch::Pkce(cfg))
            }
            EngineOptionsKind::Databricks => {
                let workspace_host = cloud_val("workspace_host").ok_or_else(|| {
                    manta_core::MantaError::Auth(
                        tr("Databricks workspace host is required before signing in").into(),
                    )
                })?;
                Ok(CloudOAuthLaunch::DatabricksPkce {
                    workspace_host,
                    client_id: cloud_val("oauth_client_id"),
                    client_secret: effective_secret_owned,
                    redirect_port,
                })
            }
            EngineOptionsKind::None
            | EngineOptionsKind::ClickHouse
            | EngineOptionsKind::Redshift
            | EngineOptionsKind::TrinoPresto
            | EngineOptionsKind::Druid
            | EngineOptionsKind::Pinot
            | EngineOptionsKind::Athena
            | EngineOptionsKind::MongoDb
            | EngineOptionsKind::Redis => Err(manta_core::MantaError::Unsupported(
                tr("This engine does not support interactive browser OAuth").into(),
            )),
        }
    }

    /// Builds a minimal transport-only [`ConnectionConfig`] + [`ResolvedSecrets`] for running
    /// browser OAuth HTTP requests (TLS enabled by default, preserving any configured tunnel).
    pub fn transport_for_oauth(&self, spec: &EngineSpec) -> (ConnectionConfig, ResolvedSecrets) {
        let mut cfg = ConnectionConfig::new("oauth", self.engine, self.env_tag);
        let mut secrets = ResolvedSecrets::default();
        if spec.features.supports_ssh_tunnel {
            self.build_tunnel(&mut cfg, &mut secrets);
        }
        if spec.features.supports_tls && self.tls_enabled {
            cfg.tls = TlsConfig {
                enabled: true,
                ca_cert_path: user_path(&self.tls_ca_cert_path),
                client_cert_path: user_path(&self.tls_client_cert_path),
                client_key_secret_ref: None,
                danger_accept_invalid_certs: self.tls_accept_invalid_certs,
            };
        } else {
            cfg.tls.enabled = true;
        }
        (cfg, secrets)
    }

    /// Whether the engine is file based (path) rather than network based (host/port).
    pub fn is_file_engine(&self) -> bool {
        is_file_engine(self.engine)
    }

    /// True when the saved connection would need the prod auto-approve warning.
    pub fn shows_prod_warning(&self) -> bool {
        let mut probe = ConnectionConfig::new("", self.engine, self.env_tag);
        probe.access_mode = self.access_mode;
        probe.requires_prod_auto_approve_warning()
    }

    pub(crate) fn kv_topology(&self) -> KvTopology {
        let id = self.extra_fields.get("topology").map_or("", |id| id.trim());
        KvTopology::from_id(id).unwrap_or_default()
    }

    /// Sets the `Select` field `id`. Another topology takes its default port with it, but keeps a
    /// port that is not the default of the old one.
    pub fn choose(&mut self, id: &str, value: &str) {
        let old = self.kv_topology();
        self.extra_fields.insert(id.into(), value.into());
        let new = self.kv_topology();
        if new != old && self.port == old.default_port().to_string() {
            self.port = new.default_port().to_string();
        }
    }

    /// The labels of Host and Port.
    pub fn address_labels(&self) -> (&'static str, &'static str) {
        match self.kv_topology() {
            KvTopology::Standalone | KvTopology::Cluster => (tr("Host"), tr("Port")),
            KvTopology::Sentinel => (tr("First Sentinel host"), tr("Sentinel port")),
        }
    }

    pub fn port_placeholder(&self) -> String {
        match self.kv_topology() {
            KvTopology::Standalone | KvTopology::Cluster => tr("Port").into(),
            topology @ KvTopology::Sentinel => topology.default_port().to_string(),
        }
    }

    /// Whether the form shows `field`. A hidden field keeps its value.
    pub fn shows_extra_field(&self, field: &ExtraFieldSpec) -> bool {
        let topology = self.kv_topology();
        let offered = self.engine.spec().kv_topologies;
        let supported = topology.unsupported(offered).is_none();
        match field.id {
            "topology" => offered.len() > 1 || !supported,
            "extra_nodes" => supported && topology != KvTopology::Standalone,
            "sentinel_master" | "sentinel_uses_auth" => {
                supported && topology == KvTopology::Sentinel
            }
            _ => true,
        }
    }

    /// The values of a `Select` field that the form offers.
    pub fn offered_values(
        &self,
        id: &str,
        values: &[(&'static str, &'static str)],
    ) -> Vec<(&'static str, &'static str)> {
        let topologies = self.engine.spec().kv_topologies;
        let offered = |value: &str| {
            let topology = KvTopology::from_id(value).filter(|_| id == "topology");
            topology.is_none_or(|topology| topology.unsupported(topologies).is_none())
        };
        values.iter().copied().filter(|(value, _)| offered(value)).collect()
    }

    /// Says that Manta cannot connect to this kind of server.
    pub fn topology_notice(&self) -> Option<String> {
        let why = self.kv_topology().unsupported(self.engine.spec().kv_topologies)?;
        Some(format!(
            "{why} {}",
            tr("You can save the connection, and its settings are kept.")
        ))
    }

    /// [`ConnectionConfig::topology_problems`] of the config that this form makes.
    pub(crate) fn topology_problems(&self, spec: &EngineSpec) -> Vec<(&'static str, String)> {
        let mut cfg = ConnectionConfig::new("", self.engine, self.env_tag);
        cfg.default_database = trimmed(&self.database);
        cfg.engine_options = self.build_engine_options(spec, |id| {
            self.extra_fields.get(id).and_then(|s| trimmed(s))
        });
        self.build_tunnel(&mut cfg, &mut ResolvedSecrets::default());
        cfg.topology_problems()
    }

    /// All validation problems, in field order. Empty when the form can be saved.
    pub fn validate(&self) -> Vec<FieldError> {
        self.validate_for_spec(
            self.engine.spec(),
            &StoredSecrets::default(),
            &StoredSecrets::default(),
        )
    }

    /// All validation problems against `spec`, taking stored and cleared secret flags into account.
    pub fn validate_for_spec(
        &self,
        spec: &EngineSpec,
        stored: &StoredSecrets,
        cleared: &StoredSecrets,
    ) -> Vec<FieldError> {
        let mut errors = Vec::new();
        if trimmed(&self.name).is_none() {
            errors.push(FieldError::new(Field::Name, tr("Name is required")));
        }
        if agent_query_timeout(&self.agent_query_timeout).is_none() {
            errors.push(FieldError::new(
                Field::AgentQueryTimeout,
                tr("Agent query timeout must be a whole number of seconds (0 = no limit)"),
            ));
        }

        match spec.form_kind {
            ConnectionFormKind::File => {
                if trimmed(&self.file_path).is_none() {
                    errors.push(FieldError::new(
                        Field::FilePath,
                        tr("Database file path is required"),
                    ));
                }
                if spec.features.supports_ssh_tunnel {
                    self.validate_tunnel(&mut errors);
                }
                return errors;
            }
            ConnectionFormKind::Server => {
                if trimmed(&self.host).is_none() {
                    errors.push(FieldError::new(Field::Host, tr("Host is required")));
                }
                let mongo_srv = if spec.options_kind == EngineOptionsKind::MongoDb {
                    match parse_bool_extra(self.extra_fields.get("use_srv").map(String::as_str)) {
                        Ok(v) => v,
                        Err(()) => {
                            errors.push(FieldError::new(
                                Field::ExtraField("use_srv"),
                                tr("SRV DNS discovery must be true or false"),
                            ));
                            false
                        }
                    }
                } else {
                    false
                };
                if mongo_srv {
                    if !self.port.trim().is_empty() {
                        errors.push(FieldError::new(
                            Field::Port,
                            tr("Port cannot be set when SRV DNS discovery is enabled"),
                        ));
                    }
                } else if port(&self.port).is_none() {
                    errors.push(FieldError::new(Field::Port, tr("Port must be 1-65535")));
                }
                if spec.options_kind == EngineOptionsKind::MongoDb {
                    let additional_hosts = parse_additional_hosts(
                        self.extra_fields
                            .get("additional_hosts")
                            .map(String::as_str),
                    );
                    let has_ssh = self.tunnel_mode == TunnelMode::Ssh
                        || self.ssh_profile_id.is_some();
                    if mongo_srv {
                        if !additional_hosts.is_empty() {
                            errors.push(FieldError::new(
                                Field::ExtraField("additional_hosts"),
                                tr("Additional hosts cannot be combined with SRV DNS discovery"),
                            ));
                        }
                        if has_ssh {
                            errors.push(FieldError::new(
                                Field::ExtraField("use_srv"),
                                tr("SRV DNS discovery cannot be combined with an SSH tunnel"),
                            ));
                        }
                    } else if !additional_hosts.is_empty() && has_ssh {
                        errors.push(FieldError::new(
                            Field::ExtraField("additional_hosts"),
                            tr("Additional hosts cannot be combined with an SSH tunnel"),
                        ));
                    }
                }
                if spec.options_kind == EngineOptionsKind::Redis {
                    for (id, message) in self.topology_problems(spec) {
                        let field = match id {
                            "database" => Field::Database,
                            id => Field::ExtraField(id),
                        };
                        errors.push(FieldError::new(field, message));
                    }
                }
                for ef in spec.server_extra_fields {
                    let raw = self.extra_fields.get(ef.id).map(String::as_str).unwrap_or("");
                    validate_declarative_field(
                        &mut errors,
                        DeclarativeFieldCheck {
                            field: Field::ExtraField(ef.id),
                            id: ef.id,
                            label: ef.label,
                            kind: ef.kind,
                            required: ef.required,
                            raw,
                        },
                        stored,
                        cleared,
                    );
                }
            }
            ConnectionFormKind::Cloud(cloud) => {
                for cf in cloud.fields {
                    if !self.is_cloud_field_visible(cloud, cf.id) {
                        continue;
                    }
                    let raw = self.cloud_fields.get(cf.id).map(String::as_str).unwrap_or("");
                    let required = self.is_cloud_field_required(cloud, cf);
                    validate_declarative_field(
                        &mut errors,
                        DeclarativeFieldCheck {
                            field: Field::CloudField(cf.id),
                            id: cf.id,
                            label: cf.label,
                            kind: cf.kind,
                            required,
                            raw,
                        },
                        stored,
                        cleared,
                    );
                }
                if spec.options_kind == EngineOptionsKind::BigQuery
                    && self.cloud_auth_mode == "service_account_json"
                {
                    let raw_json = self
                        .cloud_fields
                        .get("service_account_json")
                        .map(String::as_str)
                        .unwrap_or("");
                    let raw_path = self
                        .cloud_fields
                        .get("service_account_path")
                        .map(String::as_str)
                        .unwrap_or("");
                    let kept_json = stored.has_field("service_account_json")
                        && !cleared.has_field("service_account_json");
                    if secret(raw_json).is_none() && !kept_json && trimmed(raw_path).is_none() {
                        errors.push(FieldError::new(
                            Field::CloudField("service_account_json"),
                            tr("Provide Service Account JSON or a Service Account Key Path"),
                        ));
                    }
                }
            }
        }

        if spec.features.supports_ssh_tunnel {
            self.validate_tunnel(&mut errors);
        }
        if spec.features.supports_tls && self.tls_enabled {
            let stored_tls_key = stored.tls_client_key && !cleared.tls_client_key;
            let cert = trimmed(&self.tls_client_cert_path).is_some();
            let key = trimmed(&self.tls_client_key_path).is_some();
            if key && !cert {
                errors.push(FieldError::new(
                    Field::TlsClientCert,
                    tr("Client certificate is required with a client key"),
                ));
            }
            if cert && !key && !stored_tls_key {
                errors.push(FieldError::new(
                    Field::TlsClientKey,
                    tr("Client key is required with a client certificate"),
                ));
            }
        }
        errors
    }

    /// The form for editing `cfg`: every field prefilled except secrets and the mTLS key path,
    /// which stay empty (the store keeps the key contents, not the path).
    pub fn from_config(cfg: &ConnectionConfig) -> Self {
        Self::from_config_with_spec(cfg, cfg.engine.spec())
    }

    /// Loads `cfg` into a form using an explicit [`EngineSpec`].
    pub fn from_config_with_spec(cfg: &ConnectionConfig, spec: &EngineSpec) -> Self {
        let mut f = Self::new_for_spec(spec);
        f.engine = cfg.engine;
        f.name = cfg.name.clone();
        f.env_tag = cfg.env_tag;
        f.access_mode = cfg.access_mode;
        f.host = cfg.host.clone().unwrap_or_default();
        f.port = cfg.port.map(|p| p.to_string()).unwrap_or_default();
        f.username = cfg.username.clone().unwrap_or_default();
        f.database = cfg.default_database.clone().unwrap_or_default();
        f.file_path = path_text(cfg.file_path.as_deref());
        if matches!(spec.form_kind, ConnectionFormKind::Cloud(_)) {
            set_opt_field(&mut f.cloud_fields, "username", cfg.username.as_deref());
            set_opt_field(
                &mut f.cloud_fields,
                "database",
                cfg.default_database.as_deref(),
            );
        }
        match (&cfg.engine_options, spec.options_kind) {
            (None, EngineOptionsKind::ClickHouse) => {
                set_opt_field(&mut f.extra_fields, "native_port", None);
            }
            (None, _) => {}
            (Some(EngineOptions::ClickHouse { native_port }), _) => {
                set_opt_field(
                    &mut f.extra_fields,
                    "native_port",
                    native_port.map(|p| p.to_string()).as_deref(),
                );
            }
            (
                Some(EngineOptions::Redshift {
                    auth_mode,
                    aws_region,
                    aws_profile,
                    cluster_id,
                    workgroup,
                }),
                _,
            ) => {
                f.extra_fields
                    .insert("auth_mode".into(), redshift_auth_id(*auth_mode).into());
                set_opt_field(&mut f.extra_fields, "aws_region", aws_region.as_deref());
                set_opt_field(&mut f.extra_fields, "aws_profile", aws_profile.as_deref());
                set_opt_field(&mut f.extra_fields, "cluster_id", cluster_id.as_deref());
                set_opt_field(&mut f.extra_fields, "workgroup", workgroup.as_deref());
            }
            (
                Some(EngineOptions::TrinoPresto {
                    catalog,
                    schema,
                    auth_mode,
                }),
                _,
            ) => {
                f.extra_fields
                    .insert("auth_mode".into(), http_auth_id(*auth_mode).into());
                set_opt_field(&mut f.extra_fields, "catalog", catalog.as_deref());
                set_opt_field(&mut f.extra_fields, "schema", schema.as_deref());
            }
            (Some(EngineOptions::Druid { auth_mode }), _) => {
                f.extra_fields
                    .insert("auth_mode".into(), http_auth_id(*auth_mode).into());
            }
            (
                Some(EngineOptions::Pinot {
                    controller_url,
                    auth_mode,
                }),
                _,
            ) => {
                f.extra_fields
                    .insert("auth_mode".into(), http_auth_id(*auth_mode).into());
                set_opt_field(
                    &mut f.extra_fields,
                    "controller_url",
                    controller_url.as_deref(),
                );
            }
            (
                Some(EngineOptions::Snowflake {
                    account,
                    warehouse,
                    role,
                    schema,
                    auth_mode,
                    oauth_client_id,
                    oauth_redirect_port,
                    oauth_scope,
                }),
                _,
            ) => {
                f.cloud_auth_mode = snowflake_auth_id(*auth_mode).into();
                set_opt_field(&mut f.cloud_fields, "account", Some(account.as_str()));
                set_opt_field(&mut f.cloud_fields, "warehouse", warehouse.as_deref());
                set_opt_field(&mut f.cloud_fields, "role", role.as_deref());
                set_opt_field(&mut f.cloud_fields, "schema", schema.as_deref());
                set_opt_field(
                    &mut f.cloud_fields,
                    "oauth_client_id",
                    oauth_client_id.as_deref(),
                );
                set_opt_field(
                    &mut f.cloud_fields,
                    "oauth_redirect_port",
                    oauth_redirect_port.map(|p| p.to_string()).as_deref(),
                );
                set_opt_field(&mut f.cloud_fields, "oauth_scope", oauth_scope.as_deref());
            }
            (
                Some(EngineOptions::BigQuery {
                    project_id,
                    location,
                    auth_mode,
                    service_account_path,
                    oauth_client_id,
                    max_bytes_billed,
                }),
                _,
            ) => {
                f.cloud_auth_mode = bigquery_auth_id(*auth_mode).into();
                set_opt_field(&mut f.cloud_fields, "project_id", Some(project_id.as_str()));
                set_opt_field(&mut f.cloud_fields, "location", location.as_deref());
                set_opt_field(
                    &mut f.cloud_fields,
                    "service_account_path",
                    service_account_path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .as_deref(),
                );
                set_opt_field(
                    &mut f.cloud_fields,
                    "oauth_client_id",
                    oauth_client_id.as_deref(),
                );
                set_opt_field(
                    &mut f.cloud_fields,
                    "max_bytes_billed",
                    max_bytes_billed.map(|b| b.to_string()).as_deref(),
                );
            }
            (
                Some(EngineOptions::Databricks {
                    workspace_host,
                    http_path,
                    catalog,
                    schema,
                    auth_mode,
                    oauth_client_id,
                    oauth_redirect_port,
                }),
                _,
            ) => {
                f.cloud_auth_mode = databricks_auth_id(*auth_mode).into();
                set_opt_field(
                    &mut f.cloud_fields,
                    "workspace_host",
                    Some(workspace_host.as_str()),
                );
                set_opt_field(&mut f.cloud_fields, "http_path", Some(http_path.as_str()));
                set_opt_field(&mut f.cloud_fields, "catalog", catalog.as_deref());
                set_opt_field(&mut f.cloud_fields, "schema", schema.as_deref());
                set_opt_field(
                    &mut f.cloud_fields,
                    "oauth_client_id",
                    oauth_client_id.as_deref(),
                );
                set_opt_field(
                    &mut f.cloud_fields,
                    "oauth_redirect_port",
                    oauth_redirect_port.map(|p| p.to_string()).as_deref(),
                );
            }
            (
                Some(EngineOptions::Athena {
                    region,
                    workgroup,
                    s3_output_location,
                    catalog,
                    auth_mode,
                    aws_profile,
                }),
                _,
            ) => {
                f.cloud_auth_mode = aws_auth_id(*auth_mode).into();
                set_opt_field(&mut f.cloud_fields, "region", Some(region.as_str()));
                set_opt_field(&mut f.cloud_fields, "workgroup", Some(workgroup.as_str()));
                set_opt_field(
                    &mut f.cloud_fields,
                    "s3_output_location",
                    Some(s3_output_location.as_str()),
                );
                set_opt_field(&mut f.cloud_fields, "catalog", catalog.as_deref());
                set_opt_field(&mut f.cloud_fields, "aws_profile", aws_profile.as_deref());
            }
            (
                Some(EngineOptions::MongoDb {
                    use_srv,
                    additional_hosts,
                    auth_source,
                    replica_set,
                    read_preference,
                }),
                _,
            ) => {
                set_opt_field(
                    &mut f.extra_fields,
                    "use_srv",
                    (*use_srv).then_some("true"),
                );
                let joined_hosts = (!additional_hosts.is_empty()).then(|| additional_hosts.join(", "));
                set_opt_field(
                    &mut f.extra_fields,
                    "additional_hosts",
                    joined_hosts.as_deref(),
                );
                set_opt_field(&mut f.extra_fields, "auth_source", auth_source.as_deref());
                set_opt_field(&mut f.extra_fields, "replica_set", replica_set.as_deref());
                set_opt_field(
                    &mut f.extra_fields,
                    "read_preference",
                    read_preference.as_deref(),
                );
            }
            (
                Some(EngineOptions::Redis {
                    topology,
                    extra_nodes,
                    sentinel_master,
                    sentinel_uses_auth,
                    key_separator,
                }),
                _,
            ) => {
                let fields = &mut f.extra_fields;
                set_opt_field(fields, "topology", Some(topology.id()));
                set_opt_field(fields, "extra_nodes", Some(&extra_nodes.join(", ")));
                set_opt_field(fields, "sentinel_master", sentinel_master.as_deref());
                set_opt_field(
                    fields,
                    "sentinel_uses_auth",
                    sentinel_uses_auth.then_some("true"),
                );
                set_opt_field(fields, "key_separator", key_separator.as_deref());
            }
        }
        if let Some(ssh) = &cfg.ssh {
            f.tunnel_mode = TunnelMode::Ssh;
            f.ssh_host = ssh.host.clone();
            f.ssh_port = ssh.port.to_string();
            f.ssh_username = ssh.username.clone();
            f.ssh_auth = ssh.auth_method().into();
            f.ssh_key_path = path_text(ssh.private_key_path.as_deref());
            if let Some(jump) = &ssh.jump_host {
                f.jump_enabled = true;
                f.jump_host = jump.host.clone();
                f.jump_port = jump.port.to_string();
                f.jump_username = jump.username.clone();
                f.jump_auth = jump.auth_method().into();
                f.jump_key_path = path_text(jump.private_key_path.as_deref());
            }
        } else if let Some(cmd) = &cfg.tunnel_command {
            f.tunnel_mode = TunnelMode::Command;
            f.tunnel_command = cmd.command.clone();
            f.tunnel_local_port = cmd.local_port.map(|p| p.to_string()).unwrap_or_default();
            f.tunnel_ready_timeout = cmd.ready_timeout_secs.to_string();
        }
        f.tls_enabled = cfg.tls.enabled;
        f.tls_ca_cert_path = path_text(cfg.tls.ca_cert_path.as_deref());
        f.tls_client_cert_path = path_text(cfg.tls.client_cert_path.as_deref());
        f.tls_accept_invalid_certs = cfg.tls.danger_accept_invalid_certs;
        f.project_repo_path = cfg.project_repo_path.clone();
        f.group = cfg.group.clone().unwrap_or_default();
        f.tags = cfg.tags.join(", ");
        f.favorite = cfg.favorite;
        f.agent_query_timeout = cfg.agent_query_timeout_secs.to_string();
        f.credential_profile_id = cfg.credential_profile_id.clone();
        f.ssh_profile_id = cfg.ssh_profile_id.clone();
        if let Some(iam) = &cfg.aws_iam {
            f.aws_iam_region = iam.region.clone();
            f.aws_iam_profile = iam.profile.clone().unwrap_or_default();
        }
        if let Some(proxy) = &cfg.socks5_proxy {
            f.socks5_host = proxy.host.clone();
            f.socks5_port = proxy.port.to_string();
        }
        f
    }

    /// Edit-mode counterpart of [`Self::to_config_and_secrets`]: the config keeps `original`'s
    /// id, `secret_ref` and engine, and each secret becomes an edit. A typed value is `Set`,
    /// a flag in `cleared` is `Clear`, anything else is `Keep`. An empty mTLS key path counts
    /// as a present key only when the original had TLS on with a client cert and it is not being cleared.
    pub fn to_config_and_edits(
        &self,
        original: &ConnectionConfig,
        cleared: &StoredSecrets,
    ) -> Result<(ConnectionConfig, SecretEdits), Vec<FieldError>> {
        let mut stored = StoredSecrets::default();
        if original.tls.enabled && original.tls.client_cert_path.is_some() {
            stored.tls_client_key = true;
        }
        self.to_config_and_edits_with_stored(original, &stored, cleared)
    }

    /// Edit-mode conversion using the caller's known [`StoredSecrets`] flags.
    pub fn to_config_and_edits_with_stored(
        &self,
        original: &ConnectionConfig,
        stored: &StoredSecrets,
        cleared: &StoredSecrets,
    ) -> Result<(ConnectionConfig, SecretEdits), Vec<FieldError>> {
        self.to_config_and_edits_for_spec(original.engine.spec(), original, stored, cleared)
    }

    /// Edit-mode conversion against an explicit [`EngineSpec`].
    pub fn to_config_and_edits_for_spec(
        &self,
        spec: &EngineSpec,
        original: &ConnectionConfig,
        stored: &StoredSecrets,
        cleared: &StoredSecrets,
    ) -> Result<(ConnectionConfig, SecretEdits), Vec<FieldError>> {
        let mut form = self.clone();
        form.engine = original.engine;
        let mut effective_stored = *stored;
        if original.tls.enabled && original.tls.client_cert_path.is_some() {
            effective_stored.tls_client_key = true;
        }
        let errors = form.validate_for_spec(spec, &effective_stored, cleared);
        if !errors.is_empty() {
            return Err(errors);
        }
        let (mut cfg, typed) = form.build_for_spec(spec)?;
        // Preserve Redshift Password auth when editing an existing Password connection that
        // already carried cluster_id/workgroup metadata and keeps its stored password unchanged.
        if let (
            Some(EngineOptions::Redshift {
                auth_mode: orig_auth,
                cluster_id: orig_cluster,
                workgroup: orig_wg,
                ..
            }),
            Some(EngineOptions::Redshift {
                auth_mode,
                cluster_id,
                workgroup,
                ..
            }),
        ) = (&original.engine_options, &mut cfg.engine_options)
            && !spec
                .server_extra_fields
                .iter()
                .any(|ef| ef.id == "auth_mode")
            && *orig_auth == RedshiftAuthMode::Password
            && stored.password
            && !cleared.password
            && self.password.is_empty()
        {
            let orig_had_iam_target = orig_cluster
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                || orig_wg.as_deref().is_some_and(|s| !s.trim().is_empty());
            let now_has_iam_target = cluster_id.is_some() || workgroup.is_some();
            if orig_had_iam_target && now_has_iam_target {
                *auth_mode = RedshiftAuthMode::Password;
            }
        }
        // When `auth_mode` is not an explicit UI widget on Wave 2 HTTP engines, infer
        // `HttpAuthMode` from newly typed secrets or preserved stored secrets so
        // `store::applicable_secrets` retains the active credential.
        if !spec
            .server_extra_fields
            .iter()
            .any(|ef| ef.id == "auth_mode")
            && let Some(
                EngineOptions::TrinoPresto { auth_mode, .. }
                | EngineOptions::Druid { auth_mode }
                | EngineOptions::Pinot { auth_mode, .. },
            ) = &mut cfg.engine_options
        {
            let typed_token = self
                .extra_fields
                .get("access_token")
                .and_then(|s| secret(s))
                .is_some();
            let typed_password = secret(&self.password).is_some();
            let orig_auth = match &original.engine_options {
                Some(
                    EngineOptions::TrinoPresto { auth_mode, .. }
                    | EngineOptions::Druid { auth_mode }
                    | EngineOptions::Pinot { auth_mode, .. },
                ) => Some(*auth_mode),
                Some(
                    EngineOptions::ClickHouse { .. }
                    | EngineOptions::Redshift { .. }
                    | EngineOptions::Snowflake { .. }
                    | EngineOptions::BigQuery { .. }
                    | EngineOptions::Databricks { .. }
                    | EngineOptions::Athena { .. }
                    | EngineOptions::MongoDb { .. }
                    | EngineOptions::Redis { .. },
                )
                | None => None,
            };
            let keep_bearer = stored.access_token && !cleared.access_token;
            let keep_basic = stored.password && !cleared.password;
            *auth_mode = if typed_token {
                HttpAuthMode::BearerToken
            } else if typed_password {
                HttpAuthMode::Basic
            } else if orig_auth == Some(HttpAuthMode::BearerToken) && keep_bearer {
                HttpAuthMode::BearerToken
            } else if orig_auth == Some(HttpAuthMode::Basic) && keep_basic {
                HttpAuthMode::Basic
            } else if keep_bearer {
                HttpAuthMode::BearerToken
            } else if keep_basic {
                HttpAuthMode::Basic
            } else {
                HttpAuthMode::None
            };
        }
        cfg.id = original.id.clone();
        cfg.secret_ref = original.secret_ref.clone();
        cfg.credential_source = original.credential_source.clone();
        let edit = |typed: Option<String>, clear: bool| match typed {
            Some(v) => SecretEdit::Set(v),
            None if clear => SecretEdit::Clear,
            None => SecretEdit::Keep,
        };
        let oauth_cleared = cleared.oauth_access_token || cleared.oauth_refresh_token;
        let has_oauth_token = typed.oauth_access_token.is_some();
        let edits = SecretEdits {
            password: edit(typed.password, cleared.password),
            sqlcipher_key: edit(typed.sqlcipher_key, cleared.sqlcipher_key),
            ssh_password: edit(typed.ssh_password, cleared.ssh_password),
            ssh_passphrase: edit(typed.ssh_passphrase, cleared.ssh_passphrase),
            jump_ssh_password: edit(typed.jump_ssh_password, cleared.jump_ssh_password),
            jump_ssh_passphrase: edit(typed.jump_ssh_passphrase, cleared.jump_ssh_passphrase),
            tls_client_key_pem: edit(typed.tls_client_key_pem, cleared.tls_client_key),
            access_token: edit(typed.access_token, cleared.access_token),
            private_key_pem: edit(typed.private_key_pem, cleared.private_key_pem),
            private_key_passphrase: edit(
                typed.private_key_passphrase,
                cleared.private_key_passphrase,
            ),
            service_account_json: edit(typed.service_account_json, cleared.service_account_json),
            client_secret: edit(typed.client_secret, cleared.client_secret),
            aws_access_key_id: edit(typed.aws_access_key_id, cleared.aws_access_key_id),
            aws_secret_access_key: edit(
                typed.aws_secret_access_key,
                cleared.aws_secret_access_key,
            ),
            aws_session_token: edit(typed.aws_session_token, cleared.aws_session_token),
            oauth_access_token: if let Some(tok) = typed.oauth_access_token {
                SecretEdit::Set(tok)
            } else if oauth_cleared {
                SecretEdit::Clear
            } else {
                SecretEdit::Keep
            },
            oauth_refresh_token: if has_oauth_token {
                match typed.oauth_refresh_token {
                    Some(rt) => SecretEdit::Set(rt),
                    None => SecretEdit::Clear,
                }
            } else if oauth_cleared {
                SecretEdit::Clear
            } else {
                SecretEdit::Keep
            },
            oauth_expires_at: if has_oauth_token {
                Some(typed.oauth_expires_at)
            } else if oauth_cleared {
                Some(None)
            } else {
                None
            },
        };
        Ok((cfg, edits))
    }

    /// Builds the config to persist and the secrets for the secret store.
    ///
    /// Only fields that apply to the engine are kept. Reads the mTLS client key file when one
    /// is set (so call this off the UI thread).
    pub fn to_config_and_secrets(
        &self,
    ) -> Result<(ConnectionConfig, ResolvedSecrets), Vec<FieldError>> {
        self.to_config_and_secrets_for_spec(self.engine.spec())
    }

    /// Validates and builds the config/secrets against an explicit [`EngineSpec`].
    pub fn to_config_and_secrets_for_spec(
        &self,
        spec: &EngineSpec,
    ) -> Result<(ConnectionConfig, ResolvedSecrets), Vec<FieldError>> {
        let errors = self.validate_for_spec(
            spec,
            &StoredSecrets::default(),
            &StoredSecrets::default(),
        );
        if !errors.is_empty() {
            return Err(errors);
        }
        self.build_for_spec(spec)
    }

    /// Conversion without validation (callers validate first).
    fn build_for_spec(
        &self,
        spec: &EngineSpec,
    ) -> Result<(ConnectionConfig, ResolvedSecrets), Vec<FieldError>> {
        let name = trimmed(&self.name).unwrap_or_default();
        let mut cfg = ConnectionConfig::new(name, self.engine, self.env_tag);
        cfg.access_mode = self.access_mode;
        cfg.project_repo_path = self.project_repo_path.clone();
        cfg.group = normalize_group(&self.group);
        cfg.tags = parse_tags_csv(&self.tags);
        cfg.favorite = self.favorite;
        cfg.agent_query_timeout_secs = agent_query_timeout(&self.agent_query_timeout)
            .unwrap_or(DEFAULT_AGENT_QUERY_TIMEOUT_SECS);
        let mut secrets = ResolvedSecrets::default();

        match spec.form_kind {
            ConnectionFormKind::File => {
                cfg.file_path = trimmed(&self.file_path).map(PathBuf::from);
                if spec.features.supports_file_encryption {
                    secrets.sqlcipher_key = secret(&self.sqlcipher_key);
                }
                if spec.features.supports_ssh_tunnel {
                    self.build_tunnel(&mut cfg, &mut secrets);
                }
                return Ok((cfg, secrets));
            }
            ConnectionFormKind::Server => {
                cfg.host = trimmed(&self.host);
                let mongo_srv = spec.options_kind == EngineOptionsKind::MongoDb
                    && parse_bool_extra(self.extra_fields.get("use_srv").map(String::as_str))
                        .unwrap_or(false);
                cfg.port = if mongo_srv { None } else { port(&self.port) };
                cfg.username = trimmed(&self.username);
                cfg.default_database = trimmed(&self.database);
                secrets.password = secret(&self.password);
                cfg.credential_profile_id = self.credential_profile_id.clone();
                if spec.features.supports_aws_iam
                    && let Some(region) = trimmed(&self.aws_iam_region)
                {
                    cfg.aws_iam = Some(AwsIamAuthConfig {
                        region,
                        profile: trimmed(&self.aws_iam_profile),
                    });
                }
                for ef in spec.server_extra_fields {
                    if ef.kind.is_secret() {
                        let raw = self.extra_fields.get(ef.id).map(String::as_str).unwrap_or("");
                        assign_secret_by_id(&mut secrets, ef.id, secret(raw));
                    }
                }
                cfg.engine_options = self.build_engine_options(spec, |id| {
                    self.extra_fields.get(id).and_then(|s| trimmed(s))
                });
            }
            ConnectionFormKind::Cloud(cloud) => {
                let visible_val = |id: &str| {
                    self.is_cloud_field_visible(cloud, id)
                        .then(|| self.cloud_fields.get(id).and_then(|s| trimmed(s)))
                        .flatten()
                };
                cfg.username = visible_val("username");
                cfg.default_database = visible_val("database");
                for cf in cloud.fields {
                    if cf.is_secret() && self.is_cloud_field_visible(cloud, cf.id) {
                        let raw = self.cloud_fields.get(cf.id).map(String::as_str).unwrap_or("");
                        assign_secret_by_id(&mut secrets, cf.id, secret(raw));
                    }
                }
                if self
                    .active_cloud_auth_mode(cloud)
                    .is_some_and(|m| m.uses_interactive_oauth)
                    && let Some(tokens) = &self.oauth_tokens
                {
                    secrets.oauth_access_token = Some(tokens.access_token.clone());
                    secrets.oauth_refresh_token = tokens.refresh_token.clone();
                    secrets.oauth_expires_at = Some(tokens.expires_at);
                }
                cfg.engine_options = self.build_engine_options(spec, visible_val);
            }
        }

        if spec.features.supports_ssh_tunnel {
            self.build_tunnel(&mut cfg, &mut secrets);
        }

        if spec.features.supports_tls && self.tls_enabled {
            cfg.tls = TlsConfig {
                enabled: true,
                ca_cert_path: user_path(&self.tls_ca_cert_path),
                client_cert_path: user_path(&self.tls_client_cert_path),
                client_key_secret_ref: None,
                danger_accept_invalid_certs: self.tls_accept_invalid_certs,
            };
            if let Some(path) = user_path(&self.tls_client_key_path) {
                let pem = std::fs::read_to_string(&path).map_err(|e| {
                    vec![FieldError::new(
                        Field::TlsClientKey,
                        trf!("Cannot read client key {path}: {err}", path = path.display(), err = e),
                    )]
                })?;
                secrets.tls_client_key_pem = Some(pem);
            }
        }
        Ok((cfg, secrets))
    }

    fn resolve_http_auth_mode<F>(&self, spec: &EngineSpec, get: &F) -> HttpAuthMode
    where
        F: Fn(&str) -> Option<String>,
    {
        if spec
            .server_extra_fields
            .iter()
            .any(|ef| ef.id == "auth_mode")
        {
            return get("auth_mode")
                .as_deref()
                .map(parse_http_auth_mode)
                .unwrap_or_default();
        }
        if self
            .extra_fields
            .get("access_token")
            .and_then(|s| secret(s))
            .is_some()
        {
            HttpAuthMode::BearerToken
        } else if secret(&self.password).is_some() {
            HttpAuthMode::Basic
        } else {
            HttpAuthMode::None
        }
    }

    fn build_engine_options<F>(&self, spec: &EngineSpec, get: F) -> Option<EngineOptions>
    where
        F: Fn(&str) -> Option<String>,
    {
        match spec.options_kind {
            EngineOptionsKind::None => None,
            EngineOptionsKind::ClickHouse => get("native_port")
                .and_then(|s| port(&s))
                .map(|native_port| EngineOptions::ClickHouse {
                    native_port: Some(native_port),
                }),
            EngineOptionsKind::Redshift => {
                let aws_region = get("aws_region");
                let aws_profile = get("aws_profile");
                let cluster_id = get("cluster_id");
                let workgroup = get("workgroup");
                let exposes_auth_mode = spec
                    .server_extra_fields
                    .iter()
                    .any(|ef| ef.id == "auth_mode");
                let auth_mode = if exposes_auth_mode {
                    get("auth_mode")
                        .as_deref()
                        .map(parse_redshift_auth_mode)
                        .unwrap_or_else(|| {
                            if cluster_id.is_some() || workgroup.is_some() {
                                RedshiftAuthMode::AwsIam
                            } else {
                                RedshiftAuthMode::Password
                            }
                        })
                } else if secret(&self.password).is_some() {
                    // Explicit password entry always overrides hidden edit-mode auth_mode.
                    RedshiftAuthMode::Password
                } else if cluster_id.is_some() || workgroup.is_some() {
                    RedshiftAuthMode::AwsIam
                } else if get("auth_mode").as_deref().map(parse_redshift_auth_mode)
                    == Some(RedshiftAuthMode::AwsIam)
                    && aws_region.is_some()
                {
                    // Preserve hostname-inferred IAM when aws_region remains set and password is blank.
                    RedshiftAuthMode::AwsIam
                } else {
                    RedshiftAuthMode::Password
                };
                Some(EngineOptions::Redshift {
                    auth_mode,
                    aws_region,
                    aws_profile,
                    cluster_id,
                    workgroup,
                })
            }
            EngineOptionsKind::TrinoPresto => Some(EngineOptions::TrinoPresto {
                catalog: get("catalog"),
                schema: get("schema"),
                auth_mode: self.resolve_http_auth_mode(spec, &get),
            }),
            EngineOptionsKind::Druid => Some(EngineOptions::Druid {
                auth_mode: self.resolve_http_auth_mode(spec, &get),
            }),
            EngineOptionsKind::Pinot => Some(EngineOptions::Pinot {
                controller_url: get("controller_url"),
                auth_mode: self.resolve_http_auth_mode(spec, &get),
            }),
            EngineOptionsKind::Snowflake => Some(EngineOptions::Snowflake {
                account: get("account").unwrap_or_default(),
                warehouse: get("warehouse"),
                role: get("role"),
                schema: get("schema"),
                auth_mode: parse_snowflake_auth_mode(&self.cloud_auth_mode),
                oauth_client_id: get("oauth_client_id"),
                oauth_redirect_port: get("oauth_redirect_port").and_then(|s| port(&s)),
                oauth_scope: get("oauth_scope"),
            }),
            EngineOptionsKind::BigQuery => Some(EngineOptions::BigQuery {
                project_id: get("project_id").unwrap_or_default(),
                location: get("location"),
                auth_mode: parse_bigquery_auth_mode(&self.cloud_auth_mode),
                service_account_path: get("service_account_path").and_then(|s| user_path(&s)),
                oauth_client_id: get("oauth_client_id"),
                max_bytes_billed: get("max_bytes_billed").and_then(|s| uint_u64(&s)),
            }),
            EngineOptionsKind::Databricks => Some(EngineOptions::Databricks {
                workspace_host: get("workspace_host").unwrap_or_default(),
                http_path: get("http_path").unwrap_or_default(),
                catalog: get("catalog"),
                schema: get("schema"),
                auth_mode: parse_databricks_auth_mode(&self.cloud_auth_mode),
                oauth_client_id: get("oauth_client_id"),
                oauth_redirect_port: get("oauth_redirect_port").and_then(|s| port(&s)),
            }),
            EngineOptionsKind::Athena => Some(EngineOptions::Athena {
                region: get("region").unwrap_or_default(),
                workgroup: get("workgroup").unwrap_or_default(),
                s3_output_location: get("s3_output_location").unwrap_or_default(),
                catalog: get("catalog"),
                auth_mode: parse_aws_auth_mode(&self.cloud_auth_mode),
                aws_profile: get("aws_profile"),
            }),
            EngineOptionsKind::MongoDb => {
                let use_srv = parse_bool_extra(get("use_srv").as_deref()).unwrap_or(false);
                let additional_hosts = parse_additional_hosts(get("additional_hosts").as_deref());
                let auth_source = get("auth_source");
                let replica_set = get("replica_set");
                let read_preference = get("read_preference");
                if !use_srv
                    && additional_hosts.is_empty()
                    && auth_source.is_none()
                    && replica_set.is_none()
                    && read_preference.is_none()
                {
                    None
                } else {
                    Some(EngineOptions::MongoDb {
                        use_srv,
                        additional_hosts,
                        auth_source,
                        replica_set,
                        read_preference,
                    })
                }
            }
            EngineOptionsKind::Redis => {
                let topology = self.kv_topology();
                let default_port = topology.default_port();
                let host = self.host.trim().trim_start_matches('[').trim_end_matches(']');
                let first_port = port(&self.port).unwrap_or(default_port);
                let mut extra_nodes = parse_additional_hosts(get("extra_nodes").as_deref());
                extra_nodes.retain(|node| {
                    !parse_node(node, default_port).is_ok_and(|(name, port)| {
                        name.eq_ignore_ascii_case(host) && port == first_port
                    })
                });
                EngineOptions::Redis {
                    topology,
                    extra_nodes,
                    sentinel_master: get("sentinel_master"),
                    sentinel_uses_auth: parse_bool_extra(get("sentinel_uses_auth").as_deref())
                        .unwrap_or(false),
                    // Not trimmed: a space can be part of the separator.
                    key_separator: self
                        .extra_fields
                        .get("key_separator")
                        .filter(|text| !text.trim().is_empty() && *text != DEFAULT_KEY_SEPARATOR)
                        .cloned(),
                }
                // An older Manta cannot read a file with a kind of options that it does not know.
                .unless_default()
            }
        }
    }

    fn validate_tunnel(&self, errors: &mut Vec<FieldError>) {
        match self.tunnel_mode {
            TunnelMode::Off => {}
            TunnelMode::Ssh => {
                if trimmed(&self.ssh_host).is_none() {
                    errors.push(FieldError::new(Field::SshHost, tr("SSH host is required")));
                }
                if port(&self.ssh_port).is_none() {
                    errors.push(FieldError::new(Field::SshPort, tr("SSH port must be 1-65535")));
                }
                if trimmed(&self.ssh_username).is_none() {
                    errors.push(FieldError::new(
                        Field::SshUsername,
                        tr("SSH username is required"),
                    ));
                }
                if self.ssh_auth == SshAuth::PrivateKey && trimmed(&self.ssh_key_path).is_none() {
                    errors.push(FieldError::new(
                        Field::SshKeyPath,
                        tr("Private key path is required"),
                    ));
                }
                if self.jump_enabled {
                    if trimmed(&self.jump_host).is_none() {
                        errors.push(FieldError::new(
                            Field::JumpHost,
                            tr("Jump host is required"),
                        ));
                    }
                    if port(&self.jump_port).is_none() {
                        errors.push(FieldError::new(
                            Field::JumpPort,
                            tr("Jump port must be 1-65535"),
                        ));
                    }
                    if trimmed(&self.jump_username).is_none() {
                        errors.push(FieldError::new(
                            Field::JumpUsername,
                            tr("Jump username is required"),
                        ));
                    }
                    if self.jump_auth == SshAuth::PrivateKey
                        && trimmed(&self.jump_key_path).is_none()
                    {
                        errors.push(FieldError::new(
                            Field::JumpKeyPath,
                            tr("Jump private key path is required"),
                        ));
                    }
                }
            }
            TunnelMode::Command => {
                let cmd = trimmed(&self.tunnel_command);
                if cmd.is_none() {
                    errors.push(FieldError::new(
                        Field::TunnelCommand,
                        tr("Tunnel command is required"),
                    ));
                }
                let local_port_str = self.tunnel_local_port.trim();
                let has_fixed_port = if local_port_str.is_empty() {
                    false
                } else if port(local_port_str).is_none() {
                    errors.push(FieldError::new(
                        Field::TunnelLocalPort,
                        tr("Local port must be 1-65535"),
                    ));
                    true
                } else {
                    true
                };
                if let Some(cmd) = cmd
                    && !has_fixed_port
                    && !cmd.contains("{local_port}")
                    && !cmd.contains("MANTA_LOCAL_PORT")
                {
                    errors.push(FieldError::new(
                        Field::TunnelCommand,
                        tr("Include {local_port} in the command or set a fixed local port"),
                    ));
                }
                if tunnel_ready_timeout(&self.tunnel_ready_timeout).is_none() {
                    errors.push(FieldError::new(
                        Field::TunnelReadyTimeout,
                        tr("Ready timeout must be at least 1 second"),
                    ));
                }
            }
        }
    }

    fn build_tunnel(&self, cfg: &mut ConnectionConfig, secrets: &mut ResolvedSecrets) {
        match self.tunnel_mode {
            TunnelMode::Off => {
                if self.ssh_profile_id.is_some() {
                    cfg.ssh_profile_id = self.ssh_profile_id.clone();
                } else if let Some(host) = trimmed(&self.socks5_host) {
                    cfg.socks5_proxy = Some(Socks5ProxyConfig {
                        host,
                        port: port(&self.socks5_port).unwrap_or(1080),
                        username: None,
                    });
                }
            }
            TunnelMode::Ssh => {
                let jump_host = if self.jump_enabled {
                    let jump_key_auth = self.jump_auth == SshAuth::PrivateKey;
                    match self.jump_auth {
                        SshAuth::PrivateKey => {
                            secrets.jump_ssh_passphrase = secret(&self.jump_passphrase);
                        }
                        SshAuth::Password => {
                            secrets.jump_ssh_password = secret(&self.jump_password);
                        }
                        SshAuth::Agent => {}
                    }
                    Some(SshJumpConfig {
                        host: trimmed(&self.jump_host).unwrap_or_default(),
                        port: port(&self.jump_port).unwrap_or(22),
                        username: trimmed(&self.jump_username).unwrap_or_default(),
                        private_key_path: jump_key_auth
                            .then(|| user_path(&self.jump_key_path))
                            .flatten(),
                        use_agent: self.jump_auth == SshAuth::Agent,
                    })
                } else {
                    None
                };

                let key_auth = self.ssh_auth == SshAuth::PrivateKey;
                cfg.ssh = Some(SshConfig {
                    host: trimmed(&self.ssh_host).unwrap_or_default(),
                    port: port(&self.ssh_port).unwrap_or(22),
                    username: trimmed(&self.ssh_username).unwrap_or_default(),
                    private_key_path: key_auth.then(|| user_path(&self.ssh_key_path)).flatten(),
                    secret_ref: None,
                    use_agent: self.ssh_auth == SshAuth::Agent,
                    jump_host,
                });
                match self.ssh_auth {
                    SshAuth::PrivateKey => secrets.ssh_passphrase = secret(&self.ssh_passphrase),
                    SshAuth::Password => secrets.ssh_password = secret(&self.ssh_password),
                    SshAuth::Agent => {}
                }
            }
            TunnelMode::Command => {
                cfg.tunnel_command = Some(TunnelCommandConfig {
                    command: trimmed(&self.tunnel_command).unwrap_or_default(),
                    local_port: port(&self.tunnel_local_port),
                    ready_timeout_secs: tunnel_ready_timeout(&self.tunnel_ready_timeout)
                        .unwrap_or(DEFAULT_TUNNEL_READY_TIMEOUT_SECS),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::connection::{
        BigQueryAuthMode, DatabricksAuthMode, EngineOptions, SnowflakeAuthMode,
    };
    use manta_core::driver::{DataModel, OAuthTokenSet};
    use manta_core::engine_spec::{
        ClassifierKind, CloudAuthModeSpec, CloudFieldKind, CloudFieldSpec, CloudFormSpec,
        ConnectionFormKind, EngineCategory, EngineFeatures, EngineOptionsKind, EngineSpec,
        ExtraFieldSpec, FilterSyntax, ReleaseStatus,
    };

    static SYNTH_SNOWFLAKE_FIELDS: &[CloudFieldSpec] = &[
        CloudFieldSpec {
            id: "account",
            label: "Account",
            placeholder: "xy12345.us-east-1",
            help: None,
            kind: CloudFieldKind::Text,
            required: true,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "warehouse",
            label: "Warehouse",
            placeholder: "COMPUTE_WH",
            help: None,
            kind: CloudFieldKind::Text,
            required: false,
            default_value: Some("COMPUTE_WH"),
            file_picker: false,
        },
        CloudFieldSpec {
            id: "database",
            label: "Database",
            placeholder: "ANALYTICS",
            help: None,
            kind: CloudFieldKind::Text,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "username",
            label: "Username",
            placeholder: "alice",
            help: None,
            kind: CloudFieldKind::Text,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "private_key_pem",
            label: "Private key (PEM)",
            placeholder: "Paste PKCS#8 PEM",
            help: None,
            kind: CloudFieldKind::MultilineSecret,
            required: false,
            default_value: None,
            file_picker: true,
        },
        CloudFieldSpec {
            id: "private_key_passphrase",
            label: "Key passphrase",
            placeholder: "Optional",
            help: None,
            kind: CloudFieldKind::Secret,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "access_token",
            label: "Programmatic access token",
            placeholder: "PAT",
            help: None,
            kind: CloudFieldKind::Secret,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "oauth_client_id",
            label: "OAuth Client ID",
            placeholder: "client-id",
            help: None,
            kind: CloudFieldKind::Text,
            required: false,
            default_value: None,
            file_picker: false,
        },
        CloudFieldSpec {
            id: "oauth_redirect_port",
            label: "OAuth Redirect Port",
            placeholder: "Auto",
            help: None,
            kind: CloudFieldKind::Port,
            required: false,
            default_value: None,
            file_picker: false,
        },
    ];

    static SYNTH_SNOWFLAKE_MODES: &[CloudAuthModeSpec] = &[
        CloudAuthModeSpec {
            id: "key_pair",
            label: "Key-Pair",
            visible_fields: &[
                "account",
                "warehouse",
                "database",
                "username",
                "private_key_pem",
                "private_key_passphrase",
            ],
            required_fields: &["username", "private_key_pem"],
            uses_interactive_oauth: false,
            description: None,
        },
        CloudAuthModeSpec {
            id: "pat",
            label: "PAT",
            visible_fields: &["account", "warehouse", "database", "access_token"],
            required_fields: &["access_token"],
            uses_interactive_oauth: false,
            description: None,
        },
        CloudAuthModeSpec {
            id: "browser_sso",
            label: "SSO (Browser)",
            visible_fields: &["account", "warehouse", "database", "username", "oauth_redirect_port"],
            required_fields: &[],
            uses_interactive_oauth: true,
            description: Some("Opens your browser for SAML/SSO sign-in."),
        },
        CloudAuthModeSpec {
            id: "oauth_pkce",
            label: "OAuth PKCE",
            visible_fields: &[
                "account",
                "warehouse",
                "database",
                "oauth_client_id",
                "oauth_redirect_port",
            ],
            required_fields: &["oauth_client_id"],
            uses_interactive_oauth: true,
            description: None,
        },
    ];

    static SYNTH_SNOWFLAKE_CLOUD: CloudFormSpec = CloudFormSpec {
        fields: SYNTH_SNOWFLAKE_FIELDS,
        auth_modes: SYNTH_SNOWFLAKE_MODES,
        supports_tunnel: false,
    };

    fn synth_cloud_spec(
        cloud: &'static CloudFormSpec,
        options_kind: EngineOptionsKind,
    ) -> EngineSpec {
        EngineSpec {
            kind: EngineKind::Postgres,
            release_status: ReleaseStatus::ReleaseComplete,
            label: "Synthetic Cloud",
            short_badge: "SC",
            category: EngineCategory::Analytics,
            aliases: &["sc"],
            data_model: DataModel::Tabular,
            classifier: ClassifierKind::Sql,
            form_kind: ConnectionFormKind::Cloud(cloud),
            default_port: Some(443),
            default_host: None,
            implicit_default_database: None,
            uses_schema_namespace: false,
            default_schema: None,
            url_schemes: &["sc"],
            filter_syntax: FilterSyntax::SqlWhere,
            sql: None,
            server_extra_fields: &[],
            options_kind,
            kv_topologies: &[],
            features: EngineFeatures {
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
                supports_tls: false,
                supports_ssh_tunnel: false,
                supports_aws_iam: false,
                supports_file_encryption: false,
            },
        }
    }

    #[test]
    fn clickhouse_extra_field_native_port_validates_persists_and_round_trips() {
        let mut form = ConnectionForm::new(EngineKind::ClickHouse);
        form.name = "ch".into();
        form.host = "127.0.0.1".into();
        assert!(form.validate().is_empty());

        let (cfg, _) = form.to_config_and_secrets().expect("blank native_port ok");
        assert_eq!(cfg.engine_options, None);

        form.extra_fields.insert("native_port".into(), "0".into());
        assert_eq!(
            form.validate().into_iter().map(|e| e.field).collect::<Vec<_>>(),
            vec![Field::ExtraField("native_port")]
        );

        form.extra_fields
            .insert("native_port".into(), "not-a-port".into());
        assert_eq!(
            form.validate().into_iter().map(|e| e.field).collect::<Vec<_>>(),
            vec![Field::ExtraField("native_port")]
        );

        form.extra_fields
            .insert("native_port".into(), "9440".into());
        let (cfg, _) = form.to_config_and_secrets().expect("valid native_port");
        assert_eq!(
            cfg.engine_options,
            Some(EngineOptions::ClickHouse {
                native_port: Some(9440),
            })
        );

        let mut loaded = ConnectionForm::from_config(&cfg);
        assert_eq!(
            loaded.extra_fields.get("native_port").map(String::as_str),
            Some("9440")
        );
        loaded.extra_fields.insert("native_port".into(), "".into());
        let (cleared_cfg, _) = loaded
            .to_config_and_edits(&cfg, &StoredSecrets::default())
            .expect("clearing native_port succeeds");
        assert_eq!(cleared_cfg.engine_options, None);
    }

    #[test]
    fn cloud_form_validates_visible_fields_and_round_trips_options_and_secrets() {
        let spec = synth_cloud_spec(&SYNTH_SNOWFLAKE_CLOUD, EngineOptionsKind::Snowflake);
        let mut form = ConnectionForm::new_for_spec(&spec);
        assert_eq!(form.cloud_auth_mode, "key_pair");
        assert_eq!(
            form.cloud_fields.get("warehouse").map(String::as_str),
            Some("COMPUTE_WH")
        );

        form.name = "sf-prod".into();
        let err_fields: Vec<Field> = form
            .validate_for_spec(&spec, &StoredSecrets::default(), &StoredSecrets::default())
            .into_iter()
            .map(|e| e.field)
            .collect();
        assert_eq!(
            err_fields,
            vec![
                Field::CloudField("account"),
                Field::CloudField("username"),
                Field::CloudField("private_key_pem"),
            ]
        );

        // Switching to PAT requires access_token instead of username/private_key_pem.
        form.cloud_auth_mode = "pat".into();
        form.cloud_fields
            .insert("account".into(), "xy123.us-east-1".into());
        let pat_errs: Vec<Field> = form
            .validate_for_spec(&spec, &StoredSecrets::default(), &StoredSecrets::default())
            .into_iter()
            .map(|e| e.field)
            .collect();
        assert_eq!(pat_errs, vec![Field::CloudField("access_token")]);

        // Switch back to key_pair and populate required fields.
        form.cloud_auth_mode = "key_pair".into();
        form.cloud_fields.insert("username".into(), "alice".into());
        form.cloud_fields
            .insert("database".into(), "ANALYTICS".into());
        form.cloud_fields
            .insert("private_key_pem".into(), "PEM-BODY-SECRET".into());
        form.cloud_fields
            .insert("private_key_passphrase".into(), "KEY-PASS-SECRET".into());
        form.cloud_fields
            .insert("access_token".into(), "IGNORED-PAT-SECRET".into());

        let (cfg, secrets) = form
            .to_config_and_secrets_for_spec(&spec)
            .expect("valid cloud form");
        assert_eq!(cfg.default_database.as_deref(), Some("ANALYTICS"));
        assert_eq!(cfg.username.as_deref(), Some("alice"));
        assert_eq!(
            cfg.engine_options,
            Some(EngineOptions::Snowflake {
                account: "xy123.us-east-1".into(),
                warehouse: Some("COMPUTE_WH".into()),
                role: None,
                schema: None,
                auth_mode: SnowflakeAuthMode::KeyPair,
                oauth_client_id: None,
                oauth_redirect_port: None,
                oauth_scope: None,
            })
        );
        assert_eq!(secrets.private_key_pem.as_deref(), Some("PEM-BODY-SECRET"));
        assert_eq!(
            secrets.private_key_passphrase.as_deref(),
            Some("KEY-PASS-SECRET")
        );
        assert_eq!(secrets.access_token, None);

        let json = serde_json::to_string(&cfg).unwrap();
        let dbg = format!("{cfg:?}");
        for s in ["PEM-BODY-SECRET", "KEY-PASS-SECRET", "IGNORED-PAT-SECRET"] {
            assert!(!json.contains(s));
            assert!(!dbg.contains(s));
        }

        // Round-trip via from_config_with_spec keeps non-secrets and drops secrets.
        let loaded = ConnectionForm::from_config_with_spec(&cfg, &spec);
        assert_eq!(loaded.cloud_auth_mode, "key_pair");
        assert_eq!(
            loaded.cloud_fields.get("account").map(String::as_str),
            Some("xy123.us-east-1")
        );
        assert_eq!(loaded.cloud_fields.get("private_key_pem"), None);

        // Edit mode: stored private_key_pem satisfies required validation when kept.
        let stored = StoredSecrets {
            private_key_pem: true,
            private_key_passphrase: true,
            ..Default::default()
        };
        assert!(
            loaded
                .validate_for_spec(&spec, &stored, &StoredSecrets::default())
                .is_empty()
        );
        let cleared_passphrase = StoredSecrets {
            private_key_passphrase: true,
            ..Default::default()
        };
        let (back, edits) = loaded
            .to_config_and_edits_for_spec(&spec, &cfg, &stored, &cleared_passphrase)
            .expect("edit keep key + clear passphrase");
        assert_eq!(back, cfg);
        assert_eq!(edits.private_key_pem, SecretEdit::Keep);
        assert_eq!(edits.private_key_passphrase, SecretEdit::Clear);

        // Clearing a required stored secret without typing a replacement fails validation.
        let cleared_key = StoredSecrets {
            private_key_pem: true,
            ..Default::default()
        };
        let errs: Vec<Field> = loaded
            .validate_for_spec(&spec, &stored, &cleared_key)
            .into_iter()
            .map(|e| e.field)
            .collect();
        assert_eq!(errs, vec![Field::CloudField("private_key_pem")]);
    }

    #[test]
    fn cloud_form_oauth_tokens_and_sign_out_manage_secrets_and_status() {
        let spec = synth_cloud_spec(&SYNTH_SNOWFLAKE_CLOUD, EngineOptionsKind::Snowflake);
        let mut form = ConnectionForm::new_for_spec(&spec);
        form.name = "sf-sso".into();
        form.cloud_auth_mode = "browser_sso".into();
        form.cloud_fields
            .insert("account".into(), "xy123.us-east-1".into());
        form.cloud_fields
            .insert("oauth_redirect_port".into(), "bad".into());
        assert_eq!(
            form.validate_for_spec(&spec, &StoredSecrets::default(), &StoredSecrets::default())
                .into_iter()
                .map(|e| e.field)
                .collect::<Vec<_>>(),
            vec![Field::CloudField("oauth_redirect_port")]
        );
        form.cloud_fields
            .insert("oauth_redirect_port".into(), "8020".into());

        assert_eq!(
            form.oauth_status(&StoredSecrets::default(), &StoredSecrets::default()),
            OAuthUiStatus::NotSignedIn
        );
        form.oauth_tokens = Some(OAuthTokenSet {
            access_token: "oauth-at-1".into(),
            refresh_token: Some("oauth-rt-1".into()),
            expires_at: 1_900_000_000,
        });
        assert_eq!(
            form.oauth_status(&StoredSecrets::default(), &StoredSecrets::default()),
            OAuthUiStatus::SignedIn {
                expires_at: Some(1_900_000_000)
            }
        );

        let (cfg, secrets) = form
            .to_config_and_secrets_for_spec(&spec)
            .expect("valid browser_sso form");
        assert_eq!(secrets.oauth_access_token.as_deref(), Some("oauth-at-1"));
        assert_eq!(secrets.oauth_refresh_token.as_deref(), Some("oauth-rt-1"));
        assert_eq!(secrets.oauth_expires_at, Some(1_900_000_000));
        assert!(!serde_json::to_string(&cfg).unwrap().contains("oauth-at-1"));

        // Edit mode: stored session stays Keep until signed out or replaced.
        let mut loaded = ConnectionForm::from_config_with_spec(&cfg, &spec);
        assert_eq!(loaded.cloud_auth_mode, "browser_sso");
        let stored = StoredSecrets {
            oauth_access_token: true,
            oauth_refresh_token: true,
            oauth_expires_at: Some(1_900_000_000),
            ..Default::default()
        };
        assert_eq!(
            loaded.oauth_status(&stored, &StoredSecrets::default()),
            OAuthUiStatus::SignedIn {
                expires_at: Some(1_900_000_000)
            }
        );

        let sign_out = StoredSecrets {
            oauth_access_token: true,
            oauth_refresh_token: true,
            ..Default::default()
        };
        assert_eq!(
            loaded.oauth_status(&stored, &sign_out),
            OAuthUiStatus::NotSignedIn
        );
        let (_, edits) = loaded
            .to_config_and_edits_for_spec(&spec, &cfg, &stored, &sign_out)
            .expect("sign out edits");
        assert_eq!(edits.oauth_access_token, SecretEdit::Clear);
        assert_eq!(edits.oauth_refresh_token, SecretEdit::Clear);
        assert_eq!(edits.oauth_expires_at, Some(None));

        // Fresh browser sign-in overrides stored tokens via SecretEdit::Set.
        loaded.oauth_tokens = Some(OAuthTokenSet {
            access_token: "oauth-at-2".into(),
            refresh_token: None,
            expires_at: 1_950_000_000,
        });
        let (_, edits2) = loaded
            .to_config_and_edits_for_spec(&spec, &cfg, &stored, &sign_out)
            .expect("re-sign-in edits");
        assert_eq!(
            edits2.oauth_access_token,
            SecretEdit::Set("oauth-at-2".into())
        );
        assert_eq!(edits2.oauth_refresh_token, SecretEdit::Clear);
        assert_eq!(edits2.oauth_expires_at, Some(Some(1_950_000_000)));
    }

    #[test]
    fn cloud_oauth_launch_spec_builds_pkce_and_snowflake_configs() {
        let sf_spec = synth_cloud_spec(&SYNTH_SNOWFLAKE_CLOUD, EngineOptionsKind::Snowflake);
        let mut form = ConnectionForm::new_for_spec(&sf_spec);
        form.cloud_fields
            .insert("account".into(), "acme.us-east-1".into());
        form.cloud_fields.insert("username".into(), "alice".into());
        form.cloud_auth_mode = "browser_sso".into();
        match form.build_oauth_launch_for_spec(&sf_spec, None).unwrap() {
            CloudOAuthLaunch::SnowflakeExternalBrowser(cfg) => {
                assert_eq!(cfg.account, "acme.us-east-1");
                assert_eq!(cfg.username.as_deref(), Some("alice"));
            }
            other => panic!("expected SnowflakeExternalBrowser, got {other:?}"),
        }

        form.cloud_auth_mode = "oauth_pkce".into();
        form.cloud_fields
            .insert("oauth_client_id".into(), "sf-client".into());
        match form.build_oauth_launch_for_spec(&sf_spec, None).unwrap() {
            CloudOAuthLaunch::Pkce(p) => {
                assert!(p.authorize_url.contains("acme.us-east-1.snowflakecomputing.com"));
                assert_eq!(p.client_id, "sf-client");
            }
            other => panic!("expected Pkce, got {other:?}"),
        }

        // BigQuery PKCE launch
        static BQ_FIELDS: &[CloudFieldSpec] = &[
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
                label: "OAuth Client Secret",
                placeholder: "",
                help: None,
                kind: CloudFieldKind::Secret,
                required: false,
                default_value: None,
                file_picker: false,
            },
        ];
        static BQ_MODES: &[CloudAuthModeSpec] = &[CloudAuthModeSpec {
            id: "oauth_pkce",
            label: "Google OAuth",
            visible_fields: &["project_id", "oauth_client_id", "client_secret"],
            required_fields: &["oauth_client_id", "client_secret"],
            uses_interactive_oauth: true,
            description: None,
        }];
        static BQ_CLOUD: CloudFormSpec = CloudFormSpec {
            fields: BQ_FIELDS,
            auth_modes: BQ_MODES,
            supports_tunnel: false,
        };
        let bq_spec = synth_cloud_spec(&BQ_CLOUD, EngineOptionsKind::BigQuery);
        let mut bq_form = ConnectionForm::new_for_spec(&bq_spec);
        bq_form
            .cloud_fields
            .insert("project_id".into(), "p1".into());
        bq_form
            .cloud_fields
            .insert("oauth_client_id".into(), "bq-cid".into());
        match bq_form
            .build_oauth_launch_for_spec(&bq_spec, Some("stored-csec"))
            .unwrap()
        {
            CloudOAuthLaunch::Pkce(p) => {
                assert_eq!(p.client_id, "bq-cid");
                assert_eq!(p.client_secret.as_deref(), Some("stored-csec"));
            }
            other => panic!("expected BigQuery Pkce, got {other:?}"),
        }

        // Databricks U2M PKCE launch
        static DBX_FIELDS: &[CloudFieldSpec] = &[
            CloudFieldSpec {
                id: "workspace_host",
                label: "Workspace Host",
                placeholder: "",
                help: None,
                kind: CloudFieldKind::Text,
                required: true,
                default_value: None,
                file_picker: false,
            },
            CloudFieldSpec {
                id: "http_path",
                label: "HTTP Path",
                placeholder: "",
                help: None,
                kind: CloudFieldKind::Text,
                required: true,
                default_value: None,
                file_picker: false,
            },
        ];
        static DBX_MODES: &[CloudAuthModeSpec] = &[CloudAuthModeSpec {
            id: "oauth_u2m_pkce",
            label: "OAuth U2M",
            visible_fields: &["workspace_host", "http_path"],
            required_fields: &[],
            uses_interactive_oauth: true,
            description: None,
        }];
        static DBX_CLOUD: CloudFormSpec = CloudFormSpec {
            fields: DBX_FIELDS,
            auth_modes: DBX_MODES,
            supports_tunnel: false,
        };
        let dbx_spec = synth_cloud_spec(&DBX_CLOUD, EngineOptionsKind::Databricks);
        let mut dbx_form = ConnectionForm::new_for_spec(&dbx_spec);
        dbx_form
            .cloud_fields
            .insert("workspace_host".into(), "adb-123.azuredatabricks.net".into());
        dbx_form
            .cloud_fields
            .insert("http_path".into(), "/sql/1.0/warehouses/w1".into());
        match dbx_form.build_oauth_launch_for_spec(&dbx_spec, None).unwrap() {
            CloudOAuthLaunch::DatabricksPkce { workspace_host, .. } => {
                assert_eq!(workspace_host, "adb-123.azuredatabricks.net");
            }
            other => panic!("expected DatabricksPkce, got {other:?}"),
        }

        // Non-OAuth mode fails cleanly.
        let mut pat_form = ConnectionForm::new_for_spec(&sf_spec);
        pat_form.cloud_auth_mode = "pat".into();
        assert!(pat_form.build_oauth_launch_for_spec(&sf_spec, None).is_err());

        // Pill formatter covers NotSignedIn, in-progress, active expiry, and expired.
        assert_eq!(
            format_oauth_status_pill(&OAuthUiStatus::NotSignedIn, true, 1000),
            "Waiting for browser sign-in…"
        );
        assert_eq!(
            format_oauth_status_pill(&OAuthUiStatus::NotSignedIn, false, 1000),
            "Not signed in"
        );
        assert_eq!(
            format_oauth_status_pill(&OAuthUiStatus::SignedIn { expires_at: None }, false, 1000),
            "Signed in"
        );
        assert_eq!(
            format_oauth_status_pill(
                &OAuthUiStatus::SignedIn {
                    expires_at: Some(4660)
                },
                false,
                1000
            ),
            "Signed in · expires in 1h 1m"
        );
        assert_eq!(
            format_oauth_status_pill(
                &OAuthUiStatus::SignedIn {
                    expires_at: Some(900)
                },
                false,
                1000
            ),
            "Signed in · session expired (will refresh)"
        );

        // BigQuery, Databricks, and Athena EngineOptions round-trips.
        let mut bq_cfg_form = ConnectionForm::new_for_spec(&bq_spec);
        bq_cfg_form.name = "bq".into();
        bq_cfg_form
            .cloud_fields
            .insert("project_id".into(), "acme-dw".into());
        bq_cfg_form
            .cloud_fields
            .insert("oauth_client_id".into(), "cid".into());
        bq_cfg_form
            .cloud_fields
            .insert("client_secret".into(), "csec".into());
        let (bq_cfg, bq_sec) = bq_cfg_form.to_config_and_secrets_for_spec(&bq_spec).unwrap();
        assert_eq!(
            bq_cfg.engine_options,
            Some(EngineOptions::BigQuery {
                project_id: "acme-dw".into(),
                location: None,
                auth_mode: BigQueryAuthMode::OAuthPkce,
                service_account_path: None,
                oauth_client_id: Some("cid".into()),
                max_bytes_billed: None,
            })
        );
        assert_eq!(bq_sec.client_secret.as_deref(), Some("csec"));
        let bq_back = ConnectionForm::from_config_with_spec(&bq_cfg, &bq_spec);
        assert_eq!(bq_back.cloud_auth_mode, "oauth_pkce");
        assert_eq!(
            bq_back.cloud_fields.get("project_id").map(String::as_str),
            Some("acme-dw")
        );

        dbx_form.name = "dbx".into();
        let (dbx_cfg, _) = dbx_form.to_config_and_secrets_for_spec(&dbx_spec).unwrap();
        assert_eq!(
            dbx_cfg.engine_options,
            Some(EngineOptions::Databricks {
                workspace_host: "adb-123.azuredatabricks.net".into(),
                http_path: "/sql/1.0/warehouses/w1".into(),
                catalog: None,
                schema: None,
                auth_mode: DatabricksAuthMode::OAuthU2mPkce,
                oauth_client_id: None,
                oauth_redirect_port: None,
            })
        );
    }

    #[test]
    fn cloud_auth_mode_switch_clears_oauth_tokens_and_non_oauth_edits_stay_consistent() {
        let spec = synth_cloud_spec(&SYNTH_SNOWFLAKE_CLOUD, EngineOptionsKind::Snowflake);
        let mut base = ConnectionForm::new_for_spec(&spec);
        base.name = "sf-edit".into();
        base.cloud_auth_mode = "browser_sso".into();
        base.cloud_fields
            .insert("account".into(), "xy123.us-east-1".into());
        base.oauth_tokens = Some(OAuthTokenSet {
            access_token: "sso-at".into(),
            refresh_token: Some("sso-rt".into()),
            expires_at: 1_900_000_000,
        });
        let (cfg, _) = base.to_config_and_secrets_for_spec(&spec).unwrap();

        let stored = StoredSecrets {
            oauth_access_token: true,
            oauth_refresh_token: true,
            oauth_expires_at: Some(1_900_000_000),
            ..Default::default()
        };

        // Switching auth modes clears pending tokens and marks stored OAuth tokens cleared.
        let mut cleared = StoredSecrets::default();
        let mut switched = ConnectionForm::from_config_with_spec(&cfg, &spec);
        switched.oauth_tokens = Some(OAuthTokenSet {
            access_token: "pending-at".into(),
            refresh_token: Some("pending-rt".into()),
            expires_at: 1_950_000_000,
        });
        assert!(!switched.switch_cloud_auth_mode("browser_sso", Some(&stored), Some(&mut cleared)));
        assert!(switched.oauth_tokens.is_some());

        assert!(switched.switch_cloud_auth_mode("oauth_pkce", Some(&stored), Some(&mut cleared)));
        assert!(switched.oauth_tokens.is_none());
        assert!(cleared.oauth_access_token);
        assert!(cleared.oauth_refresh_token);
        assert_eq!(
            switched.oauth_status(&stored, &cleared),
            OAuthUiStatus::NotSignedIn
        );

        // Even if oauth_tokens is still Some on a non-OAuth mode (e.g. direct model mutation),
        // to_config_and_edits_for_spec must keep all three oauth_* SecretEdits consistent.
        let mut pat_form = ConnectionForm::from_config_with_spec(&cfg, &spec);
        pat_form.cloud_auth_mode = "pat".into();
        pat_form
            .cloud_fields
            .insert("access_token".into(), "pat-tok".into());
        pat_form.oauth_tokens = Some(OAuthTokenSet {
            access_token: "stale-at".into(),
            refresh_token: Some("stale-rt".into()),
            expires_at: 1_900_000_000,
        });
        let (_, keep_edits) = pat_form
            .to_config_and_edits_for_spec(&spec, &cfg, &stored, &StoredSecrets::default())
            .expect("non-OAuth mode edit succeeds");
        assert_eq!(keep_edits.oauth_access_token, SecretEdit::Keep);
        assert_eq!(keep_edits.oauth_refresh_token, SecretEdit::Keep);
        assert_eq!(keep_edits.oauth_expires_at, None);

        let clear_flags = StoredSecrets {
            oauth_access_token: true,
            oauth_refresh_token: true,
            ..Default::default()
        };
        let (_, clear_edits) = pat_form
            .to_config_and_edits_for_spec(&spec, &cfg, &stored, &clear_flags)
            .expect("non-OAuth mode edit with cleared flags succeeds");
        assert_eq!(clear_edits.oauth_access_token, SecretEdit::Clear);
        assert_eq!(clear_edits.oauth_refresh_token, SecretEdit::Clear);
        assert_eq!(clear_edits.oauth_expires_at, Some(None));
    }

    #[test]
    fn from_config_with_spec_keeps_saved_none_fields_blank_over_spec_defaults() {
        let sf_spec = synth_cloud_spec(&SYNTH_SNOWFLAKE_CLOUD, EngineOptionsKind::Snowflake);
        let mut form = ConnectionForm::new_for_spec(&sf_spec);
        // Spec default_value pre-populated "warehouse" with "COMPUTE_WH"; user explicitly clears it.
        assert_eq!(
            form.cloud_fields.get("warehouse").map(String::as_str),
            Some("COMPUTE_WH")
        );
        form.name = "sf-no-wh".into();
        form.cloud_auth_mode = "pat".into();
        form.cloud_fields
            .insert("account".into(), "xy123.us-east-1".into());
        form.cloud_fields
            .insert("access_token".into(), "tok".into());
        form.cloud_fields.remove("warehouse");

        let (cfg, _) = form.to_config_and_secrets_for_spec(&sf_spec).unwrap();
        let reloaded = ConnectionForm::from_config_with_spec(&cfg, &sf_spec);
        assert_eq!(reloaded.cloud_fields.get("warehouse"), None);

        // Server extra_fields with default_value must likewise remain blank when saved as None.
        static TRINO_EXTRAS: &[ExtraFieldSpec] = &[
            ExtraFieldSpec {
                id: "auth_mode",
                label: "Auth",
                placeholder: "",
                help: None,
                kind: CloudFieldKind::Text,
                required: false,
                default_value: Some("none"),
            },
            ExtraFieldSpec {
                id: "catalog",
                label: "Catalog",
                placeholder: "hive",
                help: None,
                kind: CloudFieldKind::Text,
                required: false,
                default_value: Some("memory"),
            },
            ExtraFieldSpec {
                id: "schema",
                label: "Schema",
                placeholder: "default",
                help: None,
                kind: CloudFieldKind::Text,
                required: false,
                default_value: Some("default"),
            },
        ];
        let mut trino_spec = *EngineKind::Postgres.spec();
        trino_spec.server_extra_fields = TRINO_EXTRAS;
        trino_spec.options_kind = EngineOptionsKind::TrinoPresto;

        let mut trino_form = ConnectionForm::new_for_spec(&trino_spec);
        trino_form.name = "trino".into();
        trino_form.host = "localhost".into();
        trino_form.port = "8080".into();
        trino_form.extra_fields.remove("catalog");
        trino_form
            .extra_fields
            .insert("schema".into(), "analytics".into());
        let (trino_cfg, _) = trino_form
            .to_config_and_secrets_for_spec(&trino_spec)
            .unwrap();
        let trino_reloaded = ConnectionForm::from_config_with_spec(&trino_cfg, &trino_spec);
        assert_eq!(trino_reloaded.extra_fields.get("catalog"), None);
        assert_eq!(
            trino_reloaded.extra_fields.get("schema").map(String::as_str),
            Some("analytics")
        );
    }

    #[test]
    fn redshift_server_extra_fields_round_trip_engine_options() {
        // Without cluster_id/workgroup, auth_mode defaults to Password.
        let mut pw_form = ConnectionForm::new(EngineKind::Redshift);
        assert_eq!(pw_form.port, "5439");
        pw_form.name = "rs-pw".into();
        pw_form.host = "example.abc.us-east-1.redshift.amazonaws.com".into();
        pw_form.database = "dev".into();
        pw_form
            .extra_fields
            .insert("aws_region".into(), "us-east-1".into());
        let (pw_cfg, _) = pw_form.to_config_and_secrets().unwrap();
        assert_eq!(
            pw_cfg.engine_options,
            Some(EngineOptions::Redshift {
                auth_mode: RedshiftAuthMode::Password,
                aws_region: Some("us-east-1".into()),
                aws_profile: None,
                cluster_id: None,
                workgroup: None,
            })
        );

        // With cluster_id or workgroup set (and no explicit auth_mode override), auth_mode infers AwsIam.
        let mut form = ConnectionForm::new(EngineKind::Redshift);
        form.name = "rs-prod".into();
        form.host = "example.abc.us-east-1.redshift.amazonaws.com".into();
        form.database = "dev".into();
        form.extra_fields
            .insert("aws_region".into(), "us-east-1".into());
        form.extra_fields
            .insert("aws_profile".into(), "analytics-ro".into());
        form.extra_fields
            .insert("cluster_id".into(), "prod-cluster".into());
        form.extra_fields
            .insert("workgroup".into(), "wg-main".into());

        let (cfg, _) = form.to_config_and_secrets().unwrap();
        assert_eq!(
            cfg.engine_options,
            Some(EngineOptions::Redshift {
                auth_mode: RedshiftAuthMode::AwsIam,
                aws_region: Some("us-east-1".into()),
                aws_profile: Some("analytics-ro".into()),
                cluster_id: Some("prod-cluster".into()),
                workgroup: Some("wg-main".into()),
            })
        );

        let reloaded = ConnectionForm::from_config(&cfg);
        assert_eq!(
            reloaded.extra_fields.get("aws_region").map(String::as_str),
            Some("us-east-1")
        );
        assert_eq!(
            reloaded.extra_fields.get("aws_profile").map(String::as_str),
            Some("analytics-ro")
        );
        assert_eq!(
            reloaded.extra_fields.get("cluster_id").map(String::as_str),
            Some("prod-cluster")
        );
        assert_eq!(
            reloaded.extra_fields.get("workgroup").map(String::as_str),
            Some("wg-main")
        );

        // Workgroup-only Serverless connection also infers AwsIam.
        let mut wg_form = ConnectionForm::new(EngineKind::Redshift);
        wg_form.name = "rs-serverless".into();
        wg_form.host = "wg.123.us-east-1.redshift-serverless.amazonaws.com".into();
        wg_form
            .extra_fields
            .insert("workgroup".into(), "analytics-wg".into());
        let (wg_cfg, _) = wg_form.to_config_and_secrets().unwrap();
        assert!(matches!(
            wg_cfg.engine_options,
            Some(EngineOptions::Redshift {
                auth_mode: RedshiftAuthMode::AwsIam,
                cluster_id: None,
                workgroup: Some(_),
                ..
            })
        ));
    }

    #[test]
    fn redshift_edit_mode_transitions_between_aws_iam_and_password_without_dropping_password() {
        // 1. Existing AwsIam connection (cluster_id set) opened in edit mode -> user clears
        // cluster_id/workgroup and types a password -> emits Password and keeps password across applicable_secrets.
        let mut iam_cfg = ConnectionConfig::new("rs-iam", EngineKind::Redshift, EnvTag::Prod);
        iam_cfg.host = Some("example.abc.us-east-1.redshift.amazonaws.com".into());
        iam_cfg.port = Some(5439);
        iam_cfg.username = Some("admin".into());
        iam_cfg.default_database = Some("dev".into());
        iam_cfg.engine_options = Some(EngineOptions::Redshift {
            auth_mode: RedshiftAuthMode::AwsIam,
            aws_region: Some("us-east-1".into()),
            aws_profile: Some("prod".into()),
            cluster_id: Some("c1".into()),
            workgroup: None,
        });

        let mut edit_to_pw = ConnectionForm::from_config(&iam_cfg);
        edit_to_pw.extra_fields.insert("cluster_id".into(), "".into());
        edit_to_pw.extra_fields.insert("workgroup".into(), "".into());
        edit_to_pw.password = "my-secret-pw".into();

        let (pw_cfg, pw_edits) = edit_to_pw
            .to_config_and_edits_with_stored(
                &iam_cfg,
                &StoredSecrets::default(),
                &StoredSecrets::default(),
            )
            .expect("edit AwsIam -> Password succeeds");
        assert!(matches!(
            pw_cfg.engine_options,
            Some(EngineOptions::Redshift {
                auth_mode: RedshiftAuthMode::Password,
                cluster_id: None,
                workgroup: None,
                ..
            })
        ));
        assert_eq!(pw_edits.password, SecretEdit::Set("my-secret-pw".into()));
        let kept = manta_drivers::store::applicable_secrets(
            &pw_cfg,
            ResolvedSecrets {
                password: Some("my-secret-pw".into()),
                ..Default::default()
            },
        );
        assert_eq!(kept.password.as_deref(), Some("my-secret-pw"));

        // 1b. Even if user forgets to clear cluster_id when typing a password, password wins and is preserved.
        let mut edit_pw_keep_cluster = ConnectionForm::from_config(&iam_cfg);
        edit_pw_keep_cluster.password = "my-secret-pw".into();
        let (pw_cfg2, pw_edits2) = edit_pw_keep_cluster
            .to_config_and_edits_with_stored(
                &iam_cfg,
                &StoredSecrets::default(),
                &StoredSecrets::default(),
            )
            .expect("edit AwsIam + typed password succeeds");
        assert!(matches!(
            pw_cfg2.engine_options,
            Some(EngineOptions::Redshift {
                auth_mode: RedshiftAuthMode::Password,
                ..
            })
        ));
        assert_eq!(pw_edits2.password, SecretEdit::Set("my-secret-pw".into()));
        let kept2 = manta_drivers::store::applicable_secrets(
            &pw_cfg2,
            ResolvedSecrets {
                password: Some("my-secret-pw".into()),
                ..Default::default()
            },
        );
        assert_eq!(kept2.password.as_deref(), Some("my-secret-pw"));

        // 2. Existing AwsIam connection (cluster_id set) opened in edit mode -> user leaves cluster_id
        // set and password blank -> stays AwsIam.
        let edit_keep_iam = ConnectionForm::from_config(&iam_cfg);
        let (still_iam_cfg, still_iam_edits) = edit_keep_iam
            .to_config_and_edits_with_stored(
                &iam_cfg,
                &StoredSecrets::default(),
                &StoredSecrets::default(),
            )
            .expect("keep AwsIam succeeds");
        assert!(matches!(
            still_iam_cfg.engine_options,
            Some(EngineOptions::Redshift {
                auth_mode: RedshiftAuthMode::AwsIam,
                cluster_id: Some(_),
                ..
            })
        ));
        assert_eq!(still_iam_edits.password, SecretEdit::Keep);

        // 3. Existing hostname-inferred AwsIam (no cluster_id/workgroup, aws_region set):
        let mut host_iam_cfg = iam_cfg.clone();
        host_iam_cfg.engine_options = Some(EngineOptions::Redshift {
            auth_mode: RedshiftAuthMode::AwsIam,
            aws_region: Some("us-east-1".into()),
            aws_profile: None,
            cluster_id: None,
            workgroup: None,
        });
        // 3a. Leave password blank and keep aws_region -> stays AwsIam.
        let host_keep = ConnectionForm::from_config(&host_iam_cfg);
        let (host_keep_cfg, _) = host_keep
            .to_config_and_edits_with_stored(
                &host_iam_cfg,
                &StoredSecrets::default(),
                &StoredSecrets::default(),
            )
            .unwrap();
        assert!(matches!(
            host_keep_cfg.engine_options,
            Some(EngineOptions::Redshift {
                auth_mode: RedshiftAuthMode::AwsIam,
                ..
            })
        ));
        // 3b. Type a password -> switches to Password.
        let mut host_typed_pw = ConnectionForm::from_config(&host_iam_cfg);
        host_typed_pw.password = "pw-override".into();
        let (host_pw_cfg, _) = host_typed_pw
            .to_config_and_edits_with_stored(
                &host_iam_cfg,
                &StoredSecrets::default(),
                &StoredSecrets::default(),
            )
            .unwrap();
        assert!(matches!(
            host_pw_cfg.engine_options,
            Some(EngineOptions::Redshift {
                auth_mode: RedshiftAuthMode::Password,
                ..
            })
        ));
        // 3c. Clear aws_region and leave password blank -> switches to Password.
        let mut host_cleared_region = ConnectionForm::from_config(&host_iam_cfg);
        host_cleared_region
            .extra_fields
            .insert("aws_region".into(), "".into());
        let (host_no_region_cfg, _) = host_cleared_region
            .to_config_and_edits_with_stored(
                &host_iam_cfg,
                &StoredSecrets::default(),
                &StoredSecrets::default(),
            )
            .unwrap();
        assert!(matches!(
            host_no_region_cfg.engine_options,
            Some(EngineOptions::Redshift {
                auth_mode: RedshiftAuthMode::Password,
                aws_region: None,
                ..
            })
        ));

        // 4. Existing Password connection with stored password + cluster_id metadata -> editing name
        // without changing password keeps Password and does not drop stored password.
        let stored_pw = StoredSecrets {
            password: true,
            ..Default::default()
        };
        let mut edit_keep_pw = ConnectionForm::from_config(&pw_cfg2);
        edit_keep_pw.name = "rs-renamed".into();
        let (renamed_cfg, renamed_edits) = edit_keep_pw
            .to_config_and_edits_with_stored(&pw_cfg2, &stored_pw, &StoredSecrets::default())
            .unwrap();
        assert!(matches!(
            renamed_cfg.engine_options,
            Some(EngineOptions::Redshift {
                auth_mode: RedshiftAuthMode::Password,
                ..
            })
        ));
        assert_eq!(renamed_edits.password, SecretEdit::Keep);

        // 5. Existing Password connection (no cluster_id/workgroup) -> adding cluster_id switches to AwsIam.
        let mut edit_to_iam = ConnectionForm::from_config(&pw_cfg);
        edit_to_iam
            .extra_fields
            .insert("cluster_id".into(), "new-c1".into());
        let (to_iam_cfg, _) = edit_to_iam
            .to_config_and_edits_with_stored(&pw_cfg, &stored_pw, &StoredSecrets::default())
            .unwrap();
        assert!(matches!(
            to_iam_cfg.engine_options,
            Some(EngineOptions::Redshift {
                auth_mode: RedshiftAuthMode::AwsIam,
                cluster_id: Some(_),
                ..
            })
        ));
    }

    #[test]
    fn wave2_http_auth_mode_round_trips_and_survives_applicable_secrets() {
        use manta_drivers::store::applicable_secrets;

        // 1. Trino / Presto: None, Basic, BearerToken in new mode + catalog/schema metadata.
        for engine in [EngineKind::Trino, EngineKind::Presto] {
            let mut none_form = ConnectionForm::new(engine);
            none_form.name = "tr-none".into();
            none_form.host = "trino.internal".into();
            none_form.extra_fields.insert("catalog".into(), "hive".into());
            none_form.extra_fields.insert("schema".into(), "analytics".into());
            let (none_cfg, none_sec) = none_form.to_config_and_secrets().unwrap();
            assert_eq!(
                none_cfg.engine_options,
                Some(EngineOptions::TrinoPresto {
                    catalog: Some("hive".into()),
                    schema: Some("analytics".into()),
                    auth_mode: HttpAuthMode::None,
                })
            );
            let kept_none = applicable_secrets(&none_cfg, none_sec);
            assert!(kept_none.password.is_none());
            assert!(kept_none.access_token.is_none());

            let mut basic_form = ConnectionForm::new(engine);
            basic_form.name = "tr-basic".into();
            basic_form.host = "trino.internal".into();
            basic_form.username = "alice".into();
            basic_form.password = "pw-123".into();
            let (basic_cfg, basic_sec) = basic_form.to_config_and_secrets().unwrap();
            assert_eq!(
                basic_cfg.engine_options,
                Some(EngineOptions::TrinoPresto {
                    catalog: None,
                    schema: None,
                    auth_mode: HttpAuthMode::Basic,
                })
            );
            let kept_basic = applicable_secrets(&basic_cfg, basic_sec);
            assert_eq!(kept_basic.password.as_deref(), Some("pw-123"));
            assert!(kept_basic.access_token.is_none());

            let mut bearer_form = ConnectionForm::new(engine);
            bearer_form.name = "tr-bearer".into();
            bearer_form.host = "trino.internal".into();
            bearer_form
                .extra_fields
                .insert("access_token".into(), "jwt-abc".into());
            let (bearer_cfg, bearer_sec) = bearer_form.to_config_and_secrets().unwrap();
            assert_eq!(
                bearer_cfg.engine_options,
                Some(EngineOptions::TrinoPresto {
                    catalog: None,
                    schema: None,
                    auth_mode: HttpAuthMode::BearerToken,
                })
            );
            let kept_bearer = applicable_secrets(&bearer_cfg, bearer_sec);
            assert_eq!(kept_bearer.access_token.as_deref(), Some("jwt-abc"));
            assert!(kept_bearer.password.is_none());
        }

        // 2. Druid: None, Basic, BearerToken + edit-mode preservation & transitions.
        let mut du_basic = ConnectionForm::new(EngineKind::Druid);
        du_basic.name = "du-basic".into();
        du_basic.host = "druid.internal".into();
        du_basic.username = "admin".into();
        du_basic.password = "druid-pw".into();
        let (du_basic_cfg, du_basic_sec) = du_basic.to_config_and_secrets().unwrap();
        assert_eq!(
            du_basic_cfg.engine_options,
            Some(EngineOptions::Druid {
                auth_mode: HttpAuthMode::Basic
            })
        );
        assert_eq!(
            applicable_secrets(&du_basic_cfg, du_basic_sec)
                .password
                .as_deref(),
            Some("druid-pw")
        );

        // Edit Druid Basic connection (rename without retyping password) -> preserves Basic.
        let stored_basic = StoredSecrets {
            password: true,
            ..Default::default()
        };
        let mut du_rename = ConnectionForm::from_config(&du_basic_cfg);
        du_rename.name = "du-renamed".into();
        let (du_renamed_cfg, du_renamed_edits) = du_rename
            .to_config_and_edits_with_stored(
                &du_basic_cfg,
                &stored_basic,
                &StoredSecrets::default(),
            )
            .unwrap();
        assert_eq!(
            du_renamed_cfg.engine_options,
            Some(EngineOptions::Druid {
                auth_mode: HttpAuthMode::Basic
            })
        );
        assert_eq!(du_renamed_edits.password, SecretEdit::Keep);

        // Edit Druid Basic -> type access_token -> switches to BearerToken & keeps access_token.
        let mut du_to_bearer = ConnectionForm::from_config(&du_basic_cfg);
        du_to_bearer
            .extra_fields
            .insert("access_token".into(), "new-jwt".into());
        let (du_bearer_cfg, du_bearer_edits) = du_to_bearer
            .to_config_and_edits_with_stored(
                &du_basic_cfg,
                &stored_basic,
                &StoredSecrets::default(),
            )
            .unwrap();
        assert_eq!(
            du_bearer_cfg.engine_options,
            Some(EngineOptions::Druid {
                auth_mode: HttpAuthMode::BearerToken
            })
        );
        assert_eq!(
            du_bearer_edits.access_token,
            SecretEdit::Set("new-jwt".into())
        );
        let kept_du_bearer = applicable_secrets(
            &du_bearer_cfg,
            ResolvedSecrets {
                password: Some("old-pw".into()),
                access_token: Some("new-jwt".into()),
                ..Default::default()
            },
        );
        assert_eq!(kept_du_bearer.access_token.as_deref(), Some("new-jwt"));
        assert!(kept_du_bearer.password.is_none());

        // 3. Pinot: None, Basic, BearerToken + controller_url + edit-mode keep/switch/clear.
        let mut pn_bearer = ConnectionForm::new(EngineKind::Pinot);
        pn_bearer.name = "pn-bearer".into();
        pn_bearer.host = "pinot-broker.internal".into();
        pn_bearer
            .extra_fields
            .insert("controller_url".into(), "http://pinot-ctrl:9000".into());
        pn_bearer
            .extra_fields
            .insert("access_token".into(), "pn-tok".into());
        let (pn_cfg, pn_sec) = pn_bearer.to_config_and_secrets().unwrap();
        assert_eq!(
            pn_cfg.engine_options,
            Some(EngineOptions::Pinot {
                controller_url: Some("http://pinot-ctrl:9000".into()),
                auth_mode: HttpAuthMode::BearerToken,
            })
        );
        assert_eq!(
            applicable_secrets(&pn_cfg, pn_sec).access_token.as_deref(),
            Some("pn-tok")
        );

        let stored_bearer = StoredSecrets {
            access_token: true,
            ..Default::default()
        };
        // Edit Pinot BearerToken (update controller_url without retyping token) -> preserves BearerToken.
        let mut pn_edit = ConnectionForm::from_config(&pn_cfg);
        pn_edit
            .extra_fields
            .insert("controller_url".into(), "http://pinot-ctrl-2:9000".into());
        let (pn_kept_cfg, pn_kept_edits) = pn_edit
            .to_config_and_edits_with_stored(&pn_cfg, &stored_bearer, &StoredSecrets::default())
            .unwrap();
        assert_eq!(
            pn_kept_cfg.engine_options,
            Some(EngineOptions::Pinot {
                controller_url: Some("http://pinot-ctrl-2:9000".into()),
                auth_mode: HttpAuthMode::BearerToken,
            })
        );
        assert_eq!(pn_kept_edits.access_token, SecretEdit::Keep);

        // Edit Pinot BearerToken -> type password -> switches to Basic & keeps password.
        let mut pn_to_basic = ConnectionForm::from_config(&pn_cfg);
        pn_to_basic.password = "pn-pw".into();
        let (pn_basic_cfg, pn_basic_edits) = pn_to_basic
            .to_config_and_edits_with_stored(&pn_cfg, &stored_bearer, &StoredSecrets::default())
            .unwrap();
        assert_eq!(
            pn_basic_cfg.engine_options,
            Some(EngineOptions::Pinot {
                controller_url: Some("http://pinot-ctrl:9000".into()),
                auth_mode: HttpAuthMode::Basic,
            })
        );
        assert_eq!(pn_basic_edits.password, SecretEdit::Set("pn-pw".into()));
        let kept_pn_basic = applicable_secrets(
            &pn_basic_cfg,
            ResolvedSecrets {
                password: Some("pn-pw".into()),
                access_token: Some("old-tok".into()),
                ..Default::default()
            },
        );
        assert_eq!(kept_pn_basic.password.as_deref(), Some("pn-pw"));
        assert!(kept_pn_basic.access_token.is_none());

        // Edit Pinot BearerToken -> clear access_token -> switches to None & emits Clear.
        let pn_clear = ConnectionForm::from_config(&pn_cfg);
        let cleared_bearer = StoredSecrets {
            access_token: true,
            ..Default::default()
        };
        let (pn_none_cfg, pn_none_edits) = pn_clear
            .to_config_and_edits_with_stored(&pn_cfg, &stored_bearer, &cleared_bearer)
            .unwrap();
        assert_eq!(
            pn_none_cfg.engine_options,
            Some(EngineOptions::Pinot {
                controller_url: Some("http://pinot-ctrl:9000".into()),
                auth_mode: HttpAuthMode::None,
            })
        );
        assert_eq!(pn_none_edits.access_token, SecretEdit::Clear);

        // Edit Trino Basic -> clear password -> switches to None & emits Clear.
        let mut tr_basic = ConnectionForm::new(EngineKind::Trino);
        tr_basic.name = "tr-b".into();
        tr_basic.host = "trino.internal".into();
        tr_basic.password = "tr-pw".into();
        let (tr_cfg, _) = tr_basic.to_config_and_secrets().unwrap();
        let tr_clear = ConnectionForm::from_config(&tr_cfg);
        let (tr_none_cfg, tr_none_edits) = tr_clear
            .to_config_and_edits_with_stored(&tr_cfg, &stored_basic, &stored_basic)
            .unwrap();
        assert_eq!(
            tr_none_cfg.engine_options,
            Some(EngineOptions::TrinoPresto {
                catalog: None,
                schema: None,
                auth_mode: HttpAuthMode::None,
            })
        );
        assert_eq!(tr_none_edits.password, SecretEdit::Clear);
    }

    #[test]
    fn wave3_cloud_specs_round_trip_validate_edit_and_retain_applicable_secrets() {
        use manta_core::connection::AwsAuthMode;
        use manta_drivers::store::applicable_secrets;

        // 1. Snowflake: key_pair, pat, browser_sso, oauth_pkce, password
        let sf_spec = EngineKind::Snowflake.spec();
        let mut sf = ConnectionForm::new(EngineKind::Snowflake);
        sf.name = "SF Prod".into();
        assert_eq!(sf.cloud_auth_mode, "key_pair");
        // Missing required fields in key_pair mode
        let errs = sf.validate();
        assert!(errs.iter().any(|e| e.field == Field::CloudField("account")));
        assert!(errs.iter().any(|e| e.field == Field::CloudField("username")));
        assert!(errs.iter().any(|e| e.field == Field::CloudField("private_key_pem")));

        sf.cloud_fields.insert("account".into(), "org-acct".into());
        sf.cloud_fields.insert("username".into(), "ALICE".into());
        sf.cloud_fields
            .insert("private_key_pem".into(), "-----BEGIN PRIVATE KEY-----\n...".into());
        sf.cloud_fields
            .insert("private_key_passphrase".into(), "kp-pass".into());
        sf.cloud_fields.insert("warehouse".into(), "WH".into());
        sf.cloud_fields.insert("database".into(), "ANALYTICS".into());
        sf.cloud_fields.insert("schema".into(), "PUBLIC".into());
        sf.cloud_fields.insert("role".into(), "ANALYST".into());

        let (sf_cfg, sf_sec) = sf.to_config_and_secrets_for_spec(sf_spec).unwrap();
        assert_eq!(sf_cfg.username.as_deref(), Some("ALICE"));
        assert_eq!(sf_cfg.default_database.as_deref(), Some("ANALYTICS"));
        assert!(matches!(
            sf_cfg.engine_options,
            Some(EngineOptions::Snowflake {
                auth_mode: SnowflakeAuthMode::KeyPair,
                ..
            })
        ));
        let kept_sf = applicable_secrets(&sf_cfg, sf_sec);
        assert!(kept_sf.private_key_pem.is_some());
        assert_eq!(kept_sf.private_key_passphrase.as_deref(), Some("kp-pass"));

        let sf_reloaded = ConnectionForm::from_config_with_spec(&sf_cfg, sf_spec);
        assert_eq!(sf_reloaded.cloud_auth_mode, "key_pair");
        assert_eq!(
            sf_reloaded.cloud_fields.get("account").map(String::as_str),
            Some("org-acct")
        );
        assert_eq!(
            sf_reloaded.cloud_fields.get("database").map(String::as_str),
            Some("ANALYTICS")
        );

        let sf_stored = StoredSecrets {
            private_key_pem: true,
            ..Default::default()
        };
        let (sf_edited_cfg, sf_edits) = sf_reloaded
            .to_config_and_edits_for_spec(
                sf_spec,
                &sf_cfg,
                &sf_stored,
                &StoredSecrets::default(),
            )
            .unwrap();
        assert_eq!(sf_edited_cfg.id, sf_cfg.id);
        assert_eq!(sf_edits.private_key_pem, SecretEdit::Keep);

        // 2. BigQuery: service_account_json, google_adc, oauth_pkce
        let bq_spec = EngineKind::BigQuery.spec();
        let mut bq = ConnectionForm::new(EngineKind::BigQuery);
        bq.name = "BQ Analytics".into();
        assert_eq!(bq.cloud_auth_mode, "service_account_json");
        bq.cloud_fields.insert("project_id".into(), "my-gcp-proj".into());
        bq.cloud_fields
            .insert("service_account_json".into(), r#"{"type":"service_account"}"#.into());
        bq.cloud_fields.insert("location".into(), "US".into());
        bq.cloud_fields
            .insert("max_bytes_billed".into(), "1048576".into());
        let (bq_cfg, bq_sec) = bq.to_config_and_secrets_for_spec(bq_spec).unwrap();
        assert_eq!(
            bq_cfg.engine_options,
            Some(EngineOptions::BigQuery {
                project_id: "my-gcp-proj".into(),
                location: Some("US".into()),
                auth_mode: BigQueryAuthMode::ServiceAccountJson,
                service_account_path: None,
                oauth_client_id: None,
                max_bytes_billed: Some(1_048_576),
            })
        );
        let kept_bq = applicable_secrets(&bq_cfg, bq_sec);
        assert!(kept_bq.service_account_json.is_some());

        let mut bq_oauth = ConnectionForm::from_config_with_spec(&bq_cfg, bq_spec);
        bq_oauth.switch_cloud_auth_mode("oauth_pkce", None, None);
        let bq_errs = bq_oauth.validate();
        assert!(bq_errs.iter().any(|e| e.field == Field::CloudField("oauth_client_id")));
        assert!(bq_errs.iter().any(|e| e.field == Field::CloudField("client_secret")));
        bq_oauth
            .cloud_fields
            .insert("oauth_client_id".into(), "cid".into());
        bq_oauth
            .cloud_fields
            .insert("client_secret".into(), "csec".into());
        bq_oauth.oauth_tokens = Some(OAuthTokenSet {
            access_token: "at".into(),
            refresh_token: Some("rt".into()),
            expires_at: 1_900_000_000,
        });
        let (bq_oauth_cfg, bq_oauth_sec) =
            bq_oauth.to_config_and_secrets_for_spec(bq_spec).unwrap();
        let kept_bq_oauth = applicable_secrets(&bq_oauth_cfg, bq_oauth_sec);
        assert_eq!(kept_bq_oauth.client_secret.as_deref(), Some("csec"));
        assert_eq!(kept_bq_oauth.oauth_access_token.as_deref(), Some("at"));
        assert_eq!(kept_bq_oauth.oauth_refresh_token.as_deref(), Some("rt"));

        // 3. Databricks: pat, oauth_m2m, oauth_u2m_pkce
        let db_spec = EngineKind::Databricks.spec();
        let mut db = ConnectionForm::new(EngineKind::Databricks);
        db.name = "Databricks SQL".into();
        assert_eq!(db.cloud_auth_mode, "pat");
        assert_eq!(
            db.cloud_fields.get("schema").map(String::as_str),
            Some("default")
        );
        db.cloud_fields
            .insert("workspace_host".into(), "adb-123.azuredatabricks.net".into());
        db.cloud_fields
            .insert("http_path".into(), "/sql/1.0/warehouses/abc".into());
        db.cloud_fields.insert("catalog".into(), "main".into());
        db.cloud_fields.insert("access_token".into(), "dapi-tok".into());
        let (db_cfg, db_sec) = db.to_config_and_secrets_for_spec(db_spec).unwrap();
        assert_eq!(
            db_cfg.engine_options,
            Some(EngineOptions::Databricks {
                workspace_host: "adb-123.azuredatabricks.net".into(),
                http_path: "/sql/1.0/warehouses/abc".into(),
                catalog: Some("main".into()),
                schema: Some("default".into()),
                auth_mode: DatabricksAuthMode::Pat,
                oauth_client_id: None,
                oauth_redirect_port: None,
            })
        );
        assert_eq!(
            applicable_secrets(&db_cfg, db_sec).access_token.as_deref(),
            Some("dapi-tok")
        );

        let mut db_m2m = ConnectionForm::from_config_with_spec(&db_cfg, db_spec);
        db_m2m.switch_cloud_auth_mode("oauth_m2m", None, None);
        db_m2m
            .cloud_fields
            .insert("oauth_client_id".into(), "sp-id".into());
        db_m2m
            .cloud_fields
            .insert("client_secret".into(), "sp-secret".into());
        let db_stored = StoredSecrets {
            access_token: true,
            ..Default::default()
        };
        let (db_m2m_cfg, db_m2m_edits) = db_m2m
            .to_config_and_edits_for_spec(db_spec, &db_cfg, &db_stored, &StoredSecrets::default())
            .unwrap();
        assert!(matches!(
            db_m2m_cfg.engine_options,
            Some(EngineOptions::Databricks {
                auth_mode: DatabricksAuthMode::OAuthM2m,
                ..
            })
        ));
        assert_eq!(db_m2m_edits.client_secret, SecretEdit::Set("sp-secret".into()));

        // 4. Athena: profile, env, static_keys, cli_sso
        let at_spec = EngineKind::Athena.spec();
        let mut at = ConnectionForm::new(EngineKind::Athena);
        at.name = "Athena Prod".into();
        assert_eq!(at.cloud_auth_mode, "profile");
        assert_eq!(
            at.cloud_fields.get("workgroup").map(String::as_str),
            Some("primary")
        );
        assert_eq!(
            at.cloud_fields.get("catalog").map(String::as_str),
            Some("AwsDataCatalog")
        );
        at.cloud_fields.insert("region".into(), "us-east-1".into());
        at.cloud_fields
            .insert("s3_output_location".into(), "s3://my-bucket/results/".into());
        at.cloud_fields.insert("aws_profile".into(), "prod".into());
        let (at_cfg, at_sec) = at.to_config_and_secrets_for_spec(at_spec).unwrap();
        assert_eq!(
            at_cfg.engine_options,
            Some(EngineOptions::Athena {
                region: "us-east-1".into(),
                workgroup: "primary".into(),
                s3_output_location: "s3://my-bucket/results/".into(),
                catalog: Some("AwsDataCatalog".into()),
                auth_mode: AwsAuthMode::Profile,
                aws_profile: Some("prod".into()),
            })
        );
        assert!(applicable_secrets(&at_cfg, at_sec).aws_access_key_id.is_none());

        let mut at_keys = ConnectionForm::from_config_with_spec(&at_cfg, at_spec);
        at_keys.switch_cloud_auth_mode("static_keys", None, None);
        at_keys
            .cloud_fields
            .insert("aws_access_key_id".into(), "AKIA123".into());
        at_keys
            .cloud_fields
            .insert("aws_secret_access_key".into(), "SECRET123".into());
        let (at_keys_cfg, at_keys_sec) = at_keys.to_config_and_secrets_for_spec(at_spec).unwrap();
        let kept_at = applicable_secrets(&at_keys_cfg, at_keys_sec);
        assert_eq!(kept_at.aws_access_key_id.as_deref(), Some("AKIA123"));
        assert_eq!(kept_at.aws_secret_access_key.as_deref(), Some("SECRET123"));

        // BigQuery service_account_json mode requires either JSON or path (not necessarily JSON).
        let mut bq_neither = ConnectionForm::new(EngineKind::BigQuery);
        bq_neither.name = "BQ Missing Creds".into();
        bq_neither
            .cloud_fields
            .insert("project_id".into(), "my-gcp-proj".into());
        let errs = bq_neither.validate_for_spec(
            bq_spec,
            &StoredSecrets::default(),
            &StoredSecrets::default(),
        );
        assert!(
            errs.iter()
                .any(|e| e.field == Field::CloudField("service_account_json")),
            "expected service_account_json error when neither JSON nor path is set: {errs:?}"
        );

        let mut bq_path_only = bq_neither.clone();
        bq_path_only
            .cloud_fields
            .insert("service_account_path".into(), "/etc/bq/sa.json".into());
        assert!(
            bq_path_only
                .validate_for_spec(bq_spec, &StoredSecrets::default(), &StoredSecrets::default())
                .is_empty()
        );

        let bq_stored = StoredSecrets {
            service_account_json: true,
            ..Default::default()
        };
        assert!(
            bq_neither
                .validate_for_spec(bq_spec, &bq_stored, &StoredSecrets::default())
                .is_empty()
        );

        // Athena allows blank s3_output_location when the WorkGroup enforces one.
        let mut at_wg = ConnectionForm::new(EngineKind::Athena);
        at_wg.name = "Athena WorkGroup Managed".into();
        at_wg.cloud_fields.insert("region".into(), "us-east-1".into());
        at_wg.cloud_fields.insert("aws_profile".into(), "prod".into());
        assert!(
            at_wg
                .validate_for_spec(at_spec, &StoredSecrets::default(), &StoredSecrets::default())
                .is_empty()
        );
        at_wg.switch_cloud_auth_mode("env", None, None);
        assert!(
            at_wg
                .validate_for_spec(at_spec, &StoredSecrets::default(), &StoredSecrets::default())
                .is_empty()
        );
    }

    #[test]
    fn mongodb_options_round_trip_and_mutual_exclusion_validation() {
        // SRV form: blank port allowed, round-trips into EngineOptions::MongoDb.
        let mut srv = ConnectionForm::new(EngineKind::MongoDb);
        srv.name = "Atlas".into();
        srv.host = "cluster0.example.net".into();
        srv.port.clear();
        srv.tls_enabled = true;
        srv.extra_fields.insert("use_srv".into(), "true".into());
        srv.extra_fields.insert("auth_source".into(), "admin".into());
        srv.extra_fields
            .insert("read_preference".into(), "secondaryPreferred".into());
        let (cfg, _) = srv.to_config_and_secrets().expect("valid SRV form");
        assert_eq!(cfg.port, None);
        assert_eq!(
            cfg.engine_options,
            Some(EngineOptions::MongoDb {
                use_srv: true,
                additional_hosts: Vec::new(),
                auth_source: Some("admin".into()),
                replica_set: None,
                read_preference: Some("secondaryPreferred".into()),
            })
        );
        let loaded = ConnectionForm::from_config(&cfg);
        assert_eq!(loaded.extra_fields.get("use_srv").map(String::as_str), Some("true"));
        assert_eq!(
            loaded.extra_fields.get("auth_source").map(String::as_str),
            Some("admin")
        );
        assert_eq!(loaded.port, "");

        // SRV mutual exclusions: port, additional_hosts, SSH tunnel.
        let mut bad_srv = srv.clone();
        bad_srv.port = "27017".into();
        bad_srv
            .extra_fields
            .insert("additional_hosts".into(), "h2:27017".into());
        bad_srv.tunnel_mode = TunnelMode::Ssh;
        bad_srv.ssh_host = "bastion".into();
        bad_srv.ssh_username = "ops".into();
        let errs = bad_srv.validate();
        assert!(errs.iter().any(|e| e.field == Field::Port), "{errs:?}");
        assert!(
            errs.iter()
                .any(|e| e.field == Field::ExtraField("additional_hosts")),
            "{errs:?}"
        );
        assert!(
            errs.iter().any(|e| e.field == Field::ExtraField("use_srv")),
            "{errs:?}"
        );

        // Multi-host cannot combine with SSH tunnel.
        let mut multi_ssh = ConnectionForm::new(EngineKind::MongoDb);
        multi_ssh.name = "Replica Set".into();
        multi_ssh.host = "h1.internal".into();
        multi_ssh.port = "27017".into();
        multi_ssh
            .extra_fields
            .insert("additional_hosts".into(), "h2.internal:27018".into());
        multi_ssh
            .extra_fields
            .insert("replica_set".into(), "rs0".into());
        multi_ssh.tunnel_mode = TunnelMode::Ssh;
        multi_ssh.ssh_host = "bastion".into();
        multi_ssh.ssh_username = "ops".into();
        let errs = multi_ssh.validate();
        assert!(
            errs.iter()
                .any(|e| e.field == Field::ExtraField("additional_hosts")),
            "{errs:?}"
        );
    }

    fn redis_form(fields: &[(&str, &str)]) -> ConnectionForm {
        let mut form = ConnectionForm::new(EngineKind::Redis);
        form.name = "cache".into();
        form.host = "h1".into();
        for (id, value) in fields {
            form.extra_fields.insert((*id).into(), (*value).into());
        }
        form
    }

    fn redis_options(form: &ConnectionForm) -> Option<EngineOptions> {
        form.to_config_and_secrets().expect("a valid form").0.engine_options
    }

    #[test]
    fn redis_form_validation() {
        let cluster = redis_form(&[("topology", "cluster"), ("extra_nodes", "h2, h3:6380")]);
        let sentinel = redis_form(&[("topology", "sentinel"), ("sentinel_master", "m")]);
        assert_eq!(cluster.validate(), []);
        assert_eq!(sentinel.validate(), []);
        let one = |form: &ConnectionForm, change: &dyn Fn(&mut ConnectionForm)| {
            let mut form = form.clone();
            change(&mut form);
            let mut errors = form.validate();
            assert_eq!(errors.len(), 1, "{errors:?}");
            errors.remove(0)
        };
        let error = one(&cluster, &|f| f.database = "1".into());
        assert_eq!(error.field, Field::Database);
        assert!(error.message.contains("database 0"), "{}", error.message);
        let error = one(&sentinel, &|f| {
            f.extra_fields.remove("sentinel_master");
        });
        assert_eq!(error.field, Field::ExtraField("sentinel_master"));
        assert!(error.message.contains("master name"), "{}", error.message);
        let error = one(&cluster, &|f| {
            f.extra_fields.insert("extra_nodes".into(), "h2, h3:x".into());
        });
        assert_eq!(error.field, Field::ExtraField("extra_nodes"));
        assert!(error.message.contains("“h3:x”"), "{}", error.message);

        type Change = fn(&mut ConnectionForm);
        let tunnels: [(&str, Change); 4] = [
            ("SSH tunnel", |f| {
                f.tunnel_mode = TunnelMode::Ssh;
                f.ssh_host = "bastion".into();
                f.ssh_username = "ops".into();
            }),
            ("SSH tunnel", |f| f.ssh_profile_id = Some("p1".into())),
            ("SOCKS5 proxy", |f| f.socks5_host = "proxy".into()),
            ("tunnel command", |f| {
                f.tunnel_mode = TunnelMode::Command;
                f.tunnel_command = "fwd {local_port}".into();
            }),
        ];
        for (name, set) in tunnels {
            for form in [&cluster, &sentinel] {
                let error = one(form, &set);
                assert_eq!(error.field, Field::ExtraField("topology"));
                assert!(error.message.contains(name), "{}", error.message);
            }
            let mut standalone = redis_form(&[]);
            set(&mut standalone);
            assert_eq!(standalone.validate(), []);
        }
    }

    #[test]
    fn redis_defaults_are_stored_as_no_options() {
        assert_eq!(redis_options(&redis_form(&[])), None);
        for separator in ["", "  ", ":"] {
            assert_eq!(redis_options(&redis_form(&[("key_separator", separator)])), None);
        }
        let mut saved = redis_form(&[]).to_config_and_secrets().unwrap().0;
        saved.engine_options = Some(serde_json::from_str(r#"{"kind":"redis"}"#).unwrap());
        assert_eq!(redis_options(&ConnectionForm::from_config(&saved)), None);
    }

    #[test]
    fn a_key_separator_is_kept_as_typed() {
        for separator in ["/", "::", " | ", " :"] {
            let form = redis_form(&[("key_separator", separator)]);
            let cfg = form.to_config_and_secrets().unwrap().0;
            assert_eq!(cfg.key_separator(), separator);
            let again = ConnectionForm::from_config(&cfg);
            assert_eq!(redis_options(&again), cfg.engine_options);
        }
    }

    #[test]
    fn an_edit_keeps_redis_settings_that_the_form_does_not_show() {
        for topology in [KvTopology::Standalone, KvTopology::Cluster, KvTopology::Sentinel] {
            let mut saved = redis_form(&[]).to_config_and_secrets().unwrap().0;
            saved.engine_options = Some(EngineOptions::Redis {
                topology,
                extra_nodes: vec!["h2".into(), "$NODE".into(), "[::1]:7000".into()],
                sentinel_master: Some("mymaster".into()),
                sentinel_uses_auth: true,
                key_separator: Some("/".into()),
            });
            let mut form = ConnectionForm::from_config(&saved);
            form.name = "renamed".into();
            let (edited, _) = form
                .to_config_and_edits(&saved, &StoredSecrets::default())
                .expect("it can still be saved");
            assert_eq!(edited.engine_options, saved.engine_options);
        }
    }

    #[test]
    fn an_extra_node_that_is_the_first_node_is_dropped() {
        let nodes = |topology: &str, port: &str, nodes: &str| {
            let mut form = redis_form(&[
                ("topology", topology),
                ("sentinel_master", "m"),
                ("extra_nodes", nodes),
            ]);
            form.port = port.into();
            match redis_options(&form) {
                Some(EngineOptions::Redis { extra_nodes, .. }) => extra_nodes,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(nodes("cluster", "6379", "H1:6379, h2,h1, ,h1:6380"), ["h2", "h1:6380"]);
        assert_eq!(nodes("sentinel", "26379", "h1,h1:6379"), ["h1:6379"]);
    }

    #[test]
    fn redis_shows_the_fields_of_its_topology() {
        let spec = EngineKind::Redis.spec();
        let sentinel = ["extra_nodes", "sentinel_master", "sentinel_uses_auth"].as_slice();
        for (topology, fields) in
            [("standalone", &[][..]), ("cluster", &["extra_nodes"]), ("sentinel", sentinel)]
        {
            let form = redis_form(&[("topology", topology)]);
            let shown = spec.server_extra_fields.iter().filter(|f| form.shows_extra_field(f));
            assert_eq!(
                shown.map(|f| f.id).collect::<Vec<_>>(),
                [&["topology"], fields, &["key_separator"]].concat(),
                "{topology}"
            );
            assert_eq!(form.topology_notice(), None);
        }
        let CloudFieldKind::Select(values) = spec.server_extra_fields[0].kind else {
            panic!("the topology is not a choice");
        };
        let offered = redis_form(&[]).offered_values("topology", values);
        let all = [("standalone", "Standalone"), ("cluster", "Cluster"), ("sentinel", "Sentinel")];
        assert_eq!(offered, all);
        let mongo = ConnectionForm::new(EngineKind::MongoDb);
        let fields = EngineKind::MongoDb.spec().server_extra_fields;
        assert!(fields.iter().all(|f| mongo.shows_extra_field(f)));
    }

    #[test]
    fn another_topology_moves_a_port_that_is_the_old_default() {
        let switched = |from: &str, port: &str, to: &str| {
            let mut form = redis_form(&[("topology", from), ("extra_nodes", "h2")]);
            form.port = port.into();
            form.choose("topology", to);
            assert_eq!(form.extra_fields["topology"], to);
            assert_eq!((form.host.as_str(), form.extra_fields["extra_nodes"].as_str()), ("h1", "h2"));
            form.port
        };
        assert_eq!(switched("", "6379", "sentinel"), "26379");
        assert_eq!(switched("sentinel", "26379", "standalone"), "6379");
        assert_eq!(switched("standalone", "7000", "sentinel"), "7000");
        assert_eq!(switched("sentinel", "6379", "sentinel"), "6379");
        assert_eq!(switched("standalone", "", "sentinel"), "");
    }

    #[test]
    fn another_engine_moves_the_default_port_of_the_old_topology() {
        let switched = |topology: &str, port: &str, to: EngineKind| {
            let mut form = redis_form(&[("topology", topology)]);
            form.port = port.into();
            form.switch_engine(to);
            form.port
        };
        assert_eq!(switched("sentinel", "26379", EngineKind::Dragonfly), "6379");
        assert_eq!(switched("sentinel", "26379", EngineKind::Postgres), "5432");
        assert_eq!(switched("sentinel", "7000", EngineKind::Dragonfly), "7000");
        // The user typed it.
        assert_eq!(switched("standalone", "26379", EngineKind::Valkey), "26379");
        let mut form = ConnectionForm::new(EngineKind::Postgres);
        form.port = "6379".into();
        form.switch_engine(EngineKind::MySql);
        assert_eq!(form.port, "6379");
    }

    #[test]
    fn host_and_port_of_sentinel_are_labelled_as_the_first_one() {
        for form in [redis_form(&[]), ConnectionForm::new(EngineKind::Postgres)] {
            assert_eq!(form.address_labels(), ("Host", "Port"));
            assert_eq!(form.port_placeholder(), "Port");
        }
        let form = redis_form(&[("topology", "sentinel")]);
        assert_eq!(form.address_labels(), ("First Sentinel host", "Sentinel port"));
        assert_eq!(form.port_placeholder(), "26379");
    }

    #[test]
    fn a_select_takes_only_its_values_and_a_toggle_only_a_boolean() {
        let error = |id: &'static str, value: &str| {
            let errors = redis_form(&[(id, value)]).validate();
            assert!(errors.iter().all(|e| e.field == Field::ExtraField(id)), "{errors:?}");
            !errors.is_empty()
        };
        assert!(error("topology", "ring"));
        assert!(!error("topology", ""));
        assert!(error("sentinel_uses_auth", "maybe"));
        assert!(!error("sentinel_uses_auth", "true"));
    }
}
