//! Account-block and momentum consensus verifier (`verifier/`).
//!
//! 1:1 port of Go package `verifier/` (`verifier.go`, `account_block.go`, `momentum.go`,
//! `embedded_refund.go`, `errors.go`), threading per-instance [`ProtocolParams`] cleanly and
//! supporting optional Stage-2 stateless [`PreverifiedFlags`] / [`PreverifiedMomentum`]
//! bit consultation while preserving exact Go sentinel error precedence.

pub mod account_block;
pub mod embedded_refund;
pub mod errors;
pub mod momentum;

use std::sync::Arc;

use zenon_chain::{AccountStates, Chain};
use zenon_common::crypto::ed25519_verify;
use zenon_common::params::ProtocolParams;
use zenon_common::types::is_embedded_address;
use zenon_consensus::Consensus;
use zenon_nom::{AccountBlock, AccountBlockTransaction, DetailedMomentum, MomentumTransaction};
use zenon_pow::pow;

pub use account_block::{
    link_previous, new_account_block_verifier, new_account_block_verifier_with_params,
    receiver_mismatch_tolerated, AccountBlockVerifier, AccountBlockVerifierImpl,
    MAINNET_CHAIN_IDENTIFIER, RECEIVER_MISMATCH_ENFORCEMENT_HEIGHT,
};
pub use embedded_refund::{
    canonical_cache_stores, embedded_refund_recovery_height,
    embedded_refund_recovery_height_with_spork,
};
pub use errors::{
    descendant_verify_error, internal_error, is_validation_error, uncommitted_body_error,
    VerifierError,
};
pub(crate) use momentum::executed_content_bound;
pub use momentum::{
    blocks_match_content, body_tampered, max_momentum_content, max_momentum_content_with_params,
    momentum_static, momentum_static_with_preverified, momentum_timestamp, momentum_timestamp_at,
    new_momentum_verifier, new_momentum_verifier_with_params, CanonicalBasePlasmaFunc,
    MomentumVerifier, MomentumVerifierImpl, MAX_MOMENTUM_CONTENT_BYTES,
};

/// Stateless crypto/hash/PoW/ABI pre-verification bitset populated by parallel pre-verifiers
/// (Phase 6 Stage 2) and consulted by [`AccountBlockVerifier`] at the exact Go check sites.
///
/// **MANDATORY Error-Precedence Preservation Contract:**
/// Pre-verification NEVER drops or rejects a block early. Each verifier check runs in exact Go
/// sentinel order and consults the corresponding bit ONLY when execution reaches that check
/// (e.g., `hash()` checks `hash.is_zero()` BEFORE consulting `HASH_VALID`; `signature()` checks
/// empty `signature`/`public_key` BEFORE consulting `ED25519_SIG_VALID`), guaranteeing identical
/// sentinel errors with or without pre-verification.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PreverifiedFlags(u16);

impl PreverifiedFlags {
    pub const HASH_CHECKED: u16 = 1 << 0;
    pub const HASH_VALID: u16 = 1 << 1;
    pub const ED25519_SIG_CHECKED: u16 = 1 << 2;
    pub const ED25519_SIG_VALID: u16 = 1 << 3;
    pub const POW_UNSIGNED_CHECKED: u16 = 1 << 4;
    pub const POW_UNSIGNED_VALID: u16 = 1 << 5;
    pub const ABI_TRAILING_CHECKED: u16 = 1 << 6;
    pub const ABI_NO_TRAILING_BYTES: u16 = 1 << 7;
    pub const ABI_CANONICAL_CHECKED: u16 = 1 << 8;
    pub const ABI_CANONICAL_EQ: u16 = 1 << 9;

    /// Returns an empty bitset (no checks pre-verified).
    #[inline]
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Returns the raw `u16` bitmask.
    #[inline]
    #[must_use]
    pub const fn raw(self) -> u16 {
        self.0
    }

    /// Records the pre-verified `compute_hash() == hash` result.
    #[inline]
    #[must_use]
    pub const fn with_hash(self, valid: bool) -> Self {
        let cleared = self.0 & !(Self::HASH_CHECKED | Self::HASH_VALID);
        let bits = Self::HASH_CHECKED | if valid { Self::HASH_VALID } else { 0 };
        Self(cleared | bits)
    }

    /// Records the pre-verified Ed25519 signature verification result.
    #[inline]
    #[must_use]
    pub const fn with_ed25519_sig(self, valid: bool) -> Self {
        let cleared = self.0 & !(Self::ED25519_SIG_CHECKED | Self::ED25519_SIG_VALID);
        let bits = Self::ED25519_SIG_CHECKED | if valid { Self::ED25519_SIG_VALID } else { 0 };
        Self(cleared | bits)
    }

    /// Records the pre-verified unsigned PoW (`difficulty < 2^63`) result.
    #[inline]
    #[must_use]
    pub const fn with_pow_unsigned(self, valid: bool) -> Self {
        let cleared = self.0 & !(Self::POW_UNSIGNED_CHECKED | Self::POW_UNSIGNED_VALID);
        let bits = Self::POW_UNSIGNED_CHECKED | if valid { Self::POW_UNSIGNED_VALID } else { 0 };
        Self(cleared | bits)
    }

    /// Records the pre-verified static ABI trailing-bytes check result.
    #[inline]
    #[must_use]
    pub const fn with_abi_no_trailing(self, ok: bool) -> Self {
        let cleared = self.0 & !(Self::ABI_TRAILING_CHECKED | Self::ABI_NO_TRAILING_BYTES);
        let bits = Self::ABI_TRAILING_CHECKED | if ok { Self::ABI_NO_TRAILING_BYTES } else { 0 };
        Self(cleared | bits)
    }

    /// Records the pre-verified static ABI canonical-repack check result.
    #[inline]
    #[must_use]
    pub const fn with_abi_canonical(self, ok: bool) -> Self {
        let cleared = self.0 & !(Self::ABI_CANONICAL_CHECKED | Self::ABI_CANONICAL_EQ);
        let bits = Self::ABI_CANONICAL_CHECKED | if ok { Self::ABI_CANONICAL_EQ } else { 0 };
        Self(cleared | bits)
    }

    /// Returns `Some(valid)` if `compute_hash() == hash` was pre-verified.
    #[inline]
    #[must_use]
    pub const fn hash_result(self) -> Option<bool> {
        if self.0 & Self::HASH_CHECKED != 0 {
            Some(self.0 & Self::HASH_VALID != 0)
        } else {
            None
        }
    }

    /// Returns `Some(valid)` if Ed25519 signature verification was pre-verified.
    #[inline]
    #[must_use]
    pub const fn ed25519_sig_result(self) -> Option<bool> {
        if self.0 & Self::ED25519_SIG_CHECKED != 0 {
            Some(self.0 & Self::ED25519_SIG_VALID != 0)
        } else {
            None
        }
    }

    /// Returns `Some(valid)` if unsigned PoW (`difficulty < 2^63`) was pre-verified.
    #[inline]
    #[must_use]
    pub const fn pow_unsigned_result(self) -> Option<bool> {
        if self.0 & Self::POW_UNSIGNED_CHECKED != 0 {
            Some(self.0 & Self::POW_UNSIGNED_VALID != 0)
        } else {
            None
        }
    }

    /// Returns `Some(ok)` if static ABI trailing-bytes check was pre-verified.
    #[inline]
    #[must_use]
    pub const fn abi_no_trailing_result(self) -> Option<bool> {
        if self.0 & Self::ABI_TRAILING_CHECKED != 0 {
            Some(self.0 & Self::ABI_NO_TRAILING_BYTES != 0)
        } else {
            None
        }
    }

    /// Returns `Some(ok)` if static ABI canonical-repack check was pre-verified.
    #[inline]
    #[must_use]
    pub const fn abi_canonical_result(self) -> Option<bool> {
        if self.0 & Self::ABI_CANONICAL_CHECKED != 0 {
            Some(self.0 & Self::ABI_CANONICAL_EQ != 0)
        } else {
            None
        }
    }
}

/// Computes stateless [`PreverifiedFlags`] for `block` without ever rejecting it early.
#[must_use]
pub fn preverify_account_block(block: &AccountBlock) -> PreverifiedFlags {
    let mut flags = PreverifiedFlags::empty();
    if !block.hash.is_zero() {
        flags = flags.with_hash(block.compute_hash() == block.hash);
    }
    if !is_embedded_address(block.address)
        && !block.signature.is_empty()
        && !block.public_key.is_empty()
    {
        flags = flags.with_ed25519_sig(ed25519_verify(
            &block.public_key,
            block.hash.bytes(),
            &block.signature,
        ));
    }
    if block.difficulty != 0
        && !is_embedded_address(block.address)
        && block.difficulty < (1u64 << 63)
    {
        flags = flags.with_pow_unsigned(pow::check_pow_nonce(block));
    }
    flags
}

/// Owned [`DetailedMomentum`] bundled with stateless Stage-2 pre-verification results.
///
/// Mirrors the Phase-6 Stage-2 -> Stage-4 handoff contract in `docs/ARCHITECTURE_UPGRADE_PLAN.md`
/// §6.1: pre-verification NEVER rejects early, and [`MomentumVerifier`] / [`AccountBlockVerifier`]
/// consult these bits only at the exact Go sentinel check sites.
#[derive(Debug, Clone)]
pub struct PreverifiedMomentum {
    pub detailed: DetailedMomentum,
    pub mom_hash_checked: bool,
    pub mom_hash_valid: bool,
    pub mom_sig_checked: bool,
    pub mom_sig_valid: bool,
    pub block_flags: Vec<PreverifiedFlags>,
}

impl PreverifiedMomentum {
    /// Runs stateless hash, Ed25519 seal, and per-block pre-verification over `detailed`.
    #[must_use]
    pub fn preverify(detailed: DetailedMomentum) -> Self {
        let mom = &detailed.momentum;
        let mom_hash_valid = mom.compute_hash() == mom.hash;
        let (mom_sig_checked, mom_sig_valid) =
            if !mom.signature.is_empty() && !mom.public_key.is_empty() {
                (
                    true,
                    ed25519_verify(&mom.public_key, mom.hash.bytes(), &mom.signature),
                )
            } else {
                (false, false)
            };
        let block_flags = detailed
            .account_blocks
            .iter()
            .map(preverify_account_block)
            .collect();
        Self {
            detailed,
            mom_hash_checked: true,
            mom_hash_valid,
            mom_sig_checked,
            mom_sig_valid,
            block_flags,
        }
    }

    /// Returns `Some(valid)` if `momentum.compute_hash() == momentum.hash` was pre-verified.
    #[inline]
    #[must_use]
    pub const fn momentum_hash_result(&self) -> Option<bool> {
        if self.mom_hash_checked {
            Some(self.mom_hash_valid)
        } else {
            None
        }
    }

    /// Returns `Some(valid)` if the momentum's Ed25519 seal signature was pre-verified.
    #[inline]
    #[must_use]
    pub const fn momentum_sig_result(&self) -> Option<bool> {
        if self.mom_sig_checked {
            Some(self.mom_sig_valid)
        } else {
            None
        }
    }

    /// Returns the [`PreverifiedFlags`] for `detailed.account_blocks[index]`, if present.
    #[inline]
    #[must_use]
    pub fn block_flags_for(&self, index: usize) -> Option<PreverifiedFlags> {
        self.block_flags.get(index).copied()
    }
}

/// Combined account-block and momentum verifier (`verifier.Verifier`).
pub trait Verifier: AccountBlockVerifier + MomentumVerifier + Send + Sync {}

/// Concrete [`Verifier`] pairing [`AccountBlockVerifierImpl`] and [`MomentumVerifierImpl`].
pub struct VerifierImpl {
    account: AccountBlockVerifierImpl,
    momentum: MomentumVerifierImpl,
}

/// Constructs a [`VerifierImpl`] with default Alphanet [`ProtocolParams`] (`verifier.NewVerifier`).
pub fn new_verifier(
    chain: Arc<Chain>,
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
    chain: Arc<Chain>,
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

impl VerifierImpl {
    /// Checks account-blocks on top of `accounts` instead of the account pool.
    pub(crate) fn on(self, accounts: Arc<dyn AccountStates>) -> Self {
        Self {
            account: self.account.on(accounts),
            ..self
        }
    }
}

impl AccountBlockVerifier for VerifierImpl {
    fn account_block(&self, block: &AccountBlock) -> Result<(), VerifierError> {
        self.account.account_block(block)
    }

    fn account_block_in_momentum(&self, block: &AccountBlock) -> Result<(), VerifierError> {
        self.account.account_block_in_momentum(block)
    }

    fn account_block_with_preverified(
        &self,
        block: &AccountBlock,
        strict_pow: bool,
        preverified: Option<PreverifiedFlags>,
    ) -> Result<(), VerifierError> {
        self.account
            .account_block_with_preverified(block, strict_pow, preverified)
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

    fn account_block_transaction_with_preverified(
        &self,
        transaction: &AccountBlockTransaction,
        contract_receive_rules: bool,
        strict_pow: bool,
        preverified: Option<PreverifiedFlags>,
    ) -> Result<(), VerifierError> {
        self.account.account_block_transaction_with_preverified(
            transaction,
            contract_receive_rules,
            strict_pow,
            preverified,
        )
    }
}

impl MomentumVerifier for VerifierImpl {
    fn momentum(&self, detailed: &DetailedMomentum) -> Result<(), VerifierError> {
        self.momentum.momentum(detailed)
    }

    fn momentum_transaction(&self, transaction: &MomentumTransaction) -> Result<(), VerifierError> {
        self.momentum.momentum_transaction(transaction)
    }

    fn momentum_transaction_with_preverified(
        &self,
        transaction: &MomentumTransaction,
        preverified: Option<&PreverifiedMomentum>,
    ) -> Result<(), VerifierError> {
        self.momentum
            .momentum_transaction_with_preverified(transaction, preverified)
    }
}

impl Verifier for VerifierImpl {}
