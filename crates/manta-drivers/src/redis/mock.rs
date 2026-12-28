//! A small RESP server for the driver tests.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ::redis::cluster_routing::Slot;
use manta_core::classifier::redis::{FirstKey, first_key};
use manta_core::keyvalue::KvBytes;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// Type, TTL in seconds and value of each key.
type Store = BTreeMap<String, (String, i64, String)>;

type CommandLog = Arc<Mutex<Vec<(u32, Vec<String>)>>>;

/// Returns the reply to a command and how long to hold it back, or `None` for the usual reply.
type Script = Box<dyn FnMut(&[String]) -> Option<(Vec<u8>, Duration)> + Send>;

/// A port that refuses every connection. It stays taken, so that no other test listens on it.
pub(super) async fn closed_port() -> u16 {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let port = socket.local_addr().unwrap().port();
    std::mem::forget(socket);
    port
}

/// The nodes of a cluster, as `CLUSTER NODES` tells them.
#[derive(Debug, Clone)]
pub(super) struct MockNode {
    pub port: u16,
    pub replica_of: Option<u16>,
    pub epoch: u64,
    pub slots: Vec<(u16, u16)>,
    /// The slots of [`Self::slots`] that are moving, and the port of the new node.
    pub moving: Vec<(u16, u16)>,
}

/// What a node believes about the cluster. Nodes can share it.
pub(super) type View = Arc<Mutex<Vec<MockNode>>>;

pub(super) const HASH: &str = "5e884898da28047151d0e56f8dc6292773603d0d6aabbdd62a11ef721d1542d8";

#[derive(Clone, Default)]
pub(super) struct Mock {
    store: Arc<Mutex<Store>>,
    /// Every command received, with the database its connection had selected.
    log: CommandLog,
    /// The number of the connection that sent each of these commands.
    senders: Arc<Mutex<Vec<usize>>>,
    /// The same commands as the bytes on the wire.
    raw: Arc<Mutex<Vec<Vec<Vec<u8>>>>>,
    /// A command line whose next reply is held back.
    delayed: Arc<Mutex<Option<(String, Duration)>>>,
    /// Command lines that close the connection once, and whether they are answered first.
    hang_ups: Arc<Mutex<Vec<(String, bool)>>>,
    /// `HSET` is refused, as real Redis does while queueing when it is out of memory.
    out_of_memory: Arc<AtomicBool>,
    /// `MULTI` is refused, as real Redis does when the user lacks the permission.
    no_multi: Arc<AtomicBool>,
    /// Command lines with the reply they get once. Such a command does not run.
    answers: Arc<Mutex<Vec<(String, String)>>>,
    script: Arc<Mutex<Option<Script>>>,
    /// No `TYPE` or `PTTL` is answered before a connection has sent this many of them.
    metadata_batch: Arc<AtomicUsize>,
    /// The own port and the view of a node in cluster mode.
    cluster: Arc<Mutex<Option<(u16, View)>>>,
    /// The host of every node in `CLUSTER SLOTS` and `MOVED`, if it is not the address that
    /// `CLUSTER NODES` tells.
    endpoint: Arc<Mutex<Option<&'static str>>>,
    /// What the IDs of all nodes begin with, if not with `id`. The port follows.
    ids: Arc<Mutex<Option<&'static str>>>,
    /// Every key is refused, as a node does that does not reach most of the others.
    down: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    /// `master_replid` and `master_replid2`. Without them, all servers tell the same.
    history: Arc<Mutex<Option<(&'static str, &'static str)>>>,
    /// The `run_id`, or `None` for a user who may not run `INFO`.
    process: Arc<Mutex<Option<String>>>,
    connections: Arc<AtomicUsize>,
    open_connections: Arc<AtomicUsize>,
}

impl Mock {
    pub fn delay(&self, command: &str, by: Duration) {
        *self.delayed.lock().unwrap() = Some((command.into(), by));
    }

    /// Closes the connection after the next `command`.
    pub fn hang_up_after(&self, command: &str) {
        self.hang_ups.lock().unwrap().push((command.into(), true));
    }

    /// Runs the next `command`, then closes the connection without a reply.
    pub fn hang_up_instead_of_replying(&self, command: &str) {
        self.hang_ups.lock().unwrap().push((command.into(), false));
    }

    pub fn run_out_of_memory(&self) {
        self.out_of_memory.store(true, Ordering::SeqCst);
    }

    pub fn refuse_multi(&self) {
        self.no_multi.store(true, Ordering::SeqCst);
    }

    pub fn answer_once(&self, command: &str, reply: &str) {
        self.answers.lock().unwrap().push((command.into(), format!("{reply}\r\n")));
    }

    pub fn script(
        &self,
        reply: impl FnMut(&[String]) -> Option<(Vec<u8>, Duration)> + Send + 'static,
    ) {
        *self.script.lock().unwrap() = Some(Box::new(reply));
    }

    pub fn join(&self, port: u16, view: &View) {
        *self.cluster.lock().unwrap() = Some((port, view.clone()));
    }

    pub fn announce(&self, host: &'static str) {
        *self.endpoint.lock().unwrap() = Some(host);
    }

    /// The nodes get other IDs, as when somebody sets up the cluster again.
    pub fn begin_ids_with(&self, start: &'static str) {
        *self.ids.lock().unwrap() = Some(start);
    }

    pub fn refuse_every_key(&self) {
        self.down.store(true, Ordering::SeqCst);
    }

    pub fn set_history(&self, id: &'static str, id2: &'static str) {
        *self.history.lock().unwrap() = Some((id, id2));
    }

    /// Another process answers from now on. The open connections stay until a test ends them.
    pub fn set_process(&self, id: Option<&str>) {
        *self.process.lock().unwrap() = id.map(String::from);
    }

    /// The `next_cursor` for the position `at`.
    pub fn cursor(&self, at: &str) -> Option<String> {
        Some(format!("{at}@{}", self.process.lock().unwrap().as_ref()?))
    }

    /// Closes every new connection. The port stays taken: the mock of another test could get it.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    pub fn holds(&self, key: &str) -> bool {
        self.store.lock().unwrap().contains_key(key)
    }

    pub fn clear(&self) {
        self.store.lock().unwrap().clear();
    }

    /// The reply of a node in cluster mode, if it does not run the command as a single server does.
    fn cluster_reply(&self, args: &[Vec<u8>], asking: bool) -> Option<Vec<u8>> {
        let (port, view) = self.cluster.lock().unwrap().clone()?;
        let nodes = view.lock().unwrap();
        let host = self.endpoint.lock().unwrap().unwrap_or("127.0.0.1");
        let id = self.ids.lock().unwrap().unwrap_or("id");
        let args: Vec<KvBytes> = args.iter().cloned().map(KvBytes).collect();
        let word = |i: usize| args.get(i).map(|a| a.display().to_uppercase()).unwrap_or_default();
        match (word(0).as_str(), word(1).as_str()) {
            ("CLUSTER", "SLOTS") => {
                let mut ranges = Vec::new();
                for node in nodes.iter() {
                    for (from, to) in &node.slots {
                        ranges.push(array(&[
                            format!(":{from}\r\n").into_bytes(),
                            format!(":{to}\r\n").into_bytes(),
                            array(&[
                                bulk(host.as_bytes()),
                                format!(":{}\r\n", node.port).into_bytes(),
                                bulk(format!("{id}{}", node.port).as_bytes()),
                            ]),
                        ]));
                    }
                }
                return Some(array(&ranges));
            }
            ("CLUSTER", "NODES") => {
                let line = |node: &MockNode| {
                    let role = match node.replica_of {
                        Some(of) => format!("slave {id}{of}"),
                        None => "master -".into(),
                    };
                    let myself = if node.port == port { "myself," } else { "" };
                    let mut line = format!(
                        "{id}{0} 127.0.0.1:{0}@1 {myself}{role} 0 0 {1} connected",
                        node.port, node.epoch
                    );
                    node.slots.iter().for_each(|(a, b)| line += &format!(" {a}-{b}"));
                    if node.port == port {
                        let moving = node.moving.iter();
                        moving.for_each(|(s, to)| line += &format!(" [{s}->-{id}{to}]"));
                    }
                    line + "\n"
                };
                return Some(bulk(nodes.iter().map(line).collect::<String>().as_bytes()));
            }
            ("ASKING", _) => return Some(b"+OK\r\n".to_vec()),
            _ => {}
        }
        let slot = |key: &KvBytes| Slot::for_key(&key.0);
        let first = match word(0).as_str() {
            "WATCH" => 1,
            _ => match first_key(&args) {
                FirstKey::At(i) => i,
                _ => return None,
            },
        };
        let first = slot(&args[first]);
        let several = matches!(word(0).as_str(), "WATCH" | "MGET" | "DEL" | "RENAMENX");
        if several && args[1..].iter().any(|key| slot(key) != first) {
            let refusal = &b"-CROSSSLOT Keys in request don't hash to the same slot\r\n"[..];
            return Some(refusal.to_vec());
        }
        if self.down.load(Ordering::SeqCst) {
            return Some(b"-CLUSTERDOWN The cluster is down\r\n".to_vec());
        }
        let number = (0..).find(|n| Slot::new(*n) == Some(first)).unwrap();
        let serves = |node: &&MockNode| node.slots.iter().any(|(a, b)| (*a..=*b).contains(&number));
        match nodes.iter().find(serves) {
            Some(node) if node.port == port || asking => None,
            Some(node) => {
                Some(format!("-MOVED {number} {host}:{}\r\n", node.port).into_bytes())
            }
            None => Some(b"-CLUSTERDOWN Hash slot not served\r\n".to_vec()),
        }
    }

    pub fn hold_metadata_until(&self, commands: usize) {
        self.metadata_batch.store(commands, Ordering::SeqCst);
    }

    pub fn insert(&self, key: &str, kind: &str, value: &str) {
        let entry = (kind.into(), -1, value.into());
        self.store.lock().unwrap().insert(key.into(), entry);
    }

    /// How many connections were ever opened.
    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    pub fn open_connections(&self) -> usize {
        self.open_connections.load(Ordering::SeqCst)
    }

    pub fn log(&self) -> Vec<(u32, Vec<String>)> {
        self.log.lock().unwrap().clone()
    }

    pub fn raw(&self) -> Vec<Vec<Vec<u8>>> {
        self.raw.lock().unwrap().clone()
    }

    pub fn commands(&self) -> Vec<Vec<String>> {
        self.log().into_iter().map(|(_, c)| c).collect()
    }

    /// The command lines of each connection, in the order the connections were opened.
    pub fn sessions(&self) -> Vec<Vec<String>> {
        let commands = self.commands();
        let mut sessions = vec![Vec::new(); self.connections()];
        for (sender, command) in self.senders.lock().unwrap().iter().zip(commands) {
            sessions[*sender].push(command.join(" "));
        }
        sessions
    }

    /// How often the exact command line was received.
    pub fn times(&self, line: &str) -> usize {
        self.commands().iter().filter(|c| c.join(" ") == line).count()
    }

    pub fn value(&self, key: &str) -> String {
        self.store.lock().unwrap()[key].2.clone()
    }

    pub fn ttl(&self, key: &str) -> i64 {
        self.store.lock().unwrap()[key].1
    }
}

fn bulk(item: &[u8]) -> Vec<u8> {
    let mut out = format!("${}\r\n", item.len()).into_bytes();
    out.extend_from_slice(item);
    out.extend_from_slice(b"\r\n");
    out
}

fn array(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = format!("*{}\r\n", items.len()).into_bytes();
    out.extend(items.concat());
    out
}

fn bulk_array(items: &[&[u8]]) -> Vec<u8> {
    array(&items.iter().map(|i| bulk(i)).collect::<Vec<_>>())
}

/// The reply of `SCAN`, `HSCAN`, `SSCAN` or `ZSCAN`.
pub(super) fn scan_reply(cursor: u64, items: &[&[u8]]) -> Vec<u8> {
    array(&[bulk(cursor.to_string().as_bytes()), bulk_array(items)])
}

fn mock_reply(store: &mut Store, db: u32, toks: &[String]) -> Vec<u8> {
    let cmd = toks.first().map(|s| s.to_ascii_uppercase()).unwrap_or_default();
    let k = toks.get(1).cloned().unwrap_or_default();
    let arg = |i: usize| toks.get(i).cloned().unwrap_or_default();
    let number = |i: usize| toks.get(i).and_then(|s| s.parse::<i64>().ok()).unwrap_or(-1);
    match cmd.as_str() {
        "PING" => b"+PONG\r\n".to_vec(),
        "FLUSHDB" => {
            store.clear();
            b"+OK\r\n".to_vec()
        }
        "ROLE" => array(&[bulk(b"master"), b":0\r\n".to_vec(), array(&[])]),
        "AUTH" if toks.last().is_some_and(|p| p == "wrong") => {
            b"-WRONGPASS invalid username-password pair or user is disabled.\r\n".to_vec()
        }
        "SELECT" | "AUTH" | "WATCH" | "CLIENT" => b"+OK\r\n".to_vec(),
        "CONFIG" if arg(2) == "*" => bulk_array(&[
            b"requirepass",
            b"p1",
            b"masterauth",
            b"p2",
            b"primaryauth",
            b"p3",
            b"tls-key-file-pass",
            b"p4",
            b"maxmemory",
            b"100",
        ]),
        // Redis repeats an exact name the way it was asked for.
        "CONFIG" if arg(2) == "RequirePass" => bulk_array(&[b"RequirePass", b"p1"]),
        "CONFIG" => bulk_array(&[b"databases", b"4"]),
        "ACL" if k == "LIST" => {
            bulk_array(&[format!("user default on #{HASH} ~* &* +@all").as_bytes()])
        }
        "ACL" => array(&[
            bulk(b"flags"),
            bulk_array(&[b"on"]),
            bulk(b"passwords"),
            bulk_array(&[HASH.as_bytes()]),
            bulk(b"commands"),
            bulk(b"+@all"),
        ]),
        "INFO" => bulk(b"# Server\r\nredis_version:8.0.1\r\nos:Linux: x\r\n\r\n# Keyspace\r\ndb0:keys=3\r\n"),
        "COMMAND" => {
            let known = |name: &[u8]| bulk_array(&[name]);
            array(&[known(b"acl"), known(b"hpttl"), b"*-1\r\n".to_vec(), known(b"memory"), known(b"httl"), b"*-1\r\n".to_vec(), known(b"bgrewriteaof")])
        }
        "SCAN" => {
            let pat = toks.get(3).map(String::as_str).unwrap_or("*");
            let prefix = pat.trim_end_matches('*');
            let matched: Vec<&[u8]> = store
                .keys()
                .filter(|k| pat == "*" || k.starts_with(prefix))
                .map(|k| k.as_bytes())
                .collect();
            scan_reply(0, &matched)
        }
        "DBSIZE" => format!(":{}\r\n", store.len()).into_bytes(),
        "TYPE" => {
            let ty = store.get(&k).map(|e| e.0.as_str()).unwrap_or("none");
            format!("+{ty}\r\n").into_bytes()
        }
        "EXISTS" => format!(":{}\r\n", i64::from(store.contains_key(&k))).into_bytes(),
        "TTL" => format!(":{}\r\n", store.get(&k).map(|e| e.1).unwrap_or(-2)).into_bytes(),
        "PTTL" => {
            let ms = match store.get(&k) {
                Some(e) if e.1 >= 0 => e.1 * 1000,
                Some(_) => -1,
                None => -2,
            };
            format!(":{ms}\r\n").into_bytes()
        }
        "GET" if k == "k" => bulk(format!("from db{db}").as_bytes()),
        "GET" if k == "bin" => bulk(&[0xff]),
        "GET" => match store.get(&k) {
            Some((_, _, v)) => bulk(v.as_bytes()),
            None => b"$-1\r\n".to_vec(),
        },
        "STRLEN" => format!(":{}\r\n", store.get(&k).map_or(0, |e| e.2.len())).into_bytes(),
        "GETRANGE" => {
            let value = store.get(&k).map_or(&[][..], |e| e.2.as_bytes());
            let end = value.len().min(number(3) as usize + 1);
            bulk(&value[end.min(number(2) as usize)..end])
        }
        "JSON.GET" => match store.get(&k) {
            Some((_, _, v)) => bulk(v.as_bytes()),
            None => b"$-1\r\n".to_vec(),
        },
        "OBJECT" => bulk(b"raw"),
        "MEMORY" if k == "HELP" => bulk_array(&[b"MEMORY <subcommand>", b"DOCTOR", b"USAGE <key>"]),
        "MEMORY" => b":64\r\n".to_vec(),
        "HPTTL" => array(&vec![b":5000\r\n".to_vec(); toks.len() - 4]),
        "HTTL" => array(&vec![b":5\r\n".to_vec(); toks.len() - 4]),
        "HSCAN" => scan_reply(0, &[b"name", b"bob"]),
        "SSCAN" => scan_reply(0, &[b"a", b"b"]),
        "ZSCAN" => scan_reply(0, &[b"a", b"1"]),
        "XLEN" => b":2\r\n".to_vec(),
        "XREVRANGE" => array(&[array(&[bulk(b"1-0"), bulk_array(&[b"a", b"x"])])]),
        "XINFO" => array(&[array(&[
            bulk(b"name"),
            bulk(b"g1"),
            bulk(b"consumers"),
            b":1\r\n".to_vec(),
            bulk(b"pending"),
            b":3\r\n".to_vec(),
            bulk(b"last-delivered-id"),
            bulk(b"1-0"),
            bulk(b"lag"),
            b"$-1\r\n".to_vec(),
        ])]),
        "HGETALL" if k == "cfg" => bulk_array(&[b"a", &[0xff, 0x00]]),
        "HGETALL" => bulk_array(&[b"name", b"bob"]),
        "LRANGE" | "SMEMBERS" | "ZRANGE" => bulk_array(&[b"a", b"b"]),
        "LLEN" | "SCARD" | "ZCARD" | "HLEN" => {
            format!(":{}\r\n", if k.starts_with("big") { 201 } else { 2 }).into_bytes()
        }
        "SET" => {
            store.insert(k, ("string".into(), -1, arg(2)));
            b"+OK\r\n".to_vec()
        }
        "INCR" => {
            let entry = store.entry(k).or_insert(("string".into(), -1, "0".into()));
            entry.2 = (entry.2.parse::<i64>().unwrap() + 1).to_string();
            format!(":{}\r\n", entry.2).into_bytes()
        }
        "HSET" | "RPUSH" => {
            let ty = if cmd == "HSET" { "hash" } else { "list" };
            let entry = store.entry(k).or_insert((ty.into(), -1, String::new()));
            entry.2 = toks[2..].join(",");
            b":1\r\n".to_vec()
        }
        "EXPIRE" | "PEXPIRE" => {
            let ttl = if cmd == "EXPIRE" { number(2) } else { (number(2) + 999) / 1000 };
            if let Some(e) = store.get_mut(&k) {
                e.1 = ttl;
            }
            b":1\r\n".to_vec()
        }
        "PERSIST" => {
            if let Some(e) = store.get_mut(&k) {
                e.1 = -1;
            }
            b":1\r\n".to_vec()
        }
        "HPEXPIRE" | "HEXPIRE" => b"*1\r\n:1\r\n".to_vec(),
        "TIME" => bulk_array(&[b"1000", b"500000"]),
        "RENAMENX" => {
            let entry = store.remove(&k).expect("the key exists");
            store.insert(arg(2), entry);
            b":1\r\n".to_vec()
        }
        "DEL" | "UNLINK" => format!(":{}\r\n", i64::from(store.remove(&k).is_some())).into_bytes(),
        _ => b"-ERR unknown command\r\n".to_vec(),
    }
}

/// Reads one command, which clients always send as an array of bulk strings.
async fn read_command(reader: &mut BufReader<TcpStream>) -> Option<Vec<Vec<u8>>> {
    let mut args = Vec::new();
    for _ in 0..read_length(reader, '*').await? {
        let mut arg = vec![0; read_length(reader, '$').await? + 2];
        reader.read_exact(&mut arg).await.ok()?;
        arg.truncate(arg.len() - 2);
        args.push(arg);
    }
    Some(args)
}

async fn read_length(reader: &mut BufReader<TcpStream>, prefix: char) -> Option<usize> {
    let mut line = String::new();
    reader.read_line(&mut line).await.ok()?;
    line.trim_end().strip_prefix(prefix)?.parse().ok()
}

pub(super) async fn spawn_mock_redis() -> (u16, Mock, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mock = Mock::default();
    mock.set_process(Some(&format!("run-{port}")));
    {
        let mut m = mock.store.lock().unwrap();
        m.insert("user:1".into(), ("string".into(), 120, "alice".into()));
        m.insert("user:2".into(), ("hash".into(), -1, "name=bob".into()));
        m.insert("session:abc".into(), ("list".into(), 60, "a,b".into()));
        m.insert("big".into(), ("list".into(), -1, "a".into()));
        m.insert("big_set".into(), ("set".into(), -1, "a".into()));
        m.insert("big_zset".into(), ("zset".into(), -1, "a".into()));
        m.insert("big_hash".into(), ("hash".into(), -1, "a".into()));
        m.insert("doc".into(), ("ReJSON-RL".into(), -1, r#"{"a":1}"#.into()));
        // `PTTL` answers 0: less than a millisecond is left.
        m.insert("expiring".into(), ("string".into(), 0, "a".into()));
        m.insert("board".into(), ("zset".into(), -1, "a".into()));
        m.insert("cfg".into(), ("hash".into(), -1, "a".into()));
        m.insert("events".into(), ("stream".into(), -1, "e".into()));
    }
    let server = mock.clone();
    let handle = tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            if server.stopped.load(Ordering::SeqCst) {
                continue;
            }
            let number = server.connections.fetch_add(1, Ordering::SeqCst);
            server.open_connections.fetch_add(1, Ordering::SeqCst);
            let server = server.clone();
            tokio::spawn(async move {
                serve(server.clone(), sock, number).await;
                server.open_connections.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    (port, mock, handle)
}

/// Removes and returns what the test planned for the command `line`.
fn take_line<T>(plans: &Mutex<Vec<(String, T)>>, line: &str) -> Option<T> {
    let mut plans = plans.lock().unwrap();
    plans.iter().position(|(c, _)| c == line).map(|i| plans.remove(i).1)
}

async fn serve(server: Mock, sock: TcpStream, number: usize) {
    let mut db = 0;
    // `MULTI` queue, and whether a command was refused while queueing.
    let mut queue: Option<(Vec<Vec<String>>, bool)> = None;
    // Replies to `TYPE` and `PTTL` that wait for `metadata_batch`, and their number.
    let mut held = (Vec::new(), 0);
    let mut asking = false;
    let mut reader = BufReader::new(sock);
    let mut identified = false;
    while let Some(args) = read_command(&mut reader).await {
        let toks: Vec<String> =
            args.iter().map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        // Every connection begins with this question. It is not in the log, and no test plans its
        // reply.
        if toks.join(" ") == "INFO server" && !std::mem::replace(&mut identified, true) {
            let reply = match &*server.process.lock().unwrap() {
                Some(id) => bulk(format!("# Server\r\nrun_id:{id}\r\n").as_bytes()),
                None => b"-NOPERM this user has no permissions to run the 'info' command\r\n".to_vec(),
            };
            let _ = reader.get_mut().write_all(&reply).await;
            continue;
        }
        let from_cluster = server.cluster_reply(&args, std::mem::take(&mut asking));
        server.raw.lock().unwrap().push(args);
        let cmd = toks.first().map(|s| s.to_ascii_uppercase()).unwrap_or_default();
        {
            let mut log = server.log.lock().unwrap();
            log.push((db, toks.clone()));
            server.senders.lock().unwrap().push(number);
        }
        asking = cmd == "ASKING";
        if cmd == "SELECT" {
            db = toks.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        }
        let line = toks.join(" ");
        let mut answer = take_line(&server.answers, &line).map(String::into_bytes);
        if answer.is_none() && line == "INFO replication" {
            let (id, id2) = server.history.lock().unwrap().unwrap_or(("same", "0"));
            let text = format!("role:master\r\nmaster_replid:{id}\r\nmaster_replid2:{id2}\r\n");
            answer = Some(bulk(text.as_bytes()));
        }
        let scripted = server.script.lock().unwrap().as_mut().and_then(|script| script(&toks));
        if let Some((reply, delay)) = scripted {
            tokio::time::sleep(delay).await;
            answer = Some(reply);
        }
        if answer.is_none() && let Some(reply) = from_cluster {
            if let Some((_, aborted)) = queue.as_mut() {
                *aborted = true;
            }
            answer = Some(reply);
        }
        let mut reply: Vec<u8> = match (cmd.as_str(), queue.as_mut()) {
            _ if answer.is_some() => answer.unwrap_or_default(),
            ("MULTI", _) if server.no_multi.load(Ordering::SeqCst) => {
                b"-NOPERM User default has no permissions to run the 'multi' command\r\n".to_vec()
            }
            ("MULTI", _) => {
                queue = Some((Vec::new(), false));
                b"+OK\r\n".to_vec()
            }
            ("DISCARD", _) => {
                queue = None;
                b"+OK\r\n".to_vec()
            }
            ("EXEC", _) => match queue.take() {
                Some((commands, false)) => {
                    let mut store = server.store.lock().unwrap();
                    let replies: Vec<Vec<u8>> =
                        commands.iter().map(|c| mock_reply(&mut store, db, c)).collect();
                    array(&replies)
                }
                _ => b"-EXECABORT Transaction discarded\r\n".to_vec(),
            },
            ("HSET", Some((_, aborted))) if server.out_of_memory.load(Ordering::SeqCst) => {
                *aborted = true;
                b"-OOM command not allowed\r\n".to_vec()
            }
            (_, Some((commands, _))) => {
                commands.push(toks.clone());
                b"+QUEUED\r\n".to_vec()
            }
            _ => mock_reply(&mut server.store.lock().unwrap(), db, &toks),
        };
        let batch = server.metadata_batch.load(Ordering::SeqCst);
        if batch > 0 && matches!(cmd.as_str(), "TYPE" | "PTTL") {
            held.0.append(&mut reply);
            held.1 += 1;
            if held.1 == batch {
                reply = std::mem::take(&mut held.0);
            }
        }
        let delayed = server.delayed.lock().unwrap().take_if(|(d, _)| *d == line);
        if let Some((_, by)) = delayed {
            tokio::time::sleep(by).await;
        }
        let hang_up = take_line(&server.hang_ups, &line);
        if hang_up != Some(false) {
            let _ = reader.get_mut().write_all(&reply).await;
        }
        if hang_up.is_some() {
            return;
        }
    }
}
