//! GPUI-free Built-in MCP Server state: persisted settings, atomic `0600` token storage,
//! connection metadata projection, and client configuration snippet generators.

use crate::i18n::tr;
use crate::trf;
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use manta_core::connection::ConnectionConfig;
use manta_core::ipc::WorkspaceConnectionInfo;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Persisted MCP Server preferences (stored inside `ui.json`, never containing the secret token).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct McpSettings {
    pub enabled: bool,
    /// Connection IDs explicitly excluded from external MCP clients.
    #[serde(default)]
    pub disabled_connections: Vec<String>,
    /// In-app agent tabs may query other open, allowed connections.
    #[serde(default)]
    pub agent_cross_connection: bool,
}

impl McpSettings {
    pub fn disabled_set(&self) -> HashSet<String> {
        self.disabled_connections.iter().cloned().collect()
    }

    pub fn is_connection_enabled(&self, id: &str) -> bool {
        !self.disabled_connections.iter().any(|d| d == id)
    }

    /// Toggles `id`'s exposure. Returns `true` if `id` is now enabled, `false` if now disabled.
    pub fn toggle_connection(&mut self, id: &str) -> bool {
        let before = self.disabled_connections.len();
        self.disabled_connections.retain(|d| d != id);
        if self.disabled_connections.len() < before {
            true
        } else {
            self.disabled_connections.push(id.to_string());
            false
        }
    }
}

/// Supported external MCP client config snippet formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpClientPreset {
    ClaudeDesktop,
    Cursor,
    ClaudeCode,
    Codex,
    AntigravityCli,
    Windsurf,
    VsCode,
    GeminiCli,
    OpenCode,
    Zed,
}

/// Target shell syntax for CLI registration snippets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellFlavor {
    Posix,
    PowerShell,
}

impl McpClientPreset {
    pub const ALL: [Self; 10] = [
        Self::ClaudeDesktop,
        Self::Cursor,
        Self::ClaudeCode,
        Self::Codex,
        Self::AntigravityCli,
        Self::Windsurf,
        Self::VsCode,
        Self::GeminiCli,
        Self::OpenCode,
        Self::Zed,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::ClaudeDesktop => "Claude Desktop",
            Self::Cursor => "Cursor",
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::AntigravityCli => "Antigravity",
            Self::Windsurf => "Windsurf",
            Self::VsCode => "VS Code",
            Self::GeminiCli => "Gemini CLI",
            Self::OpenCode => "OpenCode",
            Self::Zed => "Zed",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::ClaudeDesktop => tr("Paste into claude_desktop_config.json"),
            Self::Cursor => tr("Paste into ~/.cursor/mcp.json (or .cursor/mcp.json)"),
            Self::ClaudeCode => tr("Run in your terminal to register Manta with Claude Code"),
            Self::Codex => tr("Paste into ~/.codex/config.toml"),
            Self::AntigravityCli => tr("Run in your terminal to register Manta with Antigravity (agy)"),
            Self::Windsurf => tr("Paste into ~/.codeium/windsurf/mcp_config.json"),
            Self::VsCode => tr("Paste into .vscode/mcp.json (GitHub Copilot / VS Code)"),
            Self::GeminiCli => tr("Paste into ~/.gemini/settings.json"),
            Self::OpenCode => tr("Paste into opencode.json"),
            Self::Zed => tr("Paste into Zed settings.json"),
        }
    }
}

/// Secret-free projection of a saved connection for `manta-bridge`'s workspace catalog.
pub fn workspace_connection_info(c: &ConnectionConfig) -> WorkspaceConnectionInfo {
    WorkspaceConnectionInfo {
        id: c.id.clone(),
        name: c.name.clone(),
        engine: c.engine,
        env_tag: c.env_tag,
        access_mode: c.access_mode,
        default_database: c.default_database.clone(),
        agent_query_timeout_secs: c.agent_query_timeout_secs,
    }
}

/// Path to the persisted 256-bit workspace MCP token (`<services.data_dir>/mcp_token`).
pub fn mcp_token_path(data_dir: &Path) -> PathBuf {
    data_dir.join("mcp_token")
}

fn is_valid_token(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

fn write_token_atomic(path: &Path, token: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        ensure_private_dir(dir)
            .map_err(|e| trf!("cannot create {path}: {err}", path = dir.display(), err = e))?;
    }
    let tmp = path.with_file_name(format!("mcp_token.{}.tmp", uuid::Uuid::new_v4()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&tmp)
        .map_err(|e| trf!("cannot create {path}: {err}", path = tmp.display(), err = e))?;
    if let Err(e) = file
        .write_all(token.as_bytes())
        .and_then(|_| file.sync_all())
    {
        let _ = std::fs::remove_file(&tmp);
        return Err(trf!("cannot write {path}: {err}", path = tmp.display(), err = e));
    }
    drop(file);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(trf!("cannot persist {path}: {err}", path = path.display(), err = e));
    }
    Ok(())
}

/// Loads an existing valid workspace MCP token from `data_dir/mcp_token`, or atomically creates
/// a fresh 256-bit `0600` token if missing or invalid.
pub fn load_or_create_mcp_token(data_dir: &Path) -> Result<String, String> {
    let path = mcp_token_path(data_dir);
    if let Ok(raw) = std::fs::read_to_string(&path) {
        let trimmed = raw.trim();
        if is_valid_token(trimmed) {
            return Ok(trimmed.to_string());
        }
    }
    regenerate_mcp_token(data_dir)
}

/// Atomically replaces `data_dir/mcp_token` with a freshly generated 256-bit token.
pub fn regenerate_mcp_token(data_dir: &Path) -> Result<String, String> {
    let token = manta_bridge::generate_token();
    let path = mcp_token_path(data_dir);
    write_token_atomic(&path, &token)?;
    Ok(token)
}

fn posix_shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b':'))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn toml_basic_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn powershell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'\\' | b'-' | b'_' | b'.' | b':')
        })
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "''"))
}

fn quote_for_shell(s: &str, shell: ShellFlavor) -> String {
    match shell {
        ShellFlavor::Posix => posix_shell_quote(s),
        ShellFlavor::PowerShell => powershell_quote(s),
    }
}

/// Generates a copy-ready MCP client configuration snippet for the host platform. Always injects
/// `MANTA_TOKEN` via environment variables (never on command-line arguments).
pub fn client_snippet(preset: McpClientPreset, cli_path: &Path, token: &str) -> String {
    let shell = if cfg!(windows) {
        ShellFlavor::PowerShell
    } else {
        ShellFlavor::Posix
    };
    client_snippet_for_shell(preset, cli_path, token, shell)
}

/// Generates a copy-ready MCP client configuration snippet using `shell` quoting for CLI commands.
pub fn client_snippet_for_shell(
    preset: McpClientPreset,
    cli_path: &Path,
    token: &str,
    shell: ShellFlavor,
) -> String {
    let cli = cli_path.to_string_lossy();
    match preset {
        McpClientPreset::ClaudeDesktop
        | McpClientPreset::Cursor
        | McpClientPreset::Windsurf
        | McpClientPreset::GeminiCli => {
            let doc = json!({
                "mcpServers": {
                    "manta": {
                        "command": cli.as_ref(),
                        "args": ["mcp"],
                        "env": {
                            "MANTA_TOKEN": token,
                        }
                    }
                }
            });
            serde_json::to_string_pretty(&doc).unwrap_or_default()
        }
        McpClientPreset::VsCode => {
            let doc = json!({
                "servers": {
                    "manta": {
                        "type": "stdio",
                        "command": cli.as_ref(),
                        "args": ["mcp"],
                        "env": {
                            "MANTA_TOKEN": token,
                        }
                    }
                }
            });
            serde_json::to_string_pretty(&doc).unwrap_or_default()
        }
        McpClientPreset::OpenCode => {
            let doc = json!({
                "mcp": {
                    "manta": {
                        "type": "local",
                        "command": [cli.as_ref(), "mcp"],
                        "environment": {
                            "MANTA_TOKEN": token,
                        }
                    }
                }
            });
            serde_json::to_string_pretty(&doc).unwrap_or_default()
        }
        McpClientPreset::Zed => {
            let doc = json!({
                "context_servers": {
                    "manta": {
                        "command": {
                            "path": cli.as_ref(),
                            "args": ["mcp"],
                            "env": {
                                "MANTA_TOKEN": token,
                            }
                        }
                    }
                }
            });
            serde_json::to_string_pretty(&doc).unwrap_or_default()
        }
        McpClientPreset::ClaudeCode => {
            format!(
                "claude mcp add manta -e MANTA_TOKEN={} -- {} mcp",
                quote_for_shell(token, shell),
                quote_for_shell(&cli, shell),
            )
        }
        McpClientPreset::AntigravityCli => {
            format!(
                "agy mcp add --env MANTA_TOKEN={} manta -- {} mcp",
                quote_for_shell(token, shell),
                quote_for_shell(&cli, shell),
            )
        }
        McpClientPreset::Codex => {
            format!(
                "[mcp_servers.manta]\ncommand = {}\nargs = [\"mcp\"]\n\n[mcp_servers.manta.env]\nMANTA_TOKEN = {}",
                toml_basic_string(&cli),
                toml_basic_string(token),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_settings_agent_cross_defaults_off_and_round_trips() {
        let s: McpSettings = serde_json::from_str("{\"enabled\":true}").unwrap();
        assert!(!s.agent_cross_connection);
        let on = McpSettings {
            agent_cross_connection: true,
            ..s
        };
        let back: McpSettings = serde_json::from_str(&serde_json::to_string(&on).unwrap()).unwrap();
        assert_eq!(back, on);
    }

    #[test]
    fn token_is_persisted_with_0600_and_regenerated_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let t1 = load_or_create_mcp_token(dir.path()).unwrap();
        assert_eq!(t1.len(), 64);
        assert!(t1.chars().all(|c| c.is_ascii_hexdigit()));

        let path = mcp_token_path(dir.path());
        assert_eq!(path, dir.path().join("mcp_token"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "token file must be 0600, got {mode:o}");
        }

        // Subsequent load returns the exact same token.
        let t1_again = load_or_create_mcp_token(dir.path()).unwrap();
        assert_eq!(t1_again, t1);

        // Regenerate replaces with a brand-new token.
        let t2 = regenerate_mcp_token(dir.path()).unwrap();
        assert_eq!(t2.len(), 64);
        assert_ne!(t2, t1);
        assert_eq!(load_or_create_mcp_token(dir.path()).unwrap(), t2);
    }

    #[test]
    fn client_snippets_pass_token_via_env_and_quote_paths_with_spaces() {
        let cli = Path::new("/Applications/Manta App.app/Contents/MacOS/manta");
        let tok = "a".repeat(64);

        for preset in [McpClientPreset::ClaudeDesktop, McpClientPreset::Cursor] {
            let s = client_snippet(preset, cli, &tok);
            let v: serde_json::Value = serde_json::from_str(&s).unwrap();
            assert_eq!(v["mcpServers"]["manta"]["command"], cli.to_str().unwrap());
            assert_eq!(v["mcpServers"]["manta"]["args"], json!(["mcp"]));
            assert_eq!(v["mcpServers"]["manta"]["env"]["MANTA_TOKEN"], tok);
            assert!(!s.contains("--token"));
        }

        let cc = client_snippet(McpClientPreset::ClaudeCode, cli, &tok);
        assert!(cc.contains("-e MANTA_TOKEN="));
        assert!(cc.contains("'/Applications/Manta App.app/Contents/MacOS/manta' mcp"), "{cc}");
        assert!(!cc.contains("--token"));

        let codex = client_snippet(McpClientPreset::Codex, cli, &tok);
        assert!(codex.contains("[mcp_servers.manta]"), "{codex}");
        assert!(codex.contains("[mcp_servers.manta.env]"), "{codex}");
        assert!(codex.contains(&format!("MANTA_TOKEN = \"{tok}\"")), "{codex}");
        assert!(!codex.contains("--token"));
    }

    #[test]
    fn all_ten_presets_emit_valid_formats_and_never_leak_token_on_cli_argv() {
        assert_eq!(McpClientPreset::ALL.len(), 10);
        let cli = Path::new("/opt/manta/manta");
        let tok = "b".repeat(64);

        for preset in [
            McpClientPreset::ClaudeDesktop,
            McpClientPreset::Cursor,
            McpClientPreset::Windsurf,
            McpClientPreset::GeminiCli,
        ] {
            let s = client_snippet_for_shell(preset, cli, &tok, ShellFlavor::Posix);
            let v: serde_json::Value = serde_json::from_str(&s).unwrap();
            assert_eq!(v["mcpServers"]["manta"]["command"], "/opt/manta/manta");
            assert_eq!(v["mcpServers"]["manta"]["env"]["MANTA_TOKEN"], tok);
        }

        let vs: serde_json::Value = serde_json::from_str(&client_snippet_for_shell(
            McpClientPreset::VsCode,
            cli,
            &tok,
            ShellFlavor::Posix,
        ))
        .unwrap();
        assert_eq!(vs["servers"]["manta"]["type"], "stdio");
        assert_eq!(vs["servers"]["manta"]["env"]["MANTA_TOKEN"], tok);

        let oc: serde_json::Value = serde_json::from_str(&client_snippet_for_shell(
            McpClientPreset::OpenCode,
            cli,
            &tok,
            ShellFlavor::Posix,
        ))
        .unwrap();
        assert_eq!(oc["mcp"]["manta"]["type"], "local");
        assert_eq!(oc["mcp"]["manta"]["environment"]["MANTA_TOKEN"], tok);

        let zed: serde_json::Value = serde_json::from_str(&client_snippet_for_shell(
            McpClientPreset::Zed,
            cli,
            &tok,
            ShellFlavor::Posix,
        ))
        .unwrap();
        assert_eq!(zed["context_servers"]["manta"]["command"]["path"], "/opt/manta/manta");

        let agy = client_snippet_for_shell(
            McpClientPreset::AntigravityCli,
            cli,
            &tok,
            ShellFlavor::Posix,
        );
        let env_pos = agy.find("--env MANTA_TOKEN=").unwrap();
        let name_pos = agy.find(" manta -- ").unwrap();
        assert!(env_pos < name_pos, "agy requires --env before <name>: {agy}");

        let win_cli = Path::new(r"C:\Program Files\Manta\manta.exe");
        let ps_claude = client_snippet_for_shell(
            McpClientPreset::ClaudeCode,
            win_cli,
            &tok,
            ShellFlavor::PowerShell,
        );
        assert!(
            ps_claude.contains(r"'C:\Program Files\Manta\manta.exe' mcp"),
            "{ps_claude}"
        );
        assert!(!ps_claude.contains(r"'\''"));

        let ps_agy = client_snippet_for_shell(
            McpClientPreset::AntigravityCli,
            win_cli,
            &tok,
            ShellFlavor::PowerShell,
        );
        assert!(
            ps_agy.contains(r"'C:\Program Files\Manta\manta.exe' mcp"),
            "{ps_agy}"
        );
    }
}
