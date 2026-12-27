//! Momentum and momentum-transaction verification (`verifier/momentum.go`).
//!
//! 1:1 port of Go `verifier/momentum.go`, `verifier/momentum_test.go`,
//! `verifier/momentum_content_bound_test.go`, and `verifier/momentum_dp_verdicts_test.go`,
//! including concrete [`SealVerifier`] static seal delegation,
//! zero-allocation `proto_encoded_len()` byte-bound checking, and optional Stage-2
//! [`PreverifiedMomentum`] consultation.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::SystemTime;

use zenon_abi::constants::ACCOUNT_BLOCK_BASE_PLASMA;
use zenon_abi::definition::PlasmaVariables;
use zenon_chain::momentum::MomentumStore;
use zenon_chain::store::Genesis;
use zenon_chain::{CacheStoreAt, Chain};
use zenon_common::crypto::ed25519_verify;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::KvRead;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{is_embedded_address, Address, BasePlasma, HashHeight};
use zenon_common::zinfo;
use zenon_consensus::seal_verifier::{SealError, SealVerifier};
use zenon_consensus::Consensus;
use zenon_nom::{
    AccountBlock, DetailedMomentum, Momentum as NomMomentum, MomentumContent, MomentumTransaction,
    BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
};
use zenon_pow::dp;
use zenon_store::Patch;

use super::account_block::{acknowledgement_recency, descendants_head, own_previous};
use super::errors::{
    descendant_verify_error, internal_error, uncommitted_body_error, VerifierError,
};
use super::PreverifiedMomentum;

/// Cumulative protobuf-serialized size limit for all account blocks in a momentum's content
/// (`verifier.MaxMomentumContentBytes = 8 MiB`).
pub const MAX_MOMENTUM_CONTENT_BYTES: usize = 8 * 1024 * 1024;

const ED25519_PUBLIC_KEY_LEN: usize = 32;
const ED25519_SIGNATURE_LEN: usize = 64;

/// Recomputes an account block's canonical base plasma against chain state
/// (`verifier.CanonicalBasePlasmaFunc`).
pub type CanonicalBasePlasmaFunc =
    Arc<dyn Fn(Option<&Chain>, &AccountBlock) -> Result<u64, VerifierError> + Send + Sync>;

/// Momentum verifier interface (`verifier.MomentumVerifier`).
pub trait MomentumVerifier: Send + Sync {
    /// Checks momentum fields, dynamic-plasma pricing, content consistency, and acknowledgement
    /// recency. Rejects height-1 genesis momentums.
    fn momentum(&self, detailed: &DetailedMomentum) -> Result<(), VerifierError>;

    /// Validates `changes_hash`, `hash`, Ed25519 signature, and elected consensus producer.
    fn momentum_transaction(&self, transaction: &MomentumTransaction) -> Result<(), VerifierError>;

    /// Validates `transaction` while optionally consulting Stage-2 [`PreverifiedMomentum`]
    /// static hash/signature bits at the exact Go sentinel check sites.
    fn momentum_transaction_with_preverified(
        &self,
        transaction: &MomentumTransaction,
        _preverified: Option<&PreverifiedMomentum>,
    ) -> Result<(), VerifierError> {
        self.momentum_transaction(transaction)
    }
}

/// Concrete [`MomentumVerifier`] implementation (`verifier.momentumVerifier`).
pub struct MomentumVerifierImpl {
    chain: Arc<Chain>,
    consensus: Option<Arc<dyn Consensus>>,
    canonical_base_plasma: CanonicalBasePlasmaFunc,
    params: Arc<ProtocolParams>,
}

/// Constructs a [`MomentumVerifierImpl`] with default Alphanet [`ProtocolParams`]
/// (`verifier.NewMomentumVerifier`).
pub fn new_momentum_verifier(
    chain: Arc<Chain>,
    consensus: Option<Arc<dyn Consensus>>,
    canonical_base_plasma: CanonicalBasePlasmaFunc,
) -> MomentumVerifierImpl {
    new_momentum_verifier_with_params(
        chain,
        consensus,
        canonical_base_plasma,
        Arc::new(ProtocolParams::default()),
    )
}

/// Constructs a [`MomentumVerifierImpl`] with explicit per-instance [`ProtocolParams`].
pub fn new_momentum_verifier_with_params(
    chain: Arc<Chain>,
    consensus: Option<Arc<dyn Consensus>>,
    canonical_base_plasma: CanonicalBasePlasmaFunc,
    params: Arc<ProtocolParams>,
) -> MomentumVerifierImpl {
    MomentumVerifierImpl {
        chain,
        consensus,
        canonical_base_plasma,
        params,
    }
}

impl MomentumVerifierImpl {
    fn get_context(
        &self,
        momentum: &NomMomentum,
    ) -> Result<MomentumStore<Arc<dyn KvRead + Send + Sync>>, VerifierError> {
        if momentum.height == 1 {
            return Err(VerifierError::MNotGenesis);
        }
        if momentum.previous_hash.is_zero() {
            return Err(VerifierError::MPrevHashMissing);
        }
        self.chain
            .try_get_momentum_store(momentum.previous())
            .map_err(internal_error)?
            .ok_or(VerifierError::MPreviousMissing)
    }
}

impl MomentumVerifier for MomentumVerifierImpl {
    fn momentum(&self, detailed: &DetailedMomentum) -> Result<(), VerifierError> {
        let momentum_store = self.get_context(&detailed.momentum)?;
        let chain_for_cache = Arc::clone(&self.chain);
        let cache_at: CacheStoreAt = Arc::new(move |id| chain_for_cache.get_cache_store(id));
        RawMomentumCheck {
            momentum: &detailed.momentum,
            account_blocks: &detailed.account_blocks,
            momentum_store,
            chain: Some(&self.chain),
            cache_at: Some(cache_at),
            canonical_base_plasma: Arc::clone(&self.canonical_base_plasma),
            params: &self.params,
        }
        .all()
    }

    fn momentum_transaction(&self, transaction: &MomentumTransaction) -> Result<(), VerifierError> {
        self.momentum_transaction_with_preverified(transaction, None)
    }

    fn momentum_transaction_with_preverified(
        &self,
        transaction: &MomentumTransaction,
        preverified: Option<&PreverifiedMomentum>,
    ) -> Result<(), VerifierError> {
        MomentumTxCheck {
            transaction,
            consensus: self.consensus.as_deref(),
            preverified,
        }
        .all()
    }
}

/// How far ahead of the local clock a momentum may be (`MaxFutureTimestampSec`).
const MAX_FUTURE_TIMESTAMP_SECS: u64 = 10;

/// Verifies a candidate momentum's timestamp against wall time (`+10s` allowance) and strictly
/// increasing relative to `previous_store`'s frontier (`verifier.MomentumTimestamp`).
pub fn momentum_timestamp<S: KvRead>(
    momentum: &NomMomentum,
    previous_store: &MomentumStore<S>,
) -> Result<(), VerifierError> {
    momentum_timestamp_at(momentum, previous_store, SystemTime::now())
}

/// Deterministic variant of [`momentum_timestamp`] accepting an explicit `now` timestamp.
///
/// Compares whole unsigned seconds, so a timestamp past `i64::MAX` is in the future.
pub fn momentum_timestamp_at<S: KvRead>(
    momentum: &NomMomentum,
    previous_store: &MomentumStore<S>,
    now: SystemTime,
) -> Result<(), VerifierError> {
    let timestamp = momentum.timestamp_unix;
    if timestamp == 0 {
        return Err(VerifierError::MTimestampMissing);
    }
    let now = system_time_to_unix_secs(now) as u64;
    if timestamp.saturating_sub(now) > MAX_FUTURE_TIMESTAMP_SECS {
        return Err(VerifierError::MTimestampInTheFuture);
    }

    let previous = previous_store
        .get_frontier_momentum()
        .map_err(internal_error)?
        .ok_or_else(|| internal_error("previous momentum store has no frontier"))?;
    if previous.timestamp_unix >= momentum.timestamp_unix {
        return Err(VerifierError::MTimestampNotIncreasing);
    }
    Ok(())
}

/// Maximum number of account blocks a momentum extending `momentum_store`'s frontier may list
/// using default Alphanet [`ProtocolParams`] (`verifier.MaxMomentumContent`).
pub fn max_momentum_content<S: KvRead>(
    momentum_store: &MomentumStore<S>,
) -> Result<u64, VerifierError> {
    max_momentum_content_with_params(momentum_store, &ProtocolParams::default())
}

/// Parameterized variant of [`max_momentum_content`] using per-instance [`ProtocolParams`].
pub fn max_momentum_content_with_params<S: KvRead>(
    momentum_store: &MomentumStore<S>,
    params: &ProtocolParams,
) -> Result<u64, VerifierError> {
    let is_dp_active = momentum_store
        .is_spork_active(&params.spork_ids.dynamic_plasma)
        .map_err(internal_error)?;
    if !is_dp_active {
        return Ok(params.max_account_blocks_in_momentum as u64);
    }
    let config = momentum_store
        .get_plasma_variables()
        .map_err(internal_error)?;
    Ok(max_content_under_plasma(&config))
}

#[inline]
fn max_content_under_plasma(config: &PlasmaVariables) -> u64 {
    config.max_base_plasma_in_momentum / ACCOUNT_BLOCK_BASE_PLASMA + dp::max_contract_blocks(config)
}

/// Whether `block` is confirmed through the contract receive that emitted it
/// (`isBatchedContractSend`).
#[inline]
fn is_batched(block: &AccountBlock) -> bool {
    block.block_type == BLOCK_TYPE_CONTRACT_SEND && is_embedded_address(block.address)
}

/// The predecessor named by the innermost first descendant of `block`, or `None` if that
/// descendant has no height (`leafPrevious`).
fn leaf_previous(block: &AccountBlock) -> Option<HashHeight> {
    let mut leaf = block;
    while let Some(first) = leaf.descendant_blocks.first() {
        leaf = first;
    }
    (leaf.height != 0).then(|| own_previous(leaf))
}

/// Refuses blocks that together exceed [`MAX_MOMENTUM_CONTENT_BYTES`] once executed. The content
/// check bounds them before execution, without the plasma fields execution sets.
pub(crate) fn executed_content_bound(blocks: &[AccountBlock]) -> Result<(), VerifierError> {
    content_bytes_bound(blocks, AccountBlock::proto_encoded_len)
}

/// No hash covers how large a served block is, so an excess is blamed on the served body.
fn content_bytes_bound(
    blocks: &[AccountBlock],
    size: fn(&AccountBlock) -> usize,
) -> Result<(), VerifierError> {
    let mut total: usize = 0;
    for block in blocks {
        total = total.saturating_add(size(block));
        if total > MAX_MOMENTUM_CONTENT_BYTES {
            return Err(uncommitted_body_error(VerifierError::MContentTooBig));
        }
    }
    Ok(())
}

/// Whether a served block, or a descendant of one, is not what its hash names or carries more key
/// or signature bytes than any valid block (go-zenon-v1 `wrapIfBodyTampered`). A verdict on such a
/// body says nothing about the momentum that lists it.
pub fn body_tampered(blocks: &[AccountBlock]) -> bool {
    let tampered = |b: &AccountBlock| {
        b.public_key.len() > ED25519_PUBLIC_KEY_LEN
            || b.signature.len() > ED25519_SIGNATURE_LEN
            || b.compute_hash() != b.hash
    };
    blocks
        .iter()
        .any(|b| tampered(b) || b.descendant_blocks.iter().any(tampered))
}

/// Checks that `blocks` are the ones `content` names, one to one and in its order (go-zenon-v1
/// `VerifyDetailedContentMatch`). No hash covers which blocks are served with a momentum, so a
/// difference is blamed on the served body. A header listed twice is left to the contiguity check.
pub fn blocks_match_content(
    content: &MomentumContent,
    blocks: &[AccountBlock],
) -> Result<(), VerifierError> {
    let mismatch = |text| Err(uncommitted_body_error(VerifierError::Other(text)));
    if content.len() != blocks.len() {
        return mismatch(format!(
            "detailed momentum content size mismatch: headers={} blocks={}",
            content.len(),
            blocks.len()
        ));
    }
    for (i, (header, block)) in content.iter().zip(blocks).enumerate() {
        if block.header() != *header {
            return mismatch(format!(
                "detailed momentum content mismatch at index {i}: block={} height={} hash={}, \
                 header={} height={} hash={}",
                block.address,
                block.height,
                block.hash,
                header.address,
                header.hash_height.height,
                header.hash_height.hash
            ));
        }
    }
    Ok(())
}

struct RawMomentumCheck<'a, S: KvRead + Clone + Send + Sync + 'static> {
    momentum: &'a NomMomentum,
    account_blocks: &'a [AccountBlock],
    momentum_store: MomentumStore<S>,
    chain: Option<&'a Chain>,
    cache_at: Option<CacheStoreAt>,
    canonical_base_plasma: CanonicalBasePlasmaFunc,
    params: &'a ProtocolParams,
}

impl<S: KvRead + Clone + Send + Sync + 'static> RawMomentumCheck<'_, S> {
    fn all(&self) -> Result<(), VerifierError> {
        let is_dp_active = self
            .momentum_store
            .is_spork_active(&self.params.spork_ids.dynamic_plasma)
            .map_err(internal_error)?;

        self.chain_identifier()?;
        self.version(is_dp_active)?;
        self.timestamp()?;
        self.previous()?;
        self.data()?;
        self.next_fusion_price()?;
        self.next_work_price()?;
        self.content(is_dp_active)?;
        if !is_dp_active || self.account_blocks.is_empty() {
            return Ok(());
        }
        self.acknowledgement_recency()
            .map_err(|err| self.wrap_if_body_tampered(err))
    }

    /// Blames `err` on the served body when that body is not what the content names
    /// (`wrapIfBodyTampered`).
    fn wrap_if_body_tampered(&self, err: VerifierError) -> VerifierError {
        if err.is_internal() || err.is_uncommitted_body() || !body_tampered(self.account_blocks) {
            return err;
        }
        uncommitted_body_error(err)
    }

    fn chain_identifier(&self) -> Result<(), VerifierError> {
        if self.momentum.chain_identifier == 0 {
            // Exact Go swapped sentinel parity (`verifier/momentum.go:139`).
            return Err(VerifierError::AbChainIdentifierMissing);
        }
        let expected = self.momentum_store.chain_identifier();
        if self.momentum.chain_identifier != expected {
            return Err(VerifierError::AbChainIdentifierMismatch {
                expected,
                received: self.momentum.chain_identifier,
            });
        }
        Ok(())
    }

    fn version(&self, is_dp_active: bool) -> Result<(), VerifierError> {
        if self.momentum.version == 0 {
            return Err(VerifierError::MVersionMissing);
        }
        if is_dp_active {
            if self.momentum.version != 2 {
                return Err(VerifierError::MVersionInvalid);
            }
        } else if self.momentum.version != 1 {
            return Err(VerifierError::MVersionInvalid);
        }
        Ok(())
    }

    fn timestamp(&self) -> Result<(), VerifierError> {
        momentum_timestamp_at(self.momentum, &self.momentum_store, self.params.clock.now())
    }

    fn previous(&self) -> Result<(), VerifierError> {
        if self.momentum.height == 1 {
            return Err(VerifierError::MNotGenesis);
        }
        if self.momentum.previous_hash.is_zero() {
            return Err(VerifierError::MPrevHashMissing);
        }
        let previous = self.momentum_store.identifier().map_err(internal_error)?;
        if previous.height == 0 {
            return Err(internal_error("previous momentum store has no frontier"));
        }
        if self.momentum.previous() != previous {
            return Err(VerifierError::MPreviousMissing);
        }
        Ok(())
    }

    fn data(&self) -> Result<(), VerifierError> {
        if !self.momentum.data.is_empty() {
            return Err(VerifierError::MDataMustBeZero);
        }
        Ok(())
    }

    fn next_fusion_price(&self) -> Result<(), VerifierError> {
        if self.momentum.version == 1 && self.momentum.next_fusion_price != 0 {
            // The hash of a version 1 momentum does not cover its prices.
            return Err(uncommitted_body_error(VerifierError::MDataMustBeZero));
        } else if self.momentum.version >= 2
            && self.momentum.next_fusion_price < dp::MIN_RESOURCE_PRICE
        {
            return Err(VerifierError::MMinimumValueInvalid);
        }
        Ok(())
    }

    fn next_work_price(&self) -> Result<(), VerifierError> {
        if self.momentum.version == 1 && self.momentum.next_work_price != 0 {
            return Err(uncommitted_body_error(VerifierError::MDataMustBeZero));
        } else if self.momentum.version >= 2
            && self.momentum.next_work_price < dp::MIN_RESOURCE_PRICE
        {
            return Err(VerifierError::MMinimumValueInvalid);
        }
        Ok(())
    }

    fn content_byte_bound(&self) -> Result<(), VerifierError> {
        content_bytes_bound(
            self.account_blocks,
            AccountBlock::proto_encoded_len_without_plasma,
        )
    }

    /// Checks the account blocks against the content and the chain the momentum extends, before
    /// any of them is executed (`verifyMomentumContent`). Contiguity comes last.
    fn content(&self, is_dp_active: bool) -> Result<(), VerifierError> {
        self.priced_content(is_dp_active)
            .and_then(|()| self.contiguity())
            .map_err(|err| self.wrap_if_body_tampered(err))
    }

    /// Whether `id` is on the chain the momentum extends (`MomentumStore.IsCanonical`).
    fn is_canonical(&self, id: HashHeight) -> Result<bool, VerifierError> {
        let momentum = self
            .momentum_store
            .get_momentum_by_height(id.height)
            .map_err(internal_error)?;
        Ok(momentum.is_some_and(|m| m.hash == id.hash))
    }

    /// Checks the content size, that the blocks are the ones the content names, and with dynamic
    /// plasma their prices.
    fn priced_content(&self, is_dp_active: bool) -> Result<(), VerifierError> {
        let mut config: Option<PlasmaVariables> = None;
        let max_content = if is_dp_active {
            let vars = self
                .momentum_store
                .get_plasma_variables()
                .map_err(internal_error)?;
            let bound = max_content_under_plasma(&vars);
            config = Some(vars);
            bound
        } else {
            self.params.max_account_blocks_in_momentum as u64
        };

        if (self.momentum.content.len() as u64) > max_content {
            return Err(VerifierError::MContentTooBig);
        }

        blocks_match_content(&self.momentum.content, self.account_blocks)?;

        if is_dp_active {
            self.content_byte_bound()?;

            let config = config.expect("plasma config loaded when DP is active");
            let previous_momentum = self
                .momentum_store
                .get_momentum_by_hash(self.momentum.previous_hash)
                .map_err(internal_error)?
                .ok_or_else(|| internal_error("previous momentum missing from its own store"))?;

            let plasma = dp::DynamicPlasma::new(&previous_momentum, config);
            let mut contract_block_count: u64 = 0;
            let mut base_plasma = BasePlasma::new(0, 0);
            let mut canonical_acknowledged: HashSet<HashHeight> = HashSet::new();

            for block in self.account_blocks {
                if is_embedded_address(block.address) {
                    contract_block_count += 1;
                    if contract_block_count > plasma.max_contract_blocks_in_momentum() {
                        return Err(VerifierError::MContractBlocksTooMany);
                    }
                } else {
                    let acknowledged = block.momentum_acknowledged;
                    if !canonical_acknowledged.contains(&acknowledged) {
                        if !self.is_canonical(acknowledged)? {
                            return Err(VerifierError::MStaleAcknowledgementMissing);
                        }
                        canonical_acknowledged.insert(acknowledged);
                    }
                    let canonical = (self.canonical_base_plasma)(self.chain, block)?;
                    let mut priced = block.clone();
                    priced.base_plasma = canonical;
                    if !plasma.valid_price(&priced) {
                        return Err(VerifierError::MBlockPriceTooSmall);
                    }
                    base_plasma.add(plasma.compute_base_plasma(&priced));
                    if base_plasma.total() > config.max_base_plasma_in_momentum {
                        return Err(VerifierError::MContentTooBig);
                    }
                }
            }

            let next_fusion_price = plasma.next_fusion_price(base_plasma.fusion);
            if next_fusion_price != self.momentum.next_fusion_price {
                return Err(VerifierError::MFusionPriceMismatch {
                    have: next_fusion_price,
                    want: self.momentum.next_fusion_price,
                });
            }

            let next_work_price = plasma.next_work_price(base_plasma.pow);
            if next_work_price != self.momentum.next_work_price {
                return Err(VerifierError::MWorkPriceMismatch {
                    have: next_work_price,
                    want: self.momentum.next_work_price,
                });
            }
        }

        Ok(())
    }

    /// Checks that the blocks of each account extend its chain without a gap, in content order
    /// (`verifyPerAddressContiguity`).
    fn contiguity(&self) -> Result<(), VerifierError> {
        let contract_receive_rules = self
            .params
            .are_contract_receive_rules_enforced(self.momentum.height);
        let mut heads: HashMap<Address, HashHeight> = HashMap::new();
        for block in self.account_blocks {
            if is_batched(block) {
                continue;
            }
            let mut expected = match heads.get(&block.address) {
                Some(&head) => head,
                None => self
                    .momentum_store
                    .account_store(block.address)
                    .identifier()
                    .map_err(internal_error)?,
            };

            if !block.descendant_blocks.is_empty() {
                if block.block_type != BLOCK_TYPE_CONTRACT_RECEIVE {
                    return Err(VerifierError::AbDescendantMustBeZero);
                }
                if !contract_receive_rules {
                    let previous = leaf_previous(block)
                        .ok_or_else(|| descendant_verify_error(VerifierError::AbMHeightMissing))?;
                    if previous != expected {
                        return Err(VerifierError::AbPreviousMissing);
                    }
                    heads.insert(block.address, block.identifier());
                    continue;
                }
                expected = descendants_head(block, expected)?;
            }

            if block.height == 0 {
                return Err(VerifierError::AbMHeightMissing);
            }
            if own_previous(block) != expected {
                return Err(VerifierError::AbPreviousMissing);
            }
            heads.insert(block.address, block.identifier());
        }
        Ok(())
    }

    fn acknowledgement_recency(&self) -> Result<(), VerifierError> {
        acknowledgement_recency(
            Some(self.momentum_store.clone()),
            self.cache_at.clone(),
            self.params,
            self.account_blocks,
            VerifierError::MStaleAcknowledgement,
            VerifierError::MStaleAcknowledgementMissing,
        )
    }
}

struct MomentumTxCheck<'a> {
    transaction: &'a MomentumTransaction,
    consensus: Option<&'a dyn Consensus>,
    preverified: Option<&'a PreverifiedMomentum>,
}

impl MomentumTxCheck<'_> {
    fn all(&self) -> Result<(), VerifierError> {
        self.changes_hash()?;
        momentum_static_with_preverified(Some(&self.transaction.momentum), self.preverified)?;
        self.producer()?;
        Ok(())
    }

    fn changes_hash(&self) -> Result<(), VerifierError> {
        let empty = Patch::new();
        let changes = self.transaction.changes.as_ref().unwrap_or(&empty);
        let computed = changes.hash();
        if computed != self.transaction.momentum.changes_hash {
            zinfo!(
                target: targets::VERIFIER,
                expected = %computed,
                got_instead = %self.transaction.momentum.changes_hash,
                "changes-hash differ"
            );
            return Err(VerifierError::MChangesHashInvalid);
        }
        Ok(())
    }

    fn producer(&self) -> Result<(), VerifierError> {
        let consensus = self
            .consensus
            .ok_or_else(|| internal_error("consensus missing for momentum producer check"))?;
        let ok = consensus
            .verify_momentum_producer(&self.transaction.momentum)
            .map_err(internal_error)?;
        if !ok {
            return Err(VerifierError::MProducerInvalid);
        }
        Ok(())
    }
}

/// Runs the chain-independent checks on a momentum: advertised hash matches computed hash, and
/// Ed25519 signature verifies under `momentum.public_key` (`verifier.MomentumStatic`, PR #350).
pub fn momentum_static(momentum: Option<&NomMomentum>) -> Result<(), VerifierError> {
    momentum_static_with_preverified(momentum, None)
}

/// Variant of [`momentum_static`] optionally consulting Stage-2 [`PreverifiedMomentum`] bits
/// while preserving exact Go sentinel order (`MHashInvalid` -> `MSignatureMissing` ->
/// `MPublicKeyMissing` -> `MSignatureInvalid`).
pub fn momentum_static_with_preverified(
    momentum: Option<&NomMomentum>,
    preverified: Option<&PreverifiedMomentum>,
) -> Result<(), VerifierError> {
    let Some(momentum) = momentum else {
        return Err(VerifierError::MMissing);
    };
    let Some(pre) = preverified else {
        return SealVerifier::verify_static_seal(momentum).map_err(|err| match err {
            SealError::HashInvalid { .. } => VerifierError::MHashInvalid,
            SealError::SignatureMissing => VerifierError::MSignatureMissing,
            SealError::PublicKeyMissing => VerifierError::MPublicKeyMissing,
            SealError::SignatureInvalid => VerifierError::MSignatureInvalid,
            SealError::ProducerInvalid { .. } | SealError::NoProducerElected(_) => {
                VerifierError::MProducerInvalid
            }
            SealError::Consensus(e) => internal_error(e),
        });
    };

    let hash_ok = pre
        .momentum_hash_result()
        .unwrap_or_else(|| momentum.compute_hash() == momentum.hash);
    if !hash_ok {
        return Err(VerifierError::MHashInvalid);
    }
    if momentum.signature.is_empty() {
        return Err(VerifierError::MSignatureMissing);
    }
    if momentum.public_key.is_empty() {
        return Err(VerifierError::MPublicKeyMissing);
    }
    let sig_ok = pre.momentum_sig_result().unwrap_or_else(|| {
        ed25519_verify(
            &momentum.public_key,
            momentum.hash.bytes(),
            &momentum.signature,
        )
    });
    if !sig_ok {
        return Err(VerifierError::MSignatureInvalid);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use zenon_abi::constants::EMBEDDED_SIMPLE_PLASMA;
    use zenon_abi::definition::{PlasmaVariables, Spork};
    use zenon_chain::momentum::MomentumStore;
    use zenon_chain::store::{CacheReader, Genesis};
    use zenon_chain::ChainError;
    use zenon_common::crypto::{ed25519_public_key, ed25519_sign};
    use zenon_common::math::{WireInt, U256};
    use zenon_common::storage::MemKv;
    use zenon_common::time::{unix_secs_to_system_time, MockClock};
    use zenon_common::types::{
        AccountHeader, Address, Hash, HashHeight, ImplementedSpork, ZenonTokenStandard,
        LIQUIDITY_CONTRACT, PLASMA_CONTRACT, SPORK_CONTRACT,
    };
    use zenon_nom::{
        AccountBlock, DetailedMomentum, Momentum as NomMomentum, MomentumContent,
        MomentumTransaction, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
        BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
    };
    use zenon_store::Patch;

    use crate::verifier::is_validation_error;

    use super::*;

    struct TestGenesis {
        chain_id: u64,
        genesis: NomMomentum,
    }

    impl TestGenesis {
        fn new(chain_id: u64) -> Arc<Self> {
            Arc::new(Self {
                chain_id,
                genesis: NomMomentum {
                    version: 1,
                    chain_identifier: chain_id,
                    height: 1,
                    ..Default::default()
                },
            })
        }
    }

    impl Genesis for TestGenesis {
        fn chain_identifier(&self) -> u64 {
            self.chain_id
        }
        fn is_genesis_momentum(&self, hash: Hash) -> bool {
            self.genesis.hash == hash
        }
        fn get_genesis_momentum(&self) -> NomMomentum {
            self.genesis.clone()
        }
        fn get_genesis_transaction(&self) -> MomentumTransaction {
            MomentumTransaction::new(self.genesis.clone(), Patch::new())
        }
        fn get_spork_address(&self) -> Option<Address> {
            None
        }
    }

    fn default_dp_vars() -> PlasmaVariables {
        PlasmaVariables {
            max_base_plasma_in_momentum: 1_000_000_000,
            fused_plasma_target: 21_000,
            pow_plasma_target: 21_000,
            max_price_change_percent: 10,
            price_change_denominator: 20,
        }
    }

    fn make_dp_momentum_store(
        prev_momentum: NomMomentum,
        vars: PlasmaVariables,
    ) -> MomentumStore<Arc<MemKv>> {
        let mut ms = MomentumStore::new(Some(TestGenesis::new(1)), MemKv::new());
        let data = prev_momentum.serialize().unwrap();
        ms.set_frontier(prev_momentum.identifier(), &data).unwrap();
        vars.save(&mut ms.account_storage_mut(PLASMA_CONTRACT))
            .unwrap();
        MomentumStore::new(Some(TestGenesis::new(1)), Arc::new(ms.into_inner()))
    }

    fn default_prev_momentum() -> NomMomentum {
        NomMomentum {
            version: 1,
            chain_identifier: 1,
            height: 1,
            hash: Hash::ZERO,
            ..Default::default()
        }
    }

    /// What a user block must acknowledge to extend [`default_prev_momentum`].
    fn acknowledged() -> HashHeight {
        default_prev_momentum().identifier()
    }

    fn content_verdict(
        momentum: &NomMomentum,
        blocks: &[AccountBlock],
        store: &MomentumStore<Arc<MemKv>>,
        canonical_base_plasma: CanonicalBasePlasmaFunc,
        params: &ProtocolParams,
        is_dp_active: bool,
    ) -> Result<(), VerifierError> {
        RawMomentumCheck {
            momentum,
            account_blocks: blocks,
            momentum_store: store.clone(),
            chain: None,
            cache_at: None,
            canonical_base_plasma,
            params,
        }
        .content(is_dp_active)
    }

    fn headers_of(blocks: &[AccountBlock]) -> MomentumContent {
        MomentumContent(blocks.iter().map(AccountBlock::header).collect())
    }

    fn const_canonical(val: u64) -> CanonicalBasePlasmaFunc {
        Arc::new(move |_, _| Ok(val))
    }

    fn panic_canonical(msg: &'static str) -> CanonicalBasePlasmaFunc {
        Arc::new(move |_, _| panic!("{msg}"))
    }

    fn make_large_block(address: Address, size_hint: usize) -> AccountBlock {
        let data_len = size_hint.saturating_sub(200);
        AccountBlock {
            address,
            hash: Hash::new(b"large-block"),
            height: 1,
            data: vec![0u8; data_len],
            block_type: BLOCK_TYPE_USER_SEND,
            ..Default::default()
        }
    }

    fn make_exact_size_block(address: Address, target_size: usize) -> AccountBlock {
        let mut block = AccountBlock {
            address,
            hash: Hash::new(b"exact-size-block"),
            height: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            momentum_acknowledged: acknowledged(),
            fused_plasma: 1_000_000,
            token_standard: ZenonTokenStandard::ZERO,
            amount: WireInt::zero(),
            ..Default::default()
        };
        let mut lo = 0usize;
        let mut hi = target_size;
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            block.data = vec![0u8; mid];
            let len = block.proto_encoded_len();
            if len <= target_size {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        block.data = vec![0u8; lo];
        block
    }

    /// What a momentum stands on is compared by its identifier. The momentum itself is not read.
    #[test]
    fn the_previous_momentum_is_compared_by_its_identifier() {
        let below = HashHeight::new(Hash::new(b"below"), 5);
        let mut store = MomentumStore::new(None, MemKv::new());
        store.set_frontier(below, b"not a momentum").unwrap();
        let store = MomentumStore::new(None, Arc::new(store.into_inner()));
        let empty = MomentumStore::new(None, Arc::new(MemKv::new()));
        let previous = |previous_hash, momentum_store: &MomentumStore<Arc<MemKv>>| {
            RawMomentumCheck {
                momentum: &NomMomentum {
                    height: 6,
                    previous_hash,
                    ..Default::default()
                },
                account_blocks: &[],
                momentum_store: momentum_store.clone(),
                chain: None,
                cache_at: None,
                canonical_base_plasma: panic_canonical("not asked for"),
                params: &ProtocolParams::default(),
            }
            .previous()
        };
        assert_eq!(previous(below.hash, &store), Ok(()));
        assert_eq!(
            previous(Hash::new(b"another"), &store),
            Err(VerifierError::MPreviousMissing)
        );
        let err = previous(below.hash, &empty).unwrap_err();
        assert!(
            err.is_internal()
                && err
                    .to_string()
                    .contains("previous momentum store has no frontier"),
            "{err}"
        );
    }

    #[test]
    fn content_missing_duplicate_address_mismatch() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let addr2 = Address::parse("z1qqmqp40duzvtxvg7dwxph7724mq63t3mru297p").unwrap();
        let header_hash = Hash::new(b"header");
        let block_hash = Hash::new(b"different-block");
        let params = ProtocolParams::default();
        let store = make_dp_momentum_store(default_prev_momentum(), default_dp_vars());

        // Missing account block
        let m = NomMomentum {
            content: MomentumContent(vec![AccountHeader {
                address: addr,
                hash_height: HashHeight {
                    hash: header_hash,
                    height: 1,
                },
            }]),
            ..Default::default()
        };
        let blocks = vec![AccountBlock {
            address: addr,
            hash: block_hash,
            height: 1,
            ..Default::default()
        }];
        let rmv = RawMomentumCheck {
            momentum: &m,
            account_blocks: &blocks,
            momentum_store: store.clone(),
            chain: None,
            cache_at: None,
            canonical_base_plasma: const_canonical(21_000),
            params: &params,
        };
        assert!(rmv.content(false).is_err());

        // Duplicate prefetched account-block
        let b = AccountBlock {
            address: addr,
            hash: block_hash,
            height: 1,
            ..Default::default()
        };
        let m_dup = NomMomentum {
            content: MomentumContent(vec![AccountHeader {
                address: addr,
                hash_height: HashHeight {
                    hash: block_hash,
                    height: 1,
                },
            }]),
            ..Default::default()
        };
        let dup_blocks = vec![b.clone(), b];
        let rmv_dup = RawMomentumCheck {
            momentum: &m_dup,
            account_blocks: &dup_blocks,
            momentum_store: store.clone(),
            chain: None,
            cache_at: None,
            canonical_base_plasma: const_canonical(21_000),
            params: &params,
        };
        assert!(rmv_dup.content(true).is_err());

        // Duplicate content header
        let block_a = Hash::new(b"block-a");
        let block_b = Hash::new(b"block-b");
        let hdr = AccountHeader {
            address: PLASMA_CONTRACT,
            hash_height: HashHeight {
                hash: block_a,
                height: 1,
            },
        };
        let m_dup_hdr = NomMomentum {
            content: MomentumContent(vec![hdr, hdr]),
            ..Default::default()
        };
        let blocks_dup_hdr = vec![
            AccountBlock {
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                address: PLASMA_CONTRACT,
                hash: block_a,
                height: 1,
                ..Default::default()
            },
            AccountBlock {
                address: PLASMA_CONTRACT,
                hash: block_b,
                height: 2,
                ..Default::default()
            },
        ];
        let rmv_dup_hdr = RawMomentumCheck {
            momentum: &m_dup_hdr,
            account_blocks: &blocks_dup_hdr,
            momentum_store: store.clone(),
            chain: None,
            cache_at: None,
            canonical_base_plasma: const_canonical(21_000),
            params: &params,
        };
        assert!(rmv_dup_hdr.content(false).is_err());

        // Address mismatch
        let m_addr = NomMomentum {
            content: MomentumContent(vec![AccountHeader {
                address: addr,
                hash_height: HashHeight {
                    hash: block_hash,
                    height: 1,
                },
            }]),
            ..Default::default()
        };
        let blocks_addr = vec![AccountBlock {
            address: addr2,
            hash: block_hash,
            height: 1,
            ..Default::default()
        }];
        let rmv_addr = RawMomentumCheck {
            momentum: &m_addr,
            account_blocks: &blocks_addr,
            momentum_store: store,
            chain: None,
            cache_at: None,
            canonical_base_plasma: const_canonical(21_000),
            params: &params,
        };
        assert!(rmv_addr.content(false).is_err());
    }

    /// What go-zenon-v1 `VerifyDetailedContentMatch` prints for the same blocks.
    #[test]
    fn blocks_match_content_as_in_go_zenon_v1() {
        const ALICE: &str = "z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt";
        const CAROL: &str = "z1qqmqp40duzvtxvg7dwxph7724mq63t3mru297p";
        const A: &str = "80084bf2fba02475726feb2cab2d8215eab14bc6bdd8bfb2c8151257032ecd8b";
        const B: &str = "b039179a8a4ce2c252aa6f2f25798251c19b75fc1508d9d511a191e0487d64a7";
        let block = |address, height, hash: &str| AccountBlock {
            address: Address::parse(address).unwrap(),
            height,
            hash: Hash::new(hash.as_bytes()),
            ..Default::default()
        };
        let (a, b) = (block(ALICE, 1, "a"), block(CAROL, 1, "b"));
        let both = [a.clone(), b.clone()];
        let mismatch = |at, block: (&str, u64, &str), header: (&str, u64, &str)| {
            format!(
                "detailed momentum content mismatch at index {at}: \
                 block={} height={} hash={}, header={} height={} hash={}",
                block.0, block.1, block.2, header.0, header.1, header.2
            )
        };
        let size = |headers, blocks| {
            format!("detailed momentum content size mismatch: headers={headers} blocks={blocks}")
        };
        let cases = [
            ("short", &both[..], vec![a.clone()], size(2, 1)),
            ("long", &both[..1], both.to_vec(), size(1, 2)),
            (
                "other order",
                &both[..],
                vec![b.clone(), a.clone()],
                mismatch(0, (CAROL, 1, B), (ALICE, 1, A)),
            ),
            (
                "other height",
                &both[..],
                vec![a.clone(), block(CAROL, 2, "b")],
                mismatch(1, (CAROL, 2, B), (CAROL, 1, B)),
            ),
            (
                "other address",
                &both[..1],
                vec![block(CAROL, 1, "a")],
                mismatch(0, (CAROL, 1, A), (ALICE, 1, A)),
            ),
        ];
        assert_eq!(blocks_match_content(&headers_of(&both), &both), Ok(()));
        let twice = [a.clone(), a.clone()];
        assert_eq!(blocks_match_content(&headers_of(&twice), &twice), Ok(()));

        let store = make_dp_momentum_store(default_prev_momentum(), default_dp_vars());
        let params = ProtocolParams::default();
        for (name, listed, served, text) in cases {
            let content = headers_of(listed);
            let err = blocks_match_content(&content, &served).unwrap_err();
            assert_eq!(err.to_string(), text, "{name}");
            assert!(
                err.is_uncommitted_body() && !is_validation_error(&err),
                "{name}"
            );
            let momentum = NomMomentum {
                content,
                ..Default::default()
            };
            for is_dp_active in [false, true] {
                let verdict = content_verdict(
                    &momentum,
                    &served,
                    &store,
                    panic_canonical("the blocks are not the listed ones"),
                    &params,
                    is_dp_active,
                );
                assert_eq!(verdict, Err(err.clone()), "{name}");
            }
        }
    }

    #[test]
    fn content_forged_base_plasma_and_immutability_and_bounds() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let block_hash = Hash::new(b"block");
        let canonical = 21_000u64;
        let forged = 100_000u64;
        let params = ProtocolParams::default();

        let config = default_dp_vars();
        let prev = default_prev_momentum();
        let store = make_dp_momentum_store(prev.clone(), config);
        let byzantine_block = AccountBlock {
            address: addr,
            hash: block_hash,
            height: 1,
            momentum_acknowledged: acknowledged(),
            base_plasma: forged,
            fused_plasma: canonical,
            ..Default::default()
        };
        let dp_calc = dp::DynamicPlasma::new(&prev, config);
        let bp = dp_calc.compute_base_plasma(&byzantine_block);
        let m_forged = NomMomentum {
            version: 2,
            content: MomentumContent(vec![AccountHeader {
                address: addr,
                hash_height: HashHeight {
                    hash: block_hash,
                    height: 1,
                },
            }]),
            next_fusion_price: dp_calc.next_fusion_price(bp.fusion),
            next_work_price: dp_calc.next_work_price(bp.pow),
            ..Default::default()
        };
        let blocks_forged = vec![byzantine_block.clone()];
        let rmv = RawMomentumCheck {
            momentum: &m_forged,
            account_blocks: &blocks_forged,
            momentum_store: store.clone(),
            chain: None,
            cache_at: None,
            canonical_base_plasma: const_canonical(canonical),
            params: &params,
        };
        assert!(rmv.content(true).is_err());

        // Honest block leaves caller's wire BasePlasma untouched
        let honest = AccountBlock {
            base_plasma: canonical,
            ..byzantine_block.clone()
        };
        let honest_bp = dp_calc.compute_base_plasma(&honest);
        let m_honest = NomMomentum {
            next_fusion_price: dp_calc.next_fusion_price(honest_bp.fusion),
            next_work_price: dp_calc.next_work_price(honest_bp.pow),
            ..m_forged
        };
        let rmv_honest = RawMomentumCheck {
            momentum: &m_honest,
            account_blocks: &blocks_forged,
            momentum_store: store.clone(),
            chain: None,
            cache_at: None,
            canonical_base_plasma: const_canonical(canonical),
            params: &params,
        };
        assert_eq!(rmv_honest.content(true), Ok(()));
        assert_eq!(blocks_forged[0].base_plasma, forged);

        // Oversized dynamic-plasma content rejected early
        let tiny_store = make_dp_momentum_store(
            prev,
            PlasmaVariables {
                max_base_plasma_in_momentum: 21_000,
                ..Default::default()
            },
        );
        let m_oversized = NomMomentum {
            version: 2,
            content: MomentumContent(vec![
                AccountHeader {
                    address: Address::ZERO,
                    hash_height: HashHeight {
                        hash: Hash::new(b"a"),
                        height: 1,
                    },
                },
                AccountHeader {
                    address: Address::ZERO,
                    hash_height: HashHeight {
                        hash: Hash::new(b"b"),
                        height: 1,
                    },
                },
            ]),
            ..Default::default()
        };
        let rmv_over = RawMomentumCheck {
            momentum: &m_oversized,
            account_blocks: &[],
            momentum_store: tiny_store,
            chain: None,
            cache_at: None,
            canonical_base_plasma: panic_canonical("should not be called"),
            params: &params,
        };
        assert_eq!(rmv_over.content(true), Err(VerifierError::MContentTooBig));

        // Embedded-address skips canonicalBasePlasma recompute
        let emb_block = AccountBlock {
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: PLASMA_CONTRACT,
            hash: block_hash,
            height: 1,
            ..Default::default()
        };
        let m_emb = NomMomentum {
            version: 2,
            next_fusion_price: 1_000,
            next_work_price: 1_000,
            content: MomentumContent(vec![AccountHeader {
                address: PLASMA_CONTRACT,
                hash_height: HashHeight {
                    hash: block_hash,
                    height: 1,
                },
            }]),
            ..Default::default()
        };
        let emb_blocks = vec![emb_block];
        let rmv_emb = RawMomentumCheck {
            momentum: &m_emb,
            account_blocks: &emb_blocks,
            momentum_store: store,
            chain: None,
            cache_at: None,
            canonical_base_plasma: panic_canonical("embedded blocks must not be priced"),
            params: &params,
        };
        assert_eq!(rmv_emb.content(true), Ok(()));
    }

    #[test]
    fn content_byte_bound_exact_and_over() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let params = ProtocolParams::default();
        let store = make_dp_momentum_store(default_prev_momentum(), default_dp_vars());

        let small = vec![make_large_block(addr, 1024)];
        let dummy_m = NomMomentum::default();
        let rmv_small = RawMomentumCheck {
            momentum: &dummy_m,
            account_blocks: &small,
            momentum_store: store.clone(),
            chain: None,
            cache_at: None,
            canonical_base_plasma: const_canonical(21_000),
            params: &params,
        };
        assert_eq!(rmv_small.content_byte_bound(), Ok(()));

        let big_pair = vec![
            make_large_block(addr, 5 * 1024 * 1024),
            make_large_block(addr, 5 * 1024 * 1024),
        ];
        let rmv_big = RawMomentumCheck {
            momentum: &dummy_m,
            account_blocks: &big_pair,
            momentum_store: store.clone(),
            chain: None,
            cache_at: None,
            canonical_base_plasma: const_canonical(21_000),
            params: &params,
        };
        assert_eq!(
            rmv_big.content_byte_bound(),
            Err(uncommitted_body_error(VerifierError::MContentTooBig))
        );

        // Exact 8 MiB bound accepted; +1 byte rejected.
        let exact = make_exact_size_block(addr, MAX_MOMENTUM_CONTENT_BYTES);
        assert_eq!(exact.serialize().unwrap().len(), MAX_MOMENTUM_CONTENT_BYTES);
        assert_eq!(exact.proto_encoded_len(), MAX_MOMENTUM_CONTENT_BYTES);
        let m_exact = NomMomentum {
            version: 2,
            next_fusion_price: 1_000,
            next_work_price: 1_000,
            content: MomentumContent(vec![AccountHeader {
                address: addr,
                hash_height: HashHeight {
                    hash: exact.hash,
                    height: 1,
                },
            }]),
            ..Default::default()
        };
        let exact_slice = vec![exact.clone()];
        let rmv_exact = RawMomentumCheck {
            momentum: &m_exact,
            account_blocks: &exact_slice,
            momentum_store: store.clone(),
            chain: None,
            cache_at: None,
            canonical_base_plasma: const_canonical(21_000),
            params: &params,
        };
        assert_eq!(rmv_exact.content(true), Ok(()));
        assert_eq!(executed_content_bound(&exact_slice), Ok(()));

        // Execution sets the plasma fields, so only the bound on executed blocks counts them.
        let mut with_plasma = exact.clone();
        with_plasma.base_plasma = 21_000;
        with_plasma.total_plasma = 21_000;
        let with_plasma = vec![with_plasma];
        assert_eq!(
            content_verdict(
                &m_exact,
                &with_plasma,
                &store,
                const_canonical(21_000),
                &params,
                true
            ),
            Ok(())
        );
        assert_eq!(
            executed_content_bound(&with_plasma),
            Err(uncommitted_body_error(VerifierError::MContentTooBig))
        );

        let mut over = exact;
        over.data.push(0x00);
        assert!(over.serialize().unwrap().len() > MAX_MOMENTUM_CONTENT_BYTES);
        let over_slice = vec![over];
        let rmv_over = RawMomentumCheck {
            momentum: &m_exact,
            account_blocks: &over_slice,
            momentum_store: store,
            chain: None,
            cache_at: None,
            canonical_base_plasma: const_canonical(21_000),
            params: &params,
        };
        assert_eq!(
            rmv_over.content(true),
            Err(uncommitted_body_error(VerifierError::MContentTooBig))
        );
        // Pre-DP skips byte bound
        assert_eq!(rmv_over.content(false), Ok(()));
    }

    #[test]
    fn dp_verdicts_classification() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let params = ProtocolParams::default();
        let store = make_dp_momentum_store(default_prev_momentum(), default_dp_vars());
        let mut block = AccountBlock {
            address: addr,
            height: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            momentum_acknowledged: acknowledged(),
            fused_plasma: 1_000_000,
            token_standard: ZenonTokenStandard::ZERO,
            amount: WireInt::zero(),
            ..Default::default()
        };
        block.hash = block.compute_hash();
        let base_m = NomMomentum {
            version: 2,
            next_fusion_price: 1_000,
            next_work_price: 1_000,
            content: MomentumContent(vec![AccountHeader {
                address: addr,
                hash_height: HashHeight {
                    hash: block.hash,
                    height: 1,
                },
            }]),
            ..Default::default()
        };

        // Positive control
        let b_slice = vec![block.clone()];
        let rmv_ok = RawMomentumCheck {
            momentum: &base_m,
            account_blocks: &b_slice,
            momentum_store: store.clone(),
            chain: None,
            cache_at: None,
            canonical_base_plasma: const_canonical(21_000),
            params: &params,
        };
        assert_eq!(rmv_ok.content(true), Ok(()));

        // Fusion price mismatch
        let mut m_fp = base_m.clone();
        m_fp.next_fusion_price = 2_000;
        let err = RawMomentumCheck {
            momentum: &m_fp,
            account_blocks: &b_slice,
            momentum_store: store.clone(),
            chain: None,
            cache_at: None,
            canonical_base_plasma: const_canonical(21_000),
            params: &params,
        }
        .content(true)
        .unwrap_err();
        assert!(matches!(err, VerifierError::MFusionPriceMismatch { .. }));
        assert!(is_validation_error(&err));

        // Work price mismatch
        let mut m_wp = base_m.clone();
        m_wp.next_work_price = 2_000;
        let err = RawMomentumCheck {
            momentum: &m_wp,
            account_blocks: &b_slice,
            momentum_store: store.clone(),
            chain: None,
            cache_at: None,
            canonical_base_plasma: const_canonical(21_000),
            params: &params,
        }
        .content(true)
        .unwrap_err();
        assert!(matches!(err, VerifierError::MWorkPriceMismatch { .. }));
        assert!(is_validation_error(&err));

        // Block price too small
        let mut cheap = block;
        cheap.fused_plasma = 1;
        cheap.hash = cheap.compute_hash();
        let cheap_slice = vec![cheap];
        let m_cheap = NomMomentum {
            content: headers_of(&cheap_slice),
            ..base_m
        };
        let err = RawMomentumCheck {
            momentum: &m_cheap,
            account_blocks: &cheap_slice,
            momentum_store: store,
            chain: None,
            cache_at: None,
            canonical_base_plasma: const_canonical(21_000),
            params: &params,
        }
        .content(true)
        .unwrap_err();
        assert_eq!(err, VerifierError::MBlockPriceTooSmall);
        assert!(is_validation_error(&err));

        // Contract block cap exceeded
        let mut c_blocks = Vec::new();
        let mut c_headers = Vec::new();
        for i in 0u8..3 {
            let mut c_block = AccountBlock {
                address: LIQUIDITY_CONTRACT,
                height: (i + 1) as u64,
                ..Default::default()
            };
            c_block.hash = c_block.compute_hash();
            let h = c_block.hash;
            c_blocks.push(c_block);
            c_headers.push(AccountHeader {
                address: LIQUIDITY_CONTRACT,
                hash_height: HashHeight {
                    hash: h,
                    height: (i + 1) as u64,
                },
            });
        }
        let m_cap = NomMomentum {
            version: 2,
            next_fusion_price: 1_000,
            next_work_price: 1_000,
            content: MomentumContent(c_headers),
            ..Default::default()
        };
        let cap_store = make_dp_momentum_store(
            default_prev_momentum(),
            PlasmaVariables {
                max_base_plasma_in_momentum: 2 * EMBEDDED_SIMPLE_PLASMA,
                fused_plasma_target: 21_000,
                pow_plasma_target: 21_000,
                max_price_change_percent: 10,
                price_change_denominator: 20,
            },
        );
        let err = RawMomentumCheck {
            momentum: &m_cap,
            account_blocks: &c_blocks,
            momentum_store: cap_store,
            chain: None,
            cache_at: None,
            canonical_base_plasma: panic_canonical("embedded blocks must not be priced"),
            params: &params,
        }
        .content(true)
        .unwrap_err();
        assert_eq!(err, VerifierError::MContractBlocksTooMany);
        assert!(is_validation_error(&err));
    }

    /// The verdicts go-zenon-v1 `VerifyMomentum` gives on content that fails more than one check.
    #[test]
    fn content_verdicts_match_go_zenon_v1() {
        type Alter = fn(&mut AccountBlock);
        let params = ProtocolParams::default();
        let store = make_dp_momentum_store(default_prev_momentum(), default_dp_vars());
        let user = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let plasma: CanonicalBasePlasmaFunc = Arc::new(|_, block| {
            if block.to_address == PLASMA_CONTRACT {
                return Err(VerifierError::Other("method not found in the abi".into()));
            }
            Ok(21_000)
        });

        let no_method = || VerifierError::Other("method not found in the abi".into());
        let price = |have| VerifierError::MFusionPriceMismatch { have, want: 7 };
        const UNKNOWN: HashHeight = HashHeight {
            hash: Hash::ZERO,
            height: 99,
        };
        let gap: Alter = |b| b.height = 5;
        let cheap: Alter = |b| b.fused_plasma = 1;
        let long_signature: Alter = |b| b.signature = vec![0; 65];
        let to_contract: Alter = |b| b.to_address = PLASMA_CONTRACT;
        let unknown: Alter = |b| b.momentum_acknowledged = UNKNOWN;
        let other_hash: Alter = |b| b.momentum_acknowledged.hash = Hash::new(b"other");
        let none: Alter = |b| b.momentum_acknowledged = HashHeight::ZERO;
        let receive: Alter = |b| {
            b.block_type = BLOCK_TYPE_CONTRACT_RECEIVE;
            b.address = PLASMA_CONTRACT;
        };
        let plasma_fields: Alter = |b| {
            b.base_plasma = 7;
            b.total_plasma = 9;
        };

        enum Want {
            Valid,
            Verdict(VerifierError),
        }
        use Want::{Valid, Verdict};
        let uncommitted = |err| Verdict(uncommitted_body_error(err));
        let missing = || VerifierError::MStaleAcknowledgementMissing;
        // Name, changes covered by the block hash, changes made under it, right prices, verdict.
        type Case = (&'static str, Vec<Alter>, Vec<Alter>, bool, Want);
        let cases: Vec<Case> = vec![
            ("valid", vec![], vec![], true, Valid),
            (
                "unknown acknowledged",
                vec![unknown],
                vec![],
                true,
                Verdict(missing()),
            ),
            (
                "other acknowledged hash",
                vec![other_hash],
                vec![],
                true,
                Verdict(missing()),
            ),
            (
                "nothing acknowledged",
                vec![none],
                vec![],
                true,
                Verdict(missing()),
            ),
            (
                "unknown, price too small",
                vec![unknown, cheap],
                vec![],
                true,
                Verdict(missing()),
            ),
            (
                "unknown, gap",
                vec![unknown, gap],
                vec![],
                true,
                Verdict(missing()),
            ),
            (
                "unknown, tampered",
                vec![],
                vec![unknown],
                true,
                uncommitted(missing()),
            ),
            (
                "receive, unknown",
                vec![receive, unknown],
                vec![],
                true,
                Valid,
            ),
            (
                "price too small, gap",
                vec![cheap, gap],
                vec![],
                true,
                Verdict(VerifierError::MBlockPriceTooSmall),
            ),
            (
                "price too small, tampered",
                vec![],
                vec![cheap],
                true,
                uncommitted(VerifierError::MBlockPriceTooSmall),
            ),
            (
                "wrong price, gap",
                vec![gap],
                vec![],
                false,
                Verdict(price(1_000)),
            ),
            (
                "wrong price, tampered",
                vec![],
                vec![long_signature],
                false,
                uncommitted(price(1_000)),
            ),
            (
                "gap",
                vec![gap],
                vec![],
                true,
                Verdict(VerifierError::AbPreviousMissing),
            ),
            (
                "gap, tampered",
                vec![gap],
                vec![long_signature],
                true,
                uncommitted(VerifierError::AbPreviousMissing),
            ),
            (
                "method not found",
                vec![to_contract],
                vec![],
                true,
                Verdict(no_method()),
            ),
            (
                "method not found, tampered",
                vec![to_contract],
                vec![long_signature],
                true,
                uncommitted(no_method()),
            ),
            ("plasma altered", vec![], vec![plasma_fields], true, Valid),
        ];
        for (name, committed, tampered, right_price, want) in cases {
            let mut block = AccountBlock {
                version: 1,
                chain_identifier: 1,
                block_type: BLOCK_TYPE_USER_SEND,
                address: user,
                height: 1,
                momentum_acknowledged: acknowledged(),
                fused_plasma: 21_000,
                ..Default::default()
            };
            committed.iter().for_each(|alter| alter(&mut block));
            block.hash = block.compute_hash();
            let content = headers_of(std::slice::from_ref(&block));
            tampered.iter().for_each(|alter| alter(&mut block));
            let momentum = NomMomentum {
                version: 2,
                content,
                next_fusion_price: if right_price { 1_000 } else { 7 },
                next_work_price: 1_000,
                ..Default::default()
            };
            let want = match want {
                Valid => Ok(()),
                Verdict(err) => Err(err),
            };
            assert_eq!(
                content_verdict(
                    &momentum,
                    &[block],
                    &store,
                    Arc::clone(&plasma),
                    &params,
                    true
                ),
                want,
                "{name}"
            );
        }
    }

    /// go-zenon-v1 `VerifyMomentum`, step 10: a stale and an unknown momentum are refused, and what
    /// this node can't read is no verdict.
    #[test]
    fn acknowledgement_recency_matches_go_zenon_v1() {
        struct ActiveFrom(u64, HashHeight);
        impl CacheReader for ActiveFrom {
            fn identifier(&self) -> HashHeight {
                self.1
            }
            fn get_stake_beneficial_amount(&self, _: Address) -> Result<U256, ChainError> {
                unreachable!()
            }
            fn get_chain_plasma(&self, _: Address) -> Result<U256, ChainError> {
                unreachable!()
            }
            fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
                if self.1.height == 6 {
                    return Err(ChainError::Other("no longer there".into()));
                }
                Ok(self.1.height >= self.0)
            }
        }

        let params = ProtocolParams::default();
        let user = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let mut store = MomentumStore::new(Some(TestGenesis::new(1)), MemKv::new());
        let mut ids = vec![HashHeight::ZERO];
        for height in 1..=9 {
            let mut momentum = NomMomentum {
                height,
                previous_hash: ids[height as usize - 1].hash,
                ..default_prev_momentum()
            };
            momentum.hash = momentum.compute_hash();
            store
                .set_frontier(momentum.identifier(), &momentum.serialize().unwrap())
                .unwrap();
            ids.push(momentum.identifier());
        }
        // Enforced from 4 by its own record. The cache knows it from 5, when it was recorded.
        Spork {
            id: params.spork_ids.dynamic_plasma.spork_id,
            activated: true,
            enforcement_height: 4,
            ..Default::default()
        }
        .save(&mut store.account_storage_mut(SPORK_CONTRACT))
        .unwrap();
        let store = MomentumStore::new(Some(TestGenesis::new(1)), Arc::new(store.into_inner()));
        let cache_at: CacheStoreAt = Arc::new(|id: HashHeight| {
            (id.height != 7).then(|| Arc::new(ActiveFrom(5, id)) as Arc<dyn CacheReader>)
        });

        let other_hash = HashHeight::new(Hash::new(b"other"), 8);
        let above = HashHeight::new(Hash::new(b"above"), 10);
        let verdict = |acknowledged: HashHeight, address: Address| {
            let acknowledging = |momentum_acknowledged, address| AccountBlock {
                address,
                momentum_acknowledged,
                ..Default::default()
            };
            RawMomentumCheck {
                momentum: &default_prev_momentum(),
                account_blocks: &[
                    acknowledging(ids[9], user),
                    acknowledging(acknowledged, address),
                ],
                momentum_store: store.clone(),
                chain: None,
                cache_at: Some(Arc::clone(&cache_at)),
                canonical_base_plasma: panic_canonical("only recency is checked"),
                params: &params,
            }
            .acknowledgement_recency()
        };
        let stale = || Err(VerifierError::MStaleAcknowledgement);
        let missing = || Err(VerifierError::MStaleAcknowledgementMissing);
        for (acknowledged, want) in [
            (ids[9], Ok(())),
            (ids[8], Ok(())),
            (ids[5], Ok(())),
            (ids[4], stale()),
            (ids[3], stale()),
            (ids[1], stale()),
            (other_hash, missing()),
            (above, missing()),
        ] {
            assert_eq!(verdict(acknowledged, user), want, "{acknowledged:?}");
            assert_eq!(verdict(acknowledged, PLASMA_CONTRACT), Ok(()));
        }
        for unreadable in [ids[6], ids[7]] {
            let err = verdict(unreadable, user).unwrap_err();
            assert!(err.is_internal() && !is_validation_error(&err), "got {err}");
        }
    }

    /// go-zenon-v1 `VerifyDetailedContentMatch`: a list of blocks the content does not name is
    /// blamed on the body, before its size is looked at.
    #[test]
    fn content_mismatch_is_blamed_on_the_body() {
        let params = ProtocolParams::default();
        let store = make_dp_momentum_store(default_prev_momentum(), default_dp_vars());
        let blocks = [
            make_large_block(PLASMA_CONTRACT, 5 * 1024 * 1024),
            make_large_block(LIQUIDITY_CONTRACT, 5 * 1024 * 1024),
        ];
        let momentum = NomMomentum {
            content: headers_of(&blocks[..1]),
            ..Default::default()
        };
        for is_dp_active in [false, true] {
            let err = content_verdict(
                &momentum,
                &blocks,
                &store,
                panic_canonical("blocks do not match the content"),
                &params,
                is_dp_active,
            )
            .unwrap_err();
            assert!(
                err.is_uncommitted_body() && !is_validation_error(&err),
                "{err}"
            );
        }
    }

    /// Port of go-zenon-v1 `TestP4_Iter4_Finding1_V1PriceFieldsMarkedBodyDeliveryError`: the hash
    /// of a version 1 momentum covers its data but not its prices.
    #[test]
    fn version_1_prices_are_blamed_on_the_body() {
        let params = ProtocolParams::default();
        let honest = NomMomentum {
            version: 1,
            chain_identifier: 1,
            height: 2,
            previous_hash: Hash::new(b"previous"),
            timestamp_unix: 10,
            ..Default::default()
        };
        let store = make_dp_momentum_store(
            NomMomentum {
                hash: honest.previous_hash,
                ..default_prev_momentum()
            },
            default_dp_vars(),
        );
        let verdict = |momentum: &NomMomentum| {
            RawMomentumCheck {
                momentum,
                account_blocks: &[],
                momentum_store: store.clone(),
                chain: None,
                cache_at: None,
                canonical_base_plasma: const_canonical(21_000),
                params: &params,
            }
            .all()
        };
        assert_eq!(verdict(&honest), Ok(()));
        for (fusion, work) in [(1, 0), (0, 1), (1_000, 1_000)] {
            let altered = NomMomentum {
                next_fusion_price: fusion,
                next_work_price: work,
                ..honest.clone()
            };
            assert_eq!(altered.compute_hash(), honest.compute_hash());
            assert_eq!(
                verdict(&altered),
                Err(uncommitted_body_error(VerifierError::MDataMustBeZero)),
                "prices {fusion}, {work}"
            );
        }
        let with_data = NomMomentum {
            data: vec![1],
            ..honest.clone()
        };
        assert_ne!(with_data.compute_hash(), honest.compute_hash());
        assert_eq!(verdict(&with_data), Err(VerifierError::MDataMustBeZero));
    }

    /// The verdicts of go-zenon-v1 `verifyPerAddressContiguity`, below and at the height the
    /// contract-receive rules start.
    #[test]
    fn contiguity_matches_go_zenon_v1() {
        const RULES_FROM: u64 = 100;
        let params = ProtocolParams {
            contract_receive_rules_enforcement_height: RULES_FROM,
            ..ProtocolParams::default()
        };
        let c = PLASMA_CONTRACT;
        let alice = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let carol = Address::parse("z1qqmqp40duzvtxvg7dwxph7724mq63t3mru297p").unwrap();
        let z = Hash::ZERO;
        let other = Hash::new(b"other");

        let hashed = |mut b: AccountBlock| {
            b.hash = b.compute_hash();
            b
        };
        let user = |address, amount: i64, height, previous_hash| {
            hashed(AccountBlock {
                block_type: BLOCK_TYPE_USER_SEND,
                address,
                amount: WireInt::from(amount),
                height,
                previous_hash,
                ..Default::default()
            })
        };
        let send = |address, amount: i64, height, previous_hash| {
            hashed(AccountBlock {
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                ..user(address, amount, height, previous_hash)
            })
        };
        let with = |block: AccountBlock, descendants: &[&AccountBlock]| {
            let descendants: Vec<_> = descendants.iter().map(|&d| d.clone()).collect();
            hashed(AccountBlock {
                descendant_blocks: descendants.into(),
                ..block
            })
        };
        let recv = |height, previous_hash, descendants: &[&AccountBlock]| {
            let receive = AccountBlock {
                block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
                ..user(c, 0, height, previous_hash)
            };
            with(receive, descendants)
        };

        // alice's chain ends with u1, carol and the contracts have none.
        let u1 = user(alice, 1, 1, z);
        let store = {
            let base = make_dp_momentum_store(default_prev_momentum(), default_dp_vars());
            let mut store = MomentumStore::new(
                Some(TestGenesis::new(1)),
                Arc::unwrap_or_clone(base.into_inner()),
            );
            store
                .account_store_mut(alice)
                .set_frontier(u1.identifier(), &u1.serialize().unwrap())
                .unwrap();
            MomentumStore::new(Some(TestGenesis::new(1)), Arc::new(store.into_inner()))
        };
        let u2 = user(alice, 2, 2, u1.hash);
        let d1 = send(c, 40, 1, z);
        let d2 = send(c, 60, 2, d1.hash);
        let r1 = recv(1, z, &[]);
        let r3 = recv(3, d2.hash, &[&d1, &d2]);

        let ok = || Ok(());
        let gap = || Err(VerifierError::AbPreviousMissing);
        let no_height = || Err(VerifierError::AbMHeightMissing);
        let extra = || Err(VerifierError::AbDescendantMustBeZero);
        let d_gap = || Err(descendant_verify_error(VerifierError::AbPreviousMissing));
        let d_no_height = || Err(descendant_verify_error(VerifierError::AbMHeightMissing));

        type Verdict = Result<(), VerifierError>;
        let mut cases: Vec<(&str, Vec<AccountBlock>, Verdict, Verdict)> = Vec::new();
        let mut same = |name, blocks: Vec<AccountBlock>, verdict: Verdict| {
            cases.push((name, blocks, verdict.clone(), verdict));
        };
        same("next user block", vec![u2.clone()], ok());
        same(
            "two user blocks in order",
            vec![u2.clone(), user(alice, 3, 3, u2.hash)],
            ok(),
        );
        same("height gap", vec![user(alice, 2, 3, u1.hash)], gap());
        same("wrong previous hash", vec![user(alice, 2, 2, other)], gap());
        same(
            "two user blocks of one height",
            vec![u2.clone(), user(alice, 3, 2, u1.hash)],
            gap(),
        );
        same(
            "user blocks out of order",
            vec![user(alice, 3, 3, u2.hash), u2.clone()],
            gap(),
        );
        same(
            "first block of a new account",
            vec![user(carol, 1, 1, z)],
            ok(),
        );
        same(
            "second block of a new account",
            vec![user(carol, 1, 2, other)],
            gap(),
        );
        same("height zero", vec![user(alice, 1, 0, u1.hash)], no_height());
        same(
            "height zero on a new account",
            vec![user(carol, 1, 0, z)],
            no_height(),
        );
        same(
            "user send with a linking descendant",
            vec![with(user(alice, 3, 3, u2.hash), &[&u2])],
            extra(),
        );
        same(
            "user send with a descendant without a height",
            vec![with(u2.clone(), &[&user(alice, 3, 0, z)])],
            extra(),
        );
        same(
            "user receive with descendants",
            vec![with(
                AccountBlock {
                    block_type: BLOCK_TYPE_USER_RECEIVE,
                    ..user(alice, 0, 3, d1.hash)
                },
                &[&send(alice, 5, 2, u1.hash)],
            )],
            extra(),
        );
        same(
            "embedded contract send with a descendant",
            vec![with(send(c, 1, 9, other), &[&d1])],
            ok(),
        );
        same("receive without descendants", vec![r1.clone()], ok());
        same(
            "receive after its descendants",
            vec![d1.clone(), d2.clone(), r3.clone()],
            ok(),
        );
        same("receive alone", vec![r3.clone()], ok());
        same(
            "two receives of one contract",
            vec![d1.clone(), d2.clone(), r3.clone(), recv(4, r3.hash, &[])],
            ok(),
        );
        let after_r1 = send(c, 5, 2, r1.hash);
        same(
            "second receive with descendants",
            vec![r1.clone(), recv(3, after_r1.hash, &[&after_r1])],
            ok(),
        );
        same(
            "second receive on the wrong previous",
            vec![r3.clone(), recv(5, r3.hash, &[])],
            gap(),
        );
        same("receive of height zero", vec![recv(0, z, &[])], no_height());
        same(
            "unlinked embedded contract send",
            vec![send(c, 5, 77, other)],
            ok(),
        );
        same(
            "embedded contract send of height zero",
            vec![send(c, 5, 0, z)],
            ok(),
        );
        same(
            "contract send at a user address",
            vec![send(alice, 5, 77, other)],
            gap(),
        );
        let linking = send(alice, 5, 2, u1.hash);
        same(
            "linking contract send at a user address",
            vec![linking.clone()],
            ok(),
        );
        same(
            "unlinked user send at an embedded address",
            vec![user(c, 5, 77, other)],
            gap(),
        );
        same(
            "contract receive with descendants at a user address",
            vec![with(
                AccountBlock {
                    address: alice,
                    ..recv(3, linking.hash, &[])
                },
                &[&linking],
            )],
            ok(),
        );
        let first_without_height = send(c, 5, 0, z);
        same(
            "first descendant without a height",
            vec![recv(1, first_without_height.hash, &[&first_without_height])],
            d_no_height(),
        );

        // Below the rules only the innermost first descendant links the receive.
        let unlinked = send(c, 5, 2, other);
        let after_gap = send(c, 5, 3, d1.hash);
        let without_height = send(c, 5, 0, d1.hash);
        let foreign_first = send(LIQUIDITY_CONTRACT, 5, 1, z);
        let foreign_second = send(LIQUIDITY_CONTRACT, 5, 2, d1.hash);
        let nests_d1 = with(send(c, 5, 2, d1.hash), &[&d1]);
        let nests_no_height = with(send(c, 5, 1, z), &[&first_without_height]);
        let r0 = recv(0, other, &[&d1]);
        cases.extend([
            (
                "receive of height zero after a descendant",
                vec![recv(0, d1.hash, &[&d1])],
                ok(),
                no_height(),
            ),
            (
                "receive not after its last descendant",
                vec![recv(9, d2.hash, &[&d1, &d2])],
                ok(),
                gap(),
            ),
            (
                "receive with another previous hash",
                vec![recv(3, other, &[&d1, &d2])],
                ok(),
                gap(),
            ),
            (
                "first descendant not on the frontier",
                vec![recv(3, unlinked.hash, &[&unlinked])],
                gap(),
                d_gap(),
            ),
            (
                "gap between descendants",
                vec![recv(4, after_gap.hash, &[&d1, &after_gap])],
                ok(),
                d_gap(),
            ),
            (
                "second descendant without a height",
                vec![recv(1, without_height.hash, &[&d1, &without_height])],
                ok(),
                d_no_height(),
            ),
            (
                "first descendant of another address",
                vec![recv(2, foreign_first.hash, &[&foreign_first])],
                ok(),
                d_gap(),
            ),
            (
                "second descendant of another address",
                vec![recv(3, foreign_second.hash, &[&d1, &foreign_second])],
                ok(),
                d_gap(),
            ),
            (
                "nested descendant on the frontier",
                vec![recv(3, nests_d1.hash, &[&nests_d1])],
                ok(),
                d_gap(),
            ),
            (
                "nested descendant without a height",
                vec![recv(2, nests_no_height.hash, &[&nests_no_height])],
                d_no_height(),
                ok(),
            ),
            (
                "receive on one of height zero",
                vec![r0.clone(), recv(1, r0.hash, &[])],
                ok(),
                no_height(),
            ),
        ]);

        for (name, blocks, below, at) in cases {
            for (height, want) in [(RULES_FROM - 1, below), (RULES_FROM, at)] {
                let momentum = NomMomentum {
                    height,
                    content: headers_of(&blocks),
                    ..Default::default()
                };
                let got = content_verdict(
                    &momentum,
                    &blocks,
                    &store,
                    panic_canonical("no dynamic plasma"),
                    &params,
                    false,
                );
                assert_eq!(got, want, "{name}, height {height}");
            }
        }
    }

    /// go-zenon-v1 `wrapIfBodyTampered`: looks at each block and one level of descendants.
    #[test]
    fn body_tampered_looks_at_hashes_and_key_sizes() {
        type Alter = fn(&mut AccountBlock);
        let send = |height: u64| {
            let mut b = AccountBlock {
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                address: PLASMA_CONTRACT,
                height,
                ..Default::default()
            };
            b.hash = b.compute_hash();
            b
        };
        let mut inner = send(1);
        inner.descendant_blocks = vec![send(9)].into();
        inner.hash = inner.compute_hash();
        let mut block = AccountBlock {
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: PLASMA_CONTRACT,
            height: 2,
            descendant_blocks: vec![inner].into(),
            public_key: vec![1; 32],
            signature: vec![1; 64],
            ..Default::default()
        };
        block.hash = block.compute_hash();

        assert!(!body_tampered(&[]));
        let cases: [(&str, Alter, bool); 12] = [
            ("nothing", |_| {}, false),
            ("changes hash", |b| b.changes_hash = Hash::new(b"c"), false),
            ("plasma", |b| b.total_plasma = 7, false),
            ("other key", |b| b.public_key = vec![2; 32], false),
            ("other signature", |b| b.signature = vec![2; 64], false),
            ("hashed field", |b| b.fused_plasma = 7, true),
            ("hash", |b| b.hash = Hash::new(b"h"), true),
            ("long key", |b| b.public_key = vec![1; 33], true),
            ("long signature", |b| b.signature = vec![1; 65], true),
            ("descendant", |b| b.descendant_blocks[0].height = 5, true),
            (
                "long descendant signature",
                |b| b.descendant_blocks[0].signature = vec![1; 65],
                true,
            ),
            (
                "nested descendant",
                |b| b.descendant_blocks[0].descendant_blocks[0].height = 5,
                false,
            ),
        ];
        for (name, alter, want) in cases {
            let mut altered = block.clone();
            alter(&mut altered);
            assert_eq!(body_tampered(&[block.clone(), altered]), want, "{name}");
        }
    }

    #[test]
    fn momentum_timestamp_and_static_checks() {
        let prev_frontier = NomMomentum {
            height: 1,
            timestamp_unix: 1_000,
            ..Default::default()
        };
        let prev_store = make_dp_momentum_store(prev_frontier, PlasmaVariables::default());
        let now = unix_secs_to_system_time(2_000);

        let missing = NomMomentum {
            timestamp_unix: 0,
            ..Default::default()
        };
        assert_eq!(
            momentum_timestamp_at(&missing, &prev_store, now),
            Err(VerifierError::MTimestampMissing)
        );

        let future = NomMomentum {
            timestamp_unix: 2_011,
            ..Default::default()
        };
        assert_eq!(
            momentum_timestamp_at(&future, &prev_store, now),
            Err(VerifierError::MTimestampInTheFuture)
        );

        let not_inc = NomMomentum {
            timestamp_unix: 1_000,
            ..Default::default()
        };
        assert_eq!(
            momentum_timestamp_at(&not_inc, &prev_store, now),
            Err(VerifierError::MTimestampNotIncreasing)
        );

        let ok_ts = NomMomentum {
            timestamp_unix: 2_010,
            ..Default::default()
        };
        assert!(momentum_timestamp_at(&ok_ts, &prev_store, now).is_ok());

        // Static momentum checks: hash, signature, public key, and PR #350 bad pubkey lengths.
        let seed = [0x42u8; 32];
        let mut m = NomMomentum {
            version: 1,
            chain_identifier: 1,
            height: 2,
            timestamp_unix: 1_500,
            ..Default::default()
        };
        m.hash = m.compute_hash();
        m.public_key = ed25519_public_key(&seed).to_vec();
        m.signature = ed25519_sign(&seed, m.hash.bytes()).to_vec();
        assert!(momentum_static(Some(&m)).is_ok());

        let mut bad_hash = m.clone();
        bad_hash.hash = Hash::new(b"wrong");
        assert_eq!(
            momentum_static(Some(&bad_hash)),
            Err(VerifierError::MHashInvalid)
        );

        let mut no_sig = m.clone();
        no_sig.signature.clear();
        assert_eq!(
            momentum_static(Some(&no_sig)),
            Err(VerifierError::MSignatureMissing)
        );

        let mut no_pk = m.clone();
        no_pk.public_key.clear();
        assert_eq!(
            momentum_static(Some(&no_pk)),
            Err(VerifierError::MPublicKeyMissing)
        );

        let mut wrong_sig = m.clone();
        wrong_sig.signature[0] ^= 0xff;
        assert_eq!(
            momentum_static(Some(&wrong_sig)),
            Err(VerifierError::MSignatureInvalid)
        );

        // Upstream PR #350: malformed Ed25519 public-key lengths (1, 31, 33, 64 bytes) are
        // deterministic wire validation errors (`MSignatureInvalid`), not `Internal`.
        for bad_len in [1usize, 31, 33, 64] {
            let mut bad_pk_len = m.clone();
            bad_pk_len.public_key = vec![0xaa; bad_len];
            let err = momentum_static(Some(&bad_pk_len)).unwrap_err();
            assert_eq!(
                err,
                VerifierError::MSignatureInvalid,
                "bad pubkey len {bad_len} must classify as MSignatureInvalid"
            );
            assert!(
                is_validation_error(&err),
                "bad pubkey len {bad_len} must be a validation error"
            );
            assert!(
                !err.is_internal(),
                "bad pubkey len {bad_len} must not be classified as internal"
            );
        }

        // PreverifiedMomentum static parity across valid and every malformed variant (precedence).
        for variant in [
            m.clone(),
            bad_hash.clone(),
            no_sig.clone(),
            no_pk.clone(),
            wrong_sig.clone(),
            {
                let mut both_bad = bad_hash.clone();
                both_bad.signature.clear();
                both_bad.public_key.clear();
                both_bad
            },
            {
                let mut bad_pk_len = m.clone();
                bad_pk_len.public_key = vec![0xaa; 31];
                bad_pk_len
            },
        ] {
            let pre = PreverifiedMomentum::preverify(DetailedMomentum {
                momentum: variant.clone(),
                account_blocks: Vec::new(),
            });
            assert_eq!(
                momentum_static_with_preverified(Some(&variant), Some(&pre)),
                momentum_static(Some(&variant)),
                "PreverifiedMomentum must match serial momentum_static verbatim"
            );
        }

        // go-zenon-v1 compares whole unsigned seconds, so a timestamp past `i64::MAX` is far in
        // the future rather than negative. The cached `timestamp` plays no part.
        for ts_unix in [2_011, (1 << 63) - 1, 1 << 63, u64::MAX] {
            let mut m = NomMomentum {
                timestamp_unix: ts_unix,
                ..Default::default()
            };
            for cached in [None, Some(unix_secs_to_system_time(2_005))] {
                m.timestamp = cached;
                assert_eq!(
                    momentum_timestamp_at(&m, &prev_store, now),
                    Err(VerifierError::MTimestampInTheFuture),
                    "timestamp_unix {ts_unix}, cached {cached:?}"
                );
            }
        }
        for millis in [0, 500, 999] {
            let now = now + std::time::Duration::from_millis(millis);
            let mut m = NomMomentum {
                timestamp_unix: 2_010,
                timestamp: Some(unix_secs_to_system_time(9_999)),
                ..Default::default()
            };
            assert_eq!(momentum_timestamp_at(&m, &prev_store, now), Ok(()));
            m.timestamp_unix = 2_011;
            assert_eq!(
                momentum_timestamp_at(&m, &prev_store, now),
                Err(VerifierError::MTimestampInTheFuture)
            );
        }

        // Regression (#222 #2): RawMomentumCheck::timestamp() uses self.params.clock, not wall time.
        let future_clock_secs: i64 = 4_102_444_800; // 2100-01-01T00:00:00Z
        let clock = Arc::new(MockClock::from_unix(future_clock_secs));
        let params = ProtocolParams::alphanet().with_clock(clock);
        let prev_2100 = make_dp_momentum_store(
            NomMomentum {
                height: 1,
                timestamp_unix: (future_clock_secs - 10) as u64,
                ..Default::default()
            },
            PlasmaVariables::default(),
        );
        let valid_2100 = NomMomentum {
            timestamp_unix: (future_clock_secs + 5) as u64,
            timestamp: None,
            ..Default::default()
        };
        assert!(RawMomentumCheck {
            momentum: &valid_2100,
            account_blocks: &[],
            momentum_store: prev_2100.clone(),
            chain: None,
            cache_at: None,
            canonical_base_plasma: const_canonical(21_000),
            params: &params,
        }
        .timestamp()
        .is_ok());

        let too_far_2100 = NomMomentum {
            timestamp_unix: (future_clock_secs + 11) as u64,
            timestamp: None,
            ..Default::default()
        };
        assert_eq!(
            RawMomentumCheck {
                momentum: &too_far_2100,
                account_blocks: &[],
                momentum_store: prev_2100,
                chain: None,
                cache_at: None,
                canonical_base_plasma: const_canonical(21_000),
                params: &params,
            }
            .timestamp(),
            Err(VerifierError::MTimestampInTheFuture)
        );
    }
}
