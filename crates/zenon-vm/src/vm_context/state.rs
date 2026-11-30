//! Momentum state accessors for [`AccountVmContextImpl`] (`vm/vm_context/state.go`).

use zenon_chain::ChainError;
use zenon_nom::Momentum;

use super::account_context::AccountVmContextImpl;

impl AccountVmContextImpl {
    pub(super) fn state_get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
        self.momentum_store_ref().get_frontier_momentum()
    }

    pub(super) fn state_get_genesis_momentum(&self) -> Momentum {
        self.momentum_store_ref().get_genesis_momentum()
    }
}
