//! Per-instance overridable protocol parameters (`Arc<ProtocolParams>`).
//!
//! Eliminates all mutable process-global variables from Go (`common.Clock`,
//! `types.ImplementedSporksMap`, `types.*Spork.SporkId`, `types.SporkAddress`,
//! `types.CommunitySporkAddress`, `definition.CommunitySporkAddress*Height`,
//! `constants.*`, `definition.Default*Plasma*`, `chain.Max*`, `consensus.EpochDuration`,
//! `verifier.ReceiverMismatchEnforcementHeight`) so parallel `cargo test` runs are
//! deterministic and data-race-free (`PORTING.md` §5.3).

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use crate::letter_case::to_lower;
use crate::time::{Clock, RealClock};
use crate::types::{
    default_implemented_sporks_map, Address, Hash, ImplementedSpork, ZenonTokenStandard,
    ACCELERATOR_SPORK, BRIDGE_AND_LIQUIDITY_SPORK, COMMUNITY_SPORK_ADDRESS, DYNAMIC_PLASMA_SPORK,
    EMBEDDED_REFUND_SPORK, EMBEDDED_W_UPDATE, EPOCH_REWARD_TERMS_SPORK, HTLC_SPORK, LIBP2P_SPORK,
    PTLC_SPORK, ZNN_TOKEN_STANDARD,
};

/// Chain identifier of the Alphanet mainnet.
pub const ALPHANET_CHAIN_IDENTIFIER: u64 = 1;

/// The chain that a genesis with this `ChainIdentifier` starts. 0 leaves the default, Alphanet
/// (go-zenon-v1 `resolveParams`); only the genesis momentum and its blocks keep the 0.
#[must_use]
pub const fn chain_of_genesis(chain_identifier: u64) -> u64 {
    match chain_identifier {
        0 => ALPHANET_CHAIN_IDENTIFIER,
        id => id,
    }
}

/// Default Alphanet seconds per day (`constants.SecsInDay`).
pub const DEFAULT_SECS_IN_DAY: i64 = 24 * 60 * 60;
/// Default Alphanet momentums per hour (`constants.MomentumsPerHour = 3600 / 10`).
pub const DEFAULT_MOMENTUMS_PER_HOUR: i64 = 360;
/// Default Alphanet momentums per epoch (`constants.MomentumsPerEpoch = MomentumsPerHour * 24`).
pub const DEFAULT_MOMENTUMS_PER_EPOCH: i64 = DEFAULT_MOMENTUMS_PER_HOUR * 24;
/// Default Alphanet reward settling time limit in seconds (`constants.RewardTimeLimit`).
pub const DEFAULT_REWARD_TIME_LIMIT: i64 = 3600;
/// Default Alphanet minimum momentums between embedded Update calls (`constants.UpdateMinNumMomentums`).
pub const DEFAULT_UPDATE_MIN_NUM_MOMENTUMS: u64 = (DEFAULT_MOMENTUMS_PER_HOUR as u64) * 5 / 6;
/// Default Alphanet cap on legacy liquidity update descendant epochs (`constants.MaxEpochsPerUpdate`).
pub const DEFAULT_MAX_EPOCHS_PER_UPDATE: usize = 20;
/// Default Alphanet cap on reward epochs settled per Update call (`constants.MaxRewardEpochsPerCall`).
pub const DEFAULT_MAX_REWARD_EPOCHS_PER_CALL: usize = 50;
/// Default Alphanet accelerator phase time unit in seconds (`constants.PhaseTimeUnit`).
pub const DEFAULT_PHASE_TIME_UNIT: i64 = DEFAULT_SECS_IN_DAY;
/// Default Alphanet accelerator total duration in seconds (`constants.AcceleratorDuration`).
pub const DEFAULT_ACCELERATOR_DURATION: i64 = 20 * 12 * 30 * DEFAULT_PHASE_TIME_UNIT;
/// Default Alphanet accelerator voting period in seconds (`constants.AcceleratorProjectVotingPeriod`).
pub const DEFAULT_ACCELERATOR_PROJECT_VOTING_PERIOD: i64 = 14 * DEFAULT_PHASE_TIME_UNIT;
/// Default Alphanet max blocks per accelerator update (`constants.MaxBlocksPerUpdate`).
pub const DEFAULT_MAX_BLOCKS_PER_UPDATE: usize = 40;
/// Default Alphanet pillar lock cycle in seconds (`constants.PillarEpochLockTime = 83 * SecsInDay`).
pub const DEFAULT_PILLAR_EPOCH_LOCK_TIME: i64 = 83 * DEFAULT_SECS_IN_DAY;
/// Default Alphanet pillar revoke window in seconds (`constants.PillarEpochRevokeTime = 7 * SecsInDay`).
pub const DEFAULT_PILLAR_EPOCH_REVOKE_TIME: i64 = 7 * DEFAULT_SECS_IN_DAY;
/// Default Alphanet sentinel lock cycle in seconds (`constants.SentinelLockTimeWindow = 27 * SecsInDay`).
pub const DEFAULT_SENTINEL_LOCK_TIME_WINDOW: i64 = 27 * DEFAULT_SECS_IN_DAY;
/// Default Alphanet sentinel revoke window in seconds (`constants.SentinelRevokeTimeWindow = 3 * SecsInDay`).
pub const DEFAULT_SENTINEL_REVOKE_TIME_WINDOW: i64 = 3 * DEFAULT_SECS_IN_DAY;
/// Default Alphanet staking time unit in seconds (`30 * SecsInDay`).
pub const DEFAULT_STAKE_TIME_UNIT_SEC: i64 = 30 * DEFAULT_SECS_IN_DAY;
/// Default Alphanet shortest stake duration in seconds (`1 * StakeTimeUnitSec`).
pub const DEFAULT_STAKE_TIME_MIN_SEC: i64 = DEFAULT_STAKE_TIME_UNIT_SEC;
/// Default Alphanet longest stake duration in seconds (`12 * StakeTimeUnitSec`).
pub const DEFAULT_STAKE_TIME_MAX_SEC: i64 = 12 * DEFAULT_STAKE_TIME_UNIT_SEC;
/// Default Alphanet fusion expiration in momentums (`10 * MomentumsPerHour = 3600`).
pub const DEFAULT_FUSE_EXPIRATION: u64 = 10 * (DEFAULT_MOMENTUMS_PER_HOUR as u64);
/// Default Alphanet spork enforcement delay in momentums (`constants.SporkMinHeightDelay`).
pub const DEFAULT_SPORK_MIN_HEIGHT_DELAY: u64 = 6;
/// Default Alphanet consensus epoch duration (`24 hours`).
pub const DEFAULT_EPOCH_DURATION: Duration = Duration::from_secs(24 * 60 * 60);
/// Default Alphanet mainnet height from which receive-recipient mismatches are rejected.
pub const DEFAULT_RECEIVER_MISMATCH_ENFORCEMENT_HEIGHT: u64 = 10_109_240;
/// Default Alphanet mainnet height from which the contract-receive and descendant rules apply.
pub const DEFAULT_CONTRACT_RECEIVE_RULES_ENFORCEMENT_HEIGHT: u64 = 14_567_887;

/// Default Alphanet community spork authorization start height
/// (`definition.CommunitySporkAddressStartHeight`).
pub const DEFAULT_COMMUNITY_SPORK_ADDRESS_START_HEIGHT: u64 = 10_109_240;
/// Default Alphanet community spork authorization end height
/// (`definition.CommunitySporkAddressEndHeight`).
pub const DEFAULT_COMMUNITY_SPORK_ADDRESS_END_HEIGHT: u64 = 13_243_712;
/// Default Alphanet community spork renewal start height
/// (`definition.CommunitySporkAddressRenewalStartHeight`).
pub const DEFAULT_COMMUNITY_SPORK_ADDRESS_RENEWAL_START_HEIGHT: u64 = 14_567_887;
/// Default Alphanet community spork renewal end height
/// (`definition.CommunitySporkAddressRenewalEndHeight`).
pub const DEFAULT_COMMUNITY_SPORK_ADDRESS_RENEWAL_END_HEIGHT: u64 = 19_791_986;

/// Default Alphanet initial bridge & liquidity administrator
/// (`constants.InitialBridgeAdministrator = z1qr9vtwsfr2n0nsxl2nfh6l5esqjh2wfj85cfq9`).
pub const DEFAULT_INITIAL_BRIDGE_ADMINISTRATOR: Address = Address([
    0x00, 0xca, 0xc5, 0xba, 0x09, 0x1a, 0xa6, 0xf9, 0xc0, 0xdf, 0x54, 0xd3, 0x7d, 0x7e, 0x99, 0x80,
    0x25, 0x75, 0x39, 0x32,
]);
/// Default Alphanet minimum nominated guardians (`constants.MinGuardians`).
pub const DEFAULT_MIN_GUARDIANS: usize = 5;
/// Default Alphanet maximum nominated guardians post-DynamicPlasma (`constants.MaxGuardians`).
pub const DEFAULT_MAX_GUARDIANS: usize = 30;
/// Default Alphanet minimum bridge administrator time-challenge delay in momentums
/// (`constants.MinAdministratorDelay = 2 * MomentumsPerEpoch`).
pub const DEFAULT_MIN_ADMINISTRATOR_DELAY: u64 = 2 * (DEFAULT_MOMENTUMS_PER_EPOCH as u64);
/// Default Alphanet minimum bridge soft-action delay in momentums
/// (`constants.MinSoftDelay = MomentumsPerEpoch`).
pub const DEFAULT_MIN_SOFT_DELAY: u64 = DEFAULT_MOMENTUMS_PER_EPOCH as u64;
/// Default Alphanet minimum bridge unhalt duration in momentums
/// (`constants.MinUnhaltDurationInMomentums = 6 * MomentumsPerHour`).
pub const DEFAULT_MIN_UNHALT_DURATION_IN_MOMENTUMS: u64 = 6 * (DEFAULT_MOMENTUMS_PER_HOUR as u64);

/// Default Alphanet Dynamic Plasma base ceiling per momentum
/// (`definition.DefaultMaxBasePlasmaInMomentum = 200 * 21_000`).
pub const DEFAULT_MAX_BASE_PLASMA_IN_MOMENTUM: u64 = 4_200_000;
/// Default Alphanet Dynamic Plasma fused target (`definition.DefaultFusedPlasmaTarget = 25%`).
pub const DEFAULT_FUSED_PLASMA_TARGET: u64 = 1_050_000;
/// Default Alphanet Dynamic Plasma PoW target (`definition.DefaultPowPlasmaTarget = 25%`).
pub const DEFAULT_POW_PLASMA_TARGET: u64 = 1_050_000;
/// Default Alphanet Dynamic Plasma max price change percent per momentum
/// (`definition.DefaultMaxPriceChangePercent`).
pub const DEFAULT_MAX_PRICE_CHANGE_PERCENT: u8 = 10;
/// Default Alphanet Dynamic Plasma price change damping denominator
/// (`definition.DefaultPriceChangeDenominator`).
pub const DEFAULT_PRICE_CHANGE_DENOMINATOR: u8 = 20;

/// Default Alphanet max account blocks confirmed in a single momentum
/// (`chain.MaxAccountBlocksInMomentum`).
pub const DEFAULT_MAX_ACCOUNT_BLOCKS_IN_MOMENTUM: usize = 100;
/// Default Alphanet max uncommitted blocks buffered per account in `AccountPool`
/// (`chain.MaxUncommittedBlocksPerAccount`).
pub const DEFAULT_MAX_UNCOMMITTED_BLOCKS_PER_ACCOUNT: u64 = 500;
/// Default cap on accounts holding unconfirmed blocks (`chain.DefaultMaxUncommittedAccounts`).
pub const DEFAULT_MAX_UNCOMMITTED_ACCOUNTS: usize = 16_384;
/// Default cap on unconfirmed blocks across all accounts
/// (`chain.DefaultMaxUncommittedBlocksTotal`).
pub const DEFAULT_MAX_UNCOMMITTED_BLOCKS_TOTAL: usize = 65_536;
/// Default number of momentums an account's oldest unconfirmed block may stall before the pool
/// drops the account's pending blocks (`chain.DefaultUncommittedUserBlockTTL`).
pub const DEFAULT_UNCOMMITTED_USER_BLOCK_TTL: u64 = 360;

/// Default Alphanet consensus election parameters (`constants.ConsensusConfig`).
pub const DEFAULT_CONSENSUS_BLOCK_TIME: i64 = 10;
pub const DEFAULT_CONSENSUS_NODE_COUNT: u8 = 30;
pub const DEFAULT_CONSENSUS_RAND_COUNT: u8 = 15;

/// Consensus pillar-election configuration (`vm/constants/consensus.go::Consensus` and
/// `consensus/election_algorithm.go`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsensusConfig {
    /// Interval in seconds between two momentums (`BlockTime`, Alphanet = 10).
    pub block_time: i64,
    /// Producer slots in one election tick (`NodeCount`, Alphanet = 30).
    pub node_count: u8,
    /// Random pillars chosen per election tick (`RandCount`, Alphanet = 15).
    pub rand_count: u8,
    /// Token standard whose delegations determine pillar weight (`CountingZTS`, Alphanet = ZNN).
    pub counting_zts: ZenonTokenStandard,
}

impl ConsensusConfig {
    /// Production Alphanet election configuration (10s momentums, 30 slots = 15 top + 15 random, ZNN).
    pub const fn alphanet() -> Self {
        Self {
            block_time: DEFAULT_CONSENSUS_BLOCK_TIME,
            node_count: DEFAULT_CONSENSUS_NODE_COUNT,
            rand_count: DEFAULT_CONSENSUS_RAND_COUNT,
            counting_zts: ZNN_TOKEN_STANDARD,
        }
    }

    /// Length of one election tick in seconds (`BlockTime * NodeCount`, Alphanet = 300s).
    #[inline]
    pub const fn tick_duration_sec(&self) -> u64 {
        (self.block_time as u64) * (self.node_count as u64)
    }

    /// Number of consensus slots in an election tick (`NodeCount`).
    #[inline]
    pub const fn node_count_in_consensus(&self) -> u8 {
        self.node_count
    }

    /// Number of slots filled from the top-weighted pillars (`NodeCount - RandCount`).
    #[inline]
    pub const fn top_count(&self) -> u8 {
        self.node_count.saturating_sub(self.rand_count)
    }
}

impl Default for ConsensusConfig {
    fn default() -> Self {
        Self::alphanet()
    }
}

/// Identifiers for the 8 named protocol sporks (overridable per node instance in tests/devnet).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SporkIds {
    pub accelerator: ImplementedSpork,
    pub htlc: ImplementedSpork,
    pub ptlc: ImplementedSpork,
    pub bridge_and_liquidity: ImplementedSpork,
    pub libp2p: ImplementedSpork,
    pub dynamic_plasma: ImplementedSpork,
    pub embedded_refund: ImplementedSpork,
    pub epoch_reward_terms: ImplementedSpork,
}

impl Default for SporkIds {
    fn default() -> Self {
        Self {
            accelerator: ACCELERATOR_SPORK,
            htlc: HTLC_SPORK,
            ptlc: PTLC_SPORK,
            bridge_and_liquidity: BRIDGE_AND_LIQUIDITY_SPORK,
            libp2p: LIBP2P_SPORK,
            dynamic_plasma: DYNAMIC_PLASMA_SPORK,
            embedded_refund: EMBEDDED_REFUND_SPORK,
            epoch_reward_terms: EPOCH_REWARD_TERMS_SPORK,
        }
    }
}

/// Identifies one of the 8 built-in protocol sporks for override helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SporkKind {
    Accelerator,
    Htlc,
    Ptlc,
    BridgeAndLiquidity,
    Libp2p,
    DynamicPlasma,
    EmbeddedRefund,
    EpochRewardTerms,
}

/// Immutable per-node protocol parameters threaded as `Arc<ProtocolParams>` through
/// `Chain`, `Consensus`, `Verifier`, `VM`, `Supervisor`, and `Zenon`.
#[derive(Debug, Clone)]
pub struct ProtocolParams {
    /// Time source (defaults to [`RealClock`]).
    pub clock: Arc<dyn Clock>,
    /// Set of spork IDs this node instance knows how to enforce (`types.ImplementedSporksMap`).
    pub implemented_sporks: HashSet<Hash>,
    /// Individual spork IDs for the 8 built-in sporks (`types.*Spork.SporkId`).
    pub spork_ids: SporkIds,
    /// Network spork administrator address copied from genesis config (`types.SporkAddress`).
    pub spork_address: Option<Address>,
    /// Community spork administrator address (`types.CommunitySporkAddress`).
    pub community_spork_address: Address,
    /// First momentum height where `community_spork_address` is authorized
    /// (`definition.CommunitySporkAddressStartHeight`).
    pub community_spork_address_start_height: u64,
    /// Exclusive end height of the initial community spork window
    /// (`definition.CommunitySporkAddressEndHeight`).
    pub community_spork_address_end_height: u64,
    /// First momentum height of the renewal community spork window
    /// (`definition.CommunitySporkAddressRenewalStartHeight`).
    pub community_spork_address_renewal_start_height: u64,
    /// Exclusive end height of the renewal community spork window
    /// (`definition.CommunitySporkAddressRenewalEndHeight`).
    pub community_spork_address_renewal_end_height: u64,
    /// Minimum momentum delay between spork activation and enforcement (`constants.SporkMinHeightDelay`).
    pub spork_min_height_delay: u64,

    // === Epoch, update, reward & accelerator timing ===
    /// Number of momentums in one epoch (`constants.MomentumsPerEpoch`).
    pub momentums_per_epoch: i64,
    /// Minimum momentums between embedded `Update` calls (`constants.UpdateMinNumMomentums`).
    pub update_min_num_momentums: u64,
    /// Settling time in seconds after an epoch ends before rewards can be computed
    /// (`constants.RewardTimeLimit`).
    pub reward_time_limit: i64,
    /// Cap on legacy liquidity update descendant epochs (`constants.MaxEpochsPerUpdate`).
    pub max_epochs_per_update: usize,
    /// Cap on reward epochs settled per Update call (`constants.MaxRewardEpochsPerCall`).
    pub max_reward_epochs_per_call: usize,
    /// Accelerator phase time unit in seconds (`constants.PhaseTimeUnit`).
    pub phase_time_unit: i64,
    /// Total accelerator active duration in seconds (`constants.AcceleratorDuration`).
    pub accelerator_duration: i64,
    /// Accelerator project voting window in seconds (`constants.AcceleratorProjectVotingPeriod`).
    pub accelerator_project_voting_period: i64,
    /// Cap on blocks per accelerator update (`constants.MaxBlocksPerUpdate`).
    pub max_blocks_per_update: usize,

    // === Pillar, sentinel, stake & fusion durations ===
    /// Pillar lock cycle duration in seconds (`constants.PillarEpochLockTime`).
    pub pillar_epoch_lock_time: i64,
    /// Pillar revoke window duration in seconds (`constants.PillarEpochRevokeTime`).
    pub pillar_epoch_revoke_time: i64,
    /// Sentinel lock cycle duration in seconds (`constants.SentinelLockTimeWindow`).
    pub sentinel_lock_time_window: i64,
    /// Sentinel revoke window duration in seconds (`constants.SentinelRevokeTimeWindow`).
    pub sentinel_revoke_time_window: i64,
    /// Staking time unit in seconds (`constants.StakeTimeUnitSec`).
    pub stake_time_unit_sec: i64,
    /// Minimum staking duration in seconds (`constants.StakeTimeMinSec`).
    pub stake_time_min_sec: i64,
    /// Maximum staking duration in seconds (`constants.StakeTimeMaxSec`).
    pub stake_time_max_sec: i64,
    /// Fusion expiration delay in momentums (`constants.FuseExpiration`).
    pub fuse_expiration: u64,

    // === Bridge & liquidity governance ===
    /// Initial administrator of bridge & liquidity contracts (`constants.InitialBridgeAdministrator`).
    pub initial_bridge_administrator: Address,
    /// Minimum number of nominated guardians (`constants.MinGuardians`).
    pub min_guardians: usize,
    /// Maximum number of nominated guardians (`constants.MaxGuardians`).
    pub max_guardians: usize,
    /// Minimum administrator action delay in momentums (`constants.MinAdministratorDelay`).
    pub min_administrator_delay: u64,
    /// Minimum soft action delay in momentums (`constants.MinSoftDelay`).
    pub min_soft_delay: u64,
    /// Minimum unhalt duration in momentums (`constants.MinUnhaltDurationInMomentums`).
    pub min_unhalt_duration_in_momentums: u64,

    // === Consensus ===
    /// Consensus election configuration (`constants.ConsensusConfig`).
    pub consensus_config: ConsensusConfig,
    /// Consensus epoch duration (`consensus.EpochDuration`).
    pub epoch_duration: Duration,

    // === Dynamic Plasma & momentum/pool limits ===
    /// Default max base plasma per momentum (`definition.DefaultMaxBasePlasmaInMomentum`).
    pub default_max_base_plasma_in_momentum: u64,
    /// Default fused plasma target per momentum (`definition.DefaultFusedPlasmaTarget`).
    pub default_fused_plasma_target: u64,
    /// Default PoW plasma target per momentum (`definition.DefaultPowPlasmaTarget`).
    pub default_pow_plasma_target: u64,
    /// Default max price change percent per momentum (`definition.DefaultMaxPriceChangePercent`).
    pub default_max_price_change_percent: u8,
    /// Default price change denominator (`definition.DefaultPriceChangeDenominator`).
    pub default_price_change_denominator: u8,
    /// Profile the five defaults above come from. Networks other than Alphanet record it in
    /// their database, so that a node cannot reopen it under another profile.
    pub plasma_profile: PlasmaProfile,
    /// Maximum account blocks confirmed per momentum (`chain.MaxAccountBlocksInMomentum`).
    pub max_account_blocks_in_momentum: usize,
    /// Maximum uncommitted blocks buffered per account (`chain.MaxUncommittedBlocksPerAccount`).
    pub max_uncommitted_blocks_per_account: u64,
    /// Accounts that may hold unconfirmed blocks (`chain.DefaultMaxUncommittedAccounts`).
    pub max_uncommitted_accounts: usize,
    /// Unconfirmed blocks held across all accounts (`chain.DefaultMaxUncommittedBlocksTotal`).
    pub max_uncommitted_blocks_total: usize,
    /// Momentums a user account's oldest unconfirmed block may stall before the account's
    /// pending blocks are dropped; `0` disables expiry (`chain.DefaultUncommittedUserBlockTTL`).
    pub uncommitted_user_block_ttl: u64,
    /// Mainnet height at which mismatched receive recipients become invalid
    /// (`verifier.ReceiverMismatchEnforcementHeight`).
    pub receiver_mismatch_enforcement_height: u64,
    /// Momentum height from which the contract-receive and descendant rules apply
    /// (go-zenon-v1 `ContractReceiveRulesEnforcementHeight`).
    pub contract_receive_rules_enforcement_height: u64,
    /// Embedded contracts invoked by the pillar auto-updater (`types.EmbeddedWUpdate`).
    ///
    /// Per-instance so `bend_laws` and integration harnesses can disable or subset auto-updates
    /// without mutating a process global.
    pub embedded_w_update: Vec<Address>,
}

/// Named set of Dynamic Plasma defaults for networks other than Alphanet
/// (go-zenon-v1 `pow.PlasmaProfile*`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlasmaProfile {
    /// Cap of 20 transactions per second, fused target 5: the Alphanet values.
    #[default]
    Default,
    /// Cap 120, fused target 100: the price stays at its floor up to 100.
    Flat,
    /// Cap 120, fused target 50: 100 transactions per second make the price surge.
    Stress,
    /// Cap 150, fused target 120.
    High,
}

impl PlasmaProfile {
    /// Canonical name, as stored in the database.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Flat => "flat",
            Self::Stress => "stress",
            Self::High => "high",
        }
    }

    /// Looks up a configured name, ignoring case and surrounding white space. The empty name
    /// is the default profile.
    pub fn from_name(name: &str) -> Option<Self> {
        match to_lower(name.trim()).as_str() {
            "" | "default" => Some(Self::Default),
            "flat" => Some(Self::Flat),
            "stress" => Some(Self::Stress),
            "high" => Some(Self::High),
            _ => None,
        }
    }

    /// `(max base plasma, fused target, PoW target)` per momentum.
    const fn targets(self) -> (u64, u64, u64) {
        match self {
            Self::Default => (
                DEFAULT_MAX_BASE_PLASMA_IN_MOMENTUM,
                DEFAULT_FUSED_PLASMA_TARGET,
                DEFAULT_POW_PLASMA_TARGET,
            ),
            Self::Flat => (25_200_000, 21_000_000, 1_050_000),
            Self::Stress => (25_200_000, 10_500_000, 1_050_000),
            Self::High => (31_500_000, 25_200_000, 1_050_000),
        }
    }
}

impl Default for ProtocolParams {
    fn default() -> Self {
        Self::alphanet()
    }
}

impl ProtocolParams {
    /// Returns the production Alphanet mainnet protocol parameters.
    pub fn alphanet() -> Self {
        Self {
            clock: Arc::new(RealClock),
            implemented_sporks: default_implemented_sporks_map(),
            spork_ids: SporkIds::default(),
            spork_address: None,
            community_spork_address: COMMUNITY_SPORK_ADDRESS,
            community_spork_address_start_height: DEFAULT_COMMUNITY_SPORK_ADDRESS_START_HEIGHT,
            community_spork_address_end_height: DEFAULT_COMMUNITY_SPORK_ADDRESS_END_HEIGHT,
            community_spork_address_renewal_start_height:
                DEFAULT_COMMUNITY_SPORK_ADDRESS_RENEWAL_START_HEIGHT,
            community_spork_address_renewal_end_height:
                DEFAULT_COMMUNITY_SPORK_ADDRESS_RENEWAL_END_HEIGHT,
            spork_min_height_delay: DEFAULT_SPORK_MIN_HEIGHT_DELAY,
            momentums_per_epoch: DEFAULT_MOMENTUMS_PER_EPOCH,
            update_min_num_momentums: DEFAULT_UPDATE_MIN_NUM_MOMENTUMS,
            reward_time_limit: DEFAULT_REWARD_TIME_LIMIT,
            max_epochs_per_update: DEFAULT_MAX_EPOCHS_PER_UPDATE,
            max_reward_epochs_per_call: DEFAULT_MAX_REWARD_EPOCHS_PER_CALL,
            phase_time_unit: DEFAULT_PHASE_TIME_UNIT,
            accelerator_duration: DEFAULT_ACCELERATOR_DURATION,
            accelerator_project_voting_period: DEFAULT_ACCELERATOR_PROJECT_VOTING_PERIOD,
            max_blocks_per_update: DEFAULT_MAX_BLOCKS_PER_UPDATE,
            pillar_epoch_lock_time: DEFAULT_PILLAR_EPOCH_LOCK_TIME,
            pillar_epoch_revoke_time: DEFAULT_PILLAR_EPOCH_REVOKE_TIME,
            sentinel_lock_time_window: DEFAULT_SENTINEL_LOCK_TIME_WINDOW,
            sentinel_revoke_time_window: DEFAULT_SENTINEL_REVOKE_TIME_WINDOW,
            stake_time_unit_sec: DEFAULT_STAKE_TIME_UNIT_SEC,
            stake_time_min_sec: DEFAULT_STAKE_TIME_MIN_SEC,
            stake_time_max_sec: DEFAULT_STAKE_TIME_MAX_SEC,
            fuse_expiration: DEFAULT_FUSE_EXPIRATION,
            initial_bridge_administrator: DEFAULT_INITIAL_BRIDGE_ADMINISTRATOR,
            min_guardians: DEFAULT_MIN_GUARDIANS,
            max_guardians: DEFAULT_MAX_GUARDIANS,
            min_administrator_delay: DEFAULT_MIN_ADMINISTRATOR_DELAY,
            min_soft_delay: DEFAULT_MIN_SOFT_DELAY,
            min_unhalt_duration_in_momentums: DEFAULT_MIN_UNHALT_DURATION_IN_MOMENTUMS,
            consensus_config: ConsensusConfig::alphanet(),
            epoch_duration: DEFAULT_EPOCH_DURATION,
            default_max_base_plasma_in_momentum: DEFAULT_MAX_BASE_PLASMA_IN_MOMENTUM,
            default_fused_plasma_target: DEFAULT_FUSED_PLASMA_TARGET,
            default_pow_plasma_target: DEFAULT_POW_PLASMA_TARGET,
            default_max_price_change_percent: DEFAULT_MAX_PRICE_CHANGE_PERCENT,
            default_price_change_denominator: DEFAULT_PRICE_CHANGE_DENOMINATOR,
            plasma_profile: PlasmaProfile::Default,
            max_account_blocks_in_momentum: DEFAULT_MAX_ACCOUNT_BLOCKS_IN_MOMENTUM,
            max_uncommitted_blocks_per_account: DEFAULT_MAX_UNCOMMITTED_BLOCKS_PER_ACCOUNT,
            max_uncommitted_accounts: DEFAULT_MAX_UNCOMMITTED_ACCOUNTS,
            max_uncommitted_blocks_total: DEFAULT_MAX_UNCOMMITTED_BLOCKS_TOTAL,
            uncommitted_user_block_ttl: DEFAULT_UNCOMMITTED_USER_BLOCK_TTL,
            receiver_mismatch_enforcement_height: DEFAULT_RECEIVER_MISMATCH_ENFORCEMENT_HEIGHT,
            contract_receive_rules_enforcement_height:
                DEFAULT_CONTRACT_RECEIVE_RULES_ENFORCEMENT_HEIGHT,
            embedded_w_update: EMBEDDED_W_UPDATE.to_vec(),
        }
    }

    /// Returns whether the contract-receive and descendant rules apply in a momentum at `height`.
    #[inline]
    pub fn are_contract_receive_rules_enforced(&self, height: u64) -> bool {
        height >= self.contract_receive_rules_enforcement_height
    }

    /// Returns whether `spork_id` is in this instance's implemented spork set.
    #[inline]
    pub fn is_spork_implemented(&self, spork_id: &Hash) -> bool {
        self.implemented_sporks.contains(spork_id)
    }

    /// Replaces the clock.
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Sets the genesis spork administrator address.
    pub fn with_spork_address(mut self, addr: Option<Address>) -> Self {
        self.spork_address = addr;
        self
    }

    /// Overrides the embedded contracts list invoked by the pillar auto-updater
    /// (`types.EmbeddedWUpdate`). Pass an empty `Vec` to disable auto-updates per instance.
    pub fn with_embedded_w_update(mut self, contracts: Vec<Address>) -> Self {
        self.embedded_w_update = contracts;
        self
    }

    /// Overrides the community spork administrator address.
    pub fn with_community_spork_address(mut self, addr: Address) -> Self {
        self.community_spork_address = addr;
        self
    }

    /// Overrides the initial `[start, end)` community spork authorization window.
    pub fn with_community_spork_window(mut self, start_height: u64, end_height: u64) -> Self {
        self.community_spork_address_start_height = start_height;
        self.community_spork_address_end_height = end_height;
        self
    }

    /// Overrides the renewal `[renewal_start, renewal_end)` community spork window.
    pub fn with_community_spork_renewal_window(
        mut self,
        renewal_start_height: u64,
        renewal_end_height: u64,
    ) -> Self {
        self.community_spork_address_renewal_start_height = renewal_start_height;
        self.community_spork_address_renewal_end_height = renewal_end_height;
        self
    }

    /// Overrides `spork_min_height_delay`.
    pub fn with_spork_min_height_delay(mut self, delay: u64) -> Self {
        self.spork_min_height_delay = delay;
        self
    }

    /// Overrides the ID of a built-in spork and registers the new ID in `implemented_sporks`.
    pub fn with_spork_override(mut self, kind: SporkKind, id: Hash) -> Self {
        let spork = ImplementedSpork { spork_id: id };
        match kind {
            SporkKind::Accelerator => self.spork_ids.accelerator = spork,
            SporkKind::Htlc => self.spork_ids.htlc = spork,
            SporkKind::Ptlc => self.spork_ids.ptlc = spork,
            SporkKind::BridgeAndLiquidity => self.spork_ids.bridge_and_liquidity = spork,
            SporkKind::Libp2p => self.spork_ids.libp2p = spork,
            SporkKind::DynamicPlasma => self.spork_ids.dynamic_plasma = spork,
            SporkKind::EmbeddedRefund => self.spork_ids.embedded_refund = spork,
            SporkKind::EpochRewardTerms => self.spork_ids.epoch_reward_terms = spork,
        }
        self.implemented_sporks.insert(id);
        self
    }

    /// Overrides `momentums_per_epoch`.
    pub fn with_momentums_per_epoch(mut self, momentums: i64) -> Self {
        self.momentums_per_epoch = momentums;
        self
    }

    /// Overrides `update_min_num_momentums`.
    pub fn with_update_min_num_momentums(mut self, momentums: u64) -> Self {
        self.update_min_num_momentums = momentums;
        self
    }

    /// Overrides `reward_time_limit` (seconds).
    pub fn with_reward_time_limit(mut self, seconds: i64) -> Self {
        self.reward_time_limit = seconds;
        self
    }

    /// Overrides pillar lock and revoke windows (seconds).
    pub fn with_pillar_lock_windows(mut self, lock_sec: i64, revoke_sec: i64) -> Self {
        self.pillar_epoch_lock_time = lock_sec;
        self.pillar_epoch_revoke_time = revoke_sec;
        self
    }

    /// Overrides sentinel lock and revoke windows (seconds).
    pub fn with_sentinel_lock_windows(mut self, lock_sec: i64, revoke_sec: i64) -> Self {
        self.sentinel_lock_time_window = lock_sec;
        self.sentinel_revoke_time_window = revoke_sec;
        self
    }

    /// Overrides staking duration parameters (`unit`, `min`, `max` in seconds).
    pub fn with_stake_durations(mut self, unit_sec: i64, min_sec: i64, max_sec: i64) -> Self {
        self.stake_time_unit_sec = unit_sec;
        self.stake_time_min_sec = min_sec;
        self.stake_time_max_sec = max_sec;
        self
    }

    /// Overrides fusion expiration in momentums.
    pub fn with_fuse_expiration(mut self, momentums: u64) -> Self {
        self.fuse_expiration = momentums;
        self
    }

    /// Overrides the initial bridge & liquidity administrator address.
    pub fn with_initial_bridge_administrator(mut self, addr: Address) -> Self {
        self.initial_bridge_administrator = addr;
        self
    }

    /// Overrides `[min_guardians, max_guardians]`.
    pub fn with_guardian_bounds(mut self, min_guardians: usize, max_guardians: usize) -> Self {
        self.min_guardians = min_guardians;
        self.max_guardians = max_guardians;
        self
    }

    /// Overrides bridge governance delays in momentums.
    pub fn with_bridge_delays(
        mut self,
        min_administrator_delay: u64,
        min_soft_delay: u64,
        min_unhalt_duration_in_momentums: u64,
    ) -> Self {
        self.min_administrator_delay = min_administrator_delay;
        self.min_soft_delay = min_soft_delay;
        self.min_unhalt_duration_in_momentums = min_unhalt_duration_in_momentums;
        self
    }

    /// Overrides consensus election configuration.
    pub fn with_consensus_config(mut self, config: ConsensusConfig) -> Self {
        self.consensus_config = config;
        self
    }

    /// Overrides consensus epoch duration.
    pub fn with_epoch_duration(mut self, duration: Duration) -> Self {
        self.epoch_duration = duration;
        self
    }

    /// Overrides Dynamic Plasma initial targets and momentum ceiling.
    pub fn with_dynamic_plasma_defaults(
        mut self,
        max_base_plasma_in_momentum: u64,
        fused_plasma_target: u64,
        pow_plasma_target: u64,
    ) -> Self {
        self.default_max_base_plasma_in_momentum = max_base_plasma_in_momentum;
        self.default_fused_plasma_target = fused_plasma_target;
        self.default_pow_plasma_target = pow_plasma_target;
        self
    }

    /// Sets the Dynamic Plasma defaults to those of `profile`.
    pub fn with_plasma_profile(mut self, profile: PlasmaProfile) -> Self {
        let (max_base, fused_target, pow_target) = profile.targets();
        self = self.with_dynamic_plasma_defaults(max_base, fused_target, pow_target);
        self.default_max_price_change_percent = DEFAULT_MAX_PRICE_CHANGE_PERCENT;
        self.default_price_change_denominator = DEFAULT_PRICE_CHANGE_DENOMINATOR;
        self.plasma_profile = profile;
        self
    }

    /// Overrides `max_account_blocks_in_momentum` and `max_uncommitted_blocks_per_account`.
    pub fn with_momentum_block_limits(
        mut self,
        max_account_blocks_in_momentum: usize,
        max_uncommitted_blocks_per_account: u64,
    ) -> Self {
        self.max_account_blocks_in_momentum = max_account_blocks_in_momentum;
        self.max_uncommitted_blocks_per_account = max_uncommitted_blocks_per_account;
        self
    }

    /// Overrides the pool-wide limits on unconfirmed blocks: accounts, blocks, and the number of
    /// momentums a user account may stall (`0` disables expiry).
    pub fn with_uncommitted_pool_limits(
        mut self,
        max_uncommitted_accounts: usize,
        max_uncommitted_blocks_total: usize,
        uncommitted_user_block_ttl: u64,
    ) -> Self {
        self.max_uncommitted_accounts = max_uncommitted_accounts;
        self.max_uncommitted_blocks_total = max_uncommitted_blocks_total;
        self.uncommitted_user_block_ttl = uncommitted_user_block_ttl;
        self
    }

    /// Overrides `receiver_mismatch_enforcement_height`.
    pub fn with_receiver_mismatch_enforcement_height(mut self, height: u64) -> Self {
        self.receiver_mismatch_enforcement_height = height;
        self
    }

    /// Overrides `contract_receive_rules_enforcement_height`.
    pub fn with_contract_receive_rules_enforcement_height(mut self, height: u64) -> Self {
        self.contract_receive_rules_enforcement_height = height;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::MockClock;
    use crate::types::QSR_TOKEN_STANDARD;

    /// go-zenon-v1 `canonicalPlasmaProfile`. The values of each profile are checked against Go
    /// output in `zenon-genesis/tests/go_v1_parity.rs`.
    #[test]
    fn plasma_profile_names_ignore_case_and_white_space() {
        for (name, want) in [
            ("", Some(PlasmaProfile::Default)),
            (" \t\u{a0}", Some(PlasmaProfile::Default)),
            ("default", Some(PlasmaProfile::Default)),
            ("FLAT", Some(PlasmaProfile::Flat)),
            ("\n Stress ", Some(PlasmaProfile::Stress)),
            // Go lower-cases U+0130 to a plain `i`.
            ("H\u{130}gh", Some(PlasmaProfile::High)),
            ("hi gh", None),
            ("flat\0", None),
            ("bogus", None),
        ] {
            assert_eq!(PlasmaProfile::from_name(name), want, "{name:?}");
        }
        let params = ProtocolParams::default().with_plasma_profile(PlasmaProfile::High);
        assert_eq!(params.plasma_profile, PlasmaProfile::High);
        let params = params.with_plasma_profile(PlasmaProfile::Default);
        assert_eq!(params.plasma_profile, PlasmaProfile::Default);
        assert_eq!(params.default_fused_plasma_target, 1_050_000);
    }

    #[test]
    fn default_alphanet_values_match_go() {
        let p = ProtocolParams::default();
        assert_eq!(p.implemented_sporks.len(), 8);
        assert!(p.is_spork_implemented(&DYNAMIC_PLASMA_SPORK.spork_id));
        assert!(p.spork_address.is_none());
        assert_eq!(p.community_spork_address, COMMUNITY_SPORK_ADDRESS);
        assert_eq!(
            p.community_spork_address.to_string(),
            "z1qqvwzz2xq7q5gwk6uhcddgrpxlfcyzc8rsu82s"
        );
        assert_eq!(p.community_spork_address_start_height, 10_109_240);
        assert_eq!(p.community_spork_address_end_height, 13_243_712);
        assert_eq!(p.community_spork_address_renewal_start_height, 14_567_887);
        assert_eq!(p.community_spork_address_renewal_end_height, 19_791_986);
        assert_eq!(p.spork_min_height_delay, 6);

        assert_eq!(p.momentums_per_epoch, 8_640);
        assert_eq!(p.update_min_num_momentums, 300);
        assert_eq!(p.reward_time_limit, 3_600);
        assert_eq!(p.pillar_epoch_lock_time, 83 * 86_400);
        assert_eq!(p.pillar_epoch_revoke_time, 7 * 86_400);
        assert_eq!(p.sentinel_lock_time_window, 27 * 86_400);
        assert_eq!(p.sentinel_revoke_time_window, 3 * 86_400);
        assert_eq!(p.stake_time_unit_sec, 30 * 86_400);
        assert_eq!(p.stake_time_min_sec, 30 * 86_400);
        assert_eq!(p.stake_time_max_sec, 360 * 86_400);
        assert_eq!(p.fuse_expiration, 3_600);

        assert_eq!(
            p.initial_bridge_administrator.to_string(),
            "z1qr9vtwsfr2n0nsxl2nfh6l5esqjh2wfj85cfq9"
        );
        assert_eq!(p.min_guardians, 5);
        assert_eq!(p.max_guardians, 30);
        assert_eq!(p.min_administrator_delay, 17_280);
        assert_eq!(p.min_soft_delay, 8_640);
        assert_eq!(p.min_unhalt_duration_in_momentums, 2_160);

        assert_eq!(p.consensus_config.block_time, 10);
        assert_eq!(p.consensus_config.node_count, 30);
        assert_eq!(p.consensus_config.rand_count, 15);
        assert_eq!(p.consensus_config.counting_zts, ZNN_TOKEN_STANDARD);
        assert_eq!(p.consensus_config.tick_duration_sec(), 300);
        assert_eq!(p.consensus_config.node_count_in_consensus(), 30);
        assert_eq!(p.consensus_config.top_count(), 15);
        assert_eq!(p.epoch_duration, Duration::from_secs(86_400));

        assert_eq!(p.default_max_base_plasma_in_momentum, 4_200_000);
        assert_eq!(p.default_fused_plasma_target, 1_050_000);
        assert_eq!(p.default_pow_plasma_target, 1_050_000);
        assert_eq!(p.default_max_price_change_percent, 10);
        assert_eq!(p.default_price_change_denominator, 20);
        assert_eq!(p.max_account_blocks_in_momentum, 100);
        assert_eq!(p.max_uncommitted_blocks_per_account, 500);
        assert_eq!(p.max_uncommitted_accounts, 16_384);
        assert_eq!(p.max_uncommitted_blocks_total, 65_536);
        assert_eq!(p.uncommitted_user_block_ttl, 360);
        assert_eq!(p.receiver_mismatch_enforcement_height, 10_109_240);
        assert_eq!(p.contract_receive_rules_enforcement_height, 14_567_887);
        assert!(!p.are_contract_receive_rules_enforced(14_567_886));
        assert!(p.are_contract_receive_rules_enforced(14_567_887));
    }

    #[test]
    fn builder_overrides_stay_isolated_per_instance() {
        let custom_id = Hash::new(b"custom-dp");
        let custom_addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let p = ProtocolParams::alphanet()
            .with_clock(Arc::new(MockClock::from_unix(100)))
            .with_spork_override(SporkKind::DynamicPlasma, custom_id)
            .with_community_spork_address(custom_addr)
            .with_community_spork_window(10, 20)
            .with_community_spork_renewal_window(30, 40)
            .with_momentums_per_epoch(12)
            .with_update_min_num_momentums(2)
            .with_reward_time_limit(5)
            .with_pillar_lock_windows(60, 15)
            .with_sentinel_lock_windows(45, 10)
            .with_stake_durations(10, 10, 120)
            .with_fuse_expiration(4)
            .with_initial_bridge_administrator(custom_addr)
            .with_guardian_bounds(2, 6)
            .with_bridge_delays(8, 4, 2)
            .with_consensus_config(ConsensusConfig {
                block_time: 2,
                node_count: 6,
                rand_count: 2,
                counting_zts: QSR_TOKEN_STANDARD,
            })
            .with_epoch_duration(Duration::from_secs(600))
            .with_dynamic_plasma_defaults(210_000, 52_500, 52_500)
            .with_momentum_block_limits(10, 25)
            .with_uncommitted_pool_limits(7, 70, 700)
            .with_receiver_mismatch_enforcement_height(0)
            .with_contract_receive_rules_enforcement_height(25)
            .with_embedded_w_update(Vec::new());

        assert_eq!(p.clock.now_unix(), 100);
        assert_eq!(p.spork_ids.dynamic_plasma.spork_id, custom_id);
        assert!(p.is_spork_implemented(&custom_id));
        assert_eq!(p.community_spork_address, custom_addr);
        assert_eq!(p.community_spork_address_start_height, 10);
        assert_eq!(p.community_spork_address_end_height, 20);
        assert_eq!(p.community_spork_address_renewal_start_height, 30);
        assert_eq!(p.community_spork_address_renewal_end_height, 40);
        assert_eq!(p.momentums_per_epoch, 12);
        assert_eq!(p.update_min_num_momentums, 2);
        assert_eq!(p.reward_time_limit, 5);
        assert_eq!(p.pillar_epoch_lock_time, 60);
        assert_eq!(p.pillar_epoch_revoke_time, 15);
        assert_eq!(p.sentinel_lock_time_window, 45);
        assert_eq!(p.sentinel_revoke_time_window, 10);
        assert_eq!(p.stake_time_unit_sec, 10);
        assert_eq!(p.stake_time_min_sec, 10);
        assert_eq!(p.stake_time_max_sec, 120);
        assert_eq!(p.fuse_expiration, 4);
        assert_eq!(p.initial_bridge_administrator, custom_addr);
        assert_eq!(p.min_guardians, 2);
        assert_eq!(p.max_guardians, 6);
        assert_eq!(p.min_administrator_delay, 8);
        assert_eq!(p.min_soft_delay, 4);
        assert_eq!(p.min_unhalt_duration_in_momentums, 2);
        assert_eq!(p.consensus_config.tick_duration_sec(), 12);
        assert_eq!(p.consensus_config.top_count(), 4);
        assert_eq!(p.epoch_duration, Duration::from_secs(600));
        assert_eq!(p.default_max_base_plasma_in_momentum, 210_000);
        assert_eq!(p.default_fused_plasma_target, 52_500);
        assert_eq!(p.default_pow_plasma_target, 52_500);
        assert_eq!(p.max_account_blocks_in_momentum, 10);
        assert_eq!(p.max_uncommitted_blocks_per_account, 25);
        assert_eq!(p.max_uncommitted_accounts, 7);
        assert_eq!(p.max_uncommitted_blocks_total, 70);
        assert_eq!(p.uncommitted_user_block_ttl, 700);
        assert_eq!(p.receiver_mismatch_enforcement_height, 0);
        assert!(!p.are_contract_receive_rules_enforced(24));
        assert!(p.are_contract_receive_rules_enforced(25));
        assert!(p.embedded_w_update.is_empty());

        // Production defaults remain untouched.
        let prod = ProtocolParams::alphanet();
        assert_eq!(prod.momentums_per_epoch, 8_640);
        assert_eq!(prod.embedded_w_update, EMBEDDED_W_UPDATE.to_vec());
    }
}
