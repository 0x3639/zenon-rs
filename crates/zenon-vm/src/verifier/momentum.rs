//! Momentum and momentum-transaction verification (`verifier/momentum.go`).
//!
//! 1:1 port of Go `verifier/momentum.go`, `verifier/momentum_test.go`,
//! `verifier/momentum_content_bound_test.go`, and `verifier/momentum_dp_verdicts_test.go`,
//! including concrete [`SealVerifier`] static seal delegation,
//! zero-allocation `proto_encoded_len()` byte-bound checking, and optional Stage-2
//! [`PreverifiedMomentum`] consultation.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use zenon_abi::constants::ACCOUNT_BLOCK_BASE_PLASMA;
use zenon_abi::definition::PlasmaVariables;
use zenon_chain::momentum::MomentumStore;
use zenon_chain::store::Genesis;
use zenon_chain::{is_acknowledgement_rejection, AcknowledgementRequirement, CacheStoreAt, Chain};
use zenon_common::crypto::ed25519_verify;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::KvRead;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{is_embedded_address, Address, BasePlasma, HashHeight};
use zenon_common::zinfo;
use zenon_consensus::seal_verifier::{SealError, SealVerifier};
use zenon_consensus::Consensus;
use zenon_nom::{AccountBlock, DetailedMomentum, Momentum as NomMomentum, MomentumTransaction};
use zenon_pow::dp;
use zenon_store::Patch;

use super::errors::{internal_error, VerifierError};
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
        let Some(momentum_store) = self.chain.get_momentum_store(momentum.previous()) else {
            return Err(VerifierError::MPreviousMissing);
        };
        Ok(momentum_store)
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
        .map_err(|e| VerifierError::Other(e.to_string()))?;
    if !is_dp_active {
        return Ok(params.max_account_blocks_in_momentum as u64);
    }
    let config = momentum_store
        .get_plasma_variables()
        .map_err(|e| VerifierError::Other(e.to_string()))?;
    Ok(max_content_under_plasma(&config))
}

#[inline]
fn max_content_under_plasma(config: &PlasmaVariables) -> u64 {
    config.max_base_plasma_in_momentum / ACCOUNT_BLOCK_BASE_PLASMA + dp::max_contract_blocks(config)
}

#[inline]
fn is_batched(block: &AccountBlock) -> bool {
    block.is_send_block() && is_embedded_address(block.address)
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
            .map_err(|e| VerifierError::Other(e.to_string()))?;

        self.chain_identifier()?;
        self.version(is_dp_active)?;
        self.timestamp()?;
        self.previous()?;
        self.data()?;
        self.next_fusion_price()?;
        self.next_work_price()?;
        self.content(is_dp_active)?;
        self.acknowledgement_recency(self.account_blocks)?;
        Ok(())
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
        let previous = self
            .momentum_store
            .get_frontier_momentum()
            .map_err(internal_error)?
            .ok_or_else(|| internal_error("previous momentum store has no frontier"))?;
        if self.momentum.previous() != previous.identifier() {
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
            return Err(VerifierError::MDataMustBeZero);
        } else if self.momentum.version >= 2
            && self.momentum.next_fusion_price < dp::MIN_RESOURCE_PRICE
        {
            return Err(VerifierError::MMinimumValueInvalid);
        }
        Ok(())
    }

    fn next_work_price(&self) -> Result<(), VerifierError> {
        if self.momentum.version == 1 && self.momentum.next_work_price != 0 {
            return Err(VerifierError::MDataMustBeZero);
        } else if self.momentum.version >= 2
            && self.momentum.next_work_price < dp::MIN_RESOURCE_PRICE
        {
            return Err(VerifierError::MMinimumValueInvalid);
        }
        Ok(())
    }

    fn content_byte_bound(&self) -> Result<(), VerifierError> {
        let mut total: usize = 0;
        for block in self.account_blocks {
            total = total.saturating_add(block.proto_encoded_len());
            if total > MAX_MOMENTUM_CONTENT_BYTES {
                return Err(VerifierError::MContentTooBig);
            }
        }
        Ok(())
    }

    fn content(&self, is_dp_active: bool) -> Result<(), VerifierError> {
        let mut config: Option<PlasmaVariables> = None;
        let max_content = if is_dp_active {
            let vars = self
                .momentum_store
                .get_plasma_variables()
                .map_err(|e| VerifierError::Other(e.to_string()))?;
            let bound = max_content_under_plasma(&vars);
            config = Some(vars);
            bound
        } else {
            self.params.max_account_blocks_in_momentum as u64
        };

        if (self.momentum.content.len() as u64) > max_content {
            return Err(VerifierError::MContentTooBig);
        }

        if is_dp_active {
            self.content_byte_bound()?;
        }

        let mut blocks_lookup: HashMap<HashHeight, &AccountBlock> =
            HashMap::with_capacity(self.account_blocks.len());
        for block in self.account_blocks {
            let identifier = block.identifier();
            if blocks_lookup.insert(identifier, block).is_some() {
                return Err(VerifierError::Other(format!(
                    "duplicate prefetched account-block: {identifier:?}"
                )));
            }
        }

        if blocks_lookup.len() != self.momentum.content.len() {
            return Err(VerifierError::Other(
                "momentum content size is different than the size of the prefetched account-blocks"
                    .into(),
            ));
        }

        let mut ordered_blocks: Vec<&AccountBlock> =
            Vec::with_capacity(self.momentum.content.len());
        for header in self.momentum.content.iter() {
            let identifier = header.identifier();
            let Some(block) = blocks_lookup.remove(&identifier) else {
                return Err(VerifierError::Other(
                    "content header has no matching account-block".into(),
                ));
            };
            if block.address != header.address {
                return Err(VerifierError::Other(
                    "content header has no matching account-block".into(),
                ));
            }
            ordered_blocks.push(block);
        }
        if !blocks_lookup.is_empty() {
            return Err(VerifierError::Other(
                "prefetched account-blocks contain entries not referenced by momentum content"
                    .into(),
            ));
        }

        if is_dp_active {
            let config = config.expect("plasma config loaded when DP is active");
            let previous_momentum = self
                .momentum_store
                .get_momentum_by_hash(self.momentum.previous_hash)
                .map_err(|e| VerifierError::Other(e.to_string()))?
                .ok_or(VerifierError::MPreviousMissing)?;

            let plasma = dp::DynamicPlasma::new(&previous_momentum, config);
            let mut contract_block_count: u64 = 0;
            let mut base_plasma = BasePlasma::new(0, 0);

            for &block in &ordered_blocks {
                if is_embedded_address(block.address) {
                    contract_block_count += 1;
                    if contract_block_count > plasma.max_contract_blocks_in_momentum() {
                        return Err(VerifierError::MContractBlocksTooMany {
                            count: contract_block_count,
                            max: plasma.max_contract_blocks_in_momentum(),
                        });
                    }
                } else {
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

        // Verify per-account chain continuity across headers in content order.
        let mut heads: HashMap<Address, HashHeight> = HashMap::new();
        for (index, header) in self.momentum.content.iter().enumerate() {
            let previous = if let Some(&prev) = heads.get(&header.address) {
                prev
            } else {
                let past_frontier = self
                    .momentum_store
                    .get_frontier_account_block(header.address)
                    .map_err(internal_error)?;
                match past_frontier {
                    None => HashHeight::ZERO,
                    Some(b) => b.identifier(),
                }
            };

            let block = ordered_blocks[index];
            if is_batched(block) {
                continue;
            }

            if block.previous() != previous {
                return Err(VerifierError::Other(format!(
                    "gap in previous Expected {:?} but got {:?}",
                    previous,
                    block.previous()
                )));
            }

            heads.insert(header.address, block.identifier());
        }

        Ok(())
    }

    fn acknowledgement_recency(&self, blocks: &[AccountBlock]) -> Result<(), VerifierError> {
        let requirement = AcknowledgementRequirement::new(
            Some(self.momentum_store.clone()),
            self.cache_at.clone(),
            self.params,
        )
        .map_err(internal_error)?;
        if let Some(mut req) = requirement {
            for block in blocks {
                if let Err(err) = req.check(block) {
                    if is_acknowledgement_rejection(&err) {
                        return Err(VerifierError::MStaleAcknowledgement {
                            header: format!("{:?}", block.header()),
                            detail: err.to_string(),
                        });
                    }
                    return Err(internal_error(err));
                }
            }
        }
        Ok(())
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
        return Err(VerifierError::Other("missing momentum".into()));
    };
    let Some(pre) = preverified else {
        return SealVerifier::verify_static_seal(momentum).map_err(|err| match err {
            SealError::HashInvalid { .. } => VerifierError::MHashInvalid,
            SealError::SignatureMissing => VerifierError::MSignatureMissing,
            SealError::PublicKeyMissing => VerifierError::MPublicKeyMissing,
            SealError::SignatureInvalid => VerifierError::MSignatureInvalid,
            SealError::ProducerInvalid { .. } => VerifierError::MProducerInvalid,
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
    use zenon_abi::definition::PlasmaVariables;
    use zenon_chain::momentum::MomentumStore;
    use zenon_chain::store::Genesis;
    use zenon_common::crypto::{ed25519_public_key, ed25519_sign};
    use zenon_common::math::WireInt;
    use zenon_common::storage::MemKv;
    use zenon_common::time::{unix_secs_to_system_time, MockClock};
    use zenon_common::types::{
        AccountHeader, Address, Hash, HashHeight, ZenonTokenStandard, LIQUIDITY_CONTRACT,
        PLASMA_CONTRACT,
    };
    use zenon_nom::{
        AccountBlock, DetailedMomentum, Momentum as NomMomentum, MomentumContent,
        MomentumTransaction, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
        BLOCK_TYPE_USER_SEND,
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
            Err(VerifierError::MContentTooBig)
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
        assert_eq!(rmv_over.content(true), Err(VerifierError::MContentTooBig));
        // Pre-DP skips byte bound
        assert_ne!(rmv_over.content(false), Err(VerifierError::MContentTooBig));
    }

    #[test]
    fn dp_verdicts_classification() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let params = ProtocolParams::default();
        let store = make_dp_momentum_store(default_prev_momentum(), default_dp_vars());
        let block = AccountBlock {
            address: addr,
            hash: Hash::new(b"dp-verdict-block"),
            height: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            fused_plasma: 1_000_000,
            token_standard: ZenonTokenStandard::ZERO,
            amount: WireInt::zero(),
            ..Default::default()
        };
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
        let cheap_slice = vec![cheap];
        let err = RawMomentumCheck {
            momentum: &base_m,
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
            let h = Hash::new(&[b'e', b'0' + i]);
            c_blocks.push(AccountBlock {
                address: LIQUIDITY_CONTRACT,
                hash: h,
                height: (i + 1) as u64,
                ..Default::default()
            });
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
        assert!(matches!(
            err,
            VerifierError::MContractBlocksTooMany { count: 3, max: 2 }
        ));
        assert!(is_validation_error(&err));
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
