//! Isolated multi-account management for built-in CLI coding agents.
//!
//! Every provider exposes a virtual [`SYSTEM_ACCOUNT_ID`] (`"system"`) account pointing to the
//! user's native OS CLI profile (`~/.claude`, `~/.codex`, etc.) that is never modified or deleted.
//! Additional user-created profiles live under `<data_dir>/accounts/<provider>/<account_id>/` and
//! are isolated at launch time via standard CLI config-directory environment variables.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::agent::{BuiltInAgent, ensure_private_dir};
use crate::{MantaError, Result};

/// Reserved account identifier representing the user's default OS profile (never deletable).
pub const SYSTEM_ACCOUNT_ID: &str = "system";
/// Display name of the system account.
pub const SYSTEM_ACCOUNT_LABEL: &str = "System default";

/// Name of the `n`-th added account of a provider (the system account is 1) when it has no
/// label and no email is known yet.
pub fn numbered_account_label(n: usize) -> String {
    format!("Account {n}")
}

/// A user-managed isolated profile persisted in `ui.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedAccount {
    pub id: String,
    pub provider: BuiltInAgent,
    pub label: String,
    #[serde(default)]
    pub created_at_ms: u64,
}

/// Optional display metadata discovered from a provider's local config files on disk.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LocalAccountMetadata {
    pub email: Option<String>,
    pub organization: Option<String>,
    pub plan_type: Option<String>,
}

/// Fully resolved view of an account (either `System` or a [`ManagedAccount`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAccount {
    pub id: String,
    pub provider: BuiltInAgent,
    pub label: String,
    pub is_system: bool,
    pub home_dir: Option<PathBuf>,
    pub email: Option<String>,
    pub organization: Option<String>,
    pub plan_type: Option<String>,
}

/// Returns whether `provider` supports isolated multi-account directories via standard env vars.
/// Not Antigravity: agy keeps its login in the OS keyring, one item per machine.
pub const fn supports_multi_account(provider: BuiltInAgent) -> bool {
    matches!(
        provider,
        BuiltInAgent::ClaudeCode
            | BuiltInAgent::Codex
            | BuiltInAgent::OpenCode
            | BuiltInAgent::GeminiCli
            | BuiltInAgent::Goose
            | BuiltInAgent::Devin
    )
}

/// Primary isolation environment variable label shown in Settings for `provider`.
pub const fn isolation_env_label(provider: BuiltInAgent) -> Option<&'static str> {
    match provider {
        BuiltInAgent::ClaudeCode => Some("CLAUDE_CONFIG_DIR"),
        BuiltInAgent::Codex => Some("CODEX_HOME"),
        BuiltInAgent::Antigravity | BuiltInAgent::OpenCode | BuiltInAgent::Devin => {
            Some("XDG_CONFIG_HOME")
        }
        BuiltInAgent::GeminiCli => Some("GEMINI_CLI_HOME"),
        BuiltInAgent::Goose => Some("GOOSE_PATH_ROOT"),
        BuiltInAgent::CursorAgent | BuiltInAgent::Aider | BuiltInAgent::Pi => None,
    }
}

/// Sanitizes a user-provided account id or label into a safe single path component.
/// Rejects path traversal (`..`, slashes, empty strings) and avoids colliding with `"system"`.
pub fn sanitize_account_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if (matches!(c, '-' | '_') || c.is_whitespace())
            && !out.ends_with('-')
            && !out.is_empty()
        {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(SYSTEM_ACCOUNT_ID) {
        format!("acct-{}", &uuid::Uuid::new_v4().simple().to_string()[..8])
    } else {
        trimmed
    }
}

/// Validates an existing managed account id before touching the filesystem.
fn validate_managed_id(account_id: &str) -> Result<()> {
    if account_id.is_empty()
        || account_id.eq_ignore_ascii_case(SYSTEM_ACCOUNT_ID)
        || account_id == "."
        || account_id == ".."
        || account_id.contains('/')
        || account_id.contains('\\')
        || account_id.contains("..")
    {
        return Err(MantaError::Unsupported(format!(
            "invalid managed account id: {account_id:?}"
        )));
    }
    Ok(())
}

/// Returns the isolated profile directory `<data_dir>/accounts/<provider>/<account_id>`.
pub fn managed_account_dir(
    data_dir: &Path,
    provider: BuiltInAgent,
    account_id: &str,
) -> Result<PathBuf> {
    validate_managed_id(account_id)?;
    Ok(data_dir
        .join("accounts")
        .join(provider.slug())
        .join(account_id))
}

/// Creates the private isolated directory (and `config`/`data` subdirs when XDG-based).
pub fn create_managed_account_dir(
    data_dir: &Path,
    provider: BuiltInAgent,
    account_id: &str,
) -> Result<PathBuf> {
    if !supports_multi_account(provider) {
        return Err(MantaError::Unsupported(format!(
            "{} does not support isolated multi-account directories",
            provider.display_name()
        )));
    }
    let dir = managed_account_dir(data_dir, provider, account_id)?;
    ensure_private_dir(&dir)?;
    if matches!(
        provider,
        BuiltInAgent::Antigravity | BuiltInAgent::OpenCode | BuiltInAgent::Devin
    ) {
        ensure_private_dir(&dir.join("config"))?;
        ensure_private_dir(&dir.join("data"))?;
    }
    Ok(dir)
}

/// Deletes a managed account directory. Refuses to delete `"system"` or invalid paths.
pub fn remove_managed_account_dir(
    data_dir: &Path,
    provider: BuiltInAgent,
    account_id: &str,
) -> Result<()> {
    let dir = managed_account_dir(data_dir, provider, account_id)?;
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

/// Returns the environment variable overrides needed to isolate `provider` inside `account_dir`.
/// Returns an empty `Vec` for `System` accounts or providers without directory isolation.
pub fn isolation_env_for_dir(
    provider: BuiltInAgent,
    account_dir: &Path,
) -> Vec<(String, String)> {
    let dir_str = account_dir.to_string_lossy().into_owned();
    match provider {
        BuiltInAgent::ClaudeCode => vec![("CLAUDE_CONFIG_DIR".into(), dir_str)],
        BuiltInAgent::Codex => vec![("CODEX_HOME".into(), dir_str)],
        BuiltInAgent::Antigravity | BuiltInAgent::OpenCode => {
            let cfg = account_dir.join("config").to_string_lossy().into_owned();
            let data = account_dir.join("data").to_string_lossy().into_owned();
            vec![
                ("XDG_CONFIG_HOME".into(), cfg),
                ("XDG_DATA_HOME".into(), data),
            ]
        }
        BuiltInAgent::Devin => {
            let cfg = account_dir.join("config").to_string_lossy().into_owned();
            vec![("XDG_CONFIG_HOME".into(), cfg)]
        }
        BuiltInAgent::GeminiCli => vec![("GEMINI_CLI_HOME".into(), dir_str)],
        BuiltInAgent::Goose => vec![("GOOSE_PATH_ROOT".into(), dir_str)],
        BuiltInAgent::CursorAgent | BuiltInAgent::Aider | BuiltInAgent::Pi => Vec::new(),
    }
}

/// Resolves the isolation env vars for `provider` and `account_id` (`"system"` -> empty `Vec`).
pub fn resolve_account_env(
    data_dir: &Path,
    provider: BuiltInAgent,
    account_id: &str,
) -> Vec<(String, String)> {
    if account_id == SYSTEM_ACCOUNT_ID || !supports_multi_account(provider) {
        return Vec::new();
    }
    match managed_account_dir(data_dir, provider, account_id) {
        Ok(dir) => isolation_env_for_dir(provider, &dir),
        Err(_) => Vec::new(),
    }
}

/// Returns the user's native OS home directory for `provider`'s `System` account.
pub fn system_provider_dir(provider: BuiltInAgent, user_home: Option<&Path>) -> Option<PathBuf> {
    let home = user_home?;
    match provider {
        BuiltInAgent::ClaudeCode => Some(home.join(".claude")),
        BuiltInAgent::Codex => Some(home.join(".codex")),
        BuiltInAgent::Antigravity | BuiltInAgent::GeminiCli => Some(home.join(".gemini")),
        BuiltInAgent::OpenCode => Some(home.join(".config").join("opencode")),
        BuiltInAgent::Goose => Some(home.join(".config").join("goose")),
        BuiltInAgent::Devin => Some(home.join(".config").join("devin")),
        BuiltInAgent::CursorAgent => Some(home.join(".cursor")),
        BuiltInAgent::Aider | BuiltInAgent::Pi => None,
    }
}

/// Reads the user's OS home directory from standard environment variables (`HOME` / `USERPROFILE`).
pub fn current_user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Resolves all accounts (`System` first, followed by managed accounts) for `provider`.
pub fn resolve_provider_accounts(
    provider: BuiltInAgent,
    managed: &[ManagedAccount],
    data_dir: &Path,
    user_home: Option<&Path>,
) -> Vec<ResolvedAccount> {
    let mut out = Vec::new();

    let sys_dir = system_provider_dir(provider, user_home);
    let sys_meta = read_local_account_metadata(provider, sys_dir.as_deref(), true, user_home);
    out.push(ResolvedAccount {
        id: SYSTEM_ACCOUNT_ID.to_string(),
        provider,
        label: SYSTEM_ACCOUNT_LABEL.to_string(),
        is_system: true,
        home_dir: sys_dir,
        email: sys_meta.email,
        organization: sys_meta.organization,
        plan_type: sys_meta.plan_type,
    });

    if supports_multi_account(provider) {
        for (i, acct) in managed.iter().filter(|a| a.provider == provider).enumerate() {
            let dir = managed_account_dir(data_dir, provider, &acct.id).ok();
            let meta = read_local_account_metadata(provider, dir.as_deref(), false, user_home);
            // An unnamed account shows its email, or a number until one is known.
            let label = match acct.label.trim() {
                "" => meta.email.clone().unwrap_or_else(|| numbered_account_label(i + 2)),
                named => named.to_string(),
            };
            out.push(ResolvedAccount {
                id: acct.id.clone(),
                provider,
                label,
                is_system: false,
                home_dir: dir,
                email: meta.email,
                organization: meta.organization,
                plan_type: meta.plan_type,
            });
        }
    }

    out
}

/// Reads non-secret display metadata (email, org, plan) from local CLI config files when present.
/// Never fails or panics on missing/malformed files.
pub fn read_local_account_metadata(
    provider: BuiltInAgent,
    account_dir: Option<&Path>,
    is_system: bool,
    user_home: Option<&Path>,
) -> LocalAccountMetadata {
    match provider {
        BuiltInAgent::ClaudeCode => read_claude_local_metadata(account_dir, is_system, user_home),
        BuiltInAgent::Codex => account_dir.map(read_codex_local_metadata).unwrap_or_default(),
        _ => LocalAccountMetadata::default(),
    }
}

/// Email and plan from the `id_token` claims in Codex's `auth.json`. The token is only decoded
/// for display, never verified or sent anywhere.
fn read_codex_local_metadata(account_dir: &Path) -> LocalAccountMetadata {
    let claims = std::fs::read_to_string(account_dir.join("auth.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|doc| {
            let token = doc.get("tokens")?.get("id_token")?.as_str()?.to_string();
            let payload = decode_base64url(token.split('.').nth(1)?)?;
            serde_json::from_slice::<serde_json::Value>(&payload).ok()
        });
    let Some(claims) = claims else {
        return LocalAccountMetadata::default();
    };
    let text = |v: Option<&serde_json::Value>| v.and_then(|v| v.as_str()).map(str::to_string);
    LocalAccountMetadata {
        email: text(claims.get("email")),
        organization: None,
        plan_type: text(
            claims
                .get("https://api.openai.com/auth")
                .and_then(|a| a.get("chatgpt_plan_type")),
        ),
    }
}

/// Unpadded base64url (RFC 4648 §5), as used in JWTs. `None` on any invalid character.
fn decode_base64url(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in input.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

fn read_claude_local_metadata(
    account_dir: Option<&Path>,
    is_system: bool,
    user_home: Option<&Path>,
) -> LocalAccountMetadata {
    let mut candidates = Vec::new();
    if let Some(dir) = account_dir {
        candidates.push(dir.join(".claude.json"));
    }
    if is_system && let Some(home) = user_home {
        candidates.push(home.join(".claude.json"));
    }
    for path in candidates {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(doc) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        if let Some(oauth) = doc.get("oauthAccount").and_then(|v| v.as_object()) {
            let email = oauth
                .get("emailAddress")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let organization = oauth
                .get("organizationName")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let plan_type = oauth
                .get("billingType")
                .and_then(|v| v.as_str())
                .map(humanize_billing_type);
            if email.is_some() || organization.is_some() || plan_type.is_some() {
                return LocalAccountMetadata {
                    email,
                    organization,
                    plan_type,
                };
            }
        }
    }
    LocalAccountMetadata::default()
}

fn humanize_billing_type(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "stripe_subscription" => "Pro / Max".to_string(),
        "team" | "enterprise" | "stripe_team" => "Team".to_string(),
        "" => "Account".to_string(),
        other => other.replace('_', " "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_account_id_strips_traversal_and_system_collision() {
        assert_eq!(sanitize_account_id("Work Clearer"), "work-clearer");
        assert_eq!(sanitize_account_id("../etc/passwd"), "etcpasswd");
        assert!(sanitize_account_id("system").starts_with("acct-"));
        assert!(sanitize_account_id("   ").starts_with("acct-"));
    }

    #[test]
    fn managed_account_dir_rejects_system_and_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(managed_account_dir(tmp.path(), BuiltInAgent::ClaudeCode, "system").is_err());
        assert!(managed_account_dir(tmp.path(), BuiltInAgent::ClaudeCode, "../escape").is_err());
        assert!(managed_account_dir(tmp.path(), BuiltInAgent::ClaudeCode, "a/b").is_err());
        let ok = managed_account_dir(tmp.path(), BuiltInAgent::ClaudeCode, "work").unwrap();
        assert_eq!(ok, tmp.path().join("accounts").join("claude-code").join("work"));
    }

    #[test]
    fn create_and_remove_managed_account_dir_lifecycle() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = create_managed_account_dir(tmp.path(), BuiltInAgent::OpenCode, "work").unwrap();
        assert!(dir.is_dir());
        assert!(dir.join("config").is_dir());
        assert!(dir.join("data").is_dir());

        remove_managed_account_dir(tmp.path(), BuiltInAgent::OpenCode, "work").unwrap();
        assert!(!dir.exists());

        // Refuses to remove system account.
        assert!(remove_managed_account_dir(tmp.path(), BuiltInAgent::ClaudeCode, "system").is_err());
    }

    #[test]
    fn isolation_env_maps_standard_variables() {
        let dir = Path::new("/tmp/manta-acct");
        assert_eq!(
            isolation_env_for_dir(BuiltInAgent::ClaudeCode, dir),
            vec![("CLAUDE_CONFIG_DIR".into(), "/tmp/manta-acct".into())]
        );
        assert_eq!(
            isolation_env_for_dir(BuiltInAgent::Codex, dir),
            vec![("CODEX_HOME".into(), "/tmp/manta-acct".into())]
        );
        let agy_env = isolation_env_for_dir(BuiltInAgent::Antigravity, dir);
        assert_eq!(agy_env.len(), 2);
        assert_eq!(agy_env[0].0, "XDG_CONFIG_HOME");
        assert_eq!(agy_env[1].0, "XDG_DATA_HOME");
        assert!(isolation_env_for_dir(BuiltInAgent::Aider, dir).is_empty());
    }

    #[test]
    fn resolve_account_env_is_empty_for_system() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(
            resolve_account_env(tmp.path(), BuiltInAgent::ClaudeCode, SYSTEM_ACCOUNT_ID).is_empty()
        );
        let env = resolve_account_env(tmp.path(), BuiltInAgent::ClaudeCode, "work");
        assert_eq!(env.len(), 1);
        assert_eq!(env[0].0, "CLAUDE_CONFIG_DIR");
    }

    #[test]
    fn reads_claude_local_metadata_from_isolated_or_home_json() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_json = tmp.path().join(".claude.json");
        std::fs::write(
            &claude_json,
            r#"{"oauthAccount":{"emailAddress":"dev@example.com","organizationName":"Clearer","billingType":"team"}}"#,
        )
        .unwrap();

        let meta = read_local_account_metadata(
            BuiltInAgent::ClaudeCode,
            Some(tmp.path()),
            false,
            None,
        );
        assert_eq!(meta.email.as_deref(), Some("dev@example.com"));
        assert_eq!(meta.organization.as_deref(), Some("Clearer"));
        assert_eq!(meta.plan_type.as_deref(), Some("Team"));

        // Corrupt JSON does not panic.
        std::fs::write(&claude_json, "{not-json").unwrap();
        let empty = read_local_account_metadata(
            BuiltInAgent::ClaudeCode,
            Some(tmp.path()),
            false,
            None,
        );
        assert_eq!(empty, LocalAccountMetadata::default());
    }

    #[test]
    fn unnamed_accounts_show_their_email_or_a_number() {
        let data = tempfile::tempdir().unwrap();
        let acct = |id: &str, label: &str| ManagedAccount {
            id: id.into(),
            provider: BuiltInAgent::ClaudeCode,
            label: label.into(),
            created_at_ms: 0,
        };
        let managed = [acct("a", ""), acct("b", ""), acct("c", "Work")];
        let dir = managed_account_dir(data.path(), BuiltInAgent::ClaudeCode, "a").unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"a@example.com"}}"#,
        )
        .unwrap();

        let labels: Vec<String> =
            resolve_provider_accounts(BuiltInAgent::ClaudeCode, &managed, data.path(), None)
                .into_iter()
                .map(|a| a.label)
                .collect();
        assert_eq!(labels, ["System default", "a@example.com", "Account 3", "Work"]);
    }

    #[test]
    fn reads_codex_email_and_plan_from_id_token() {
        let tmp = tempfile::tempdir().unwrap();
        // Unsigned JWT: {"email":"dev@example.com","https://api.openai.com/auth":{"chatgpt_plan_type":"plus"}}
        let token = "eyJhbGciOiJub25lIn0.eyJlbWFpbCI6ImRldkBleGFtcGxlLmNvbSIsImh0dHBzOi8vYXBpLm9wZW5haS5jb20vYXV0aCI6eyJjaGF0Z3B0X3BsYW5fdHlwZSI6InBsdXMifX0.sig";
        std::fs::write(
            tmp.path().join("auth.json"),
            format!(r#"{{"tokens":{{"id_token":"{token}"}}}}"#),
        )
        .unwrap();
        let meta = read_local_account_metadata(BuiltInAgent::Codex, Some(tmp.path()), false, None);
        assert_eq!(meta.email.as_deref(), Some("dev@example.com"));
        assert_eq!(meta.plan_type.as_deref(), Some("plus"));

        std::fs::write(tmp.path().join("auth.json"), r#"{"tokens":{"id_token":"x.!!.y"}}"#).unwrap();
        let empty = read_local_account_metadata(BuiltInAgent::Codex, Some(tmp.path()), false, None);
        assert_eq!(empty, LocalAccountMetadata::default());
    }

    #[test]
    fn antigravity_has_only_the_system_account() {
        // agy keeps its login in the OS keyring, one item per machine, so folders can't split it.
        assert!(!supports_multi_account(BuiltInAgent::Antigravity));
        let data = tempfile::tempdir().unwrap();
        let stale = [ManagedAccount {
            id: "old".into(),
            provider: BuiltInAgent::Antigravity,
            label: "Old".into(),
            created_at_ms: 0,
        }];
        let ids: Vec<String> =
            resolve_provider_accounts(BuiltInAgent::Antigravity, &stale, data.path(), None)
                .into_iter()
                .map(|a| a.id)
                .collect();
        assert_eq!(ids, [SYSTEM_ACCOUNT_ID]);
        assert!(resolve_account_env(data.path(), BuiltInAgent::Antigravity, "old").is_empty());
    }
}
