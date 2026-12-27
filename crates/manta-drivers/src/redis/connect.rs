//! Connections to one Redis server: dialing, one shared connection per database, and retries.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use ::redis::aio::{AsyncStream, MultiplexedConnection};
use ::redis::{
    AsyncConnectionConfig, Cmd, ErrorKind, Pipeline, RedisConnectionInfo, RedisError, RedisResult,
    ServerError, Value,
};
use manta_core::connection::{ConnectionConfig, ResolvedSecrets};
use manta_core::keyvalue::{KvBytes, MAYBE_SAVED};
use manta_core::{MantaError, Result};
use rustls::pki_types::ServerName;
use socket2::{SockRef, TcpKeepalive};
use tokio::net::TcpStream;
use tokio::task::{AbortHandle, Id};
use tokio_rustls::TlsConnector;

use crate::ssh::{ActiveTunnel, SshTunnelManager};
use crate::tls::build_rustls_config;

const DEFAULT_REDIS_PORT: u16 = 6379;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);

/// How servers refuse a login, without the parts that can repeat what the client sent.
const LOGIN_REFUSALS: [&str; 7] = [
    "WRONGPASS invalid username-password pair or user is disabled",
    "ERR invalid password",
    "ERR AUTH <password> called without any password configured for the default user",
    "ERR Client sent AUTH, but no password is set",
    "ERR unknown command",
    "ERR max number of clients reached",
    "DENIED Redis is running in protected mode",
];

/// What a server that closes a new connection answers to its first command.
const CLOSING_REFUSALS: [&str; 2] = ["ERR max number of clients reached", "DENIED "];

/// Opens connections with the user's settings.
pub(super) struct Connector {
    cfg: ConnectionConfig,
    secrets: ResolvedSecrets,
    tunnel: Option<ActiveTunnel>,
    /// The tasks that drive the open connections.
    drivers: Mutex<Vec<AbortHandle>>,
}

/// A connection and the task that drives it.
#[derive(Clone)]
struct Driven {
    conn: MultiplexedConnection,
    driver: AbortHandle,
}

impl Connector {
    pub async fn new(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: &SshTunnelManager,
    ) -> Result<Self> {
        if let Some(why) = cfg.kv_topology().unsupported() {
            return Err(MantaError::Unsupported(why.into()));
        }
        if let Some((_, why)) = cfg.topology_problems().into_iter().next() {
            return Err(MantaError::Unsupported(why));
        }
        let port = cfg.port.unwrap_or(DEFAULT_REDIS_PORT);
        Ok(Self {
            tunnel: ssh.open_for_connection(cfg, secrets, &redis_host(cfg), port).await?,
            cfg: cfg.clone(),
            secrets: secrets.clone(),
            drivers: Mutex::default(),
        })
    }

    /// Opens a new connection with `db` selected.
    pub async fn dial(&self, db: u32) -> Result<MultiplexedConnection> {
        Ok(self.open(db).await?.conn)
    }

    async fn open(&self, db: u32) -> Result<Driven> {
        let host = redis_host(&self.cfg);
        let addr = match &self.tunnel {
            Some(t) => format!("127.0.0.1:{}", t.local_port()),
            None => format!("{host}:{}", self.cfg.port.unwrap_or(DEFAULT_REDIS_PORT)),
        };
        tokio::time::timeout(CONNECT_TIMEOUT, self.handshake(host, &addr, db))
            .await
            .map_err(|_| MantaError::Connection(format!("Redis connect timed out: {addr}")))?
    }

    /// TCP (or TLS), `AUTH`, `SELECT` and `CLIENT SETNAME`.
    async fn handshake(&self, host: String, addr: &str, db: u32) -> Result<Driven> {
        let tcp = TcpStream::connect(addr)
            .await
            .map_err(|e| MantaError::Connection(format!("Redis connect failed ({addr}): {e}")))?;
        let _ = tcp.set_nodelay(true);
        let _ = keep_alive(&tcp);

        let stream: Pin<Box<dyn AsyncStream + Send>> = if self.cfg.tls.enabled {
            let key = self.secrets.tls_client_key_pem.as_deref();
            let tls_cfg = build_rustls_config(&self.cfg.tls, key)?;
            let connector = TlsConnector::from(Arc::new(tls_cfg));
            let server_name = ServerName::try_from(host.clone())
                .map_err(|_| MantaError::Connection(format!("invalid TLS host '{host}'")))?;
            let tls = connector
                .connect(server_name, tcp)
                .await
                .map_err(|e| MantaError::Connection(format!("Redis TLS handshake failed: {e}")))?;
            Box::pin(tls)
        } else {
            Box::pin(tcp)
        };

        // Without `CLIENT SETINFO`, which servers before 7.2 do not know.
        let mut info = RedisConnectionInfo::default().set_db(0).set_skip_set_lib_name();
        if let Some(pass) = self.secrets.password.as_deref().filter(|p| !p.is_empty()) {
            info = info.set_password(pass);
            let username = self.cfg.username.as_deref().map(str::trim);
            if let Some(user) = username.filter(|u| !u.is_empty()) {
                info = info.set_username(user);
            }
        }
        let config = AsyncConnectionConfig::new().set_response_timeout(Some(RESPONSE_TIMEOUT));
        let (mut conn, driver) = MultiplexedConnection::new_with_config(&info, stream, config)
            .await
            .map_err(login_error)?;
        let driver = tokio::spawn(driver).abort_handle();
        {
            let mut drivers = lock(&self.drivers);
            drivers.retain(|d| !d.is_finished());
            drivers.push(driver.clone());
        }
        let mut naming = conn.clone();
        let select = async {
            match db {
                0 => Ok(()),
                _ => ::redis::cmd("SELECT").arg(db).exec_async(&mut conn).await,
            }
        };
        // The dashboard finds Manta's own connections by this name.
        let mut name = ::redis::cmd("CLIENT");
        name.arg("SETNAME").arg("manta");
        // Both are sent at once. `SELECT` goes first, so it gets the refusal of a server that
        // closes the connection.
        let (selected, named) = tokio::join!(select, name.exec_async(&mut naming));
        let closed = |e: &RedisError| {
            let reply = error_reply(e).unwrap_or_default();
            connection_failed(e) || CLOSING_REFUSALS.iter().any(|r| reply.starts_with(r))
        };
        // A connection works without a name.
        let named = named.or_else(|e| if closed(&e) { Err(e) } else { Ok(()) });
        selected.and(named).map_err(|e| hide_password(redis_error(e), &self.secrets))?;
        Ok(Driven { conn, driver })
    }
}

/// One shared connection per database, opened on first use.
pub(super) struct Pool {
    connector: Connector,
    shared: Mutex<HashMap<u32, Driven>>,
}

/// Takes a connection out of [`Pool::shared`] when dropped while `armed`. Callers that already
/// use the connection keep it.
struct Forget<'a> {
    shared: &'a Mutex<HashMap<u32, Driven>>,
    db: u32,
    driver: Id,
    armed: bool,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut shared = lock(self.shared);
        if shared.get(&self.db).is_some_and(|c| c.driver.id() == self.driver) {
            shared.remove(&self.db);
        }
    }
}

impl Pool {
    pub fn new(connector: Connector) -> Self {
        Self {
            connector,
            shared: Mutex::default(),
        }
    }

    /// Runs a command that changes nothing. It is sent once more if the connection drops.
    pub async fn read(&self, db: u32, cmd: &Cmd) -> Result<Value> {
        self.read_with(db, |conn| run(conn, cmd)).await
    }

    /// Runs a command that may change data. It is never sent twice.
    pub async fn write(&self, db: u32, cmd: &Cmd) -> Result<Value> {
        // A dropped write keeps its connection. On a new one, the next write could overtake it.
        self.attempt(db, false, |conn| run(conn, cmd)).await?.map_err(write_error)
    }

    /// Like [`Self::read`], for a pipeline.
    pub async fn read_pipe(&self, db: u32, pipe: &Pipeline) -> Result<Vec<Value>> {
        self.read_with(db, |mut conn| async move { pipe.query_async(&mut conn).await }).await
    }

    /// Like [`Self::write`], for a pipeline.
    pub async fn write_pipe(&self, db: u32, pipe: &Pipeline) -> Result<Vec<Value>> {
        let send = |mut conn| async move { pipe.query_async(&mut conn).await };
        self.attempt(db, false, send).await?.map_err(write_error)
    }

    /// A new connection that nothing else uses. It closes when dropped.
    pub async fn dedicated(&self, db: u32) -> Result<MultiplexedConnection> {
        self.connector.dial(db).await
    }

    pub fn close(&self) {
        lock(&self.shared).clear();
        for driver in lock(&self.connector.drivers).drain(..) {
            driver.abort();
        }
    }

    async fn read_with<T, F>(
        &self,
        db: u32,
        send: impl Fn(MultiplexedConnection) -> F,
    ) -> Result<T>
    where
        F: Future<Output = RedisResult<T>>,
    {
        let mut result = self.attempt(db, true, &send).await?;
        if matches!(&result, Err(e) if e.is_io_error() && !e.is_timeout()) {
            result = self.attempt(db, true, &send).await?;
        }
        result.map_err(redis_error)
    }

    /// Calls `send` with the connection of `db`, and forgets that connection if it fails. With
    /// `forget_on_drop`, also if the caller stops waiting: the connection may be dead, and later
    /// commands would wait behind this one. The outer error means that nothing was sent.
    async fn attempt<T, F>(
        &self,
        db: u32,
        forget_on_drop: bool,
        send: impl Fn(MultiplexedConnection) -> F,
    ) -> Result<RedisResult<T>>
    where
        F: Future<Output = RedisResult<T>>,
    {
        let live = lock(&self.shared).get(&db).filter(|c| !c.driver.is_finished()).cloned();
        let used = match live {
            Some(live) => live,
            // Two first users may both dial. The map keeps the last connection, and the other
            // one closes after its command.
            None => {
                let opened = self.connector.open(db).await?;
                lock(&self.shared).insert(db, opened.clone());
                opened
            }
        };
        let mut forget = Forget {
            shared: &self.shared,
            db,
            driver: used.driver.id(),
            armed: forget_on_drop,
        };
        let result = send(used.conn).await;
        forget.armed = result.as_ref().is_err_and(connection_failed);
        Ok(result)
    }
}

/// Unlike `Cmd::query_async`, keeps errors inside an array reply in their places.
pub(super) async fn run(mut conn: MultiplexedConnection, cmd: &Cmd) -> RedisResult<Value> {
    match conn.send_packed_command(cmd).await? {
        Value::ServerError(e) => Err(e.into()),
        reply => Ok(reply),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Makes the system close an idle connection about 30 s after its peer went silent.
fn keep_alive(tcp: &TcpStream) -> std::io::Result<()> {
    let probes = TcpKeepalive::new()
        .with_time(Duration::from_secs(15))
        .with_interval(Duration::from_secs(5))
        .with_retries(3);
    SockRef::from(tcp).set_tcp_keepalive(&probes)
}

fn redis_host(cfg: &ConnectionConfig) -> String {
    cfg.host
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .unwrap_or("127.0.0.1")
        .to_string()
}

pub(super) fn command(args: &[KvBytes]) -> Cmd {
    let mut cmd = Cmd::new();
    for arg in args {
        cmd.arg(&arg.0);
    }
    cmd
}

/// The connection dropped, timed out, or sent something that is not a reply.
fn connection_failed(e: &RedisError) -> bool {
    e.is_io_error() || e.is_unrecoverable_error()
}

/// The server's own words. The library prints `ERR` as a type name.
pub(super) fn server_message(code: &str, detail: Option<&str>) -> String {
    match detail {
        Some(detail) => format!("{code} {detail}"),
        None => code.to_string(),
    }
}

fn error_reply(e: &RedisError) -> Option<String> {
    let from_server = |e: &ServerError| server_message(e.code(), e.details());
    match e.clone().into_server_errors() {
        Some(errors) => errors.first().map(|(_, e)| from_server(e)),
        None => e.code().map(|code| server_message(code, e.detail())),
    }
}

/// An error from `AUTH`. Servers can repeat its arguments, whole or cut off, so their own words
/// are never shown.
fn login_error(e: RedisError) -> MantaError {
    if e.is_io_error() {
        return redis_error(e);
    }
    let reply = error_reply(&e).unwrap_or_default();
    match LOGIN_REFUSALS.iter().find(|known| reply.starts_with(**known)) {
        Some(known) => MantaError::Auth(known.to_string()),
        None => hidden_answer(),
    }
}

/// Replaces an error in which the server repeats the password.
pub(super) fn hide_password(e: MantaError, secrets: &ResolvedSecrets) -> MantaError {
    let password = secrets.password.as_deref().filter(|p| !p.is_empty());
    match &e {
        MantaError::Auth(m) | MantaError::Driver(m)
            if password.is_some_and(|p| m.contains(p)) && !LOGIN_REFUSALS.contains(&m.as_str()) =>
        {
            hidden_answer()
        }
        _ => e,
    }
}

fn hidden_answer() -> MantaError {
    MantaError::Auth(
        "the server refused the login. Its answer is not shown because it may contain the password"
            .into(),
    )
}

pub(super) fn redis_error(e: RedisError) -> MantaError {
    match error_reply(&e) {
        Some(m)
            if e.kind() == ErrorKind::AuthenticationFailed
                || ["NOAUTH", "WRONGPASS", "NOPERM"].iter().any(|code| m.starts_with(code)) =>
        {
            MantaError::Auth(m)
        }
        Some(m) => MantaError::Driver(m),
        None if connection_failed(&e) => {
            MantaError::Connection(format!("Redis connection failed: {e}"))
        }
        None => MantaError::Driver(e.to_string()),
    }
}

/// [`redis_error`] for a command that may have run although its reply never came.
pub(super) fn write_error(e: RedisError) -> MantaError {
    if connection_failed(&e) {
        return MantaError::Connection(format!(
            "Redis connection failed: {e}. The result is unknown: the change {MAYBE_SAVED}. \
             Refresh to check before you try again"
        ));
    }
    redis_error(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn a_silent_peer_is_found_in_half_a_minute() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        keep_alive(&tcp).unwrap();
        let socket = SockRef::from(&tcp);
        assert!(socket.keepalive().unwrap());
        let probes = socket.tcp_keepalive_interval().unwrap()
            * socket.tcp_keepalive_retries().unwrap();
        assert_eq!(socket.tcp_keepalive_time().unwrap() + probes, Duration::from_secs(30));
    }
}
