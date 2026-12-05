//! Economic parameters and reward schedules of all Alphanet embedded contracts.
//!
//! 1:1 port of Go `vm/constants/embedded.go`. All defaults are aligned with
//! `zenon_common::params::ProtocolParams`.

use zenon_common::math::{U256, U256_P255_M1};
use zenon_common::params::{
    ProtocolParams, DEFAULT_ACCELERATOR_DURATION, DEFAULT_ACCELERATOR_PROJECT_VOTING_PERIOD,
    DEFAULT_FUSE_EXPIRATION, DEFAULT_INITIAL_BRIDGE_ADMINISTRATOR, DEFAULT_MAX_BLOCKS_PER_UPDATE,
    DEFAULT_MAX_EPOCHS_PER_UPDATE, DEFAULT_MAX_GUARDIANS, DEFAULT_MAX_REWARD_EPOCHS_PER_CALL,
    DEFAULT_MIN_ADMINISTRATOR_DELAY, DEFAULT_MIN_GUARDIANS, DEFAULT_MIN_SOFT_DELAY,
    DEFAULT_MIN_UNHALT_DURATION_IN_MOMENTUMS, DEFAULT_MOMENTUMS_PER_EPOCH,
    DEFAULT_MOMENTUMS_PER_HOUR, DEFAULT_PHASE_TIME_UNIT, DEFAULT_PILLAR_EPOCH_LOCK_TIME,
    DEFAULT_PILLAR_EPOCH_REVOKE_TIME, DEFAULT_REWARD_TIME_LIMIT, DEFAULT_SECS_IN_DAY,
    DEFAULT_SENTINEL_LOCK_TIME_WINDOW, DEFAULT_SENTINEL_REVOKE_TIME_WINDOW,
    DEFAULT_SPORK_MIN_HEIGHT_DELAY, DEFAULT_STAKE_TIME_MAX_SEC, DEFAULT_STAKE_TIME_MIN_SEC,
    DEFAULT_STAKE_TIME_UNIT_SEC, DEFAULT_UPDATE_MIN_NUM_MOMENTUMS,
};
use zenon_common::types::Address;

/// Scale factor between one whole coin and its smallest units (8 decimals = `1e8`).
pub const DECIMALS: i64 = 100_000_000;
pub const SECS_IN_DAY: i64 = DEFAULT_SECS_IN_DAY;

// === Common ===
pub const MOMENTUMS_PER_HOUR: i64 = DEFAULT_MOMENTUMS_PER_HOUR;
pub const MOMENTUMS_PER_EPOCH: i64 = DEFAULT_MOMENTUMS_PER_EPOCH;
pub const REWARD_TIME_LIMIT: i64 = DEFAULT_REWARD_TIME_LIMIT;
pub const UPDATE_MIN_NUM_MOMENTUMS: u64 = DEFAULT_UPDATE_MIN_NUM_MOMENTUMS;
pub const MAX_EPOCHS_PER_UPDATE: usize = DEFAULT_MAX_EPOCHS_PER_UPDATE;
pub const MAX_REWARD_EPOCHS_PER_CALL: usize = DEFAULT_MAX_REWARD_EPOCHS_PER_CALL;

// === Accelerator ===
pub const PROJECT_NAME_LENGTH_MAX: usize = 30;
pub const PROJECT_DESCRIPTION_LENGTH_MAX: usize = 240;
pub const PROJECT_ZNN_MAXIMUM_FUNDS: U256 = U256::from_u64((5_000 * DECIMALS) as u64);
pub const PROJECT_QSR_MAXIMUM_FUNDS: U256 = U256::from_u64((50_000 * DECIMALS) as u64);
pub const PROJECT_CREATION_AMOUNT: U256 = U256::from_u64(DECIMALS as u64);
pub const PHASE_TIME_UNIT: i64 = DEFAULT_PHASE_TIME_UNIT;
pub const ACCELERATOR_DURATION: i64 = DEFAULT_ACCELERATOR_DURATION;
pub const VOTE_ACCEPTANCE_THRESHOLD: u32 = 33;
pub const ACCELERATOR_PROJECT_VOTING_PERIOD: i64 = DEFAULT_ACCELERATOR_PROJECT_VOTING_PERIOD;
pub const MAX_BLOCKS_PER_UPDATE: usize = DEFAULT_MAX_BLOCKS_PER_UPDATE;

// === Pillar ===
pub const PILLAR_STAKE_AMOUNT: U256 = U256::from_u64((15_000 * DECIMALS) as u64);
pub const PILLAR_QSR_STAKE_BASE_AMOUNT: U256 = U256::from_u64((150_000 * DECIMALS) as u64);
pub const PILLAR_QSR_STAKE_INCREASE_AMOUNT: U256 = U256::from_u64((10_000 * DECIMALS) as u64);
pub const PILLAR_EPOCH_LOCK_TIME: i64 = DEFAULT_PILLAR_EPOCH_LOCK_TIME;
pub const PILLAR_EPOCH_REVOKE_TIME: i64 = DEFAULT_PILLAR_EPOCH_REVOKE_TIME;
pub const PILLAR_NAME_LENGTH_MAX: usize = 40;

// === Sentinel ===
pub const SENTINEL_ZNN_REGISTER_AMOUNT: U256 = U256::from_u64((5_000 * DECIMALS) as u64);
pub const SENTINEL_QSR_DEPOSIT_AMOUNT: U256 = U256::from_u64((50_000 * DECIMALS) as u64);
pub const SENTINEL_LOCK_TIME_WINDOW: i64 = DEFAULT_SENTINEL_LOCK_TIME_WINDOW;
pub const SENTINEL_REVOKE_TIME_WINDOW: i64 = DEFAULT_SENTINEL_REVOKE_TIME_WINDOW;

// === Staking ===
pub const STAKE_TIME_UNIT_SEC: i64 = DEFAULT_STAKE_TIME_UNIT_SEC;
pub const STAKE_TIME_MIN_SEC: i64 = DEFAULT_STAKE_TIME_MIN_SEC;
pub const STAKE_TIME_MAX_SEC: i64 = DEFAULT_STAKE_TIME_MAX_SEC;
pub const STAKE_MIN_AMOUNT: U256 = U256::from_u64(DECIMALS as u64);

// === Plasma ===
pub const FUSE_MIN_AMOUNT: U256 = U256::from_u64((10 * DECIMALS) as u64);
pub const FUSE_EXPIRATION: u64 = DEFAULT_FUSE_EXPIRATION;

// === Token ===
pub const TOKEN_ISSUE_AMOUNT: U256 = U256::from_u64(DECIMALS as u64);
pub const TOKEN_NAME_LENGTH_MAX: usize = 40;
pub const TOKEN_SYMBOL_LENGTH_MAX: usize = 10;
pub const TOKEN_DOMAIN_LENGTH_MAX: usize = 128;
pub const TOKEN_MAX_SUPPLY_BIG: U256 = U256_P255_M1;
pub const TOKEN_MAX_DECIMALS: u8 = 18;

// === Spork ===
pub const SPORK_MIN_HEIGHT_DELAY: u64 = DEFAULT_SPORK_MIN_HEIGHT_DELAY;
pub const SPORK_NAME_MIN_LENGTH: usize = 5;
pub const SPORK_NAME_MAX_LENGTH: usize = 40;
pub const SPORK_DESCRIPTION_MAX_LENGTH: usize = 400;

// === Swap ===
pub const SWAP_ASSET_DECAY_EPOCHS_OFFSET: u64 = 30 * 3;
pub const SWAP_ASSET_DECAY_TICK_EPOCHS: u64 = 30;
pub const SWAP_ASSET_DECAY_TICK_VALUE_PERCENTAGE: u64 = 10;

// === Bridge ===
pub const INITIAL_BRIDGE_ADMINISTRATOR: Address = DEFAULT_INITIAL_BRIDGE_ADMINISTRATOR;
pub const MAXIMUM_FEE: u32 = 10_000;
pub const MIN_UNHALT_DURATION_IN_MOMENTUMS: u64 = DEFAULT_MIN_UNHALT_DURATION_IN_MOMENTUMS;
pub const MIN_ADMINISTRATOR_DELAY: u64 = DEFAULT_MIN_ADMINISTRATOR_DELAY;
pub const MIN_SOFT_DELAY: u64 = DEFAULT_MIN_SOFT_DELAY;
pub const MIN_GUARDIANS: usize = DEFAULT_MIN_GUARDIANS;
pub const MAX_GUARDIANS: usize = DEFAULT_MAX_GUARDIANS;
pub const DECOMPRESSED_ECDSA_PUB_KEY_LENGTH: usize = 65;
pub const COMPRESSED_ECDSA_PUB_KEY_LENGTH: usize = 33;
pub const ECDSA_SIGNATURE_LENGTH: usize = 65;
pub const ECDSA_SIGNATURE_STRING_MAX_LENGTH: usize = ECDSA_SIGNATURE_LENGTH.div_ceil(3) * 4;

// === Rewards ===
pub const REWARD_TICK_DURATION_IN_EPOCHS: u64 = 30;
pub const NETWORK_ZNN_REWARD_CONFIG: [i64; 11] = [
    10 * MOMENTUMS_PER_EPOCH / 6 * DECIMALS,
    6 * MOMENTUMS_PER_EPOCH / 6 * DECIMALS,
    5 * MOMENTUMS_PER_EPOCH / 6 * DECIMALS,
    7 * MOMENTUMS_PER_EPOCH / 6 * DECIMALS,
    5 * MOMENTUMS_PER_EPOCH / 6 * DECIMALS,
    4 * MOMENTUMS_PER_EPOCH / 6 * DECIMALS,
    7 * MOMENTUMS_PER_EPOCH / 6 * DECIMALS,
    4 * MOMENTUMS_PER_EPOCH / 6 * DECIMALS,
    3 * MOMENTUMS_PER_EPOCH / 6 * DECIMALS,
    7 * MOMENTUMS_PER_EPOCH / 6 * DECIMALS,
    3 * MOMENTUMS_PER_EPOCH / 6 * DECIMALS,
];
pub const NETWORK_QSR_REWARD_CONFIG: [i64; 8] = [
    20_000 * DECIMALS,
    20_000 * DECIMALS,
    20_000 * DECIMALS,
    20_000 * DECIMALS,
    15_000 * DECIMALS,
    15_000 * DECIMALS,
    15_000 * DECIMALS,
    5_000 * DECIMALS,
];
pub const DELEGATION_ZNN_REWARD_PERCENTAGE: i64 = 24;
pub const MOMENTUM_PRODUCING_ZNN_REWARD_PERCENTAGE: i64 = 50;
pub const SENTINEL_ZNN_REWARD_PERCENTAGE: i64 = 13;
pub const LIQUIDITY_ZNN_REWARD_PERCENTAGE: i64 = 13;
pub const LIQUIDITY_ZNN_TOTAL_PERCENTAGES: u32 = 10_000;
pub const STAKING_QSR_REWARD_PERCENTAGE: i64 = 50;
pub const SENTINEL_QSR_REWARD_PERCENTAGE: i64 = 25;
pub const LIQUIDITY_QSR_REWARD_PERCENTAGE: i64 = 25;
pub const LIQUIDITY_QSR_TOTAL_PERCENTAGES: u32 = 10_000;
pub const LIQUIDITY_STAKE_WEIGHTS: [i64; 13] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
pub const HTLC_PREIMAGE_MAX_LENGTH: usize = 255;

/// Returns total ZNN minted in `epoch` (in smallest units).
pub const fn network_znn_reward_per_epoch(epoch: u64) -> i64 {
    let tick = (epoch / REWARD_TICK_DURATION_IN_EPOCHS) as usize;
    if tick >= NETWORK_ZNN_REWARD_CONFIG.len() {
        NETWORK_ZNN_REWARD_CONFIG[NETWORK_ZNN_REWARD_CONFIG.len() - 1]
    } else {
        NETWORK_ZNN_REWARD_CONFIG[tick]
    }
}

/// Returns total QSR minted in `epoch` (in smallest units).
pub const fn network_qsr_reward_per_epoch(epoch: u64) -> i64 {
    let tick = (epoch / REWARD_TICK_DURATION_IN_EPOCHS) as usize;
    if tick >= NETWORK_QSR_REWARD_CONFIG.len() {
        NETWORK_QSR_REWARD_CONFIG[NETWORK_QSR_REWARD_CONFIG.len() - 1]
    } else {
        NETWORK_QSR_REWARD_CONFIG[tick]
    }
}

/// Returns `(delegation, producing)` pillar ZNN rewards per momentum for `epoch`.
pub const fn pillar_reward_per_momentum(epoch: u64) -> (U256, U256) {
    pillar_reward_per_momentum_with_momentums(epoch, MOMENTUMS_PER_EPOCH)
}

/// Returns `(delegation, producing)` pillar ZNN rewards per momentum using `momentums_per_epoch`.
pub const fn pillar_reward_per_momentum_with_momentums(
    epoch: u64,
    momentums_per_epoch: i64,
) -> (U256, U256) {
    let reward = network_znn_reward_per_epoch(epoch);
    let delegation = (reward * DELEGATION_ZNN_REWARD_PERCENTAGE) / 100 / momentums_per_epoch;
    let producing = (reward * MOMENTUM_PRODUCING_ZNN_REWARD_PERCENTAGE) / 100 / momentums_per_epoch;
    (
        U256::from_u64(delegation as u64),
        U256::from_u64(producing as u64),
    )
}

/// Convenience wrapper for [`pillar_reward_per_momentum_with_momentums`] taking [`ProtocolParams`].
pub const fn pillar_reward_per_momentum_for_params(
    epoch: u64,
    params: &ProtocolParams,
) -> (U256, U256) {
    pillar_reward_per_momentum_with_momentums(epoch, params.momentums_per_epoch)
}

/// Returns `(znn, qsr)` sentinel rewards for `epoch`.
pub const fn sentinel_reward_for_epoch(epoch: u64) -> (U256, U256) {
    let znn = (network_znn_reward_per_epoch(epoch) * SENTINEL_ZNN_REWARD_PERCENTAGE) / 100;
    let qsr = (network_qsr_reward_per_epoch(epoch) * SENTINEL_QSR_REWARD_PERCENTAGE) / 100;
    (U256::from_u64(znn as u64), U256::from_u64(qsr as u64))
}

/// Returns `(znn, qsr)` liquidity rewards for `epoch`.
pub const fn liquidity_reward_for_epoch(epoch: u64) -> (U256, U256) {
    let znn = (network_znn_reward_per_epoch(epoch) * LIQUIDITY_ZNN_REWARD_PERCENTAGE) / 100;
    let qsr = (network_qsr_reward_per_epoch(epoch) * LIQUIDITY_QSR_REWARD_PERCENTAGE) / 100;
    (U256::from_u64(znn as u64), U256::from_u64(qsr as u64))
}

/// Returns staking QSR reward for `epoch`.
pub const fn stake_qsr_reward_per_epoch(epoch: u64) -> U256 {
    let qsr = (network_qsr_reward_per_epoch(epoch) * STAKING_QSR_REWARD_PERCENTAGE) / 100;
    U256::from_u64(qsr as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::plasma::*;

    #[test]
    fn constants_match_go_alphanet_defaults() {
        let params = ProtocolParams::alphanet();
        assert_eq!(MOMENTUMS_PER_HOUR, 360);
        assert_eq!(MOMENTUMS_PER_EPOCH, params.momentums_per_epoch);
        assert_eq!(UPDATE_MIN_NUM_MOMENTUMS, params.update_min_num_momentums);
        assert_eq!(REWARD_TIME_LIMIT, params.reward_time_limit);
        assert_eq!(MAX_EPOCHS_PER_UPDATE, params.max_epochs_per_update);
        assert_eq!(
            MAX_REWARD_EPOCHS_PER_CALL,
            params.max_reward_epochs_per_call
        );
        assert_eq!(PHASE_TIME_UNIT, params.phase_time_unit);
        assert_eq!(ACCELERATOR_DURATION, params.accelerator_duration);
        assert_eq!(
            ACCELERATOR_PROJECT_VOTING_PERIOD,
            params.accelerator_project_voting_period
        );
        assert_eq!(MAX_BLOCKS_PER_UPDATE, params.max_blocks_per_update);
        assert_eq!(PILLAR_EPOCH_LOCK_TIME, params.pillar_epoch_lock_time);
        assert_eq!(PILLAR_EPOCH_REVOKE_TIME, params.pillar_epoch_revoke_time);
        assert_eq!(SENTINEL_LOCK_TIME_WINDOW, params.sentinel_lock_time_window);
        assert_eq!(
            SENTINEL_REVOKE_TIME_WINDOW,
            params.sentinel_revoke_time_window
        );
        assert_eq!(STAKE_TIME_UNIT_SEC, params.stake_time_unit_sec);
        assert_eq!(STAKE_TIME_MIN_SEC, params.stake_time_min_sec);
        assert_eq!(STAKE_TIME_MAX_SEC, params.stake_time_max_sec);
        assert_eq!(FUSE_EXPIRATION, params.fuse_expiration);
        assert_eq!(SPORK_MIN_HEIGHT_DELAY, params.spork_min_height_delay);
        assert_eq!(
            INITIAL_BRIDGE_ADMINISTRATOR,
            params.initial_bridge_administrator
        );
        assert_eq!(MIN_GUARDIANS, params.min_guardians);
        assert_eq!(MAX_GUARDIANS, params.max_guardians);
        assert_eq!(MIN_ADMINISTRATOR_DELAY, params.min_administrator_delay);
        assert_eq!(MIN_SOFT_DELAY, params.min_soft_delay);
        assert_eq!(
            MIN_UNHALT_DURATION_IN_MOMENTUMS,
            params.min_unhalt_duration_in_momentums
        );

        assert_eq!(ECDSA_SIGNATURE_STRING_MAX_LENGTH, 88);
        assert_eq!(EMBEDDED_SIMPLE_PLASMA, 52_500);
        assert_eq!(EMBEDDED_W_RESPONSE, 73_500);
        assert_eq!(EMBEDDED_W_DOUBLE_RESPONSE, 94_500);
        assert_eq!(PLASMA_PER_FUSION_UNIT, 2_100);
        assert_eq!(MAX_FUSION_PLASMA_FOR_ACCOUNT, 10_500_000);
        assert_eq!(MAX_FUSSED_AMOUNT_FOR_ACCOUNT, 500_000_000_000);
        assert_eq!(MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK, 141_750_000);
        assert_eq!(
            DELEGATION_ZNN_REWARD_PERCENTAGE
                + MOMENTUM_PRODUCING_ZNN_REWARD_PERCENTAGE
                + SENTINEL_ZNN_REWARD_PERCENTAGE
                + LIQUIDITY_ZNN_REWARD_PERCENTAGE,
            100
        );
        assert_eq!(
            STAKING_QSR_REWARD_PERCENTAGE
                + SENTINEL_QSR_REWARD_PERCENTAGE
                + LIQUIDITY_QSR_REWARD_PERCENTAGE,
            100
        );
    }

    #[test]
    fn reward_schedules_and_helpers() {
        assert_eq!(network_znn_reward_per_epoch(0), 14_400 * DECIMALS);
        assert_eq!(network_znn_reward_per_epoch(29), 14_400 * DECIMALS);
        assert_eq!(network_qsr_reward_per_epoch(0), 20_000 * DECIMALS);

        assert_eq!(network_znn_reward_per_epoch(30), 8_640 * DECIMALS);
        assert_eq!(network_qsr_reward_per_epoch(30), 20_000 * DECIMALS);

        assert_eq!(network_znn_reward_per_epoch(10_000), 4_320 * DECIMALS);
        assert_eq!(network_qsr_reward_per_epoch(10_000), 5_000 * DECIMALS);

        let (del, prod) = pillar_reward_per_momentum(0);
        assert_eq!(del, U256::from_u64(40_000_000));
        assert_eq!(prod, U256::from_u64(83_333_333));

        let (s_znn, s_qsr) = sentinel_reward_for_epoch(0);
        assert_eq!(s_znn, U256::from_u64((1_872 * DECIMALS) as u64));
        assert_eq!(s_qsr, U256::from_u64((5_000 * DECIMALS) as u64));

        let (l_znn, l_qsr) = liquidity_reward_for_epoch(0);
        assert_eq!(l_znn, U256::from_u64((1_872 * DECIMALS) as u64));
        assert_eq!(l_qsr, U256::from_u64((5_000 * DECIMALS) as u64));

        assert_eq!(
            stake_qsr_reward_per_epoch(0),
            U256::from_u64((10_000 * DECIMALS) as u64)
        );
    }
}
