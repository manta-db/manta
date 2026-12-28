//! Environment variable expansion (`$DB_HOST`, `${DB_USER:-postgres}`), dynamic Credential
//! Profiles (env / file / command / 1Password CLI `op` / HashiCorp Vault), and reusable
//! SSH Tunnel Profiles persisted at `<config_dir>/manta/profiles.json`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use manta_core::connection::{
    ConnectionConfig, CredentialProfile, CredentialSource, EngineOptions, ResolvedSecrets,
    SshTunnelProfile,
};
use manta_core::{MantaError, Result};
use serde::{Deserialize, Serialize};

/// Default location of reusable profiles: `<config_dir>/manta/profiles.json`.
pub fn default_profiles_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("manta").join("profiles.json"))
}

/// Persisted collection of reusable credential & SSH tunnel profiles.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfilesData {
    #[serde(default)]
    pub credential_profiles: Vec<CredentialProfile>,
    #[serde(default)]
    pub ssh_profiles: Vec<SshTunnelProfile>,
}

impl ProfilesData {
    /// Tolerant load: missing or invalid files fall back to empty profile lists.
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    /// Atomic write with owner-only permissions on Unix.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path)
    }

    pub fn find_credential(&self, id: &str) -> Option<&CredentialProfile> {
        self.credential_profiles.iter().find(|p| p.id == id)
    }

    pub fn find_ssh(&self, id: &str) -> Option<&SshTunnelProfile> {
        self.ssh_profiles.iter().find(|p| p.id == id)
    }
}

/// Expands `$VAR`, `${VAR}`, and `${VAR:-fallback}` in `input` using `lookup`.
/// Use `$$` to emit a literal `$`. Unset variables without a fallback stay verbatim.
pub fn expand_env_vars<F>(input: &str, lookup: F) -> String
where
    F: Fn(&str) -> Option<String>,
{
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'$' {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if i + 1 < bytes.len() && bytes[i + 1] == b'$' {
            out.push('$');
            i += 2;
            continue;
        }
        if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            if let Some(close_rel) = input[i + 2..].find('}') {
                let expr = &input[i + 2..i + 2 + close_rel];
                let (var_name, fallback) = match expr.split_once(":-") {
                    Some((k, fb)) => (k, Some(fb)),
                    None => (expr, None),
                };
                if is_env_ident(var_name) {
                    if let Some(val) = lookup(var_name).filter(|v| !v.is_empty()) {
                        out.push_str(&val);
                    } else if let Some(fb) = fallback {
                        out.push_str(fb);
                    } else {
                        out.push_str(&input[i..i + 2 + close_rel + 1]);
                    }
                    i += 2 + close_rel + 1;
                    continue;
                }
            }
            out.push('$');
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut end = start;
        while end < bytes.len()
            && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
        {
            end += 1;
        }
        if end > start && is_env_ident(&input[start..end]) {
            let name = &input[start..end];
            if let Some(val) = lookup(name) {
                out.push_str(&val);
            } else {
                out.push_str(&input[i..end]);
            }
            i = end;
        } else {
            out.push('$');
            i += 1;
        }
    }
    out
}

fn is_env_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn expand_opt_str<F>(opt: &mut Option<String>, lookup: F)
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(s) = opt.as_mut() {
        *s = expand_env_vars(s, lookup);
    }
}

fn expand_opt_path<F>(opt: &mut Option<PathBuf>, lookup: F)
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(p) = opt.as_mut()
        && let Some(s) = p.to_str()
    {
        let expanded = expand_env_vars(s, lookup);
        if expanded != s {
            *p = PathBuf::from(expanded);
        }
    }
}

/// Expands `$VAR` / `${VAR:-fallback}` placeholders across connection endpoints, paths,
/// tunnel commands, and [`EngineOptions`] fields.
pub fn expand_connection_env_with<F>(cfg: &mut ConnectionConfig, lookup: F)
where
    F: Fn(&str) -> Option<String> + Copy,
{
    expand_opt_str(&mut cfg.host, lookup);
    expand_opt_str(&mut cfg.username, lookup);
    expand_opt_str(&mut cfg.default_database, lookup);
    expand_opt_path(&mut cfg.file_path, lookup);
    if let Some(ssh) = cfg.ssh.as_mut() {
        ssh.host = expand_env_vars(&ssh.host, lookup);
        ssh.username = expand_env_vars(&ssh.username, lookup);
        expand_opt_path(&mut ssh.private_key_path, lookup);
        if let Some(jump) = ssh.jump_host.as_mut() {
            jump.host = expand_env_vars(&jump.host, lookup);
            jump.username = expand_env_vars(&jump.username, lookup);
        }
    }
    if let Some(tc) = cfg.tunnel_command.as_mut() {
        tc.command = expand_env_vars(&tc.command, lookup);
    }
    if let Some(proxy) = cfg.socks5_proxy.as_mut() {
        proxy.host = expand_env_vars(&proxy.host, lookup);
        expand_opt_str(&mut proxy.username, lookup);
    }
    if let Some(opts) = cfg.engine_options.as_mut() {
        match opts {
            EngineOptions::ClickHouse { native_port: _ }
            | EngineOptions::Druid { auth_mode: _ } => {}
            EngineOptions::Redshift {
                auth_mode: _,
                aws_region,
                aws_profile,
                cluster_id,
                workgroup,
            } => {
                expand_opt_str(aws_region, lookup);
                expand_opt_str(aws_profile, lookup);
                expand_opt_str(cluster_id, lookup);
                expand_opt_str(workgroup, lookup);
            }
            EngineOptions::TrinoPresto {
                catalog,
                schema,
                auth_mode: _,
            } => {
                expand_opt_str(catalog, lookup);
                expand_opt_str(schema, lookup);
            }
            EngineOptions::Pinot {
                controller_url,
                auth_mode: _,
            } => {
                expand_opt_str(controller_url, lookup);
            }
            EngineOptions::Snowflake {
                account,
                warehouse,
                role,
                schema,
                auth_mode: _,
                oauth_client_id,
                oauth_redirect_port: _,
                oauth_scope,
            } => {
                *account = expand_env_vars(account, lookup);
                expand_opt_str(warehouse, lookup);
                expand_opt_str(role, lookup);
                expand_opt_str(schema, lookup);
                expand_opt_str(oauth_client_id, lookup);
                expand_opt_str(oauth_scope, lookup);
            }
            EngineOptions::BigQuery {
                project_id,
                location,
                auth_mode: _,
                service_account_path,
                oauth_client_id,
                max_bytes_billed: _,
            } => {
                *project_id = expand_env_vars(project_id, lookup);
                expand_opt_str(location, lookup);
                expand_opt_path(service_account_path, lookup);
                expand_opt_str(oauth_client_id, lookup);
            }
            EngineOptions::Databricks {
                workspace_host,
                http_path,
                catalog,
                schema,
                auth_mode: _,
                oauth_client_id,
                oauth_redirect_port: _,
            } => {
                *workspace_host = expand_env_vars(workspace_host, lookup);
                *http_path = expand_env_vars(http_path, lookup);
                expand_opt_str(catalog, lookup);
                expand_opt_str(schema, lookup);
                expand_opt_str(oauth_client_id, lookup);
            }
            EngineOptions::Athena {
                region,
                workgroup,
                s3_output_location,
                catalog,
                auth_mode: _,
                aws_profile,
            } => {
                *region = expand_env_vars(region, lookup);
                *workgroup = expand_env_vars(workgroup, lookup);
                *s3_output_location = expand_env_vars(s3_output_location, lookup);
                expand_opt_str(catalog, lookup);
                expand_opt_str(aws_profile, lookup);
            }
            EngineOptions::MongoDb {
                use_srv: _,
                additional_hosts,
                auth_source,
                replica_set,
                read_preference,
            } => {
                for host in additional_hosts.iter_mut() {
                    *host = expand_env_vars(host, lookup);
                }
                expand_opt_str(auth_source, lookup);
                expand_opt_str(replica_set, lookup);
                expand_opt_str(read_preference, lookup);
            }
            EngineOptions::Redis {
                topology: _,
                extra_nodes,
                sentinel_master,
                sentinel_uses_auth: _,
                key_separator: _,
            } => {
                for node in extra_nodes.iter_mut() {
                    *node = expand_env_vars(node, lookup);
                }
                expand_opt_str(sentinel_master, lookup);
            }
        }
    }
}

/// Expands `$VAR` placeholders using the current process environment.
pub fn expand_connection_env(cfg: &mut ConnectionConfig) {
    expand_connection_env_with(cfg, |k| std::env::var(k).ok());
}

/// Resolves a dynamic [`CredentialSource`] into its secret value (trimmed of trailing newlines).
pub fn resolve_credential_source(source: &CredentialSource) -> Result<String> {
    match source {
        CredentialSource::Env { var } => {
            let name = var.trim();
            if name.is_empty() {
                return Err(MantaError::Auth(
                    "Credential profile env variable name is empty".into(),
                ));
            }
            std::env::var(name).map_err(|_| {
                MantaError::Auth(format!("Environment variable '{name}' is not set"))
            })
        }
        CredentialSource::File { path } => {
            let text = std::fs::read_to_string(path).map_err(|e| {
                MantaError::Auth(format!(
                    "Could not read credential file {}: {e}",
                    path.display()
                ))
            })?;
            Ok(text.trim_end_matches(['\r', '\n']).to_string())
        }
        CredentialSource::Command { command } => {
            let cmd = command.trim();
            if cmd.is_empty() {
                return Err(MantaError::Auth("Credential command is empty".into()));
            }
            let out = if cfg!(target_os = "windows") {
                Command::new("cmd").args(["/C", cmd]).output()
            } else {
                Command::new("sh").args(["-c", cmd]).output()
            }
            .map_err(|e| MantaError::Auth(format!("Failed to run credential command: {e}")))?;
            if !out.status.success() {
                return Err(MantaError::Auth(format!(
                    "Credential command exited with status {}",
                    out.status
                )));
            }
            Ok(String::from_utf8_lossy(&out.stdout)
                .trim_end_matches(['\r', '\n'])
                .to_string())
        }
        CredentialSource::OnePassword { reference } => {
            let r = reference.trim();
            if r.is_empty() {
                return Err(MantaError::Auth("1Password secret reference is empty".into()));
            }
            let out = Command::new("op")
                .args(["read", r])
                .output()
                .map_err(|e| {
                    MantaError::Auth(format!(
                        "Failed to invoke 1Password CLI (`op`): {e}"
                    ))
                })?;
            if !out.status.success() {
                return Err(MantaError::Auth(format!(
                    "1Password CLI (`op read`) failed with status {}",
                    out.status
                )));
            }
            Ok(String::from_utf8_lossy(&out.stdout)
                .trim_end_matches(['\r', '\n'])
                .to_string())
        }
        CredentialSource::Vault { path, field } => {
            let p = path.trim();
            let f = field.trim();
            if p.is_empty() || f.is_empty() {
                return Err(MantaError::Auth(
                    "Vault path and field must both be non-empty".into(),
                ));
            }
            let out = Command::new("vault")
                .args(["kv", "get", &format!("-field={f}"), p])
                .output()
                .map_err(|e| {
                    MantaError::Auth(format!("Failed to invoke Vault CLI (`vault`): {e}"))
                })?;
            if !out.status.success() {
                return Err(MantaError::Auth(format!(
                    "Vault CLI (`vault kv get`) failed with status {}",
                    out.status
                )));
            }
            Ok(String::from_utf8_lossy(&out.stdout)
                .trim_end_matches(['\r', '\n'])
                .to_string())
        }
    }
}

/// Applies reusable SSH profiles, `$ENV_VAR` expansion, and dynamic Credential Profiles
/// right before a driver opens a network socket.
pub fn resolve_effective_connection(
    mut cfg: ConnectionConfig,
    mut secrets: ResolvedSecrets,
    profiles_path: Option<&Path>,
) -> Result<(ConnectionConfig, ResolvedSecrets)> {
    let profiles = profiles_path.map(ProfilesData::load).unwrap_or_default();

    // 1. Attach reusable SSH Tunnel Profile when referenced and no inline SSH config is set.
    if cfg.ssh.is_none()
        && let Some(ssh_id) = cfg.ssh_profile_id.as_deref()
    {
        let prof = profiles.find_ssh(ssh_id).ok_or_else(|| {
            MantaError::Connection(format!("SSH tunnel profile '{ssh_id}' was not found"))
        })?;
        cfg.ssh = Some(prof.ssh.clone());
    }

    // 2. Expand `$ENV_VAR` and `${ENV_VAR:-fallback}` placeholders.
    expand_connection_env(&mut cfg);

    // 3. Resolve dynamic password: AWS IAM RDS token takes precedence when supported & enabled,
    //    otherwise inline `credential_source` or referenced `credential_profile_id`.
    if cfg.engine.spec().features.supports_aws_iam
        && let Some(iam) = cfg.aws_iam.as_ref()
    {
        let host = cfg.host.as_deref().unwrap_or("");
        let port = cfg.port.or(cfg.engine.spec().default_port).unwrap_or(5432);
        let user = cfg.username.as_deref().unwrap_or("");
        let token = crate::cloud_auth::generate_rds_iam_auth_token(host, port, user, iam)?;
        secrets.password = Some(token);
        return Ok((cfg, secrets));
    }

    let dynamic_source = if let Some(src) = cfg.credential_source.clone() {
        Some(src)
    } else if let Some(prof_id) = cfg.credential_profile_id.as_deref() {
        let prof = profiles.find_credential(prof_id).ok_or_else(|| {
            MantaError::Auth(format!("Credential profile '{prof_id}' was not found"))
        })?;
        Some(prof.source.clone())
    } else {
        None
    };

    if let Some(src) = dynamic_source {
        let secret = resolve_credential_source(&src)?;
        secrets.password = Some(secret);
    }

    Ok((cfg, secrets))
}

#[cfg(test)]
mod tests {
    use manta_core::connection::{EngineKind, EnvTag, SshConfig};

    use super::*;

    #[test]
    fn env_var_expansion_handles_dollar_braces_fallback_and_escape() {
        let lookup = |k: &str| match k {
            "DB_HOST" => Some("db.prod.internal".into()),
            "DB_USER" => Some("readonly".into()),
            _ => None,
        };
        assert_eq!(
            expand_env_vars("$DB_HOST", lookup),
            "db.prod.internal"
        );
        assert_eq!(
            expand_env_vars("${DB_USER:-admin}@${MISSING:-fallback}", lookup),
            "readonly@fallback"
        );
        assert_eq!(expand_env_vars("price$$100-$UNSET", lookup), "price$100-$UNSET");

        let mut cfg = ConnectionConfig::new("env-test", EngineKind::Postgres, EnvTag::Prod);
        cfg.host = Some("$DB_HOST".into());
        cfg.username = Some("${DB_USER:-postgres}".into());
        cfg.default_database = Some("${DB_NAME:-app_prod}".into());
        expand_connection_env_with(&mut cfg, lookup);
        assert_eq!(cfg.host.as_deref(), Some("db.prod.internal"));
        assert_eq!(cfg.username.as_deref(), Some("readonly"));
        assert_eq!(cfg.default_database.as_deref(), Some("app_prod"));
    }

    #[test]
    fn credential_file_command_and_reusable_ssh_profile_resolve() {
        let dir = tempfile::tempdir().unwrap();
        let secret_file = dir.path().join("db.secret");
        std::fs::write(&secret_file, "file-secret-value\n").unwrap();

        let profiles_path = dir.path().join("profiles.json");
        let data = ProfilesData {
            credential_profiles: vec![CredentialProfile {
                id: "cred-1".into(),
                name: "File Secret".into(),
                source: CredentialSource::File {
                    path: secret_file.clone(),
                },
            }],
            ssh_profiles: vec![SshTunnelProfile {
                id: "ssh-1".into(),
                name: "Prod Bastion".into(),
                ssh: SshConfig {
                    host: "bastion.example.com".into(),
                    port: 22,
                    username: "ops".into(),
                    private_key_path: None,
                    secret_ref: None,
                    use_agent: true,
                    jump_host: None,
                },
            }],
        };
        data.save(&profiles_path).unwrap();

        let mut cfg = ConnectionConfig::new("app", EngineKind::Postgres, EnvTag::Prod);
        cfg.host = Some("10.0.0.5".into());
        cfg.credential_profile_id = Some("cred-1".into());
        cfg.ssh_profile_id = Some("ssh-1".into());

        let (eff_cfg, eff_sec) = resolve_effective_connection(
            cfg,
            ResolvedSecrets::default(),
            Some(&profiles_path),
        )
        .unwrap();

        assert_eq!(eff_sec.password.as_deref(), Some("file-secret-value"));
        assert_eq!(
            eff_cfg.ssh.as_ref().map(|s| s.host.as_str()),
            Some("bastion.example.com")
        );

        // Command credential source works too.
        let cmd_val = resolve_credential_source(&CredentialSource::Command {
            command: "printf 'from-cmd\\n'".into(),
        })
        .unwrap();
        assert_eq!(cmd_val, "from-cmd");
    }

    #[test]
    fn expand_connection_env_expands_engine_options_fields() {
        use manta_core::connection::{
            AwsAuthMode, BigQueryAuthMode, DatabricksAuthMode, EngineOptions, HttpAuthMode,
            RedshiftAuthMode, SnowflakeAuthMode,
        };
        use manta_core::keyvalue::KvTopology;

        let lookup = |k: &str| match k {
            "SNOW_ACCT" => Some("acme-us-east".into()),
            "SNOW_WH" => Some("ANALYTICS_WH".into()),
            "S3_OUT" => Some("s3://analytics-results/out/".into()),
            "SA_PATH" => Some("/secrets/bq-sa.json".into()),
            "DB_HOST" => Some("dbc-123.cloud.databricks.com".into()),
            "DB_PATH" => Some("/sql/1.0/warehouses/abc".into()),
            "PINOT_CTRL" => Some("https://pinot-ctrl.internal:9000".into()),
            "RS_REGION" => Some("us-west-2".into()),
            _ => None,
        };

        let mut snow = ConnectionConfig::new("snow", EngineKind::Postgres, EnvTag::Prod);
        snow.engine_options = Some(EngineOptions::Snowflake {
            account: "${SNOW_ACCT}".into(),
            warehouse: Some("$SNOW_WH".into()),
            role: Some("${SNOW_ROLE:-ANALYST}".into()),
            schema: Some("${SNOW_SCHEMA:-PUBLIC}".into()),
            auth_mode: SnowflakeAuthMode::OAuthPkce,
            oauth_client_id: Some("${SNOW_CID:-default-cid}".into()),
            oauth_redirect_port: None,
            oauth_scope: Some("${SNOW_SCOPE:-session:role:ANALYST}".into()),
        });
        expand_connection_env_with(&mut snow, lookup);
        assert_eq!(
            snow.engine_options,
            Some(EngineOptions::Snowflake {
                account: "acme-us-east".into(),
                warehouse: Some("ANALYTICS_WH".into()),
                role: Some("ANALYST".into()),
                schema: Some("PUBLIC".into()),
                auth_mode: SnowflakeAuthMode::OAuthPkce,
                oauth_client_id: Some("default-cid".into()),
                oauth_redirect_port: None,
                oauth_scope: Some("session:role:ANALYST".into()),
            })
        );

        let mut bq = ConnectionConfig::new("bq", EngineKind::Postgres, EnvTag::Prod);
        bq.engine_options = Some(EngineOptions::BigQuery {
            project_id: "${BQ_PROJ:-fallback}".into(),
            location: Some("${BQ_LOC:-US}".into()),
            auth_mode: BigQueryAuthMode::ServiceAccountJson,
            service_account_path: Some(PathBuf::from("${SA_PATH}")),
            oauth_client_id: Some("${BQ_CID:-cid}".into()),
            max_bytes_billed: None,
        });
        expand_connection_env_with(&mut bq, lookup);
        assert_eq!(
            bq.engine_options,
            Some(EngineOptions::BigQuery {
                project_id: "fallback".into(),
                location: Some("US".into()),
                auth_mode: BigQueryAuthMode::ServiceAccountJson,
                service_account_path: Some(PathBuf::from("/secrets/bq-sa.json")),
                oauth_client_id: Some("cid".into()),
                max_bytes_billed: None,
            })
        );

        let mut athena = ConnectionConfig::new("ath", EngineKind::Postgres, EnvTag::Prod);
        athena.engine_options = Some(EngineOptions::Athena {
            region: "${ATH_REG:-us-east-1}".into(),
            workgroup: "${ATH_WG:-primary}".into(),
            s3_output_location: "${S3_OUT}".into(),
            catalog: Some("${ATH_CAT:-AwsDataCatalog}".into()),
            auth_mode: AwsAuthMode::Profile,
            aws_profile: Some("${ATH_PROF:-prod}".into()),
        });
        expand_connection_env_with(&mut athena, lookup);
        assert_eq!(
            athena.engine_options,
            Some(EngineOptions::Athena {
                region: "us-east-1".into(),
                workgroup: "primary".into(),
                s3_output_location: "s3://analytics-results/out/".into(),
                catalog: Some("AwsDataCatalog".into()),
                auth_mode: AwsAuthMode::Profile,
                aws_profile: Some("prod".into()),
            })
        );

        let mut dbx = ConnectionConfig::new("dbx", EngineKind::Postgres, EnvTag::Prod);
        dbx.engine_options = Some(EngineOptions::Databricks {
            workspace_host: "$DB_HOST".into(),
            http_path: "$DB_PATH".into(),
            catalog: Some("${DBX_CAT:-main}".into()),
            schema: Some("${DBX_SCH:-default}".into()),
            auth_mode: DatabricksAuthMode::OAuthU2mPkce,
            oauth_client_id: Some("${DBX_CID:-databricks-cli}".into()),
            oauth_redirect_port: Some(8020),
        });
        expand_connection_env_with(&mut dbx, lookup);
        assert_eq!(
            dbx.engine_options,
            Some(EngineOptions::Databricks {
                workspace_host: "dbc-123.cloud.databricks.com".into(),
                http_path: "/sql/1.0/warehouses/abc".into(),
                catalog: Some("main".into()),
                schema: Some("default".into()),
                auth_mode: DatabricksAuthMode::OAuthU2mPkce,
                oauth_client_id: Some("databricks-cli".into()),
                oauth_redirect_port: Some(8020),
            })
        );

        let mut rs = ConnectionConfig::new("rs", EngineKind::Postgres, EnvTag::Prod);
        rs.engine_options = Some(EngineOptions::Redshift {
            auth_mode: RedshiftAuthMode::AwsIam,
            aws_region: Some("$RS_REGION".into()),
            aws_profile: Some("${RS_PROF:-default}".into()),
            cluster_id: Some("${RS_CL:-cluster-1}".into()),
            workgroup: Some("${RS_WG:-wg-1}".into()),
        });
        expand_connection_env_with(&mut rs, lookup);
        assert_eq!(
            rs.engine_options,
            Some(EngineOptions::Redshift {
                auth_mode: RedshiftAuthMode::AwsIam,
                aws_region: Some("us-west-2".into()),
                aws_profile: Some("default".into()),
                cluster_id: Some("cluster-1".into()),
                workgroup: Some("wg-1".into()),
            })
        );

        let mut pinot = ConnectionConfig::new("pinot", EngineKind::Postgres, EnvTag::Prod);
        pinot.engine_options = Some(EngineOptions::Pinot {
            controller_url: Some("$PINOT_CTRL".into()),
            auth_mode: HttpAuthMode::BearerToken,
        });
        expand_connection_env_with(&mut pinot, lookup);
        assert_eq!(
            pinot.engine_options,
            Some(EngineOptions::Pinot {
                controller_url: Some("https://pinot-ctrl.internal:9000".into()),
                auth_mode: HttpAuthMode::BearerToken,
            })
        );

        let mut redis = ConnectionConfig::new("redis", EngineKind::Redis, EnvTag::Prod);
        redis.engine_options = Some(EngineOptions::Redis {
            topology: KvTopology::Sentinel,
            extra_nodes: vec!["$DB_HOST:26380".into(), "${NODE:-h3:1}".into()],
            sentinel_master: Some("${MASTER:-main}".into()),
            sentinel_uses_auth: true,
            key_separator: Some("$SNOW_WH".into()),
        });
        expand_connection_env_with(&mut redis, lookup);
        assert_eq!(
            redis.engine_options,
            Some(EngineOptions::Redis {
                topology: KvTopology::Sentinel,
                extra_nodes: vec!["dbc-123.cloud.databricks.com:26380".into(), "h3:1".into()],
                sentinel_master: Some("main".into()),
                sentinel_uses_auth: true,
                key_separator: Some("$SNOW_WH".into()),
            })
        );
    }

    #[test]
    fn redshift_resolve_effective_connection_preserves_aws_iam_without_rds_token() {
        use manta_core::connection::AwsIamAuthConfig;

        let mut cfg = ConnectionConfig::new("rs", EngineKind::Redshift, EnvTag::Prod);
        cfg.host = Some("cluster.abc.us-east-1.redshift.amazonaws.com".into());
        cfg.username = Some("alice".into());
        cfg.aws_iam = Some(AwsIamAuthConfig {
            region: "us-east-1".into(),
            profile: None,
        });
        let (eff_cfg, eff_sec) =
            resolve_effective_connection(cfg, ResolvedSecrets::default(), None).unwrap();
        assert!(eff_cfg.aws_iam.is_some());
        assert!(eff_sec.password.is_none());
    }
}
