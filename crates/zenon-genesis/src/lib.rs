//! Mainnet/devnet genesis configuration, embedded genesis state builder, and mock genesis fixtures.
//!
//! 1:1 behavioral port of Go `chain/genesis/` and `chain/genesis/mock/`.

#![forbid(unsafe_code)]

pub mod account_block;
pub mod check;
pub mod config;
pub mod embedded_genesis;
pub mod errors;
pub mod genesis;
mod json_decode;
pub mod mock;
pub mod momentum;

#[cfg(test)]
mod tests;

pub use check::{
    check_entry_amounts, check_fields_exist, check_genesis, check_genesis_check_sum,
    check_legacy_entries, check_pillar_balance, check_pillar_stakes, check_plasma_info,
    check_swap_account, check_token_total_supply, check_unique_genesis_addresses,
};
pub use config::{
    decode_genesis_config_json, make_embedded_genesis_config,
    make_embedded_genesis_config_with_params, read_genesis_config_from_file,
    read_genesis_config_from_file_with_params, GenesisBlockConfig, GenesisBlocksConfig,
    GenesisConfig, GenesisFusionInfo, GenesisPillarInfo, GenesisSwapAssets, GenesisTokenInfo,
    PillarContractConfig, PlasmaContractConfig, SporkConfig, SwapContractConfig,
    TokenContractConfig,
};
pub use embedded_genesis::{
    embedded_genesis, embedded_genesis_opt, EMBEDDED_GENESIS, EMBEDDED_GENESIS_JSON,
};
pub use errors::{GenesisError, GenesisErrorKind};
pub use genesis::{
    new_genesis, new_genesis_concrete, new_genesis_concrete_with_params, new_genesis_with_params,
    GenesisImpl,
};
