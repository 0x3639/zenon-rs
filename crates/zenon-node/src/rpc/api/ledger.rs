//! `"ledger"` JSON-RPC namespace (`rpc/api/ledger.go`).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use zenon_chain::account::AccountStore;
use zenon_chain::{
    AdmissionAttempt, AdmissionWaitPolicy, Chain, ChainError, Genesis as _, ParkSlots, PriceGrace,
    MAX_ADMISSION_REORG_WAIT,
};
use zenon_common::cancel::CancellationToken;
use zenon_common::math::WireInt;
use zenon_common::storage::KvRead;
use zenon_common::time::unix_secs_to_system_time;
use zenon_common::types::{is_embedded_address, Address, Hash};
use zenon_nom::AccountBlock as NomAccountBlock;
use zenon_vm::{VerifierError, VmExecError};

use crate::rpc::api::errors::{
    err_count_param_too_big, err_embedded_address_not_allowed, err_height_param_is_zero,
    err_page_index_param_too_big, err_page_size_param_too_big, err_param_is_null,
};
use crate::rpc::api::ledger_types::{
    detailed_momentums_by_height, ledger_account_block_to_rpc, ledger_account_blocks_to_rpc,
    ledger_account_blocks_to_rpc_with_store, ledger_momentum_to_rpc, ledger_momentums_to_rpc,
    ledger_token_info_to_rpc, AccountBlock, AccountBlockList, AccountInfo, BalanceInfo,
    DetailedMomentumList, LedgerReads, Momentum, MomentumList, DETAILED_MOMENTUMS_BYTE_BUDGET,
};
use crate::rpc::api::utils::{
    check_token_id_valid, get_range, RPC_MAX_COUNT_SIZE, RPC_MAX_PAGE_SIZE,
};
use crate::rpc::server::{
    check_max_args, decode_arg, decode_opt_arg_with, RpcCallError, RpcService, ServiceBuilder,
};
use crate::zenon::Zenon;

/// Limits specific to `ledger.getUnreceivedBlocksByAddress`.
pub const UNRECEIVED_MAX_PAGE_SIZE: u32 = 50;
pub const UNRECEIVED_QUERY_SIZE: u64 = 500;
pub const UNRECEIVED_MAX_SCAN: u64 = 10_000;

/// Publishes that may wait for a reorg to end at the same time (`DefaultMaxParkedPublishes`).
pub const MAX_PARKED_PUBLISHES: usize = 64;

/// How long publishes wait for a momentum reorg (`publishAdmissionLimits`), so that a slow one
/// can neither outlive the client's request nor tie up every RPC worker.
struct PublishLimits {
    max_wait: Duration,
    park_slots: ParkSlots,
}

/// Implements the `"ledger"` JSON-RPC namespace.
pub struct LedgerApi {
    z: Arc<dyn Zenon>,
    chain: Arc<Chain>,
    detailed_momentums_byte_budget: usize,
    publish_limits: Arc<PublishLimits>,
}

impl LedgerApi {
    pub fn new(z: Arc<dyn Zenon>) -> Self {
        let chain = z.chain();
        Self {
            z,
            chain,
            detailed_momentums_byte_budget: DETAILED_MOMENTUMS_BYTE_BUDGET,
            publish_limits: Arc::new(PublishLimits {
                max_wait: MAX_ADMISSION_REORG_WAIT,
                park_slots: ParkSlots::new(MAX_PARKED_PUBLISHES),
            }),
        }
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
        block: Option<AccountBlock>,
    ) -> Result<(), RpcCallError> {
        let Some(block) = block else {
            return Err(err_param_is_null().into());
        };
        let block = block.to_ledger_block();
        let policy = AdmissionWaitPolicy {
            no_wait: false,
            max_wait: self.publish_limits.max_wait,
            park_slots: Some(&self.publish_limits.park_slots),
            cancel: Some(cancel),
        };
        self.chain
            .admit_account_block(policy, |attempt| Ok(self.publish_attempt(attempt, &block)))
            .unwrap_or_else(|err: ChainError| Err(self.publish_error(&block, &err)))
    }

    /// One attempt of a publish (`publishRawTransactionAttempt`). Everything the answer depends
    /// on is read in here, so that nothing seen in the middle of a reorg reaches the client.
    fn publish_attempt(
        &self,
        attempt: &AdmissionAttempt<'_>,
        block: &NomAccountBlock,
    ) -> Result<(), RpcCallError> {
        let store = self
            .chain
            .get_frontier_momentum_store()
            .ok_or_else(|| RpcCallError::default_code("momentum pool closed"))?;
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
        if check_token_id_valid(&self.chain, Some(block.token_standard)).is_err() {
            return Err(RpcCallError::default_code("data non existent"));
        }

        // The node's single shared supervisor (no per-transaction VM supervisor allocation).
        let transaction = self
            .z
            .supervisor()
            .apply_block(&mut block.copy())
            .map_err(|err| match err {
                VmExecError::Verifier(VerifierError::AbMaStale(_)) => {
                    self.stale_acknowledgement_error(block)
                }
                VmExecError::Chain(err) => self.publish_error(block, &err),
                err => RpcCallError::from_display(err),
            })?;
        let applied = transaction.block.clone();
        match attempt.insert("ledger - publish", transaction, PriceGrace::Strict) {
            Ok(()) => {
                if let Some(protocol) = self.z.protocol() {
                    protocol.broadcast_account_block(&applied);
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
        } else {
            RpcCallError::from_display(err)
        }
    }

    /// Names the spork that the block's acknowledged momentum predates.
    fn stale_acknowledgement_error(&self, block: &NomAccountBlock) -> RpcCallError {
        const TEXT: &str = "account-block momentum-acknowledged predates a spork enforced at the \
                            frontier momentum";
        let acknowledged = block.momentum_acknowledged.height;
        let spork_index = self.chain.spork_index();
        let frontier = spork_index.frontier_height();
        let enforced: Vec<_> = spork_index
            .all_sporks()
            .into_iter()
            .filter(|spork| frontier > 1 && spork.activated && spork.enforcement_height <= frontier)
            .collect();
        let offending = enforced
            .iter()
            .rev()
            .filter(|spork| acknowledged <= 1 || acknowledged < spork.enforcement_height)
            // The first of several enforced at the same height.
            .max_by_key(|spork| spork.enforcement_height)
            .or_else(|| {
                enforced
                    .iter()
                    .find(|spork| !spork_index.is_spork_active(&spork.id, acknowledged))
            })
            .or(enforced.first());
        RpcCallError::default_code(match offending {
            Some(spork) => format!("{TEXT} (spork {})", spork.id),
            None => TEXT.to_owned(),
        })
    }

    /// `ledger.getUnconfirmedBlocksByAddress`
    pub fn get_unconfirmed_blocks_by_address(
        &self,
        address: Address,
        page_index: u32,
        page_size: u32,
    ) -> Result<AccountBlockList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }

        let uncommitted = self
            .chain
            .get_uncommitted_account_blocks_by_address(address);
        let (start, end) = get_range(page_index, page_size, uncommitted.len() as u32);
        let list = ledger_account_blocks_to_rpc(&self.chain, &uncommitted[start..end])?;

        Ok(AccountBlockList {
            list,
            count: uncommitted.len(),
            more: false,
        })
    }

    /// `ledger.getFrontierAccountBlock`
    pub fn get_frontier_account_block(
        &self,
        address: Address,
    ) -> Result<Option<AccountBlock>, RpcCallError> {
        let account_store = self.chain.get_frontier_account_store(address);
        let Some(block) = account_store
            .frontier()
            .map_err(RpcCallError::from_display)?
        else {
            return Ok(None);
        };
        Ok(Some(ledger_account_block_to_rpc(&self.chain, &block)?))
    }

    /// `ledger.getAccountBlockByHash`
    pub fn get_account_block_by_hash(
        &self,
        block_hash: Hash,
    ) -> Result<Option<AccountBlock>, RpcCallError> {
        let store = self
            .chain
            .get_frontier_momentum_store()
            .ok_or_else(|| RpcCallError::default_code("frontier momentum store is unavailable"))?;
        let Some(block) = store
            .get_account_block_by_hash(block_hash)
            .map_err(RpcCallError::from_display)?
        else {
            return Ok(None);
        };
        Ok(Some(ledger_account_block_to_rpc(&self.chain, &block)?))
    }

    /// `ledger.getAccountBlocksByHeight`
    pub fn get_account_blocks_by_height(
        &self,
        address: Address,
        height: u64,
        count: u64,
    ) -> Result<AccountBlockList, RpcCallError> {
        if height == 0 {
            return Err(err_height_param_is_zero().into());
        }
        if count > RPC_MAX_COUNT_SIZE {
            return Err(err_count_param_too_big().into());
        }

        let account_store = self.chain.get_frontier_account_store(address);
        let Some(frontier) = account_store
            .frontier()
            .map_err(RpcCallError::from_display)?
        else {
            return Ok(AccountBlockList {
                list: Vec::new(),
                count: 0,
                more: false,
            });
        };

        let blocks = account_store
            .more_by_height(height, count)
            .map_err(RpcCallError::from_display)?;
        let list = ledger_account_blocks_to_rpc(&self.chain, &blocks)?;

        Ok(AccountBlockList {
            list,
            count: frontier.height as usize,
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
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }

        let account_store = self.chain.get_frontier_account_store(address);
        let Some(frontier) = account_store
            .frontier()
            .map_err(RpcCallError::from_display)?
        else {
            return Ok(AccountBlockList {
                list: Vec::new(),
                count: 0,
                more: false,
            });
        };

        let mut start_height =
            (frontier.height as i64) - ((page_index as i64) + 1) * (page_size as i64) + 1;
        let mut count = page_size as i64;
        let too_much = 1 - start_height;
        if too_much > 0 {
            start_height = 1;
            count -= too_much;
        }
        if count < 1 {
            return Ok(AccountBlockList {
                count: frontier.height as usize,
                more: false,
                list: Vec::new(),
            });
        }

        let mut ans =
            self.get_account_blocks_by_height(address, start_height as u64, count as u64)?;
        ans.list.reverse();
        ans.more = start_height > 1;
        Ok(ans)
    }

    /// `ledger.getAccountInfoByAddress`
    pub fn get_account_info_by_address(
        &self,
        address: Address,
    ) -> Result<AccountInfo, RpcCallError> {
        let momentum_store = self
            .chain
            .get_frontier_momentum_store()
            .ok_or_else(|| RpcCallError::default_code("frontier momentum store is unavailable"))?;
        let account_store = self.chain.get_frontier_account_store(address);
        let frontier_block = account_store
            .frontier()
            .map_err(RpcCallError::from_display)?;
        let total_num = frontier_block.as_ref().map(|b| b.height).unwrap_or(0);

        let balance_map = account_store
            .get_balance_map()
            .map_err(RpcCallError::from_display)?;
        let mut balance_info_map = BTreeMap::new();
        for (zts, balance) in balance_map {
            if let Ok(token_info) = momentum_store.get_token_info_by_ts(zts) {
                balance_info_map.insert(
                    zts,
                    BalanceInfo {
                        token_info: Some(ledger_token_info_to_rpc(&token_info)),
                        balance: WireInt::from_u256(balance),
                    },
                );
            }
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
        let chain = Arc::clone(&self.chain);
        self.get_unreceived_blocks_by_address_with(
            address,
            page_index,
            page_size,
            || chain.get_frontier_account_store(address),
            || {
                chain.get_frontier_momentum_store().ok_or_else(|| {
                    RpcCallError::default_code("frontier momentum store is unavailable")
                })
            },
        )
    }

    /// [`LedgerApi::get_unreceived_blocks_by_address`] over explicit store pins (parameters
    /// are validated before either store is pinned; the account store is pinned FIRST, then the
    /// momentum store, matching Go `ledger.go:419-420`).
    pub fn get_unreceived_blocks_by_address_with<A, M, PA, PM>(
        &self,
        address: Address,
        page_index: u32,
        page_size: u32,
        pin_account: PA,
        pin_momentum: PM,
    ) -> Result<AccountBlockList, RpcCallError>
    where
        A: ReceivedLookup,
        M: LedgerReads,
        PA: FnOnce() -> A,
        PM: FnOnce() -> Result<M, RpcCallError>,
    {
        if page_size > UNRECEIVED_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }
        let offset = (page_index as u64) * (page_size as u64);
        if offset >= UNRECEIVED_MAX_SCAN {
            return Err(err_page_index_param_too_big().into());
        }

        let account_store = pin_account();
        let momentum_store = pin_momentum()?;

        let (unreceived, more) = scan_unreceived(
            &momentum_store,
            address,
            &account_store,
            offset + (page_size as u64),
        )?;

        if page_size > 0 && (unreceived.len() as u64) <= offset && more {
            return Err(err_page_index_param_too_big().into());
        }

        let (start, end) = get_range(page_index, page_size, unreceived.len() as u32);
        let mut block_list = Vec::with_capacity(end - start);
        for &hash in &unreceived[start..end] {
            if let Some(block) = momentum_store
                .get_account_block_by_hash(hash)
                .map_err(RpcCallError::from_display)?
            {
                block_list.push(block);
            }
        }

        let list =
            ledger_account_blocks_to_rpc_with_store(&self.chain, &momentum_store, &block_list)?;

        Ok(AccountBlockList {
            list,
            count: unreceived.len(),
            more,
        })
    }

    /// `ledger.getFrontierMomentum`
    pub fn get_frontier_momentum(&self) -> Result<Option<Momentum>, RpcCallError> {
        let store = self
            .chain
            .get_frontier_momentum_store()
            .ok_or_else(|| RpcCallError::default_code("frontier momentum store is unavailable"))?;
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
        let store = self
            .chain
            .get_frontier_momentum_store()
            .ok_or_else(|| RpcCallError::default_code("frontier momentum store is unavailable"))?;
        if timestamp < 0 {
            return Ok(None);
        }
        let target = unix_secs_to_system_time(timestamp);
        let m = store
            .get_momentum_before_time(target)
            .map_err(RpcCallError::from_display)?;
        Ok(m.map(ledger_momentum_to_rpc))
    }

    /// `ledger.getMomentumByHash`
    pub fn get_momentum_by_hash(&self, hash: Hash) -> Result<Option<Momentum>, RpcCallError> {
        let store = self
            .chain
            .get_frontier_momentum_store()
            .ok_or_else(|| RpcCallError::default_code("frontier momentum store is unavailable"))?;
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
        if height == 0 {
            return Err(err_height_param_is_zero().into());
        }
        if count > RPC_MAX_COUNT_SIZE {
            return Err(err_count_param_too_big().into());
        }

        let store = self
            .chain
            .get_frontier_momentum_store()
            .ok_or_else(|| RpcCallError::default_code("frontier momentum store is unavailable"))?;
        let frontier = store
            .get_frontier_momentum()
            .map_err(RpcCallError::from_display)?
            .ok_or_else(|| RpcCallError::default_code("frontier momentum is missing"))?;

        let momentums = store
            .get_momentums_by_height(height, true, count)
            .map_err(RpcCallError::from_display)?;

        Ok(MomentumList {
            list: ledger_momentums_to_rpc(momentums),
            count: frontier.height as usize,
        })
    }

    /// `ledger.getMomentumsByPage`
    pub fn get_momentums_by_page(
        &self,
        page_index: u32,
        page_size: u32,
    ) -> Result<MomentumList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }

        let store = self
            .chain
            .get_frontier_momentum_store()
            .ok_or_else(|| RpcCallError::default_code("frontier momentum store is unavailable"))?;
        let frontier = store
            .get_frontier_momentum()
            .map_err(RpcCallError::from_display)?
            .ok_or_else(|| RpcCallError::default_code("frontier momentum is missing"))?;

        let mut start_height =
            (frontier.height as i64) - ((page_index as i64) + 1) * (page_size as i64) + 1;
        let mut count = page_size as i64;
        let too_much = 1 - start_height;
        if too_much > 0 {
            start_height = 1;
            count -= too_much;
        }
        if count < 1 {
            return Ok(MomentumList {
                count: frontier.height as usize,
                list: Vec::new(),
            });
        }

        let mut ans = self.get_momentums_by_height(start_height as u64, count as u64)?;
        ans.list.reverse();
        Ok(ans)
    }

    /// `ledger.getDetailedMomentumsByHeight`
    pub fn get_detailed_momentums_by_height(
        &self,
        height: u64,
        count: u64,
    ) -> Result<DetailedMomentumList, RpcCallError> {
        if count > RPC_MAX_COUNT_SIZE {
            return Err(err_count_param_too_big().into());
        }
        if height == 0 {
            return Err(err_height_param_is_zero().into());
        }
        detailed_momentums_by_height(
            &self.chain,
            height,
            count,
            self.detailed_momentums_byte_budget,
        )
    }
}

/// Receive-status lookups of an account store (decorated in unit tests).
pub trait ReceivedLookup {
    fn is_received(&self, hash: Hash) -> Result<bool, ChainError>;
}

impl<S: KvRead> ReceivedLookup for AccountStore<S> {
    fn is_received(&self, hash: Hash) -> Result<bool, ChainError> {
        AccountStore::is_received(self, hash)
    }
}

fn scan_unreceived(
    reads: &dyn LedgerReads,
    address: Address,
    account_store: &dyn ReceivedLookup,
    need: u64,
) -> Result<(Vec<Hash>, bool), RpcCallError> {
    let mut unreceived = Vec::new();
    let mut examined = 0u64;
    let mut more = false;
    reads
        .for_each_unreceived(address, &mut |hash| {
            examined += 1;
            if !account_store.is_received(hash)? {
                unreceived.push(hash);
            }
            if examined == UNRECEIVED_MAX_SCAN
                || (examined >= UNRECEIVED_QUERY_SIZE && (unreceived.len() as u64) >= need)
            {
                more = true;
                return Ok(false);
            }
            Ok(true)
        })
        .map_err(RpcCallError::from_display)?;
    Ok((unreceived, more))
}

impl RpcService for LedgerApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let z = Arc::clone(&self.z);
        let budget = self.detailed_momentums_byte_budget;
        let publish_limits = Arc::clone(&self.publish_limits);
        let make = move || LedgerApi {
            chain: z.chain(),
            z: Arc::clone(&z),
            detailed_momentums_byte_budget: budget,
            publish_limits: Arc::clone(&publish_limits),
        };

        builder.method_inline("string", |_ctx, args| {
            check_max_args(&args, 0)?;
            Ok(serde_json::Value::String("LedgerApi".to_owned()))
        });

        let m = make.clone();
        builder.method("publishRawTransaction", move |ctx, args| {
            check_max_args(&args, 1)?;
            let block: Option<AccountBlock> =
                decode_opt_arg_with(&args, 0, |raw| AccountBlock::unmarshal_json(raw.as_bytes()))?;
            m().publish_raw_transaction(&ctx.cancel, block)?;
            Ok(serde_json::Value::Null)
        });

        let m = make.clone();
        builder.method_inline("getUnconfirmedBlocksByAddress", move |_ctx, args| {
            check_max_args(&args, 3)?;
            let addr: Address = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            Ok(serde_json::to_value(
                m().get_unconfirmed_blocks_by_address(addr, page_index, page_size)?,
            )?)
        });

        let m = make.clone();
        builder.method_inline("getFrontierAccountBlock", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let addr: Address = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(m().get_frontier_account_block(addr)?)?)
        });

        let m = make.clone();
        builder.method_inline("getAccountBlockByHash", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let hash: Hash = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(m().get_account_block_by_hash(hash)?)?)
        });

        let m = make.clone();
        builder.method_inline("getAccountBlocksByHeight", move |_ctx, args| {
            check_max_args(&args, 3)?;
            let addr: Address = decode_arg(&args, 0)?;
            let height: u64 = decode_arg(&args, 1)?;
            let count: u64 = decode_arg(&args, 2)?;
            Ok(serde_json::to_value(
                m().get_account_blocks_by_height(addr, height, count)?,
            )?)
        });

        let m = make.clone();
        builder.method_inline("getAccountBlocksByPage", move |_ctx, args| {
            check_max_args(&args, 3)?;
            let addr: Address = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            Ok(serde_json::to_value(m().get_account_blocks_by_page(
                addr, page_index, page_size,
            )?)?)
        });

        let m = make.clone();
        builder.method_inline("getAccountInfoByAddress", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let addr: Address = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(
                m().get_account_info_by_address(addr)?,
            )?)
        });

        let m = make.clone();
        builder.method_inline("getUnreceivedBlocksByAddress", move |_ctx, args| {
            check_max_args(&args, 3)?;
            let addr: Address = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            Ok(serde_json::to_value(
                m().get_unreceived_blocks_by_address(addr, page_index, page_size)?,
            )?)
        });

        let m = make.clone();
        builder.method_inline("getFrontierMomentum", move |_ctx, args| {
            check_max_args(&args, 0)?;
            Ok(serde_json::to_value(m().get_frontier_momentum()?)?)
        });

        let m = make.clone();
        builder.method_inline("getMomentumBeforeTime", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let ts: i64 = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(m().get_momentum_before_time(ts)?)?)
        });

        let m = make.clone();
        builder.method_inline("getMomentumByHash", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let hash: Hash = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(m().get_momentum_by_hash(hash)?)?)
        });

        let m = make.clone();
        builder.method_inline("getMomentumsByHeight", move |_ctx, args| {
            check_max_args(&args, 2)?;
            let height: u64 = decode_arg(&args, 0)?;
            let count: u64 = decode_arg(&args, 1)?;
            Ok(serde_json::to_value(
                m().get_momentums_by_height(height, count)?,
            )?)
        });

        let m = make.clone();
        builder.method_inline("getMomentumsByPage", move |_ctx, args| {
            check_max_args(&args, 2)?;
            let page_index: u32 = decode_arg(&args, 0)?;
            let page_size: u32 = decode_arg(&args, 1)?;
            Ok(serde_json::to_value(
                m().get_momentums_by_page(page_index, page_size)?,
            )?)
        });

        let m = make;
        builder.method_inline("getDetailedMomentumsByHeight", move |_ctx, args| {
            check_max_args(&args, 2)?;
            let height: u64 = decode_arg(&args, 0)?;
            let count: u64 = decode_arg(&args, 1)?;
            Ok(serde_json::to_value(
                m().get_detailed_momentums_by_height(height, count)?,
            )?)
        });
    }
}
