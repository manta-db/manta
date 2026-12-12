//! SSH local-port-forward tunnels (built on `russh`, with password, private key,
//! SSH agent, and single-hop jump host support) and custom local tunnel commands.
//!
//! Host-key verification is mandatory for every SSH hop: a server key is accepted
//! only when it matches an entry in one of the configured known_hosts files
//! (read-only, e.g. `~/.ssh/known_hosts`) or in Manta's own trust store. Unknown
//! and mismatching keys surface as typed errors carrying the SHA256 fingerprint so
//! the UI can ask the user to trust the host via
//! [`SshTunnelManager::trust_host_key`]. Manta never writes to `~/.ssh`.
//!
//! known_hosts parsing is delegated to `russh::keys::known_hosts`: plain,
//! `[host]:port` and hashed (`|1|`) entries are supported; `@cert-authority` /
//! `@revoked` markers and wildcard patterns are not, and lines that fail to
//! parse are skipped (which can only turn a match into "unknown", never into
//! an accept).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use manta_core::connection::{
    ConnectionConfig, ResolvedSecrets, Socks5ProxyConfig, SshAuthMethod, SshConfig,
    TunnelCommandConfig,
};
use manta_core::error::{MantaError, Result};
use russh::Disconnect;
use russh::client::{self, Handle, Handler};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::known_hosts::{known_host_keys_path, learn_known_hosts_path};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::task::JoinSet;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const COMMAND_POLL_INTERVAL: Duration = Duration::from_millis(50);
const COMMAND_PROBE_TIMEOUT: Duration = Duration::from_millis(200);
const MAX_STDERR_BYTES: usize = 4096;

/// Opens SSH tunnels (direct or via a jump host) and custom tunnel commands,
/// verifying SSH server host keys against known_hosts files and a Manta-owned trust store.
#[derive(Debug, Clone)]
pub struct SshTunnelManager {
    known_hosts_files: Vec<PathBuf>,
    trust_store: PathBuf,
    agent_socket: Option<PathBuf>,
}

impl SshTunnelManager {
    /// `known_hosts_files` are only ever read; `trust_store` is the single
    /// file [`Self::trust_host_key`] appends to (it is also consulted on open).
    pub fn new(known_hosts_files: Vec<PathBuf>, trust_store: PathBuf) -> Self {
        Self {
            known_hosts_files,
            trust_store,
            agent_socket: None,
        }
    }

    /// Overrides the SSH agent Unix socket path instead of reading `SSH_AUTH_SOCK`.
    pub fn with_agent_socket(mut self, path: impl Into<PathBuf>) -> Self {
        self.agent_socket = Some(path.into());
        self
    }

    /// Reads `~/.ssh/known_hosts` (when present) and trusts into `<data_dir>/known_hosts`.
    pub fn with_default_paths(data_dir: &Path) -> Self {
        let user = dirs::home_dir()
            .map(|h| h.join(".ssh").join("known_hosts"))
            .filter(|p| p.exists());
        Self::new(user.into_iter().collect(), data_dir.join("known_hosts"))
    }

    /// Records `public_key_openssh` (e.g. `ssh-ed25519 AAAA...`) as the key for
    /// `host:port` in the trust store. Creates the parent dir; file mode 0600 on unix.
    pub fn trust_host_key(&self, host: &str, port: u16, public_key_openssh: &str) -> Result<()> {
        let key = PublicKey::from_openssh(public_key_openssh.trim())
            .map_err(|e| MantaError::Connection(format!("invalid SSH public key: {e}")))?;
        if let Some(parent) = self.trust_store.parent() {
            std::fs::create_dir_all(parent)?;
        }
        create_private_file(&self.trust_store)?;
        learn_known_hosts_path(host, port, &key, &self.trust_store)
            .map_err(|e| MantaError::Connection(format!("cannot record SSH host key: {e}")))
    }

    /// Opens whichever tunnel `cfg` configures (`ssh` or `tunnel_command`), or `None` for a
    /// direct connection. Rejects configs that specify both at once.
    pub async fn open_for_connection(
        &self,
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        remote_host: &str,
        remote_port: u16,
    ) -> Result<Option<ActiveTunnel>> {
        match (&cfg.ssh, &cfg.tunnel_command, &cfg.socks5_proxy) {
            (Some(_), Some(_), _) | (Some(_), _, Some(_)) | (_, Some(_), Some(_)) => {
                Err(MantaError::Connection(
                    "connection can enable only one tunnel mode (SSH, custom command, or SOCKS5)"
                        .into(),
                ))
            }
            (Some(ssh_cfg), None, None) => self
                .open(ssh_cfg, secrets, remote_host, remote_port)
                .await
                .map(|t| Some(ActiveTunnel::Ssh(t))),
            (None, Some(cmd_cfg), None) => open_command_tunnel(cmd_cfg, remote_host, remote_port)
                .await
                .map(|t| Some(ActiveTunnel::Command(t))),
            (None, None, Some(proxy_cfg)) => {
                open_socks5_tunnel(proxy_cfg, secrets.ssh_password.as_deref(), remote_host, remote_port)
                    .await
                    .map(|t| Some(ActiveTunnel::Socks5(t)))
            }
            (None, None, None) => Ok(None),
        }
    }

    /// Connects, verifies the host key (on both hops when a jump host is configured),
    /// authenticates and starts a loopback listener forwarding to `remote_host:remote_port`.
    async fn connect_authenticated_session(
        &self,
        cfg: &SshConfig,
        secrets: &ResolvedSecrets,
    ) -> Result<(
        Handle<HostKeyVerifier>,
        oneshot::Receiver<()>,
        Option<(Arc<Handle<HostKeyVerifier>>, oneshot::Receiver<()>)>,
    )> {
        let mut files = self.known_hosts_files.clone();
        files.push(self.trust_store.clone());

        let (mut session, session_closed, jump_state) = if let Some(jump) = &cfg.jump_host {
            let (mut jump_session, jump_closed) =
                connect_direct(&jump.host, jump.port, files.clone()).await?;
            let jump_hop = HopAuth {
                username: &jump.username,
                method: jump.auth_method(),
                private_key_path: jump.private_key_path.as_deref(),
                password: secrets.jump_ssh_password.as_deref(),
                passphrase: secrets.jump_ssh_passphrase.as_deref(),
                agent_socket: self.agent_socket.as_deref(),
            };
            if let Err(err) = authenticate_hop(&mut jump_session, &jump_hop).await {
                let _ = jump_session
                    .disconnect(Disconnect::ByApplication, "jump auth failed", "en")
                    .await;
                return Err(err);
            }

            let channel = match tokio::time::timeout(
                CONNECT_TIMEOUT,
                jump_session.channel_open_direct_tcpip(&cfg.host, cfg.port.into(), "127.0.0.1", 0),
            )
            .await
            {
                Ok(Ok(ch)) => ch,
                Ok(Err(e)) => {
                    let _ = jump_session
                        .disconnect(Disconnect::ByApplication, "jump forward failed", "en")
                        .await;
                    return Err(MantaError::Connection(format!(
                        "SSH jump host {}:{} could not reach {}:{}: {e}",
                        jump.host, jump.port, cfg.host, cfg.port
                    )));
                }
                Err(_) => {
                    let _ = jump_session
                        .disconnect(Disconnect::ByApplication, "jump forward timed out", "en")
                        .await;
                    return Err(MantaError::Connection(format!(
                        "SSH jump channel to {}:{} timed out",
                        cfg.host, cfg.port
                    )));
                }
            };

            let (alive, target_closed) = oneshot::channel();
            let target_handler = HostKeyVerifier {
                host: cfg.host.clone(),
                port: cfg.port,
                files,
                _alive: alive,
            };
            let target_session = match tokio::time::timeout(
                CONNECT_TIMEOUT,
                client::connect_stream(ssh_client_config(), channel.into_stream(), target_handler),
            )
            .await
            {
                Ok(Ok(s)) => s,
                Ok(Err(e)) => {
                    let _ = jump_session
                        .disconnect(Disconnect::ByApplication, "target connect failed", "en")
                        .await;
                    return Err(e.into_manta_hop(&cfg.host, cfg.port));
                }
                Err(_) => {
                    let _ = jump_session
                        .disconnect(Disconnect::ByApplication, "target connect timed out", "en")
                        .await;
                    return Err(MantaError::Connection(format!(
                        "SSH connect to {}:{} via jump host timed out",
                        cfg.host, cfg.port
                    )));
                }
            };
            (
                target_session,
                target_closed,
                Some((Arc::new(jump_session), jump_closed)),
            )
        } else {
            let (session, session_closed) = connect_direct(&cfg.host, cfg.port, files).await?;
            (session, session_closed, None)
        };

        let target_hop = HopAuth {
            username: &cfg.username,
            method: cfg.auth_method(),
            private_key_path: cfg.private_key_path.as_deref(),
            password: secrets.ssh_password.as_deref(),
            passphrase: secrets.ssh_passphrase.as_deref(),
            agent_socket: self.agent_socket.as_deref(),
        };
        if let Err(err) = authenticate_hop(&mut session, &target_hop).await {
            let _ = session
                .disconnect(Disconnect::ByApplication, "auth failed", "en")
                .await;
            if let Some((jump_handle, _)) = jump_state {
                let _ = jump_handle
                    .disconnect(Disconnect::ByApplication, "target auth failed", "en")
                    .await;
            }
            return Err(err);
        }
        Ok((session, session_closed, jump_state))
    }

    /// Downloads `remote_path` over SSH exec (`cat -- <path>`) into `local_path`.
    pub async fn download_file(
        &self,
        cfg: &SshConfig,
        secrets: &ResolvedSecrets,
        remote_path: &str,
        local_path: &Path,
    ) -> Result<()> {
        let (session, _closed, jump_state) = self.connect_authenticated_session(cfg, secrets).await?;
        let res = async {
            let mut channel = session
                .channel_open_session()
                .await
                .map_err(|e| MantaError::Connection(format!("SSH open session failed: {e}")))?;
            let cmd = format!("cat -- {}", shell_single_quote(remote_path));
            channel
                .exec(true, cmd.as_bytes())
                .await
                .map_err(|e| MantaError::Connection(format!("SSH exec failed: {e}")))?;

            let mut file = tokio::fs::File::create(local_path)
                .await
                .map_err(|e| MantaError::Connection(format!("create local temp file: {e}")))?;
            let mut stderr = Vec::new();
            let mut exit_status: Option<u32> = None;

            while let Some(msg) = channel.wait().await {
                match msg {
                    russh::ChannelMsg::Data { data } => {
                        file.write_all(&data).await.map_err(|e| {
                            MantaError::Connection(format!("write local temp file: {e}"))
                        })?;
                    }
                    russh::ChannelMsg::ExtendedData { data, ext: 1 } => {
                        if stderr.len() < MAX_STDERR_BYTES {
                            stderr.extend_from_slice(&data);
                        }
                    }
                    russh::ChannelMsg::ExitStatus { exit_status: code } => {
                        exit_status = Some(code);
                    }
                    _ => {}
                }
            }
            file.flush()
                .await
                .map_err(|e| MantaError::Connection(format!("flush local temp file: {e}")))?;

            if exit_status.unwrap_or(1) != 0 {
                let err_text = String::from_utf8_lossy(&stderr).trim().to_string();
                return Err(MantaError::Connection(format!(
                    "SSH download of `{remote_path}` failed (exit {}){}",
                    exit_status.unwrap_or(1),
                    if err_text.is_empty() {
                        String::new()
                    } else {
                        format!(": {err_text}")
                    }
                )));
            }
            Ok(())
        }
        .await;

        let _ = session
            .disconnect(Disconnect::ByApplication, "done", "en")
            .await;
        if let Some((jump_handle, _)) = jump_state {
            let _ = jump_handle
                .disconnect(Disconnect::ByApplication, "done", "en")
                .await;
        }
        res
    }

    /// Atomically uploads `local_path` to `remote_path` over SSH exec (`cat > tmp && mv tmp dst`).
    pub async fn upload_file(
        &self,
        cfg: &SshConfig,
        secrets: &ResolvedSecrets,
        local_path: &Path,
        remote_path: &str,
    ) -> Result<()> {
        let (session, _closed, jump_state) = self.connect_authenticated_session(cfg, secrets).await?;
        let res = async {
            let mut channel = session
                .channel_open_session()
                .await
                .map_err(|e| MantaError::Connection(format!("SSH open session failed: {e}")))?;
            let remote_tmp = format!("{remote_path}.manta-tmp-{}", uuid::Uuid::new_v4());
            let q_tmp = shell_single_quote(&remote_tmp);
            let q_dst = shell_single_quote(remote_path);
            let cmd = format!("cat > {q_tmp} && mv -f {q_tmp} {q_dst}");
            channel
                .exec(true, cmd.as_bytes())
                .await
                .map_err(|e| MantaError::Connection(format!("SSH exec failed: {e}")))?;

            let mut file = tokio::fs::File::open(local_path)
                .await
                .map_err(|e| MantaError::Connection(format!("open local temp file: {e}")))?;
            let mut buf = vec![0u8; 32 * 1024];
            loop {
                let n = file
                    .read(&mut buf)
                    .await
                    .map_err(|e| MantaError::Connection(format!("read local temp file: {e}")))?;
                if n == 0 {
                    break;
                }
                channel
                    .data(&buf[..n])
                    .await
                    .map_err(|e| MantaError::Connection(format!("SSH upload stream failed: {e}")))?;
            }
            channel
                .eof()
                .await
                .map_err(|e| MantaError::Connection(format!("SSH upload EOF failed: {e}")))?;

            let mut stderr = Vec::new();
            let mut exit_status: Option<u32> = None;
            while let Some(msg) = channel.wait().await {
                match msg {
                    russh::ChannelMsg::ExtendedData { data, ext: 1 } => {
                        if stderr.len() < MAX_STDERR_BYTES {
                            stderr.extend_from_slice(&data);
                        }
                    }
                    russh::ChannelMsg::ExitStatus { exit_status: code } => {
                        exit_status = Some(code);
                    }
                    _ => {}
                }
            }
            if exit_status.unwrap_or(1) != 0 {
                let err_text = String::from_utf8_lossy(&stderr).trim().to_string();
                return Err(MantaError::Connection(format!(
                    "SSH upload to `{remote_path}` failed (exit {}){}",
                    exit_status.unwrap_or(1),
                    if err_text.is_empty() {
                        String::new()
                    } else {
                        format!(": {err_text}")
                    }
                )));
            }
            Ok(())
        }
        .await;

        let _ = session
            .disconnect(Disconnect::ByApplication, "done", "en")
            .await;
        if let Some((jump_handle, _)) = jump_state {
            let _ = jump_handle
                .disconnect(Disconnect::ByApplication, "done", "en")
                .await;
        }
        res
    }

    pub async fn open(
        &self,
        cfg: &SshConfig,
        secrets: &ResolvedSecrets,
        remote_host: &str,
        remote_port: u16,
    ) -> Result<SshTunnel> {
        let (session, session_closed, jump_state) =
            self.connect_authenticated_session(cfg, secrets).await?;

        // Bind only after host keys and credentials were accepted.
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let local_port = listener.local_addr()?.port();
        let (shutdown, stop) = oneshot::channel();
        tokio::spawn(accept_loop(
            listener,
            Arc::new(session),
            jump_state,
            remote_host.to_string(),
            remote_port,
            stop,
            session_closed,
        ));
        Ok(SshTunnel {
            local_port,
            _shutdown: shutdown,
        })
    }
}

/// A live database tunnel: SSH, spawned local tunnel command, or SOCKS5 proxy relay.
#[derive(Debug)]
pub enum ActiveTunnel {
    Ssh(SshTunnel),
    Command(CommandTunnel),
    Socks5(Socks5Tunnel),
}

impl ActiveTunnel {
    /// Loopback port that forwards to the remote database through the tunnel.
    pub fn local_port(&self) -> u16 {
        match self {
            Self::Ssh(t) => t.local_port(),
            Self::Command(t) => t.local_port(),
            Self::Socks5(t) => t.local_port(),
        }
    }
}

/// A live SOCKS5 local loopback relay. Dropping it stops the accept loop.
#[derive(Debug)]
pub struct Socks5Tunnel {
    local_port: u16,
    _shutdown: oneshot::Sender<()>,
}

impl Socks5Tunnel {
    pub fn local_port(&self) -> u16 {
        self.local_port
    }
}

/// A live SSH tunnel. Dropping it stops the accept loop, closes the listener,
/// aborts in-flight forwards and disconnects the SSH session(s).
#[derive(Debug)]
pub struct SshTunnel {
    local_port: u16,
    _shutdown: oneshot::Sender<()>,
}

impl SshTunnel {
    /// Loopback port that forwards to the remote host through the tunnel.
    pub fn local_port(&self) -> u16 {
        self.local_port
    }
}

/// A live local command tunnel (e.g. `kubectl port-forward`, `cloud-sql-proxy`).
/// Dropping it terminates the spawned process (and its process group on Unix).
#[derive(Debug)]
pub struct CommandTunnel {
    local_port: u16,
    child: Option<Child>,
    pid: Option<u32>,
    /// Holds `cmd /C` and everything it starts; closing it kills the whole tree.
    #[cfg(windows)]
    job: Option<win_job::KillOnCloseJob>,
}

impl CommandTunnel {
    /// Loopback port opened by the command.
    pub fn local_port(&self) -> u16 {
        self.local_port
    }
}

impl Drop for CommandTunnel {
    fn drop(&mut self) {
        #[cfg(windows)]
        drop(self.job.take());
        terminate_child(self.pid, &mut self.child);
    }
}

/// A Windows Job Object that kills every process in it when its handle closes, so the tool a
/// `cmd /C` tunnel starts dies with it (the Unix side kills the process group instead).
#[cfg(windows)]
mod win_job {
    use std::ffi::c_void;
    use std::io;
    use std::ptr;

    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: i32 = 9;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        counts: [u64; 6],
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimitInformation {
        basic: BasicLimitInformation,
        io: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            job: *mut c_void,
            class: i32,
            info: *mut c_void,
            len: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    #[derive(Debug)]
    pub(super) struct KillOnCloseJob(*mut c_void);

    // The handle is only closed once, in `Drop`; Win32 job handles may be used from any thread.
    unsafe impl Send for KillOnCloseJob {}
    unsafe impl Sync for KillOnCloseJob {}

    impl KillOnCloseJob {
        /// Puts `process` (a raw process handle) in a new kill-on-close job.
        pub(super) fn assign(process: *mut c_void) -> io::Result<Self> {
            let handle = unsafe { CreateJobObjectW(ptr::null_mut(), ptr::null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = Self(handle);
            let mut info = ExtendedLimitInformation::default();
            info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    job.0,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                    (&mut info as *mut ExtendedLimitInformation).cast(),
                    std::mem::size_of::<ExtendedLimitInformation>() as u32,
                )
            };
            if ok == 0 || unsafe { AssignProcessToJobObject(job.0, process) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }
    }

    impl Drop for KillOnCloseJob {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

fn terminate_child(pid: Option<u32>, child: &mut Option<Child>) {
    #[cfg(unix)]
    if let Some(pid) = pid
        && let Ok(pgid) = libc::pid_t::try_from(pid)
        && pgid > 0
    {
        // Kill the entire process group created via `process_group(0)` so children spawned by
        // `sh -c` (e.g. `kubectl`, `cloud-sql-proxy`) never leak as orphans.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;

    if let Some(child) = child.as_mut() {
        let _ = child.start_kill();
        let _ = child.try_wait();
    }
}

/// Renders `{local_port}`, `{remote_host}`, and `{remote_port}` placeholders in a custom tunnel
/// command template.
pub fn render_tunnel_command(
    template: &str,
    local_port: u16,
    remote_host: &str,
    remote_port: u16,
) -> String {
    template
        .replace("{local_port}", &local_port.to_string())
        .replace("{remote_host}", remote_host)
        .replace("{remote_port}", &remote_port.to_string())
}

/// Spawns a custom local tunnel command and waits until `127.0.0.1:<local_port>` accepts TCP
/// connections, or fails early with captured stderr if the process exits or times out.
pub async fn open_command_tunnel(
    cmd_cfg: &TunnelCommandConfig,
    remote_host: &str,
    remote_port: u16,
) -> Result<CommandTunnel> {
    let template = cmd_cfg.command.trim();
    if template.is_empty() {
        return Err(MantaError::Connection(
            "custom tunnel command is empty".into(),
        ));
    }

    let local_port = match cmd_cfg.local_port {
        Some(0) => {
            return Err(MantaError::Connection(
                "custom tunnel local port must be 1-65535".into(),
            ));
        }
        Some(p) => p,
        None => {
            if !template.contains("{local_port}") && !template.contains("MANTA_LOCAL_PORT") {
                return Err(MantaError::Connection(
                    "custom tunnel command must set a fixed local port or use {local_port} / MANTA_LOCAL_PORT"
                        .into(),
                ));
            }
            let probe = std::net::TcpListener::bind(("127.0.0.1", 0))?;
            probe.local_addr()?.port()
        }
    };

    let rendered = render_tunnel_command(template, local_port, remote_host, remote_port);

    #[cfg(unix)]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.args(["-c", &rendered]);
        c.process_group(0);
        c
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", &rendered]);
        c
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("MANTA_LOCAL_PORT", local_port.to_string())
        .env("MANTA_REMOTE_HOST", remote_host)
        .env("MANTA_REMOTE_PORT", remote_port.to_string());

    let mut child = cmd
        .spawn()
        .map_err(|e| MantaError::Connection(format!("cannot start tunnel command: {e}")))?;
    let pid = child.id();
    // Assigned right after spawn; `cmd` takes far longer to start the tool, which then
    // inherits the job.
    #[cfg(windows)]
    let job = child
        .raw_handle()
        .and_then(|h| win_job::KillOnCloseJob::assign(h.cast()).ok());

    // Drain stderr continuously in the background so long-running tools (e.g. `kubectl
    // port-forward`) never stall on a full pipe buffer while we still retain startup diagnostics.
    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr_done = if let Some(mut stderr) = child.stderr.take() {
        let buf = stderr_buf.clone();
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            let mut chunk = [0u8; 1024];
            loop {
                match stderr.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut guard = buf.lock().unwrap_or_else(|e| e.into_inner());
                        let rem = MAX_STDERR_BYTES.saturating_sub(guard.len());
                        if rem > 0 {
                            guard.extend_from_slice(&chunk[..n.min(rem)]);
                        }
                    }
                }
            }
            let _ = tx.send(());
        });
        Some(rx)
    } else {
        None
    };

    // Guard ensures future cancellation during readiness probing still kills the process group.
    let mut guard = CommandTunnel {
        local_port,
        child: Some(child),
        pid,
        #[cfg(windows)]
        job,
    };

    let timeout_secs = cmd_cfg.ready_timeout_secs.max(1);
    let deadline = Instant::now() + Duration::from_secs(u64::from(timeout_secs));
    let mut stderr_done = stderr_done;

    loop {
        if let Some(status) = guard
            .child
            .as_mut()
            .and_then(|c| c.try_wait().transpose())
            .transpose()
            .map_err(|e| MantaError::Connection(format!("tunnel command status failed: {e}")))?
        {
            if let Some(rx) = stderr_done.take() {
                let _ = tokio::time::timeout(Duration::from_millis(100), rx).await;
            }
            let snippet = stderr_snippet(&stderr_buf);
            let suffix = if snippet.is_empty() {
                String::new()
            } else {
                format!(": {snippet}")
            };
            return Err(MantaError::Connection(format!(
                "tunnel command exited ({status}){suffix}"
            )));
        }

        if let Ok(Ok(stream)) = tokio::time::timeout(
            COMMAND_PROBE_TIMEOUT,
            TcpStream::connect(("127.0.0.1", local_port)),
        )
        .await
        {
            drop(stream);
            if let Some(status) = guard
                .child
                .as_mut()
                .and_then(|c| c.try_wait().transpose())
                .transpose()
                .map_err(|e| MantaError::Connection(format!("tunnel command status failed: {e}")))?
            {
                if let Some(rx) = stderr_done.take() {
                    let _ = tokio::time::timeout(Duration::from_millis(100), rx).await;
                }
                let snippet = stderr_snippet(&stderr_buf);
                let suffix = if snippet.is_empty() {
                    String::new()
                } else {
                    format!(": {snippet}")
                };
                return Err(MantaError::Connection(format!(
                    "tunnel command exited ({status}){suffix}"
                )));
            }
            return Ok(guard);
        }

        let now = Instant::now();
        if now >= deadline {
            drop(guard);
            if let Some(rx) = stderr_done.take() {
                let _ = tokio::time::timeout(Duration::from_millis(100), rx).await;
            }
            let snippet = stderr_snippet(&stderr_buf);
            let suffix = if snippet.is_empty() {
                String::new()
            } else {
                format!(": {snippet}")
            };
            return Err(MantaError::Connection(format!(
                "tunnel command did not open 127.0.0.1:{local_port} within {timeout_secs}s{suffix}"
            )));
        }

        tokio::time::sleep(COMMAND_POLL_INTERVAL.min(deadline - now)).await;
    }
}

fn stderr_snippet(buf: &Mutex<Vec<u8>>) -> String {
    let raw = buf.lock().unwrap_or_else(|e| e.into_inner());
    String::from_utf8_lossy(&raw).trim().to_string()
}

// ------------------------------------------------------------ SSH connect & auth

fn ssh_client_config() -> Arc<client::Config> {
    Arc::new(client::Config {
        nodelay: true,
        keepalive_interval: Some(Duration::from_secs(30)),
        ..Default::default()
    })
}

async fn connect_direct(
    host: &str,
    port: u16,
    files: Vec<PathBuf>,
) -> Result<(Handle<HostKeyVerifier>, oneshot::Receiver<()>)> {
    let (alive, session_closed) = oneshot::channel();
    let handler = HostKeyVerifier {
        host: host.to_string(),
        port,
        files,
        _alive: alive,
    };
    let session = tokio::time::timeout(
        CONNECT_TIMEOUT,
        client::connect(ssh_client_config(), (host, port), handler),
    )
    .await
    .map_err(|_| MantaError::Connection(format!("SSH connect to {host}:{port} timed out")))?
    .map_err(|e| e.into_manta_hop(host, port))?;
    Ok((session, session_closed))
}

struct HopAuth<'a> {
    username: &'a str,
    method: SshAuthMethod,
    private_key_path: Option<&'a Path>,
    password: Option<&'a str>,
    passphrase: Option<&'a str>,
    agent_socket: Option<&'a Path>,
}

async fn authenticate_hop(session: &mut Handle<HostKeyVerifier>, hop: &HopAuth<'_>) -> Result<()> {
    match hop.method {
        SshAuthMethod::Agent => {
            authenticate_with_agent(session, hop.username, hop.agent_socket).await
        }
        SshAuthMethod::PrivateKey => {
            let Some(path) = hop.private_key_path else {
                return Err(MantaError::Auth(
                    "no SSH private key path configured".into(),
                ));
            };
            let key = russh::keys::load_secret_key(path, hop.passphrase).map_err(|e| {
                MantaError::Auth(format!("cannot load SSH key {}: {e}", path.display()))
            })?;
            let hash = session
                .best_supported_rsa_hash()
                .await
                .map_err(|e| MantaError::Connection(format!("SSH negotiation failed: {e}")))?
                .flatten();
            let result = session
                .authenticate_publickey(
                    hop.username.to_string(),
                    PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                )
                .await
                .map_err(|e| MantaError::Connection(format!("SSH authentication failed: {e}")))?;
            if result.success() {
                Ok(())
            } else {
                Err(MantaError::Auth(format!(
                    "SSH authentication rejected for user {}",
                    hop.username
                )))
            }
        }
        SshAuthMethod::Password => {
            let Some(pw) = hop.password else {
                return Err(MantaError::Auth(
                    "no SSH password or private key configured".into(),
                ));
            };
            let result = session
                .authenticate_password(hop.username.to_string(), pw.to_string())
                .await
                .map_err(|e| MantaError::Connection(format!("SSH authentication failed: {e}")))?;
            if result.success() {
                Ok(())
            } else {
                Err(MantaError::Auth(format!(
                    "SSH authentication rejected for user {}",
                    hop.username
                )))
            }
        }
    }
}

async fn authenticate_with_agent(
    session: &mut Handle<HostKeyVerifier>,
    username: &str,
    agent_socket: Option<&Path>,
) -> Result<()> {
    #[cfg(unix)]
    {
        let agent = match agent_socket {
            Some(path) => AgentClient::connect_uds(path).await,
            None => AgentClient::connect_env().await,
        }
        .map_err(|e| {
            MantaError::Auth(format!(
                "cannot connect to SSH agent (is SSH_AUTH_SOCK set and ssh-agent running?): {e}"
            ))
        })?;
        authenticate_with_agent_client(session, username, agent).await
    }
    #[cfg(windows)]
    {
        let _ = agent_socket;
        match AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
            Ok(agent) => authenticate_with_agent_client(session, username, agent).await,
            Err(pipe_err) => match AgentClient::connect_pageant().await {
                Ok(agent) => authenticate_with_agent_client(session, username, agent).await,
                Err(pageant_err) => Err(MantaError::Auth(format!(
                    "cannot connect to SSH agent (OpenSSH pipe: {pipe_err}; Pageant: {pageant_err})"
                ))),
            },
        }
    }
}

async fn authenticate_with_agent_client<S>(
    session: &mut Handle<HostKeyVerifier>,
    username: &str,
    mut agent: AgentClient<S>,
) -> Result<()>
where
    S: AgentStream + Send + Unpin,
{
    let identities = agent
        .request_identities()
        .await
        .map_err(|e| MantaError::Auth(format!("SSH agent failed to list identities: {e}")))?;
    if identities.is_empty() {
        return Err(MantaError::Auth(
            "SSH agent has no loaded identities (run ssh-add)".into(),
        ));
    }

    let rsa_hash = session
        .best_supported_rsa_hash()
        .await
        .map_err(|e| MantaError::Connection(format!("SSH negotiation failed: {e}")))?
        .flatten();

    let mut tried = 0usize;
    let mut last_err: Option<String> = None;
    for identity in identities {
        let AgentIdentity::PublicKey { key, .. } = identity else {
            continue;
        };
        tried += 1;
        let hash = if key.algorithm().is_rsa() {
            rsa_hash
        } else {
            None
        };
        match session
            .authenticate_publickey_with(username, key, hash, &mut agent)
            .await
        {
            Ok(res) if res.success() => return Ok(()),
            Ok(_) => {}
            Err(e) => last_err = Some(e.to_string()),
        }
    }

    if tried == 0 {
        return Err(MantaError::Auth(
            "SSH agent has no supported public keys".into(),
        ));
    }
    let detail = last_err.map(|e| format!(" ({e})")).unwrap_or_default();
    Err(MantaError::Auth(format!(
        "SSH agent authentication rejected for user {username} after trying {tried} key(s){detail}"
    )))
}

async fn accept_loop(
    listener: TcpListener,
    session: Arc<Handle<HostKeyVerifier>>,
    mut jump: Option<(Arc<Handle<HostKeyVerifier>>, oneshot::Receiver<()>)>,
    remote_host: String,
    remote_port: u16,
    mut stop: oneshot::Receiver<()>,
    mut session_closed: oneshot::Receiver<()>,
) {
    // Dropping the JoinSet (on exit) aborts every in-flight forward.
    let mut forwards = JoinSet::new();
    loop {
        tokio::select! {
            _ = &mut stop => break,
            // A dead target or jump SSH session closes the listener, so new connects fail fast
            // instead of being accepted into a tunnel that can never forward them.
            _ = &mut session_closed => break,
            _ = async {
                match &mut jump {
                    Some((_, rx)) => { let _ = rx.await; }
                    None => std::future::pending::<()>().await,
                }
            } => break,
            Some(_) = forwards.join_next(), if !forwards.is_empty() => {}
            accepted = listener.accept() => {
                let Ok((stream, peer)) = accepted else { break };
                let session = session.clone();
                let host = remote_host.clone();
                forwards.spawn(async move {
                    let _ = forward(&session, stream, peer, &host, remote_port).await;
                });
            }
        }
    }
    drop(listener);
    drop(forwards);
    let _ = session
        .disconnect(Disconnect::ByApplication, "tunnel closed", "en")
        .await;
    if let Some((jump_session, _)) = jump {
        let _ = jump_session
            .disconnect(Disconnect::ByApplication, "tunnel closed", "en")
            .await;
    }
}

async fn forward(
    session: &Handle<HostKeyVerifier>,
    mut stream: TcpStream,
    peer: std::net::SocketAddr,
    host: &str,
    port: u16,
) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let channel = session
        .channel_open_direct_tcpip(host, port.into(), peer.ip().to_string(), peer.port().into())
        .await?;
    let mut remote = channel.into_stream();
    tokio::io::copy_bidirectional(&mut stream, &mut remote).await?;
    Ok(())
}

/// Create the file (if missing) with owner-only permissions on unix.
fn create_private_file(path: &Path) -> std::io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path).map(drop)
}

// ------------------------------------------------------------ host-key verifier

struct HostKeyVerifier {
    host: String,
    port: u16,
    files: Vec<PathBuf>,
    /// Dropped together with the handler when the SSH session task ends, for any reason.
    _alive: oneshot::Sender<()>,
}

/// Error type of the russh client handler; carries verification verdicts out
/// of `check_server_key` so they can be mapped to typed `MantaError`s.
#[derive(Debug)]
enum HandlerError {
    Russh(russh::Error),
    Unknown {
        fingerprint: String,
        public_key_openssh: String,
    },
    Mismatch {
        fingerprint: String,
    },
    Unsupported(&'static str),
}

impl From<russh::Error> for HandlerError {
    fn from(e: russh::Error) -> Self {
        Self::Russh(e)
    }
}

impl HandlerError {
    fn into_manta_hop(self, host: &str, port: u16) -> MantaError {
        let host = host.to_string();
        match self {
            Self::Unknown {
                fingerprint,
                public_key_openssh,
            } => MantaError::SshHostKeyUnknown {
                host,
                port,
                fingerprint,
                public_key_openssh,
            },
            Self::Mismatch { fingerprint } => MantaError::SshHostKeyMismatch {
                host,
                port,
                fingerprint,
            },
            Self::Unsupported(m) => MantaError::Connection(m.into()),
            Self::Russh(e) => {
                MantaError::Connection(format!("SSH connection to {host}:{port} failed: {e}"))
            }
        }
    }
}

impl Handler for HostKeyVerifier {
    type Error = HandlerError;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = server_public_key else {
            return Err(HandlerError::Unsupported(
                "SSH host certificates are not supported",
            ));
        };
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        let mut has_records = false;
        for file in &self.files {
            // Unreadable/unparsable files contribute no keys: never an accept.
            let Ok(recorded) = known_host_keys_path(&self.host, self.port, file) else {
                continue;
            };
            for (_, k) in recorded {
                if &k == key {
                    return Ok(true);
                }
                has_records = true;
            }
        }
        // Any recorded key for this host that does not match is a mismatch, even
        // of a different algorithm: otherwise a MITM could offer another key type
        // and get the first-contact "trust this host?" prompt.
        if has_records {
            Err(HandlerError::Mismatch { fingerprint })
        } else {
            // An unencodable key yields "" and `trust_host_key` will reject it.
            let public_key_openssh = key.to_openssh().unwrap_or_default();
            Err(HandlerError::Unknown {
                fingerprint,
                public_key_openssh,
            })
        }
    }
}

async fn socks5_connect(
    proxy_host: &str,
    proxy_port: u16,
    username: Option<&str>,
    password: Option<&str>,
    remote_host: &str,
    remote_port: u16,
) -> Result<TcpStream> {
    let addr = format!("{proxy_host}:{proxy_port}");
    let mut stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(&addr))
        .await
        .map_err(|_| MantaError::Connection(format!("SOCKS5 connect timed out: {addr}")))?
        .map_err(|e| MantaError::Connection(format!("SOCKS5 connect failed ({addr}): {e}")))?;

    let has_user = username.is_some_and(|u| !u.is_empty());
    if has_user {
        stream
            .write_all(&[0x05, 0x02, 0x00, 0x02])
            .await
            .map_err(|e| MantaError::Connection(format!("SOCKS5 greeting failed: {e}")))?;
    } else {
        stream
            .write_all(&[0x05, 0x01, 0x00])
            .await
            .map_err(|e| MantaError::Connection(format!("SOCKS5 greeting failed: {e}")))?;
    }
    let mut method_resp = [0u8; 2];
    stream
        .read_exact(&mut method_resp)
        .await
        .map_err(|e| MantaError::Connection(format!("SOCKS5 method reply failed: {e}")))?;
    if method_resp[0] != 0x05 {
        return Err(MantaError::Connection(format!(
            "unexpected SOCKS version {}",
            method_resp[0]
        )));
    }
    match method_resp[1] {
        0x00 => {}
        0x02 => {
            let user = username.unwrap_or("").as_bytes();
            let pass = password.unwrap_or("").as_bytes();
            if user.len() > 255 || pass.len() > 255 {
                return Err(MantaError::Auth(
                    "SOCKS5 username/password exceeds 255 bytes".into(),
                ));
            }
            let mut auth = Vec::with_capacity(3 + user.len() + pass.len());
            auth.push(0x01);
            auth.push(user.len() as u8);
            auth.extend_from_slice(user);
            auth.push(pass.len() as u8);
            auth.extend_from_slice(pass);
            stream
                .write_all(&auth)
                .await
                .map_err(|e| MantaError::Auth(format!("SOCKS5 auth write failed: {e}")))?;
            let mut auth_resp = [0u8; 2];
            stream
                .read_exact(&mut auth_resp)
                .await
                .map_err(|e| MantaError::Auth(format!("SOCKS5 auth reply failed: {e}")))?;
            if auth_resp[1] != 0x00 {
                return Err(MantaError::Auth("SOCKS5 authentication rejected".into()));
            }
        }
        0xff => {
            return Err(MantaError::Auth(
                "SOCKS5 proxy rejected all offered authentication methods".into(),
            ));
        }
        m => {
            return Err(MantaError::Connection(format!(
                "unsupported SOCKS5 auth method 0x{m:02x}"
            )));
        }
    }

    let host_bytes = remote_host.as_bytes();
    if host_bytes.len() > 255 {
        return Err(MantaError::Connection(
            "SOCKS5 target hostname exceeds 255 bytes".into(),
        ));
    }
    let mut req = Vec::with_capacity(7 + host_bytes.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00, 0x03, host_bytes.len() as u8]);
    req.extend_from_slice(host_bytes);
    req.extend_from_slice(&remote_port.to_be_bytes());
    stream
        .write_all(&req)
        .await
        .map_err(|e| MantaError::Connection(format!("SOCKS5 CONNECT write failed: {e}")))?;

    let mut head = [0u8; 4];
    stream
        .read_exact(&mut head)
        .await
        .map_err(|e| MantaError::Connection(format!("SOCKS5 CONNECT reply failed: {e}")))?;
    if head[0] != 0x05 || head[1] != 0x00 {
        return Err(MantaError::Connection(format!(
            "SOCKS5 CONNECT rejected with code 0x{:02x}",
            head[1]
        )));
    }
    let skip_len = match head[3] {
        0x01 => 4 + 2,
        0x04 => 16 + 2,
        0x03 => {
            let mut l = [0u8; 1];
            stream
                .read_exact(&mut l)
                .await
                .map_err(|e| MantaError::Connection(format!("SOCKS5 domain len read: {e}")))?;
            usize::from(l[0]) + 2
        }
        atyp => {
            return Err(MantaError::Connection(format!(
                "unknown SOCKS5 ATYP 0x{atyp:02x}"
            )));
        }
    };
    let mut discard = vec![0u8; skip_len];
    stream
        .read_exact(&mut discard)
        .await
        .map_err(|e| MantaError::Connection(format!("SOCKS5 bind addr read: {e}")))?;
    Ok(stream)
}

async fn open_socks5_tunnel(
    proxy: &Socks5ProxyConfig,
    password: Option<&str>,
    remote_host: &str,
    remote_port: u16,
) -> Result<Socks5Tunnel> {
    let proxy_host = proxy.host.trim().to_string();
    if proxy_host.is_empty() || proxy.port == 0 {
        return Err(MantaError::Connection(
            "SOCKS5 proxy requires a valid host and port".into(),
        ));
    }
    let proxy_port = proxy.port;
    let username = proxy.username.clone();
    let password = password.map(str::to_string);
    let target_host = remote_host.to_string();

    // Verify SOCKS5 proxy reachability & credentials up front.
    let probe = socks5_connect(
        &proxy_host,
        proxy_port,
        username.as_deref(),
        password.as_deref(),
        &target_host,
        remote_port,
    )
    .await?;
    drop(probe);

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| MantaError::Connection(format!("SOCKS5 local listener bind failed: {e}")))?;
    let local_port = listener
        .local_addr()
        .map_err(|e| MantaError::Connection(e.to_string()))?
        .port();
    let (tx, mut rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                _ = &mut rx => break,
                accepted = listener.accept() => {
                    let Ok((mut inbound, _)) = accepted else { break; };
                    let ph = proxy_host.clone();
                    let u = username.clone();
                    let p = password.clone();
                    let th = target_host.clone();
                    tasks.spawn(async move {
                        if let Ok(mut outbound) = socks5_connect(
                            &ph,
                            proxy_port,
                            u.as_deref(),
                            p.as_deref(),
                            &th,
                            remote_port,
                        ).await {
                            let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                        }
                    });
                }
            }
        }
        tasks.abort_all();
    });

    Ok(Socks5Tunnel {
        local_port,
        _shutdown: tx,
    })
}

/// Quotes a POSIX shell argument safely using single quotes.
fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod socks5_tests {
    use super::*;

    #[tokio::test]
    async fn socks5_tunnel_relays_traffic_through_mock_proxy() {
        // 1. Echo target server.
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target.local_addr().unwrap().port();
        let target_task = tokio::spawn(async move {
            while let Ok((mut s, _)) = target.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 64];
                    if let Ok(n) = s.read(&mut buf).await
                        && n > 0
                    {
                        let _ = s.write_all(&buf[..n]).await;
                    }
                });
            }
        });

        // 2. Minimal RFC 1928 SOCKS5 mock proxy (no-auth).
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_port = proxy.local_addr().unwrap().port();
        let proxy_task = tokio::spawn(async move {
            while let Ok((mut client, _)) = proxy.accept().await {
                tokio::spawn(async move {
                    let mut greet = [0u8; 3];
                    if client.read_exact(&mut greet).await.is_err() {
                        return;
                    }
                    let _ = client.write_all(&[0x05, 0x00]).await;
                    let mut req_head = [0u8; 5];
                    if client.read_exact(&mut req_head).await.is_err() {
                        return;
                    }
                    let dlen = usize::from(req_head[4]);
                    let mut host_port = vec![0u8; dlen + 2];
                    if client.read_exact(&mut host_port).await.is_err() {
                        return;
                    }
                    let host = String::from_utf8_lossy(&host_port[..dlen]).into_owned();
                    let port = u16::from_be_bytes([host_port[dlen], host_port[dlen + 1]]);
                    if let Ok(mut remote) = TcpStream::connect((host.as_str(), port)).await {
                        let _ = client
                            .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                            .await;
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut remote).await;
                    }
                });
            }
        });

        let tunnel = open_socks5_tunnel(
            &Socks5ProxyConfig {
                host: "127.0.0.1".into(),
                port: proxy_port,
                username: None,
            },
            None,
            "127.0.0.1",
            target_port,
        )
        .await
        .unwrap();

        let mut client = TcpStream::connect(("127.0.0.1", tunnel.local_port()))
            .await
            .unwrap();
        client.write_all(b"ping-socks5").await.unwrap();
        let mut resp = [0u8; 11];
        client.read_exact(&mut resp).await.unwrap();
        assert_eq!(&resp, b"ping-socks5");

        drop(tunnel);
        proxy_task.abort();
        target_task.abort();
    }

    #[test]
    fn shell_single_quote_escapes_embedded_quotes_and_spaces() {
        assert_eq!(shell_single_quote("/var/lib/app.db"), "'/var/lib/app.db'");
        assert_eq!(
            shell_single_quote("/tmp/it's a db; rm -rf /"),
            "'/tmp/it'\\''s a db; rm -rf /'"
        );
    }
}
