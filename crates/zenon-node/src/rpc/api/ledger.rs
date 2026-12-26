//! `"ledger"` JSON-RPC namespace (`rpc/api/ledger.go`).

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use zenon_abi::constants::ERR_DATA_NON_EXISTENT;
use zenon_abi::definition::{get_token_info, read_all_sporks, DefinitionError};
use zenon_chain::{Chain, ChainError, Genesis as _};
use zenon_common::math::WireInt;
use zenon_common::time::unix_secs_to_system_time;
use zenon_common::types::{
    is_embedded_address, Address, Hash, ZenonTokenStandard, SPORK_CONTRACT, TOKEN_CONTRACT,
};
use zenon_nom::AccountBlock as NomAccountBlock;
use zenon_vm::verifier::VerifierError;
use zenon_vm::VmExecError;

use crate::rpc::api::block_param::parse_block_param;
use crate::rpc::api::errors::{
    err_count_param_too_big, err_embedded_address_not_allowed, err_height_param_is_zero,
    err_page_index_param_too_big, err_page_size_param_too_big,
};
use crate::rpc::api::ledger_types::{
    detailed_momentums_by_height, ledger_account_blocks_to_rpc, ledger_momentum_to_rpc,
    ledger_momentums_to_rpc, ledger_token_info_to_rpc, AccountBlock, AccountBlockList, AccountInfo,
    BalanceInfo, BlockFormatter, DetailedMomentum, DetailedMomentumList, LedgerReads, Momentum,
    MomentumList, DETAILED_MOMENTUMS_BYTE_BUDGET,
};
use crate::rpc::api::oversized::OversizedMomentums;
use crate::rpc::api::utils::{
    check_token_id_valid, get_frontier_context, get_range, FrontierStore, RPC_MAX_COUNT_SIZE,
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

/// Seconds between Go's zero time and the Unix epoch. `time.Unix` adds them to its argument, so
/// a timestamp within this distance of `i64::MAX` wraps around to a time before the epoch.
const GO_ZERO_TIME_TO_UNIX: i64 = 62_135_596_800;

/// Implements the `"ledger"` JSON-RPC namespace.
pub struct LedgerApi {
    z: Arc<dyn Zenon>,
    chain: Arc<Chain>,
    detailed_momentums_byte_budget: usize,
    oversized: Arc<OversizedMomentums<(DetailedMomentum, usize)>>,
    /// The call being served: long reads end with it.
    ctx: RpcContext,
}

/// The refusal of a block acknowledging the momentum at `height`, which names the latest spork
/// that momentum predates.
fn stale_acknowledgement(store: &FrontierStore, height: u64) -> RpcCallError {
    let refusal = "account-block momentum-acknowledged predates a spork enforced at the frontier \
                   momentum";
    let frontier = store.identifier().map_or(0, |id| id.height);
    let sporks = read_all_sporks(&store.account_storage(SPORK_CONTRACT)).unwrap_or_default();
    let latest = sporks
        .into_iter()
        .filter(|spork| spork.activated && spork.enforcement_height <= frontier)
        // Genesis predates every spork.
        .filter(|spork| height <= 1 || height < spork.enforcement_height)
        .min_by_key(|spork| (Reverse(spork.enforcement_height), spork.id));
    RpcCallError::default_code(match latest {
        Some(spork) => format!("{refusal} (spork {})", spork.id),
        None => refusal.to_owned(),
    })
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
        }
    }

    fn momentum_store(&self) -> Result<FrontierStore, RpcCallError> {
        self.chain
            .get_frontier_momentum_store()
            .ok_or_else(|| RpcCallError::default_code("momentum pool closed"))
    }

    fn blocks_to_rpc(&self, blocks: &[NomAccountBlock]) -> Result<Vec<AccountBlock>, RpcCallError> {
        ledger_account_blocks_to_rpc(&self.ctx, &self.momentum_store()?, blocks)
    }

    fn block_to_rpc(&self, block: &NomAccountBlock) -> Result<AccountBlock, RpcCallError> {
        Ok(BlockFormatter::new(&self.momentum_store()?).format(block))
    }

    #[cfg(test)]
    pub fn with_detailed_budget(mut self, budget: usize) -> Self {
        self.detailed_momentums_byte_budget = budget;
        self
    }

    #[cfg(test)]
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

    /// `ledger.publishRawTransaction`
    pub fn publish_raw_transaction(&self, mut block: NomAccountBlock) -> Result<(), RpcCallError> {
        let store = self.momentum_store()?;
        let node_chain_id = self.chain.chain_identifier();
        // The verifier refuses a missing chain identifier in its turn.
        if block.chain_identifier != 0 && block.chain_identifier != node_chain_id {
            return Err(RpcCallError::default_code(format!(
                "the block has a different network Id ({}) from the node ({})",
                block.chain_identifier, node_chain_id
            )));
        }
        if is_embedded_address(block.address) {
            return Err(err_embedded_address_not_allowed().into());
        }
        check_token_id_valid(&self.chain, Some(block.token_standard))?;

        // The node's single shared supervisor (no per-transaction VM supervisor allocation).
        let acknowledged = block.momentum_acknowledged.height;
        let transaction = self
            .z
            .supervisor()
            .apply_block(&mut block)
            .map_err(|err| match err {
                VmExecError::Verifier(VerifierError::AbMaStale(_)) => {
                    stale_acknowledgement(&store, acknowledged)
                }
                other => RpcCallError::from_display(other),
            })?;

        self.z
            .broadcaster()
            .create_account_block(transaction)
            .map_err(|err| match err {
                ChainError::PlasmaRatioIsWorse | ChainError::BlockPriceWorse => {
                    RpcCallError::default_code("block has a worse price")
                }
                ChainError::HashTieBreak => RpcCallError::default_code(
                    "chain: competing block lost uncommitted fork tie-break",
                ),
                other => RpcCallError::from_display(other),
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
        let list = self.blocks_to_rpc(&uncommitted[start..end])?;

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
        Ok(Some(self.block_to_rpc(&block)?))
    }

    /// `ledger.getAccountBlockByHash`
    pub fn get_account_block_by_hash(
        &self,
        block_hash: Hash,
    ) -> Result<Option<AccountBlock>, RpcCallError> {
        let store = self.momentum_store()?;
        let Some(block) = store
            .get_account_block_by_hash(block_hash)
            .map_err(RpcCallError::from_display)?
        else {
            return Ok(None);
        };
        Ok(Some(self.block_to_rpc(&block)?))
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
        let list = self.blocks_to_rpc(&blocks)?;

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
        let account_store = self.chain.get_frontier_account_store(address);
        let frontier_block = account_store
            .frontier()
            .map_err(RpcCallError::from_display)?;
        let total_num = frontier_block.as_ref().map(|b| b.height).unwrap_or(0);

        let balance_map = account_store
            .get_balance_map()
            .map_err(RpcCallError::from_display)?;
        let (_, tokens) = get_frontier_context(&self.chain, &self.z.params(), TOKEN_CONTRACT)?;
        let mut balance_info_map = BTreeMap::new();
        for (zts, balance) in balance_map {
            if zts == ZenonTokenStandard::ZERO {
                continue;
            }
            let token_info = match get_token_info(&*tokens.storage(), zts) {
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
        if page_size > UNRECEIVED_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }
        let start = u64::from(page_index) * u64::from(page_size);
        if start >= UNRECEIVED_MAX_OFFSET {
            return Err(err_page_index_param_too_big().into());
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
                ended = self.ctx.check();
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

        // A send that cannot be read is left out of the page but still counted.
        let blocks: Vec<NomAccountBlock> = page
            .into_iter()
            .filter_map(|hash| store.get_account_block_by_hash(hash).ok().flatten())
            .collect();
        Ok(AccountBlockList {
            list: ledger_account_blocks_to_rpc(&self.ctx, &store, &blocks)?,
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
        if height == 0 {
            return Err(err_height_param_is_zero().into());
        }
        if count > RPC_MAX_COUNT_SIZE {
            return Err(err_count_param_too_big().into());
        }

        let store = self.momentum_store()?;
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

        let store = self.momentum_store()?;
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
        let make = move |ctx| LedgerApi {
            chain: z.chain(),
            z: Arc::clone(&z),
            detailed_momentums_byte_budget: budget,
            oversized: Arc::clone(&oversized),
            ctx,
        };

        builder.method_inline("string", |_ctx, params| {
            decode_params(&params, 0, 0)?;
            Ok(serde_json::Value::String("LedgerApi".to_owned()))
        });

        let m = make.clone();
        builder.method("publishRawTransaction", move |ctx, params| {
            let args = decode_params(&params, 0, 1)?;
            let block = parse_block_param(args.get(0).unwrap_or("null").as_bytes())?;
            m(ctx).publish_raw_transaction(block)?;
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
