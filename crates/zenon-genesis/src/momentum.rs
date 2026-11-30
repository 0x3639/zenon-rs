//! Genesis height-1 momentum synthesis via `zenon_vm::Supervisor`.
//!
//! 1:1 port of Go `chain/genesis/momentum.go`.

use std::sync::Arc;

use zenon_common::errors::deal_with_err;
use zenon_common::params::ProtocolParams;
use zenon_nom::{Momentum, MomentumContent, MomentumTransaction};
use zenon_vm::new_supervisor_with_params;

use crate::account_block::GenesisAccountPool;
use crate::config::GenesisConfig;

pub(crate) fn new_genesis_momentum(
    genesis_config: &GenesisConfig,
    pool: &GenesisAccountPool,
    params: Arc<ProtocolParams>,
) -> MomentumTransaction {
    let blocks = pool.get_all_uncommitted_account_blocks();

    let supervisor = new_supervisor_with_params(None, None, params);
    // Genesis momentum does not go through the verifier.
    let mut m = Momentum {
        version: 1,
        chain_identifier: genesis_config.chain_identifier,
        height: 1,
        timestamp_unix: genesis_config.genesis_timestamp_sec as u64,
        data: genesis_config.extra_data.as_bytes().to_vec(),
        content: MomentumContent::new(&blocks),
        ..Default::default()
    };
    m.ensure_cache();

    deal_with_err(
        supervisor
            .generate_genesis_momentum_with_patches(&mut m, |addr, id| pool.get_patch(addr, id)),
    )
}
