//! Background sign-in for agent CLIs that can log in without a terminal (Claude Code, Codex).
//! The CLI runs hidden against the account's folder and waits for the browser to call it back
//! on localhost; the sign-in link is captured so Manta can open it and offer to copy it.

use crate::i18n::{mark, tr};
use crate::trf;
use manta_core::agent::BuiltInAgent;
use manta_core::agent_account::isolation_env_label;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// File name of the script set as `BROWSER`; it writes the link to `<helper>.link` instead of
/// opening a browser.
pub const BROWSER_HELPER: &str = ".manta-sign-in-browser";
pub const LOGIN_CANCELLED: &str = mark("Sign-in was cancelled.");
/// Time to finish signing in in the browser.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
const POLL: Duration = Duration::from_millis(250);
const CODEX_URL_MARKER: &str = "navigate to this url to authenticate:";

/// How to run one provider's sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, PathBuf)>,
    /// Where the `BROWSER` helper leaves the link (Claude on Unix); `None` reads it from stderr.
    pub link_file: Option<PathBuf>,
}

/// The background sign-in for `provider` using CLI `bin` and account folder `dir`; `None` when
/// the provider has no sign-in that runs without a terminal.
pub fn login_command(provider: BuiltInAgent, bin: &Path, dir: &Path) -> Option<LoginCommand> {
    let home_var = isolation_env_label(provider)?.to_string();
    let mut env = vec![(home_var, dir.to_path_buf())];
    let (args, link_file) = match provider {
        BuiltInAgent::ClaudeCode => {
            // Claude only hands its localhost link to BROWSER; the link it prints is for pasting
            // a code. The helper is a shell script, so Windows lets Claude open the browser.
            let helper = cfg!(unix).then(|| dir.join(BROWSER_HELPER));
            if let Some(helper) = &helper {
                env.push(("BROWSER".into(), helper.clone()));
            }
            (vec!["auth", "login", "--claudeai"], helper)
        }
        BuiltInAgent::Codex => (vec!["login"], None),
        _ => return None,
    };
    Some(LoginCommand {
        program: bin.to_path_buf(),
        args: args.into_iter().map(String::from).collect(),
        env,
        link_file,
    })
}

/// The sign-in link Codex prints after "navigate to this URL to authenticate:", once the line is
/// complete and only for auth.openai.com.
pub fn parse_codex_login_url(output: &str) -> Option<String> {
    let lower = output.to_lowercase();
    let after = &output[lower.find(CODEX_URL_MARKER)? + CODEX_URL_MARKER.len()..];
    let start = after.find("https://")?;
    let rest = &after[start..];
    // Wait for the whitespace after it so a half-written link is never offered.
    let end = rest.find(char::is_whitespace)?;
    let link = url::Url::parse(&rest[..end]).ok()?;
    (link.host_str() == Some("auth.openai.com")).then(|| link.to_string())
}

/// A Claude sign-in link: https on claude.com / claude.ai, calling back to this machine.
pub fn is_claude_local_sign_in_link(link: &str) -> bool {
    let Ok(url) = url::Url::parse(link) else {
        return false;
    };
    let redirect = url
        .query_pairs()
        .find(|(k, _)| k == "redirect_uri")
        .and_then(|(_, v)| url::Url::parse(&v).ok());
    url.scheme() == "https"
        && matches!(url.host_str(), Some("claude.com" | "claude.ai"))
        && redirect.is_some_and(|r| {
            r.scheme() == "http" && matches!(r.host_str(), Some("localhost" | "127.0.0.1"))
        })
}

/// What Settings shows for a sign-in in progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginView {
    pub provider: BuiltInAgent,
    pub account_id: String,
    /// A new account, listed only once the sign-in succeeds.
    pub is_new: bool,
    pub link: Option<String>,
}

#[derive(Default)]
struct Shared {
    link: Mutex<Option<String>>,
    outcome: Mutex<Option<Result<(), String>>>,
    cancelled: AtomicBool,
}

/// A sign-in running on its own thread. Poll [`Self::link`] and [`Self::outcome`].
#[derive(Clone)]
pub struct LoginRun {
    shared: Arc<Shared>,
    /// The CLI was kept from opening a browser, so Manta opens the link itself.
    opens_link: bool,
}

impl LoginRun {
    /// Starts the CLI. Fails only if it cannot be started.
    pub fn start(cmd: LoginCommand) -> std::io::Result<Self> {
        if let Some(helper) = &cmd.link_file {
            write_browser_helper(helper)?;
        }
        let mut child = Command::new(&cmd.program)
            .args(&cmd.args)
            .envs(cmd.env.iter().map(|(k, v)| (k, v)))
            // Kept open: the CLI may wait on it for a pasted code.
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .inspect_err(|_| remove_helper(cmd.link_file.as_deref()))?;
        let shared = Arc::new(Shared::default());
        let opens_link = cmd.link_file.is_some();

        if let Some(mut stderr) = child.stderr.take() {
            let shared = shared.clone();
            std::thread::spawn(move || {
                let (mut text, mut buf) = (String::new(), [0u8; 1024]);
                while let Ok(n) = stderr.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    text.push_str(&String::from_utf8_lossy(&buf[..n]));
                    let mut link = shared.link.lock().unwrap();
                    if link.is_none() {
                        *link = parse_codex_login_url(&text);
                    }
                }
            });
        }

        let watch = shared.clone();
        std::thread::spawn(move || {
            let started = Instant::now();
            let outcome = loop {
                if let Some(file) = &cmd.link_file {
                    let path = link_path(file);
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        let _ = std::fs::remove_file(&path);
                        if is_claude_local_sign_in_link(text.trim()) {
                            *watch.link.lock().unwrap() = Some(text.trim().to_string());
                        }
                    }
                }
                match child.try_wait() {
                    Ok(Some(status)) if status.success() => break Ok(()),
                    Ok(Some(status)) => break Err(trf!("Sign-in did not finish ({status}).", status = status)),
                    Ok(None) => {}
                    Err(err) => break Err(trf!("Sign-in failed: {err}", err = err)),
                }
                let timed_out = started.elapsed() > LOGIN_TIMEOUT;
                if watch.cancelled.load(Ordering::SeqCst) || timed_out {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(if timed_out {
                        tr("Sign-in timed out.").to_string()
                    } else {
                        tr(LOGIN_CANCELLED).to_string()
                    });
                }
                std::thread::sleep(POLL);
            };
            remove_helper(cmd.link_file.as_deref());
            *watch.outcome.lock().unwrap() = Some(outcome);
        });
        Ok(Self { shared, opens_link })
    }

    /// Whether Manta must open the link: the CLI was kept from opening a browser itself.
    pub fn opens_link(&self) -> bool {
        self.opens_link
    }

    /// The sign-in link, once the CLI has produced it.
    pub fn link(&self) -> Option<String> {
        self.shared.link.lock().unwrap().clone()
    }

    /// `Some` once the CLI has exited, been cancelled or timed out.
    pub fn outcome(&self) -> Option<Result<(), String>> {
        self.shared.outcome.lock().unwrap().clone()
    }

    pub fn cancel(&self) {
        self.shared.cancelled.store(true, Ordering::SeqCst);
    }

    /// Whether `other` is a handle to this same sign-in.
    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }
}

fn link_path(helper: &Path) -> PathBuf {
    let mut p = helper.as_os_str().to_owned();
    p.push(".link");
    PathBuf::from(p)
}

fn write_browser_helper(helper: &Path) -> std::io::Result<()> {
    if let Some(dir) = helper.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Written to a temp name and renamed, so the link file is never read half-written.
    std::fs::write(
        helper,
        "#!/bin/sh\nprintf '%s' \"$1\" > \"$0.tmp\" && mv \"$0.tmp\" \"$0.link\"\n",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(helper, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn remove_helper(helper: Option<&Path>) {
    if let Some(helper) = helper {
        let _ = std::fs::remove_file(helper);
        let _ = std::fs::remove_file(link_path(helper));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn codex_url_needs_the_marker_and_a_complete_line() {
        let out = "Starting local login server on http://localhost:1455.\n\
            If your browser did not open, navigate to this URL to authenticate:\n\n\
            https://auth.openai.com/oauth/authorize?response_type=code&state=abc\n";
        assert_eq!(
            parse_codex_login_url(out).as_deref(),
            Some("https://auth.openai.com/oauth/authorize?response_type=code&state=abc")
        );
        // A link still being written, or any link before the marker, is not offered.
        assert_eq!(
            parse_codex_login_url("navigate to this URL to authenticate:\nhttps://auth.openai.com/oau"),
            None
        );
        assert_eq!(parse_codex_login_url("See https://auth.openai.com/docs \n"), None);
        assert_eq!(
            parse_codex_login_url("navigate to this URL to authenticate:\nhttps://evil.example/x \n"),
            None
        );
    }

    #[test]
    fn claude_link_must_call_back_to_this_machine() {
        assert!(is_claude_local_sign_in_link(
            "https://claude.com/cai/oauth/authorize?code=true&redirect_uri=http%3A%2F%2Flocalhost%3A46665%2Fcallback"
        ));
        assert!(!is_claude_local_sign_in_link(
            "https://claude.ai/oauth/authorize?redirect_uri=https%3A%2F%2Fexample.com%2Fcallback"
        ));
        assert!(!is_claude_local_sign_in_link(
            "https://example.com/oauth/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A1%2Fcallback"
        ));
    }

    #[test]
    fn login_commands_point_the_cli_at_the_account_folder() {
        let dir = Path::new("/data/accounts/claude/a");
        let claude = login_command(BuiltInAgent::ClaudeCode, Path::new("/bin/claude"), dir).unwrap();
        assert_eq!(claude.args, ["auth", "login", "--claudeai"]);
        assert!(claude.env.contains(&("CLAUDE_CONFIG_DIR".into(), dir.into())));

        let codex = login_command(BuiltInAgent::Codex, Path::new("/bin/codex"), dir).unwrap();
        assert_eq!(codex.args, ["login"]);
        assert!(codex.env.contains(&("CODEX_HOME".into(), dir.into())));
        assert!(codex.link_file.is_none());

        assert!(login_command(BuiltInAgent::GeminiCli, Path::new("/bin/gemini"), dir).is_none());
    }

    fn wait_outcome(run: &LoginRun) -> Result<(), String> {
        let start = Instant::now();
        loop {
            if let Some(outcome) = run.outcome() {
                return outcome;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "login never finished");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    #[test]
    fn captures_the_link_handed_to_browser_and_reports_success() {
        let dir = tempfile::tempdir().unwrap();
        let link = "https://claude.ai/oauth/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A9%2Fcallback";
        let helper = dir.path().join(BROWSER_HELPER);
        let run = LoginRun::start(LoginCommand {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), format!("\"$BROWSER\" '{link}'; sleep 0.4")],
            env: vec![("BROWSER".into(), helper.clone())],
            link_file: Some(helper),
        })
        .unwrap();
        assert!(run.opens_link(), "BROWSER was captured, so Manta opens the link");
        assert_eq!(wait_outcome(&run), Ok(()));
        assert_eq!(run.link().as_deref(), Some(link));
        assert!(!dir.path().join(BROWSER_HELPER).exists(), "helper removed afterwards");
    }

    #[cfg(unix)]
    #[test]
    fn cancel_stops_the_cli_and_failure_is_reported() {
        let run = LoginRun::start(LoginCommand {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "sleep 30".into()],
            env: vec![],
            link_file: None,
        })
        .unwrap();
        assert!(!run.opens_link(), "a CLI that opens its own browser is not doubled");
        run.cancel();
        assert_eq!(wait_outcome(&run), Err(LOGIN_CANCELLED.to_string()));

        let failed = LoginRun::start(LoginCommand {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "exit 3".into()],
            env: vec![],
            link_file: None,
        })
        .unwrap();
        assert!(wait_outcome(&failed).is_err());
    }
}
