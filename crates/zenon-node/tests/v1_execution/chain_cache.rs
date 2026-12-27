//! A node whose chain cache is lost, behind its chain or of another chain makes it again when it
//! starts (go-zenon-v1 `ChainCache.Init`, `internal/chain/cache/cache.go`). The cache of a node that
//! imported the same chain without a break is the measure, byte for byte.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use zenon_chain::{Chain, ChainError, Genesis};
use zenon_common::cancel::CancellationToken;
use zenon_common::fs_lock::ScratchDir;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Hash, HashHeight};
use zenon_nom::MomentumTransaction;
use zenon_store::{
    encode_cache_value, height_by_hash_key, HeightLog, HeightLogConfig, HeightRecord,
    HeightRecordRef, Patch, RedbEngine, StateBackend, StateSnapshot, StoreConfig, StoreError,
    TableId, VersionedStore, WriteBatch, FRONTIER_IDENTIFIER_KEY,
};

use super::{slot, FOREIGN};

/// The momentums of a chain that go-zenon-v1 made, with the changes of each.
pub(super) struct Recorded {
    genesis: Arc<dyn Genesis>,
    pub(super) params: Arc<ProtocolParams>,
    momentums: Vec<MomentumTransaction>,
}

/// It has sporks, fused plasma, and accounts whose old entries are pruned.
pub(super) static RECORDED: LazyLock<Recorded> =
    LazyLock::new(|| Recorded::load("random_all_sporks"));

impl Recorded {
    pub(super) fn load(name: &str) -> Self {
        let recorded = super::Chain::load(name);
        let node = recorded.start();
        let momentums = recorded.momentums().map(|(wire, detailed)| {
            node.import(wire, slot(&detailed)).expect("a momentum");
            let id = detailed.momentum.identifier();
            let changes = node.chain.momentum_pool().get_momentum_patch(id);
            MomentumTransaction::new(detailed.momentum, changes.expect("its changes"))
                .with_account_blocks(detailed.account_blocks)
        });
        let momentums = momentums.collect();
        let genesis = node.chain.momentum_pool().genesis().cloned();
        Self {
            genesis: genesis.expect("genesis"),
            params: Arc::clone(&node.params),
            momentums,
        }
    }

    pub(super) fn height(&self) -> u64 {
        1 + self.momentums.len() as u64
    }

    pub(super) fn id(&self, height: u64) -> HashHeight {
        if height == 1 {
            return self.genesis.get_genesis_momentum().identifier();
        }
        self.above(height - 1)[0].momentum.identifier()
    }

    /// The momentums above `height`.
    pub(super) fn above(&self, height: u64) -> &[MomentumTransaction] {
        &self.momentums[usize::try_from(height - 1).unwrap()..]
    }

    pub(super) fn chain(&self, store: VersionedStore) -> Arc<Chain> {
        self.chain_with(store, &self.params)
    }

    fn chain_with(&self, store: VersionedStore, params: &Arc<ProtocolParams>) -> Arc<Chain> {
        Chain::with_params(
            store,
            "chain-cache",
            true,
            Some(Arc::clone(&self.genesis)),
            Arc::clone(params),
        )
    }

    /// Runs `with` on the chain in `dir`, from the start of the node to its end.
    fn run(&self, dir: &Path, with: impl FnOnce(&Chain)) {
        self.start(dir, &self.params, with)
            .expect("the node starts");
    }

    /// The same for a node that may not start.
    fn start(
        &self,
        dir: &Path,
        params: &Arc<ProtocolParams>,
        with: impl FnOnce(&Chain),
    ) -> Result<(), ChainError> {
        let store = VersionedStore::open_redb(dir, StoreConfig::default()).expect("the store");
        let chain = self.chain_with(store, params);
        let started = chain.init();
        if started.is_ok() {
            with(&chain);
        }
        chain.stop().expect("stop");
        started
    }

    /// Adds the momentums above the frontier, up to `height`.
    pub(super) fn extend(&self, chain: &Chain, height: u64) {
        let insert = chain.acquire_insert("extend");
        let store = chain.get_frontier_momentum_store().expect("a store");
        let from = store.identifier().expect("the frontier").height;
        for next in self.above(from) {
            if next.momentum.height > height {
                break;
            }
            let added = chain.add_momentum_transaction(&insert, next.clone());
            added.expect("a momentum");
        }
    }

    /// A node that got the chain up to `height` without a break.
    fn synced(&self, height: u64) -> ScratchDir {
        let dir = ScratchDir::new("chain-cache").expect("a folder");
        self.run(dir.path(), |chain| self.extend(chain, height));
        dir
    }

    /// The caches that such a node has at `heights`, which go up.
    fn caches_at<const N: usize>(&self, heights: [u64; N]) -> [Cache; N] {
        let dir = ScratchDir::new("chain-cache").expect("a folder");
        heights.map(|height| {
            self.run(dir.path(), |chain| self.extend(chain, height));
            Cache::read(dir.path())
        })
    }
}

pub(super) type Rows = Vec<(Vec<u8>, Vec<u8>)>;

/// `ChainCache` and `ChainCacheRb` as they are on disk.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Cache(pub(super) [Rows; 2]);

const TABLES: [TableId; 2] = [TableId::ChainCache, TableId::ChainCacheRb];

impl Cache {
    pub(super) fn read(dir: &Path) -> Self {
        let engine = RedbEngine::open(dir, 1 << 20).expect("the database");
        let snapshot = engine.snapshot().expect("a snapshot");
        Self(TABLES.map(|table| {
            let rows = snapshot.range(table, &[], &[]).expect("a table");
            rows.collect::<Result<_, _>>().expect("the rows")
        }))
    }

    /// Replaces what `dir` has.
    pub(super) fn write(&self, dir: &Path) {
        let old = Self::read(dir);
        let mut batch = WriteBatch::new();
        for ((table, old), new) in TABLES.into_iter().zip(&old.0).zip(&self.0) {
            for (key, _) in old {
                batch.delete(table, key.clone());
            }
            for (key, value) in new {
                batch.put(table, key.clone(), value.clone());
            }
        }
        let engine = RedbEngine::open(dir, 1 << 20).expect("the database");
        engine.commit_batch(batch).expect("a commit");
    }

    pub(super) fn with_frontier(mut self, raw: Option<Vec<u8>>) -> Self {
        assert_eq!(self.0[0][0].0, FRONTIER_IDENTIFIER_KEY);
        match raw {
            Some(raw) => self.0[0][0].1 = raw,
            None => drop(self.0[0].remove(0)),
        }
        self
    }

    fn rows_at(&self, prefix: &[u8]) -> usize {
        let keys = self.0[0].iter().map(|(key, _)| key);
        keys.filter(|key| key.starts_with(prefix)).count()
    }

    #[track_caller]
    fn check(&self, dir: &Path, what: &str) {
        let found = Self::read(dir);
        for (table, (found, want)) in TABLES.iter().zip(found.0.iter().zip(&self.0)) {
            let differ = found.iter().zip(want).find(|(found, want)| found != want);
            assert_eq!(differ, None, "{what}: {table:?}");
            assert_eq!(found.len(), want.len(), "{what}: rows of {table:?}");
        }
    }
}

pub(super) fn stored(hash: Hash, height: u64) -> Option<Vec<u8>> {
    let id = HashHeight::new(hash, height);
    Some(encode_cache_value(&id.serialize()))
}

#[test]
fn a_start_makes_a_lost_lagging_or_wrong_chain_cache_again() {
    let recorded = &*RECORDED;
    let height = recorded.height();
    let dir = recorded.synced(height);
    let dir = dir.path();
    let straight = Cache::read(dir);
    // The chain has something of everything that the cache keeps, and more than one window of it.
    for prefix in [[3, 0], [3, 1], [4, 0]] {
        assert!(straight.rows_at(&prefix) > 1, "{prefix:?}");
    }
    assert_eq!(straight.0[1].len(), 100);

    let empty = Cache([Vec::new(), Vec::new()]);
    let [first, behind_a_window, before, behind] =
        recorded.caches_at([1, height - 140, height - 41, height - 40]);
    let other = Hash::new(b"another chain");
    let cases = [
        ("everything is lost", empty),
        ("it is behind by less than a window", behind.clone()),
        ("it is behind by more than a window", behind_a_window),
        ("it is at height 1", first),
        ("its frontier is lost", straight.clone().with_frontier(None)),
        (
            "it is on another chain at the same height",
            straight.clone().with_frontier(stored(other, height)),
        ),
        (
            "it is behind on another chain",
            behind.with_frontier(stored(other, height - 40)),
        ),
        (
            "it has the hash of another height",
            before.with_frontier(stored(recorded.id(height - 40).hash, height - 41)),
        ),
        (
            "its frontier is no value of the cache",
            straight.clone().with_frontier(Some(vec![9, 9])),
        ),
        (
            "its frontier is no identifier",
            straight
                .clone()
                .with_frontier(Some(encode_cache_value(&[0xff; 7]))),
        ),
    ];
    for (what, damaged) in cases {
        damaged.write(dir);
        recorded.run(dir, |_| ());
        straight.check(dir, what);
    }
}

/// The inverses of the last heights are there again, too.
#[test]
fn a_chain_cache_made_again_follows_a_deep_reorg_right_away() {
    let recorded = &*RECORDED;
    let height = recorded.height();
    let fork = height - 30;
    let [behind, at_fork, straight] = recorded.caches_at([height - 40, fork, height]);
    let dir = recorded.synced(height);
    let dir = dir.path();
    for (what, damaged) in [
        ("lost", straight.clone().with_frontier(None)),
        ("behind", behind),
    ] {
        damaged.write(dir);
        recorded.run(dir, |chain| {
            let insert = chain.acquire_insert("reorg");
            let gone = chain.rollback_to(&insert, recorded.id(fork));
            gone.expect("a reorg");
        });
        assert!(Cache::read(dir).0[0] == at_fork.0[0], "{what}: at the fork");
        recorded.run(dir, |chain| recorded.extend(chain, height));
        straight.check(dir, what);
    }
}

#[test]
fn a_start_makes_a_chain_cache_again_that_is_ahead() {
    let recorded = &*RECORDED;
    let height = recorded.height();
    let [ahead] = recorded.caches_at([height]);
    // Up to 100 heights it could go back. It does so if it can follow a reorg of 30 then.
    for (behind, inverses) in [
        (1, 99),
        (69, 31),
        (70, 30),
        (71, 100),
        (100, 100),
        (150, 100),
    ] {
        let dir = recorded.synced(height - behind);
        let mut straight = Cache::read(dir.path());
        straight.0[1].drain(..100 - inverses);
        ahead.write(dir.path());
        recorded.run(dir.path(), |_| ());
        straight.check(dir.path(), &format!("ahead by {behind}"));

        recorded.run(dir.path(), |chain| {
            let insert = chain.acquire_insert("reorg");
            let fork = height - behind - 30;
            let gone = chain.rollback_to(&insert, recorded.id(fork));
            gone.expect("a reorg");
        });
    }

    // Also if the chain says that it has its momentum: it can only go on below the frontier.
    let dir = recorded.synced(height - 2);
    let dir = dir.path();
    recorded.run(dir, |chain| {
        let insert = chain.acquire_insert("extend");
        let last = &recorded.above(height - 2)[0];
        let mut changes = last.changes.clone().expect("its changes");
        let above = height_by_hash_key(recorded.id(height).hash);
        changes.put(&above, &height.to_be_bytes());
        let last = MomentumTransaction::new(last.momentum.clone(), changes);
        let added = chain.add_momentum_transaction(&insert, last);
        added.expect("a momentum");
    });
    let mut straight = Cache::read(dir);
    ahead.write(dir);
    recorded.run(dir, |_| ());
    straight.0[1].remove(0);
    straight.check(dir, "ahead, with its momentum");
}

/// It goes back only if it has every inverse, and if they lead to the momentum of the chain.
#[test]
fn a_chain_cache_that_can_not_go_back_is_made_again() {
    let recorded = &*RECORDED;
    let height = recorded.height();
    let [ahead] = recorded.caches_at([height]);
    let dir = recorded.synced(height - 10);
    let dir = dir.path();
    let straight = Cache::read(dir);
    // The inverses of the last ten heights are the last ten rows.
    let with = |row: usize, change: &dyn Fn(&mut Rows, usize)| {
        let mut cache = ahead.clone();
        change(&mut cache.0[1], 100 - row);
        cache
    };
    let restores = |id: HashHeight| {
        let mut patch = Patch::new();
        patch.put(FRONTIER_IDENTIFIER_KEY, &id.serialize());
        patch.dump()
    };
    let other = HashHeight::new(Hash::new(b"another chain"), height - 10);
    for (what, damaged) in [
        ("no inverse", with(5, &|rows, at| drop(rows.remove(at)))),
        (
            "half an inverse",
            with(5, &|rows, at| rows[at].1.truncate(5)),
        ),
        ("no frontier", with(5, &|rows, at| rows[at].1.clear())),
        (
            "another height",
            with(5, &|rows, at| {
                rows[at].1 = restores(recorded.id(height - 4))
            }),
        ),
        (
            "another chain",
            with(10, &|rows, at| rows[at].1 = restores(other)),
        ),
    ] {
        damaged.write(dir);
        recorded.run(dir, |_| ());
        straight.check(dir, what);
    }
}

/// `znnd rollback` can leave a chain cache at the frontier that has fewer inverses than a reorg may
/// need, if it is killed.
#[test]
fn a_chain_cache_without_the_inverses_of_a_reorg_is_made_again() {
    let recorded = &*RECORDED;
    let height = recorded.height();
    let dir = recorded.synced(height);
    let dir = dir.path();
    let straight = Cache::read(dir);
    for (left, made_again) in [(0, true), (29, true), (30, false), (99, false)] {
        let mut short = straight.clone();
        short.0[1].drain(..100 - left);
        short.write(dir);
        recorded.run(dir, |_| ());
        let expected = if made_again { &straight } else { &short };
        expected.check(dir, &format!("with {left} inverses"));
    }
}

/// A chain has fewer inverses than a window then, or only its genesis.
#[test]
fn a_start_makes_the_chain_cache_of_a_short_chain_again() {
    let recorded = &*RECORDED;
    let [first, behind, ahead] = recorded.caches_at([1, 30, 90]);
    let empty = Cache([Vec::new(), Vec::new()]);
    for (height, damaged) in [
        (1, vec![("lost", &empty), ("ahead", &ahead)]),
        (
            60,
            vec![
                ("lost", &empty),
                ("at height 1", &first),
                ("behind", &behind),
                ("ahead", &ahead),
            ],
        ),
    ] {
        let dir = recorded.synced(height);
        let straight = Cache::read(dir.path());
        assert_eq!(straight.0[1].len() as u64, height);
        for (what, cache) in damaged {
            cache.write(dir.path());
            recorded.run(dir.path(), |_| ());
            straight.check(dir.path(), &format!("{what}, at height {height}"));
        }
    }
}

/// A chain that went back to nothing leaves a chain cache that is ahead. The genesis begins a new
/// one, whatever is there.
#[test]
fn the_genesis_has_a_chain_cache_of_its_own() {
    let recorded = &*RECORDED;
    let [first, ahead] = recorded.caches_at([1, 60]);
    for (what, cache) in [
        ("ahead", ahead.clone()),
        ("lost", ahead.clone().with_frontier(None)),
        ("no identifier", ahead.with_frontier(Some(vec![9, 9]))),
    ] {
        let dir = recorded.synced(60);
        let dir = dir.path();
        let store = VersionedStore::open_redb(dir, StoreConfig::default());
        store.expect("the store").pop_nom_to(0).expect("a rollback");
        cache.write(dir);
        recorded.run(dir, |_| ());
        first.check(dir, what);
    }
}

/// The index of the sporks reads since when each of them is active, so it has to come after.
#[test]
fn the_sporks_are_active_since_the_heights_of_the_chain_cache_made_again() {
    let recorded = &*RECORDED;
    let height = recorded.height();
    let dir = recorded.synced(height);
    let dir = dir.path();
    let sporks = |chain: &Chain| -> Vec<_> {
        let index = chain.spork_index();
        let active = (1..=height).map(|height| index.enforced_spork_ids_at(height));
        active.collect()
    };
    let mut before = Vec::new();
    recorded.run(dir, |chain| before = sporks(chain));
    assert!(before[0].is_empty() && !before[1].is_empty());

    // The cache of a chain on which the same sporks became active later.
    let mut later = Cache::read(dir).with_frontier(stored(Hash::new(b"another chain"), height));
    let mut moved = 0;
    for (key, _) in &mut later.0[0] {
        if key.starts_with(&[4, 0]) && key.ends_with(&1_u64.to_be_bytes()) {
            let at = key.len() - 8;
            key[at..].copy_from_slice(&200_u64.to_be_bytes());
            moved += 1;
        }
    }
    assert!(moved >= before[1].len());
    later.write(dir);
    recorded.run(dir, |chain| assert!(sporks(chain) == before));
}

/// A node that has to stop on this chain leaves it alone, as go-zenon-v1 `NewMomentumPool` does.
#[test]
fn a_node_without_an_active_spork_does_not_touch_the_chain_cache() {
    let recorded = &*RECORDED;
    let height = recorded.height();
    let dir = recorded.synced(height);
    let dir = dir.path();
    let mut unknown = Vec::new();
    recorded.run(dir, |chain| {
        unknown = chain.spork_index().enforced_spork_ids_at(height);
    });
    let mut params = ProtocolParams::clone(&recorded.params);
    assert!(params.implemented_sporks.remove(&unknown[0]));

    let lost = Cache::read(dir).with_frontier(None);
    lost.write(dir);
    let err = recorded.start(dir, &Arc::new(params), |_| ()).unwrap_err();
    assert!(
        matches!(&err, ChainError::UnimplementedSporks { spork_ids, .. } if *spork_ids == unknown[..1]),
        "{err}"
    );
    lost.check(dir, "it is as it was");
}

/// Puts `record` in the place of the one that the history has. The heights above it stay.
pub(super) fn replace(dir: &Path, record: &HeightRecord) {
    let history = HeightLog::open_with(dir, HeightLogConfig::default()).expect("the history");
    let above = (record.height + 1..=history.tip_height()).map(|at| history.read_record(at));
    let above: Vec<_> = above.collect::<Result<_, _>>().expect("the records");
    let pop = history.pop_above(record.height - 1, history.removed_records());
    pop.expect("a shorter history");
    let records = std::iter::once(record).chain(&above);
    let records: Vec<_> = records
        .map(|record| HeightRecordRef {
            height: record.height,
            momentum: &record.momentum,
            patch: &record.patch,
            rollback: &record.rollback,
        })
        .collect();
    history.append_batch(&records).expect("the history");
}

/// Changes a byte of the history, as a bad disk does. Doing it twice takes it back.
pub(super) fn flip(dir: &Path, record: &HeightRecord) {
    let files = std::fs::read_dir(dir.join("history")).expect("the history");
    for file in files {
        let path = file.expect("a file").path();
        let mut bytes = std::fs::read(&path).expect("a file");
        let record = &record.patch[4..];
        if let Some(at) = bytes.windows(record.len()).position(|w| w == record) {
            bytes[at - 1] ^= 1;
            return std::fs::write(&path, bytes).expect("a file");
        }
    }
    panic!("no such record");
}

#[test]
fn a_momentum_that_can_not_be_read_ends_the_start() {
    let recorded = &*RECORDED;
    let height = recorded.height();
    let [behind, straight] = recorded.caches_at([height - 40, height]);
    let dir = recorded.synced(height);
    let dir = dir.path();
    let history = HeightLog::open_with(dir, HeightLogConfig::default()).expect("the history");
    let good = history.read_record(height - 2).expect("a record");
    drop(history);

    let with_momentum = |momentum: &[u8]| HeightRecord {
        momentum: momentum.to_vec(),
        ..good.clone()
    };
    let half_a_patch = HeightRecord {
        patch: good.patch[..good.patch.len() - 3].to_vec(),
        ..good.clone()
    };
    for (what, bad) in [
        (
            "invalid hash: invalid DeProto - nil hash proto",
            Some(with_momentum(&[])),
        ),
        (
            "protobuf decode error: protobuf: unexpected EOF",
            Some(with_momentum(&good.momentum[..20])),
        ),
        (
            "store corruption: patch: record length exceeds input",
            Some(half_a_patch),
        ),
        // A bad disk.
        (
            "storage corruption: height log: crc32c mismatch at height 258",
            None,
        ),
    ] {
        behind.write(dir);
        match &bad {
            Some(bad) => replace(dir, bad),
            None => flip(dir, &good),
        }
        let err = recorded.start(dir, &recorded.params, |_| ()).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("node: init MomentumPool: can't rebuild the chain cache at height 258: {what}")
        );
        // Once it can be read again, the next start goes on.
        match &bad {
            Some(_) => replace(dir, &good),
            None => flip(dir, &good),
        }
        recorded.run(dir, |_| ());
        straight.check(dir, what);
    }
}

/// `znnd rollback` can be interrupted. What is there stays.
#[test]
fn a_rebuild_that_is_cancelled_goes_on_later() {
    let recorded = &*RECORDED;
    let height = recorded.height();
    let [behind, straight] = recorded.caches_at([height - 40, height]);
    let dir = recorded.synced(height);
    let dir = dir.path();
    let lost = straight.clone().with_frontier(None);
    let empty = Cache([Vec::new(), Vec::new()]);
    for (what, damaged, kept) in [("behind", &behind, &behind), ("lost", &lost, &empty)] {
        damaged.write(dir);
        for cancelled in [true, false] {
            let store = VersionedStore::open_redb(dir, StoreConfig::default());
            let chain = recorded.chain(store.expect("the store"));
            let cancel = CancellationToken::new();
            if cancelled {
                cancel.cancel();
            }
            let insert = chain.acquire_insert("align");
            let aligned = chain.momentum_pool().align_chain_cache(&insert, &cancel);
            insert.unlock();
            chain.stop().expect("stop");
            drop(chain);
            if cancelled {
                assert_eq!(aligned.unwrap_err().to_string(), "context canceled");
                kept.check(dir, what);
            } else {
                aligned.expect("the cache");
                straight.check(dir, what);
            }
        }
    }
}

/// Commits what it is allowed to and fails then, as a disk that is full or gone.
struct Stops {
    engine: RedbEngine,
    allowed: usize,
    commits: AtomicUsize,
}

impl StateBackend for Stops {
    fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
        self.engine.snapshot()
    }

    fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
        if self.commits.fetch_add(1, Ordering::SeqCst) >= self.allowed {
            return Err(StoreError::Io(std::io::Error::other("no space")));
        }
        self.engine.commit_batch(batch)
    }
}

/// Starts and stops a node that can commit `allowed` times. Returns how often it did.
fn start_with_commits(dir: &Path, allowed: usize) -> (usize, Result<(), ChainError>) {
    let cfg = StoreConfig::default();
    let backend = Arc::new(Stops {
        engine: RedbEngine::open(dir, cfg.redb_cache_bytes).expect("the database"),
        allowed,
        commits: AtomicUsize::new(0),
    });
    let history = HeightLog::open_with(dir, HeightLogConfig::default()).expect("the history");
    let store = VersionedStore::from_parts_in_dir(
        Arc::clone(&backend) as Arc<dyn StateBackend>,
        Arc::new(history),
        Some(dir),
        cfg,
    );
    let chain = RECORDED.chain(store.expect("the store"));
    let started = chain.init();
    // It repeats the error of the store.
    let _ = chain.stop();
    (backend.commits.load(Ordering::SeqCst).min(allowed), started)
}

#[test]
fn a_rebuild_that_was_cut_off_goes_on_at_the_next_start() {
    let recorded = &*RECORDED;
    let height = recorded.height();
    let dir = recorded.synced(height);
    let dir = dir.path();
    let straight = Cache::read(dir);
    assert_eq!(height, 260);
    let (commits, started) = start_with_commits(dir, usize::MAX);
    started.expect("the node starts");
    assert_eq!(commits, 0, "a cache at the frontier is left alone");

    let other = stored(Hash::new(b"another chain"), height);
    let wrong = straight.clone().with_frontier(other);
    wrong.write(dir);
    let (all, started) = start_with_commits(dir, usize::MAX);
    started.expect("the node starts");
    straight.check(dir, "without a break");
    assert_eq!(
        all, 4,
        "two tables are emptied, then 256 and 4 momentums added"
    );

    for allowed in 0..all {
        wrong.write(dir);
        let (commits, started) = start_with_commits(dir, allowed);
        assert_eq!(commits, allowed);
        let err = started.expect_err("it can't finish").to_string();
        assert!(err.contains("no space"), "{err}");
        let (rest, started) = start_with_commits(dir, usize::MAX);
        started.expect("the node starts");
        straight.check(dir, &format!("cut off after {allowed} commits"));
        if allowed == all - 1 {
            assert_eq!(rest, 1, "it does not begin again");
        }
    }
}

/// In one momentum of this chain a contract send takes the height of another block of the same momentum.
/// The node starts with a chain cache to make again, and goes back below this momentum, all the same.
#[test]
fn a_block_that_lost_its_place_stops_no_start_and_no_rollback() {
    let recorded = Recorded::load(FOREIGN);
    let height = recorded.height();
    let dir = recorded.synced(height);
    let dir = dir.path();
    let straight = Cache::read(dir);
    let mut lost = Vec::new();
    recorded.run(dir, |chain| {
        let store = chain.get_frontier_momentum_store().expect("a store");
        for momentum in recorded.momentums.iter().map(|next| &next.momentum) {
            let mut headers = momentum.content.iter();
            if headers.any(|header| store.get_account_block(*header).unwrap().is_none()) {
                lost.push(momentum.height);
            }
        }
    });
    let before = lost.first().expect("such a momentum") - 1;

    Cache([Vec::new(), Vec::new()]).write(dir);
    recorded.run(dir, |_| ());
    straight.check(dir, "the start");

    recorded.run(dir, |chain| {
        let insert = chain.acquire_insert("rollback");
        let gone = chain.rollback_to(&insert, recorded.id(before));
        gone.expect("a rollback");
    });
    let [at_fork] = recorded.caches_at([before]);
    assert!(Cache::read(dir).0[0] == at_fork.0[0], "after the rollback");
    recorded.run(dir, |chain| recorded.extend(chain, height));
    straight.check(dir, "the way back");
}
