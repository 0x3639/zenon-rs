//! `"embedded.plasma"` JSON-RPC namespace (`rpc/api/embedded/plasma.go`).

use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_abi::constants::ERR_FORBIDDEN_PARAM;
use zenon_abi::definition::{get_plasma_variables_with_params, Listing, PlasmaVariables};

use zenon_chain::CacheReader;
use zenon_common::bytes::string_to_wire_int;
use zenon_common::math::{WireInt, I512};
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, Hash, PLASMA_CONTRACT};
use zenon_nom::{AccountBlock, BLOCK_TYPE_USER_SEND, DYNAMIC_PLASMA_MOMENTUM_VERSION};
use zenon_pow::dp::{self, PRICE_SCALE_FACTOR};
use zenon_vm::{
    available_plasma, available_plasma_v2, fussed_amount_to_plasma,
    get_base_plasma_for_account_block, get_difficulty_for_plasma,
};

use crate::rpc::api::errors::check_page_size;
use crate::rpc::api::utils::{
    get_range, ChainFrontier, Frontier, FrontierSource, ToWire, RPC_MAX_PAGE_SIZE,
};
use crate::rpc::server::decode::{
    bech32_text, bytes, unsigned, value_end, DecodeError, FirstTypeError, FromArg, Members,
};
use crate::rpc::server::raw::match_field;
use crate::rpc::server::{
    decode_arg, decode_params, RpcCallError, RpcContext, RpcService, ServiceBuilder,
};
use crate::zenon::Zenon;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlasmaInfo {
    pub current_plasma: u64,
    pub max_plasma: u64,
    pub qsr_amount: WireInt,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PlasmaInfoMarshal {
    #[serde(rename = "currentPlasma", default)]
    pub current_plasma: u64,
    #[serde(rename = "maxPlasma", default)]
    pub max_plasma: u64,
    #[serde(rename = "qsrAmount", default)]
    pub qsr_amount: String,
}

impl Serialize for PlasmaInfo {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        PlasmaInfoMarshal {
            current_plasma: self.current_plasma,
            max_plasma: self.max_plasma,
            qsr_amount: self.qsr_amount.to_string(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PlasmaInfo {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = PlasmaInfoMarshal::deserialize(deserializer)?;
        Ok(Self {
            current_plasma: aux.current_plasma,
            max_plasma: aux.max_plasma,
            qsr_amount: string_to_wire_int(&aux.qsr_amount),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FusionEntry {
    pub qsr_amount: WireInt,
    pub beneficiary: Address,
    pub expiration_height: u64,
    pub id: Hash,
    pub is_revocable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FusionEntryMarshal {
    #[serde(rename = "qsrAmount", default)]
    pub qsr_amount: String,
    #[serde(default)]
    pub beneficiary: Address,
    #[serde(rename = "expirationHeight", default)]
    pub expiration_height: u64,
    #[serde(default)]
    pub id: Hash,
    #[serde(rename = "isRevocable", default)]
    pub is_revocable: bool,
}

impl Serialize for FusionEntry {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        FusionEntryMarshal {
            qsr_amount: self.qsr_amount.to_string(),
            beneficiary: self.beneficiary,
            expiration_height: self.expiration_height,
            id: self.id,
            is_revocable: self.is_revocable,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for FusionEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = FusionEntryMarshal::deserialize(deserializer)?;
        Ok(Self {
            qsr_amount: string_to_wire_int(&aux.qsr_amount),
            beneficiary: aux.beneficiary,
            expiration_height: aux.expiration_height,
            id: aux.id,
            is_revocable: aux.is_revocable,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FusionEntryList {
    pub qsr_amount: WireInt,
    pub count: usize,
    pub fusions: Vec<FusionEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FusionEntryListMarshal {
    #[serde(rename = "qsrAmount", default)]
    pub qsr_amount: String,
    #[serde(default)]
    pub count: usize,
    #[serde(rename = "list", default)]
    pub fusions: Vec<FusionEntry>,
}

impl Serialize for FusionEntryList {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        FusionEntryListMarshal {
            qsr_amount: self.qsr_amount.to_string(),
            count: self.count,
            fusions: self.fusions.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for FusionEntryList {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = FusionEntryListMarshal::deserialize(deserializer)?;
        Ok(Self {
            qsr_amount: string_to_wire_int(&aux.qsr_amount),
            count: aux.count,
            fusions: aux.fusions,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GetRequiredParam {
    pub self_addr: Address,
    pub block_type: u64,
    pub to_addr: Option<Address>,
    pub data: Vec<u8>,
}

impl FromArg for GetRequiredParam {
    fn from_arg(raw: &[u8]) -> Result<Option<Self>, DecodeError> {
        match raw.first() {
            Some(b'{') => {}
            Some(b'n') => return Ok(None),
            _ => return Err(DecodeError::kind(raw)),
        }
        let mut param = Self::default();
        let (mut self_addr, mut to_addr) = (String::new(), None);
        let mut errors = FirstTypeError::default();
        let mut members = Members::new(raw, 0);
        while let Some(name) = members.next_name() {
            let end = value_end(raw, members.pos);
            let value = &raw[members.pos..end];
            members.pos = end;
            match match_field(&name, &["address", "blockType", "toAddress", "data"]) {
                Some(field @ "address") => errors.set(field, &mut self_addr, bech32_text(value)),
                Some(field @ "blockType") => {
                    errors.set(field, &mut param.block_type, unsigned(value, u64::MAX));
                }
                Some(field @ "toAddress") => match bech32_text(value) {
                    Ok(text) => to_addr = text,
                    Err(err) => errors.keep(field, err),
                },
                Some("data") => param.data = bytes(value)?,
                _ => {}
            }
        }
        errors.into_result()?;

        let parse = |text: &str, context| {
            Address::parse(text).map_err(|err| DecodeError::text(err).about(context))
        };
        if !self_addr.is_empty() {
            param.self_addr = parse(&self_addr, "invalid address")?;
        }
        if let Some(text) = to_addr {
            param.to_addr = Some(parse(&text, "invalid toAddress")?);
        }
        Ok(Some(param))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GetRequiredResult {
    #[serde(rename = "availablePlasma")]
    pub available_plasma: u64,
    #[serde(rename = "basePlasma")]
    pub base_plasma: u64,
    #[serde(rename = "requiredDifficulty")]
    pub required_difficulty: u64,
    #[serde(rename = "requiredFusedPlasma")]
    pub required_fused_plasma: u64,
}

/// What the QSR fused for an account at a frontier gives it.
struct FusedPlasma {
    qsr: I512,
    max: u64,
    /// `max` without what the account's blocks since the frontier have used.
    available: u64,
}

impl FusedPlasma {
    fn of(
        address: Address,
        at: &Frontier,
        cache: &dyn CacheReader,
        spork_enforced: bool,
    ) -> Result<Self, RpcCallError> {
        let qsr = cache
            .get_stake_beneficial_amount(address)
            .map_err(RpcCallError::from_display)?;
        let qsr = I512::from_uint(qsr.widen());
        // go-zenon-v1 also counts the blocks that were confirmed after the frontier
        // (`queryUsedChainPlasmaDelta`).
        let account = at.latest_account(address);
        let (max, available) = if spork_enforced {
            let available = available_plasma_v2(cache, &account);
            (dp::fused_amount_to_plasma(&qsr), available)
        } else {
            let available = available_plasma(cache, &account);
            (fussed_amount_to_plasma(&qsr), available)
        };
        let available = available.map_err(RpcCallError::from_display)?;
        // After a rollback the account can have used less than at the frontier.
        let available = available.min(max);
        Ok(Self {
            qsr,
            max,
            available,
        })
    }
}

/// Implements the `"embedded.plasma"` JSON-RPC namespace.
#[derive(Clone)]
pub struct PlasmaApi {
    params: Arc<ProtocolParams>,
    source: Arc<dyn FrontierSource>,
    /// The call being served.
    call: RpcContext,
}

impl PlasmaApi {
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
    pub(in crate::rpc::api) fn from_source(
        params: Arc<ProtocolParams>,
        source: Arc<dyn FrontierSource>,
    ) -> Self {
        Self {
            params,
            source,
            call: RpcContext::default(),
        }
    }

    pub fn get(&self, address: Address) -> Result<PlasmaInfo, RpcCallError> {
        let at = self.source.frontier()?;
        let cache = at.cache_store()?;
        let spork_enforced = at
            .plasma_ctx(&cache)
            .is_dynamic_plasma_spork_enforced()
            .map_err(RpcCallError::from_display)?;
        let fused = FusedPlasma::of(address, &at, &*cache, spork_enforced)?;
        Ok(PlasmaInfo {
            current_plasma: fused.available,
            max_plasma: fused.max,
            qsr_amount: fused.qsr.to_wire(),
        })
    }

    pub fn get_entries_by_address(
        &self,
        address: Address,
        page_index: u32,
        page_size: u32,
    ) -> Result<FusionEntryList, RpcCallError> {
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;

        let (momentum, ctx) = self.source.frontier_context(PLASMA_CONTRACT)?;
        let mut list =
            Listing::fusions_of(address).collect_while(&*ctx.storage(), || self.call.check())?;
        let amount = list
            .iter()
            .try_fold(I512::ZERO, |sum, f| sum.checked_add(f.amount))
            .ok_or_else(|| RpcCallError::default_code("fused amount overflow"))?;

        list.sort_by_cached_key(|f| (f.expiration_height, f.beneficiary.to_string(), f.id));

        let list_len = list.len();
        let (start, end) = get_range(page_index, page_size, list_len as u32);
        let fusions = list[start..end]
            .iter()
            .map(|info| FusionEntry {
                qsr_amount: info.amount.to_wire(),
                beneficiary: info.beneficiary,
                expiration_height: info.expiration_height,
                id: info.id,
                is_revocable: momentum.height >= info.expiration_height,
            })
            .collect();

        Ok(FusionEntryList {
            qsr_amount: amount.to_wire(),
            count: list_len,
            fusions,
        })
    }

    pub fn get_required_pow_for_account_block(
        &self,
        param: GetRequiredParam,
    ) -> Result<GetRequiredResult, RpcCallError> {
        // The price depends on the spork state of the momentum the quoted block will acknowledge.
        let at = self.source.frontier()?;
        let frontier_momentum = at.momentum();
        let cache = at.cache_store()?;
        let plasma_ctx = at.plasma_ctx(&cache);

        let mut block = AccountBlock {
            block_type: param.block_type,
            address: param.self_addr,
            data: param.data,
            momentum_acknowledged: frontier_momentum.identifier(),
            ..Default::default()
        };

        if let Some(to_addr) = param.to_addr {
            block.to_address = to_addr;
        } else if param.block_type == BLOCK_TYPE_USER_SEND {
            return Err(RpcCallError::default_code("toAddress is nil"));
        }

        let base_plasma = get_base_plasma_for_account_block(&plasma_ctx, &block)
            .map_err(RpcCallError::from_display)?;

        let spork_enforced = plasma_ctx
            .is_dynamic_plasma_spork_enforced()
            .map_err(RpcCallError::from_display)?;
        let dynamic_plasma_active =
            spork_enforced && frontier_momentum.version >= DYNAMIC_PLASMA_MOMENTUM_VERSION;

        let fused = FusedPlasma::of(param.self_addr, &at, &*cache, spork_enforced)?;
        let avail_plasma = fused.available;

        let required_fused_plasma = if dynamic_plasma_active {
            scale_by_price(base_plasma, frontier_momentum.next_fusion_price)?
        } else {
            base_plasma
        };

        if avail_plasma >= required_fused_plasma {
            return Ok(GetRequiredResult {
                available_plasma: avail_plasma,
                base_plasma,
                required_difficulty: 0,
                required_fused_plasma,
            });
        }

        let required_difficulty = if dynamic_plasma_active {
            let effective_plasma =
                plasma_at_price(avail_plasma, frontier_momentum.next_fusion_price);
            let required_work_plasma = base_plasma.saturating_sub(effective_plasma);
            let scaled = scale_by_price(required_work_plasma, frontier_momentum.next_work_price)?;
            dp::get_difficulty_for_plasma(scaled).map_err(RpcCallError::from_display)?
        } else if spork_enforced {
            dp::get_difficulty_for_plasma(base_plasma - avail_plasma)
                .map_err(RpcCallError::from_display)?
        } else {
            get_difficulty_for_plasma(base_plasma - avail_plasma)
                .map_err(RpcCallError::from_display)?
        };

        Ok(GetRequiredResult {
            available_plasma: avail_plasma,
            base_plasma,
            required_difficulty,
            required_fused_plasma,
        })
    }

    pub fn get_variables(&self) -> Result<PlasmaVariables, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(PLASMA_CONTRACT)?;
        get_plasma_variables_with_params(&*ctx.storage(), &self.params)
            .map_err(RpcCallError::from_display)
    }
}

/// `plasma * PRICE_SCALE_FACTOR / price` over exact integers, at most `u64::MAX`; nothing when there
/// is no price.
fn plasma_at_price(plasma: u64, price: u64) -> u64 {
    (u128::from(plasma) * u128::from(PRICE_SCALE_FACTOR))
        .checked_div(u128::from(price))
        .map_or(0, |plasma| u64::try_from(plasma).unwrap_or(u64::MAX))
}

/// `ceil(plasma * price / PRICE_SCALE_FACTOR)` over exact (non-negative) integers, rejecting a
/// result that does not fit `uint64` with `ErrForbiddenParam` (Go big-int `Div` + `IsUint64`).
fn scale_by_price(plasma: u64, price: u64) -> Result<u64, RpcCallError> {
    let num = u128::from(plasma) * u128::from(price) + u128::from(PRICE_SCALE_FACTOR - 1);
    u64::try_from(num / u128::from(PRICE_SCALE_FACTOR))
        .map_err(|_| RpcCallError::from_display(ERR_FORBIDDEN_PARAM))
}

impl RpcService for PlasmaApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let api = self.clone();
        builder.method("get", move |_ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let addr: Address = decode_arg(&args, 0)?;
            api.get(addr)
        });

        let api = self.clone();
        builder.method("getEntriesByAddress", move |ctx, params| {
            let args = decode_params(&params, 3, 3)?;
            let addr: Address = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            let api = api.clone().with_context(ctx);
            api.get_entries_by_address(addr, page_index, page_size)
        });

        let api = self.clone();
        builder.method("getRequiredPoWForAccountBlock", move |_ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let param: GetRequiredParam = decode_arg(&args, 0)?;
            api.get_required_pow_for_account_block(param)
        });

        let api = self.clone();
        builder.method("getVariables", move |_ctx, params| {
            decode_params(&params, 0, 0)?;
            api.get_variables()
        });
    }
}
