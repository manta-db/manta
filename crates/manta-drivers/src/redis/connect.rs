//! Connections to one Redis server, which Sentinel may choose: dialing, one shared connection per
//! database, and retries. In a cluster, [`super::cluster`] has one [`Server`] for each node.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
use tokio::time::Instant;
use tokio_rustls::TlsConnector;

use super::cluster::Cluster;
use crate::ssh::{ActiveTunnel, SshTunnelManager};
use crate::tls::build_rustls_config;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long to wait for a failover before every Sentinel is asked once more.
const FAILOVER_WAIT: Duration = Duration::from_secs(1);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a known replication ID is used before it is read again.
const ID_AGE: Duration = Duration::from_secs(60);

/// How servers refuse a login, without the parts that can repeat what the client sent.
const LOGIN_REFUSALS: [&str; 9] = [
    "WRONGPASS invalid username-password pair or user is disabled",
    "ERR invalid password",
    "ERR AUTH <password> called without any password configured for the default user",
    "ERR Client sent AUTH, but no password is set",
    "ERR unknown command",
    "ERR max number of clients reached",
    "DENIED Redis is running in protected mode",
    "DENIED KeyDB is running in protected mode",
    "DENIED Running in protected mode",
];

/// The label of `sentinel_uses_auth` in the connection form.
const SENTINEL_LOGIN: &str = "Sign in to the Sentinels with the same user and password";

/// What a server that closes a new connection answers to its first command.
const CLOSING_REFUSALS: [&str; 2] = ["ERR max number of clients reached", "DENIED "];

/// How long the search for the primary, or for the nodes of a cluster, may take.
pub(super) struct Limits {
    /// For the whole exchange with one Sentinel, or with one node that is asked for the slot map.
    pub sentinel: Duration,
    /// For the connection to a server that Sentinel or the slot map named.
    pub primary: Duration,
    /// For everything. The full error must come before `manager::TEST_TIMEOUT`.
    pub total: Duration,
    /// All Sentinels are asked again only if the first round took less than this.
    first_round: Duration,
}

pub(super) const LIMITS: Limits = Limits {
    sentinel: Duration::from_secs(5),
    primary: Duration::from_secs(10),
    total: Duration::from_secs(17),
    first_round: Duration::from_secs(3),
};

/// Opens connections with the user's settings.
pub(super) struct Connector {
    cfg: ConnectionConfig,
    secrets: ResolvedSecrets,
    tunnel: Option<ActiveTunnel>,
    /// The tasks that drive the open connections.
    drivers: Mutex<Vec<AbortHandle>>,
    /// Set for good by [`Self::close`], also for the nodes of a cluster.
    closed: Arc<AtomicBool>,
    pub(super) limits: Limits,
}

pub(super) type Address = (String, u16);

/// Names one run of a server: its `run_id`. If the server does not tell it, the name stands for one
/// connection. It is never part of a text for the user.
pub(super) type Process = Arc<str>;

/// The primary that Sentinel named last.
#[derive(Clone)]
struct InUse {
    address: Address,
    history: History,
    read_at: Instant,
}

/// The replication IDs of a primary, or why they are not known.
type History = std::result::Result<Ids, String>;

/// After a failover, the new primary has an ID of its own and tells the one of the old primary as
/// the second. A server of another group knows neither.
#[derive(Clone)]
struct Ids {
    own: String,
    before: String,
}

/// A connection and the task that drives it.
#[derive(Clone)]
struct Driven {
    conn: MultiplexedConnection,
    driver: AbortHandle,
    process: Process,
    named: Option<Named>,
}

/// The primary that a connection goes to, and the Sentinel that named it.
#[derive(Clone)]
struct Named {
    primary: Address,
    sentinel: Address,
    history: History,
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

    /// The same settings for another server, without Sentinel, a cluster or a tunnel.
    pub fn for_node(&self, (host, port): &Address) -> Self {
        let mut cfg = self.cfg.clone();
        (cfg.host, cfg.port, cfg.engine_options) = (Some(host.clone()), Some(*port), None);
        Self {
            cfg,
            secrets: self.secrets.clone(),
            tunnel: None,
            drivers: Mutex::default(),
            closed: self.closed.clone(),
            limits: LIMITS,
        }
    }

    /// Ends the open connections. No new one can be opened after that.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        for driver in lock(&self.drivers).drain(..) {
            driver.abort();
        }
    }

    /// Refuses settings that cannot work.
    pub(super) fn without_tunnel(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
    ) -> Result<Self> {
        if let Some(why) = cfg.kv_topology().unsupported(cfg.engine.spec().kv_topologies) {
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
            closed: Arc::default(),
            limits: LIMITS,
        })
    }

    pub fn uses_cluster(&self) -> bool {
        self.cfg.kv_topology() == KvTopology::Cluster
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
        within(CONNECT_TIMEOUT, &addr, self.handshake(host, &addr, Some(db), true)).await
    }

    /// Asks one Sentinel after the other, and connects to the primary it names. During a failover
    /// none of them may lead to one, so all are asked twice, unless that would take too long.
    async fn open_primary(&self, db: u32) -> Result<(Address, Driven)> {
        self.open_successor(db, None).await
    }

    /// Like [`Self::open_primary`], but a server other than the one `in_use` must continue its
    /// data: a Sentinel in the settings can belong to other servers whose primary has the same
    /// name. They can also refuse the login.
    async fn open_successor(
        &self,
        db: u32,
        in_use: Option<&InUse>,
    ) -> Result<(Address, Driven)> {
        let started = Instant::now();
        let deadline = started + self.limits.total;
        let mut waited = false;
        loop {
            let mut failures = Vec::new();
            let mut unknown = false;
            // The servers that were named, and why each cannot be used.
            let mut unusable: HashMap<Address, String> = HashMap::new();
            // Of these, the ones that waiting does not make usable.
            let mut hopeless = 0;
            for sentinel in self.seeds() {
                let why = match self.ask(&sentinel, deadline).await {
                    Err(e) => error_text(e),
                    Ok(None) => {
                        unknown = true;
                        "it does not know this name".into()
                    }
                    Ok(Some(primary)) => {
                        if !unusable.contains_key(&primary) {
                            match self.open_if_primary(&primary, db, deadline).await {
                                Ok((opened, history)) => {
                                    let why = in_use.and_then(|p| p.is_not(&primary, &history));
                                    let Some(why) = why else {
                                        let named =
                                            Named { primary: primary.clone(), sentinel, history };
                                        let opened = Driven { named: Some(named), ..opened };
                                        return Ok((primary, opened));
                                    };
                                    hopeless += 1;
                                    unusable.insert(primary.clone(), why);
                                }
                                Err(MantaError::Auth(m)) if in_use.is_some() => {
                                    hopeless += 1;
                                    unusable.insert(primary.clone(), m);
                                }
                                // The other Sentinels know no other password.
                                Err(MantaError::Auth(m)) => {
                                    let (host, port) = &primary;
                                    return Err(MantaError::Auth(format!(
                                        "{m}. Sentinel named this server: {host}:{port}"
                                    )));
                                }
                                Err(e) => drop(unusable.insert(primary.clone(), error_text(e))),
                            }
                        }
                        let (host, port) = &primary;
                        format!("it names {host}:{port}: {}", unusable[&primary])
                    }
                };
                failures.push(format!("{}:{}: {why}", sentinel.0, sentinel.1));
            }
            // Waiting changes neither whose data a server has nor its passwords.
            let useless = unusable.len() == hopeless;
            if waited || useless || started.elapsed() > self.limits.first_round {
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

    /// The addresses in the settings: Sentinels, or nodes of a cluster.
    pub fn seeds(&self) -> Vec<Address> {
        let mut nodes = vec![first_node(&self.cfg)];
        if let Some(EngineOptions::Redis { extra_nodes, .. }) = &self.cfg.engine_options {
            let port = self.cfg.kv_topology().default_port();
            // A variable without a value cannot be parsed. Connecting to it fails and names it.
            let parse = |node: &String| parse_node(node, port).unwrap_or((node.clone(), port));
            nodes.extend(extra_nodes.iter().map(parse));
        }
        nodes
    }

    pub fn hide_password(&self, e: MantaError) -> MantaError {
        hide_password(e, &self.secrets)
    }

    fn master_name(&self) -> &str {
        match &self.cfg.engine_options {
            Some(EngineOptions::Redis { sentinel_master: Some(name), .. }) => name.trim(),
            _ => "",
        }
    }

    /// The primary that `sentinel` names, or `None` if it does not know the master name.
    async fn ask(&self, sentinel: &Address, deadline: Instant) -> Result<Option<Address>> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(MantaError::Connection("not asked, because the time was up".into()));
        }
        let login = matches!(
            self.cfg.engine_options,
            Some(EngineOptions::Redis { sentinel_uses_auth: true, .. })
        );
        let addr = format!("{}:{}", sentinel.0, sentinel.1);
        let exchange = async {
            let conn = self.handshake(sentinel.0.clone(), &addr, None, login).await?.conn;
            let mut question = cmd("SENTINEL");
            question.arg("GET-MASTER-ADDR-BY-NAME").arg(self.master_name());
            let reply = run(conn, &question).await;
            reply.map_err(|e| hide_password(redis_error(e), &self.secrets))
        };
        match within(self.limits.sentinel.min(left), &addr, exchange).await {
            Err(MantaError::Auth(m)) if !login && m.starts_with("NOAUTH") => {
                Err(MantaError::Auth(format!("{m} Turn on “{SENTINEL_LOGIN}”")))
            }
            reply => from_redis_value(reply?).map_err(|e| redis_error(e.into())),
        }
    }

    /// Opens a connection to `primary`, unless the server says that it is none, and reads its
    /// replication IDs.
    async fn open_if_primary(
        &self,
        primary: &Address,
        db: u32,
        deadline: Instant,
    ) -> Result<(Driven, History)> {
        let (host, port) = primary;
        let addr = format!("{host}:{port}");
        let connect = async {
            let opened = self.handshake(host.clone(), &addr, Some(db), true).await?;
            let role = cmd("ROLE");
            // Both are sent at once.
            let (role, history) =
                tokio::join!(run(opened.conn.clone(), &role), history(opened.conn.clone()));
            let reply = role.map_err(|e| hide_password(redis_error(e), &self.secrets))?;
            let history = match history {
                Ok((_, ids)) => ids,
                Err(e) => Err(error_text(hide_password(e, &self.secrets))),
            };
            let role = match reply {
                Value::Array(parts) => parts.into_iter().next().unwrap_or(Value::Nil),
                other => other,
            };
            let role: String = from_redis_value(role).map_err(|e| redis_error(e.into()))?;
            match role.as_str() {
                "master" => Ok((opened, history)),
                _ => Err(MantaError::Connection(format!("its role is {role}, not master"))),
            }
        };
        let left = deadline.saturating_duration_since(Instant::now());
        within(self.limits.primary.min(left), &addr, connect).await.map_err(|e| match e {
            // Sentinel often names an address that only its own network knows.
            MantaError::Connection(m) if m.starts_with("Connect ") => {
                MantaError::Connection(format!(
                    "{m}. This computer may not reach the address that Sentinel gave, for example \
                     one of a private or container network"
                ))
            }
            e => e,
        })
    }

    /// The Sentinel that says that `named` is still the primary: the one that named it, or another
    /// one if that one is gone. `None` if the first that answers names another server.
    async fn confirm(&self, named: &Named) -> Result<Option<Address>> {
        let deadline = Instant::now() + self.limits.total;
        let others = self.seeds().into_iter().filter(|s| *s != named.sentinel);
        let mut failures = Vec::new();
        for sentinel in std::iter::once(named.sentinel.clone()).chain(others) {
            let why = match self.ask(&sentinel, deadline).await {
                Ok(Some(now)) => return Ok((now == named.primary).then_some(sentinel)),
                Ok(None) => "it does not know the master name".into(),
                Err(e) => error_text(e),
            };
            failures.push(format!("{}:{}: {why}", sentinel.0, sentinel.1));
        }
        Err(MantaError::Connection(format!(
            "Sentinel did not confirm that {}:{} is still the primary. {}",
            named.primary.0,
            named.primary.1,
            failures.join(". ")
        )))
    }

    /// TCP (or TLS), `AUTH` if `login`, `SELECT`, `CLIENT SETNAME` and the question for the
    /// process. A Sentinel has no `db`, and its process does not matter.
    async fn handshake(
        &self,
        host: String,
        addr: &str,
        db: Option<u32>,
        login: bool,
    ) -> Result<Driven> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(was_closed());
        }
        let tcp = TcpStream::connect(addr)
            .await
            .map_err(|e| MantaError::Connection(format!("Connect failed ({addr}): {e}")))?;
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
                .map_err(|e| MantaError::Connection(format!("TLS handshake failed: {e}")))?;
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
            // `close` sets the mark before it takes the list.
            if self.closed.load(Ordering::SeqCst) {
                driver.abort();
                return Err(was_closed());
            }
            drivers.retain(|d| !d.is_finished());
            drivers.push(driver.clone());
        }
        let mut naming = conn.clone();
        let asking = conn.clone();
        let select = async {
            match db {
                None | Some(0) => Ok(()),
                Some(db) => ::redis::cmd("SELECT").arg(db).exec_async(&mut conn).await,
            }
        };
        // The dashboard finds Manta's own connections by this name.
        let mut name = ::redis::cmd("CLIENT");
        name.arg("SETNAME").arg("manta");
        let process = async {
            match db {
                Some(_) => run(asking, cmd("INFO").arg("server")).await.ok(),
                None => None,
            }
        };
        // All are sent at once. `SELECT` goes first, so it gets the refusal of a server that
        // closes the connection.
        let (selected, named, info) =
            tokio::join!(select, name.exec_async(&mut naming), process);
        let closed = |e: &RedisError| {
            let reply = error_reply(e).unwrap_or_default();
            connection_failed(e) || CLOSING_REFUSALS.iter().any(|r| reply.starts_with(r))
        };
        // A connection works without a name.
        let named = named.or_else(|e| if closed(&e) { Err(e) } else { Ok(()) });
        selected.and(named).map_err(|e| hide_password(redis_error(e), &self.secrets))?;
        Ok(Driven { conn, driver, process: process_name(info), named: None })
    }
}

/// The address for clients other than the driver: the primary that Sentinel names for `cfg`, or the
/// first node of a cluster that answers.
pub async fn resolve_primary(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
) -> Result<(String, u16)> {
    let connector = Connector::without_tunnel(cfg, secrets)?;
    if connector.uses_cluster() {
        return Cluster::first_node(&connector).await;
    }
    Ok(connector.open_primary(0).await?.0)
}

/// One server, or the primary that Sentinel names: one shared connection per database, opened on
/// first use.
pub(super) struct Server {
    connector: Connector,
    shared: Mutex<HashMap<u32, Driven>>,
    /// The process behind the last shared connection of each database, and how often it was
    /// another one than before.
    processes: Mutex<HashMap<u32, (Process, u64)>>,
    primary: Mutex<Option<InUse>>,
}

/// Takes a connection out of [`Server::shared`] when dropped while `armed`. Callers that already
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

impl Server {
    pub fn new(connector: Connector) -> Self {
        Self {
            connector,
            shared: Mutex::default(),
            processes: Mutex::default(),
            primary: Mutex::default(),
        }
    }

    /// Runs a command that changes nothing. It is sent once more if the connection drops.
    pub async fn read(&self, db: u32, cmd: &Cmd) -> Result<Value> {
        Ok(self.read_from(db, cmd).await?.0)
    }

    /// Like [`Self::read`], with the process that gave this reply.
    pub async fn read_from(&self, db: u32, cmd: &Cmd) -> Result<(Value, Process)> {
        self.read_with(db, |conn| run(conn, cmd)).await
    }

    /// Runs a command that may change data. It is never sent twice.
    pub async fn write(&self, db: u32, cmd: &Cmd) -> Result<Value> {
        // A dropped write keeps its connection. On a new one, the next write could overtake it.
        let (reply, _) = self.attempt(db, false, |conn| run(conn, cmd)).await?;
        reply.map_err(|e| self.after_demotion(write_error(e)))
    }

    /// Like [`Self::read_from`], for a pipeline.
    pub async fn read_pipe(&self, db: u32, pipe: &Pipeline) -> Result<(Vec<Value>, Process)> {
        self.read_with(db, |mut conn| async move { pipe.query_async(&mut conn).await }).await
    }

    /// Like [`Self::write`], for a pipeline.
    pub async fn write_pipe(&self, db: u32, pipe: &Pipeline) -> Result<Vec<Value>> {
        let send = |mut conn| async move { pipe.query_async(&mut conn).await };
        let replies: Vec<Value> = self.attempt(db, false, send).await?.0.map_err(write_error)?;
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

    /// A new connection that nothing else uses, for a save. It closes when dropped.
    pub async fn dedicated(&self, db: u32) -> Result<MultiplexedConnection> {
        Ok(self.open(db).await.map_err(|e| self.nothing_written(e))?.conn)
    }

    /// The server that writes to `db` go to now, or `None` without Sentinel.
    pub async fn current_primary(&self, db: u32) -> Result<Option<String>> {
        if !self.connector.uses_sentinel() {
            return Ok(None);
        }
        let named = self.at_primary(db).await?.0.named;
        Ok(named.map(|Named { primary: (host, port), .. }| format!("{host}:{port}")))
    }

    /// The error of a write that was not sent, because Sentinel led to no primary.
    fn nothing_written(&self, e: MantaError) -> MantaError {
        match e {
            MantaError::Connection(m) if self.connector.uses_sentinel() => {
                MantaError::Connection(format!("nothing was written, because {m}"))
            }
            e => e,
        }
    }

    fn live(&self, db: u32) -> Option<Driven> {
        lock(&self.shared).get(&db).filter(|c| !c.driver.is_finished()).cloned()
    }

    pub fn is_connected(&self, db: u32) -> bool {
        self.live(db).is_some()
    }

    /// Two first users may both dial. The map keeps the last connection, and the other one closes
    /// after its command.
    async fn open_shared(&self, db: u32) -> Result<Driven> {
        let opened = self.open(db).await?;
        self.share(db, &opened);
        Ok(opened)
    }

    fn share(&self, db: u32, opened: &Driven) {
        let mut shared = lock(&self.shared);
        shared.insert(db, opened.clone());
        let mut processes = lock(&self.processes);
        let (process, changes) =
            processes.entry(db).or_insert_with(|| (opened.process.clone(), 0));
        if *process != opened.process {
            *process = opened.process.clone();
            *changes += 1;
        }
    }

    /// Goes up each time that the shared connection of `db` leads to another process than before.
    pub fn changes(&self, db: u32) -> u64 {
        lock(&self.processes).get(&db).map_or(0, |(_, changes)| *changes)
    }

    /// The process that answers for `db` now.
    pub async fn process(&self, db: u32) -> Result<Process> {
        Ok(self.connected(db).await?.process)
    }

    async fn connected(&self, db: u32) -> Result<Driven> {
        match self.live(db) {
            Some(live) => Ok(live),
            None => self.open_shared(db).await,
        }
    }

    /// The connection for a write, and whether it goes to another server than the one before.
    /// Sentinel is asked each time: after a failover, the old primary accepts writes for about 10 s
    /// more, and then drops them.
    async fn at_primary(&self, db: u32) -> Result<(Driven, bool)> {
        let Some(mut live) = self.live(db) else {
            return Ok((self.open_shared(db).await?, false));
        };
        let Some(named) = &mut live.named else {
            return Ok((live, false));
        };
        named.sentinel = match self.connector.confirm(named).await? {
            Some(sentinel) => sentinel,
            None => {
                let opened = self.open(db).await?;
                match &opened.named {
                    // The Sentinels do not agree yet. The connection stays: on a new one, the write
                    // could overtake an earlier one.
                    Some(now) if now.primary == named.primary => now.sentinel.clone(),
                    _ => {
                        self.share(db, &opened);
                        return Ok((opened, true));
                    }
                }
            }
        };
        if let Some(shared) = lock(&self.shared).get_mut(&db)
            && shared.driver.id() == live.driver.id()
        {
            shared.named = live.named.clone();
        }
        Ok((live, false))
    }

    /// Opens a connection, and forgets the shared ones to a server that is no longer the primary.
    async fn open(&self, db: u32) -> Result<Driven> {
        let in_use = lock(&self.primary).clone();
        let opened = match in_use {
            Some(in_use) => self.connector.open_successor(db, Some(&in_use)).await?.1,
            None => self.connector.open(db).await?,
        };
        if let Some(named) = &opened.named {
            *lock(&self.primary) = Some(InUse {
                address: named.primary.clone(),
                history: named.history.clone(),
                read_at: Instant::now(),
            });
            let same = |c: &Driven| c.named.as_ref().is_some_and(|n| n.primary == named.primary);
            lock(&self.shared).retain(|_, c| same(c));
        }
        Ok(opened)
    }

    pub fn close(&self) {
        lock(&self.shared).clear();
        self.connector.close();
    }

    async fn read_with<T, F>(
        &self,
        db: u32,
        send: impl Fn(MultiplexedConnection) -> F,
    ) -> Result<(T, Process)>
    where
        F: Future<Output = RedisResult<T>>,
    {
        let mut result = self.attempt(db, true, &send).await?;
        if matches!(&result.0, Err(e) if e.is_io_error() && !e.is_timeout()) {
            result = self.attempt(db, true, &send).await?;
        }
        let (reply, process) = result;
        Ok((reply.map_err(redis_error)?, process))
    }

    /// Reads the replication ID again if it is old. A primary takes a new one when it gets its
    /// first replica, also after it was without any for an hour. This goes along with another
    /// command, so nobody waits for it alone.
    async fn refresh_history(&self, used: &Driven) {
        let Some(named) = &used.named else { return };
        let same = |primary: &&mut InUse| primary.address == named.primary;
        match lock(&self.primary).as_mut().filter(same) {
            Some(primary) if primary.read_at.elapsed() >= ID_AGE => {
                primary.read_at = Instant::now();
            }
            _ => return,
        }
        // One that was demoted has the ID of the new primary.
        if let Ok((true, ids)) = history(used.conn.clone()).await
            && let Some(primary) = lock(&self.primary).as_mut().filter(same)
        {
            primary.history = ids;
        }
    }

    /// Calls `send` with the connection of `db`, and forgets that connection if it fails. A read
    /// forgets it also if the caller stops waiting: the connection may be dead, and later commands
    /// would wait behind this one. The outer error means that nothing was sent.
    async fn attempt<T, F>(
        &self,
        db: u32,
        is_read: bool,
        send: impl Fn(MultiplexedConnection) -> F,
    ) -> Result<(RedisResult<T>, Process)>
    where
        F: Future<Output = RedisResult<T>>,
    {
        let used = if is_read {
            self.connected(db).await?
        } else {
            let (used, moved) = self.at_primary(db).await.map_err(|e| self.nothing_written(e))?;
            if moved {
                return Err(not_primary());
            }
            used
        };
        let mut forget = Forget {
            shared: &self.shared,
            db,
            driver: used.driver.id(),
            armed: is_read,
        };
        let (result, ()) = tokio::join!(send(used.conn.clone()), self.refresh_history(&used));
        forget.armed = result.as_ref().is_err_and(connection_failed);
        Ok((result, used.process))
    }
}

impl InUse {
    /// Why a server at `address` with this `history` does not count as the same primary after a
    /// failover.
    fn is_not(&self, address: &Address, history: &History) -> Option<String> {
        if *address == self.address {
            return None;
        }
        let name = |(host, port): &Address| format!("{host}:{port}");
        let shown = name(&self.address);
        let unknown = |address: &Address, why: &str| {
            format!(
                "it is not known whether it continues the data of {shown}, which is open, because \
                 the replication ID of {} cannot be read: {why}",
                name(address)
            )
        };
        let why = match (&self.history, history) {
            (Ok(old), Ok(new)) if [&new.own, &new.before].contains(&&old.own) => return None,
            (Ok(_), Ok(_)) => {
                format!("it does not continue the data of {shown}, which is open")
            }
            (Err(why), _) => unknown(&self.address, why),
            (_, Err(why)) => unknown(address, why),
        };
        Some(format!(
            "{why}. A Sentinel in the settings may belong to other servers. Check the list, then \
             connect again"
        ))
    }
}

/// Whether the server is a primary, and its replication IDs.
async fn history(conn: MultiplexedConnection) -> Result<(bool, History)> {
    let mut info = cmd("INFO");
    let reply = run(conn, info.arg("replication")).await.map_err(redis_error)?;
    let text: String = from_redis_value(reply).map_err(|e| redis_error(e.into()))?;
    let field = |name: &str| info_field(&text, name).to_string();
    let ids = Ids { own: field("master_replid"), before: field("master_replid2") };
    let known = !ids.own.is_empty();
    let missing = || "INFO replication does not tell it".to_string();
    Ok((field("role") == "master", known.then_some(ids).ok_or_else(missing)))
}

/// The value of `name` in a reply to `INFO`, or an empty text.
fn info_field<'a>(info: &'a str, name: &str) -> &'a str {
    let value = info.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(':'));
    value.unwrap_or_default().trim()
}

/// The process that `info`, the reply to `INFO server`, names. If the user may not ask for it, each
/// connection counts as another process: nothing else tells them apart.
fn process_name(info: Option<Value>) -> Process {
    static UNKNOWN: AtomicU64 = AtomicU64::new(0);
    let info = info.and_then(|info| from_redis_value::<String>(info).ok()).unwrap_or_default();
    match info_field(&info, "run_id") {
        // Zeros would hide the ID.
        id if id.bytes().any(|b| b != b'0') => id.into(),
        _ => format!("connection {}", UNKNOWN.fetch_add(1, Ordering::Relaxed)).into(),
    }
}

fn was_closed() -> MantaError {
    MantaError::Connection("this connection was closed. Connect again, then try again".into())
}

/// The user decides about the write again, because the new primary may lack the last changes.
fn not_primary() -> MantaError {
    MantaError::Connection(
        "the server is no longer the primary, so this was not written. Changes from the seconds \
         before may be lost too. Refresh, then try again"
            .into(),
    )
}

/// A position means nothing in another process: items would be left out.
pub(super) fn other_server() -> MantaError {
    MantaError::Connection(
        "another server may have answered, or the server was restarted, so reading cannot go on. \
         Refresh to start again"
            .into(),
    )
}

pub(super) async fn within<T>(
    limit: Duration,
    addr: &str,
    connect: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout(limit, connect)
        .await
        .map_err(|_| MantaError::Connection(format!("Connect timed out: {addr}")))?
}

/// The message without the kind of error in front.
pub(super) fn error_text(e: MantaError) -> String {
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
            MantaError::Connection(format!("Connection failed: {e}"))
        }
        None => MantaError::Driver(e.to_string()),
    }
}

/// [`redis_error`] for a command that may have run although its reply never came.
pub(super) fn write_error(e: RedisError) -> MantaError {
    if connection_failed(&e) {
        return MantaError::Connection(format!(
            "Connection failed: {e}. The result is unknown: the change {MAYBE_SAVED}. \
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
    use crate::redis::cluster::Pool;
    use crate::redis::mock::{Mock, closed_port, scan_reply, spawn_mock_redis};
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

    type Step = for<'a> fn(&'a RedisDriver) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>>;

    /// What a user can do, each in its own way to the server.
    const STEPS: [(&str, Step); 6] = [
        ("FLUSHDB", |d| Box::pin(async { d.execute_write("db0", "FLUSHDB").await.map(drop) })),
        ("a save", |d| Box::pin(async { save(d).await.map(drop) })),
        ("a delete", |d| Box::pin(async { d.kv_delete("db0", &[bytes("a")]).await.map(drop) })),
        ("a read", |d| {
            Box::pin(async { d.execute_read("db0", "GET user:1", None).await.map(drop) })
        }),
        ("a scan", |d| {
            Box::pin(async {
                let pattern = bytes("*");
                let req = KvScanRequest { pattern, type_filter: None, cursor: None, target: 9 };
                d.kv_scan("db0", req).await.map(drop)
            })
        }),
        ("kv_primary", |d| Box::pin(async { d.kv_primary("db0").await.map(drop) })),
    ];

    /// What `mock` was asked, without the check of a new connection.
    fn used(mock: &Mock) -> Vec<Vec<String>> {
        let checks = ["CLIENT SETNAME manta", "ROLE", "INFO replication"];
        let mut commands = mock.commands();
        commands.retain(|c| !checks.contains(&&*c.join(" ")));
        commands
    }

    /// Closes the shared connection.
    async fn lose_connection(drv: &RedisDriver, server: &Mock) {
        server.hang_up_after("PING");
        drv.execute_read("db0", "PING", None).await.unwrap();
        while drv.pool.is_connected(0) {
            tokio::task::yield_now().await;
        }
    }

    /// The name `mymaster` is so common that a Sentinel left from other settings knows it too.
    #[tokio::test]
    async fn servers_of_another_group_get_no_command() {
        for (name, step) in STEPS {
            for lost in [false, true] {
                let (own_port, own, _) = spawn_mock_redis().await;
                let (other_port, other, _) = spawn_mock_redis().await;
                other.set_history("other", "0");
                let (first, sentinel) = sentinel_for(own_port).await;
                let (second, _) = sentinel_for(other_port).await;
                let drv = connect(&[first, second]).await.unwrap();
                always(&sentinel, "SENTINEL", "-ERR broken\r\n");
                if lost {
                    lose_connection(&drv, &own).await;
                }
                for _ in 0..2 {
                    let result = step(&drv).await;
                    assert_eq!(used(&other), Vec::<Vec<String>>::new(), "{name}, {lost}");
                    // An open connection still reads from the server that is shown.
                    if !lost && matches!(name, "a read" | "a scan") {
                        result.unwrap();
                        continue;
                    }
                    let error = result.unwrap_err().to_string();
                    let shown = format!("not continue the data of 127.0.0.1:{own_port}");
                    for text in [&shown, &format!("127.0.0.1:{other_port}"), "connect again"] {
                        assert!(error.contains(text), "{name}: {error}");
                    }
                }
                // It works again when the own Sentinel does.
                name_primary(&sentinel, "127.0.0.1", own_port);
                drv.execute_write("db0", "SET a 1").await.unwrap();
                assert_eq!((own.value("a"), used(&other).len()), ("1".into(), 0));
            }
        }
    }

    #[tokio::test]
    async fn a_sentinel_of_another_group_does_not_hide_the_next_one() {
        let (old_port, _old, _) = spawn_mock_redis().await;
        let (new_port, new, _) = spawn_mock_redis().await;
        let (other_port, other, _) = spawn_mock_redis().await;
        other.set_history("other", "0");
        let (first, gone) = sentinel_for(old_port).await;
        let (second, _) = sentinel_for(other_port).await;
        let (third, _) = sentinel_for(new_port).await;
        let drv = connect(&[first, second, third]).await.unwrap();
        always(&gone, "SENTINEL", "-ERR broken\r\n");
        assert_eq!(save(&drv).await.unwrap(), KvApplyOutcome::Applied);
        assert_eq!((new.value("user:1"), used(&other).len()), ("bob".into(), 0));
    }

    #[tokio::test]
    async fn a_failover_is_known_by_its_replication_id() {
        let (port, server, _) = spawn_mock_redis().await;
        server.set_history("one", "0");
        let (own, sentinel) = sentinel_for(port).await;
        let drv = connect(&[own]).await.unwrap();
        // The last one was not seen when it happened twice.
        for (id, id2, fits) in [("two", "one", true), ("three", "two", true), ("x", "y", false)] {
            let (port, server, _) = spawn_mock_redis().await;
            server.set_history(id, id2);
            name_primary(&sentinel, "127.0.0.1", port);
            let error = drv.execute_write("db0", "SET a 1").await.unwrap_err().to_string();
            let text = if fits { "no longer the primary" } else { "does not continue" };
            assert!(error.contains(text), "{error}");
            assert_eq!(drv.execute_write("db0", "SET a 1").await.is_ok(), fits);
            assert_eq!(server.commands().iter().any(|c| c[0] == "SET"), fits);
        }
    }

    /// The first replica gives a primary a new ID, and a restart does so too.
    #[tokio::test]
    async fn a_primary_that_changes_its_id_can_fail_over() {
        for restarts in [false, true] {
            let (old_port, old, _) = spawn_mock_redis().await;
            let (new_port, new, _) = spawn_mock_redis().await;
            old.set_history("one", "0");
            new.set_history("three", "two");
            let (port, sentinel) = sentinel_for(old_port).await;
            let drv = connect(&[port]).await.unwrap();
            old.set_history("two", "0");
            if restarts {
                lose_connection(&drv, &old).await;
            } else {
                let Pool::One(server) = &drv.pool else { panic!() };
                let minute_ago = Instant::now().checked_sub(ID_AGE).unwrap();
                lock(&server.primary).as_mut().unwrap().read_at = minute_ago;
            }
            for _ in 0..3 {
                get(&drv, "user:1").await;
            }
            assert_eq!(old.times("INFO replication"), 2);
            name_primary(&sentinel, "127.0.0.1", new_port);
            assert_eq!(save(&drv).await.unwrap(), KvApplyOutcome::Applied);
            assert_eq!(new.value("user:1"), "bob");
        }
    }

    #[tokio::test]
    async fn a_new_primary_without_a_readable_id_is_refused() {
        for unreadable in ["old", "new", "empty"] {
            let (old_port, old, _) = spawn_mock_redis().await;
            let (new_port, new, _) = spawn_mock_redis().await;
            match unreadable {
                "old" => always(&old, "INFO", "-NOPERM no info\r\n"),
                "new" => always(&new, "INFO", "-NOPERM no info\r\n"),
                _ => always(&new, "INFO", "$0\r\n\r\n"),
            }
            let (port, sentinel) = sentinel_for(old_port).await;
            let drv = connect(&[port]).await.unwrap();
            drv.execute_write("db0", "SET a 1").await.unwrap();
            name_primary(&sentinel, "127.0.0.1", new_port);
            for (name, step) in STEPS.into_iter().filter(|(name, _)| *name != "a read") {
                let result = step(&drv).await;
                assert_eq!(used(&new), Vec::<Vec<String>>::new(), "{name}, {unreadable}");
                if name == "a scan" {
                    result.unwrap();
                    continue;
                }
                let error = result.unwrap_err().to_string();
                for text in [&format!(":{old_port}"), &format!(":{new_port}"), "replication ID"] {
                    assert!(error.contains(text), "{error}");
                }
                assert_eq!(error.contains("NOPERM no info"), unreadable != "empty", "{error}");
            }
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

    /// A Sentinel that is gone does not mean that the primary has changed. On another connection,
    /// the write could overtake one that its caller dropped.
    #[tokio::test]
    async fn a_write_keeps_its_connection_when_another_sentinel_names_the_same_primary() {
        let (server_port, server, _) = spawn_mock_redis().await;
        let (first, gone) = sentinel_for(server_port).await;
        let (second, alive) = sentinel_for(server_port).await;
        let drv = connect(&[first, second]).await.unwrap();
        drv.execute_write("db0", "SET a 1").await.unwrap();
        always(&gone, "SENTINEL", "-ERR broken\r\n");
        drv.execute_write("db0", "SET a 2").await.unwrap();
        let asked = (sent(&gone, "SENTINEL"), sent(&alive, "SENTINEL"));
        drv.execute_write("db0", "SET a 3").await.unwrap();
        let writes = |s: &Vec<String>| s.iter().filter(|c| c.starts_with("SET a")).count();
        let used: Vec<usize> = server.sessions().iter().map(writes).filter(|n| *n > 0).collect();
        assert_eq!(used, [3], "all on one connection");
        // From now on, the Sentinel that answered is asked.
        let now = (sent(&gone, "SENTINEL"), sent(&alive, "SENTINEL"));
        assert_eq!(now, (asked.0, asked.1 + 1));
    }

    #[tokio::test]
    async fn without_any_sentinel_a_write_says_that_nothing_was_written() {
        let (server_port, server, _) = spawn_mock_redis().await;
        let (port, sentinel) = sentinel_for(server_port).await;
        let drv = connect(&[port]).await.unwrap();
        always(&sentinel, "SENTINEL", "-ERR broken\r\n");
        for result in [
            drv.execute_write("db0", "SET a 1").await.map(drop),
            drv.kv_delete("db0", &[bytes("a")]).await.map(drop),
            save(&drv).await.map(drop),
        ] {
            let error = result.unwrap_err().to_string();
            assert!(error.contains("nothing was written, because Sentinel"), "{error}");
            assert!(error.contains(&format!("127.0.0.1:{port}: ERR broken")), "{error}");
        }
        assert_eq!((sent(&server, "SET"), sent(&server, "UNLINK")), (0, 0));
        assert_eq!(get(&drv, "user:1").await, "alice");
    }

    /// The old primary hangs up on the `TIME` in front of a batch. That read is sent again to the
    /// new one, so the write after it finds nothing wrong.
    #[tokio::test]
    async fn a_new_primary_between_two_steps_of_a_restore_can_be_seen() {
        let (old_port, old, _) = spawn_mock_redis().await;
        let (new_port, new, _) = spawn_mock_redis().await;
        let (port, sentinel) = sentinel_for(old_port).await;
        let drv = connect(&[port]).await.unwrap();
        let (third_port, third, _) = spawn_mock_redis().await;
        for server in [&old, &new, &third] {
            server.script(|c| {
                matches!(&*c[0], "RESTORE" | "FLUSHDB").then(|| ("+OK\r\n".into(), NO_DELAY))
            });
        }
        let batch = [KvDumpEntry { key: bytes("a"), expire_at_ms: None, payload: vec![0] }];
        let primary = |port| Some(format!("127.0.0.1:{port}"));
        assert_eq!(drv.kv_restore("db0", &batch, false).await.unwrap().restored, 1);
        assert_eq!(drv.kv_primary("db0").await.unwrap(), primary(old_port));

        name_primary(&sentinel, "127.0.0.1", new_port);
        old.hang_up_instead_of_replying("TIME");
        assert_eq!(drv.kv_restore("db0", &batch, false).await.unwrap().restored, 1);
        assert_eq!((sent(&old, "RESTORE"), sent(&new, "RESTORE")), (1, 1));
        assert_eq!(drv.kv_primary("db0").await.unwrap(), primary(new_port));

        // The same between the delete of a restore and its first batch.
        drv.execute_write("db0", "FLUSHDB ASYNC").await.unwrap();
        assert_eq!(drv.kv_primary("db0").await.unwrap(), primary(new_port));
        name_primary(&sentinel, "127.0.0.1", third_port);
        new.hang_up_instead_of_replying("TIME");
        assert_eq!(drv.kv_restore("db0", &batch, false).await.unwrap().restored, 1);
        assert_eq!((sent(&new, "FLUSHDB"), sent(&third, "FLUSHDB")), (1, 0));
        assert_eq!(drv.kv_primary("db0").await.unwrap(), primary(third_port));

        // Also before anything else uses the new one.
        name_primary(&sentinel, "127.0.0.1", old_port);
        assert_eq!(drv.kv_primary("db0").await.unwrap(), primary(old_port));

        let (drv, _mock, _server) = crate::redis::tests::connect_mock().await;
        assert_eq!(drv.kv_primary("db0").await.unwrap(), None);
    }

    #[tokio::test]
    async fn the_first_scan_after_a_failover_starts_at_the_new_primary() {
        let (old_port, old, _) = spawn_mock_redis().await;
        let (new_port, new, _) = spawn_mock_redis().await;
        let (port, sentinel) = sentinel_for(old_port).await;
        let drv = connect(&[port]).await.unwrap();
        let all = || KvScanRequest {
            pattern: bytes("*"),
            type_filter: None,
            cursor: None,
            target: 1000,
        };
        new.insert("only:new", "string", "x");
        let has = |page: &manta_core::keyvalue::KvScanPage, key: &str| {
            page.keys.iter().any(|info| info.key == bytes(key))
        };
        assert!(!has(&drv.kv_scan("db0", all()).await.unwrap(), "only:new"));
        let scan = old.commands().into_iter().find(|c| c[0] == "SCAN").unwrap().join(" ");

        // The connection was idle, and the old primary has closed it.
        name_primary(&sentinel, "127.0.0.1", new_port);
        old.hang_up_instead_of_replying(&scan);
        assert!(has(&drv.kv_scan("db0", all()).await.unwrap(), "only:new"));

        // A save finds the new primary while the old one still works on the scan.
        name_primary(&sentinel, "127.0.0.1", old_port);
        save(&drv).await.unwrap();
        name_primary(&sentinel, "127.0.0.1", new_port);
        new.insert("user:1", "string", "alice");
        old.insert("only:old", "string", "x");
        old.delay(&scan, Duration::from_millis(200));
        let saved = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            save(&drv).await.unwrap();
        };
        let (page, ()) = tokio::join!(drv.kv_scan("db0", all()), saved);
        let page = page.unwrap();
        assert!(has(&page, "only:new") && !has(&page, "only:old"));
    }

    /// The scan is complete, but the values come from another server, which may lack some keys.
    #[tokio::test]
    async fn an_export_does_not_mix_two_servers() {
        use manta_core::driver::ReadSource;
        let (old_port, old, _) = spawn_mock_redis().await;
        let (new_port, new, _) = spawn_mock_redis().await;
        let (port, sentinel) = sentinel_for(old_port).await;
        let drv = connect(&[port]).await.unwrap();
        let export = async || {
            let (tx, mut rx) = tokio::sync::mpsc::channel(8);
            let source =
                ReadSource::Object { object: "user:1".into(), filter: None, sort: Vec::new() };
            let read = drv.stream_read("db0", source, 10, tx);
            tokio::join!(read, async { while rx.recv().await.is_some() {} }).0
        };
        assert_eq!(export().await.unwrap(), 1);
        name_primary(&sentinel, "127.0.0.1", new_port);
        old.hang_up_instead_of_replying("GET user:1");
        let error = export().await.unwrap_err().to_string();
        assert!(error.contains("another server may have answered"), "{error}");
        assert_eq!(export().await.unwrap(), 1);

        // Here the types already come from the other server.
        name_primary(&sentinel, "127.0.0.1", old_port);
        new.hang_up_instead_of_replying("TYPE user:1");
        let error = export().await.unwrap_err().to_string();
        assert!(error.contains("another server may have answered"), "{error}");
    }

    /// A port that accepts connections and never answers.
    async fn silent() -> (u16, tokio::net::TcpListener) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        (listener.local_addr().unwrap().port(), listener)
    }

    #[tokio::test]
    async fn the_search_ends_in_time_and_names_what_it_tried() {
        // The real limits, 20 times shorter.
        let short = |d: Duration| d / 20;
        let search = async |sentinels: &[u16]| {
            let mut cfg = ConnectionConfig::new("s", EngineKind::Redis, EnvTag::Local);
            cfg.port = Some(sentinels[0]);
            cfg.engine_options = Some(sentinel_options(&sentinels[1..], false));
            let mut connector =
                Connector::without_tunnel(&cfg, &ResolvedSecrets::default()).unwrap();
            connector.limits = Limits {
                sentinel: short(LIMITS.sentinel),
                primary: short(LIMITS.primary),
                total: short(LIMITS.total),
                first_round: short(LIMITS.first_round),
            };
            let started = std::time::Instant::now();
            let error = connector.open_primary(0).await.err().map(|e| e.to_string());
            let limit = short(crate::manager::TEST_TIMEOUT);
            assert!(started.elapsed() < limit, "{:?}: {error:?}", started.elapsed());
            error
        };
        assert!(LIMITS.total + Duration::from_secs(3) <= crate::manager::TEST_TIMEOUT);

        let (address, _primary) = silent().await;
        let (good, sentinel) = sentinel_for(address).await;
        let error = search(&[good]).await.unwrap();
        for text in [&format!("names 127.0.0.1:{address}"), "This computer may not reach"] {
            assert!(error.contains(text), "{error}");
        }
        assert_eq!(sent(&sentinel, "SENTINEL"), 1, "no second round");

        let mut quiet = Vec::new();
        for _ in 0..5 {
            quiet.push(silent().await);
        }
        let ports: Vec<u16> = quiet.iter().map(|(port, _)| *port).collect();
        for count in [2, 3] {
            let error = search(&[&ports[..count], &[good]].concat()).await.unwrap();
            assert!(error.contains(&format!("names 127.0.0.1:{address}")), "{error}");
            assert!(error.contains("This computer may not reach"), "{error}");
        }
        // Three silent ones leave time for a good one.
        let (server, _mock, _) = spawn_mock_redis().await;
        let (works, _) = sentinel_for(server).await;
        assert_eq!(search(&[&ports[..3], &[works]].concat()).await, None);

        let error = search(&ports).await.unwrap();
        for port in &ports {
            assert!(error.contains(&format!("127.0.0.1:{port}: ")), "{error}");
        }
        assert!(error.contains(&format!("127.0.0.1:{}: not asked", ports[4])), "{error}");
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
        let page = drv.kv_scan("db0", keys(page.next_cursor)).await.unwrap();
        assert!(page.restart && page.next_cursor.is_none());
        let error = drv.kv_read("db0", fields(value.next_cursor)).await.unwrap_err();
        assert!(error.to_string().contains("start again"), "{error}");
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
        let named = format!("127.0.0.1:{server_port}");
        assert!(
            matches!(&error, MantaError::Auth(m) if m.starts_with("WRONGPASS") && m.contains(&named)),
            "{error}"
        );
        assert_eq!(server.times("AUTH wrong"), 1);
    }

    #[tokio::test]
    async fn a_server_that_refuses_the_login_does_not_hide_the_next_sentinel() {
        let (old_port, _old, _) = spawn_mock_redis().await;
        let (new_port, new, _) = spawn_mock_redis().await;
        let (other_port, other, _) = spawn_mock_redis().await;
        always(&other, "AUTH", "-WRONGPASS invalid username-password pair or user is disabled.\r\n");
        let (first, gone) = sentinel_for(old_port).await;
        let (second, _) = sentinel_for(other_port).await;
        let (third, right) = sentinel_for(new_port).await;
        let secrets = ResolvedSecrets { password: Some("right".into()), ..Default::default() };
        let options = Some(sentinel_options(&[second, third], false));
        let drv = connect_with(first, secrets, options).await.unwrap();
        always(&gone, "SENTINEL", "-ERR broken\r\n");
        always(&right, "SENTINEL", "-ERR broken\r\n");
        let error = save(&drv).await.unwrap_err().to_string();
        for text in ["nothing was written", &format!("127.0.0.1:{other_port}: WRONGPASS")] {
            assert!(error.contains(text), "{error}");
        }
        // Waiting does not change a password.
        assert_eq!(other.times("AUTH right"), 1);
        name_primary(&right, "127.0.0.1", new_port);
        assert_eq!(save(&drv).await.unwrap(), KvApplyOutcome::Applied);
        assert_eq!((new.value("user:1"), used(&other).len()), ("bob".into(), 2));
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

    /// A certificate authority, and a server certificate for `localhost` that it signed.
    fn localhost_tls() -> (tempfile::NamedTempFile, tokio_rustls::TlsAcceptor) {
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
        (ca, tokio_rustls::TlsAcceptor::from(Arc::new(tls)))
    }

    #[tokio::test]
    async fn a_cluster_checks_the_certificate_of_every_node() {
        let (ca, acceptor) = localhost_tls();
        let (other_ca, _) = localhost_tls();
        let (first, first_mock, _) = spawn_mock_redis().await;
        let (second, second_mock, _) = spawn_mock_redis().await;
        let ports = [tls_for(first, acceptor.clone()).await, tls_for(second, acceptor).await];
        let slots = |host: &str| {
            let range = |from, to, port| {
                format!("*3\r\n:{from}\r\n:{to}\r\n*2\r\n{}:{port}\r\n", bulk(host))
            };
            format!("*2\r\n{}{}", range(0, 8191, ports[0]), range(8192, 16383, ports[1]))
        };
        let announce = |mock: &Mock, slots: String| {
            mock.script(move |c| match c[..] {
                [ref name, ref what] if name == "CLUSTER" => {
                    let reply = if what == "SLOTS" { slots.clone() } else { bulk("") };
                    Some((reply.into(), Duration::ZERO))
                }
                _ => None,
            });
        };
        announce(&first_mock, slots("localhost"));
        announce(&second_mock, slots("localhost"));
        let connect = async |ca: &tempfile::NamedTempFile| {
            let mut cfg = ConnectionConfig::new("c", EngineKind::Redis, EnvTag::Local);
            cfg.host = Some("localhost".into());
            cfg.port = Some(ports[0]);
            cfg.engine_options =
                Some(serde_json::from_str(r#"{"kind":"redis","topology":"cluster"}"#).unwrap());
            cfg.tls.enabled = true;
            cfg.tls.ca_cert_path = Some(ca.path().into());
            let ssh = SshTunnelManager::new(Vec::new(), std::env::temp_dir().join("manta-kh"));
            RedisDriver::connect(&cfg, &ResolvedSecrets::default(), Arc::new(ssh)).await
        };
        let drv = connect(&ca).await.unwrap();
        // `bar` has slot 5061, and `foo` has slot 12182.
        for (key, mock) in [("bar", &first_mock), ("foo", &second_mock)] {
            drv.execute_write("db0", &format!("SET {key} 1")).await.unwrap();
            assert_eq!(mock.value(key), "1");
        }
        let error = connect(&other_ca).await.err().unwrap().to_string();
        assert!(error.contains("TLS handshake failed"), "{error}");
        // The certificate is right for the first node, and wrong for the address that it announces.
        announce(&first_mock, slots("127.0.0.1"));
        let error = connect(&ca).await.err().unwrap().to_string();
        for text in ["TLS handshake failed", &format!("127.0.0.1:{}", ports[1])] {
            assert!(error.contains(text), "{error}");
        }
    }

    #[tokio::test]
    async fn the_certificate_must_fit_the_address_that_sentinel_gave() {
        let (ca, acceptor) = localhost_tls();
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
