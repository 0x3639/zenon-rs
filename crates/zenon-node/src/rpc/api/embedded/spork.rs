//! `"embedded.spork"` JSON-RPC namespace (`rpc/api/embedded/spork.go`).

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use zenon_abi::definition::{get_all_sporks, Spork};

use zenon_chain::Chain;
use zenon_common::params::ProtocolParams;
use zenon_common::types::SPORK_CONTRACT;

use crate::rpc::api::errors::err_page_size_param_too_big;
use crate::rpc::api::utils::{get_frontier_context, get_range, RPC_MAX_PAGE_SIZE};
use crate::rpc::server::{check_max_args, decode_arg, RpcCallError, RpcService, ServiceBuilder};
use crate::zenon::Zenon;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SporkList {
    pub count: u32,
    pub list: Vec<Spork>,
}

/// Implements the `"embedded.spork"` JSON-RPC namespace.
#[derive(Clone)]
pub struct SporkApi {
    chain: Arc<Chain>,
    params: Arc<ProtocolParams>,
}

impl SporkApi {
    pub fn new(z: &Arc<dyn Zenon>) -> Self {
        Self {
            chain: z.chain(),
            params: z.params(),
        }
    }

    pub fn get_all(&self, page_index: u32, page_size: u32) -> Result<SporkList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }
        let (_, ctx) = get_frontier_context(&self.chain, &self.params, SPORK_CONTRACT)?;
        let sporks = get_all_sporks(&*ctx.storage()).map_err(RpcCallError::from_display)?;
        let list_len = sporks.len() as u32;
        let (start, end) = get_range(page_index, page_size, list_len);
        Ok(SporkList {
            count: list_len,
            list: sporks[start..end].to_vec(),
        })
    }
}

impl RpcService for SporkApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let api = self.clone();
        builder.method_inline("getAll", move |_ctx, args| {
            check_max_args(&args, 2)?;
            let page_index: u32 = decode_arg(&args, 0)?;
            let page_size: u32 = decode_arg(&args, 1)?;
            Ok(serde_json::to_value(api.get_all(page_index, page_size)?)?)
        });
    }
}
