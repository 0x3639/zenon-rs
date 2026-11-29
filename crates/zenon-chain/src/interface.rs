//! Core chain traits (`Chain`, `MomentumEventListener`, `MomentumEventManager`,
//! `MomentumPool`, `AccountPool`, `ChainCache`) and RAII [`InsertGuard`].
//!
//! 1:1 port of Go `chain/interface.go` and `inserter` from `chain/chain.go`.

use std::sync::Arc;

use parking_lot::{Mutex, MutexGuard};
use zenon_common::db::Patch;
use zenon_common::logs::targets;
use zenon_common::types::{Address, HashHeight};
use zenon_nom::{AccountBlock, AccountBlockTransaction, DetailedMomentum, MomentumTransaction};

use crate::account_pool::UncommittedSnapshot;
use crate::error::ChainError;
use crate::momentum_pool::RemovedMomentum;
use crate::store::{Account, Cache, Genesis, Momentum};

/// RAII token proving ownership of `chain.insert` (`chain.AcquireInsert`).
///
/// Enforces single-writer serialization across momentum, account-pool, and chain-cache
/// mutations. Releases the underlying lock automatically on [`Drop`].
pub struct InsertGuard<'a> {
    _guard: Option<MutexGuard<'a, ()>>,
    reason: String,
}

impl<'a> InsertGuard<'a> {
    /// Acquires `mutex` with debug tracing for `reason` (`chain.AcquireInsert`).
    pub(crate) fn acquire(mutex: &'a Mutex<()>, reason: &str) -> Self {
        tracing::debug!(
            target: targets::CHAIN,
            submodule = "chain-insert-mutex",
            reason = reason,
            "waiting"
        );
        let guard = mutex.lock();
        tracing::debug!(
            target: targets::CHAIN,
            submodule = "chain-insert-mutex",
            reason = reason,
            "acquired"
        );
        Self {
            _guard: Some(guard),
            reason: reason.to_string(),
        }
    }

    /// Creates a detached [`InsertGuard`] for internal unit tests that exercise standalone
    /// pool/cache instances without an enclosing `Chain` mutex.
    #[cfg(test)]
    pub(crate) fn standalone(reason: impl Into<String>) -> InsertGuard<'static> {
        InsertGuard {
            _guard: None,
            reason: reason.into(),
        }
    }

    /// Explicitly releases the insert lock (equivalent to dropping the guard).
    #[inline]
    pub fn unlock(self) {
        drop(self);
    }
}

impl Drop for InsertGuard<'_> {
    fn drop(&mut self) {
        if self._guard.is_some() {
            tracing::debug!(
                target: targets::CHAIN,
                submodule = "chain-insert-mutex",
                reason = %self.reason,
                "released"
            );
        }
    }
}

/// Receives synchronous ledger-change notifications on momentum insertion and rollback
/// (`chain.MomentumEventListener`).
///
/// Callbacks execute while `chain.insert` is held and `momentumPool.changes` is released.
pub trait MomentumEventListener: Send + Sync {
    /// Called after a momentum is committed to the canonical chain.
    fn insert_momentum(&self, detailed: &DetailedMomentum);
    /// Called after each momentum popped during a canonical rollback (most recent first).
    fn delete_momentum(&self, detailed: &DetailedMomentum);
}

/// Registers and unregisters [`MomentumEventListener`]s (`chain.MomentumEventManager`).
pub trait MomentumEventManager: Send + Sync {
    fn register(&self, listener: Arc<dyn MomentumEventListener>);
    fn unregister(&self, listener: &Arc<dyn MomentumEventListener>);
}

/// Persistent momentum-chain pool (`chain.MomentumPool`).
pub trait MomentumPool: Send + Sync {
    /// Returns every canonical momentum strictly above `identifier` (lowest first) along with
    /// its stored state patch (with frontier bookkeeping keys stripped) so the branch can be
    /// re-inserted after a rollback.
    fn capture_branch_above(
        &self,
        insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<Vec<RemovedMomentum>, ChainError>;

    /// Commits a verified momentum transaction on top of the frontier and broadcasts
    /// [`MomentumEventListener::insert_momentum`] after dropping `momentumPool.changes`.
    fn add_momentum_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: MomentumTransaction,
    ) -> Result<(), ChainError>;

    /// Rolls the canonical chain back to `identifier`, broadcasting
    /// [`MomentumEventListener::delete_momentum`] per pop after dropping `momentumPool.changes`.
    fn rollback_to(
        &self,
        insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<(), ChainError>;

    /// Returns a copy-on-write snapshot store over the current frontier momentum.
    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn Momentum>>;

    /// Returns a copy-on-write snapshot store over the committed momentum `identifier`, or `None`.
    fn get_momentum_store(&self, identifier: HashHeight) -> Option<Arc<dyn Momentum>>;
}

/// In-memory unconfirmed account-block pool layered over momentum-confirmed state
/// (`chain.AccountPool`).
pub trait AccountPool: Send + Sync {
    /// Inserts an unconfirmed account-block transaction, resolving forks deterministically by
    /// plasma priority (or Dynamic Plasma price once active) and smallest-hash tie-break.
    fn add_account_block_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError>;

    /// Force-inserts an account-block transaction (bypassing priority and recency admission
    /// checks, and replacing byte-different copies with the same identifier).
    fn force_add_account_block_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError>;

    /// Returns the state patch stored for pooled block `identifier` of `address`, if present.
    fn get_patch(&self, address: Address, identifier: HashHeight) -> Option<Patch>;

    /// Returns the account store at exact `identifier` (stable or pooled), or `None`.
    fn get_account_store(
        &self,
        address: Address,
        identifier: HashHeight,
    ) -> Option<Arc<dyn Account>>;

    /// Returns the account store at the account pool's frontier (including uncommitted blocks).
    fn get_frontier_account_store(&self, address: Address) -> Arc<dyn Account>;

    /// Pre-Dynamic-Plasma momentum content selector respecting block-count and wire-size budgets.
    fn get_new_momentum_content(&self) -> Vec<AccountBlock>;

    /// Lists all uncommitted account blocks across all addresses in the pool.
    fn get_all_uncommitted_account_blocks(&self) -> Vec<AccountBlock>;

    /// Lists uncommitted account blocks for `address`, lowest height first.
    fn get_uncommitted_account_blocks_by_address(&self, address: Address) -> Vec<AccountBlock>;

    /// Captures independent clones of the pool managers for `addresses` so mutations can be
    /// undone via [`Self::restore_uncommitted`].
    fn snapshot_uncommitted(
        &self,
        insert_guard: &InsertGuard<'_>,
        addresses: &[Address],
    ) -> UncommittedSnapshot;

    /// Restores pool managers captured by [`Self::snapshot_uncommitted`], consuming `snapshot`.
    fn restore_uncommitted(
        &self,
        insert_guard: &InsertGuard<'_>,
        snapshot: Option<UncommittedSnapshot>,
    ) -> Result<(), ChainError>;
}

/// Derived chain cache manager (`chain.ChainCache`).
pub trait ChainCache: Send + Sync {
    /// Applies `detailed` and its ledger `changes` to the derived cache at the frontier.
    fn update_cache(
        &self,
        insert_guard: &InsertGuard<'_>,
        detailed: &DetailedMomentum,
        changes: Option<&Patch>,
    ) -> Result<(), ChainError>;

    /// Rolls the derived cache back to `identifier`.
    fn rollback_cache_to(
        &self,
        insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<(), ChainError>;

    /// Returns a read view anchored at `identifier`, or `None` if above cache frontier or stopped.
    fn get_cache_store(&self, identifier: HashHeight) -> Option<Arc<dyn Cache>>;

    /// Returns a read view anchored at the cache frontier, or `None` if stopped.
    fn get_frontier_cache_store(&self) -> Option<Arc<dyn Cache>>;
}

/// Full dual-ledger chain module (`chain.Chain`).
pub trait Chain:
    Genesis + AccountPool + MomentumPool + MomentumEventManager + ChainCache + Send + Sync
{
    fn init(&self) -> Result<(), ChainError>;
    fn start(&self) -> Result<(), ChainError>;
    fn stop(&self) -> Result<(), ChainError>;

    /// Acquires the chain-wide insert lock, returning an RAII [`InsertGuard`].
    fn acquire_insert(&self, reason: &str) -> InsertGuard<'_>;
}
