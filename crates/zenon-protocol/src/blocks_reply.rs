//! Answering a `GetBlocksMsg` (go-zenon-v1 `internal/protocol/wire.go` `BuildBlocksResponse`).

use std::collections::hash_map::RandomState;
use std::collections::HashSet;
use std::sync::Arc;

use zenon_chain::momentum::MomentumStore;
use zenon_chain::ChainError;
use zenon_common::rlp::{encode_list_header, list_header_len};
use zenon_common::storage::KvRead;
use zenon_common::types::Hash;
use zenon_nom::{encode_detailed_momentum, DetailedMomentum};

use crate::downloader::MAX_BLOCK_FETCH;
use crate::error::ProtocolError;
use crate::protocol::{MAX_BLOCKS_REQUEST, PROTOCOL_MAX_MSG_SIZE, SOFT_RESPONSE_LIMIT};
use crate::request_budget::RequestBudget;

/// Room left in a message for the header of the list around the momentums.
const REPLY_HEADER_ROOM: usize = 16;

/// Reads the momentum `hash` names the way a `BlocksMsg` carries it: genesis (height 1) goes out
/// without content and account-blocks, so its blocks, 14,094 on mainnet, are not even read.
///
/// `Ok(None)` is an unknown hash. An account-block the momentum confirms but the store does not
/// have is an error: the store is broken, and the momentum must not pass for an unknown one.
pub fn read_served_momentum<S: KvRead>(
    store: &MomentumStore<S>,
    hash: Hash,
) -> Result<Option<DetailedMomentum>, ChainError> {
    let Some(mut momentum) = store.get_momentum_by_hash(hash)? else {
        return Ok(None);
    };
    if momentum.height == 1 {
        momentum.content = Default::default();
        return Ok(Some(DetailedMomentum::new(momentum, Vec::new())));
    }
    let mut account_blocks = Vec::with_capacity(momentum.content.len());
    for header in &momentum.content {
        let block = store.get_account_block(*header)?.ok_or_else(|| {
            ChainError::Other(format!(
                "missing confirmed account-block {}@{} ({})",
                header.address, header.hash_height.height, header.hash_height.hash
            ))
        })?;
        account_blocks.push(block);
    }
    Ok(Some(DetailedMomentum::new(momentum, account_blocks)))
}

/// The answer to one `GetBlocksMsg`.
#[derive(Debug)]
pub struct BlocksReply {
    /// The encoded `BlocksMsg`.
    pub payload: Vec<u8>,
    /// Momentums in it.
    pub momentums: usize,
    /// Different hashes looked up for it.
    pub lookups: usize,
}

/// Collects the momentums a `GetBlocksMsg` asks for, in the order asked, each hash once.
///
/// The reply ends with the 128th momentum, with the one that takes it past
/// [`SOFT_RESPONSE_LIMIT`], before one that does not fit a message, and with genesis. `get_block`
/// returns momentums as [`read_served_momentum`] does; an error of it fails the request.
pub async fn build_blocks_reply<F>(
    hashes: &[Hash],
    mut get_block: F,
    budget: Option<&RequestBudget>,
) -> Result<BlocksReply, ProtocolError>
where
    F: FnMut(Hash) -> Result<Option<Arc<DetailedMomentum>>, ProtocolError>,
{
    let mut body = Vec::new();
    let mut momentums = 0usize;
    let mut seen: HashSet<Hash, RandomState> = HashSet::with_hasher(RandomState::new());

    for &hash in hashes.iter().take(MAX_BLOCKS_REQUEST) {
        if !seen.insert(hash) {
            continue;
        }
        if let Some(budget) = budget {
            budget.admit_lookups(1.0).await?;
        }
        let Some(detailed) = get_block(hash)? else {
            if let Some(budget) = budget {
                budget.charge_miss().await?;
            }
            continue;
        };
        let encoded = encode_detailed_momentum(&detailed)
            .map_err(|err| ProtocolError::msg(format!("encode momentum {hash}: {err}")))?;
        if body.len() + encoded.len() > PROTOCOL_MAX_MSG_SIZE - REPLY_HEADER_ROOM {
            break;
        }
        body.extend_from_slice(&encoded);
        momentums += 1;
        if detailed.momentum.height == 1
            || momentums >= MAX_BLOCK_FETCH
            || body.len() > SOFT_RESPONSE_LIMIT
        {
            break;
        }
    }

    let mut payload = Vec::with_capacity(list_header_len(body.len()) + body.len());
    encode_list_header(body.len(), &mut payload);
    payload.extend_from_slice(&body);
    Ok(BlocksReply {
        payload,
        momentums,
        lookups: seen.len(),
    })
}
