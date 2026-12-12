//! SSH tunnel and TLS/mTLS integration tests. Everything runs in-process on loopback.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use manta_core::connection::{
    ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets, SshConfig, SshJumpConfig, TlsConfig,
    TunnelCommandConfig,
};
use manta_core::error::MantaError;
use manta_drivers::ssh::{SshTunnelManager, open_command_tunnel, render_tunnel_command};
use manta_drivers::tls::build_rustls_config;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, EcdsaCurve, PrivateKey};
use russh::server::{Auth, Msg, Server as _, Session};
use russh::{Channel, ChannelOpenFailure};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const USER_KEY_ENCRYPTED_PASSPHRASE: &str = "hunter2";
/// `direct-tcpip` to this port makes the test server drop the whole SSH session.
const KILL_SESSION_PORT: u16 = 9;

/// Keys generated once per test run; nothing secret-looking is committed to the tree.
struct TestKeys {
    /// ed25519 host key of the usual test server.
    host1: PrivateKey,
    host1_pub: String,
    /// Another ed25519 key, recorded as the "wrong" key for mismatch tests.
    host2_pub: String,
    /// ECDSA host key (different algorithm than `host1`).
    host_ecdsa: PrivateKey,
    /// OpenSSH PEM of an unencrypted and a passphrase-protected user key.
    user_plain: String,
    user_encrypted: String,
}

static KEYS: LazyLock<TestKeys> = LazyLock::new(|| {
    let mut rng = rand::rng();
    let ed25519 = |rng: &mut _| PrivateKey::random(rng, Algorithm::Ed25519).unwrap();
    let host1 = ed25519(&mut rng);
    let host2 = ed25519(&mut rng);
    let user = ed25519(&mut rng);
    let ecdsa = Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP256,
    };
    let pem = |k: &PrivateKey| k.to_openssh(LineEnding::LF).unwrap().to_string();
    TestKeys {
        host1_pub: host1.public_key().to_openssh().unwrap(),
        host2_pub: host2.public_key().to_openssh().unwrap(),
        host_ecdsa: PrivateKey::random(&mut rng, ecdsa).unwrap(),
        user_plain: pem(&user),
        user_encrypted: pem(&user
            .encrypt(&mut rng, USER_KEY_ENCRYPTED_PASSPHRASE)
            .unwrap()),
        host1,
    }
});

/// Writes a user private key into `dir` (owner-only) and returns its path.
fn user_key_file(dir: &Path, name: &str, pem: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, pem).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    path
}

// ---------------------------------------------------------------- SSH test server

#[derive(Clone)]
struct TestSsh;

impl russh::server::Server for TestSsh {
    type Handler = TestSsh;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> TestSsh {
        TestSsh
    }
}

impl russh::server::Handler for TestSsh {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if user == "u" && password == "pw" {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        _key: russh::server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        if user == "u" {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host: &str,
        port: u32,
        _oa: &str,
        _op: u32,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if port == u32::from(KILL_SESSION_PORT) {
            return Err(russh::Error::Disconnect);
        }
        match TcpStream::connect((host, port as u16)).await {
            Ok(mut upstream) => {
                reply.accept().await;
                tokio::spawn(async move {
                    let mut s = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut s, &mut upstream).await;
                });
            }
            Err(_) => reply.reject(ChannelOpenFailure::ConnectFailed).await,
        }
        Ok(())
    }
}

/// Starts an SSH server presenting `key`; returns its port.
async fn start_ssh_server(key: &PrivateKey) -> u16 {
    let key = key.clone();
    let config = Arc::new(russh::server::Config {
        keys: vec![key],
        auth_rejection_time: Duration::from_millis(0),
        auth_rejection_time_initial: Some(Duration::from_millis(0)),
        ..Default::default()
    });
    let sock = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = sock.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut srv = TestSsh;
        let _ = srv.run_on_socket(config, &sock).await;
    });
    port
}

async fn start_echo_server() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                while let Ok(n) = s.read(&mut buf).await {
                    if n == 0 || s.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    port
}

fn ssh_cfg(port: u16) -> SshConfig {
    SshConfig {
        host: "127.0.0.1".into(),
        port,
        username: "u".into(),
        private_key_path: None,
        secret_ref: None,
        use_agent: false,
        jump_host: None,
    }
}

fn pw_secrets(pw: &str) -> ResolvedSecrets {
    ResolvedSecrets {
        ssh_password: Some(pw.into()),
        ..Default::default()
    }
}

fn manager(dir: &Path) -> SshTunnelManager {
    SshTunnelManager::new(vec![], dir.join("trust").join("known_hosts"))
}

async fn trusted_manager(dir: &Path, port: u16) -> SshTunnelManager {
    let m = manager(dir);
    m.trust_host_key("127.0.0.1", port, &KEYS.host1_pub)
        .unwrap();
    m
}

async fn echo_roundtrip(local_port: u16) {
    let mut c = TcpStream::connect(("127.0.0.1", local_port)).await.unwrap();
    c.write_all(b"hello tunnel").await.unwrap();
    let mut buf = [0u8; 12];
    tokio::time::timeout(Duration::from_secs(5), c.read_exact(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf, b"hello tunnel");
}

// ---------------------------------------------------------------- SSH tests

#[tokio::test]
async fn ssh_tunnel_forwards_to_echo_server() {
    let dir = tempfile::tempdir().unwrap();
    let echo = start_echo_server().await;
    let ssh = start_ssh_server(&KEYS.host1).await;
    let m = trusted_manager(dir.path(), ssh).await;
    let t = m
        .open(&ssh_cfg(ssh), &pw_secrets("pw"), "127.0.0.1", echo)
        .await
        .unwrap();
    echo_roundtrip(t.local_port()).await;
}

#[tokio::test]
async fn ssh_tunnel_drop_closes_listener() {
    let dir = tempfile::tempdir().unwrap();
    let echo = start_echo_server().await;
    let ssh = start_ssh_server(&KEYS.host1).await;
    let m = trusted_manager(dir.path(), ssh).await;
    let t = m
        .open(&ssh_cfg(ssh), &pw_secrets("pw"), "127.0.0.1", echo)
        .await
        .unwrap();
    let port = t.local_port();
    echo_roundtrip(port).await;
    drop(t);
    let mut refused = false;
    for _ in 0..50 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            refused = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(refused, "listener still accepting after drop");
}

#[tokio::test]
async fn ssh_dead_session_closes_listener() {
    let dir = tempfile::tempdir().unwrap();
    let ssh = start_ssh_server(&KEYS.host1).await;
    let m = trusted_manager(dir.path(), ssh).await;
    let t = m
        .open(
            &ssh_cfg(ssh),
            &pw_secrets("pw"),
            "127.0.0.1",
            KILL_SESSION_PORT,
        )
        .await
        .unwrap();
    let port = t.local_port();
    // The first forward makes the server drop the SSH session.
    let _ = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut refused = false;
    for _ in 0..100 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            refused = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        refused,
        "listener still accepting after the SSH session died"
    );
    drop(t);
}

#[tokio::test]
async fn ssh_wrong_password_is_auth_error() {
    let dir = tempfile::tempdir().unwrap();
    let ssh = start_ssh_server(&KEYS.host1).await;
    let m = trusted_manager(dir.path(), ssh).await;
    let r = m
        .open(&ssh_cfg(ssh), &pw_secrets("nope"), "127.0.0.1", 1)
        .await;
    assert!(matches!(r, Err(MantaError::Auth(_))), "got {:?}", r.err());
}

#[tokio::test]
async fn ssh_private_key_auth_with_and_without_passphrase() {
    let dir = tempfile::tempdir().unwrap();
    let echo = start_echo_server().await;
    let ssh = start_ssh_server(&KEYS.host1).await;
    let m = trusted_manager(dir.path(), ssh).await;

    let mut cfg = ssh_cfg(ssh);
    cfg.private_key_path = Some(user_key_file(dir.path(), "plain", &KEYS.user_plain));
    let t = m
        .open(&cfg, &ResolvedSecrets::default(), "127.0.0.1", echo)
        .await
        .unwrap();
    echo_roundtrip(t.local_port()).await;

    cfg.private_key_path = Some(user_key_file(dir.path(), "encrypted", &KEYS.user_encrypted));
    let secrets = ResolvedSecrets {
        ssh_passphrase: Some(USER_KEY_ENCRYPTED_PASSPHRASE.into()),
        ..Default::default()
    };
    let t = m.open(&cfg, &secrets, "127.0.0.1", echo).await.unwrap();
    echo_roundtrip(t.local_port()).await;

    // Encrypted key without its passphrase is an error, not a panic.
    assert!(
        m.open(&cfg, &ResolvedSecrets::default(), "127.0.0.1", echo)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn ssh_unknown_host_key_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let ssh = start_ssh_server(&KEYS.host1).await;
    let m = manager(dir.path());
    let r = m
        .open(&ssh_cfg(ssh), &pw_secrets("pw"), "127.0.0.1", 1)
        .await;
    match r {
        Err(MantaError::SshHostKeyUnknown {
            host,
            port,
            fingerprint,
            public_key_openssh,
        }) => {
            assert_eq!(host, "127.0.0.1");
            assert_eq!(port, ssh);
            assert!(fingerprint.starts_with("SHA256:"), "{fingerprint}");
            // The presented key is the server's: same algorithm and base64 body as host1.
            let expected: Vec<&str> = KEYS.host1_pub.split_whitespace().take(2).collect();
            let got: Vec<&str> = public_key_openssh.split_whitespace().take(2).collect();
            assert_eq!(got, expected);
        }
        other => panic!("expected SshHostKeyUnknown, got {:?}", other.err()),
    }
    // Nothing was written to the trust store.
    assert!(!dir.path().join("trust").join("known_hosts").exists());
}

#[tokio::test]
async fn ssh_unknown_host_key_can_be_trusted_from_the_error() {
    let dir = tempfile::tempdir().unwrap();
    let echo = start_echo_server().await;
    let ssh = start_ssh_server(&KEYS.host1).await;
    let m = manager(dir.path());
    let r = m
        .open(&ssh_cfg(ssh), &pw_secrets("pw"), "127.0.0.1", echo)
        .await;
    let Err(MantaError::SshHostKeyUnknown {
        host,
        port,
        public_key_openssh,
        ..
    }) = r
    else {
        panic!("expected SshHostKeyUnknown, got {:?}", r.err());
    };
    m.trust_host_key(&host, port, &public_key_openssh).unwrap();
    let t = m
        .open(&ssh_cfg(ssh), &pw_secrets("pw"), "127.0.0.1", echo)
        .await
        .unwrap();
    echo_roundtrip(t.local_port()).await;
}

#[tokio::test]
async fn ssh_mismatched_host_key_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let ssh = start_ssh_server(&KEYS.host1).await;
    let m = manager(dir.path());
    m.trust_host_key("127.0.0.1", ssh, &KEYS.host2_pub).unwrap();
    let r = m
        .open(&ssh_cfg(ssh), &pw_secrets("pw"), "127.0.0.1", 1)
        .await;
    match r {
        Err(MantaError::SshHostKeyMismatch {
            port, fingerprint, ..
        }) => {
            assert_eq!(port, ssh);
            assert!(fingerprint.starts_with("SHA256:"));
        }
        other => panic!("expected SshHostKeyMismatch, got {:?}", other.err()),
    }
}

#[tokio::test]
async fn ssh_host_key_of_different_algorithm_is_mismatch_not_unknown() {
    let dir = tempfile::tempdir().unwrap();
    // Server presents an ECDSA key; the recorded key for this host is ed25519.
    let ssh = start_ssh_server(&KEYS.host_ecdsa).await;
    let m = trusted_manager(dir.path(), ssh).await;
    let r = m
        .open(&ssh_cfg(ssh), &pw_secrets("pw"), "127.0.0.1", 1)
        .await;
    assert!(
        matches!(r, Err(MantaError::SshHostKeyMismatch { .. })),
        "got {:?}",
        r.err()
    );
}

#[tokio::test]
async fn ssh_known_hosts_file_is_honoured_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let echo = start_echo_server().await;
    let ssh = start_ssh_server(&KEYS.host1).await;
    let kh = dir.path().join("known_hosts");
    let pubkey = KEYS.host1_pub.trim();
    let line = format!("[127.0.0.1]:{ssh} {pubkey}\n");
    std::fs::write(&kh, &line).unwrap();
    let m = SshTunnelManager::new(vec![kh.clone()], dir.path().join("trust"));
    let t = m
        .open(&ssh_cfg(ssh), &pw_secrets("pw"), "127.0.0.1", echo)
        .await
        .unwrap();
    echo_roundtrip(t.local_port()).await;
    assert_eq!(std::fs::read_to_string(&kh).unwrap(), line);
}

// ---------------------------------------------------------------- TLS tests

mod tls {
    use super::*;
    use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair};
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
    use rustls::server::WebPkiClientVerifier;

    struct Pki {
        ca_pem: String,
        server_chain: Vec<CertificateDer<'static>>,
        server_key: PrivateKeyDer<'static>,
        client_cert_pem: String,
        client_key_pem: String,
    }

    fn make_pki() -> Pki {
        let ca_key = KeyPair::generate().unwrap();
        let mut p = CertificateParams::new(vec![]).unwrap();
        p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = p.self_signed(&ca_key).unwrap();

        let sk = KeyPair::generate().unwrap();
        let mut sp = CertificateParams::new(vec!["localhost".into()]).unwrap();
        sp.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let sc = sp.signed_by(&sk, &ca, &ca_key).unwrap();

        let ck = KeyPair::generate().unwrap();
        let mut cp = CertificateParams::new(vec!["client".into()]).unwrap();
        cp.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        let cc = cp.signed_by(&ck, &ca, &ca_key).unwrap();

        Pki {
            ca_pem: ca.pem(),
            server_chain: vec![sc.der().clone()],
            server_key: PrivateKeyDer::try_from(sk.serialize_der()).unwrap(),
            client_cert_pem: cc.pem(),
            client_key_pem: ck.serialize_pem(),
        }
    }

    fn provider() -> Arc<rustls::crypto::CryptoProvider> {
        Arc::new(rustls::crypto::ring::default_provider())
    }

    /// Server that optionally requires a client cert signed by `ca_pem`.
    async fn serve(pki: &Pki, require_client_cert: bool) -> (u16, tokio::task::JoinHandle<bool>) {
        let b = rustls::ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap();
        let cfg = if require_client_cert {
            let mut roots = rustls::RootCertStore::empty();
            for c in rustls_pemfile::certs(&mut pki.ca_pem.as_bytes()) {
                roots.add(c.unwrap()).unwrap();
            }
            let v = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider())
                .build()
                .unwrap();
            b.with_client_cert_verifier(v)
        } else {
            b.with_no_client_auth()
        }
        .with_single_cert(pki.server_chain.clone(), pki.server_key.clone_key())
        .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let h = tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            match acceptor.accept(s).await {
                Ok(mut t) => {
                    let _ = t.write_all(b"ok").await;
                    let _ = t.shutdown().await;
                    true
                }
                Err(_) => false,
            }
        });
        (port, h)
    }

    /// Returns true if the client got the server's greeting.
    async fn client(cfg: rustls::ClientConfig, port: u16) -> bool {
        let c = tokio_rustls::TlsConnector::from(Arc::new(cfg));
        let s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let Ok(mut t) = c
            .connect(ServerName::try_from("localhost").unwrap(), s)
            .await
        else {
            return false;
        };
        let mut buf = [0u8; 2];
        t.read_exact(&mut buf).await.is_ok() && &buf == b"ok"
    }

    fn write(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        p
    }

    #[tokio::test]
    async fn tls_mtls_handshake_with_rcgen_ca() {
        let pki = make_pki();
        let dir = tempfile::tempdir().unwrap();
        let ca = write(dir.path(), "ca.pem", &pki.ca_pem);
        let cert = write(dir.path(), "client.pem", &pki.client_cert_pem);

        // With client cert: succeeds.
        let (port, srv) = serve(&pki, true).await;
        let cfg = build_rustls_config(
            &TlsConfig {
                enabled: true,
                ca_cert_path: Some(ca.clone()),
                client_cert_path: Some(cert),
                ..Default::default()
            },
            Some(&pki.client_key_pem),
        )
        .unwrap();
        assert!(client(cfg, port).await);
        assert!(srv.await.unwrap());

        // Without client cert: server rejects.
        let (port, srv) = serve(&pki, true).await;
        let cfg = build_rustls_config(
            &TlsConfig {
                enabled: true,
                ca_cert_path: Some(ca),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert!(!client(cfg, port).await);
        assert!(!srv.await.unwrap());
    }

    #[tokio::test]
    async fn tls_untrusted_server_rejected_unless_danger_flag() {
        let pki = make_pki();
        let (port, _srv) = serve(&pki, false).await;
        let strict = build_rustls_config(
            &TlsConfig {
                enabled: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert!(!client(strict, port).await);

        let (port, srv) = serve(&pki, false).await;
        let lax = build_rustls_config(
            &TlsConfig {
                enabled: true,
                danger_accept_invalid_certs: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert!(client(lax, port).await);
        assert!(srv.await.unwrap());
    }

    #[test]
    fn tls_config_errors_are_clear() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.pem");
        let e = build_rustls_config(
            &TlsConfig {
                enabled: true,
                ca_cert_path: Some(missing.clone()),
                ..Default::default()
            },
            None,
        )
        .unwrap_err();
        assert!(e.to_string().contains("nope.pem"), "{e}");

        let junk = write(dir.path(), "junk.pem", "not a cert");
        let e = build_rustls_config(
            &TlsConfig {
                enabled: true,
                ca_cert_path: Some(junk.clone()),
                ..Default::default()
            },
            None,
        )
        .unwrap_err();
        assert!(e.to_string().contains("junk.pem"), "{e}");

        // Client cert without a key is rejected.
        let e = build_rustls_config(
            &TlsConfig {
                enabled: true,
                client_cert_path: Some(junk),
                ..Default::default()
            },
            None,
        )
        .unwrap_err();
        assert!(
            matches!(e, MantaError::Auth(_) | MantaError::Connection(_)),
            "{e}"
        );
    }
}

// ------------------------------------------------ SSH agent, jump host & command tunnel tests

#[cfg(unix)]
mod ssh_agent_tests {
    use super::*;
    use russh::keys::signature::Signer as _;
    use tokio::net::UnixListener;

    /// Minimal in-process RFC SSH agent server over a Unix domain socket supporting
    /// `REQUEST_IDENTITIES (11)` and `SIGN_REQUEST (13)` for deterministic agent tests.
    fn start_mock_agent(sock_path: &Path, keys: Vec<PrivateKey>) {
        let listener = UnixListener::bind(sock_path).unwrap();
        let keys = Arc::new(keys);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let keys = keys.clone();
                tokio::spawn(async move {
                    loop {
                        let mut len_buf = [0u8; 4];
                        if stream.read_exact(&mut len_buf).await.is_err() {
                            break;
                        }
                        let len = u32::from_be_bytes(len_buf) as usize;
                        let mut req = vec![0u8; len];
                        if stream.read_exact(&mut req).await.is_err() {
                            break;
                        }
                        let resp = handle_agent_frame(&req, &keys);
                        let mut frame = Vec::with_capacity(4 + resp.len());
                        frame.extend_from_slice(&(resp.len() as u32).to_be_bytes());
                        frame.extend_from_slice(&resp);
                        if stream.write_all(&frame).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
    }

    fn read_ssh_bytes<'a>(buf: &mut &'a [u8]) -> Option<&'a [u8]> {
        if buf.len() < 4 {
            return None;
        }
        let len = u32::from_be_bytes(buf[..4].try_into().ok()?) as usize;
        *buf = &buf[4..];
        if buf.len() < len {
            return None;
        }
        let out = &buf[..len];
        *buf = &buf[len..];
        Some(out)
    }

    fn push_ssh_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
        out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(bytes);
    }

    fn handle_agent_frame(req: &[u8], keys: &[PrivateKey]) -> Vec<u8> {
        let Some((&msg_type, mut body)) = req.split_first() else {
            return vec![5]; // SSH_AGENT_FAILURE
        };
        match msg_type {
            11 => {
                // SSH_AGENTC_REQUEST_IDENTITIES -> SSH_AGENT_IDENTITIES_ANSWER (12)
                let mut out = Vec::new();
                out.push(12);
                out.extend_from_slice(&(keys.len() as u32).to_be_bytes());
                for k in keys {
                    let blob = k.public_key().to_bytes().unwrap();
                    push_ssh_bytes(&mut out, &blob);
                    push_ssh_bytes(&mut out, b"test-key");
                }
                out
            }
            13 => {
                // SSH_AGENTC_SIGN_REQUEST -> SSH_AGENT_SIGN_RESPONSE (14)
                let Some(key_blob) = read_ssh_bytes(&mut body) else {
                    return vec![5];
                };
                let Some(data) = read_ssh_bytes(&mut body) else {
                    return vec![5];
                };
                let Some(key) = keys
                    .iter()
                    .find(|k| k.public_key().to_bytes().ok().as_deref() == Some(key_blob))
                else {
                    return vec![5];
                };
                let sig = key.try_sign(data).unwrap();
                let mut sig_blob = Vec::new();
                push_ssh_bytes(&mut sig_blob, sig.algorithm().as_str().as_bytes());
                push_ssh_bytes(&mut sig_blob, sig.as_bytes());
                let mut out = vec![14];
                push_ssh_bytes(&mut out, &sig_blob);
                out
            }
            _ => vec![5],
        }
    }

    #[tokio::test]
    async fn ssh_agent_authenticates_and_forwards() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("agent.sock");
        let agent_key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        start_mock_agent(&sock, vec![agent_key]);

        let echo = start_echo_server().await;
        let ssh = start_ssh_server(&KEYS.host1).await;
        let m = trusted_manager(dir.path(), ssh).await.with_agent_socket(&sock);

        let mut cfg = ssh_cfg(ssh);
        cfg.use_agent = true;
        let t = m
            .open(&cfg, &ResolvedSecrets::default(), "127.0.0.1", echo)
            .await
            .unwrap();
        echo_roundtrip(t.local_port()).await;
    }

    #[tokio::test]
    async fn ssh_agent_errors_when_empty_or_missing_socket() {
        let dir = tempfile::tempdir().unwrap();
        let echo = start_echo_server().await;
        let ssh = start_ssh_server(&KEYS.host1).await;

        let empty_sock = dir.path().join("empty.sock");
        start_mock_agent(&empty_sock, vec![]);
        let m = trusted_manager(dir.path(), ssh)
            .await
            .with_agent_socket(&empty_sock);
        let mut cfg = ssh_cfg(ssh);
        cfg.use_agent = true;
        let err = m
            .open(&cfg, &ResolvedSecrets::default(), "127.0.0.1", echo)
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::Auth(_)), "{err}");
        assert!(err.to_string().contains("no loaded identities"), "{err}");

        let missing = dir.path().join("nope.sock");
        let m2 = trusted_manager(dir.path(), ssh)
            .await
            .with_agent_socket(&missing);
        let err = m2
            .open(&cfg, &ResolvedSecrets::default(), "127.0.0.1", echo)
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::Auth(_)), "{err}");
        assert!(err.to_string().contains("SSH agent"), "{err}");
    }

    #[tokio::test]
    async fn ssh_jump_host_with_agent_and_sequential_host_key_trust() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("agent.sock");
        let agent_key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        start_mock_agent(&sock, vec![agent_key]);

        let echo = start_echo_server().await;
        let jump_port = start_ssh_server(&KEYS.host1).await;
        let target_port = start_ssh_server(&KEYS.host_ecdsa).await;

        let m = manager(dir.path()).with_agent_socket(&sock);
        let mut cfg = ssh_cfg(target_port);
        cfg.use_agent = true;
        cfg.jump_host = Some(SshJumpConfig {
            host: "127.0.0.1".into(),
            port: jump_port,
            username: "u".into(),
            private_key_path: None,
            use_agent: true,
        });

        // First attempt surfaces unknown host key for the jump host.
        let err = m
            .open(&cfg, &ResolvedSecrets::default(), "127.0.0.1", echo)
            .await
            .unwrap_err();
        let MantaError::SshHostKeyUnknown {
            host,
            port,
            public_key_openssh,
            ..
        } = err
        else {
            panic!("expected unknown host key for jump host, got {err:?}");
        };
        assert_eq!((host.as_str(), port), ("127.0.0.1", jump_port));
        m.trust_host_key(&host, port, &public_key_openssh).unwrap();

        // Second attempt passes jump host and surfaces unknown host key for target SSH host.
        let err = m
            .open(&cfg, &ResolvedSecrets::default(), "127.0.0.1", echo)
            .await
            .unwrap_err();
        let MantaError::SshHostKeyUnknown {
            host,
            port,
            public_key_openssh,
            ..
        } = err
        else {
            panic!("expected unknown host key for target host, got {err:?}");
        };
        assert_eq!((host.as_str(), port), ("127.0.0.1", target_port));
        m.trust_host_key(&host, port, &public_key_openssh).unwrap();

        // Third attempt succeeds end-to-end through jump -> target -> echo.
        let t = m
            .open(&cfg, &ResolvedSecrets::default(), "127.0.0.1", echo)
            .await
            .unwrap();
        echo_roundtrip(t.local_port()).await;
    }
}

#[tokio::test]
async fn ssh_jump_host_with_password_and_key_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let echo = start_echo_server().await;
    let jump_port = start_ssh_server(&KEYS.host1).await;
    let target_port = start_ssh_server(&KEYS.host_ecdsa).await;
    let key_file = user_key_file(dir.path(), "id_enc", &KEYS.user_encrypted);

    let m = manager(dir.path());
    m.trust_host_key("127.0.0.1", jump_port, &KEYS.host1_pub)
        .unwrap();
    let target_pub = KEYS.host_ecdsa.public_key().to_openssh().unwrap();
    m.trust_host_key("127.0.0.1", target_port, &target_pub)
        .unwrap();

    let mut cfg = ssh_cfg(target_port);
    cfg.private_key_path = Some(key_file);
    cfg.jump_host = Some(SshJumpConfig {
        host: "127.0.0.1".into(),
        port: jump_port,
        username: "u".into(),
        private_key_path: None,
        use_agent: false,
    });
    let secrets = ResolvedSecrets {
        jump_ssh_password: Some("pw".into()),
        ssh_passphrase: Some(USER_KEY_ENCRYPTED_PASSPHRASE.into()),
        ..Default::default()
    };
    let t = m.open(&cfg, &secrets, "127.0.0.1", echo).await.unwrap();
    echo_roundtrip(t.local_port()).await;
}

#[tokio::test]
async fn ssh_jump_host_rejects_mismatched_target_key() {
    let dir = tempfile::tempdir().unwrap();
    let echo = start_echo_server().await;
    let jump_port = start_ssh_server(&KEYS.host1).await;
    let target_port = start_ssh_server(&KEYS.host_ecdsa).await;

    let m = manager(dir.path());
    m.trust_host_key("127.0.0.1", jump_port, &KEYS.host1_pub)
        .unwrap();
    // Trust the WRONG key for target_port.
    m.trust_host_key("127.0.0.1", target_port, &KEYS.host2_pub)
        .unwrap();

    let mut cfg = ssh_cfg(target_port);
    cfg.jump_host = Some(SshJumpConfig {
        host: "127.0.0.1".into(),
        port: jump_port,
        username: "u".into(),
        private_key_path: None,
        use_agent: false,
    });
    let secrets = ResolvedSecrets {
        jump_ssh_password: Some("pw".into()),
        ssh_password: Some("pw".into()),
        ..Default::default()
    };
    let err = m.open(&cfg, &secrets, "127.0.0.1", echo).await.unwrap_err();
    assert!(
        matches!(err, MantaError::SshHostKeyMismatch { port, .. } if port == target_port),
        "{err:?}"
    );
}

#[test]
fn render_tunnel_command_replaces_all_placeholders() {
    assert_eq!(
        render_tunnel_command(
            "kubectl port-forward svc/{remote_host} {local_port}:{remote_port}",
            15432,
            "postgres",
            5432
        ),
        "kubectl port-forward svc/postgres 15432:5432"
    );
}

#[tokio::test]
async fn open_for_connection_rejects_both_ssh_and_command() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path());
    let mut cfg = ConnectionConfig::new("both", EngineKind::Postgres, EnvTag::Local);
    cfg.ssh = Some(ssh_cfg(22));
    cfg.tunnel_command = Some(TunnelCommandConfig {
        command: "echo {local_port}".into(),
        local_port: None,
        ready_timeout_secs: 2,
    });
    let err = m
        .open_for_connection(&cfg, &ResolvedSecrets::default(), "db", 5432)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("only one tunnel mode"), "{err}");
}

#[cfg(unix)]
#[tokio::test]
async fn custom_command_tunnel_ephemeral_port_forwards_and_cleans_up_on_drop() {
    let echo = start_echo_server().await;
    // Python TCP forwarder reading placeholders, spawned via `sh -c`.
    let py = "python3 -c 'import socket,sys,threading
s=socket.socket()
s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
s.bind((\"127.0.0.1\",int(sys.argv[1])))
s.listen(8)
def pipe(a,b):
 try:
  while True:
   d=a.recv(4096)
   if not d: break
   b.sendall(d)
 except Exception: pass
 finally: a.close(); b.close()
while True:
 c,_=s.accept()
 u=socket.create_connection((sys.argv[2],int(sys.argv[3])))
 threading.Thread(target=pipe,args=(c,u),daemon=True).start()
 threading.Thread(target=pipe,args=(u,c),daemon=True).start()' {local_port} {remote_host} {remote_port}";

    let cmd = TunnelCommandConfig {
        command: py.into(),
        local_port: None,
        ready_timeout_secs: 5,
    };
    let tunnel = open_command_tunnel(&cmd, "127.0.0.1", echo).await.unwrap();
    let port = tunnel.local_port();
    echo_roundtrip(port).await;

    drop(tunnel);
    // Process group kill should release the port quickly.
    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if TcpStream::connect(("127.0.0.1", port)).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    assert!(closed.is_ok(), "command tunnel port {port} stayed open after drop");

    // Fixed local_port + MANTA_* environment variables work without `{local_port}` placeholder.
    let fixed_probe = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let fixed_port = fixed_probe.local_addr().unwrap().port();
    drop(fixed_probe);
    let env_py = "python3 -c 'import os,socket,threading
s=socket.socket()
s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
s.bind((\"127.0.0.1\",int(os.environ[\"MANTA_LOCAL_PORT\"])))
s.listen(8)
def pipe(a,b):
 try:
  while True:
   d=a.recv(4096)
   if not d: break
   b.sendall(d)
 except Exception: pass
 finally: a.close(); b.close()
while True:
 c,_=s.accept()
 u=socket.create_connection((os.environ[\"MANTA_REMOTE_HOST\"],int(os.environ[\"MANTA_REMOTE_PORT\"])))
 threading.Thread(target=pipe,args=(c,u),daemon=True).start()
 threading.Thread(target=pipe,args=(u,c),daemon=True).start()'";
    let fixed_cmd = TunnelCommandConfig {
        command: env_py.into(),
        local_port: Some(fixed_port),
        ready_timeout_secs: 5,
    };
    let tunnel = open_command_tunnel(&fixed_cmd, "127.0.0.1", echo)
        .await
        .unwrap();
    assert_eq!(tunnel.local_port(), fixed_port);
    echo_roundtrip(fixed_port).await;
    drop(tunnel);
}

#[cfg(unix)]
#[tokio::test]
async fn custom_command_tunnel_early_exit_and_timeout_and_validation() {
    // Empty command.
    let err = open_command_tunnel(
        &TunnelCommandConfig {
            command: "   ".into(),
            local_port: Some(15432),
            ready_timeout_secs: 2,
        },
        "db",
        5432,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("empty"), "{err}");

    // Missing both fixed port and {local_port}.
    let err = open_command_tunnel(
        &TunnelCommandConfig {
            command: "sleep 1".into(),
            local_port: None,
            ready_timeout_secs: 2,
        },
        "db",
        5432,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("{local_port}"), "{err}");

    // Early exit reports stderr.
    let err = open_command_tunnel(
        &TunnelCommandConfig {
            command: "echo 'boom from tunnel' >&2; exit 7".into(),
            local_port: None,
            ready_timeout_secs: 5,
        },
        "db",
        5432,
    )
    .await
    .unwrap_err();
    // Wait: needs {local_port} placeholder since local_port is None.
    assert!(err.to_string().contains("{local_port}"), "{err}");

    let err = open_command_tunnel(
        &TunnelCommandConfig {
            command: "echo 'boom from tunnel {local_port}' >&2; exit 7".into(),
            local_port: None,
            ready_timeout_secs: 5,
        },
        "db",
        5432,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("boom from tunnel"), "{err}");

    // Timeout when command never opens the port.
    let err = open_command_tunnel(
        &TunnelCommandConfig {
            command: "echo 'still starting {local_port}' >&2; sleep 30".into(),
            local_port: None,
            ready_timeout_secs: 1,
        },
        "db",
        5432,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("within 1s"), "{err}");
    assert!(err.to_string().contains("still starting"), "{err}");
}

/// `cmd /C` starts the real tunnel tool as its child; dropping the tunnel must stop that
/// grandchild too, or it keeps the local port (and the stderr pipe) open forever.
#[cfg(windows)]
#[tokio::test]
async fn windows_command_tunnel_drop_kills_the_whole_tree() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("listen.ps1");
    std::fs::write(
        &script,
        "$l=[Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback,[int]$env:MANTA_LOCAL_PORT)\n\
         $l.Start()\nStart-Sleep 60\n",
    )
    .unwrap();
    let cmd = TunnelCommandConfig {
        command: format!(
            "powershell -NoProfile -ExecutionPolicy Bypass -File {} {{local_port}}",
            script.display()
        ),
        local_port: None,
        ready_timeout_secs: 30,
    };
    let tunnel = open_command_tunnel(&cmd, "127.0.0.1", 1).await.unwrap();
    let port = tunnel.local_port();
    drop(tunnel);
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if TcpStream::connect(("127.0.0.1", port)).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(closed.is_ok(), "command tunnel port {port} stayed open after drop");
}
