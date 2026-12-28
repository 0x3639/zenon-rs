//! Takes the chain of a node that does not run back to an earlier momentum (go-zenon-v1
//! `Rollback`, `internal/node/rollback.go`).
//!
//! Everything is looked at before anything is written, in a store that stays as it is. The chain
//! goes back first, in chunks, then the chain cache and the stored consensus points. Each of these
//! steps is one commit or more. After each, the same rollback again does the rest. A node that is
//! started instead goes on at the height that the chain has reached, and brings the chain cache and
//! the points there.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use zenon_chain::cache::{chain_cache_position, CachePosition};
use zenon_chain::{Chain, ChainError};
use zenon_common::cancel::CancellationToken;
use zenon_common::encoding::hex::encode_hex;
use zenon_common::go_fmt::go_quote;
use zenon_common::go_fs::{go_filepath_join, path_error};
use zenon_common::params::{ProtocolParams, DEFAULT_EPOCH_DURATION};
use zenon_common::types::{Hash, HashHeight};
use zenon_consensus::storage::{create_point_key, PREFIX_EPOCH_POINT, PREFIX_PERIOD_POINT};
use zenon_nom::Momentum;
use zenon_store::{
    compact_store, entry_by_height_key, height_by_hash_key, FrontierView, HeightRecord, Patch,
    StoreConfig, TableId, TableWrite, UnchangedStore, VersionedStore, FRONTIER_IDENTIFIER_KEY,
};

use super::config::Config;
use super::errors::NodeError;
use super::node::open_data_dir_lock;
use crate::zenon::config::STORE_DIR_NAME;

/// How many momentums a commit takes back if nobody says otherwise.
pub const DEFAULT_ROLLBACK_CHUNK_SIZE: u64 = 256;

/// The most it may take back: what it writes is in memory first.
pub const MAX_ROLLBACK_CHUNK_SIZE: u64 = 65_536;

/// Where to go back to. Neither number may be 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RollbackTarget {
    /// To this height. Height 1 is the genesis.
    Height(u64),
    /// By so many momentums.
    Blocks(u64),
}

/// Is told how far a rollback is.
pub type OnProgress = Box<dyn FnMut(&RollbackResult) + Send>;

/// What to do (go-zenon-v1 `RollbackOptions`).
pub struct RollbackOptions {
    pub target: RollbackTarget,
    /// Momentums per commit, at most [`MAX_ROLLBACK_CHUNK_SIZE`]. 0 stands for
    /// [`DEFAULT_ROLLBACK_CHUNK_SIZE`].
    pub chunk_size: u64,
    /// Checks and plans everything, but changes nothing.
    pub dry_run: bool,
    /// Brings a chain cache that can't go back to the new height right away. The next start of the
    /// node does it otherwise.
    pub rebuild_cache: bool,
    /// Gives the space of what was deleted back to the file system in the end.
    pub compact: bool,
    /// How long the periods and epochs of the stored consensus points are.
    pub params: Arc<ProtocolParams>,
    /// Called after each chunk.
    pub on_progress: Option<OnProgress>,
}

impl RollbackOptions {
    #[must_use]
    pub fn new(target: RollbackTarget) -> Self {
        Self {
            target,
            chunk_size: DEFAULT_ROLLBACK_CHUNK_SIZE,
            dry_run: false,
            rebuild_cache: false,
            compact: false,
            params: Arc::new(ProtocolParams::default()),
            on_progress: None,
        }
    }

    fn check(&mut self) -> Result<(), NodeError> {
        if matches!(
            self.target,
            RollbackTarget::Height(0) | RollbackTarget::Blocks(0)
        ) {
            return Err(invalid_target(format_args!(
                "either TargetHeight (>= 1) or Blocks (> 0) is required"
            )));
        }
        if self.chunk_size == 0 {
            self.chunk_size = DEFAULT_ROLLBACK_CHUNK_SIZE;
        }
        if self.chunk_size > MAX_ROLLBACK_CHUNK_SIZE {
            return Err(invalid_target(format_args!(
                "chunk size {} exceeds maximum {MAX_ROLLBACK_CHUNK_SIZE}",
                self.chunk_size
            )));
        }
        Ok(())
    }

    fn target_height(&self, frontier: u64) -> Result<u64, NodeError> {
        let height = match self.target {
            RollbackTarget::Height(height) => height,
            RollbackTarget::Blocks(blocks) if blocks >= frontier => {
                return Err(invalid_target(format_args!(
                    "cannot roll back {blocks} blocks from height {frontier} \
                     (minimum target height is 1, genesis)"
                )));
            }
            RollbackTarget::Blocks(blocks) => frontier - blocks,
        };
        if height > frontier {
            return Err(NodeError::Other(format!(
                "node: rollback target height exceeds current frontier height: \
                 target={height} frontier={frontier}"
            )));
        }
        Ok(height)
    }
}

/// What happens to the chain cache (go-zenon-v1 `RollbackCacheAction`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheAction {
    Unchanged,
    AlreadyAligned,
    KeptPrefix,
    Popped,
    Reset,
    Rebuilt,
}

impl CacheAction {
    const fn modifies(self) -> bool {
        matches!(self, Self::Popped | Self::Reset | Self::Rebuilt)
    }
}

impl fmt::Display for CacheAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unchanged => "unchanged",
            Self::AlreadyAligned => "already-aligned",
            Self::KeptPrefix => "kept-prefix",
            Self::Popped => "popped",
            Self::Reset => "reset",
            Self::Rebuilt => "rebuilt",
        })
    }
}

/// What a rollback has done, also if it failed later, or what a dry run says that it would do
/// (go-zenon-v1 `RollbackResult`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RollbackResult {
    pub data_path: String,
    pub from: HashHeight,
    pub target: HashHeight,
    /// Where the chain is now.
    pub current: HashHeight,
    pub chunks_completed: u64,
    pub dry_run: bool,
    /// There was nothing to do.
    pub no_op: bool,
    /// The parts of the store that `compact` is for. Here they are in the same files.
    pub compact_targets: Vec<&'static str>,
    pub cache_action: CacheAction,
    pub cache_from: u64,
    pub cache_to: u64,
    /// Whether consensus points were deleted.
    pub consensus_pruned: bool,
}

impl RollbackResult {
    #[must_use]
    pub const fn rolled_back(&self) -> u64 {
        self.from.height - self.current.height
    }

    #[must_use]
    pub const fn total(&self) -> u64 {
        self.from.height - self.target.height
    }
}

/// Why a rollback failed, and how far it came if it had begun.
#[derive(Debug)]
pub struct RollbackFailure {
    pub error: NodeError,
    pub reached: Option<Box<RollbackResult>>,
}

impl From<NodeError> for RollbackFailure {
    fn from(error: NodeError) -> Self {
        Self {
            error,
            reached: None,
        }
    }
}

fn invalid_target(reason: fmt::Arguments<'_>) -> NodeError {
    NodeError::Other(format!("node: invalid rollback target: {reason}"))
}

fn no_chain_data(reason: fmt::Arguments<'_>) -> NodeError {
    NodeError::Other(format!(
        "node: no chain database found in data directory: {reason}"
    ))
}

fn failed(step: impl fmt::Display) -> impl FnOnce(&dyn fmt::Display) -> NodeError {
    move |err| NodeError::Other(format!("node: {step}: {err}"))
}

fn check_cancelled(cancel: &CancellationToken) -> Result<(), NodeError> {
    if cancel.is_cancelled() {
        return Err(NodeError::Other("context canceled".into()));
    }
    Ok(())
}

/// Takes the chain in the data directory of `config` back. No node may run there. `cancel` ends it
/// between two commits.
pub fn rollback(
    cancel: &CancellationToken,
    config: &Config,
    mut options: RollbackOptions,
) -> Result<RollbackResult, RollbackFailure> {
    check_cancelled(cancel)?;
    options.check()?;
    let mut config = config.clone();
    config.normalize();
    let data_path = &config.data_path;
    // The lock makes the directory if there is none, so a path that is mistyped must not come to it.
    let store_dir = existing_store_dir(data_path)?;
    let _lock = open_data_dir_lock(data_path)?;
    existing_store_dir(data_path)?;

    let (store_dir, cfg) = (Path::new(&store_dir), config.store_config());
    let plan = plan(cancel, data_path, store_dir, cfg, &options)?;
    if plan.result.dry_run || plan.result.no_op {
        return Ok(plan.result);
    }
    let store = open_to_write(cancel, store_dir, cfg)?;
    let mut result = RollbackResult {
        compact_targets: Vec::new(),
        cache_action: CacheAction::Unchanged,
        cache_from: 0,
        cache_to: 0,
        consensus_pruned: false,
        ..plan.result.clone()
    };
    match apply(cancel, store, &plan, &mut options, &mut result).and_then(|()| {
        compact(cancel, store_dir, cfg, &plan.result.compact_targets)?;
        result.compact_targets = plan.result.compact_targets;
        Ok(())
    }) {
        Ok(()) => Ok(result),
        Err(error) => Err(RollbackFailure {
            error,
            reached: Some(Box::new(result)),
        }),
    }
}

/// The directory of the store in `data_path`.
fn existing_store_dir(data_path: &str) -> Result<String, NodeError> {
    let quoted = go_quote(data_path);
    if !is_dir(data_path).map_err(|err| failed(format_args!("stat data path {quoted}"))(&err))? {
        return Err(no_chain_data(format_args!(
            "data directory {quoted} does not exist"
        )));
    }
    let store_dir = go_filepath_join(data_path, STORE_DIR_NAME);
    let quoted = go_quote(&store_dir);
    if !is_dir(&store_dir).map_err(|err| failed(format_args!("stat nom db {quoted}"))(&err))? {
        return Err(no_chain_data(format_args!("{quoted} does not exist")));
    }
    Ok(store_dir)
}

/// go-zenon-v1 `dirExists`.
fn is_dir(path: &str) -> Result<bool, String> {
    match std::fs::metadata(path) {
        Ok(found) if found.is_dir() => Ok(true),
        Ok(_) => Err(format!("{} exists but is not a directory", go_quote(path))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(path_error("stat", Path::new(path), &err).to_string()),
    }
}

fn open_to_write(
    cancel: &CancellationToken,
    store_dir: &Path,
    cfg: StoreConfig,
) -> Result<VersionedStore, NodeError> {
    check_cancelled(cancel)?;
    VersionedStore::open_redb(store_dir, cfg).map_err(|err| failed("open nom redb DB")(&err))
}

struct Plan {
    /// The result if everything goes well, except how far the chain is.
    result: RollbackResult,
    /// Deletes the consensus points that count momentums above the target.
    points: Vec<TableWrite>,
}

/// Checks everything that the rollback relies on, and says what it will do.
fn plan(
    cancel: &CancellationToken,
    data_path: &str,
    store_dir: &Path,
    cfg: StoreConfig,
    options: &RollbackOptions,
) -> Result<Plan, NodeError> {
    let store = UnchangedStore::open(store_dir, cfg)
        .map_err(|err| failed("open nom redb DB (read-only)")(&err))?
        .ok_or_else(|| {
            let dir = go_quote(&store_dir.to_string_lossy());
            no_chain_data(format_args!("{dir} is not an initialized redb database"))
        })?;
    let from = store.frontier();
    if from.height == 0 {
        return Err(NodeError::Other(
            "node: nom database is empty (height 0)".into(),
        ));
    }
    let height = options.target_height(from.height)?;
    let view = store
        .view()
        .map_err(|err| failed("open nom VersionedStore (read-only)")(&err))?;
    check_frontier_momentum(view, from)?;

    let genesis = read_anchor(view, 1, "height-1 genesis momentum", "")?;
    let at = format!(" at height {height}");
    let target = read_anchor(view, height, "target momentum", &at)?;
    if target.hash == Hash::default() {
        return Err(NodeError::Other(format!(
            "node: target momentum{at} has zero hash"
        )));
    }
    check_index(view, &target)?;
    let target_id = target.identifier();
    check_range(cancel, view, target_id)
        .map_err(|err| failed("pre-flight rollback verification failed")(&err))?;

    let (cache_action, cache_from, cache_to) = plan_cache(view, target_id, options.rebuild_cache)?;
    let points = points_from(view, &options.params, &genesis, &target)?;
    let at_target = height == from.height;
    let mut compact_targets = Vec::new();
    if options.compact {
        compact_targets.push("nom");
        if cache_action.modifies() || at_target {
            compact_targets.push("cache");
        }
        if !points.is_empty() || at_target {
            compact_targets.push("consensus");
        }
    }
    let result = RollbackResult {
        data_path: data_path.into(),
        from,
        target: target_id,
        current: from,
        chunks_completed: 0,
        dry_run: options.dry_run,
        no_op: at_target && !cache_action.modifies() && points.is_empty() && !options.compact,
        compact_targets,
        cache_action,
        cache_from,
        cache_to,
        consensus_pruned: !points.is_empty(),
    };
    Ok(Plan { result, points })
}

fn read_momentum(view: &FrontierView, height: u64) -> Result<Option<Momentum>, ChainError> {
    let Some(bytes) = view.read_momentum(height)? else {
        return Ok(None);
    };
    Ok(Some(Momentum::deserialize(&bytes)?))
}

/// The database must end with the momentum it says it does, also if there is nothing to do.
fn check_frontier_momentum(view: &FrontierView, id: HashHeight) -> Result<(), NodeError> {
    let uncertain = NodeError::CanonicalStateUncertain;
    let found = read_momentum(view, id.height)
        .map_err(|err| uncertain(format!("read frontier momentum: {err}")))?
        .map_or(HashHeight::ZERO, |momentum| momentum.identifier());
    if view.frontier() != id || found != id {
        return Err(uncertain(format!(
            "frontier momentum mismatch (got=({},{}) want=({},{}))",
            found.height, found.hash, id.height, id.hash
        )));
    }
    Ok(())
}

fn read_anchor(
    view: &FrontierView,
    height: u64,
    what: &str,
    at: &str,
) -> Result<Momentum, NodeError> {
    read_momentum(view, height)
        .map_err(|err| failed(format_args!("read {what}{at}"))(&err))?
        .filter(|momentum| momentum.height == height)
        .ok_or_else(|| NodeError::Other(format!("node: {what}{at} missing from nom store")))
}

/// The store has no hash for each height as go-zenon-v1 has, but the height of each hash.
fn check_index(view: &FrontierView, target: &Momentum) -> Result<(), NodeError> {
    let (height, hash) = (target.height, target.hash);
    let indexed = view
        .get(TableId::NomState, &height_by_hash_key(hash))
        .map_err(|err| {
            failed(format_args!(
                "read height-hash metadata at target height {height}"
            ))(&err)
        })?;
    if indexed.as_deref() != Some(height.to_be_bytes().as_slice()) {
        let indexed = encode_hex(&indexed.unwrap_or_default());
        return Err(NodeError::Other(format!(
            "node: height-hash metadata mismatch at target height {height} \
             (meta={indexed} momentum={hash})"
        )));
    }
    Ok(())
}

/// Checks that each momentum above `target` follows the one below, and that its inverse takes the
/// chain back to that one.
fn check_range(
    cancel: &CancellationToken,
    view: &FrontierView,
    target: HashHeight,
) -> Result<(), String> {
    let mut below = target;
    while below.height < view.frontier().height {
        let height = below.height + 1;
        if (height - target.height) % 1024 == 1 {
            check_cancelled(cancel).map_err(|err| err.to_string())?;
        }
        let record = view.height_log().read_record(height);
        let record = record.map_err(|err| err.to_string())?;
        let momentum = Momentum::deserialize(&record.momentum).map_err(|err| err.to_string())?;
        if (momentum.height, momentum.previous_hash) != (height, below.hash) {
            return Err(format!(
                "momentum at height {height} does not follow the one below"
            ));
        }
        check_inverse(&record, momentum.hash, below)?;
        below = momentum.identifier();
    }
    if below != view.frontier() {
        return Err("the last momentum is not the frontier of the chain".into());
    }
    Ok(())
}

/// go-zenon-v1 `validateCanonicalNomRollbackPatch`.
fn check_inverse(record: &HeightRecord, hash: Hash, below: HashHeight) -> Result<(), String> {
    let height = record.height;
    let corrupt = |what: fmt::Arguments<'_>| {
        format!(
            "storage: corrupt patch encoding: canonical rollback patch at height {height} {what}"
        )
    };
    if record.rollback.is_empty() {
        return Err(corrupt(format_args!("is empty")));
    }
    let inverse = Patch::from_dump(&record.rollback)
        .map_err(|err| format!("{err}: corrupt rollback patch at height {height}"))?;
    let (by_hash, by_height) = (height_by_hash_key(hash), entry_by_height_key(height));
    let restored = below.serialize();
    let (mut frontier, mut hash_index, mut height_index) = (false, false, false);
    // What comes last counts.
    for (key, value) in inverse.iter() {
        if key == FRONTIER_IDENTIFIER_KEY {
            frontier = value == Some(restored.as_slice());
        } else if key == by_hash {
            hash_index = value.is_none();
        } else if key == by_height {
            height_index = value.is_none();
        }
    }
    if !(frontier && hash_index && height_index) {
        return Err(corrupt(format_args!(
            "missing required frontier/index inverse entries \
             (frontier={frontier} hashIdx={hash_index} heightIdx={height_index})"
        )));
    }
    Ok(())
}

/// go-zenon-v1 `planCacheAction`: what to do, the height of the cache, and the one it will have.
fn plan_cache(
    view: &FrontierView,
    target: HashHeight,
    rebuild: bool,
) -> Result<(CacheAction, u64, u64), NodeError> {
    let (position, cached) = chain_cache_position(view, target)
        .map_err(|err| failed("plan ChainCache reconciliation")(&err))?;
    let (action, to) = match position {
        CachePosition::Aligned => (CacheAction::AlreadyAligned, cached.height),
        CachePosition::Ahead => (CacheAction::Popped, target.height),
        CachePosition::Behind | CachePosition::Empty | CachePosition::Unusable if rebuild => {
            (CacheAction::Rebuilt, target.height)
        }
        CachePosition::Behind => (CacheAction::KeptPrefix, cached.height),
        CachePosition::Empty | CachePosition::Unusable if cached.height == 0 => {
            (CacheAction::Unchanged, 0)
        }
        CachePosition::Empty | CachePosition::Unusable => (CacheAction::Reset, 0),
    };
    Ok((action, cached.height, to))
}

/// Deletes the stored points of the period and the epoch that `target` is in, and of all later
/// ones: they count momentums above it.
fn points_from(
    view: &FrontierView,
    params: &ProtocolParams,
    genesis: &Momentum,
    target: &Momentum,
) -> Result<Vec<TableWrite>, NodeError> {
    let age = target.timestamp_unix.saturating_sub(genesis.timestamp_unix);
    let period = params.consensus_config.tick_duration_sec();
    if period == 0 {
        return Err(failed("rollback compute target tick")(
            &"election: invalid ticker configuration",
        ));
    }
    // go-zenon-v1 `NewTickerFromParams`.
    let epoch = match params.epoch_duration.as_secs() {
        0 => DEFAULT_EPOCH_DURATION.as_secs(),
        epoch => epoch,
    };
    let mut deletes = Vec::new();
    for (prefix, seconds) in [(PREFIX_PERIOD_POINT, period), (PREFIX_EPOCH_POINT, epoch)] {
        let first = create_point_key(prefix, age / seconds);
        let points = view.range(TableId::Consensus, &first, &[prefix + 1]);
        let points: Result<Vec<_>, _> =
            points.and_then(|points| points.map(|row| Ok(TableWrite::Delete(row?.0))).collect());
        deletes.extend(points.map_err(|err| failed("inspect consensus prune bounds")(&err))?);
    }
    Ok(deletes)
}

/// Carries out `plan`, except the compaction, and notes in `result` what is done.
fn apply(
    cancel: &CancellationToken,
    mut store: VersionedStore,
    plan: &Plan,
    options: &mut RollbackOptions,
    result: &mut RollbackResult,
) -> Result<(), NodeError> {
    let target = result.target;
    while result.current.height > target.height {
        check_cancelled(cancel)?;
        let from = result.current.height;
        let to = target.height.max(from.saturating_sub(options.chunk_size));
        let popped = store.pop_nom_to(to);
        result.current = store.durable_frontier();
        popped.map_err(|err| failed(format_args!("rollback nom chunk {from} -> {to}"))(&err))?;
        result.chunks_completed += 1;
        if let Some(on_progress) = &mut options.on_progress {
            on_progress(result);
        }
    }
    if result.current != target {
        return Err(NodeError::CanonicalStateUncertain(format!(
            "nom frontier after rollback is ({}, {}), want ({}, {})",
            result.current.height, result.current.hash, target.height, target.hash
        )));
    }
    check_frontier_momentum(&store.frontier_view(), target)?;

    // Only to work with its cache: it is not started, so it needs no genesis.
    let params = Arc::clone(&options.params);
    let chain = Chain::with_params(store, result.data_path.clone(), false, None, params);
    let done = align_cache(cancel, &chain, plan, result).and_then(|()| {
        check_cancelled(cancel)?;
        let pool = chain.momentum_pool();
        pool.put_consensus_batch(&plan.points)
            .and_then(|()| pool.drain())
            .map_err(|err| failed("commit consensus prune batch")(&err))?;
        result.consensus_pruned = plan.result.consensus_pruned;
        Ok(())
    });
    // Only the store: a failed write is no reason to halt the chain here. The same rollback goes on
    // from what is on disk.
    let stopped = chain
        .momentum_pool()
        .stop()
        .map_err(|err| failed("close nom VersionedStore")(&err));
    both(done, stopped)
}

/// Go `errors.Join`.
fn both(first: Result<(), NodeError>, second: Result<(), NodeError>) -> Result<(), NodeError> {
    match (first, second) {
        (Err(first), Err(second)) => Err(NodeError::Multiple(vec![first, second])),
        (first, second) => first.and(second),
    }
}

/// go-zenon-v1 `reconcileCacheAfterRollback`.
fn align_cache(
    cancel: &CancellationToken,
    chain: &Chain,
    plan: &Plan,
    result: &mut RollbackResult,
) -> Result<(), NodeError> {
    check_cancelled(cancel)?;
    let planned = &plan.result;
    result.cache_from = planned.cache_from;
    let insert = chain.acquire_insert("rollback");
    let pool = chain.momentum_pool();
    match planned.cache_action {
        CacheAction::Unchanged | CacheAction::AlreadyAligned | CacheAction::KeptPrefix => {}
        CacheAction::Reset => pool
            .clear_chain_cache(&insert)
            .map_err(|err| failed("reset ChainCache")(&err))?,
        CacheAction::Popped | CacheAction::Rebuilt => {
            let aligned = pool.align_chain_cache(&insert, cancel);
            if aligned.is_err() {
                // The next start goes on from what is on disk.
                let _ = pool.drain();
                // A cache that went back very far is made again, too: it could not follow a
                // reorg. One that is still above the target or on another chain has not changed.
                if let Ok((
                    CachePosition::Empty | CachePosition::Behind | CachePosition::Aligned,
                    cached,
                )) = chain_cache_position(&pool.frontier_view(), planned.target)
                {
                    result.cache_action = CacheAction::Rebuilt;
                    result.cache_to = cached.height;
                }
            }
            let step = match planned.cache_action {
                CacheAction::Popped => format!("pop ChainCache to {}", planned.target.height),
                _ => "rebuild ChainCache".into(),
            };
            aligned.map_err(|err| failed(step)(&err))?;
        }
    }
    result.cache_action = planned.cache_action;
    result.cache_to = planned.cache_to;
    Ok(())
}

fn compact(
    cancel: &CancellationToken,
    store_dir: &Path,
    cfg: StoreConfig,
    targets: &[&str],
) -> Result<(), NodeError> {
    if targets.is_empty() {
        return Ok(());
    }
    check_cancelled(cancel)?;
    compact_store(store_dir, cfg).map_err(|err| failed("compact nom DB")(&err))
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::atomic::{AtomicBool, Ordering};

    use zenon_common::fs_lock::ScratchDir;
    use zenon_store::{
        encode_cache_value, HeightLog, HeightLogConfig, KvIter, MemEngine, StateBackend,
        StateSnapshot, StoreError, WriteBatch,
    };

    use super::*;

    /// A database that writes nothing once it is broken. If `reads_break`, it does not read the
    /// chain cache then either.
    struct Breaking {
        inner: MemEngine,
        reads_break: bool,
        broken: Arc<AtomicBool>,
    }

    struct BreakingSnapshot {
        inner: Arc<dyn StateSnapshot>,
        broken: Option<Arc<AtomicBool>>,
    }

    fn check_disk(broken: &AtomicBool) -> Result<(), StoreError> {
        match broken.load(Ordering::SeqCst) {
            true => Err(StoreError::Io(io::Error::other("the disk is broken"))),
            false => Ok(()),
        }
    }

    impl StateBackend for Breaking {
        fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
            Ok(Arc::new(BreakingSnapshot {
                inner: self.inner.snapshot()?,
                broken: self.reads_break.then(|| Arc::clone(&self.broken)),
            }))
        }

        fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
            check_disk(&self.broken)?;
            self.inner.commit_batch(batch)
        }
    }

    impl BreakingSnapshot {
        fn check(&self, table: TableId) -> Result<(), StoreError> {
            match &self.broken {
                Some(broken) if table == TableId::ChainCache => check_disk(broken),
                _ => Ok(()),
            }
        }
    }

    impl StateSnapshot for BreakingSnapshot {
        fn tx_id(&self) -> u64 {
            self.inner.tx_id()
        }

        fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
            self.check(table)?;
            self.inner.get(table, key)
        }

        fn range(&self, table: TableId, start: &[u8], end: &[u8]) -> Result<KvIter, StoreError> {
            self.check(table)?;
            self.inner.range(table, start, end)
        }
    }

    /// go-zenon-v1 `reconcileCacheAfterRollback` notes a cache that is made again only once it is
    /// reset.
    #[test]
    fn a_chain_cache_that_has_not_changed_is_not_said_to_be_made_again() {
        let id = |chain: &[u8], height| HashHeight::new(Hash::new(chain), height);
        let target = id(b"this chain", 100);
        for (cached, cache_action, reads_break) in [
            (id(b"another chain", 50), CacheAction::Rebuilt, false),
            (id(b"another chain", 100), CacheAction::Rebuilt, false),
            (id(b"another chain", 50), CacheAction::Rebuilt, true),
            (id(b"this chain", 150), CacheAction::Popped, true),
        ] {
            let what = format!("{} {cache_action} {reads_break}", cached.height);
            let inner = MemEngine::new();
            let mut row = WriteBatch::new();
            let value = encode_cache_value(&cached.serialize());
            row.put(TableId::ChainCache, FRONTIER_IDENTIFIER_KEY.to_vec(), value);
            inner.commit_batch(row).unwrap();

            let dir = ScratchDir::new("rollback").unwrap();
            let broken = Arc::new(AtomicBool::new(false));
            let backend = Arc::new(Breaking {
                inner,
                reads_break,
                broken: Arc::clone(&broken),
            });
            let history = HeightLog::open_with(dir.path(), HeightLogConfig::default()).unwrap();
            let (history, cfg) = (Arc::new(history), StoreConfig::default());
            let store = VersionedStore::from_parts_in_dir(backend.clone(), history, None, cfg);
            let params = Arc::new(ProtocolParams::default());
            let chain = Chain::with_params(store.unwrap(), String::new(), false, None, params);

            let untouched = RollbackResult {
                data_path: String::new(),
                from: target,
                target,
                current: target,
                chunks_completed: 0,
                dry_run: false,
                no_op: false,
                compact_targets: Vec::new(),
                cache_action: CacheAction::Unchanged,
                cache_from: cached.height,
                cache_to: 0,
                consensus_pruned: false,
            };
            let plan = Plan {
                result: RollbackResult {
                    cache_action,
                    cache_to: target.height,
                    ..untouched.clone()
                },
                points: Vec::new(),
            };
            let mut result = RollbackResult {
                cache_from: 0,
                ..untouched.clone()
            };
            broken.store(true, Ordering::SeqCst);
            let failed = align_cache(&CancellationToken::new(), &chain, &plan, &mut result);
            let failed = failed.unwrap_err().to_string();
            assert!(failed.ends_with("the disk is broken"), "{what}: {failed}");
            assert_eq!(result, untouched, "{what}");

            let row = backend.inner.snapshot().unwrap();
            let row = row.get(TableId::ChainCache, FRONTIER_IDENTIFIER_KEY);
            let value = encode_cache_value(&cached.serialize());
            assert_eq!(row.unwrap(), Some(value), "{what}");
        }
    }

    /// The other tests are in `tests/v1_execution/rollback.rs`.
    #[test]
    fn nothing_is_opened_to_write_after_a_signal() {
        let dir = ScratchDir::new("rollback").unwrap();
        let cfg = StoreConfig::default();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let opened = open_to_write(&cancel, dir.path(), cfg).map(drop);
        let compacted = compact(&cancel, dir.path(), cfg, &["nom"]);
        for refused in [opened, compacted] {
            assert_eq!(refused.unwrap_err().to_string(), "context canceled");
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        compact(&CancellationToken::new(), dir.path(), cfg, &["nom"]).unwrap();
        assert!(dir.path().join("state.db").exists());
    }

    #[test]
    fn an_error_at_the_end_does_not_hide_the_first_one() {
        let error = |text: &str| Err(NodeError::Other(text.into()));
        let said = |first, second| both(first, second).map_err(|err| err.to_string());
        assert_eq!(said(error("a"), error("b")), Err("a\nb".into()));
        assert_eq!(said(error("a"), Ok(())), Err("a".into()));
        assert_eq!(said(Ok(()), error("b")), Err("b".into()));
        assert_eq!(said(Ok(()), Ok(())), Ok(()));
    }
}
