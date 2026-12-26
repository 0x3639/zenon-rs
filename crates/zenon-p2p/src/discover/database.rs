//! Bounded store of discovery identities and their bonds (go-zenon-v1
//! `internal/p2p/legacy/nodedb.go`).
//!
//! The number of stored identities is bounded. Each one is charged to the IP that bonded it: a
//! new identity on an IP that already holds [`MAX_NODES_PER_IP`] replaces the least recently
//! active one there, so a host churning fresh keys only recycles its own slots. At
//! [`MAX_NODES`], a new identity replaces the least recently active one of the largest origin
//! group (IPv4 /16, IPv6 /48), counting the newcomer, so a flood from one network evicts itself
//! first. Protected seeds are never evicted.
//!
//! A port-verified bond is the endpoint a PONG came back from together with its time. It counts
//! only while the stored record still names that endpoint. Every bond change gets a fresh
//! in-memory generation, so a caller can tell that a bond it read earlier has been replaced.
//!
//! The store lives in RAM and is persisted as one [`AtomicSnapFile`], so a snapshot never holds
//! half a write.
//!
//! Locking discipline (`OWNERSHIP.tsv` row 33): `state` is a sync mutex held for in-memory work
//! only. `flush_mu` admits one snapshot writer at a time and is taken before `state`; the file
//! is written with `state` released. `NodeDb` never calls back into discovery, so callers may
//! hold their own locks.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::hash::Hash;
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use zenon_common::fs_lock::DirLock;
use zenon_common::logs::targets;
use zenon_common::sync::Mutex;
use zenon_common::zwarn;
use zenon_store::{AtomicSnapFile, StoreError};

use super::clock::Clock;
use super::node::{ip_from_bytes, ip_to_bytes, normalize_ip, Node, NodeId};
use super::udp::DiscoverError;
use crate::message::{RlpDecode, RlpEncode};
use crate::peer_error::P2pError;

const NODEDB_SNAP_FILE: &str = "nodedb.snap";
const NODEDB_LOCK_FILE: &str = "ZENON.LOCK";
const NODEDB_SNAP_VERSION: u32 = 1;

/// Schema version stored under [`NODE_DB_VERSION_KEY`]. Another version drops every record.
const NODE_DB_VERSION: i64 = 4;
/// Age at which an identity's last PONG, or unanswered PING, expires it.
pub const NODE_DB_NODE_EXPIRATION: Duration = Duration::from_secs(24 * 60 * 60);
/// Most identities stored: a completely full routing table (16 x 256).
pub const MAX_NODES: usize = 4096;
/// Most identities stored per public IPv4 address or IPv6 /64. Loopback, private and link-local
/// addresses and protected seeds are exempt.
pub const MAX_NODES_PER_IP: usize = 16;
/// Consecutive FINDNODE failures that remove an identity.
pub const MAX_FIND_FAILS: i64 = 5;

const NODE_DB_VERSION_KEY: &[u8] = b"version";
const NODE_DB_ITEM_PREFIX: &[u8] = b"n:";
const DISCOVER: &str = ":discover";
const LAST_PING: &str = ":lastping";
const LAST_PONG: &str = ":lastpong";
const BOND_IP: &str = ":bondip";
const BOND_PORT: &str = ":bondport";
const PEER_TCP: &str = ":peertcp";
const FIND_FAILS: &str = ":findfail";

/// Go `encoding/binary.PutVarint` (signed zigzag varint).
pub fn encode_signed_varint(v: i64) -> Vec<u8> {
    let mut uv = (v as u64) << 1;
    if v < 0 {
        uv = !uv;
    }
    let mut out = Vec::with_capacity(10);
    while uv >= 0x80 {
        out.push((uv as u8) | 0x80);
        uv >>= 7;
    }
    out.push(uv as u8);
    out
}

/// Go `encoding/binary.Varint` (signed zigzag varint).
pub fn decode_signed_varint(buf: &[u8]) -> Option<i64> {
    let mut ux: u64 = 0;
    let mut s: u32 = 0;
    for (i, &b) in buf.iter().enumerate() {
        if i == 10 {
            return None;
        }
        if b < 0x80 {
            if i == 9 && b > 1 {
                return None;
            }
            ux |= u64::from(b) << s;
            let mut x = (ux >> 1) as i64;
            if (ux & 1) != 0 {
                x = !x;
            }
            return Some(x);
        }
        ux |= u64::from(b & 0x7f) << s;
        s += 7;
    }
    None
}

/// Builds a `nodeDB` key matching Go `makeKey`: nil `NodeId` uses raw `field` (global namespace);
/// non-nil uses `b"n:" || id[64] || field`.
pub fn make_key(id: NodeId, field: &str) -> Vec<u8> {
    if id.is_zero() {
        return field.as_bytes().to_vec();
    }
    let mut key = Vec::with_capacity(NODE_DB_ITEM_PREFIX.len() + 64 + field.len());
    key.extend_from_slice(NODE_DB_ITEM_PREFIX);
    key.extend_from_slice(&id.0);
    key.extend_from_slice(field.as_bytes());
    key
}

/// Splits a `nodeDB` key into `(NodeId, field)` matching Go `splitKey`.
pub fn split_key(key: &[u8]) -> (NodeId, String) {
    if !key.starts_with(NODE_DB_ITEM_PREFIX) || key.len() < NODE_DB_ITEM_PREFIX.len() + 64 {
        return (NodeId::ZERO, String::from_utf8_lossy(key).into_owned());
    }
    let item = &key[NODE_DB_ITEM_PREFIX.len()..];
    let mut id = [0u8; 64];
    id.copy_from_slice(&item[..64]);
    let field = String::from_utf8_lossy(&item[64..]).into_owned();
    (NodeId(id), field)
}

/// Capacity bounds of a [`NodeDb`].
#[derive(Clone, Copy, Debug)]
pub struct NodeDbLimits {
    pub max_nodes: usize,
    pub max_nodes_per_ip: usize,
}

impl Default for NodeDbLimits {
    fn default() -> Self {
        Self {
            max_nodes: MAX_NODES,
            max_nodes_per_ip: MAX_NODES_PER_IP,
        }
    }
}

/// What an identity is charged to under the per-IP limit. `Unknown` collects the identities
/// without a usable IP and is limited like a single host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum HostKey {
    #[default]
    Unknown,
    V4([u8; 4]),
    /// The /64 a single host typically controls.
    V6([u8; 8]),
}

/// Eviction diversity group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum OriginGroup {
    #[default]
    Unknown,
    /// /16
    V4([u8; 2]),
    /// /48
    V6([u8; 6]),
}

fn prefix<const N: usize>(octets: &[u8]) -> [u8; N] {
    std::array::from_fn(|i| octets[i])
}

/// Least recently active first; the persisted second, then write order, then identity.
type Age = (i64, u64, NodeId);

/// Everything stored about one identity. Times are Unix seconds, 0 when absent.
#[derive(Clone, Debug, Default)]
struct Entry {
    node: Option<Node>,
    last_ping: i64,
    last_pong: i64,
    find_fails: i64,
    /// Endpoint of the last PONG. The port is 0 when unknown (a record written before ports
    /// were verified).
    bond_ip: Option<IpAddr>,
    bond_port: u16,
    /// TCP port the peer itself signed, 0 when unknown.
    peer_tcp: u16,

    // In memory only.
    /// Bond generation, 0 when the bond has not changed since the store was opened.
    generation: u64,
    seq: u64,
    protected: bool,
    capped: bool,
    host: HostKey,
    group: OriginGroup,
}

impl Entry {
    /// The IP the identity is charged to: the one that completed its bond, else its record's.
    /// An unspecified address identifies no host.
    fn accounting_ip(&self) -> Option<IpAddr> {
        [self.bond_ip, self.node.as_ref().map(|n| n.ip)]
            .into_iter()
            .flatten()
            .find(|ip| !ip.is_unspecified())
    }

    fn classify(&mut self, protected: bool) {
        let ip = self.accounting_ip();
        (self.host, self.group) = match ip {
            None => (HostKey::Unknown, OriginGroup::Unknown),
            Some(IpAddr::V4(ip)) => (
                HostKey::V4(ip.octets()),
                OriginGroup::V4(prefix(&ip.octets())),
            ),
            Some(IpAddr::V6(ip)) => (
                HostKey::V6(prefix(&ip.octets())),
                OriginGroup::V6(prefix(&ip.octets())),
            ),
        };
        self.protected = protected;
        self.capped = !protected && !ip.is_some_and(is_exempt_ip);
    }

    fn age(&self, id: NodeId) -> Age {
        (self.last_ping.max(self.last_pong).max(0), self.seq, id)
    }

    /// Reports whether record and bond both name the endpoint `(ip, port)`.
    fn is_bonded_at(&self, ip: IpAddr, port: u16) -> bool {
        port != 0
            && self.bond_port == port
            && self.bond_ip == Some(ip)
            && self
                .node
                .as_ref()
                .is_some_and(|n| n.ip == ip && n.udp == port)
    }

    /// The stored record, if it is the exact endpoint of a PONG received within `max_age`.
    fn bonded(&self, now: SystemTime, max_age: Duration) -> Option<&Node> {
        let node = self.node.as_ref()?;
        (self.is_bonded_at(node.ip, node.udp) && self.pong_within(now, max_age)).then_some(node)
    }

    fn pong_within(&self, now: SystemTime, max_age: Duration) -> bool {
        self.last_pong > 0 && elapsed(now, self.last_pong).is_some_and(|age| age < max_age)
    }

    fn apply_field(&mut self, id: NodeId, field: &str, value: &[u8]) {
        let int = || decode_signed_varint(value).unwrap_or(0);
        let port = || u16::try_from(int()).unwrap_or(0);
        match field {
            DISCOVER => self.node = decode_node(value).filter(|n| n.id == id),
            // Earlier zenon-rs snapshots nest these fields under ":discover".
            LAST_PING | ":discover:lastping" => self.last_ping = int(),
            LAST_PONG | ":discover:lastpong" => self.last_pong = int(),
            FIND_FAILS | ":discover:findfail" => self.find_fails = int(),
            BOND_IP => {
                self.bond_ip = ip_from_bytes(value).ok().filter(|_| !value.is_empty());
            }
            BOND_PORT => self.bond_port = port(),
            PEER_TCP => self.peer_tcp = port(),
            _ => {}
        }
    }

    /// The stored fields in key order.
    fn fields(&self) -> impl Iterator<Item = (&'static str, Vec<u8>)> {
        let int = |field, v: i64| (v != 0).then(|| (field, encode_signed_varint(v)));
        [
            self.bond_ip.map(|ip| (BOND_IP, ip_to_bytes(ip))),
            int(BOND_PORT, self.bond_port.into()),
            self.node.as_ref().map(|n| (DISCOVER, n.rlp_to_vec())),
            int(FIND_FAILS, self.find_fails),
            int(LAST_PING, self.last_ping),
            int(LAST_PONG, self.last_pong),
            int(PEER_TCP, self.peer_tcp.into()),
        ]
        .into_iter()
        .flatten()
    }
}

/// Time since the Unix second `sec`, `None` when it lies in the future.
fn elapsed(now: SystemTime, sec: i64) -> Option<Duration> {
    let then = UNIX_EPOCH.checked_add(Duration::from_secs(sec.max(0) as u64))?;
    now.duration_since(then).ok()
}

fn unix_secs(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Decodes a stored record, rejecting an identity no peer can have.
fn decode_node(mut raw: &[u8]) -> Option<Node> {
    let node = Node::rlp_decode(&mut raw).ok()?;
    (raw.is_empty() && node.id.pubkey().is_ok()).then_some(node)
}

/// Addresses that many honest identities may share: a devnet host or a LAN.
pub(crate) fn is_exempt_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.octets()[..3] == [224, 0, 0]
        }
        IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.segments()[0] & 0xff0f == 0xff02
        }
    }
}

struct State {
    closed: bool,
    /// Set while `entries` holds changes the snapshot lacks.
    dirty: bool,
    limits: NodeDbLimits,
    entries: BTreeMap<NodeId, Entry>,
    /// Identities counted against the per-IP limit.
    by_host: HashMap<HostKey, BTreeSet<Age>>,
    /// Evictable (unprotected) identities.
    by_group: HashMap<OriginGroup, BTreeSet<Age>>,
    protected: HashSet<NodeId>,
    seq: u64,
    /// Last bond generation handed out; never reused.
    last_generation: u64,
}

fn insert_age<K: Eq + Hash>(index: &mut HashMap<K, BTreeSet<Age>>, key: K, age: Age) {
    index.entry(key).or_default().insert(age);
}

fn remove_age<K: Eq + Hash>(index: &mut HashMap<K, BTreeSet<Age>>, key: K, age: &Age) {
    if let Some(set) = index.get_mut(&key) {
        set.remove(age);
        if set.is_empty() {
            index.remove(&key);
        }
    }
}

impl State {
    fn new(limits: NodeDbLimits, protected: &[NodeId]) -> Self {
        Self {
            closed: false,
            dirty: false,
            limits,
            entries: BTreeMap::new(),
            by_host: HashMap::new(),
            by_group: HashMap::new(),
            protected: protected.iter().copied().collect(),
            seq: 0,
            last_generation: 0,
        }
    }

    /// Indexes persisted entries, trimming a store written without bounds (or larger ones).
    fn load(&mut self, stored: StoredEntries) {
        let mut trimmed = 0;
        for (id, mut entry) in stored {
            self.seq += 1;
            entry.seq = self.seq;
            entry.classify(self.protected.contains(&id));
            let (host, capped) = (entry.host, entry.capped);
            self.link(id, entry);
            if capped {
                let set = &self.by_host[&host];
                if set.len() > self.limits.max_nodes_per_ip {
                    if let Some(&(_, _, oldest)) = set.first() {
                        self.remove(oldest);
                        trimmed += 1;
                    }
                }
            }
            if self.entries.len() >= 2 * self.limits.max_nodes {
                trimmed += self.trim();
            }
        }
        trimmed += self.trim();
        self.dirty |= trimmed > 0;
    }

    fn link(&mut self, id: NodeId, entry: Entry) {
        let age = entry.age(id);
        if !entry.protected {
            insert_age(&mut self.by_group, entry.group, age);
        }
        if entry.capped {
            insert_age(&mut self.by_host, entry.host, age);
        }
        self.entries.insert(id, entry);
    }

    fn remove(&mut self, id: NodeId) -> Option<Entry> {
        let entry = self.entries.remove(&id)?;
        let age = entry.age(id);
        if !entry.protected {
            remove_age(&mut self.by_group, entry.group, &age);
        }
        if entry.capped {
            remove_age(&mut self.by_host, entry.host, &age);
        }
        Some(entry)
    }

    /// Returns the identities to evict so that `next`, the new state of `id`, fits the limits.
    fn admit(&self, id: NodeId, next: &Entry) -> Result<Vec<Age>, DiscoverError> {
        let cur = self.entries.get(&id);
        let mut victims: Vec<Age> = Vec::new();

        // Only checked when the identity starts being charged to this IP.
        if next.capped && !cur.is_some_and(|c| c.capped && c.host == next.host) {
            if let Some(set) = self.by_host.get(&next.host) {
                let excess = (set.len() + 1).saturating_sub(self.limits.max_nodes_per_ip);
                victims.extend(set.iter().take(excess));
            }
        }
        // Only a new identity grows the store.
        if cur.is_none() {
            while self.entries.len() + 1 - victims.len() > self.limits.max_nodes {
                victims.push(
                    self.global_victim(next, &victims)
                        .ok_or(DiscoverError::NodeDbFull)?,
                );
            }
        }
        Ok(victims)
    }

    /// Picks the least recently active identity of the largest origin group, counting the
    /// newcomer in its own group. Among equally large groups the older candidate loses.
    fn global_victim(&self, incoming: &Entry, chosen: &[Age]) -> Option<Age> {
        let mut best: Option<(usize, Age)> = None;
        for (group, set) in &self.by_group {
            let Some(oldest) = set.iter().find(|age| !chosen.contains(age)) else {
                continue;
            };
            let taken = chosen.iter().filter(|age| set.contains(age)).count();
            let newcomer = !incoming.protected && *group == incoming.group;
            let size = set.len() - taken + usize::from(newcomer);
            if best.is_none_or(|(s, age)| size > s || (size == s && *oldest < age)) {
                best = Some((size, *oldest));
            }
        }
        best.map(|(_, age)| age)
    }

    /// Evicts down to the global limit in one step and returns how many went. Every origin group
    /// keeps its most recently active identities up to a common level, so the largest groups
    /// shrink first.
    fn trim(&mut self) -> usize {
        let evictable: usize = self.by_group.values().map(BTreeSet::len).sum();
        let budget = self
            .limits
            .max_nodes
            .saturating_sub(self.entries.len() - evictable);
        if evictable <= budget {
            return 0;
        }
        let kept = |level: usize| -> usize {
            let sizes = self.by_group.values().map(BTreeSet::len);
            sizes.map(|size| size.min(level)).sum()
        };
        let mut level = 0;
        while kept(level + 1) <= budget {
            level += 1;
        }
        let spare = budget - kept(level);

        // The first identity of each group above the level competes for the spare places.
        let mut boundary: Vec<Age> = Vec::new();
        let mut victims: Vec<Age> = Vec::new();
        for set in self.by_group.values() {
            let mut above = set.iter().rev().skip(level);
            boundary.extend(above.next());
            victims.extend(above);
        }
        boundary.sort_unstable_by(|a, b| b.cmp(a));
        victims.extend(boundary.drain(spare..));
        for (_, _, id) in &victims {
            self.remove(*id);
        }
        victims.len()
    }

    /// Applies `mutate` to a copy of `id`'s entry and stores it, evicting whatever the limits
    /// require. An error changes nothing. `touch` marks the write as activity of the identity.
    fn write(
        &mut self,
        id: NodeId,
        touch: bool,
        mutate: impl FnOnce(&mut Entry),
    ) -> Result<(), DiscoverError> {
        let cur = self.entries.get(&id);
        let new = cur.is_none();
        let mut next = cur.cloned().unwrap_or_default();
        mutate(&mut next);
        next.classify(self.protected.contains(&id));
        for (_, _, victim) in self.admit(id, &next)? {
            self.remove(victim);
        }
        if touch || new {
            self.seq += 1;
            next.seq = self.seq;
        }
        self.remove(id);
        self.link(id, next);
        self.dirty = true;
        Ok(())
    }

    /// Reports whether `generation` is still `id`'s bond and names the endpoint `(ip, port)`.
    fn bond_is(&self, id: NodeId, ip: IpAddr, port: u16, generation: u64) -> bool {
        self.entries
            .get(&id)
            .is_some_and(|e| e.generation == generation && e.is_bonded_at(ip, port))
    }

    fn check_open(&self) -> Result<(), DiscoverError> {
        if self.closed {
            return Err(DiscoverError::NodeDbClosed);
        }
        Ok(())
    }

    /// Serializes the store as `u32 count || (u32 klen || key || u32 vlen || value)*`, little
    /// endian, in key order.
    fn encode(&self) -> Vec<u8> {
        fn put(out: &mut Vec<u8>, key: &[u8], value: &[u8]) {
            for part in [key, value] {
                // Keys and values are a few hundred bytes at most.
                out.extend_from_slice(&(part.len() as u32).to_le_bytes());
                out.extend_from_slice(part);
            }
        }
        let mut out = vec![0; 4];
        let mut count = 1u32;
        for (id, entry) in &self.entries {
            for (field, value) in entry.fields() {
                put(&mut out, &make_key(*id, field), &value);
                count += 1;
            }
        }
        let version = encode_signed_varint(NODE_DB_VERSION);
        put(&mut out, NODE_DB_VERSION_KEY, &version);
        out[..4].copy_from_slice(&count.to_le_bytes());
        out
    }
}

/// Key and value.
type Pair<'a> = (&'a [u8], &'a [u8]);

/// Reads the pairs [`State::encode`] wrote.
fn decode_pairs(bytes: &[u8]) -> Result<Vec<Pair<'_>>, StoreError> {
    fn take<'a>(buf: &mut &'a [u8], n: usize) -> Result<&'a [u8], StoreError> {
        let Some((head, rest)) = buf.split_at_checked(n) else {
            return Err(StoreError::Corrupt("nodedb snapshot truncated".into()));
        };
        *buf = rest;
        Ok(head)
    }
    fn take_len(buf: &mut &[u8]) -> Result<usize, StoreError> {
        let raw = take(buf, 4)?;
        Ok(u32::from_le_bytes(raw.try_into().expect("4 bytes")) as usize)
    }
    let mut buf = bytes;
    let count = take_len(&mut buf)?;
    let mut pairs = Vec::new();
    for _ in 0..count {
        let klen = take_len(&mut buf)?;
        let key = take(&mut buf, klen)?;
        let vlen = take_len(&mut buf)?;
        pairs.push((key, take(&mut buf, vlen)?));
    }
    if !buf.is_empty() {
        return Err(StoreError::Corrupt("nodedb snapshot trailing bytes".into()));
    }
    Ok(pairs)
}

type StoredEntries = BTreeMap<NodeId, Entry>;

/// Groups snapshot pairs by identity, and reports whether the file has to be rewritten: records
/// of another schema version are dropped, and a missing version is added (Go `ensureVersion`).
fn decode_entries(bytes: &[u8]) -> Result<(StoredEntries, bool), StoreError> {
    let pairs = decode_pairs(bytes)?;
    let mut entries = StoredEntries::new();
    let mut outdated = true;
    for (key, value) in pairs {
        if key == NODE_DB_VERSION_KEY {
            if decode_signed_varint(value) != Some(NODE_DB_VERSION) {
                return Ok((StoredEntries::new(), true));
            }
            outdated = false;
            continue;
        }
        let (id, field) = split_key(key);
        if !id.is_zero() && field.starts_with(':') {
            entries
                .entry(id)
                .or_default()
                .apply_field(id, &field, value);
        }
    }
    Ok((entries, outdated))
}

/// The snapshot file of a persistent store. The directory lock is held until close.
struct Snapshot {
    path: PathBuf,
    lock: Mutex<Option<DirLock>>,
}

/// Discovery identity store (`OWNERSHIP.tsv` row 33).
pub struct NodeDb {
    state: Mutex<State>,
    flush_mu: Mutex<()>,
    snapshot: Option<Snapshot>,
    clock: Arc<dyn Clock>,
}

impl NodeDb {
    /// Opens the store in the directory `path`, or in memory when `path` is empty.
    ///
    /// A corrupt store is moved aside, to `<path>.corrupt-*`, and an empty one takes its place.
    /// This differs from go-zenon-v1 on purpose, which does not start then: the identities can be
    /// learned again. A store that is locked or cannot be read is an error here too.
    ///
    /// `protected` are the configured seeds: exempt from eviction and the per-IP limit, though
    /// they count towards the global one. They must be known here, because an oversized store is
    /// trimmed while it loads.
    pub fn open(
        path: &str,
        clock: Arc<dyn Clock>,
        limits: NodeDbLimits,
        protected: &[NodeId],
    ) -> Result<Self, P2pError> {
        let mut state = State::new(limits, protected);
        let mut snapshot = None;
        if !path.is_empty() {
            let (stored, outdated, file) = open_snapshot(Path::new(path))?;
            state.dirty = outdated;
            state.load(stored);
            snapshot = Some(file);
        }
        let db = Self {
            state: Mutex::new(state),
            flush_mu: Mutex::new(()),
            snapshot,
            clock,
        };
        db.try_flush()?;
        Ok(db)
    }

    /// Number of stored identities.
    pub fn len(&self) -> usize {
        self.state.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Runs `read` on `id`'s entry; `None` when there is none or the store is closed.
    fn read<T>(&self, id: NodeId, read: impl FnOnce(&Entry) -> T) -> Option<T> {
        let st = self.state.lock();
        if st.closed {
            return None;
        }
        st.entries.get(&id).map(read)
    }

    /// Returns `id`'s stored endpoint record, bonded or not.
    pub fn node(&self, id: NodeId) -> Option<Node> {
        self.read(id, |e| e.node.clone()).flatten()
    }

    /// Returns `id`'s stored record and bond generation when the record is the exact endpoint of
    /// a PONG received within `max_age`. That is the only endpoint a cached bond vouches for.
    pub fn bonded_node(&self, id: NodeId, max_age: Duration) -> Option<(Node, u64)> {
        let now = self.clock.wall();
        self.read(id, |e| {
            let node = e.bonded(now, max_age)?;
            Some((node.clone(), e.generation))
        })
        .flatten()
    }

    /// Reports whether `id` holds a live bond at exactly `(ip, port)`.
    pub fn has_bond_with_endpoint(
        &self,
        id: NodeId,
        ip: IpAddr,
        port: u16,
        max_age: Duration,
    ) -> bool {
        let ip = normalize_ip(ip);
        self.bonded_node(id, max_age)
            .is_some_and(|(n, _)| n.ip == ip && n.udp == port)
    }

    /// Reports whether `id` answered a PING from `ip` within `max_age`, whatever the port. This
    /// never vouches for an endpoint; it only tells whether a changed port is worth a PING.
    pub fn has_bond_with_ip(&self, id: NodeId, ip: IpAddr, max_age: Duration) -> bool {
        let now = self.clock.wall();
        let ip = normalize_ip(ip);
        self.read(id, |e| e.bond_ip == Some(ip) && e.pong_within(now, max_age))
            .unwrap_or(false)
    }

    /// Reports whether the bond read earlier at `generation` still stands at `(ip, port)`.
    pub fn bond_current(&self, id: NodeId, ip: IpAddr, port: u16, generation: u64) -> bool {
        let st = self.state.lock();
        !st.closed && st.bond_is(id, normalize_ip(ip), port, generation)
    }

    /// Returns `id`'s bond generation: 0 when it is unknown or its bond has not changed since the
    /// store was opened.
    pub fn bond_generation(&self, id: NodeId) -> u64 {
        self.read(id, |e| e.generation).unwrap_or(0)
    }

    /// Records a completed PING/PONG with `endpoint` and returns the stored record and its new
    /// bond generation.
    ///
    /// A PONG proves the UDP endpoint, not the TCP port. The latter is taken from `endpoint` only
    /// if `tcp_confirmed` (it comes from the peer's own signed PING) or while no such port is
    /// stored, so a third party's record cannot redirect TCP dials. Port 0 falls back to the UDP
    /// port. On an error nothing changes, an existing bond included.
    pub fn commit_bond(
        &self,
        endpoint: &Node,
        tcp_confirmed: bool,
        ping_at: Option<SystemTime>,
        pong_at: SystemTime,
    ) -> Result<(Node, u64), DiscoverError> {
        let mut st = self.state.lock();
        Self::commit(&mut st, endpoint, tcp_confirmed, ping_at, pong_at)
    }

    /// Records the PONG that answered a liveness probe of `endpoint`, which the caller verified
    /// earlier. `since` is the bond generation read before the probe's PING. If the bond changed
    /// after it, the PONG is the older news: the newer bond stays and `None` is returned.
    pub fn refresh_bond(
        &self,
        endpoint: &Node,
        since: u64,
        ping_at: SystemTime,
        pong_at: SystemTime,
    ) -> Result<Option<(Node, u64)>, DiscoverError> {
        let mut st = self.state.lock();
        st.check_open()?;
        if st
            .entries
            .get(&endpoint.id)
            .is_some_and(|e| e.generation > since)
        {
            return Ok(None);
        }
        Self::commit(&mut st, endpoint, false, Some(ping_at), pong_at).map(Some)
    }

    fn commit(
        st: &mut State,
        endpoint: &Node,
        tcp_confirmed: bool,
        ping_at: Option<SystemTime>,
        pong_at: SystemTime,
    ) -> Result<(Node, u64), DiscoverError> {
        st.check_open()?;
        if endpoint.udp == 0 {
            return Err(DiscoverError::InvalidBondEndpoint);
        }
        let id = endpoint.id;
        let mut tcp = endpoint.tcp;
        if tcp == 0 {
            tcp = endpoint.udp;
        }
        if !tcp_confirmed {
            if let Some(known) = st.entries.get(&id).map(|e| e.peer_tcp) {
                if known != 0 {
                    tcp = known;
                }
            }
        }
        let record = Node::new(id, endpoint.ip, endpoint.udp, tcp);
        let generation = st.last_generation + 1;
        st.write(id, true, |e| {
            e.node = Some(record.clone());
            e.bond_ip = Some(record.ip);
            e.bond_port = record.udp;
            e.last_pong = unix_secs(pong_at);
            if let Some(ping_at) = ping_at {
                e.last_ping = unix_secs(ping_at);
            }
            e.find_fails = 0;
            if tcp_confirmed {
                e.peer_tcp = tcp;
            }
            e.generation = generation;
        })?;
        st.last_generation = generation;
        Ok((record, generation))
    }

    /// Records `tcp` as the port the peer signed in a PING from its bonded endpoint, if that bond
    /// is still current and its record already carries `tcp`.
    pub fn confirm_peer_tcp(&self, bonded: &Node, generation: u64, tcp: u16) {
        let id = bonded.id;
        let mut st = self.state.lock();
        if st.closed || tcp == 0 || !st.bond_is(id, bonded.ip, bonded.udp, generation) {
            return;
        }
        let Some(entry) = st.entries.get(&id) else {
            return;
        };
        if entry.peer_tcp == tcp || entry.node.as_ref().is_none_or(|n| n.tcp != tcp) {
            return;
        }
        // Not activity of its own: the PING that carried the port was recorded already. An
        // existing identity is always admitted.
        let _ = st.write(id, false, |e| e.peer_tcp = tcp);
    }

    /// Stores `node` unless its identity holds a live bond; a bonded record changes only through
    /// a PONG. Reports whether it was stored.
    pub fn update_node_if_unbonded(
        &self,
        node: &Node,
        max_age: Duration,
    ) -> Result<bool, DiscoverError> {
        let now = self.clock.wall();
        let mut st = self.state.lock();
        st.check_open()?;
        if st
            .entries
            .get(&node.id)
            .is_some_and(|e| e.bonded(now, max_age).is_some())
        {
            return Ok(false);
        }
        st.write(node.id, true, |e| e.node = Some(node.clone()))?;
        Ok(true)
    }

    /// Records the time of a PING to or from `id` and reports whether `id` is stored. An unknown
    /// identity is not admitted, so a late PING cannot bring back an evicted one.
    pub fn update_last_ping(&self, id: NodeId, at: SystemTime) -> bool {
        let mut st = self.state.lock();
        if st.closed || !st.entries.contains_key(&id) {
            return false;
        }
        st.write(id, true, |e| e.last_ping = unix_secs(at)).is_ok()
    }

    /// Returns `id`'s consecutive FINDNODE failures.
    pub fn find_fails(&self, id: NodeId) -> i64 {
        self.read(id, |e| e.find_fails).unwrap_or(0)
    }

    /// Charges a FINDNODE failure to the bonded endpoint the request went to, and removes the
    /// identity at [`MAX_FIND_FAILS`]. Nothing is charged once that bond has been replaced or
    /// evicted, so a late timeout never counts against a newer endpoint.
    pub fn record_find_fail(&self, bonded: &Node, generation: u64) {
        let id = bonded.id;
        let mut st = self.state.lock();
        if st.closed || !st.bond_is(id, bonded.ip, bonded.udp, generation) {
            return;
        }
        let fails = st.entries.get(&id).map_or(0, |e| e.find_fails) + 1;
        if fails >= MAX_FIND_FAILS {
            st.remove(id);
            st.dirty = true;
            return;
        }
        // A failure is not activity: it must not refresh the eviction order.
        let _ = st.write(id, false, |e| e.find_fails = fails);
    }

    /// Removes identities whose last PONG, or unanswered PING, is older than `max_age`, and those
    /// without any endpoint or time. Seeds that never bonded are kept.
    pub fn expire_nodes(&self, max_age: Duration, seeds: &HashSet<NodeId>) -> usize {
        let now = self.clock.wall();
        let expired = |sec: i64| elapsed(now, sec).is_some_and(|age| age > max_age);
        let mut st = self.state.lock();
        if st.closed {
            return 0;
        }
        let stale: Vec<NodeId> = st
            .entries
            .iter()
            .filter(|(id, e)| {
                if e.last_pong > 0 {
                    expired(e.last_pong)
                } else if seeds.contains(id) {
                    false
                } else if e.last_ping > 0 {
                    expired(e.last_ping)
                } else {
                    e.node.is_none()
                }
            })
            .map(|(id, _)| *id)
            .collect();
        for id in &stale {
            st.remove(*id);
        }
        st.dirty |= !stale.is_empty();
        stale.len()
    }

    /// Returns up to `n` nodes that answered a PING within `max_age`, in identity order.
    pub fn query_seeds(&self, n: usize, max_age: Duration) -> Vec<Node> {
        let now = self.clock.wall();
        let st = self.state.lock();
        if st.closed {
            return Vec::new();
        }
        st.entries
            .values()
            .filter(|e| e.last_pong > 0 && !elapsed(now, e.last_pong).is_some_and(|a| a > max_age))
            .filter_map(|e| e.node.clone())
            .take(n)
            .collect()
    }

    fn try_flush(&self) -> Result<(), StoreError> {
        let Some(ref file) = self.snapshot else {
            return Ok(());
        };
        let _writer = self.flush_mu.lock();
        if file.lock.lock().is_none() {
            return Ok(());
        }
        let encoded = {
            let mut st = self.state.lock();
            if !std::mem::take(&mut st.dirty) {
                return Ok(());
            }
            st.encode()
        };
        AtomicSnapFile::save(&file.path, NODEDB_SNAP_VERSION, &encoded).inspect_err(|_| {
            self.state.lock().dirty = true;
        })
    }

    /// Persists the changes since the last flush. A failure is logged and the changes are kept
    /// for the next one.
    pub fn flush(&self) {
        if let Err(err) = self.try_flush() {
            zwarn!(target: targets::P2P, reason = %err, "Failed to persist node database");
        }
    }

    /// Persists the store and refuses further use. Idempotent.
    pub fn close(&self) {
        self.state.lock().closed = true;
        self.flush();
        if let Some(ref file) = self.snapshot {
            let _writer = self.flush_mu.lock();
            file.lock.lock().take();
        }
    }
}

impl Drop for NodeDb {
    fn drop(&mut self) {
        self.close();
    }
}

/// Where to keep the corrupt store at `path`: a unique sibling `<name>.corrupt-<nanos>-<seq>`.
fn backup_path(path: &Path) -> PathBuf {
    static QUARANTINE_SEQ: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = QUARANTINE_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("db");
    let backup_name = format!("{name}.corrupt-{stamp}-{seq}");
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(&backup_name),
        _ => PathBuf::from(&backup_name),
    }
}

/// Moves a corrupt database directory aside so a fresh store can be opened cleanly.
pub(crate) fn quarantine_corrupt_path(path: &Path) -> io::Result<PathBuf> {
    let backup = backup_path(path);
    fs::rename(path, &backup)?;
    Ok(backup)
}

/// Moves the file `path` aside, but never a directory: that is the store of another process, which
/// has moved the file already.
fn move_file_aside(path: &Path) -> io::Result<PathBuf> {
    let backup = backup_path(path);
    // A directory cannot take the place of a file.
    fs::File::create_new(&backup)?;
    if let Err(err) = fs::rename(path, &backup) {
        let _ = fs::remove_file(&backup);
        return Err(err);
    }
    Ok(backup)
}

/// Moves what is in the directory `path` aside, except for its lock file. So the directory stays
/// locked throughout.
fn move_contents_aside(path: &Path) -> io::Result<PathBuf> {
    let names: io::Result<Vec<_>> = fs::read_dir(path)?
        .map(|entry| Ok(entry?.file_name()))
        .collect();
    let mut names = names?;
    names.retain(|name| name != NODEDB_LOCK_FILE);
    let backup = backup_path(path);
    fs::create_dir(&backup)?;
    for name in names {
        if let Err(err) = fs::rename(path.join(&name), backup.join(&name)) {
            // Unless it holds something already.
            let _ = fs::remove_dir(&backup);
            return Err(err);
        }
    }
    Ok(backup)
}

/// Returns `true` ONLY when `err` reflects genuine on-disk snapshot corruption (bad magic,
/// checksum mismatch, truncated/corrupt payload), and `false` for lock contention (`ZENON.LOCK`),
/// permission errors, or generic I/O errors that must NEVER quarantine a live DB directory.
pub(crate) fn is_store_corruption(err: &StoreError) -> bool {
    match err {
        StoreError::Corrupt(_) => true,
        StoreError::Io(io_err) => matches!(
            io_err.kind(),
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
        ),
        _ => false,
    }
}

fn dir_has_unexpected_files(path: &Path, snap_name: &str) -> bool {
    let Ok(rd) = fs::read_dir(path) else {
        return false;
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if s != NODEDB_LOCK_FILE && s != snap_name && s != format!("{snap_name}.tmp") {
            return true;
        }
    }
    false
}

/// Reads the snapshot in the locked directory `path`, and reports whether that has to be written:
/// there is none yet, or it is outdated.
fn load_snapshot(path: &Path) -> Result<(StoredEntries, bool), StoreError> {
    match AtomicSnapFile::load(&path.join(NODEDB_SNAP_FILE)) {
        Ok((NODEDB_SNAP_VERSION, payload)) => decode_entries(&payload),
        Ok((version, _)) => Err(StoreError::Corrupt(format!(
            "unsupported nodedb snapshot version {version}"
        ))),
        Err(StoreError::NotFound) if dir_has_unexpected_files(path, NODEDB_SNAP_FILE) => {
            Err(StoreError::Corrupt(
                "legacy or corrupt non-snapshot files present in nodedb dir".into(),
            ))
        }
        Err(StoreError::NotFound) => Ok((StoredEntries::new(), true)),
        Err(err) => Err(err),
    }
}

/// Locks the directory `path` and loads its snapshot. A corrupt store is moved aside and replaced
/// by an empty one.
fn open_snapshot(path: &Path) -> Result<(StoredEntries, bool, Snapshot), P2pError> {
    let warn = |backup: &Path, err: &dyn fmt::Display| {
        zwarn!(
            target: targets::P2P,
            path = %path.display(),
            backup = %backup.display(),
            err = %err,
            "corrupt node database detected; moved aside and recreating fresh"
        );
    };
    let stray = || path.exists() && !path.is_dir();
    if stray() {
        match move_file_aside(path) {
            Ok(backup) => warn(&backup, &"not a directory"),
            Err(err) if stray() => return Err(err.into()),
            Err(_) => {}
        }
    }
    // Locked first, so that a store in use is never taken for a corrupt one.
    let lock = DirLock::acquire(path, NODEDB_LOCK_FILE)
        .map_err(|e| P2pError::other(format!("node database locked or unavailable: {e}")))?;
    let (stored, outdated) = match load_snapshot(path) {
        Err(err) if is_store_corruption(&err) => {
            match move_contents_aside(path) {
                Ok(backup) => warn(&backup, &err),
                Err(cause) => {
                    zwarn!(
                        target: targets::P2P,
                        path = %path.display(),
                        err = %err,
                        quarantine_err = %cause,
                        "failed to quarantine corrupt node database"
                    );
                    return Err(P2pError::Store(err));
                }
            }
            (StoredEntries::new(), true)
        }
        loaded => loaded?,
    };
    let snapshot = Snapshot {
        path: path.join(NODEDB_SNAP_FILE),
        lock: Mutex::new(Some(lock)),
    };
    Ok((stored, outdated, snapshot))
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;
    use std::sync::atomic::AtomicBool;

    use zenon_common::fs_lock::ScratchDir;
    use zenon_common::rand::WyRand;

    use super::*;
    use crate::config::generate_key;
    use crate::discover::clock::TestClock;
    use crate::discover::node::privkey_id;

    const DAY: Duration = NODE_DB_NODE_EXPIRATION;
    const SECOND: Duration = Duration::from_secs(1);

    fn random_id() -> NodeId {
        privkey_id(&generate_key())
    }

    fn random_ids(n: usize) -> Vec<NodeId> {
        (0..n).map(|_| random_id()).collect()
    }

    /// A distinct identity for `i` that is not a curve point (Go `seqNodeID`).
    fn seq_id(i: u64) -> NodeId {
        let mut id = [0; 64];
        id[..8].copy_from_slice(&(i + 1).to_be_bytes());
        id[63] = 0xa5;
        NodeId(id)
    }

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        Ipv4Addr::new(a, b, c, d).into()
    }

    const fn limits(max_nodes: usize, max_nodes_per_ip: usize) -> NodeDbLimits {
        NodeDbLimits {
            max_nodes,
            max_nodes_per_ip,
        }
    }

    /// A store in memory with its clock.
    struct TestDb {
        db: NodeDb,
        clock: Arc<TestClock>,
    }

    impl std::ops::Deref for TestDb {
        type Target = NodeDb;

        fn deref(&self) -> &NodeDb {
            &self.db
        }
    }

    impl NodeDb {
        /// Records a bond that proves only the IP, as builds without `:bondport` did
        /// (Go `RecordBond`).
        pub(crate) fn ip_bond(&self, id: NodeId, ip: IpAddr, udp: u16) {
            let now = unix_secs(self.clock.wall());
            let mut st = self.state.lock();
            st.last_generation += 1;
            let generation = st.last_generation;
            st.write(id, true, |e| {
                e.node = Some(Node::new(id, ip, udp, udp));
                (e.last_ping, e.last_pong, e.find_fails) = (now, now, 0);
                (e.bond_ip, e.bond_port) = (Some(ip), 0);
                e.generation = generation;
            })
            .unwrap();
        }
    }

    impl TestDb {
        fn new(max_nodes: usize, per_ip: usize) -> Self {
            Self::protecting(max_nodes, per_ip, &[])
        }

        fn protecting(max_nodes: usize, per_ip: usize, protected: &[NodeId]) -> Self {
            let clock = TestClock::new();
            let limits = limits(max_nodes, per_ip);
            let db = NodeDb::open("", Arc::clone(&clock) as _, limits, protected).unwrap();
            Self { db, clock }
        }

        fn now(&self) -> SystemTime {
            self.clock.wall()
        }

        /// Records a port-verified bond with a peer-signed TCP port (Go `mustCommitBond`).
        fn bond(&self, id: NodeId, ip: IpAddr, udp: u16) -> u64 {
            let now = self.now();
            let node = Node::new(id, ip, udp, udp);
            let (stored, generation) = self.commit_bond(&node, true, Some(now), now).unwrap();
            assert_eq!(stored, node);
            assert!(generation > 0);
            generation
        }

        /// Stores an endpoint record without a bond, whatever is stored (Go `UpdateNode`).
        fn put(&self, id: NodeId, ip: IpAddr) -> Result<(), DiscoverError> {
            let node = Node::new(id, ip, 1, 1);
            self.update_node_if_unbonded(&node, Duration::ZERO)
                .map(|stored| assert!(stored))
        }

        fn has(&self, id: NodeId) -> bool {
            self.state.lock().entries.contains_key(&id)
        }

        fn has_generation(&self, id: NodeId) -> bool {
            self.bond_generation(id) > 0
        }

        fn count_on(&self, ip: IpAddr) -> usize {
            let st = self.state.lock();
            let on_ip = |e: &&Entry| e.accounting_ip() == Some(ip);
            st.entries.values().filter(on_ip).count()
        }

        fn delete(&self, id: NodeId) {
            self.state.lock().remove(id);
        }

        fn expire(&self) -> usize {
            self.expire_nodes(DAY, &HashSet::new())
        }

        fn check(&self) {
            check_invariants(&self.db);
        }
    }

    /// Every limit holds, the eviction sets mirror the entries, and the snapshot reads back as
    /// the same store (Go `checkNodeDBInvariants` and `checkBondGens`).
    fn check_invariants(db: &NodeDb) {
        let st = db.state.lock();
        assert!(st.entries.len() <= st.limits.max_nodes);
        let (mut hosts, mut groups) = (0, 0);
        for (id, e) in &st.entries {
            let age = e.age(*id);
            assert_eq!(e.protected, st.protected.contains(id));
            if !e.protected {
                groups += 1;
                assert!(st.by_group[&e.group].contains(&age));
            }
            if e.capped {
                hosts += 1;
                assert!(!e.protected && st.by_host[&e.host].contains(&age));
            }
            assert!(e.generation <= st.last_generation);
        }
        assert_eq!(st.by_host.values().map(BTreeSet::len).sum::<usize>(), hosts);
        assert_eq!(
            st.by_group.values().map(BTreeSet::len).sum::<usize>(),
            groups
        );
        for set in st.by_host.values() {
            assert!(set.len() <= st.limits.max_nodes_per_ip);
        }
        let (read, outdated) = decode_entries(&st.encode()).unwrap();
        assert!(read.keys().eq(st.entries.keys()) && !outdated);
    }

    /// Writes a snapshot of raw key/value pairs.
    fn write_snapshot(dir: &Path, pairs: &[(Vec<u8>, Vec<u8>)]) {
        let mut out = (pairs.len() as u32).to_le_bytes().to_vec();
        for part in pairs.iter().flat_map(|(k, v)| [k, v]) {
            out.extend_from_slice(&(part.len() as u32).to_le_bytes());
            out.extend_from_slice(part);
        }
        fs::create_dir_all(dir).unwrap();
        AtomicSnapFile::save(&dir.join(NODEDB_SNAP_FILE), NODEDB_SNAP_VERSION, &out).unwrap();
    }

    fn version_pair(version: i64) -> (Vec<u8>, Vec<u8>) {
        (NODE_DB_VERSION_KEY.to_vec(), encode_signed_varint(version))
    }

    /// One identity as a build before the bounds left it (Go `writeLegacyRecord`).
    fn legacy_record(id: NodeId, ip: IpAddr, at: i64) -> Vec<(Vec<u8>, Vec<u8>)> {
        vec![
            (
                make_key(id, DISCOVER),
                Node::new(id, ip, 35995, 35995).rlp_to_vec(),
            ),
            (make_key(id, LAST_PING), encode_signed_varint(at)),
            (make_key(id, LAST_PONG), encode_signed_varint(at)),
            (make_key(id, FIND_FAILS), encode_signed_varint(0)),
            (make_key(id, BOND_IP), ip_to_bytes(ip)),
        ]
    }

    fn open_at(dir: &Path, clock: &Arc<TestClock>, limits: NodeDbLimits) -> NodeDb {
        let clock = Arc::clone(clock) as _;
        NodeDb::open(dir.to_str().unwrap(), clock, limits, &[]).unwrap()
    }

    fn quarantined(dir: &Path) -> usize {
        fs::read_dir(dir)
            .unwrap()
            .filter(|e| {
                let name = e.as_ref().unwrap().file_name();
                name.to_string_lossy().contains(".corrupt-")
            })
            .count()
    }

    #[test]
    fn signed_varint_roundtrip() {
        for v in [
            0i64,
            1,
            -1,
            4,
            63,
            64,
            -64,
            127,
            128,
            1_700_000_000,
            i64::MAX,
            i64::MIN,
        ] {
            let enc = encode_signed_varint(v);
            assert_eq!(decode_signed_varint(&enc), Some(v), "v={v}");
        }
        // Go binary.PutVarint(4) == [0x08]
        assert_eq!(encode_signed_varint(4), vec![0x08]);
    }

    /// Port of Go `TestNodeDBPerIPCapStopsSingleIPChurn`.
    #[test]
    fn per_ip_cap_stops_single_ip_churn() {
        const PER_IP: usize = 4;
        let db = TestDb::new(64, PER_IP);
        // Honest peers share the attacker's /24 but not its address.
        let honest = random_ids(10);
        let honest_ip = |i: usize| v4(203, 0, 113, 10 + i as u8);
        for (i, id) in honest.iter().enumerate() {
            db.bond(*id, honest_ip(i), 35995);
        }
        db.clock.advance(SECOND);

        let attacker = v4(203, 0, 113, 66);
        let churn = random_ids(400);
        for (i, id) in churn.iter().enumerate() {
            db.bond(*id, attacker, 35995);
            assert!(db.count_on(attacker) <= PER_IP);
            if i % 50 == 0 {
                db.clock.advance(SECOND);
            }
        }
        // The least recently active went first.
        let newest = &churn[churn.len() - PER_IP..];
        assert!(newest.iter().all(|id| db.has(*id)));
        assert_eq!(db.count_on(attacker), PER_IP);
        for (i, id) in honest.iter().enumerate() {
            assert!(db.has_bond_with_endpoint(*id, honest_ip(i), 35995, DAY));
        }
        assert_eq!(db.len(), honest.len() + PER_IP);

        // An IPv6 host rotating addresses inside its /64 is one host; the next /64 is another.
        let v6 = |s: String| s.parse::<IpAddr>().unwrap();
        let rotating = random_ids(20);
        for (i, id) in rotating.iter().enumerate() {
            db.bond(*id, v6(format!("2001:db8:1:2::{:x}", i + 1)), 35995);
        }
        let neighbour = random_id();
        db.bond(neighbour, v6("2001:db8:1:3::1".into()), 35995);
        assert_eq!(rotating.iter().filter(|id| db.has(**id)).count(), PER_IP);
        assert!(db.has(neighbour));
        db.check();
    }

    /// Port of Go `TestNodeDBPerIPCapExemptsLoopbackAndPrivate` with the other exempt ranges: a
    /// devnet on one host or a LAN keeps every identity.
    #[test]
    fn per_ip_cap_exempts_local_addresses() {
        let exempt = [
            "127.0.0.1",
            "10.0.0.5",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.1.1",
            "224.0.0.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "ff02::1",
        ];
        let capped = [
            "8.8.8.8",
            "100.64.0.1",
            "172.32.0.1",
            "224.0.1.1",
            "192.0.2.1",
            "2001:db8::1",
            "ff05::1",
        ];
        let db = TestDb::new(256, 4);
        let hosts = exempt.map(|ip| (ip, 20)).into_iter();
        for (ip, kept) in hosts.chain(capped.map(|ip| (ip, 4))) {
            let ip = ip.parse().unwrap();
            for id in random_ids(20) {
                db.bond(id, ip, 35995);
            }
            assert_eq!(db.count_on(ip), kept, "{ip}");
        }
        db.check();
    }

    /// Port of Go `TestNodeDBGlobalCapEvictsLargestOriginLRU`, first case.
    #[test]
    fn global_cap_makes_a_flood_evict_itself() {
        const MAX: usize = 16;
        let db = TestDb::new(MAX, 16);
        let honest = random_ids(8);
        let honest_ip = |i: usize| v4(11 + i as u8, 20 + i as u8, 0, 1);
        for (i, id) in honest.iter().enumerate() {
            db.bond(*id, honest_ip(i), 35995);
        }
        // Distinct addresses, so the per-IP limit never applies, inside one /16.
        let flood = random_ids(300);
        for (i, id) in flood.iter().enumerate() {
            if i % 25 == 0 {
                db.clock.advance(SECOND);
            }
            db.bond(*id, v4(45, 33, (i / 250) as u8, (i % 250 + 1) as u8), 35995);
            assert!(db.len() <= MAX);
        }
        assert_eq!(db.len(), MAX);
        for (i, id) in honest.iter().enumerate() {
            assert!(db.has_bond_with_endpoint(*id, honest_ip(i), 35995, DAY));
        }
        let newest = &flood[flood.len() - (MAX - honest.len())..];
        assert!(newest.iter().all(|id| db.has(*id)));
        db.check();
    }

    /// Port of Go `TestNodeDBGlobalCapEvictsLargestOriginLRU`, second case.
    #[test]
    fn global_cap_evicts_least_recently_active_of_equal_origins() {
        let db = TestDb::new(4, 16);
        let ids = random_ids(5);
        let ip = |i: usize| v4(60 + i as u8, 1, 1, 1);
        // All bond within the same second, so the write order breaks the tie.
        for (i, id) in ids[..4].iter().enumerate() {
            db.bond(*id, ip(i), 35995);
        }
        let generation = db.bond_generation(ids[1]);
        db.clock.advance(SECOND);
        assert!(db.update_last_ping(ids[0], db.now()));
        // A FINDNODE failure is not activity and does not rescue ids[1].
        db.record_find_fail(&Node::new(ids[1], ip(1), 35995, 35995), generation);
        db.bond(ids[4], ip(4), 35995);
        let kept: Vec<bool> = ids.iter().map(|id| db.has(*id)).collect();
        assert_eq!(kept, [true, false, true, true, true]);
        assert!(db.node(ids[1]).is_none());
        db.check();
    }

    /// The newcomer counts in its own group, so it cannot push out a group of equal size, and an
    /// identity that moves to a full address is charged there.
    #[test]
    fn newcomers_and_movers_are_charged_where_they_arrive() {
        let db = TestDb::new(4, 2);
        let ids = random_ids(5);
        let ips = [
            v4(60, 1, 1, 1),
            v4(60, 1, 2, 1),
            v4(61, 1, 1, 1),
            v4(61, 1, 2, 1),
        ];
        let kept = || -> Vec<bool> { ids.iter().map(|id| db.has(*id)).collect() };
        for (id, ip) in ids.iter().zip(ips) {
            db.bond(*id, ip, 35995);
            db.clock.advance(SECOND);
        }
        db.bond(ids[4], v4(61, 1, 3, 1), 35995);
        assert_eq!(kept(), [true, true, false, true, true]);

        db.bond(ids[1], ips[0], 35995);
        assert_eq!(kept(), [true, true, false, true, true]);
        db.bond(ids[3], ips[0], 35995);
        assert_eq!(kept(), [false, true, false, true, true]);
        db.check();
    }

    /// Port of Go `TestNodeDBSeedsProtectedFromCapacityEviction` and the "full of protected
    /// seeds" case of `TestNodeDBCommitBondRespectsCapacityBounds`.
    #[test]
    fn seeds_are_protected_from_capacity_eviction() {
        let seeds = random_ids(2);
        let seed_ip = v4(198, 51, 100, 1);
        let db = TestDb::protecting(4, 1, &seeds);
        for id in &seeds {
            db.put(*id, seed_ip).unwrap();
        }
        for (i, id) in random_ids(50).into_iter().enumerate() {
            db.clock.advance(SECOND);
            db.bond(id, v4(70 + i as u8, 9, 9, 9), 35995);
        }
        assert!(seeds.iter().all(|id| db.node(*id).is_some()));
        assert_eq!(db.len(), 4);
        db.check();

        // Capacity held by seeds alone: a new identity is refused and nothing changes.
        let full = TestDb::protecting(2, 16, &seeds);
        for id in &seeds {
            full.put(*id, seed_ip).unwrap();
        }
        let extra = random_id();
        let at = Node::new(extra, v4(8, 8, 4, 4), 1, 1);
        assert_eq!(full.put(extra, at.ip), Err(DiscoverError::NodeDbFull));
        assert_eq!(
            full.commit_bond(&at, true, None, full.now()),
            Err(DiscoverError::NodeDbFull)
        );
        assert!(!full.has(extra) && full.len() == 2);
        assert_eq!(full.state.lock().last_generation, 0);
        // A seed is an existing identity and still bonds.
        full.bond(seeds[0], seed_ip, 35995);
        full.check();
    }

    /// Port of Go `TestNodeDBLoadsLegacyDBAndBoundsPersistAcrossReopen`.
    #[test]
    fn unbounded_store_is_trimmed_at_open_and_stays_bounded() {
        const PER_IP: usize = 4;
        let scratch = ScratchDir::new("p2p_nodedb_bounds").unwrap();
        let dir = scratch.path().join("nodedb");
        let clock = TestClock::new();
        let base = unix_secs(clock.wall());

        let mut pairs = vec![version_pair(NODE_DB_VERSION)];
        let honest = random_ids(10);
        let honest_ip = |i: usize| v4(31 + i as u8, 40 + i as u8, 1, 1);
        for (i, id) in honest.iter().enumerate() {
            pairs.extend(legacy_record(*id, honest_ip(i), base - 100));
        }
        let attacker = v4(203, 0, 113, 66);
        let churn = random_ids(60);
        for (i, id) in churn.iter().enumerate() {
            pairs.extend(legacy_record(*id, attacker, base - 1000 + i as i64));
        }
        let orphan = random_id();
        pairs.push((make_key(orphan, LAST_PING), encode_signed_varint(base - 10)));
        pairs.push((b"n:not-a-node-key".to_vec(), vec![1]));
        write_snapshot(&dir, &pairs);

        let db = open_at(&dir, &clock, limits(32, PER_IP));
        let want = honest.len() + PER_IP + 1;
        assert_eq!(db.len(), want);
        for (i, id) in honest.iter().enumerate() {
            // The bond of a build without ":bondport" vouches for the IP only.
            assert!(db.has_bond_with_ip(*id, honest_ip(i), DAY));
            assert!(db.bonded_node(*id, DAY).is_none());
        }
        let kept = |id: &NodeId| db.state.lock().entries.contains_key(id);
        for (i, id) in churn.iter().enumerate() {
            assert_eq!(kept(id), i >= churn.len() - PER_IP, "churn[{i}]");
        }
        assert!(kept(&orphan));
        check_invariants(&db);
        let ids: Vec<NodeId> = db.state.lock().entries.keys().copied().collect();
        drop(db);

        // Reopening with the default limits trims nothing further and still enforces them.
        let db = TestDb {
            db: open_at(&dir, &clock, NodeDbLimits::default()),
            clock: Arc::clone(&clock),
        };
        assert!(db.state.lock().entries.keys().eq(ids.iter()));
        for id in random_ids(30) {
            db.bond(id, attacker, 35995);
        }
        assert_eq!(db.count_on(attacker), MAX_NODES_PER_IP);
        db.check();
        drop(db);

        // A smaller global limit keeps origin diversity.
        let db = open_at(&dir, &clock, limits(6, PER_IP));
        assert_eq!(db.len(), 6);
        assert!(db.state.lock().by_group.values().all(|set| set.len() == 1));
        check_invariants(&db);
    }

    /// Port of Go `TestNodeDBLoadTrimsOversizedLegacyDB`.
    #[test]
    fn oversized_store_is_trimmed_while_loading() {
        let scratch = ScratchDir::new("p2p_nodedb_oversized").unwrap();
        let clock = TestClock::new();
        let base = unix_secs(clock.wall());
        let mut pairs = vec![version_pair(NODE_DB_VERSION)];
        // 600 stale records over 30 /16s and 10 recent peers, each in its own /16.
        for (i, id) in random_ids(600).into_iter().enumerate() {
            let ip = v4(100, (i % 30) as u8, (i / 30) as u8, 1);
            pairs.extend(legacy_record(id, ip, base - 5000 + i as i64));
        }
        let honest = random_ids(10);
        for (i, id) in honest.iter().enumerate() {
            pairs.extend(legacy_record(*id, v4(150 + i as u8, 1, 1, 1), base - 10));
        }
        write_snapshot(scratch.path(), &pairs);
        let db = open_at(scratch.path(), &clock, limits(16, 16));
        assert_eq!(db.len(), 16);
        assert!(honest.iter().all(|id| db.node(*id).is_some()));
        check_invariants(&db);
    }

    /// Port of Go `TestNodeDBSeedsProtectedAtOpenSurviveTrim`.
    #[test]
    fn seeds_protected_at_open_survive_the_trim() {
        let scratch = ScratchDir::new("p2p_nodedb_seeds").unwrap();
        let path = scratch.path().to_str().unwrap();
        let clock = TestClock::new();
        let (seed, other) = (random_id(), random_id());
        let ip = v4(198, 51, 100, 9);
        let open = |protected: &[NodeId]| TestDb {
            db: NodeDb::open(path, Arc::clone(&clock) as _, limits(8, 1), protected).unwrap(),
            clock: Arc::clone(&clock),
        };
        let db = open(&[seed]);
        db.bond(seed, ip, 35995);
        clock.advance(Duration::from_secs(60));
        db.bond(other, ip, 35995);
        assert!(db.has(seed) && db.has(other));
        drop(db);

        let db = open(&[seed]);
        assert!(db.has_bond_with_endpoint(seed, ip, 35995, DAY));
        assert!(db.has(other) && db.len() == 2);
        db.check();
        drop(db);

        // An identity that is no seed any more is trimmed like any other.
        let db = open(&[]);
        assert!(!db.has(seed) && db.has(other));
        db.check();
    }

    /// Port of Go `TestNodeDBUnspecifiedIPsUseCappedUnknownBucket`.
    #[test]
    fn unspecified_ips_share_one_capped_host() {
        const PER_IP: usize = 3;
        let (any4, any6) = (v4(0, 0, 0, 0), "::".parse().unwrap());
        for ips in [&[any4][..], &[any6], &[any4, any6]] {
            let db = TestDb::new(64, PER_IP);
            for (i, id) in random_ids(12).into_iter().enumerate() {
                db.bond(id, ips[i % ips.len()], 35995);
                db.clock.advance(SECOND);
            }
            for (i, id) in random_ids(4).into_iter().enumerate() {
                db.put(id, ips[i % ips.len()]).unwrap();
                db.clock.advance(SECOND);
            }
            assert_eq!(db.len(), PER_IP);
            assert_eq!(db.state.lock().by_host[&HostKey::Unknown].len(), PER_IP);
            assert_eq!(
                db.state.lock().by_group[&OriginGroup::Unknown].len(),
                PER_IP
            );
            db.check();
            for id in random_ids(2 * PER_IP) {
                db.bond(id, v4(127, 0, 0, 1), 35995);
            }
            assert_eq!(db.len(), 3 * PER_IP);
            db.check();
        }
    }

    /// Port of Go `TestNodeDBCommitBondRespectsCapacityBounds`, cases "per-IP limit" and
    /// "unverified records are bounded too": generations go with the identities they belong to.
    #[test]
    fn bond_writes_respect_the_per_ip_limit() {
        const PER_IP: usize = 4;
        let db = TestDb::new(64, PER_IP);
        let honest = random_ids(3);
        let honest_ip = |i: usize| v4(198, 51, 100 + i as u8, 9);
        let generations: Vec<u64> = honest
            .iter()
            .enumerate()
            .map(|(i, id)| db.bond(*id, honest_ip(i), 30303))
            .collect();
        let flood = random_ids(5 * PER_IP);
        for (i, id) in flood.iter().enumerate() {
            db.clock.advance(SECOND);
            db.bond(*id, v4(203, 0, 113, 7), 40000 + i as u16);
        }
        assert_eq!(db.len(), honest.len() + PER_IP);
        for (i, id) in flood.iter().enumerate() {
            let kept = i >= flood.len() - PER_IP;
            assert_eq!(db.bonded_node(*id, DAY).is_some(), kept);
            assert_eq!((db.has(*id), db.has_generation(*id)), (kept, kept));
        }
        for (i, id) in honest.iter().enumerate() {
            assert!(db.bond_current(*id, honest_ip(i), 30303, generations[i]));
        }

        let unverified = v4(203, 0, 113, 8);
        for id in random_ids(4 * PER_IP) {
            db.put(id, unverified).unwrap();
        }
        assert_eq!(db.count_on(unverified), PER_IP);
        // An unverified record never changes a bonded one.
        let before = db.len();
        let claim = Node::new(honest[0], honest_ip(0), 30999, 30999);
        assert_eq!(db.update_node_if_unbonded(&claim, DAY), Ok(false));
        assert!(db.bond_current(honest[0], honest_ip(0), 30303, generations[0]));
        assert_eq!(db.len(), before);
        db.check();
    }

    /// Port of Go `TestNodeDBBondGenerationsBoundedUnderChurn`.
    #[test]
    fn store_stays_bounded_under_churn() {
        const MAX: usize = 32;
        let db = TestDb::new(MAX, 4);
        for i in 0..3000u64 {
            // 48 public IPs in 4 origin groups: both limits evict.
            let ip = v4(60 + (i % 4) as u8, 7, (i % 12) as u8, 1);
            if i % 3 == 0 {
                db.bond(seq_id(i), ip, 30303);
            } else {
                db.ip_bond(seq_id(i), ip, 30303);
            }
            if i % 64 == 0 {
                db.clock.advance(SECOND);
                db.check();
            }
        }
        assert_eq!(db.len(), MAX);
        db.check();
        db.clock.advance(DAY + Duration::from_secs(3600));
        assert_eq!(db.expire(), MAX);
        assert!(db.is_empty());
        db.check();
    }

    /// Port of Go `TestNodeDBStaleBondWritesDoNotRecreateEvictedNode` and
    /// `TestNodeDBLateUpdatesDoNotRecreateEvictedNodes`.
    #[test]
    fn late_writes_do_not_recreate_an_evicted_identity() {
        let db = TestDb::new(16, 1);
        // An orphan record of x would evict this one from the unknown-IP bucket.
        let unknown = random_id();
        db.put(unknown, v4(0, 0, 0, 0)).unwrap();
        let ip = v4(203, 0, 113, 7);
        let x = Node::new(random_id(), ip, 30001, 30001);
        let y = Node::new(random_id(), ip, 30002, 30002);
        let bond = |n: &Node| {
            db.clock.advance(SECOND);
            // Not peer-confirmed, so there is a TCP port left to confirm.
            let now = db.now();
            db.commit_bond(n, false, Some(now), now).unwrap().1
        };
        let peer_tcp = |n: &Node| db.state.lock().entries[&n.id].peer_tcp;
        let gx = bond(&x);
        let gy = bond(&y);
        assert!(!db.has(x.id) && !db.has_generation(x.id));

        assert!(!db.bond_current(x.id, ip, x.udp, gx));
        assert!(!db.update_last_ping(x.id, db.now()));
        // Generation 0 is what a caller holds for a bond loaded from disk.
        for generation in [gx, 0] {
            db.record_find_fail(&x, generation);
            db.confirm_peer_tcp(&x, generation, x.tcp);
        }
        assert!(!db.has(x.id) && db.has(unknown));
        assert!(db.bond_current(y.id, ip, y.udp, gy));
        db.check();

        db.confirm_peer_tcp(&y, gy, y.tcp);
        assert_eq!(peer_tcp(&y), y.tcp);
        db.record_find_fail(&y, gy);
        assert_eq!(db.find_fails(y.id), 1);

        // x bonds again at the same endpoint; writes at the old generation do not reach it.
        let gx2 = bond(&x);
        assert!(gx2 > gy && !db.has(y.id));
        assert!(!db.bond_current(x.id, ip, x.udp, gx));
        db.record_find_fail(&x, gx);
        assert_eq!(db.find_fails(x.id), 0);
        db.confirm_peer_tcp(&x, gx, x.tcp);
        assert_eq!(peer_tcp(&x), 0);
        db.confirm_peer_tcp(&x, gx2, x.tcp);
        assert_eq!(peer_tcp(&x), x.tcp);
        db.check();
    }

    /// Port of Go `TestNodeDBIPOnlyBondWritesClearVerifiedPort`: a bond that proves only an IP
    /// vouches for no endpoint.
    #[test]
    fn ip_only_bond_vouches_for_no_endpoint() {
        let db = TestDb::new(16, 4);
        let (id, ip) = (random_id(), v4(203, 0, 113, 7));
        let generation = db.bond(id, ip, 30001);
        db.clock.advance(SECOND);
        db.ip_bond(id, ip, 30001);
        assert!(db.bonded_node(id, DAY).is_none());
        assert!(!db.has_bond_with_endpoint(id, ip, 30001, DAY));
        assert!(!db.bond_current(id, ip, 30001, generation));
        assert!(db.has_bond_with_ip(id, ip, DAY));
        assert!(!db.has_bond_with_ip(id, v4(203, 0, 113, 8), DAY));
        assert!(db.bond_generation(id) > generation);
        db.check();
    }

    #[test]
    fn bond_ages_and_failures() {
        let db = TestDb::new(16, 4);
        let node = Node::new(random_id(), v4(203, 0, 113, 7), 30001, 30001);
        let generation = db.bond(node.id, node.ip, node.udp);
        // A bond lasts just under its maximum age and does not count before it was made.
        db.clock.advance(DAY - SECOND);
        assert!(db.bonded_node(node.id, DAY).is_some());
        db.clock.advance(SECOND);
        assert!(db.bonded_node(node.id, DAY).is_none());
        assert!(!db.has_bond_with_ip(node.id, node.ip, DAY));
        let future = db.now() + SECOND;
        db.commit_bond(&node, true, None, future).unwrap();
        assert!(db.bonded_node(node.id, DAY).is_none());

        // Five failures of the current bond remove the identity; a new bond resets them.
        db.record_find_fail(&node, generation);
        assert_eq!(db.find_fails(node.id), 0, "charged to a replaced bond");
        let generation = db.bond(node.id, node.ip, node.udp);
        for _ in 0..4 {
            db.record_find_fail(&node, generation);
        }
        assert_eq!(db.find_fails(node.id), 4);
        let generation = db.bond(node.id, node.ip, node.udp);
        for fails in 1..5 {
            db.record_find_fail(&node, generation);
            assert_eq!(db.find_fails(node.id), fails);
        }
        db.record_find_fail(&node, generation);
        assert!(!db.has(node.id));

        // Port 0 is no endpoint.
        let unusable = Node::new(node.id, node.ip, 0, 1);
        assert_eq!(
            db.commit_bond(&unusable, true, None, db.now()),
            Err(DiscoverError::InvalidBondEndpoint)
        );
        assert!(db.is_empty());
    }

    /// A TCP port the peer signed is not replaced by one that somebody else names.
    #[test]
    fn unconfirmed_tcp_port_never_replaces_a_signed_one() {
        let db = TestDb::new(16, 4);
        let (id, ip) = (random_id(), v4(203, 0, 113, 7));
        let commit = |tcp: u16, confirmed: bool| {
            let node = Node::new(id, ip, 30001, tcp);
            db.commit_bond(&node, confirmed, None, db.now())
                .unwrap()
                .0
                .tcp
        };
        assert_eq!(commit(0, false), 30001, "falls back to the UDP port");
        assert_eq!(commit(4000, false), 4000);
        assert_eq!(commit(5000, true), 5000);
        assert_eq!(commit(6000, false), 5000);
        assert_eq!(commit(7000, true), 7000);
    }

    /// Port of Go `TestDiscV4RefreshBond*` at the store: the answer to a liveness probe is older
    /// news than a bond made after the probe started.
    #[test]
    fn refresh_bond_yields_to_a_newer_bond() {
        let db = TestDb::new(16, 4);
        let old = Node::new(random_id(), v4(203, 0, 113, 7), 30001, 30001);
        let since = db.bond(old.id, old.ip, old.udp);
        let now = db.now();
        let (stored, generation) = db.refresh_bond(&old, since, now, now).unwrap().unwrap();
        assert_eq!(stored, old);
        assert!(generation > since);

        let moved = db.bond(old.id, old.ip, 30002);
        assert_eq!(db.refresh_bond(&old, generation, now, now), Ok(None));
        assert!(db.bond_current(old.id, old.ip, 30002, moved));

        // An identity that expired meanwhile is bonded again under the limits.
        db.delete(old.id);
        assert!(db.refresh_bond(&old, moved, now, now).unwrap().is_some());
        assert!(db.has_bond_with_endpoint(old.id, old.ip, old.udp, DAY));
        db.check();
    }

    /// The rules of Go `ExpireNodes`.
    #[test]
    fn expiry_rules() {
        let db = TestDb::new(16, 16);
        let ip = v4(203, 0, 113, 7);
        let ids = random_ids(7);
        let [bonded, seed, bonded_seed, unanswered, unknown, fresh, at_limit] = ids[..] else {
            unreachable!();
        };
        db.bond(at_limit, ip, 1);
        db.clock.advance(SECOND);
        // Everything but `fresh` and `at_limit` is made too old below.
        let old = db.now() - 2 * DAY;
        for id in [bonded, bonded_seed] {
            let node = Node::new(id, ip, 1, 1);
            db.commit_bond(&node, true, Some(db.now()), old).unwrap();
        }
        for id in [seed, unanswered, unknown] {
            db.put(id, ip).unwrap();
        }
        db.update_last_ping(seed, old);
        db.update_last_ping(unanswered, old);
        db.clock.advance(DAY - SECOND);
        db.bond(fresh, ip, 1);

        let seeds = HashSet::from([seed, bonded_seed]);
        assert_eq!(db.expire_nodes(DAY, &seeds), 3);
        let kept: Vec<bool> = ids.iter().map(|id| db.has(*id)).collect();
        // A seed is kept until it has bonded once; a record without any time never expires.
        assert_eq!(kept, [false, true, false, false, true, true, true]);
        db.clock.advance(SECOND);
        assert_eq!(db.expire_nodes(DAY, &seeds), 1);
        assert!(!db.has(at_limit));
        db.check();
    }

    /// The rules of Go `QuerySeeds`: identity order, answered within `max_age`, at most `n`.
    #[test]
    fn query_seeds_returns_recently_answering_nodes_in_order() {
        let db = TestDb::new(64, 64);
        let ip = v4(203, 0, 113, 7);
        let mut answered = random_ids(8);
        db.bond(random_id(), ip, 1);
        db.clock.advance(DAY + SECOND);
        for id in &answered {
            db.bond(*id, ip, 1);
        }
        db.put(random_id(), ip).unwrap();
        answered.sort_unstable();
        let query = |n| -> Vec<NodeId> { db.query_seeds(n, DAY).iter().map(|n| n.id).collect() };
        assert_eq!(query(3), answered[..3]);
        assert_eq!(query(3), answered[..3], "every query starts over");
        assert_eq!(query(100), answered);
        assert!(query(0).is_empty());
    }

    /// Port of Go `TestNodeDBConcurrentBoundedWritesAreConsistent` and
    /// `TestNodeDBBondWritesConcurrentStayBounded`.
    #[test]
    fn concurrent_writes_stay_bounded() {
        const MAX: usize = 32;
        let ids: Vec<NodeId> = (0..300).map(seq_id).collect();
        let db = TestDb::protecting(MAX, 3, &ids[..2]);
        let ips = [
            "203.0.113.1",
            "203.0.113.2",
            "203.0.7.3",
            "45.33.1.1",
            "45.33.2.2",
            "8.8.8.8",
            "127.0.0.1",
            "2001:db8::1",
            "2001:db8::2",
        ]
        .map(|ip| ip.parse::<IpAddr>().unwrap());
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let writers: Vec<_> = (0..8u64)
                .map(|seed| {
                    let (db, ids, ips) = (&db, &ids, &ips);
                    scope.spawn(move || {
                        let mut rng = WyRand::from_seed(seed + 1);
                        for _ in 0..400 {
                            let id = ids[rng.next_usize(ids.len())];
                            let ip = ips[rng.next_usize(ips.len())];
                            let node = Node::new(id, ip, 1, 1);
                            let now = db.now();
                            match rng.next_usize(7) {
                                0 | 1 => {
                                    let (bonded, generation) =
                                        db.commit_bond(&node, false, Some(now), now).unwrap();
                                    db.confirm_peer_tcp(&bonded, generation, bonded.tcp);
                                    db.record_find_fail(&bonded, generation);
                                }
                                2 => drop(db.update_node_if_unbonded(&node, DAY).unwrap()),
                                3 => drop(db.update_last_ping(id, now)),
                                4 => db.ip_bond(id, ip, 1),
                                5 => drop(db.refresh_bond(&node, 0, now, now).unwrap()),
                                _ => db.delete(id),
                            }
                        }
                    })
                })
                .collect();
            scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    db.clock.advance(Duration::from_secs(3600));
                    db.expire_nodes(DAY, &HashSet::from([ids[0]]));
                    assert!(db.len() <= MAX);
                    assert!(db.query_seeds(16, DAY).len() <= 16);
                    std::thread::yield_now();
                }
            });
            let done: Vec<_> = writers.into_iter().map(|w| w.join()).collect();
            stop.store(true, Ordering::Relaxed);
            assert!(done.iter().all(Result::is_ok));
        });
        db.check();
    }

    /// Port of the reset half of Go `TestNodeDBVersionMismatchResetIsAtomic`: the file is
    /// rewritten at once. A store without a version keeps its records and gets one
    /// (Go `ensureVersion`).
    #[test]
    fn another_schema_version_drops_every_record() {
        let scratch = ScratchDir::new("p2p_nodedb_ver").unwrap();
        let clock = TestClock::new();
        let now = unix_secs(clock.wall());
        let id = random_id();
        let record = legacy_record(id, v4(203, 0, 113, 9), now);
        let current = version_pair(NODE_DB_VERSION);
        for (version, kept) in [
            (Some(version_pair(3)), 0),
            (Some(version_pair(5)), 0),
            (Some((NODE_DB_VERSION_KEY.to_vec(), vec![0x80])), 0),
            (Some(current.clone()), 1),
            (None, 1),
        ] {
            let mut pairs = record.clone();
            pairs.extend(version.clone());
            write_snapshot(scratch.path(), &pairs);
            for _ in 0..2 {
                let db = open_at(scratch.path(), &clock, NodeDbLimits::default());
                assert_eq!(db.len(), kept, "version {version:?}");
                let (_, file) =
                    AtomicSnapFile::load(&scratch.path().join(NODEDB_SNAP_FILE)).unwrap();
                let mut stored = decode_pairs(&file).unwrap();
                assert_eq!(stored.pop(), Some((&current.0[..], &current.1[..])));
                assert_eq!(stored.is_empty(), kept == 0, "version {version:?}");
            }
        }
    }

    /// Go `decodeEnodeRLP`: an IP has 4 or 16 bytes. Packets are read more leniently.
    #[test]
    fn stored_records_need_an_ip() {
        let id = random_id();
        let record = |ip: &[u8]| {
            let mut raw = Node::new(id, v4(0, 0, 0, 0), 30303, 30304).rlp_to_vec();
            // List header, then the header and the 4 bytes of the IP.
            assert_eq!(raw[..2], [0xf8, raw.len() as u8 - 2]);
            assert_eq!(raw[2..7], [0x84, 0, 0, 0, 0]);
            raw.splice(3..7, ip.iter().copied());
            raw[2] = 0x80 + ip.len() as u8;
            raw[1] = raw.len() as u8 - 2;
            decode_node(&raw).map(|n| n.ip)
        };
        assert_eq!(record(&[8, 8, 4, 4]), Some(v4(8, 8, 4, 4)));
        assert_eq!(record(&[0; 16]), Some("::".parse().unwrap()));
        assert_eq!(record(&[0; 4]), Some(v4(0, 0, 0, 0)));
        for len in [0, 1, 3, 5, 15, 17] {
            assert_eq!(record(&vec![8; len]), None, "{len} bytes");
        }
    }

    /// Port of Go `canonicalNodeIP` in `HasBondWithEndpoint`, `HasBondWithIP` and `BondCurrent`: an
    /// IPv4-mapped address is its IPv4 address.
    #[test]
    fn bonds_are_found_under_the_ipv4_mapped_address() {
        let db = TestDb::new(8, 8);
        let id = random_id();
        let generation = db.bond(id, v4(8, 8, 8, 8), 30303);
        let holds = |ip: &str| {
            let ip = ip.parse().unwrap();
            [
                db.has_bond_with_endpoint(id, ip, 30303, DAY),
                db.has_bond_with_ip(id, ip, DAY),
                db.bond_current(id, ip, 30303, generation),
            ]
        };
        assert_eq!(holds("8.8.8.8"), [true; 3]);
        assert_eq!(holds("::ffff:8.8.8.8"), [true; 3]);
        assert_eq!(holds("::ffff:8.8.4.4"), [false; 3]);
        assert_eq!(holds("::8.8.8.8"), [false; 3]);
    }

    /// Snapshots of earlier zenon-rs builds name three fields `:discover:<field>`.
    #[test]
    fn earlier_field_names_are_read() {
        let scratch = ScratchDir::new("p2p_nodedb_names").unwrap();
        let clock = TestClock::new();
        let now = unix_secs(clock.wall());
        let node = Node::new(random_id(), v4(203, 0, 113, 9), 30303, 30304);
        let int = |field, v| (make_key(node.id, field), encode_signed_varint(v));
        write_snapshot(
            scratch.path(),
            &[
                version_pair(NODE_DB_VERSION),
                (make_key(node.id, DISCOVER), node.rlp_to_vec()),
                int(":discover:lastping", now - 2),
                int(":discover:lastpong", now - 1),
                int(":discover:findfail", 3),
            ],
        );
        let db = open_at(scratch.path(), &clock, NodeDbLimits::default());
        assert_eq!(db.query_seeds(1, DAY), std::slice::from_ref(&node));
        assert_eq!(db.find_fails(node.id), 3);
        // It never recorded which endpoint answered.
        assert!(db.bonded_node(node.id, DAY).is_none());
        assert!(!db.has_bond_with_ip(node.id, node.ip, DAY));
        assert_eq!(db.state.lock().entries[&node.id].last_ping, now - 2);
    }

    #[test]
    fn corrupt_store_is_moved_aside() {
        let scratch = ScratchDir::new("p2p_nodedb_corrupt").unwrap();
        let clock = TestClock::new();
        let dir = scratch.path().join("nodedb");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("version"), b"corrupt-garbage-not-snap").unwrap();

        let node = Node::new(random_id(), v4(10, 0, 0, 42), 30303, 30303);
        let db = open_at(&dir, &clock, NodeDbLimits::default());
        db.update_node_if_unbonded(&node, DAY).unwrap();
        drop(db);
        assert_eq!(quarantined(scratch.path()), 1);
        let kept = fs::read_dir(scratch.path()).unwrap().map(|e| e.unwrap());
        let kept = kept.map(|e| fs::read(e.path().join("version")).ok());
        let kept: Vec<_> = kept.flatten().collect();
        assert_eq!(kept, [b"corrupt-garbage-not-snap"]);
        let db = open_at(&dir, &clock, NodeDbLimits::default());
        assert_eq!(db.node(node.id), Some(node.clone()));
        drop(db);

        // Truncated pairs inside a valid snapshot file, and an unknown version of it.
        let truncated = [&2u32.to_le_bytes()[..], &[7, 0, 0, 0], b"versi"].concat();
        let snap = dir.join(NODEDB_SNAP_FILE);
        for (moved, version, encoded) in [
            (2, NODEDB_SNAP_VERSION, &truncated[..]),
            (3, NODEDB_SNAP_VERSION + 1, &[0; 4]),
        ] {
            AtomicSnapFile::save(&snap, version, encoded).unwrap();
            let db = open_at(&dir, &clock, NodeDbLimits::default());
            assert!(db.is_empty());
            assert_eq!(quarantined(scratch.path()), moved);
            assert!(snap.exists(), "no new store in its place");
        }

        // A file in place of the directory.
        fs::remove_dir_all(&dir).unwrap();
        fs::write(&dir, b"stray").unwrap();
        assert!(open_at(&dir, &clock, NodeDbLimits::default()).is_empty());
        assert_eq!(quarantined(scratch.path()), 4);
    }

    /// While a corrupt store is moved aside, nobody else gets hold of it: either we open the store
    /// or the other one locks its directory, never both.
    #[test]
    fn corrupt_store_is_not_let_go_while_it_is_moved() {
        let scratch = ScratchDir::new("p2p_nodedb_race").unwrap();
        for round in 0..100 {
            let dir = scratch.path().join(format!("nodedb-{round}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("version"), b"corrupt").unwrap();
            let opened = AtomicBool::new(false);
            let (ours, theirs) = std::thread::scope(|threads| {
                let theirs = threads.spawn(|| {
                    // Not before we have locked it.
                    while !dir.join(NODEDB_LOCK_FILE).exists() {
                        std::hint::spin_loop();
                    }
                    while !opened.load(Ordering::SeqCst) {
                        if let Ok(lock) = DirLock::acquire(&dir, NODEDB_LOCK_FILE) {
                            return Some(lock);
                        }
                    }
                    None
                });
                let ours = open_snapshot(&dir);
                opened.store(true, Ordering::SeqCst);
                (ours, theirs.join().unwrap())
            });
            assert_ne!(ours.is_ok(), theirs.is_some(), "round {round}");
        }
    }

    /// Of two that find a file in place of the store, one moves it aside and opens the store. The
    /// other does not move that store aside in turn.
    #[test]
    fn a_stray_file_is_moved_aside_once() {
        for round in 0..100 {
            let scratch = ScratchDir::new("p2p_nodedb_stray").unwrap();
            let path = scratch.path().join("nodedb");
            fs::write(&path, b"stray").unwrap();
            let start = std::sync::Barrier::new(2);
            let open = || {
                start.wait();
                open_snapshot(&path)
            };
            let opened = std::thread::scope(|threads| {
                let other = threads.spawn(open);
                [open(), other.join().unwrap()]
            });
            let winners = opened.iter().filter(|o| o.is_ok()).count();
            assert_eq!(winners, 1, "round {round}");
            assert_eq!(quarantined(scratch.path()), 1, "round {round}");
            assert!(path.join(NODEDB_LOCK_FILE).exists(), "round {round}");
        }
    }

    /// Otherwise every start would leave another empty directory.
    #[cfg(unix)]
    #[test]
    fn nothing_is_left_of_a_failed_move() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = ScratchDir::new("p2p_nodedb_stuck").unwrap();
        let dir = scratch.path().join("nodedb");
        fs::create_dir(&dir).unwrap();
        for file in [NODEDB_LOCK_FILE, "corrupt"] {
            fs::write(dir.join(file), b"").unwrap();
        }
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
        let opened = open_snapshot(&dir).is_ok();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        // Only root can move the file.
        assert_eq!(quarantined(scratch.path()), usize::from(opened));
        assert_eq!(dir.join("corrupt").exists(), !opened);
    }

    #[test]
    fn locked_store_is_neither_shared_nor_moved_aside() {
        let scratch = ScratchDir::new("p2p_nodedb_locked").unwrap();
        let dir = scratch.path().join("nodedb");
        let clock = TestClock::new();
        let node = Node::new(random_id(), v4(10, 0, 0, 77), 30303, 30303);
        let db = open_at(&dir, &clock, NodeDbLimits::default());
        db.update_node_if_unbonded(&node, DAY).unwrap();
        let second = NodeDb::open(
            dir.to_str().unwrap(),
            Arc::clone(&clock) as _,
            NodeDbLimits::default(),
            &[],
        );
        assert!(second.is_err());
        assert_eq!(quarantined(scratch.path()), 0);

        // Closing releases the lock, and the closed store refuses writes and stays off the file.
        db.close();
        let reopened = open_at(&dir, &clock, NodeDbLimits::default());
        assert_eq!(reopened.node(node.id), Some(node.clone()));
        assert_eq!(
            db.update_node_if_unbonded(&node, DAY),
            Err(DiscoverError::NodeDbClosed)
        );
        assert!(db.node(node.id).is_none());
        db.close();
        db.flush();
    }

    /// Writes reach the disk with the next flush, and a failed flush is made up for later
    /// (Go `TestNodeDBFailedCommitDuringBondIPMoveKeepsIndexAndDisk` has no smaller unit here:
    /// a snapshot always holds whole writes).
    #[test]
    fn flush_persists_and_retries() {
        let scratch = ScratchDir::new("p2p_nodedb_flush").unwrap();
        let dir = scratch.path().join("nodedb");
        let copy = scratch.path().join("copy");
        let clock = TestClock::new();
        let db = open_at(&dir, &clock, NodeDbLimits::default());
        let node = Node::new(random_id(), v4(203, 0, 113, 7), 30303, 30304);
        let now = clock.wall();
        let on_disk = || {
            let (_, payload) = AtomicSnapFile::load(&dir.join(NODEDB_SNAP_FILE)).unwrap();
            decode_entries(&payload).unwrap().0
        };
        db.commit_bond(&node, true, Some(now), now).unwrap();
        assert!(on_disk().is_empty());
        db.flush();
        let entry = &on_disk()[&node.id];
        assert_eq!(entry.node.as_ref(), Some(&node));
        assert!(entry.is_bonded_at(node.ip, node.udp));
        let sec = unix_secs(now);
        assert_eq!((entry.last_ping, entry.last_pong), (sec, sec));
        assert_eq!((entry.peer_tcp, entry.generation), (node.tcp, 0));

        // The directory disappears: the change stays pending until a flush succeeds.
        let moved = Node::new(node.id, node.ip, 30305, 30304);
        db.commit_bond(&moved, true, None, now).unwrap();
        fs::rename(&dir, &copy).unwrap();
        db.flush();
        fs::rename(&copy, &dir).unwrap();
        assert_eq!(on_disk()[&node.id].node.as_ref(), Some(&node));
        db.flush();
        assert_eq!(on_disk()[&node.id].node.as_ref(), Some(&moved));
    }
}
