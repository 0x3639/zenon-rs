//! Dev-only [`Chain`](crate::Chain) call counters and fault injectors (feature `test-hooks`).
//!
//! Go's cross-layer `protocol/*_test.go` and `verifier/account_block_context_test.go` suites
//! wrap `chain.Chain` in decorators (`rollbackCountingChain`, `snapshotCountingChain`,
//! `extensionGuardChain`, `momentumStoreCountingChain`) that count calls and inject failures.
//! The v2 `Chain` is a concrete type with no trait to decorate, so the same observation and
//! fault points live here, attached with [`Chain::set_test_hooks`](crate::Chain::set_test_hooks).
//!
//! This module (and every call into it) only exists when the `test-hooks` feature is enabled,
//! which only `[dev-dependencies]` entries do; release binaries never compile it.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use zenon_common::sync::Mutex;
use zenon_common::types::{Hash, HashHeight};

use crate::error::ChainError;

/// Whether something happens before or after a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
    Before,
    After,
}

/// What happens once, at the next call.
struct Interruption {
    moment: Moment,
    action: Box<dyn FnOnce() + Send>,
}

impl fmt::Debug for Interruption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.moment.fmt(f)
    }
}

/// Call counters and injectable failures observed by one [`Chain`](crate::Chain).
///
/// Counters record calls made through the `Chain` methods named on each accessor (the same
/// calls Go's decorators intercepted); internal calls between the chain's own pools are not
/// counted. Every lock here is an unranked leaf held only for a field update, never across a
/// chain operation.
#[derive(Debug, Default)]
pub struct ChainTestHooks {
    rollbacks: AtomicUsize,
    snapshots: AtomicUsize,
    restores: AtomicUsize,
    get_momentum_store_calls: AtomicUsize,
    admissions_blocked: AtomicUsize,
    get_momentum_store_by_id: Mutex<HashMap<HashHeight, usize>>,
    force_added: Mutex<Vec<HashHeight>>,
    pool_states: Mutex<Vec<HashHeight>>,
    fail_commit_of: Mutex<Option<Hash>>,
    fail_after_commit_of: Mutex<Option<Hash>>,
    panic_account_store_at: Mutex<Option<HashHeight>>,
    frontier_store_interruption: Mutex<Option<Interruption>>,
}

impl ChainTestHooks {
    /// Creates hooks with every counter at zero and no fault armed.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// `Chain::rollback_to` calls (Go `rollbackCountingChain.rollbacks`).
    pub fn rollbacks(&self) -> usize {
        self.rollbacks.load(Ordering::SeqCst)
    }

    /// `Chain::snapshot_uncommitted` calls (Go `snapshotCountingChain.snapshots`).
    pub fn snapshots(&self) -> usize {
        self.snapshots.load(Ordering::SeqCst)
    }

    /// `Chain::restore_uncommitted` calls (Go `snapshotCountingChain.restores`).
    pub fn restores(&self) -> usize {
        self.restores.load(Ordering::SeqCst)
    }

    /// Identifiers of the blocks that were executed for a momentum and put on its overlay, or
    /// passed to `Chain::force_add_account_block_transaction`, in call order
    /// (Go `snapshotCountingChain.forceAdded`).
    pub fn force_added(&self) -> Vec<HashHeight> {
        self.force_added.lock().clone()
    }

    /// The blocks after which `Chain::get_account_store` and `get_account_store_at` were asked for
    /// the state of an account, in call order. The account pool puts it together for each of them.
    pub fn pool_states(&self) -> Vec<HashHeight> {
        self.pool_states.lock().clone()
    }

    /// `Chain::get_momentum_store` calls (Go `extensionGuardChain.getMomentumStoreCalls`).
    pub fn get_momentum_store_calls(&self) -> usize {
        self.get_momentum_store_calls.load(Ordering::SeqCst)
    }

    /// `Chain::get_momentum_store(id)` calls for one identifier
    /// (Go `extensionGuardChain.getMomentumStoreByID[id]`).
    pub fn get_momentum_store_count(&self, id: HashHeight) -> usize {
        self.get_momentum_store_by_id
            .lock()
            .get(&id)
            .copied()
            .unwrap_or(0)
    }

    /// Times an account block checked under a ticket found the insert lock taken. The block has
    /// passed all of its checks then.
    pub fn admissions_blocked(&self) -> usize {
        self.admissions_blocked.load(Ordering::SeqCst)
    }

    /// Resets every counter (armed faults are kept).
    pub fn reset_counts(&self) {
        self.rollbacks.store(0, Ordering::SeqCst);
        self.snapshots.store(0, Ordering::SeqCst);
        self.restores.store(0, Ordering::SeqCst);
        self.get_momentum_store_calls.store(0, Ordering::SeqCst);
        self.admissions_blocked.store(0, Ordering::SeqCst);
        self.get_momentum_store_by_id.lock().clear();
        self.force_added.lock().clear();
        self.pool_states.lock().clear();
    }

    /// Makes `Chain::add_momentum_transaction` of the momentum `hash` fail before anything is
    /// committed (Go `failCommitOf`); `None` disarms it.
    pub fn set_fail_commit_of(&self, hash: Option<Hash>) {
        *self.fail_commit_of.lock() = hash;
    }

    /// Lets `Chain::add_momentum_transaction` of the momentum `hash` commit and then report an
    /// error, so the momentum is canonical although the call failed (Go `failAfterCommitOf`);
    /// `None` disarms it.
    pub fn set_fail_after_commit_of(&self, hash: Option<Hash>) {
        *self.fail_after_commit_of.lock() = hash;
    }

    /// Makes `Chain::get_account_store(_, id)` and `get_account_store_at(_, _, id)` panic with `"injected storage read failure"`
    /// (Go `extensionGuardChain.panicAccountStoreAt`); `None` disarms it.
    pub fn set_panic_account_store_at(&self, id: Option<HashHeight>) {
        *self.panic_account_store_at.lock() = id;
    }

    /// Runs `action` once, right before or after the next `Chain::get_frontier_momentum_store`: the
    /// chain changes between two reads of whoever calls it.
    pub fn interrupt_frontier_store(&self, moment: Moment, action: impl FnOnce() + Send + 'static) {
        let action = Box::new(action);
        *self.frontier_store_interruption.lock() = Some(Interruption { moment, action });
    }

    pub(crate) fn on_get_frontier_store(&self, now: Moment) {
        let mut slot = self.frontier_store_interruption.lock();
        let interruption = slot.take_if(|interruption| interruption.moment == now);
        drop(slot);
        if let Some(interruption) = interruption {
            (interruption.action)();
        }
    }

    pub(crate) fn on_rollback_to(&self) {
        self.rollbacks.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn on_admission_blocked(&self) {
        self.admissions_blocked.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn on_snapshot_uncommitted(&self) {
        self.snapshots.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn on_restore_uncommitted(&self) {
        self.restores.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn on_force_add(&self, block: HashHeight) {
        self.force_added.lock().push(block);
    }

    pub(crate) fn on_get_momentum_store(&self, id: HashHeight) {
        self.get_momentum_store_calls.fetch_add(1, Ordering::SeqCst);
        *self.get_momentum_store_by_id.lock().entry(id).or_insert(0) += 1;
    }

    pub(crate) fn on_get_account_store(&self, id: HashHeight) {
        self.pool_states.lock().push(id);
        self.on_read_account_state(id);
    }

    /// Also for the state on the overlay of a momentum, with which the pool has nothing to do.
    pub(crate) fn on_read_account_state(&self, id: HashHeight) {
        let armed = *self.panic_account_store_at.lock() == Some(id);
        if armed {
            panic!("injected storage read failure");
        }
    }

    pub(crate) fn before_commit(&self, momentum: HashHeight) -> Result<(), ChainError> {
        if *self.fail_commit_of.lock() == Some(momentum.hash) {
            return Err(ChainError::Other(format!(
                "injected commit failure for {momentum:?}"
            )));
        }
        Ok(())
    }

    pub(crate) fn after_commit(&self, momentum: HashHeight) -> Result<(), ChainError> {
        if *self.fail_after_commit_of.lock() == Some(momentum.hash) {
            return Err(ChainError::Other(format!(
                "injected failure after commit of {momentum:?}"
            )));
        }
        Ok(())
    }
}

/// The hooks slot embedded in [`Chain`](crate::Chain).
#[derive(Debug, Default)]
pub(crate) struct HookSlot(Mutex<Option<Arc<ChainTestHooks>>>);

impl HookSlot {
    pub(crate) fn set(&self, hooks: Option<Arc<ChainTestHooks>>) {
        *self.0.lock() = hooks;
    }

    /// The attached hooks, cloned out so no lock is held while the caller uses them.
    pub(crate) fn get(&self) -> Option<Arc<ChainTestHooks>> {
        self.0.lock().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_reset_but_armed_faults_survive() {
        let hooks = ChainTestHooks::new();
        let id = HashHeight::new(Hash::new(b"m"), 7);
        hooks.on_rollback_to();
        hooks.on_snapshot_uncommitted();
        hooks.on_restore_uncommitted();
        hooks.on_force_add(id);
        hooks.on_get_account_store(id);
        hooks.on_read_account_state(id);
        hooks.on_get_momentum_store(id);
        hooks.on_get_momentum_store(id);
        assert_eq!(hooks.rollbacks(), 1);
        assert_eq!(hooks.snapshots(), 1);
        assert_eq!(hooks.restores(), 1);
        assert_eq!(hooks.force_added(), vec![id]);
        assert_eq!(hooks.pool_states(), vec![id]);
        assert_eq!(hooks.get_momentum_store_calls(), 2);
        assert_eq!(hooks.get_momentum_store_count(id), 2);

        hooks.set_fail_commit_of(Some(id.hash));
        hooks.reset_counts();
        assert_eq!(hooks.rollbacks(), 0);
        assert_eq!(hooks.snapshots(), 0);
        assert_eq!(hooks.restores(), 0);
        assert!(hooks.force_added().is_empty());
        assert!(hooks.pool_states().is_empty());
        assert_eq!(hooks.get_momentum_store_calls(), 0);
        assert_eq!(hooks.get_momentum_store_count(id), 0);
        assert!(hooks.before_commit(id).is_err());
        hooks.set_fail_commit_of(None);
        assert!(hooks.before_commit(id).is_ok());
    }
}
