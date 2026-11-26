//! SSH local-port-forward tunnel built on `russh`.
//!
//! Host-key verification is mandatory: a server key is accepted only when it
//! matches an entry in one of the configured known_hosts files (read-only,
//! e.g. `~/.ssh/known_hosts`) or in Manta's own trust store. Unknown and
//! mismatching keys surface as typed errors carrying the SHA256 fingerprint so
//! the UI can ask the user to trust the host via
//! [`SshTunnelManager::trust_host_key`]. Manta never writes to `~/.ssh`.
//!
//! known_hosts parsing is delegated to `russh::keys::known_hosts`: plain,
//! `[host]:port` and hashed (`|1|`) entries are supported; `@cert-authority` /
//! `@revoked` markers and wildcard patterns are not, and lines that fail to
//! parse are skipped (which can only turn a match into "unknown", never into
//! an accept).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use manta_core::connection::{ResolvedSecrets, SshConfig};
use manta_core::error::{MantaError, Result};
use russh::Disconnect;
use russh::client::{self, Handle, Handler};
use russh::keys::known_hosts::{known_host_keys_path, learn_known_hosts_path};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinSet;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Opens SSH tunnels, verifying server host keys against known_hosts files
/// and a Manta-owned trust store.
#[derive(Debug, Clone)]
pub struct SshTunnelManager {
    known_hosts_files: Vec<PathBuf>,
    trust_store: PathBuf,
}

impl SshTunnelManager {
    /// `known_hosts_files` are only ever read; `trust_store` is the single
    /// file [`Self::trust_host_key`] appends to (it is also consulted on open).
    pub fn new(known_hosts_files: Vec<PathBuf>, trust_store: PathBuf) -> Self {
        Self {
            known_hosts_files,
            trust_store,
        }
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

    /// Connects, verifies the host key, authenticates and starts a loopback
    /// listener forwarding to `remote_host:remote_port` through the server.
    pub async fn open(
        &self,
        cfg: &SshConfig,
        secrets: &ResolvedSecrets,
        remote_host: &str,
        remote_port: u16,
    ) -> Result<SshTunnel> {
        let mut files = self.known_hosts_files.clone();
        files.push(self.trust_store.clone());
        let (alive, session_closed) = oneshot::channel();
        let handler = HostKeyVerifier {
            host: cfg.host.clone(),
            port: cfg.port,
            files,
            _alive: alive,
        };
        let config = Arc::new(client::Config {
            nodelay: true,
            keepalive_interval: Some(Duration::from_secs(30)),
            ..Default::default()
        });

        let mut session = tokio::time::timeout(
            CONNECT_TIMEOUT,
            client::connect(config, (cfg.host.as_str(), cfg.port), handler),
        )
        .await
        .map_err(|_| {
            MantaError::Connection(format!(
                "SSH connect to {}:{} timed out",
                cfg.host, cfg.port
            ))
        })?
        .map_err(|e| e.into_manta(cfg))?;

        authenticate(&mut session, cfg, secrets).await?;

        // Bind only after the host key and credentials were accepted.
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let local_port = listener.local_addr()?.port();
        let (shutdown, stop) = oneshot::channel();
        tokio::spawn(accept_loop(
            listener,
            Arc::new(session),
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

/// A live tunnel. Dropping it stops the accept loop, closes the listener,
/// aborts in-flight forwards and disconnects the SSH session.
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

async fn authenticate(
    session: &mut Handle<HostKeyVerifier>,
    cfg: &SshConfig,
    secrets: &ResolvedSecrets,
) -> Result<()> {
    let result = if let Some(path) = &cfg.private_key_path {
        let key =
            russh::keys::load_secret_key(path, secrets.ssh_passphrase.as_deref()).map_err(|e| {
                MantaError::Auth(format!("cannot load SSH key {}: {e}", path.display()))
            })?;
        let hash = session
            .best_supported_rsa_hash()
            .await
            .map_err(|e| MantaError::Connection(format!("SSH negotiation failed: {e}")))?
            .flatten();
        session
            .authenticate_publickey(
                cfg.username.clone(),
                PrivateKeyWithHashAlg::new(Arc::new(key), hash),
            )
            .await
    } else if let Some(pw) = &secrets.ssh_password {
        session
            .authenticate_password(cfg.username.clone(), pw.clone())
            .await
    } else {
        return Err(MantaError::Auth(
            "no SSH password or private key configured".into(),
        ));
    }
    .map_err(|e| MantaError::Connection(format!("SSH authentication failed: {e}")))?;

    if result.success() {
        Ok(())
    } else {
        Err(MantaError::Auth(format!(
            "SSH authentication rejected for user {}",
            cfg.username
        )))
    }
}

async fn accept_loop(
    listener: TcpListener,
    session: Arc<Handle<HostKeyVerifier>>,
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
            // A dead SSH session closes the listener, so new connects fail fast instead of
            // being accepted into a tunnel that can never forward them.
            _ = &mut session_closed => break,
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
    fn into_manta(self, cfg: &SshConfig) -> MantaError {
        let (host, port) = (cfg.host.clone(), cfg.port);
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
