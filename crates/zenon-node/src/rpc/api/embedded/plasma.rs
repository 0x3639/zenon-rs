//! `"embedded.plasma"` JSON-RPC namespace (`rpc/api/embedded/plasma.go`).

use std::cmp::Ordering;
use std::sync::Arc;

use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::ToPrimitive;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_abi::constants::ERR_FORBIDDEN_PARAM;
use zenon_abi::definition::{
    get_fusion_info_list_by_owner, get_plasma_variables_with_params, PlasmaVariables,
};
use zenon_chain::store::Account;
use zenon_chain::Chain;
use zenon_common::bytes::string_to_big_int;
use zenon_common::crypto::{decode_base64_go_std, encode_base64_std};
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, Hash, PLASMA_CONTRACT};
use zenon_nom::{AccountBlock, BLOCK_TYPE_USER_SEND, DYNAMIC_PLASMA_MOMENTUM_VERSION};
use zenon_pow::dp::{self, PRICE_SCALE_FACTOR};
use zenon_vm::vm_context::{new_account_context_with_params, AccountVmContext};
use zenon_vm::{
    available_plasma, available_plasma_v2, fussed_amount_to_plasma,
    get_base_plasma_for_account_block, get_difficulty_for_plasma,
};

use crate::rpc::api::errors::err_page_size_param_too_big;
use crate::rpc::api::utils::{get_frontier_context, get_range, RPC_MAX_PAGE_SIZE};
use crate::rpc::server::{check_max_args, decode_arg, RpcCallError, RpcService, ServiceBuilder};
use crate::zenon::Zenon;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlasmaInfo {
    pub current_plasma: u64,
    pub max_plasma: u64,
    pub qsr_amount: BigInt,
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
            qsr_amount: string_to_big_int(&aux.qsr_amount),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FusionEntry {
    pub qsr_amount: BigInt,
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
            qsr_amount: string_to_big_int(&aux.qsr_amount),
            beneficiary: aux.beneficiary,
            expiration_height: aux.expiration_height,
            id: aux.id,
            is_revocable: aux.is_revocable,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FusionEntryList {
    pub qsr_amount: BigInt,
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
            qsr_amount: string_to_big_int(&aux.qsr_amount),
            count: aux.count,
            fusions: aux.fusions,
        })
    }
}

fn deserialize_go_bytes<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(Vec::new()),
        Some(serde_json::Value::String(s)) => {
            if s.is_empty() {
                Ok(Vec::new())
            } else {
                decode_base64_go_std(&s).map_err(serde::de::Error::custom)
            }
        }
        Some(serde_json::Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let b = item
                    .as_u64()
                    .and_then(|v| u8::try_from(v).ok())
                    .ok_or_else(|| serde::de::Error::custom("invalid byte array element"))?;
                out.push(b);
            }
            Ok(out)
        }
        _ => Err(serde::de::Error::custom("expected base64 string or null")),
    }
}

fn serialize_go_bytes<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&encode_base64_std(bytes))
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GetRequiredParam {
    #[serde(rename = "address", default)]
    pub self_addr: Address,
    #[serde(rename = "blockType", default)]
    pub block_type: u64,
    #[serde(rename = "toAddress", default)]
    pub to_addr: Option<Address>,
    #[serde(
        default,
        deserialize_with = "deserialize_go_bytes",
        serialize_with = "serialize_go_bytes"
    )]
    pub data: Vec<u8>,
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

/// Implements the `"embedded.plasma"` JSON-RPC namespace.
#[derive(Clone)]
pub struct PlasmaApi {
    chain: Arc<dyn Chain>,
    params: Arc<ProtocolParams>,
}

impl PlasmaApi {
    pub fn new(z: &Arc<dyn Zenon>) -> Self {
        Self {
            chain: z.chain(),
            params: z.params(),
        }
    }

    #[cfg(test)]
    pub(super) fn from_chain(chain: Arc<dyn Chain>, params: Arc<ProtocolParams>) -> Self {
        Self { chain, params }
    }

    pub fn get(&self, address: Address) -> Result<PlasmaInfo, RpcCallError> {
        let (_, ctx) = get_frontier_context(&self.chain, &self.params, address)?;
        let store = self
            .chain
            .get_frontier_momentum_store()
            .ok_or_else(|| RpcCallError::default_code("frontier momentum store is unavailable"))?;
        let amount = store
            .get_stake_beneficial_amount(address)
            .map_err(RpcCallError::from_display)?;

        let cache = ctx
            .cache_store()
            .ok_or_else(|| RpcCallError::default_code("frontier cache store is unavailable"))?;
        let (available_p, max_p) = if ctx.is_dynamic_plasma_spork_enforced() {
            let avail = available_plasma_v2(&*cache, &ctx).map_err(RpcCallError::from_display)?;
            (avail, dp::fused_amount_to_plasma(&amount))
        } else {
            let avail = available_plasma(&*cache, &ctx).map_err(RpcCallError::from_display)?;
            (avail, fussed_amount_to_plasma(&amount))
        };

        Ok(PlasmaInfo {
            current_plasma: available_p,
            max_plasma: max_p,
            qsr_amount: amount,
        })
    }

    pub fn get_entries_by_address(
        &self,
        address: Address,
        page_index: u32,
        page_size: u32,
    ) -> Result<FusionEntryList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }

        let (momentum, ctx) = get_frontier_context(&self.chain, &self.params, PLASMA_CONTRACT)?;
        let (mut list, amount) = get_fusion_info_list_by_owner(&*ctx.storage(), address)
            .map_err(RpcCallError::from_display)?;

        list.sort_by(|a, b| match a.expiration_height.cmp(&b.expiration_height) {
            Ordering::Equal => a.beneficiary.to_string().cmp(&b.beneficiary.to_string()),
            ord => ord,
        });

        let list_len = list.len();
        let (start, end) = get_range(page_index, page_size, list_len as u32);
        let fusions = list[start..end]
            .iter()
            .map(|info| FusionEntry {
                qsr_amount: info.amount.clone(),
                beneficiary: info.beneficiary,
                expiration_height: info.expiration_height,
                id: info.id,
                is_revocable: momentum.height >= info.expiration_height,
            })
            .collect();

        Ok(FusionEntryList {
            qsr_amount: amount,
            count: list_len,
            fusions,
        })
    }

    pub fn get_required_pow_for_account_block(
        &self,
        param: GetRequiredParam,
    ) -> Result<GetRequiredResult, RpcCallError> {
        let momentum_store = self
            .chain
            .get_frontier_momentum_store()
            .ok_or_else(|| RpcCallError::default_code("frontier momentum store is unavailable"))?;
        let frontier_momentum = momentum_store
            .get_frontier_momentum()
            .map_err(RpcCallError::from_display)?
            .ok_or_else(|| RpcCallError::default_code("frontier momentum is missing"))?;

        let cache_store = self
            .chain
            .get_cache_store(frontier_momentum.identifier())
            .ok_or_else(|| {
                RpcCallError::default_code(format!(
                    "can't find cache store for frontier {:?}",
                    frontier_momentum.identifier()
                ))
            })?;

        let ctx = new_account_context_with_params(
            Some(momentum_store),
            Some(self.chain.get_frontier_account_store(param.self_addr)),
            Some(cache_store),
            None,
            Arc::clone(&self.params),
        );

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

        let base_plasma =
            get_base_plasma_for_account_block(&ctx, &block).map_err(RpcCallError::from_display)?;

        let spork_enforced = ctx.is_dynamic_plasma_spork_enforced();
        let dynamic_plasma_active =
            spork_enforced && frontier_momentum.version >= DYNAMIC_PLASMA_MOMENTUM_VERSION;

        let cache = ctx
            .cache_store()
            .ok_or_else(|| RpcCallError::default_code("frontier cache store is unavailable"))?;
        let avail_plasma = if spork_enforced {
            available_plasma_v2(&*cache, &ctx).map_err(RpcCallError::from_display)?
        } else {
            available_plasma(&*cache, &ctx).map_err(RpcCallError::from_display)?
        };

        let required_fused_plasma = if dynamic_plasma_active {
            let num = BigInt::from(base_plasma) * BigInt::from(frontier_momentum.next_fusion_price)
                + BigInt::from(PRICE_SCALE_FACTOR - 1);
            let scaled = num.div_floor(&BigInt::from(PRICE_SCALE_FACTOR));
            scaled
                .to_u64()
                .ok_or_else(|| RpcCallError::from_display(ERR_FORBIDDEN_PARAM))?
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
                avail_plasma * PRICE_SCALE_FACTOR / frontier_momentum.next_fusion_price;
            let required_work_plasma = base_plasma.saturating_sub(effective_plasma);

            let num = BigInt::from(required_work_plasma)
                * BigInt::from(frontier_momentum.next_work_price)
                + BigInt::from(PRICE_SCALE_FACTOR - 1);
            let price_scaled = num.div_floor(&BigInt::from(PRICE_SCALE_FACTOR));
            let scaled_u64 = price_scaled
                .to_u64()
                .ok_or_else(|| RpcCallError::from_display(ERR_FORBIDDEN_PARAM))?;
            dp::get_difficulty_for_plasma(scaled_u64).map_err(RpcCallError::from_display)?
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
        let (_, ctx) = get_frontier_context(&self.chain, &self.params, PLASMA_CONTRACT)?;
        get_plasma_variables_with_params(&*ctx.storage(), &self.params)
            .map_err(RpcCallError::from_display)
    }
}

impl RpcService for PlasmaApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let api = self.clone();
        builder.method("get", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let addr: Address = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.get(addr)?)?)
        });

        let api = self.clone();
        builder.method("getEntriesByAddress", move |_ctx, args| {
            check_max_args(&args, 3)?;
            let addr: Address = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            Ok(serde_json::to_value(
                api.get_entries_by_address(addr, page_index, page_size)?,
            )?)
        });

        let api = self.clone();
        builder.method("getRequiredPoWForAccountBlock", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let param: GetRequiredParam = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(
                api.get_required_pow_for_account_block(param)?,
            )?)
        });

        let api = self.clone();
        builder.method("getVariables", move |_ctx, args| {
            check_max_args(&args, 0)?;
            Ok(serde_json::to_value(api.get_variables()?)?)
        });
    }
}
