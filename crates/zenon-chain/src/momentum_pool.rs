//! Persistent momentum-chain pool (`chain/momentum_pool.go`).
//!
//! CRITICAL LOCK INVARIANT (`OWNERSHIP.tsv` line 10 & `PORTING.md` §5.2):
//! `MomentumPoolImpl::add_momentum_transaction` and `rollback_to` MUST drop `self.changes`
//! BEFORE calling `broadcast_insert_momentum` / `broadcast_delete_momentum` (while still under
//! `chain.insert`), because `AccountPool` listeners acquire `accountPool.changes` and call back
//! into `momentumPool.changes` & `chainCache.changes`.

use std::sync::Arc;

use parking_lot::Mutex;
use zenon_abi::definition::Spork;
use zenon_common::db::{frontier_write_keys, remove_keys, Db, Manager, Patch};
use zenon_common::errors::deal_with_err;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, HashHeight};
use zenon_nom::{DetailedMomentum, MomentumTransaction};

use crate::account_pool::Stable;
use crate::error::ChainError;
use crate::interface::{InsertGuard, MomentumEventListener, MomentumEventManager, MomentumPool};
use crate::momentum::new_store_with_params;
use crate::momentum_events::MomentumEventHub;
use crate::store::{Genesis, Momentum as MomentumStoreTrait};

/// One momentum taken off the canonical chain by a rollback, paired with the state patch
/// (with frontier bookkeeping keys stripped) that re-inserts it (`chain.RemovedMomentum`).
#[derive(Clone, Debug)]
pub struct RemovedMomentum {
    pub detailed: DetailedMomentum,
    pub changes: Patch,
}

/// Checks every spork defined on-chain against `params.implemented_sporks`
/// (`chain.GotAllActiveSporksImplemented`).
///
/// Returns `(just_now, unimplemented)`:
/// - `just_now`: the activated spork whose `enforcement_height == frontier.height`, if any.
/// - `unimplemented`: all activated sporks with `enforcement_height <= frontier.height` absent
///   from `params.implemented_sporks`.
pub fn got_all_active_sporks_implemented(
    store: &dyn MomentumStoreTrait,
    params: &ProtocolParams,
) -> Result<(Option<Spork>, Vec<Spork>), ChainError> {
    let Some(momentum) = store.get_frontier_momentum()? else {
        return Ok((None, Vec::new()));
    };

    let sporks = store.get_all_defined_sporks()?;
    let mut just_now: Option<Spork> = None;
    let mut unimplemented: Vec<Spork> = Vec::new();

    for spork in sporks {
        if spork.activated
            && spork.enforcement_height <= momentum.height
            && !params.is_spork_implemented(&spork.id)
        {
            unimplemented.push(spork.clone());
        }
        if spork.activated && spork.enforcement_height == momentum.height {
            just_now = Some(spork);
        }
    }

    Ok((just_now, unimplemented))
}

/// Concrete [`MomentumPool`] managing the persistent momentum chain (`chain.momentumPool`).
pub struct MomentumPoolImpl {
    pub(crate) events: Arc<MomentumEventHub>,
    chain_manager: Arc<dyn Manager>,
    genesis: Option<Arc<dyn Genesis>>,
    params: Arc<ProtocolParams>,
    changes: Mutex<()>,
}

impl MomentumPoolImpl {
    /// Creates a new [`MomentumPoolImpl`] with default Alphanet [`ProtocolParams`]
    /// (`chain.NewMomentumPool`).
    pub fn new(chain_manager: Arc<dyn Manager>, genesis: Option<Arc<dyn Genesis>>) -> Arc<Self> {
        Self::with_params(chain_manager, genesis, Arc::new(ProtocolParams::default()))
    }

    /// Creates a new [`MomentumPoolImpl`] with explicit [`ProtocolParams`].
    pub fn with_params(
        chain_manager: Arc<dyn Manager>,
        genesis: Option<Arc<dyn Genesis>>,
        params: Arc<ProtocolParams>,
    ) -> Arc<Self> {
        Arc::new(Self {
            events: Arc::new(MomentumEventHub::new()),
            chain_manager,
            genesis,
            params,
            changes: Mutex::new(()),
        })
    }

    /// Returns a shared reference to the underlying [`MomentumEventHub`].
    pub fn event_hub(&self) -> Arc<MomentumEventHub> {
        Arc::clone(&self.events)
    }

    /// Returns a copy-on-write snapshot store over the current frontier momentum.
    pub fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStoreTrait>> {
        let _guard = self.changes.lock();
        self.get_frontier_store_locked()
    }

    /// Returns a deep copy of the stored state patch for `identifier` (including frontier writes),
    /// or `None` if absent (`momentumPool.GetMomentumPatch`).
    pub fn get_momentum_patch(&self, identifier: HashHeight) -> Option<Patch> {
        let _guard = self.changes.lock();
        let stored = self.chain_manager.get_patch(identifier)?;
        let copied_bytes = stored.dump().to_vec();
        Some(deal_with_err(Patch::from_dump(&copied_bytes)))
    }

    fn get_frontier_store_locked(&self) -> Option<Arc<dyn MomentumStoreTrait>> {
        let momentum_db = self.chain_manager.frontier()?;
        Some(new_store_with_params(
            self.genesis.clone(),
            momentum_db,
            Arc::clone(&self.params),
        ))
    }

    fn rollback_failed_insert(&self, cause: ChainError, identifier: HashHeight) -> ChainError {
        if let Err(pop_err) = self.chain_manager.pop() {
            tracing::error!(
                target: targets::CHAIN,
                submodule = "momentum-pool",
                reason = %pop_err,
                cause = %cause,
                identifier = ?identifier,
                "failed to roll back canonical chain after failed momentum insertion"
            );
            return ChainError::CanonicalStateUncertain {
                cause: Box::new(cause),
                rollback_err: Box::new(ChainError::Db(pop_err)),
            };
        }
        cause
    }
}

/// Convenience constructor mirroring Go's `chain.NewMomentumPool`.
pub fn new_momentum_pool(
    chain_manager: Arc<dyn Manager>,
    genesis: Option<Arc<dyn Genesis>>,
) -> Arc<MomentumPoolImpl> {
    MomentumPoolImpl::new(chain_manager, genesis)
}

/// Convenience constructor with explicit [`ProtocolParams`].
pub fn new_momentum_pool_with_params(
    chain_manager: Arc<dyn Manager>,
    genesis: Option<Arc<dyn Genesis>>,
    params: Arc<ProtocolParams>,
) -> Arc<MomentumPoolImpl> {
    MomentumPoolImpl::with_params(chain_manager, genesis, params)
}

impl MomentumEventManager for MomentumPoolImpl {
    fn register(&self, listener: Arc<dyn MomentumEventListener>) {
        self.events.register(listener);
    }

    fn unregister(&self, listener: &Arc<dyn MomentumEventListener>) {
        self.events.unregister(listener);
    }
}

impl Stable for MomentumPoolImpl {
    fn get_stable_account_db(&self, address: Address) -> Arc<dyn Db> {
        let _guard = self.changes.lock();
        self.get_frontier_store_locked()
            .expect("momentum pool frontier store is unavailable")
            .get_account_db(address)
    }

    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStoreTrait>> {
        MomentumPool::get_frontier_momentum_store(self)
    }
}

impl MomentumPool for MomentumPoolImpl {
    fn add_momentum_transaction(
        &self,
        _insert_guard: &InsertGuard<'_>,
        mut transaction: MomentumTransaction,
    ) -> Result<(), ChainError> {
        let momentum = transaction.momentum.clone();
        tracing::info!(
            target: targets::CHAIN,
            submodule = "momentum-pool",
            identifier = ?momentum.identifier(),
            "inserting new momentum"
        );

        let (detailed, just_now) = {
            let _guard = self.changes.lock();

            self.chain_manager.add(&mut transaction)?;

            let store = match self.get_frontier_store_locked() {
                Some(s) => s,
                None => {
                    return Err(self.rollback_failed_insert(
                        ChainError::Other("momentum pool frontier store is nil".into()),
                        momentum.identifier(),
                    ));
                }
            };
            let detailed = match store.prefetch_momentum(&momentum) {
                Ok(d) => d,
                Err(err) => return Err(self.rollback_failed_insert(err, momentum.identifier())),
            };

            let frontier = match self.get_frontier_store_locked() {
                Some(f) => f,
                None => {
                    return Err(self.rollback_failed_insert(
                        ChainError::Other("momentum pool frontier store is nil".into()),
                        momentum.identifier(),
                    ));
                }
            };
            let (just_now, unimplemented) =
                match got_all_active_sporks_implemented(&*frontier, &self.params) {
                    Ok(v) => v,
                    Err(err) => {
                        return Err(self.rollback_failed_insert(err, momentum.identifier()));
                    }
                };
            if !unimplemented.is_empty() {
                let spork_ids = unimplemented.iter().map(|s| s.id).collect();
                let names: Vec<String> = unimplemented.iter().map(|s| s.name.to_string()).collect();
                tracing::error!(
                    target: targets::CHAIN,
                    submodule = "momentum-pool",
                    hash = %momentum.hash,
                    height = momentum.height,
                    unimplemented = ?names,
                    "can't insert momentum because don't have all sporks implemented"
                );
                let message = format!(
                    "can't insert momentum {} height {}: detected unimplemented spork(s): {:?}",
                    momentum.hash, momentum.height, names
                );
                let cause = ChainError::UnimplementedSporks {
                    hash: momentum.hash,
                    height: momentum.height,
                    spork_ids,
                    message,
                };
                return Err(self.rollback_failed_insert(cause, momentum.identifier()));
            }

            (detailed, just_now)
            // MANDATORY: `_guard` (`self.changes`) is DROPPED here BEFORE broadcasting!
        };

        self.events.broadcast_insert_momentum(&detailed);

        if let Some(spork) = just_now {
            tracing::info!(
                target: targets::CHAIN,
                submodule = "momentum-pool",
                spork = %spork.name,
                height = momentum.height,
                "just activated spork"
            );
        }

        Ok(())
    }

    fn capture_branch_above(
        &self,
        _insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<Vec<RemovedMomentum>, ChainError> {
        let _guard = self.changes.lock();

        let store = self
            .get_frontier_store_locked()
            .ok_or_else(|| ChainError::Other("momentum pool frontier store is nil".into()))?;
        let target = store.get_momentum_by_height(identifier.height)?;
        if target.as_ref().is_none_or(|t| t.hash != identifier.hash) {
            return Err(ChainError::Other(format!(
                "can't capture branch above {identifier:?}. Not on the canonical chain"
            )));
        }
        let frontier = store
            .get_frontier_momentum()?
            .ok_or_else(|| ChainError::Other("frontier momentum is nil".into()))?;

        if frontier.height <= identifier.height {
            return Ok(Vec::new());
        }
        let cap = usize::try_from(frontier.height - identifier.height)
            .unwrap_or(1024)
            .min(1024);
        let mut removed = Vec::with_capacity(cap);
        for height in (identifier.height + 1)..=frontier.height {
            let Some(momentum) = store.get_momentum_by_height(height)? else {
                return Err(ChainError::Other(format!(
                    "can't capture branch above {identifier:?}. Missing momentum at height {height}"
                )));
            };
            let detailed = store.prefetch_momentum(&momentum)?;
            let Some(stored) = self.chain_manager.get_patch(momentum.identifier()) else {
                return Err(ChainError::Other(format!(
                    "can't capture branch above {identifier:?}. Missing patch for momentum {:?}",
                    momentum.identifier()
                )));
            };
            let fw_keys = frontier_write_keys(momentum.identifier());
            let fw_slices: Vec<&[u8]> = fw_keys.iter().map(Vec::as_slice).collect();
            let changes = remove_keys(&stored, &fw_slices);
            removed.push(RemovedMomentum { detailed, changes });
        }
        Ok(removed)
    }

    fn rollback_to(
        &self,
        _insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<(), ChainError> {
        tracing::info!(
            target: targets::CHAIN,
            submodule = "momentum-pool",
            to_identifier = ?identifier,
            "rollbacking momentums"
        );

        {
            let _guard = self.changes.lock();
            tracing::info!(
                target: targets::CHAIN,
                submodule = "momentum-pool",
                identifier = ?identifier,
                "preparing to rollback momentums"
            );
            let store = self
                .get_frontier_store_locked()
                .ok_or_else(|| ChainError::Other("momentum pool frontier store is nil".into()))?;
            let frontier_height = store.identifier().height;
            if identifier.height > frontier_height {
                return Err(ChainError::Other(format!(
                    "can't rollback momentums. Target height {} exceeds frontier height {frontier_height}",
                    identifier.height
                )));
            }
            let Some(momentum) = store.get_momentum_by_height(identifier.height)? else {
                return Err(ChainError::Other(format!(
                    "can't rollback momentums. No momentum at height {} for {identifier:?}",
                    identifier.height
                )));
            };
            if momentum.hash != identifier.hash {
                return Err(ChainError::Other(format!(
                    "can't rollback momentums. Expected {:?} but got {identifier:?} instead",
                    momentum.identifier()
                )));
            }
        }

        let mut popped: usize = 0;
        let wrap_rollback_err = |popped: usize, err: ChainError| -> ChainError {
            if popped == 0 {
                err
            } else {
                ChainError::CanonicalStateUncertain {
                    cause: Box::new(ChainError::Other(format!(
                        "canonical rollback to {identifier:?} stopped after {popped} successful pop(s)"
                    ))),
                    rollback_err: Box::new(err),
                }
            }
        };

        loop {
            let detailed = {
                let _guard = self.changes.lock();
                let store = self.get_frontier_store_locked().ok_or_else(|| {
                    wrap_rollback_err(
                        popped,
                        ChainError::Other("momentum pool frontier store is nil".into()),
                    )
                })?;
                let frontier = match store.get_frontier_momentum() {
                    Ok(Some(f)) => f,
                    Ok(None) => {
                        return Err(wrap_rollback_err(
                            popped,
                            ChainError::Other("frontier momentum is nil".into()),
                        ));
                    }
                    Err(err) => return Err(wrap_rollback_err(popped, err)),
                };

                if frontier.height == identifier.height {
                    break;
                }
                if frontier.height < identifier.height {
                    return Err(wrap_rollback_err(
                        popped,
                        ChainError::Other(format!(
                            "can't rollback momentums. Frontier height {} dropped below target {identifier:?}",
                            frontier.height
                        )),
                    ));
                }
                tracing::info!(
                    target: targets::CHAIN,
                    submodule = "momentum-pool",
                    momentum_identifier = ?frontier.identifier(),
                    "rollbacking"
                );
                let detailed = match store.prefetch_momentum(&frontier) {
                    Ok(d) => d,
                    Err(err) => return Err(wrap_rollback_err(popped, err)),
                };
                if let Err(err) = self.chain_manager.pop() {
                    return Err(wrap_rollback_err(popped, ChainError::Db(err)));
                }
                popped += 1;
                detailed
                // MANDATORY: `_guard` (`self.changes`) is DROPPED here BEFORE broadcasting!
            };

            self.events.broadcast_delete_momentum(&detailed);
        }

        Ok(())
    }

    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStoreTrait>> {
        let _guard = self.changes.lock();
        self.get_frontier_store_locked()
    }

    fn get_momentum_store(&self, identifier: HashHeight) -> Option<Arc<dyn MomentumStoreTrait>> {
        let _guard = self.changes.lock();
        let momentum_db = self.chain_manager.get(identifier)?;
        Some(new_store_with_params(
            self.genesis.clone(),
            momentum_db,
            Arc::clone(&self.params),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use zenon_common::bytes::{join_bytes, uint64_to_bytes};
    use zenon_common::db::{
        get_frontier_identifier, new_mem_db, new_mem_db_manager, set_frontier, DbError, Transaction,
    };
    use zenon_common::types::{AccountHeader, Hash, SPORK_CONTRACT};
    use zenon_nom::{Momentum, MomentumContent};

    use crate::momentum::ACCOUNT_STORE_PREFIX;

    use super::*;

    struct FakeMomentumManagerState {
        frontier_db: Option<Arc<dyn Db>>,
        frontiers: Vec<Arc<dyn Db>>,
        add_err: Option<String>,
        pop_err: Option<String>,
        pop_err_at: usize,
        add_calls: usize,
        pop_calls: usize,
    }

    struct FakeMomentumManager {
        state: Mutex<FakeMomentumManagerState>,
    }

    impl FakeMomentumManager {
        fn new(frontier_db: Arc<dyn Db>) -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(FakeMomentumManagerState {
                    frontier_db: Some(frontier_db),
                    frontiers: Vec::new(),
                    add_err: None,
                    pop_err: None,
                    pop_err_at: 0,
                    add_calls: 0,
                    pop_calls: 0,
                }),
            })
        }

        fn with_frontiers(frontiers: Vec<Arc<dyn Db>>) -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(FakeMomentumManagerState {
                    frontier_db: None,
                    frontiers,
                    add_err: None,
                    pop_err: None,
                    pop_err_at: 0,
                    add_calls: 0,
                    pop_calls: 0,
                }),
            })
        }

        fn pop_calls(&self) -> usize {
            self.state.lock().pop_calls
        }
    }

    impl Manager for FakeMomentumManager {
        fn frontier(&self) -> Option<Arc<dyn Db>> {
            let st = self.state.lock();
            if let Some(last) = st.frontiers.last() {
                return Some(Arc::clone(last));
            }
            st.frontier_db.clone()
        }
        fn get(&self, _: HashHeight) -> Option<Arc<dyn Db>> {
            None
        }
        fn get_patch(&self, _: HashHeight) -> Option<Patch> {
            None
        }
        fn add(&self, _: &mut dyn Transaction) -> Result<(), DbError> {
            let mut st = self.state.lock();
            st.add_calls += 1;
            if let Some(ref e) = st.add_err {
                return Err(DbError::Other(e.clone()));
            }
            Ok(())
        }
        fn pop(&self) -> Result<(), DbError> {
            let mut st = self.state.lock();
            st.pop_calls += 1;
            if let Some(ref e) = st.pop_err {
                if st.pop_err_at == 0 || st.pop_err_at == st.pop_calls {
                    return Err(DbError::Other(e.clone()));
                }
            }
            if st.frontiers.len() > 1 {
                st.frontiers.pop();
            }
            Ok(())
        }
        fn rebase(&self, _: Arc<dyn Db>) -> Result<(), DbError> {
            Ok(())
        }
        fn stop(&self) -> Result<(), DbError> {
            Ok(())
        }
        fn location(&self) -> &str {
            "fake"
        }
    }

    struct FakeMomentumListener {
        inserts: AtomicUsize,
        deletes: AtomicUsize,
        callback_pool: Option<Arc<MomentumPoolImpl>>,
    }

    impl FakeMomentumListener {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                inserts: AtomicUsize::new(0),
                deletes: AtomicUsize::new(0),
                callback_pool: None,
            })
        }
    }

    impl MomentumEventListener for FakeMomentumListener {
        fn insert_momentum(&self, _: &DetailedMomentum) {
            if let Some(ref pool) = self.callback_pool {
                // Re-enters momentumPool.changes — would self-deadlock if lock wasn't dropped!
                let _ = pool.get_frontier_momentum_store();
            }
            self.inserts.fetch_add(1, Ordering::SeqCst);
        }
        fn delete_momentum(&self, _: &DetailedMomentum) {
            if let Some(ref pool) = self.callback_pool {
                let _ = pool.get_frontier_momentum_store();
            }
            self.deletes.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn test_hash_height(height: u64) -> HashHeight {
        HashHeight::new(Hash::new(&uint64_to_bytes(height)), height)
    }

    fn new_frontier_momentum_db(identifier: HashHeight) -> Arc<dyn Db> {
        let mem = new_mem_db();
        let m = Momentum {
            hash: identifier.hash,
            height: identifier.height,
            ..Default::default()
        };
        let data = m.serialize().unwrap();
        set_frontier(&*mem, identifier, &data).unwrap();
        mem
    }

    fn new_momentum_frontiers(height: u64) -> Vec<Arc<dyn Db>> {
        let mut frontiers = Vec::with_capacity(height as usize);
        for fh in 1..=height {
            let mem = new_mem_db();
            for mh in 1..=fh {
                let id = test_hash_height(mh);
                let prev = test_hash_height(mh - 1);
                let m = Momentum {
                    hash: id.hash,
                    previous_hash: prev.hash,
                    height: mh,
                    ..Default::default()
                };
                let data = m.serialize().unwrap();
                set_frontier(&*mem, id, &data).unwrap();
            }
            frontiers.push(mem);
        }
        frontiers
    }

    fn test_transaction(content: MomentumContent) -> MomentumTransaction {
        MomentumTransaction::new(
            Momentum {
                hash: Hash::new(&uint64_to_bytes(1)),
                height: 1,
                content,
                ..Default::default()
            },
            Patch::new(),
        )
    }

    #[test]
    fn add_momentum_transaction_add_fails() {
        let mgr = FakeMomentumManager::new(new_frontier_momentum_db(test_hash_height(0)));
        mgr.state.lock().add_err = Some("add failed".into());
        let pool = new_momentum_pool(Arc::clone(&mgr) as Arc<dyn Manager>, None);
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        let guard = InsertGuard::standalone("test");
        let err = pool
            .add_momentum_transaction(&guard, test_transaction(MomentumContent::default()))
            .unwrap_err();
        assert!(err.to_string().contains("add failed"));
        assert_eq!(mgr.pop_calls(), 0);
        assert_eq!(listener.inserts.load(Ordering::SeqCst), 0);
        assert_eq!(listener.deletes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn add_momentum_transaction_prefetch_fails_pop_succeeds() {
        let frontier = new_frontier_momentum_db(test_hash_height(0));
        let missing_addr = Address::ZERO;
        let missing_header = AccountHeader::new(missing_addr, HashHeight::new(Hash::ZERO, 1));
        let acct_prefix = join_bytes(&[ACCOUNT_STORE_PREFIX, missing_addr.bytes()]);
        set_frontier(
            &*frontier.subset(&acct_prefix),
            HashHeight::new(Hash::ZERO, 1),
            &[0xff],
        )
        .unwrap();

        let mgr = FakeMomentumManager::new(frontier);
        let pool = new_momentum_pool(Arc::clone(&mgr) as Arc<dyn Manager>, None);
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        let guard = InsertGuard::standalone("test");
        let err = pool
            .add_momentum_transaction(
                &guard,
                test_transaction(MomentumContent(vec![missing_header])),
            )
            .unwrap_err();
        assert!(!err.is_canonical_state_uncertain());
        assert_eq!(mgr.pop_calls(), 1);
        assert_eq!(listener.inserts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn add_momentum_transaction_spork_validation_fails_pop_succeeds() {
        let frontier = new_frontier_momentum_db(test_hash_height(1));
        set_frontier(&*frontier, test_hash_height(1), &[0xff]).unwrap();

        let mgr = FakeMomentumManager::new(frontier);
        let pool = new_momentum_pool(Arc::clone(&mgr) as Arc<dyn Manager>, None);
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        let guard = InsertGuard::standalone("test");
        let err = pool
            .add_momentum_transaction(&guard, test_transaction(MomentumContent::default()))
            .unwrap_err();
        assert!(!err.is_canonical_state_uncertain());
        assert_eq!(mgr.pop_calls(), 1);
        assert_eq!(listener.inserts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn add_momentum_transaction_unimplemented_spork_rolls_back() {
        let frontier = new_frontier_momentum_db(test_hash_height(5));
        let unknown_spork_id = Hash::new(b"unknown-future-spork");
        let spork = Spork {
            id: unknown_spork_id,
            name: "future-spork".into(),
            description: "desc".into(),
            activated: true,
            enforcement_height: 5,
        };
        let spork_storage = frontier
            .subset(&join_bytes(&[ACCOUNT_STORE_PREFIX, SPORK_CONTRACT.bytes()]))
            .subset(crate::account::STORAGE_KEY_PREFIX);
        spork.save(&*spork_storage);

        let mgr = FakeMomentumManager::new(frontier);
        let pool = new_momentum_pool(Arc::clone(&mgr) as Arc<dyn Manager>, None);
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        let guard = InsertGuard::standalone("test");
        let err = pool
            .add_momentum_transaction(&guard, test_transaction(MomentumContent::default()))
            .unwrap_err();
        assert!(matches!(err, ChainError::UnimplementedSporks { .. }));
        assert_eq!(mgr.pop_calls(), 1);
        assert_eq!(listener.inserts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn add_momentum_transaction_pop_fails_is_unrecoverable() {
        let frontier = new_frontier_momentum_db(test_hash_height(1));
        set_frontier(&*frontier, test_hash_height(1), &[0xff]).unwrap();

        let mgr = FakeMomentumManager::new(frontier);
        mgr.state.lock().pop_err = Some("pop failed".into());
        let pool = new_momentum_pool(Arc::clone(&mgr) as Arc<dyn Manager>, None);
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        let guard = InsertGuard::standalone("test");
        let err = pool
            .add_momentum_transaction(&guard, test_transaction(MomentumContent::default()))
            .unwrap_err();
        assert!(err.is_canonical_state_uncertain());
        assert_eq!(mgr.pop_calls(), 1);
        assert_eq!(listener.inserts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn add_and_rollback_unlock_before_broadcast_no_self_deadlock() {
        let mgr = FakeMomentumManager::with_frontiers(new_momentum_frontiers(2));
        let pool = new_momentum_pool(Arc::clone(&mgr) as Arc<dyn Manager>, None);
        let reentrant_listener = Arc::new(FakeMomentumListener {
            inserts: AtomicUsize::new(0),
            deletes: AtomicUsize::new(0),
            callback_pool: Some(Arc::clone(&pool)),
        });
        pool.register(Arc::clone(&reentrant_listener) as Arc<dyn MomentumEventListener>);

        let guard = InsertGuard::standalone("test");
        pool.add_momentum_transaction(&guard, test_transaction(MomentumContent::default()))
            .unwrap();
        assert_eq!(reentrant_listener.inserts.load(Ordering::SeqCst), 1);

        pool.rollback_to(&guard, test_hash_height(1)).unwrap();
        assert_eq!(reentrant_listener.deletes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn rollback_to_failure_after_pop_is_unrecoverable() {
        let mgr = FakeMomentumManager::with_frontiers(new_momentum_frontiers(3));
        {
            let mut st = mgr.state.lock();
            st.pop_err = Some("second pop failed".into());
            st.pop_err_at = 2;
        }
        let pool = new_momentum_pool(Arc::clone(&mgr) as Arc<dyn Manager>, None);
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        let guard = InsertGuard::standalone("test");
        let err = pool.rollback_to(&guard, test_hash_height(1)).unwrap_err();
        assert!(err.is_canonical_state_uncertain());
        assert_eq!(mgr.pop_calls(), 2);
        assert_eq!(listener.deletes.load(Ordering::SeqCst), 1);
        assert_eq!(
            get_frontier_identifier(&*mgr.frontier().unwrap()),
            test_hash_height(2)
        );
    }

    #[test]
    fn rollback_to_first_pop_failure_leaves_canonical_state_certain() {
        let mgr = FakeMomentumManager::with_frontiers(new_momentum_frontiers(2));
        {
            let mut st = mgr.state.lock();
            st.pop_err = Some("first pop failed".into());
            st.pop_err_at = 1;
        }
        let pool = new_momentum_pool(Arc::clone(&mgr) as Arc<dyn Manager>, None);
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        let guard = InsertGuard::standalone("test");
        let err = pool.rollback_to(&guard, test_hash_height(1)).unwrap_err();
        assert!(err.to_string().contains("first pop failed"));
        assert!(!err.is_canonical_state_uncertain());
        assert_eq!(mgr.pop_calls(), 1);
        assert_eq!(listener.deletes.load(Ordering::SeqCst), 0);
        assert_eq!(
            get_frontier_identifier(&*mgr.frontier().unwrap()),
            test_hash_height(2)
        );
    }

    #[test]
    fn get_momentum_patch_returns_independent_copy() {
        let manager = new_mem_db_manager(new_mem_db());
        let pool = new_momentum_pool(Arc::clone(&manager) as Arc<dyn Manager>, None);

        let mut changes = Patch::new();
        changes.put(b"key", b"value");
        let mut tx = test_transaction(MomentumContent::default());
        tx.changes = Some(changes);
        let id = tx.momentum.identifier();
        manager.add(&mut tx).unwrap();

        let stored = manager.get_patch(id).unwrap().dump().to_vec();
        let mut returned = pool.get_momentum_patch(id).unwrap();
        returned.put(b"mutated", b"1");

        assert_eq!(manager.get_patch(id).unwrap().dump(), stored.as_slice());
        assert_eq!(
            pool.get_momentum_patch(id).unwrap().dump(),
            stored.as_slice()
        );
    }

    #[test]
    fn rollback_to_missing_target_is_error() {
        let mgr = FakeMomentumManager::with_frontiers(new_momentum_frontiers(2));
        let pool = new_momentum_pool(Arc::clone(&mgr) as Arc<dyn Manager>, None);
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        let guard = InsertGuard::standalone("test");
        assert!(pool.rollback_to(&guard, test_hash_height(3)).is_err());
        assert_eq!(mgr.pop_calls(), 0);
        assert_eq!(listener.deletes.load(Ordering::SeqCst), 0);
        assert_eq!(
            get_frontier_identifier(&*mgr.frontier().unwrap()),
            test_hash_height(2)
        );
    }

    #[test]
    fn add_momentum_transaction_nil_frontier_after_add_rolls_back_and_reports_uncertain() {
        // Case 1: frontier() returns None after add(), pop() succeeds -> rolled back cleanly.
        struct NilFrontierAfterAdd {
            pop_err: Option<String>,
            pop_calls: AtomicUsize,
            add_called: std::sync::atomic::AtomicBool,
        }
        impl Manager for NilFrontierAfterAdd {
            fn frontier(&self) -> Option<Arc<dyn Db>> {
                None
            }
            fn get(&self, _: HashHeight) -> Option<Arc<dyn Db>> {
                None
            }
            fn get_patch(&self, _: HashHeight) -> Option<Patch> {
                None
            }
            fn add(&self, _: &mut dyn Transaction) -> Result<(), DbError> {
                self.add_called.store(true, Ordering::SeqCst);
                Ok(())
            }
            fn pop(&self) -> Result<(), DbError> {
                self.pop_calls.fetch_add(1, Ordering::SeqCst);
                match &self.pop_err {
                    Some(msg) => Err(DbError::Other(msg.clone())),
                    None => Ok(()),
                }
            }
            fn rebase(&self, _: Arc<dyn Db>) -> Result<(), DbError> {
                Ok(())
            }
            fn stop(&self) -> Result<(), DbError> {
                Ok(())
            }
            fn location(&self) -> &str {
                "nil-frontier-after-add"
            }
        }

        let guard = InsertGuard::standalone("test");
        let mgr_ok_pop = Arc::new(NilFrontierAfterAdd {
            pop_err: None,
            pop_calls: AtomicUsize::new(0),
            add_called: std::sync::atomic::AtomicBool::new(false),
        });
        let pool = new_momentum_pool(Arc::clone(&mgr_ok_pop) as Arc<dyn Manager>, None);
        let err = pool
            .add_momentum_transaction(&guard, test_transaction(MomentumContent::default()))
            .unwrap_err();
        assert!(!err.is_canonical_state_uncertain(), "got {err}");
        assert_eq!(mgr_ok_pop.pop_calls.load(Ordering::SeqCst), 1);

        // Case 2: frontier() returns None AND pop() fails -> CanonicalStateUncertain!
        let mgr_fail_pop = Arc::new(NilFrontierAfterAdd {
            pop_err: Some("closed".into()),
            pop_calls: AtomicUsize::new(0),
            add_called: std::sync::atomic::AtomicBool::new(false),
        });
        let pool = new_momentum_pool(Arc::clone(&mgr_fail_pop) as Arc<dyn Manager>, None);
        let err = pool
            .add_momentum_transaction(&guard, test_transaction(MomentumContent::default()))
            .unwrap_err();
        assert!(err.is_canonical_state_uncertain(), "got {err}");
        assert_eq!(mgr_fail_pop.pop_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn capture_branch_above_at_u64_max_returns_empty() {
        let mem = new_mem_db();
        let max_id = test_hash_height(u64::MAX);
        let m = Momentum {
            version: 1,
            chain_identifier: 1,
            height: u64::MAX,
            hash: max_id.hash,
            ..Default::default()
        };
        set_frontier(&*mem, max_id, &m.serialize().unwrap()).unwrap();
        let mgr = FakeMomentumManager::new(mem);
        let pool = new_momentum_pool(mgr as Arc<dyn Manager>, None);
        let guard = InsertGuard::standalone("test");
        let branch = pool.capture_branch_above(&guard, max_id).unwrap();
        assert!(branch.is_empty());
    }

    #[test]
    fn rollback_to_overshoot_below_target_errors_instead_of_looping() {
        // Construct frontiers [height 1, height 3] (skipping 2) with height 2 present in DB at 3.
        // Popping from 3 jumps straight to 1 (< target 2), so rollback must fail cleanly on overshoot.
        let mut frontiers = new_momentum_frontiers(3);
        // Remove height 2 snapshot so popping height 3 lands directly on height 1.
        frontiers.remove(1);
        let mgr = FakeMomentumManager::with_frontiers(frontiers);
        let pool = new_momentum_pool(Arc::clone(&mgr) as Arc<dyn Manager>, None);
        let guard = InsertGuard::standalone("test");
        let err = pool.rollback_to(&guard, test_hash_height(2)).unwrap_err();
        assert!(err.is_canonical_state_uncertain(), "got {err}");
        assert!(
            err.to_string().contains("dropped below target"),
            "got {err}"
        );
        assert_eq!(mgr.pop_calls(), 1);
    }
}
