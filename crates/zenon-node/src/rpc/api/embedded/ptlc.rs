//! `"embedded.ptlc"` JSON-RPC namespace (`rpc/api/embedded/ptlc.go`).

use std::sync::Arc;

use zenon_abi::definition::{get_ptlc_info, get_ptlc_reclaim_lock, PtlcInfo, PtlcReclaimLock};
use zenon_chain::store::Account;
use zenon_chain::Chain;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Hash, PTLC_CONTRACT};

use crate::rpc::api::utils::get_frontier_context;
use crate::rpc::server::{check_max_args, decode_arg, RpcCallError, RpcService, ServiceBuilder};
use crate::zenon::Zenon;

/// Implements the `"embedded.ptlc"` JSON-RPC namespace.
#[derive(Clone)]
pub struct PtlcApi {
    chain: Arc<dyn Chain>,
    params: Arc<ProtocolParams>,
}

impl PtlcApi {
    pub fn new(z: &Arc<dyn Zenon>) -> Self {
        Self {
            chain: z.chain(),
            params: z.params(),
        }
    }

    pub fn get_by_id(&self, id: Hash) -> Result<PtlcInfo, RpcCallError> {
        let (_, ctx) = get_frontier_context(&self.chain, &self.params, PTLC_CONTRACT)?;
        get_ptlc_info(&*ctx.storage(), id).map_err(RpcCallError::from_display)
    }

    pub fn get_reclaim_lock_by_id(&self, id: Hash) -> Result<PtlcReclaimLock, RpcCallError> {
        let (_, ctx) = get_frontier_context(&self.chain, &self.params, PTLC_CONTRACT)?;
        get_ptlc_reclaim_lock(&*ctx.storage(), id).map_err(RpcCallError::from_display)
    }
}

impl RpcService for PtlcApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let api = self.clone();
        builder.method("getById", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let id: Hash = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.get_by_id(id)?)?)
        });

        let api = self.clone();
        builder.method("getReclaimLockById", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let id: Hash = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.get_reclaim_lock_by_id(id)?)?)
        });
    }
}
