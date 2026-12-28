//! Account-block and account-block-transaction verification (`verifier/account_block.go`).
//!
//! 1:1 port of Go `verifier/account_block.go`, `verifier/account_block_test.go`, and
//! `verifier/receiver_mismatch_test.go`, preserving:
//! - Exact verification error precedence (including PR #346 `pow()` -> `previous()` ->
//!   `momentumAcknowledged()` -> `powSporkRules()`).
//! - Mainnet height gates (`10_109_240` receiver mismatch & `14_567_887` contract receive rules)
//!   via per-instance [`ProtocolParams`].
//! - PR #346 unsigned vs legacy PoW target & cap verification.
//! - `EmbeddedRefundSpork` recovery height check.
//! - Optional Stage-2 [`PreverifiedFlags`] consultation preserving exact Go sentinel order.

use std::sync::Arc;

use zenon_chain::account::AccountStore;
use zenon_chain::momentum::MomentumStore;
use zenon_chain::store::Genesis;
use zenon_chain::{
    AccountStates, AcknowledgementRequirement, CacheStoreAt, Chain, PoolAccountStore,
};
use zenon_common::crypto::ed25519_verify;
use zenon_common::math::U256;
use zenon_common::params::{ProtocolParams, DEFAULT_RECEIVER_MISMATCH_ENFORCEMENT_HEIGHT};
use zenon_common::storage::KvRead;
use zenon_common::types::{
    is_embedded_address, pub_key_to_address, Address, HashHeight, ZenonTokenStandard,
};
use zenon_consensus::Consensus;
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
    BLOCK_TYPE_GENESIS_RECEIVE, BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
};
use zenon_pow::{dp, pow};
use zenon_store::PinnedStagedView;

use super::embedded_refund::{
    canonical_cache_stores_with, embedded_refund_recovery_height_with_spork,
};
use super::errors::{
    descendant_verify_error, internal_error, uncommitted_body_error, VerifierError,
};
use super::PreverifiedFlags;

/// Default mainnet height from which a receive block must name the send's recipient
/// (`verifier.ReceiverMismatchEnforcementHeight = 10_109_240`).
pub const RECEIVER_MISMATCH_ENFORCEMENT_HEIGHT: u64 = DEFAULT_RECEIVER_MISMATCH_ENFORCEMENT_HEIGHT;

/// Chain identifier of Alphanet mainnet — the only chain with historical receiver mismatches
/// tolerated below [`RECEIVER_MISMATCH_ENFORCEMENT_HEIGHT`].
pub const MAINNET_CHAIN_IDENTIFIER: u64 = 1;

/// Reports whether a receive block whose address differs from the send's recipient is tolerated
/// (`verifier.receiverMismatchTolerated`).
#[inline]
pub const fn receiver_mismatch_tolerated(
    chain_identifier: u64,
    frontier_height: u64,
    enforcement_height: u64,
) -> bool {
    chain_identifier == MAINNET_CHAIN_IDENTIFIER && frontier_height < enforcement_height
}

#[inline]
fn is_batched(block: &AccountBlock) -> bool {
    block.is_send_block() && is_embedded_address(block.address)
}

#[inline]
fn is_contract_receive(block: &AccountBlock) -> bool {
    block.is_receive_block() && is_embedded_address(block.address)
}

/// The identifier `block` itself names as its predecessor. Unlike [`AccountBlock::previous`] this
/// does not look through descendants.
pub(super) fn own_previous(block: &AccountBlock) -> HashHeight {
    HashHeight {
        hash: block.previous_hash,
        height: block.height.saturating_sub(1),
    }
}

/// The block that links `block` to its account's chain: its first descendant, or itself.
fn link_block(block: &AccountBlock) -> &AccountBlock {
    block.descendant_blocks.first().unwrap_or(block)
}

/// The account state `block` builds on: the predecessor of its first descendant, or its own
/// (`getAccountBlockContext`).
pub fn link_previous(block: &AccountBlock) -> Result<HashHeight, VerifierError> {
    let Some(first) = block.descendant_blocks.first() else {
        return Ok(own_previous(block));
    };
    if block.block_type == BLOCK_TYPE_CONTRACT_RECEIVE {
        let err = if first.height == 0 {
            Some(VerifierError::AbMHeightMissing)
        } else if first.height == 1 && !first.previous_hash.is_zero() {
            Some(VerifierError::AbPrevHashMustBeZero)
        } else if first.height != 1 && first.previous_hash.is_zero() {
            Some(VerifierError::AbPrevHashMissing)
        } else {
            None
        };
        if let Some(err) = err {
            return Err(descendant_verify_error(err));
        }
    } else if first.height == 0 {
        return Err(VerifierError::AbPreviousMissing);
    }
    Ok(own_previous(first))
}

/// Checks the momentums `blocks` acknowledge against the sporks enforced at the end of `store`
/// (`chain.AcknowledgementRequirement`). `stale` and `missing` are what the caller says about one
/// from before such a spork and one the chain does not have. A failure to read is internal.
pub(super) fn acknowledgement_recency<S: KvRead + Send + Sync + 'static>(
    store: Option<MomentumStore<S>>,
    cache_at: Option<CacheStoreAt>,
    params: &ProtocolParams,
    blocks: &[AccountBlock],
    stale: VerifierError,
    missing: VerifierError,
) -> Result<(), VerifierError> {
    let requirement =
        AcknowledgementRequirement::new(store, cache_at, params).map_err(internal_error)?;
    let Some(mut requirement) = requirement else {
        return Ok(());
    };
    for block in blocks {
        if let Err(err) = requirement.check(block) {
            return Err(if err.is_stale_momentum_acknowledged() {
                stale
            } else if err.is_momentum_acknowledged_not_canonical() {
                missing
            } else {
                internal_error(err)
            });
        }
    }
    Ok(())
}

/// Checks that a contract receive and its descendants extend `account_store` without a gap
/// (`verifyDescendantContiguity`).
fn descendant_contiguity<A: KvRead>(
    block: &AccountBlock,
    account_store: Option<&AccountStore<A>>,
) -> Result<(), VerifierError> {
    if block.block_type != BLOCK_TYPE_CONTRACT_RECEIVE || block.descendant_blocks.is_empty() {
        return Ok(());
    }
    let frontier = account_store
        .expect("account store missing")
        .identifier()
        .map_err(internal_error)?;
    if own_previous(block) != descendants_head(block, frontier)? {
        return Err(VerifierError::AbPreviousMissing);
    }
    Ok(())
}

/// Checks that the descendants of `block` extend `frontier` one after the other, and returns the
/// identifier of the last one, or `frontier` without descendants.
pub(super) fn descendants_head(
    block: &AccountBlock,
    frontier: HashHeight,
) -> Result<HashHeight, VerifierError> {
    let mut expected = frontier;
    for d_block in &block.descendant_blocks {
        if d_block.height == 0 {
            return Err(descendant_verify_error(VerifierError::AbMHeightMissing));
        }
        if d_block.address != block.address || own_previous(d_block) != expected {
            return Err(descendant_verify_error(VerifierError::AbPreviousMissing));
        }
        expected = d_block.identifier();
    }
    Ok(expected)
}

/// Account-block and account-block-transaction verifier interface (`verifier.AccountBlockVerifier`).
pub trait AccountBlockVerifier: Send + Sync {
    /// Strict verification for pool admission, RPC submission, and local block generation.
    fn account_block(&self, block: &AccountBlock) -> Result<(), VerifierError>;

    /// Momentum-context verification preserving pre-spork legacy PoW replay.
    fn account_block_in_momentum(&self, block: &AccountBlock) -> Result<(), VerifierError>;

    /// Account-block verification optionally consulting Stage-2 [`PreverifiedFlags`] at the
    /// exact Go sentinel check sites.
    fn account_block_with_preverified(
        &self,
        block: &AccountBlock,
        strict_pow: bool,
        _preverified: Option<PreverifiedFlags>,
    ) -> Result<(), VerifierError> {
        if strict_pow {
            self.account_block(block)
        } else {
            self.account_block_in_momentum(block)
        }
    }

    /// Transaction-level verification for pool admission and local generation (all rules active).
    fn account_block_transaction(
        &self,
        transaction: &AccountBlockTransaction,
    ) -> Result<(), VerifierError>;

    /// Transaction-level verification inside a momentum at `momentum_height` (gates
    /// contract-receive rules on `params.contract_receive_rules_enforcement_height`).
    fn account_block_transaction_in_momentum(
        &self,
        transaction: &AccountBlockTransaction,
        momentum_height: u64,
    ) -> Result<(), VerifierError>;

    /// Transaction-level verification optionally consulting Stage-2 [`PreverifiedFlags`] at the
    /// exact Go sentinel check sites.
    fn account_block_transaction_with_preverified(
        &self,
        transaction: &AccountBlockTransaction,
        contract_receive_rules: bool,
        strict_pow: bool,
        _preverified: Option<PreverifiedFlags>,
    ) -> Result<(), VerifierError> {
        if contract_receive_rules && strict_pow {
            self.account_block_transaction(transaction)
        } else {
            let h = if contract_receive_rules { u64::MAX } else { 0 };
            self.account_block_transaction_in_momentum(transaction, h)
        }
    }
}

/// Concrete [`AccountBlockVerifier`] implementation (`verifier.accountVerifier`).
pub struct AccountBlockVerifierImpl {
    chain: Arc<Chain>,
    /// Where the account chain that a block extends is looked up.
    accounts: Arc<dyn AccountStates>,
    _consensus: Option<Arc<dyn Consensus>>,
    params: Arc<ProtocolParams>,
}

/// Constructs an [`AccountBlockVerifierImpl`] with default Alphanet [`ProtocolParams`]
/// (`verifier.NewAccountBlockVerifier`).
pub fn new_account_block_verifier(
    chain: Arc<Chain>,
    consensus: Option<Arc<dyn Consensus>>,
) -> AccountBlockVerifierImpl {
    new_account_block_verifier_with_params(chain, consensus, Arc::new(ProtocolParams::default()))
}

/// Constructs an [`AccountBlockVerifierImpl`] with explicit per-instance [`ProtocolParams`].
pub fn new_account_block_verifier_with_params(
    chain: Arc<Chain>,
    consensus: Option<Arc<dyn Consensus>>,
    params: Arc<ProtocolParams>,
) -> AccountBlockVerifierImpl {
    AccountBlockVerifierImpl {
        accounts: Arc::clone(&chain) as Arc<dyn AccountStates>,
        chain,
        _consensus: consensus,
        params,
    }
}

type AccountContextStores = (PoolAccountStore, MomentumStore<Arc<PinnedStagedView>>);

impl AccountBlockVerifierImpl {
    /// Checks blocks on top of `accounts` instead of the account pool.
    pub(crate) fn on(mut self, accounts: Arc<dyn AccountStates>) -> Self {
        self.accounts = accounts;
        self
    }

    fn cache_lookup(&self) -> CacheStoreAt {
        let chain = Arc::clone(&self.chain);
        Arc::new(move |id: HashHeight| chain.get_cache_store(id))
    }

    fn get_context(&self, block: &AccountBlock) -> Result<AccountContextStores, VerifierError> {
        if block.height == 0 {
            return Err(VerifierError::AbMHeightMissing);
        }
        if block.height == 1 && !block.previous_hash.is_zero() {
            return Err(VerifierError::AbPrevHashMustBeZero);
        }
        if block.height != 1 && block.previous_hash.is_zero() {
            return Err(VerifierError::AbPrevHashMissing);
        }
        if block.momentum_acknowledged.is_zero() {
            return Err(VerifierError::AbMaMustNotBeZero);
        }

        let frontier_store = self
            .chain
            .get_frontier_momentum_store()
            .ok_or_else(|| internal_error("frontier momentum store missing"))?;

        if is_embedded_address(block.address) {
            let m = frontier_store
                .get_momentum_by_height(block.momentum_acknowledged.height)
                .map_err(internal_error)?;
            match m {
                Some(m) if m.hash == block.momentum_acknowledged.hash => {}
                _ => return Err(VerifierError::AbMaMissing),
            }
        }

        let link = link_previous(block)?;
        let account_store = self
            .accounts
            .get_account_store_at(&frontier_store, block.address, link)
            .map_err(internal_error)?;
        let Some(account_store) = account_store else {
            let global_store = frontier_store.account_store(block.address);
            let global_frontier = global_store.frontier().map_err(internal_error)?;
            let Some(global_frontier) = global_frontier else {
                return Err(VerifierError::AbPreviousMissing);
            };
            if global_frontier.height > link.height {
                let prev = global_store.by_hash(link.hash).map_err(internal_error)?;
                if prev.is_some() {
                    return Err(VerifierError::AbPrevHasCementedOnTop);
                }
                return Err(VerifierError::AbPrevHeightExists);
            } else {
                return Err(VerifierError::AbPreviousMissing);
            }
        };

        Ok((account_store, frontier_store))
    }

    fn verify_block(
        &self,
        block: &AccountBlock,
        strict_pow: bool,
        preverified: Option<PreverifiedFlags>,
    ) -> Result<(), VerifierError> {
        if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
            return Err(VerifierError::AbTypeInvalidExternal);
        }

        let (account_store, frontier_store) = self.get_context(block)?;

        AccountBlockCheck {
            block,
            account_store: Some(&account_store),
            momentum_store: None,
            frontier_store: Some(&frontier_store),
            chain: Some(&self.chain),
            cache_at: Some(self.cache_lookup()),
            contract_receive_rules: false,
            strict_pow,
            preverified,
            params: &self.params,
        }
        .all()
    }

    fn verify_transaction(
        &self,
        transaction: &AccountBlockTransaction,
        contract_receive_rules: bool,
        strict_pow: bool,
        preverified: Option<PreverifiedFlags>,
    ) -> Result<(), VerifierError> {
        if transaction.block.block_type == BLOCK_TYPE_CONTRACT_SEND {
            return Err(VerifierError::AbTypeInvalidExternal);
        }

        let (account_store, frontier_store) = self.get_context(&transaction.block)?;

        AccountBlockTxCheck {
            block: &transaction.block,
            account_store: Some(&account_store),
            momentum_store: None,
            frontier_store: Some(&frontier_store),
            chain: Some(&self.chain),
            cache_at: Some(self.cache_lookup()),
            contract_receive_rules,
            strict_pow,
            preverified,
            params: &self.params,
        }
        .all()
    }
}

impl AccountBlockVerifier for AccountBlockVerifierImpl {
    fn account_block(&self, block: &AccountBlock) -> Result<(), VerifierError> {
        self.verify_block(block, true, None)
    }

    fn account_block_in_momentum(&self, block: &AccountBlock) -> Result<(), VerifierError> {
        self.verify_block(block, false, None)
    }

    fn account_block_with_preverified(
        &self,
        block: &AccountBlock,
        strict_pow: bool,
        preverified: Option<PreverifiedFlags>,
    ) -> Result<(), VerifierError> {
        self.verify_block(block, strict_pow, preverified)
    }

    fn account_block_transaction(
        &self,
        transaction: &AccountBlockTransaction,
    ) -> Result<(), VerifierError> {
        self.verify_transaction(transaction, true, true, None)
    }

    fn account_block_transaction_in_momentum(
        &self,
        transaction: &AccountBlockTransaction,
        momentum_height: u64,
    ) -> Result<(), VerifierError> {
        self.verify_transaction(
            transaction,
            self.params
                .are_contract_receive_rules_enforced(momentum_height),
            false,
            None,
        )
    }

    fn account_block_transaction_with_preverified(
        &self,
        transaction: &AccountBlockTransaction,
        contract_receive_rules: bool,
        strict_pow: bool,
        preverified: Option<PreverifiedFlags>,
    ) -> Result<(), VerifierError> {
        self.verify_transaction(transaction, contract_receive_rules, strict_pow, preverified)
    }
}

struct AccountBlockCheck<'a, A: KvRead, M: KvRead + Clone + Send + Sync + 'static> {
    block: &'a AccountBlock,
    account_store: Option<&'a AccountStore<A>>,
    momentum_store: Option<&'a MomentumStore<M>>,
    frontier_store: Option<&'a MomentumStore<M>>,
    chain: Option<&'a Chain>,
    cache_at: Option<CacheStoreAt>,
    contract_receive_rules: bool,
    strict_pow: bool,
    preverified: Option<PreverifiedFlags>,
    params: &'a ProtocolParams,
}

impl<A: KvRead, M: KvRead + Clone + Send + Sync + 'static> AccountBlockCheck<'_, A, M> {
    fn all(&self) -> Result<(), VerifierError> {
        self.version()?;
        self.chain_identifier()?;
        self.block_type()?;
        self.amounts()?;
        self.pow()?;
        self.previous()?;
        self.momentum_acknowledged()?;
        self.pow_spork_rules()?;
        self.acknowledgement_recency()?;
        self.check_from_hash()?;
        self.sequencer()?;
        self.receive_data()?;
        Ok(())
    }

    fn version(&self) -> Result<(), VerifierError> {
        if self.block.version == 0 {
            return Err(VerifierError::AbVersionMissing);
        }
        if self.block.version != 1 {
            return Err(VerifierError::AbVersionInvalid);
        }
        Ok(())
    }

    fn chain_identifier(&self) -> Result<(), VerifierError> {
        if self.block.chain_identifier == 0 {
            // Exact Go swapped sentinel parity (`verifier/account_block.go:266`).
            return Err(VerifierError::MChainIdentifierMissing);
        }
        let expected = self
            .frontier_store
            .expect("frontier store missing")
            .chain_identifier();
        if self.block.chain_identifier != expected {
            return Err(VerifierError::MChainIdentifierMismatch {
                expected,
                received: self.block.chain_identifier,
            });
        }
        Ok(())
    }

    fn block_type(&self) -> Result<(), VerifierError> {
        if self.block.block_type == 0 {
            return Err(VerifierError::AbTypeMissing);
        }
        if self.block.block_type == BLOCK_TYPE_GENESIS_RECEIVE {
            return Err(VerifierError::AbTypeMustNotBeGenesis);
        }
        if !(self.block.is_send_block() || self.block.is_receive_block()) {
            return Err(VerifierError::AbTypeUnsupported);
        }

        if is_embedded_address(self.block.address) {
            if self.block.block_type != BLOCK_TYPE_CONTRACT_RECEIVE
                && self.block.block_type != BLOCK_TYPE_CONTRACT_SEND
            {
                return Err(VerifierError::AbTypeMustBeContract);
            }
        } else if self.block.block_type != BLOCK_TYPE_USER_RECEIVE
            && self.block.block_type != BLOCK_TYPE_USER_SEND
        {
            return Err(VerifierError::AbTypeMustBeUser);
        }
        Ok(())
    }

    fn amounts(&self) -> Result<(), VerifierError> {
        if self.block.is_send_block() {
            if self.block.amount.is_negative() {
                return Err(VerifierError::AbAmountNegative);
            }
            if self
                .block
                .amount
                .as_u256()
                .is_none_or(|u| u > U256::P255_M1)
            {
                return Err(VerifierError::AbAmountTooBig);
            }
            if self.block.amount.is_positive()
                && self.block.token_standard == ZenonTokenStandard::ZERO
            {
                return Err(VerifierError::AbZtsMissing);
            }
            if !self.block.from_block_hash.is_zero() {
                return Err(VerifierError::AbFromBlockHashMustBeZero);
            }
        } else {
            if !self.block.amount.is_zero() {
                return Err(VerifierError::AbAmountMustBeZero);
            }
            if self.block.token_standard != ZenonTokenStandard::ZERO {
                return Err(VerifierError::AbZtsMustBeZero);
            }
            if self.block.to_address != Address::ZERO {
                return Err(VerifierError::AbToAddressMustBeZero);
            }
            if self.block.from_block_hash.is_zero() {
                return Err(VerifierError::AbFromBlockHashMissing);
            }
        }
        Ok(())
    }

    fn pow(&self) -> Result<(), VerifierError> {
        if self.block.difficulty != 0 {
            if is_embedded_address(self.block.address) {
                return Err(VerifierError::AbPowInvalid);
            }
            if self.strict_pow && self.block.difficulty > dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK {
                return Err(VerifierError::AbPowInvalid);
            }
            if self.block.difficulty < (1u64 << 63) {
                let pow_ok = self
                    .preverified
                    .and_then(PreverifiedFlags::pow_unsigned_result)
                    .unwrap_or_else(|| pow::check_pow_nonce(self.block));
                if !pow_ok {
                    return Err(VerifierError::AbPowInvalid);
                }
            }
        }
        Ok(())
    }

    fn previous(&self) -> Result<(), VerifierError> {
        if self.block.height == 0 {
            return Err(VerifierError::AbMHeightMissing);
        }
        if self.block.height == 1 && !self.block.previous_hash.is_zero() {
            return Err(VerifierError::AbPrevHashMustBeZero);
        }
        if self.block.height != 1 && self.block.previous_hash.is_zero() {
            return Err(VerifierError::AbPrevHashMissing);
        }
        if !is_embedded_address(self.block.address) {
            let link = link_block(self.block);
            if link.height == 0 {
                return Err(VerifierError::AbPreviousMissing);
            }
            if link.height > 1
                && self.account_frontier()?.map(|b| b.identifier()) != Some(own_previous(link))
            {
                return Err(VerifierError::AbPreviousMissing);
            }
        }
        if self.contract_receive_rules {
            descendant_contiguity(self.block, self.account_store)?;
        }
        Ok(())
    }

    fn account_frontier(&self) -> Result<Option<AccountBlock>, VerifierError> {
        self.account_store
            .expect("account store missing")
            .frontier()
            .map_err(internal_error)
    }

    fn momentum_acknowledged(&self) -> Result<(), VerifierError> {
        let frontier_store = self.frontier_store.expect("frontier store missing");

        if let Some(momentum_store) = self.momentum_store {
            let identifier = momentum_store.identifier().map_err(internal_error)?;
            if identifier.height == 0 {
                return Err(internal_error("momentum store has no frontier momentum"));
            }
            if identifier != self.block.momentum_acknowledged {
                return Err(internal_error(format!(
                    "impossible scenario. momentum store exists but frontier is different. Expected MomentumAcknowledged {:?} but got {:?} from momentum store",
                    self.block.momentum_acknowledged, identifier
                )));
            }
        } else {
            let m = frontier_store
                .get_momentum_by_height(self.block.momentum_acknowledged.height)
                .map_err(internal_error)?;
            match m {
                Some(m) if m.hash == self.block.momentum_acknowledged.hash => {}
                _ => return Err(VerifierError::AbMaMissing),
            }
        }

        if is_batched(self.block) {
            return Ok(());
        }

        if is_contract_receive(self.block) {
            for d_block in &self.block.descendant_blocks {
                if d_block.momentum_acknowledged != self.block.momentum_acknowledged {
                    return Err(VerifierError::AbMaMustBeTheSame);
                }
            }

            let height = frontier_store
                .get_block_confirmation_height(self.block.from_block_hash)
                .map_err(internal_error)?;
            if height != self.block.momentum_acknowledged.height {
                let Some(cache_at) = self.cache_at.clone() else {
                    return Err(VerifierError::AbMaInvalidForAutoGenerated);
                };
                let send_block = frontier_store
                    .get_account_block_by_hash(self.block.from_block_hash)
                    .map_err(internal_error)?;
                let Some(send_block) = send_block else {
                    return Err(VerifierError::AbMaInvalidForAutoGenerated);
                };
                let frontier_height = frontier_store.identifier().map_err(internal_error)?.height;
                let recovery = embedded_refund_recovery_height_with_spork(
                    frontier_height,
                    canonical_cache_stores_with(frontier_store.clone(), cache_at),
                    &send_block,
                    height,
                    &self.params.spork_ids.embedded_refund,
                )
                .map_err(internal_error)?;
                match recovery {
                    Some(rec) if rec == self.block.momentum_acknowledged.height => {}
                    _ => return Err(VerifierError::AbMaInvalidForAutoGenerated),
                }
            }
            return Ok(());
        }

        if link_block(self.block).height > 1 {
            let previous = self
                .account_frontier()?
                .ok_or(VerifierError::AbPreviousMissing)?;
            if previous.momentum_acknowledged.height > self.block.momentum_acknowledged.height {
                return Err(VerifierError::AbMaGap);
            }
        }

        Ok(())
    }

    fn acknowledgement_recency(&self) -> Result<(), VerifierError> {
        if is_embedded_address(self.block.address) {
            return Ok(());
        }
        acknowledgement_recency(
            self.frontier_store.cloned(),
            self.cache_at.clone(),
            self.params,
            std::slice::from_ref(self.block),
            VerifierError::AbMaStale,
            VerifierError::AbMaMissing,
        )
    }

    fn check_from_hash(&self) -> Result<(), VerifierError> {
        if self.block.is_send_block() {
            return Ok(());
        }

        let frontier_store = self.frontier_store.expect("frontier store missing");

        let send_block = frontier_store
            .get_account_block_by_hash(self.block.from_block_hash)
            .map_err(internal_error)?;
        let Some(send_block) = send_block else {
            return Err(VerifierError::AbFromBlockMissing);
        };

        let confirmation_height = frontier_store
            .get_block_confirmation_height(self.block.from_block_hash)
            .map_err(internal_error)?;
        if confirmation_height > self.block.momentum_acknowledged.height {
            return Err(VerifierError::AbFromBlockMissing);
        }

        let frontier_height = frontier_store.identifier().map_err(internal_error)?.height;
        if self.block.address != send_block.to_address
            && !receiver_mismatch_tolerated(
                frontier_store.chain_identifier(),
                frontier_height,
                self.params.receiver_mismatch_enforcement_height,
            )
        {
            return Err(VerifierError::AbFromBlockReceiverMismatch);
        }

        let status = self
            .account_store
            .expect("account store missing")
            .is_received(self.block.from_block_hash)
            .map_err(internal_error)?;
        if status {
            return Err(VerifierError::AbFromBlockAlreadyReceived);
        }

        Ok(())
    }

    fn sequencer(&self) -> Result<(), VerifierError> {
        if !(is_embedded_address(self.block.address) && self.block.is_receive_block()) {
            return Ok(());
        }

        let frontier_store = self.frontier_store.expect("frontier store missing");
        let mailbox_store = self.momentum_store.unwrap_or(frontier_store);

        let mailbox = mailbox_store.account_mailbox(self.block.address);
        let next_in_line = self
            .account_store
            .expect("account store missing")
            .sequencer_front(&mailbox)
            .map_err(internal_error)?;
        let Some(next_in_line) = next_in_line else {
            return Err(VerifierError::AbSequencerNothing);
        };

        if self.momentum_store.is_none() {
            let confirmation_height = frontier_store
                .get_block_confirmation_height(next_in_line.hash_height.hash)
                .map_err(internal_error)?;
            if confirmation_height == 0
                || confirmation_height > self.block.momentum_acknowledged.height
            {
                return Err(VerifierError::AbSequencerNothing);
            }
        }

        let send_block = mailbox_store
            .get_account_block_by_hash(self.block.from_block_hash)
            .map_err(internal_error)?;
        let Some(send_block) = send_block else {
            return Err(VerifierError::AbFromBlockMissing);
        };
        if send_block.header() != next_in_line {
            return Err(VerifierError::AbSequencerNotNext);
        }

        Ok(())
    }

    fn is_dynamic_plasma_active_at_ma(&self) -> Result<bool, VerifierError> {
        let dp_spork = &self.params.spork_ids.dynamic_plasma;
        if let Some(momentum_store) = self.momentum_store {
            return momentum_store
                .is_spork_active(dp_spork)
                .map_err(internal_error);
        }
        let cache_store = if let Some(ref lookup) = self.cache_at {
            lookup(self.block.momentum_acknowledged)
        } else if let Some(chain) = self.chain {
            chain.get_cache_store(self.block.momentum_acknowledged)
        } else {
            return Err(VerifierError::AbMaMissing);
        };
        let Some(cache_store) = cache_store else {
            return Err(internal_error(format!(
                "no cache store at momentum {}",
                self.block.momentum_acknowledged.hash
            )));
        };
        cache_store
            .is_spork_active(dp_spork)
            .map_err(internal_error)
    }

    fn pow_spork_rules(&self) -> Result<(), VerifierError> {
        if self.block.difficulty == 0 || is_embedded_address(self.block.address) {
            return Ok(());
        }
        if self.block.difficulty <= dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK {
            return Ok(());
        }
        if self.strict_pow {
            return Err(VerifierError::AbPowInvalid);
        }
        let active = self.is_dynamic_plasma_active_at_ma()?;
        if active {
            return Err(VerifierError::AbPowInvalid);
        }
        if self.block.difficulty >= (1u64 << 63) && !pow::check_pow_nonce_legacy(self.block) {
            return Err(VerifierError::AbPowInvalid);
        }
        Ok(())
    }

    fn receive_data(&self) -> Result<(), VerifierError> {
        if !self.block.is_receive_block() {
            return Ok(());
        }
        if is_embedded_address(self.block.address) {
            return Ok(());
        }
        if self.block.data.is_empty() {
            return Ok(());
        }
        let active = self.is_dynamic_plasma_active_at_ma()?;
        if active {
            return Err(VerifierError::AbDataMustBeEmpty);
        }
        Ok(())
    }
}

struct AccountBlockTxCheck<'a, A: KvRead, M: KvRead + Clone + Send + Sync + 'static> {
    block: &'a AccountBlock,
    account_store: Option<&'a AccountStore<A>>,
    momentum_store: Option<&'a MomentumStore<M>>,
    frontier_store: Option<&'a MomentumStore<M>>,
    chain: Option<&'a Chain>,
    cache_at: Option<CacheStoreAt>,
    contract_receive_rules: bool,
    strict_pow: bool,
    preverified: Option<PreverifiedFlags>,
    params: &'a ProtocolParams,
}

impl<A: KvRead, M: KvRead + Clone + Send + Sync + 'static> AccountBlockTxCheck<'_, A, M> {
    fn all(&self) -> Result<(), VerifierError> {
        self.hash()?;
        self.signature()?;
        self.producer()?;
        self.plasma_fields()?;
        self.descendant_blocks()?;
        Ok(())
    }

    fn plasma_fields(&self) -> Result<(), VerifierError> {
        if !self.contract_receive_rules {
            return Ok(());
        }
        if is_contract_receive(self.block)
            && (self.block.base_plasma != 0 || self.block.total_plasma != 0)
        {
            return Err(VerifierError::AbPlasmaMustBeZero);
        }
        Ok(())
    }

    fn signature(&self) -> Result<(), VerifierError> {
        if is_embedded_address(self.block.address) {
            if !self.block.public_key.is_empty() {
                return Err(VerifierError::AbPublicKeyMustBeZero);
            }
            if !self.block.signature.is_empty() {
                return Err(VerifierError::AbSignatureMustBeZero);
            }
            return Ok(());
        }

        if self.block.signature.is_empty() {
            return Err(VerifierError::AbSignatureMissing);
        }
        if self.block.public_key.is_empty() {
            return Err(VerifierError::AbPublicKeyMissing);
        }
        let verified = self
            .preverified
            .and_then(PreverifiedFlags::ed25519_sig_result)
            .unwrap_or_else(|| {
                ed25519_verify(
                    &self.block.public_key,
                    self.block.hash.bytes(),
                    &self.block.signature,
                )
            });
        if !verified {
            return Err(VerifierError::AbSignatureInvalid);
        }
        Ok(())
    }

    fn hash(&self) -> Result<(), VerifierError> {
        if self.block.hash.is_zero() {
            return Err(VerifierError::AbHashMissing);
        }
        let hash_ok = self
            .preverified
            .and_then(PreverifiedFlags::hash_result)
            .unwrap_or_else(|| self.block.compute_hash() == self.block.hash);
        if !hash_ok {
            return Err(VerifierError::AbHashInvalid);
        }
        Ok(())
    }

    fn producer(&self) -> Result<(), VerifierError> {
        if is_embedded_address(self.block.address) {
            return Ok(());
        }
        if pub_key_to_address(&self.block.public_key) != self.block.address {
            return Err(VerifierError::AbPublicKeyWrongAddress);
        }
        Ok(())
    }

    fn descendant_blocks(&self) -> Result<(), VerifierError> {
        if self.block.block_type != BLOCK_TYPE_CONTRACT_RECEIVE {
            if !self.block.descendant_blocks.is_empty() {
                return Err(VerifierError::AbDescendantMustBeZero);
            }
            return Ok(());
        }
        if self.contract_receive_rules {
            descendant_contiguity(self.block, self.account_store)?;
        }
        for d_block in &self.block.descendant_blocks {
            self.descendant_block(d_block)
                .map_err(descendant_verify_error)?;
        }
        Ok(())
    }

    /// Verifies one descendant. The rules only allow contract sends without descendants of their
    /// own, so nothing here recurses.
    fn descendant_block(&self, d_block: &AccountBlock) -> Result<(), VerifierError> {
        if d_block.momentum_acknowledged != self.block.momentum_acknowledged {
            return Err(VerifierError::AbMaMustBeTheSame);
        }
        AccountBlockCheck {
            block: d_block,
            account_store: self.account_store,
            momentum_store: self.momentum_store,
            frontier_store: self.frontier_store,
            chain: self.chain,
            cache_at: self.cache_at.clone(),
            contract_receive_rules: self.contract_receive_rules,
            strict_pow: self.strict_pow,
            preverified: None,
            params: self.params,
        }
        .all()?;

        if !self.contract_receive_rules {
            return Ok(());
        }
        if d_block.block_type != BLOCK_TYPE_CONTRACT_SEND {
            return Err(VerifierError::AbTypeMustBeContract);
        }
        let descendant = AccountBlockTxCheck {
            block: d_block,
            cache_at: self.cache_at.clone(),
            preverified: None,
            ..*self
        };
        descendant.hash()?;
        descendant.signature()?;
        descendant.producer()?;
        if !d_block.changes_hash.is_zero() {
            return Err(uncommitted_body_error(VerifierError::Other(
                "account-block changes-hash must be zero".into(),
            )));
        }
        if d_block.base_plasma != 0 || d_block.total_plasma != 0 {
            return Err(VerifierError::AbPlasmaMustBeZero);
        }
        if !d_block.descendant_blocks.is_empty() {
            return Err(VerifierError::AbDescendantMustBeZero);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use zenon_abi::definition::{Spork, SPORK_INFO_PREFIX};
    use zenon_chain::account::{AccountStore, RECEIVED, RECEIVED_BLOCK_PREFIX, STORAGE_KEY_PREFIX};
    use zenon_chain::momentum::{
        MomentumStore, ACCOUNT_HEADER_BY_HASH_PREFIX, ACCOUNT_STORE_PREFIX,
        BLOCK_CONFIRMATION_HEIGHT_PREFIX,
    };
    use zenon_chain::store::{CacheReader, Genesis};
    use zenon_chain::{Chain, ChainError};
    use zenon_common::bytes::{join_bytes, uint64_to_bytes};
    use zenon_common::crypto::{ed25519_pubkey_to_address, ed25519_public_key, ed25519_sign};
    use zenon_common::math::{WireInt, U256};
    use zenon_common::storage::{KvError, KvIter, KvRead, KvWrite, MemKv};
    use zenon_common::types::{
        Address, Hash, HashHeight, ImplementedSpork, ZenonTokenStandard, DYNAMIC_PLASMA_SPORK,
        PLASMA_CONTRACT, QSR_TOKEN_STANDARD, SPORK_CONTRACT, STAKE_CONTRACT,
    };
    use zenon_nom::{
        AccountBlock, DetailedMomentum, Momentum as NomMomentum, MomentumTransaction,
        BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
    };
    use zenon_store::{FlushPolicy, Patch, StoreConfig, VersionedStore};

    use crate::verifier::preverify_account_block;

    use super::*;

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "zenon_vm_verifier_{tag}_{}_{}",
                std::process::id(),
                n
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct TestGenesis {
        chain_id: u64,
        momentum: NomMomentum,
    }

    impl TestGenesis {
        fn new(chain_id: u64) -> Arc<Self> {
            let mut m = NomMomentum {
                version: 1,
                chain_identifier: chain_id,
                height: 1,
                timestamp_unix: 1_700_000_000,
                ..Default::default()
            };
            m.hash = m.compute_hash();
            Arc::new(Self {
                chain_id,
                momentum: m,
            })
        }
    }

    impl Genesis for TestGenesis {
        fn chain_identifier(&self) -> u64 {
            self.chain_id
        }
        fn is_genesis_momentum(&self, hash: Hash) -> bool {
            self.momentum.hash == hash
        }
        fn get_genesis_momentum(&self) -> NomMomentum {
            self.momentum.clone()
        }
        fn get_genesis_transaction(&self) -> MomentumTransaction {
            MomentumTransaction::new(self.momentum.clone(), Patch::new())
        }
        fn get_spork_address(&self) -> Option<Address> {
            None
        }
    }

    fn open_test_chain(
        tag: &str,
        chain_id: u64,
        params: Arc<ProtocolParams>,
    ) -> (TestDir, Arc<Chain>, NomMomentum) {
        let dir = TestDir::new(tag);
        let cfg = StoreConfig {
            hot_cache_bytes: 64 * 1024,
            redb_cache_bytes: 1024 * 1024,
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
            ..StoreConfig::default()
        };
        let store = VersionedStore::open_mem(&dir.0, cfg).unwrap();
        let genesis = TestGenesis::new(chain_id);
        let gm = genesis.get_genesis_momentum();
        let chain = Chain::with_params(store, "mem", false, Some(genesis), params);
        chain.init().unwrap();
        (dir, chain, gm)
    }

    fn commit_momentum(
        chain: &Chain,
        prev: &NomMomentum,
        mut patch: Patch,
        account_blocks: Vec<AccountBlock>,
    ) -> NomMomentum {
        let mut content = Vec::with_capacity(account_blocks.len());
        if !account_blocks.is_empty() {
            let mut mom_ov = zenon_store::FlatOverlay::for_nom(zenon_store::StateView::Empty);
            mom_ov.apply_patch(&patch);
            for b in &account_blocks {
                let mut acc_ov = zenon_store::FlatOverlay::for_nom(zenon_store::StateView::Empty);
                let raw = b.serialize().unwrap();
                AccountStore::new(b.address, &mut acc_ov)
                    .set_frontier(b.identifier(), &raw)
                    .unwrap();
                let acc_patch = acc_ov.into_sorted_patch();
                MomentumStore::new(None, &mut mom_ov)
                    .add_account_block_transaction(b.header(), Some(&acc_patch))
                    .unwrap();
                content.push(b.header());
            }
            patch = mom_ov.into_sorted_patch();
        }
        let mut m = NomMomentum {
            version: 1,
            chain_identifier: prev.chain_identifier,
            height: prev.height + 1,
            previous_hash: prev.hash,
            timestamp_unix: prev.timestamp_unix + 10,
            content: zenon_nom::MomentumContent(content),
            ..Default::default()
        };
        m.hash = m.compute_hash();
        let guard = chain.acquire_insert("verifier test");
        chain
            .add_momentum_transaction(&guard, MomentumTransaction::new(m.clone(), patch.clone()))
            .unwrap();
        chain
            .update_cache(
                &guard,
                &DetailedMomentum {
                    momentum: m.clone(),
                    account_blocks,
                },
                Some(&patch),
            )
            .unwrap();
        m
    }

    fn make_dp_spork_patch(enforcement_height: u64) -> Patch {
        let spork = Spork {
            id: DYNAMIC_PLASMA_SPORK.spork_id,
            name: "dynamic-plasma".into(),
            description: "dp".into(),
            activated: true,
            enforcement_height,
        };
        let key = join_bytes(&[
            ACCOUNT_STORE_PREFIX,
            SPORK_CONTRACT.bytes(),
            STORAGE_KEY_PREFIX,
            &[SPORK_INFO_PREFIX],
            spork.id.bytes(),
        ]);
        let mut patch = Patch::new();
        patch.put(&key, &spork.data());
        patch
    }

    fn make_mem_momentum_store(
        chain_id: u64,
        frontier: Option<&NomMomentum>,
        dp_active: bool,
    ) -> MomentumStore<Arc<MemKv>> {
        let genesis = TestGenesis::new(chain_id);
        let mut ms = MomentumStore::new(Some(genesis.clone()), MemKv::new());
        if let Some(m) = frontier {
            ms.set_frontier(m.identifier(), &m.serialize().unwrap())
                .unwrap();
        }
        if dp_active {
            let spork = Spork {
                id: DYNAMIC_PLASMA_SPORK.spork_id,
                name: "dp".into(),
                description: String::new().into(),
                activated: true,
                enforcement_height: 2,
            };
            spork
                .save(&mut ms.account_storage_mut(SPORK_CONTRACT))
                .unwrap();
        }
        MomentumStore::new(Some(genesis), Arc::new(ms.into_inner()))
    }

    fn make_mem_account_store(
        addr: Address,
        frontier: Option<&AccountBlock>,
    ) -> AccountStore<Arc<MemKv>> {
        let mut store = AccountStore::new(addr, MemKv::new());
        if let Some(b) = frontier {
            store
                .set_frontier(b.identifier(), &b.serialize().unwrap())
                .unwrap();
        }
        AccountStore::new(addr, Arc::new(store.into_inner()))
    }

    struct StubCache {
        dp_active: bool,
        err: Option<String>,
    }

    impl CacheReader for StubCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }
        fn get_chain_plasma(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }
        fn is_spork_active(&self, spork: &ImplementedSpork) -> Result<bool, ChainError> {
            if let Some(ref msg) = self.err {
                return Err(ChainError::Other(msg.clone()));
            }
            if spork.spork_id == DYNAMIC_PLASMA_SPORK.spork_id {
                return Ok(self.dp_active);
            }
            Ok(false)
        }
    }

    #[derive(Clone)]
    struct FailingKv(String);

    impl KvRead for FailingKv {
        fn get(&self, _key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            Err(KvError::Corrupt(self.0.clone()))
        }
        fn has(&self, _key: &[u8]) -> Result<bool, KvError> {
            Err(KvError::Corrupt(self.0.clone()))
        }
        fn iter_prefix<'a>(&'a self, _prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
            Err(KvError::Corrupt(self.0.clone()))
        }
    }

    fn find_nonce_for(block: &mut AccountBlock, predicate: impl Fn(&AccountBlock) -> bool) {
        for i in 0u64..100_000 {
            block.nonce.data = i.to_le_bytes();
            if predicate(block) {
                return;
            }
        }
        panic!(
            "failed to find matching nonce for difficulty {}",
            block.difficulty
        );
    }

    fn new_pow_test_block(addr: Address, ma: HashHeight, difficulty: u64) -> AccountBlock {
        AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address: addr,
            to_address: addr,
            amount: WireInt::zero(),
            height: 1,
            momentum_acknowledged: ma,
            difficulty,
            ..Default::default()
        }
    }

    /// 1:1 port of Go `verifier/receiver_mismatch_test.go::TestReceiverMismatchTolerated`.
    #[test]
    fn receiver_mismatch_tolerated_table() {
        let h = RECEIVER_MISMATCH_ENFORCEMENT_HEIGHT;
        let cases = [
            (
                "mainnet below the height",
                MAINNET_CHAIN_IDENTIFIER,
                h - 1,
                true,
            ),
            ("mainnet at the height", MAINNET_CHAIN_IDENTIFIER, h, false),
            (
                "mainnet above the height",
                MAINNET_CHAIN_IDENTIFIER,
                h + 1,
                false,
            ),
            ("mainnet at genesis", MAINNET_CHAIN_IDENTIFIER, 0, true),
            ("other chain at genesis", 100, 0, false),
            ("other chain below the height", 100, h - 1, false),
            ("other chain above the height", 100, h + 1, false),
            ("zero chain identifier", 0, 0, false),
        ];
        for (name, chain_id, frontier_height, want) in cases {
            assert_eq!(
                receiver_mismatch_tolerated(chain_id, frontier_height, h),
                want,
                "{name}"
            );
        }
    }

    #[test]
    fn receive_data_rules() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let params = ProtocolParams::default();
        let m2 = NomMomentum {
            version: 1,
            chain_identifier: 1,
            height: 2,
            hash: Hash::new(b"m2"),
            ..Default::default()
        };
        let dp_store = make_mem_momentum_store(1, Some(&m2), true);
        let pre_store = make_mem_momentum_store(1, Some(&m2), false);

        let block_with_data = AccountBlock {
            version: 1,
            block_type: BLOCK_TYPE_USER_RECEIVE,
            address: addr,
            height: 2,
            data: b"trailing".to_vec(),
            from_block_hash: Hash::new(b"send"),
            ..Default::default()
        };

        // DP enforced -> reject
        let abv = AccountBlockCheck::<Arc<MemKv>, Arc<MemKv>> {
            block: &block_with_data,
            account_store: None,
            momentum_store: Some(&dp_store),
            frontier_store: Some(&dp_store),
            chain: None,
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: true,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv.receive_data(), Err(VerifierError::AbDataMustBeEmpty));

        // DP not enforced -> allow
        let abv_pre = AccountBlockCheck::<Arc<MemKv>, Arc<MemKv>> {
            block: &block_with_data,
            account_store: None,
            momentum_store: Some(&pre_store),
            frontier_store: Some(&pre_store),
            chain: None,
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: true,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv_pre.receive_data(), Ok(()));

        // Empty data always allowed
        let empty_block = AccountBlock {
            data: Vec::new(),
            ..block_with_data.clone()
        };
        let abv_empty = AccountBlockCheck::<Arc<MemKv>, Arc<MemKv>> {
            block: &empty_block,
            account_store: None,
            momentum_store: Some(&dp_store),
            frontier_store: None,
            chain: None,
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: true,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv_empty.receive_data(), Ok(()));

        // Embedded receive skips check
        let emb_block = AccountBlock {
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: PLASMA_CONTRACT,
            ..block_with_data.clone()
        };
        let abv_emb = AccountBlockCheck::<Arc<MemKv>, Arc<MemKv>> {
            block: &emb_block,
            account_store: None,
            momentum_store: Some(&dp_store),
            frontier_store: None,
            chain: None,
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: true,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv_emb.receive_data(), Ok(()));

        // Send block skips check
        let send_block = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            ..block_with_data.clone()
        };
        let abv_send = AccountBlockCheck::<Arc<MemKv>, Arc<MemKv>> {
            block: &send_block,
            account_store: None,
            momentum_store: Some(&dp_store),
            frontier_store: None,
            chain: None,
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: true,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv_send.receive_data(), Ok(()));

        // Nil momentumStore & nil chain -> ErrABMAMissing
        let abv_nil_chain = AccountBlockCheck::<Arc<MemKv>, Arc<MemKv>> {
            block: &block_with_data,
            account_store: None,
            momentum_store: None,
            frontier_store: Some(&dp_store),
            chain: None,
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: true,
            preverified: None,
            params: &params,
        };
        assert_eq!(
            abv_nil_chain.receive_data(),
            Err(VerifierError::AbMaMissing)
        );
    }

    #[test]
    fn sequencer_rejects_send_confirmed_after_ma() {
        let send = AccountBlock {
            address: Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap(),
            hash: Hash::new(b"later-send"),
            height: 2,
            ..Default::default()
        };
        let genesis = TestGenesis::new(1);
        let mut ms_write = MomentumStore::new(Some(genesis.clone()), MemKv::new());
        ms_write
            .account_store_mut(send.address)
            .set_frontier(send.identifier(), &send.serialize().unwrap())
            .unwrap();
        let hdr_key = join_bytes(&[ACCOUNT_HEADER_BY_HASH_PREFIX, send.hash.bytes()]);
        ms_write
            .kv_mut()
            .put(&hdr_key, &send.header().serialize())
            .unwrap();
        let conf_key = join_bytes(&[BLOCK_CONFIRMATION_HEIGHT_PREFIX, send.hash.bytes()]);
        ms_write
            .kv_mut()
            .put(&conf_key, &uint64_to_bytes(11))
            .unwrap();
        ms_write
            .account_mailbox_mut(STAKE_CONTRACT)
            .sequencer_push_back(send.header())
            .unwrap();

        let frontier = MomentumStore::new(Some(genesis), Arc::new(ms_write.into_inner()));
        let account = make_mem_account_store(STAKE_CONTRACT, None);
        let params = ProtocolParams::default();

        let mut block = AccountBlock {
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: STAKE_CONTRACT,
            from_block_hash: send.hash,
            momentum_acknowledged: HashHeight {
                hash: Hash::new(b"ma"),
                height: 10,
            },
            ..Default::default()
        };

        let abv = AccountBlockCheck {
            block: &block,
            account_store: Some(&account),
            momentum_store: None,
            frontier_store: Some(&frontier),
            chain: None,
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: true,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv.sequencer(), Err(VerifierError::AbSequencerNothing));

        block.momentum_acknowledged.height = 11;
        let abv2 = AccountBlockCheck {
            block: &block,
            account_store: Some(&account),
            momentum_store: None,
            frontier_store: Some(&frontier),
            chain: None,
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: true,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv2.sequencer(), Ok(()));
    }

    #[test]
    fn strict_pow_rejects_high_difficulty_pre_dp() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let params = Arc::new(ProtocolParams::default());
        let (_dir, chain, gm) = open_test_chain("strict_pow_pre_dp", 1, Arc::clone(&params));
        let v =
            new_account_block_verifier_with_params(Arc::clone(&chain), None, Arc::clone(&params));

        for diff in [1u64 << 63, u64::MAX - 1, u64::MAX] {
            let mut block = new_pow_test_block(addr, gm.identifier(), diff);
            find_nonce_for(&mut block, pow::check_pow_nonce_legacy);
            assert_eq!(v.account_block(&block), Err(VerifierError::AbPowInvalid));
        }

        let frontier_store = chain.get_frontier_momentum_store().unwrap();
        let over = new_pow_test_block(
            addr,
            gm.identifier(),
            dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK + 1,
        );
        let abv_over = AccountBlockCheck::<Arc<MemKv>, Arc<PinnedStagedView>> {
            block: &over,
            account_store: None,
            momentum_store: None,
            frontier_store: Some(&frontier_store),
            chain: Some(&chain),
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: true,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv_over.pow_spork_rules(), Err(VerifierError::AbPowInvalid));

        let at_cap =
            new_pow_test_block(addr, gm.identifier(), dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK);
        let abv_cap = AccountBlockCheck::<Arc<MemKv>, Arc<PinnedStagedView>> {
            block: &at_cap,
            account_store: None,
            momentum_store: None,
            frontier_store: Some(&frontier_store),
            chain: Some(&chain),
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: true,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv_cap.pow_spork_rules(), Ok(()));
        chain.stop().unwrap();
    }

    #[test]
    fn in_momentum_pre_dp_legacy_compatibility() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let params = Arc::new(ProtocolParams::default());
        let (_dir, chain, gm) = open_test_chain("in_mom_pre_dp", 1, Arc::clone(&params));
        let v =
            new_account_block_verifier_with_params(Arc::clone(&chain), None, Arc::clone(&params));

        for diff in [1u64 << 63, u64::MAX - 1, u64::MAX] {
            let mut block = new_pow_test_block(addr, gm.identifier(), diff);
            find_nonce_for(&mut block, pow::check_pow_nonce_legacy);
            assert_eq!(v.account_block_in_momentum(&block), Ok(()));
        }

        let mut invalid_legacy = new_pow_test_block(addr, gm.identifier(), u64::MAX - 1);
        find_nonce_for(&mut invalid_legacy, |b| !pow::check_pow_nonce_legacy(b));
        assert_eq!(
            v.account_block_in_momentum(&invalid_legacy),
            Err(VerifierError::AbPowInvalid)
        );

        let frontier_store = chain.get_frontier_momentum_store().unwrap();
        let between = new_pow_test_block(
            addr,
            gm.identifier(),
            dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK + 1,
        );
        let abv_between = AccountBlockCheck::<Arc<MemKv>, Arc<PinnedStagedView>> {
            block: &between,
            account_store: None,
            momentum_store: None,
            frontier_store: Some(&frontier_store),
            chain: Some(&chain),
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: false,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv_between.pow_spork_rules(), Ok(()));
        chain.stop().unwrap();
    }

    #[test]
    fn in_momentum_post_dp_enforces_cap() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let params = Arc::new(ProtocolParams::default());
        let (_dir, chain, gm) = open_test_chain("in_mom_post_dp", 1, Arc::clone(&params));
        let mut spork_blk = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_GENESIS_RECEIVE,
            address: SPORK_CONTRACT,
            height: 1,
            ..Default::default()
        };
        spork_blk.hash = spork_blk.compute_hash();
        let m2 = commit_momentum(&chain, &gm, make_dp_spork_patch(2), vec![spork_blk]);
        let v =
            new_account_block_verifier_with_params(Arc::clone(&chain), None, Arc::clone(&params));

        for diff in [1u64 << 63, u64::MAX - 1, u64::MAX] {
            let mut block = new_pow_test_block(addr, m2.identifier(), diff);
            find_nonce_for(&mut block, pow::check_pow_nonce_legacy);
            assert_eq!(
                v.account_block_in_momentum(&block),
                Err(VerifierError::AbPowInvalid)
            );
        }

        let frontier_store = chain.get_frontier_momentum_store().unwrap();
        let over = new_pow_test_block(
            addr,
            m2.identifier(),
            dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK + 1,
        );
        let abv_over = AccountBlockCheck::<Arc<MemKv>, Arc<PinnedStagedView>> {
            block: &over,
            account_store: None,
            momentum_store: None,
            frontier_store: Some(&frontier_store),
            chain: Some(&chain),
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: false,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv_over.pow_spork_rules(), Err(VerifierError::AbPowInvalid));

        let at_cap =
            new_pow_test_block(addr, m2.identifier(), dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK);
        let abv_cap = AccountBlockCheck::<Arc<MemKv>, Arc<PinnedStagedView>> {
            block: &at_cap,
            account_store: None,
            momentum_store: None,
            frontier_store: Some(&frontier_store),
            chain: Some(&chain),
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: false,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv_cap.pow_spork_rules(), Ok(()));

        let mut valid = new_pow_test_block(addr, m2.identifier(), 1_500);
        find_nonce_for(&mut valid, pow::check_pow_nonce);
        assert_eq!(v.account_block_in_momentum(&valid), Ok(()));
        chain.stop().unwrap();
    }

    #[test]
    fn pow_spork_rules_unreadable_cache_returns_internal_error() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let params = ProtocolParams::default();
        let ma = NomMomentum {
            hash: Hash::new(b"m1"),
            height: 1,
            ..Default::default()
        };
        let frontier_store = make_mem_momentum_store(1, Some(&ma), false);
        let account_store = make_mem_account_store(addr, None);

        let caches: Vec<CacheStoreAt> = vec![
            Arc::new(|_| {
                Some(Arc::new(StubCache {
                    dp_active: false,
                    err: Some("store: corrupted".into()),
                }) as Arc<dyn CacheReader>)
            }),
            Arc::new(|_| None),
        ];
        for lookup in caches {
            let mut block = new_pow_test_block(addr, ma.identifier(), u64::MAX);
            find_nonce_for(&mut block, pow::check_pow_nonce_legacy);

            let abv = AccountBlockCheck {
                block: &block,
                account_store: Some(&account_store),
                momentum_store: None,
                frontier_store: Some(&frontier_store),
                chain: None,
                cache_at: Some(lookup),
                contract_receive_rules: false,
                strict_pow: false,
                preverified: None,
                params: &params,
            };
            let err = abv.all().unwrap_err();
            assert!(err.is_internal(), "expected internal error, got {err}");
            assert!(!err.is_validation_error());
        }

        let failing_ms = MomentumStore::new(
            Some(TestGenesis::new(1)),
            FailingKv("store: corrupted".into()),
        );
        let block = new_pow_test_block(addr, ma.identifier(), u64::MAX);
        let abv = AccountBlockCheck::<Arc<MemKv>, FailingKv> {
            block: &block,
            account_store: None,
            momentum_store: Some(&failing_ms),
            frontier_store: None,
            chain: None,
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: false,
            preverified: None,
            params: &params,
        };
        let err = abv.pow_spork_rules().unwrap_err();
        assert!(err.is_internal());
        assert!(!err.is_validation_error());
    }

    /// The state a block was checked on is compared with what the block acknowledges by its
    /// identifier. The momentum itself is not read.
    #[test]
    fn the_acknowledged_state_is_compared_by_its_identifier() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let acknowledged = HashHeight::new(Hash::new(b"acknowledged"), 5);
        let mut store = MomentumStore::new(None, MemKv::new());
        store.set_frontier(acknowledged, b"not a momentum").unwrap();
        let store = MomentumStore::new(None, Arc::new(store.into_inner()));
        let empty = MomentumStore::new(None, Arc::new(MemKv::new()));
        let verdict = |acknowledged, momentum_store: &MomentumStore<Arc<MemKv>>| {
            AccountBlockCheck::<Arc<MemKv>, Arc<MemKv>> {
                block: &new_pow_test_block(addr, acknowledged, 0),
                account_store: None,
                momentum_store: Some(momentum_store),
                frontier_store: Some(momentum_store),
                chain: None,
                cache_at: None,
                contract_receive_rules: false,
                strict_pow: false,
                preverified: None,
                params: &ProtocolParams::default(),
            }
            .momentum_acknowledged()
        };
        assert_eq!(verdict(acknowledged, &store), Ok(()));
        let another = HashHeight::new(Hash::new(b"another"), 5);
        for (acknowledged, store, text) in [
            (
                another,
                &store,
                "momentum store exists but frontier is different",
            ),
            (
                acknowledged,
                &empty,
                "momentum store has no frontier momentum",
            ),
        ] {
            let err = verdict(acknowledged, store).unwrap_err();
            assert!(err.is_internal() && err.to_string().contains(text), "{err}");
        }
    }

    #[test]
    fn pow_nil_chain_and_verdict_ordering_preserved() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let ma = HashHeight {
            hash: Hash::new(b"missing-ma"),
            height: 99,
        };
        let params = ProtocolParams::default();
        let empty_frontier = make_mem_momentum_store(1, None, false);
        let other_prev = AccountBlock {
            height: 1,
            hash: Hash::new(b"other"),
            ..Default::default()
        };
        let acct_other = make_mem_account_store(addr, Some(&other_prev));

        let mut block = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address: addr,
            to_address: addr,
            amount: WireInt::zero(),
            height: 2,
            previous_hash: Hash::new(b"missing-prev"),
            momentum_acknowledged: ma,
            difficulty: 1_500,
            ..Default::default()
        };
        find_nonce_for(&mut block, |b| !pow::check_pow_nonce(b));

        let abv = AccountBlockCheck {
            block: &block,
            account_store: Some(&acct_other),
            momentum_store: None,
            frontier_store: Some(&empty_frontier),
            chain: None,
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: false,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv.all(), Err(VerifierError::AbPowInvalid));

        // Embedded address with non-zero difficulty fails immediately in pow().
        let emb_block = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: PLASMA_CONTRACT,
            height: 2,
            previous_hash: Hash::new(b"missing-prev"),
            from_block_hash: Hash::new(b"send"),
            momentum_acknowledged: ma,
            difficulty: u64::MAX,
            ..Default::default()
        };
        let abv_emb = AccountBlockCheck::<Arc<MemKv>, Arc<MemKv>> {
            block: &emb_block,
            account_store: None,
            momentum_store: None,
            frontier_store: Some(&empty_frontier),
            chain: None,
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: false,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv_emb.all(), Err(VerifierError::AbPowInvalid));

        // Fast path <= MaxDifficulty with nil chain succeeds.
        let fast = new_pow_test_block(addr, ma, dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK);
        let abv_fast = AccountBlockCheck::<Arc<MemKv>, Arc<MemKv>> {
            block: &fast,
            account_store: None,
            momentum_store: None,
            frontier_store: None,
            chain: None,
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: false,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv_fast.pow_spork_rules(), Ok(()));

        // High difficulty with nil chain and strict_pow == false -> AbMaMissing.
        let high = new_pow_test_block(addr, ma, u64::MAX);
        let abv_nil = AccountBlockCheck::<Arc<MemKv>, Arc<MemKv>> {
            block: &high,
            account_store: None,
            momentum_store: None,
            frontier_store: None,
            chain: None,
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: false,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv_nil.pow_spork_rules(), Err(VerifierError::AbMaMissing));

        // Strict admission fails fast inside pow() before previous()/MA.
        for diff in [
            dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK + 1,
            1u64 << 63,
            u64::MAX,
        ] {
            let strict_block = AccountBlock {
                difficulty: diff,
                ..block.clone()
            };
            let abv_strict = AccountBlockCheck {
                block: &strict_block,
                account_store: Some(&acct_other),
                momentum_store: None,
                frontier_store: Some(&empty_frontier),
                chain: None,
                cache_at: None,
                contract_receive_rules: false,
                strict_pow: true,
                preverified: None,
                params: &params,
            };
            assert_eq!(abv_strict.all(), Err(VerifierError::AbPowInvalid));
        }

        // In-momentum defers >= 2^63 past previous().
        let in_mom_block = AccountBlock {
            difficulty: u64::MAX,
            ..block
        };
        let abv_in_mom = AccountBlockCheck {
            block: &in_mom_block,
            account_store: Some(&acct_other),
            momentum_store: None,
            frontier_store: Some(&empty_frontier),
            chain: None,
            cache_at: None,
            contract_receive_rules: false,
            strict_pow: false,
            preverified: None,
            params: &params,
        };
        assert_eq!(abv_in_mom.all(), Err(VerifierError::AbPreviousMissing));
    }

    #[test]
    fn preverified_flags_preserve_exact_account_block_error_precedence() {
        let seed = [0x11u8; 32];
        let pub_key = ed25519_public_key(&seed);
        let addr = ed25519_pubkey_to_address(&pub_key);
        let params = ProtocolParams::default();
        let ma = NomMomentum {
            version: 1,
            chain_identifier: 1,
            height: 1,
            hash: Hash::new(b"m1"),
            ..Default::default()
        };
        let frontier_store = make_mem_momentum_store(1, Some(&ma), false);
        let account_store = make_mem_account_store(addr, None);

        let mut valid = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address: addr,
            to_address: addr,
            amount: WireInt::zero(),
            height: 1,
            momentum_acknowledged: ma.identifier(),
            difficulty: 1_500,
            ..Default::default()
        };
        find_nonce_for(&mut valid, pow::check_pow_nonce);
        valid.hash = valid.compute_hash();
        valid.public_key = pub_key.to_vec();
        valid.signature = ed25519_sign(&seed, valid.hash.bytes()).to_vec();

        let variants: Vec<AccountBlock> = vec![
            valid.clone(),
            {
                let mut b = valid.clone();
                b.hash = Hash::ZERO;
                b.signature.clear();
                b
            },
            {
                let mut b = valid.clone();
                b.hash = Hash::new(b"wrong");
                b.signature.clear();
                b
            },
            {
                let mut b = valid.clone();
                b.signature.clear();
                b.public_key.clear();
                b
            },
            {
                let mut b = valid.clone();
                b.public_key.clear();
                b
            },
            {
                let mut b = valid.clone();
                b.signature[0] ^= 0xff;
                b
            },
            {
                let mut b = valid.clone();
                b.nonce.data[0] ^= 0xff;
                find_nonce_for(&mut b, |blk| !pow::check_pow_nonce(blk));
                b
            },
        ];

        for b in &variants {
            let flags = preverify_account_block(b);
            let serial_blk = AccountBlockCheck {
                block: b,
                account_store: Some(&account_store),
                momentum_store: None,
                frontier_store: Some(&frontier_store),
                chain: None,
                cache_at: None,
                contract_receive_rules: false,
                strict_pow: true,
                preverified: None,
                params: &params,
            }
            .all();
            let pre_blk = AccountBlockCheck {
                block: b,
                account_store: Some(&account_store),
                momentum_store: None,
                frontier_store: Some(&frontier_store),
                chain: None,
                cache_at: None,
                contract_receive_rules: false,
                strict_pow: true,
                preverified: Some(flags),
                params: &params,
            }
            .all();
            assert_eq!(pre_blk, serial_blk);

            let serial_tx = AccountBlockTxCheck {
                block: b,
                account_store: Some(&account_store),
                momentum_store: None,
                frontier_store: Some(&frontier_store),
                chain: None,
                cache_at: None,
                contract_receive_rules: true,
                strict_pow: true,
                preverified: None,
                params: &params,
            }
            .all();
            let pre_tx = AccountBlockTxCheck {
                block: b,
                account_store: Some(&account_store),
                momentum_store: None,
                frontier_store: Some(&frontier_store),
                chain: None,
                cache_at: None,
                contract_receive_rules: true,
                strict_pow: true,
                preverified: Some(flags),
                params: &params,
            }
            .all();
            assert_eq!(pre_tx, serial_tx);
        }
    }

    fn confirm_send_patch(
        send: &AccountBlock,
        confirm_height: u64,
        mark_received_on: Option<Address>,
    ) -> Patch {
        let mut ms = MomentumStore::new(None, MemKv::new());
        ms.account_store_mut(send.address)
            .set_frontier(send.identifier(), &send.serialize().unwrap())
            .unwrap();
        let hdr_key = join_bytes(&[ACCOUNT_HEADER_BY_HASH_PREFIX, send.hash.bytes()]);
        ms.kv_mut()
            .put(&hdr_key, &send.header().serialize())
            .unwrap();
        let conf_key = join_bytes(&[BLOCK_CONFIRMATION_HEIGHT_PREFIX, send.hash.bytes()]);
        ms.kv_mut()
            .put(&conf_key, &uint64_to_bytes(confirm_height))
            .unwrap();
        if is_embedded_address(send.to_address) {
            ms.account_mailbox_mut(send.to_address)
                .sequencer_push_back(send.header())
                .unwrap();
        }
        if let Some(receiver) = mark_received_on {
            let recv_key = join_bytes(&[
                ACCOUNT_STORE_PREFIX,
                receiver.bytes(),
                RECEIVED_BLOCK_PREFIX,
                send.hash.bytes(),
            ]);
            ms.kv_mut()
                .put(&recv_key, &uint64_to_bytes(RECEIVED))
                .unwrap();
        }
        let mut patch = Patch::new();
        for item in ms.kv().iter_prefix(&[]).unwrap() {
            let (k, v) = item.unwrap();
            patch.put(&k, &v);
        }
        patch
    }

    /// go-zenon-v1 looks for the state a block builds on one level down, at the predecessor of its
    /// first descendant, whatever the block's type (`TestP7_41_ChainedUserSendWithDescendantPrecedence`).
    /// The expected verdicts are printed by go-zenon-v1.
    #[test]
    fn descendants_of_a_user_send_link_as_in_go_zenon_v1() {
        type Mutate = fn(&mut AccountBlock, &mut AccountBlock);

        let gate = 1_000;
        let params = Arc::new(
            ProtocolParams::default().with_contract_receive_rules_enforcement_height(gate),
        );
        let (_dir, chain, gm) = open_test_chain("descendant_link", 1, Arc::clone(&params));
        let send = |seed: u8, previous: HashHeight, ma: HashHeight| {
            let public_key = ed25519_public_key(&[seed; 32]).to_vec();
            let mut b = AccountBlock {
                version: 1,
                chain_identifier: 1,
                block_type: BLOCK_TYPE_USER_SEND,
                address: ed25519_pubkey_to_address(&public_key),
                to_address: PLASMA_CONTRACT,
                height: previous.height + 1,
                previous_hash: previous.hash,
                momentum_acknowledged: ma,
                public_key,
                ..Default::default()
            };
            b.hash = b.compute_hash();
            b.signature = ed25519_sign(&[seed; 32], b.hash.bytes()).to_vec();
            b
        };
        let (alice, carol) = (0xc1, 0xc3);
        let b1 = send(alice, HashHeight::ZERO, gm.identifier());
        let m2 = commit_momentum(&chain, &gm, Patch::new(), vec![b1.clone()]);
        let b2 = send(alice, b1.identifier(), m2.identifier());
        let m3 = commit_momentum(&chain, &m2, Patch::new(), vec![b2.clone()]);
        let v = new_account_block_verifier_with_params(Arc::clone(&chain), None, params);

        let chained = |seed: u8, previous: HashHeight, ma: HashHeight, mutate: Mutate| {
            let mut descendant = send(seed, previous, ma);
            let mut block = send(seed, descendant.identifier(), ma);
            mutate(&mut descendant, &mut block);
            block.descendant_blocks = vec![descendant].into();
            block.hash = block.compute_hash();
            block.signature = ed25519_sign(&[seed; 32], block.hash.bytes()).to_vec();
            block
        };
        let (frontier, none) = (b2.identifier(), HashHeight::ZERO);
        let (old, now) = (gm.identifier(), m3.identifier());
        let refused = || Err(VerifierError::AbDescendantMustBeZero);
        let missing = || Err(VerifierError::AbPreviousMissing);
        let cemented = || Err(VerifierError::AbPrevHasCementedOnTop);
        let cases: Vec<(&str, AccountBlock, _, _)> = vec![
            (
                "on the frontier",
                chained(alice, frontier, now, |_, _| {}),
                Ok(()),
                refused(),
            ),
            (
                "on an empty account",
                chained(carol, none, now, |_, _| {}),
                Ok(()),
                refused(),
            ),
            (
                "older momentum than the frontier",
                chained(alice, frontier, old, |_, _| {}),
                Err(VerifierError::AbMaGap),
                refused(),
            ),
            (
                "below the frontier",
                chained(alice, b1.identifier(), now, |_, _| {}),
                cemented(),
                cemented(),
            ),
            (
                "descendant above the frontier",
                chained(alice, frontier, now, |d, _| d.height = 10),
                missing(),
                missing(),
            ),
            (
                "descendant on another hash",
                chained(alice, frontier, now, |d, _| {
                    d.previous_hash = Hash::new(b"other");
                }),
                missing(),
                missing(),
            ),
            (
                "descendant without a height",
                chained(alice, frontier, now, |d, _| d.height = 0),
                missing(),
                missing(),
            ),
            (
                "second descendant on an empty account",
                chained(carol, none, now, |d, _| {
                    d.height = 2;
                    d.previous_hash = Hash::new(b"other");
                }),
                missing(),
                missing(),
            ),
            (
                "nested descendant elsewhere",
                chained(alice, frontier, now, |d, _| {
                    let nested = AccountBlock {
                        height: 99,
                        ..Default::default()
                    };
                    d.descendant_blocks = vec![nested].into();
                }),
                Ok(()),
                refused(),
            ),
            (
                "block gap above the descendant",
                chained(alice, frontier, now, |_, b| b.height = 50),
                Ok(()),
                refused(),
            ),
            (
                "block without a height",
                chained(alice, frontier, now, |_, b| b.height = 0),
                Err(VerifierError::AbMHeightMissing),
                Err(VerifierError::AbMHeightMissing),
            ),
            (
                "first block with a descendant",
                chained(carol, none, now, |_, b| {
                    b.height = 1;
                    b.previous_hash = Hash::ZERO;
                }),
                Ok(()),
                refused(),
            ),
        ];

        let mut wrong = Vec::new();
        for (name, block, want_block, want_tx) in cases {
            let got = v.account_block(&block);
            if got != want_block {
                wrong.push(format!("{name}: got {got:?}, want {want_block:?}"));
            }
            let tx = AccountBlockTransaction {
                block,
                changes: None,
            };
            for height in [gate - 1, gate] {
                let got = v.account_block_transaction_in_momentum(&tx, height);
                if got != want_tx {
                    wrong.push(format!(
                        "{name}, transaction at {height}: got {got:?}, want {want_tx:?}"
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        chain.stop().unwrap();
    }

    /// `verifier/account_block.go` `fromBlock()`: a receive of a send the account has already
    /// received is refused with `ErrABFromBlockAlreadyReceived`.
    #[test]
    fn duplicate_receive_is_rejected_as_already_received() {
        let sender = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let receiver = Address::parse("z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f").unwrap();
        let params = Arc::new(ProtocolParams::default());
        let (_dir, chain, gm) = open_test_chain("bf_no_recv", 100, Arc::clone(&params));
        let send = AccountBlock {
            version: 1,
            chain_identifier: 100,
            block_type: BLOCK_TYPE_USER_SEND,
            address: sender,
            to_address: receiver,
            hash: Hash::new(b"already-received-send"),
            height: 1,
            ..Default::default()
        };
        let patch = confirm_send_patch(&send, 2, Some(receiver));
        let m2 = commit_momentum(&chain, &gm, patch, vec![send.clone()]);
        let v = new_account_block_verifier_with_params(Arc::clone(&chain), None, params);

        let recv = AccountBlock {
            version: 1,
            chain_identifier: 100,
            block_type: BLOCK_TYPE_USER_RECEIVE,
            address: receiver,
            height: 1,
            from_block_hash: send.hash,
            momentum_acknowledged: m2.identifier(),
            ..Default::default()
        };

        assert_eq!(
            v.account_block(&recv),
            Err(VerifierError::AbFromBlockAlreadyReceived)
        );
        chain.stop().unwrap();
    }

    /// `verifier/account_block.go` `fromBlock()`: once the receiver-mismatch rule is enforced, a
    /// receive by an account other than the send's `ToAddress` is refused with
    /// `ErrABFromBlockReceiverMismatch` (on a non-mainnet chain and on mainnet past its gate).
    #[test]
    fn receive_by_another_account_is_rejected_as_receiver_mismatch() {
        let sender = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let intended = Address::parse("z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f").unwrap();
        let wrong_receiver = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();

        for (tag, chain_id, enforcement_height) in [
            ("bf_recip_100", 100u64, RECEIVER_MISMATCH_ENFORCEMENT_HEIGHT),
            ("bf_recip_mainnet", MAINNET_CHAIN_IDENTIFIER, 2u64),
        ] {
            let params = ProtocolParams {
                receiver_mismatch_enforcement_height: enforcement_height,
                ..Default::default()
            };
            let params = Arc::new(params);
            let (_dir, chain, gm) = open_test_chain(tag, chain_id, Arc::clone(&params));
            let send = AccountBlock {
                version: 1,
                chain_identifier: chain_id,
                block_type: BLOCK_TYPE_USER_SEND,
                address: sender,
                to_address: intended,
                hash: Hash::new(b"recipient-mismatch-send"),
                height: 1,
                ..Default::default()
            };
            let patch = confirm_send_patch(&send, 2, None);
            let m2 = commit_momentum(&chain, &gm, patch, vec![send.clone()]);
            let v = new_account_block_verifier_with_params(Arc::clone(&chain), None, params);

            let recv = AccountBlock {
                version: 1,
                chain_identifier: chain_id,
                block_type: BLOCK_TYPE_USER_RECEIVE,
                address: wrong_receiver,
                height: 1,
                from_block_hash: send.hash,
                momentum_acknowledged: m2.identifier(),
                ..Default::default()
            };

            assert_eq!(
                v.account_block(&recv),
                Err(VerifierError::AbFromBlockReceiverMismatch)
            );
            chain.stop().unwrap();
        }
    }

    /// Parts of go-zenon-v1 `TestAccountBlockTransactionAndContractReceiveRulesGate`,
    /// `TestPhase4Regression` case 4 and `lup61_descendant_bounds_test.go` on the descendants of
    /// a contract receive, each below and at the height the contract-receive rules start.
    #[test]
    fn contract_receive_descendant_errors_match_go_zenon_v1() {
        type Mutate = fn(&mut AccountBlock);
        let wrapped = |err| Err(descendant_verify_error(err));
        let previous_missing = || VerifierError::AbPreviousMissing;

        let user = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let gate = 1_000;
        let params = Arc::new(
            ProtocolParams::default().with_contract_receive_rules_enforcement_height(gate),
        );
        let (_dir, chain, gm) = open_test_chain("descendant_rules", 100, Arc::clone(&params));
        let call = AccountBlock {
            version: 1,
            chain_identifier: 100,
            block_type: BLOCK_TYPE_USER_SEND,
            address: user,
            to_address: PLASMA_CONTRACT,
            hash: Hash::new(b"descendant-rules-call"),
            height: 1,
            ..Default::default()
        };
        let patch = confirm_send_patch(&call, 2, None);
        let m2 = commit_momentum(&chain, &gm, patch, Vec::new());
        let v = new_account_block_verifier_with_params(Arc::clone(&chain), None, params);

        // d0 (height 1) <- d1 (height 2) <- the receive (height 3).
        let send = |amount: u64, height: u64, previous_hash: Hash| {
            let mut d = AccountBlock {
                version: 1,
                chain_identifier: 100,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                address: PLASMA_CONTRACT,
                to_address: user,
                amount: WireInt::from_u64(amount),
                token_standard: QSR_TOKEN_STANDARD,
                height,
                previous_hash,
                momentum_acknowledged: m2.identifier(),
                ..Default::default()
            };
            d.hash = d.compute_hash();
            d
        };
        let d0 = send(40, 1, Hash::ZERO);
        let d1 = send(60, 2, d0.hash);
        let mut receive = AccountBlock {
            version: 1,
            chain_identifier: 100,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: PLASMA_CONTRACT,
            from_block_hash: call.hash,
            height: 3,
            previous_hash: d1.hash,
            momentum_acknowledged: m2.identifier(),
            data: uint64_to_bytes(1).to_vec(),
            descendant_blocks: vec![d0, d1].into(),
            ..Default::default()
        };
        receive.hash = receive.compute_hash();
        assert_eq!(v.account_block_in_momentum(&receive), Ok(()));

        fn rehash(block: &mut AccountBlock) {
            block.hash = block.compute_hash();
        }

        let cases: Vec<(&str, Mutate, _, _)> = vec![
            ("valid", |_| {}, Ok(()), Ok(())),
            (
                "base plasma",
                |r| r.descendant_blocks[1].base_plasma = 10,
                Ok(()),
                wrapped(VerifierError::AbPlasmaMustBeZero),
            ),
            (
                "total plasma",
                |r| r.descendant_blocks[1].total_plasma = 10,
                Ok(()),
                wrapped(VerifierError::AbPlasmaMustBeZero),
            ),
            (
                "changes hash before plasma",
                |r| {
                    r.descendant_blocks[1].changes_hash = Hash::new(b"changes");
                    r.descendant_blocks[1].base_plasma = 10;
                },
                Ok(()),
                wrapped(uncommitted_body_error(VerifierError::Other(
                    "account-block changes-hash must be zero".into(),
                ))),
            ),
            (
                "bad hash",
                |r| {
                    r.descendant_blocks[1].hash.0[0] ^= 0xff;
                    r.previous_hash = r.descendant_blocks[1].hash;
                },
                Ok(()),
                wrapped(VerifierError::AbHashInvalid),
            ),
            (
                "bad version",
                |r| {
                    r.descendant_blocks[1].version = 99;
                    rehash(&mut r.descendant_blocks[1]);
                    r.previous_hash = r.descendant_blocks[1].hash;
                },
                wrapped(VerifierError::AbVersionInvalid),
                wrapped(VerifierError::AbVersionInvalid),
            ),
            (
                "send with its own descendant",
                |r| {
                    let nested = AccountBlock {
                        height: 99,
                        ..Default::default()
                    };
                    r.descendant_blocks[1].descendant_blocks = vec![nested].into();
                    rehash(&mut r.descendant_blocks[1]);
                    r.previous_hash = r.descendant_blocks[1].hash;
                },
                Ok(()),
                wrapped(VerifierError::AbDescendantMustBeZero),
            ),
            (
                "receive without descendants of its own",
                |r| {
                    let from_block_hash = r.from_block_hash;
                    let d = &mut r.descendant_blocks[1];
                    d.block_type = BLOCK_TYPE_CONTRACT_RECEIVE;
                    d.to_address = Address::ZERO;
                    d.amount = WireInt::ZERO;
                    d.token_standard = ZenonTokenStandard::ZERO;
                    d.from_block_hash = from_block_hash;
                    rehash(d);
                    r.previous_hash = r.descendant_blocks[1].hash;
                },
                Ok(()),
                wrapped(VerifierError::AbTypeMustBeContract),
            ),
            (
                "receive with descendants of its own",
                |r| {
                    let mut outer = r.clone();
                    outer.height = 1;
                    outer.previous_hash = Hash::ZERO;
                    rehash(&mut outer);
                    r.height = 2;
                    r.previous_hash = outer.hash;
                    r.descendant_blocks = vec![outer].into();
                },
                Ok(()),
                wrapped(VerifierError::AbPreviousMissing),
            ),
            (
                "other momentum acknowledged",
                |r| {
                    r.descendant_blocks[1].momentum_acknowledged.height += 1;
                    rehash(&mut r.descendant_blocks[1]);
                    r.previous_hash = r.descendant_blocks[1].hash;
                },
                wrapped(VerifierError::AbMaMustBeTheSame),
                wrapped(VerifierError::AbMaMustBeTheSame),
            ),
            (
                "other address",
                |r| {
                    r.descendant_blocks[1].address = STAKE_CONTRACT;
                    rehash(&mut r.descendant_blocks[1]);
                    r.previous_hash = r.descendant_blocks[1].hash;
                },
                Ok(()),
                wrapped(previous_missing()),
            ),
            (
                "gap between descendants",
                |r| {
                    r.descendant_blocks[1].height = 999;
                    rehash(&mut r.descendant_blocks[1]);
                    r.previous_hash = r.descendant_blocks[1].hash;
                    r.height = 1_000;
                },
                Ok(()),
                wrapped(previous_missing()),
            ),
            (
                "gap before the receive",
                |r| r.height = 1_000,
                Ok(()),
                Err(previous_missing()),
            ),
            (
                "first descendant without a height",
                |r| r.descendant_blocks[0].height = 0,
                wrapped(VerifierError::AbMHeightMissing),
                wrapped(VerifierError::AbMHeightMissing),
            ),
            (
                "second descendant without a height",
                |r| r.descendant_blocks[1].height = 0,
                wrapped(VerifierError::AbMHeightMissing),
                wrapped(VerifierError::AbMHeightMissing),
            ),
            (
                "first descendant with a previous hash",
                |r| r.descendant_blocks[0].previous_hash = Hash::new(b"previous"),
                wrapped(VerifierError::AbPrevHashMustBeZero),
                wrapped(VerifierError::AbPrevHashMustBeZero),
            ),
            (
                "first descendant without a previous hash",
                |r| r.descendant_blocks[0].height = 2,
                wrapped(VerifierError::AbPrevHashMissing),
                wrapped(VerifierError::AbPrevHashMissing),
            ),
            (
                "first descendant on an unknown previous",
                |r| {
                    r.descendant_blocks[0].height = 2;
                    r.descendant_blocks[0].previous_hash = Hash::new(b"previous");
                },
                Err(previous_missing()),
                Err(previous_missing()),
            ),
            (
                "descendants on a send",
                |r| r.block_type = BLOCK_TYPE_USER_SEND,
                Err(VerifierError::AbDescendantMustBeZero),
                Err(VerifierError::AbDescendantMustBeZero),
            ),
        ];

        let mut wrong = Vec::new();
        for (name, mutate, below, at) in cases {
            let mut block = receive.clone();
            mutate(&mut block);
            rehash(&mut block);
            let tx = AccountBlockTransaction {
                block,
                changes: None,
            };
            for (height, want) in [(gate - 1, below), (gate, at)] {
                let got = v.account_block_transaction_in_momentum(&tx, height);
                if got != want {
                    wrong.push(format!(
                        "{name} at gate{:+}: got {got:?}, want {want:?}",
                        height as i64 - gate as i64
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        chain.stop().unwrap();
    }
}
