//! Concrete [`MomentumVmCtx`] implementation (`vm/vm_context/momentum_context.go`) over
//! [`zenon_store::FlatOverlay`].

use std::sync::Arc;

use zenon_chain::momentum::MomentumStore;
use zenon_chain::store::Genesis;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{AccountHeader, Address, Hash, HashHeight};
use zenon_nom::{Momentum as NomMomentum, MomentumTransaction};
use zenon_store::{FlatOverlay, Patch, StateView};

use crate::error::{ExecError, ExecResult};

/// Concrete momentum VM execution context (`vm_context.momentumVMContext`) backed directly by
/// `MomentumStore<FlatOverlay<'a>>` (zero `Arc<dyn Db>`, zero `MergedDb`).
pub struct MomentumVmCtx<'a> {
    store: MomentumStore<FlatOverlay<'a>>,
    params: Arc<ProtocolParams>,
}

impl<'a> MomentumVmCtx<'a> {
    /// Creates a [`MomentumVmCtx`] over `overlay` anchored at the predecessor momentum.
    #[must_use]
    pub fn new(
        genesis: Option<Arc<dyn Genesis>>,
        overlay: FlatOverlay<'a>,
        params: Arc<ProtocolParams>,
    ) -> Self {
        let store = MomentumStore::with_params(genesis, overlay, Arc::clone(&params));
        Self { store, params }
    }

    /// Creates a [`MomentumVmCtx`] over a [`StateView`] targeting `TableId::NomState`.
    #[must_use]
    pub fn from_view(
        genesis: Option<Arc<dyn Genesis>>,
        base: StateView<'a>,
        params: Arc<ProtocolParams>,
    ) -> Self {
        Self::new(genesis, FlatOverlay::for_nom(base), params)
    }

    /// Returns this context's per-instance [`ProtocolParams`].
    #[inline]
    #[must_use]
    pub const fn params(&self) -> &Arc<ProtocolParams> {
        &self.params
    }

    /// Borrows the underlying [`MomentumStore<FlatOverlay>`].
    #[inline]
    #[must_use]
    pub const fn store(&self) -> &MomentumStore<FlatOverlay<'a>> {
        &self.store
    }

    /// Mutably borrows the underlying [`MomentumStore<FlatOverlay>`].
    #[inline]
    pub fn store_mut(&mut self) -> &mut MomentumStore<FlatOverlay<'a>> {
        &mut self.store
    }

    /// Borrows the underlying [`FlatOverlay`].
    #[inline]
    #[must_use]
    pub fn overlay(&self) -> &FlatOverlay<'a> {
        self.store.kv()
    }

    /// Mutably borrows the underlying [`FlatOverlay`].
    #[inline]
    pub fn overlay_mut(&mut self) -> &mut FlatOverlay<'a> {
        self.store.kv_mut()
    }

    /// Consumes this context and returns its pooled [`FlatOverlay`] for buffer reuse.
    #[inline]
    #[must_use]
    pub fn into_overlay(self) -> FlatOverlay<'a> {
        self.store.into_inner()
    }

    /// Returns the frontier momentum identifier (`HashHeight::ZERO` when empty).
    #[inline]
    pub fn identifier(&self) -> ExecResult<HashHeight> {
        self.store.identifier().map_err(ExecError::from_dwe_chain)
    }

    /// Returns the frontier momentum from this context's store.
    #[inline]
    pub fn get_frontier_momentum(&self) -> ExecResult<Option<NomMomentum>> {
        self.store
            .get_frontier_momentum()
            .map_err(ExecError::from_dwe_chain)
    }

    /// Returns the genesis momentum (requires `genesis` configured).
    #[inline]
    pub fn get_genesis_momentum(&self) -> NomMomentum {
        self.store.get_genesis_momentum()
    }

    /// Returns the genesis transaction (requires `genesis` configured).
    #[inline]
    pub fn get_genesis_transaction(&self) -> MomentumTransaction {
        self.store.get_genesis_transaction()
    }

    /// Returns the chain identifier (requires `genesis` configured).
    #[inline]
    pub fn chain_identifier(&self) -> u64 {
        self.store.chain_identifier()
    }

    /// Returns whether `hash` matches the genesis momentum hash.
    #[inline]
    pub fn is_genesis_momentum(&self, hash: Hash) -> bool {
        self.store.is_genesis_momentum(hash)
    }

    /// Returns the configured genesis spork address, if any.
    #[inline]
    pub fn get_spork_address(&self) -> Option<Address> {
        self.store.get_spork_address()
    }

    /// Applies one confirmed account-block `patch` to this momentum context (`AddAccountBlockTransaction`).
    #[inline]
    pub fn add_account_block_transaction(
        &mut self,
        header: AccountHeader,
        patch: Option<&Patch>,
    ) -> ExecResult<()> {
        self.store
            .add_account_block_transaction(header, patch)
            .map_err(ExecError::from_dwe_chain)
    }

    /// Materializes sorted active overlay mutations as a [`Patch`].
    #[inline]
    pub fn changes(&mut self) -> Patch {
        self.store.into_sorted_patch()
    }

    /// Streams exact `SHA3_256(Patch::dump())` over active overlay mutations (`0` dump allocs).
    #[inline]
    pub fn changes_hash(&mut self) -> Hash {
        self.store.changes_hash()
    }
}

impl MomentumVmCtx<'static> {
    /// Creates an empty in-memory genesis [`MomentumVmCtx`] with default Alphanet
    /// [`ProtocolParams`] (`vm_context.NewGenesisMomentumVMContext`).
    #[must_use]
    pub fn new_genesis() -> Self {
        Self::new_genesis_with_params(Arc::new(ProtocolParams::default()))
    }

    /// Creates an empty in-memory genesis [`MomentumVmCtx`] with explicit [`ProtocolParams`].
    #[must_use]
    pub fn new_genesis_with_params(params: Arc<ProtocolParams>) -> Self {
        Self::from_view(None, StateView::Empty, params)
    }
}

/// Convenience constructor matching Go `vm_context.NewGenesisMomentumVMContext`.
#[inline]
#[must_use]
pub fn new_genesis_momentum_vm_context() -> MomentumVmCtx<'static> {
    MomentumVmCtx::new_genesis()
}

/// Parameterized variant of [`new_genesis_momentum_vm_context`].
#[inline]
#[must_use]
pub fn new_genesis_momentum_vm_context_with_params(
    params: Arc<ProtocolParams>,
) -> MomentumVmCtx<'static> {
    MomentumVmCtx::new_genesis_with_params(params)
}
