//! Where the account-blocks of a momentum are while it is executed.

use std::sync::Arc;

use zenon_common::types::{Address, HashHeight};
use zenon_nom::AccountBlockTransaction;
use zenon_store::Patch;

use crate::account_pool::{new_account_pool_with_params, AccountPool, PoolAccountStore, Stable};
use crate::chain::Chain;
use crate::error::ChainError;
use crate::interface::InsertGuard;
#[cfg(feature = "test-hooks")]
use crate::test_hooks::ChainTestHooks;

/// The state an account-block is executed on: what is confirmed, and blocks on top of it.
pub trait AccountStates: Send + Sync {
    /// The account chain of `address` up to `identifier`, or `None` if that is not the last
    /// confirmed block nor one on top of it.
    fn get_account_store(
        &self,
        address: Address,
        identifier: HashHeight,
    ) -> Option<PoolAccountStore>;

    /// What the unconfirmed block `identifier` of `address` changed.
    fn get_patch(&self, address: Address, identifier: HashHeight) -> Option<Patch>;
}

/// With the pending blocks of the account pool.
impl AccountStates for Chain {
    fn get_account_store(
        &self,
        address: Address,
        identifier: HashHeight,
    ) -> Option<PoolAccountStore> {
        Chain::get_account_store(self, address, identifier)
    }

    fn get_patch(&self, address: Address, identifier: HashHeight) -> Option<Patch> {
        Chain::get_patch(self, address, identifier)
    }
}

/// The blocks of one momentum that were executed so far, on top of the confirmed state (the
/// overlays of `MomentumVM.ApplyMomentum`).
///
/// The account pool has nothing to do with it: until the momentum is committed, nobody else sees
/// its blocks, and what is pending does not count for them. If it is refused, dropping this is all
/// there is to undo.
pub struct MomentumOverlay {
    blocks: Arc<AccountPool>,
    #[cfg(feature = "test-hooks")]
    hooks: Option<Arc<ChainTestHooks>>,
}

impl MomentumOverlay {
    pub(crate) fn new(chain: &Chain) -> Self {
        let confirmed = chain.momentum_pool() as Arc<dyn Stable>;
        Self {
            blocks: new_account_pool_with_params(confirmed, Arc::clone(chain.params())),
            #[cfg(feature = "test-hooks")]
            hooks: chain.test_hooks(),
        }
    }

    /// Adds the next executed block. The insert lock keeps the confirmed state as it is.
    pub fn add(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        #[cfg(feature = "test-hooks")]
        if let Some(ref hooks) = self.hooks {
            hooks.on_force_add(transaction.block.identifier());
        }
        self.blocks
            .force_add_account_block_transaction(insert_guard, transaction)
    }
}

impl AccountStates for MomentumOverlay {
    fn get_account_store(
        &self,
        address: Address,
        identifier: HashHeight,
    ) -> Option<PoolAccountStore> {
        #[cfg(feature = "test-hooks")]
        if let Some(ref hooks) = self.hooks {
            hooks.on_get_account_store(identifier);
        }
        self.blocks.get_account_store(address, identifier)
    }

    fn get_patch(&self, address: Address, identifier: HashHeight) -> Option<Patch> {
        self.blocks.get_patch(address, identifier)
    }
}
