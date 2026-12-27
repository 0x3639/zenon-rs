//! `"embedded.bridge"` JSON-RPC namespace (`rpc/api/embedded/bridge.go`).

use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize};
use zenon_abi::abi::{go_strings_to_lower, GoString};
use zenon_abi::constants::{ERR_DATA_NON_EXISTENT, ERR_TOKEN_NOT_FOUND, ERR_UNKNOWN_NETWORK};
use zenon_abi::definition::{
    get_bridge_info_variable_with_params, get_network_info_variable,
    get_orchestrator_info_variable, get_security_info_variable_with_params, get_token_info,
    get_unwrap_token_request_by_tx_hash_and_log, get_wrap_token_request_by_id,
    get_zts_fees_info_variable, parse_unwrap_token_request, parse_wrap_token_request,
    peek_unwrap_token_request, peek_wrap_token_request, scan_unwrap_token_requests,
    scan_wrap_token_requests, BridgeInfoVariable, DefinitionError, Listing, NetworkInfo,
    OrchestratorInfo, SecurityInfoVariable, TokenPair, UnwrapTokenRequest as DefUnwrapTokenRequest,
    WrapTokenRequest as DefWrapTokenRequest, ZtsFeesInfo,
};

use zenon_common::params::ProtocolParams;
use zenon_common::storage::KvRead;
use zenon_common::types::{Address, Hash, ZenonTokenStandard, BRIDGE_CONTRACT, TOKEN_CONTRACT};

use crate::rpc::api::embedded::shared::{get_time_challenges, TimeChallengesList};
use crate::rpc::api::embedded::sorted_page::{select_page, PageWindow, MAX_HELD};
use crate::rpc::api::errors::check_page_size;
use crate::rpc::api::ledger_types::{ledger_token_info_to_rpc, Token};
use crate::rpc::api::utils::{
    get_range, string_to_i512, ChainFrontier, FrontierContext, FrontierSource, RPC_MAX_PAGE_SIZE,
};
use crate::rpc::server::{
    decode_arg, decode_params, RpcCallError, RpcContext, RpcService, ServiceBuilder,
};
use crate::zenon::Zenon;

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

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// The wrap requests on one page of those that `match_fn` accepts, and how many it accepts. The
/// walk ends with `call`.
fn scan_wrap_requests<C, M>(
    call: &RpcContext,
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

    let visit = |key: &[u8], value: &[u8]| {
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
    };
    scan_wrap_token_requests(storage, || call.check(), visit)?;
    call.check()?;

    Ok((page, count))
}

/// A request on the page of a sorted list: decoded on the way, or as it is stored.
enum Found<T> {
    Decoded(T),
    Stored(Vec<u8>, Vec<u8>),
}

impl<T> Found<T> {
    /// The request, decoded by `parse` if it is not yet.
    fn decode(
        self,
        call: &RpcContext,
        parse: fn(&[u8], &[u8]) -> Result<T, DefinitionError>,
    ) -> Result<T, RpcCallError> {
        match self {
            Self::Decoded(request) => Ok(request),
            Self::Stored(key, value) => {
                call.check()?;
                Ok(parse(&key, &value)?)
            }
        }
    }
}

/// The unsigned wrap requests on one page, oldest first, and how many there are. Every request is
/// decoded once; walks for a later page only read what sorts them. The walk ends with `call`.
pub(super) fn select_unsigned_wrap_requests(
    call: &RpcContext,
    storage: &dyn KvRead,
    page: PageWindow,
    max_held: usize,
) -> Result<(Vec<DefWrapTokenRequest>, usize), RpcCallError> {
    let (page, count) = select_page(call, page, max_held, |walk| {
        let mut seq = 0usize;
        let visit = |key: &[u8], value: &[u8]| {
            seq += 1;
            let place = |height: u64, id: Hash| (height, Reverse(id), Reverse(seq));
            let head = peek_wrap_token_request(key, value).filter(|_| !walk.is_first());
            if let Some(head) = head {
                if !head.is_signed {
                    let place = place(head.creation_momentum_height, head.id);
                    walk.add(place, || Found::Stored(key.to_vec(), value.to_vec()));
                }
                return Ok(());
            }
            let request = parse_wrap_token_request(key, value)?;
            if request.signature.is_empty() {
                let place = place(request.creation_momentum_height, request.id);
                walk.add(place, || Found::Decoded(request));
            }
            Ok(())
        };
        scan_wrap_token_requests(storage, || call.check(), visit)
    })?;
    let page = page
        .into_iter()
        .map(|found| found.decode(call, parse_wrap_token_request))
        .collect::<Result<_, _>>()?;
    call.check()?;
    Ok((page, count))
}

type BytePredicate = Box<dyn Fn(&[u8]) -> bool>;

/// The network's token pair for `token_address`, else `ErrUnknownNetwork` / `ErrTokenNotFound`.
fn active_pair(
    storage: &dyn KvRead,
    network_class: u32,
    chain_id: u32,
    token_address: &GoString,
) -> Result<TokenPair, DefinitionError> {
    let network = get_network_info_variable(storage, network_class, chain_id)?;
    if network.name.is_empty() {
        return Err(DefinitionError::Vm(ERR_UNKNOWN_NETWORK));
    }
    network
        .token_pairs
        .into_iter()
        .flatten()
        .find(|pair| pair.token_address == *token_address)
        .ok_or(DefinitionError::Vm(ERR_TOKEN_NOT_FOUND))
}

/// The redeem delays of the token pairs that requests were made for.
struct RedeemDelays<'a> {
    storage: &'a dyn KvRead,
    /// By network class, chain id and token address. `None` for a pair that is not there anymore.
    seen: HashMap<(u32, u32, GoString), Option<u32>>,
}

impl RedeemDelays<'_> {
    fn get(
        &mut self,
        network_class: u32,
        chain_id: u32,
        token_address: &[u8],
    ) -> Result<Option<u32>, RpcCallError> {
        let pair = (network_class, chain_id, GoString::from(token_address));
        if let Some(delay) = self.seen.get(&pair) {
            return Ok(*delay);
        }
        let delay = match active_pair(self.storage, network_class, chain_id, &pair.2) {
            Ok(pair) => Some(pair.redeem_delay),
            Err(DefinitionError::Vm(ERR_UNKNOWN_NETWORK | ERR_TOKEN_NOT_FOUND)) => None,
            Err(e) => return Err(e.into()),
        };
        self.seen.insert(pair, delay);
        Ok(delay)
    }
}

/// The unwrap requests on one page of those to an address that `is_wanted`, newest first, with
/// the redeem delays of their token pairs, and how many there are. Requests whose network or pair
/// has been removed since are left out, and so are, without being decoded, those that are no
/// `candidate`. As [`select_unsigned_wrap_requests`] otherwise.
pub(super) fn select_unwrap_requests(
    call: &RpcContext,
    storage: &dyn KvRead,
    candidate: impl Fn(&[u8]) -> bool,
    is_wanted: impl Fn(&Address) -> bool,
    page: PageWindow,
    max_held: usize,
) -> Result<(Vec<(DefUnwrapTokenRequest, u32)>, usize), RpcCallError> {
    let mut delays = RedeemDelays {
        storage,
        seen: HashMap::new(),
    };
    let (page, count) = select_page(call, page, max_held, |walk| {
        let mut seq = 0usize;
        let visit = |key: &[u8], value: &[u8]| {
            seq += 1;
            if !candidate(value) {
                return Ok(());
            }
            let place = |height: u64, tx: Hash, log: u32| (Reverse(height), tx, log, seq);
            let head = peek_unwrap_token_request(key, value).filter(|_| !walk.is_first());
            if let Some(head) = head {
                let place = place(
                    head.registration_momentum_height,
                    head.transaction_hash,
                    head.log_index,
                );
                if walk.passes_by(&place) || !is_wanted(&head.to_address) {
                    return Ok(());
                }
                let delay = delays.get(head.network_class, head.chain_id, head.token_address)?;
                if let Some(delay) = delay {
                    let stored = || (Found::Stored(key.to_vec(), value.to_vec()), delay);
                    walk.add(place, stored);
                }
                return Ok(());
            }
            let request = parse_unwrap_token_request(key, value)?;
            if !is_wanted(&request.to_address) {
                return Ok(());
            }
            let token_address = request.token_address.as_bytes();
            let delay = delays.get(request.network_class, request.chain_id, token_address)?;
            if let Some(delay) = delay {
                let place = place(
                    request.registration_momentum_height,
                    request.transaction_hash,
                    request.log_index,
                );
                walk.add(place, || (Found::Decoded(request), delay));
            }
            Ok(())
        };
        scan_unwrap_token_requests(storage, || call.check(), visit)
    })?;
    let page = page
        .into_iter()
        .map(|(found, delay)| Ok((found.decode(call, parse_unwrap_token_request)?, delay)))
        .collect::<Result<_, RpcCallError>>()?;
    call.check()?;
    Ok((page, count))
}

/// The tokens that the requests of one answer name, each read once.
struct Tokens {
    context: FrontierContext,
    seen: HashMap<ZenonTokenStandard, Option<Token>>,
}

impl Tokens {
    /// The tokens at the frontier from which `ctx` has the requests.
    fn at_frontier_of(ctx: &FrontierContext) -> Result<Self, RpcCallError> {
        Ok(Self {
            context: ctx.of(TOKEN_CONTRACT)?,
            seen: HashMap::new(),
        })
    }

    fn get(&mut self, zts: ZenonTokenStandard) -> Result<Option<Token>, RpcCallError> {
        if let Some(token) = self.seen.get(&zts) {
            return Ok(token.clone());
        }
        let token = match get_token_info(&*self.context.storage(), zts) {
            Ok(info) => Some(ledger_token_info_to_rpc(&info)),
            Err(DefinitionError::Vm(ERR_DATA_NON_EXISTENT)) => None,
            Err(e) => return Err(RpcCallError::from_display(e)),
        };
        self.seen.insert(zts, token.clone());
        Ok(token)
    }
}

/// Implements the `"embedded.bridge"` JSON-RPC namespace.
#[derive(Clone)]
pub struct BridgeApi {
    params: Arc<ProtocolParams>,
    source: Arc<dyn FrontierSource>,
    /// The call being served.
    call: RpcContext,
}

impl BridgeApi {
    pub fn new(z: &Arc<dyn Zenon>) -> Self {
        Self {
            params: z.params(),
            source: ChainFrontier::new(z.chain(), z.params()),
            call: RpcContext::default(),
        }
    }

    pub fn with_context(mut self, call: RpcContext) -> Self {
        self.call = call;
        self
    }

    #[cfg(test)]
    pub(super) fn from_source(
        params: Arc<ProtocolParams>,
        source: Arc<dyn FrontierSource>,
    ) -> Self {
        Self {
            params,
            source,
            call: RpcContext::default(),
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
        get_time_challenges(
            &*ctx.storage(),
            &[
                "NominateGuardians",
                "ChangeTssECDSAPubKey",
                "ChangeAdministrator",
                "SetTokenPair",
            ],
        )
    }

    pub fn get_network_info(
        &self,
        network_class: u32,
        chain_id: u32,
    ) -> Result<NetworkInfo, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        // A network that cannot be read is reported like one that is not there.
        Ok(
            get_network_info_variable(&*ctx.storage(), network_class, chain_id)
                .unwrap_or_else(|_| NetworkInfo::missing()),
        )
    }

    pub fn get_all_networks(
        &self,
        page_index: u32,
        page_size: u32,
    ) -> Result<NetworkInfoList, RpcCallError> {
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        self.call.check()?;
        let list = Listing::networks().collect_while(&*ctx.storage(), || self.call.check())?;
        self.call.check()?;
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
        let token = Tokens::at_frontier_of(&ctx)?.get(req.token_standard)?;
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
        if page.is_empty() {
            return Ok(WrapTokenRequestList { count, list });
        }
        let mut tokens = Tokens::at_frontier_of(ctx)?;
        for req in page {
            let token = tokens.get(req.token_standard)?;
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
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        let (page, count) =
            scan_wrap_requests::<fn(&[u8]) -> bool, fn(&DefWrapTokenRequest) -> bool>(
                &self.call,
                &*ctx.storage(),
                None,
                None,
                page_index,
                page_size,
            )?;
        self.wrap_request_list(&ctx, page, count)
    }

    pub fn get_all_wrap_token_requests_by_to_address(
        &self,
        to_address: &str,
        page_index: u32,
        page_size: u32,
    ) -> Result<WrapTokenRequestList, RpcCallError> {
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
        let to_lower = go_strings_to_lower(to_address);
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        let (page, count) = if to_lower.is_empty() {
            scan_wrap_requests::<fn(&[u8]) -> bool, fn(&DefWrapTokenRequest) -> bool>(
                &self.call,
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
                &self.call,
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
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
        let to_lower = go_strings_to_lower(to_address);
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
        let (page, count) = scan_wrap_requests(
            &self.call,
            &*ctx.storage(),
            cand,
            Some(matcher),
            page_index,
            page_size,
        )?;
        self.wrap_request_list(&ctx, page, count)
    }

    pub fn get_all_unsigned_wrap_token_requests(
        &self,
        page_index: u32,
        page_size: u32,
    ) -> Result<WrapTokenRequestList, RpcCallError> {
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        let page = PageWindow::new(page_index, page_size);
        let (page, count) =
            select_unsigned_wrap_requests(&self.call, &*ctx.storage(), page, MAX_HELD)?;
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
        let token_pair = active_pair(
            &*ctx.storage(),
            req.network_class,
            req.chain_id,
            &req.token_address,
        )?;
        let token = Tokens::at_frontier_of(&ctx)?.get(req.token_standard)?;
        let momentum = ctx
            .get_frontier_momentum()
            .map_err(RpcCallError::from_display)?
            .ok_or_else(|| RpcCallError::default_code("frontier momentum is missing"))?;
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
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        let page = PageWindow::new(page_index, page_size);
        self.unwrap_request_list(&ctx, |_| true, |_| true, page)
    }

    pub fn get_all_unwrap_token_requests_by_to_address(
        &self,
        to_address: &str,
        page_index: u32,
        page_size: u32,
    ) -> Result<UnwrapTokenRequestList, RpcCallError> {
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
        let (_, ctx) = self.source.frontier_context(BRIDGE_CONTRACT)?;
        let page = PageWindow::new(page_index, page_size);
        if to_address.is_empty() {
            return self.unwrap_request_list(&ctx, |_| true, |_| true, page);
        }
        let wanted = Address::parse(to_address).ok();
        let candidate =
            |value: &[u8]| wanted.is_none_or(|wanted| contains_subslice(value, wanted.bytes()));
        let is_wanted = |address: &Address| address.to_string() == to_address;
        self.unwrap_request_list(&ctx, candidate, is_wanted, page)
    }

    fn unwrap_request_list(
        &self,
        ctx: &FrontierContext,
        candidate: impl Fn(&[u8]) -> bool,
        is_wanted: impl Fn(&Address) -> bool,
        page: PageWindow,
    ) -> Result<UnwrapTokenRequestList, RpcCallError> {
        let storage = ctx.storage();
        let (page, count) =
            select_unwrap_requests(&self.call, &*storage, candidate, is_wanted, page, MAX_HELD)?;
        let mut list = Vec::with_capacity(page.len());
        if page.is_empty() {
            return Ok(UnwrapTokenRequestList { count, list });
        }
        let momentum = ctx
            .get_frontier_momentum()
            .map_err(RpcCallError::from_display)?
            .ok_or_else(|| RpcCallError::default_code("frontier momentum is missing"))?;
        let mut tokens = Tokens::at_frontier_of(ctx)?;
        for (req, redeem_delay) in page {
            let token = tokens.get(req.token_standard)?;
            let redeemable_in = countdown_from(
                req.registration_momentum_height,
                redeem_delay,
                momentum.height,
            );
            list.push(UnwrapTokenRequest {
                inner: req,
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
        builder.method("getBridgeInfo", move |_ctx, params| {
            decode_params(&params, 0, 0)?;
            api.get_bridge_info()
        });

        let api = self.clone();
        builder.method("getSecurityInfo", move |_ctx, params| {
            decode_params(&params, 0, 0)?;
            api.get_security_info()
        });

        let api = self.clone();
        builder.method("getOrchestratorInfo", move |_ctx, params| {
            decode_params(&params, 0, 0)?;
            api.get_orchestrator_info()
        });

        let api = self.clone();
        builder.method("getTimeChallengesInfo", move |_ctx, params| {
            decode_params(&params, 0, 0)?;
            api.get_time_challenges_info()
        });

        let api = self.clone();
        builder.method("getNetworkInfo", move |_ctx, params| {
            let args = decode_params(&params, 2, 2)?;
            let network_class: u32 = decode_arg(&args, 0)?;
            let chain_id: u32 = decode_arg(&args, 1)?;
            api.get_network_info(network_class, chain_id)
        });

        let api = self.clone();
        builder.method("getAllNetworks", move |ctx, params| {
            let args = decode_params(&params, 2, 2)?;
            let page_index: u32 = decode_arg(&args, 0)?;
            let page_size: u32 = decode_arg(&args, 1)?;
            let api = api.clone().with_context(ctx);
            api.get_all_networks(page_index, page_size)
        });

        let api = self.clone();
        builder.method("getWrapTokenRequestById", move |_ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let id: Hash = decode_arg(&args, 0)?;
            api.get_wrap_token_request_by_id(id)
        });

        let api = self.clone();
        builder.method("getAllWrapTokenRequests", move |ctx, params| {
            let args = decode_params(&params, 2, 2)?;
            let page_index: u32 = decode_arg(&args, 0)?;
            let page_size: u32 = decode_arg(&args, 1)?;
            let api = api.clone().with_context(ctx);
            api.get_all_wrap_token_requests(page_index, page_size)
        });

        let api = self.clone();
        builder.method("getAllWrapTokenRequestsByToAddress", move |ctx, params| {
            let args = decode_params(&params, 3, 3)?;
            let to_address: String = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            let api = api.clone().with_context(ctx);
            api.get_all_wrap_token_requests_by_to_address(&to_address, page_index, page_size)
        });

        let api = self.clone();
        builder.method(
            "getAllWrapTokenRequestsByToAddressNetworkClassAndChainId",
            move |ctx, params| {
                let args = decode_params(&params, 5, 5)?;
                let to_address: String = decode_arg(&args, 0)?;
                let network_class: u32 = decode_arg(&args, 1)?;
                let chain_id: u32 = decode_arg(&args, 2)?;
                let page_index: u32 = decode_arg(&args, 3)?;
                let page_size: u32 = decode_arg(&args, 4)?;
                let api = api.clone().with_context(ctx);
                api.get_all_wrap_token_requests_by_to_address_network_class_and_chain_id(
                    &to_address,
                    network_class,
                    chain_id,
                    page_index,
                    page_size,
                )
            },
        );

        let api = self.clone();
        builder.method("getAllUnsignedWrapTokenRequests", move |ctx, params| {
            let args = decode_params(&params, 2, 2)?;
            let page_index: u32 = decode_arg(&args, 0)?;
            let page_size: u32 = decode_arg(&args, 1)?;
            let api = api.clone().with_context(ctx);
            api.get_all_unsigned_wrap_token_requests(page_index, page_size)
        });

        let api = self.clone();
        builder.method("getUnwrapTokenRequestByHashAndLog", move |_ctx, params| {
            let args = decode_params(&params, 2, 2)?;
            let tx_hash: Hash = decode_arg(&args, 0)?;
            let log_index: u32 = decode_arg(&args, 1)?;
            api.get_unwrap_token_request_by_hash_and_log(tx_hash, log_index)
        });

        let api = self.clone();
        builder.method("getAllUnwrapTokenRequests", move |ctx, params| {
            let args = decode_params(&params, 2, 2)?;
            let page_index: u32 = decode_arg(&args, 0)?;
            let page_size: u32 = decode_arg(&args, 1)?;
            let api = api.clone().with_context(ctx);
            api.get_all_unwrap_token_requests(page_index, page_size)
        });

        let api = self.clone();
        builder.method(
            "getAllUnwrapTokenRequestsByToAddress",
            move |ctx, params| {
                let args = decode_params(&params, 3, 3)?;
                let to_address: String = decode_arg(&args, 0)?;
                let page_index: u32 = decode_arg(&args, 1)?;
                let page_size: u32 = decode_arg(&args, 2)?;
                let api = api.clone().with_context(ctx);
                api.get_all_unwrap_token_requests_by_to_address(&to_address, page_index, page_size)
            },
        );

        let api = self.clone();
        builder.method("getFeeTokenPair", move |_ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let zts: ZenonTokenStandard = decode_arg(&args, 0)?;
            api.get_fee_token_pair(zts)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Not even what is on the page is decoded for a call that has ended.
    #[test]
    fn a_found_request_is_decoded_only_while_the_call_goes_on() {
        let stored = || Found::Stored(vec![1; 40], vec![1]);
        let call = RpcContext::default();
        let err = stored().decode(&call, parse_wrap_token_request);
        assert_ne!(err.unwrap_err().message(), "context canceled");
        call.cancel.cancel();
        let err = stored().decode(&call, parse_wrap_token_request);
        assert_eq!(err.unwrap_err().message(), "context canceled");
    }
}
