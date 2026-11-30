//! `"embedded.token"` JSON-RPC namespace (`rpc/api/embedded/token.go`).

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use zenon_abi::constants::ERR_DATA_NON_EXISTENT;
use zenon_abi::definition::{get_token_info, get_token_info_list, DefinitionError};
use zenon_chain::store::Account;
use zenon_chain::Chain;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, ZenonTokenStandard, TOKEN_CONTRACT};

use crate::rpc::api::errors::err_page_size_param_too_big;
use crate::rpc::api::ledger_types::{ledger_token_info_to_rpc, ledger_token_infos_to_rpc, Token};
use crate::rpc::api::utils::{get_frontier_context, get_range, RPC_MAX_PAGE_SIZE};
use crate::rpc::server::{check_max_args, decode_arg, RpcCallError, RpcService, ServiceBuilder};
use crate::zenon::Zenon;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TokenList {
    pub count: usize,
    pub list: Vec<Token>,
}

/// Implements the `"embedded.token"` JSON-RPC namespace.
#[derive(Clone)]
pub struct TokenApi {
    chain: Arc<dyn Chain>,
    params: Arc<ProtocolParams>,
}

impl TokenApi {
    pub fn new(z: &Arc<dyn Zenon>) -> Self {
        Self {
            chain: z.chain(),
            params: z.params(),
        }
    }

    pub fn get_all(&self, page_index: u32, page_size: u32) -> Result<TokenList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }
        let (_, ctx) = get_frontier_context(&self.chain, &self.params, TOKEN_CONTRACT)?;
        let raw = get_token_info_list(&*ctx.storage()).map_err(RpcCallError::from_display)?;
        let token_list = ledger_token_infos_to_rpc(&raw);
        let count = token_list.len();
        let (start, end) = get_range(page_index, page_size, count as u32);
        Ok(TokenList {
            count,
            list: token_list[start..end].to_vec(),
        })
    }

    pub fn get_by_owner(
        &self,
        owner: Address,
        page_index: u32,
        page_size: u32,
    ) -> Result<TokenList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }
        let (_, ctx) = get_frontier_context(&self.chain, &self.params, TOKEN_CONTRACT)?;
        let raw = get_token_info_list(&*ctx.storage()).map_err(RpcCallError::from_display)?;
        let filtered: Vec<Token> = ledger_token_infos_to_rpc(&raw)
            .into_iter()
            .filter(|t| t.owner == owner)
            .collect();
        let count = filtered.len();
        let (start, end) = get_range(page_index, page_size, count as u32);
        Ok(TokenList {
            count,
            list: filtered[start..end].to_vec(),
        })
    }

    pub fn get_by_zts(&self, zts: ZenonTokenStandard) -> Result<Option<Token>, RpcCallError> {
        let (_, ctx) = get_frontier_context(&self.chain, &self.params, TOKEN_CONTRACT)?;
        match get_token_info(&*ctx.storage(), zts) {
            Ok(info) => Ok(Some(ledger_token_info_to_rpc(&info))),
            Err(DefinitionError::Vm(ERR_DATA_NON_EXISTENT)) => Ok(None),
            Err(e) => Err(RpcCallError::from_display(e)),
        }
    }
}

impl RpcService for TokenApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let api = self.clone();
        builder.method("getAll", move |_ctx, args| {
            check_max_args(&args, 2)?;
            let page_index: u32 = decode_arg(&args, 0)?;
            let page_size: u32 = decode_arg(&args, 1)?;
            Ok(serde_json::to_value(api.get_all(page_index, page_size)?)?)
        });

        let api = self.clone();
        builder.method("getByOwner", move |_ctx, args| {
            check_max_args(&args, 3)?;
            let owner: Address = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            Ok(serde_json::to_value(
                api.get_by_owner(owner, page_index, page_size)?,
            )?)
        });

        let api = self.clone();
        builder.method("getByZts", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let zts: ZenonTokenStandard = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.get_by_zts(zts)?)?)
        });
    }
}
