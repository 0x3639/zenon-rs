//! Momentum and momentum-transaction verification (`verifier/momentum.go`).
//!
//! 1:1 port of Go `verifier/momentum.go`, `verifier/momentum_test.go`,
//! `verifier/momentum_content_bound_test.go`, and `verifier/momentum_dp_verdicts_test.go`,
//! including the `plasma-dp-price-skipped` bend-fault hook gated strictly behind
//! `#[cfg(feature = "bend-faults")]`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use zenon_abi::constants::ACCOUNT_BLOCK_BASE_PLASMA;
use zenon_abi::definition::PlasmaVariables;
use zenon_chain::store::Momentum;
use zenon_chain::{is_acknowledgement_rejection, AcknowledgementRequirement, CacheStoreAt, Chain};
use zenon_common::db::{patch_hash, Patch};
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{is_embedded_address, Address, BasePlasma, HashHeight};
use zenon_consensus::Consensus;
use zenon_nom::{AccountBlock, DetailedMomentum, Momentum as NomMomentum, MomentumTransaction};
use zenon_pow::dp;
use zenon_wallet::verify_signature;

use crate::bend_faults;

use super::errors::{internal_error, VerifierError};

/// Cumulative protobuf-serialized size limit for all account blocks in a momentum's content
/// (`verifier.MaxMomentumContentBytes = 8 MiB`).
pub const MAX_MOMENTUM_CONTENT_BYTES: usize = 8 * 1024 * 1024;

/// Recomputes an account block's canonical base plasma against chain state
/// (`verifier.CanonicalBasePlasmaFunc`).
pub type CanonicalBasePlasmaFunc =
    Arc<dyn Fn(Option<&dyn Chain>, &AccountBlock) -> Result<u64, VerifierError> + Send + Sync>;

/// Momentum verifier interface (`verifier.MomentumVerifier`).
pub trait MomentumVerifier: Send + Sync {
    /// Checks momentum fields, dynamic-plasma pricing, content consistency, and acknowledgement
    /// recency. Rejects height-1 genesis momentums.
    fn momentum(&self, detailed: &DetailedMomentum) -> Result<(), VerifierError>;

    /// Validates `changes_hash`, `hash`, Ed25519 signature, and elected consensus producer.
    fn momentum_transaction(&self, transaction: &MomentumTransaction) -> Result<(), VerifierError>;
}

/// Concrete [`MomentumVerifier`] implementation (`verifier.momentumVerifier`).
pub struct MomentumVerifierImpl {
    chain: Arc<dyn Chain>,
    consensus: Option<Arc<dyn Consensus>>,
    canonical_base_plasma: CanonicalBasePlasmaFunc,
    params: Arc<ProtocolParams>,
}

/// Constructs a [`MomentumVerifierImpl`] with default Alphanet [`ProtocolParams`]
/// (`verifier.NewMomentumVerifier`).
pub fn new_momentum_verifier(
    chain: Arc<dyn Chain>,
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
    chain: Arc<dyn Chain>,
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
    fn get_context(&self, momentum: &NomMomentum) -> Result<Arc<dyn Momentum>, VerifierError> {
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
        RawMomentumCheck {
            momentum: &detailed.momentum,
            account_blocks: &detailed.account_blocks,
            momentum_store,
            chain: Some(Arc::clone(&self.chain)),
            canonical_base_plasma: Arc::clone(&self.canonical_base_plasma),
            params: Arc::clone(&self.params),
        }
        .all()
    }

    fn momentum_transaction(&self, transaction: &MomentumTransaction) -> Result<(), VerifierError> {
        MomentumTxCheck {
            transaction,
            consensus: self.consensus.as_deref(),
        }
        .all()
    }
}

/// Go `time/time.go` `unixToInternal`: seconds between `0001-01-01T00:00:00Z` and Unix epoch
/// `(1969*365 + 1969/4 - 1969/100 + 1969/400) * 86400`.
const UNIX_TO_GO_INTERNAL: i64 = 62_135_596_800;

/// Converts signed Unix seconds into Go `time.Time`'s internal seconds field using exact
/// signed 64-bit wrapping arithmetic (`time.Unix(sec, 0)`).
#[inline]
const fn unix_to_go_internal(unix_secs: i64) -> i64 {
    unix_secs.wrapping_add(UNIX_TO_GO_INTERNAL)
}

/// Splits a [`SystemTime`] into `(unix_secs, subsec_nanos)` matching Go `time.Unix(sec, nsec)`
/// without overflowing on `UNIX_EPOCH - 2^63s` (`i64::MIN`) in debug builds.
fn system_time_to_unix_parts(t: SystemTime) -> (i64, u32) {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(err) => {
            let d = err.duration();
            let secs = d.as_secs() as i64;
            if d.subsec_nanos() == 0 {
                (secs.wrapping_neg(), 0)
            } else {
                (
                    secs.wrapping_neg().wrapping_sub(1),
                    1_000_000_000 - d.subsec_nanos(),
                )
            }
        }
    }
}

/// Verifies a candidate momentum's timestamp against wall time (`+10s` allowance) and strictly
/// increasing relative to `previous_store`'s frontier (`verifier.MomentumTimestamp`).
pub fn momentum_timestamp(
    momentum: &NomMomentum,
    previous_store: &dyn Momentum,
) -> Result<(), VerifierError> {
    momentum_timestamp_at(momentum, previous_store, SystemTime::now())
}

/// Deterministic variant of [`momentum_timestamp`] accepting an explicit `now` timestamp.
pub fn momentum_timestamp_at(
    momentum: &NomMomentum,
    previous_store: &dyn Momentum,
    now: SystemTime,
) -> Result<(), VerifierError> {
    let (ts_unix, ts_nanos) = match momentum.timestamp {
        Some(ts) => system_time_to_unix_parts(ts),
        None => (momentum.timestamp_unix as i64, 0),
    };
    if ts_unix == 0 {
        return Err(VerifierError::MTimestampMissing);
    }
    let (now_unix, now_nanos) = system_time_to_unix_parts(now);
    let ts_internal = unix_to_go_internal(ts_unix);
    let limit_internal = unix_to_go_internal(now_unix).wrapping_add(10);
    if (ts_internal, ts_nanos) > (limit_internal, now_nanos) {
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
pub fn max_momentum_content(momentum_store: &dyn Momentum) -> Result<u64, VerifierError> {
    max_momentum_content_with_params(momentum_store, &ProtocolParams::default())
}

/// Parameterized variant of [`max_momentum_content`] using per-instance [`ProtocolParams`].
pub fn max_momentum_content_with_params(
    momentum_store: &dyn Momentum,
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

struct RawMomentumCheck<'a> {
    momentum: &'a NomMomentum,
    account_blocks: &'a [AccountBlock],
    momentum_store: Arc<dyn Momentum>,
    chain: Option<Arc<dyn Chain>>,
    canonical_base_plasma: CanonicalBasePlasmaFunc,
    params: Arc<ProtocolParams>,
}

impl RawMomentumCheck<'_> {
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
        momentum_timestamp_at(
            self.momentum,
            &*self.momentum_store,
            self.params.clock.now(),
        )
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
            let serialized = block.serialize().map_err(internal_error)?;
            total = total.saturating_add(serialized.len());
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
                    let canonical = (self.canonical_base_plasma)(self.chain.as_deref(), block)?;
                    let mut priced = block.clone();
                    priced.base_plasma = canonical;
                    if !plasma.valid_price(&priced)
                        && !bend_faults::is_fault_armed(bend_faults::PLASMA_DP_PRICE_SKIPPED)
                    {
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
        let cache_at: Option<CacheStoreAt> = self.chain.as_ref().map(|c| {
            let chain = Arc::clone(c);
            Arc::new(move |id: HashHeight| chain.get_cache_store(id)) as CacheStoreAt
        });
        let requirement = AcknowledgementRequirement::new(
            Some(Arc::clone(&self.momentum_store)),
            cache_at,
            &self.params,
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
}

impl MomentumTxCheck<'_> {
    fn all(&self) -> Result<(), VerifierError> {
        self.changes_hash()?;
        momentum_static(Some(&self.transaction.momentum))?;
        self.producer()?;
        Ok(())
    }

    fn changes_hash(&self) -> Result<(), VerifierError> {
        let empty = Patch::new();
        let changes = self.transaction.changes.as_ref().unwrap_or(&empty);
        let computed = patch_hash(changes);
        if computed != self.transaction.momentum.changes_hash {
            tracing::info!(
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
/// Ed25519 signature verifies under `momentum.public_key` (`verifier.MomentumStatic`).
pub fn momentum_static(momentum: Option<&NomMomentum>) -> Result<(), VerifierError> {
    let Some(momentum) = momentum else {
        return Err(VerifierError::Other("missing momentum".into()));
    };
    if momentum.compute_hash() != momentum.hash {
        return Err(VerifierError::MHashInvalid);
    }
    if momentum.signature.is_empty() {
        return Err(VerifierError::MSignatureMissing);
    }
    if momentum.public_key.is_empty() {
        return Err(VerifierError::MPublicKeyMissing);
    }
    let verified = verify_signature(
        &momentum.public_key,
        momentum.hash.bytes(),
        &momentum.signature,
    )
    .map_err(|_| VerifierError::MSignatureInvalid)?;
    if !verified {
        return Err(VerifierError::MSignatureInvalid);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::SystemTime;

    use num_bigint::BigInt;
    use zenon_abi::constants::EMBEDDED_SIMPLE_PLASMA;
    use zenon_abi::definition::{PillarInfo, PlasmaVariables, Spork, TokenInfo};
    use zenon_chain::store::{Account, AccountMailbox, Genesis, Momentum};
    use zenon_chain::ChainError;
    use zenon_common::db::{Db, Patch};
    use zenon_common::types::{
        AccountHeader, Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail,
        ZenonTokenStandard, LIQUIDITY_CONTRACT, PLASMA_CONTRACT,
    };
    use zenon_nom::{
        AccountBlock, DetailedMomentum, Momentum as NomMomentum, MomentumContent,
        MomentumTransaction, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
        BLOCK_TYPE_USER_SEND,
    };

    use crate::verifier::is_validation_error;

    use super::*;

    struct StubMomentumStore {
        vars: PlasmaVariables,
    }

    impl Default for StubMomentumStore {
        fn default() -> Self {
            Self {
                vars: PlasmaVariables {
                    max_base_plasma_in_momentum: 1_000_000_000,
                    fused_plasma_target: 21_000,
                    pow_plasma_target: 21_000,
                    max_price_change_percent: 10,
                    price_change_denominator: 20,
                },
            }
        }
    }

    impl Genesis for StubMomentumStore {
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

    impl Momentum for StubMomentumStore {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
            Ok(None)
        }
        fn get_momentum_by_hash(&self, _: Hash) -> Result<Option<NomMomentum>, ChainError> {
            Ok(Some(NomMomentum {
                version: 1,
                ..Default::default()
            }))
        }
        fn get_momentum_by_height(&self, _: u64) -> Result<Option<NomMomentum>, ChainError> {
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
        fn get_account_block_by_hash(&self, _: Hash) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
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
        fn get_block_confirmation_height(&self, _: Hash) -> Result<u64, ChainError> {
            Ok(0)
        }
        fn get_all_defined_sporks(&self) -> Result<Vec<Spork>, ChainError> {
            Ok(Vec::new())
        }
        fn get_active_pillars(&self) -> Result<Vec<PillarInfo>, ChainError> {
            Ok(Vec::new())
        }
        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(false)
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_plasma_variables(&self) -> Result<PlasmaVariables, ChainError> {
            Ok(self.vars)
        }
        fn get_token_info_by_ts(&self, _: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
            unreachable!()
        }
        fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
            Ok(Vec::new())
        }
        fn get_account_store(&self, _: Address) -> Arc<dyn Account> {
            unreachable!()
        }
        fn get_account_db(&self, _: Address) -> Arc<dyn Db> {
            unreachable!()
        }
        fn get_account_mailbox(&self, _: Address) -> Arc<dyn AccountMailbox> {
            unreachable!()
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
            amount: BigInt::ZERO,
            ..Default::default()
        };
        let mut lo = 0usize;
        let mut hi = target_size;
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            block.data = vec![0u8; mid];
            let serialized = block.serialize().unwrap();
            if serialized.len() <= target_size {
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
            momentum_store: Arc::new(StubMomentumStore::default()),
            chain: None,
            canonical_base_plasma: const_canonical(21_000),
            params: Arc::new(ProtocolParams::default()),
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
            momentum_store: Arc::new(StubMomentumStore::default()),
            chain: None,
            canonical_base_plasma: const_canonical(21_000),
            params: Arc::new(ProtocolParams::default()),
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
            momentum_store: Arc::new(StubMomentumStore::default()),
            chain: None,
            canonical_base_plasma: const_canonical(21_000),
            params: Arc::new(ProtocolParams::default()),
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
            momentum_store: Arc::new(StubMomentumStore::default()),
            chain: None,
            canonical_base_plasma: const_canonical(21_000),
            params: Arc::new(ProtocolParams::default()),
        };
        assert!(rmv_addr.content(false).is_err());
    }

    #[test]
    fn content_forged_base_plasma_and_immutability_and_bounds() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let block_hash = Hash::new(b"block");
        let canonical = 21_000u64;
        let forged = 100_000u64;

        let config = StubMomentumStore::default().vars;
        let prev = NomMomentum {
            version: 1,
            ..Default::default()
        };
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
            momentum_store: Arc::new(StubMomentumStore::default()),
            chain: None,
            canonical_base_plasma: const_canonical(canonical),
            params: Arc::new(ProtocolParams::default()),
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
            momentum_store: Arc::new(StubMomentumStore::default()),
            chain: None,
            canonical_base_plasma: const_canonical(canonical),
            params: Arc::new(ProtocolParams::default()),
        };
        assert_eq!(rmv_honest.content(true), Ok(()));
        assert_eq!(blocks_forged[0].base_plasma, forged);

        // Oversized dynamic-plasma content rejected early
        let tiny_store = Arc::new(StubMomentumStore {
            vars: PlasmaVariables {
                max_base_plasma_in_momentum: 21_000,
                ..Default::default()
            },
        });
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
            canonical_base_plasma: panic_canonical("should not be called"),
            params: Arc::new(ProtocolParams::default()),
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
            momentum_store: Arc::new(StubMomentumStore::default()),
            chain: None,
            canonical_base_plasma: panic_canonical("embedded blocks must not be priced"),
            params: Arc::new(ProtocolParams::default()),
        };
        assert_eq!(rmv_emb.content(true), Ok(()));
    }

    #[test]
    fn content_byte_bound_exact_and_over() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();

        let small = vec![make_large_block(addr, 1024)];
        let dummy_m = NomMomentum::default();
        let rmv_small = RawMomentumCheck {
            momentum: &dummy_m,
            account_blocks: &small,
            momentum_store: Arc::new(StubMomentumStore::default()),
            chain: None,
            canonical_base_plasma: const_canonical(21_000),
            params: Arc::new(ProtocolParams::default()),
        };
        assert_eq!(rmv_small.content_byte_bound(), Ok(()));

        let big_pair = vec![
            make_large_block(addr, 5 * 1024 * 1024),
            make_large_block(addr, 5 * 1024 * 1024),
        ];
        let rmv_big = RawMomentumCheck {
            momentum: &dummy_m,
            account_blocks: &big_pair,
            momentum_store: Arc::new(StubMomentumStore::default()),
            chain: None,
            canonical_base_plasma: const_canonical(21_000),
            params: Arc::new(ProtocolParams::default()),
        };
        assert_eq!(
            rmv_big.content_byte_bound(),
            Err(VerifierError::MContentTooBig)
        );

        // Exact 8 MiB bound accepted; +1 byte rejected.
        let exact = make_exact_size_block(addr, MAX_MOMENTUM_CONTENT_BYTES);
        assert_eq!(exact.serialize().unwrap().len(), MAX_MOMENTUM_CONTENT_BYTES);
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
            momentum_store: Arc::new(StubMomentumStore::default()),
            chain: None,
            canonical_base_plasma: const_canonical(21_000),
            params: Arc::new(ProtocolParams::default()),
        };
        assert_eq!(rmv_exact.content(true), Ok(()));

        let mut over = exact;
        over.data.push(0x00);
        assert!(over.serialize().unwrap().len() > MAX_MOMENTUM_CONTENT_BYTES);
        let over_slice = vec![over];
        let rmv_over = RawMomentumCheck {
            momentum: &m_exact,
            account_blocks: &over_slice,
            momentum_store: Arc::new(StubMomentumStore::default()),
            chain: None,
            canonical_base_plasma: const_canonical(21_000),
            params: Arc::new(ProtocolParams::default()),
        };
        assert_eq!(rmv_over.content(true), Err(VerifierError::MContentTooBig));
        // Pre-DP skips byte bound
        assert_ne!(rmv_over.content(false), Err(VerifierError::MContentTooBig));
    }

    #[test]
    fn dp_verdicts_classification() {
        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let block = AccountBlock {
            address: addr,
            hash: Hash::new(b"dp-verdict-block"),
            height: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            fused_plasma: 1_000_000,
            token_standard: ZenonTokenStandard::ZERO,
            amount: BigInt::ZERO,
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
            momentum_store: Arc::new(StubMomentumStore::default()),
            chain: None,
            canonical_base_plasma: const_canonical(21_000),
            params: Arc::new(ProtocolParams::default()),
        };
        assert_eq!(rmv_ok.content(true), Ok(()));

        // Fusion price mismatch
        let mut m_fp = base_m.clone();
        m_fp.next_fusion_price = 2_000;
        let err = RawMomentumCheck {
            momentum: &m_fp,
            account_blocks: &b_slice,
            momentum_store: Arc::new(StubMomentumStore::default()),
            chain: None,
            canonical_base_plasma: const_canonical(21_000),
            params: Arc::new(ProtocolParams::default()),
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
            momentum_store: Arc::new(StubMomentumStore::default()),
            chain: None,
            canonical_base_plasma: const_canonical(21_000),
            params: Arc::new(ProtocolParams::default()),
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
            momentum_store: Arc::new(StubMomentumStore::default()),
            chain: None,
            canonical_base_plasma: const_canonical(21_000),
            params: Arc::new(ProtocolParams::default()),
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
        let cap_store = Arc::new(StubMomentumStore {
            vars: PlasmaVariables {
                max_base_plasma_in_momentum: 2 * EMBEDDED_SIMPLE_PLASMA,
                fused_plasma_target: 21_000,
                pow_plasma_target: 21_000,
                max_price_change_percent: 10,
                price_change_denominator: 20,
            },
        });
        let err = RawMomentumCheck {
            momentum: &m_cap,
            account_blocks: &c_blocks,
            momentum_store: cap_store,
            chain: None,
            canonical_base_plasma: panic_canonical("embedded blocks must not be priced"),
            params: Arc::new(ProtocolParams::default()),
        }
        .content(true)
        .unwrap_err();
        assert!(matches!(
            err,
            VerifierError::MContractBlocksTooMany { count: 3, max: 2 }
        ));
        assert!(is_validation_error(&err));
    }

    #[test]
    fn momentum_timestamp_and_static_checks() {
        use zenon_common::time::unix_secs_to_system_time;
        use zenon_wallet::KeyPair;

        struct FrontierOnlyStore {
            frontier: NomMomentum,
        }
        impl Genesis for FrontierOnlyStore {
            fn chain_identifier(&self) -> u64 {
                1
            }
            fn is_genesis_momentum(&self, _: Hash) -> bool {
                false
            }
            fn get_genesis_momentum(&self) -> NomMomentum {
                self.frontier.clone()
            }
            fn get_genesis_transaction(&self) -> MomentumTransaction {
                MomentumTransaction::new(self.frontier.clone(), Patch::new())
            }
            fn get_spork_address(&self) -> Option<Address> {
                None
            }
        }
        impl Momentum for FrontierOnlyStore {
            fn identifier(&self) -> HashHeight {
                self.frontier.identifier()
            }
            fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
                Ok(Some(self.frontier.clone()))
            }
            fn get_momentum_by_hash(&self, _: Hash) -> Result<Option<NomMomentum>, ChainError> {
                Ok(None)
            }
            fn get_momentum_by_height(&self, _: u64) -> Result<Option<NomMomentum>, ChainError> {
                Ok(None)
            }
            fn get_account_block(
                &self,
                _: AccountHeader,
            ) -> Result<Option<AccountBlock>, ChainError> {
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
                _: Hash,
            ) -> Result<Option<AccountBlock>, ChainError> {
                Ok(None)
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
            fn get_block_which_receives(
                &self,
                _: Hash,
            ) -> Result<Option<AccountBlock>, ChainError> {
                Ok(None)
            }
            fn get_block_confirmation_height(&self, _: Hash) -> Result<u64, ChainError> {
                Ok(0)
            }
            fn get_all_defined_sporks(&self) -> Result<Vec<Spork>, ChainError> {
                Ok(Vec::new())
            }
            fn get_active_pillars(&self) -> Result<Vec<PillarInfo>, ChainError> {
                Ok(Vec::new())
            }
            fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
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
            fn compute_pillar_delegations(
                &self,
            ) -> Result<Vec<PillarDelegationDetail>, ChainError> {
                Ok(Vec::new())
            }
            fn get_account_store(&self, _: Address) -> Arc<dyn Account> {
                unreachable!()
            }
            fn get_account_db(&self, _: Address) -> Arc<dyn Db> {
                unreachable!()
            }
            fn get_account_mailbox(&self, _: Address) -> Arc<dyn AccountMailbox> {
                unreachable!()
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

        // Timestamp checks against a frontier momentum at t = 1_000.
        let prev_store = FrontierOnlyStore {
            frontier: NomMomentum {
                height: 1,
                timestamp_unix: 1_000,
                ..Default::default()
            },
        };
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

        // Static momentum checks: hash, signature, public key, and invalid pubkey -> Internal.
        let kp = KeyPair::from_seed([0x42; 32]);
        let mut m = NomMomentum {
            version: 1,
            chain_identifier: 1,
            height: 2,
            timestamp_unix: 1_500,
            ..Default::default()
        };
        m.hash = m.compute_hash();
        m.public_key = kp.public_bytes().to_vec();
        m.signature = kp.sign(m.hash.bytes()).to_vec();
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
        // deterministic wire validation errors (`MSignatureInvalid`), not `Internal`, so the
        // protocol layer remembers rejected candidates and quarantines peers serving them.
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

        // Regression (F1 + F2): exact Go `time.Unix(sec, 0).After(now.Add(10s))` internal
        // wraparound parity across BOTH `timestamp: None` AND `ensure_cache()` (`Some(...)`),
        // with zero debug/release panic on `timestamp_unix == 1u64 << 63` (`i64::MIN`).
        let boundary_cases = [
            (
                9_223_371_974_719_179_007u64,
                Err(VerifierError::MTimestampInTheFuture),
            ),
            (9_223_371_974_719_179_008u64, Ok(())),
            ((1u64 << 63) - 1, Ok(())),
            (1u64 << 63, Ok(())),
            (u64::MAX, Ok(())),
        ];
        for (ts_unix, want) in boundary_cases {
            let mut m_none = NomMomentum {
                timestamp_unix: ts_unix,
                timestamp: None,
                ..Default::default()
            };
            assert_eq!(
                momentum_timestamp_at(&m_none, &prev_store, now),
                want,
                "timestamp=None for ts_unix={ts_unix}"
            );
            m_none.ensure_cache();
            assert!(m_none.timestamp.is_some());
            assert_eq!(
                momentum_timestamp_at(&m_none, &prev_store, now),
                want,
                "timestamp=Some (after ensure_cache) for ts_unix={ts_unix}"
            );
        }

        // Sub-second precision parity for `Timestamp.After(now.Add(10s))`.
        let now_half = UNIX_EPOCH + std::time::Duration::new(2_000, 500_000_000);
        let at_limit = NomMomentum {
            timestamp_unix: 2_010,
            timestamp: Some(UNIX_EPOCH + std::time::Duration::new(2_010, 500_000_000)),
            ..Default::default()
        };
        assert_eq!(
            momentum_timestamp_at(&at_limit, &prev_store, now_half),
            Ok(())
        );
        let past_limit = NomMomentum {
            timestamp_unix: 2_010,
            timestamp: Some(UNIX_EPOCH + std::time::Duration::new(2_010, 500_000_001)),
            ..Default::default()
        };
        assert_eq!(
            momentum_timestamp_at(&past_limit, &prev_store, now_half),
            Err(VerifierError::MTimestampInTheFuture)
        );

        // Regression (#222 #2): RawMomentumCheck::timestamp() uses self.params.clock, not wall time.
        let future_clock_secs: i64 = 4_102_444_800; // 2100-01-01T00:00:00Z
        let clock = Arc::new(zenon_common::time::MockClock::from_unix(future_clock_secs));
        let params = Arc::new(ProtocolParams::alphanet().with_clock(clock));
        let prev_2100: Arc<dyn Momentum> = Arc::new(FrontierOnlyStore {
            frontier: NomMomentum {
                height: 1,
                timestamp_unix: (future_clock_secs - 10) as u64,
                ..Default::default()
            },
        });
        let valid_2100 = NomMomentum {
            timestamp_unix: (future_clock_secs + 5) as u64,
            timestamp: None,
            ..Default::default()
        };
        assert!(RawMomentumCheck {
            momentum: &valid_2100,
            account_blocks: &[],
            momentum_store: Arc::clone(&prev_2100),
            chain: None,
            canonical_base_plasma: const_canonical(21_000),
            params: Arc::clone(&params),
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
                canonical_base_plasma: const_canonical(21_000),
                params,
            }
            .timestamp(),
            Err(VerifierError::MTimestampInTheFuture)
        );
    }
}
