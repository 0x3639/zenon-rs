//! `GenesisImpl` materializing a network's initial ledger state (`chain/genesis/genesis.go`).

use std::sync::Arc;

use zenon_chain::store::Genesis;
use zenon_common::params::{chain_of_genesis, ProtocolParams};
use zenon_common::types::{Address, Hash};
use zenon_nom::{AccountBlockTransaction, Momentum, MomentumTransaction};

use crate::account_block::new_genesis_account_blocks;
use crate::config::GenesisConfig;
use crate::momentum::new_genesis_momentum;

/// Concrete [`Genesis`] implementation holding the deterministic height-1 genesis momentum
/// transaction, synthesized genesis account-block transactions, and configuration (`genesis.genesis`).
pub struct GenesisImpl {
    config: GenesisConfig,
    momentum_transaction: MomentumTransaction,
    account_block_transactions: Vec<AccountBlockTransaction>,
}

impl GenesisImpl {
    /// Returns the underlying [`GenesisConfig`] used to synthesize this genesis state.
    #[inline]
    #[must_use]
    pub fn config(&self) -> &GenesisConfig {
        &self.config
    }

    /// Zero-clone reference to the synthesized height-1 genesis [`Momentum`].
    #[inline]
    #[must_use]
    pub fn momentum(&self) -> &Momentum {
        &self.momentum_transaction.momentum
    }

    /// Zero-clone reference to the synthesized height-1 [`MomentumTransaction`].
    #[inline]
    #[must_use]
    pub fn momentum_transaction(&self) -> &MomentumTransaction {
        &self.momentum_transaction
    }

    /// Zero-clone slice of all synthesized height-1 [`AccountBlockTransaction`]s.
    #[inline]
    #[must_use]
    pub fn account_block_transactions(&self) -> &[AccountBlockTransaction] {
        &self.account_block_transactions
    }
}

/// Builds the full genesis state from `config` using default Alphanet [`ProtocolParams`]
/// (`genesis.NewGenesis`).
///
/// Fabricates the height-1 genesis account blocks in memory and packs them into the unsigned
/// height-1 genesis momentum via `zenon_vm::Supervisor`. The construction is deterministic;
/// `config` is assumed valid (call [`crate::check::check_genesis`] to validate untrusted input
/// first).
pub fn new_genesis(config: &GenesisConfig) -> Arc<dyn Genesis> {
    new_genesis_with_params(config, Arc::new(ProtocolParams::default()))
}

/// Builds the full genesis state from `config` with explicit per-instance [`ProtocolParams`].
pub fn new_genesis_with_params(
    config: &GenesisConfig,
    params: Arc<ProtocolParams>,
) -> Arc<dyn Genesis> {
    Arc::new(new_genesis_concrete_with_params(config, params))
}

/// Concrete variant of [`new_genesis`] returning [`GenesisImpl`].
pub fn new_genesis_concrete(config: &GenesisConfig) -> GenesisImpl {
    new_genesis_concrete_with_params(config, Arc::new(ProtocolParams::default()))
}

/// Concrete variant of [`new_genesis_with_params`] returning [`GenesisImpl`].
pub fn new_genesis_concrete_with_params(
    config: &GenesisConfig,
    params: Arc<ProtocolParams>,
) -> GenesisImpl {
    let account_pool = new_genesis_account_blocks(config, &params);
    let momentum_transaction = new_genesis_momentum(config, &account_pool, params);
    let account_block_transactions = account_pool.into_transactions();

    GenesisImpl {
        config: config.clone(),
        momentum_transaction,
        account_block_transactions,
    }
}

impl Genesis for GenesisImpl {
    fn chain_identifier(&self) -> u64 {
        chain_of_genesis(self.config.chain_identifier)
    }

    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        hash == self.momentum_transaction.momentum.hash
    }

    fn get_genesis_momentum(&self) -> Momentum {
        self.momentum_transaction.momentum.clone()
    }

    fn get_genesis_transaction(&self) -> MomentumTransaction {
        self.momentum_transaction.clone()
    }

    fn get_spork_address(&self) -> Option<Address> {
        self.config.spork_address
    }
}
