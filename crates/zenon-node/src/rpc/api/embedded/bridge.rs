//! `"embedded.bridge"` JSON-RPC namespace (`rpc/api/embedded/bridge.go`).

use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize};
use zenon_abi::constants::{ERR_DATA_NON_EXISTENT, ERR_TOKEN_NOT_FOUND, ERR_UNKNOWN_NETWORK};
use zenon_abi::definition::{
    get_bridge_info_variable_with_params, get_network_info_variable, get_network_list,
    get_orchestrator_info_variable, get_security_info_variable_with_params,
    get_time_challenge_info_variable, get_token_info, get_unwrap_token_request_by_tx_hash_and_log,
    get_wrap_token_request_by_id, get_zts_fees_info_variable, parse_unwrap_token_request,
    parse_wrap_token_request, scan_unwrap_token_requests, scan_wrap_token_requests,
    BridgeInfoVariable, DefinitionError, NetworkInfo, OrchestratorInfo, SecurityInfoVariable,
    TimeChallengeInfo, TokenPair, UnwrapTokenRequest as DefUnwrapTokenRequest,
    WrapTokenRequest as DefWrapTokenRequest, ZtsFeesInfo,
};
use zenon_abi::GoString;

use zenon_common::params::ProtocolParams;
use zenon_common::storage::KvRead;
use zenon_common::types::{Address, Hash, ZenonTokenStandard, BRIDGE_CONTRACT, TOKEN_CONTRACT};

use crate::rpc::api::errors::err_page_size_param_too_big;
use crate::rpc::api::ledger_types::{ledger_token_info_to_rpc, Token};
use crate::rpc::api::utils::{
    get_range, string_to_i512, ChainFrontier, FrontierContext, FrontierSource, RPC_MAX_PAGE_SIZE,
};
use crate::rpc::server::{check_max_args, decode_arg, RpcCallError, RpcService, ServiceBuilder};
use crate::zenon::Zenon;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TimeChallengesList {
    pub count: usize,
    pub list: Vec<TimeChallengeInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NetworkInfoList {
    pub count: usize,
    pub list: Vec<NetworkInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WrapTokenRequest {
    #[serde(flatten)]
    pub inner: DefWrapTokenRequest,
    #[serde(rename = "token")]
    pub token_info: Option<Token>,
    #[serde(rename = "confirmationsToFinality")]
    pub confirmations_to_finality: u64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct WrapTokenRequestMarshal {
    #[serde(rename = "networkClass")]
    network_class: u32,
    #[serde(rename = "chainId")]
    chain_id: u32,
    id: Hash,
    #[serde(rename = "toAddress")]
    to_address: GoString,
    #[serde(rename = "tokenStandard")]
    token_standard: ZenonTokenStandard,
    #[serde(rename = "tokenAddress")]
    token_address: GoString,
    amount: String,
    fee: String,
    signature: GoString,
    #[serde(rename = "creationMomentumHeight")]
    creation_momentum_height: u64,
    #[serde(rename = "token")]
    token_info: Option<Token>,
    #[serde(rename = "confirmationsToFinality")]
    confirmations_to_finality: u64,
}

impl<'de> Deserialize<'de> for WrapTokenRequest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = Option::<WrapTokenRequestMarshal>::deserialize(deserializer)?.unwrap_or_default();
        Ok(Self {
            inner: DefWrapTokenRequest {
                network_class: aux.network_class,
                chain_id: aux.chain_id,
                id: aux.id,
                to_address: aux.to_address,
                token_standard: aux.token_standard,
                token_address: aux.token_address,
                amount: string_to_i512(&aux.amount),
                fee: string_to_i512(&aux.fee),
                signature: aux.signature,
                creation_momentum_height: aux.creation_momentum_height,
            },
            token_info: aux.token_info,
            confirmations_to_finality: aux.confirmations_to_finality,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WrapTokenRequestList {
    pub count: usize,
    pub list: Vec<WrapTokenRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnwrapTokenRequest {
    #[serde(flatten)]
    pub inner: DefUnwrapTokenRequest,
    #[serde(rename = "token")]
    pub token_info: Option<Token>,
    #[serde(rename = "redeemableIn")]
    pub redeemable_in: u64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct UnwrapTokenRequestMarshal {
    #[serde(rename = "registrationMomentumHeight")]
    registration_momentum_height: u64,
    #[serde(rename = "networkClass")]
    network_class: u32,
    #[serde(rename = "chainId")]
    chain_id: u32,
    #[serde(rename = "transactionHash")]
    transaction_hash: Hash,
    #[serde(rename = "logIndex")]
    log_index: u32,
    #[serde(rename = "toAddress")]
    to_address: Address,
    #[serde(rename = "tokenAddress")]
    token_address: GoString,
    #[serde(rename = "tokenStandard")]
    token_standard: ZenonTokenStandard,
    amount: String,
    signature: GoString,
    redeemed: u8,
    revoked: u8,
    #[serde(rename = "token")]
    token_info: Option<Token>,
    #[serde(rename = "redeemableIn")]
    redeemable_in: u64,
}

impl<'de> Deserialize<'de> for UnwrapTokenRequest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux =
            Option::<UnwrapTokenRequestMarshal>::deserialize(deserializer)?.unwrap_or_default();
        Ok(Self {
            inner: DefUnwrapTokenRequest {
                registration_momentum_height: aux.registration_momentum_height,
                network_class: aux.network_class,
                chain_id: aux.chain_id,
                transaction_hash: aux.transaction_hash,
                log_index: aux.log_index,
                to_address: aux.to_address,
                token_address: aux.token_address,
                token_standard: aux.token_standard,
                amount: string_to_i512(&aux.amount),
                signature: aux.signature,
                redeemed: aux.redeemed,
                revoked: aux.revoked,
            },
            token_info: aux.token_info,
            redeemable_in: aux.redeemable_in,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UnwrapTokenRequestList {
    pub count: usize,
    pub list: Vec<UnwrapTokenRequest>,
}

/// Computes how many momentums after `start` the height reaches `start + delay` without
/// unsigned underflow when `start > height` (1:1 port of Go `countdownFrom`).
pub fn countdown_from(start: u64, delay: u32, height: u64) -> u64 {
    let delay_u64 = u64::from(delay);
    if height >= start {
        let elapsed = height - start;
        delay_u64.saturating_sub(elapsed)
    } else {
        let behind = start - height;
        behind.saturating_add(delay_u64)
    }
}

struct PageWindow {
    start: u64,
    end: u64,
}

impl PageWindow {
    fn new(page_index: u32, page_size: u32) -> Self {
        let start = u64::from(page_index) * u64::from(page_size);
        Self {
            start,
            end: start + u64::from(page_size),
        }
    }

    fn contains(&self, position: usize) -> bool {
        let pos = position as u64;
        pos >= self.start && pos < self.end
    }
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn scan_wrap_requests<C, M>(
    storage: &dyn KvRead,
    candidate: Option<C>,
    match_fn: Option<M>,
    page_index: u32,
    page_size: u32,
) -> Result<(Vec<DefWrapTokenRequest>, usize), RpcCallError>
where
    C: Fn(&[u8]) -> bool,
    M: Fn(&DefWrapTokenRequest) -> bool,
{
    let window = PageWindow::new(page_index, page_size);
    let mut page = Vec::new();
    let mut count = 0usize;

    scan_wrap_token_requests(storage, |key, value| {
        if let Some(ref cand) = candidate {
            if !cand(value) {
                return Ok(());
            }
        }
        let on_page = window.contains(count);
        if match_fn.is_none() && !on_page {
            count += 1;
            return Ok(());
        }
        let request = parse_wrap_token_request(key, value)?;
        if let Some(ref m) = match_fn {
            if !m(&request) {
                return Ok(());
            }
        }
        if on_page {
            page.push(request);
        }
        count += 1;
        Ok(())
    })
    .map_err(RpcCallError::from_display)?;

    Ok((page, count))
}

/// Selects the requested page of unsigned wrap requests walking backwards (oldest first).
pub fn select_unsigned_wrap_requests(
    requests: &[DefWrapTokenRequest],
    page_index: u32,
    page_size: u32,
) -> (Vec<DefWrapTokenRequest>, usize) {
    let count = requests
        .iter()
        .filter(|r| r.signature.as_bytes().is_empty())
        .count();
    let (start, end) = get_range(page_index, page_size, count as u32);
    let mut page = Vec::with_capacity(end - start);
    let mut seen = 0usize;
    for req in requests.iter().rev() {
        if seen >= end {
            break;
        }
        if !req.signature.as_bytes().is_empty() {
            continue;
        }
        if seen >= start {
            page.push(req.clone());
        }
        seen += 1;
    }
    (page, count)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct UnwrapPairKey {
    network_class: u32,
    chain_id: u32,
    token_address: Vec<u8>,
}

type ActiveUnwrapRequests = (
    Vec<DefUnwrapTokenRequest>,
    HashMap<UnwrapPairKey, Option<TokenPair>>,
);
type BytePredicate = Box<dyn Fn(&[u8]) -> bool>;

/// Read-only `implementation.CheckNetworkAndPairExist`: the network's token pair whose ZTS or
/// token address equals `zts_or_token`, else `ErrUnknownNetwork` / `ErrTokenNotFound`.
fn check_network_and_pair_exist(
    storage: &dyn KvRead,
    network_class: u32,
    chain_id: u32,
    zts_or_token: &str,
) -> Result<TokenPair, RpcCallError> {
    let network = get_network_info_variable(storage, network_class, chain_id)
        .map_err(RpcCallError::from_display)?;
    if network.name.is_empty() {
        return Err(RpcCallError::from_display(ERR_UNKNOWN_NETWORK));
    }
    network
        .token_pairs_slice()
        .iter()
        .find(|pair| {
            zts_or_token == pair.token_standard.to_string() || pair.token_address == zts_or_token
        })
        .cloned()
        .ok_or_else(|| RpcCallError::from_display(ERR_TOKEN_NOT_FOUND))
}

/// [`check_network_and_pair_exist`] mapping `ErrUnknownNetwork` / `ErrTokenNotFound` to `None`.
fn network_and_pair(
    storage: &dyn KvRead,
    network_class: u32,
    chain_id: u32,
    zts_or_token: &str,
) -> Result<Option<TokenPair>, RpcCallError> {
    match check_network_and_pair_exist(storage, network_class, chain_id, zts_or_token) {
        Ok(p) => Ok(Some(p)),
        Err(e) => {
            let msg = e.to_string();
            if msg.contains(&ERR_TOKEN_NOT_FOUND.to_string())
                || msg.contains(&ERR_UNKNOWN_NETWORK.to_string())
            {
                Ok(None)
            } else {
                Err(e)
            }
        }
    }
}

fn filter_active_unwrap_requests(
    ctx: &FrontierContext,
    requests: Vec<DefUnwrapTokenRequest>,
) -> Result<ActiveUnwrapRequests, RpcCallError> {
    let mut active = Vec::with_capacity(requests.len());
    let mut pairs: HashMap<UnwrapPairKey, Option<TokenPair>> = HashMap::new();

    for req in requests {
        let key = UnwrapPairKey {
            network_class: req.network_class,
            chain_id: req.chain_id,
            token_address: req.token_address.as_bytes().to_vec(),
        };
        let pair_exists = if let Some(cached) = pairs.get(&key) {
            cached.is_some()
        } else {
            let token_addr_str = req.token_address.to_string_lossy();
            let pair = network_and_pair(
                &*ctx.storage(),
                req.network_class,
                req.chain_id,
                &token_addr_str,
            )?;
            let exists = pair.is_some();
            pairs.insert(key, pair);
            exists
        };
        if pair_exists {
            active.push(req);
        }
    }
    Ok((active, pairs))
}

/// Implements the `"embedded.bridge"` JSON-RPC namespace.
#[derive(Clone)]
pub struct BridgeApi {
    params: Arc<ProtocolParams>,
    source: Arc<dyn FrontierSource>,
}

impl BridgeApi {
    pub fn new(z: &Arc<dyn Zenon>) -> Self {
        Self {
            params: z.params(),
            source: ChainFrontier::new(z.chain(), z.params()),
        }
    }

    #[cfg(test)]
    pub(super) fn from_source(
        params: Arc<ProtocolParams>,
        source: Arc<dyn FrontierSource>,
    ) -> Self {
        Self { params, source }
    }

    fn get_token(&self, zts: ZenonTokenStandard) -> Result<Option<Token>, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(TOKEN_CONTRACT)?;
        match get_token_info(&*ctx.storage(), zts) {
            Ok(info) => Ok(Some(ledger_token_info_to_rpc(&info))),
            Err(DefinitionError::Vm(ERR_DATA_NON_EXISTENT)) => Ok(None),
            Err(e) => Err(RpcCallError::from_display(e)),
        }
    }

    pub fn get_bridge_info(&self) -> Result<BridgeInfoVariable, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        get_bridge_info_variable_with_params(&*ctx.storage(), &self.params)
            .map_err(RpcCallError::from_display)
    }

    pub fn get_security_info(&self) -> Result<SecurityInfoVariable, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        get_security_info_variable_with_params(&*ctx.storage(), &self.params)
            .map_err(RpcCallError::from_display)
    }

    pub fn get_orchestrator_info(&self) -> Result<OrchestratorInfo, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        get_orchestrator_info_variable(&*ctx.storage()).map_err(RpcCallError::from_display)
    }

    pub fn get_time_challenges_info(&self) -> Result<TimeChallengesList, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        let storage = ctx.storage();
        let methods = [
            "NominateGuardians",
            "ChangeTssECDSAPubKey",
            "ChangeAdministrator",
            "SetTokenPair",
        ];
        let mut ans = Vec::new();
        for m in methods {
            if let Some(tc) = get_time_challenge_info_variable(&*storage, m)
                .map_err(RpcCallError::from_display)?
            {
                ans.push(tc);
            }
        }
        Ok(TimeChallengesList {
            count: ans.len(),
            list: ans,
        })
    }

    pub fn get_network_info(
        &self,
        network_class: u32,
        chain_id: u32,
    ) -> Result<NetworkInfo, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        get_network_info_variable(&*ctx.storage(), network_class, chain_id)
            .map_err(RpcCallError::from_display)
    }

    pub fn get_all_networks(
        &self,
        page_index: u32,
        page_size: u32,
    ) -> Result<NetworkInfoList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        let list = get_network_list(&*ctx.storage()).map_err(RpcCallError::from_display)?;
        let count = list.len();
        let (start, end) = get_range(page_index, page_size, count as u32);
        Ok(NetworkInfoList {
            count,
            list: list[start..end].to_vec(),
        })
    }

    pub fn get_wrap_token_request_by_id(&self, id: Hash) -> Result<WrapTokenRequest, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        let req = get_wrap_token_request_by_id(&*ctx.storage(), id)
            .map_err(RpcCallError::from_display)?;
        let token = self.get_token(req.token_standard)?;
        let momentum = ctx
            .get_frontier_momentum()
            .map_err(RpcCallError::from_display)?
            .ok_or_else(|| RpcCallError::default_code("frontier momentum is missing"))?;
        let orch =
            get_orchestrator_info_variable(&*ctx.storage()).map_err(RpcCallError::from_display)?;
        let confirmations = countdown_from(
            req.creation_momentum_height,
            orch.confirmations_to_finality,
            momentum.height,
        );
        Ok(WrapTokenRequest {
            inner: req,
            token_info: token,
            confirmations_to_finality: confirmations,
        })
    }

    fn wrap_request_list(
        &self,
        ctx: &FrontierContext,
        page: Vec<DefWrapTokenRequest>,
        count: usize,
    ) -> Result<WrapTokenRequestList, RpcCallError> {
        let momentum = ctx
            .get_frontier_momentum()
            .map_err(RpcCallError::from_display)?
            .ok_or_else(|| RpcCallError::default_code("frontier momentum is missing"))?;
        let orch =
            get_orchestrator_info_variable(&*ctx.storage()).map_err(RpcCallError::from_display)?;
        let mut list = Vec::with_capacity(page.len());
        for req in page {
            let token = self.get_token(req.token_standard)?;
            let confirmations = countdown_from(
                req.creation_momentum_height,
                orch.confirmations_to_finality,
                momentum.height,
            );
            list.push(WrapTokenRequest {
                inner: req,
                token_info: token,
                confirmations_to_finality: confirmations,
            });
        }
        Ok(WrapTokenRequestList { count, list })
    }

    pub fn get_all_wrap_token_requests(
        &self,
        page_index: u32,
        page_size: u32,
    ) -> Result<WrapTokenRequestList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        let (page, count) = scan_wrap_requests::<
            fn(&[u8]) -> bool,
            fn(&DefWrapTokenRequest) -> bool,
        >(&*ctx.storage(), None, None, page_index, page_size)?;
        self.wrap_request_list(&ctx, page, count)
    }

    pub fn get_all_wrap_token_requests_by_to_address(
        &self,
        to_address: &str,
        page_index: u32,
        page_size: u32,
    ) -> Result<WrapTokenRequestList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }
        let to_lower = to_address.to_lowercase();
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        let (page, count) = if to_lower.is_empty() {
            scan_wrap_requests::<fn(&[u8]) -> bool, fn(&DefWrapTokenRequest) -> bool>(
                &*ctx.storage(),
                None,
                None,
                page_index,
                page_size,
            )?
        } else {
            let needle = to_lower.as_bytes().to_vec();
            let cand = move |val: &[u8]| contains_subslice(val, &needle);
            let matcher =
                move |req: &DefWrapTokenRequest| req.to_address.as_bytes() == to_lower.as_bytes();
            scan_wrap_requests(
                &*ctx.storage(),
                Some(cand),
                Some(matcher),
                page_index,
                page_size,
            )?
        };
        self.wrap_request_list(&ctx, page, count)
    }

    pub fn get_all_wrap_token_requests_by_to_address_network_class_and_chain_id(
        &self,
        to_address: &str,
        network_class: u32,
        chain_id: u32,
        page_index: u32,
        page_size: u32,
    ) -> Result<WrapTokenRequestList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }
        let to_lower = to_address.to_lowercase();
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;

        let cand: Option<BytePredicate> = if to_lower.is_empty() {
            None
        } else {
            let needle = to_lower.as_bytes().to_vec();
            Some(Box::new(move |val: &[u8]| contains_subslice(val, &needle)))
        };
        let matcher = move |req: &DefWrapTokenRequest| {
            req.network_class == network_class
                && req.chain_id == chain_id
                && (to_lower.is_empty() || req.to_address.as_bytes() == to_lower.as_bytes())
        };
        let (page, count) =
            scan_wrap_requests(&*ctx.storage(), cand, Some(matcher), page_index, page_size)?;
        self.wrap_request_list(&ctx, page, count)
    }

    pub fn get_all_unsigned_wrap_token_requests(
        &self,
        page_index: u32,
        page_size: u32,
    ) -> Result<WrapTokenRequestList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        let mut unsigned = Vec::new();
        scan_wrap_token_requests(&*ctx.storage(), |key, value| {
            let req = parse_wrap_token_request(key, value)?;
            if req.signature.as_bytes().is_empty() {
                unsigned.push(req);
            }
            Ok(())
        })
        .map_err(RpcCallError::from_display)?;

        let (page, count) = select_unsigned_wrap_requests(&unsigned, page_index, page_size);
        self.wrap_request_list(&ctx, page, count)
    }

    pub fn get_unwrap_token_request_by_hash_and_log(
        &self,
        tx_hash: Hash,
        log_index: u32,
    ) -> Result<UnwrapTokenRequest, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        let req = get_unwrap_token_request_by_tx_hash_and_log(&*ctx.storage(), tx_hash, log_index)
            .map_err(RpcCallError::from_display)?;
        let token = self.get_token(req.token_standard)?;
        let momentum = ctx
            .get_frontier_momentum()
            .map_err(RpcCallError::from_display)?
            .ok_or_else(|| RpcCallError::default_code("frontier momentum is missing"))?;
        let token_addr_str = req.token_address.to_string_lossy();
        let token_pair = check_network_and_pair_exist(
            &*ctx.storage(),
            req.network_class,
            req.chain_id,
            &token_addr_str,
        )?;
        let redeemable_in = countdown_from(
            req.registration_momentum_height,
            token_pair.redeem_delay,
            momentum.height,
        );
        Ok(UnwrapTokenRequest {
            inner: req,
            token_info: token,
            redeemable_in,
        })
    }

    pub fn get_all_unwrap_token_requests(
        &self,
        page_index: u32,
        page_size: u32,
    ) -> Result<UnwrapTokenRequestList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        self.unwrap_request_list::<fn(&[u8]) -> bool, fn(&DefUnwrapTokenRequest) -> bool>(
            &ctx, None, None, page_index, page_size,
        )
    }

    pub fn get_all_unwrap_token_requests_by_to_address(
        &self,
        to_address: &str,
        page_index: u32,
        page_size: u32,
    ) -> Result<UnwrapTokenRequestList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        if to_address.is_empty() {
            return self
                .unwrap_request_list::<fn(&[u8]) -> bool, fn(&DefUnwrapTokenRequest) -> bool>(
                    &ctx, None, None, page_index, page_size,
                );
        }
        let target = to_address.to_owned();
        let cand: Option<BytePredicate> = if let Ok(parsed) = Address::parse(to_address) {
            let needle = parsed.bytes().to_vec();
            Some(Box::new(move |val: &[u8]| contains_subslice(val, &needle)))
        } else {
            None
        };
        let matcher = move |req: &DefUnwrapTokenRequest| req.to_address.to_string() == target;
        self.unwrap_request_list(&ctx, cand, Some(matcher), page_index, page_size)
    }

    fn unwrap_request_list<C, M>(
        &self,
        ctx: &FrontierContext,
        candidate: Option<C>,
        match_fn: Option<M>,
        page_index: u32,
        page_size: u32,
    ) -> Result<UnwrapTokenRequestList, RpcCallError>
    where
        C: Fn(&[u8]) -> bool,
        M: Fn(&DefUnwrapTokenRequest) -> bool,
    {
        let mut requests = Vec::new();
        scan_unwrap_token_requests(&*ctx.storage(), |key, value| {
            if let Some(ref cand) = candidate {
                if !cand(value) {
                    return Ok(());
                }
            }
            let req = parse_unwrap_token_request(key, value)?;
            if match_fn.as_ref().is_none_or(|m| m(&req)) {
                requests.push(req);
            }
            Ok(())
        })
        .map_err(RpcCallError::from_display)?;

        let (mut requests, pairs) = filter_active_unwrap_requests(ctx, requests)?;
        requests.sort_by(|a, b| {
            b.registration_momentum_height
                .cmp(&a.registration_momentum_height)
        });

        let count = requests.len();
        let (start, end) = get_range(page_index, page_size, count as u32);
        let momentum = ctx
            .get_frontier_momentum()
            .map_err(RpcCallError::from_display)?
            .ok_or_else(|| RpcCallError::default_code("frontier momentum is missing"))?;

        let mut list = Vec::with_capacity(end - start);
        for req in &requests[start..end] {
            let token = self.get_token(req.token_standard)?;
            let key = UnwrapPairKey {
                network_class: req.network_class,
                chain_id: req.chain_id,
                token_address: req.token_address.as_bytes().to_vec(),
            };
            let redeem_delay = pairs
                .get(&key)
                .and_then(|opt| opt.as_ref())
                .map(|p| p.redeem_delay)
                .unwrap_or(0);
            let redeemable_in = countdown_from(
                req.registration_momentum_height,
                redeem_delay,
                momentum.height,
            );
            list.push(UnwrapTokenRequest {
                inner: req.clone(),
                token_info: token,
                redeemable_in,
            });
        }
        Ok(UnwrapTokenRequestList { count, list })
    }

    pub fn get_fee_token_pair(&self, zts: ZenonTokenStandard) -> Result<ZtsFeesInfo, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        get_zts_fees_info_variable(&*ctx.storage(), zts).map_err(RpcCallError::from_display)
    }
}

impl RpcService for BridgeApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let api = self.clone();
        builder.method_inline("getBridgeInfo", move |_ctx, args| {
            check_max_args(&args, 0)?;
            Ok(serde_json::to_value(api.get_bridge_info()?)?)
        });

        let api = self.clone();
        builder.method_inline("getSecurityInfo", move |_ctx, args| {
            check_max_args(&args, 0)?;
            Ok(serde_json::to_value(api.get_security_info()?)?)
        });

        let api = self.clone();
        builder.method_inline("getOrchestratorInfo", move |_ctx, args| {
            check_max_args(&args, 0)?;
            Ok(serde_json::to_value(api.get_orchestrator_info()?)?)
        });

        let api = self.clone();
        builder.method_inline("getTimeChallengesInfo", move |_ctx, args| {
            check_max_args(&args, 0)?;
            Ok(serde_json::to_value(api.get_time_challenges_info()?)?)
        });

        let api = self.clone();
        builder.method_inline("getNetworkInfo", move |_ctx, args| {
            check_max_args(&args, 2)?;
            let network_class: u32 = decode_arg(&args, 0)?;
            let chain_id: u32 = decode_arg(&args, 1)?;
            Ok(serde_json::to_value(
                api.get_network_info(network_class, chain_id)?,
            )?)
        });

        let api = self.clone();
        builder.method_inline("getAllNetworks", move |_ctx, args| {
            check_max_args(&args, 2)?;
            let page_index: u32 = decode_arg(&args, 0)?;
            let page_size: u32 = decode_arg(&args, 1)?;
            Ok(serde_json::to_value(
                api.get_all_networks(page_index, page_size)?,
            )?)
        });

        let api = self.clone();
        builder.method_inline("getWrapTokenRequestById", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let id: Hash = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.get_wrap_token_request_by_id(id)?)?)
        });

        let api = self.clone();
        builder.method_inline("getAllWrapTokenRequests", move |_ctx, args| {
            check_max_args(&args, 2)?;
            let page_index: u32 = decode_arg(&args, 0)?;
            let page_size: u32 = decode_arg(&args, 1)?;
            Ok(serde_json::to_value(
                api.get_all_wrap_token_requests(page_index, page_size)?,
            )?)
        });

        let api = self.clone();
        builder.method_inline("getAllWrapTokenRequestsByToAddress", move |_ctx, args| {
            check_max_args(&args, 3)?;
            let to_address: String = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            Ok(serde_json::to_value(
                api.get_all_wrap_token_requests_by_to_address(&to_address, page_index, page_size)?,
            )?)
        });

        let api = self.clone();
        builder.method_inline(
            "getAllWrapTokenRequestsByToAddressNetworkClassAndChainId",
            move |_ctx, args| {
                check_max_args(&args, 5)?;
                let to_address: String = decode_arg(&args, 0)?;
                let network_class: u32 = decode_arg(&args, 1)?;
                let chain_id: u32 = decode_arg(&args, 2)?;
                let page_index: u32 = decode_arg(&args, 3)?;
                let page_size: u32 = decode_arg(&args, 4)?;
                Ok(serde_json::to_value(
                    api.get_all_wrap_token_requests_by_to_address_network_class_and_chain_id(
                        &to_address,
                        network_class,
                        chain_id,
                        page_index,
                        page_size,
                    )?,
                )?)
            },
        );

        let api = self.clone();
        builder.method_inline("getAllUnsignedWrapTokenRequests", move |_ctx, args| {
            check_max_args(&args, 2)?;
            let page_index: u32 = decode_arg(&args, 0)?;
            let page_size: u32 = decode_arg(&args, 1)?;
            Ok(serde_json::to_value(
                api.get_all_unsigned_wrap_token_requests(page_index, page_size)?,
            )?)
        });

        let api = self.clone();
        builder.method_inline("getUnwrapTokenRequestByHashAndLog", move |_ctx, args| {
            check_max_args(&args, 2)?;
            let tx_hash: Hash = decode_arg(&args, 0)?;
            let log_index: u32 = decode_arg(&args, 1)?;
            Ok(serde_json::to_value(
                api.get_unwrap_token_request_by_hash_and_log(tx_hash, log_index)?,
            )?)
        });

        let api = self.clone();
        builder.method_inline("getAllUnwrapTokenRequests", move |_ctx, args| {
            check_max_args(&args, 2)?;
            let page_index: u32 = decode_arg(&args, 0)?;
            let page_size: u32 = decode_arg(&args, 1)?;
            Ok(serde_json::to_value(
                api.get_all_unwrap_token_requests(page_index, page_size)?,
            )?)
        });

        let api = self.clone();
        builder.method_inline("getAllUnwrapTokenRequestsByToAddress", move |_ctx, args| {
            check_max_args(&args, 3)?;
            let to_address: String = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            Ok(serde_json::to_value(
                api.get_all_unwrap_token_requests_by_to_address(
                    &to_address,
                    page_index,
                    page_size,
                )?,
            )?)
        });

        let api = self.clone();
        builder.method_inline("getFeeTokenPair", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let zts: ZenonTokenStandard = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.get_fee_token_pair(zts)?)?)
        });
    }
}
