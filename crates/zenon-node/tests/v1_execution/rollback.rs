//! `znnd rollback` (go-zenon-v1 `internal/node/rollback_test.go`). The node that got the same chain
//! only up to the new height is the measure, byte for byte.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use zenon_chain::Chain;
use zenon_common::cancel::CancellationToken;
use zenon_common::fs_lock::{DirLock, ScratchDir};
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Hash, HashHeight};
use zenon_consensus::storage::{PREFIX_ELECTION_RESULT, PREFIX_EPOCH_POINT, PREFIX_PERIOD_POINT};
use zenon_consensus::{Consensus, ConsensusImpl};
use zenon_node::node::config::Config;
use zenon_node::node::errors::NodeError;
use zenon_node::node::rollback::{
    rollback, CacheAction, RollbackFailure, RollbackOptions, RollbackResult, RollbackTarget,
};
use zenon_nom::{Momentum, MomentumTransaction};
use zenon_store::{
    entry_by_height_key, height_by_hash_key, HeightLog, HeightLogConfig, HeightRecord, Patch,
    RedbEngine, StateBackend, StoreConfig, TableId, UnchangedStore, VersionedStore, WriteBatch,
    FRONTIER_IDENTIFIER_KEY,
};

use super::chain_cache::{flip, replace, stored, Cache, Recorded, Rows, RECORDED};
use super::FOREIGN;

/// Every file below a directory, with when it was written and what is in it.
pub(super) type Files = BTreeMap<PathBuf, (SystemTime, Vec<u8>)>;

pub(super) fn files(dir: &Path) -> Files {
    fn read(root: &Path, dir: &Path, found: &mut Files) {
        for entry in std::fs::read_dir(dir).expect("a folder") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                read(root, &path, found);
            } else {
                let written = path.metadata().and_then(|file| file.modified());
                let bytes = std::fs::read(&path).expect("a file");
                let name = path.strip_prefix(root).expect("a path").to_path_buf();
                found.insert(name, (written.expect("a time"), bytes));
            }
        }
    }
    let mut found = Files::new();
    read(dir, dir, &mut found);
    found
}

/// A data directory with `files`.
pub(super) fn data_dir(files: &Files) -> ScratchDir {
    let dir = ScratchDir::new("rollback").expect("a folder");
    for (name, (_, bytes)) in files {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("a folder");
        std::fs::write(path, bytes).expect("a file");
    }
    dir
}

/// All that the store says. What only this storage engine has is not in it.
#[derive(Clone, PartialEq)]
pub(super) struct State {
    frontier: HashHeight,
    chain: Rows,
    cache: Rows,
    inverses: Rows,
    pub(super) points: Rows,
    elections: Rows,
}

/// A chain cache that holds nothing.
const EMPTY: Cache = Cache([Vec::new(), Vec::new()]);

impl State {
    pub(super) fn read(dir: &Path) -> Self {
        let store = UnchangedStore::open(&dir.join("nom"), StoreConfig::default());
        let store = store.expect("the store").expect("a store");
        let view = store.view().expect("a view");
        let rows = |table| -> Rows {
            let rows = view.range(table, &[], &[]).expect("a table");
            rows.collect::<Result<_, _>>().expect("the rows")
        };
        let consensus = rows(TableId::Consensus).into_iter();
        let (elections, points) = consensus.partition(|(key, _)| key[0] == PREFIX_ELECTION_RESULT);
        Self {
            frontier: store.frontier(),
            chain: rows(TableId::NomState),
            cache: rows(TableId::ChainCache),
            inverses: rows(TableId::ChainCacheRb),
            points,
            elections,
        }
    }

    fn without_cache(mut self) -> Self {
        self.cache.clear();
        self.inverses.clear();
        self
    }

    /// Election results stay, also those of momentums that are gone: their key is a hash.
    #[track_caller]
    fn check(&self, dir: &Path, what: &str) {
        let found = Self::read(dir);
        assert_eq!(found.frontier, self.frontier, "{what}");
        for (table, found, want) in [
            ("chain", &found.chain, &self.chain),
            ("cache", &found.cache, &self.cache),
            ("inverses", &found.inverses, &self.inverses),
            ("points", &found.points, &self.points),
        ] {
            let differ = found.iter().zip(want).find(|(found, want)| found != want);
            assert_eq!(differ, None, "{what}: {table}");
            assert_eq!(found.len(), want.len(), "{what}: rows of {table}");
        }
    }
}

impl Recorded {
    /// Runs a node with a consensus on the data in `dir`.
    fn run_node(&self, dir: &Path, with: impl FnOnce(&Chain)) {
        let nom = dir.join("nom");
        std::fs::create_dir_all(&nom).expect("a folder");
        let store = VersionedStore::open_redb(&nom, StoreConfig::default()).expect("the store");
        let chain = self.chain(store);
        let params = Arc::clone(&self.params);
        chain.init().expect("the chain starts");
        let consensus = ConsensusImpl::from_chain_with_params(Arc::clone(&chain), params, true);
        consensus.init().expect("the consensus");
        chain.start().expect("the chain starts");
        consensus.start().expect("the consensus starts");
        with(&chain);
        consensus.stop().expect("stop");
        chain.stop().expect("stop");
    }

    fn options(&self, target: RollbackTarget) -> RollbackOptions {
        RollbackOptions {
            params: Arc::clone(&self.params),
            ..RollbackOptions::new(target)
        }
    }
}

fn run(dir: &Path, with: impl FnOnce(&Chain)) {
    RECORDED.run_node(dir, with);
}

/// How many momentums the rollbacks below take back.
const DEPTHS: [u64; 9] = [150, 101, 100, 80, 71, 70, 60, 30, 1];

/// The data directory of a node with a whole chain, and what it had said at the heights that the
/// tests go back to.
struct Full {
    recorded: &'static Recorded,
    files: Files,
    states: BTreeMap<u64, State>,
}

static FULL: LazyLock<Full> = LazyLock::new(|| {
    let depths = DEPTHS.map(|depth| RECORDED.height() - depth);
    Full::of(&RECORDED, [1, 5].into_iter().chain(depths))
});

impl Full {
    /// `heights` go up.
    fn of(recorded: &'static Recorded, heights: impl IntoIterator<Item = u64>) -> Self {
        let dir = ScratchDir::new("rollback").expect("a folder");
        let mut states = BTreeMap::new();
        for height in heights.into_iter().chain([recorded.height()]) {
            recorded.run_node(dir.path(), |chain| recorded.extend(chain, height));
            states.insert(height, State::read(dir.path()));
        }
        Self {
            recorded,
            files: files(dir.path()),
            states,
        }
    }

    /// What a rollback of the whole chain to `target` says in the end.
    fn result(&self, dir: &Path, target: u64, cache: (CacheAction, u64)) -> RollbackResult {
        let height = self.recorded.height();
        let points = |height| self.states[&height].points.len();
        RollbackResult {
            data_path: config(dir).data_path,
            from: self.recorded.id(height),
            target: self.recorded.id(target),
            current: self.recorded.id(target),
            chunks_completed: (height - target).div_ceil(256),
            dry_run: false,
            no_op: false,
            compact_targets: Vec::new(),
            cache_action: cache.0,
            cache_from: height,
            cache_to: cache.1,
            consensus_pruned: points(height) > points(target),
        }
    }
}

fn config(dir: &Path) -> Config {
    Config {
        data_path: dir.to_str().expect("a path").into(),
        ..Config::default()
    }
}

fn options(target: RollbackTarget) -> RollbackOptions {
    RECORDED.options(target)
}

fn to(height: u64) -> RollbackOptions {
    options(RollbackTarget::Height(height))
}

fn go(dir: &Path, options: RollbackOptions) -> Result<RollbackResult, RollbackFailure> {
    rollback(&CancellationToken::new(), &config(dir), options)
}

fn result(dir: &Path, target: u64, cache: (CacheAction, u64)) -> RollbackResult {
    FULL.result(dir, target, cache)
}

/// go-zenon-v1 `TestRollbackEndToEndStateBalancesConsensusAndRestart`,
/// `TestRollbackDeepExceedingCacheWindowResetAndRebuild` and
/// `TestRollbackDryRunLeavesAllDBBytesIdentical`.
#[track_caller]
fn check_depths(full: &Full, depths: &[u64]) {
    let recorded = full.recorded;
    let height = recorded.height();
    let to = |target| recorded.options(RollbackTarget::Height(target));
    for &blocks in depths {
        let target = height - blocks;
        let what = format!("{blocks} back");
        let dir = data_dir(&full.files);
        let dir = dir.path();
        let before = files(dir);
        let straight = &full.states[&target];
        let (cache, state) = match blocks {
            0..=100 => {
                let mut state = straight.clone();
                // What a reorg may need is there. It takes making the cache again if it was not.
                let below_the_window = |height: u64| height.saturating_sub(100) as usize;
                let gone = below_the_window(height) - below_the_window(target);
                state.inverses.drain(..if blocks <= 70 { gone } else { 0 });
                assert!(state.inverses.len() as u64 >= target.min(30));
                ((CacheAction::Popped, target), state)
            }
            _ => ((CacheAction::Reset, 0), straight.clone().without_cache()),
        };
        let expected = full.result(dir, target, cache);

        let plan = RollbackOptions {
            dry_run: true,
            ..to(target)
        };
        let planned = RollbackResult {
            current: expected.from,
            chunks_completed: 0,
            dry_run: true,
            ..expected.clone()
        };
        assert_eq!(go(dir, plan).expect("a plan"), planned, "{what}");
        let mut after = files(dir);
        assert_eq!(
            after.remove(Path::new(".lock")).map(|lock| lock.1),
            Some(Vec::new())
        );
        assert!(after == before, "{what}: the plan changed a file");

        let done = go(dir, recorded.options(RollbackTarget::Blocks(blocks))).expect("a rollback");
        assert_eq!(done, expected, "{what}");
        state.check(dir, &what);
        let elections = &full.states[&height].elections;
        assert!(
            State::read(dir).elections == *elections,
            "{what}: elections"
        );

        // Again, there is nothing to do.
        let before = files(dir);
        let again = go(dir, to(target)).expect("a rollback");
        let (cache_action, at) = match blocks {
            0..=100 => (CacheAction::AlreadyAligned, target),
            _ => (CacheAction::Unchanged, 0),
        };
        let nothing = RollbackResult {
            from: expected.target,
            chunks_completed: 0,
            no_op: true,
            cache_action,
            cache_from: at,
            cache_to: at,
            consensus_pruned: false,
            ..expected
        };
        assert_eq!(again, nothing, "{what}");
        assert!(files(dir) == before, "{what}");

        // The node starts there. It can follow a reorg, and get the chain again.
        recorded.run_node(dir, |chain| {
            let store = chain.get_frontier_momentum_store().expect("a store");
            assert_eq!(
                store.identifier().expect("the frontier"),
                recorded.id(target)
            );
            if target > 30 {
                let insert = chain.acquire_insert("reorg");
                let fork = recorded.id(target - 30);
                chain.rollback_to(&insert, fork).expect("a reorg");
            }
        });
        recorded.run_node(dir, |chain| recorded.extend(chain, height));
        full.states[&height].check(dir, &format!("{what} and on"));
    }
}

#[test]
fn a_short_rollback_leaves_what_a_node_has_that_never_went_further() {
    check_depths(&FULL, &[1, 30, 60]);
}

#[test]
fn a_rollback_by_a_window_of_the_cache_leaves_what_a_node_has_that_never_went_further() {
    check_depths(&FULL, &[70, 71, 100]);
}

#[test]
fn a_long_rollback_leaves_what_a_node_has_that_never_went_further() {
    check_depths(&FULL, &[101, 150, RECORDED.height() - 1]);
}

/// go-zenon-v1 `TestRollbackCachePrefixPreservedAndDivergedReset`, and the part about the chain
/// cache of `TestRollbackEmptyCacheAndConsensusDirs`.
#[test]
fn a_chain_cache_that_can_not_go_back_stays_or_is_emptied_or_is_made_again() {
    let height = RECORDED.height();
    let target = height - 100;
    let whole = data_dir(&FULL.files);
    let ahead = Cache::read(&whole.path().join("nom"));
    go(whole.path(), to(height - 150)).expect("a rollback");
    run(whole.path(), |_| ());
    let behind = Cache::read(&whole.path().join("nom"));
    let other = Hash::new(b"another chain");
    let mut hole = ahead.clone();
    hole.0[1].remove(50);
    let straight = &FULL.states[&target];
    use CacheAction::{KeptPrefix, Reset, Unchanged};
    for (what, cache, at, action) in [
        ("behind", behind.clone(), height - 150, KeptPrefix),
        ("lost", ahead.clone().with_frontier(None), 0, Unchanged),
        // go-zenon-v1 `planCacheAction` asks for the height first.
        (
            "at height 0 of another chain",
            ahead.clone().with_frontier(stored(other, 0)),
            0,
            Unchanged,
        ),
        ("without an inverse", hole, height, Reset),
        (
            "at the same height of another chain",
            ahead.clone().with_frontier(stored(other, target)),
            target,
            Reset,
        ),
        (
            "behind on another chain",
            behind.with_frontier(stored(other, height - 150)),
            height - 150,
            Reset,
        ),
    ] {
        for rebuild_cache in [false, true] {
            let what = format!("{what}, rebuild: {rebuild_cache}");
            let dir = data_dir(&FULL.files);
            let dir = dir.path();
            let nom = dir.join("nom");
            cache.write(&nom);
            let before = files(dir);
            let (action, cache_to) = match action {
                _ if rebuild_cache => (CacheAction::Rebuilt, target),
                KeptPrefix => (action, at),
                _ => (action, 0),
            };
            let expected = RollbackResult {
                cache_from: at,
                ..result(dir, target, (action, cache_to))
            };
            let options = |dry_run| RollbackOptions {
                rebuild_cache,
                dry_run,
                ..to(target)
            };
            let planned = go(dir, options(true)).expect("a plan");
            assert_eq!(
                (planned.cache_action, planned.cache_from),
                (action, at),
                "{what}"
            );
            assert_eq!(planned.cache_to, cache_to, "{what}");
            let mut after = files(dir);
            after.remove(Path::new(".lock"));
            assert!(after == before, "{what}");

            let done = go(dir, options(false)).expect("a rollback");
            assert_eq!(done, expected, "{what}");
            match action {
                CacheAction::Rebuilt => straight.check(dir, &what),
                Reset => assert!(Cache::read(&nom) == EMPTY, "{what}"),
                _ => assert!(Cache::read(&nom) == cache, "{what}"),
            }
            run(dir, |_| ());
            straight.check(dir, &what);
        }
    }
}

/// In this chain a contract send can take the place of another block, one of the same momentum or an
/// older one.
static FOREIGN_CHAIN: LazyLock<Recorded> = LazyLock::new(|| Recorded::load(FOREIGN));

/// How many momentums the rollbacks of this chain take back. Those by 27 and by 20 end right below a
/// momentum in which a block takes the place of an older one.
const FOREIGN_DEPTHS: [u64; 8] = [89, 71, 70, 45, 27, 20, 15, 1];

static FOREIGN_FULL: LazyLock<Full> = LazyLock::new(|| {
    let depths = FOREIGN_DEPTHS.map(|depth| FOREIGN_CHAIN.height() - depth);
    Full::of(&FOREIGN_CHAIN, depths)
});

/// The block that lost its place is there again. go-zenon-v1 takes every block for the first one at its
/// height (`IsNomKnownNewKey`, `internal/storage/hotcache.go`), so its rollback leaves the place empty,
/// and then it may refuse momentums that it had before.
#[test]
fn a_rollback_gives_back_the_blocks_whose_places_others_took() {
    let full = &*FOREIGN_FULL;
    let height = FOREIGN_CHAIN.height();
    let replaced = FOREIGN_DEPTHS.map(|depth| {
        let is_block = |key: &[u8]| key.len() == 30 && key[0] == 3 && key[21] == 2;
        let end: BTreeMap<_, _> = full.states[&height].chain.iter().cloned().collect();
        let before = full.states[&(height - depth)].chain.iter();
        let blocks = before.filter(|(key, _)| is_block(key));
        blocks.filter(|(key, block)| end[key] != *block).count()
    });
    assert_eq!(replaced, [2, 2, 2, 2, 2, 1, 0, 0]);
    check_depths(full, &FOREIGN_DEPTHS);
}

/// The chain cache is made from the blocks of all momentums, and some have lost their place.
#[test]
fn a_chain_cache_is_made_again_from_momentums_with_lost_blocks() {
    let full = &*FOREIGN_FULL;
    let height = FOREIGN_CHAIN.height();
    let target = height - 15;
    let whole = data_dir(&full.files);
    let mut hole = Cache::read(&whole.path().join("nom"));
    hole.0[1].remove(80);
    let to = |height| FOREIGN_CHAIN.options(RollbackTarget::Height(height));
    go(whole.path(), to(height - 45)).expect("a rollback");
    let behind = Cache::read(&whole.path().join("nom"));
    use CacheAction::{KeptPrefix, Rebuilt, Reset, Unchanged};
    for (what, cache, at, kept) in [
        ("lost", EMPTY, 0, (Unchanged, 0)),
        ("behind", behind, height - 45, (KeptPrefix, height - 45)),
        ("without an inverse", hole, height, (Reset, 0)),
    ] {
        for (rebuild_cache, done) in [(false, kept), (true, (Rebuilt, target))] {
            let what = format!("{what}, rebuild: {rebuild_cache}");
            let dir = data_dir(&full.files);
            let dir = dir.path();
            cache.write(&dir.join("nom"));
            let options = RollbackOptions {
                rebuild_cache,
                ..to(target)
            };
            let expected = RollbackResult {
                cache_from: at,
                ..full.result(dir, target, done)
            };
            assert_eq!(go(dir, options).expect("a rollback"), expected, "{what}");
            if rebuild_cache {
                full.states[&target].check(dir, &what);
            }
            // The start makes it if the rollback has not.
            FOREIGN_CHAIN.run_node(dir, |_| ());
            full.states[&target].check(dir, &format!("{what}, started"));
            FOREIGN_CHAIN.run_node(dir, |chain| FOREIGN_CHAIN.extend(chain, height));
            full.states[&height].check(dir, &format!("{what} and on"));
        }
    }
}

/// Only the chain cache is worked on if the chain is at the target already.
#[test]
fn a_chain_cache_is_made_again_without_a_rollback() {
    let height = RECORDED.height();
    let dir = data_dir(&FULL.files);
    let dir = dir.path();
    EMPTY.write(&dir.join("nom"));
    let done = go(
        dir,
        RollbackOptions {
            rebuild_cache: true,
            ..to(height)
        },
    );
    let expected = RollbackResult {
        cache_from: 0,
        ..result(dir, height, (CacheAction::Rebuilt, height))
    };
    assert_eq!(done.expect("a rollback"), expected);
    FULL.states[&height].check(dir, "without a rollback");
}

/// The node after a rollback has the points of the periods that are over.
#[test]
fn the_points_of_the_periods_that_are_over_stay() {
    let height = RECORDED.height();
    let points = |height| FULL.states[&height].points.clone();
    let [period, epoch] = [PREFIX_PERIOD_POINT, PREFIX_EPOCH_POINT].map(|prefix| {
        let of = |points: Rows| points.iter().filter(|(key, _)| key[0] == prefix).count();
        (of(points(height)), of(points(height - 100)))
    });
    assert!(period.0 > period.1 && period.1 > 0, "{period:?}");
    assert!(epoch.0 > epoch.1 && epoch.1 > 0, "{epoch:?}");

    // Two momentums of the same period.
    let dir = data_dir(&FULL.files);
    let dir = dir.path();
    let pruned = [100, 101].map(|depth| {
        let done = go(dir, to(height - depth)).expect("a rollback");
        assert!(State::read(dir).points == points(height - depth), "{depth}");
        done.consensus_pruned
    });
    assert_eq!(pruned, [true, false]);
}

/// go-zenon-v1 `TestRollbackCancellationResumesCleanly` and
/// `TestRollbackLateCancelReRunReconcilesAuxAndCompacts`. What is on disk after each chunk is also
/// what a rollback leaves that is killed.
#[test]
fn a_rollback_that_ends_early_goes_on_later() {
    let height = RECORDED.height();
    let target = height - 150;
    for (chunk_size, chunks, last) in [(50, 3, 1), (50, 3, 3), (150, 1, 1)] {
        let what = format!("chunk {last} of {chunks}");
        let reached = height - chunk_size * last;
        let dir = data_dir(&FULL.files);
        let dir = dir.path();
        let options = || RollbackOptions {
            chunk_size,
            rebuild_cache: true,
            compact: true,
            ..to(target)
        };
        let cancel = CancellationToken::new();
        let killed = Arc::new(Mutex::new(None));
        let on_progress = {
            let (cancel, killed, dir) = (cancel.clone(), Arc::clone(&killed), dir.to_path_buf());
            move |so_far: &RollbackResult| {
                assert_eq!(
                    so_far.current.height,
                    height - chunk_size * so_far.chunks_completed
                );
                if so_far.chunks_completed == last {
                    cancel.cancel();
                    *killed.lock().unwrap() = Some(files(&dir));
                }
            }
        };
        let failed = rollback(
            &cancel,
            &config(dir),
            RollbackOptions {
                on_progress: Some(Box::new(on_progress)),
                ..options()
            },
        );
        let failed = failed.unwrap_err();
        assert_eq!(failed.error.to_string(), "context canceled", "{what}");
        let so_far = RollbackResult {
            current: RECORDED.id(reached),
            chunks_completed: last,
            cache_from: 0,
            consensus_pruned: false,
            ..result(dir, target, (CacheAction::Unchanged, 0))
        };
        assert_eq!(failed.reached.as_deref(), Some(&so_far), "{what}");
        assert_eq!(
            (so_far.rolled_back(), so_far.total()),
            (height - reached, 150)
        );

        // Nothing else has gone back.
        let (state, before) = (State::read(dir), &FULL.states[&height]);
        assert!(state.cache == before.cache && state.inverses == before.inverses);
        assert!(state.points == before.points);

        let killed = killed.lock().unwrap().take().expect("the files");
        for (how, files) in [("cancelled", files(dir)), ("killed", killed)] {
            let what = format!("{how} after {what}");
            let straight = &FULL.states[&target];
            // The next start does the rest at the height that the rollback has reached.
            let started = data_dir(&files);
            run(started.path(), |_| ());
            let state = State::read(started.path());
            assert_eq!(state.frontier, RECORDED.id(reached), "{what}");
            if reached == target {
                straight.check(started.path(), &format!("{what}, started"));
            }
            run(started.path(), |chain| RECORDED.extend(chain, height));
            FULL.states[&height].check(started.path(), &format!("{what}, started and on"));

            // And so does the same rollback again.
            let again = data_dir(&files);
            let again = again.path();
            let done = go(again, options()).expect("a rollback");
            let expected = RollbackResult {
                from: so_far.current,
                target: so_far.target,
                current: so_far.target,
                chunks_completed: chunks - last,
                compact_targets: vec!["nom", "cache", "consensus"],
                ..result(again, target, (CacheAction::Rebuilt, target))
            };
            assert_eq!(done, expected, "{what}");
            straight.check(again, &format!("{what}, again"));
            let nothing = go(again, to(target)).expect("a rollback");
            assert!(nothing.no_op && !nothing.consensus_pruned, "{what}");
        }
    }
}

/// What a rollback says after an error is what it has done by then (go-zenon-v1
/// `reconcileCacheAfterRollback`).
#[test]
fn a_chain_cache_that_can_not_be_made_again_is_as_far_as_it_got() {
    let height = RECORDED.height();
    let whole = data_dir(&FULL.files);
    let history = HeightLog::open_with(&whole.path().join("nom"), HeightLogConfig::default());
    let good = history.expect("the history").read_record(50);
    let good = good.expect("a record");
    let half_a_patch = HeightRecord {
        patch: good.patch[..good.patch.len() - 3].to_vec(),
        ..good.clone()
    };
    use CacheAction::{Rebuilt, Unchanged};
    for (blocks, action, reached, step) in [
        (150, Rebuilt, 49, "rebuild ChainCache"),
        (100, Unchanged, 0, "pop ChainCache to 160"),
    ] {
        let target = height - blocks;
        let dir = data_dir(&FULL.files);
        let dir = dir.path();
        with_records(dir, std::slice::from_ref(&half_a_patch));
        let options = || RollbackOptions {
            rebuild_cache: blocks > 100,
            compact: true,
            ..to(target)
        };
        let failed = go(dir, options()).unwrap_err();
        assert_eq!(
            failed.error.to_string(),
            format!(
                "node: {step}: can't rebuild the chain cache at height 50: store corruption: \
                 patch: record length exceeds input"
            )
        );
        let so_far = RollbackResult {
            consensus_pruned: false,
            ..result(dir, target, (action, reached))
        };
        assert_eq!(failed.reached.as_deref(), Some(&so_far));

        with_records(dir, std::slice::from_ref(&good));
        assert_eq!(Cache::read(&dir.join("nom")).0[1].len(), 49);
        run(dir, |_| ());
        FULL.states[&target].check(dir, step);
    }
}

/// go-zenon-v1 `TestRollbackAtTargetCompactResumesAuxCompactionAndSkipsAbsent`.
#[test]
fn the_space_is_given_back_after_a_rollback_and_later() {
    let height = RECORDED.height();
    let size = |dir: &Path| dir.join("nom/state.db").metadata().expect("a file").len();
    let [later, at_once] = [height - 150; 2].map(|_| data_dir(&FULL.files));
    let compact = |blocks: u64| RollbackOptions {
        compact: true,
        ..to(height - blocks)
    };
    // Nothing but the chain goes back by one momentum of the same period.
    go(later.path(), to(height - 100)).expect("a rollback");
    let done = go(later.path(), compact(101)).expect("a rollback");
    assert_eq!(done.compact_targets, ["nom", "cache"]);

    go(later.path(), to(height - 150)).expect("a rollback");
    let before = size(later.path());
    let plan = RollbackOptions {
        dry_run: true,
        ..compact(150)
    };
    let all = ["nom", "cache", "consensus"];
    let planned = go(later.path(), plan).expect("a plan");
    assert_eq!(
        (planned.no_op, planned.compact_targets),
        (false, all.to_vec())
    );
    assert_eq!(size(later.path()), before);
    let done = go(later.path(), compact(150)).expect("a rollback");
    assert_eq!((done.no_op, done.compact_targets), (false, all.to_vec()));
    let done = go(at_once.path(), compact(150)).expect("a rollback");
    assert_eq!(done.compact_targets, all);

    let straight = FULL.states[&(height - 150)].clone();
    let mut in_steps = straight.clone();
    in_steps.inverses.drain(..50);
    for (dir, straight) in [(later, in_steps), (at_once, straight.without_cache())] {
        assert!(size(dir.path()) < before, "{} {before}", size(dir.path()));
        straight.check(dir.path(), "compacted");
        run(dir.path(), |chain| RECORDED.extend(chain, height));
        FULL.states[&height].check(dir.path(), "compacted and on");
    }
}

#[track_caller]
fn refused(dir: &Path, options: RollbackOptions) -> String {
    let failed = go(dir, options).expect_err("a refusal");
    assert!(failed.reached.is_none());
    failed.error.to_string()
}

/// go-zenon-v1 `TestRollbackSafetyGuardsAndErrors`.
#[test]
fn a_directory_without_a_chain_stays_as_it_is() {
    let root = ScratchDir::new("rollback").expect("a folder");
    let root = root.path();
    let none = "node: no chain database found in data directory";
    let quoted = |path: &Path| format!("{path:?}");
    let refused = |dir: &Path| {
        let plan = RollbackOptions {
            dry_run: true,
            ..to(1)
        };
        let [plan, done] = [plan, to(1)].map(|options| refused(dir, options));
        assert_eq!(plan, done);
        done
    };

    let missing = root.join("missing");
    let does_not_exist = format!("{none}: data directory {} does not exist", quoted(&missing));
    assert_eq!(refused(&missing), does_not_exist);
    assert_eq!(files(root), Files::new());
    assert!(!missing.exists());

    let file = root.join("file");
    std::fs::write(&file, b"a file").expect("a file");
    let not_a_directory = |path| format!("{} exists but is not a directory", quoted(path));
    let stat = format!("node: stat data path {}: ", quoted(&file));
    assert_eq!(refused(&file), stat + &not_a_directory(&file));

    // Without a `nom` folder it does not even make the lock file.
    let data = root.join("data");
    let nom = data.join("nom");
    std::fs::create_dir(&data).expect("a folder");
    assert_eq!(
        refused(&data),
        format!("{none}: {} does not exist", quoted(&nom))
    );
    assert_eq!(files(&data), Files::new());
    std::fs::write(&nom, b"a file").expect("a file");
    let stat = format!("node: stat nom db {}: ", quoted(&nom));
    assert_eq!(refused(&data), stat + &not_a_directory(&nom));
    std::fs::remove_file(&nom).expect("a file");

    std::fs::create_dir(&nom).expect("a folder");
    let no_database = format!(
        "{none}: {} is not an initialized redb database",
        quoted(&nom)
    );
    assert_eq!(refused(&data), no_database);
    assert_eq!(files(&nom), Files::new());

    let store = VersionedStore::open_redb(&nom, StoreConfig::default()).expect("a store");
    drop(store);
    let before = files(&nom);
    assert_eq!(refused(&data), "node: nom database is empty (height 0)");
    assert!(files(&nom) == before);
}

#[test]
fn a_target_that_is_none_is_refused() {
    let height = RECORDED.height();
    let dir = data_dir(&FULL.files);
    let dir = dir.path();
    let before = files(&dir.join("nom"));
    let invalid = "node: invalid rollback target";
    let needed = format!("{invalid}: either TargetHeight (>= 1) or Blocks (> 0) is required");
    let too_many = format!("{invalid}: chunk size 65537 exceeds maximum 65536");
    let below = |blocks| {
        format!(
            "{invalid}: cannot roll back {blocks} blocks from height {height} (minimum target \
             height is 1, genesis)"
        )
    };
    let above = |target| {
        format!(
            "node: rollback target height exceeds current frontier height: target={target} \
             frontier={height}"
        )
    };
    let chunk_size = |chunk_size| RollbackOptions {
        chunk_size,
        ..to(1)
    };
    for (options, reason) in [
        (to(0), needed.clone()),
        (options(RollbackTarget::Blocks(0)), needed),
        (chunk_size(65_537), too_many),
        (options(RollbackTarget::Blocks(height)), below(height)),
        (options(RollbackTarget::Blocks(u64::MAX)), below(u64::MAX)),
        (to(height + 1), above(height + 1)),
        (to(u64::MAX), above(u64::MAX)),
    ] {
        assert_eq!(refused(dir, options), reason);
    }

    // Before anything is looked at.
    let cancel = CancellationToken::new();
    cancel.cancel();
    let nowhere = config(Path::new("/nowhere"));
    let failed = rollback(&cancel, &nowhere, to(0)).unwrap_err();
    assert_eq!(failed.error.to_string(), "context canceled");
    assert!(failed.reached.is_none());

    // While a node, or another rollback, has the directory.
    let lock = DirLock::acquire(dir, ".lock").expect("the lock");
    let used = NodeError::DataDirUsed(dir.join(".lock")).to_string();
    for dry_run in [false, true] {
        let options = RollbackOptions { dry_run, ..to(1) };
        assert_eq!(refused(dir, options), used);
    }
    drop(lock);
    // go-zenon-v1 `NewTickerFromParams`: without a length, an epoch lasts a day.
    let params = |node_count, epoch: u64| {
        let mut params = ProtocolParams::clone(&RECORDED.params);
        params.consensus_config.node_count = node_count;
        RollbackOptions {
            params: Arc::new(params.with_epoch_duration(Duration::from_secs(epoch))),
            dry_run: true,
            ..to(height - 100)
        }
    };
    let no_period = "node: rollback compute target tick: election: invalid ticker configuration";
    assert_eq!(refused(dir, params(0, 86_400)), no_period);
    assert!(files(&dir.join("nom")) == before);
    let epoch_points = |state: State| -> Rows {
        let points = state.points.into_iter();
        points
            .filter(|(key, _)| key[0] == PREFIX_EPOCH_POINT)
            .collect()
    };
    assert!(!epoch_points(State::read(dir)).is_empty());
    // The chain has not lasted a day, so no epoch is over.
    for epoch in [0, 86_400] {
        let dir = data_dir(&FULL.files);
        let options = RollbackOptions {
            dry_run: false,
            ..params(30, epoch)
        };
        go(dir.path(), options).expect("a rollback");
        assert_eq!(epoch_points(State::read(dir.path())), Rows::new());
    }

    // go-zenon-v1 `RollbackOptions.ChunkSize`: 0 stands for the default.
    let chunks = |size| {
        let dir = data_dir(&FULL.files);
        let done = go(dir.path(), chunk_size(size)).expect("a rollback");
        done.chunks_completed
    };
    assert_eq!([0, 65_536].map(chunks), [height / 256 + 1, 1]);
}

/// The history of the chain with other records in it, which are whole.
fn with_records(dir: &Path, records: &[HeightRecord]) {
    for record in records {
        replace(&dir.join("nom"), record);
    }
}

fn write_state(dir: &Path, key: &[u8], value: &[u8]) {
    let engine = RedbEngine::open(&dir.join("nom"), 1 << 20).expect("the database");
    let mut batch = WriteBatch::new();
    batch.put(TableId::NomState, key.to_vec(), value.to_vec());
    engine.commit_batch(batch).expect("a commit");
}

/// go-zenon-v1 `TestRollbackPreflightRejectsEmptyAndIncompleteCanonicalInverse...`,
/// `TestRollbackSameHeightRetryRejectsUncertainLogicalFrontier` and the rest of
/// `TestRollbackSafetyGuardsAndErrors`.
#[test]
fn a_chain_that_could_not_go_back_is_not_touched() {
    let height = RECORDED.height();
    let target = height - 20;
    let at = height - 5;
    let record = |at: u64| {
        let dir = data_dir(&FULL.files);
        let history = HeightLog::open_with(&dir.path().join("nom"), HeightLogConfig::default());
        history
            .expect("the history")
            .read_record(at)
            .expect("a record")
    };
    let (good, below, first) = (record(at), record(at - 1), record(1));
    let inverse_of = |frontier: HashHeight, hash: Hash, height: u64| {
        let mut patch = Patch::new();
        patch.put(FRONTIER_IDENTIFIER_KEY, &frontier.serialize());
        patch.delete(&height_by_hash_key(hash));
        patch.delete(&entry_by_height_key(height));
        patch
    };
    let (id, id_below) = (RECORDED.id(at), RECORDED.id(at - 1));
    let with_inverse = |rollback: Vec<u8>| HeightRecord {
        rollback,
        ..good.clone()
    };
    let with_momentum = |of: &HeightRecord, momentum: &[u8]| HeightRecord {
        momentum: momentum.to_vec(),
        ..of.clone()
    };
    let mut restores_what_it_deletes = inverse_of(id_below, id.hash, at);
    restores_what_it_deletes.put(&entry_by_height_key(at), b"again");

    let verification =
        |reason: String| format!("node: pre-flight rollback verification failed: {reason}");
    let corrupt = |what: &str| {
        verification(format!(
            "storage: corrupt patch encoding: canonical rollback patch at height {at} {what}"
        ))
    };
    let incomplete = |frontier: bool, hash: bool, index: bool| {
        corrupt(&format!(
            "missing required frontier/index inverse entries (frontier={frontier} hashIdx={hash} \
             heightIdx={index})"
        ))
    };
    let not_the_next = |height: u64| {
        verification(format!(
            "momentum at height {height} does not follow the one below"
        ))
    };
    let mut other_chain = Momentum::deserialize(&good.momentum).expect("a momentum");
    other_chain.previous_hash = Hash::new(b"another chain");
    let half = &good.momentum[..20];
    let unreadable = "protobuf decode error: protobuf: unexpected EOF";
    for (what, record, reason) in [
        (
            "an empty inverse",
            with_inverse(Vec::new()),
            corrupt("is empty"),
        ),
        (
            "half an inverse",
            with_inverse(good.rollback[..good.rollback.len() - 3].to_vec()),
            verification(format!(
                "store corruption: patch: record length exceeds input: corrupt rollback patch at \
                 height {at}"
            )),
        ),
        (
            "an inverse that leads to another height",
            with_inverse(inverse_of(id, id.hash, at).dump()),
            incomplete(false, true, true),
        ),
        (
            "an inverse that keeps the hash",
            with_inverse(inverse_of(id_below, id_below.hash, at).dump()),
            incomplete(true, false, true),
        ),
        (
            "an inverse that keeps the height",
            with_inverse(inverse_of(id_below, id.hash, at - 1).dump()),
            incomplete(true, true, false),
        ),
        (
            "an inverse that deletes and restores",
            with_inverse(restores_what_it_deletes.dump()),
            incomplete(true, true, false),
        ),
        (
            "half a momentum",
            with_momentum(&good, half),
            verification(unreadable.into()),
        ),
        (
            "the momentum of another height",
            with_momentum(&good, &below.momentum),
            not_the_next(at),
        ),
        (
            "a momentum of another chain",
            with_momentum(&good, &other_chain.serialize().expect("the bytes")),
            not_the_next(at),
        ),
        (
            "half a genesis",
            with_momentum(&first, half),
            format!("node: read height-1 genesis momentum: {unreadable}"),
        ),
        (
            "another genesis",
            with_momentum(&first, &good.momentum),
            "node: height-1 genesis momentum missing from nom store".into(),
        ),
        (
            "half a target",
            with_momentum(&record(target), half),
            format!("node: read target momentum at height {target}: {unreadable}"),
        ),
        (
            "another target",
            with_momentum(&record(target), &good.momentum),
            format!("node: target momentum at height {target} missing from nom store"),
        ),
        (
            "half a frontier",
            with_momentum(&record(height), half),
            format!(
                "chain: canonical state uncertain after failed rollback: read frontier momentum: \
                 {unreadable}"
            ),
        ),
    ] {
        let dir = data_dir(&FULL.files);
        let dir = dir.path();
        with_records(dir, &[record]);
        check_refusal(dir, target, what, &reason);
    }

    let dir = data_dir(&FULL.files);
    flip(&dir.path().join("nom"), &good);
    let crc = format!("store corruption: height log: crc32c mismatch at height {at}");
    check_refusal(dir.path(), target, "a bad disk", &verification(crc));

    // The chain ends with another momentum than the database says.
    let other = HashHeight::new(Hash::new(b"another chain"), height);
    let last = RECORDED.id(height);
    for target in [target, height] {
        let dir = data_dir(&FULL.files);
        write_state(dir.path(), FRONTIER_IDENTIFIER_KEY, &other.serialize());
        let reason = format!(
            "chain: canonical state uncertain after failed rollback: frontier momentum mismatch \
             (got=({height},{}) want=({height},{}))",
            last.hash, other.hash
        );
        check_refusal(dir.path(), target, "another frontier", &reason);
    }
}

#[track_caller]
fn check_refusal(dir: &Path, target: u64, what: &str, reason: &str) {
    let before = files(&dir.join("nom"));
    for dry_run in [true, false] {
        let options = RollbackOptions {
            dry_run,
            rebuild_cache: true,
            compact: true,
            // The first chunk alone would not meet what is wrong.
            chunk_size: 2,
            ..to(target)
        };
        assert_eq!(refused(dir, options), reason, "{what}");
        assert!(files(&dir.join("nom")) == before, "{what}");
    }
}

/// The chain says that the target is at another height.
#[test]
fn a_target_with_another_height_in_the_index_is_refused() {
    let height = RECORDED.height();
    let target = RECORDED.id(height - 1);
    let dir = ScratchDir::new("rollback").expect("a folder");
    run(dir.path(), |chain| {
        RECORDED.extend(chain, height - 1);
        let insert = chain.acquire_insert("extend");
        let last = &RECORDED.above(height - 1)[0];
        let mut changes = last.changes.clone().expect("its changes");
        changes.put(&height_by_hash_key(target.hash), &1_u64.to_be_bytes());
        let last = MomentumTransaction::new(last.momentum.clone(), changes);
        chain
            .add_momentum_transaction(&insert, last)
            .expect("a momentum");
    });
    let reason = format!(
        "node: height-hash metadata mismatch at target height {} (meta=0000000000000001 momentum={})",
        target.height,
        target.hash
    );
    check_refusal(dir.path(), target.height, "the index", &reason);
}
