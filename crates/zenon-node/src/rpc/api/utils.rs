//! Shared RPC pagination and frontier VM context helpers (`rpc/api/utils.go`).

use std::sync::Arc;

use zenon_chain::Chain;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, ZenonTokenStandard};
use zenon_nom::Momentum;
use zenon_vm::vm_context::{new_account_context_with_params, AccountVmContextImpl};

use crate::rpc::server::RpcCallError;

/// Maximum `pageSize` accepted by paginated RPC endpoints.
pub const RPC_MAX_PAGE_SIZE: u32 = 1024;
/// Maximum `count` accepted by height-ranged RPC endpoints.
pub const RPC_MAX_COUNT_SIZE: u64 = 1024;

/// Converts 0-based pagination parameters into a clamped `[start, end)` range over `list_len`
/// without `u32` multiplication overflow (matching Go `api.GetRange`).
pub fn get_range(index: u32, count: u32, list_len: u32) -> (usize, usize) {
    if count != 0 && index > list_len / count {
        return (list_len as usize, list_len as usize);
    }
    let start = index.saturating_mul(count);
    if start >= list_len {
        return (list_len as usize, list_len as usize);
    }
    let end = start.saturating_add(count);
    if end >= list_len {
        return (start as usize, list_len as usize);
    }
    (start as usize, end as usize)
}

/// Returns the chain's current frontier momentum together with an account VM context
/// for `addr` backed by the frontier momentum store and `addr`'s frontier account store.
pub fn get_frontier_context(
    chain: &Arc<dyn Chain>,
    params: &Arc<ProtocolParams>,
    addr: Address,
) -> Result<(Momentum, AccountVmContextImpl), RpcCallError> {
    let store = chain
        .get_frontier_momentum_store()
        .ok_or_else(|| RpcCallError::default_code("frontier momentum store is unavailable"))?;

    let frontier = store
        .get_frontier_momentum()
        .map_err(RpcCallError::from_display)?
        .ok_or_else(|| RpcCallError::default_code("frontier momentum is missing"))?;

    let account_store = chain.get_frontier_account_store(addr);
    let cache_store = chain.get_frontier_cache_store();

    let ctx = new_account_context_with_params(
        Some(store),
        Some(account_store),
        cache_store,
        None,
        Arc::clone(params),
    );
    Ok((frontier, ctx))
}

/// Checks that a non-zero `ZenonTokenStandard` exists in the token registry.
pub fn check_token_id_valid(
    chain: &Arc<dyn Chain>,
    ts: Option<ZenonTokenStandard>,
) -> Result<(), RpcCallError> {
    let Some(ts) = ts else {
        return Ok(());
    };
    if ts == ZenonTokenStandard::ZERO {
        return Ok(());
    }
    let store = chain
        .get_frontier_momentum_store()
        .ok_or_else(|| RpcCallError::default_code("frontier momentum store is unavailable"))?;
    match store.get_token_info_by_ts(ts) {
        Ok(_) => Ok(()),
        Err(zenon_chain::ChainError::Definition(zenon_abi::definition::DefinitionError::Vm(
            zenon_abi::constants::ERR_DATA_NON_EXISTENT,
        ))) => Err(RpcCallError::default_code("ts doesn\u{2019}t exist")),
        Err(err) => {
            if err.to_string().contains("data non existent") {
                Err(RpcCallError::default_code("ts doesn\u{2019}t exist"))
            } else {
                Err(RpcCallError::from_display(err))
            }
        }
    }
}
