//! Shared VM execution capability traits ([`SporkQuery`], [`AccountExecCtx`]),
//! [`SporkSource`], and [`KvStateSnapshot`] adapter bridging [`KvRead`] stores into
//! [`zenon_store::FlatOverlay`].

use std::io;
use std::sync::Arc;

use zenon_chain::account::AccountStore;
use zenon_chain::indexes::SporkIndex;
use zenon_chain::store::CacheReader;
use zenon_common::math::U256;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{KvError, KvRead, PrefixedKv};
use zenon_common::types::{Address, Hash, HashHeight, ImplementedSpork, ZenonTokenStandard};
use zenon_nom::AccountBlock;
use zenon_store::{
    prefix_upper_bound, FlatOverlay, KvIter, Patch, StateSnapshot, StoreError, TableId,
};

use crate::error::{ExecError, ExecResult};

/// Read-only spork-activation oracle backed by a [`CacheReader`] (at `momentum_acknowledged`)
/// or an O(1) materialized [`SporkIndex`] at a specific momentum height.
#[derive(Clone)]
pub enum SporkSource<'a> {
    /// Shared [`CacheReader`] anchored at the block's acknowledged momentum.
    CacheArc(Arc<dyn CacheReader>),
    /// Borrowed [`CacheReader`] anchored at the block's acknowledged momentum.
    CacheRef(&'a dyn CacheReader),
    /// Materialized [`SporkIndex`] evaluated at `height`.
    SporkIndex { index: &'a SporkIndex, height: u64 },
}

impl SporkSource<'_> {
    /// Checks whether `implemented` is active in this spork source.
    #[inline]
    pub fn is_spork_active(&self, implemented: &ImplementedSpork) -> ExecResult<bool> {
        match self {
            Self::CacheArc(c) => c
                .is_spork_active(implemented)
                .map_err(ExecError::from_dwe_chain),
            Self::CacheRef(c) => c
                .is_spork_active(implemented)
                .map_err(ExecError::from_dwe_chain),
            Self::SporkIndex { index, height } => {
                Ok(index.is_spork_active(&implemented.spork_id, *height))
            }
        }
    }

    /// Returns the underlying [`CacheReader`] if this source is cache-backed.
    #[inline]
    #[must_use]
    pub fn as_cache_reader(&self) -> Option<&dyn CacheReader> {
        match self {
            Self::CacheArc(c) => Some(c.as_ref()),
            Self::CacheRef(c) => Some(*c),
            Self::SporkIndex { .. } => None,
        }
    }
}

/// Read-only spork-enforcement capability shared by [`crate::vm_context::UserVmCtx`],
/// [`crate::vm_context::EmbeddedVmCtx`], and [`crate::vm_context::PlasmaVmCtx`].
pub trait SporkQuery {
    /// Per-instance protocol parameters (spork IDs, spork addresses, durations, enforcement heights).
    fn params(&self) -> &Arc<ProtocolParams>;

    fn is_accelerator_spork_enforced(&self) -> ExecResult<bool>;
    fn is_htlc_spork_enforced(&self) -> ExecResult<bool>;
    fn is_bridge_and_liquidity_spork_enforced(&self) -> ExecResult<bool>;
    fn is_dynamic_plasma_spork_enforced(&self) -> ExecResult<bool>;
    fn is_ptlc_spork_enforced(&self) -> ExecResult<bool>;
    fn is_embedded_refund_spork_enforced(&self) -> ExecResult<bool>;
    fn is_epoch_reward_terms_spork_enforced(&self) -> ExecResult<bool>;
}

/// Shared writable account-block execution surface implemented by [`crate::vm_context::UserVmCtx`],
/// [`crate::vm_context::EmbeddedVmCtx`], and [`crate::vm_context::BlockVmCtx`] for common VM steps
/// (`enough_plasma`, `enough_funds`, `apply_send`, `apply_transfer`, `apply_receive`).
pub trait AccountExecCtx: SporkQuery {
    /// Account address owning the active [`FlatOverlay`].
    fn address(&self) -> Address;

    /// Read-only cache store anchored at the block's acknowledged momentum.
    fn cache_store(&self) -> &dyn CacheReader;

    /// Borrows the underlying account [`FlatOverlay`].
    fn overlay(&self) -> &FlatOverlay<'_>;

    /// Returns a read-only [`AccountStore`] backed by this context's overlay.
    #[inline]
    fn account_store(&self) -> AccountStore<&FlatOverlay<'_>> {
        AccountStore::new(self.address(), self.overlay())
    }

    /// Returns a read-only prefix view scoped to this account's embedded-contract storage
    /// (`[0x04]`).
    #[inline]
    fn storage(&self) -> PrefixedKv<&FlatOverlay<'_>> {
        PrefixedKv::new(
            self.overlay(),
            zenon_chain::account::STORAGE_KEY_PREFIX.to_vec(),
        )
    }

    /// Returns this account's frontier identifier (`HashHeight::ZERO` when empty).
    fn identifier(&self) -> ExecResult<HashHeight> {
        self.account_store()
            .identifier()
            .map_err(ExecError::from_dwe_chain)
    }

    /// Returns this account's frontier block, if any.
    fn frontier(&self) -> ExecResult<Option<AccountBlock>> {
        self.account_store()
            .frontier()
            .map_err(ExecError::from_dwe_chain)
    }

    /// Looks up an account block on this account chain by hash.
    fn by_hash(&self, hash: Hash) -> ExecResult<Option<AccountBlock>> {
        self.account_store()
            .by_hash(hash)
            .map_err(ExecError::from_dwe_chain)
    }

    /// Looks up an account block on this account chain by height.
    fn by_height(&self, height: u64) -> ExecResult<Option<AccountBlock>> {
        self.account_store()
            .by_height(height)
            .map_err(ExecError::from_dwe_chain)
    }

    /// Returns the balance of `zts` for this account (`U256::ZERO` if absent).
    fn get_balance(&self, zts: ZenonTokenStandard) -> ExecResult<U256> {
        self.account_store()
            .get_balance(zts)
            .map_err(ExecError::from_dwe_chain)
    }

    /// Sets the balance of `zts` for this account.
    fn set_balance(&mut self, zts: ZenonTokenStandard, amount: U256) -> ExecResult<()>;

    /// Credits `amount` of `ts` to this account's balance (`AddBalance`).
    fn add_balance(&mut self, ts: &ZenonTokenStandard, amount: U256) -> ExecResult<()>;

    /// Debits `amount` of `ts` from this account's balance (`SubBalance`).
    ///
    /// Returns `Err(ExecError::VmRunPanic("negative balance after sub"))` on underflow.
    fn sub_balance(&mut self, ts: &ZenonTokenStandard, amount: U256) -> ExecResult<()>;

    /// Returns cumulative chain plasma consumed by this account.
    fn get_chain_plasma(&self) -> ExecResult<U256> {
        self.account_store()
            .get_chain_plasma()
            .map_err(ExecError::from_dwe_chain)
    }

    /// Adds `add` to this account's cumulative chain plasma counter.
    fn add_chain_plasma(&mut self, add: u64) -> ExecResult<()>;

    /// Marks `hash` as received on this account chain.
    fn mark_as_received(&mut self, hash: Hash) -> ExecResult<()>;

    /// Reports whether `hash` has been marked received on this account chain.
    fn is_received(&self, hash: Hash) -> ExecResult<bool> {
        self.account_store()
            .is_received(hash)
            .map_err(ExecError::from_dwe_chain)
    }

    /// Records a checkpoint (`O(1)`) on the account [`FlatOverlay`].
    fn save(&mut self);

    /// Discards writes made since [`Self::save`] (`O(Δ)`). Strict no-op if not saved.
    fn reset(&mut self);

    /// Commits writes made since [`Self::save`] into the overlay. Strict no-op if not saved.
    fn done(&mut self);

    /// Materializes sorted active overlay mutations as a [`Patch`].
    fn changes(&mut self) -> Patch;

    /// Streams exact `SHA3_256(Patch::dump())` over active overlay mutations (`0` dump allocs).
    fn changes_hash(&mut self) -> Hash;
}

/// Zero-unsafe adapter exposing any [`KvRead`] (`AccountKvView`, `Arc<dyn KvRead + Send + Sync>`,
/// `MemKv`, etc.) as a [`StateSnapshot`] so [`FlatOverlay`] can layer directly over uncommitted
/// `AccountPool` or historical `MomentumStore` views without `Arc<dyn Db>` or `MergedDb`.
#[derive(Debug, Clone)]
pub struct KvStateSnapshot<K> {
    kv: K,
}

impl<K> KvStateSnapshot<K> {
    /// Wraps `kv` as a [`StateSnapshot`] adapter.
    #[inline]
    pub const fn new(kv: K) -> Self {
        Self { kv }
    }

    /// Borrows the wrapped [`KvRead`] store.
    #[inline]
    pub const fn inner(&self) -> &K {
        &self.kv
    }

    /// Unwraps and returns the underlying [`KvRead`] store.
    #[inline]
    pub fn into_inner(self) -> K {
        self.kv
    }
}

#[inline]
fn kv_to_store_error(err: KvError) -> StoreError {
    match err {
        KvError::NotFound => StoreError::NotFound,
        KvError::Closed => StoreError::Closed,
        KvError::Corrupt(msg) => StoreError::Corrupt(msg),
        KvError::Io(msg) => StoreError::Io(io::Error::other(msg)),
        KvError::Other(msg) => StoreError::InvalidArgument(msg),
    }
}

impl<K: KvRead + Send + Sync + 'static> StateSnapshot for KvStateSnapshot<K> {
    #[inline]
    fn tx_id(&self) -> u64 {
        0
    }

    #[inline]
    fn get(&self, _table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        self.kv.get(key).map_err(kv_to_store_error)
    }

    fn range(&self, _table: TableId, start: &[u8], end: &[u8]) -> Result<KvIter, StoreError> {
        if !end.is_empty() && start >= end {
            return Ok(Box::new(std::iter::empty()));
        }
        // Fast path: `[start, end)` is an exact prefix scan (always true for `iter_prefix`).
        let is_exact_prefix = match prefix_upper_bound(start) {
            Some(upper) => upper.as_slice() == end,
            None => end.is_empty(),
        };
        let mut items = Vec::new();
        if is_exact_prefix {
            for item in self.kv.iter_prefix(start).map_err(kv_to_store_error)? {
                items.push(item.map_err(kv_to_store_error));
            }
        } else {
            for item in self.kv.iter_prefix(&[]).map_err(kv_to_store_error)? {
                match item {
                    Ok((k, v)) => {
                        if k.as_slice() < start {
                            continue;
                        }
                        if !end.is_empty() && k.as_slice() >= end {
                            break;
                        }
                        items.push(Ok((k, v)));
                    }
                    Err(e) => {
                        items.push(Err(kv_to_store_error(e)));
                        break;
                    }
                }
            }
        }
        Ok(Box::new(items.into_iter()))
    }
}
