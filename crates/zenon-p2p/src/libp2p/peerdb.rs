//! Persistent Zenon-owned libp2p peer database (`p2p/libp2p/peerdb.go`).
//!
//! Backed by [`FjallDb`] with exact JSON record schema, observed-origin diversity grouping,
//! round-robin seed selection, and two-tier (newcomer newest-first, then established
//! largest-group oldest-lastSeen) over-cap eviction.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use libp2p::multiaddr::Protocol as MaProtocol;
use libp2p::{Multiaddr, PeerId};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use zenon_common::db::FjallDb;

use super::bootstrap::AddrInfo;
use crate::peer_error::P2pError;

pub const PEER_DB_VERSION: i32 = 1;
pub const PEER_DB_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
pub const PEER_DB_MAX_FAIL_COUNT: i32 = 16;
pub const PEER_DB_MAX_ADDRS_PER_PEER: usize = 8;
pub const PEER_DB_CLEANUP_CYCLE: Duration = Duration::from_secs(60 * 60);
pub const PEER_DB_MAX_RECORDS: usize = 2000;
pub const PEER_DB_TENURE: Duration = Duration::from_secs(24 * 60 * 60);

pub const UNOBSERVED_GROUP: &str = "unobserved";
pub const RELAYED_ORIGIN: &str = "relayed";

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

struct PeerDbInner {
    new_since_expire: usize,
    now: ClockFn,
}

/// Persistent warm-bootstrap peer database (`OWNERSHIP.tsv` row 39, `libp2p.peerDB`).
pub struct PeerDb {
    db: Arc<FjallDb>,
    mu: Mutex<PeerDbInner>,
}

impl PeerDb {
    /// Opens (creating if needed) the peer database at `path` and runs one expiry pass.
    pub fn open(path: impl AsRef<Path>) -> Result<Arc<Self>, P2pError> {
        let db = FjallDb::open_with_max_open_files(path, 10)?;
        let pdb = Arc::new(Self {
            db,
            mu: Mutex::new(PeerDbInner {
                new_since_expire: 0,
                now: Arc::new(SystemTime::now),
            }),
        });
        pdb.expire();
        Ok(pdb)
    }

    /// Opens the peer database at `path`, quarantining a corrupt directory aside and recreating
    /// fresh ONLY on genuine on-disk corruption errors (never on lock contention, permissions,
    /// or generic I/O errors).
    pub fn open_or_recover(path: impl AsRef<Path>) -> Result<Arc<Self>, P2pError> {
        let path = path.as_ref();
        match Self::open(path) {
            Ok(pdb) => Ok(pdb),
            Err(err)
                if matches!(
                    &err,
                    P2pError::Db(db_err) if crate::discover::database::is_db_corruption(db_err)
                ) && path.exists() =>
            {
                match crate::discover::database::quarantine_corrupt_path(path) {
                    Ok(backup) => {
                        tracing::warn!(
                            path = %path.display(),
                            backup = %backup.display(),
                            err = %err,
                            "corrupt peer database detected; moved aside and recreating fresh"
                        );
                        Self::open(path)
                    }
                    Err(qerr) => {
                        tracing::warn!(
                            path = %path.display(),
                            err = %err,
                            quarantine_err = %qerr,
                            "failed to quarantine corrupt peer database"
                        );
                        Err(err)
                    }
                }
            }
            Err(err) => Err(err),
        }
    }

    pub fn close(&self) -> Result<(), P2pError> {
        self.db.close().map_err(P2pError::Db)
    }

    /// Upserts a peer that completed a Zenon handshake (`peerDB.recordConnected`).
    pub fn record_connected(&self, id: &PeerId, addrs: &[Multiaddr], origin: Option<&Multiaddr>) {
        self.record_connected_raw(&id.to_bytes(), addrs, origin);
    }

    pub(crate) fn record_connected_raw(
        &self,
        key: &[u8],
        addrs: &[Multiaddr],
        origin: Option<&Multiaddr>,
    ) {
        let mut inner = self.mu.lock();
        let now = system_time_to_unix((inner.now)());
        let existing = self.get_raw(key);
        let created = existing.is_none();
        let mut rec = existing.unwrap_or(PeerDbRecord {
            version: PEER_DB_VERSION,
            addrs: Vec::new(),
            last_seen: now,
            fail_count: 0,
            first_seen: now,
            origin: String::new(),
        });

        let dialable = dedup_addr_strings(addrs);
        if !dialable.is_empty() {
            rec.addrs = dialable;
        }
        let obs = observed_origin(origin);
        if !obs.is_empty() {
            rec.origin = obs;
        }
        rec.last_seen = now;
        rec.fail_count = 0;
        self.put_raw(key, &rec);

        if created {
            inner.new_since_expire += 1;
            if inner.new_since_expire >= PEER_DB_MAX_RECORDS {
                self.expire_locked(&mut inner);
            }
        }
    }

    /// Increments the consecutive dial-failure counter for a known peer (`peerDB.recordDialFail`).
    pub fn record_dial_fail(&self, id: &PeerId) {
        let _inner = self.mu.lock();
        let key = id.to_bytes();
        if let Some(mut rec) = self.get_raw(&key) {
            rec.fail_count += 1;
            self.put_raw(&key, &rec);
        }
    }

    /// Returns up to `n` (or all if `n == 0`) warm-bootstrap candidates grouped by observed
    /// origin and interleaved round-robin (`peerDB.seeds`).
    pub fn seeds(&self, n: usize) -> Vec<AddrInfo> {
        let inner = self.mu.lock();
        let cutoff = system_time_to_unix((inner.now)()) - PEER_DB_MAX_AGE.as_secs() as i64;

        struct Candidate {
            info: AddrInfo,
            last_seen: i64,
            group: String,
        }

        let mut cands = Vec::new();
        let mut bad_keys = Vec::new();
        {
            let mut it = self.db.new_raw_iterator(&[]);
            while it.next() {
                let (Some(k), Some(v)) = (it.key(), it.value()) else {
                    continue;
                };
                let rec: PeerDbRecord = match serde_json::from_slice::<PeerDbRecord>(v) {
                    Ok(r) if r.version == PEER_DB_VERSION => r,
                    _ => {
                        bad_keys.push(k.to_vec());
                        continue;
                    }
                };
                if rec.last_seen < cutoff
                    || rec.fail_count > PEER_DB_MAX_FAIL_COUNT
                    || rec.addrs.is_empty()
                {
                    continue;
                }
                let Ok(pid) = PeerId::from_bytes(k) else {
                    bad_keys.push(k.to_vec());
                    continue;
                };
                let addrs: Vec<Multiaddr> = rec
                    .addrs
                    .iter()
                    .filter_map(|s| s.parse::<Multiaddr>().ok())
                    .collect();
                if addrs.is_empty() {
                    continue;
                }
                let group = record_group(&rec);
                cands.push(Candidate {
                    info: AddrInfo { id: pid, addrs },
                    last_seen: rec.last_seen,
                    group,
                });
            }
            it.release();
        }
        for key in bad_keys {
            let _ = self.db.delete(&key);
        }

        cands.sort_by_key(|a| std::cmp::Reverse(a.last_seen));

        let mut groups: HashMap<String, Vec<Candidate>> = HashMap::new();
        let mut group_order: Vec<String> = Vec::new();
        for c in cands {
            if !groups.contains_key(&c.group) {
                group_order.push(c.group.clone());
            }
            groups.entry(c.group.clone()).or_default().push(c);
        }

        let mut out = Vec::new();
        loop {
            if n > 0 && out.len() >= n {
                break;
            }
            let mut progressed = false;
            for key in &group_order {
                if n > 0 && out.len() >= n {
                    break;
                }
                if let Some(remaining) = groups.get_mut(key) {
                    if !remaining.is_empty() {
                        out.push(remaining.remove(0).info);
                        progressed = true;
                    }
                }
            }
            if !progressed {
                break;
            }
        }
        out
    }

    /// Expires aged/failed/invalid records and evicts survivors down to [`PEER_DB_MAX_RECORDS`]
    /// (`peerDB.expire`).
    pub fn expire(&self) {
        let mut inner = self.mu.lock();
        self.expire_locked(&mut inner);
    }

    fn expire_locked(&self, inner: &mut PeerDbInner) {
        inner.new_since_expire = 0;

        #[derive(Clone)]
        struct Kept {
            key: Vec<u8>,
            group: String,
            first_seen: i64,
            last_seen: i64,
        }

        let now_secs = system_time_to_unix((inner.now)());
        let cutoff = now_secs - PEER_DB_MAX_AGE.as_secs() as i64;

        let mut survivors = Vec::new();
        let mut to_delete = Vec::new();
        {
            let mut it = self.db.new_raw_iterator(&[]);
            while it.next() {
                let (Some(k), Some(v)) = (it.key(), it.value()) else {
                    continue;
                };
                if let Ok(rec) = serde_json::from_slice::<PeerDbRecord>(v) {
                    if rec.version == PEER_DB_VERSION
                        && rec.last_seen >= cutoff
                        && rec.fail_count <= PEER_DB_MAX_FAIL_COUNT
                    {
                        survivors.push(Kept {
                            key: k.to_vec(),
                            group: record_group(&rec),
                            first_seen: rec.first_seen,
                            last_seen: rec.last_seen,
                        });
                        continue;
                    }
                }
                to_delete.push(k.to_vec());
            }
            it.release();
        }
        for key in to_delete {
            let _ = self.db.delete(&key);
        }

        if survivors.len() <= PEER_DB_MAX_RECORDS {
            return;
        }
        let mut excess = survivors.len() - PEER_DB_MAX_RECORDS;

        // Tier 1: newcomers (first_seen != 0 && first_seen > tenure_cutoff), newest first.
        let tenure_cutoff = now_secs - PEER_DB_TENURE.as_secs() as i64;
        let mut newcomers = Vec::new();
        let mut established = Vec::new();
        for k in survivors {
            if k.first_seen != 0 && k.first_seen > tenure_cutoff {
                newcomers.push(k);
            } else {
                established.push(k);
            }
        }

        newcomers.sort_by(|a, b| {
            b.first_seen
                .cmp(&a.first_seen)
                .then_with(|| a.last_seen.cmp(&b.last_seen))
                .then_with(|| a.key.cmp(&b.key))
        });

        for k in newcomers {
            if excess == 0 {
                return;
            }
            let _ = self.db.delete(&k.key);
            excess -= 1;
        }

        // Tier 2: established records, from largest origin group, oldest lastSeen first.
        let evicts_before = |a: &Kept, b: &Kept| {
            a.last_seen
                .cmp(&b.last_seen)
                .then_with(|| a.key.cmp(&b.key))
        };

        let mut groups: HashMap<String, Vec<Kept>> = HashMap::new();
        for k in established {
            groups.entry(k.group.clone()).or_default().push(k);
        }
        let mut group_keys: Vec<String> = groups.keys().cloned().collect();
        group_keys.sort();
        for members in groups.values_mut() {
            members.sort_by(evicts_before);
        }

        while excess > 0 {
            let mut victim_idx: Option<usize> = None;
            for (i, gkey) in group_keys.iter().enumerate() {
                let members = &groups[gkey];
                if members.is_empty() {
                    continue;
                }
                let replace = match victim_idx {
                    None => true,
                    Some(v) => {
                        let v_members = &groups[&group_keys[v]];
                        members.len() > v_members.len()
                            || (members.len() == v_members.len()
                                && evicts_before(&members[0], &v_members[0]).is_lt())
                    }
                };
                if replace {
                    victim_idx = Some(i);
                }
            }
            let Some(v) = victim_idx else {
                return;
            };
            let vkey = &group_keys[v];
            let evicted = groups.get_mut(vkey).unwrap().remove(0);
            let _ = self.db.delete(&evicted.key);
            excess -= 1;
        }
    }

    pub fn record(&self, id: &PeerId) -> Option<PeerDbRecord> {
        let _inner = self.mu.lock();
        self.get_raw(&id.to_bytes())
    }

    fn get_raw(&self, key: &[u8]) -> Option<PeerDbRecord> {
        let data = self.db.get(key).ok()?;
        let rec: PeerDbRecord = serde_json::from_slice(&data).ok()?;
        (rec.version == PEER_DB_VERSION).then_some(rec)
    }

    fn put_raw(&self, key: &[u8], rec: &PeerDbRecord) {
        let Ok(data) = serde_json::to_vec(rec) else {
            return;
        };
        if let Err(err) = self.db.put(key, &data) {
            tracing::warn!(reason = %err, "peer database write failed");
        }
    }

    #[cfg(test)]
    pub(crate) fn set_clock(&self, clock: ClockFn) {
        self.mu.lock().now = clock;
    }

    #[cfg(test)]
    pub(crate) fn put_raw_bytes(&self, key: &[u8], val: &[u8]) {
        self.db.put(key, val).unwrap();
    }

    #[cfg(test)]
    pub(crate) fn get_raw_bytes(&self, key: &[u8]) -> Result<Vec<u8>, zenon_common::db::DbError> {
        self.db.get(key)
    }

    #[cfg(test)]
    pub(crate) fn record_raw(&self, key: &[u8]) -> Option<PeerDbRecord> {
        let _g = self.mu.lock();
        self.get_raw(key)
    }

    #[cfg(test)]
    pub(crate) fn count_records(&self) -> usize {
        let _g = self.mu.lock();
        let mut it = self.db.new_raw_iterator(&[]);
        let mut n = 0;
        while it.next() {
            n += 1;
        }
        it.release();
        n
    }
}

/// Buckets an observed origin IP into a diversity group (`subnetKey`):
/// - IPv4 (and IPv4-mapped IPv6) by `/16` (`"4:a.b"`)
/// - IPv6 by `/48` (`"6:<12-hex>"`)
/// - `None` as `"unobserved"`
pub fn subnet_key(ip: Option<IpAddr>) -> String {
    match ip {
        None => UNOBSERVED_GROUP.to_owned(),
        Some(IpAddr::V4(v4)) => {
            let o = v4.octets();
            format!("4:{}.{}", o[0], o[1])
        }
        Some(IpAddr::V6(v6)) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                let o = v4.octets();
                return format!("4:{}.{}", o[0], o[1]);
            }
            let o = v6.octets();
            format!("6:{}", hex::encode(&o[..6]))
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
    use k256::ecdsa::SigningKey;
    use rand::rngs::OsRng;

    use super::*;
    use crate::libp2p::identity::peer_id_from_ecdsa;

    fn must_addr(s: &str) -> Multiaddr {
        s.parse().unwrap()
    }

    fn rand_peer_id() -> PeerId {
        peer_id_from_ecdsa(&SigningKey::random(&mut OsRng)).unwrap()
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

    fn open_test_peerdb() -> (tempfile::TempDir, Arc<PeerDb>, Arc<Mutex<SystemTime>>) {
        let dir = tempfile::tempdir().unwrap();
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
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("peerdb");
        let pid = rand_peer_id();
        let addr = must_addr("/ip4/10.1.2.3/tcp/35995");

        {
            let d = PeerDb::open(&path).unwrap();
            d.record_connected(&pid, std::slice::from_ref(&addr), Some(&addr));
            let seeds = d.seeds(0);
            assert_eq!(seeds.len(), 1);
            assert_eq!(seeds[0].id, pid);
            assert_eq!(seeds[0].addrs, vec![addr.clone()]);

            // Empty addrs refresh keeps previously stored addrs.
            d.record_connected(&pid, &[], Some(&addr));
            assert_eq!(d.seeds(0)[0].addrs, vec![addr.clone()]);

            // Foreign record deleted on sight.
            let foreign = b"/peers/addrs/legacy-pstoreds-entry";
            d.put_raw_bytes(foreign, b"not-our-json");
            let seeds = d.seeds(0);
            assert_eq!(seeds.len(), 1);
            assert!(matches!(
                d.get_raw_bytes(foreign),
                Err(zenon_common::db::DbError::NotFound)
            ));

            // Fail count pruning & reset on reconnect.
            for _ in 0..=PEER_DB_MAX_FAIL_COUNT {
                d.record_dial_fail(&pid);
            }
            assert!(d.seeds(0).is_empty());
            d.record_connected(&pid, std::slice::from_ref(&addr), Some(&addr));
            assert_eq!(d.seeds(0).len(), 1);

            // Unknown peer ignored on dial fail.
            d.record_dial_fail(&rand_peer_id());
            assert_eq!(d.seeds(0).len(), 1);

            d.close().unwrap();
        }

        // Survives reopen!
        {
            let d2 = PeerDb::open(&path).unwrap();
            let seeds = d2.seeds(0);
            assert_eq!(seeds.len(), 1);
            assert_eq!(seeds[0].id, pid);
            d2.close().unwrap();
        }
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

    /// Ports of `peerdb_eviction_test.go` (write-path trigger, newcomer-first eviction,
    /// largest-group established eviction, tenure boundary, deterministic ties).
    #[test]
    fn peerdb_two_tier_eviction_and_tenure_boundary() {
        // 1. Write-path trigger at PEER_DB_MAX_RECORDS new records (refreshes don't count).
        {
            let (_dir, d, _clock) = open_test_peerdb();
            for i in 0..PEER_DB_MAX_RECORDS {
                record_direct_raw(&d, &syn_key(i % 64, i), &subnet_addr(i % 64, i));
            }
            assert_eq!(d.count_records(), PEER_DB_MAX_RECORDS);
            for i in PEER_DB_MAX_RECORDS..(2 * PEER_DB_MAX_RECORDS - 1) {
                record_direct_raw(&d, &syn_key(i % 64, i), &subnet_addr(i % 64, i));
            }
            assert_eq!(d.count_records(), 2 * PEER_DB_MAX_RECORDS - 1);
            // Refreshes must NOT trigger expire.
            for i in 0..200 {
                record_direct_raw(&d, &syn_key(i % 64, i), &subnet_addr(i % 64, i));
            }
            assert_eq!(d.count_records(), 2 * PEER_DB_MAX_RECORDS - 1);
            // The 2*cap-th insert triggers expire back down to cap!
            let idx = 2 * PEER_DB_MAX_RECORDS - 1;
            record_direct_raw(&d, &syn_key(idx % 64, idx), &subnet_addr(idx % 64, idx));
            assert_eq!(d.count_records(), PEER_DB_MAX_RECORDS);
            d.close().unwrap();
        }

        // 2. Spoofed-subnet newcomer burst evicts itself before any established peer.
        {
            let (_dir, d, clock) = open_test_peerdb();
            let mut dense = Vec::new();
            for i in 0..1500 {
                let k = syn_key(1, i);
                record_direct_raw(&d, &k, &subnet_addr(1, i));
                dense.push(k);
            }
            let mut spread = Vec::new();
            for i in 0..500 {
                let k = syn_key(2, i);
                record_direct_raw(&d, &k, &wide_addr(i));
                spread.push(k);
            }
            establish(&clock);

            let mut burst = Vec::new();
            for i in 0..100 {
                advance(&clock, Duration::from_secs(1));
                let k = syn_key(9, i);
                record_direct_raw(&d, &k, &[must_addr(&format!("/ip4/203.{i}.0.1/tcp/35995"))]);
                burst.push(k);
            }
            d.expire();
            assert_eq!(d.count_records(), PEER_DB_MAX_RECORDS);
            assert_eq!(
                dense.iter().filter(|k| d.record_raw(k).is_some()).count(),
                1500
            );
            assert_eq!(
                spread.iter().filter(|k| d.record_raw(k).is_some()).count(),
                500
            );
            assert_eq!(
                burst.iter().filter(|k| d.record_raw(k).is_some()).count(),
                0
            );
            d.close().unwrap();
        }

        // 3. Established peers evicted from largest origin group first, oldest lastSeen first.
        {
            let (_dir, d, clock) = open_test_peerdb();
            let sizes = [(1usize, 1010usize), (2, 810), (3, 400), (4, 10)];
            let mut members: HashMap<usize, Vec<Vec<u8>>> = HashMap::new();
            for &(g, sz) in &sizes {
                for i in 0..sz {
                    advance(&clock, Duration::from_secs(1));
                    let k = syn_key(g, i);
                    record_direct_raw(&d, &k, &subnet_addr(g, i));
                    members.entry(g).or_default().push(k);
                }
            }
            establish(&clock);
            d.expire();
            assert_eq!(d.count_records(), PEER_DB_MAX_RECORDS);
            let cnt = |g: usize| {
                members[&g]
                    .iter()
                    .filter(|k| d.record_raw(k).is_some())
                    .count()
            };
            assert_eq!(cnt(3), 400);
            assert_eq!(cnt(4), 10);
            let (a, b) = (cnt(1), cnt(2));
            assert_eq!(a + b, 1820 - 230);
            assert!((a as isize - b as isize).abs() <= 1);
            d.close().unwrap();
        }

        // 4. Tenure boundary: < 24h is newcomer, >= 24h is established.
        for (age, want_established) in [
            (PEER_DB_TENURE - Duration::from_secs(1), false),
            (PEER_DB_TENURE, true),
            (PEER_DB_TENURE + Duration::from_secs(1), true),
        ] {
            let (_dir, d, clock) = open_test_peerdb();
            let probe = syn_key(5, 0);
            record_direct_raw(&d, &probe, &subnet_addr(5, 0));
            advance(&clock, age);
            let now_secs = system_time_to_unix(*clock.lock());
            for i in 0..PEER_DB_MAX_RECORDS {
                let raw = serde_json::to_vec(&PeerDbRecord {
                    version: PEER_DB_VERSION,
                    addrs: dedup_addr_strings(&subnet_addr(1, i)),
                    last_seen: now_secs,
                    fail_count: 0,
                    first_seen: 0,
                    origin: String::new(),
                })
                .unwrap();
                d.put_raw_bytes(&syn_key(1, i), &raw);
            }
            d.expire();
            assert_eq!(
                d.record_raw(&probe).is_some(),
                want_established,
                "age={age:?}"
            );
            d.close().unwrap();
        }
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
        let pid = PeerId::random();
        d.put_raw_bytes(&pid.to_bytes(), go_json.as_bytes());

        // Expire & seeds must NOT delete the valid Go-written record.
        d.expire();
        let rec = d
            .record_raw(&pid.to_bytes())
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
    fn peerdb_corrupt_dir_is_quarantined_and_recreated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("peerdb");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("version"), b"corrupt-garbage-not-fjall").unwrap();

        let pdb = PeerDb::open_or_recover(&path)
            .expect("corrupt PeerDb must be quarantined and recreated fresh");
        let pid = rand_peer_id();
        let addr = must_addr("/ip4/10.2.3.4/tcp/35995");
        pdb.record_connected(&pid, std::slice::from_ref(&addr), Some(&addr));
        assert_eq!(pdb.seeds(0).len(), 1);
        pdb.close().unwrap();

        let quarantined: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("peerdb.corrupt-")
            })
            .collect();
        assert_eq!(quarantined.len(), 1, "corrupt dir should be quarantined");
    }

    #[test]
    fn locked_peerdb_returns_error_without_quarantine_and_preserves_data() {
        let dir = tempfile::tempdir().unwrap();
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
        let quarantined: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert!(
            quarantined.is_empty(),
            "locked PeerDb must NEVER be quarantined"
        );

        pdb1.close().unwrap();
        drop(pdb1);

        // Reopen confirms stored peer record is intact.
        let pdb2 = PeerDb::open_or_recover(&path).unwrap();
        let seeds = pdb2.seeds(0);
        assert_eq!(seeds.len(), 1);
        assert_eq!(seeds[0].id, pid);
        pdb2.close().unwrap();
    }
}
