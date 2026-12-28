//! What a command needs that works on the store of a node that does not run.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};

use zenon_common::types::HashHeight;

use crate::batch_committer::{read_frontier_from_snapshot, FrontierView, StoreConfig};
use crate::engine::{RedbEngine, StateBackend, StateSnapshot, TableId, WriteBatch};
use crate::error::StoreError;
use crate::height_log::HeightLog;
use crate::hot_cache::HotStateCache;
use crate::write_once::{WriteOnceStore, WO_MANIFEST_META_KEY};

/// A store that is only read. Not a byte of its files changes, also if a crash has left them in
/// need of a repair. The directory is locked meanwhile.
pub struct UnchangedStore {
    dir: PathBuf,
    cfg: StoreConfig,
    frontier: HashHeight,
    snapshot: Arc<dyn StateSnapshot>,
    view: OnceLock<FrontierView>,
    /// `snapshot` can be read as long as this lives.
    _engine: RedbEngine,
}

impl Drop for UnchangedStore {
    fn drop(&mut self) {
        if let Some(view) = self.view.get() {
            view.close();
        }
    }
}

impl UnchangedStore {
    /// `None` if there is no store in `dir`.
    pub fn open(dir: &Path, cfg: StoreConfig) -> Result<Option<Self>, StoreError> {
        let Some(engine) = RedbEngine::open_unchanged(dir, cfg.redb_cache_bytes)? else {
            return Ok(None);
        };
        let snapshot = engine.snapshot()?;
        Ok(Some(Self {
            dir: dir.to_path_buf(),
            cfg,
            frontier: read_frontier_from_snapshot(&*snapshot)?,
            snapshot,
            view: OnceLock::new(),
            _engine: engine,
        }))
    }

    /// The last momentum of the store, height 0 if there is none yet.
    #[must_use]
    pub const fn frontier(&self) -> HashHeight {
        self.frontier
    }

    /// Everything in the store. What the view hands out can be read as long as the store is open.
    pub fn view(&self) -> Result<&FrontierView, StoreError> {
        if let Some(view) = self.view.get() {
            return Ok(view);
        }
        let manifest = self.snapshot.get(TableId::NomMeta, WO_MANIFEST_META_KEY)?;
        let view = FrontierView::with_closed(
            self.frontier,
            Arc::clone(&self.snapshot),
            Arc::new(HeightLog::open_unchanged(&self.dir, self.frontier.height)?),
            Arc::new(HotStateCache::with_capacity_bytes(
                self.cfg.hot_cache_bytes,
                self.snapshot.tx_id(),
            )),
            WriteOnceStore::open_unchanged(&self.dir, manifest.as_deref())?,
            Arc::new(AtomicBool::new(false)),
        );
        Ok(self.view.get_or_init(|| view))
    }
}

/// Gives the space of all that was deleted from the store in `dir` back to the file system.
pub fn compact_store(dir: &Path, cfg: StoreConfig) -> Result<(), StoreError> {
    let mut engine = RedbEngine::open(dir, cfg.redb_cache_bytes)?;
    let manifest = engine
        .snapshot()?
        .get(TableId::NomMeta, WO_MANIFEST_META_KEY)?;
    let write_once = WriteOnceStore::open(Some(dir), manifest.as_deref())?;
    if write_once.run_count() > 1 {
        let merged = write_once.prepare_merge()?;
        let mut wb = WriteBatch::new();
        wb.put(
            TableId::NomMeta,
            WO_MANIFEST_META_KEY.to_vec(),
            merged.manifest_bytes().to_vec(),
        );
        // If this fails, both the old runs and the merged one stay, and the next start deletes
        // what the manifest on disk does not name.
        engine.commit_batch(wb)?;
        write_once.activate_committed(merged);
    }
    engine.compact()
}
