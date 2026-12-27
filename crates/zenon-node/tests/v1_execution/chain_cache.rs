//! A node whose chain cache is lost, behind its chain or of another chain makes it again when it
//! starts (go-zenon-v1 `ChainCache.Init`, `internal/chain/cache/cache.go`). The cache of a node that
//! imported the same chain without a break is the measure, byte for byte.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use zenon_chain::{Chain, ChainError, Genesis};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Hash, HashHeight};
use zenon_nom::MomentumTransaction;
use zenon_store::{
    encode_cache_value, HeightLog, HeightLogConfig, RedbEngine, StateBackend, StateSnapshot,
    StoreConfig, StoreError, TableId, VersionedStore, WriteBatch, FRONTIER_IDENTIFIER_KEY,
};

use super::{slot, FOREIGN};

/// The momentums of a chain that go-zenon-v1 made, with the changes of each.
struct Recorded {
    genesis: Arc<dyn Genesis>,
    params: Arc<ProtocolParams>,
    momentums: Vec<MomentumTransaction>,
}

/// It has sporks, fused plasma, and accounts whose old entries are pruned.
static RECORDED: LazyLock<Recorded> = LazyLock::new(|| Recorded::load("random_all_sporks"));

impl Recorded {
    fn load(name: &str) -> Self {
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

    fn height(&self) -> u64 {
        1 + self.momentums.len() as u64
    }

    fn id(&self, height: u64) -> HashHeight {
        self.above(height - 1)[0].momentum.identifier()
    }

    /// The momentums above `height`.
    fn above(&self, height: u64) -> &[MomentumTransaction] {
        &self.momentums[usize::try_from(height - 1).unwrap()..]
    }

    fn chain(&self, store: VersionedStore) -> Arc<Chain> {
        Chain::with_params(
            store,
            "chain-cache",
            true,
            Some(Arc::clone(&self.genesis)),
            Arc::clone(&self.params),
        )
    }

    /// Runs `with` on the chain in `dir`, from the start of the node to its end.
    fn run(&self, dir: &Path, with: impl FnOnce(&Chain)) {
        let store = VersionedStore::open_redb(dir, StoreConfig::default()).expect("the store");
        let chain = self.chain(store);
        let started = chain.init();
        if started.is_ok() {
            with(&chain);
        }
        chain.stop().expect("stop");
        started.expect("the node starts");
    }

    /// Adds the momentums above the frontier, up to `height`.
    fn extend(&self, chain: &Chain, height: u64) {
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

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

/// `ChainCache` and `ChainCacheRb` as they are on disk.
#[derive(Clone, Debug, PartialEq)]
struct Cache([Rows; 2]);

const TABLES: [TableId; 2] = [TableId::ChainCache, TableId::ChainCacheRb];

impl Cache {
    fn read(dir: &Path) -> Self {
        let engine = RedbEngine::open(dir, 1 << 20).expect("the database");
        let snapshot = engine.snapshot().expect("a snapshot");
        Self(TABLES.map(|table| {
            let rows = snapshot.range(table, &[], &[]).expect("a table");
            rows.collect::<Result<_, _>>().expect("the rows")
        }))
    }

    /// Replaces what `dir` has.
    fn write(&self, dir: &Path) {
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

    fn with_frontier(mut self, raw: Option<Vec<u8>>) -> Self {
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

fn stored(hash: Hash, height: u64) -> Option<Vec<u8>> {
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
    for behind in [1, 150] {
        let dir = recorded.synced(height - behind);
        let straight = Cache::read(dir.path());
        ahead.write(dir.path());
        recorded.run(dir.path(), |_| ());
        straight.check(dir.path(), &format!("ahead by {behind}"));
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
