//! Cross-platform agent binary discovery, login-shell PATH enrichment, quote-aware command
//! parsing, and Windows `.cmd`/`.bat` launch wrapping.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::{MantaError, Result};

/// Ordered, deduplicated search directories for locating coding agent CLIs and their runtimes
/// (Node, Python, Bun, Cargo, Homebrew, etc.) even when launched from a minimal GUI `PATH`.
#[derive(Debug, Clone)]
pub struct AgentSearchEnv {
    pub dirs: Vec<PathBuf>,
}

impl AgentSearchEnv {
    /// Fast snapshot from current process `PATH` plus well-known OS install directories (no subshell).
    pub fn from_process_env() -> Self {
        let mut dirs = Vec::new();
        let mut seen = HashSet::new();
        for dir in current_process_path_dirs() {
            push_unique(&mut dirs, &mut seen, dir);
        }
        for dir in well_known_os_dirs() {
            if dir.is_dir() {
                push_unique(&mut dirs, &mut seen, dir);
            }
        }
        Self { dirs }
    }

    /// Full probe: starts from process `PATH`, merges Unix login-shell `PATH` (capped at 1500ms),
    /// then appends well-known OS install directories. Safe for background threads.
    pub fn probe_full() -> Self {
        let mut dirs = Vec::new();
        let mut seen = HashSet::new();
        for dir in current_process_path_dirs() {
            push_unique(&mut dirs, &mut seen, dir);
        }
        #[cfg(unix)]
        for dir in probe_unix_login_shell_path() {
            push_unique(&mut dirs, &mut seen, dir);
        }
        for dir in well_known_os_dirs() {
            if dir.is_dir() {
                push_unique(&mut dirs, &mut seen, dir);
            }
        }
        Self { dirs }
    }

    /// Resolves `name_or_path` to an executable file on the host platform.
    pub fn find_binary(&self, name_or_path: &str) -> Option<PathBuf> {
        self.find_binary_for_os(name_or_path, cfg!(windows))
    }

    /// Resolves `name_or_path` using either Windows (`PATHEXT` precedence `.exe > .cmd > .bat > .com`)
    /// or Unix (`0o111` executable bit) rules.
    pub fn find_binary_for_os(&self, name_or_path: &str, is_windows: bool) -> Option<PathBuf> {
        let trimmed = name_or_path.trim();
        if trimmed.is_empty() {
            return None;
        }
        let direct = Path::new(trimmed);
        if direct.components().count() > 1 || direct.is_absolute() {
            return resolve_in_place(direct, is_windows);
        }

        let candidates: Vec<String> = if is_windows {
            if direct.extension().is_some() {
                vec![trimmed.to_string()]
            } else {
                vec![
                    format!("{trimmed}.exe"),
                    format!("{trimmed}.cmd"),
                    format!("{trimmed}.bat"),
                    format!("{trimmed}.com"),
                    trimmed.to_string(),
                ]
            }
        } else {
            vec![trimmed.to_string()]
        };

        for dir in &self.dirs {
            for name in &candidates {
                let candidate = dir.join(name);
                if is_runnable_file(&candidate, is_windows) {
                    return Some(candidate);
                }
            }
        }
        None
    }

    /// Builds a joined `PATH` string with `extra_front` directories prepended ahead of `self.dirs`.
    pub fn build_path_env(&self, extra_front: &[PathBuf]) -> Result<String> {
        let mut dirs = Vec::new();
        let mut seen = HashSet::new();
        for dir in extra_front {
            if !dir.as_os_str().is_empty() {
                push_unique(&mut dirs, &mut seen, dir.clone());
            }
        }
        for dir in &self.dirs {
            push_unique(&mut dirs, &mut seen, dir.clone());
        }
        let joined: OsString = std::env::join_paths(dirs)
            .map_err(|e| MantaError::Unsupported(format!("cannot build PATH: {e}")))?;
        Ok(joined.to_string_lossy().into_owned())
    }
}

fn push_unique(dirs: &mut Vec<PathBuf>, seen: &mut HashSet<String>, dir: PathBuf) {
    if dir.as_os_str().is_empty() {
        return;
    }
    let key = if cfg!(windows) {
        dir.to_string_lossy().to_ascii_lowercase()
    } else {
        dir.to_string_lossy().into_owned()
    };
    if seen.insert(key) {
        dirs.push(dir);
    }
}

fn current_process_path_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for (k, v) in std::env::vars_os() {
        if k.to_string_lossy().eq_ignore_ascii_case("PATH") {
            out.extend(std::env::split_paths(&v));
        }
    }
    out
}

fn resolve_in_place(path: &Path, is_windows: bool) -> Option<PathBuf> {
    if is_runnable_file(path, is_windows) {
        return Some(path.to_path_buf());
    }
    if is_windows && path.extension().is_none() {
        for ext in ["exe", "cmd", "bat", "com"] {
            let candidate = path.with_extension(ext);
            if is_runnable_file(&candidate, true) {
                return Some(candidate);
            }
        }
    }
    None
}

fn is_runnable_file(path: &Path, is_windows: bool) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if is_windows {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(unix)]
fn probe_unix_login_shell_path() -> Vec<PathBuf> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "/bin/sh".into());
    let Ok(mut child) = Command::new(&shell)
        .args(["-lc", "printf '%s' \"$PATH\""])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };

    let deadline = Instant::now() + Duration::from_millis(1500);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Vec::new();
                }
                let mut stdout = String::new();
                if let Some(mut out) = child.stdout.take() {
                    let _ = std::io::Read::read_to_string(&mut out, &mut stdout);
                }
                if stdout.trim().is_empty() {
                    return Vec::new();
                }
                return std::env::split_paths(stdout.trim()).collect();
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Vec::new();
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Vec::new();
            }
        }
    }
}

fn well_known_os_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(unix)]
    {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            dirs.push(home.join(".local/bin"));
            dirs.push(home.join(".cargo/bin"));
            dirs.push(home.join(".bun/bin"));
            dirs.push(home.join(".volta/bin"));
            dirs.push(home.join(".opencode/bin"));
            dirs.push(home.join(".amp/bin"));
            dirs.push(home.join(".local/share/mise/shims"));
            dirs.push(home.join(".asdf/shims"));
            dirs.push(home.join(".fnm/aliases/default/bin"));
            dirs.push(home.join(".gemini/antigravity-cli/bin"));
            // Highest-version nvm Node bin directory.
            let nvm_root = home.join(".nvm/versions/node");
            if let Ok(entries) = std::fs::read_dir(&nvm_root) {
                let mut versions: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path().join("bin"))
                    .filter(|p| p.is_dir())
                    .collect();
                versions.sort();
                versions.reverse();
                dirs.extend(versions);
            }
        }
        #[cfg(target_os = "macos")]
        {
            dirs.push(PathBuf::from("/opt/homebrew/bin"));
            dirs.push(PathBuf::from("/opt/homebrew/sbin"));
            dirs.push(PathBuf::from("/usr/local/bin"));
        }
        #[cfg(target_os = "linux")]
        {
            dirs.push(PathBuf::from("/home/linuxbrew/.linuxbrew/bin"));
            dirs.push(PathBuf::from("/snap/bin"));
            dirs.push(PathBuf::from("/usr/local/bin"));
            dirs.push(PathBuf::from("/usr/bin"));
        }
    }
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
            dirs.push(appdata.join("npm"));
        }
        if let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
            dirs.push(profile.join(".local").join("bin"));
            dirs.push(profile.join(".bun").join("bin"));
            dirs.push(profile.join(".cargo").join("bin"));
            dirs.push(profile.join("scoop").join("shims"));
            dirs.push(profile.join(".opencode").join("bin"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            dirs.push(local.join("Microsoft").join("WinGet").join("Links"));
            dirs.push(local.join("Programs").join("claude"));
            dirs.push(local.join("Programs").join("cursor"));
            dirs.push(local.join("Programs").join("opencode"));
        }
    }
    dirs
}

/// Parses a user-entered command line respecting quotes and platform escaping rules.
pub fn parse_command_line(raw: &str) -> Result<Vec<String>> {
    parse_command_line_for(raw, cfg!(windows))
}

/// Parses `raw` into argv tokens using Windows (`is_windows == true`, preserving literal
/// backslashes) or POSIX (`is_windows == false`) quoting rules.
pub fn parse_command_line_for(raw: &str, is_windows: bool) -> Result<Vec<String>> {
    if is_windows {
        parse_windows_argv(raw)
    } else {
        parse_posix_argv(raw)
    }
}

fn parse_posix_argv(raw: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut has_token = false;

    for ch in raw.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            has_token = true;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                cur.push(ch);
            }
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            } else {
                cur.push(ch);
            }
            continue;
        }
        match ch {
            '\\' => {
                escaped = true;
                has_token = true;
            }
            '\'' => {
                in_single = true;
                has_token = true;
            }
            '"' => {
                in_double = true;
                has_token = true;
            }
            c if c.is_whitespace() => {
                if has_token {
                    out.push(std::mem::take(&mut cur));
                    has_token = false;
                }
            }
            c => {
                cur.push(c);
                has_token = true;
            }
        }
    }
    if escaped || in_single || in_double {
        return Err(MantaError::Unsupported(
            "unterminated quote or escape in command line".into(),
        ));
    }
    if has_token {
        out.push(cur);
    }
    Ok(out)
}

fn parse_windows_argv(raw: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_double = false;
    let mut has_token = false;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                if in_double && chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_double = !in_double;
                    has_token = true;
                }
            }
            '\\' => {
                let mut slashes = 1usize;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    slashes += 1;
                }
                if chars.peek() == Some(&'"') {
                    for _ in 0..(slashes / 2) {
                        cur.push('\\');
                    }
                    if slashes % 2 == 1 {
                        chars.next();
                        cur.push('"');
                    }
                } else {
                    for _ in 0..slashes {
                        cur.push('\\');
                    }
                }
                has_token = true;
            }
            c if !in_double && c.is_whitespace() => {
                if has_token {
                    out.push(std::mem::take(&mut cur));
                    has_token = false;
                }
            }
            c => {
                cur.push(c);
                has_token = true;
            }
        }
    }
    if in_double {
        return Err(MantaError::Unsupported(
            "unterminated quote in command line".into(),
        ));
    }
    if has_token {
        out.push(cur);
    }
    Ok(out)
}

/// Wraps a Windows `.cmd` / `.bat` shim so `CreateProcess` / `portable-pty` executes it reliably.
///
/// Single-line arguments without `cmd.exe` metacharacters use `cmd.exe /d /s /c`; multi-line
/// arguments (e.g. inline system prompts) use `powershell.exe` reading `MANTA_WIN_BIN` /
/// `MANTA_WIN_ARGS` from env so `cmd.exe` never truncates at newlines.
pub fn wrap_windows_batch_command(
    program: &str,
    args: &[String],
    env: &mut Vec<(String, String)>,
) -> (String, Vec<String>) {
    let needs_ps = args
        .iter()
        .any(|a| a.contains('\n') || a.contains('\r') || a.contains(['&', '|', '<', '>', '^', '%']));
    if needs_ps {
        env.push(("MANTA_WIN_BIN".into(), program.to_string()));
        env.push(("MANTA_WIN_ARGS".into(), args.join("\u{001f}")));
        let script = "$b=$env:MANTA_WIN_BIN; $a=if($env:MANTA_WIN_ARGS){$env:MANTA_WIN_ARGS -split \"`u{001f}\"}else{@()}; Remove-Item Env:MANTA_WIN_BIN,Env:MANTA_WIN_ARGS -ErrorAction SilentlyContinue; & $b @a";
        (
            "powershell.exe".into(),
            vec![
                "-NoLogo".into(),
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                script.into(),
            ],
        )
    } else {
        let mut cmd_args = vec!["/d".into(), "/c".into(), program.to_string()];
        cmd_args.extend(args.iter().cloned());
        ("cmd.exe".into(), cmd_args)
    }
}

/// Returns `true` when `program` refers to a Windows `.cmd` or `.bat` batch shim.
pub fn is_windows_batch_shim(program: &str) -> bool {
    let lower = program.to_ascii_lowercase();
    lower.ends_with(".cmd") || lower.ends_with(".bat")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_command_line_preserves_backslashes_and_quoted_spaces() {
        let got = parse_command_line_for(
            r#""C:\Program Files\My Agent\agent.exe" --mcp "C:\Users\Me\AppData\Roaming\manta\mcp.json" --flag a\b\c"#,
            true,
        )
        .unwrap();
        assert_eq!(
            got,
            vec![
                r"C:\Program Files\My Agent\agent.exe",
                "--mcp",
                r"C:\Users\Me\AppData\Roaming\manta\mcp.json",
                "--flag",
                r"a\b\c",
            ]
        );
    }

    #[test]
    fn posix_command_line_handles_single_double_quotes_and_rejects_unclosed() {
        let got =
            parse_command_line_for(r#"my-agent 'hello world' "a \"b\"" --path /tmp/x\ y"#, false)
                .unwrap();
        assert_eq!(
            got,
            vec!["my-agent", "hello world", "a \"b\"", "--path", "/tmp/x y"]
        );
        assert!(parse_command_line_for("my-agent \"unclosed", false).is_err());
    }

    #[test]
    fn windows_binary_lookup_prefers_exe_over_cmd() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("claude.cmd"), "@echo off\n").unwrap();
        let env = AgentSearchEnv {
            dirs: vec![dir.path().to_path_buf()],
        };
        assert_eq!(
            env.find_binary_for_os("claude", true),
            Some(dir.path().join("claude.cmd"))
        );

        std::fs::write(dir.path().join("claude.exe"), b"MZ").unwrap();
        assert_eq!(
            env.find_binary_for_os("claude", true),
            Some(dir.path().join("claude.exe"))
        );
    }

    #[test]
    fn wrap_windows_batch_command_uses_cmd_for_single_line_and_powershell_for_multiline() {
        let mut env = Vec::new();
        let (prog, args) = wrap_windows_batch_command(
            r"C:\Users\me\AppData\Roaming\npm\claude.cmd",
            &["--flag".into(), "value".into()],
            &mut env,
        );
        assert_eq!(prog, "cmd.exe");
        assert!(args.iter().any(|a| a == "/c"), "{args:?}");
        assert!(env.is_empty());

        let mut ps_env = Vec::new();
        let (prog2, args2) = wrap_windows_batch_command(
            r"C:\Users\me\AppData\Roaming\npm\codex.cmd",
            &["-c".into(), "developer_instructions=\"line1\nline2\"".into()],
            &mut ps_env,
        );
        assert_eq!(prog2, "powershell.exe");
        assert!(
            args2.iter().any(|a| a.contains("MANTA_WIN_BIN")),
            "{args2:?}"
        );
        assert!(ps_env.iter().any(|(k, _)| k == "MANTA_WIN_BIN"));
        assert!(ps_env.iter().any(|(k, _)| k == "MANTA_WIN_ARGS"));
    }
}
