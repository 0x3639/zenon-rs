//! In-memory unconfirmed account-block pool layered over momentum-confirmed state
//! (`chain/account_pool.go`).
//!
//! Lock hierarchy (`OWNERSHIP.tsv` line 8):
//! - `chain.insert` (`&InsertGuard<'_>`) -> `accountPool.changes` ->
//!   `{momentumPool.changes, chainCache.changes, accountPool.plasma, memdbManager.changes}`
//! - `accountPool.plasma` is a strict leaf lock (never held across store reads or `changes`).
//! - `insert_momentum` and `delete_momentum` refresh `dynamic_plasma` BEFORE acquiring `changes`.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::Arc;

use alloy_rlp::Encodable as _;
use lru::LruCache;
use parking_lot::Mutex;
use zenon_common::db::{get_frontier_identifier, Db, Manager, MemDbManager, Patch};
#[cfg(test)]
use zenon_common::db::{DbError, Transaction};
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{is_embedded_address, Address, Hash, HashHeight};
use zenon_nom::{
    account_block_rlp_length, encode_momentum, AccountBlock, AccountBlockTransaction,
    DetailedMomentum, Momentum, MomentumContent, BLOCK_TYPE_CONTRACT_SEND,
    BLOCK_TYPE_GENESIS_RECEIVE,
};
use zenon_pow::dp::{DpError, DynamicPlasma};

use crate::account::new_account_store;
use crate::acknowledgement_recency::{
    check_opt_requirement, AcknowledgementRequirement, CacheStoreAt,
};
use crate::error::{is_acknowledgement_rejection, ChainError};
use crate::interface::{AccountPool, InsertGuard, MomentumEventListener};
use crate::store::{Account as AccountStoreTrait, Momentum as MomentumStoreTrait};

/// Largest RLP-encoded `DetailedMomentum` that fits in a protocol message
/// (`chain.maxDetailedMomentumWireSize = 10 MiB - 2 MiB - 4 KiB = 8,384,512`).
pub const MAX_DETAILED_MOMENTUM_WIRE_SIZE: usize = 10 * 1024 * 1024 - 2 * 1024 * 1024 - 4096;

/// Number of distinct over-budget pending block hashes remembered to suppress repeated warnings
/// (`chain.oversizedReportMemory`).
pub const OVERSIZED_REPORT_MEMORY: usize = 1024;

/// Supplies the momentum-confirmed ("stable") database of an account chain — the base under
/// the account pool's in-memory managers (`chain.Stable`).
pub trait Stable: Send + Sync {
    fn get_stable_account_db(&self, address: Address) -> Arc<dyn Db>;
    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStoreTrait>>;
}

/// Internal extension of [`Manager`] adding cloning for `AccountPool` snapshots (`db.Cloneable`).
pub(crate) trait AccountDbManager: Manager {
    fn clone_account_db(&self) -> Option<Arc<dyn AccountDbManager>>;
}

impl AccountDbManager for MemDbManager {
    fn clone_account_db(&self) -> Option<Arc<dyn AccountDbManager>> {
        Some(self.clone_concrete())
    }
}

pub(crate) struct AccountManager {
    pub(crate) db: Arc<dyn AccountDbManager>,
    pub(crate) blocks: HashMap<u64, AccountBlock>,
    /// Incremented whenever `rebuild` publishes a new wrapper around a rebased DB so callers
    /// (and failure-isolation tests) can distinguish rebuilt entries from untouched ones.
    pub(crate) generation: u64,
}

impl AccountManager {
    pub(crate) fn new(db: Arc<dyn AccountDbManager>) -> Self {
        Self {
            db,
            blocks: HashMap::new(),
            generation: 0,
        }
    }

    pub(crate) fn add(
        &mut self,
        transaction: &mut AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        self.db.add(transaction)?;

        let block = transaction.block.copy();
        let descendants: Vec<AccountBlock> = block
            .descendant_blocks
            .iter()
            .map(AccountBlock::copy)
            .collect();
        self.blocks.insert(block.height, block);
        for d in descendants {
            self.blocks.insert(d.height, d);
        }
        Ok(())
    }

    pub(crate) fn pop(&mut self) -> Result<(), ChainError> {
        let frontier = self
            .db
            .frontier()
            .map(|d| get_frontier_identifier(&*d))
            .unwrap_or(HashHeight::ZERO);
        self.db.pop()?;
        let new_frontier = self
            .db
            .frontier()
            .map(|d| get_frontier_identifier(&*d))
            .unwrap_or(HashHeight::ZERO);
        if let Some(start) = new_frontier.height.checked_add(1) {
            for height in start..=frontier.height {
                self.blocks.remove(&height);
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn block_by_height(&self, height: u64) -> Result<AccountBlock, ChainError> {
        self.blocks
            .get(&height)
            .map(AccountBlock::copy)
            .ok_or(ChainError::BlockHeightNotFound)
    }

    /// Returns an independent clone of this manager sharing immutable version snapshots.
    pub(crate) fn clone_manager(&self) -> Option<Self> {
        let cloned_db = self.db.clone_account_db()?;
        let mut blocks = HashMap::with_capacity(self.blocks.len());
        for (&height, block) in &self.blocks {
            blocks.insert(height, block.copy());
        }
        Some(Self {
            db: cloned_db,
            blocks,
            generation: self.generation,
        })
    }
}

/// Captures independent clones of the pool managers for a set of addresses so mutations can be
/// undone after a failed insertion (`chain.UncommittedSnapshot`).
pub struct UncommittedSnapshot {
    managers: HashMap<Address, Option<AccountManager>>,
}

struct AccountPoolInner {
    managers: HashMap<Address, AccountManager>,
    cache_at: Option<CacheStoreAt>,
    acknowledgement: Option<AcknowledgementRequirement>,
    acknowledgement_err: Option<Arc<ChainError>>,
}

/// Concrete [`AccountPool`] layering per-address in-memory uncommitted overlays on top of a
/// [`Stable`] momentum-confirmed state (`chain.accountPool`).
pub struct AccountPoolImpl {
    stable: Arc<dyn Stable>,
    params: Arc<ProtocolParams>,
    changes: Mutex<AccountPoolInner>,
    /// Leaf lock guarding the cached frontier Dynamic Plasma pricing context (`ap.plasmaMu`).
    plasma: Mutex<Option<DynamicPlasma>>,
    /// Bounded cache remembering oversized pending block hashes already warned about.
    oversized_reported: Mutex<Option<LruCache<Hash, ()>>>,
    #[cfg(test)]
    warning_sink: Mutex<Option<Vec<String>>>,
}

impl AccountPoolImpl {
    /// Creates a standalone [`AccountPoolImpl`] with default Alphanet [`ProtocolParams`]
    /// (`chain.NewAccountPool`).
    pub fn new(stable: Arc<dyn Stable>) -> Arc<Self> {
        Self::with_params(stable, Arc::new(ProtocolParams::default()))
    }

    /// Creates a standalone [`AccountPoolImpl`] with explicit [`ProtocolParams`].
    pub fn with_params(stable: Arc<dyn Stable>, params: Arc<ProtocolParams>) -> Arc<Self> {
        Arc::new(Self {
            stable,
            params,
            changes: Mutex::new(AccountPoolInner {
                managers: HashMap::new(),
                cache_at: None,
                acknowledgement: None,
                acknowledgement_err: None,
            }),
            plasma: Mutex::new(None),
            oversized_reported: Mutex::new(None),
            #[cfg(test)]
            warning_sink: Mutex::new(None),
        })
    }

    /// Wires the chain-cache lookup used by the acknowledgement recency rule (`ap.cacheAt`).
    pub fn set_cache_at(&self, cache_at: Option<CacheStoreAt>) {
        let mut inner = self.changes.lock();
        inner.cache_at = cache_at;
    }

    /// Recomputes the cached Dynamic Plasma pricing context from the committed frontier momentum
    /// (`ap.refreshDynamicPlasma`).
    ///
    /// Called at chain start-up and on every momentum insert/rollback BEFORE acquiring `changes`.
    pub fn refresh_dynamic_plasma(&self) {
        let plasma = self.compute_dynamic_plasma();
        let mut guard = self.plasma.lock();
        *guard = plasma;
    }

    /// Reads the acknowledgement recency rule for the committed frontier so inserts after start-up
    /// are checked before the first momentum event (`ap.primeAcknowledgement`).
    pub fn prime_acknowledgement(&self) {
        let mut inner = self.changes.lock();
        self.refresh_acknowledgement_locked(&mut inner);
    }

    fn compute_dynamic_plasma(&self) -> Option<DynamicPlasma> {
        let store = self.stable.get_frontier_momentum_store()?;
        let active = match store.is_spork_active(&self.params.spork_ids.dynamic_plasma) {
            Ok(v) => v,
            Err(err) => {
                tracing::warn!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    reason = %err,
                    "using legacy plasma-ratio comparator"
                );
                return None;
            }
        };
        if !active {
            return None;
        }
        let previous = match store.get_frontier_momentum() {
            Ok(Some(m)) => m,
            Ok(None) => {
                tracing::warn!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    reason = "frontier momentum is nil",
                    "using legacy plasma-ratio comparator"
                );
                return None;
            }
            Err(err) => {
                tracing::warn!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    reason = %err,
                    "using legacy plasma-ratio comparator"
                );
                return None;
            }
        };
        let config = match store.get_plasma_variables() {
            Ok(c) => c,
            Err(err) => {
                tracing::warn!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    reason = %err,
                    "using legacy plasma-ratio comparator"
                );
                return None;
            }
        };
        Some(DynamicPlasma::new(&previous, config))
    }

    /// Returns the existing pooled [`AccountManager`] for `address`, if any, without opening
    /// a stable account DB snapshot or allocating an empty manager on a miss.
    ///
    /// Read paths (`get_patch`, `get_account_store`, `get_frontier_account_store`,
    /// `get_uncommitted_account_blocks_by_address`) MUST use this helper; only write paths
    /// (`add_account_block_transaction`, rollback) should call [`Self::get_account_manager_locked`].
    fn lookup_account_manager_locked(
        inner: &AccountPoolInner,
        address: Address,
    ) -> Option<&AccountManager> {
        inner.managers.get(&address)
    }

    fn get_account_manager_locked<'a>(
        &self,
        inner: &'a mut AccountPoolInner,
        address: Address,
    ) -> &'a mut AccountManager {
        inner.managers.entry(address).or_insert_with(|| {
            let stable_db = self.stable.get_stable_account_db(address);
            AccountManager::new(MemDbManager::new(stable_db))
        })
    }

    fn get_stable_account_store(&self, address: Address) -> Arc<dyn AccountStoreTrait> {
        let mem_mgr = MemDbManager::new(self.stable.get_stable_account_db(address));
        let frontier_db = mem_mgr
            .frontier()
            .expect("fresh MemDbManager always has a frontier");
        new_account_store(address, frontier_db)
    }

    fn get_frontier_account_store_locked(
        &self,
        inner: &AccountPoolInner,
        address: Address,
    ) -> Arc<dyn AccountStoreTrait> {
        let Some(manager) = Self::lookup_account_manager_locked(inner, address) else {
            return self.get_stable_account_store(address);
        };
        let db = manager
            .db
            .frontier()
            .expect("account manager frontier is unavailable");
        new_account_store(address, db)
    }

    fn can_rollback_locked(
        &self,
        inner: &mut AccountPoolInner,
        block: &AccountBlock,
    ) -> Result<(), ChainError> {
        let address = block.address;
        let identifier = block.identifier();
        let previous = block.previous();

        let stable = self.get_stable_account_store(address);
        let stable_identifier = stable.identifier();

        // Can't insert at all since it's too old.
        if stable_identifier.height >= identifier.height {
            tracing::info!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?block.header(),
                reason = "older than stable identifier",
                stable_identifier = ?stable_identifier,
                "failed to insert account-block-transaction"
            );
            return Err(ChainError::FailedToAddAccountBlockTransaction(format!(
                "reason:older than stable identifier; stable-identifier:{stable_identifier:?}; identifier:{identifier:?}"
            )));
        }

        // A batch may start below the block's own height, so check previous against stable too.
        if previous.height < stable_identifier.height {
            tracing::info!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?block.header(),
                reason = "previous below stable identifier",
                stable_identifier = ?stable_identifier,
                "failed to insert account-block-transaction"
            );
            return Err(ChainError::FailedToAddAccountBlockTransaction(format!(
                "reason:previous below stable identifier; stable-identifier:{stable_identifier:?}; identifier:{identifier:?}"
            )));
        }

        let frontier = self.get_frontier_account_store_locked(inner, address);
        let frontier_identifier = frontier.identifier();

        // The zero identifier opens an account and has no predecessor block to match.
        if previous.height == 0 {
            if previous != HashHeight::ZERO {
                tracing::info!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    header = ?block.header(),
                    reason = "previous mismatch",
                    frontier_identifier = ?frontier_identifier,
                    "failed to insert account-block-transaction"
                );
                return Err(ChainError::FailedToAddAccountBlockTransaction(format!(
                    "reason:missing previous; frontier-identifier:{frontier_identifier:?}; identifier:{identifier:?}"
                )));
            }
            return Ok(());
        }

        let true_previous = frontier.by_height(previous.height).map_err(|err| {
            tracing::info!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?block.header(),
                reason = %err,
                frontier_identifier = ?frontier_identifier,
                "failed to insert account-block-transaction"
            );
            ChainError::FailedToAddAccountBlockTransaction(format!(
                "reason:{err}; frontier-identifier:{frontier_identifier:?}; identifier:{identifier:?}"
            ))
        })?;
        let Some(true_previous) = true_previous else {
            tracing::info!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?block.header(),
                reason = "no previous",
                frontier_identifier = ?frontier_identifier,
                "failed to insert account-block-transaction"
            );
            return Err(ChainError::FailedToAddAccountBlockTransaction(format!(
                "reason:missing previous; frontier-identifier:{frontier_identifier:?}; identifier:{identifier:?}"
            )));
        };
        if true_previous.identifier() != previous {
            tracing::info!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?block.header(),
                reason = "previous mismatch",
                frontier_identifier = ?frontier_identifier,
                "failed to insert account-block-transaction"
            );
            return Err(ChainError::FailedToAddAccountBlockTransaction(format!(
                "reason:previous mismatch; frontier-identifier:{frontier_identifier:?}; identifier:{identifier:?}"
            )));
        }

        Ok(())
    }

    pub(crate) fn higher_priority(
        &self,
        a: &AccountBlock,
        b: &AccountBlock,
    ) -> Result<(), ChainError> {
        let plasma = { *self.plasma.lock() };
        if let Some(dp) = plasma {
            return higher_priced_block(dp, a, b);
        }

        let a_lhs = a.total_plasma.wrapping_mul(b.base_plasma);
        let b_rhs = b.total_plasma.wrapping_mul(a.base_plasma);
        if a_lhs < b_rhs {
            return Err(ChainError::PlasmaRatioIsWorse);
        } else if a_lhs == b_rhs && a.hash.bytes() >= b.hash.bytes() {
            return Err(ChainError::HashTieBreak);
        }
        Ok(())
    }

    fn check_acknowledgement_locked(
        inner: &mut AccountPoolInner,
        block: &AccountBlock,
    ) -> Result<(), ChainError> {
        if let Some(ref err) = inner.acknowledgement_err {
            if !is_embedded_address(block.address) {
                return Err(ChainError::Other(format!(
                    "momentum-acknowledged recency rule unreadable at the frontier: {err}"
                )));
            }
        }
        check_opt_requirement(inner.acknowledgement.as_mut(), block)
    }

    fn check_uncommitted_blocks_count_locked(
        &self,
        inner: &mut AccountPoolInner,
        address: Address,
    ) -> Result<(), ChainError> {
        let frontier = self
            .get_frontier_account_store_locked(inner, address)
            .frontier()
            .map_err(|err| {
                tracing::info!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    reason = %err,
                    "failed to get frontier block"
                );
                ChainError::FailedToAddAccountBlockTransaction(format!(
                    "reason:{err}; address:{address}"
                ))
            })?;
        let stable_frontier = self
            .get_stable_account_store(address)
            .frontier()
            .map_err(|err| {
                tracing::info!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    reason = %err,
                    "failed to get stable frontier block"
                );
                ChainError::FailedToAddAccountBlockTransaction(format!(
                    "reason:{err}; address:{address}"
                ))
            })?;
        let Some(frontier) = frontier else {
            return Ok(());
        };
        // A never-committed account has no stable frontier yet; treat it as height 0.
        let stable_height = stable_frontier.map_or(0, |b| b.height);
        let uncommitted_block_count = frontier.height.saturating_sub(stable_height);
        if uncommitted_block_count.saturating_add(1)
            > self.params.max_uncommitted_blocks_per_account
            || uncommitted_block_count >= self.params.max_uncommitted_blocks_per_account
        {
            tracing::info!(
                target: targets::CHAIN,
                module = "account-pool",
                address = %address,
                "max uncommitted blocks per account reached"
            );
            return Err(ChainError::FailedToAddAccountBlockTransaction(format!(
                "reason: max uncommitted blocks per account reached; address:{address}"
            )));
        }
        Ok(())
    }

    fn add_account_block_transaction_locked(
        &self,
        inner: &mut AccountPoolInner,
        mut transaction: AccountBlockTransaction,
        force_add: bool,
    ) -> Result<(), ChainError> {
        let address = transaction.block.address;
        let identifier = transaction.block.identifier();
        let previous = transaction.block.previous();
        let header = transaction.block.header();

        if !force_add {
            if let Err(err) = Self::check_acknowledgement_locked(inner, &transaction.block) {
                tracing::info!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    header = ?header,
                    reason = %err,
                    "rejecting account-block that fails the momentum-acknowledged recency rule"
                );
                return Err(err);
            }
        }

        let frontier = self.get_frontier_account_store_locked(inner, address);
        let frontier_identifier = frontier.identifier();

        // Fast-forward insert on top of chain.
        if previous == frontier_identifier {
            if !force_add && !is_embedded_address(address) {
                self.check_uncommitted_blocks_count_locked(inner, address)?;
            }
            tracing::info!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?header,
                "fast-forward inserting account-block"
            );
            return self
                .get_account_manager_locked(inner, address)
                .add(&mut transaction);
        }

        // Already inserted check.
        let true_block = frontier.by_height(identifier.height).map_err(|err| {
            tracing::info!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?header,
                reason = %err,
                frontier_identifier = ?frontier_identifier,
                "failed to insert account-block-transaction"
            );
            ChainError::FailedToAddAccountBlockTransaction(format!(
                "reason:{err}; frontier-identifier:{frontier_identifier:?}; identifier:{identifier:?}"
            ))
        })?;
        let is_same_identifier = true_block
            .as_ref()
            .is_some_and(|tb| tb.identifier() == identifier);
        if is_same_identifier {
            let same_bytes = true_block
                .as_ref()
                .is_some_and(|tb| tb.equal_bytes(&transaction.block));
            if !force_add || same_bytes {
                tracing::info!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    header = ?header,
                    "account-block is already inserted"
                );
                return Ok(());
            }
            tracing::info!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?header,
                "replacing account-block with different bytes but same identifier"
            );
        }

        self.can_rollback_locked(inner, &transaction.block)?;

        // Competitor is the pool block at the first height the incoming block occupies.
        let competitor = frontier
            .by_height(previous.height.wrapping_add(1))
            .map_err(|err| {
            tracing::info!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?header,
                reason = %err,
                frontier_identifier = ?frontier_identifier,
                "failed to insert account-block-transaction"
            );
            ChainError::FailedToAddAccountBlockTransaction(format!(
                "reason:{err}; frontier-identifier:{frontier_identifier:?}; identifier:{identifier:?}"
            ))
        })?;
        if let Some(ref competitor) = competitor {
            if let Err(err) = self.higher_priority(&transaction.block, competitor) {
                if !force_add {
                    tracing::info!(
                        target: targets::CHAIN,
                        module = "account-pool",
                        header = ?header,
                        reason = %err,
                        frontier_identifier = ?frontier_identifier,
                        "failed to insert account-block-transaction"
                    );
                    return Err(err);
                }
            }
        }

        let manager = self.get_account_manager_locked(inner, address);

        // A same-identifier replacement leaves the hash later uncommitted blocks chain onto
        // unchanged: collect them top down with deep-copied patches, then re-add bottom up.
        let mut keep: Vec<AccountBlockTransaction> = Vec::new();
        if is_same_identifier {
            let mut height = frontier_identifier.height;
            while height > identifier.height {
                let later = match frontier.by_height(height) {
                    Ok(Some(b)) => b,
                    Ok(None) => {
                        tracing::info!(
                            target: targets::CHAIN,
                            module = "account-pool",
                            header = ?header,
                            reason = "can't read later pending block",
                            height = height,
                            "failed to insert account-block-transaction"
                        );
                        return Err(ChainError::FailedToAddAccountBlockTransaction(format!(
                            "reason:can't read later pending block; frontier-identifier:{frontier_identifier:?}; identifier:{identifier:?}"
                        )));
                    }
                    Err(err) => {
                        tracing::info!(
                            target: targets::CHAIN,
                            module = "account-pool",
                            header = ?header,
                            reason = "can't read later pending block",
                            height = height,
                            err = %err,
                            "failed to insert account-block-transaction"
                        );
                        return Err(ChainError::FailedToAddAccountBlockTransaction(format!(
                            "reason:can't read later pending block; frontier-identifier:{frontier_identifier:?}; identifier:{identifier:?}"
                        )));
                    }
                };

                // Loop-termination guard BEFORE any patch read or allocation:
                // each block's previous must sit strictly below the block itself.
                if later.previous().height >= later.height {
                    tracing::info!(
                        target: targets::CHAIN,
                        module = "account-pool",
                        header = ?header,
                        reason = "non-descending previous height",
                        height = later.previous().height,
                        block_height = later.height,
                        "failed to insert account-block-transaction"
                    );
                    return Err(ChainError::FailedToAddAccountBlockTransaction(format!(
                        "reason:non-descending previous height; frontier-identifier:{frontier_identifier:?}; identifier:{identifier:?}"
                    )));
                }

                let Some(stored) = manager.db.get_patch(later.identifier()) else {
                    tracing::info!(
                        target: targets::CHAIN,
                        module = "account-pool",
                        header = ?header,
                        reason = "missing later pending patch",
                        height = later.height,
                        "failed to insert account-block-transaction"
                    );
                    return Err(ChainError::FailedToAddAccountBlockTransaction(format!(
                        "reason:missing later pending patch; frontier-identifier:{frontier_identifier:?}; identifier:{identifier:?}"
                    )));
                };

                // Deep-copy the patch bytes so re-add never aliases stored or snapshotted patches.
                let copied_bytes = stored.dump().to_vec();
                let patch = Patch::from_dump(&copied_bytes).map_err(|err| {
                    tracing::info!(
                        target: targets::CHAIN,
                        module = "account-pool",
                        header = ?header,
                        reason = "can't copy later pending patch",
                        height = later.height,
                        err = %err,
                        "failed to insert account-block-transaction"
                    );
                    ChainError::FailedToAddAccountBlockTransaction(format!(
                        "reason:can't copy later pending patch; frontier-identifier:{frontier_identifier:?}; identifier:{identifier:?}"
                    ))
                })?;
                let next_height = later.previous().height;
                keep.push(AccountBlockTransaction::new(later, patch));
                height = next_height;
            }
            keep.reverse();
        }

        // Roll back blocks until the frontier equals `previous`, then insert this transaction.
        loop {
            let current_identifier = manager
                .db
                .frontier()
                .map(|d| get_frontier_identifier(&*d))
                .unwrap_or(HashHeight::ZERO);
            if current_identifier == previous {
                break;
            }
            tracing::info!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?header,
                current_identifier = ?current_identifier,
                "rolling back account-block-transaction"
            );
            if let Err(err) = manager.pop() {
                tracing::info!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    header = ?header,
                    reason = %err,
                    frontier_identifier = ?current_identifier,
                    "failed to insert account-block-transaction. can't pop manager"
                );
                return Err(ChainError::FailedToAddAccountBlockTransaction(format!(
                    "can't pop manager; reason:{err}; frontier-identifier:{current_identifier:?}; identifier:{identifier:?}"
                )));
            }
        }

        tracing::info!(
            target: targets::CHAIN,
            module = "account-pool",
            header = ?header,
            "inserting account-block after rollback"
        );
        manager.add(&mut transaction)?;

        for mut later in keep {
            if let Err(err) = manager.add(&mut later) {
                tracing::warn!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    reason = %err,
                    header = ?later.block.header(),
                    "dropping later pending account-blocks after replacement"
                );
                break;
            }
        }

        Ok(())
    }

    fn refresh_acknowledgement_locked(&self, inner: &mut AccountPoolInner) {
        inner.acknowledgement = None;
        inner.acknowledgement_err = None;
        let Some(ref cache_at) = inner.cache_at else {
            return;
        };
        let Some(frontier) = self.stable.get_frontier_momentum_store() else {
            return;
        };
        match AcknowledgementRequirement::new(
            Some(frontier),
            Some(Arc::clone(cache_at)),
            &self.params,
        ) {
            Ok(requirement) => {
                inner.acknowledgement = requirement;
            }
            Err(err) => {
                tracing::warn!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    reason = %err,
                    "refusing user account-blocks: the momentum-acknowledged recency rule cannot be read"
                );
                inner.acknowledgement_err = Some(Arc::new(err));
            }
        }
    }

    fn evict_failing_acknowledgements_locked(&self, inner: &mut AccountPoolInner) {
        let Some(mut requirement) = inner.acknowledgement.take() else {
            return;
        };
        let addresses: Vec<Address> = inner.managers.keys().copied().collect();
        for address in addresses {
            if is_embedded_address(address) {
                continue;
            }
            let Some(manager) = inner.managers.get_mut(&address) else {
                continue;
            };
            let mut cutoff = 0u64;
            let mut reason: Option<ChainError> = None;
            for (&height, block) in &manager.blocks {
                if let Err(err) = requirement.check(block) {
                    if !is_acknowledgement_rejection(&err) {
                        tracing::warn!(
                            target: targets::CHAIN,
                            module = "account-pool",
                            block = ?block.header(),
                            reason = %err,
                            "keeping block whose momentum-acknowledged can't be checked"
                        );
                        continue;
                    }
                    if cutoff == 0 || height < cutoff {
                        cutoff = height;
                        reason = Some(err);
                    }
                }
            }
            if cutoff == 0 {
                continue;
            }
            tracing::info!(
                target: targets::CHAIN,
                module = "account-pool",
                address = %address,
                cutoff_height = cutoff,
                reason = ?reason,
                "evicting stale momentum-acknowledged suffix"
            );
            let mut drop_manager = false;
            loop {
                let frontier = manager
                    .db
                    .frontier()
                    .map(|d| get_frontier_identifier(&*d))
                    .unwrap_or(HashHeight::ZERO);
                if frontier.height < cutoff {
                    break;
                }
                if let Err(err) = manager.pop() {
                    tracing::error!(
                        target: targets::CHAIN,
                        module = "account-pool",
                        address = %address,
                        frontier = ?frontier,
                        reason = %err,
                        "failed to pop stale momentum-acknowledged block"
                    );
                    drop_manager = true;
                    break;
                }
            }
            if drop_manager || manager.blocks.is_empty() {
                inner.managers.remove(&address);
            }
        }
        inner.acknowledgement = Some(requirement);
    }

    fn rebuild_locked(
        &self,
        inner: &mut AccountPoolInner,
        detailed: &DetailedMomentum,
    ) -> Result<(), ChainError> {
        let addresses: Vec<Address> = inner.managers.keys().copied().collect();
        tracing::debug!(
            target: targets::CHAIN,
            module = "account-pool",
            momentum_identifier = ?detailed.momentum.identifier(),
            "started rebuilding account-pool"
        );

        let mut first_err: Option<ChainError> = None;
        for address in addresses {
            tracing::debug!(
                target: targets::CHAIN,
                module = "account-pool",
                address = %address,
                "start rebuilding"
            );
            let Some(mut old_manager) = inner.managers.remove(&address) else {
                continue;
            };
            let new_stable = self.stable.get_stable_account_db(address);
            let new_stable_height = get_frontier_identifier(&*new_stable).height;
            let old_frontier_height = old_manager
                .db
                .frontier()
                .map(|d| get_frontier_identifier(&*d).height)
                .unwrap_or(0);

            if new_stable_height >= old_frontier_height {
                tracing::debug!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    address = %address,
                    "no uncommitted changes"
                );
                continue;
            }

            if let Err(err) = old_manager.db.rebase(Arc::clone(&new_stable)) {
                tracing::error!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    address = %address,
                    reason = %err,
                    "rebuild failed, dropping pending blocks for address"
                );
                if first_err.is_none() {
                    first_err = Some(ChainError::Other(format!(
                        "account pool rebuild error. Unable to rebase address {address}. Reason {err}"
                    )));
                }
                continue;
            }

            let mut invalid_from = 0u64;
            let heights: Vec<u64> = old_manager.blocks.keys().copied().collect();
            for height in heights {
                if height <= new_stable_height {
                    old_manager.blocks.remove(&height);
                    continue;
                }
                if let Some(block) = old_manager.blocks.get(&height) {
                    if block.momentum_acknowledged.height > detailed.momentum.height {
                        tracing::info!(
                            target: targets::CHAIN,
                            module = "account-pool",
                            address = %address,
                            block = ?block.header(),
                            ma_height = block.momentum_acknowledged.height,
                            frontier_height = detailed.momentum.height,
                            "dropping block with momentum-acknowledged above frontier"
                        );
                        if invalid_from == 0 || height < invalid_from {
                            invalid_from = height;
                        }
                    }
                }
            }
            if invalid_from != 0 {
                old_manager
                    .blocks
                    .retain(|&height, _| height < invalid_from);
                let mut pop_failed = false;
                loop {
                    let frontier = old_manager
                        .db
                        .frontier()
                        .map(|d| get_frontier_identifier(&*d))
                        .unwrap_or(HashHeight::ZERO);
                    if frontier.height < invalid_from {
                        break;
                    }
                    if let Err(err) = old_manager.db.pop() {
                        tracing::error!(
                            target: targets::CHAIN,
                            module = "account-pool",
                            address = %address,
                            frontier = ?frontier,
                            invalid_from = invalid_from,
                            reason = %err,
                            "failed to pop invalid-MA suffix from DB manager"
                        );
                        if first_err.is_none() {
                            first_err = Some(ChainError::Other(format!(
                                "account pool rebuild error. Unable to pop invalid-MA suffix for address {address}. Reason {err}"
                            )));
                        }
                        pop_failed = true;
                        break;
                    }
                }
                if pop_failed {
                    continue;
                }
            }

            if old_manager.blocks.is_empty() {
                tracing::debug!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    address = %address,
                    "rebuild produced no blocks, dropping manager"
                );
                continue;
            }

            let num_uncommitted = old_manager.blocks.len();
            inner.managers.insert(
                address,
                AccountManager {
                    db: old_manager.db,
                    blocks: old_manager.blocks,
                    generation: old_manager.generation.wrapping_add(1),
                },
            );
            tracing::debug!(
                target: targets::CHAIN,
                module = "account-pool",
                address = %address,
                num_uncommitted = num_uncommitted,
                "successfully rebuild"
            );
        }

        tracing::debug!(
            target: targets::CHAIN,
            module = "account-pool",
            "finished rebuilding account-pool"
        );
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    pub(crate) fn delete_momentum_opt(&self, detailed: Option<&DetailedMomentum>) {
        self.refresh_dynamic_plasma();

        let mut inner = self.changes.lock();
        if let Some(detailed) = detailed {
            let mut touched: HashSet<Address> = HashSet::new();
            let mut rolled_back_sends: HashSet<Hash> = HashSet::new();
            for block in &detailed.account_blocks {
                touched.insert(block.address);
                if block.is_send_block() {
                    rolled_back_sends.insert(block.hash);
                }
            }
            for address in touched {
                inner.managers.remove(&address);
            }

            if !rolled_back_sends.is_empty() {
                let orphaned: Vec<Address> = inner
                    .managers
                    .iter()
                    .filter_map(|(&address, manager)| {
                        let has_orphan = manager.blocks.values().any(|block| {
                            block.is_receive_block()
                                && block.block_type != BLOCK_TYPE_GENESIS_RECEIVE
                                && rolled_back_sends.contains(&block.from_block_hash)
                        });
                        has_orphan.then_some(address)
                    })
                    .collect();
                for address in orphaned {
                    inner.managers.remove(&address);
                }
            }

            let popped_height = detailed.momentum.height;
            let addresses: Vec<Address> = inner.managers.keys().copied().collect();
            for address in addresses {
                let Some(manager) = inner.managers.get_mut(&address) else {
                    continue;
                };
                let mut cutoff = 0u64;
                for (&height, block) in &manager.blocks {
                    if block.momentum_acknowledged.height > 0
                        && block.momentum_acknowledged.height >= popped_height
                        && (cutoff == 0 || height < cutoff)
                    {
                        cutoff = height;
                    }
                }
                if cutoff == 0 {
                    continue;
                }
                tracing::info!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    address = %address,
                    cutoff_height = cutoff,
                    popped_height = popped_height,
                    "truncating stale momentum-acknowledged suffix"
                );
                let mut drop_manager = false;
                loop {
                    let frontier = manager
                        .db
                        .frontier()
                        .map(|d| get_frontier_identifier(&*d))
                        .unwrap_or(HashHeight::ZERO);
                    if frontier.height < cutoff {
                        break;
                    }
                    if let Err(err) = manager.pop() {
                        tracing::error!(
                            target: targets::CHAIN,
                            module = "account-pool",
                            address = %address,
                            frontier = ?frontier,
                            reason = %err,
                            "failed to pop stale block during truncation"
                        );
                        drop_manager = true;
                        break;
                    }
                }
                if drop_manager || manager.blocks.is_empty() {
                    inner.managers.remove(&address);
                }
            }
        }

        // Always refresh acknowledgement on exit (Go `defer ap.refreshAcknowledgement()`).
        self.refresh_acknowledgement_locked(&mut inner);
    }

    /// Pre-Dynamic-Plasma content selector respecting `params.max_account_blocks_in_momentum`
    /// and [`MAX_DETAILED_MOMENTUM_WIRE_SIZE`] (`ap.filterBlocksToCommit`).
    pub(crate) fn filter_blocks_to_commit(&self, blocks: &[AccountBlock]) -> Vec<AccountBlock> {
        let max_blocks = self.params.max_account_blocks_in_momentum;
        let mut to_commit = Vec::with_capacity(blocks.len());
        let mut batch: Vec<&AccountBlock> = Vec::with_capacity(max_blocks);
        let header_size = worst_case_momentum_header_size();
        let mut size_estimate = header_size;
        let mut skipped_addresses: HashSet<Address> = HashSet::new();

        for block in blocks {
            if skipped_addresses.contains(&block.address) {
                continue;
            }
            batch.push(block);
            if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
                continue;
            }
            if to_commit.len() + batch.len() > max_blocks {
                break;
            }

            let raw_size = batch_raw_size(&batch);
            if header_size.saturating_add(raw_size) > MAX_DETAILED_MOMENTUM_WIRE_SIZE {
                self.report_oversized_batch(&batch, raw_size, header_size, false, false);
                for skipped in batch.drain(..) {
                    skipped_addresses.insert(skipped.address);
                }
                continue;
            }

            let mut batch_size = 0usize;
            let mut unencodable = false;
            for b in &batch {
                match (block_wire_size(b), content_entry_size(b)) {
                    (Some(sz), Some(entry_sz)) => {
                        batch_size = batch_size.saturating_add(sz).saturating_add(entry_sz);
                    }
                    _ => {
                        unencodable = true;
                        break;
                    }
                }
            }
            if unencodable
                || size_estimate.saturating_add(batch_size) > MAX_DETAILED_MOMENTUM_WIRE_SIZE
            {
                self.report_oversized_batch(&batch, batch_size, header_size, true, unencodable);
                for skipped in batch.drain(..) {
                    skipped_addresses.insert(skipped.address);
                }
                continue;
            }

            size_estimate += batch_size;
            for b in batch.drain(..) {
                to_commit.push(b.clone());
            }
        }
        to_commit
    }

    fn report_oversized_batch(
        &self,
        batch: &[&AccountBlock],
        size: usize,
        header_size: usize,
        exact: bool,
        unencodable: bool,
    ) {
        let room = MAX_DETAILED_MOMENTUM_WIRE_SIZE.saturating_sub(header_size);
        if !unencodable && size <= room {
            return;
        }
        let Some(block) = batch.last() else {
            return;
        };
        {
            let mut cache_guard = self.oversized_reported.lock();
            let cache = cache_guard.get_or_insert_with(|| {
                LruCache::new(NonZeroUsize::new(OVERSIZED_REPORT_MEMORY).unwrap())
            });
            if cache.peek(&block.hash).is_some() {
                return;
            }
            cache.put(block.hash, ());
        }

        let msg = if unencodable {
            tracing::warn!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?block.header(),
                "skipping pending account-block that can't be encoded"
            );
            "skipping pending account-block that can't be encoded"
        } else if exact {
            tracing::warn!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?block.header(),
                batch_size = size,
                budget = room,
                "skipping pending account-block over the momentum wire budget"
            );
            "skipping pending account-block over the momentum wire budget"
        } else {
            tracing::warn!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?block.header(),
                batch_size_at_least = size,
                budget = room,
                "skipping pending account-block over the momentum wire budget"
            );
            "skipping pending account-block over the momentum wire budget"
        };

        #[cfg(test)]
        {
            if let Some(ref mut sink) = *self.warning_sink.lock() {
                sink.push(msg.to_string());
            }
        }
        let _ = msg;
    }

    fn get_uncommitted_account_blocks_by_address_locked(
        &self,
        inner: &AccountPoolInner,
        address: Address,
    ) -> Vec<AccountBlock> {
        let Some(manager) = Self::lookup_account_manager_locked(inner, address) else {
            return Vec::new();
        };
        let stable_height = self.get_stable_account_store(address).identifier().height;
        let frontier_height = manager
            .db
            .frontier()
            .map(|d| get_frontier_identifier(&*d).height)
            .unwrap_or(0);

        if frontier_height <= stable_height || !manager.blocks.contains_key(&frontier_height) {
            return Vec::new();
        }

        // Since `frontier_height > stable_height`, `stable_height < u64::MAX` so
        // `stable_height + 1` cannot overflow, and `first >= stable_height + 1 >= 1`.
        let mut first = frontier_height;
        while first > stable_height + 1 && manager.blocks.contains_key(&(first - 1)) {
            first -= 1;
        }

        let cap = usize::try_from(frontier_height - first + 1)
            .unwrap_or(manager.blocks.len())
            .min(manager.blocks.len());
        let mut blocks = Vec::with_capacity(cap);
        for height in first..=frontier_height {
            if let Some(block) = manager.blocks.get(&height) {
                blocks.push(block.copy());
            }
        }
        blocks
    }
}

/// Convenience constructor mirroring Go `chain.NewAccountPool`.
pub fn new_account_pool(stable: Arc<dyn Stable>) -> Arc<AccountPoolImpl> {
    AccountPoolImpl::new(stable)
}

/// Convenience constructor with explicit [`ProtocolParams`].
pub fn new_account_pool_with_params(
    stable: Arc<dyn Stable>,
    params: Arc<ProtocolParams>,
) -> Arc<AccountPoolImpl> {
    AccountPoolImpl::with_params(stable, params)
}

/// Reports whether `a` should replace `b` under Dynamic Plasma pricing (`chain.higherPricedBlock`).
///
/// An exact price tie is resolved by strictly smallest hash (`a.hash < b.hash`).
pub fn higher_priced_block(
    plasma: DynamicPlasma,
    a: &AccountBlock,
    b: &AccountBlock,
) -> Result<(), ChainError> {
    match plasma.higher_price(a, b) {
        Ok(()) => Ok(()),
        Err(DpError::BlockPriceSame) => {
            if a.hash.bytes() >= b.hash.bytes() {
                Err(ChainError::HashTieBreak)
            } else {
                Ok(())
            }
        }
        Err(DpError::BlockPriceWorse) => Err(ChainError::BlockPriceWorse),
    }
}

/// Cheap lower bound on the RLP-encoded size of `batch` (iterative, stack-safe).
fn batch_raw_size(batch: &[&AccountBlock]) -> usize {
    batch.iter().map(|b| block_raw_size(b)).sum()
}

fn block_raw_size(root: &AccountBlock) -> usize {
    let mut total = 0usize;
    let mut stack = vec![root];
    while let Some(block) = stack.pop() {
        total = total
            .saturating_add(block.data.len())
            .saturating_add(block.public_key.len())
            .saturating_add(block.signature.len());
        for d in block.descendant_blocks.iter() {
            stack.push(d);
        }
    }
    total
}

/// RLP-encoded size of a fully populated momentum header with every field at maximum width.
pub(crate) fn worst_case_momentum_header_size() -> usize {
    let mut ff_hash = [0u8; 32];
    ff_hash[0] = 0xff;
    let m = Momentum {
        version: 2,
        chain_identifier: u64::MAX,
        hash: Hash(ff_hash),
        previous_hash: Hash(ff_hash),
        height: u64::MAX,
        timestamp_unix: u64::MAX,
        data: Vec::new(),
        content: MomentumContent::default(),
        changes_hash: Hash(ff_hash),
        public_key: vec![0u8; 32],
        signature: vec![0u8; 64],
        next_fusion_price: u64::MAX,
        next_work_price: u64::MAX,
        timestamp: None,
    };
    encode_momentum(&m).len()
}

/// Exact RLP-encoded size of `block` including descendants, or `None` on encoding failure.
pub(crate) fn block_wire_size(block: &AccountBlock) -> Option<usize> {
    account_block_rlp_length(block).ok()
}

/// Exact RLP-encoded size of the `AccountHeader` entry `block` contributes to `Momentum.content`.
pub(crate) fn content_entry_size(block: &AccountBlock) -> Option<usize> {
    Some(block.header().length())
}

impl MomentumEventListener for AccountPoolImpl {
    fn insert_momentum(&self, detailed: &DetailedMomentum) {
        self.refresh_dynamic_plasma();

        let mut inner = self.changes.lock();
        if let Err(err) = self.rebuild_locked(&mut inner, detailed) {
            tracing::error!(
                target: targets::CHAIN,
                module = "account-pool",
                reason = %err,
                "failed to handle InsertMomentum in AccountPool"
            );
        }
        self.refresh_acknowledgement_locked(&mut inner);
        self.evict_failing_acknowledgements_locked(&mut inner);
    }

    fn delete_momentum(&self, detailed: &DetailedMomentum) {
        self.delete_momentum_opt(Some(detailed));
    }
}

impl AccountPool for AccountPoolImpl {
    fn add_account_block_transaction(
        &self,
        _insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        let mut inner = self.changes.lock();
        self.add_account_block_transaction_locked(&mut inner, transaction, false)
    }

    fn force_add_account_block_transaction(
        &self,
        _insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        let mut inner = self.changes.lock();
        self.add_account_block_transaction_locked(&mut inner, transaction, true)
    }

    fn get_patch(&self, address: Address, identifier: HashHeight) -> Option<Patch> {
        let inner = self.changes.lock();
        Self::lookup_account_manager_locked(&inner, address)?
            .db
            .get_patch(identifier)
    }

    fn get_account_store(
        &self,
        address: Address,
        identifier: HashHeight,
    ) -> Option<Arc<dyn AccountStoreTrait>> {
        let inner = self.changes.lock();

        let stable = self.get_stable_account_store(address);
        let stable_identifier = stable.identifier();
        if stable_identifier == identifier {
            return Some(stable);
        } else if stable_identifier.height > identifier.height {
            tracing::info!(
                target: targets::CHAIN,
                module = "account-pool",
                address = %address,
                stable_identifier = ?stable_identifier,
                reason = "older than most stable account",
                "unable to get account store"
            );
            return None;
        }

        let Some(manager) = Self::lookup_account_manager_locked(&inner, address) else {
            tracing::info!(
                target: targets::CHAIN,
                module = "account-pool",
                address = %address,
                frontier_identifier = ?stable_identifier,
                reason = "missing-db",
                "unable to get account store"
            );
            return None;
        };
        let account_db = manager.db.get(identifier);
        let Some(account_db) = account_db else {
            let frontier = manager
                .db
                .frontier()
                .map(|d| get_frontier_identifier(&*d))
                .unwrap_or(HashHeight::ZERO);
            tracing::info!(
                target: targets::CHAIN,
                module = "account-pool",
                address = %address,
                frontier_identifier = ?frontier,
                reason = "missing-db",
                "unable to get account store"
            );
            return None;
        };
        Some(new_account_store(address, account_db))
    }

    fn get_frontier_account_store(&self, address: Address) -> Arc<dyn AccountStoreTrait> {
        let inner = self.changes.lock();
        self.get_frontier_account_store_locked(&inner, address)
    }

    fn get_new_momentum_content(&self) -> Vec<AccountBlock> {
        let all = self.get_all_uncommitted_account_blocks();
        self.filter_blocks_to_commit(&all)
    }

    fn get_all_uncommitted_account_blocks(&self) -> Vec<AccountBlock> {
        let inner = self.changes.lock();
        let addresses: Vec<Address> = inner.managers.keys().copied().collect();
        let mut blocks = Vec::new();
        for address in addresses {
            blocks.extend(self.get_uncommitted_account_blocks_by_address_locked(&inner, address));
        }
        blocks
    }

    fn get_uncommitted_account_blocks_by_address(&self, address: Address) -> Vec<AccountBlock> {
        let inner = self.changes.lock();
        self.get_uncommitted_account_blocks_by_address_locked(&inner, address)
    }

    fn snapshot_uncommitted(
        &self,
        _insert_guard: &InsertGuard<'_>,
        addresses: &[Address],
    ) -> UncommittedSnapshot {
        let inner = self.changes.lock();
        let mut managers = HashMap::with_capacity(addresses.len());
        for &address in addresses {
            if managers.contains_key(&address) {
                continue;
            }
            match inner.managers.get(&address) {
                None => {
                    managers.insert(address, None);
                }
                Some(manager) => {
                    let cloned = manager.clone_manager().unwrap_or_else(|| {
                        panic!("account pool manager for {address} can't be cloned")
                    });
                    managers.insert(address, Some(cloned));
                }
            }
        }
        UncommittedSnapshot { managers }
    }

    fn restore_uncommitted(
        &self,
        _insert_guard: &InsertGuard<'_>,
        snapshot: Option<UncommittedSnapshot>,
    ) -> Result<(), ChainError> {
        let Some(snapshot) = snapshot else {
            return Ok(());
        };
        let mut inner = self.changes.lock();
        for (address, manager) in snapshot.managers {
            match manager {
                None => {
                    inner.managers.remove(&address);
                }
                Some(mgr) => {
                    inner.managers.insert(address, mgr);
                }
            }
        }
        Ok(())
    }
}

/// Wrapper implementing [`AccountDbManager`] that hides stored patches (used in tests).
#[cfg(test)]
pub(crate) struct NilPatchManager {
    pub(crate) inner: Arc<dyn AccountDbManager>,
}

#[cfg(test)]
impl Manager for NilPatchManager {
    fn frontier(&self) -> Option<Arc<dyn Db>> {
        self.inner.frontier()
    }
    fn get(&self, identifier: HashHeight) -> Option<Arc<dyn Db>> {
        self.inner.get(identifier)
    }
    fn get_patch(&self, _identifier: HashHeight) -> Option<Patch> {
        None
    }
    fn add(&self, transaction: &mut dyn Transaction) -> Result<(), DbError> {
        self.inner.add(transaction)
    }
    fn pop(&self) -> Result<(), DbError> {
        self.inner.pop()
    }
    fn rebase(&self, new_stable_db: Arc<dyn Db>) -> Result<(), DbError> {
        self.inner.rebase(new_stable_db)
    }
    fn stop(&self) -> Result<(), DbError> {
        self.inner.stop()
    }
    fn location(&self) -> &str {
        self.inner.location()
    }
}

#[cfg(test)]
impl AccountDbManager for NilPatchManager {
    fn clone_account_db(&self) -> Option<Arc<dyn AccountDbManager>> {
        self.inner
            .clone_account_db()
            .map(|inner| Arc::new(NilPatchManager { inner }) as Arc<dyn AccountDbManager>)
    }
}

#[cfg(test)]
#[path = "account_pool_tests.rs"]
mod tests;
