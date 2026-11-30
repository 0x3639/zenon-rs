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
//! - Bend fault hooks (`no-received-check`, `no-recipient-rule`, `plasma-post-spork-no-pow-cap`)
//!   strictly gated behind `#[cfg(feature = "bend-faults")]`.

use std::sync::Arc;

use num_bigint::Sign;
use zenon_chain::store::{Account, Momentum};
use zenon_chain::{is_acknowledgement_rejection, AcknowledgementRequirement, CacheStoreAt, Chain};
use zenon_common::params::{ProtocolParams, DEFAULT_RECEIVER_MISMATCH_ENFORCEMENT_HEIGHT};
use zenon_common::types::{
    is_embedded_address, pub_key_to_address, Address, HashHeight, ZenonTokenStandard,
};
use zenon_consensus::Consensus;
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
    BLOCK_TYPE_GENESIS_RECEIVE, BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
};
use zenon_pow::{dp, pow};
use zenon_wallet::verify_signature;

use crate::bend_faults;

use super::embedded_refund::{canonical_cache_stores, embedded_refund_recovery_height_with_spork};
use super::errors::{descendant_verify_error, internal_error, VerifierError};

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

/// Account-block and account-block-transaction verifier interface (`verifier.AccountBlockVerifier`).
pub trait AccountBlockVerifier: Send + Sync {
    /// Strict verification for pool admission, RPC submission, and local block generation.
    fn account_block(&self, block: &AccountBlock) -> Result<(), VerifierError>;

    /// Momentum-context verification preserving pre-spork legacy PoW replay.
    fn account_block_in_momentum(&self, block: &AccountBlock) -> Result<(), VerifierError>;

    /// Transaction-level verification for pool admission and local generation (all rules active).
    fn account_block_transaction(
        &self,
        transaction: &AccountBlockTransaction,
    ) -> Result<(), VerifierError>;

    /// Transaction-level verification inside a momentum at `momentum_height` (gates
    /// contract-receive rules on `params.community_spork_address_renewal_start_height`).
    fn account_block_transaction_in_momentum(
        &self,
        transaction: &AccountBlockTransaction,
        momentum_height: u64,
    ) -> Result<(), VerifierError>;
}

/// Concrete [`AccountBlockVerifier`] implementation (`verifier.accountVerifier`).
pub struct AccountBlockVerifierImpl {
    chain: Arc<dyn Chain>,
    _consensus: Option<Arc<dyn Consensus>>,
    params: Arc<ProtocolParams>,
}

/// Constructs an [`AccountBlockVerifierImpl`] with default Alphanet [`ProtocolParams`]
/// (`verifier.NewAccountBlockVerifier`).
pub fn new_account_block_verifier(
    chain: Arc<dyn Chain>,
    consensus: Option<Arc<dyn Consensus>>,
) -> AccountBlockVerifierImpl {
    new_account_block_verifier_with_params(chain, consensus, Arc::new(ProtocolParams::default()))
}

/// Constructs an [`AccountBlockVerifierImpl`] with explicit per-instance [`ProtocolParams`].
pub fn new_account_block_verifier_with_params(
    chain: Arc<dyn Chain>,
    consensus: Option<Arc<dyn Consensus>>,
    params: Arc<ProtocolParams>,
) -> AccountBlockVerifierImpl {
    AccountBlockVerifierImpl {
        chain,
        _consensus: consensus,
        params,
    }
}

type AccountContextStores = (Arc<dyn Account>, Arc<dyn Momentum>);

impl AccountBlockVerifierImpl {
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

        let Some(frontier_store) = self.chain.get_frontier_momentum_store() else {
            return Err(VerifierError::AbMaMissing);
        };

        if is_embedded_address(block.address) {
            let m = frontier_store
                .get_momentum_by_height(block.momentum_acknowledged.height)
                .map_err(internal_error)?;
            match m {
                Some(m) if m.hash == block.momentum_acknowledged.hash => {}
                _ => return Err(VerifierError::AbMaMissing),
            }
        }

        let account_store = self
            .chain
            .get_account_store(block.address, block.previous());
        let Some(account_store) = account_store else {
            let global_store = frontier_store.get_account_store(block.address);
            let global_frontier = global_store.frontier().map_err(internal_error)?;
            let Some(global_frontier) = global_frontier else {
                return Err(VerifierError::AbPreviousMissing);
            };
            if global_frontier.height > block.height - 1 {
                let prev = global_store
                    .by_hash(block.previous_hash)
                    .map_err(internal_error)?;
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

    fn verify_block(&self, block: &AccountBlock, strict_pow: bool) -> Result<(), VerifierError> {
        if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
            return Err(VerifierError::AbTypeInvalidExternal);
        }

        let (account_store, frontier_store) = self.get_context(block)?;

        AccountBlockCheck {
            block,
            account_store: Some(account_store),
            momentum_store: None,
            frontier_store: Some(frontier_store),
            chain: Some(Arc::clone(&self.chain)),
            strict_pow,
            params: Arc::clone(&self.params),
        }
        .all()
    }

    fn verify_transaction(
        &self,
        transaction: &AccountBlockTransaction,
        contract_receive_rules: bool,
        strict_pow: bool,
    ) -> Result<(), VerifierError> {
        if transaction.block.block_type == BLOCK_TYPE_CONTRACT_SEND {
            return Err(VerifierError::AbTypeInvalidExternal);
        }

        let (account_store, frontier_store) = self.get_context(&transaction.block)?;

        AccountBlockTxCheck {
            block: &transaction.block,
            account_store: Some(account_store),
            momentum_store: None,
            frontier_store: Some(frontier_store),
            chain: Some(Arc::clone(&self.chain)),
            contract_receive_rules,
            strict_pow,
            params: Arc::clone(&self.params),
        }
        .all()
    }
}

impl AccountBlockVerifier for AccountBlockVerifierImpl {
    fn account_block(&self, block: &AccountBlock) -> Result<(), VerifierError> {
        self.verify_block(block, true)
    }

    fn account_block_in_momentum(&self, block: &AccountBlock) -> Result<(), VerifierError> {
        self.verify_block(block, false)
    }

    fn account_block_transaction(
        &self,
        transaction: &AccountBlockTransaction,
    ) -> Result<(), VerifierError> {
        self.verify_transaction(transaction, true, true)
    }

    fn account_block_transaction_in_momentum(
        &self,
        transaction: &AccountBlockTransaction,
        momentum_height: u64,
    ) -> Result<(), VerifierError> {
        self.verify_transaction(
            transaction,
            momentum_height >= self.params.community_spork_address_renewal_start_height,
            false,
        )
    }
}

struct AccountBlockCheck<'a> {
    block: &'a AccountBlock,
    account_store: Option<Arc<dyn Account>>,
    momentum_store: Option<Arc<dyn Momentum>>,
    frontier_store: Option<Arc<dyn Momentum>>,
    chain: Option<Arc<dyn Chain>>,
    strict_pow: bool,
    params: Arc<ProtocolParams>,
}

impl AccountBlockCheck<'_> {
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
            .as_ref()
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
            if self.block.amount.sign() == Sign::Minus {
                return Err(VerifierError::AbAmountNegative);
            }
            if self.block.amount.bits() > 255 {
                return Err(VerifierError::AbAmountTooBig);
            }
            if self.block.amount.sign() == Sign::Plus
                && self.block.token_standard == ZenonTokenStandard::ZERO
            {
                return Err(VerifierError::AbZtsMissing);
            }
            if !self.block.from_block_hash.is_zero() {
                return Err(VerifierError::AbFromBlockHashMustBeZero);
            }
        } else {
            if self.block.amount.sign() != Sign::NoSign {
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
            if self.strict_pow
                && self.block.difficulty > dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK
                && !bend_faults::is_fault_armed(bend_faults::PLASMA_POST_SPORK_NO_POW_CAP)
            {
                return Err(VerifierError::AbPowInvalid);
            }
            if self.block.difficulty < (1u64 << 63) && !pow::check_pow_nonce(self.block) {
                return Err(VerifierError::AbPowInvalid);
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
        if self.block.height == 1 {
            return Ok(());
        }
        if is_embedded_address(self.block.address) {
            return Ok(());
        }

        let block = self
            .account_store
            .as_ref()
            .expect("account store missing")
            .frontier()
            .map_err(internal_error)?;
        let Some(block) = block else {
            return Err(internal_error("empty frontier account-block"));
        };
        if block.identifier() != self.block.previous() {
            return Err(VerifierError::AbPreviousMissing);
        }
        Ok(())
    }

    fn momentum_acknowledged(&self) -> Result<(), VerifierError> {
        let frontier_store = self
            .frontier_store
            .as_ref()
            .expect("frontier store missing");

        if let Some(momentum_store) = &self.momentum_store {
            let momentum = momentum_store
                .get_frontier_momentum()
                .map_err(internal_error)?
                .ok_or_else(|| internal_error("momentum store has no frontier momentum"))?;
            let identifier = momentum.identifier();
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
                let Some(chain) = &self.chain else {
                    return Err(VerifierError::AbMaInvalidForAutoGenerated);
                };
                let send_block = frontier_store
                    .get_account_block_by_hash(self.block.from_block_hash)
                    .map_err(internal_error)?;
                let Some(send_block) = send_block else {
                    return Err(VerifierError::AbMaInvalidForAutoGenerated);
                };
                let recovery = embedded_refund_recovery_height_with_spork(
                    frontier_store.identifier().height,
                    canonical_cache_stores(Arc::clone(chain), Arc::clone(frontier_store)),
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

        let previous = self.block.previous();
        if previous != HashHeight::ZERO {
            let previous_block = self
                .account_store
                .as_ref()
                .expect("account store missing")
                .by_height(previous.height)
                .map_err(internal_error)?
                .ok_or_else(|| internal_error("previous account block missing"))?;
            if previous_block.momentum_acknowledged.height > self.block.momentum_acknowledged.height
            {
                return Err(VerifierError::AbMaGap);
            }
        }

        Ok(())
    }

    fn acknowledgement_recency(&self) -> Result<(), VerifierError> {
        if is_embedded_address(self.block.address) {
            return Ok(());
        }
        let cache_at: Option<CacheStoreAt> = self.chain.as_ref().map(|c| {
            let chain = Arc::clone(c);
            Arc::new(move |id: HashHeight| chain.get_cache_store(id)) as CacheStoreAt
        });
        let requirement =
            AcknowledgementRequirement::new(self.frontier_store.clone(), cache_at, &self.params)
                .map_err(internal_error)?;
        if let Some(mut req) = requirement {
            if let Err(err) = req.check(self.block) {
                if is_acknowledgement_rejection(&err) {
                    return Err(VerifierError::AbMaStale(err.to_string()));
                }
                return Err(internal_error(err));
            }
        }
        Ok(())
    }

    fn check_from_hash(&self) -> Result<(), VerifierError> {
        if self.block.is_send_block() {
            return Ok(());
        }

        let frontier_store = self
            .frontier_store
            .as_ref()
            .expect("frontier store missing");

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

        if self.block.address != send_block.to_address
            && !receiver_mismatch_tolerated(
                frontier_store.chain_identifier(),
                frontier_store.identifier().height,
                self.params.receiver_mismatch_enforcement_height,
            )
            && !bend_faults::is_fault_armed(bend_faults::NO_RECIPIENT_RULE)
        {
            return Err(VerifierError::AbFromBlockReceiverMismatch);
        }

        let status = self
            .account_store
            .as_ref()
            .expect("account store missing")
            .is_received(self.block.from_block_hash);
        if status && !bend_faults::is_fault_armed(bend_faults::NO_RECEIVED_CHECK) {
            return Err(VerifierError::AbFromBlockAlreadyReceived);
        }

        Ok(())
    }

    fn sequencer(&self) -> Result<(), VerifierError> {
        if !(is_embedded_address(self.block.address) && self.block.is_receive_block()) {
            return Ok(());
        }

        let frontier_store = self
            .frontier_store
            .as_ref()
            .expect("frontier store missing");
        let mailbox_store: &Arc<dyn Momentum> =
            self.momentum_store.as_ref().unwrap_or(frontier_store);

        let mailbox = mailbox_store.get_account_mailbox(self.block.address);
        let next_in_line = self
            .account_store
            .as_ref()
            .expect("account store missing")
            .sequencer_front(&*mailbox)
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
        if let Some(momentum_store) = &self.momentum_store {
            return momentum_store
                .is_spork_active(dp_spork)
                .map_err(internal_error);
        }
        let Some(chain) = &self.chain else {
            return Err(VerifierError::AbMaMissing);
        };
        let Some(cache_store) = chain.get_cache_store(self.block.momentum_acknowledged) else {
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
        if self.strict_pow
            && !bend_faults::is_fault_armed(bend_faults::PLASMA_POST_SPORK_NO_POW_CAP)
        {
            return Err(VerifierError::AbPowInvalid);
        }
        let active = self.is_dynamic_plasma_active_at_ma()?;
        if active && !bend_faults::is_fault_armed(bend_faults::PLASMA_POST_SPORK_NO_POW_CAP) {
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

struct AccountBlockTxCheck<'a> {
    block: &'a AccountBlock,
    account_store: Option<Arc<dyn Account>>,
    momentum_store: Option<Arc<dyn Momentum>>,
    frontier_store: Option<Arc<dyn Momentum>>,
    chain: Option<Arc<dyn Chain>>,
    contract_receive_rules: bool,
    strict_pow: bool,
    params: Arc<ProtocolParams>,
}

impl AccountBlockTxCheck<'_> {
    fn all(&self) -> Result<(), VerifierError> {
        self.hash()?;
        self.signature()?;
        self.producer()?;
        self.plasma_fields()?;
        self.descendant_blocks()?;
        Ok(())
    }

    #[inline]
    fn contract_receive_rules_active(&self) -> bool {
        self.contract_receive_rules
    }

    fn plasma_fields(&self) -> Result<(), VerifierError> {
        if !self.contract_receive_rules_active() {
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
        let verified = verify_signature(
            &self.block.public_key,
            self.block.hash.bytes(),
            &self.block.signature,
        )
        .map_err(|_| VerifierError::AbSignatureInvalid)?;
        if !verified {
            return Err(VerifierError::AbSignatureInvalid);
        }
        Ok(())
    }

    fn hash(&self) -> Result<(), VerifierError> {
        let computed = self.block.compute_hash();
        if self.block.hash.is_zero() {
            return Err(VerifierError::AbHashMissing);
        }
        if computed != self.block.hash {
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
        fn wrap_depth(mut err: VerifierError, depth: usize) -> VerifierError {
            for _ in 0..depth {
                err = descendant_verify_error(err);
            }
            err
        }

        if !is_contract_receive(self.block) && !self.block.descendant_blocks.is_empty() {
            return Err(VerifierError::AbDescendantMustBeZero);
        }

        // Explicit heap stack avoids stack overflow on adversarially nested ContractReceive blocks
        // while preserving exact pre-order DFS verification and error wrapping depth.
        let mut stack: Vec<(&AccountBlock, usize, usize)> = Vec::new();
        if !self.block.descendant_blocks.is_empty() {
            stack.push((self.block, 0, 0));
        }

        while let Some((parent, depth, next_idx)) = stack.last_mut() {
            let parent = *parent;
            let depth = *depth;
            if *next_idx >= parent.descendant_blocks.len() {
                stack.pop();
                continue;
            }
            let d_block = &parent.descendant_blocks[*next_idx];
            *next_idx += 1;
            let child_depth = depth + 1;

            if d_block.momentum_acknowledged != parent.momentum_acknowledged {
                return Err(wrap_depth(VerifierError::AbMaMustBeTheSame, child_depth));
            }
            AccountBlockCheck {
                block: d_block,
                account_store: self.account_store.clone(),
                momentum_store: self.momentum_store.clone(),
                frontier_store: self.frontier_store.clone(),
                chain: self.chain.clone(),
                strict_pow: self.strict_pow,
                params: Arc::clone(&self.params),
            }
            .all()
            .map_err(|e| wrap_depth(e, child_depth))?;

            if !self.contract_receive_rules_active() {
                continue;
            }

            let child = AccountBlockTxCheck {
                block: d_block,
                account_store: self.account_store.clone(),
                momentum_store: self.momentum_store.clone(),
                frontier_store: self.frontier_store.clone(),
                chain: self.chain.clone(),
                contract_receive_rules: self.contract_receive_rules,
                strict_pow: self.strict_pow,
                params: Arc::clone(&self.params),
            };
            child.hash().map_err(|e| wrap_depth(e, child_depth))?;
            child.signature().map_err(|e| wrap_depth(e, child_depth))?;
            child.producer().map_err(|e| wrap_depth(e, child_depth))?;

            if !d_block.changes_hash.is_zero()
                || d_block.base_plasma != 0
                || d_block.total_plasma != 0
            {
                return Err(wrap_depth(
                    VerifierError::Other(
                        "descendant carries a non-canonical changes-hash or plasma field".into(),
                    ),
                    child_depth,
                ));
            }

            if !is_contract_receive(d_block) && !d_block.descendant_blocks.is_empty() {
                return Err(wrap_depth(
                    VerifierError::AbDescendantMustBeZero,
                    child_depth,
                ));
            }
            if !d_block.descendant_blocks.is_empty() {
                stack.push((d_block, child_depth, 0));
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::SystemTime;

    use num_bigint::BigInt;
    use zenon_abi::definition::{PillarInfo, PlasmaVariables, Spork, TokenInfo};
    use zenon_chain::account_pool::UncommittedSnapshot;
    use zenon_chain::momentum_pool::RemovedMomentum;
    use zenon_chain::store::{Account, AccountMailbox, Cache, Genesis, Momentum};
    use zenon_chain::{
        AccountPool, Chain, ChainCache, ChainError, InsertGuard, MomentumEventListener,
        MomentumEventManager, MomentumPool,
    };
    use zenon_common::db::{Db, Patch};
    use zenon_common::types::{
        AccountHeader, Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail,
        ZenonTokenStandard, DYNAMIC_PLASMA_SPORK, PLASMA_CONTRACT, STAKE_CONTRACT,
    };
    use zenon_nom::{
        AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum as NomMomentum,
        MomentumTransaction, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_USER_RECEIVE,
        BLOCK_TYPE_USER_SEND,
    };

    use super::*;

    struct StubMailbox {
        addr: Address,
    }

    impl AccountMailbox for StubMailbox {
        fn address(&self) -> Address {
            self.addr
        }
        fn snapshot(&self) -> Arc<dyn AccountMailbox> {
            Arc::new(StubMailbox { addr: self.addr })
        }
        fn mark_as_unreceived(&self, _: Hash) -> Result<(), ChainError> {
            unreachable!()
        }
        fn mark_as_received(&self, _: Hash) -> Result<(), ChainError> {
            unreachable!()
        }
        fn mark_block_that_receives(&self, _: Hash, _: AccountHeader) -> Result<(), ChainError> {
            unreachable!()
        }
        fn get_block_which_receives(&self, _: Hash) -> Result<Option<AccountHeader>, ChainError> {
            unreachable!()
        }
        fn get_unreceived_account_block_hashes(&self, _: u64) -> Result<Vec<Hash>, ChainError> {
            unreachable!()
        }
        fn for_each_unreceived_account_block_hash(
            &self,
            _: &mut dyn FnMut(Hash) -> Result<bool, ChainError>,
        ) -> Result<(), ChainError> {
            unreachable!()
        }
        fn sequencer_push_back(&self, _: AccountHeader) {
            unreachable!()
        }
        fn sequencer_size(&self) -> Result<u64, ChainError> {
            unreachable!()
        }
        fn sequencer_by_height(&self, _: u64) -> Result<Option<AccountHeader>, ChainError> {
            unreachable!()
        }
    }

    #[derive(Default)]
    struct StubAccountStore {
        frontier: Option<AccountBlock>,
        seq_next: Option<AccountHeader>,
        received: std::collections::HashSet<Hash>,
    }

    impl Account for StubAccountStore {
        fn identifier(&self) -> HashHeight {
            self.frontier
                .as_ref()
                .map(|b| b.identifier())
                .unwrap_or(HashHeight::ZERO)
        }
        fn address(&self) -> Address {
            Address::ZERO
        }
        fn storage(&self) -> Arc<dyn Db> {
            zenon_common::db::new_mem_db()
        }
        fn frontier(&self) -> Result<Option<AccountBlock>, ChainError> {
            Ok(self.frontier.clone())
        }
        fn by_hash(&self, _: Hash) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn by_height(&self, _: u64) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn more_by_height(&self, _: u64, _: u64) -> Result<Vec<AccountBlock>, ChainError> {
            Ok(Vec::new())
        }
        fn get_balance(&self, _: ZenonTokenStandard) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn set_balance(&self, _: ZenonTokenStandard, _: &BigInt) -> Result<(), ChainError> {
            Ok(())
        }
        fn get_balance_map(&self) -> Result<HashMap<ZenonTokenStandard, BigInt>, ChainError> {
            Ok(HashMap::new())
        }
        fn get_chain_plasma(&self) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn add_chain_plasma(&self, _: u64) -> Result<(), ChainError> {
            Ok(())
        }
        fn mark_as_received(&self, _: Hash) -> Result<(), ChainError> {
            Ok(())
        }
        fn is_received(&self, hash: Hash) -> bool {
            self.received.contains(&hash)
        }
        fn sequencer_front(
            &self,
            _: &dyn AccountMailbox,
        ) -> Result<Option<AccountHeader>, ChainError> {
            Ok(self.seq_next)
        }
        fn sequencer_pop_front(&self) {}
        fn apply(&self, _: &Patch) -> Result<(), ChainError> {
            Ok(())
        }
        fn snapshot(&self) -> Arc<dyn Account> {
            Arc::new(StubAccountStore {
                frontier: self.frontier.clone(),
                seq_next: self.seq_next,
                received: self.received.clone(),
            })
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
    }

    struct StubCache {
        dp_active: bool,
        err: Option<String>,
    }

    impl Cache for StubCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_chain_plasma(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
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
        fn apply_momentum(&self, _: &DetailedMomentum, _: &Patch) -> Result<(), ChainError> {
            Ok(())
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
    }

    #[derive(Default)]
    struct StubMomentumStore {
        chain_id: u64,
        frontier: Option<NomMomentum>,
        dp_active: bool,
        spork_err: Option<String>,
        confirm_heights: HashMap<Hash, u64>,
        blocks: HashMap<Hash, AccountBlock>,
    }

    impl Genesis for StubMomentumStore {
        fn chain_identifier(&self) -> u64 {
            self.chain_id
        }
        fn is_genesis_momentum(&self, _: Hash) -> bool {
            false
        }
        fn get_genesis_momentum(&self) -> NomMomentum {
            NomMomentum::default()
        }
        fn get_genesis_transaction(&self) -> MomentumTransaction {
            MomentumTransaction::new(NomMomentum::default(), Patch::new())
        }
        fn get_spork_address(&self) -> Option<Address> {
            None
        }
    }

    impl Momentum for StubMomentumStore {
        fn identifier(&self) -> HashHeight {
            self.frontier
                .as_ref()
                .map(|m| m.identifier())
                .unwrap_or(HashHeight::ZERO)
        }
        fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
            Ok(self.frontier.clone())
        }
        fn get_momentum_by_hash(&self, _: Hash) -> Result<Option<NomMomentum>, ChainError> {
            Ok(None)
        }
        fn get_momentum_by_height(&self, height: u64) -> Result<Option<NomMomentum>, ChainError> {
            if let Some(ref f) = self.frontier {
                if f.height == height {
                    return Ok(Some(f.clone()));
                }
            }
            Ok(None)
        }
        fn get_account_block(&self, _: AccountHeader) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_frontier_account_block(
            &self,
            _: Address,
        ) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_block_by_hash(
            &self,
            hash: Hash,
        ) -> Result<Option<AccountBlock>, ChainError> {
            Ok(self.blocks.get(&hash).cloned())
        }
        fn get_account_block_by_height(
            &self,
            _: Address,
            _: u64,
        ) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_blocks_by_height(
            &self,
            _: Address,
            _: u64,
            _: u64,
        ) -> Result<Vec<AccountBlock>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentums_by_hash(
            &self,
            _: Hash,
            _: bool,
            _: u64,
        ) -> Result<Vec<NomMomentum>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentums_by_height(
            &self,
            _: u64,
            _: bool,
            _: u64,
        ) -> Result<Vec<NomMomentum>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentum_before_time(
            &self,
            _: SystemTime,
        ) -> Result<Option<NomMomentum>, ChainError> {
            Ok(None)
        }
        fn prefetch_momentum(&self, _: &NomMomentum) -> Result<DetailedMomentum, ChainError> {
            unreachable!()
        }
        fn get_block_which_receives(&self, _: Hash) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_block_confirmation_height(&self, hash: Hash) -> Result<u64, ChainError> {
            Ok(*self.confirm_heights.get(&hash).unwrap_or(&0))
        }
        fn get_all_defined_sporks(&self) -> Result<Vec<Spork>, ChainError> {
            Ok(Vec::new())
        }
        fn get_active_pillars(&self) -> Result<Vec<PillarInfo>, ChainError> {
            Ok(Vec::new())
        }
        fn is_spork_active(&self, spork: &ImplementedSpork) -> Result<bool, ChainError> {
            if let Some(ref msg) = self.spork_err {
                return Err(ChainError::Other(msg.clone()));
            }
            if spork.spork_id == DYNAMIC_PLASMA_SPORK.spork_id {
                return Ok(self.dp_active);
            }
            Ok(false)
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_plasma_variables(&self) -> Result<PlasmaVariables, ChainError> {
            Ok(PlasmaVariables::default())
        }
        fn get_token_info_by_ts(&self, _: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
            unreachable!()
        }
        fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
            Ok(Vec::new())
        }
        fn get_account_store(&self, _: Address) -> Arc<dyn Account> {
            Arc::new(StubAccountStore::default())
        }
        fn get_account_db(&self, _: Address) -> Arc<dyn Db> {
            unreachable!()
        }
        fn get_account_mailbox(&self, addr: Address) -> Arc<dyn AccountMailbox> {
            Arc::new(StubMailbox { addr })
        }
        fn snapshot(&self) -> Arc<dyn Momentum> {
            unreachable!()
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
        fn add_account_block_transaction(
            &self,
            _: AccountHeader,
            _: Option<&Patch>,
        ) -> Result<(), ChainError> {
            Ok(())
        }
    }

    struct StubChain {
        frontier_store: Option<Arc<dyn Momentum>>,
        account_store: Option<Arc<dyn Account>>,
        cache_store: Option<Arc<dyn Cache>>,
    }

    impl Genesis for StubChain {
        fn chain_identifier(&self) -> u64 {
            1
        }
        fn is_genesis_momentum(&self, _: Hash) -> bool {
            false
        }
        fn get_genesis_momentum(&self) -> NomMomentum {
            NomMomentum::default()
        }
        fn get_genesis_transaction(&self) -> MomentumTransaction {
            MomentumTransaction::new(NomMomentum::default(), Patch::new())
        }
        fn get_spork_address(&self) -> Option<Address> {
            None
        }
    }

    impl AccountPool for StubChain {
        fn add_account_block_transaction(
            &self,
            _: &InsertGuard<'_>,
            _: AccountBlockTransaction,
        ) -> Result<(), ChainError> {
            Ok(())
        }
        fn force_add_account_block_transaction(
            &self,
            _: &InsertGuard<'_>,
            _: AccountBlockTransaction,
        ) -> Result<(), ChainError> {
            Ok(())
        }
        fn get_patch(&self, _: Address, _: HashHeight) -> Option<Patch> {
            None
        }
        fn get_account_store(&self, _: Address, _: HashHeight) -> Option<Arc<dyn Account>> {
            self.account_store.clone()
        }
        fn get_frontier_account_store(&self, _: Address) -> Arc<dyn Account> {
            self.account_store.clone().unwrap()
        }
        fn get_new_momentum_content(&self) -> Vec<AccountBlock> {
            Vec::new()
        }
        fn get_all_uncommitted_account_blocks(&self) -> Vec<AccountBlock> {
            Vec::new()
        }
        fn get_uncommitted_account_blocks_by_address(&self, _: Address) -> Vec<AccountBlock> {
            Vec::new()
        }
        fn snapshot_uncommitted(&self, _: &InsertGuard<'_>, _: &[Address]) -> UncommittedSnapshot {
            unreachable!()
        }
        fn restore_uncommitted(
            &self,
            _: &InsertGuard<'_>,
            _: Option<UncommittedSnapshot>,
        ) -> Result<(), ChainError> {
            Ok(())
        }
    }

    impl MomentumPool for StubChain {
        fn capture_branch_above(
            &self,
            _: &InsertGuard<'_>,
            _: HashHeight,
        ) -> Result<Vec<RemovedMomentum>, ChainError> {
            Ok(Vec::new())
        }
        fn add_momentum_transaction(
            &self,
            _: &InsertGuard<'_>,
            _: MomentumTransaction,
        ) -> Result<(), ChainError> {
            Ok(())
        }
        fn rollback_to(&self, _: &InsertGuard<'_>, _: HashHeight) -> Result<(), ChainError> {
            Ok(())
        }
        fn get_frontier_momentum_store(&self) -> Option<Arc<dyn Momentum>> {
            self.frontier_store.clone()
        }
        fn get_momentum_store(&self, _: HashHeight) -> Option<Arc<dyn Momentum>> {
            self.frontier_store.clone()
        }
    }

    impl MomentumEventManager for StubChain {
        fn register(&self, _: Arc<dyn MomentumEventListener>) {}
        fn unregister(&self, _: &Arc<dyn MomentumEventListener>) {}
    }

    impl ChainCache for StubChain {
        fn update_cache(
            &self,
            _: &InsertGuard<'_>,
            _: &DetailedMomentum,
            _: Option<&Patch>,
        ) -> Result<(), ChainError> {
            Ok(())
        }
        fn rollback_cache_to(&self, _: &InsertGuard<'_>, _: HashHeight) -> Result<(), ChainError> {
            Ok(())
        }
        fn get_cache_store(&self, _: HashHeight) -> Option<Arc<dyn Cache>> {
            self.cache_store.clone()
        }
        fn get_frontier_cache_store(&self) -> Option<Arc<dyn Cache>> {
            self.cache_store.clone()
        }
    }

    impl Chain for StubChain {
        fn init(&self) -> Result<(), ChainError> {
            Ok(())
        }
        fn start(&self) -> Result<(), ChainError> {
            Ok(())
        }
        fn stop(&self) -> Result<(), ChainError> {
            Ok(())
        }
        fn acquire_insert(&self, _: &str) -> InsertGuard<'_> {
            unreachable!()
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
            amount: BigInt::ZERO,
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
        let params = Arc::new(ProtocolParams::default());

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
        let abv = AccountBlockCheck {
            block: &block_with_data,
            account_store: None,
            momentum_store: Some(Arc::new(StubMomentumStore {
                dp_active: true,
                ..Default::default()
            })),
            frontier_store: Some(Arc::new(StubMomentumStore {
                dp_active: true,
                ..Default::default()
            })),
            chain: None,
            strict_pow: true,
            params: Arc::clone(&params),
        };
        assert_eq!(abv.receive_data(), Err(VerifierError::AbDataMustBeEmpty));

        // DP not enforced -> allow
        let abv_pre = AccountBlockCheck {
            block: &block_with_data,
            account_store: None,
            momentum_store: Some(Arc::new(StubMomentumStore {
                dp_active: false,
                ..Default::default()
            })),
            frontier_store: Some(Arc::new(StubMomentumStore {
                dp_active: false,
                ..Default::default()
            })),
            chain: None,
            strict_pow: true,
            params: Arc::clone(&params),
        };
        assert_eq!(abv_pre.receive_data(), Ok(()));

        // Empty data always allowed
        let empty_block = AccountBlock {
            data: Vec::new(),
            ..block_with_data.clone()
        };
        let abv_empty = AccountBlockCheck {
            block: &empty_block,
            account_store: None,
            momentum_store: Some(Arc::new(StubMomentumStore {
                dp_active: true,
                ..Default::default()
            })),
            frontier_store: None,
            chain: None,
            strict_pow: true,
            params: Arc::clone(&params),
        };
        assert_eq!(abv_empty.receive_data(), Ok(()));

        // Embedded receive skips check
        let emb_block = AccountBlock {
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: PLASMA_CONTRACT,
            ..block_with_data.clone()
        };
        let abv_emb = AccountBlockCheck {
            block: &emb_block,
            account_store: None,
            momentum_store: Some(Arc::new(StubMomentumStore {
                dp_active: true,
                ..Default::default()
            })),
            frontier_store: None,
            chain: None,
            strict_pow: true,
            params: Arc::clone(&params),
        };
        assert_eq!(abv_emb.receive_data(), Ok(()));

        // Send block skips check
        let send_block = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            ..block_with_data.clone()
        };
        let abv_send = AccountBlockCheck {
            block: &send_block,
            account_store: None,
            momentum_store: Some(Arc::new(StubMomentumStore {
                dp_active: true,
                ..Default::default()
            })),
            frontier_store: None,
            chain: None,
            strict_pow: true,
            params: Arc::clone(&params),
        };
        assert_eq!(abv_send.receive_data(), Ok(()));

        // Nil momentumStore & nil chain -> ErrABMAMissing
        let abv_nil_chain = AccountBlockCheck {
            block: &block_with_data,
            account_store: None,
            momentum_store: None,
            frontier_store: Some(Arc::new(StubMomentumStore {
                dp_active: true,
                ..Default::default()
            })),
            chain: None,
            strict_pow: true,
            params,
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
        let header = send.header();
        let mut confirm_heights = HashMap::new();
        confirm_heights.insert(send.hash, 11);
        let mut blocks = HashMap::new();
        blocks.insert(send.hash, send.clone());

        let frontier: Arc<dyn Momentum> = Arc::new(StubMomentumStore {
            confirm_heights,
            blocks,
            ..Default::default()
        });
        let account: Arc<dyn Account> = Arc::new(StubAccountStore {
            frontier: None,
            seq_next: Some(header),
            ..Default::default()
        });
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
            account_store: Some(Arc::clone(&account)),
            momentum_store: None,
            frontier_store: Some(Arc::clone(&frontier)),
            chain: None,
            strict_pow: true,
            params: Arc::new(ProtocolParams::default()),
        };
        assert_eq!(abv.sequencer(), Err(VerifierError::AbSequencerNothing));

        block.momentum_acknowledged.height = 11;
        let abv2 = AccountBlockCheck {
            block: &block,
            account_store: Some(account),
            momentum_store: None,
            frontier_store: Some(frontier),
            chain: None,
            strict_pow: true,
            params: Arc::new(ProtocolParams::default()),
        };
        assert_eq!(abv2.sequencer(), Ok(()));
    }

    #[test]
    fn strict_pow_rejects_high_difficulty_pre_dp() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let ma = NomMomentum {
            hash: Hash::new(b"m1"),
            height: 1,
            ..Default::default()
        };
        let chain: Arc<dyn Chain> = Arc::new(StubChain {
            frontier_store: Some(Arc::new(StubMomentumStore {
                chain_id: 1,
                frontier: Some(ma.clone()),
                ..Default::default()
            })),
            account_store: Some(Arc::new(StubAccountStore::default())),
            cache_store: Some(Arc::new(StubCache {
                dp_active: false,
                err: None,
            })),
        });
        let v = new_account_block_verifier(Arc::clone(&chain), None);

        for diff in [1u64 << 63, u64::MAX - 1, u64::MAX] {
            let mut block = new_pow_test_block(addr, ma.identifier(), diff);
            find_nonce_for(&mut block, pow::check_pow_nonce_legacy);
            assert_eq!(v.account_block(&block), Err(VerifierError::AbPowInvalid));
        }

        let over = new_pow_test_block(
            addr,
            ma.identifier(),
            dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK + 1,
        );
        let abv_over = AccountBlockCheck {
            block: &over,
            account_store: None,
            momentum_store: None,
            frontier_store: chain.get_frontier_momentum_store(),
            chain: Some(Arc::clone(&chain)),
            strict_pow: true,
            params: Arc::new(ProtocolParams::default()),
        };
        assert_eq!(abv_over.pow_spork_rules(), Err(VerifierError::AbPowInvalid));

        let at_cap =
            new_pow_test_block(addr, ma.identifier(), dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK);
        let abv_cap = AccountBlockCheck {
            block: &at_cap,
            account_store: None,
            momentum_store: None,
            frontier_store: chain.get_frontier_momentum_store(),
            chain: Some(chain),
            strict_pow: true,
            params: Arc::new(ProtocolParams::default()),
        };
        assert_eq!(abv_cap.pow_spork_rules(), Ok(()));
    }

    #[test]
    fn in_momentum_pre_dp_legacy_compatibility() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let ma = NomMomentum {
            hash: Hash::new(b"m1"),
            height: 1,
            ..Default::default()
        };
        let chain: Arc<dyn Chain> = Arc::new(StubChain {
            frontier_store: Some(Arc::new(StubMomentumStore {
                chain_id: 1,
                frontier: Some(ma.clone()),
                ..Default::default()
            })),
            account_store: Some(Arc::new(StubAccountStore::default())),
            cache_store: Some(Arc::new(StubCache {
                dp_active: false,
                err: None,
            })),
        });
        let v = new_account_block_verifier(Arc::clone(&chain), None);

        for diff in [1u64 << 63, u64::MAX - 1, u64::MAX] {
            let mut block = new_pow_test_block(addr, ma.identifier(), diff);
            find_nonce_for(&mut block, pow::check_pow_nonce_legacy);
            assert_eq!(v.account_block_in_momentum(&block), Ok(()));
        }

        let mut invalid_legacy = new_pow_test_block(addr, ma.identifier(), u64::MAX - 1);
        find_nonce_for(&mut invalid_legacy, |b| !pow::check_pow_nonce_legacy(b));
        assert_eq!(
            v.account_block_in_momentum(&invalid_legacy),
            Err(VerifierError::AbPowInvalid)
        );

        let between = new_pow_test_block(
            addr,
            ma.identifier(),
            dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK + 1,
        );
        let abv_between = AccountBlockCheck {
            block: &between,
            account_store: None,
            momentum_store: None,
            frontier_store: chain.get_frontier_momentum_store(),
            chain: Some(chain),
            strict_pow: false,
            params: Arc::new(ProtocolParams::default()),
        };
        assert_eq!(abv_between.pow_spork_rules(), Ok(()));
    }

    #[test]
    fn in_momentum_post_dp_enforces_cap() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let ma = NomMomentum {
            hash: Hash::new(b"m1"),
            height: 1,
            ..Default::default()
        };
        let chain: Arc<dyn Chain> = Arc::new(StubChain {
            frontier_store: Some(Arc::new(StubMomentumStore {
                chain_id: 1,
                frontier: Some(ma.clone()),
                ..Default::default()
            })),
            account_store: Some(Arc::new(StubAccountStore::default())),
            cache_store: Some(Arc::new(StubCache {
                dp_active: true,
                err: None,
            })),
        });
        let v = new_account_block_verifier(Arc::clone(&chain), None);

        for diff in [1u64 << 63, u64::MAX - 1, u64::MAX] {
            let mut block = new_pow_test_block(addr, ma.identifier(), diff);
            find_nonce_for(&mut block, pow::check_pow_nonce_legacy);
            assert_eq!(
                v.account_block_in_momentum(&block),
                Err(VerifierError::AbPowInvalid)
            );
        }

        let over = new_pow_test_block(
            addr,
            ma.identifier(),
            dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK + 1,
        );
        let abv_over = AccountBlockCheck {
            block: &over,
            account_store: None,
            momentum_store: None,
            frontier_store: chain.get_frontier_momentum_store(),
            chain: Some(Arc::clone(&chain)),
            strict_pow: false,
            params: Arc::new(ProtocolParams::default()),
        };
        assert_eq!(abv_over.pow_spork_rules(), Err(VerifierError::AbPowInvalid));

        let at_cap =
            new_pow_test_block(addr, ma.identifier(), dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK);
        let abv_cap = AccountBlockCheck {
            block: &at_cap,
            account_store: None,
            momentum_store: None,
            frontier_store: chain.get_frontier_momentum_store(),
            chain: Some(Arc::clone(&chain)),
            strict_pow: false,
            params: Arc::new(ProtocolParams::default()),
        };
        assert_eq!(abv_cap.pow_spork_rules(), Ok(()));

        let mut valid = new_pow_test_block(addr, ma.identifier(), 1_500);
        find_nonce_for(&mut valid, pow::check_pow_nonce);
        assert_eq!(v.account_block_in_momentum(&valid), Ok(()));
    }

    #[test]
    fn pow_spork_rules_unreadable_cache_returns_internal_error() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let ma = NomMomentum {
            hash: Hash::new(b"m1"),
            height: 1,
            ..Default::default()
        };

        let caches: Vec<Option<Arc<dyn Cache>>> = vec![
            Some(Arc::new(StubCache {
                dp_active: false,
                err: Some("leveldb: corrupted".into()),
            })),
            None,
        ];
        for cache in caches {
            let chain: Arc<dyn Chain> = Arc::new(StubChain {
                frontier_store: Some(Arc::new(StubMomentumStore {
                    chain_id: 1,
                    frontier: Some(ma.clone()),
                    ..Default::default()
                })),
                account_store: Some(Arc::new(StubAccountStore::default())),
                cache_store: cache,
            });
            let v = new_account_block_verifier(chain, None);
            let mut block = new_pow_test_block(addr, ma.identifier(), u64::MAX);
            find_nonce_for(&mut block, pow::check_pow_nonce_legacy);

            let err = v.account_block_in_momentum(&block).unwrap_err();
            assert!(err.is_internal(), "expected internal error, got {err}");
            assert!(!err.is_validation_error());
        }

        let block = new_pow_test_block(addr, ma.identifier(), u64::MAX);
        let abv = AccountBlockCheck {
            block: &block,
            account_store: None,
            momentum_store: Some(Arc::new(StubMomentumStore {
                spork_err: Some("leveldb: corrupted".into()),
                ..Default::default()
            })),
            frontier_store: None,
            chain: None,
            strict_pow: false,
            params: Arc::new(ProtocolParams::default()),
        };
        let err = abv.pow_spork_rules().unwrap_err();
        assert!(err.is_internal());
        assert!(!err.is_validation_error());
    }

    #[test]
    fn pow_nil_chain_and_verdict_ordering_preserved() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let ma = HashHeight {
            hash: Hash::new(b"missing-ma"),
            height: 99,
        };
        let params = Arc::new(ProtocolParams::default());

        let mut block = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address: addr,
            to_address: addr,
            amount: BigInt::ZERO,
            height: 2,
            previous_hash: Hash::new(b"missing-prev"),
            momentum_acknowledged: ma,
            difficulty: 1_500,
            ..Default::default()
        };
        find_nonce_for(&mut block, |b| !pow::check_pow_nonce(b));

        let abv = AccountBlockCheck {
            block: &block,
            account_store: Some(Arc::new(StubAccountStore {
                frontier: Some(AccountBlock {
                    height: 1,
                    hash: Hash::new(b"other"),
                    ..Default::default()
                }),
                seq_next: None,
                ..Default::default()
            })),
            momentum_store: None,
            frontier_store: Some(Arc::new(StubMomentumStore {
                chain_id: 1,
                frontier: None,
                ..Default::default()
            })),
            chain: None,
            strict_pow: false,
            params: Arc::clone(&params),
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
        let abv_emb = AccountBlockCheck {
            block: &emb_block,
            account_store: None,
            momentum_store: None,
            frontier_store: Some(Arc::new(StubMomentumStore {
                chain_id: 1,
                frontier: None,
                ..Default::default()
            })),
            chain: None,
            strict_pow: false,
            params: Arc::clone(&params),
        };
        assert_eq!(abv_emb.all(), Err(VerifierError::AbPowInvalid));

        // Fast path <= MaxDifficulty with nil chain succeeds.
        let fast = new_pow_test_block(addr, ma, dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK);
        let abv_fast = AccountBlockCheck {
            block: &fast,
            account_store: None,
            momentum_store: None,
            frontier_store: None,
            chain: None,
            strict_pow: false,
            params: Arc::clone(&params),
        };
        assert_eq!(abv_fast.pow_spork_rules(), Ok(()));

        // High difficulty with nil chain and strict_pow == false -> AbMaMissing.
        let high = new_pow_test_block(addr, ma, u64::MAX);
        let abv_nil = AccountBlockCheck {
            block: &high,
            account_store: None,
            momentum_store: None,
            frontier_store: None,
            chain: None,
            strict_pow: false,
            params: Arc::clone(&params),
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
                account_store: Some(Arc::new(StubAccountStore {
                    frontier: Some(AccountBlock {
                        height: 1,
                        hash: Hash::new(b"other"),
                        ..Default::default()
                    }),
                    seq_next: None,
                    ..Default::default()
                })),
                momentum_store: None,
                frontier_store: Some(Arc::new(StubMomentumStore {
                    chain_id: 1,
                    frontier: None,
                    ..Default::default()
                })),
                chain: None,
                strict_pow: true,
                params: Arc::clone(&params),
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
            account_store: Some(Arc::new(StubAccountStore {
                frontier: Some(AccountBlock {
                    height: 1,
                    hash: Hash::new(b"other"),
                    ..Default::default()
                }),
                seq_next: None,
                ..Default::default()
            })),
            momentum_store: None,
            frontier_store: Some(Arc::new(StubMomentumStore {
                chain_id: 1,
                frontier: None,
                ..Default::default()
            })),
            chain: None,
            strict_pow: false,
            params,
        };
        assert_eq!(abv_in_mom.all(), Err(VerifierError::AbPreviousMissing));
    }

    #[cfg(feature = "bend-faults")]
    #[test]
    fn bend_fault_no_received_check_bypasses_duplicate_receive() {
        let sender = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let receiver = Address::parse("z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f").unwrap();
        let ma = NomMomentum {
            hash: Hash::new(b"m10"),
            height: 10,
            ..Default::default()
        };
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

        let mut blocks = HashMap::new();
        blocks.insert(send.hash, send.clone());
        let mut confirm_heights = HashMap::new();
        confirm_heights.insert(send.hash, 5);
        let mut received = std::collections::HashSet::new();
        received.insert(send.hash);

        let chain: Arc<dyn Chain> = Arc::new(StubChain {
            frontier_store: Some(Arc::new(StubMomentumStore {
                chain_id: 100,
                frontier: Some(ma.clone()),
                blocks,
                confirm_heights,
                ..Default::default()
            })),
            account_store: Some(Arc::new(StubAccountStore {
                received,
                ..Default::default()
            })),
            cache_store: None,
        });
        let v = new_account_block_verifier(chain, None);
        let recv = AccountBlock {
            version: 1,
            chain_identifier: 100,
            block_type: BLOCK_TYPE_USER_RECEIVE,
            address: receiver,
            height: 1,
            from_block_hash: send.hash,
            momentum_acknowledged: ma.identifier(),
            ..Default::default()
        };

        // Baseline unarmed: duplicate receive MUST be rejected and record no fault.
        bend_faults::with_test_fault(None, || {
            assert_eq!(
                v.account_block(&recv),
                Err(VerifierError::AbFromBlockAlreadyReceived)
            );
            assert!(bend_faults::take_armed_faults().is_empty());
        });

        // Fault armed: `no-received-check` bypasses rejection and records activation.
        bend_faults::with_test_fault(Some(bend_faults::NO_RECEIVED_CHECK), || {
            assert_eq!(v.account_block(&recv), Ok(()));
            assert_eq!(
                bend_faults::take_armed_faults(),
                vec![bend_faults::NO_RECEIVED_CHECK]
            );
        });
    }

    #[cfg(feature = "bend-faults")]
    #[test]
    fn bend_fault_no_recipient_rule_bypasses_receiver_mismatch() {
        let sender = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let intended = Address::parse("z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f").unwrap();
        let wrong_receiver = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();

        for (chain_id, frontier_height) in [
            (100u64, 10u64),
            (
                MAINNET_CHAIN_IDENTIFIER,
                RECEIVER_MISMATCH_ENFORCEMENT_HEIGHT,
            ),
        ] {
            let ma = NomMomentum {
                hash: Hash::new(b"ma-recipient"),
                height: frontier_height,
                ..Default::default()
            };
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
            let mut blocks = HashMap::new();
            blocks.insert(send.hash, send.clone());
            let mut confirm_heights = HashMap::new();
            confirm_heights.insert(send.hash, 5);

            let chain: Arc<dyn Chain> = Arc::new(StubChain {
                frontier_store: Some(Arc::new(StubMomentumStore {
                    chain_id,
                    frontier: Some(ma.clone()),
                    blocks,
                    confirm_heights,
                    ..Default::default()
                })),
                account_store: Some(Arc::new(StubAccountStore::default())),
                cache_store: None,
            });
            let v = new_account_block_verifier(chain, None);
            let recv = AccountBlock {
                version: 1,
                chain_identifier: chain_id,
                block_type: BLOCK_TYPE_USER_RECEIVE,
                address: wrong_receiver,
                height: 1,
                from_block_hash: send.hash,
                momentum_acknowledged: ma.identifier(),
                ..Default::default()
            };

            // Baseline unarmed: mismatched recipient MUST be rejected and record no fault.
            bend_faults::with_test_fault(None, || {
                assert_eq!(
                    v.account_block(&recv),
                    Err(VerifierError::AbFromBlockReceiverMismatch)
                );
                assert!(bend_faults::take_armed_faults().is_empty());
            });

            // Fault armed: `no-recipient-rule` bypasses rejection and records activation.
            bend_faults::with_test_fault(Some(bend_faults::NO_RECIPIENT_RULE), || {
                assert_eq!(v.account_block(&recv), Ok(()));
                assert_eq!(
                    bend_faults::take_armed_faults(),
                    vec![bend_faults::NO_RECIPIENT_RULE]
                );
            });
        }
    }
}
