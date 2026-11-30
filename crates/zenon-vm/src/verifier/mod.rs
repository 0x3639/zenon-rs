//! Account-block and momentum consensus verifier (`verifier/`).
//!
//! 1:1 port of Go package `verifier/` (`verifier.go`, `account_block.go`, `momentum.go`,
//! `embedded_refund.go`, `errors.go`), threading per-instance [`ProtocolParams`] cleanly.

pub mod account_block;
pub mod embedded_refund;
pub mod errors;
pub mod momentum;

use std::sync::Arc;

use zenon_chain::Chain;
use zenon_common::params::ProtocolParams;
use zenon_consensus::Consensus;
use zenon_nom::{AccountBlock, AccountBlockTransaction, DetailedMomentum, MomentumTransaction};

pub use account_block::{
    new_account_block_verifier, new_account_block_verifier_with_params,
    receiver_mismatch_tolerated, AccountBlockVerifier, AccountBlockVerifierImpl,
    MAINNET_CHAIN_IDENTIFIER, RECEIVER_MISMATCH_ENFORCEMENT_HEIGHT,
};
pub use embedded_refund::{
    canonical_cache_stores, embedded_refund_recovery_height,
    embedded_refund_recovery_height_with_spork,
};
pub use errors::{descendant_verify_error, internal_error, is_validation_error, VerifierError};
pub use momentum::{
    max_momentum_content, max_momentum_content_with_params, momentum_static, momentum_timestamp,
    momentum_timestamp_at, new_momentum_verifier, new_momentum_verifier_with_params,
    CanonicalBasePlasmaFunc, MomentumVerifier, MomentumVerifierImpl, MAX_MOMENTUM_CONTENT_BYTES,
};

/// Combined account-block and momentum verifier (`verifier.Verifier`).
pub trait Verifier: AccountBlockVerifier + MomentumVerifier + Send + Sync {}

/// Concrete [`Verifier`] pairing [`AccountBlockVerifierImpl`] and [`MomentumVerifierImpl`].
pub struct VerifierImpl {
    account: AccountBlockVerifierImpl,
    momentum: MomentumVerifierImpl,
}

/// Constructs a [`VerifierImpl`] with default Alphanet [`ProtocolParams`] (`verifier.NewVerifier`).
pub fn new_verifier(
    chain: Arc<dyn Chain>,
    consensus: Option<Arc<dyn Consensus>>,
    canonical_base_plasma: CanonicalBasePlasmaFunc,
) -> VerifierImpl {
    new_verifier_with_params(
        chain,
        consensus,
        canonical_base_plasma,
        Arc::new(ProtocolParams::default()),
    )
}

/// Constructs a [`VerifierImpl`] with explicit per-instance [`ProtocolParams`].
pub fn new_verifier_with_params(
    chain: Arc<dyn Chain>,
    consensus: Option<Arc<dyn Consensus>>,
    canonical_base_plasma: CanonicalBasePlasmaFunc,
    params: Arc<ProtocolParams>,
) -> VerifierImpl {
    let account = new_account_block_verifier_with_params(
        Arc::clone(&chain),
        consensus.clone(),
        Arc::clone(&params),
    );
    let momentum =
        new_momentum_verifier_with_params(chain, consensus, canonical_base_plasma, params);
    VerifierImpl { account, momentum }
}

impl AccountBlockVerifier for VerifierImpl {
    fn account_block(&self, block: &AccountBlock) -> Result<(), VerifierError> {
        self.account.account_block(block)
    }

    fn account_block_in_momentum(&self, block: &AccountBlock) -> Result<(), VerifierError> {
        self.account.account_block_in_momentum(block)
    }

    fn account_block_transaction(
        &self,
        transaction: &AccountBlockTransaction,
    ) -> Result<(), VerifierError> {
        self.account.account_block_transaction(transaction)
    }

    fn account_block_transaction_in_momentum(
        &self,
        transaction: &AccountBlockTransaction,
        momentum_height: u64,
    ) -> Result<(), VerifierError> {
        self.account
            .account_block_transaction_in_momentum(transaction, momentum_height)
    }
}

impl MomentumVerifier for VerifierImpl {
    fn momentum(&self, detailed: &DetailedMomentum) -> Result<(), VerifierError> {
        self.momentum.momentum(detailed)
    }

    fn momentum_transaction(&self, transaction: &MomentumTransaction) -> Result<(), VerifierError> {
        self.momentum.momentum_transaction(transaction)
    }
}

impl Verifier for VerifierImpl {}
