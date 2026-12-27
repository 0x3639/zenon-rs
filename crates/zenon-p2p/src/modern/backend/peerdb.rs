//! Persistent Zenon-owned peer database for the P2P-A backend (`p2p/libp2p/peerdb.go`).
//!
//! Backed by [`zenon_store::AtomicSnapFile`] + [`zenon_common::fs_lock::DirLock`] with exact JSON
//! record schema, observed-origin diversity grouping, round-robin seed selection, and two-tier
//! (newcomer newest-first, then established largest-group oldest-lastSeen) over-cap eviction.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha3::{Digest as _, Sha3_256};

use zenon_common::crypto::fill_random_bytes;
use zenon_common::encoding::hex::encode_hex;
use zenon_common::fs_lock::DirLock;
use zenon_common::logs::targets;
use zenon_common::sync::{Mutex, MutexGuard};
use zenon_common::zwarn;
use zenon_store::{AtomicSnapFile, StoreError};

use super::bootstrap::AddrInfo;
use crate::discover::database::{is_store_corruption, quarantine_corrupt_path};
use crate::discover::node::normalize_ip;
use crate::ip_group::origin_ipv4;
use crate::modern::multiaddr::{base58_encode, Multiaddr, Protocol as MaProtocol};
use crate::modern::noise::ModernPeerId;
use crate::peer_error::P2pError;

pub const PEER_DB_VERSION: i32 = 1;
pub const PEER_DB_MAX_FAIL_COUNT: i32 = 16;
pub const PEER_DB_MAX_ADDRS_PER_PEER: usize = 8;
pub const PEER_DB_MAX_RECORDS: usize = 2000;
pub const PEER_DB_TENURE: Duration = Duration::from_secs(24 * 60 * 60);

pub const UNOBSERVED_GROUP: &str = "unobserved";
pub const RELAYED_ORIGIN: &str = "relayed";

const PEER_DB_SNAP_FILE: &str = "peerdb.snap";
const PEER_DB_SNAP_MAGIC: &[u8; 8] = b"ZNNPDB01";
const PEER_DB_LOCK_FILE: &str = "ZENON.LOCK";
const PEER_DB_FLUSH_INTERVAL: Duration = Duration::from_millis(250);

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Option::unwrap_or_default)
}

/// JSON-serialized record stored per peer key (`libp2p.peerDBRecord`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerDbRecord {
    #[serde(rename = "v", default)]
    pub version: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub addrs: Vec<String>,
    #[serde(rename = "lastSeen", default)]
    pub last_seen: i64,
    #[serde(rename = "failCount", default)]
    pub fail_count: i32,
    #[serde(rename = "firstSeen", default, skip_serializing_if = "is_zero_i64")]
    pub first_seen: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub origin: String,
}

type ClockFn = Arc<dyn Fn() -> SystemTime + Send + Sync>;

fn encode_peer_snap(map: &BTreeMap<Vec<u8>, Vec<u8>>) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(PEER_DB_SNAP_MAGIC);
    body.extend_from_slice(&(map.len() as u32).to_le_bytes());
    for (k, v) in map {
        body.extend_from_slice(&(k.len() as u32).to_le_bytes());
        body.extend_from_slice(k);
        body.extend_from_slice(&(v.len() as u32).to_le_bytes());
        body.extend_from_slice(v);
    }
    let checksum: [u8; 32] = Sha3_256::digest(&body).into();
    body.extend_from_slice(&checksum);
    body
}

fn decode_peer_snap(bytes: &[u8]) -> Result<BTreeMap<Vec<u8>, Vec<u8>>, StoreError> {
    if bytes.len() < PEER_DB_SNAP_MAGIC.len() + 4 + 32 {
        return Err(StoreError::Corrupt("peerdb snapshot truncated".into()));
    }
    let payload_end = bytes.len() - 32;
    let payload = &bytes[..payload_end];
    let want_sum = &bytes[payload_end..];
    let got_sum: [u8; 32] = Sha3_256::digest(payload).into();
    if got_sum.as_slice() != want_sum {
        return Err(StoreError::Corrupt(
            "peerdb snapshot checksum mismatch".into(),
        ));
    }
    if &payload[..8] != PEER_DB_SNAP_MAGIC {
        return Err(StoreError::Corrupt("peerdb snapshot invalid magic".into()));
    }
    let mut pos = 8usize;
    let count = u32::from_le_bytes(payload[pos..pos + 4].try_into().unwrap()) as usize;
    pos += 4;
    let mut map = BTreeMap::new();
    for _ in 0..count {
        if pos + 4 > payload.len() {
            return Err(StoreError::Corrupt(
                "peerdb snapshot truncated key len".into(),
            ));
        }
        let klen = u32::from_le_bytes(payload[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        if pos + klen + 4 > payload.len() {
            return Err(StoreError::Corrupt(
                "peerdb snapshot truncated key/val len".into(),
            ));
        }
        let k = payload[pos..pos + klen].to_vec();
        pos += klen;
        let vlen = u32::from_le_bytes(payload[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        if pos + vlen > payload.len() {
            return Err(StoreError::Corrupt("peerdb snapshot truncated val".into()));
        }
        let v = payload[pos..pos + vlen].to_vec();
        pos += vlen;
        map.insert(k, v);
    }
    if pos != payload.len() {
        return Err(StoreError::Corrupt("peerdb snapshot trailing bytes".into()));
    }
    Ok(map)
}

/// Decodes a stored record; `None` when it is not one of ours.
fn decode_record(data: &[u8]) -> Option<PeerDbRecord> {
    let mut rec: PeerDbRecord = serde_json::from_slice(data).ok()?;
    rec.fail_count = rec.fail_count.min(PEER_DB_MAX_FAIL_COUNT);
    (rec.version == PEER_DB_VERSION).then_some(rec)
}

/// What decides about the eviction of a record.
struct Kept {
    key: Vec<u8>,
    group: String,
    first_seen: i64,
    last_seen: i64,
}

/// Which of `kept` to evict next (`selectEvictionVictimLocked`): the newest record that is younger
/// than [`PEER_DB_TENURE`], so that a flood of new peers costs no established one its place. If
/// there is none, the one not seen for the longest time in the largest origin groups. Between equals
/// the text of the ids decides.
fn select_victim(kept: &[Kept], now: i64) -> Option<usize> {
    let tenure = PEER_DB_TENURE.as_secs() as i64;
    let by_text = |a: &Kept, b: &Kept| base58_encode(&a.key).cmp(&base58_encode(&b.key));
    let newest = kept
        .iter()
        .enumerate()
        .filter(|(_, k)| now.saturating_sub(k.first_seen) < tenure)
        .max_by(|(_, a), (_, b)| {
            let times = (a.first_seen, a.last_seen).cmp(&(b.first_seen, b.last_seen));
            times.then_with(|| by_text(a, b))
        });
    let mut groups: HashMap<&str, usize> = HashMap::new();
    if newest.is_none() {
        for k in kept {
            *groups.entry(&k.group).or_default() += 1;
        }
    }
    let largest = groups.values().max();
    let in_largest = |k: &Kept| groups.get(k.group.as_str()) == largest;
    let oldest = || {
        let members = kept.iter().enumerate().filter(|(_, k)| in_largest(k));
        members.min_by(|(_, a), (_, b)| {
            let times = (a.last_seen, a.first_seen).cmp(&(b.last_seen, b.first_seen));
            times.then_with(|| by_text(a, b))
        })
    };
    newest.or_else(oldest).map(|(i, _)| i)
}

struct PeerDbInner {
    map: BTreeMap<Vec<u8>, Vec<u8>>,
    snap_path: PathBuf,
    lock: Option<DirLock>,
    dirty: bool,
    last_flush: Option<Instant>,
    /// The group of the last seed that [`PeerDb::seeds`] returned.
    last_group: Option<String>,
    /// How many groups the first seeds skip.
    first_group: u64,
    now: ClockFn,
}

impl PeerDbInner {
    fn flush_now(&mut self) -> Result<(), StoreError> {
        if !self.dirty {
            return Ok(());
        }
        let encoded = encode_peer_snap(&self.map);
        AtomicSnapFile::save(&self.snap_path, PEER_DB_VERSION as u32, &encoded)?;
        self.dirty = false;
        self.last_flush = Some(Instant::now());
        Ok(())
    }

    fn maybe_flush(&mut self) {
        if !self.dirty {
            return;
        }
        let due = self
            .last_flush
            .is_none_or(|t| t.elapsed() >= PEER_DB_FLUSH_INTERVAL);
        if due {
            if let Err(err) = self.flush_now() {
                zwarn!(target: targets::P2P, reason = %err, "peer database write failed");
            }
        }
    }

    fn get_raw(&self, key: &[u8]) -> Option<PeerDbRecord> {
        decode_record(self.map.get(key)?)
    }

    /// Marks a known peer as seen now. A connection whose origin is not known keeps the stored one.
    fn touch(&self, rec: &mut PeerDbRecord, origin: Option<&Multiaddr>) {
        rec.last_seen = system_time_to_unix((self.now)());
        let origin = observed_origin(origin);
        if !origin.is_empty() {
            rec.origin = origin;
        }
    }

    /// Removes what is not a record of ours, and then evicts until `limit` records are left. The
    /// caller writes that, together with what it needed the room for.
    fn shrink(&mut self, limit: usize) {
        let before = self.map.len();
        let mut kept = Vec::with_capacity(before);
        self.map.retain(|key, data| {
            let rec = decode_record(data);
            if let Some(rec) = &rec {
                kept.push(Kept {
                    key: key.clone(),
                    group: record_group(rec),
                    first_seen: rec.first_seen,
                    last_seen: rec.last_seen,
                });
            }
            rec.is_some()
        });
        let now = system_time_to_unix((self.now)());
        while kept.len() > limit {
            let Some(victim) = select_victim(&kept, now) else {
                break;
            };
            self.map.remove(&kept.swap_remove(victim).key);
        }
        self.dirty |= self.map.len() < before;
    }

    fn put_raw(&mut self, key: &[u8], rec: &PeerDbRecord) {
        let Ok(data) = serde_json::to_vec(rec) else {
            return;
        };
        self.map.insert(key.to_vec(), data);
        self.dirty = true;
        self.maybe_flush();
    }
}

/// Reads the snapshot in the locked directory `path`. Without one the database is empty, whatever
/// else the directory holds.
fn load_snapshot(path: &Path) -> Result<BTreeMap<Vec<u8>, Vec<u8>>, StoreError> {
    match AtomicSnapFile::load(&path.join(PEER_DB_SNAP_FILE)) {
        Ok((version, payload)) if version == PEER_DB_VERSION as u32 => decode_peer_snap(&payload),
        Ok((version, _)) => Err(StoreError::Corrupt(format!(
            "unsupported peerdb snapshot version {version}"
        ))),
        Err(StoreError::NotFound) => Ok(BTreeMap::new()),
        Err(err) => Err(err),
    }
}

/// Persistent warm-bootstrap peer database (`OWNERSHIP.tsv` row 39, `libp2p.peerDB`).
pub struct PeerDb {
    mu: Mutex<PeerDbInner>,
}

impl Drop for PeerDb {
    fn drop(&mut self) {
        let mut inner = self.mu.lock();
        let _ = inner.flush_now();
    }
}

impl PeerDb {
    /// Opens (creating if needed) the peer database at `path`. What is not a record of ours goes.
    pub fn open(path: impl AsRef<Path>) -> Result<Arc<Self>, P2pError> {
        Self::open_locked(path.as_ref(), false)
    }

    /// Opens the peer database at `path`, moving its snapshot aside and starting empty ONLY on
    /// genuine on-disk corruption errors (never on lock contention, permissions, or generic I/O
    /// errors).
    pub fn open_or_recover(path: impl AsRef<Path>) -> Result<Arc<Self>, P2pError> {
        Self::open_locked(path.as_ref(), true)
    }

    fn open_locked(path: &Path, recover: bool) -> Result<Arc<Self>, P2pError> {
        // Locked first, so that a store in use is never taken for a corrupt one.
        let lock = DirLock::acquire(path, PEER_DB_LOCK_FILE)
            .map_err(|e| P2pError::other(format!("peer database locked or unavailable: {e}")))?;
        let snap_path = path.join(PEER_DB_SNAP_FILE);
        let map = match load_snapshot(path) {
            Err(err) if recover && is_store_corruption(&err) => {
                match quarantine_corrupt_path(&snap_path) {
                    Ok(backup) => zwarn!(
                        target: targets::P2P,
                        path = %snap_path.display(),
                        backup = %backup.display(),
                        err = %err,
                        "corrupt peer database detected; moved aside and recreating fresh"
                    ),
                    Err(cause) => {
                        zwarn!(
                            target: targets::P2P,
                            path = %snap_path.display(),
                            err = %err,
                            quarantine_err = %cause,
                            "failed to quarantine corrupt peer database"
                        );
                        return Err(P2pError::Store(err));
                    }
                }
                BTreeMap::new()
            }
            loaded => loaded?,
        };
        // No secret: it only makes nodes that start together dial different peers first.
        let mut first_group = [0; 8];
        let _ = fill_random_bytes(&mut first_group);
        let pdb = Arc::new(Self {
            mu: Mutex::new(PeerDbInner {
                map,
                snap_path,
                lock: Some(lock),
                dirty: false,
                last_flush: None,
                last_group: None,
                first_group: u64::from_le_bytes(first_group),
                now: Arc::new(SystemTime::now),
            }),
        });
        let mut inner = pdb.mu.lock();
        inner.shrink(PEER_DB_MAX_RECORDS);
        inner.maybe_flush();
        drop(inner);
        Ok(pdb)
    }

    pub fn close(&self) -> Result<(), P2pError> {
        let mut inner = self.mu.lock();
        let res = inner.flush_now().map_err(P2pError::Store);
        inner.lock.take();
        res
    }

    /// The database, unless it was closed: its files may have a new owner then.
    fn open_inner(&self) -> Option<MutexGuard<'_, PeerDbInner>> {
        let inner = self.mu.lock();
        inner.lock.is_some().then_some(inner)
    }

    /// Records a peer that completed a Zenon handshake on a connection we dialled
    /// (`PeerDB.Upsert`). A new one takes the place of another when the database is full. The dialable ones among `addrs` replace the stored addresses and clear
    /// the dial failures. If there are none, a known peer keeps both.
    pub fn record_connected(
        &self,
        id: &ModernPeerId,
        addrs: &[Multiaddr],
        origin: Option<&Multiaddr>,
    ) {
        self.record_connected_raw(id.as_bytes(), addrs, origin);
    }

    pub(crate) fn record_connected_raw(
        &self,
        key: &[u8],
        addrs: &[Multiaddr],
        origin: Option<&Multiaddr>,
    ) {
        let Some(mut inner) = self.open_inner() else {
            return;
        };
        let existing = inner.get_raw(key);
        if existing.is_none() && inner.map.len() >= PEER_DB_MAX_RECORDS {
            inner.shrink(PEER_DB_MAX_RECORDS - 1);
        }
        let mut rec = existing.unwrap_or_else(|| PeerDbRecord {
            version: PEER_DB_VERSION,
            addrs: Vec::new(),
            last_seen: 0,
            fail_count: 0,
            first_seen: system_time_to_unix((inner.now)()),
            origin: String::new(),
        });
        inner.touch(&mut rec, origin);
        let dialable: Vec<Multiaddr> = addrs.iter().filter(|a| is_dialable(a)).cloned().collect();
        if !dialable.is_empty() {
            rec.addrs = dedup_addr_strings(&dialable);
            rec.fail_count = 0;
        }
        inner.put_raw(key, &rec);
    }

    /// Refreshes the record of a peer on a connection we did not dial, and returns whether there
    /// is one (`PeerDB.TouchInbound`). Such a connection does not show whether we can dial the
    /// peer: its addresses and failures stay, and an unknown peer is not stored.
    pub fn touch_inbound(&self, id: &ModernPeerId, origin: Option<&Multiaddr>) -> bool {
        let Some(mut inner) = self.open_inner() else {
            return false;
        };
        let Some(mut rec) = inner.get_raw(id.as_bytes()) else {
            return false;
        };
        inner.touch(&mut rec, origin);
        inner.put_raw(id.as_bytes(), &rec);
        true
    }

    /// Counts a failed dial against a known peer and returns its consecutive failures, at most
    /// [`PEER_DB_MAX_FAIL_COUNT`] (`PeerDB.RecordDialFailure`). An unknown peer has none.
    pub fn record_dial_fail(&self, id: &ModernPeerId) -> i32 {
        let Some(mut inner) = self.open_inner() else {
            return 0;
        };
        let Some(mut rec) = inner.get_raw(id.as_bytes()) else {
            return 0;
        };
        rec.fail_count = (rec.fail_count + 1).min(PEER_DB_MAX_FAIL_COUNT);
        inner.put_raw(id.as_bytes(), &rec);
        rec.fail_count
    }

    /// Returns up to `n` peers with an address, one of each origin group in turn (`PeerDB.Seeds`).
    /// A call goes on with the group after the last one of the call before, so that calls for fewer
    /// peers than there are groups come to all of them. In a group, those with the fewest failed
    /// dials come first, and of these the ones seen last. What is not a record of ours goes.
    pub fn seeds(&self, n: usize) -> Vec<AddrInfo> {
        let mut inner = self.mu.lock();
        let before = inner.map.len();
        let mut groups: BTreeMap<String, Vec<(PeerDbRecord, ModernPeerId)>> = BTreeMap::new();
        inner.map.retain(|key, data| {
            let id = ModernPeerId::from_bytes(key.clone()).ok();
            let Some((rec, id)) = decode_record(data).zip(id) else {
                return false;
            };
            if !rec.addrs.is_empty() {
                groups
                    .entry(record_group(&rec))
                    .or_default()
                    .push((rec, id));
            }
            true
        });
        inner.dirty |= inner.map.len() < before;
        inner.maybe_flush();

        for peers in groups.values_mut() {
            peers.sort_by_cached_key(|(rec, id)| {
                (rec.fail_count, Reverse(rec.last_seen), id.to_string())
            });
        }
        let start = match &inner.last_group {
            Some(last) => groups.keys().position(|group| group > last).unwrap_or(0),
            None => (inner.first_group % groups.len().max(1) as u64) as usize,
        };
        let mut groups: Vec<_> = groups.iter().collect();
        groups.rotate_left(start);
        let mut seeds = Vec::new();
        let largest = groups.iter().map(|(_, peers)| peers.len()).max();
        for turn in 0..largest.unwrap_or(0) {
            let left = n - seeds.len();
            let of_groups = groups
                .iter()
                .filter_map(|(group, peers)| Some((group, peers.get(turn)?)));
            for (group, (rec, id)) in of_groups.take(left) {
                let addrs = rec.addrs.iter().filter_map(|addr| addr.parse().ok());
                seeds.push(AddrInfo {
                    id: id.clone(),
                    addrs: addrs.collect(),
                });
                inner.last_group = Some(group.to_string());
            }
        }
        seeds
    }

    pub fn record(&self, id: &ModernPeerId) -> Option<PeerDbRecord> {
        let inner = self.mu.lock();
        inner.get_raw(id.as_bytes())
    }

    #[cfg(test)]
    pub(crate) fn set_clock(&self, clock: ClockFn) {
        self.mu.lock().now = clock;
    }

    #[cfg(test)]
    pub(crate) fn put_raw_bytes(&self, key: &[u8], val: &[u8]) {
        let mut inner = self.mu.lock();
        inner.map.insert(key.to_vec(), val.to_vec());
        inner.dirty = true;
    }

    #[cfg(test)]
    pub(crate) fn get_raw_bytes(&self, key: &[u8]) -> Result<Vec<u8>, StoreError> {
        self.mu
            .lock()
            .map
            .get(key)
            .cloned()
            .ok_or(StoreError::NotFound)
    }

    #[cfg(test)]
    pub(crate) fn record_raw(&self, key: &[u8]) -> Option<PeerDbRecord> {
        let inner = self.mu.lock();
        inner.get_raw(key)
    }

    #[cfg(test)]
    pub(crate) fn count_records(&self) -> usize {
        self.mu.lock().map.len()
    }
}

/// Buckets an observed origin IP into a diversity group (`subnetKey`):
/// - IPv4 (and IPv4-mapped IPv6) by `/16` (`"4:a.b"`)
/// - 6to4 and Teredo by the `/16` of the IPv4 they tunnel to (go-zenon-v1 #133)
/// - other IPv6 by `/48` (`"6:<12-hex>"`)
/// - `None` as `"unobserved"`
pub fn subnet_key(ip: Option<IpAddr>) -> String {
    match ip {
        None => UNOBSERVED_GROUP.to_owned(),
        Some(IpAddr::V4(v4)) => {
            let o = v4.octets();
            format!("4:{}.{}", o[0], o[1])
        }
        Some(IpAddr::V6(v6)) => {
            if let Some(v4) = origin_ipv4(IpAddr::V6(v6)) {
                let o = v4.octets();
                return format!("4:{}.{}", o[0], o[1]);
            }
            let o = v6.octets();
            format!("6:{}", encode_hex(&o[..6]))
        }
    }
}

/// Diversity group of a stored record keyed strictly on its observed origin (`recordGroup`).
pub fn record_group(rec: &PeerDbRecord) -> String {
    if rec.origin == RELAYED_ORIGIN {
        return RELAYED_ORIGIN.to_owned();
    }
    subnet_key(rec.origin.parse::<IpAddr>().ok())
}

/// Reduces a connection's remote multiaddr to the stored origin string (`observedOrigin`).
pub fn observed_origin(addr: Option<&Multiaddr>) -> String {
    let Some(a) = addr else {
        return String::new();
    };
    let mut first_ip: Option<IpAddr> = None;
    for (idx, proto) in a.iter().enumerate() {
        if matches!(proto, MaProtocol::P2pCircuit) {
            return RELAYED_ORIGIN.to_owned();
        }
        if idx == 0 {
            match proto {
                MaProtocol::Ip4(v4) => first_ip = Some(IpAddr::V4(v4)),
                MaProtocol::Ip6(v6) => {
                    first_ip = Some(
                        v6.to_ipv4_mapped()
                            .map(IpAddr::V4)
                            .unwrap_or(IpAddr::V6(v6)),
                    );
                }
                _ => {}
            }
        }
    }
    first_ip.map(|ip| ip.to_string()).unwrap_or_default()
}

/// Whether our TCP-only transport can dial `addr` as it stands: `/<ip or name>/tcp/<port>` with a
/// specified address, a port, and nothing after it (`dialableAddr`).
fn is_dialable(addr: &Multiaddr) -> bool {
    let [host, MaProtocol::Tcp(port)] = addr.protocols() else {
        return false;
    };
    let host_ok = match host {
        MaProtocol::Ip4(ip) => !ip.is_unspecified(),
        MaProtocol::Ip6(ip) => !normalize_ip(IpAddr::V6(*ip)).is_unspecified(),
        MaProtocol::Dns(_) | MaProtocol::Dns4(_) | MaProtocol::Dns6(_) => true,
        _ => false,
    };
    host_ok && *port != 0
}

pub(crate) fn dedup_addr_strings(addrs: &[Multiaddr]) -> Vec<String> {
    let mut seen = HashSet::with_capacity(addrs.len());
    let mut out = Vec::with_capacity(addrs.len().min(PEER_DB_MAX_ADDRS_PER_PEER));
    for a in addrs {
        let s = a.to_string();
        if seen.insert(s.clone()) {
            out.push(s);
            if out.len() == PEER_DB_MAX_ADDRS_PER_PEER {
                break;
            }
        }
    }
    out
}

fn system_time_to_unix(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

#[cfg(test)]
mod tests {
    use zenon_common::fs_lock::ScratchDir;

    use super::*;
    use crate::config::generate_key;
    use crate::modern::backend::identity::peer_id_from_ecdsa;

    fn must_addr(s: &str) -> Multiaddr {
        s.parse().unwrap()
    }

    fn rand_peer_id() -> ModernPeerId {
        peer_id_from_ecdsa(&generate_key())
    }

    fn syn_key(group: usize, n: usize) -> Vec<u8> {
        format!("peer-{group:03}-{n:06}").into_bytes()
    }

    fn subnet_addr(group: usize, n: usize) -> Vec<Multiaddr> {
        vec![must_addr(&format!(
            "/ip4/10.{}.{}.{}/tcp/35995",
            group,
            (n >> 8) & 0xff,
            n & 0xff
        ))]
    }

    fn wide_addr(n: usize) -> Vec<Multiaddr> {
        vec![must_addr(&format!(
            "/ip4/{}.{}.0.1/tcp/35995",
            11 + ((n >> 8) & 0xff),
            n & 0xff
        ))]
    }

    fn open_test_peerdb() -> (ScratchDir, Arc<PeerDb>, Arc<Mutex<SystemTime>>) {
        let dir = ScratchDir::new("peerdb").unwrap();
        let db = PeerDb::open(dir.path().join("peerdb")).unwrap();
        let clock = Arc::new(Mutex::new(UNIX_EPOCH + Duration::from_secs(1_700_000_000)));
        let c = Arc::clone(&clock);
        db.set_clock(Arc::new(move || *c.lock()));
        (dir, db, clock)
    }

    fn record_direct_raw(db: &PeerDb, key: &[u8], addrs: &[Multiaddr]) {
        db.record_connected_raw(key, addrs, addrs.first());
    }

    fn advance(clock: &Mutex<SystemTime>, dur: Duration) {
        *clock.lock() += dur;
    }

    fn establish(clock: &Mutex<SystemTime>) {
        advance(clock, PEER_DB_TENURE + Duration::from_secs(3600));
    }

    /// Ports of `peerdb_test.go` (roundtrip, ordering, expiry, fail count, foreign records,
    /// empty addrs, subnet keys, observed origin diversity, legacy records).
    #[test]
    fn peerdb_core_semantics_and_persistence() {
        let dir = ScratchDir::new("peerdb-core").unwrap();
        let path = dir.path().join("peerdb");
        let pid = rand_peer_id();
        let addr = must_addr("/ip4/10.1.2.3/tcp/35995");

        {
            let d = PeerDb::open(&path).unwrap();
            d.record_connected(&pid, std::slice::from_ref(&addr), Some(&addr));
            let seeds = d.seeds(9);
            assert_eq!(seeds.len(), 1);
            assert_eq!(seeds[0].id, pid);
            assert_eq!(seeds[0].addrs, vec![addr.clone()]);

            // Empty addrs refresh keeps previously stored addrs.
            d.record_connected(&pid, &[], Some(&addr));
            assert_eq!(d.seeds(9)[0].addrs, vec![addr.clone()]);

            // Foreign record deleted on sight.
            let foreign = b"/peers/addrs/legacy-pstoreds-entry";
            d.put_raw_bytes(foreign, b"not-our-json");
            let seeds = d.seeds(9);
            assert_eq!(seeds.len(), 1);
            assert!(matches!(
                d.get_raw_bytes(foreign),
                Err(StoreError::NotFound)
            ));

            // Failures are counted up to a limit. However many there are, the peer stays a seed.
            for i in 1..=PEER_DB_MAX_FAIL_COUNT + 4 {
                assert_eq!(d.record_dial_fail(&pid), i.min(PEER_DB_MAX_FAIL_COUNT));
            }
            assert_eq!(d.seeds(9).len(), 1);
            d.record_connected(&pid, std::slice::from_ref(&addr), Some(&addr));
            assert_eq!(d.record(&pid).unwrap().fail_count, 0);

            // Unknown peer ignored on dial fail.
            assert_eq!(d.record_dial_fail(&rand_peer_id()), 0);
            assert_eq!(d.count_records(), 1);

            d.close().unwrap();
        }

        // Survives reopen!
        {
            let d2 = PeerDb::open(&path).unwrap();
            let seeds = d2.seeds(9);
            assert_eq!(seeds.len(), 1);
            assert_eq!(seeds[0].id, pid);
            d2.close().unwrap();
        }
    }

    const LISTEN: &str = "/ip4/198.51.100.7/tcp/35995";

    /// A database whose one peer has [`LISTEN`] as its address and five failed dials.
    fn db_with_failing_peer() -> (
        ScratchDir,
        Arc<PeerDb>,
        Arc<Mutex<SystemTime>>,
        ModernPeerId,
    ) {
        let (dir, d, clock) = open_test_peerdb();
        let pid = rand_peer_id();
        d.record_connected(&pid, &[must_addr(LISTEN)], Some(&must_addr(LISTEN)));
        for _ in 0..5 {
            d.record_dial_fail(&pid);
        }
        (dir, d, clock, pid)
    }

    /// Ports `TestPeerDBTouchInboundPreservesFailCountAndAddrs`, `...OriginRule` and `...Closed`.
    #[test]
    fn touch_inbound_refreshes_only_last_seen_and_origin() {
        let (dir, d, clock, pid) = db_with_failing_peer();
        let mut want = d.record(&pid).unwrap();
        advance(&clock, Duration::from_secs(90));
        want.last_seen += 90;
        assert!(d.touch_inbound(&pid, Some(&must_addr("/ip4/198.51.100.7/tcp/51234"))));
        assert_eq!(d.record(&pid).unwrap(), want);
        assert_eq!((want.fail_count, want.first_seen), (5, 1_700_000_000));

        // An origin that is not known does not overwrite one that is; another known one does.
        assert!(d.touch_inbound(&pid, None));
        assert_eq!(d.record(&pid).unwrap(), want);
        assert!(d.touch_inbound(&pid, Some(&must_addr("/ip4/203.0.113.9/tcp/51234"))));
        want.origin = "203.0.113.9".into();
        assert_eq!(d.record(&pid).unwrap(), want);

        d.close().unwrap();
        advance(&clock, Duration::from_secs(90));
        assert!(!d.touch_inbound(&pid, None));
        assert_eq!(d.record_dial_fail(&pid), 0);
        d.record_connected(&rand_peer_id(), &[must_addr(LISTEN)], None);
        assert_eq!(d.count_records(), 1);
        drop(d);
        let reopened = PeerDb::open(dir.path().join("peerdb")).unwrap();
        assert_eq!(reopened.record(&pid).unwrap(), want);
    }

    /// `TestPeerDBTouchInboundUnknownPeerDoesNotInsert`.
    #[test]
    fn touch_inbound_does_not_store_an_unknown_peer() {
        let (_dir, d, _clock, pid) = db_with_failing_peer();
        assert!(!d.touch_inbound(&rand_peer_id(), Some(&must_addr(LISTEN))));
        assert_eq!(d.count_records(), 1);
        assert!(d.record(&pid).is_some());
    }

    /// A failing peer that keeps connecting to us does not come before a healthy one
    /// (`TestPeerDBSeedsRankingAfterTouchInbound`).
    #[test]
    fn seeds_put_failing_peers_last() {
        let (_dir, d, clock, failing) = db_with_failing_peer();
        let healthy = rand_peer_id();
        let addr = must_addr("/ip4/198.51.100.1/tcp/35995");
        d.record_connected(&healthy, std::slice::from_ref(&addr), Some(&addr));
        advance(&clock, Duration::from_secs(60));
        d.touch_inbound(&failing, Some(&must_addr(LISTEN)));
        let ids: Vec<ModernPeerId> = d.seeds(2).into_iter().map(|s| s.id).collect();
        assert_eq!(ids, [healthy, failing]);
    }

    /// Ports `TestPeerDBUpsertResetsFailCountOnlyWithAddrs` and
    /// `TestPeerDBUpsertIgnoresUndialableAddrs`.
    #[test]
    fn only_a_dialable_address_replaces_the_stored_one() {
        let (_dir, d, clock, pid) = db_with_failing_peer();
        let with_id = format!("/ip4/198.51.100.8/tcp/35995/p2p/{pid}");
        let mut updates: Vec<Vec<Multiaddr>> = [
            "/ip4/198.51.100.8/tcp/0",
            "/ip4/0.0.0.0/tcp/35995",
            "/ip6/::/tcp/35995",
            "/ip6/::ffff:0.0.0.0/tcp/35995",
            "/ip4/198.51.100.8",
            "/ip4/198.51.100.8/udp/35995",
            "/ip4/198.51.100.8/udp/35995/quic-v1",
            "/ip4/198.51.100.8/tcp/35995/ws",
            with_id.as_str(),
            "/tcp/35995",
            "/tcp/1/tcp/35995",
            "/dnsaddr/node.example/tcp/35995",
        ]
        .iter()
        .map(|s| vec![must_addr(s)])
        .collect();
        updates.push(Vec::new());
        let mut want = d.record(&pid).unwrap();
        for addrs in updates {
            advance(&clock, Duration::from_secs(1));
            want.last_seen += 1;
            d.record_connected(&pid, &addrs, Some(&must_addr(LISTEN)));
            assert_eq!(d.record(&pid).unwrap(), want, "{addrs:?}");
        }

        for (given, stored) in [
            ("/ip4/198.51.100.8/tcp/35995", "/ip4/198.51.100.8/tcp/35995"),
            (
                "/dns4/node.example/tcp/35995",
                "/dns4/node.example/tcp/35995",
            ),
            (
                "/ip6/2001:0db8:0000::0001/tcp/35995",
                "/ip6/2001:db8::1/tcp/35995",
            ),
        ] {
            d.record_dial_fail(&pid);
            let mixed = [
                must_addr("/ip4/0.0.0.0/tcp/1"),
                must_addr(given),
                must_addr(given),
            ];
            d.record_connected(&pid, &mixed, Some(&must_addr(LISTEN)));
            let rec = d.record(&pid).unwrap();
            assert_eq!((rec.fail_count, rec.addrs), (0, vec![stored.to_string()]));
        }

        // A new peer without a dialable address is stored without one.
        let other = rand_peer_id();
        d.record_connected(&other, &[must_addr("/ip4/0.0.0.0/tcp/1")], None);
        assert!(d.record(&other).unwrap().addrs.is_empty());
    }

    /// Age never removes a record or hides it as a dial seed: `peerdb.go` only evicts to stay
    /// within its record limit.
    #[test]
    fn peerdb_keeps_records_of_any_age() {
        let (_dir, d, clock) = open_test_peerdb();
        let pid = rand_peer_id();
        let addr = must_addr("/ip4/10.1.2.3/tcp/35995");
        d.record_connected(&pid, std::slice::from_ref(&addr), Some(&addr));
        advance(&clock, Duration::from_secs(400 * 24 * 60 * 60));
        assert_eq!(d.seeds(9).len(), 1);
        d.mu.lock().shrink(PEER_DB_MAX_RECORDS);
        assert_eq!(d.count_records(), 1);
        d.close().unwrap();
    }

    #[test]
    fn subnet_key_and_observed_origin_groups() {
        let a = subnet_key("10.0.0.1".parse().ok());
        assert_eq!(a, subnet_key("10.0.5.9".parse().ok()));
        assert_ne!(a, subnet_key("203.0.113.1".parse().ok()));
        assert_eq!(a, subnet_key("::ffff:10.0.9.9".parse().ok()));

        let v6a = subnet_key("2001:db8:1::1".parse().ok());
        assert_eq!(v6a, subnet_key("2001:db8:1:ffff::2".parse().ok()));
        assert_ne!(v6a, subnet_key("2001:db8:2::1".parse().ok()));

        assert_eq!(subnet_key(None), UNOBSERVED_GROUP);
        assert_eq!(
            record_group(&PeerDbRecord {
                version: 1,
                addrs: vec!["/ip4/203.0.113.1/tcp/35995".into()],
                last_seen: 0,
                fail_count: 0,
                first_seen: 0,
                origin: String::new(),
            }),
            UNOBSERVED_GROUP
        );

        let cases = [
            ("/ip4/198.51.100.7/tcp/51234", "198.51.100.7"),
            ("/ip6/2001:db8::7/udp/4001/quic-v1", "2001:db8::7"),
            (
                "/ip4/192.0.2.1/tcp/4001/p2p/QmcgpsyWgH8Y8ajJz1Cu72KnS5uo2Aa2LpzU7kinSupNKC/p2p-circuit",
                RELAYED_ORIGIN,
            ),
            ("/dns4/seed.example.com/tcp/35995", ""),
        ];
        for (addr, want) in cases {
            assert_eq!(observed_origin(Some(&must_addr(addr))), want, "addr={addr}");
        }
        assert_eq!(observed_origin(None), "");
    }

    #[test]
    fn peerdb_seeds_diversity_and_observed_origin() {
        let (_dir, d, clock) = open_test_peerdb();
        let attacker = must_addr("/ip4/198.51.100.7/tcp/51234");
        let honest = rand_peer_id();
        let honest_addr = must_addr("/ip4/203.0.113.1/tcp/35995");
        d.record_connected(
            &honest,
            std::slice::from_ref(&honest_addr),
            Some(&honest_addr),
        );

        for i in 0..20 {
            advance(&clock, Duration::from_secs(60));
            let pid = rand_peer_id();
            d.record_connected(&pid, &wide_addr(i), Some(&attacker));
        }
        // Test production `PeerDb::seeds()` directly rather than a test-only duplicate.
        let seeds = d.seeds(2);
        assert_eq!(seeds.len(), 2);
        assert!(
            seeds[0].id == honest || seeds[1].id == honest,
            "older honest peer must get second round-robin slot"
        );
        d.close().unwrap();
    }

    /// Which of six records go-zenon-v1's `SelectEvictionVictim` picks, printed by the real one.
    /// Each is given as origin group, and how many hours ago it was first and last seen.
    #[test]
    fn eviction_picks_the_record_go_zenon_v1_picks() {
        const IDS: [&str; 6] = [
            "16Uiu2HAkywxhuFzba4B4v8TRrHfxhmga3vqmcdYmHfnK62XtrLPF",
            "16Uiu2HAm9hZbd5ZgTXBoUTpAYvg2NK1ZZj92hz6mQ2QuGYKwY3yi",
            "16Uiu2HAm9bKzNRqVECj5mc6YBE597yBM1GKFAKdnfTtffAHMj4q2",
            "16Uiu2HAm6TPTFpueUWZE53G1SLRi9hHh194x6QpELmQV5BWh8Vgo",
            "16Uiu2HAmRsRVX3ZiqiWdJYok8Nb5wL3GFyTNurUwD1dkomkcd7Vw",
            "16Uiu2HAmUUFaMQvEs9DuDJJPv6ECFsjnJ7heMJXHY9RVQmcScBQL",
        ];
        const NOW: i64 = 1_700_000_000;
        for (records, victim) in [
            ("2/23/0 0/25/2 1/24/1 0/25/1 2/25/1 2/24/0", 0),
            ("2/24/0 0/22/2 2/22/1 2/23/1 0/24/1 1/24/2", 2),
            ("1/24/1 1/24/1 2/25/2 2/25/2 0/24/2 0/24/2", 3),
            ("2/24/2 2/30/1 0/30/2 0/30/2 0/30/0 1/30/1", 3),
            ("2/23/1 2/24/1 1/24/0 2/23/0 0/24/2 2/24/1", 3),
            ("0/22/1 1/23/1 0/24/1 2/24/2 0/22/0 1/22/2", 4),
            ("2/24/1 0/26/1 1/25/1 0/26/2 1/26/1 0/24/0", 3),
            ("0/25/0 1/25/2 0/25/0 0/30/1 0/30/1 2/25/1", 3),
            ("2/24/1 0/24/0 2/25/2 0/23/1 2/24/2 2/24/1", 3),
            ("1/23/2 0/24/0 0/24/1 2/22/2 2/23/2 0/23/2", 3),
            ("0/26/0 1/26/1 1/25/1 1/25/1 0/25/2 0/25/1", 4),
            ("1/30/0 2/24/0 0/24/1 1/25/0 2/30/2 1/24/0", 0),
            ("2/24/2 0/24/1 1/25/1 0/23/0 0/25/0 0/25/1", 3),
            ("1/22/2 2/23/2 2/24/1 0/23/2 1/24/0 2/23/2", 0),
            ("1/26/1 2/25/2 2/25/2 0/24/2 1/24/2 0/25/1", 2),
            ("2/30/0 0/30/0 2/24/0 0/30/0 1/24/0 1/24/1", 5),
            ("1/25/1 0/25/0 1/23/1 1/23/2 1/25/2 2/23/0", 5),
            ("2/22/2 1/22/1 1/24/1 2/24/1 2/24/2 1/24/2", 1),
            ("2/26/0 1/25/0 2/24/0 2/25/2 2/26/1 0/26/1", 3),
            ("2/25/1 0/24/1 2/25/2 2/30/1 1/24/1 2/24/2", 2),
            ("0/23/0 2/24/2 2/25/2 2/24/2 2/23/1 1/23/1", 0),
            ("0/24/0 2/24/0 1/23/2 0/22/0 1/22/2 2/23/1", 3),
            ("0/25/0 0/24/0 2/26/1 1/24/2 2/25/0 1/25/0", 3),
            ("0/30/0 1/25/2 0/25/2 2/25/2 0/30/2 2/30/2", 4),
            ("0/23/0 0/25/1 1/23/1 0/23/2 0/23/1 0/25/0", 0),
            ("1/22/1 0/24/1 1/23/2 0/23/0 2/22/1 1/22/0", 5),
            ("1/25/0 1/26/0 1/24/1 1/26/0 1/26/1 1/25/0", 4),
            ("0/25/2 2/24/2 2/30/1 2/30/0 2/24/2 2/25/0", 1),
        ] {
            let kept: Vec<Kept> = IDS
                .iter()
                .zip(records.split(' '))
                .map(|(id, record)| {
                    let v: Vec<i64> = record.split('/').map(|n| n.parse().unwrap()).collect();
                    Kept {
                        key: id.parse::<ModernPeerId>().unwrap().as_bytes().to_vec(),
                        group: v[0].to_string(),
                        first_seen: NOW - v[1] * 3600,
                        last_seen: NOW - v[2] * 3600,
                    }
                })
                .collect();
            assert_eq!(select_victim(&kept, NOW), Some(victim), "{records}");
        }
    }

    /// Between two records of the same age the text of the ids decides, which is not in the order of
    /// their bytes when they have different lengths. Printed by the real one as well.
    #[test]
    fn eviction_compares_the_text_of_peer_ids() {
        const NOW: i64 = 1_700_000_000;
        for (hours, victim) in [(23, 0), (24, 1)] {
            let kept = [0x2b, 0x7f].map(|len| Kept {
                key: [vec![0, len], vec![0; len.into()]].concat(),
                group: "ipv4:10.1.0.0/16".into(),
                first_seen: NOW - hours * 3600,
                last_seen: NOW - hours * 3600,
            });
            assert_eq!(select_victim(&kept, NOW), Some(victim), "{hours}");
        }
    }

    /// A full database makes room for each new peer first (`PeerDB.Upsert`,
    /// `TestPeerDBTwoTierEvictionSeedsAndBackoff`).
    #[test]
    fn peerdb_two_tier_eviction_and_tenure_boundary() {
        let (_dir, d, clock) = open_test_peerdb();
        let has = |key: &Vec<u8>| d.record_raw(key).is_some();
        let left = |keys: &[Vec<u8>]| keys.iter().filter(|k| has(k)).count();
        let add = |group: usize, range: std::ops::Range<usize>| -> Vec<Vec<u8>> {
            let keys = range.map(|i| {
                advance(&clock, Duration::from_secs(1));
                let key = syn_key(group, i);
                record_direct_raw(&d, &key, &subnet_addr(group, i));
                assert!(d.record_raw(&key).is_some(), "the new peer itself stays");
                key
            });
            keys.collect()
        };
        let large = add(1, 0..1200);
        let small = add(2, 0..800);
        assert_eq!(d.count_records(), PEER_DB_MAX_RECORDS);

        // Known peers need no room. The first 700 of the large group are the last ones seen now.
        add(1, 0..700);
        assert_eq!(left(&large) + left(&small), PEER_DB_MAX_RECORDS);

        // Only the last of them has been known for less than a day, by a second. It goes, whatever
        // its group.
        advance(&clock, PEER_DB_TENURE - Duration::from_secs(702));
        add(3, 0..1);
        assert_eq!((left(&large), left(&small)), (1200, 799));
        assert!(!has(&small[799]));

        // Everybody else has been known for longer now, and still only the newcomer goes.
        establish(&clock);
        let burst = add(4, 0..50);
        // The first one found only established peers, the others the one before them.
        assert_eq!(left(&burst), 1);
        assert!(has(&burst[49]));
        assert_eq!((left(&large), left(&small)), (1199, 799));
        // The one not seen for the longest time in the largest group.
        assert!(!has(&large[700]));

        // The two large groups shrink to the same size and then in turns.
        establish(&clock);
        for i in 0..420 {
            add(10 + i % 40, i..i + 1);
            establish(&clock);
        }
        let (large, small) = (left(&large), left(&small));
        assert_eq!(large + small, 1199 + 799 - 420);
        assert!(large.abs_diff(small) <= 1, "{large} and {small}");
        assert_eq!(d.count_records(), PEER_DB_MAX_RECORDS);

        // The limit also holds for a file that has more.
        for i in 0..30 {
            let mut inner = d.mu.lock();
            let rec = inner.get_raw(&burst[49]).unwrap();
            inner
                .map
                .insert(syn_key(9, i), serde_json::to_vec(&rec).unwrap());
        }
        assert_eq!(d.count_records(), PEER_DB_MAX_RECORDS + 30);
        d.mu.lock().shrink(PEER_DB_MAX_RECORDS);
        assert_eq!(d.count_records(), PEER_DB_MAX_RECORDS);
        d.close().unwrap();
    }

    /// A new peer is written together with the eviction that makes room for it: a crash must not
    /// cost it its place. What opening the database removes is written at once as well.
    #[test]
    fn peerdb_writes_a_new_peer_with_the_eviction_for_it() {
        let (dir, d, _clock) = open_test_peerdb();
        for i in 0..PEER_DB_MAX_RECORDS {
            record_direct_raw(&d, &syn_key(1, i), &subnet_addr(1, i));
        }
        let snap_path = {
            let mut inner = d.mu.lock();
            inner.last_flush = None;
            inner.snap_path.clone()
        };
        let written = || decode_peer_snap(&AtomicSnapFile::load(&snap_path).unwrap().1).unwrap();
        let new = syn_key(2, 0);
        record_direct_raw(&d, &new, &subnet_addr(2, 0));
        assert_eq!(written().len(), PEER_DB_MAX_RECORDS);
        assert!(written().contains_key(&new));

        d.put_raw_bytes(b"other", b"no record");
        d.close().unwrap();
        assert!(written().contains_key(&b"other"[..]));
        let d = PeerDb::open(dir.path().join("peerdb")).unwrap();
        assert_eq!(written().len(), PEER_DB_MAX_RECORDS);
        d.close().unwrap();
    }

    /// Regression test (#113.2 & #113.6): Go writes `"addrs": null` on inbound adoption before
    /// Identify completes, and formats IPv4-mapped IPv6 origins as dotted-quad IPv4 strings.
    #[test]
    fn peerdb_decodes_go_null_addrs_and_ipv4_mapped_origin() {
        let (_dir, d, clock) = open_test_peerdb();
        let now = system_time_to_unix(*clock.lock());
        let go_json = format!(
            r#"{{"v":1,"addrs":null,"lastSeen":{now},"failCount":0,"firstSeen":{now},"origin":"198.51.100.7"}}"#
        );
        let pid = rand_peer_id();
        d.put_raw_bytes(pid.as_bytes(), go_json.as_bytes());

        // The valid Go-written record must stay.
        d.mu.lock().shrink(PEER_DB_MAX_RECORDS);
        let rec = d
            .record_raw(pid.as_bytes())
            .expect("Go record with addrs:null must not be wiped");
        assert_eq!(rec.version, 1);
        assert!(rec.addrs.is_empty());
        assert_eq!(rec.origin, "198.51.100.7");

        // Omitted zero fields also deserialize cleanly.
        let minimal: PeerDbRecord = serde_json::from_str(r#"{"v":1}"#).unwrap();
        assert_eq!(minimal.version, 1);
        assert!(minimal.addrs.is_empty());
        assert_eq!(minimal.last_seen, 0);
        assert_eq!(minimal.fail_count, 0);

        // IPv4-mapped IPv6 origin unwraps to dotted-quad IPv4 matching Go net.ParseIP.String().
        let mapped: Multiaddr = "/ip6/::ffff:198.51.100.7/tcp/51234".parse().unwrap();
        assert_eq!(observed_origin(Some(&mapped)), "198.51.100.7");
        d.close().unwrap();
    }

    #[test]
    fn corrupt_peerdb_is_quarantined_and_recreated() {
        let dir = ScratchDir::new("peerdb-corrupt").unwrap();
        let path = dir.path().join("peerdb");
        std::fs::create_dir_all(&path).unwrap();
        let garbage = b"corrupt-garbage-not-snap";
        std::fs::write(path.join(PEER_DB_SNAP_FILE), garbage).unwrap();
        assert!(matches!(
            PeerDb::open(&path),
            Err(P2pError::Store(StoreError::Corrupt(_)))
        ));

        let pdb = PeerDb::open_or_recover(&path)
            .expect("corrupt PeerDb must be quarantined and recreated fresh");
        let pid = rand_peer_id();
        let addr = must_addr("/ip4/10.2.3.4/tcp/35995");
        pdb.record_connected(&pid, std::slice::from_ref(&addr), Some(&addr));
        assert_eq!(pdb.seeds(9).len(), 1);
        pdb.close().unwrap();

        let quarantined: Vec<_> = std::fs::read_dir(&path)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("peerdb.snap.corrupt-")
            })
            .collect();
        assert_eq!(quarantined.len(), 1, "corrupt file should be quarantined");
        assert_eq!(std::fs::read(quarantined[0].path()).unwrap(), garbage);
    }

    #[test]
    fn locked_peerdb_returns_error_without_quarantine_and_preserves_data() {
        let dir = ScratchDir::new("peerdb-locked").unwrap();
        let path = dir.path().join("peerdb");
        let pid = rand_peer_id();
        let addr = must_addr("/ip4/10.5.6.7/tcp/35995");

        let pdb1 = PeerDb::open(&path).unwrap();
        pdb1.record_connected(&pid, std::slice::from_ref(&addr), Some(&addr));

        // Second open while pdb1 holds ZENON.LOCK must fail WITHOUT quarantining!
        assert!(
            PeerDb::open_or_recover(&path).is_err(),
            "open_or_recover on locked PeerDb must return Err"
        );
        // Neither the directory nor, as for a corrupt one, a file in it.
        for place in [dir.path(), &path] {
            let quarantined: Vec<_> = std::fs::read_dir(place)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .filter(|name| name.to_string_lossy().contains(".corrupt-"))
                .collect();
            assert!(
                quarantined.is_empty(),
                "locked PeerDb must NEVER be quarantined: {quarantined:?}"
            );
        }

        pdb1.close().unwrap();
        drop(pdb1);

        // Reopen confirms stored peer record is intact.
        let pdb2 = PeerDb::open_or_recover(&path).unwrap();
        let seeds = pdb2.seeds(9);
        assert_eq!(seeds.len(), 1);
        assert_eq!(seeds[0].id, pid);
        pdb2.close().unwrap();
    }
    /// A database with one origin group per entry of `groups`, and what is needed to see which of
    /// them its seeds come from (`newSeedTestDB`, `seedOrigins`).
    struct SeedDb {
        _dir: ScratchDir,
        db: Arc<PeerDb>,
        group_of: HashMap<ModernPeerId, String>,
    }

    impl SeedDb {
        /// The first call for seeds starts `first` groups after the first one.
        fn new(first: u64) -> Self {
            let (dir, db, _clock) = open_test_peerdb();
            db.mu.lock().first_group = first;
            Self {
                _dir: dir,
                db,
                group_of: HashMap::new(),
            }
        }

        /// Adds `count` peers whose connection came from `origin`, and returns their group.
        fn add(&mut self, origin: &str, count: usize) -> String {
            let addr = [must_addr("/ip4/203.0.113.7/tcp/35995")];
            let groups = (0..count).map(|_| self.record(origin, &addr));
            groups.last().unwrap()
        }

        fn record(&mut self, origin: &str, addrs: &[Multiaddr]) -> String {
            let origin: Option<Multiaddr> = origin.parse().ok();
            let id = rand_peer_id();
            self.db.record_connected(&id, addrs, origin.as_ref());
            let group = record_group(&self.db.record(&id).unwrap());
            self.group_of.insert(id, group.clone());
            group
        }

        fn remove(&mut self, groups: &[&String]) {
            let mut inner = self.db.mu.lock();
            self.group_of.retain(|id, group| {
                let goes = groups.contains(&&*group);
                if goes {
                    inner.map.remove(id.as_bytes());
                }
                !goes
            });
        }

        /// The groups of the next seeds, in their order. No peer comes twice, or without addresses.
        fn next(&self, n: usize) -> Vec<String> {
            let seeds = self.db.seeds(n);
            let ids: HashSet<_> = seeds.iter().map(|s| &s.id).collect();
            assert_eq!(ids.len(), seeds.len());
            assert!(seeds.iter().all(|s| !s.addrs.is_empty()));
            let groups = seeds.iter().map(|s| self.group_of[&s.id].clone());
            groups.collect()
        }
    }

    fn v4(a: u8, b: u8) -> String {
        format!("/ip4/{a}.{b}.7.9/tcp/1")
    }

    const RELAYED: &str =
        "/ip4/1.1.7.9/tcp/1/p2p/QmcgpsyWgH8Y8ajJz1Cu72KnS5uo2Aa2LpzU7kinSupNKC/p2p-circuit";
    const UNOBSERVED: &str = "";

    /// (`fortyOrigins`)
    fn forty_origins() -> Vec<String> {
        const FIRST: [u8; 34] = [
            1, 2, 3, 5, 8, 9, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53, 59, 61, 67, 71, 73,
            79, 83, 89, 97, 101, 103, 107, 109, 113, 199, 223,
        ];
        let v6 = [
            "2001:db8:1",
            "2a01:4f8:c0c",
            "2600:1f18:aa",
            "2c0f:fb50:4002",
        ];
        let v6 = v6.map(|prefix| format!("/ip6/{prefix}::1/tcp/1"));
        let others = [RELAYED.to_owned(), UNOBSERVED.to_owned()];
        let v4 = FIRST.into_iter().map(|a| v4(a, 1));
        v4.chain(v6).chain(others).collect()
    }

    /// `TestPeerDBSeedsRotatesAcrossAllOriginGroups`. Without the rotation, calls for 16 seeds never
    /// got further than the groups that were seen last.
    #[test]
    fn seeds_come_from_every_origin_group_in_turn() {
        let mut db = SeedDb::new(0);
        let origins = forty_origins();
        let groups = origins.iter().enumerate();
        let mut groups: Vec<String> = groups.map(|(i, o)| db.add(o, 1 + i % 3)).collect();
        groups.sort();
        groups.dedup();
        assert_eq!(groups.len(), 40);
        // Two rounds.
        let mut want = groups.iter().cycle().take(80).cloned();
        for call in 0..5 {
            let want: Vec<String> = want.by_ref().take(16).collect();
            assert_eq!(db.next(16), want, "call {call}");
        }
    }

    /// `TestPeerDBSeedsFirstCallUsesOffset`. Not every node that starts should come to the same
    /// groups first.
    #[test]
    fn the_first_seeds_start_with_any_group() {
        let mut db = SeedDb::new(17);
        let mut groups: Vec<String> = (0..10).map(|i| db.add(&v4(20 + i, 1), 1)).collect();
        groups.sort();
        groups.rotate_left(7);
        assert_eq!(db.next(4), groups[..4]);
        assert_eq!(db.next(4), groups[4..8]);

        let starts = (0..8).map(|_| open_test_peerdb().1.mu.lock().first_group);
        assert_eq!(starts.collect::<HashSet<_>>().len(), 8);
    }

    /// `TestPeerDBSeedsRotationSurvivesOriginChurn`.
    #[test]
    fn seeds_go_on_after_the_last_group_even_if_it_is_gone() {
        let mut db = SeedDb::new(0);
        let [o1, o2, o3, o4, o5, o6, o7, o8] =
            [1, 2, 3, 4, 5, 6, 7, 8].map(|a| db.add(&v4(a, 1), 1));
        let want = |groups: [&String; 3]| groups.map(String::clone);
        assert_eq!(db.next(3), want([&o1, &o2, &o3]));

        db.remove(&[&o3, &o2]);
        assert_eq!(db.next(3), want([&o4, &o5, &o6]));

        // One before the last group, one right after it, and three at the end.
        let o0 = db.add(&v4(0, 1), 1);
        let after_o6 = db.add(&v4(6, 9), 1);
        let v6 = db.add("/ip6/2a01:4f8:c0c::1/tcp/1", 1);
        let relayed = db.add(RELAYED, 1);
        let unobserved = db.add(UNOBSERVED, 1);
        assert_eq!(db.next(3), want([&after_o6, &o7, &o8]));
        assert_eq!(db.next(3), want([&v6, &relayed, &unobserved]));

        db.remove(&[&unobserved]);
        assert_eq!(db.next(3), want([&o0, &o1, &o4]));
        assert_eq!(db.next(3), want([&o5, &o6, &after_o6]));

        db.remove(&[&o0, &o1, &o4, &o5, &o6, &after_o6, &o7, &v6]);
        assert_eq!(db.next(3), [o8.clone(), relayed]);

        db.add(&v4(2, 1), 1);
        db.add(UNOBSERVED, 1);
        assert_eq!(db.next(3), want([&unobserved, &o2, &o8]));
    }

    /// `TestPeerDBSeedsRotatesExtraSlotsAndKeepsGroupOrder` and
    /// `TestPeerDBSeedsNoDuplicatesAndBalancedForEveryN`.
    #[test]
    fn no_group_has_two_seeds_more_than_another_one() {
        let mut db = SeedDb::new(0);
        let groups = [11, 12, 13, 14].map(|a| db.add(&v4(a, 1), 2));
        for extra in groups.iter().cycle().take(5) {
            let mut got = db.next(5);
            assert_eq!(got.pop().as_ref(), Some(extra));
            got.sort();
            assert_eq!(got, groups);
        }

        let mut db = SeedDb::new(0);
        let v6 = "/ip6/2001:db8:1::1/tcp/1";
        let sizes = [
            (&*v4(1, 1), 5),
            (&v4(200, 7), 1),
            (v6, 3),
            (RELAYED, 2),
            (UNOBSERVED, 4),
        ];
        let sizes = sizes.map(|(origin, size)| (db.add(origin, size), size));
        db.record(UNOBSERVED, &[]);
        for n in 0..=18 {
            let got = db.next(n);
            assert_eq!(got.len(), n.min(15));
            let seeds_of = |group: &String| got.iter().filter(|g| *g == group).count();
            let most = sizes.iter().map(|(group, _)| seeds_of(group)).max();
            for (group, size) in &sizes {
                let seeds = seeds_of(group);
                assert!(seeds == *size || seeds + 1 >= most.unwrap(), "{n}: {got:?}");
            }
        }
    }

    /// `TestPeerDBSeedsEmptyResultsKeepShapeAndCursor`.
    #[test]
    fn a_call_without_seeds_does_not_skip_a_group() {
        for last in [false, true] {
            let mut db = SeedDb::new(1);
            assert!(db.next(4).is_empty());
            let group = db.record(&v4(21, 1), &[]);
            db.db.mu.lock().last_group = last.then_some(group);
            assert!(db.next(4).is_empty() && db.next(1).is_empty());
            let groups = [21, 22, 23, 24].map(|a| db.add(&v4(a, 1), 1));
            assert!(db.next(0).is_empty());
            assert_eq!(db.next(2), groups[1..3]);
        }
    }

    /// `TestPeerDBSeedsConcurrentCallersAdvanceRotationOnce`.
    #[test]
    fn concurrent_calls_share_the_groups() {
        let mut db = SeedDb::new(0);
        let mut groups: Vec<String> = forty_origins()[..24].iter().map(|o| db.add(o, 1)).collect();
        groups.sort();
        for _ in 0..25 {
            let start = std::sync::Barrier::new(8);
            let mut got = std::thread::scope(|scope| {
                let calls = [(); 8].map(|()| {
                    scope.spawn(|| {
                        start.wait();
                        db.next(3)
                    })
                });
                calls.map(|call| call.join().unwrap()).concat()
            });
            got.sort();
            assert_eq!(got, groups);
        }
    }
}
