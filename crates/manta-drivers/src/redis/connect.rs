//! Connections to one Redis server, which Sentinel may choose: dialing, one shared connection per
//! database, and retries.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use ::redis::aio::{AsyncStream, MultiplexedConnection};
use ::redis::{
    AsyncConnectionConfig, Cmd, ErrorKind, Pipeline, RedisConnectionInfo, RedisError, RedisResult,
    ServerError, Value, cmd, from_redis_value,
};
use manta_core::connection::{ConnectionConfig, EngineOptions, ResolvedSecrets};
use manta_core::keyvalue::{KvBytes, KvTopology, MAYBE_SAVED, parse_node};
use manta_core::{MantaError, Result};
use rustls::pki_types::ServerName;
use socket2::{SockRef, TcpKeepalive};
use tokio::net::TcpStream;
use tokio::task::{AbortHandle, Id};
use tokio_rustls::TlsConnector;

use crate::ssh::{ActiveTunnel, SshTunnelManager};
use crate::tls::build_rustls_config;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// For the whole exchange with one Sentinel.
const SENTINEL_TIMEOUT: Duration = Duration::from_secs(5);
/// How long to wait for a failover before every Sentinel is asked once more.
const FAILOVER_WAIT: Duration = Duration::from_secs(1);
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

/// The label of `sentinel_uses_auth` in the connection form.
const SENTINEL_LOGIN: &str = "Sign in to the Sentinels with the same user and password";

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

type Address = (String, u16);

/// The address of the primary that Sentinel named last. Always `None` without Sentinel.
pub(super) type Primary = Arc<Mutex<Option<Address>>>;

/// A connection and the task that drives it.
#[derive(Clone)]
struct Driven {
    conn: MultiplexedConnection,
    driver: AbortHandle,
    named: Option<Named>,
}

/// The primary that a connection goes to, and the Sentinel that named it.
#[derive(Clone)]
struct Named {
    primary: Address,
    sentinel: Address,
}

impl Connector {
    pub async fn new(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: &SshTunnelManager,
    ) -> Result<Self> {
        let mut connector = Self::without_tunnel(cfg, secrets)?;
        let (host, port) = first_node(cfg);
        connector.tunnel = ssh.open_for_connection(cfg, secrets, &host, port).await?;
        Ok(connector)
    }

    /// Refuses settings that cannot work.
    fn without_tunnel(cfg: &ConnectionConfig, secrets: &ResolvedSecrets) -> Result<Self> {
        if let Some(why) = cfg.kv_topology().unsupported() {
            return Err(MantaError::Unsupported(why.into()));
        }
        if let Some((_, why)) = cfg.topology_problems().into_iter().next() {
            return Err(MantaError::Unsupported(why));
        }
        Ok(Self {
            tunnel: None,
            cfg: cfg.clone(),
            secrets: secrets.clone(),
            drivers: Mutex::default(),
        })
    }

    fn uses_sentinel(&self) -> bool {
        self.cfg.kv_topology() == KvTopology::Sentinel
    }

    /// Opens a new connection with `db` selected.
    async fn open(&self, db: u32) -> Result<Driven> {
        if self.uses_sentinel() {
            return Ok(self.open_primary(db).await?.1);
        }
        let (host, port) = first_node(&self.cfg);
        let addr = match &self.tunnel {
            Some(t) => format!("127.0.0.1:{}", t.local_port()),
            None => format!("{host}:{port}"),
        };
        within(CONNECT_TIMEOUT, &addr, self.handshake(host, &addr, db, true)).await
    }

    /// Asks one Sentinel after the other, and connects to the primary it names. During a failover
    /// none of them may lead to one, so all are asked twice.
    async fn open_primary(&self, db: u32) -> Result<(Address, Driven)> {
        let mut waited = false;
        loop {
            let mut failures = Vec::new();
            let mut unknown = false;
            // The servers that were named, and why each cannot be used.
            let mut unusable: HashMap<Address, String> = HashMap::new();
            for sentinel in self.sentinels() {
                let why = match self.ask(&sentinel).await {
                    Err(e) => error_text(e),
                    Ok(None) => {
                        unknown = true;
                        "it does not know this name".into()
                    }
                    Ok(Some(primary)) => {
                        if !unusable.contains_key(&primary) {
                            match self.open_if_primary(&primary, db).await {
                                Ok(opened) => {
                                    let named = Named { primary: primary.clone(), sentinel };
                                    return Ok((primary, Driven { named: Some(named), ..opened }));
                                }
                                // The other Sentinels know no other password.
                                Err(e @ MantaError::Auth(_)) => return Err(e),
                                Err(e) => drop(unusable.insert(primary.clone(), error_text(e))),
                            }
                        }
                        let (host, port) = &primary;
                        format!("it names {host}:{port}: {}", unusable[&primary])
                    }
                };
                failures.push(format!("{}:{}: {why}", sentinel.0, sentinel.1));
            }
            if waited || unusable.is_empty() {
                let name = self.master_name();
                let what = match unknown && unusable.is_empty() {
                    true => format!("Unknown master name “{name}”"),
                    false => format!("Sentinel led to no primary for “{name}”"),
                };
                let why = failures.join(". ");
                return Err(MantaError::Connection(format!("{what}. {why}")));
            }
            waited = true;
            tokio::time::sleep(FAILOVER_WAIT).await;
        }
    }

    fn sentinels(&self) -> Vec<Address> {
        let mut nodes = vec![first_node(&self.cfg)];
        if let Some(EngineOptions::Redis { extra_nodes, .. }) = &self.cfg.engine_options {
            let port = KvTopology::Sentinel.default_port();
            // A variable without a value cannot be parsed. Connecting to it fails and names it.
            let parse = |node: &String| parse_node(node, port).unwrap_or((node.clone(), port));
            nodes.extend(extra_nodes.iter().map(parse));
        }
        nodes
    }

    fn master_name(&self) -> &str {
        match &self.cfg.engine_options {
            Some(EngineOptions::Redis { sentinel_master: Some(name), .. }) => name.trim(),
            _ => "",
        }
    }

    /// The primary that `sentinel` names, or `None` if it does not know the master name.
    async fn ask(&self, sentinel: &Address) -> Result<Option<Address>> {
        let login = matches!(
            self.cfg.engine_options,
            Some(EngineOptions::Redis { sentinel_uses_auth: true, .. })
        );
        let addr = format!("{}:{}", sentinel.0, sentinel.1);
        let exchange = async {
            let conn = self.handshake(sentinel.0.clone(), &addr, 0, login).await?.conn;
            let mut question = cmd("SENTINEL");
            question.arg("GET-MASTER-ADDR-BY-NAME").arg(self.master_name());
            let reply = run(conn, &question).await;
            reply.map_err(|e| hide_password(redis_error(e), &self.secrets))
        };
        match within(SENTINEL_TIMEOUT, &addr, exchange).await {
            Err(MantaError::Auth(m)) if !login && m.starts_with("NOAUTH") => {
                Err(MantaError::Auth(format!("{m} Turn on “{SENTINEL_LOGIN}”")))
            }
            reply => from_redis_value(reply?).map_err(|e| redis_error(e.into())),
        }
    }

    /// Opens a connection to `primary`, unless the server says that it is none.
    async fn open_if_primary(&self, primary: &Address, db: u32) -> Result<Driven> {
        let (host, port) = primary;
        let addr = format!("{host}:{port}");
        let connect = async {
            let opened = self.handshake(host.clone(), &addr, db, true).await?;
            let reply = run(opened.conn.clone(), &cmd("ROLE"))
                .await
                .map_err(|e| hide_password(redis_error(e), &self.secrets))?;
            let role = match reply {
                Value::Array(parts) => parts.into_iter().next().unwrap_or(Value::Nil),
                other => other,
            };
            let role: String = from_redis_value(role).map_err(|e| redis_error(e.into()))?;
            match role.as_str() {
                "master" => Ok(opened),
                _ => Err(MantaError::Connection(format!("its role is {role}, not master"))),
            }
        };
        within(CONNECT_TIMEOUT, &addr, connect).await
    }

    /// Whether the Sentinel that named the server of `conn` still does. True without Sentinel.
    async fn is_still_primary(&self, conn: &Driven) -> bool {
        let Some(named) = &conn.named else {
            return true;
        };
        matches!(self.ask(&named.sentinel).await, Ok(Some(now)) if now == named.primary)
    }

    /// TCP (or TLS), `AUTH` if `login`, `SELECT` and `CLIENT SETNAME`.
    async fn handshake(&self, host: String, addr: &str, db: u32, login: bool) -> Result<Driven> {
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
        if let Some(pass) = self.secrets.password.as_deref().filter(|p| login && !p.is_empty()) {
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
        Ok(Driven { conn, driver, named: None })
    }
}

/// The address of the primary that Sentinel names for `cfg`, for clients other than the driver.
pub async fn resolve_primary(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
) -> Result<(String, u16)> {
    Ok(Connector::without_tunnel(cfg, secrets)?.open_primary(0).await?.0)
}

/// One shared connection per database, opened on first use.
pub(super) struct Pool {
    connector: Connector,
    shared: Mutex<HashMap<u32, Driven>>,
    pub(super) primary: Primary,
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
            primary: Primary::default(),
        }
    }

    /// Runs a command that changes nothing. It is sent once more if the connection drops.
    pub async fn read(&self, db: u32, cmd: &Cmd) -> Result<Value> {
        self.read_with(db, |conn| run(conn, cmd)).await
    }

    /// Runs a command that may change data. It is never sent twice.
    pub async fn write(&self, db: u32, cmd: &Cmd) -> Result<Value> {
        // A dropped write keeps its connection. On a new one, the next write could overtake it.
        let reply = self.attempt(db, false, |conn| run(conn, cmd)).await?;
        reply.map_err(|e| self.after_demotion(write_error(e)))
    }

    /// Like [`Self::read`], for a pipeline.
    pub async fn read_pipe(&self, db: u32, pipe: &Pipeline) -> Result<Vec<Value>> {
        self.read_with(db, |mut conn| async move { pipe.query_async(&mut conn).await }).await
    }

    /// Like [`Self::write`], for a pipeline.
    pub async fn write_pipe(&self, db: u32, pipe: &Pipeline) -> Result<Vec<Value>> {
        let send = |mut conn| async move { pipe.query_async(&mut conn).await };
        let replies: Vec<Value> = self.attempt(db, false, send).await?.map_err(write_error)?;
        let refused = |r: &Value| matches!(r, Value::ServerError(e) if e.code() == "READONLY");
        if self.connector.uses_sentinel() && replies.iter().any(refused) {
            lock(&self.shared).clear();
            // Otherwise the caller counts what was written before.
            if replies.iter().all(refused) {
                return Err(not_primary());
            }
        }
        Ok(replies)
    }

    /// Explains the error of a write that was refused because the server is no longer the primary.
    /// Forgets the shared connections then, so that the next command asks Sentinel.
    pub fn after_demotion(&self, e: MantaError) -> MantaError {
        match &e {
            // The second one comes from `EXEC`, if the server had already queued the commands.
            MantaError::Driver(m)
                if self.connector.uses_sentinel()
                    && (m.starts_with("READONLY")
                        || m.starts_with("EXECABORT") && m.contains("READONLY"))
                    && !m.contains(MAYBE_SAVED) =>
            {
                lock(&self.shared).clear();
                not_primary()
            }
            _ => e,
        }
    }

    /// A new connection that nothing else uses. It closes when dropped.
    pub async fn dedicated(&self, db: u32) -> Result<MultiplexedConnection> {
        Ok(self.open(db).await?.conn)
    }

    /// Opens a connection, and forgets the shared ones to a server that is no longer the primary.
    async fn open(&self, db: u32) -> Result<Driven> {
        let opened = self.connector.open(db).await?;
        if let Some(named) = &opened.named {
            *lock(&self.primary) = Some(named.primary.clone());
            let same = |c: &Driven| c.named.as_ref().is_some_and(|n| n.primary == named.primary);
            lock(&self.shared).retain(|_, c| same(c));
        }
        Ok(opened)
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

    /// Calls `send` with the connection of `db`, and forgets that connection if it fails. A read
    /// forgets it also if the caller stops waiting: the connection may be dead, and later commands
    /// would wait behind this one. The outer error means that nothing was sent.
    ///
    /// Before a write, Sentinel is asked whether the server is still the primary. After a failover
    /// the old one accepts writes for about 10 s more, and then drops them.
    async fn attempt<T, F>(
        &self,
        db: u32,
        is_read: bool,
        send: impl Fn(MultiplexedConnection) -> F,
    ) -> Result<RedisResult<T>>
    where
        F: Future<Output = RedisResult<T>>,
    {
        let live = lock(&self.shared).get(&db).filter(|c| !c.driver.is_finished()).cloned();
        let used = match live {
            Some(live) if is_read || self.connector.is_still_primary(&live).await => live,
            // Two first users may both dial. The map keeps the last connection, and the other
            // one closes after its command.
            old => {
                let opened = self.open(db).await?;
                lock(&self.shared).insert(db, opened.clone());
                let primary = |c: &Driven| c.named.as_ref().map(|n| n.primary.clone());
                if old.is_some_and(|old| primary(&old) != primary(&opened)) {
                    return Err(not_primary());
                }
                opened
            }
        };
        let mut forget = Forget {
            shared: &self.shared,
            db,
            driver: used.driver.id(),
            armed: is_read,
        };
        let result = send(used.conn).await;
        forget.armed = result.as_ref().is_err_and(connection_failed);
        Ok(result)
    }
}

/// The user decides about the write again, because the new primary may lack the last changes.
fn not_primary() -> MantaError {
    MantaError::Connection(
        "the server is no longer the primary, so this was not written. Changes from the seconds \
         before may be lost too. Refresh, then try again"
            .into(),
    )
}

/// The cursor of a scan means nothing on another server: keys would be left out.
pub(super) fn other_server() -> MantaError {
    MantaError::Connection(
        "another server has become the primary, so this scan cannot go on. Refresh to start again"
            .into(),
    )
}

async fn within<T>(
    limit: Duration,
    addr: &str,
    connect: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout(limit, connect)
        .await
        .map_err(|_| MantaError::Connection(format!("Redis connect timed out: {addr}")))?
}

/// The message without the kind of error in front.
fn error_text(e: MantaError) -> String {
    match e {
        MantaError::Connection(m) | MantaError::Auth(m) | MantaError::Driver(m) => m,
        e => e.to_string(),
    }
}

/// Unlike `Cmd::query_async`, keeps errors inside an array reply in their places.
pub(super) async fn run(mut conn: MultiplexedConnection, cmd: &Cmd) -> RedisResult<Value> {
    match conn.send_packed_command(cmd).await? {
        Value::ServerError(e) => Err(e.into()),
        reply => Ok(reply),
    }
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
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

/// The server, or the first Sentinel.
fn first_node(cfg: &ConnectionConfig) -> Address {
    let host = cfg.host.as_deref().map(str::trim).filter(|h| !h.is_empty());
    let port = cfg.port.unwrap_or(cfg.kv_topology().default_port());
    (host.unwrap_or("127.0.0.1").to_string(), port)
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
    use manta_core::connection::{EngineKind, EngineOptions, EnvTag, SshConfig};
    use manta_core::driver::DriverAdapter;
    use manta_core::keyvalue::{
        KvApplyOutcome, KvDumpEntry, KvKeyChange, KvOp, KvReadRequest, KvScanRequest, KvTopology,
        KvType,
    };

    use super::*;
    use crate::redis::RedisDriver;
    use crate::redis::mock::{Mock, scan_reply, spawn_mock_redis};
    use crate::redis::tests::connect_with;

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

    const NO_DELAY: Duration = Duration::ZERO;
    const READONLY: &str = "-READONLY You can't write against a read only replica.\r\n";

    fn bulk(text: &str) -> String {
        format!("${}\r\n{text}\r\n", text.len())
    }

    /// Answers every `command` with `reply`.
    fn always(mock: &Mock, command: &'static str, reply: impl Into<Vec<u8>>) {
        let reply = reply.into();
        mock.script(move |c| (c[0] == command).then(|| (reply.clone(), NO_DELAY)));
    }

    /// Makes `sentinel` name `host` and `port` as the primary.
    fn name_primary(sentinel: &Mock, host: &str, port: u16) {
        always(sentinel, "SENTINEL", format!("*2\r\n{}{}", bulk(host), bulk(&port.to_string())));
    }

    /// A Sentinel that names the server on `port` as the primary.
    async fn sentinel_for(port: u16) -> (u16, Mock) {
        let (own_port, sentinel, _) = spawn_mock_redis().await;
        name_primary(&sentinel, "127.0.0.1", port);
        (own_port, sentinel)
    }

    async fn closed_port() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    }

    fn sentinel_options(others: &[u16], uses_auth: bool) -> EngineOptions {
        EngineOptions::Redis {
            topology: KvTopology::Sentinel,
            extra_nodes: others.iter().map(|port| format!("127.0.0.1:{port}")).collect(),
            sentinel_master: Some("mymaster".into()),
            sentinel_uses_auth: uses_auth,
            key_separator: None,
        }
    }

    async fn connect(sentinels: &[u16]) -> Result<RedisDriver> {
        let options = sentinel_options(&sentinels[1..], false);
        connect_with(sentinels[0], ResolvedSecrets::default(), Some(options)).await
    }

    async fn connect_error(sentinels: &[u16]) -> String {
        connect(sentinels).await.err().expect("no primary was found").to_string()
    }

    async fn get(drv: &RedisDriver, key: &str) -> String {
        drv.execute_read("db0", &format!("GET {key}"), None).await.unwrap().rows[0][0].to_string()
    }

    fn bytes(text: &str) -> KvBytes {
        KvBytes(text.into())
    }

    async fn save(drv: &RedisDriver) -> Result<KvApplyOutcome> {
        let op = KvOp::SetString { old: Some(bytes("alice")), new: bytes("bob") };
        let change =
            KvKeyChange { key: bytes("user:1"), expected: Some(KvType::String), ops: vec![op] };
        drv.kv_apply("db0", change).await
    }

    fn sent(mock: &Mock, command: &str) -> usize {
        mock.commands().iter().filter(|c| c[0] == command).count()
    }

    #[tokio::test]
    async fn skips_a_dead_sentinel() {
        let (port, server, _) = spawn_mock_redis().await;
        let (alive, sentinel) = sentinel_for(port).await;
        let drv = connect(&[closed_port().await, alive]).await.unwrap();
        assert_eq!(get(&drv, "user:1").await, "alice");
        assert_eq!(
            sentinel.commands()[1],
            ["SENTINEL", "GET-MASTER-ADDR-BY-NAME", "mymaster"]
        );
        assert_eq!(server.sessions()[0][..2], ["CLIENT SETNAME manta", "ROLE"]);
        assert_eq!(drv.kv_capabilities().await.unwrap().topology, KvTopology::Sentinel);

        let mut cfg = ConnectionConfig::new("s", EngineKind::Redis, EnvTag::Local);
        cfg.port = Some(closed_port().await);
        cfg.engine_options = Some(sentinel_options(&[alive], false));
        let found = resolve_primary(&cfg, &ResolvedSecrets::default()).await.unwrap();
        assert_eq!(found, ("127.0.0.1".to_string(), port));
    }

    #[tokio::test]
    async fn rejects_a_node_that_is_not_master() {
        let (old_port, old, _) = spawn_mock_redis().await;
        always(&old, "ROLE", "*2\r\n$5\r\nslave\r\n$1\r\nx\r\n");
        let (new_port, new, _) = spawn_mock_redis().await;
        let (late, _) = sentinel_for(old_port).await;
        let (right, _) = sentinel_for(new_port).await;
        let drv = connect(&[late, right]).await.unwrap();
        drv.execute_write("db0", "SET a 1").await.unwrap();
        assert_eq!((sent(&old, "SET"), sent(&new, "SET")), (0, 1));
    }

    #[tokio::test]
    async fn a_running_failover_is_waited_for_once() {
        let (port, server, _) = spawn_mock_redis().await;
        let (first, sentinel) = sentinel_for(port).await;
        let (second, _) = sentinel_for(port).await;
        let mut asked = 0;
        server.script(move |c| {
            (c[0] == "ROLE").then(|| {
                asked += 1;
                let role = if asked == 1 { "slave" } else { "master" };
                (format!("*1\r\n{}", bulk(role)).into(), NO_DELAY)
            })
        });
        connect(&[first, second]).await.unwrap();
        // Both Sentinels name one server, so it is tried once each time.
        assert_eq!((sent(&server, "ROLE"), sent(&sentinel, "SENTINEL")), (2, 2));

        always(&server, "ROLE", "*1\r\n$5\r\nslave\r\n");
        let error = connect_error(&[first, second]).await;
        assert_eq!(sent(&sentinel, "SENTINEL"), 4);
        for text in [format!(":{first}"), format!(":{second}"), format!(":{port}"), "slave".into()] {
            assert!(error.contains(&text), "{text}: {error}");
        }
    }

    #[tokio::test]
    async fn unknown_master_name_is_named_in_the_error() {
        const UNKNOWN: &str = "Unknown master name “mymaster”";
        let (first, sentinel, _) = spawn_mock_redis().await;
        always(&sentinel, "SENTINEL", "*-1\r\n");
        let dead = closed_port().await;
        let error = connect_error(&[first, dead]).await;
        assert!(error.contains(UNKNOWN), "{error}");
        for port in [first, dead] {
            assert!(error.contains(&format!("127.0.0.1:{port}: ")), "{error}");
        }
        // Waiting does not teach a Sentinel the name.
        assert_eq!(sent(&sentinel, "SENTINEL"), 1);

        // Not said when another Sentinel knows it, or when none answers.
        let (knows, _) = sentinel_for(closed_port().await).await;
        for sentinels in [[first, knows], [dead, dead]] {
            let error = connect_error(&sentinels).await;
            assert!(!error.contains(UNKNOWN), "{error}");
        }
    }

    #[tokio::test]
    async fn reconnect_asks_sentinel_again() {
        let (old_port, old, _) = spawn_mock_redis().await;
        let (new_port, new, _) = spawn_mock_redis().await;
        let (port, sentinel) = sentinel_for(old_port).await;
        let drv = connect(&[port]).await.unwrap();
        new.insert("user:1", "string", "from the new primary");
        name_primary(&sentinel, "127.0.0.1", new_port);
        old.hang_up_instead_of_replying("GET user:1");
        assert_eq!(get(&drv, "user:1").await, "from the new primary");
    }

    #[tokio::test]
    async fn a_demoted_server_is_left_and_the_write_is_not_sent_again() {
        type Write = for<'a> fn(&'a RedisDriver) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>>;
        let writes: [(&str, &str, Write); 5] = [
            ("SET", READONLY, |d| Box::pin(async { d.execute_write("db0", "SET a 1").await.map(drop) })),
            ("UNLINK", READONLY, |d| {
                Box::pin(async { d.kv_delete("db0", &[bytes("a"), bytes("b")]).await.map(drop) })
            }),
            ("RESTORE", READONLY, |d| {
                Box::pin(async {
                    let entry =
                        KvDumpEntry { key: bytes("a"), expire_at_ms: None, payload: vec![0] };
                    d.kv_restore("db0", &[entry], false).await.map(drop)
                })
            }),
            ("SET", READONLY, |d| Box::pin(async { save(d).await.map(drop) })),
            // The server was demoted after it had queued the commands.
            (
                "EXEC",
                "-EXECABORT Transaction discarded because of: READONLY You can't write\r\n",
                |d| Box::pin(async { save(d).await.map(drop) }),
            ),
        ];
        for (i, (command, refusal, write)) in writes.into_iter().enumerate() {
            let (old_port, old, _) = spawn_mock_redis().await;
            let (new_port, new, _) = spawn_mock_redis().await;
            let (port, sentinel) = sentinel_for(old_port).await;
            let drv = connect(&[port]).await.unwrap();
            always(&old, command, refusal);
            let error = write(&drv).await.unwrap_err().to_string();
            assert!(error.contains("was not written") && error.contains("try again"), "{error}");
            assert!(!error.contains(manta_core::keyvalue::MAYBE_SAVED), "{error}");
            let before = sent(&old, command);
            assert_eq!(before, if command == "UNLINK" { 2 } else { 1 }, "{i}");

            // The old connection is still open, but nothing uses it any more.
            name_primary(&sentinel, "127.0.0.1", new_port);
            assert_eq!(get(&drv, "user:1").await, "alice");
            assert_eq!((sent(&old, "GET"), sent(&new, "GET")), (usize::from(i > 2), 1), "{i}");
            assert_eq!((sent(&old, command), sent(&new, command)), (before, 0));
            drv.execute_write("db0", "SET a 1").await.unwrap();
        }
    }

    /// After a failover the old primary goes on for some seconds. What it accepts then is lost.
    #[tokio::test]
    async fn an_old_primary_that_still_accepts_writes_gets_none() {
        let (old_port, old, _) = spawn_mock_redis().await;
        let (new_port, new, _) = spawn_mock_redis().await;
        let (port, sentinel) = sentinel_for(old_port).await;
        let drv = connect(&[port]).await.unwrap();
        drv.execute_write("db0", "SET a 1").await.unwrap();
        assert_eq!(get(&drv, "a").await, "1");
        name_primary(&sentinel, "127.0.0.1", new_port);

        let error = drv.execute_write("db0", "SET a 2").await.unwrap_err().to_string();
        assert!(error.contains("was not written") && error.contains("try again"), "{error}");
        assert_eq!((sent(&old, "SET"), sent(&new, "SET")), (1, 0));
        drv.execute_write("db0", "SET a 3").await.unwrap();
        assert_eq!((sent(&old, "SET"), new.value("a").as_str()), (1, "3"));
    }

    #[tokio::test]
    async fn a_save_and_the_reads_after_it_use_the_new_primary() {
        let (old_port, old, _) = spawn_mock_redis().await;
        let (new_port, new, _) = spawn_mock_redis().await;
        let (port, sentinel) = sentinel_for(old_port).await;
        let drv = connect(&[port]).await.unwrap();
        name_primary(&sentinel, "127.0.0.1", new_port);
        assert_eq!(save(&drv).await.unwrap(), KvApplyOutcome::Applied);
        assert_eq!((old.value("user:1"), new.value("user:1")), ("alice".into(), "bob".into()));
        assert_eq!(get(&drv, "user:1").await, "bob");
    }

    /// A Sentinel that is gone does not mean that the primary has changed.
    #[tokio::test]
    async fn a_write_goes_on_when_another_sentinel_names_the_same_primary() {
        let (server_port, server, _) = spawn_mock_redis().await;
        let (first, sentinel) = sentinel_for(server_port).await;
        let (second, _) = sentinel_for(server_port).await;
        let drv = connect(&[first, second]).await.unwrap();
        always(&sentinel, "SENTINEL", "-ERR broken\r\n");
        drv.execute_write("db0", "SET a 1").await.unwrap();
        assert_eq!(sent(&server, "SET"), 1);
    }

    /// The cursors of one server mean nothing on another: keys would be left out.
    #[tokio::test]
    async fn a_scan_does_not_go_on_at_another_server() {
        let (old_port, old, _) = spawn_mock_redis().await;
        let (new_port, _new, _) = spawn_mock_redis().await;
        let (port, sentinel) = sentinel_for(old_port).await;
        let drv = connect(&[port]).await.unwrap();
        old.script(|c| {
            let reply = match c[0].as_str() {
                "SCAN" => scan_reply(7, &[b"user:1"]),
                "HSCAN" => scan_reply(7, &[b"name", b"bob"]),
                _ => return None,
            };
            Some((reply, NO_DELAY))
        });
        let keys = |cursor| KvScanRequest {
            pattern: bytes("*"),
            type_filter: None,
            cursor,
            target: 1,
        };
        let fields =
            |cursor| KvReadRequest { key: bytes("user:2"), cursor, filter: None, count: 1 };
        let page = drv.kv_scan("db0", keys(None)).await.unwrap();
        let page = drv.kv_scan("db0", keys(page.next_cursor)).await.unwrap();
        let value = drv.kv_read("db0", fields(None)).await.unwrap();
        assert!(page.next_cursor.is_some() && value.next_cursor.is_some());

        name_primary(&sentinel, "127.0.0.1", new_port);
        assert_eq!(save(&drv).await.unwrap(), KvApplyOutcome::Applied);
        let errors = [
            drv.kv_scan("db0", keys(page.next_cursor)).await.unwrap_err(),
            drv.kv_read("db0", fields(value.next_cursor)).await.unwrap_err(),
        ];
        for error in errors {
            assert!(error.to_string().contains("start again"), "{error}");
        }
        drv.kv_scan("db0", keys(None)).await.unwrap();
    }

    #[tokio::test]
    async fn sentinels_get_the_login_only_if_asked_to() {
        const PASSWORD: &str = "correct-horse-battery-staple";
        let secrets = || ResolvedSecrets { password: Some(PASSWORD.into()), ..Default::default() };
        let (server_port, server, _) = spawn_mock_redis().await;
        let (port, sentinel) = sentinel_for(server_port).await;
        let auth = format!("AUTH {PASSWORD}");
        for (uses_auth, at_sentinel) in [(false, 0), (true, 1)] {
            let options = Some(sentinel_options(&[], uses_auth));
            connect_with(port, secrets(), options).await.unwrap();
            assert_eq!(sentinel.times(&auth), at_sentinel);
        }
        assert_eq!(server.times(&auth), 2);

        always(&sentinel, "SENTINEL", "-NOAUTH Authentication required.\r\n");
        let options = Some(sentinel_options(&[], false));
        let error = connect_with(port, secrets(), options).await.err().unwrap().to_string();
        let fields = EngineKind::Redis.spec().server_extra_fields;
        let setting = fields.iter().find(|f| f.id == "sentinel_uses_auth").unwrap().label;
        assert!(error.contains("NOAUTH") && error.contains(setting), "{error}");

        for (command, reply) in [
            ("AUTH", format!("-ERR unknown command 'AUTH', with args: '{PASSWORD}'\r\n")),
            ("SENTINEL", format!("-ERR the last login used {PASSWORD}\r\n")),
        ] {
            always(&sentinel, command, reply);
            let options = Some(sentinel_options(&[], true));
            let error = connect_with(port, secrets(), options).await.err().unwrap();
            assert!(!format!("{error} {error:?}").contains(PASSWORD), "{error}");
        }
    }

    /// Every Sentinel names this server, so asking the others only repeats the login.
    #[tokio::test]
    async fn a_login_that_the_primary_refuses_is_reported_at_once() {
        let (server_port, server, _) = spawn_mock_redis().await;
        let (first, _) = sentinel_for(server_port).await;
        let (second, _) = sentinel_for(server_port).await;
        let secrets = ResolvedSecrets { password: Some("wrong".into()), ..Default::default() };
        let options = Some(sentinel_options(&[second], false));
        let error = connect_with(first, secrets, options).await.err().unwrap();
        assert!(matches!(&error, MantaError::Auth(m) if m.starts_with("WRONGPASS")), "{error}");
        assert_eq!(server.times("AUTH wrong"), 1);
    }

    #[tokio::test]
    async fn sentinel_settings_that_cannot_work_open_no_connection() {
        let (port, sentinel, _) = spawn_mock_redis().await;
        let mut cfg = ConnectionConfig::new("s", EngineKind::Redis, EnvTag::Local);
        cfg.host = Some("127.0.0.1".into());
        cfg.port = Some(port);
        cfg.engine_options = Some(sentinel_options(&[], false));
        type Change = fn(&mut ConnectionConfig);
        let changes: [(&str, Change); 3] = [
            ("SSH tunnel", |c| {
                c.ssh = Some(SshConfig { host: "127.0.0.1".into(), port: 1, ..Default::default() })
            }),
            ("not a node", |c| {
                let Some(EngineOptions::Redis { extra_nodes, .. }) = &mut c.engine_options else {
                    unreachable!()
                };
                *extra_nodes = vec!["h2:x".into()];
            }),
            ("master name", |c| {
                let Some(EngineOptions::Redis { sentinel_master, .. }) = &mut c.engine_options
                else {
                    unreachable!()
                };
                *sentinel_master = None;
            }),
        ];
        let ssh = SshTunnelManager::new(Vec::new(), std::env::temp_dir().join("manta-sentinel-kh"));
        for (why, change) in changes {
            let mut cfg = cfg.clone();
            change(&mut cfg);
            let secrets = ResolvedSecrets::default();
            for error in [
                Connector::new(&cfg, &secrets, &ssh).await.err(),
                resolve_primary(&cfg, &secrets).await.err(),
            ] {
                match error {
                    Some(MantaError::Unsupported(m)) => assert!(m.contains(why), "{m}"),
                    other => panic!("{why}: {other:?}"),
                }
            }
        }
        assert_eq!(sentinel.connections(), 0);
    }

    /// Accepts TLS with a certificate for `localhost` and passes everything on to `port`.
    async fn tls_for(port: u16, acceptor: tokio_rustls::TlsAcceptor) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let own_port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(mut client) = acceptor.accept(client).await {
                        let mut server = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                });
            }
        });
        own_port
    }

    #[tokio::test]
    async fn the_certificate_must_fit_the_address_that_sentinel_gave() {
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["localhost".into()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let ca = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(ca.path(), cert.pem()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
            )
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));

        let (server_port, _server, _) = spawn_mock_redis().await;
        let (sentinel_port, sentinel, _) = spawn_mock_redis().await;
        let server_port = tls_for(server_port, acceptor.clone()).await;
        let mut cfg = ConnectionConfig::new("s", EngineKind::Redis, EnvTag::Local);
        cfg.host = Some("localhost".into());
        cfg.port = Some(tls_for(sentinel_port, acceptor).await);
        cfg.engine_options = Some(sentinel_options(&[], false));
        cfg.tls.enabled = true;
        cfg.tls.ca_cert_path = Some(ca.path().into());
        let resolve = async || resolve_primary(&cfg, &ResolvedSecrets::default()).await;

        name_primary(&sentinel, "localhost", server_port);
        assert_eq!(resolve().await.unwrap(), ("localhost".to_string(), server_port));
        name_primary(&sentinel, "127.0.0.1", server_port);
        let error = resolve().await.unwrap_err().to_string();
        assert!(error.contains("TLS handshake failed"), "{error}");
        assert!(error.contains(&format!("127.0.0.1:{server_port}")), "{error}");
    }
}
