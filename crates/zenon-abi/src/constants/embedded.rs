//! Economic parameters and reward schedules of all Alphanet embedded contracts.
//!
//! 1:1 port of Go `vm/constants/embedded.go`. All defaults are aligned with
//! `zenon_common::params::ProtocolParams`.

use std::sync::LazyLock;

use num_bigint::BigInt;
use zenon_common::math::BIG_P255_M1;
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

/// Number of seconds in a day (`86_400`).
pub const SECS_IN_DAY: i64 = DEFAULT_SECS_IN_DAY;

// === Common ===

/// Number of momentums produced per hour (`360`).
pub const MOMENTUMS_PER_HOUR: i64 = DEFAULT_MOMENTUMS_PER_HOUR;

/// Number of momentums in one epoch / day (`8_640`).
pub const MOMENTUMS_PER_EPOCH: i64 = DEFAULT_MOMENTUMS_PER_EPOCH;

/// Settling time in seconds after an epoch ends before rewards may be computed (`3_600`).
pub const REWARD_TIME_LIMIT: i64 = DEFAULT_REWARD_TIME_LIMIT;

/// Minimum momentums between two `Update` calls (`300`).
pub const UPDATE_MIN_NUM_MOMENTUMS: u64 = DEFAULT_UPDATE_MIN_NUM_MOMENTUMS;

/// Cap on descendant blocks issued by one legacy liquidity update call (`20`).
pub const MAX_EPOCHS_PER_UPDATE: usize = DEFAULT_MAX_EPOCHS_PER_UPDATE;

/// Cap on due epochs settled in one stake/sentinel/pillar reward update call (`50`).
pub const MAX_REWARD_EPOCHS_PER_CALL: usize = DEFAULT_MAX_REWARD_EPOCHS_PER_CALL;

// === Accelerator ===

/// Maximum length of an Accelerator-Z project name, in bytes (`30`).
pub const PROJECT_NAME_LENGTH_MAX: usize = 30;

/// Maximum length of a project description, in bytes (`240`).
pub const PROJECT_DESCRIPTION_LENGTH_MAX: usize = 240;

/// Maximum ZNN a single project may request (`5_000 ZNN`, in smallest units).
pub static PROJECT_ZNN_MAXIMUM_FUNDS: LazyLock<BigInt> =
    LazyLock::new(|| BigInt::from(5_000 * DECIMALS));

/// Maximum QSR a single project may request (`50_000 QSR`, in smallest units).
pub static PROJECT_QSR_MAXIMUM_FUNDS: LazyLock<BigInt> =
    LazyLock::new(|| BigInt::from(50_000 * DECIMALS));

/// Non-refundable ZNN fee for `CreateProject` (`1 ZNN`, in smallest units).
pub static PROJECT_CREATION_AMOUNT: LazyLock<BigInt> = LazyLock::new(|| BigInt::from(DECIMALS));

/// Accelerator time unit, in seconds (one day).
pub const PHASE_TIME_UNIT: i64 = DEFAULT_PHASE_TIME_UNIT;

/// Total duration after genesis during which the accelerator accepts projects (20 years of 360 days).
pub const ACCELERATOR_DURATION: i64 = DEFAULT_ACCELERATOR_DURATION;

/// Minimum voter turnout percentage (`33%`) for a project or phase vote to pass.
pub const VOTE_ACCEPTANCE_THRESHOLD: u32 = 33;

/// Duration in seconds a project remains open for pillar votes (`14` days).
pub const ACCELERATOR_PROJECT_VOTING_PERIOD: i64 = DEFAULT_ACCELERATOR_PROJECT_VOTING_PERIOD;

/// Cap on descendant blocks a single accelerator `Update` call issues (`40`).
pub const MAX_BLOCKS_PER_UPDATE: usize = DEFAULT_MAX_BLOCKS_PER_UPDATE;

// === Pillar constants ===

/// ZNN deposit locked while a pillar is registered (`15_000 ZNN`).
pub static PILLAR_STAKE_AMOUNT: LazyLock<BigInt> =
    LazyLock::new(|| BigInt::from(15_000 * DECIMALS));

/// Base QSR amount required for legacy pillars and the first normal pillar (`150_000 QSR`).
pub static PILLAR_QSR_STAKE_BASE_AMOUNT: LazyLock<BigInt> =
    LazyLock::new(|| BigInt::from(150_000 * DECIMALS));

/// Incremental QSR cost per active non-legacy pillar (`10_000 QSR`).
pub static PILLAR_QSR_STAKE_INCREASE_AMOUNT: LazyLock<BigInt> =
    LazyLock::new(|| BigInt::from(10_000 * DECIMALS));

/// Pillar lock cycle in seconds (`83` days).
pub const PILLAR_EPOCH_LOCK_TIME: i64 = DEFAULT_PILLAR_EPOCH_LOCK_TIME;

/// Pillar revoke window in seconds (`7` days).
pub const PILLAR_EPOCH_REVOKE_TIME: i64 = DEFAULT_PILLAR_EPOCH_REVOKE_TIME;

/// Maximum length of a pillar name, in bytes (`40`).
pub const PILLAR_NAME_LENGTH_MAX: usize = 40;

// === Sentinel constants ===

/// ZNN amount required to register a sentinel (`5_000 ZNN`).
pub static SENTINEL_ZNN_REGISTER_AMOUNT: LazyLock<BigInt> =
    LazyLock::new(|| BigInt::from(5_000 * DECIMALS));

/// QSR deposit required to register a sentinel (`50_000 QSR`).
pub static SENTINEL_QSR_DEPOSIT_AMOUNT: LazyLock<BigInt> =
    LazyLock::new(|| BigInt::from(50_000 * DECIMALS));

/// Sentinel lock cycle in seconds (`27` days).
pub const SENTINEL_LOCK_TIME_WINDOW: i64 = DEFAULT_SENTINEL_LOCK_TIME_WINDOW;

/// Sentinel revoke window in seconds (`3` days).
pub const SENTINEL_REVOKE_TIME_WINDOW: i64 = DEFAULT_SENTINEL_REVOKE_TIME_WINDOW;

// === Staking constants ===

/// Staking time unit in seconds (`30` days).
pub const STAKE_TIME_UNIT_SEC: i64 = DEFAULT_STAKE_TIME_UNIT_SEC;

/// Shortest stake duration (`1` time unit = `30` days).
pub const STAKE_TIME_MIN_SEC: i64 = DEFAULT_STAKE_TIME_MIN_SEC;

/// Longest stake duration (`12` time units = `360` days).
pub const STAKE_TIME_MAX_SEC: i64 = DEFAULT_STAKE_TIME_MAX_SEC;

/// Smallest ZNN amount that can be staked in one entry (`1 ZNN`).
pub static STAKE_MIN_AMOUNT: LazyLock<BigInt> = LazyLock::new(|| BigInt::from(DECIMALS));

// === Plasma constants ===

/// Smallest QSR amount that can be fused in one entry (`10 QSR`).
pub static FUSE_MIN_AMOUNT: LazyLock<BigInt> = LazyLock::new(|| BigInt::from(10 * DECIMALS));

/// Fusion entry lock duration in momentums (`10` hours = `3_600`).
pub const FUSE_EXPIRATION: u64 = DEFAULT_FUSE_EXPIRATION;

// === Token constants ===

/// Non-refundable ZNN fee for `IssueToken` (`1 ZNN`).
pub static TOKEN_ISSUE_AMOUNT: LazyLock<BigInt> = LazyLock::new(|| BigInt::from(DECIMALS));

/// Maximum length of a token name, in bytes (`40`).
pub const TOKEN_NAME_LENGTH_MAX: usize = 40;

/// Maximum length of a token symbol, in bytes (`10`).
pub const TOKEN_SYMBOL_LENGTH_MAX: usize = 10;

/// Maximum length of a token domain, in bytes (`128`).
pub const TOKEN_DOMAIN_LENGTH_MAX: usize = 128;

/// Largest total or max supply a token may declare (`2^255 - 1`).
pub static TOKEN_MAX_SUPPLY_BIG: LazyLock<BigInt> = LazyLock::new(|| BIG_P255_M1.clone());

/// Largest number of decimal places a token may declare (`18`).
pub const TOKEN_MAX_DECIMALS: u8 = 18;

// === Spork constants ===

/// Minimum momentum delay between spork activation and enforcement (`6`).
pub const SPORK_MIN_HEIGHT_DELAY: u64 = DEFAULT_SPORK_MIN_HEIGHT_DELAY;

/// Minimum length of a spork name, in bytes (`5`).
pub const SPORK_NAME_MIN_LENGTH: usize = 5;

/// Maximum length of a spork name, in bytes (`40`).
pub const SPORK_NAME_MAX_LENGTH: usize = 40;

/// Maximum length of a spork description, in bytes (`400`).
pub const SPORK_DESCRIPTION_MAX_LENGTH: usize = 400;

// === Swap constants ===

/// Number of epochs before swap asset decay starts (`90`).
pub const SWAP_ASSET_DECAY_EPOCHS_OFFSET: u64 = 30 * 3;

/// Number of epochs per swap asset decay tick (`30`).
pub const SWAP_ASSET_DECAY_TICK_EPOCHS: u64 = 30;

/// Percentage lost per swap decay tick (`10%`).
pub const SWAP_ASSET_DECAY_TICK_VALUE_PERCENTAGE: u64 = 10;

// === Bridge constants ===

/// Initial administrator of the bridge and liquidity contracts
/// (`z1qr9vtwsfr2n0nsxl2nfh6l5esqjh2wfj85cfq9`).
pub const INITIAL_BRIDGE_ADMINISTRATOR: Address = DEFAULT_INITIAL_BRIDGE_ADMINISTRATOR;

/// Denominator of bridge fee arithmetic (`10_000` = 100% in basis points).
pub const MAXIMUM_FEE: u32 = 10_000;

/// Minimum momentums a halted bridge remains halted after `Unhalt` (`2_160`).
pub const MIN_UNHALT_DURATION_IN_MOMENTUMS: u64 = DEFAULT_MIN_UNHALT_DURATION_IN_MOMENTUMS;

/// Minimum time-challenge delay for administrator actions (`17_280` momentums).
pub const MIN_ADMINISTRATOR_DELAY: u64 = DEFAULT_MIN_ADMINISTRATOR_DELAY;

/// Minimum time-challenge delay for soft actions (`8_640` momentums).
pub const MIN_SOFT_DELAY: u64 = DEFAULT_MIN_SOFT_DELAY;

/// Minimum number of nominated guardians (`5`).
pub const MIN_GUARDIANS: usize = DEFAULT_MIN_GUARDIANS;

/// Maximum number of nominated guardians post-DynamicPlasma (`30`).
pub const MAX_GUARDIANS: usize = DEFAULT_MAX_GUARDIANS;

/// Byte length of an uncompressed secp256k1 public key (`65`).
pub const DECOMPRESSED_ECDSA_PUB_KEY_LENGTH: usize = 65;

/// Byte length of a compressed secp256k1 public key (`33`).
pub const COMPRESSED_ECDSA_PUB_KEY_LENGTH: usize = 33;

/// Byte length of a recoverable secp256k1 signature (`65`).
pub const ECDSA_SIGNATURE_LENGTH: usize = 65;

/// Length of the canonical padded standard base64 encoding of a 65-byte ECDSA signature (`88`).
pub const ECDSA_SIGNATURE_STRING_MAX_LENGTH: usize = ECDSA_SIGNATURE_LENGTH.div_ceil(3) * 4;

// === Reward constants ===

/// Duration in epochs of each reward schedule tick (`30`).
pub const REWARD_TICK_DURATION_IN_EPOCHS: u64 = 30;

/// ZNN emission schedule (smallest units per epoch per 30-epoch tick).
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

/// QSR emission schedule (smallest units per epoch per 30-epoch tick).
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

/// Share (%) of each epoch's ZNN emission paid to pillars for delegated weight (`24`).
pub const DELEGATION_ZNN_REWARD_PERCENTAGE: i64 = 24;

/// Share (%) of each epoch's ZNN emission paid to pillars for produced momentums (`50`).
pub const MOMENTUM_PRODUCING_ZNN_REWARD_PERCENTAGE: i64 = 50;

/// Share (%) of each epoch's ZNN emission split among eligible sentinels (`13`).
pub const SENTINEL_ZNN_REWARD_PERCENTAGE: i64 = 13;

/// Share (%) of each epoch's ZNN emission directed to the liquidity contract (`13`).
pub const LIQUIDITY_ZNN_REWARD_PERCENTAGE: i64 = 13;

/// Denominator (basis points = `10_000`) for liquidity ZNN reward percentages.
pub const LIQUIDITY_ZNN_TOTAL_PERCENTAGES: u32 = 10_000;

/// Share (%) of each epoch's QSR emission paid to ZNN stakers (`50`).
pub const STAKING_QSR_REWARD_PERCENTAGE: i64 = 50;

/// Share (%) of each epoch's QSR emission split among eligible sentinels (`25`).
pub const SENTINEL_QSR_REWARD_PERCENTAGE: i64 = 25;

/// Share (%) of each epoch's QSR emission directed to the liquidity contract (`25`).
pub const LIQUIDITY_QSR_REWARD_PERCENTAGE: i64 = 25;

/// Denominator (basis points = `10_000`) for liquidity QSR reward percentages.
pub const LIQUIDITY_QSR_TOTAL_PERCENTAGES: u32 = 10_000;

/// Liquidity stake duration weight multipliers indexed by stake time units (`0..=12`).
pub const LIQUIDITY_STAKE_WEIGHTS: [i64; 13] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];

/// Maximum HTLC preimage length in bytes (`255`).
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

/// Returns `(delegation, producing)` pillar ZNN rewards per momentum for `epoch` using the
/// Alphanet default `MOMENTUMS_PER_EPOCH`.
pub fn pillar_reward_per_momentum(epoch: u64) -> (BigInt, BigInt) {
    pillar_reward_per_momentum_with_momentums(epoch, MOMENTUMS_PER_EPOCH)
}

/// Returns `(delegation, producing)` pillar ZNN rewards per momentum for `epoch` using an
/// explicit `momentums_per_epoch` denominator (from [`ProtocolParams::momentums_per_epoch`]).
pub fn pillar_reward_per_momentum_with_momentums(
    epoch: u64,
    momentums_per_epoch: i64,
) -> (BigInt, BigInt) {
    let reward = network_znn_reward_per_epoch(epoch);
    let delegation = (reward * DELEGATION_ZNN_REWARD_PERCENTAGE) / 100 / momentums_per_epoch;
    let producing = (reward * MOMENTUM_PRODUCING_ZNN_REWARD_PERCENTAGE) / 100 / momentums_per_epoch;
    (BigInt::from(delegation), BigInt::from(producing))
}

/// Convenience wrapper for [`pillar_reward_per_momentum_with_momentums`] taking [`ProtocolParams`].
pub fn pillar_reward_per_momentum_for_params(
    epoch: u64,
    params: &ProtocolParams,
) -> (BigInt, BigInt) {
    pillar_reward_per_momentum_with_momentums(epoch, params.momentums_per_epoch)
}

/// Returns `(znn, qsr)` sentinel rewards for `epoch`.
pub fn sentinel_reward_for_epoch(epoch: u64) -> (BigInt, BigInt) {
    let znn = (network_znn_reward_per_epoch(epoch) * SENTINEL_ZNN_REWARD_PERCENTAGE) / 100;
    let qsr = (network_qsr_reward_per_epoch(epoch) * SENTINEL_QSR_REWARD_PERCENTAGE) / 100;
    (BigInt::from(znn), BigInt::from(qsr))
}

/// Returns `(znn, qsr)` liquidity rewards for `epoch`.
pub fn liquidity_reward_for_epoch(epoch: u64) -> (BigInt, BigInt) {
    let znn = (network_znn_reward_per_epoch(epoch) * LIQUIDITY_ZNN_REWARD_PERCENTAGE) / 100;
    let qsr = (network_qsr_reward_per_epoch(epoch) * LIQUIDITY_QSR_REWARD_PERCENTAGE) / 100;
    (BigInt::from(znn), BigInt::from(qsr))
}

/// Returns staking QSR reward for `epoch`.
pub fn stake_qsr_reward_per_epoch(epoch: u64) -> BigInt {
    let qsr = (network_qsr_reward_per_epoch(epoch) * STAKING_QSR_REWARD_PERCENTAGE) / 100;
    BigInt::from(qsr)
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
        // Epoch 0..29 -> tick 0: 14,400 ZNN, 20,000 QSR.
        assert_eq!(network_znn_reward_per_epoch(0), 14_400 * DECIMALS);
        assert_eq!(network_znn_reward_per_epoch(29), 14_400 * DECIMALS);
        assert_eq!(network_qsr_reward_per_epoch(0), 20_000 * DECIMALS);

        // Epoch 30 -> tick 1: 8,640 ZNN, 20,000 QSR.
        assert_eq!(network_znn_reward_per_epoch(30), 8_640 * DECIMALS);
        assert_eq!(network_qsr_reward_per_epoch(30), 20_000 * DECIMALS);

        // Beyond schedule -> last entry: 4,320 ZNN, 5,000 QSR.
        assert_eq!(network_znn_reward_per_epoch(10_000), 4_320 * DECIMALS);
        assert_eq!(network_qsr_reward_per_epoch(10_000), 5_000 * DECIMALS);

        let (del, prod) = pillar_reward_per_momentum(0);
        assert_eq!(del, BigInt::from(40_000_000));
        assert_eq!(prod, BigInt::from(83_333_333));

        let (s_znn, s_qsr) = sentinel_reward_for_epoch(0);
        assert_eq!(s_znn, BigInt::from(1_872 * DECIMALS));
        assert_eq!(s_qsr, BigInt::from(5_000 * DECIMALS));

        let (l_znn, l_qsr) = liquidity_reward_for_epoch(0);
        assert_eq!(l_znn, BigInt::from(1_872 * DECIMALS));
        assert_eq!(l_qsr, BigInt::from(5_000 * DECIMALS));

        assert_eq!(
            stake_qsr_reward_per_epoch(0),
            BigInt::from(10_000 * DECIMALS)
        );
    }
}
