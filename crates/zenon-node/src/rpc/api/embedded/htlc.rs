//! `"embedded.htlc"` JSON-RPC namespace (`rpc/api/embedded/htlc.go`).

use std::sync::Arc;

use zenon_abi::constants::VmError;
use zenon_abi::definition::{get_htlc_info, get_htlc_proxy_unlock_info, DefinitionError, HtlcInfo};

use zenon_chain::Chain;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, Hash, HTLC_CONTRACT};

use crate::rpc::api::utils::get_frontier_context;
use crate::rpc::server::{check_max_args, decode_arg, RpcCallError, RpcService, ServiceBuilder};
use crate::zenon::Zenon;

/// Implements the `"embedded.htlc"` JSON-RPC namespace.
#[derive(Clone)]
pub struct HtlcApi {
    chain: Arc<Chain>,
    params: Arc<ProtocolParams>,
}

impl HtlcApi {
    pub fn new(z: &Arc<dyn Zenon>) -> Self {
        Self {
            chain: z.chain(),
            params: z.params(),
        }
    }

    pub fn get_by_id(&self, id: Hash) -> Result<HtlcInfo, RpcCallError> {
        let (_, ctx) = get_frontier_context(&self.chain, &self.params, HTLC_CONTRACT)?;
        get_htlc_info(&*ctx.storage(), id).map_err(RpcCallError::from_display)
    }

    pub fn get_proxy_unlock_status(&self, address: Address) -> Result<bool, RpcCallError> {
        let (_, ctx) = get_frontier_context(&self.chain, &self.params, HTLC_CONTRACT)?;
        // `implementation.GetHtlcProxyUnlockStatus`: the stored flag, or `true` when absent.
        match get_htlc_proxy_unlock_info(&*ctx.storage(), address) {
            Ok(info) => Ok(info.allowed),
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(true),
            Err(err) => Err(RpcCallError::from_display(err)),
        }
    }
}

impl RpcService for HtlcApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let api = self.clone();
        builder.method_inline("getById", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let id: Hash = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.get_by_id(id)?)?)
        });

        let api = self.clone();
        builder.method_inline("getProxyUnlockStatus", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let addr: Address = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.get_proxy_unlock_status(addr)?)?)
        });
    }
}
