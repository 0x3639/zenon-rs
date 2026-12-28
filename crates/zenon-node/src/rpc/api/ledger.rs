//! `"ledger"` JSON-RPC namespace (`rpc/api/ledger.go`).

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use zenon_abi::constants::ERR_DATA_NON_EXISTENT;
use zenon_abi::definition::{get_token_info, DefinitionError, Spork};
use zenon_chain::account::AccountStore;
use zenon_chain::{
    AdmissionAttempt, AdmissionWaitPolicy, Chain, ChainError, Genesis as _, ParkSlots,
    PoolAccountStore, PriceGrace, MAX_ADMISSION_REORG_WAIT,
};
use zenon_common::cancel::CancellationToken;
use zenon_common::math::WireInt;
use zenon_common::storage::KvRead;
use zenon_common::time::unix_secs_to_system_time;
use zenon_common::types::{is_embedded_address, Address, Hash, ZenonTokenStandard, TOKEN_CONTRACT};
use zenon_nom::AccountBlock as NomAccountBlock;
use zenon_vm::{VerifierError, VmExecError};

use crate::rpc::api::block_param::parse_block_param;
use crate::rpc::api::errors::{
    check_height_and_count, check_page_size, err_embedded_address_not_allowed,
    err_unreceived_offset_too_big,
};
use crate::rpc::api::ledger_types::{
    detailed_momentums_by_height, ledger_account_blocks_to_rpc, ledger_momentum_to_rpc,
    ledger_token_info_to_rpc, momentums_by_height, momentums_by_page, AccountBlock,
    AccountBlockList, AccountInfo, BalanceInfo, BlockFormatter, DetailedMomentum,
    DetailedMomentumList, LedgerReads, Momentum, MomentumList, DETAILED_MOMENTUMS_BYTE_BUDGET,
};
use crate::rpc::api::oversized::OversizedMomentums;
use crate::rpc::api::utils::{
    check_token_id_valid, get_range, newest_page, FrontierStore, RPC_MAX_COUNT_SIZE,
    RPC_MAX_PAGE_SIZE,
};
use crate::rpc::server::{
    decode_arg, decode_params, RpcCallError, RpcContext, RpcService, ServiceBuilder,
};
use crate::zenon::Zenon;

/// Limits specific to `ledger.getUnreceivedBlocksByAddress`.
pub const UNRECEIVED_MAX_PAGE_SIZE: u32 = 50;
/// The first `page_index * page_size` that is refused.
pub const UNRECEIVED_MAX_OFFSET: u64 = 10_000;

/// Confirmed account blocks to read before asking again whether the client still waits for them.
const BLOCKS_PER_READ: u64 = 64;

/// Seconds between Go's zero time and the Unix epoch. `time.Unix` adds them to its argument, so
/// a timestamp within this distance of `i64::MAX` wraps around to a time before the epoch.
const GO_ZERO_TIME_TO_UNIX: i64 = 62_135_596_800;

/// Publishes that may wait for a reorg to end at the same time (`DefaultMaxParkedPublishes`).
pub const MAX_PARKED_PUBLISHES: usize = 64;

/// How long publishes wait for a momentum reorg (`publishAdmissionLimits`), so that a slow one
/// can neither outlive the client's request nor tie up every RPC worker.
struct PublishLimits {
    max_wait: Duration,
    park_slots: ParkSlots,
}

/// The confirmed blocks for the `count` heights from `first` on, and then the pending ones of
/// `store` at these heights. Where the confirmed chain has gaps, later blocks fill them.
pub(super) fn read_account_blocks<C: KvRead, S: KvRead>(
    ctx: &RpcContext,
    confirmed: &AccountStore<C>,
    store: &AccountStore<S>,
    first: u64,
    count: u64,
) -> Result<Vec<NomAccountBlock>, RpcCallError> {
    debug_assert!(first >= 1, "no block has height 0");
    let failed = |err: ChainError| RpcCallError::from_display(err);
    let mut blocks = Vec::new();
    if count == 0 {
        return Ok(blocks);
    }
    // All bounds are heights that are read, because nothing is above the greatest one.
    let newest = confirmed.identifier().map_err(failed)?.height;
    let mut height = first;
    let mut left = match newest.checked_sub(first) {
        Some(more) => count.min(more.saturating_add(1)),
        None => 0,
    };
    while left > 0 {
        ctx.check()?;
        let wanted = left.min(BLOCKS_PER_READ);
        let part = confirmed.more_by_height(height, wanted).map_err(failed)?;
        left -= part.len() as u64;
        let next = match part.last() {
            Some(last) if part.len() as u64 == wanted => last.height.checked_add(1),
            _ => None,
        };
        blocks.extend(part);
        let Some(next) = next else { break };
        height = next;
    }
    let last = store.identifier().map_err(failed)?.height;
    let last = last.min(first.saturating_add(count - 1));
    if let Some(pending) = newest.checked_add(1) {
        for height in first.max(pending)..=last {
            ctx.check()?;
            blocks.extend(store.by_height(height).map_err(failed)?);
        }
    }
    Ok(blocks)
}

/// Implements the `"ledger"` JSON-RPC namespace.
pub struct LedgerApi {
    z: Arc<dyn Zenon>,
    chain: Arc<Chain>,
    detailed_momentums_byte_budget: usize,
    oversized: Arc<OversizedMomentums<(DetailedMomentum, usize)>>,
    /// The call being served: long reads end with it.
    ctx: RpcContext,
    publish_limits: Arc<PublishLimits>,
}

impl LedgerApi {
    pub fn new(z: Arc<dyn Zenon>) -> Self {
        let chain = z.chain();
        Self {
            z,
            chain,
            detailed_momentums_byte_budget: DETAILED_MOMENTUMS_BYTE_BUDGET,
            oversized: Arc::default(),
            ctx: RpcContext::default(),
            publish_limits: Arc::new(PublishLimits {
                max_wait: MAX_ADMISSION_REORG_WAIT,
                park_slots: ParkSlots::new(MAX_PARKED_PUBLISHES),
            }),
        }
    }

    fn momentum_store(&self) -> Result<FrontierStore, RpcCallError> {
        self.chain
            .get_frontier_momentum_store()
            .ok_or_else(|| RpcCallError::default_code("momentum pool closed"))
    }

    /// The blocks that [`read_account_blocks`] finds for `store`, as they are answered.
    fn account_blocks_from<S: KvRead>(
        &self,
        frontier: &FrontierStore,
        store: &AccountStore<S>,
        first: u64,
        count: u64,
    ) -> Result<Vec<AccountBlock>, RpcCallError> {
        let confirmed = frontier.account_store(store.address());
        let blocks = read_account_blocks(&self.ctx, &confirmed, store, first, count)?;
        ledger_account_blocks_to_rpc(&self.ctx, frontier, &blocks)
    }

    /// `address` at `frontier`, with the pending blocks that follow what is confirmed there.
    fn account_store(
        &self,
        frontier: &FrontierStore,
        address: Address,
    ) -> Result<PoolAccountStore, RpcCallError> {
        self.chain
            .get_account_store_over(frontier, address)
            .map_err(RpcCallError::from_display)
    }

    #[cfg(test)]
    pub fn with_publish_limits(mut self, max_wait: Duration, max_parked: usize) -> Self {
        self.publish_limits = Arc::new(PublishLimits {
            max_wait,
            park_slots: ParkSlots::new(max_parked),
        });
        self
    }

    #[cfg(test)]
    pub fn with_detailed_budget(mut self, budget: usize) -> Self {
        self.detailed_momentums_byte_budget = budget;
        self
    }

    pub fn with_context(mut self, ctx: RpcContext) -> Self {
        self.ctx = ctx;
        self
    }

    #[cfg(test)]
    pub fn with_chain(mut self, chain: Arc<Chain>) -> Self {
        self.chain = chain;
        self
    }

    /// `ledger.string` (exposed in Go because `LedgerApi.String()` is an exported method).
    pub fn string_name(&self) -> &'static str {
        "LedgerApi"
    }

    /// `ledger.publishRawTransaction`. Stops waiting when `cancel` fires.
    pub fn publish_raw_transaction(
        &self,
        cancel: &CancellationToken,
        block: &NomAccountBlock,
    ) -> Result<(), RpcCallError> {
        let policy = AdmissionWaitPolicy {
            max_wait: self.publish_limits.max_wait,
            park_slots: Some(&self.publish_limits.park_slots),
            cancel: Some(cancel),
        };
        self.chain
            .admit_account_block(policy, |attempt| Ok(self.publish_attempt(attempt, block)))
            .unwrap_or_else(|err: ChainError| Err(self.publish_error(block, &err)))
    }

    /// One attempt of a publish (`publishRawTransactionAttempt`). Everything the answer depends
    /// on is read in here, so that nothing seen in the middle of a reorg reaches the client.
    fn publish_attempt(
        &self,
        attempt: &AdmissionAttempt<'_>,
        block: &NomAccountBlock,
    ) -> Result<(), RpcCallError> {
        let store = self.momentum_store()?;
        let node_chain_id = store
            .get_frontier_momentum()
            .ok()
            .flatten()
            .map(|momentum| momentum.chain_identifier)
            .filter(|&id| id != 0)
            .unwrap_or_else(|| self.chain.chain_identifier());
        if block.chain_identifier != 0 && block.chain_identifier != node_chain_id {
            return Err(RpcCallError::default_code(format!(
                "the block has a different network Id ({}) from the node ({node_chain_id})",
                block.chain_identifier
            )));
        }
        if is_embedded_address(block.address) {
            return Err(err_embedded_address_not_allowed().into());
        }
        if check_token_id_valid(&self.chain, &store, Some(block.token_standard)).is_err() {
            return Err(RpcCallError::default_code("data non existent"));
        }

        // The node's single shared supervisor (no per-transaction VM supervisor allocation).
        let transaction = self
            .z
            .supervisor()
            .apply_block(&mut block.copy())
            .map_err(|err| match err {
                VmExecError::Verifier(VerifierError::AbMaStale) => {
                    self.stale_acknowledgement_error(block)
                }
                VmExecError::Chain(err) => self.publish_error(block, &err),
                err => RpcCallError::from_display(err),
            })?;
        match attempt.insert("ledger - publish", transaction, PriceGrace::Strict) {
            Ok(()) => {
                // As the client sent it, not as it was executed (`DisseminateBlock`).
                if let Some(protocol) = self.z.protocol() {
                    protocol.broadcast_account_block(block);
                }
                Ok(())
            }
            // Submitted before: nothing to do, and peers have it.
            Err(ChainError::BlockAlreadyInPool) => Ok(()),
            Err(err) => Err(self.publish_error(block, &err)),
        }
    }

    /// What a client is told about `err` (`formatPublishTxError`).
    fn publish_error(&self, block: &NomAccountBlock, err: &ChainError) -> RpcCallError {
        if err.is_stale_momentum_acknowledged() {
            self.stale_acknowledgement_error(block)
        } else if err.is_momentum_acknowledged_not_canonical() {
            RpcCallError::from_display(VerifierError::AbMaMissing)
        } else if matches!(err, ChainError::MomentumPoolClosed) {
            RpcCallError::default_code("momentum pool closed")
        } else if matches!(err, ChainError::AdmissionCancelled) {
            self.ctx.end()
        } else if matches!(err, ChainError::AdmissionCancelledDuringReorg) {
            let reorg = ChainError::AdmissionReorgInProgress;
            RpcCallError::default_code(format!("{reorg}\n{}", self.ctx.end()))
        } else {
            RpcCallError::from_display(err)
        }
    }

    /// The sporks in force at the published frontier (`MomentumStore.EnforcedSporks`). The spork
    /// index can be ahead of it, or on another branch.
    fn enforced_sporks(&self) -> Option<Vec<Spork>> {
        let store = self.chain.get_frontier_momentum_store()?;
        store.get_enforced_sporks().ok()
    }

    /// Names the spork that the block's acknowledged momentum predates.
    fn stale_acknowledgement_error(&self, block: &NomAccountBlock) -> RpcCallError {
        let text = VerifierError::AbMaStale;
        let acknowledged = block.momentum_acknowledged.height;
        let enforced = self.enforced_sporks().unwrap_or_default();
        let offending = enforced
            .iter()
            .rev()
            .filter(|spork| acknowledged <= 1 || acknowledged < spork.enforcement_height)
            // The first of several enforced at the same height.
            .max_by_key(|spork| spork.enforcement_height)
            .or_else(|| {
                let index = self.chain.spork_index();
                enforced
                    .iter()
                    .find(|spork| !index.is_spork_active(&spork.id, acknowledged))
            })
            .or(enforced.first());
        RpcCallError::default_code(match offending {
            Some(spork) => format!("{text} (spork {})", spork.id),
            None => text.to_string(),
        })
    }

    /// `ledger.getUnconfirmedBlocksByAddress`
    pub fn get_unconfirmed_blocks_by_address(
        &self,
        address: Address,
        page_index: u32,
        page_size: u32,
    ) -> Result<AccountBlockList, RpcCallError> {
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;

        // As in go-zenon-v1 the pool comes second. What a rollback gives back to it in between is
        // listed with the confirmations that it has in `store`.
        let store = self.momentum_store()?;
        let uncommitted = self
            .chain
            .get_uncommitted_account_blocks_by_address(address);
        let (start, end) = get_range(page_index, page_size, uncommitted.len() as u32);
        Ok(AccountBlockList {
            list: ledger_account_blocks_to_rpc(&self.ctx, &store, &uncommitted[start..end])?,
            count: uncommitted.len(),
            more: false,
        })
    }

    /// `ledger.getFrontierAccountBlock`
    pub fn get_frontier_account_block(
        &self,
        address: Address,
    ) -> Result<Option<AccountBlock>, RpcCallError> {
        let store = self.momentum_store()?;
        // As in go-zenon-v1 the newest block there is by now, which `store` may not have yet.
        let account_store = self.chain.get_account_store_for_readers(address);
        let block = account_store
            .frontier()
            .map_err(RpcCallError::from_display)?;
        Ok(block.map(|block| BlockFormatter::new(&store).format(&block)))
    }

    /// `ledger.getAccountBlockByHash`
    pub fn get_account_block_by_hash(
        &self,
        block_hash: Hash,
    ) -> Result<Option<AccountBlock>, RpcCallError> {
        let store = self.momentum_store()?;
        let block = store
            .get_account_block_by_hash(block_hash)
            .map_err(RpcCallError::from_display)?;
        Ok(block.map(|block| BlockFormatter::new(&store).format(&block)))
    }

    /// `ledger.getAccountBlocksByHeight`
    pub fn get_account_blocks_by_height(
        &self,
        address: Address,
        height: u64,
        count: u64,
    ) -> Result<AccountBlockList, RpcCallError> {
        check_height_and_count(height, count, RPC_MAX_COUNT_SIZE)?;

        let frontier = self.momentum_store()?;
        let store = self.account_store(&frontier, address)?;
        let total = store.identifier().map_err(RpcCallError::from_display)?;
        Ok(AccountBlockList {
            list: self.account_blocks_from(&frontier, &store, height, count)?,
            count: total.height as usize,
            more: false,
        })
    }

    /// `ledger.getAccountBlocksByPage`
    pub fn get_account_blocks_by_page(
        &self,
        address: Address,
        page_index: u32,
        page_size: u32,
    ) -> Result<AccountBlockList, RpcCallError> {
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;

        let frontier = self.momentum_store()?;
        let store = self.account_store(&frontier, address)?;
        let total = store.identifier().map_err(RpcCallError::from_display)?;
        let page = newest_page(total.height, page_index, page_size);
        let first = *page.start();
        let count = page.count() as u64;
        let mut list = self.account_blocks_from(&frontier, &store, first, count)?;
        list.reverse();
        Ok(AccountBlockList {
            list,
            count: total.height as usize,
            more: first > 1,
        })
    }

    /// `ledger.getAccountInfoByAddress`
    pub fn get_account_info_by_address(
        &self,
        address: Address,
    ) -> Result<AccountInfo, RpcCallError> {
        let store = self.momentum_store()?;
        let account_store = self.account_store(&store, address)?;
        let frontier_block = account_store
            .frontier()
            .map_err(RpcCallError::from_display)?;
        let total_num = frontier_block.as_ref().map(|b| b.height).unwrap_or(0);

        let balance_map = account_store
            .get_balance_map()
            .map_err(RpcCallError::from_display)?;
        let tokens = self.account_store(&store, TOKEN_CONTRACT)?;
        let mut balance_info_map = BTreeMap::new();
        for (zts, balance) in balance_map {
            if zts == ZenonTokenStandard::ZERO {
                continue;
            }
            let token_info = match get_token_info(&tokens.storage(), zts) {
                Ok(info) => ledger_token_info_to_rpc(&info),
                Err(DefinitionError::Vm(ERR_DATA_NON_EXISTENT)) => continue,
                Err(e) => return Err(e.into()),
            };
            balance_info_map.insert(
                zts,
                BalanceInfo {
                    token_info: Some(token_info),
                    balance: WireInt::from_u256(balance),
                },
            );
        }

        Ok(AccountInfo {
            address,
            account_height: total_num,
            balance_info_map,
        })
    }

    /// `ledger.getUnreceivedBlocksByAddress`
    pub fn get_unreceived_blocks_by_address(
        &self,
        address: Address,
        page_index: u32,
        page_size: u32,
    ) -> Result<AccountBlockList, RpcCallError> {
        self.get_unreceived_blocks_by_address_with(
            address,
            page_index,
            page_size,
            || {
                self.chain
                    .get_uncommitted_account_blocks_by_address(address)
            },
            || self.momentum_store(),
        )
    }

    /// [`LedgerApi::get_unreceived_blocks_by_address`] over explicit reads, made only once the
    /// parameters are valid. The pool is read first: a receive that is committed in between is
    /// then missing from the mailbox as well.
    pub fn get_unreceived_blocks_by_address_with<M: LedgerReads>(
        &self,
        address: Address,
        page_index: u32,
        page_size: u32,
        uncommitted: impl FnOnce() -> Vec<NomAccountBlock>,
        pin_momentum: impl FnOnce() -> Result<M, RpcCallError>,
    ) -> Result<AccountBlockList, RpcCallError> {
        check_page_size(page_size, UNRECEIVED_MAX_PAGE_SIZE)?;
        let start = u64::from(page_index) * u64::from(page_size);
        if start >= UNRECEIVED_MAX_OFFSET {
            return Err(err_unreceived_offset_too_big().into());
        }
        let end = start + u64::from(page_size);

        let received: HashSet<Hash> = uncommitted()
            .iter()
            .flat_map(|b| std::iter::once(b).chain(&b.descendant_blocks))
            .map(|b| b.from_block_hash)
            .collect();
        let store = pin_momentum()?;

        let mut total = 0u64;
        let mut page = Vec::new();
        let mut ended = Ok(());
        store
            .for_each_unreceived(address, &mut |hash| {
                // go-zenon-v1 always counts to the end.
                ended = self.ctx.check_reader();
                if ended.is_err() {
                    return Ok(false);
                }
                if !received.contains(&hash) {
                    if (start..end).contains(&total) {
                        page.push(hash);
                    }
                    total += 1;
                }
                Ok(true)
            })
            .map_err(RpcCallError::from_display)?;
        ended?;

        let mut formatter = BlockFormatter::new(&store);
        let mut list = Vec::with_capacity(page.len());
        for hash in page {
            self.ctx.check()?;
            // A send that cannot be read is left out of the page but still counted. No block
            // received the others yet, so there is no paired block to look for.
            if let Ok(Some(block)) = store.get_account_block_by_hash(hash) {
                list.push(formatter.enrich(&block, None));
            }
        }
        Ok(AccountBlockList {
            list,
            count: total as usize,
            more: page_size > 0 && end < total,
        })
    }

    /// `ledger.getFrontierMomentum`
    pub fn get_frontier_momentum(&self) -> Result<Option<Momentum>, RpcCallError> {
        let store = self.momentum_store()?;
        let m = store
            .get_frontier_momentum()
            .map_err(RpcCallError::from_display)?;
        Ok(m.map(ledger_momentum_to_rpc))
    }

    /// `ledger.getMomentumBeforeTime`
    pub fn get_momentum_before_time(
        &self,
        timestamp: i64,
    ) -> Result<Option<Momentum>, RpcCallError> {
        if timestamp <= 0 || timestamp.checked_add(GO_ZERO_TIME_TO_UNIX).is_none() {
            return Ok(None);
        }
        let store = self.momentum_store()?;
        let target = unix_secs_to_system_time(timestamp);
        let m = store
            .get_momentum_before_time(target)
            .map_err(RpcCallError::from_display)?;
        Ok(m.map(ledger_momentum_to_rpc))
    }

    /// `ledger.getMomentumByHash`
    pub fn get_momentum_by_hash(&self, hash: Hash) -> Result<Option<Momentum>, RpcCallError> {
        let store = self.momentum_store()?;
        let m = store
            .get_momentum_by_hash(hash)
            .map_err(RpcCallError::from_display)?;
        Ok(m.map(ledger_momentum_to_rpc))
    }

    /// `ledger.getMomentumsByHeight`
    pub fn get_momentums_by_height(
        &self,
        height: u64,
        count: u64,
    ) -> Result<MomentumList, RpcCallError> {
        check_height_and_count(height, count, RPC_MAX_COUNT_SIZE)?;

        momentums_by_height(&self.ctx, &self.momentum_store()?, height, count)
    }

    /// `ledger.getMomentumsByPage`
    pub fn get_momentums_by_page(
        &self,
        page_index: u32,
        page_size: u32,
    ) -> Result<MomentumList, RpcCallError> {
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;

        momentums_by_page(&self.ctx, &self.momentum_store()?, page_index, page_size)
    }

    /// `ledger.getDetailedMomentumsByHeight`
    pub fn get_detailed_momentums_by_height(
        &self,
        height: u64,
        count: u64,
    ) -> Result<DetailedMomentumList, RpcCallError> {
        check_height_and_count(height, count, RPC_MAX_COUNT_SIZE)?;
        detailed_momentums_by_height(
            &self.ctx,
            &self.momentum_store()?,
            &self.oversized,
            height,
            count,
            self.detailed_momentums_byte_budget,
        )
    }
}

impl RpcService for LedgerApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let z = Arc::clone(&self.z);
        let budget = self.detailed_momentums_byte_budget;
        let oversized = Arc::clone(&self.oversized);
        let publish_limits = Arc::clone(&self.publish_limits);
        let make = move |ctx| LedgerApi {
            chain: z.chain(),
            z: Arc::clone(&z),
            detailed_momentums_byte_budget: budget,
            oversized: Arc::clone(&oversized),
            ctx,
            publish_limits: Arc::clone(&publish_limits),
        };

        builder.method_inline("string", |_ctx, params| {
            decode_params(&params, 0, 0)?;
            Ok(serde_json::Value::String("LedgerApi".to_owned()))
        });

        let m = make.clone();
        builder.method_publishing("publishRawTransaction", move |ctx, params| {
            let args = decode_params(&params, 0, 1)?;
            let block = parse_block_param(args.get(0).unwrap_or("null").as_bytes())?;
            let cancel = ctx.cancel.clone();
            m(ctx).publish_raw_transaction(&cancel, &block)?;
            Ok(serde_json::Value::Null)
        });

        let m = make.clone();
        builder.method("getUnconfirmedBlocksByAddress", move |ctx, params| {
            let args = decode_params(&params, 3, 3)?;
            let addr: Address = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            m(ctx).get_unconfirmed_blocks_by_address(addr, page_index, page_size)
        });

        let m = make.clone();
        builder.method("getFrontierAccountBlock", move |ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let addr: Address = decode_arg(&args, 0)?;
            m(ctx).get_frontier_account_block(addr)
        });

        let m = make.clone();
        builder.method("getAccountBlockByHash", move |ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let hash: Hash = decode_arg(&args, 0)?;
            m(ctx).get_account_block_by_hash(hash)
        });

        let m = make.clone();
        builder.method("getAccountBlocksByHeight", move |ctx, params| {
            let args = decode_params(&params, 3, 3)?;
            let addr: Address = decode_arg(&args, 0)?;
            let height: u64 = decode_arg(&args, 1)?;
            let count: u64 = decode_arg(&args, 2)?;
            m(ctx).get_account_blocks_by_height(addr, height, count)
        });

        let m = make.clone();
        builder.method("getAccountBlocksByPage", move |ctx, params| {
            let args = decode_params(&params, 3, 3)?;
            let addr: Address = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            m(ctx).get_account_blocks_by_page(addr, page_index, page_size)
        });

        let m = make.clone();
        builder.method("getAccountInfoByAddress", move |ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let addr: Address = decode_arg(&args, 0)?;
            m(ctx).get_account_info_by_address(addr)
        });

        let m = make.clone();
        builder.method("getUnreceivedBlocksByAddress", move |ctx, params| {
            let args = decode_params(&params, 3, 3)?;
            let addr: Address = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            m(ctx).get_unreceived_blocks_by_address(addr, page_index, page_size)
        });

        let m = make.clone();
        builder.method("getFrontierMomentum", move |ctx, params| {
            decode_params(&params, 0, 0)?;
            m(ctx).get_frontier_momentum()
        });

        let m = make.clone();
        builder.method("getMomentumBeforeTime", move |ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let ts: i64 = decode_arg(&args, 0)?;
            m(ctx).get_momentum_before_time(ts)
        });

        let m = make.clone();
        builder.method("getMomentumByHash", move |ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let hash: Hash = decode_arg(&args, 0)?;
            m(ctx).get_momentum_by_hash(hash)
        });

        let m = make.clone();
        builder.method("getMomentumsByHeight", move |ctx, params| {
            let args = decode_params(&params, 2, 2)?;
            let height: u64 = decode_arg(&args, 0)?;
            let count: u64 = decode_arg(&args, 1)?;
            m(ctx).get_momentums_by_height(height, count)
        });

        let m = make.clone();
        builder.method("getMomentumsByPage", move |ctx, params| {
            let args = decode_params(&params, 2, 2)?;
            let page_index: u32 = decode_arg(&args, 0)?;
            let page_size: u32 = decode_arg(&args, 1)?;
            m(ctx).get_momentums_by_page(page_index, page_size)
        });

        let m = make;
        builder.method("getDetailedMomentumsByHeight", move |ctx, params| {
            let args = decode_params(&params, 2, 2)?;
            let height: u64 = decode_arg(&args, 0)?;
            let count: u64 = decode_arg(&args, 1)?;
            m(ctx).get_detailed_momentums_by_height(height, count)
        });
    }
}
