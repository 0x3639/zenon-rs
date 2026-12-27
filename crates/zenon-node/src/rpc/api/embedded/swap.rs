//! `"embedded.swap"` JSON-RPC namespace (`rpc/api/embedded/swap.go`).

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_abi::constants::ERR_DATA_NON_EXISTENT;
use zenon_abi::definition::{get_swap_assets_by_key_id_hash, DefinitionError, Listing};
use zenon_common::math::WireInt;

use zenon_chain::Chain;
use zenon_common::bytes::string_to_wire_int;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Hash, PILLAR_CONTRACT, SWAP_CONTRACT};
use zenon_consensus::Consensus;
use zenon_vm::embedded::implementation::group_a::swap::apply_decay;

use crate::rpc::api::utils::get_frontier_context;
use crate::rpc::api::utils::ToWire;
use crate::rpc::server::{
    decode_arg, decode_params, RpcCallError, RpcContext, RpcService, ServiceBuilder,
};
use crate::zenon::Zenon;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwapAssetEntry {
    pub key_id_hash: String,
    pub znn: WireInt,
    pub qsr: WireInt,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SwapAssetEntryMarshal {
    #[serde(rename = "keyIdHash", default)]
    pub key_id_hash: String,
    #[serde(default)]
    pub znn: String,
    #[serde(default)]
    pub qsr: String,
}

impl Serialize for SwapAssetEntry {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        SwapAssetEntryMarshal {
            key_id_hash: self.key_id_hash.clone(),
            znn: self.znn.to_string(),
            qsr: self.qsr.to_string(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SwapAssetEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = SwapAssetEntryMarshal::deserialize(deserializer)?;
        Ok(Self {
            key_id_hash: aux.key_id_hash,
            znn: string_to_wire_int(&aux.znn),
            qsr: string_to_wire_int(&aux.qsr),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwapAssetEntrySimple {
    pub znn: WireInt,
    pub qsr: WireInt,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SwapAssetEntrySimpleMarshal {
    #[serde(default)]
    pub znn: String,
    #[serde(default)]
    pub qsr: String,
}

impl Serialize for SwapAssetEntrySimple {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        SwapAssetEntrySimpleMarshal {
            znn: self.znn.to_string(),
            qsr: self.qsr.to_string(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SwapAssetEntrySimple {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = SwapAssetEntrySimpleMarshal::deserialize(deserializer)?;
        Ok(Self {
            znn: string_to_wire_int(&aux.znn),
            qsr: string_to_wire_int(&aux.qsr),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapLegacyPillarEntry {
    #[serde(rename = "keyIdHash")]
    pub key_id_hash: String,
    #[serde(rename = "numPillars")]
    pub num_pillars: usize,
}

/// Implements the `"embedded.swap"` JSON-RPC namespace.
#[derive(Clone)]
pub struct SwapApi {
    chain: Arc<Chain>,
    consensus: Arc<dyn Consensus>,
    params: Arc<ProtocolParams>,
    /// The call being served.
    call: RpcContext,
}

impl SwapApi {
    pub fn new(z: &Arc<dyn Zenon>) -> Self {
        Self {
            chain: z.chain(),
            consensus: z.consensus(),
            params: z.params(),
            call: RpcContext::default(),
        }
    }

    pub fn with_context(mut self, call: RpcContext) -> Self {
        self.call = call;
        self
    }

    pub fn get_assets_by_key_id_hash(
        &self,
        key_id_hash: Hash,
    ) -> Result<SwapAssetEntry, RpcCallError> {
        let (m, ctx) = get_frontier_context(&self.chain, &self.params, SWAP_CONTRACT)?;
        let mut entry = match get_swap_assets_by_key_id_hash(&*ctx.storage(), key_id_hash) {
            Ok(e) => e,
            Err(DefinitionError::Vm(ERR_DATA_NON_EXISTENT)) => {
                return Ok(SwapAssetEntry {
                    key_id_hash: key_id_hash.to_string(),
                    znn: WireInt::ZERO,
                    qsr: WireInt::ZERO,
                });
            }
            Err(e) => return Err(RpcCallError::from_display(e)),
        };

        let current_m = ctx
            .get_frontier_momentum()
            .map_err(RpcCallError::from_display)?
            .ok_or_else(|| RpcCallError::default_code("frontier momentum is missing"))?;
        let ts = current_m.timestamp_time();
        let current_epoch = self
            .consensus
            .fixed_pillar_reader(m.identifier())
            .epoch_ticker()
            .to_tick(ts) as i64;
        apply_decay(&mut entry, current_epoch).map_err(RpcCallError::from_display)?;

        Ok(SwapAssetEntry {
            key_id_hash: key_id_hash.to_string(),
            znn: entry.znn.to_wire(),
            qsr: entry.qsr.to_wire(),
        })
    }

    pub fn get_assets(&self) -> Result<BTreeMap<Hash, SwapAssetEntrySimple>, RpcCallError> {
        let (m, ctx) = get_frontier_context(&self.chain, &self.params, SWAP_CONTRACT)?;
        let list_raw =
            Listing::swap_entries().collect_while(&*ctx.storage(), || self.call.check())?;
        let current_m = ctx
            .get_frontier_momentum()
            .map_err(RpcCallError::from_display)?
            .ok_or_else(|| RpcCallError::default_code("frontier momentum is missing"))?;
        let ts = current_m.timestamp_time();
        let current_epoch = self
            .consensus
            .fixed_pillar_reader(m.identifier())
            .epoch_ticker()
            .to_tick(ts) as i64;

        let mut result = BTreeMap::new();
        for mut entry in list_raw {
            apply_decay(&mut entry, current_epoch).map_err(RpcCallError::from_display)?;
            result.insert(
                entry.key_id_hash,
                SwapAssetEntrySimple {
                    znn: entry.znn.to_wire(),
                    qsr: entry.qsr.to_wire(),
                },
            );
        }
        Ok(result)
    }

    pub fn get_legacy_pillars(&self) -> Result<Vec<SwapLegacyPillarEntry>, RpcCallError> {
        let (_, ctx) = get_frontier_context(&self.chain, &self.params, PILLAR_CONTRACT)?;
        let entries = Listing::legacy_pillars().collect(&*ctx.storage())?;
        Ok(entries
            .into_iter()
            .map(|e| SwapLegacyPillarEntry {
                num_pillars: e.pillar_count as usize,
                key_id_hash: zenon_common::encoding::hex::encode_hex(e.key_id_hash.bytes()),
            })
            .collect())
    }
}

impl RpcService for SwapApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let api = self.clone();
        builder.method("getAssetsByKeyIdHash", move |_ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let hash: Hash = decode_arg(&args, 0)?;
            api.get_assets_by_key_id_hash(hash)
        });

        let api = self.clone();
        builder.method("getAssets", move |ctx, params| {
            decode_params(&params, 0, 0)?;
            api.clone().with_context(ctx).get_assets()
        });

        let api = self.clone();
        builder.method("getLegacyPillars", move |_ctx, params| {
            decode_params(&params, 0, 0)?;
            api.get_legacy_pillars()
        });
    }
}
