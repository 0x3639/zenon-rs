//! The rows of a chain cache that is behind the chain: [`VersionedStore::stage_chain_cache`] and
//! [`VersionedStore::clear_chain_cache`].

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use zenon_common::fs_lock::ScratchDir;
use zenon_common::types::{Hash, HashHeight};
use zenon_store::{
    encode_cache_value, HeightLog, HeightLogConfig, MemEngine, MomentumCommitInput, Patch,
    PinnedStagedView, StateBackend, StateSnapshot, StoreConfig, StoreError, TableId,
    VersionedStore, WriteBatch, FRONTIER_IDENTIFIER_KEY,
};

/// Commits what it is allowed to and fails then.
struct Engine {
    inner: MemEngine,
    allowed: AtomicUsize,
}

impl StateBackend for Engine {
    fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
        self.inner.snapshot()
    }

    fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
        let left = self.allowed.load(Ordering::SeqCst).checked_sub(1);
        let left = left.ok_or_else(|| StoreError::Io(std::io::Error::other("no space")))?;
        self.allowed.store(left, Ordering::SeqCst);
        self.inner.commit_batch(batch)
    }
}

struct Fixture {
    engine: Arc<Engine>,
    store: VersionedStore,
    _dir: ScratchDir,
}

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

impl Fixture {
    fn new() -> Self {
        let dir = ScratchDir::new("chain-cache-rows").unwrap();
        let engine = Arc::new(Engine {
            inner: MemEngine::new(),
            allowed: AtomicUsize::new(usize::MAX),
        });
        let history = HeightLog::open_with(dir.path(), HeightLogConfig::default()).unwrap();
        let backend = Arc::clone(&engine) as Arc<dyn StateBackend>;
        let cfg = StoreConfig::default();
        let store = VersionedStore::from_parts_in_dir(backend, Arc::new(history), None, cfg);
        Self {
            engine,
            store: store.unwrap(),
            _dir: dir,
        }
    }

    /// A chain of `height` momentums, each with rows in the chain cache.
    fn with_momentums(height: u64) -> Self {
        let mut fixture = Self::new();
        for h in 1..=height {
            let mut nom_patch = Patch::new();
            nom_patch.put(b"\x03state", &h.to_be_bytes());
            let input = MomentumCommitInput {
                chain_cache_patch: cache_patch(h),
                ..MomentumCommitInput::nom_only(id(h), h.to_be_bytes().to_vec(), nom_patch)
            };
            fixture.store.stage_momentum(input).unwrap();
        }
        fixture.store.drain().unwrap();
        fixture
    }

    fn rows(&self, table: TableId) -> Rows {
        let rows = self.engine.inner.snapshot().unwrap();
        let rows = rows.range(table, &[], &[]).unwrap();
        rows.collect::<Result<_, _>>().unwrap()
    }

    /// The frontier that a reader of the chain cache sees.
    fn cached(&self) -> Option<Vec<u8>> {
        let view = self.store.pinned_staged_view();
        PinnedStagedView::get(&view, TableId::ChainCache, FRONTIER_IDENTIFIER_KEY).unwrap()
    }
}

fn id(height: u64) -> HashHeight {
    HashHeight::new(Hash::new(&height.to_be_bytes()), height)
}

fn key(height: u64) -> Vec<u8> {
    [b"\x03\x01account".as_slice(), &height.to_be_bytes()].concat()
}

/// A new row, an empty one, and one of an earlier height that goes.
fn cache_patch(height: u64) -> Patch {
    let mut patch = Patch::new();
    patch.put(&key(height), &height.to_be_bytes());
    patch.put(&[b"\x04", key(height).as_slice()].concat(), &[]);
    if height > 3 {
        patch.delete(&key(height - 3));
    }
    patch
}

const CACHE: [TableId; 2] = [TableId::ChainCache, TableId::ChainCacheRb];
const OTHERS: [TableId; 2] = [TableId::NomState, TableId::Consensus];

#[test]
fn rows_staged_later_are_those_of_the_momentums() {
    let mut fixture = Fixture::with_momentums(150);
    let [cache, others] = [CACHE, OTHERS].map(|tables| tables.map(|table| fixture.rows(table)));
    assert_eq!(cache[1].len(), 100);

    fixture.store.clear_chain_cache().unwrap();
    assert_eq!(CACHE.map(|table| fixture.rows(table)), [vec![], vec![]]);
    assert_eq!(fixture.cached(), None);

    for height in 1..=150 {
        let patch = cache_patch(height);
        fixture.store.stage_chain_cache(id(height), patch).unwrap();
        assert_eq!(fixture.cached(), Some(id(height).serialize()));
        if height == 60 {
            fixture.store.flush_if_idle().unwrap();
        }
    }
    fixture.store.drain().unwrap();
    assert_eq!(CACHE.map(|table| fixture.rows(table)), cache);
    assert_eq!(OTHERS.map(|table| fixture.rows(table)), others);
    assert_eq!(fixture.store.durable_frontier(), id(150));

    // They undo as those of the momentums do.
    fixture.store.pop_to(120).unwrap();
    let straight = Fixture::with_momentums(120);
    assert_eq!(
        fixture.rows(TableId::ChainCache),
        straight.rows(TableId::ChainCache)
    );
}

#[test]
fn rows_of_another_height_than_the_next_are_refused() {
    let mut fixture = Fixture::with_momentums(5);
    let refused = |fixture: &mut Fixture, height: u64| {
        let staged = fixture.store.stage_chain_cache(id(height), Patch::new());
        assert!(
            matches!(staged, Err(StoreError::InvalidArgument(_))),
            "{height}: {staged:?}"
        );
    };
    // The chain has no momentum 6.
    refused(&mut fixture, 5);
    refused(&mut fixture, 6);
    fixture.store.clear_chain_cache().unwrap();
    refused(&mut fixture, 0);
    refused(&mut fixture, 2);
    let staged = fixture.store.stage_chain_cache(id(1), cache_patch(1));
    staged.unwrap();
    refused(&mut fixture, 1);
    refused(&mut fixture, 3);
    assert_eq!(fixture.cached(), Some(id(1).serialize()));
}

/// Also rows that no reader can decode, and more than go in one commit.
#[test]
fn a_cleared_cache_loses_its_frontier_first() {
    let mut fixture = Fixture::with_momentums(5);
    let mut batch = WriteBatch::new();
    batch.put(TableId::ChainCache, vec![0, 0], Vec::new());
    batch.put(TableId::ChainCacheRb, b"no height".to_vec(), Vec::new());
    for i in 0..70_000_u32 {
        let value = encode_cache_value(&[]);
        batch.put(TableId::ChainCache, i.to_be_bytes().to_vec(), value);
    }
    fixture.engine.inner.commit_batch(batch).unwrap();
    // The store reads what it has committed itself.
    fixture.store.put_metadata(b"any", b"").unwrap();
    let rows = fixture.rows(TableId::ChainCache).len();

    fixture.engine.allowed.store(1, Ordering::SeqCst);
    let cleared = fixture.store.clear_chain_cache();
    assert!(matches!(cleared, Err(StoreError::Io(_))), "{cleared:?}");
    let left = fixture.rows(TableId::ChainCache);
    assert_eq!(left.len(), rows - 65_536);
    assert!(left.iter().all(|(key, _)| key != FRONTIER_IDENTIFIER_KEY));
    assert_eq!(fixture.cached(), None);
    assert_eq!(fixture.rows(TableId::ChainCacheRb).len(), 6);

    fixture.engine.allowed.store(usize::MAX, Ordering::SeqCst);
    fixture.store.clear_chain_cache().unwrap();
    assert_eq!(CACHE.map(|table| fixture.rows(table)), [vec![], vec![]]);
    // The chain goes on.
    assert_eq!(fixture.store.durable_frontier(), id(5));
    let next = MomentumCommitInput::nom_only(id(6), vec![6], Patch::new());
    fixture.store.stage_momentum(next).unwrap();
    fixture.store.stop().unwrap();
}
