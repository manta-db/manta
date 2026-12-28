//! Redis Cluster: the slot map, one [`Server`] for each node, and which node gets a command.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use ::redis::aio::MultiplexedConnection;
use ::redis::cluster_routing::Slot;
use ::redis::{Arg, Cmd, Pipeline, Value, cmd, from_redis_value, parse_redis_value, pipe};
use futures_util::StreamExt;
use futures_util::future::join_all;
use futures_util::stream::FuturesUnordered;
use manta_core::classifier::redis::{FirstKey, first_key};
use manta_core::driver::{ColumnInfo, QueryResult};
use manta_core::keyvalue::{KvBytes, KvScanRequest, MAYBE_SAVED};
use manta_core::{MantaError, Result};
use serde::{Deserialize, Serialize};

use super::connect::{
    Address, Connector, Process, Server, command, error_text, lock, redis_error, server_message,
    within,
};
use super::reply::to_query_result;
use super::scan::{Cursor, Names, SCAN_COUNT, TIME_BUDGET, not_a_position};

/// A dialed address that fails is often one that only the network of the nodes knows.
const UNREACHABLE: &str = "This computer may not reach the addresses that the nodes announce, for \
                           example those of a private or container network";

fn slot_of(key: &[u8]) -> u16 {
    /// The library does not tell the number of a slot.
    static NUMBERS: LazyLock<HashMap<Slot, u16>> =
        LazyLock::new(|| (0..).map_while(|n| Some((Slot::new(n)?, n))).collect());
    NUMBERS[&Slot::for_key(key)]
}

fn name((host, port): &Address) -> String {
    format!("{host}:{port}")
}

/// Splits `host:port`. An IPv6 host has no brackets here. Without a host, it is the one of `asked`.
fn address(text: &str, asked: &Address) -> Option<Address> {
    let (host, port) = text.rsplit_once(':')?;
    Some((known_host(host, asked), port.parse().ok()?))
}

/// Nodes that do not know their own address announce none, or `?`.
fn known_host(host: &str, asked: &Address) -> String {
    if matches!(host, "" | "?") { asked.0.clone() } else { host.into() }
}

/// A primary, in the words of `CLUSTER SLOTS`: `CLUSTER NODES` can tell another host for it, so
/// only the ID says that both mean the same node.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Node {
    address: Address,
    id: String,
}

/// Which primary serves which slots.
#[derive(Debug, Clone, Default)]
struct SlotMap {
    /// Of the newest primary in it. Each takeover gets a higher one.
    epoch: u64,
    ranges: Vec<(u16, u16, Node)>,
    /// The IDs of all nodes that `CLUSTER SLOTS` tells, with the replicas.
    known: BTreeSet<String>,
}

impl SlotMap {
    /// Reads the reply to `CLUSTER SLOTS` of the node `asked`.
    fn parse(reply: Value, asked: &Address) -> Result<Self> {
        let unexpected = || MantaError::Driver("the reply to CLUSTER SLOTS is unexpected".into());
        let Value::Array(ranges) = reply else { return Err(unexpected()) };
        let (mut map, mut known) = (Vec::new(), BTreeSet::new());
        for range in ranges {
            let Value::Array(parts) = range else { return Err(unexpected()) };
            let mut parts = parts.into_iter();
            let mut number = || {
                parts.next().and_then(|n| from_redis_value::<u16>(n).ok()).ok_or_else(unexpected)
            };
            let (from, to) = (number()?, number()?);
            // The primary comes first, then its replicas.
            let Some(Value::Array(node)) = parts.next() else { return Err(unexpected()) };
            let mut node = node.into_iter();
            let host: Option<String> =
                node.next().and_then(|host| from_redis_value(host).ok()).flatten();
            let port = node.next().and_then(|port| from_redis_value(port).ok());
            let host = known_host(host.as_deref().unwrap_or_default(), asked);
            let address = (host, port.ok_or_else(unexpected)?);
            let id: String =
                node.next().and_then(|id| from_redis_value(id).ok()).unwrap_or_default();
            known.insert(id.clone());
            known.extend(parts.filter_map(|replica| match replica {
                Value::Array(replica) => from_redis_value(replica.into_iter().nth(2)?).ok(),
                _ => None,
            }));
            map.push((from, to, Node { address, id }));
        }
        map.sort();
        known.remove("");
        Ok(Self { epoch: 0, ranges: map, known })
    }

    fn owner(&self, slot: u16) -> Option<&Address> {
        let mut ranges = self.ranges.iter();
        ranges.find(|(from, to, _)| (*from..=*to).contains(&slot)).map(|(.., node)| &node.address)
    }

    fn primaries(&self) -> Vec<Node> {
        let mut nodes: Vec<Node> = self.ranges.iter().map(|(.., node)| node.clone()).collect();
        nodes.sort();
        nodes.dedup();
        nodes
    }

    fn addresses(&self) -> Vec<Address> {
        self.primaries().into_iter().map(|node| node.address).collect()
    }

    /// The IDs of the primaries.
    fn ids(&self) -> BTreeSet<&str> {
        self.ranges.iter().map(|(.., node)| &*node.id).collect()
    }

    /// Changes when the slots of the primary `id` do.
    fn digest(&self, id: &str) -> u64 {
        let mut hasher = DefaultHasher::new();
        for (from, to, _) in self.ranges.iter().filter(|(.., node)| node.id == id) {
            (from, to).hash(&mut hasher);
        }
        hasher.finish()
    }
}

/// A line of `CLUSTER NODES`.
#[derive(Debug, Clone, PartialEq)]
struct NodeLine {
    id: String,
    /// The node that was asked.
    is_me: bool,
    is_primary: bool,
    /// The node that was asked does not reach this one.
    fails: bool,
    epoch: u64,
    slots: Vec<(u16, u16)>,
    /// The nodes that slots of this one are moving to. Only the node that was asked tells them.
    moving_to: Vec<String>,
}

fn parse_nodes(text: &str) -> Vec<NodeLine> {
    let line = |line: &str| {
        let parts: Vec<&str> = line.split(' ').collect();
        let (mut slots, mut moving_to) = (Vec::new(), Vec::new());
        for part in parts.get(8..).unwrap_or_default() {
            if let Some((_, to)) = part.trim_matches(['[', ']']).split_once("->-") {
                moving_to.push(to.to_string());
            } else {
                let (from, to) = part.split_once('-').unwrap_or((part, part));
                if let (Ok(from), Ok(to)) = (from.parse(), to.parse()) {
                    slots.push((from, to));
                }
            }
        }
        let has = |name: &str| parts.get(2).is_some_and(|f| f.split(',').any(|f| f == name));
        Some(NodeLine {
            id: parts.first()?.to_string(),
            is_me: has("myself"),
            is_primary: has("master"),
            fails: has("fail") || has("fail?"),
            epoch: parts.get(6)?.parse().ok()?,
            slots,
            moving_to,
        })
    };
    text.lines().filter_map(line).collect()
}

/// What one node says about the cluster.
struct View {
    /// The node that was asked.
    address: Address,
    map: SlotMap,
    /// The reply to `CLUSTER NODES`, or why the node refused it. The slots alone are enough for
    /// commands with a key.
    nodes: std::result::Result<Vec<NodeLine>, String>,
}

impl View {
    fn lines(&self) -> impl Iterator<Item = &NodeLine> {
        self.nodes.iter().flatten()
    }

    fn is_of(&self, id: &str) -> bool {
        self.lines().any(|node| node.is_me && node.id == id)
    }

    /// The nodes that keys of the one that was asked are moving to.
    fn moving_to(&self) -> impl Iterator<Item = &String> {
        self.lines().flat_map(|node| &node.moving_to)
    }

    /// The IDs of all nodes that it tells.
    fn ids(&self) -> BTreeSet<&String> {
        self.map.known.iter().chain(self.lines().map(|node| &node.id)).collect()
    }

    /// Whether it is about the cluster of `map`: it tells a node of it, or a primary of `map` gave
    /// it. Nodes get new IDs when somebody sets up the cluster again.
    fn is_about(&self, map: &SlotMap) -> bool {
        self.knows(map) || map.addresses().contains(&self.address)
    }

    fn knows(&self, map: &SlotMap) -> bool {
        self.known_of(map) > 0
    }

    /// One node can join another cluster and keep its ID, but not most of them.
    fn knows_most(&self, map: &SlotMap) -> bool {
        2 * self.known_of(map) > map.known.len()
    }

    /// Whether it can tell about the cluster of `map` while other nodes of it are silent. Half of
    /// them are enough if they still serve slots, because a node loses its slots when it leaves.
    fn stands_for(&self, map: &SlotMap) -> bool {
        let serving = self.map.known.intersection(&map.known).count();
        self.knows_most(map) || 2 * serving >= map.known.len()
    }

    fn known_of(&self, map: &SlotMap) -> usize {
        self.ids().iter().filter(|id| map.known.contains(**id)).count()
    }
}

/// What the nodes that answered say, with the newest view first. A node that is cut off from the
/// others still believes in an old state.
struct Views {
    answers: Vec<View>,
    failed: Vec<(Address, MantaError)>,
    /// Nodes that belong to another cluster than the one that is open. The settings can name them,
    /// or they got the address of an old node, or left the cluster.
    foreign: Vec<Address>,
    /// The nodes of the settings.
    seeds: Vec<Address>,
}

impl Views {
    /// Keeps only the answers about the cluster of `map` in `answers`.
    fn sort_out(&mut self, map: &SlotMap) {
        // Views of the same cluster tell the same nodes.
        let mut clusters: Vec<Vec<View>> = Vec::new();
        for view in self.answers.drain(..) {
            let ids = view.ids();
            let same = |other: &View| !other.ids().is_disjoint(&ids);
            let (joined, others): (Vec<_>, Vec<_>) =
                clusters.into_iter().partition(|cluster| cluster.iter().any(same));
            clusters = others;
            let mut joined: Vec<View> = joined.into_iter().flatten().collect();
            joined.push(view);
            clusters.push(joined);
        }
        // An address can belong to another cluster by now, so the IDs count first.
        let addresses = map.addresses();
        let score = |cluster: &Vec<View>| {
            let ids: BTreeSet<&String> = cluster.iter().flat_map(View::ids).collect();
            (
                map.known.iter().filter(|id| ids.contains(id)).count(),
                cluster.iter().filter(|view| addresses.contains(&view.address)).count(),
            )
        };
        let best = clusters.iter().map(score).max().filter(|best| *best != (0, 0));
        // With two that fit equally well, nobody knows which one was open.
        let sure = clusters.iter().filter(|cluster| Some(score(cluster)) == best).count() == 1;
        for cluster in clusters {
            match sure && Some(score(&cluster)) == best {
                true => self.answers = cluster,
                false => self.foreign.extend(cluster.into_iter().map(|view| view.address)),
            }
        }
        self.answers.sort_by_key(|view| Reverse(view.map.epoch));
    }

    /// Fails if no node of the cluster answered.
    fn newest(&mut self) -> Result<&View> {
        // The other nodes know no other password.
        let login = self.failed.iter().position(|(_, e)| matches!(e, MantaError::Auth(_)));
        match self.answers.first() {
            Some(view) => Ok(view),
            None if let Some((foreign, in_settings)) = self.foreign() => {
                let advice = match in_settings {
                    true => format!("Check the nodes in the connection settings, then {CONNECT_AGAIN}"),
                    false => format!("You have to {CONNECT_AGAIN}"),
                };
                let mut why = vec![
                    foreign,
                    format!("No node of the cluster that is open answered. {advice}"),
                ];
                why.extend(self.failed.drain(..).map(|(_, e)| error_text(e)));
                Err(MantaError::Connection(why.join(". ")))
            }
            None if let Some(i) = login => Err(self.failed.remove(i).1),
            None => Err(no_map(self.failed.drain(..).map(|(_, e)| error_text(e)).collect())),
        }
    }

    /// Names a node of another cluster, if there is one, and whether it is one of the settings.
    fn foreign(&self) -> Option<(String, bool)> {
        let named = self.foreign.iter().find(|node| self.seeds.contains(node));
        let node = named.or(self.foreign.first())?;
        let node = name(node);
        let what = format!("{node} belongs to another cluster than the one that is open");
        Some((what, named.is_some()))
    }

    /// Fails if no answer stands for the cluster of `map` and a primary of it is silent. The
    /// others may have been set up again, but another cluster that got their addresses, or one of
    /// these nodes, looks the same.
    fn same_or_set_up_again(&self, map: &SlotMap) -> Result<()> {
        if self.answers.iter().any(|view| view.stands_for(map)) {
            return Ok(());
        }
        let primaries = map.addresses();
        let silent = self.failed.iter().find(|(node, _)| primaries.contains(node));
        match (self.answers.first(), silent) {
            (Some(view), Some((silent, _))) => Err(MantaError::Connection(format!(
                "{} does not know enough of the cluster that is open, and {} does not answer, \
                 so this may be another cluster. You have to {CONNECT_AGAIN}",
                name(&view.address),
                name(silent)
            ))),
            _ => Ok(()),
        }
    }

    /// Fails if a node does not tell enough to know which slots are moving, or who took over.
    fn all_tell_nodes(&self) -> Result<()> {
        self.answers.iter().try_for_each(|view| match &view.nodes {
            Ok(_) => Ok(()),
            Err(why) => Err(needs_nodes(&view.address, why)),
        })
    }

    fn of(&self, id: &str) -> Option<&View> {
        self.answers.iter().find(|view| view.is_of(id))
    }

    /// Fails unless each primary has answered and all agree who the primaries are. Otherwise a
    /// command for every primary could miss one.
    fn agree(&self) -> Result<()> {
        self.all_tell_nodes()?;
        let Some(newest) = self.answers.first() else { return Ok(()) };
        let refuse = |why: String| Err(MantaError::Connection(why));
        let primaries = newest.map.primaries();
        for node in &primaries {
            if self.of(&node.id).is_none() {
                let why = self.failed.iter().find(|(failed, _)| *failed == node.address);
                let why = why.map_or("it did not answer", |(_, e)| match e {
                    MantaError::Connection(m) | MantaError::Auth(m) | MantaError::Driver(m) => m,
                    _ => "it did not answer",
                });
                let node = name(&node.address);
                let why = why.strip_prefix(&format!("{node}: ")).unwrap_or(why);
                return refuse(format!("the primary {node} cannot be asked: {why}"));
            }
        }
        let ids = newest.map.ids();
        let counts = |view: &&View| {
            view.map.epoch == newest.map.epoch || ids.iter().any(|id| view.is_of(id))
        };
        for view in self.answers.iter().filter(counts) {
            if view.map.ids() != ids {
                return refuse(
                    "the nodes of the cluster do not agree yet which of them are primaries. Try \
                     again in a moment"
                        .into(),
                );
            }
            if view.moving_to().any(|to| !ids.contains(&**to)) {
                return refuse(NEW_NODE.into());
            }
            let fails = |p: &&Node| view.lines().any(|node| node.fails && node.id == p.id);
            let lost = primaries.iter().find(fails);
            if let Some(lost) = lost {
                let lost = name(&lost.address);
                return refuse(format!(
                    "a part of the cluster does not reach the primary {lost}, so a replica may be \
                     about to replace it. Try again in a moment"
                ));
            }
        }
        Ok(())
    }
}

fn needs_nodes(node: &Address, why: &str) -> MantaError {
    MantaError::Connection(format!(
        "Manta needs the right to run `CLUSTER NODES` for this, but {} refused it: {why}",
        name(node)
    ))
}

const NEW_NODE: &str = "the cluster is moving keys to a node that has no slots yet. Try again in a \
                        moment";

/// Whether a node of `now` serves slots that another one served in `before`, although it was a
/// replica then or is new. Slots that move between primaries lose nothing, but a replica may lack
/// the last writes.
fn replica_took_over(before: &[NodeLine], now: &[NodeLine]) -> bool {
    let overlap = |a: &NodeLine, b: &NodeLine| {
        a.slots.iter().any(|(from, to)| b.slots.iter().any(|(f, t)| from <= t && f <= to))
    };
    now.iter().any(|node| {
        let was_primary = before.iter().any(|old| old.id == node.id && old.is_primary);
        !was_primary && before.iter().any(|old| old.id != node.id && overlap(old, node))
    })
}

/// Where a node says that a command belongs. It did not run the command.
enum Redirect {
    Moved(Address),
    Ask(Address),
    /// The node does not say where. It may be cut off from the others.
    Down,
}

fn redirect(text: &str, asked: &Address) -> Option<Redirect> {
    // Part of a transaction ran.
    if text.contains(MAYBE_SAVED) {
        return None;
    }
    let mut words = text.split(' ');
    let kind = match words.next()? {
        "MOVED" => Redirect::Moved,
        "ASK" => Redirect::Ask,
        "CLUSTERDOWN" => return Some(Redirect::Down),
        _ => return None,
    };
    address(words.nth(1)?, asked).map(kind)
}

/// The words of a server about slots, so that a user can act on them.
fn plain(text: String) -> String {
    let code = text.split(' ').next().unwrap_or_default();
    let why = match code {
        _ if text.contains(MAYBE_SAVED) => return text,
        "MOVED" => "The cluster is moving slots, so this did not run. Try again in a moment",
        "ASK" => {
            "This key is moving to another node of the cluster, so this did not run. Try again in \
             a moment"
        }
        "TRYAGAIN" => {
            "The keys are moving to another node of the cluster, so this did not run. Try again \
             in a moment"
        }
        "CROSSSLOT" => {
            "The keys are in different slots of the cluster, so one command cannot use them \
             together. Keys with the same part in braces, such as {user1}:a and {user1}:b, share \
             a slot"
        }
        "CLUSTERDOWN" => {
            return format!("{text}, so this did not run. A part of the cluster does not work now");
        }
        _ => return text,
    };
    format!("{code} {why}")
}

fn plain_error(e: MantaError) -> MantaError {
    match e {
        MantaError::Driver(text) => MantaError::Driver(plain(text)),
        e => e,
    }
}

/// `text` as the reply to one command of a pipeline.
fn refused(text: &str) -> Value {
    let line = text.replace(['\r', '\n'], " ");
    parse_redis_value(format!("-{line}\r\n").as_bytes()).unwrap_or(Value::Nil)
}

fn refusal_text(reply: &Value) -> Option<String> {
    match reply {
        Value::ServerError(e) => Some(server_message(e.code(), e.details())),
        _ => None,
    }
}

/// A write that got this error did not reach a server.
fn was_not_sent(e: &MantaError) -> bool {
    matches!(e, MantaError::Connection(m) if !m.contains(MAYBE_SAVED))
}

/// The node did not run the command, and another one may serve its slot now.
fn may_have_moved(e: &MantaError) -> bool {
    let down = |text: &str| text.starts_with("CLUSTERDOWN") && !text.contains(MAYBE_SAVED);
    was_not_sent(e) || matches!(e, MantaError::Driver(text) if down(text))
}

/// Part of the error of a connection that cannot find its cluster any more.
const CONNECT_AGAIN: &str = "connect again";

fn needs_new_connection(e: &MantaError) -> bool {
    matches!(e, MantaError::Connection(m) if m.contains(CONNECT_AGAIN))
}

fn nothing_written(e: MantaError) -> MantaError {
    match e {
        MantaError::Connection(m) if !m.contains(MAYBE_SAVED) => {
            MantaError::Connection(format!("nothing was written, because {m}"))
        }
        e => e,
    }
}

/// The slot of a command that the driver itself makes. Its key is one of the first arguments.
fn slot_of_command(cmd: &Cmd) -> Option<u16> {
    let start = |arg: Arg<&[u8]>| match arg {
        Arg::Simple(bytes) => KvBytes(bytes.to_vec()),
        _ => KvBytes(Vec::new()),
    };
    let args: Vec<KvBytes> = cmd.args_iter().take(3).map(start).collect();
    match first_key(&args) {
        FirstKey::At(i) => Some(slot_of(&args[i].0)),
        FirstKey::None | FirstKey::Incomplete | FirstKey::Unknown => None,
    }
}

/// Whether the command goes on at a cursor of one server.
fn goes_on(cmd: &Cmd) -> bool {
    let mut args = cmd.args_iter();
    let is = |arg: Option<Arg<&[u8]>>, text: &[u8]| {
        matches!(arg, Some(Arg::Simple(bytes)) if bytes == text)
    };
    let name = args.next();
    let scans = [&b"HSCAN"[..], b"SSCAN", b"ZSCAN"].iter().any(|scan| is(name.clone(), scan));
    scans && !is(args.nth(1), b"0")
}

/// `name` with a number in the part that chooses the slot. The start stays the same, because the
/// rights of a user can depend on it.
fn in_another_slot(name: &KvBytes, n: u32) -> KvBytes {
    let name = &name.0;
    let tag = name.iter().position(|byte| *byte == b'{').and_then(|open| {
        let len = name[open + 1..].iter().position(|byte| *byte == b'}')?;
        (len > 0).then_some((open + 1, open + 1 + len))
    });
    let n = n.to_string();
    KvBytes(match tag {
        Some((from, to)) => [&name[..from], n.as_bytes(), &name[to..]].concat(),
        None => [&name[..], b":", n.as_bytes()].concat(),
    })
}

/// Where a scan of the whole cluster goes on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct ClusterCursor {
    /// The ID of a primary.
    pub node: String,
    /// See [`SlotMap::digest`]. Of `node` when the scan began.
    pub slots: u64,
    pub cursor: u64,
    /// The process of `node` that gave `cursor`, or `None` before its first reply.
    pub process: Option<String>,
    /// The primaries that come after `node`, with their slots.
    pub remaining: Vec<(String, u64)>,
}

impl ClusterCursor {
    pub fn encode(&self) -> String {
        serde_json::json!(self).to_string()
    }

    pub fn decode(s: &str) -> Result<Self> {
        serde_json::from_str(s).map_err(|_| not_a_position(s))
    }
}

/// What the last look at the nodes showed, and how often a replica had taken over by then.
#[derive(Default)]
struct Seen {
    nodes: Vec<NodeLine>,
    takeovers: u64,
}

pub(super) struct Cluster {
    /// With the addresses of the settings. It opens no connections itself.
    connector: Connector,
    nodes: Mutex<HashMap<Address, Arc<Server>>>,
    map: Mutex<Arc<SlotMap>>,
    /// Held while the map is read again, so that commands that found the same old map wait for one
    /// answer.
    refreshing: tokio::sync::Mutex<()>,
    seen: tokio::sync::Mutex<Seen>,
}

/// The replies to a command that has no key.
enum Replies {
    One(Value),
    /// Of each primary.
    All(Vec<(Address, Value)>),
}

impl Cluster {
    /// Reads the slot map from the first node of the settings that answers, and checks that one of
    /// the nodes it names can be reached.
    pub async fn connect(connector: Connector) -> Result<Self> {
        let cluster = Self {
            connector,
            nodes: Mutex::default(),
            map: Mutex::default(),
            refreshing: tokio::sync::Mutex::default(),
            seen: tokio::sync::Mutex::default(),
        };
        let deadline = tokio::time::Instant::now() + cluster.connector.limits.total;
        let (seed, map) = cluster.ask_for_map(cluster.connector.seeds(), deadline).await?;
        cluster.keep(map, true);
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let limit = cluster.connector.limits.primary.min(left);
        let ping = async |node: Address| {
            let ping = cmd("PING");
            within(limit, &name(&node), cluster.on(&node, &ping, false)).await
        };
        let mut pings: FuturesUnordered<_> =
            cluster.map().addresses().into_iter().map(ping).collect();
        let mut failures = Vec::new();
        let reached = loop {
            match pings.next().await {
                None => break false,
                Some(Err(MantaError::Connection(why))) => failures.push(why),
                // The node answered, whatever it said.
                Some(_) => break true,
            }
        };
        drop(pings);
        if !reached {
            let seed = name(&seed);
            return Err(MantaError::Connection(format!(
                "{seed} named the nodes of the cluster, but none of them can be used. {}",
                failures.join(". ")
            )));
        }
        Ok(cluster)
    }

    /// The first node of the settings that answers, for clients other than the driver.
    pub async fn first_node(connector: &Connector) -> Result<Address> {
        let deadline = tokio::time::Instant::now() + connector.limits.total;
        let mut failures = Vec::new();
        for seed in connector.seeds() {
            match view_from(connector, &Server::new(connector.for_node(&seed)), &seed, deadline)
                .await
            {
                Ok(_) => return Ok(seed),
                Err(e @ MantaError::Auth(_)) => return Err(e),
                Err(e) => failures.push(error_text(e)),
            }
        }
        Err(no_map(failures))
    }

    pub fn close(&self) {
        self.connector.close();
        for (_, server) in lock(&self.nodes).drain() {
            server.close();
        }
    }

    fn map(&self) -> Arc<SlotMap> {
        lock(&self.map).clone()
    }

    /// The node that answers for `key`.
    pub fn owner_name(&self, key: &KvBytes) -> Option<String> {
        self.map().owner(slot_of(&key.0)).map(name)
    }

    fn server(&self, node: &Address) -> Arc<Server> {
        let mut nodes = lock(&self.nodes);
        let open = || Arc::new(Server::new(self.connector.for_node(node)));
        nodes.entry(node.clone()).or_insert_with(open).clone()
    }

    /// Uses `map` from now on. An older one, whose answer came late, counts only if `all` nodes
    /// agree about it, because somebody has set up the cluster again.
    fn keep(&self, map: SlotMap, all: bool) {
        let primaries = map.addresses();
        let mut known = lock(&self.map);
        if all || map.epoch >= known.epoch {
            *known = Arc::new(map);
            lock(&self.nodes).retain(|node, _| primaries.contains(node));
        }
    }

    /// The primaries, first those with an open connection.
    fn connected_first(&self) -> Vec<Address> {
        let mut nodes = self.map().addresses();
        nodes.sort_by_key(|node| !self.server(node).is_connected(0));
        nodes
    }

    /// The first map that one of `nodes` gives, and that node.
    async fn ask_for_map(
        &self,
        nodes: Vec<Address>,
        deadline: tokio::time::Instant,
    ) -> Result<(Address, SlotMap)> {
        let mut failures = Vec::new();
        for node in nodes {
            match view_from(&self.connector, &self.server(&node), &node, deadline).await {
                Ok(view) => return Ok((node, view.map)),
                // The other nodes know no other password.
                Err(e @ MantaError::Auth(_)) => return Err(e),
                Err(e) => failures.push(error_text(e)),
            }
        }
        Err(no_map(failures))
    }

    /// What the primaries say about the cluster now, and those that they name. The nodes of the
    /// settings are asked too if no other stands for the open one, or for `everyone`. They can
    /// belong to another cluster, so nothing is asked of the nodes that such a one names.
    async fn look(&self, everyone: bool) -> Views {
        let deadline = tokio::time::Instant::now() + self.connector.limits.total;
        let seeds = self.connector.seeds();
        let mut views =
            Views { answers: Vec::new(), failed: Vec::new(), foreign: Vec::new(), seeds };
        let mut asked = HashSet::new();
        let map = self.map();
        let mut next = map.addresses();
        if everyone {
            next.extend(views.seeds.clone());
        }
        loop {
            next.retain(|node| asked.insert(node.clone()));
            if next.is_empty() {
                break;
            }
            let ask = |node: Address| async move {
                let server = self.server(&node);
                (view_from(&self.connector, &server, &node, deadline).await, node)
            };
            for (view, node) in join_all(next.drain(..).map(ask)).await {
                match view {
                    Ok(view) => views.answers.push(view),
                    Err(e) => views.failed.push((node, e)),
                }
            }
            let ours = views.answers.iter().filter(|view| view.is_about(&map));
            next = ours.flat_map(|view| view.map.addresses()).collect();
            // The addresses of the primaries can belong to another cluster by now.
            if !views.answers.iter().any(|view| view.stands_for(&map)) {
                next.extend(views.seeds.clone());
            }
        }
        views.sort_out(&map);
        views
    }

    /// The views of the nodes, of which the newest is kept. With `agreed`, it fails if a command
    /// for every primary could miss one.
    async fn views(&self, agreed: bool) -> Result<Views> {
        let known = self.map();
        let mut views = self.look(agreed).await;
        let newest = views.newest()?.map.clone();
        views.same_or_set_up_again(&known)?;
        // Without the newer nodes, those that are cut off would seem to be right.
        let must_agree = agreed || newest.epoch < known.epoch;
        let agreement = views.agree();
        self.keep(newest, agreement.is_ok());
        if agreed && let Some((foreign, in_settings)) = views.foreign() {
            let in_use = self.map();
            let mut maps = views.answers.iter().map(|view| &view.map).chain([&*in_use]);
            let still_named =
                maps.any(|map| map.addresses().iter().any(|node| views.foreign.contains(node)));
            let advice = match (in_settings, still_named) {
                (true, _) => "Check the nodes in the connection settings",
                (false, true) => {
                    "Nodes of the open cluster still name this address for one of their primaries, \
                     so a command for every primary cannot run until they know the right one"
                }
                (false, false) => "It was a node of this one before. Try again",
            };
            return Err(MantaError::Connection(format!("{foreign}. {advice}")));
        }
        if must_agree {
            agreement?;
        }
        Ok(views)
    }

    /// Reads the map again, from the node that another one `named`, or from all.
    async fn fetch(&self, named: Option<Address>) -> Result<Arc<SlotMap>> {
        if let Some(node) = named {
            let deadline = tokio::time::Instant::now() + self.connector.limits.total;
            let server = self.server(&node);
            let view = view_from(&self.connector, &server, &node, deadline).await;
            if let Ok(view) = view
                && view.map.epoch >= self.map().epoch
                && view.knows_most(&self.map())
            {
                self.keep(view.map, false);
                return Ok(self.map());
            }
        }
        self.views(false).await?;
        Ok(self.map())
    }

    /// The node that serves `slot` now that `old` does not. Reads the map again, unless another
    /// command has just done so.
    async fn new_owner(
        &self,
        slot: u16,
        old: Option<&Address>,
        named: Option<Address>,
    ) -> Result<Address> {
        let _one = self.refreshing.lock().await;
        let mut map = self.map();
        if map.owner(slot) == old {
            map = self.fetch(named).await?;
        }
        map.owner(slot).cloned().ok_or_else(|| unserved(slot))
    }

    /// The other node that serves `slot` after `node` failed with `error`, which did not run the
    /// command there. Without one, it is `error`, unless the user has to connect again.
    async fn instead_of(&self, node: &Address, slot: u16, error: MantaError) -> Result<Address> {
        match self.new_owner(slot, Some(node), None).await {
            Ok(next) if next != *node => Ok(next),
            Err(e) if needs_new_connection(&e) => Err(e),
            _ => Err(error),
        }
    }

    async fn owner(&self, slot: u16) -> Result<Address> {
        match self.map().owner(slot) {
            Some(node) => Ok(node.clone()),
            None => self.new_owner(slot, None, None).await,
        }
    }

    async fn on(&self, node: &Address, cmd: &Cmd, is_write: bool) -> Result<Value> {
        let server = self.server(node);
        let reply = if is_write { server.write(0, cmd).await } else { server.read(0, cmd).await };
        reply.map_err(|e| at(node, e))
    }

    /// Runs a command at the node that serves `slot`. It is sent again only if it did not run.
    async fn keyed(&self, slot: u16, cmd: &Cmd, is_write: bool) -> Result<Value> {
        let node = self.owner(slot).await?;
        let error = match self.on(&node, cmd, is_write).await {
            Ok(reply) => return Ok(reply),
            Err(e) => e,
        };
        let next = match &error {
            // The node may be gone or cut off, and its replica may have taken over.
            e if may_have_moved(e) => {
                self.instead_of(&node, slot, error).await.map_err(plain_error)?
            }
            MantaError::Driver(text) => match redirect(text, &node) {
                Some(Redirect::Moved(to)) => self.new_owner(slot, Some(&node), Some(to)).await?,
                Some(Redirect::Ask(to)) if !is_write => {
                    let reply = self.asking(&to, vec![cmd]).await?.0.pop().unwrap_or(Value::Nil);
                    return match refusal_text(&reply) {
                        Some(text) => Err(MantaError::Driver(plain(text))),
                        None => Ok(reply),
                    };
                }
                _ => return Err(plain_error(error)),
            },
            _ => return Err(error),
        };
        self.on(&next, cmd, is_write).await.map_err(plain_error)
    }

    /// Reads keys that are moving to `node`, which does not own their slot yet.
    async fn asking(
        &self,
        node: &Address,
        commands: Vec<&Cmd>,
    ) -> Result<(Vec<Value>, Process)> {
        let mut pipe = pipe();
        pipe.ignore_errors();
        for command in &commands {
            pipe.cmd("ASKING").add_command(Cmd::clone(command));
        }
        let (replies, from) =
            self.server(node).read_pipe(0, &pipe).await.map_err(|e| at(node, e))?;
        let replies = replies.into_iter().skip(1).step_by(2).zip(commands);
        let answer = |(reply, command)| match goes_on(command) {
            // The position belongs to the node that the key comes from.
            true => refused(&plain("ASK".into())),
            false => reply,
        };
        Ok((replies.map(answer).collect(), from))
    }

    /// Runs a command that changes nothing and that the driver itself makes.
    pub async fn read(&self, cmd: &Cmd) -> Result<Value> {
        match slot_of_command(cmd) {
            Some(slot) => self.keyed(slot, cmd, false).await,
            None => self.any(cmd, false).await,
        }
    }

    /// Runs a command at one node, no matter which.
    async fn any(&self, cmd: &Cmd, is_write: bool) -> Result<Value> {
        let run = |node| async move { self.on(&node, cmd, is_write).await };
        self.first_of(run).await.map_err(plain_error)
    }

    /// The result of `run` at the first node that it reaches.
    async fn first_of<T, F>(&self, run: impl Fn(Address) -> F) -> Result<T>
    where
        F: Future<Output = Result<T>>,
    {
        let mut last = no_map(Vec::new());
        for node in self.connected_first() {
            match run(node).await {
                Err(e) if was_not_sent(&e) => last = e,
                result => return result,
            }
        }
        Err(last)
    }

    /// Sends each command to the node that serves its key, and returns the replies in the order of
    /// the commands. A command without a key goes with the one before it, or to any node if none
    /// has a key. The lost reply of one node is the error of its commands only. With each reply to a
    /// read comes the process that gave it.
    pub async fn pipeline(
        &self,
        pipe: &Pipeline,
        is_write: bool,
    ) -> Result<Vec<(Value, Process)>> {
        let commands: Vec<&Cmd> = pipe.cmd_iter().collect();
        let mut slots: Vec<Option<u16>> = Vec::new();
        for command in &commands {
            slots.push(slot_of_command(command).or(slots.last().copied().flatten()));
        }
        if slots.iter().all(Option::is_none) {
            debug_assert!(!is_write, "a pipeline without keys may be sent twice");
            let run = |node: Address| async move {
                self.server(&node).read_pipe(0, pipe).await.map_err(|e| at(&node, e))
            };
            let (replies, from) = self.first_of(run).await?;
            return Ok(replies.into_iter().map(|reply| (reply, from.clone())).collect());
        }
        let mut replies = vec![Value::Nil; commands.len()];
        let mut senders = vec![Process::default(); commands.len()];
        let mut left: Vec<usize> = (0..commands.len()).collect();
        for again in [false, true] {
            let mut groups: BTreeMap<Address, Vec<usize>> = BTreeMap::new();
            let mut looked = false;
            for i in std::mem::take(&mut left) {
                let slot = slots[i].unwrap_or_default();
                let known = self.map().owner(slot).cloned();
                let owner = match known {
                    Some(node) => Ok(node),
                    None if looked => Err(unserved(slot)),
                    None => {
                        looked = true;
                        self.new_owner(slot, None, None).await
                    }
                };
                match owner {
                    Ok(node) => groups.entry(node).or_default().push(i),
                    Err(e @ MantaError::Connection(_)) if !is_write => return Err(e),
                    Err(e) => replies[i] = refused(&error_text(nothing_written(e))),
                }
            }
            let alone = groups.len() == 1 && !again;
            let sent = groups.into_iter().map(|(node, group)| {
                let commands = &commands;
                async move {
                    let mut pipe = ::redis::pipe();
                    pipe.ignore_errors();
                    for &i in &group {
                        pipe.add_command(commands[i].clone());
                    }
                    let server = self.server(&node);
                    let result = match is_write {
                        true => server.write_pipe(0, &pipe).await.map(|r| (r, Process::default())),
                        false => server.read_pipe(0, &pipe).await,
                    };
                    (group, result.map_err(|e| at(&node, e)), node)
                }
            });
            let mut asked: BTreeMap<Address, Vec<usize>> = BTreeMap::new();
            for (group, result, node) in join_all(sent).await {
                let (answers, from) = match result {
                    Ok(answers) => answers,
                    Err(e) => {
                        let slot = slots[group[0]].unwrap_or_default();
                        // The node may be gone, and its replica may have taken over.
                        let e = match !again && was_not_sent(&e) {
                            true => match self.instead_of(&node, slot, e).await {
                                Ok(_) => {
                                    left.extend(group);
                                    continue;
                                }
                                Err(e) => e,
                            },
                            false => e,
                        };
                        if !is_write || alone {
                            return Err(if is_write { nothing_written(e) } else { e });
                        } else {
                            let why = refused(&error_text(nothing_written(e)));
                            group.iter().for_each(|&i| replies[i] = why.clone());
                        }
                        continue;
                    }
                };
                // What became of the last command with a key: the commands without one follow it.
                let mut follow = None;
                let mut map_is_read = false;
                for (i, reply) in group.into_iter().zip(answers) {
                    senders[i] = from.clone();
                    let text = refusal_text(&reply);
                    if text.is_some() || slot_of_command(commands[i]).is_some() {
                        follow = text.as_deref().and_then(|text| redirect(text, &node));
                    }
                    match &follow {
                        Some(Redirect::Moved(to)) if !again => {
                            let slot = slots[i].unwrap_or_default();
                            // Once for all commands, also if the new map still names this node.
                            let owner = match std::mem::replace(&mut map_is_read, true) {
                                true => Ok(()),
                                false => {
                                    let to = Some(to.clone());
                                    self.new_owner(slot, Some(&node), to).await.map(drop)
                                }
                            };
                            match owner {
                                Ok(()) => left.push(i),
                                Err(e) if is_write => {
                                    replies[i] = refused(&error_text(nothing_written(e)));
                                }
                                Err(e) => return Err(e),
                            }
                        }
                        Some(Redirect::Down) if !again => {
                            let slot = slots[i].unwrap_or_default();
                            if !std::mem::replace(&mut map_is_read, true) {
                                let _ = self.new_owner(slot, Some(&node), None).await;
                            }
                            match self.map().owner(slot) {
                                Some(next) if *next != node => left.push(i),
                                _ => replies[i] = text.map_or(reply, |text| refused(&plain(text))),
                            }
                        }
                        Some(Redirect::Ask(to)) if !is_write => {
                            asked.entry(to.clone()).or_default().push(i);
                        }
                        _ => replies[i] = text.map_or(reply, |text| refused(&plain(text))),
                    }
                }
            }
            for (node, group) in asked {
                let (answers, from) =
                    self.asking(&node, group.iter().map(|&i| commands[i]).collect()).await?;
                for (i, reply) in group.into_iter().zip(answers) {
                    senders[i] = from.clone();
                    replies[i] = refusal_text(&reply).map_or(reply, |text| refused(&plain(text)));
                }
            }
            left.sort();
        }
        Ok(replies.into_iter().zip(senders).collect())
    }

    /// A new connection to the node that serves `key`, for a save.
    pub async fn dedicated(&self, key: &KvBytes) -> Result<MultiplexedConnection> {
        let slot = slot_of(&key.0);
        let node = self.owner(slot).await?;
        let error = match self.server(&node).dedicated(0).await {
            Ok(conn) => return Ok(conn),
            Err(e) => at(&node, e),
        };
        if !was_not_sent(&error) {
            return Err(error);
        }
        let next = self.instead_of(&node, slot, error).await.map_err(nothing_written)?;
        let conn = self.server(&next).dedicated(0).await;
        conn.map_err(|e| nothing_written(at(&next, e)))
    }

    /// Whether a save of `key` that ended with `e` can start again, because the key belongs to
    /// another node and nothing was saved.
    pub async fn moved(&self, key: &KvBytes, e: &MantaError) -> Result<bool> {
        let MantaError::Driver(text) = e else { return Ok(false) };
        let slot = slot_of(&key.0);
        let node = self.map().owner(slot).cloned();
        match redirect(text, &node.clone().unwrap_or_default()) {
            Some(Redirect::Moved(to)) if Some(&to) != node.as_ref() => {
                let next = self.new_owner(slot, node.as_ref(), Some(to)).await;
                next.map(|_| true).map_err(nothing_written)
            }
            // Another command has read the map meanwhile.
            Some(Redirect::Moved(_)) => Ok(true),
            Some(Redirect::Down) => {
                let next = self.new_owner(slot, node.as_ref(), None).await;
                Ok(next.is_ok_and(|next| Some(next) != node))
            }
            _ => Ok(false),
        }
    }

    /// Runs `cmd` at every primary that the cluster has now. A write runs only if it can miss none.
    async fn every(&self, cmd: &Cmd, is_write: bool) -> Result<Vec<(Address, Result<Value>)>> {
        let views = self.views(is_write).await;
        let mut views = views.map_err(|e| if is_write { nothing_written(e) } else { e })?;
        let run = views.newest()?.map.addresses().into_iter().map(|node| async {
            let reply = self.on(&node, cmd, is_write).await;
            (node, reply)
        });
        Ok(join_all(run).await)
    }

    /// `name` or a name like it for each primary, in one of its slots.
    async fn names_everywhere(&self, name: KvBytes) -> Result<Vec<(KvBytes, Option<String>)>> {
        let map = self.views(true).await?.newest()?.map.clone();
        let mut left: HashSet<Address> = map.addresses().into_iter().collect();
        let mut names = Vec::new();
        let others = (0..u32::MAX).map(|n| in_another_slot(&name, n));
        for name in std::iter::once(name.clone()).chain(others) {
            if let Some(node) = map.owner(slot_of(&name.0))
                && left.remove(node)
            {
                names.push((name, Some(self::name(node))));
            }
            if left.is_empty() {
                break;
            }
        }
        Ok(names)
    }

    /// The number of keys, or `None` if a node does not tell.
    pub async fn key_count(&self) -> Option<u64> {
        let size = cmd("DBSIZE");
        // Each page of a scan asks. A node that is silent must not slow down the others.
        let counts = tokio::time::timeout(TIME_BUDGET, self.every(&size, false)).await.ok()?.ok()?;
        counts.into_iter().map(|(_, count)| from_redis_value::<u64>(count.ok()?).ok()).sum()
    }

    /// The table for a command that somebody typed.
    pub async fn typed(
        &self,
        args: &[KvBytes],
        is_write: bool,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        let start = Instant::now();
        let replies = self.route(args, is_write).await?;
        let elapsed = start.elapsed().as_millis() as u64;
        let nodes = match replies {
            Replies::One(reply) => return Ok(to_query_result(args, reply, elapsed, limit)),
            Replies::All(nodes) => nodes,
        };
        let mut table = QueryResult::default();
        for (node, reply) in nodes {
            // The limit counts for each node. Otherwise the last ones would be missing.
            let mut part = to_query_result(args, reply, elapsed, limit);
            for row in &mut part.rows {
                row.push(manta_core::driver::Value::Text(name(&node)));
            }
            table.truncated |= part.truncated;
            if table.rows.is_empty() {
                table.columns = part.columns;
            }
            table.rows.extend(part.rows);
        }
        table.columns.push(ColumnInfo {
            name: "node".into(),
            data_type: "string".into(),
            ..Default::default()
        });
        table.execution_time_ms = elapsed;
        Ok(table)
    }

    async fn route(&self, args: &[KvBytes], is_write: bool) -> Result<Replies> {
        let cmd = command(args);
        let word = |i: usize| args.get(i).map(|a| a.display().to_uppercase()).unwrap_or_default();
        let (first, second) = (word(0), word(1));
        let rejected = |why: String| Err(MantaError::QueryRejected(why));
        let error = |e| if is_write { nothing_written(e) } else { e };
        let one = |reply: Result<Value>| reply.map(Replies::One).map_err(error);
        match first_key(args) {
            FirstKey::At(i) => {
                return one(self.keyed(slot_of(&args[i].0), &cmd, is_write).await);
            }
            // Every server refuses it in the same words.
            FirstKey::Incomplete => return one(self.any(&cmd, is_write).await),
            FirstKey::Unknown => {
                return rejected(format!(
                    "Manta does not know which node of the cluster `{first}` belongs to. The \
                     redis-cli tab can run it"
                ));
            }
            FirstKey::None => {}
        }
        match (first.as_str(), second.as_str()) {
            ("EVAL" | "EVALSHA" | "FCALL", _) => rejected(format!(
                "this `{first}` names no key, so Manta does not know which node of the cluster it \
                 belongs to. Name a key of that node, or use the redis-cli tab"
            )),
            ("SCAN", _) => rejected(
                "`SCAN` reads one node of a cluster, and its cursor means nothing to the others. \
                 The key browser scans the whole cluster"
                    .into(),
            ),
            ("CLIENT", "KILL")
            | ("CLUSTER" | "MODULE" | "SHUTDOWN" | "FAILOVER", _)
            | ("REPLICAOF" | "SLAVEOF" | "SWAPDB", _) => {
                let name = if first == "CLIENT" { "CLIENT KILL" } else { &first };
                rejected(format!(
                    "`{name}` acts on one server, and Manta does not choose a node of the cluster \
                     for it. Use redis-cli with the address of the right node"
                ))
            }
            // The cluster passes a message on to every node, but not from one that is cut off.
            ("PUBLISH", _) => {
                self.views(false).await.map_err(error)?;
                one(self.any(&cmd, is_write).await)
            }
            ("PING" | "ECHO" | "LOLWUT" | "COMMAND", _) | ("ACL", "CAT" | "WHOAMI") => {
                one(self.any(&cmd, is_write).await)
            }
            _ => {
                let replies = finished(&first, self.every(&cmd, is_write).await?, is_write)?;
                Ok(match first.as_str() {
                    "DBSIZE" => {
                        let count = |(_, count)| from_redis_value::<i64>(count);
                        let sum = replies
                            .into_iter()
                            .map(count)
                            .sum::<std::result::Result<i64, _>>()
                            .map_err(|e| redis_error(e.into()))?;
                        Replies::One(Value::Int(sum))
                    }
                    "KEYS" => {
                        let keys = replies.into_iter().flat_map(|(_, keys)| match keys {
                            Value::Array(keys) => keys,
                            other => vec![other],
                        });
                        Replies::One(Value::Array(keys.collect()))
                    }
                    // A restore asks whether all its keys have expired.
                    "TIME" => {
                        let time = |(_, time): &(Address, Value)| {
                            from_redis_value::<(u64, u64)>(time.clone()).ok()
                        };
                        let latest = replies.into_iter().max_by_key(time);
                        Replies::One(latest.map_or(Value::Nil, |(_, time)| time))
                    }
                    _ => Replies::All(replies),
                })
            }
        }
    }

    /// Changes when a replica has taken over slots, which may lack the last writes. It stays the
    /// same when slots move between primaries.
    pub async fn takeovers(&self) -> Result<String> {
        let mut seen = self.seen.lock().await;
        let mut views = self.views(false).await?;
        views.all_tell_nodes()?;
        let nodes = views.answers.remove(0).nodes.unwrap_or_default();
        if replica_took_over(&seen.nodes, &nodes) {
            seen.takeovers += 1;
        }
        seen.nodes = nodes;
        Ok(seen.takeovers.to_string())
    }

    /// The start of a scan. A node comes before those that its keys are moving to: in the other
    /// order, a key could leave a node that is not scanned yet for one that already is. Nodes that
    /// do not answer come last, so that the keys of the others are found first.
    async fn first_cursor(&self) -> Result<ClusterCursor> {
        let mut views = self.views(false).await?;
        views.all_tell_nodes()?;
        let map = views.newest()?.map.clone();
        let (mut left, mut silent) = (Vec::new(), Vec::new());
        for Node { id, .. } in map.primaries() {
            match views.of(&id) {
                Some(view) => left.push((id, view)),
                None => silent.push(id),
            }
        }
        if left.iter().any(|(_, view)| view.moving_to().any(|to| !map.ids().contains(&**to))) {
            return Err(MantaError::Connection(NEW_NODE.into()));
        }
        let mut order = Vec::new();
        while !left.is_empty() {
            let receives = |id: &String| left.iter().any(|(_, v)| v.moving_to().any(|to| to == id));
            let Some(next) = left.iter().position(|(id, _)| !receives(id)) else {
                return Err(MantaError::Driver(
                    "the cluster is moving slots between its nodes in both directions, so a scan \
                     could miss keys. Try again when the move has ended"
                        .into(),
                ));
            };
            let (id, view) = left.remove(next);
            // The node itself knows best which slots it has.
            let slots = view.map.digest(&id);
            order.push((id, slots));
        }
        order.extend(silent.into_iter().map(|id| {
            let slots = map.digest(&id);
            (id, slots)
        }));
        let (node, slots) = order.remove(0);
        Ok(ClusterCursor { node, slots, cursor: 0, process: None, remaining: order })
    }

    /// One page of a scan of every primary, one after the other.
    pub async fn scan_names(&self, req: &KvScanRequest) -> Result<Names> {
        let mut begins = req.cursor.is_none();
        loop {
            let position = match &req.cursor {
                Some(cursor) => ClusterCursor::decode(cursor)?,
                None => self.first_cursor().await?,
            };
            let page = self.scan_from(position, req).await?;
            // Nobody has seen the first keys yet, so they are looked for again without a word.
            if !(page.restart && std::mem::take(&mut begins)) {
                return Ok(page);
            }
        }
    }

    async fn scan_from(&self, mut position: ClusterCursor, req: &KvScanRequest) -> Result<Names> {
        let start = Instant::now();
        let mut page = Names::default();
        let restart = || Names { restart: true, ..Names::default() };
        let mut found = HashSet::new();
        let done = 'nodes: loop {
            let known = self.map().primaries().into_iter().find(|node| node.id == position.node);
            let Some(Node { address: node, .. }) = known else { return Ok(restart()) };
            let process = position.process.as_deref().map(Process::from);
            let mut cursor = Cursor::at(position.cursor, process, SCAN_COUNT);
            loop {
                let scan = cursor.scan_command(req);
                let reply = self.server(&node).read_from(0, &scan).await;
                let (reply, from) = match reply.map_err(|e| at(&node, e)) {
                    // The caller gets the keys of the other nodes first. The next page tells why
                    // this one does not answer.
                    Err(MantaError::Connection(_)) if !page.keys.is_empty() => break 'nodes false,
                    Err(e @ MantaError::Connection(_)) => {
                        // Its replica may have taken over.
                        let map = self.fetch(None).await;
                        let differs = |map: Arc<SlotMap>| {
                            map.digest(&position.node) != position.slots
                        };
                        return match map.is_ok_and(differs) {
                            true => Ok(restart()),
                            false => Err(e),
                        };
                    }
                    reply => reply?,
                };
                if !cursor.accepts(&from) {
                    return Ok(restart());
                }
                page.examined += cursor.count as u64;
                let keys: Vec<Vec<u8>> = cursor.scanned(reply, |key| key)?;
                page.keys.extend(keys.into_iter().map(KvBytes).filter(|k| found.insert(k.clone())));
                if cursor.at == 0
                    || page.keys.len() >= req.target
                    || start.elapsed() >= TIME_BUDGET
                {
                    break;
                }
            }
            position.cursor = cursor.at;
            position.process = cursor.process.as_deref().map(String::from);
            // Keys may have left this node for one that was scanned before the move began. This
            // node knows of the move before the others do.
            let deadline = tokio::time::Instant::now() + self.connector.limits.total;
            let view = view_from(&self.connector, &self.server(&node), &node, deadline).await?;
            if let Err(why) = &view.nodes {
                return Err(needs_nodes(&node, why));
            }
            let missed = |to: &String| !position.remaining.iter().any(|(id, _)| id == to);
            // What moves between other nodes shows when they are scanned.
            if view.map.digest(&position.node) != position.slots
                || position.cursor == 0 && view.moving_to().any(missed)
            {
                return Ok(restart());
            }
            if position.cursor == 0 {
                if position.remaining.is_empty() {
                    break true;
                }
                (position.node, position.slots) = position.remaining.remove(0);
                position.process = None;
            }
            if page.keys.len() >= req.target || start.elapsed() >= TIME_BUDGET {
                break false;
            }
        };
        page.next = (!done).then(|| position.encode());
        Ok(page)
    }
}

/// What `node` says about the cluster before `deadline`.
async fn view_from(
    connector: &Connector,
    server: &Server,
    node: &Address,
    deadline: tokio::time::Instant,
) -> Result<View> {
    let addr = name(node);
    let left = deadline.saturating_duration_since(tokio::time::Instant::now());
    if left.is_zero() {
        let why = format!("{addr}: not asked, because the time was up");
        return Err(MantaError::Connection(why));
    }
    let ask = async {
        // A move that ends between the two replies is in the second one.
        let nodes = server.read(0, cmd("CLUSTER").arg("NODES")).await;
        let slots = server.read(0, cmd("CLUSTER").arg("SLOTS")).await?;
        let nodes = match nodes.map_err(|e| connector.hide_password(e)) {
            Err(e @ MantaError::Connection(_)) => return Err(e),
            Err(e) => Err(error_text(e)),
            Ok(nodes) => Ok(parse_nodes(&from_redis_value::<String>(nodes).map_err(|_| {
                MantaError::Driver("the reply to CLUSTER NODES is unexpected".into())
            })?)),
        };
        Ok((nodes, slots))
    };
    let reply = within(connector.limits.sentinel.min(left), &addr, ask).await;
    let (nodes, slots) = match reply.map_err(|e| connector.hide_password(e)) {
        Err(e @ MantaError::Auth(_)) => return Err(e),
        Err(MantaError::Driver(m)) if m.contains("cluster support disabled") => {
            return Err(MantaError::Driver(format!(
                "{addr}: the server is not in cluster mode. Choose Standalone under Topology"
            )));
        }
        Err(e) => return Err(MantaError::Connection(format!("{addr}: {}", error_text(e)))),
        Ok(replies) => replies,
    };
    let mut map = SlotMap::parse(slots, node)?;
    if map.ranges.is_empty() {
        let why = format!("{addr}: the node knows no slots. It may not have joined the cluster");
        return Err(MantaError::Driver(why));
    }
    // A node without slots can have a higher epoch and leave the cluster.
    let serving = nodes.iter().flatten().filter(|node| !node.slots.is_empty());
    map.epoch = serving.map(|node| node.epoch).max().unwrap_or(0);
    Ok(View { address: node.clone(), map, nodes })
}

fn no_map(failures: Vec<String>) -> MantaError {
    let why = failures.join(". ");
    MantaError::Connection(format!("no node of the cluster gave its slots. {why}"))
}

/// Names the node in an error of its connection.
fn at(node: &Address, e: MantaError) -> MantaError {
    match e {
        MantaError::Connection(m) => {
            let node = name(node);
            let hint = if m.starts_with("Connect ") { UNREACHABLE } else { "" };
            let m = if m.contains(&node) { m } else { format!("{node}: {m}") };
            MantaError::Connection(match hint {
                "" => m,
                hint => format!("{m}. {hint}"),
            })
        }
        e => e,
    }
}

fn unserved(slot: u16) -> MantaError {
    MantaError::Driver(format!(
        "CLUSTERDOWN No node of the cluster serves slot {slot}, where this key belongs, so this \
         did not run. Other slots still work"
    ))
}

/// The replies of all nodes, or an error that tells which nodes ran the command.
fn finished(
    command: &str,
    replies: Vec<(Address, Result<Value>)>,
    is_write: bool,
) -> Result<Vec<(Address, Value)>> {
    let (mut done, mut failed) = (Vec::new(), Vec::new());
    for (node, reply) in replies {
        match reply {
            Ok(reply) => done.push((node, reply)),
            Err(e) => failed.push((node, e)),
        }
    }
    let Some((_, first)) = failed.first() else { return Ok(done) };
    // Every server refused it for the same reason.
    if done.is_empty() && failed.iter().all(|(_, e)| e.to_string() == first.to_string()) {
        return Err(failed.remove(0).1);
    }
    let connection = failed.iter().any(|(_, e)| matches!(e, MantaError::Connection(_)));
    let why: Vec<String> = failed
        .into_iter()
        .map(|(node, e)| {
            let text = error_text(e);
            let node = name(&node);
            if text.contains(&node) { text } else { format!("{node}: {text}") }
        })
        .collect();
    let why = why.join(". ");
    let text = match done.is_empty() {
        true => format!("no node confirmed `{command}`. {why}"),
        false => {
            let done: Vec<String> = done.iter().map(|(node, _)| name(node)).collect();
            let done = done.join(", ");
            let text = format!("`{command}` ran on {done}, but not on every node. {why}");
            // The screens treat it like a change whose result is not known.
            match is_write && !text.contains(MAYBE_SAVED) {
                true => format!("{text}. Some of the change {MAYBE_SAVED}"),
                false => text,
            }
        }
    };
    Err(if connection { MantaError::Connection(text) } else { MantaError::Driver(text) })
}

/// The servers of one connection.
pub(super) enum Pool {
    One(Server),
    Cluster(Cluster),
}

impl Pool {
    pub async fn new(connector: Connector) -> Result<Self> {
        Ok(match connector.uses_cluster() {
            true => Self::Cluster(Cluster::connect(connector).await?),
            false => Self::One(Server::new(connector)),
        })
    }

    /// Runs a command that changes nothing. It is sent once more if the connection drops.
    pub async fn read(&self, db: u32, cmd: &Cmd) -> Result<Value> {
        match self {
            Self::One(server) => server.read(db, cmd).await,
            Self::Cluster(cluster) => only_db_0(db, cluster)?.read(cmd).await,
        }
    }

    /// Like [`Self::read`], for a pipeline.
    pub async fn read_pipe(&self, db: u32, pipe: &Pipeline) -> Result<Vec<Value>> {
        let replies = self.read_pipe_from(db, pipe).await?;
        Ok(replies.into_iter().map(|(reply, _)| reply).collect())
    }

    /// Like [`Self::read_pipe`], with the process that gave each reply.
    pub async fn read_pipe_from(&self, db: u32, pipe: &Pipeline) -> Result<Vec<(Value, Process)>> {
        match self {
            Self::One(server) => {
                let (replies, from) = server.read_pipe(db, pipe).await?;
                Ok(replies.into_iter().map(|reply| (reply, from.clone())).collect())
            }
            Self::Cluster(cluster) => only_db_0(db, cluster)?.pipeline(pipe, false).await,
        }
    }

    /// Goes up each time that a server of `db` answered as another process than before, which may
    /// lack the last writes. A job of several steps compares it.
    pub fn changes(&self, db: u32) -> u64 {
        match self {
            Self::One(server) => server.changes(db),
            Self::Cluster(cluster) => {
                lock(&cluster.nodes).values().map(|server| server.changes(db)).sum()
            }
        }
    }

    /// The process that answers for `db` now. In a cluster, that of the node which gets the
    /// commands without a key.
    pub async fn process(&self, db: u32) -> Result<Process> {
        match self {
            Self::One(server) => server.process(db).await,
            Self::Cluster(cluster) => {
                let run = |node| async move {
                    cluster.server(&node).process(0).await.map_err(|e| at(&node, e))
                };
                cluster.first_of(run).await
            }
        }
    }

    /// Runs commands that may change data. None is ever sent twice, unless a node of a cluster
    /// answers that it did not run it.
    pub async fn write_pipe(&self, db: u32, pipe: &Pipeline) -> Result<Vec<Value>> {
        match self {
            Self::One(server) => server.write_pipe(db, pipe).await,
            Self::Cluster(cluster) => {
                let replies = only_db_0(db, cluster)?.pipeline(pipe, true).await?;
                Ok(replies.into_iter().map(|(reply, _)| reply).collect())
            }
        }
    }

    /// Runs a command that somebody typed.
    pub async fn typed(
        &self,
        db: u32,
        args: &[KvBytes],
        is_write: bool,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        let start = Instant::now();
        let reply = match self {
            Self::Cluster(cluster) => {
                return only_db_0(db, cluster)?.typed(args, is_write, limit).await;
            }
            Self::One(server) if is_write => server.write(db, &command(args)).await?,
            Self::One(server) => server.read(db, &command(args)).await?,
        };
        Ok(to_query_result(args, reply, start.elapsed().as_millis() as u64, limit))
    }

    /// A new connection that nothing else uses, for a save of `key`. It closes when dropped.
    pub async fn dedicated(&self, db: u32, key: &KvBytes) -> Result<MultiplexedConnection> {
        match self {
            Self::One(server) => server.dedicated(db).await,
            Self::Cluster(cluster) => only_db_0(db, cluster)?.dedicated(key).await,
        }
    }

    /// Whether a save of `key` that ended with `e` can start again. See [`Cluster::moved`].
    pub async fn moved(&self, key: &KvBytes, e: &MantaError) -> Result<bool> {
        match self {
            Self::One(_) => Ok(false),
            Self::Cluster(cluster) => cluster.moved(key, e).await,
        }
    }

    /// See [`Server::after_demotion`]. A node of a cluster that was demoted answers `MOVED`.
    pub fn after_demotion(&self, e: MantaError) -> MantaError {
        match self {
            Self::One(server) => server.after_demotion(e),
            Self::Cluster(_) => e,
        }
    }

    /// Explains what a node of a cluster says about slots.
    pub fn explain(&self, e: MantaError) -> MantaError {
        match self {
            Self::One(_) => e,
            Self::Cluster(_) => plain_error(e),
        }
    }

    /// Changes when another server has taken over that may lack the last writes. `None` for a
    /// single server.
    pub async fn current_primary(&self, db: u32) -> Result<Option<String>> {
        match self {
            Self::One(server) => server.current_primary(db).await,
            Self::Cluster(cluster) => cluster.takeovers().await.map(Some),
        }
    }

    /// See [`DriverAdapter::kv_names_everywhere`](manta_core::driver::DriverAdapter).
    pub async fn names_everywhere(
        &self,
        db: u32,
        name: KvBytes,
    ) -> Result<Vec<(KvBytes, Option<String>)>> {
        match self {
            Self::One(_) => Ok(vec![(name, None)]),
            Self::Cluster(cluster) => only_db_0(db, cluster)?.names_everywhere(name).await,
        }
    }

    /// The refusal of a write to `key`, with the node that serves it.
    pub fn refused_at(&self, key: &KvBytes, why: String) -> String {
        let node = match self {
            Self::One(_) => None,
            Self::Cluster(cluster) => cluster.owner_name(key),
        };
        match node {
            Some(node) if !why.contains(&node) => format!("{why} ({node})"),
            _ => why,
        }
    }

    /// Whether every key of `keys` is in the same slot, if that matters.
    pub fn share_a_slot<'a>(&self, keys: impl IntoIterator<Item = &'a KvBytes>) -> bool {
        let mut slots = keys.into_iter().map(|key| slot_of(&key.0));
        matches!(self, Self::One(_)) || slots.next().is_none_or(|one| slots.all(|s| s == one))
    }

    #[cfg(test)]
    pub fn is_connected(&self, db: u32) -> bool {
        matches!(self, Self::One(server) if server.is_connected(db))
    }

    pub fn close(&self) {
        match self {
            Self::One(server) => server.close(),
            Self::Cluster(cluster) => cluster.close(),
        }
    }
}

pub(super) fn only_db_0(db: u32, cluster: &Cluster) -> Result<&Cluster> {
    match db {
        0 => Ok(cluster),
        _ => Err(MantaError::QueryRejected("Manta supports only database 0 of a cluster".into())),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use manta_core::connection::{
        ConnectionConfig, EngineKind, EngineOptions, EnvTag, ResolvedSecrets, SshConfig,
    };
    use manta_core::driver::{
        DriverAdapter, ReadSource, RowInsert, RowMutation, Value as Cell,
    };
    use manta_core::keyvalue::{
        KvApplyOutcome, KvDumpEntry, KvKeyChange, KvOp, KvReadRequest, KvScanPage, KvTopology,
        KvType, deleted_despite,
    };

    use super::*;
    use crate::redis::RedisDriver;
    use crate::redis::mock::{Mock, MockNode, View, closed_port, scan_reply, spawn_mock_redis};
    use crate::redis::tests::connect_with;

    const NO_DELAY: Duration = Duration::ZERO;

    /// Nodes that share the slots, without keys. `extra` nodes have no slots.
    struct Nodes {
        ports: Vec<u16>,
        mocks: Vec<Mock>,
        view: View,
    }

    impl Nodes {
        async fn new(primaries: usize, extra: usize) -> Self {
            let mut servers = Vec::new();
            for _ in 0..primaries + extra {
                let server = spawn_mock_redis().await;
                server.1.clear();
                servers.push(server);
            }
            // A scan visits them in this order.
            servers.sort_by_key(|(port, ..)| *port);
            let (ports, mocks): (Vec<_>, Vec<_>) =
                servers.into_iter().map(|(port, mock, _)| (port, mock)).unzip();
            let size = 16384 / primaries;
            let node = |(i, port): (usize, &u16)| {
                let last = if i + 1 == primaries { 16383 } else { (i + 1) * size - 1 };
                MockNode {
                    port: *port,
                    replica_of: None,
                    epoch: i as u64 + 1,
                    slots: Vec::from_iter((i < primaries).then_some((
                        (i * size) as u16,
                        last as u16,
                    ))),
                    moving: Vec::new(),
                }
            };
            let view = View::default();
            *view.lock().unwrap() = ports.iter().enumerate().map(node).collect();
            for (port, mock) in ports.iter().zip(&mocks) {
                mock.join(*port, &view);
            }
            Self { ports, mocks, view }
        }

        async fn connect(&self) -> RedisDriver {
            connect(&self.ports).await.unwrap()
        }

        /// Changes what all nodes believe.
        fn change(&self, change: impl FnOnce(&mut Vec<MockNode>)) {
            change(&mut self.view.lock().unwrap());
        }

        /// The replica `to` takes over all slots of `from`.
        fn fail_over(&self, from: usize, to: usize) {
            self.change(|nodes| {
                nodes[to].slots = std::mem::take(&mut nodes[from].slots);
                nodes[to].epoch = 100;
                nodes[to].replica_of = None;
                nodes[from].replica_of = Some(nodes[to].port);
            });
        }

        /// `node` no longer reaches the others. It keeps what it believes, and refuses every key.
        fn cut_off(&self, node: usize) {
            self.stay_behind(node);
            self.mocks[node].refuse_every_key();
        }

        /// `node` does not hear of what [`Self::change`] changes from now on.
        fn stay_behind(&self, node: usize) {
            let old = View::default();
            *old.lock().unwrap() = self.view.lock().unwrap().clone();
            self.mocks[node].join(self.ports[node], &old);
        }

        fn sent(&self, node: usize, line: &str) -> usize {
            self.mocks[node].times(line)
        }

        /// How often the nodes were asked for the slot map.
        fn maps(&self) -> usize {
            self.mocks.iter().map(|mock| mock.times("CLUSTER SLOTS")).sum()
        }
    }

    fn options(others: &[u16]) -> EngineOptions {
        EngineOptions::Redis {
            topology: KvTopology::Cluster,
            extra_nodes: others.iter().map(|port| format!("127.0.0.1:{port}")).collect(),
            sentinel_master: None,
            sentinel_uses_auth: false,
            key_separator: None,
        }
    }

    async fn connect(seeds: &[u16]) -> Result<RedisDriver> {
        connect_with(seeds[0], ResolvedSecrets::default(), Some(options(&seeds[1..]))).await
    }

    fn bytes(text: &str) -> KvBytes {
        KvBytes(text.into())
    }

    /// The names `k<n>` whose slot is in the third `third` of the slots, or the other `parts`.
    fn keys_in(part: usize, parts: usize) -> impl Iterator<Item = String> {
        let size = 16384 / parts;
        let part_of = move |key: &str| (slot_of(key.as_bytes()) as usize / size).min(parts - 1);
        (0..).map(|n| format!("k{n}")).filter(move |key| part_of(key) == part)
    }

    fn key_in(part: usize, parts: usize) -> String {
        keys_in(part, parts).next().unwrap()
    }

    fn all(cursor: Option<String>, target: usize) -> KvScanRequest {
        KvScanRequest { pattern: bytes("*"), type_filter: None, cursor, target }
    }

    fn found(page: &KvScanPage) -> Vec<String> {
        page.keys.iter().map(|info| info.key.display()).collect()
    }

    async fn error_of(drv: &RedisDriver, command: &str) -> String {
        drv.execute_write("db0", command).await.unwrap_err().to_string()
    }

    /// The cells of each row joined with `|`.
    fn rows(table: &QueryResult) -> Vec<String> {
        let line = |row: &Vec<Cell>| row.iter().map(Cell::to_string).collect::<Vec<_>>().join("|");
        table.rows.iter().map(line).collect()
    }

    /// Answers `line` with `reply` as often as it comes.
    fn always(mock: &Mock, line: String, reply: String) {
        mock.script(move |c| {
            (c.join(" ") == line).then(|| (format!("{reply}\r\n").into_bytes(), NO_DELAY))
        });
    }

    #[test]
    fn cursor_round_trip() {
        let cursor = ClusterCursor {
            node: "::1:7000".into(),
            slots: 7,
            process: Some("run".into()),
            cursor: u64::MAX,
            remaining: vec![("h2:7001".into(), 0), ("h3:7002".into(), u64::MAX)],
        };
        assert_eq!(ClusterCursor::decode(&cursor.encode()).unwrap(), cursor);
        for text in ["", "17", "17@h:1", "{}"] {
            assert!(ClusterCursor::decode(text).is_err(), "{text}");
        }
    }

    #[test]
    fn slots_are_those_of_redis() {
        // From `CLUSTER KEYSLOT`.
        for (key, slot) in [("foo", 12182), ("bar", 5061), ("{foo}x", 12182), ("", 0)] {
            assert_eq!(slot_of(key.as_bytes()), slot, "{key}");
        }
    }

    #[test]
    fn a_node_without_a_host_is_the_one_that_was_asked() {
        let asked = ("::1".to_string(), 7000);
        let node = |host: Value| Value::Array(vec![host, Value::Int(7001), Value::Nil]);
        for host in [Value::Nil, Value::BulkString(Vec::new()), Value::BulkString(b"?".into())] {
            let range = vec![Value::Int(0), Value::Int(9), node(host), node(Value::Nil)];
            let map = SlotMap::parse(Value::Array(vec![Value::Array(range)]), &asked).unwrap();
            assert_eq!(map.owner(9), Some(&("::1".to_string(), 7001)));
            assert_eq!(map.owner(10), None);
        }
        assert!(SlotMap::parse(Value::Okay, &asked).is_err());
        for (text, host) in [(":7001", "::1"), ("?:7001", "::1"), ("fe80::2:7001", "fe80::2")] {
            assert_eq!(address(text, &asked), Some((host.to_string(), 7001)), "{text}");
        }
    }

    #[test]
    fn node_lines_are_read_with_moves_and_flags() {
        let text = "a :7000@17000,host myself,master - 0 0 3 connected 0-5 9 [9->-b] [77-<-b]\n\
                    b h2:7001@17001 slave,fail? a 0 0 4 connected\n";
        let nodes = parse_nodes(text);
        assert_eq!((&nodes[0].slots, nodes[0].epoch), (&vec![(0, 5), (9, 9)], 3));
        assert_eq!(nodes[0].moving_to, ["b"]);
        assert!(nodes[0].is_primary && !nodes[1].is_primary);
        assert!(nodes[0].is_me && !nodes[0].fails && !nodes[1].is_me && nodes[1].fails);
    }

    #[tokio::test]
    async fn list_databases_is_db0() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        assert_eq!(drv.list_databases().await.unwrap(), ["db0"]);
        let error = drv.execute_read("db1", "GET a", None).await.unwrap_err();
        assert!(error.to_string().contains("only database 0"), "{error}");
        assert_eq!(drv.kv_capabilities().await.unwrap().topology, KvTopology::Cluster);
    }

    #[tokio::test]
    async fn settings_that_cannot_work_open_no_connection() {
        let nodes = Nodes::new(1, 0).await;
        let before = nodes.mocks[0].connections();
        let ssh = std::sync::Arc::new(crate::ssh::SshTunnelManager::new(
            Vec::new(),
            std::env::temp_dir().join("manta-redis-test-kh"),
        ));
        type Change = fn(&mut ConnectionConfig);
        let changes: [(&str, Change); 2] = [
            ("SSH tunnel", |cfg| cfg.ssh = Some(SshConfig::default())),
            ("database 0", |cfg| cfg.default_database = Some("db1".into())),
        ];
        for (text, change) in changes {
            let mut cfg = ConnectionConfig::new("c", EngineKind::Redis, EnvTag::Local);
            cfg.host = Some("127.0.0.1".into());
            cfg.port = Some(nodes.ports[0]);
            cfg.engine_options = Some(options(&[]));
            change(&mut cfg);
            let secrets = ResolvedSecrets::default();
            let refused = RedisDriver::connect(&cfg, &secrets, ssh.clone()).await.err();
            let Some(MantaError::Unsupported(why)) = refused else { panic!("{refused:?}") };
            assert!(why.contains(text), "{why}");
            assert!(crate::redis::resolve_primary(&cfg, &secrets).await.is_err());
        }
        assert_eq!(nodes.mocks[0].connections(), before);
    }

    #[tokio::test]
    async fn the_first_node_that_answers_gives_the_map() {
        let nodes = Nodes::new(2, 0).await;
        let dead = closed_port().await;
        let drv = connect(&[dead, nodes.ports[1]]).await.unwrap();
        drv.execute_write("db0", &format!("SET {} 1", key_in(0, 2))).await.unwrap();
        assert!(nodes.mocks[0].holds(&key_in(0, 2)));

        let mut cfg = ConnectionConfig::new("c", EngineKind::Redis, EnvTag::Local);
        cfg.port = Some(dead);
        cfg.engine_options = Some(options(&[nodes.ports[1]]));
        let secrets = ResolvedSecrets::default();
        let first = crate::redis::resolve_primary(&cfg, &secrets).await.unwrap();
        assert_eq!(first, ("127.0.0.1".to_string(), nodes.ports[1]));
    }

    #[tokio::test]
    async fn a_failed_search_names_every_node_and_why() {
        let (single, mock, _) = spawn_mock_redis().await;
        let off = "-ERR This instance has cluster support disabled".to_string();
        always(&mock, "CLUSTER SLOTS".into(), off);
        let dead = closed_port().await;
        let error = connect(&[dead, single]).await.err().unwrap().to_string();
        for text in [&format!("127.0.0.1:{dead}"), "Choose Standalone under Topology"] {
            assert!(error.contains(text), "{error}");
        }

        let nodes = Nodes::new(2, 0).await;
        let gone = [closed_port().await, closed_port().await];
        nodes.change(|nodes| (nodes[0].port, nodes[1].port) = (gone[0], gone[1]));
        let error = connect(&nodes.ports).await.err().unwrap().to_string();
        for text in [&format!("127.0.0.1:{}", gone[0]), &format!("{}", gone[1]), UNREACHABLE] {
            assert!(error.contains(text), "{error}");
        }
        // One node that works is enough.
        nodes.change(|view| view[0].port = nodes.ports[0]);
        connect(&nodes.ports).await.unwrap();
    }

    #[tokio::test]
    async fn the_search_ends_in_time() {
        // The real limits, 20 times shorter.
        let mut silent = Vec::new();
        for _ in 0..5 {
            silent.push(tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap());
        }
        let ports: Vec<u16> = silent.iter().map(|l| l.local_addr().unwrap().port()).collect();
        let mut cfg = ConnectionConfig::new("c", EngineKind::Redis, EnvTag::Local);
        cfg.port = Some(ports[0]);
        cfg.engine_options = Some(options(&ports[1..]));
        let mut connector = Connector::without_tunnel(&cfg, &ResolvedSecrets::default()).unwrap();
        let limits = &mut connector.limits;
        for limit in [&mut limits.sentinel, &mut limits.primary, &mut limits.total] {
            *limit /= 20;
        }
        let started = Instant::now();
        let error = Cluster::connect(connector).await.err().unwrap().to_string();
        assert!(started.elapsed() < crate::manager::TEST_TIMEOUT / 20, "{error}");
        for port in &ports {
            assert!(error.contains(&format!("127.0.0.1:{port}")), "{error}");
        }
        assert!(error.contains("not asked, because the time was up"), "{error}");
    }

    #[tokio::test]
    async fn cluster_write_is_sent_once_when_the_connection_drops() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        let key = key_in(1, 2);
        let incr = format!("INCR {key}");
        nodes.mocks[1].hang_up_instead_of_replying(&incr);
        let error = error_of(&drv, &incr).await;
        assert!(error.contains(MAYBE_SAVED), "{error}");
        assert!(error.contains(&nodes.ports[1].to_string()), "{error}");
        assert_eq!((nodes.sent(0, &incr), nodes.sent(1, &incr)), (0, 1));
        assert_eq!(nodes.mocks[1].value(&key), "1");
    }

    /// The first moments of a takeover: the old primary still runs what it gets.
    #[tokio::test]
    async fn a_lost_write_is_not_sent_to_the_new_primary() {
        let nodes = Nodes::new(2, 1).await;
        let drv = nodes.connect().await;
        let key = key_in(1, 2);
        let commands = [format!("INCR {key}"), format!("UNLINK {key}")];
        drv.execute_write("db0", &format!("SET {key} 1")).await.unwrap();
        let old: View = Default::default();
        *old.lock().unwrap() = nodes.view.lock().unwrap().clone();
        nodes.mocks[1].join(nodes.ports[1], &old);
        nodes.fail_over(1, 2);
        for command in &commands {
            nodes.mocks[1].hang_up_instead_of_replying(command);
        }
        let keys = [bytes(&key_in(0, 2)), bytes(&key)];
        let incr = drv.execute_write("db0", &commands[0]).await.unwrap_err();
        let unlink = drv.kv_delete("db0", &keys).await.unwrap_err();
        for error in [incr, unlink] {
            assert!(error.to_string().contains(MAYBE_SAVED), "{error}");
        }
        for command in &commands {
            assert_eq!((nodes.sent(1, command), nodes.sent(2, command)), (1, 0), "{command}");
        }
    }

    #[tokio::test]
    async fn moved_write_is_sent_again_once() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        let key = key_in(0, 2);
        let slot = slot_of(key.as_bytes());
        nodes.change(|nodes| {
            nodes[0].slots = vec![(0, slot - 1), (slot + 1, 8191)];
            nodes[1].slots.push((slot, slot));
        });
        let incr = format!("INCR {key}");
        drv.execute_write("db0", &incr).await.unwrap();
        assert_eq!((nodes.sent(0, &incr), nodes.sent(1, &incr)), (1, 1));
        assert_eq!(nodes.mocks[1].value(&key), "1");
        // The new map is kept.
        drv.execute_write("db0", &incr).await.unwrap();
        assert_eq!((nodes.sent(0, &incr), nodes.sent(1, &incr)), (1, 2));

        // Nodes that send the command back and forth.
        let moved = format!("-MOVED {slot} 127.0.0.1:{}", nodes.ports[0]);
        always(&nodes.mocks[1], incr.clone(), moved);
        let error = error_of(&drv, &incr).await;
        assert!(error.contains("moving slots, so this did not run"), "{error}");
        assert_eq!(nodes.sent(0, &incr) + nodes.sent(1, &incr), 5);
    }

    #[tokio::test]
    async fn commands_with_the_same_old_map_read_it_once() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        nodes.change(|nodes| {
            let (first, second) = nodes.split_at_mut(1);
            std::mem::swap(&mut first[0].slots, &mut second[0].slots);
        });
        let before = nodes.maps();
        let keys: Vec<KvBytes> = keys_in(0, 2).take(20).map(|key| bytes(&key)).collect();
        let deletes = keys.chunks(5).map(|keys| drv.kv_delete("db0", keys));
        for deleted in join_all(deletes).await {
            assert_eq!(deleted.unwrap(), 0);
        }
        assert_eq!(nodes.maps() - before, 1);

        // The new map can still name the old node for a moment.
        for (i, mock) in nodes.mocks.iter().enumerate() {
            let other = nodes.ports[1 - i];
            let moved = format!("-MOVED 0 127.0.0.1:{other}\r\n");
            mock.script(move |c| (c[0] == "UNLINK").then(|| (moved.clone().into(), NO_DELAY)));
        }
        let before = nodes.maps();
        let error = drv.kv_delete("db0", &keys).await.unwrap_err().to_string();
        assert!(error.contains("did not run"), "{error}");
        assert_eq!(nodes.maps() - before, 1);
    }

    #[tokio::test]
    async fn pipeline_across_slots_keeps_the_reply_order() {
        let nodes = Nodes::new(3, 0).await;
        let drv = nodes.connect().await;
        let keys: Vec<String> = (0..30).map(|n| format!("k{n}")).collect();
        for (i, key) in keys.iter().enumerate() {
            drv.execute_write("db0", &format!("SET {key} {i}")).await.unwrap();
        }
        let mut gets = pipe();
        gets.ignore_errors();
        for key in &keys {
            gets.cmd("GET").arg(key).cmd("TIME");
        }
        let check = async || {
            let replies = drv.pool.read_pipe(0, &gets).await.unwrap();
            for (i, reply) in replies.chunks(2).enumerate() {
                assert_eq!(reply[0], Value::BulkString(i.to_string().into()), "{i}");
                assert!(matches!(reply[1], Value::Array(_)));
            }
        };
        check().await;
        // The first node gives its slots to the last one, with the keys.
        for key in &keys {
            if nodes.mocks[0].holds(key) {
                nodes.mocks[2].insert(key, "string", &nodes.mocks[0].value(key));
            }
        }
        nodes.change(|nodes| {
            let slots = std::mem::take(&mut nodes[0].slots);
            nodes[2].slots.extend(slots);
        });
        check().await;
    }

    #[tokio::test]
    async fn ask_write_returns_a_try_again_error() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        let key = key_in(0, 2);
        nodes.mocks[1].insert(&key, "string", "moved");
        let ask = format!("-ASK {} 127.0.0.1:{}", slot_of(key.as_bytes()), nodes.ports[1]);
        let source = &nodes.mocks[0];
        source.script(move |c| {
            let has_key = c.len() > 1 && !["CLUSTER", "COMMAND", "INFO"].contains(&&*c[0]);
            has_key.then(|| (format!("{ask}\r\n").into(), NO_DELAY))
        });
        let error = error_of(&drv, &format!("SET {key} new")).await;
        assert!(error.contains("moving to another node") && error.contains("Try again"), "{error}");
        let error = drv.kv_delete("db0", &[bytes(&key)]).await.unwrap_err().to_string();
        assert!(error.contains("Try again"), "{error}");
        assert_eq!(nodes.mocks[1].value(&key), "moved");

        // A read goes to the new node.
        let read = drv.execute_read("db0", &format!("GET {key}"), None).await.unwrap();
        assert_eq!(rows(&read), ["moved"]);
        assert_eq!(nodes.sent(1, "ASKING"), 1);
        let (info, _) = drv.kv_describe("db0", &bytes(&key)).await.unwrap().unwrap();
        assert_eq!(info.kv_type, KvType::String);
        // But not in the middle of a scan of the old one.
        let mut scan = cmd("HSCAN");
        scan.arg(&key).arg(7);
        assert!(drv.pool.read(0, &scan).await.is_err());
    }

    #[tokio::test]
    async fn an_unserved_slot_does_not_stop_the_others() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        nodes.change(|nodes| nodes[1].slots.clear());
        let (served, unserved) = (key_in(0, 2), key_in(1, 2));
        let error = error_of(&drv, &format!("SET {unserved} 1")).await;
        assert!(error.contains("CLUSTERDOWN") && error.contains("did not run"), "{error}");
        // With a map that knows, no server has to answer.
        let drv = nodes.connect().await;
        let maps = nodes.maps();
        let error = error_of(&drv, &format!("SET {unserved} 1")).await;
        assert!(error.contains("CLUSTERDOWN") && error.contains("did not run"), "{error}");
        assert_eq!(nodes.maps() - maps, 1);
        drv.execute_write("db0", &format!("SET {served} 1")).await.unwrap();
        let error = drv.kv_delete("db0", &[bytes(&served), bytes(&unserved)]).await.unwrap_err();
        assert_eq!(deleted_despite(&error), 1, "{error}");
    }

    #[tokio::test]
    async fn a_dead_node_is_named_and_its_replica_is_found() {
        let nodes = Nodes::new(2, 1).await;
        let drv = nodes.connect().await;
        let (here, there) = (key_in(0, 2), key_in(1, 2));
        drv.execute_write("db0", &format!("SET {here} 1")).await.unwrap();
        let (dead, alive) = (closed_port().await, nodes.ports[1]);
        // The node stops, and nobody has taken over yet.
        nodes.change(|nodes| nodes[1].port = dead);
        let drv = {
            drop(drv);
            connect(&nodes.ports).await.unwrap()
        };
        let error = error_of(&drv, &format!("SET {there} 1")).await;
        assert!(error.contains(&dead.to_string()), "{error}");
        assert!(error.contains("nothing was written") && !error.contains(MAYBE_SAVED), "{error}");
        assert!(drv.kv_read("db0", read(&here, None)).await.is_ok());

        nodes.change(|nodes| {
            nodes[1].port = alive;
            nodes[1].slots = Vec::new();
            nodes[2].slots = vec![(8192, 16383)];
        });
        drv.execute_write("db0", &format!("SET {there} 1")).await.unwrap();
        assert!(nodes.mocks[2].holds(&there));
        nodes.change(|nodes| nodes[2].port = dead);
        assert!(drv.kv_describe("db0", &bytes(&here)).await.unwrap().is_some());
    }

    fn read(key: &str, cursor: Option<String>) -> KvReadRequest {
        KvReadRequest { key: bytes(key), cursor, filter: None, count: 1 }
    }

    #[tokio::test]
    async fn a_lost_answer_counts_only_for_its_node() {
        let nodes = Nodes::new(3, 0).await;
        let drv = nodes.connect().await;
        let keys: Vec<String> = (0..3).flat_map(|part| keys_in(part, 3).take(2)).collect();
        for key in &keys {
            drv.execute_write("db0", &format!("SET {key} 1")).await.unwrap();
        }
        nodes.mocks[1].hang_up_instead_of_replying(&format!("UNLINK {}", keys[2]));
        let batch: Vec<KvBytes> = keys.iter().map(|key| bytes(key)).collect();
        let error = drv.kv_delete("db0", &batch).await.unwrap_err();
        assert_eq!(deleted_despite(&error), 4, "{error}");
        assert!(error.to_string().contains(MAYBE_SAVED), "{error}");
        assert_eq!(nodes.sent(1, &format!("UNLINK {}", keys[2])), 1);
        // A refusal by another node does not hide it.
        nodes.mocks[0].answer_once(&format!("UNLINK {}", keys[0]), "-NOPERM no");
        nodes.mocks[1].hang_up_instead_of_replying(&format!("UNLINK {}", keys[2]));
        let error = drv.kv_delete("db0", &batch).await.unwrap_err().to_string();
        assert!(error.contains(MAYBE_SAVED), "{error}");

        // The restore of a batch reports the keys of that node only.
        let restore = |c: &[String]| {
            (c[0] == "RESTORE").then(|| (b"+OK\r\n".to_vec(), NO_DELAY))
        };
        nodes.mocks.iter().for_each(|mock| mock.script(restore));
        nodes.mocks[1].hang_up_instead_of_replying(&format!("RESTORE {} 0 x ABSTTL", keys[2]));
        let entry = |key: &KvBytes| {
            let key = key.clone();
            KvDumpEntry { key, expire_at_ms: None, payload: b"x".into() }
        };
        let entries: Vec<KvDumpEntry> = batch.iter().map(entry).collect();
        let outcome = drv.kv_restore("db0", &entries, false).await.unwrap();
        assert_eq!((outcome.restored, outcome.failed.len()), (4, 2));
        assert!(outcome.failed.iter().all(|(_, why)| why.contains(MAYBE_SAVED)), "{outcome:?}");
    }

    #[tokio::test]
    async fn a_scan_visits_every_primary() {
        let nodes = Nodes::new(3, 1).await;
        let drv = nodes.connect().await;
        let keys: Vec<String> = (0..50).map(|n| format!("k{n}")).collect();
        for key in &keys {
            drv.execute_write("db0", &format!("SET {key} 1")).await.unwrap();
        }
        let (mut names, mut cursor, mut pages) = (Vec::new(), None, 0);
        loop {
            let page = drv.kv_scan("db0", all(cursor, 1)).await.unwrap();
            assert_eq!((page.total_keys, page.restart), (50, false));
            names.extend(found(&page));
            cursor = page.next_cursor;
            pages += 1;
            if cursor.is_none() {
                break;
            }
        }
        names.sort();
        let mut keys = keys;
        keys.sort();
        assert_eq!((names, pages), (keys, 3));
        // Slots that nobody serves have no keys, but a primary without slots is not scanned.
        assert!(nodes.mocks[3].commands().iter().all(|c| c[0] != "SCAN"));
    }

    #[tokio::test]
    async fn changed_slot_map_asks_for_restart() {
        let nodes = Nodes::new(2, 1).await;
        let drv = nodes.connect().await;
        for key in [key_in(0, 2), key_in(1, 2)] {
            drv.execute_write("db0", &format!("SET {key} 1")).await.unwrap();
        }
        let page = drv.kv_scan("db0", all(None, 1)).await.unwrap();
        assert!(page.next_cursor.is_some() && !page.restart);
        // A new replica changes nothing.
        nodes.change(|nodes| nodes[2].replica_of = Some(nodes[1].port));
        assert!(!drv.kv_scan("db0", all(page.next_cursor.clone(), 1)).await.unwrap().restart);
        nodes.fail_over(1, 2);
        let page = drv.kv_scan("db0", all(page.next_cursor, 1)).await.unwrap();
        assert!(page.restart && page.keys.is_empty() && page.next_cursor.is_none(), "{page:?}");

        // In the first round, nobody has seen a key yet.
        let first = drv.kv_scan("db0", all(None, 1)).await.unwrap();
        let view = nodes.view.clone();
        let mut scans = 0;
        let scan = scan_reply(0, &[key_in(1, 2).as_bytes()]);
        nodes.mocks[2].script(move |c| {
            (c[0] == "SCAN").then(|| {
                scans += 1;
                if scans == 1 {
                    let slots = std::mem::take(&mut view.lock().unwrap()[0].slots);
                    view.lock().unwrap()[2].slots.extend(slots);
                }
                (scan.clone(), NO_DELAY)
            })
        });
        assert!(!first.restart);
        let page = drv.kv_scan("db0", all(None, 1000)).await.unwrap();
        assert_eq!((page.restart, page.next_cursor), (false, None));
    }

    /// A key that leaves a node before its scan for one that was scanned already would be missed.
    #[tokio::test]
    async fn a_scan_follows_the_keys_that_are_moving() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        let order = async || {
            nodes.mocks.iter().for_each(|mock| mock.script(|_| None));
            let page = drv.kv_scan("db0", all(None, 1)).await.unwrap();
            let next = page.next_cursor.map(|c| ClusterCursor::decode(&c).unwrap().node);
            (page.restart, next)
        };
        let first = format!("id{}", nodes.ports[0]);
        let second = format!("id{}", nodes.ports[1]);
        for key in [key_in(0, 2), key_in(1, 2)] {
            drv.execute_write("db0", &format!("SET {key} 1")).await.unwrap();
        }
        assert_eq!(order().await, (false, Some(second)));
        let (one, two) = (nodes.ports[0], nodes.ports[1]);
        nodes.change(|nodes| nodes[1].moving = vec![(9000, one)]);
        assert_eq!(order().await, (false, Some(first)));

        // The move begins after the target was scanned.
        nodes.change(|nodes| nodes[1].moving.clear());
        let page = drv.kv_scan("db0", all(None, 1)).await.unwrap();
        nodes.change(|nodes| nodes[1].moving = vec![(9000, one)]);
        assert!(drv.kv_scan("db0", all(page.next_cursor, 1)).await.unwrap().restart);

        nodes.change(|nodes| nodes[0].moving = vec![(5, two)]);
        let error = drv.kv_scan("db0", all(None, 1)).await.unwrap_err().to_string();
        assert!(error.contains("both directions"), "{error}");
    }

    #[tokio::test]
    async fn a_scan_finds_the_keys_of_live_nodes_before_it_fails() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        let key = key_in(1, 2);
        drv.execute_write("db0", &format!("SET {key} 1")).await.unwrap();
        let dead = closed_port().await;
        nodes.change(|nodes| nodes[0].port = dead);
        let page = drv.kv_scan("db0", all(None, 100)).await.unwrap();
        assert_eq!(found(&page), [key]);
        let error = drv.kv_scan("db0", all(page.next_cursor, 100)).await.unwrap_err().to_string();
        assert!(error.contains(&dead.to_string()), "{error}");
    }

    #[tokio::test]
    async fn keyless_commands_go_to_every_primary() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        for key in [key_in(0, 2), key_in(1, 2)] {
            drv.execute_write("db0", &format!("SET {key} 1")).await.unwrap();
        }
        let run = async |command: &str| drv.execute_read("db0", command, Some(1)).await.unwrap();
        assert_eq!(rows(&run("DBSIZE").await), ["2"]);
        let names = nodes.ports.iter().map(|port| format!("127.0.0.1:{port}"));
        let names: Vec<String> = names.collect();
        let info = run("INFO").await;
        assert_eq!(info.columns.last().unwrap().name, "node");
        // The limit of one row counts for each node.
        assert_eq!((info.rows.len(), info.truncated), (2, true));
        for (row, name) in info.rows.iter().zip(&names) {
            assert_eq!(row.last(), Some(&Cell::Text(name.clone())));
        }
        let keys = |node: usize| scan_reply(0, &[key_in(node, 2).as_bytes()])[11..].to_vec();
        for (node, mock) in nodes.mocks.iter().enumerate() {
            mock.script(move |c| (c[0] == "KEYS").then(|| (keys(node), NO_DELAY)));
        }
        assert_eq!(drv.execute_read("db0", "KEYS *", None).await.unwrap().rows.len(), 2);
        assert_eq!(run("PING").await.columns.len(), 1);

        nodes.mocks.iter().for_each(|mock| mock.script(|_| None));
        let flushed = drv.execute_write("db0", "FLUSHDB").await.unwrap();
        assert_eq!(rows(&flushed), names.iter().map(|n| format!("OK|{n}")).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn a_command_that_fails_on_some_nodes_names_all() {
        let nodes = Nodes::new(3, 0).await;
        let drv = nodes.connect().await;
        let [a, b, c] = [0, 1, 2].map(|i| format!("127.0.0.1:{}", nodes.ports[i]));
        nodes.mocks[1].answer_once("FLUSHDB", "-NOPERM no");
        let error = error_of(&drv, "FLUSHDB").await;
        let ran = format!("`FLUSHDB` ran on {a}, {c}, but not on every node. {b}: NOPERM no");
        assert!(error.contains(&ran) && error.contains(MAYBE_SAVED), "{error}");
        nodes.mocks[1].hang_up_instead_of_replying("FLUSHDB");
        let error = error_of(&drv, "FLUSHDB").await;
        assert!(error.contains(&b) && error.contains(MAYBE_SAVED), "{error}");
        // The same refusal of all nodes is that of one server.
        nodes.mocks.iter().for_each(|mock| mock.answer_once("FLUSHDB", "-ERR syntax"));
        assert!(error_of(&drv, "FLUSHDB").await.ends_with("ERR syntax"));
    }

    /// Three primaries, and the replica of the first has taken over while the first was cut off.
    async fn after_a_cut() -> (Nodes, RedisDriver) {
        let nodes = Nodes::new(3, 1).await;
        nodes.change(|nodes| nodes[3].replica_of = Some(nodes[0].port));
        let drv = nodes.connect().await;
        // An open connection to the node that is cut off then.
        drv.kv_describe("db0", &bytes(&key_in(0, 3))).await.unwrap();
        nodes.cut_off(0);
        nodes.fail_over(0, 3);
        (nodes, drv)
    }

    #[tokio::test]
    async fn a_change_for_every_primary_follows_the_newest_view() {
        let (nodes, drv) = after_a_cut().await;
        let key = key_in(0, 3);
        nodes.mocks[3].insert(&key, "string", "1");
        let flushed = drv.execute_write("db0", "FLUSHDB").await.unwrap();
        let mut ports = nodes.ports[1..].to_vec();
        ports.sort();
        let ran: Vec<String> = ports.iter().map(|port| format!("OK|127.0.0.1:{port}")).collect();
        assert_eq!(rows(&flushed), ran);
        assert!(!nodes.mocks[3].holds(&key));
        assert_eq!(nodes.sent(0, "FLUSHDB"), 0);
        // The same for a question.
        assert_eq!(rows(&drv.execute_read("db0", "INFO", Some(1)).await.unwrap()).len(), 3);
        assert_eq!(nodes.sent(0, "INFO"), 0);
        // A message would reach nobody else.
        let (nodes, drv) = after_a_cut().await;
        let _ = drv.execute_write("db0", "PUBLISH c m").await;
        assert_eq!(nodes.sent(0, "PUBLISH c m"), 0);
        assert_eq!((1..4).map(|node| nodes.sent(node, "PUBLISH c m")).sum::<usize>(), 1);
    }

    #[tokio::test]
    async fn a_change_that_could_miss_a_primary_is_refused() {
        let flushes = |nodes: &Nodes| (0..4).map(|node| nodes.sent(node, "FLUSHDB")).sum::<usize>();
        let refused = async |nodes: &Nodes, drv: &RedisDriver, why: &str| {
            let error = error_of(drv, "FLUSHDB").await;
            assert!(error.contains(why) && error.contains("nothing was written"), "{error}");
            assert!(!error.contains(MAYBE_SAVED), "{error}");
            assert_eq!(flushes(nodes), 0, "{why}");
        };
        // The new primary cannot be asked.
        let (nodes, drv) = after_a_cut().await;
        let dead = closed_port().await;
        nodes.change(|nodes| nodes[3].port = dead);
        refused(&nodes, &drv, &dead.to_string()).await;

        // One primary has not heard of the takeover.
        let nodes = Nodes::new(3, 1).await;
        let drv = nodes.connect().await;
        nodes.stay_behind(2);
        nodes.fail_over(0, 3);
        refused(&nodes, &drv, "do not agree").await;
        nodes.mocks[2].join(nodes.ports[2], &nodes.view);
        drv.execute_write("db0", "FLUSHDB").await.unwrap();

        // The first keys of a node that has no slots yet.
        let nodes = Nodes::new(3, 1).await;
        let drv = nodes.connect().await;
        nodes.change(|nodes| nodes[1].moving = vec![(6000, nodes[3].port)]);
        refused(&nodes, &drv, "has no slots yet").await;

        // Nobody has taken over yet, but the others no longer reach a primary.
        let nodes = Nodes::new(3, 1).await;
        let drv = nodes.connect().await;
        let seen = nodes.ports[..3].iter().enumerate().map(|(i, port)| {
            let flags = if i == 0 { "master,fail?" } else { "master" };
            let (from, to) = (i * 5461, if i == 2 { 16383 } else { i * 5461 + 5460 });
            format!("id{port} 127.0.0.1:{port}@1 {flags} - 0 0 {} connected {from}-{to}\n", i + 1)
        });
        let seen: String = seen.collect();
        let me = format!("id{0} 127.0.0.1:{0}@1 ", nodes.ports[1]);
        let seen = seen.replace(&me, &format!("{me}myself,"));
        let reply = format!("${}\r\n{seen}", seen.len());
        always(&nodes.mocks[1], "CLUSTER NODES".into(), reply);
        refused(&nodes, &drv, "does not reach").await;
    }

    #[tokio::test]
    async fn a_node_that_is_cut_off_does_not_hide_the_new_owner() {
        let (nodes, drv) = after_a_cut().await;
        let key = key_in(0, 3);
        let incr = format!("INCR {key}");
        drv.execute_write("db0", &incr).await.unwrap();
        assert_eq!((nodes.sent(0, &incr), nodes.sent(3, &incr)), (1, 1));
        assert_eq!(nodes.mocks[3].value(&key), "1");
        let page = drv.kv_scan("db0", all(None, 100)).await.unwrap();
        assert_eq!(found(&page), std::slice::from_ref(&key));

        // A pipeline and a save as well.
        let (nodes, drv) = after_a_cut().await;
        nodes.mocks[3].insert(&key, "string", "old");
        assert!(drv.kv_describe("db0", &bytes(&key)).await.unwrap().is_some());
        assert_eq!(nodes.sent(0, &format!("TYPE {key}")), 2);
        let (nodes, drv) = after_a_cut().await;
        nodes.mocks[3].insert(&key, "string", "old");
        let saved = drv.kv_apply("db0", set_string(&key)).await.unwrap();
        assert_eq!((saved, nodes.sent(0, "EXEC")), (KvApplyOutcome::Applied, 0));
        assert_eq!(nodes.mocks[3].value(&key), "new");

        // Without another owner, nothing is sent again.
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        nodes.mocks[0].refuse_every_key();
        let incr = format!("INCR {}", key_in(0, 2));
        let error = error_of(&drv, &incr).await;
        assert!(error.contains("CLUSTERDOWN") && error.contains("did not run"), "{error}");
        assert_eq!(nodes.sent(0, &incr) + nodes.sent(1, &incr), 1);
    }

    #[tokio::test]
    async fn a_change_that_ran_on_some_nodes_may_have_been_saved() {
        let nodes = Nodes::new(1, 0).await;
        let drv = nodes.connect().await;
        let Pool::Cluster(cluster) = &drv.pool else { panic!() };
        let dead = ("127.0.0.1".to_string(), closed_port().await);
        let refused = cluster.on(&dead, &cmd("FLUSHDB"), true).await;
        assert!(was_not_sent(refused.as_ref().unwrap_err()));
        let done = (("127.0.0.1".to_string(), nodes.ports[0]), Ok(Value::Okay));
        let error = finished("FLUSHDB", vec![done, (dead, refused)], true).unwrap_err();
        assert!(error.to_string().contains(MAYBE_SAVED), "{error}");
    }

    /// `cluster-preferred-endpoint-type` changes one of the two replies about the nodes.
    #[tokio::test]
    async fn a_scan_works_while_nodes_announce_other_hosts() {
        for host in ["localhost", "?", ""] {
            let nodes = Nodes::new(2, 0).await;
            nodes.mocks.iter().for_each(|mock| mock.announce(host));
            for (part, mock) in nodes.mocks.iter().enumerate() {
                mock.insert(&key_in(part, 2), "string", "1");
            }
            let options = EngineOptions::Redis {
                topology: KvTopology::Cluster,
                extra_nodes: vec![format!("localhost:{}", nodes.ports[0])],
                sentinel_master: None,
                sentinel_uses_auth: false,
                key_separator: None,
            };
            let secrets = ResolvedSecrets::default();
            let drv = connect_with(closed_port().await, secrets, Some(options)).await.unwrap();
            let before = drv.kv_primary("db0").await.unwrap();
            nodes.change(|nodes| nodes[1].moving = vec![(9000, nodes[0].port)]);
            let page = drv.kv_scan("db0", all(None, 100)).await.unwrap();
            assert_eq!((found(&page).len(), page.restart), (2, false), "{host}");
            assert_eq!(drv.kv_primary("db0").await.unwrap(), before, "{host}");
        }
    }

    #[tokio::test]
    async fn time_is_asked_of_every_primary() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        nodes.mocks[1].answer_once("TIME", "*2\r\n$4\r\n2000\r\n$1\r\n7");
        let time = drv.execute_read("db0", "TIME", None).await.unwrap();
        assert_eq!(rows(&time), ["0|2000", "1|7"]);
        assert_eq!((nodes.sent(0, "TIME"), nodes.sent(1, "TIME")), (1, 1));
        let dead = closed_port().await;
        nodes.change(|nodes| nodes[1].port = dead);
        let error = drv.execute_read("db0", "TIME", None).await.unwrap_err().to_string();
        assert!(error.contains(&dead.to_string()), "{error}");
    }

    #[tokio::test]
    async fn every_primary_gets_a_name_of_its_own() {
        let nodes = Nodes::new(3, 0).await;
        // One node has a single slot.
        nodes.change(|nodes| {
            nodes[0].slots = vec![(7, 7)];
            nodes[1].slots = vec![(0, 6), (8, 10922)];
        });
        let drv = nodes.connect().await;
        for start in ["user:1:check", "a{b}c:check", "a{}c:check", "a{b:check"] {
            let names = drv.kv_names_everywhere("db0", bytes(start)).await.unwrap();
            assert!(names.iter().any(|(name, _)| *name == bytes(start)), "{names:?}");
            let mut asked: Vec<String> = Vec::new();
            for (name, node) in names {
                let part = start.split('{').next().unwrap();
                assert!(name.display().starts_with(part), "{name:?}");
                let command = format!("SET {} 1", name.to_token());
                drv.execute_write("db0", &command).await.unwrap();
                let holds = nodes.mocks.iter().position(|mock| mock.holds(&name.display()));
                let port = nodes.ports[holds.unwrap()];
                assert_eq!(node, Some(format!("127.0.0.1:{port}")));
                asked.extend(node);
            }
            asked.sort();
            asked.dedup();
            assert_eq!(asked.len(), 3, "{start}");
        }
        let dead = closed_port().await;
        nodes.change(|nodes| nodes[1].port = dead);
        let error = drv.kv_names_everywhere("db0", bytes("a")).await.unwrap_err().to_string();
        assert!(error.contains(&dead.to_string()), "{error}");

        let (single, mock, _) = spawn_mock_redis().await;
        let drv = connect_with(single, ResolvedSecrets::default(), None).await.unwrap();
        let before = mock.commands().len();
        let names = drv.kv_names_everywhere("db0", bytes("a")).await.unwrap();
        assert_eq!((names, mock.commands().len()), (vec![(bytes("a"), None)], before));
    }

    #[tokio::test]
    async fn a_refused_key_of_a_restore_names_its_node() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        let refusal = &b"-ERR DUMP payload version or checksum are wrong\r\n"[..];
        let refuse = |c: &[String]| (c[0] == "RESTORE").then(|| (refusal.to_vec(), NO_DELAY));
        nodes.mocks[1].script(refuse);
        let key = bytes(&key_in(1, 2));
        let entry = KvDumpEntry { key, expire_at_ms: None, payload: b"x".into() };
        let outcome = drv.kv_restore("db0", &[entry], false).await.unwrap();
        let why = &outcome.failed[0].1;
        assert!(why.starts_with("ERR DUMP payload version"), "{why}");
        assert!(why.ends_with(&format!("(127.0.0.1:{})", nodes.ports[1])), "{why}");
    }

    #[tokio::test]
    async fn an_older_map_does_not_replace_a_newer_one() {
        let (nodes, drv) = after_a_cut().await;
        let key = key_in(0, 3);
        let incr = format!("INCR {key}");
        drv.execute_write("db0", &incr).await.unwrap();
        let Pool::Cluster(cluster) = &drv.pool else { panic!() };
        let new_primary = ("127.0.0.1".to_string(), nodes.ports[3]);
        let slot = slot_of(key.as_bytes());
        assert_eq!(cluster.map().owner(slot), Some(&new_primary));
        cluster.fetch(Some(("127.0.0.1".into(), nodes.ports[0]))).await.unwrap();
        assert_eq!(cluster.map().owner(slot), Some(&new_primary));
        // Only the node that is behind answers.
        let dead = closed_port().await;
        nodes.change(|nodes| nodes.iter_mut().for_each(|node| node.port = dead));
        for mock in &nodes.mocks[1..] {
            always(mock, "CLUSTER SLOTS".into(), "-LOADING Redis is loading".into());
        }
        let error = drv.kv_primary("db0").await.unwrap_err().to_string();
        assert!(error.contains("cannot be asked"), "{error}");
        assert!(drv.kv_scan("db0", all(None, 10)).await.is_err());
    }

    /// Epochs can only fall when somebody has set up the cluster again.
    #[tokio::test]
    async fn a_new_cluster_at_the_old_addresses_is_used() {
        let nodes = Nodes::new(2, 0).await;
        nodes.change(|nodes| nodes[1].epoch = 50);
        let drv = nodes.connect().await;
        nodes.change(|nodes| {
            let slots = std::mem::take(&mut nodes[1].slots);
            nodes[0].slots.extend(slots);
        });
        drv.execute_write("db0", &format!("SET {} 1", key_in(1, 2))).await.unwrap();
        assert!(nodes.mocks[0].holds(&key_in(1, 2)));
    }

    /// The other nodes hear later that a move has ended.
    #[tokio::test]
    async fn the_scanned_node_tells_whether_its_slots_moved() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        for (part, mock) in nodes.mocks.iter().enumerate() {
            mock.insert(&key_in(part, 2), "string", "1");
        }
        let page = drv.kv_scan("db0", all(None, 1)).await.unwrap();
        nodes.stay_behind(0);
        nodes.change(|nodes| {
            nodes[0].slots.push((8192, 9000));
            nodes[1].slots = vec![(9001, 16383)];
        });
        // The open connection to the node that is behind comes first.
        let page = drv.kv_scan("db0", all(page.next_cursor, 100)).await.unwrap();
        assert!(page.restart, "{page:?}");
    }

    #[tokio::test]
    async fn a_scan_starts_again_when_a_replica_replaces_a_dead_node() {
        let nodes = Nodes::new(2, 1).await;
        let drv = nodes.connect().await;
        nodes.mocks[0].insert(&key_in(0, 2), "string", "1");
        nodes.mocks[1].stop();
        nodes.mocks[1].hang_up_after("CLUSTER SLOTS");
        let page = drv.kv_scan("db0", all(None, 1)).await.unwrap();
        nodes.fail_over(1, 2);
        let next = drv.kv_scan("db0", all(page.next_cursor, 1)).await.unwrap();
        assert!(next.restart, "{next:?}");
    }

    #[tokio::test]
    async fn keys_that_move_to_an_empty_node_stop_a_scan() {
        let nodes = Nodes::new(2, 1).await;
        let drv = nodes.connect().await;
        nodes.change(|nodes| nodes[1].moving = vec![(9000, nodes[2].port)]);
        let error = drv.kv_scan("db0", all(None, 1)).await.unwrap_err().to_string();
        assert!(error.contains("has no slots yet"), "{error}");
    }

    #[tokio::test]
    async fn the_schema_waits_for_a_scan_that_finds_the_map_unchanged() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        nodes.mocks[0].insert("user:1", "string", "1");
        // The slots change during the first two scans.
        let view = nodes.view.clone();
        let mut scans = 0;
        nodes.mocks[1].script(move |c| {
            if c[0] == "SCAN" {
                scans += 1;
                if scans <= 2 {
                    let mut nodes = view.lock().unwrap();
                    nodes[1].slots[0].0 += 1;
                    nodes[0].slots[0].1 += 1;
                }
            }
            None
        });
        let schema = drv.get_schema("db0", None).await.unwrap();
        let names: Vec<&str> = schema.objects.iter().map(|object| &*object.name).collect();
        assert_eq!(names, ["*", "user:*"]);
    }

    #[tokio::test]
    async fn a_node_that_repeats_the_password_is_not_quoted() {
        let nodes = Nodes::new(1, 0).await;
        let refusal = "-ERR no, user default pass s3cret-word".to_string();
        always(&nodes.mocks[0], "CLUSTER SLOTS".into(), refusal);
        let secrets =
            ResolvedSecrets { password: Some("s3cret-word".into()), ..Default::default() };
        let error = connect_with(nodes.ports[0], secrets, Some(options(&[]))).await.err().unwrap();
        assert!(!error.to_string().contains("s3cret-word"), "{error}");
    }

    /// The node stops between the question about the primaries and the change.
    #[tokio::test]
    async fn a_node_that_stops_before_a_change_leaves_a_half_done_one() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        drv.kv_describe("db0", &bytes(&key_in(1, 2))).await.unwrap();
        nodes.mocks[1].stop();
        nodes.mocks[1].hang_up_after("CLUSTER SLOTS");
        let error = error_of(&drv, "FLUSHDB").await;
        let ran = format!("`FLUSHDB` ran on 127.0.0.1:{}", nodes.ports[0]);
        assert!(error.contains(&ran) && error.contains(MAYBE_SAVED), "{error}");
        assert_eq!((nodes.sent(0, "FLUSHDB"), nodes.sent(1, "FLUSHDB")), (1, 0));
    }

    /// Two clusters of two nodes. The settings of the first name a node of the second, whose
    /// epochs are higher.
    async fn with_a_foreign_seed() -> (Nodes, Nodes, RedisDriver) {
        let (ours, other) = (Nodes::new(2, 0).await, Nodes::new(2, 0).await);
        other.change(|nodes| nodes.iter_mut().for_each(|node| node.epoch += 50));
        for nodes in [&ours, &other] {
            nodes.mocks[0].insert(&key_in(0, 2), "string", "1");
        }
        let seeds = [ours.ports[0], ours.ports[1], other.ports[0]];
        let drv = connect(&seeds).await.unwrap();
        (ours, other, drv)
    }

    /// Everything that `nodes` were asked, except about the cluster.
    fn used(nodes: &Nodes) -> Vec<Vec<String>> {
        let own = |c: &Vec<String>| {
            c[0] != "CLUSTER" && c[..].get(1).is_none_or(|word| word != "SETNAME")
        };
        nodes.mocks.iter().flat_map(|mock| mock.commands()).filter(own).collect()
    }

    /// `node` is gone, together with the connections to it.
    async fn stop(nodes: &Nodes, drv: &RedisDriver, node: usize) {
        let Pool::Cluster(cluster) = &drv.pool else { panic!() };
        nodes.mocks[node].stop();
        nodes.mocks[node].hang_up_after("PING");
        let address = ("127.0.0.1".to_string(), nodes.ports[node]);
        let _ = cluster.on(&address, &cmd("PING"), false).await;
        while cluster.on(&address, &cmd("PING"), false).await.is_ok() {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn a_node_of_another_cluster_gets_no_change() {
        for command in ["FLUSHDB", "ACL SETUSER bob off", "CONFIG SET maxmemory 1"] {
            let (ours, other, drv) = with_a_foreign_seed().await;
            let before = used(&ours).len();
            let result = drv.execute_write("db0", command).await;
            assert_eq!(used(&other), Vec::<Vec<String>>::new(), "{command}: {result:?}");
            assert_eq!(used(&ours).len(), before);
            let error = result.unwrap_err().to_string();
            let seed = format!("127.0.0.1:{} belongs to another cluster", other.ports[0]);
            assert!(error.contains("nothing was written") && error.contains(&seed), "{error}");
            // The rest goes on in the cluster that is open.
            let page = drv.kv_scan("db0", all(None, 100)).await.unwrap();
            assert_eq!(found(&page), [key_in(0, 2)]);
            let set = format!("SET {} 1", key_in(1, 2));
            drv.execute_write("db0", &set).await.unwrap();
            assert_eq!((ours.sent(1, &set), used(&other)), (1, Vec::new()));
        }
    }

    #[tokio::test]
    async fn a_restore_asks_no_node_of_another_cluster() {
        let (_ours, other, drv) = with_a_foreign_seed().await;
        let names = drv.kv_names_everywhere("db0", bytes("a")).await;
        let error = names.unwrap_err().to_string();
        assert!(error.contains(&format!("{} belongs to another", other.ports[0])), "{error}");
    }

    #[tokio::test]
    async fn another_cluster_does_not_replace_one_that_is_gone() {
        let (ours, other, drv) = with_a_foreign_seed().await;
        let before = drv.kv_primary("db0").await.unwrap();
        stop(&ours, &drv, 0).await;
        stop(&ours, &drv, 1).await;
        let get = format!("GET {}", key_in(0, 2));
        assert!(drv.execute_read("db0", &get, None).await.is_err());
        for error in [
            drv.kv_scan("db0", all(None, 100)).await.map(drop).unwrap_err(),
            drv.kv_primary("db0").await.map(drop).unwrap_err(),
            drv.execute_write("db0", "FLUSHDB").await.map(drop).unwrap_err(),
            drv.execute_read("db0", "DBSIZE", None).await.map(drop).unwrap_err(),
        ] {
            let error = error.to_string();
            let seed = format!("127.0.0.1:{} belongs to another cluster", other.ports[0]);
            assert!(error.contains(&seed) && error.contains(CONNECT_AGAIN), "{error}");
        }
        assert!(drv.execute_read("db0", &get, None).await.is_err());
        assert_eq!((used(&other).len(), before), (0, Some("0".into())));
        assert_eq!(other.mocks[1].connections(), 0);
    }

    /// The nodes themselves have new IDs, so this is not another cluster.
    #[tokio::test]
    async fn a_cluster_that_is_set_up_again_is_used() {
        for foreign in [false, true] {
            let (ours, other, _) = with_a_foreign_seed().await;
            let mut seeds = ours.ports.clone();
            seeds.extend(foreign.then_some(other.ports[0]));
            let drv = connect(&seeds).await.unwrap();
            ours.mocks.iter().for_each(|mock| mock.begin_ids_with("new"));
            let flushed = drv.execute_write("db0", "FLUSHDB").await;
            assert_eq!(flushed.is_ok(), !foreign, "{flushed:?}");
            assert_eq!(ours.mocks[0].holds(&key_in(0, 2)), foreign);
            let page = drv.kv_scan("db0", all(None, 100)).await.unwrap();
            assert_eq!(found(&page).len(), usize::from(foreign));
            assert_eq!(used(&other).len(), 0);
        }
        // Another cluster at one of the addresses, while the rest is as before.
        let nodes = Nodes::new(3, 0).await;
        let drv = nodes.connect().await;
        nodes.stay_behind(2);
        nodes.mocks[2].begin_ids_with("new");
        let error = error_of(&drv, "FLUSHDB").await;
        let moved = format!("127.0.0.1:{} belongs to another cluster", nodes.ports[2]);
        assert!(error.contains(&moved) && error.contains("nothing was written"), "{error}");
    }

    /// `CLUSTER RESET SOFT` and `CLUSTER MEET`: `node` of `ours` is now a node of `other`, with the
    /// same ID, and the rest of `ours` has forgotten it.
    fn move_node(ours: &Nodes, node: usize, other: &Nodes) {
        other.change(|nodes| {
            nodes.iter_mut().for_each(|node| node.epoch += 50);
            let port = ours.ports[node];
            let epoch = 60;
            nodes.push(MockNode { port, replica_of: None, epoch, slots: vec![], moving: vec![] });
        });
        ours.change(|nodes| {
            let slots = nodes.remove(node).slots;
            nodes[0].slots.extend(slots);
            nodes[0].epoch = 10;
        });
        ours.mocks[node].join(ours.ports[node], &other.view);
    }

    #[tokio::test]
    async fn a_node_that_joins_another_cluster_takes_nothing_along() {
        // Whether the settings name the node that leaves.
        for (step, named) in [("SET", true), ("scan", true), ("FLUSHDB", true), ("SET", false)] {
            let (ours, other) = (Nodes::new(3, 0).await, Nodes::new(2, 0).await);
            let seed = if named { ours.ports[2] } else { ours.ports[0] };
            let drv = connect(&[seed]).await.unwrap();
            move_node(&ours, 2, &other);
            ours.mocks[0].insert(&key_in(0, 3), "string", "1");
            other.mocks[0].insert("theirs", "string", "1");
            let set = format!("SET {} 1", key_in(2, 3));
            let scan = async || {
                let page = drv.kv_scan("db0", all(None, 100)).await.unwrap();
                assert!(!found(&page).contains(&"theirs".into()), "{step}: {page:?}");
            };
            let steps = if step == "SET" { ["SET", "scan", "FLUSHDB"] } else { [step; 3] };
            for step in steps {
                match step {
                    "SET" => drop(drv.execute_write("db0", &set).await.unwrap()),
                    "scan" => scan().await,
                    _ => drop(drv.execute_write("db0", "FLUSHDB").await),
                }
                assert_eq!(used(&other), Vec::<Vec<String>>::new(), "{step}");
            }
            assert_eq!(ours.sent(0, &set), usize::from(step == "SET"));
            assert_eq!(ours.sent(2, "FLUSHDB"), 0);
        }
    }

    #[tokio::test]
    async fn a_node_that_has_left_does_not_stand_for_the_silent_ones() {
        for (primaries, seed_lives) in [(3, false), (3, true), (2, false), (2, true)] {
            let (ours, other) = (Nodes::new(primaries, 1).await, Nodes::new(2, 0).await);
            let last = primaries - 1;
            let seeds = &ours.ports[..primaries + usize::from(seed_lives)];
            let drv = connect(seeds).await.unwrap();
            move_node(&ours, last, &other);
            other.mocks[0].insert("theirs", "string", "1");
            for i in 0..last {
                stop(&ours, &drv, i).await;
            }
            for command in ["FLUSHDB".into(), format!("SET {} 1", key_in(last, primaries))] {
                let result = drv.execute_write("db0", &command).await;
                assert!(result.is_err(), "{command}, {primaries}, {seed_lives}");
            }
            let page = drv.kv_scan("db0", all(None, 100)).await;
            assert!(page.is_err(), "{page:?}");
            assert_eq!(used(&other), Vec::<Vec<String>>::new());
        }
    }

    #[tokio::test]
    async fn after_a_node_has_left_the_next_try_works() {
        for named in [false, true] {
            let (ours, other) = (Nodes::new(3, 0).await, Nodes::new(2, 0).await);
            let seeds = [ours.ports[0], ours.ports[2]];
            let drv = connect(&seeds[..1 + usize::from(named)]).await.unwrap();
            move_node(&ours, 2, &other);
            for _ in 0..2 {
                let error = error_of(&drv, "FLUSHDB").await;
                let left = format!("127.0.0.1:{} belongs to another", ours.ports[2]);
                assert!(error.contains("nothing was written") && error.contains(&left), "{error}");
                assert_eq!(error.contains("connection settings"), named, "{error}");
                if !named {
                    let flushed = drv.execute_write("db0", "FLUSHDB").await.unwrap();
                    assert_eq!(rows(&flushed).len(), 2);
                    break;
                }
            }
            assert_eq!((used(&other).len(), ours.sent(2, "FLUSHDB")), (0, 0));
        }
    }

    #[tokio::test]
    async fn a_reused_address_does_not_hide_the_cluster() {
        for seed_lives in [true, false] {
            // The third node has taken over all slots. The first two are gone, and the address of
            // the first belongs to another cluster.
            let (ours, other) = (Nodes::new(2, 1).await, Nodes::new(2, 0).await);
            let seeds = if seed_lives { &ours.ports[..] } else { &ours.ports[..2] };
            let drv = connect(seeds).await.unwrap();
            stop(&ours, &drv, 1).await;
            other.change(|nodes| {
                let port = ours.ports[0];
                let slots = std::mem::take(&mut nodes[0].slots);
                nodes.push(MockNode { port, replica_of: None, epoch: 90, slots, moving: vec![] });
            });
            ours.change(|nodes| {
                for node in &mut nodes[..2] {
                    node.slots.clear();
                }
                nodes[2].slots = vec![(0, 16383)];
                nodes[2].epoch = 9;
            });
            ours.mocks[0].join(ours.ports[0], &other.view);
            for mock in other.mocks.iter().chain([&ours.mocks[0]]) {
                mock.begin_ids_with("new");
                mock.insert("theirs", "string", "1");
            }
            ours.mocks[2].insert("k", "string", "1");
            for _ in 0..2 {
                let flushed = drv.execute_write("db0", "FLUSHDB").await;
                assert_eq!((used(&other).len(), ours.sent(0, "FLUSHDB")), (0, 0), "{flushed:?}");
                let page = drv.kv_scan("db0", all(None, 100)).await;
                match seed_lives {
                    true => assert_eq!(found(&page.unwrap()), ["k"]),
                    false => {
                        let error = page.unwrap_err().to_string();
                        let silent = ours.ports[1].to_string();
                        assert!(error.contains(&silent) && error.contains("onnect"), "{error}");
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn a_lost_cluster_is_named_instead_of_the_lost_node() {
        let steps = ["SET", "GET", "save", "describe"];
        for (step, maybe_saved) in steps.map(|s| (s, false)).into_iter().chain([("SET", true)]) {
            let (ours, other, drv) = with_a_foreign_seed().await;
            let key = key_in(0, 2);
            let set = format!("SET {key} 1");
            stop(&ours, &drv, 1).await;
            if maybe_saved {
                drv.execute_read("db0", &format!("GET {key}"), None).await.unwrap();
                ours.mocks[0].stop();
                ours.mocks[0].hang_up_instead_of_replying(&set);
            } else {
                stop(&ours, &drv, 0).await;
            }
            let error = match step {
                "SET" => drv.execute_write("db0", &set).await.map(drop),
                "GET" => drv.execute_read("db0", &format!("GET {key}"), None).await.map(drop),
                "save" => drv.kv_apply("db0", set_string(&key)).await.map(drop),
                _ => drv.kv_describe("db0", &bytes(&key)).await.map(drop),
            };
            let error = error.unwrap_err().to_string();
            assert_eq!(error.contains(MAYBE_SAVED), maybe_saved, "{step}: {error}");
            assert_eq!(error.contains(CONNECT_AGAIN), !maybe_saved, "{step}: {error}");
            let unwritten = matches!(step, "SET" | "save") && !maybe_saved;
            assert_eq!(error.contains("nothing was written"), unwritten, "{step}: {error}");
            assert_eq!(used(&other).len(), 0);
        }
    }

    #[tokio::test]
    async fn an_address_that_the_cluster_still_tells_is_not_worth_another_try() {
        let (ours, other) = (Nodes::new(3, 0).await, Nodes::new(2, 0).await);
        let drv = connect(&ours.ports[..1]).await.unwrap();
        // The third node is gone, the others do not know it yet, and its address has a new owner.
        ours.mocks[2].join(ours.ports[2], &other.view);
        other.change(|nodes| {
            let slots = std::mem::take(&mut nodes[0].slots);
            let port = ours.ports[2];
            nodes.push(MockNode { port, replica_of: None, epoch: 1, slots, moving: vec![] });
        });
        ours.mocks[2].begin_ids_with("new");
        for _ in 0..3 {
            let error = error_of(&drv, "FLUSHDB").await;
            let left = format!("127.0.0.1:{} belongs to another", ours.ports[2]);
            assert!(error.contains("nothing was written") && error.contains(&left), "{error}");
            assert!(error.contains("still name") && !error.contains("ry again"), "{error}");
        }
        assert_eq!(ours.sent(2, "FLUSHDB") + used(&other).len(), 0);
    }

    #[test]
    fn a_node_that_changed_its_cluster_does_not_take_the_others_along() {
        let node = |port: u16| ("h".to_string(), port);
        let map = |ids: &[&str]| SlotMap {
            epoch: ids.len() as u64,
            ranges: Vec::from_iter(ids.iter().zip(1..).map(|(id, port)| {
                (port, port, Node { address: node(port), id: id.to_string() })
            })),
            known: ids.iter().map(|id| id.to_string()).collect(),
        };
        // The node keeps its ID after a soft reset. The epoch of the larger cluster is higher.
        for (open, views, ours) in [
            (&["a", "b", "c"][..], [(1, &["a", "b"][..]), (3, &["c", "x", "y", "z"])], &[1][..]),
            (&["a", "b"], [(1, &["a"]), (2, &["b", "x"])], &[]),
            (&["a", "b"], [(1, &["x"]), (9, &["y", "z"])], &[1]),
            (&["a", "b"], [(8, &["x"]), (9, &["y", "z"])], &[]),
            (&["a", "b"], [(8, &["b", "c"]), (9, &["c", "d"])], &[8, 9]),
        ] {
            let view = |(port, ids)| super::View {
                address: node(port),
                map: map(ids),
                nodes: Ok(Vec::new()),
            };
            let answers = views.into_iter().map(view).collect();
            let (failed, foreign, seeds) = (Vec::new(), Vec::new(), Vec::new());
            let mut views = Views { answers, failed, foreign, seeds };
            views.sort_out(&map(open));
            let mut found: Vec<u16> = views.answers.iter().map(|view| view.address.1).collect();
            found.sort();
            assert_eq!((&found[..], found.len() + views.foreign.len()), (ours, 2), "{open:?}");
        }
    }

    #[tokio::test]
    async fn a_move_elsewhere_does_not_restart_a_scan() {
        let nodes = Nodes::new(3, 0).await;
        let drv = nodes.connect().await;
        for (part, mock) in nodes.mocks.iter().enumerate() {
            mock.insert(&key_in(part, 3), "string", "1");
        }
        // The first node has not heard of the move between the others.
        nodes.stay_behind(0);
        nodes.change(|nodes| {
            nodes[1].slots = vec![(5461, 10000)];
            nodes[2].slots = vec![(10001, 16383)];
            nodes[2].epoch = 9;
        });
        let page = drv.kv_scan("db0", all(None, 100)).await.unwrap();
        assert_eq!((found(&page).len(), page.restart), (3, false));
    }

    #[tokio::test]
    async fn a_user_who_may_not_read_the_nodes_can_still_use_keys() {
        let nodes = Nodes::new(2, 0).await;
        for mock in &nodes.mocks {
            let refusal = "-NOPERM User x has no permissions to run the 'cluster|nodes' command";
            always(mock, "CLUSTER NODES".into(), refusal.into());
        }
        let drv = nodes.connect().await;
        let key = key_in(1, 2);
        drv.execute_write("db0", &format!("SET {key} 1")).await.unwrap();
        // After a move as well.
        nodes.change(|nodes| {
            let slots = std::mem::take(&mut nodes[1].slots);
            nodes[0].slots.extend(slots);
        });
        drv.execute_write("db0", &format!("SET {key} 2")).await.unwrap();
        assert!(nodes.mocks[0].holds(&key));
        assert_eq!(rows(&drv.execute_read("db0", "DBSIZE", None).await.unwrap()), ["1"]);
        for error in [
            drv.kv_scan("db0", all(None, 100)).await.map(drop).unwrap_err(),
            drv.kv_primary("db0").await.map(drop).unwrap_err(),
            drv.execute_write("db0", "FLUSHDB").await.map(drop).unwrap_err(),
            drv.kv_names_everywhere("db0", bytes("a")).await.map(drop).unwrap_err(),
        ] {
            assert!(error.to_string().contains("'cluster|nodes'"), "{error}");
        }
        assert_eq!(nodes.sent(0, "FLUSHDB"), 0);
    }

    #[tokio::test]
    async fn a_lost_save_is_not_called_not_run() {
        let nodes = Nodes::new(2, 0).await;
        nodes.change(|nodes| nodes[1].slots.clear());
        let drv = nodes.connect().await;
        let lost = MantaError::Connection(format!("the change {MAYBE_SAVED}"));
        assert!(!drv.pool.moved(&bytes(&key_in(1, 2)), &lost).await.unwrap());
    }

    #[tokio::test]
    async fn client_kill_is_rejected_in_cluster() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        let sent = nodes.mocks.iter().map(|mock| mock.commands().len()).sum::<usize>();
        for command in [
            "CLIENT KILL ID 7",
            "client kill 127.0.0.1:1",
            "SHUTDOWN",
            "CLUSTER RESET",
            "REPLICAOF NO ONE",
            "MODULE LOAD x",
            "SWAPDB 0 1",
            "EVAL 'return 1' 0",
            "FCALL f 0",
            "DEBUG SLEEP 1",
            "FOO.BAR x",
        ] {
            let error = drv.execute_write("db0", command).await.unwrap_err();
            assert!(matches!(&error, MantaError::QueryRejected(_)), "{error}");
            assert!(error.to_string().contains("redis-cli"), "{error}");
        }
        let error = drv.execute_read("db0", "SCAN 0", None).await.unwrap_err().to_string();
        assert!(error.contains("key browser"), "{error}");
        assert_eq!(nodes.mocks.iter().map(|mock| mock.commands().len()).sum::<usize>(), sent);
    }

    #[tokio::test]
    async fn the_server_decides_about_keys_of_several_slots() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        let (a, b) = (key_in(0, 2), key_in(1, 2));
        for command in [format!("DEL {a} {b}"), format!("MGET {b} {a}")] {
            let error = match command.starts_with("MGET") {
                true => drv.execute_read("db0", &command, None).await.unwrap_err().to_string(),
                false => error_of(&drv, &command).await,
            };
            assert!(error.contains("CROSSSLOT") && error.contains("braces"), "{error}");
        }
        assert_eq!(nodes.sent(0, &format!("DEL {a} {b}")), 1);
        assert_eq!(nodes.sent(1, &format!("MGET {b} {a}")), 1);
        // An argument is missing, and a server says so.
        assert!(error_of(&drv, "HINCRBY").await.contains("ERR"));
        // A message reaches every node by itself.
        let _ = drv.execute_write("db0", "PUBLISH c m").await;
        assert_eq!(nodes.sent(0, "PUBLISH c m") + nodes.sent(1, "PUBLISH c m"), 1);
    }

    fn set_string(key: &str) -> KvKeyChange {
        let op = KvOp::SetString { old: Some(bytes("old")), new: bytes("new") };
        KvKeyChange { key: bytes(key), expected: Some(KvType::String), ops: vec![op] }
    }

    #[tokio::test]
    async fn a_save_starts_again_once_at_the_new_node() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        let key = key_in(0, 2);
        nodes.mocks[1].insert(&key, "string", "old");
        let slots = |nodes: &mut Vec<MockNode>| {
            nodes[0].slots.clear();
            nodes[1].slots = vec![(0, 16383)];
        };
        nodes.change(slots);
        let saved = drv.kv_apply("db0", set_string(&key)).await.unwrap();
        assert_eq!(saved, KvApplyOutcome::Applied);
        assert_eq!(nodes.mocks[1].value(&key), "new");
        assert_eq!(nodes.sent(0, "EXEC"), 0);

        // The slot moves between the check and `EXEC`, which then runs nothing.
        nodes.mocks[1].insert(&key, "string", "old");
        let slot = slot_of(key.as_bytes());
        nodes.mocks[1].answer_once("EXEC", &format!("-MOVED {slot} 127.0.0.1:{}", nodes.ports[1]));
        let saved = drv.kv_apply("db0", set_string(&key)).await.unwrap();
        assert_eq!((saved, nodes.sent(1, "EXEC")), (KvApplyOutcome::Applied, 3));

        nodes.mocks[1].insert(&key, "string", "old");
        for _ in 0..2 {
            let moved = format!("-MOVED {slot} 127.0.0.1:{}", nodes.ports[1]);
            nodes.mocks[1].answer_once("MULTI", &moved);
        }
        let error = drv.kv_apply("db0", set_string(&key)).await.unwrap_err().to_string();
        assert!(error.contains("this did not run"), "{error}");
    }

    #[tokio::test]
    async fn a_rename_across_slots_shows_the_refusal() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        let (a, b) = (key_in(0, 2), key_in(1, 2));
        drv.execute_write("db0", &format!("SET {a} 1")).await.unwrap();
        let rename = |to: &str| KvKeyChange {
            key: bytes(&a),
            expected: Some(KvType::String),
            ops: vec![KvOp::Rename { to: bytes(to) }],
        };
        let error = drv.kv_apply("db0", rename(&b)).await.unwrap_err().to_string();
        assert!(error.contains("CROSSSLOT") && error.contains("braces"), "{error}");
        let within = format!("{{{a}}}:new");
        let renamed = drv.kv_apply("db0", rename(&within)).await.unwrap();
        assert_eq!((renamed, nodes.mocks[0].holds(&within)), (KvApplyOutcome::Applied, true));
    }

    #[tokio::test]
    async fn a_batch_across_slots_is_refused_before_anything_is_sent() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        let insert = |key: String| {
            let cell = |name: &str, text: &str| (name.to_string(), Cell::Text(text.into()));
            RowMutation::Insert(RowInsert { values: vec![cell("key", &key), cell("value", "1")] })
        };
        let (a, b) = (key_in(0, 2), key_in(1, 2));
        let sent = |nodes: &Nodes| nodes.mocks.iter().map(|m| m.commands().len()).sum::<usize>();
        let before = sent(&nodes);
        let rows = [insert(a.clone()), insert(b)];
        let error = drv.apply_mutations("db0", "*", &rows).await.unwrap_err().to_string();
        assert!(error.contains("one at a time") && error.contains("Nothing was saved"), "{error}");
        assert_eq!(sent(&nodes), before);
        let rows = [insert(a.clone()), insert(format!("{{{a}}}b"))];
        assert_eq!(drv.apply_mutations("db0", "*", &rows).await.unwrap(), 2);
        assert!(nodes.mocks[0].holds(&a));
    }

    #[tokio::test]
    async fn kv_primary_changes_with_a_takeover_but_not_with_a_move() {
        let nodes = Nodes::new(2, 2).await;
        let drv = nodes.connect().await;
        nodes.change(|nodes| nodes[2].replica_of = Some(nodes[0].port));
        let primary = async || drv.kv_primary("db0").await.unwrap().unwrap();
        let before = primary().await;
        // Between primaries, one of them new and without slots so far.
        nodes.change(|nodes| {
            nodes[0].slots = vec![(100, 8191)];
            nodes[1].slots.push((0, 50));
            nodes[3].slots.push((51, 99));
        });
        assert_eq!(primary().await, before);
        nodes.fail_over(0, 2);
        let after = primary().await;
        assert_ne!(after, before);
        assert_eq!(primary().await, after);
        // A node that the last look did not show cannot be judged.
        let (port, _mock, _) = spawn_mock_redis().await;
        nodes.change(|nodes| {
            let slots = std::mem::take(&mut nodes[1].slots);
            nodes.push(MockNode { port, replica_of: None, epoch: 200, slots, moving: vec![] });
        });
        assert_ne!(primary().await, after);
    }

    /// The old primary is cut off and still believes that it serves its slots.
    #[tokio::test]
    async fn a_cut_off_node_does_not_hide_a_takeover() {
        let nodes = Nodes::new(2, 1).await;
        let drv = nodes.connect().await;
        nodes.change(|nodes| nodes[2].replica_of = Some(nodes[0].port));
        let before = drv.kv_primary("db0").await.unwrap();
        let old: View = Default::default();
        *old.lock().unwrap() = nodes.view.lock().unwrap().clone();
        nodes.mocks[0].join(nodes.ports[0], &old);
        nodes.fail_over(0, 2);
        assert_ne!(drv.kv_primary("db0").await.unwrap(), before);
    }

    #[tokio::test]
    async fn an_export_notices_a_takeover_and_a_changed_map() {
        let nodes = Nodes::new(2, 1).await;
        let drv = nodes.connect().await;
        nodes.change(|nodes| nodes[2].replica_of = Some(nodes[0].port));
        for key in [key_in(0, 2), key_in(1, 2)] {
            drv.execute_write("db0", &format!("SET {key} 1")).await.unwrap();
        }
        let export = async || {
            let (tx, mut rx) = tokio::sync::mpsc::channel(8);
            let source = ReadSource::Object { object: "*".into(), filter: None, sort: Vec::new() };
            let read = drv.stream_read("db0", source, 10, tx);
            tokio::join!(read, async { while rx.recv().await.is_some() {} }).0
        };
        assert_eq!(export().await.unwrap(), 2);
        // After the names, the replica takes over without the key.
        let view = nodes.view.clone();
        nodes.mocks[0].script(move |c| {
            if c[0] == "TYPE" {
                let mut nodes = view.lock().unwrap();
                if !nodes[0].slots.is_empty() {
                    nodes[2].slots = std::mem::take(&mut nodes[0].slots);
                    (nodes[2].replica_of, nodes[2].epoch) = (None, 9);
                    let moved = format!("-MOVED 1 127.0.0.1:{}\r\n", nodes[2].port);
                    return Some((moved.into(), NO_DELAY));
                }
            }
            None
        });
        let error = export().await.unwrap_err().to_string();
        assert!(error.contains("another server"), "{error}");
        assert_eq!(export().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn an_export_starts_again_only_before_its_first_row() {
        for (first, rows) in [(500, None), (1, Some(2))] {
            let nodes = Nodes::new(2, 0).await;
            let drv = nodes.connect().await;
            for key in keys_in(0, 2).take(first).chain(keys_in(1, 2).take(1)) {
                let node = usize::from(key == key_in(1, 2));
                nodes.mocks[node].insert(&key, "string", "1");
            }
            // The slots change while the second node is scanned, once.
            let view = nodes.view.clone();
            nodes.mocks[1].script(move |c| {
                if c[0] == "SCAN" {
                    let mut nodes = view.lock().unwrap();
                    if nodes[0].slots == [(0, 8191)] {
                        nodes[0].slots = vec![(0, 0), (2, 8191)];
                        nodes[1].slots.push((1, 1));
                    }
                }
                None
            });
            let (tx, mut rx) = tokio::sync::mpsc::channel(8);
            let source = ReadSource::Object { object: "*".into(), filter: None, sort: Vec::new() };
            let read = drv.stream_read("db0", source, 100, tx);
            let result = tokio::join!(read, async { while rx.recv().await.is_some() {} }).0;
            match rows {
                Some(rows) => assert_eq!(result.unwrap(), rows),
                None => {
                    let error = result.unwrap_err().to_string();
                    assert!(error.contains("could miss keys"), "{error}");
                }
            }
        }
    }

    #[tokio::test]
    async fn a_long_value_is_not_read_from_two_nodes() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        let key = key_in(0, 2);
        for mock in &nodes.mocks {
            mock.insert(&key, "hash", "a");
            let fields = |c: &[String]| {
                (c[0] == "HSCAN").then(|| (scan_reply(7, &[b"name", b"bob"]), NO_DELAY))
            };
            mock.script(fields);
        }
        let page = drv.kv_read("db0", read(&key, None)).await.unwrap();
        assert!(page.next_cursor.is_some());
        nodes.change(|nodes| {
            let slots = std::mem::take(&mut nodes[0].slots);
            nodes[1].slots.extend(slots);
        });
        let error = drv.kv_read("db0", read(&key, page.next_cursor)).await.unwrap_err();
        assert!(error.to_string().contains("start again"), "{error}");
        assert!(drv.kv_read("db0", read(&key, None)).await.is_ok());
    }

    /// A node keeps its ID and its slots when it starts again, but not its order of keys.
    #[tokio::test]
    async fn a_scan_starts_again_after_the_restart_of_a_node() {
        let nodes = Nodes::new(2, 0).await;
        let drv = nodes.connect().await;
        let key = key_in(0, 2);
        nodes.mocks[0].insert(&key, "hash", "a");
        nodes.mocks[0].script(|c| {
            ["SCAN", "HSCAN"]
                .contains(&c[0].as_str())
                .then(|| (scan_reply(7, &[b"name", b"bob"]), NO_DELAY))
        });
        let cursor = drv.kv_scan("db0", all(None, 1)).await.unwrap().next_cursor;
        let value = drv.kv_read("db0", read(&key, None)).await.unwrap().next_cursor;
        assert!(cursor.is_some() && value.is_some());
        nodes.mocks[0].set_process(Some("another"));
        nodes.mocks[0].hang_up_instead_of_replying("SCAN 7 MATCH * COUNT 500");
        let page = drv.kv_scan("db0", all(cursor, 1)).await.unwrap();
        assert!(page.restart && page.next_cursor.is_none());
        let error = drv.kv_read("db0", read(&key, value)).await.unwrap_err().to_string();
        assert!(error.contains("Refresh to start again"), "{error}");
        assert_eq!(drv.kv_server_changes("db0"), 1);

        drv.close().await.unwrap();
        assert!(drv.execute_write("db0", &format!("SET {key} 1")).await.is_err());
        assert_eq!(nodes.sent(0, &format!("SET {key} 1")), 0);
    }
}
