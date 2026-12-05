//! Concrete typestate VM execution contexts ([`UserVmCtx`], [`EmbeddedVmCtx`], [`PlasmaVmCtx`],
//! [`GenesisVmCtx`], and [`BlockVmCtx`]) over non-virtual [`zenon_store::FlatOverlay`].
//!
//! Replaces v1's 4-`Option` `AccountVmContextImpl` (`vm/vm_context/account_context.go`),
//! enforcing capability presence at compile time instead of runtime `.expect(...)` panics.

use std::sync::Arc;

use zenon_chain::account::{AccountStore, Mailbox, STORAGE_KEY_PREFIX};
use zenon_chain::indexes::SporkIndex;
use zenon_chain::momentum::MomentumStore;
use zenon_chain::store::CacheReader;
use zenon_common::math::U256;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{KvRead, PrefixedKv};
use zenon_common::types::{AccountHeader, Address, Hash, HashHeight, ZenonTokenStandard};
use zenon_consensus::PillarReader;
use zenon_nom::AccountBlock;
use zenon_store::{FlatOverlay, Patch, StateView};

use crate::error::{ExecError, ExecResult};

use super::interfaces::{AccountExecCtx, SporkQuery, SporkSource};

// ============================================================================
// UserVmCtx<'a>: User send/receive execution (overlay + cache_store + params)
// ============================================================================

/// Typestate VM context for user account blocks (`BlockTypeUserSend`, `BlockTypeUserReceive`).
///
/// Carries the writable account [`FlatOverlay`] and the read-only [`CacheReader`] anchored at
/// `block.momentum_acknowledged`, with **no** momentum store or pillar reader.
pub struct UserVmCtx<'a> {
    pub(super) address: Address,
    pub(super) overlay: FlatOverlay<'a>,
    pub(super) cache_store: Arc<dyn CacheReader>,
    pub(super) params: Arc<ProtocolParams>,
}

impl<'a> UserVmCtx<'a> {
    /// Creates a [`UserVmCtx`] over `overlay`, `cache_store`, and per-instance `params`.
    #[must_use]
    pub fn new(
        address: Address,
        overlay: FlatOverlay<'a>,
        cache_store: Arc<dyn CacheReader>,
        params: Arc<ProtocolParams>,
    ) -> Self {
        Self {
            address,
            overlay,
            cache_store,
            params,
        }
    }

    /// Creates a [`UserVmCtx`] with default Alphanet [`ProtocolParams`].
    #[must_use]
    pub fn with_default_params(
        address: Address,
        overlay: FlatOverlay<'a>,
        cache_store: Arc<dyn CacheReader>,
    ) -> Self {
        Self::new(
            address,
            overlay,
            cache_store,
            Arc::new(ProtocolParams::default()),
        )
    }

    /// Returns the account address owning this context.
    #[inline]
    #[must_use]
    pub const fn address(&self) -> Address {
        self.address
    }

    /// Returns the per-instance [`ProtocolParams`].
    #[inline]
    #[must_use]
    pub const fn params(&self) -> &Arc<ProtocolParams> {
        &self.params
    }

    /// Returns the read-only [`CacheReader`] anchored at `block.momentum_acknowledged`.
    #[inline]
    #[must_use]
    pub fn cache_store(&self) -> &dyn CacheReader {
        self.cache_store.as_ref()
    }

    /// Returns a cloned handle to the [`CacheReader`].
    #[inline]
    #[must_use]
    pub fn cache_store_arc(&self) -> Arc<dyn CacheReader> {
        Arc::clone(&self.cache_store)
    }

    /// Borrows the underlying account [`FlatOverlay`].
    #[inline]
    #[must_use]
    pub const fn overlay(&self) -> &FlatOverlay<'a> {
        &self.overlay
    }

    /// Mutably borrows the underlying account [`FlatOverlay`].
    #[inline]
    pub fn overlay_mut(&mut self) -> &mut FlatOverlay<'a> {
        &mut self.overlay
    }

    /// Consumes this context and returns its pooled [`FlatOverlay`] for buffer reuse.
    #[inline]
    #[must_use]
    pub fn into_overlay(self) -> FlatOverlay<'a> {
        self.overlay
    }

    /// Returns a read-only [`AccountStore`] backed by this context's overlay.
    #[inline]
    pub fn account_store(&self) -> AccountStore<&FlatOverlay<'a>> {
        AccountStore::new(self.address, &self.overlay)
    }

    /// Returns a read-write [`AccountStore`] backed by this context's overlay.
    #[inline]
    pub fn account_store_mut(&mut self) -> AccountStore<&mut FlatOverlay<'a>> {
        AccountStore::new(self.address, &mut self.overlay)
    }

    /// Returns a read-only prefix view scoped to this account's storage (`[0x04]`).
    #[inline]
    pub fn storage(&self) -> PrefixedKv<&FlatOverlay<'a>> {
        PrefixedKv::new(&self.overlay, STORAGE_KEY_PREFIX.to_vec())
    }

    /// Returns a read-write prefix view scoped to this account's storage (`[0x04]`).
    #[inline]
    pub fn storage_mut(&mut self) -> PrefixedKv<&mut FlatOverlay<'a>> {
        PrefixedKv::new(&mut self.overlay, STORAGE_KEY_PREFIX.to_vec())
    }

    #[inline]
    pub fn identifier(&self) -> ExecResult<HashHeight> {
        self.account_store()
            .identifier()
            .map_err(ExecError::from_dwe_chain)
    }

    #[inline]
    pub fn frontier(&self) -> ExecResult<Option<AccountBlock>> {
        self.account_store()
            .frontier()
            .map_err(ExecError::from_dwe_chain)
    }

    #[inline]
    pub fn by_hash(&self, hash: Hash) -> ExecResult<Option<AccountBlock>> {
        self.account_store()
            .by_hash(hash)
            .map_err(ExecError::from_dwe_chain)
    }

    #[inline]
    pub fn by_height(&self, height: u64) -> ExecResult<Option<AccountBlock>> {
        self.account_store()
            .by_height(height)
            .map_err(ExecError::from_dwe_chain)
    }

    #[inline]
    pub fn get_chain_plasma(&self) -> ExecResult<U256> {
        self.account_store()
            .get_chain_plasma()
            .map_err(ExecError::from_dwe_chain)
    }

    #[inline]
    pub fn add_chain_plasma(&mut self, add: u64) -> ExecResult<()> {
        self.account_store_mut()
            .add_chain_plasma(add)
            .map_err(ExecError::from_dwe_chain)
    }

    #[inline]
    pub fn mark_as_received(&mut self, hash: Hash) -> ExecResult<()> {
        self.account_store_mut()
            .mark_as_received(hash)
            .map_err(ExecError::from_dwe_chain)
    }

    #[inline]
    pub fn is_received(&self, hash: Hash) -> ExecResult<bool> {
        self.account_store()
            .is_received(hash)
            .map_err(ExecError::from_dwe_chain)
    }

    #[inline]
    pub fn apply(&mut self, patch: &Patch) -> ExecResult<()> {
        self.account_store_mut()
            .apply(patch)
            .map_err(ExecError::from_dwe_chain)
    }
}

impl AccountExecCtx for UserVmCtx<'_> {
    #[inline]
    fn address(&self) -> Address {
        self.address
    }

    #[inline]
    fn cache_store(&self) -> &dyn CacheReader {
        self.cache_store.as_ref()
    }

    #[inline]
    fn overlay(&self) -> &FlatOverlay<'_> {
        &self.overlay
    }

    #[inline]
    fn set_balance(&mut self, zts: ZenonTokenStandard, amount: U256) -> ExecResult<()> {
        UserVmCtx::set_balance(self, zts, amount)
    }

    #[inline]
    fn add_balance(&mut self, ts: &ZenonTokenStandard, amount: U256) -> ExecResult<()> {
        UserVmCtx::add_balance(self, ts, amount)
    }

    #[inline]
    fn sub_balance(&mut self, ts: &ZenonTokenStandard, amount: U256) -> ExecResult<()> {
        UserVmCtx::sub_balance(self, ts, amount)
    }

    #[inline]
    fn add_chain_plasma(&mut self, add: u64) -> ExecResult<()> {
        UserVmCtx::add_chain_plasma(self, add)
    }

    #[inline]
    fn mark_as_received(&mut self, hash: Hash) -> ExecResult<()> {
        UserVmCtx::mark_as_received(self, hash)
    }

    #[inline]
    fn save(&mut self) {
        UserVmCtx::save(self);
    }

    #[inline]
    fn reset(&mut self) {
        UserVmCtx::reset(self);
    }

    #[inline]
    fn done(&mut self) {
        UserVmCtx::done(self);
    }

    #[inline]
    fn changes(&mut self) -> Patch {
        UserVmCtx::changes(self)
    }

    #[inline]
    fn changes_hash(&mut self) -> Hash {
        UserVmCtx::changes_hash(self)
    }
}

// ============================================================================
// EmbeddedVmCtx<'a>: Full embedded contract execution context
// ============================================================================

/// Typestate VM context for embedded contract execution (`BlockTypeContractReceive`,
/// `BlockTypeContractSend`, `EmbeddedMethod::receive_block`).
///
/// Guarantees non-optional access to the writable account [`FlatOverlay`], the read-only
/// [`MomentumStore`] fixed at `block.momentum_acknowledged`, the [`CacheReader`] fixed there,
/// the consensus [`PillarReader`] fixed there, and per-instance [`ProtocolParams`].
pub struct EmbeddedVmCtx<'a> {
    pub(super) address: Address,
    pub(super) overlay: FlatOverlay<'a>,
    pub(super) momentum_store: MomentumStore<Arc<dyn KvRead + Send + Sync>>,
    pub(super) cache_store: Arc<dyn CacheReader>,
    pub(super) pillar_reader: Arc<dyn PillarReader>,
    pub(super) params: Arc<ProtocolParams>,
    pub(super) emitted_descendants: Vec<AccountBlock>,
}

impl<'a> EmbeddedVmCtx<'a> {
    /// Creates an [`EmbeddedVmCtx`] with all required embedded-execution capabilities.
    #[must_use]
    pub fn new(
        address: Address,
        overlay: FlatOverlay<'a>,
        momentum_store: MomentumStore<Arc<dyn KvRead + Send + Sync>>,
        cache_store: Arc<dyn CacheReader>,
        pillar_reader: Arc<dyn PillarReader>,
        params: Arc<ProtocolParams>,
    ) -> Self {
        Self {
            address,
            overlay,
            momentum_store,
            cache_store,
            pillar_reader,
            params,
            emitted_descendants: Vec::new(),
        }
    }

    /// Returns the embedded contract address owning this context.
    #[inline]
    #[must_use]
    pub const fn address(&self) -> Address {
        self.address
    }

    /// Returns the per-instance [`ProtocolParams`].
    #[inline]
    #[must_use]
    pub const fn params(&self) -> &Arc<ProtocolParams> {
        &self.params
    }

    /// Returns the read-only [`MomentumStore`] anchored at `block.momentum_acknowledged`.
    #[inline]
    #[must_use]
    pub const fn momentum_store(&self) -> &MomentumStore<Arc<dyn KvRead + Send + Sync>> {
        &self.momentum_store
    }

    /// Returns the read-only [`CacheReader`] anchored at `block.momentum_acknowledged`.
    #[inline]
    #[must_use]
    pub fn cache_store(&self) -> &dyn CacheReader {
        self.cache_store.as_ref()
    }

    /// Returns a cloned handle to the [`CacheReader`].
    #[inline]
    #[must_use]
    pub fn cache_store_arc(&self) -> Arc<dyn CacheReader> {
        Arc::clone(&self.cache_store)
    }

    /// Returns the consensus [`PillarReader`] fixed at `block.momentum_acknowledged`.
    #[inline]
    #[must_use]
    pub fn pillar_reader(&self) -> &dyn PillarReader {
        self.pillar_reader.as_ref()
    }

    /// Borrows the underlying account [`FlatOverlay`].
    #[inline]
    #[must_use]
    pub const fn overlay(&self) -> &FlatOverlay<'a> {
        &self.overlay
    }

    /// Mutably borrows the underlying account [`FlatOverlay`].
    #[inline]
    pub fn overlay_mut(&mut self) -> &mut FlatOverlay<'a> {
        &mut self.overlay
    }

    /// Consumes this context and returns its pooled [`FlatOverlay`] for buffer reuse.
    #[inline]
    #[must_use]
    pub fn into_overlay(self) -> FlatOverlay<'a> {
        self.overlay
    }

    /// Returns a read-only [`AccountStore`] backed by this context's overlay.
    #[inline]
    pub fn account_store(&self) -> AccountStore<&FlatOverlay<'a>> {
        AccountStore::new(self.address, &self.overlay)
    }

    /// Returns a read-write [`AccountStore`] backed by this context's overlay.
    #[inline]
    pub fn account_store_mut(&mut self) -> AccountStore<&mut FlatOverlay<'a>> {
        AccountStore::new(self.address, &mut self.overlay)
    }

    /// Returns a read-only prefix view scoped to this contract's storage (`[0x04]`).
    #[inline]
    pub fn storage(&self) -> PrefixedKv<&FlatOverlay<'a>> {
        PrefixedKv::new(&self.overlay, STORAGE_KEY_PREFIX.to_vec())
    }

    /// Returns a read-write prefix view scoped to this contract's storage (`[0x04]`).
    #[inline]
    pub fn storage_mut(&mut self) -> PrefixedKv<&mut FlatOverlay<'a>> {
        PrefixedKv::new(&mut self.overlay, STORAGE_KEY_PREFIX.to_vec())
    }

    /// Records a descendant `BlockTypeContractSend` block emitted during contract execution.
    #[inline]
    pub fn emit_descendant(&mut self, block: AccountBlock) {
        self.emitted_descendants.push(block);
    }

    /// Drains all descendant blocks recorded via [`Self::emit_descendant`].
    #[inline]
    pub fn take_descendants(&mut self) -> Vec<AccountBlock> {
        std::mem::take(&mut self.emitted_descendants)
    }

    #[inline]
    pub fn identifier(&self) -> ExecResult<HashHeight> {
        self.account_store()
            .identifier()
            .map_err(ExecError::from_dwe_chain)
    }

    #[inline]
    pub fn frontier(&self) -> ExecResult<Option<AccountBlock>> {
        self.account_store()
            .frontier()
            .map_err(ExecError::from_dwe_chain)
    }

    #[inline]
    pub fn by_hash(&self, hash: Hash) -> ExecResult<Option<AccountBlock>> {
        self.account_store()
            .by_hash(hash)
            .map_err(ExecError::from_dwe_chain)
    }

    #[inline]
    pub fn by_height(&self, height: u64) -> ExecResult<Option<AccountBlock>> {
        self.account_store()
            .by_height(height)
            .map_err(ExecError::from_dwe_chain)
    }

    #[inline]
    pub fn get_chain_plasma(&self) -> ExecResult<U256> {
        self.account_store()
            .get_chain_plasma()
            .map_err(ExecError::from_dwe_chain)
    }

    #[inline]
    pub fn add_chain_plasma(&mut self, add: u64) -> ExecResult<()> {
        self.account_store_mut()
            .add_chain_plasma(add)
            .map_err(ExecError::from_dwe_chain)
    }

    #[inline]
    pub fn mark_as_received(&mut self, hash: Hash) -> ExecResult<()> {
        self.account_store_mut()
            .mark_as_received(hash)
            .map_err(ExecError::from_dwe_chain)
    }

    #[inline]
    pub fn is_received(&self, hash: Hash) -> ExecResult<bool> {
        self.account_store()
            .is_received(hash)
            .map_err(ExecError::from_dwe_chain)
    }

    /// Returns the next unconsumed send-block header from `mailbox`'s FIFO sequencer.
    #[inline]
    pub fn sequencer_front<M: KvRead>(
        &self,
        mailbox: &Mailbox<M>,
    ) -> ExecResult<Option<AccountHeader>> {
        self.account_store()
            .sequencer_front(mailbox)
            .map_err(ExecError::from_dwe_chain)
    }

    /// Advances this embedded contract's consumed FIFO sequencer cursor by 1.
    #[inline]
    pub fn sequencer_pop_front(&mut self) -> ExecResult<()> {
        self.account_store_mut()
            .sequencer_pop_front()
            .map_err(ExecError::from_dwe_chain)
    }

    #[inline]
    pub fn apply(&mut self, patch: &Patch) -> ExecResult<()> {
        self.account_store_mut()
            .apply(patch)
            .map_err(ExecError::from_dwe_chain)
    }
}

impl AccountExecCtx for EmbeddedVmCtx<'_> {
    #[inline]
    fn address(&self) -> Address {
        self.address
    }

    #[inline]
    fn cache_store(&self) -> &dyn CacheReader {
        self.cache_store.as_ref()
    }

    #[inline]
    fn overlay(&self) -> &FlatOverlay<'_> {
        &self.overlay
    }

    #[inline]
    fn set_balance(&mut self, zts: ZenonTokenStandard, amount: U256) -> ExecResult<()> {
        EmbeddedVmCtx::set_balance(self, zts, amount)
    }

    #[inline]
    fn add_balance(&mut self, ts: &ZenonTokenStandard, amount: U256) -> ExecResult<()> {
        EmbeddedVmCtx::add_balance(self, ts, amount)
    }

    #[inline]
    fn sub_balance(&mut self, ts: &ZenonTokenStandard, amount: U256) -> ExecResult<()> {
        EmbeddedVmCtx::sub_balance(self, ts, amount)
    }

    #[inline]
    fn add_chain_plasma(&mut self, add: u64) -> ExecResult<()> {
        EmbeddedVmCtx::add_chain_plasma(self, add)
    }

    #[inline]
    fn mark_as_received(&mut self, hash: Hash) -> ExecResult<()> {
        EmbeddedVmCtx::mark_as_received(self, hash)
    }

    #[inline]
    fn save(&mut self) {
        EmbeddedVmCtx::save(self);
    }

    #[inline]
    fn reset(&mut self) {
        EmbeddedVmCtx::reset(self);
    }

    #[inline]
    fn done(&mut self) {
        EmbeddedVmCtx::done(self);
    }

    #[inline]
    fn changes(&mut self) -> Patch {
        EmbeddedVmCtx::changes(self)
    }

    #[inline]
    fn changes_hash(&mut self) -> Hash {
        EmbeddedVmCtx::changes_hash(self)
    }
}

// ============================================================================
// PlasmaVmCtx<'a>: Read-only base-plasma & spork context
// ============================================================================

/// Read-only typestate context for base-plasma calculation (`CanonicalBasePlasma`,
/// `GetBasePlasmaForAccountBlock`) and spork-gated method lookup, carrying ONLY a [`SporkSource`]
/// and [`ProtocolParams`].
#[derive(Clone)]
pub struct PlasmaVmCtx<'a> {
    pub(super) sporks: SporkSource<'a>,
    pub(super) params: Arc<ProtocolParams>,
}

impl<'a> PlasmaVmCtx<'a> {
    /// Creates a [`PlasmaVmCtx`] backed by an `Arc<dyn CacheReader>`.
    #[must_use]
    pub fn new(cache_store: Arc<dyn CacheReader>, params: Arc<ProtocolParams>) -> Self {
        Self {
            sporks: SporkSource::CacheArc(cache_store),
            params,
        }
    }

    /// Creates a [`PlasmaVmCtx`] backed by a borrowed `&'a dyn CacheReader` (`0` `Arc` clones).
    #[must_use]
    pub fn from_cache_ref(cache_store: &'a dyn CacheReader, params: Arc<ProtocolParams>) -> Self {
        Self {
            sporks: SporkSource::CacheRef(cache_store),
            params,
        }
    }

    /// Creates a [`PlasmaVmCtx`] backed by an O(1) materialized [`SporkIndex`] at `height`.
    #[must_use]
    pub fn from_spork_index(
        index: &'a SporkIndex,
        height: u64,
        params: Arc<ProtocolParams>,
    ) -> Self {
        Self {
            sporks: SporkSource::SporkIndex { index, height },
            params,
        }
    }

    /// Returns the per-instance [`ProtocolParams`].
    #[inline]
    #[must_use]
    pub const fn params(&self) -> &Arc<ProtocolParams> {
        &self.params
    }

    /// Returns the underlying [`CacheReader`], if cache-backed.
    #[inline]
    #[must_use]
    pub fn cache_store(&self) -> Option<&dyn CacheReader> {
        self.sporks.as_cache_reader()
    }
}

// ============================================================================
// GenesisVmCtx<'a>: Genesis account synthesis (overlay + params ONLY)
// ============================================================================

/// Typestate VM context for genesis block synthesis (`NewGenesisAccountContext`), carrying an
/// in-memory account [`FlatOverlay`] with **no** cache store, momentum store, or pillar reader.
pub struct GenesisVmCtx<'a> {
    pub(super) address: Address,
    pub(super) overlay: FlatOverlay<'a>,
    pub(super) params: Arc<ProtocolParams>,
}

impl GenesisVmCtx<'static> {
    /// Creates an empty in-memory [`GenesisVmCtx`] for `address` with default Alphanet
    /// [`ProtocolParams`].
    #[must_use]
    pub fn new(address: Address) -> Self {
        Self::with_params(address, Arc::new(ProtocolParams::default()))
    }

    /// Creates an empty in-memory [`GenesisVmCtx`] for `address` with explicit [`ProtocolParams`].
    #[must_use]
    pub fn with_params(address: Address, params: Arc<ProtocolParams>) -> Self {
        Self {
            address,
            overlay: FlatOverlay::for_nom(StateView::Empty),
            params,
        }
    }
}

impl<'a> GenesisVmCtx<'a> {
    /// Creates a [`GenesisVmCtx`] over a caller-supplied [`FlatOverlay`].
    #[must_use]
    pub fn with_overlay(
        address: Address,
        overlay: FlatOverlay<'a>,
        params: Arc<ProtocolParams>,
    ) -> Self {
        Self {
            address,
            overlay,
            params,
        }
    }

    /// Returns the account address owning this genesis context.
    #[inline]
    #[must_use]
    pub const fn address(&self) -> Address {
        self.address
    }

    /// Returns the per-instance [`ProtocolParams`].
    #[inline]
    #[must_use]
    pub const fn params(&self) -> &Arc<ProtocolParams> {
        &self.params
    }

    /// Borrows the underlying account [`FlatOverlay`].
    #[inline]
    #[must_use]
    pub const fn overlay(&self) -> &FlatOverlay<'a> {
        &self.overlay
    }

    /// Mutably borrows the underlying account [`FlatOverlay`].
    #[inline]
    pub fn overlay_mut(&mut self) -> &mut FlatOverlay<'a> {
        &mut self.overlay
    }

    /// Consumes this context and returns its [`FlatOverlay`].
    #[inline]
    #[must_use]
    pub fn into_overlay(self) -> FlatOverlay<'a> {
        self.overlay
    }

    /// Returns a read-only [`AccountStore`] backed by this context's overlay.
    #[inline]
    pub fn account_store(&self) -> AccountStore<&FlatOverlay<'a>> {
        AccountStore::new(self.address, &self.overlay)
    }

    /// Returns a read-write [`AccountStore`] backed by this context's overlay.
    #[inline]
    pub fn account_store_mut(&mut self) -> AccountStore<&mut FlatOverlay<'a>> {
        AccountStore::new(self.address, &mut self.overlay)
    }

    /// Returns a read-only prefix view scoped to this account's storage (`[0x04]`).
    #[inline]
    pub fn storage(&self) -> PrefixedKv<&FlatOverlay<'a>> {
        PrefixedKv::new(&self.overlay, STORAGE_KEY_PREFIX.to_vec())
    }

    /// Returns a read-write prefix view scoped to this account's storage (`[0x04]`).
    #[inline]
    pub fn storage_mut(&mut self) -> PrefixedKv<&mut FlatOverlay<'a>> {
        PrefixedKv::new(&mut self.overlay, STORAGE_KEY_PREFIX.to_vec())
    }

    #[inline]
    pub fn apply(&mut self, patch: &Patch) -> ExecResult<()> {
        self.account_store_mut()
            .apply(patch)
            .map_err(ExecError::from_dwe_chain)
    }
}

/// Convenience constructor matching Go `vm_context.NewGenesisAccountContext`.
#[inline]
#[must_use]
pub fn new_genesis_account_context(address: Address) -> GenesisVmCtx<'static> {
    GenesisVmCtx::new(address)
}

/// Parameterized variant of [`new_genesis_account_context`].
#[inline]
#[must_use]
pub fn new_genesis_account_context_with_params(
    address: Address,
    params: Arc<ProtocolParams>,
) -> GenesisVmCtx<'static> {
    GenesisVmCtx::with_params(address, params)
}

// ============================================================================
// BlockVmCtx<'a>: Closed sum of UserVmCtx | EmbeddedVmCtx for Vm/Supervisor
// ============================================================================

/// Closed sum of [`UserVmCtx`] and [`EmbeddedVmCtx`] used by [`crate::Vm`] and
/// [`crate::Supervisor`] when dispatching on `block.block_type`.
pub enum BlockVmCtx<'a> {
    User(UserVmCtx<'a>),
    Embedded(EmbeddedVmCtx<'a>),
}

impl<'a> BlockVmCtx<'a> {
    /// Returns `Some(&mut EmbeddedVmCtx)` when this context is an embedded-contract context.
    #[inline]
    pub fn as_embedded_mut(&mut self) -> Option<&mut EmbeddedVmCtx<'a>> {
        match self {
            Self::Embedded(ctx) => Some(ctx),
            Self::User(_) => None,
        }
    }

    /// Returns `Some(&EmbeddedVmCtx)` when this context is an embedded-contract context.
    #[inline]
    pub const fn as_embedded(&self) -> Option<&EmbeddedVmCtx<'a>> {
        match self {
            Self::Embedded(ctx) => Some(ctx),
            Self::User(_) => None,
        }
    }

    /// Consumes this context and returns its pooled [`FlatOverlay`].
    #[inline]
    #[must_use]
    pub fn into_overlay(self) -> FlatOverlay<'a> {
        match self {
            Self::User(c) => c.into_overlay(),
            Self::Embedded(c) => c.into_overlay(),
        }
    }
}

impl SporkQuery for BlockVmCtx<'_> {
    #[inline]
    fn params(&self) -> &Arc<ProtocolParams> {
        match self {
            Self::User(c) => c.params(),
            Self::Embedded(c) => c.params(),
        }
    }

    #[inline]
    fn is_accelerator_spork_enforced(&self) -> ExecResult<bool> {
        match self {
            Self::User(c) => c.is_accelerator_spork_enforced(),
            Self::Embedded(c) => c.is_accelerator_spork_enforced(),
        }
    }

    #[inline]
    fn is_htlc_spork_enforced(&self) -> ExecResult<bool> {
        match self {
            Self::User(c) => c.is_htlc_spork_enforced(),
            Self::Embedded(c) => c.is_htlc_spork_enforced(),
        }
    }

    #[inline]
    fn is_bridge_and_liquidity_spork_enforced(&self) -> ExecResult<bool> {
        match self {
            Self::User(c) => c.is_bridge_and_liquidity_spork_enforced(),
            Self::Embedded(c) => c.is_bridge_and_liquidity_spork_enforced(),
        }
    }

    #[inline]
    fn is_dynamic_plasma_spork_enforced(&self) -> ExecResult<bool> {
        match self {
            Self::User(c) => c.is_dynamic_plasma_spork_enforced(),
            Self::Embedded(c) => c.is_dynamic_plasma_spork_enforced(),
        }
    }

    #[inline]
    fn is_ptlc_spork_enforced(&self) -> ExecResult<bool> {
        match self {
            Self::User(c) => c.is_ptlc_spork_enforced(),
            Self::Embedded(c) => c.is_ptlc_spork_enforced(),
        }
    }

    #[inline]
    fn is_embedded_refund_spork_enforced(&self) -> ExecResult<bool> {
        match self {
            Self::User(c) => c.is_embedded_refund_spork_enforced(),
            Self::Embedded(c) => c.is_embedded_refund_spork_enforced(),
        }
    }

    #[inline]
    fn is_epoch_reward_terms_spork_enforced(&self) -> ExecResult<bool> {
        match self {
            Self::User(c) => c.is_epoch_reward_terms_spork_enforced(),
            Self::Embedded(c) => c.is_epoch_reward_terms_spork_enforced(),
        }
    }
}

impl AccountExecCtx for BlockVmCtx<'_> {
    #[inline]
    fn address(&self) -> Address {
        match self {
            Self::User(c) => c.address(),
            Self::Embedded(c) => c.address(),
        }
    }

    #[inline]
    fn cache_store(&self) -> &dyn CacheReader {
        match self {
            Self::User(c) => c.cache_store(),
            Self::Embedded(c) => c.cache_store(),
        }
    }

    #[inline]
    fn overlay(&self) -> &FlatOverlay<'_> {
        match self {
            Self::User(c) => c.overlay(),
            Self::Embedded(c) => c.overlay(),
        }
    }

    #[inline]
    fn set_balance(&mut self, zts: ZenonTokenStandard, amount: U256) -> ExecResult<()> {
        match self {
            Self::User(c) => c.set_balance(zts, amount),
            Self::Embedded(c) => c.set_balance(zts, amount),
        }
    }

    #[inline]
    fn add_balance(&mut self, ts: &ZenonTokenStandard, amount: U256) -> ExecResult<()> {
        match self {
            Self::User(c) => c.add_balance(ts, amount),
            Self::Embedded(c) => c.add_balance(ts, amount),
        }
    }

    #[inline]
    fn sub_balance(&mut self, ts: &ZenonTokenStandard, amount: U256) -> ExecResult<()> {
        match self {
            Self::User(c) => c.sub_balance(ts, amount),
            Self::Embedded(c) => c.sub_balance(ts, amount),
        }
    }

    #[inline]
    fn add_chain_plasma(&mut self, add: u64) -> ExecResult<()> {
        match self {
            Self::User(c) => c.add_chain_plasma(add),
            Self::Embedded(c) => c.add_chain_plasma(add),
        }
    }

    #[inline]
    fn mark_as_received(&mut self, hash: Hash) -> ExecResult<()> {
        match self {
            Self::User(c) => c.mark_as_received(hash),
            Self::Embedded(c) => c.mark_as_received(hash),
        }
    }

    #[inline]
    fn save(&mut self) {
        match self {
            Self::User(c) => c.save(),
            Self::Embedded(c) => c.save(),
        }
    }

    #[inline]
    fn reset(&mut self) {
        match self {
            Self::User(c) => c.reset(),
            Self::Embedded(c) => c.reset(),
        }
    }

    #[inline]
    fn done(&mut self) {
        match self {
            Self::User(c) => c.done(),
            Self::Embedded(c) => c.done(),
        }
    }

    #[inline]
    fn changes(&mut self) -> Patch {
        match self {
            Self::User(c) => c.changes(),
            Self::Embedded(c) => c.changes(),
        }
    }

    #[inline]
    fn changes_hash(&mut self) -> Hash {
        match self {
            Self::User(c) => c.changes_hash(),
            Self::Embedded(c) => c.changes_hash(),
        }
    }
}
