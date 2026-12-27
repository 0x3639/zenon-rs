//! Core multi-impl chain traits (`MomentumEventListener`) and RAII [`InsertGuard`].
//!
//! Single-impl v1 traits (`MomentumEventManager`, `MomentumPool`, `AccountPool`, `ChainCache`,
//! `Chain`) are collapsed in v2 into concrete structs (`MomentumEventHub`, `MomentumPool`,
//! `AccountPool`, `ChainCache`, `Chain`).

use zenon_common::logs::targets;
use zenon_common::sync::{Mutex, MutexGuard};
use zenon_common::zdebug;
use zenon_nom::DetailedMomentum;

use crate::account_pool::AccountPool;

/// RAII token proving ownership of `Chain::insert` (`L1`, `chain.AcquireInsert`).
///
/// Enforces single-writer serialization across momentum, account-pool, and chain-cache
/// mutations. Releases the underlying lock automatically on [`Drop`], after closing the reorg
/// window that a rollback under this guard opened (see [`crate::admission_fence`]).
pub struct InsertGuard<'a> {
    guard: Option<MutexGuard<'a, ()>>,
    /// The pool of the chain this guard belongs to; `None` for a bare mutex.
    pool: Option<&'a AccountPool>,
    reason: String,
}

impl<'a> InsertGuard<'a> {
    /// Acquires `mutex` (`L1`) with debug logging for `reason` (`chain.AcquireInsert`).
    pub fn acquire(mutex: &'a Mutex<()>, reason: &str) -> Self {
        zdebug!(
            target: targets::CHAIN,
            submodule = "chain-insert-mutex",
            reason = reason,
            "waiting"
        );
        let guard = mutex.lock();
        zdebug!(
            target: targets::CHAIN,
            submodule = "chain-insert-mutex",
            reason = reason,
            "acquired"
        );
        Self::from_lock(guard, reason)
    }

    /// Makes this the guard of the chain that owns `pool`.
    pub(crate) fn with_pool(mut self, pool: &'a AccountPool) -> Self {
        self.pool = Some(pool);
        self
    }

    /// Wraps the lock already taken through `guard`.
    pub(crate) fn from_lock(guard: MutexGuard<'a, ()>, reason: &str) -> Self {
        Self {
            guard: Some(guard),
            pool: None,
            reason: reason.to_string(),
        }
    }

    /// Creates a detached [`InsertGuard`] for internal unit tests that exercise standalone
    /// pool/cache instances without an enclosing `Chain` mutex.
    #[cfg(test)]
    pub(crate) fn standalone(reason: impl Into<String>) -> InsertGuard<'static> {
        InsertGuard {
            guard: None,
            pool: None,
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
        if let Some(pool) = self.pool {
            pool.end_reorg_window();
        }
        if self.guard.take().is_some() {
            zdebug!(
                target: targets::CHAIN,
                submodule = "chain-insert-mutex",
                reason = %self.reason,
                "released"
            );
        }
        if let Some(pool) = self.pool {
            pool.fence().insert_lock_released();
        }
    }
}

/// Receives synchronous ledger-change notifications on momentum insertion and rollback
/// (`chain.MomentumEventListener`).
///
/// Callbacks execute while `Chain::insert` (`L1`) is held and all lower-ranked store/pool locks
/// are released (unlock-before-callback law).
pub trait MomentumEventListener: Send + Sync {
    /// Called after a momentum is committed to the canonical chain.
    fn insert_momentum(&self, detailed: &DetailedMomentum);
    /// Called after each momentum popped during a canonical rollback (most recent first). A block
    /// is left out of `detailed` if another one of the momentum had taken its height.
    fn delete_momentum(&self, detailed: &DetailedMomentum);
}
