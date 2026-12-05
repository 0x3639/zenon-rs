//! All 12 embedded contract JSON-RPC namespaces (`rpc/api/embedded/`).

pub mod accelerator;
pub mod bridge;
pub mod consensus_cache;
pub mod htlc;
pub mod liquidity;
pub mod pillar;
pub mod plasma;
pub mod ptlc;
pub mod sentinel;
pub mod shared;
pub mod spork;
pub mod stake;
pub mod swap;
pub mod token;

#[cfg(test)]
mod tests;

pub use accelerator::{AcceleratorApi, Phase, Project, ProjectList, ProjectMarshal};
pub use bridge::{
    countdown_from, select_unsigned_wrap_requests, BridgeApi, NetworkInfoList, TimeChallengesList,
    UnwrapTokenRequest, UnwrapTokenRequestList, WrapTokenRequest, WrapTokenRequestList,
};
pub use consensus_cache::{
    new_consensus_cache, ConsensusCache, ConsensusCacheImpl, ConsensusCacheSnapshot,
};
pub use htlc::HtlcApi;
pub use liquidity::{LiquidityApi, LiquidityStakeList, LiquidityStakeListMarshal};
pub use pillar::{
    GetDelegatedPillarResponse, GetDelegatedPillarResponseMarshal, PillarApi,
    PillarEpochHistoryList, PillarInfo, PillarInfoList, PillarInfoMarshal, PillarStats,
    PILLAR_ACTIVE, PILLAR_INACTIVE,
};
pub use plasma::{
    FusionEntry, FusionEntryList, FusionEntryListMarshal, FusionEntryMarshal, GetRequiredParam,
    GetRequiredResult, PlasmaApi, PlasmaInfo, PlasmaInfoMarshal,
};
pub use ptlc::PtlcApi;
pub use sentinel::{SentinelApi, SentinelInfo, SentinelInfoList};
pub use shared::{
    check_pillar_name, get_deposited_qsr, get_frontier_reward_by_page, get_uncollected_reward,
    RewardHistoryEntry, RewardHistoryEntryMarshal, RewardHistoryList,
};
pub use spork::{SporkApi, SporkList};
pub use stake::{StakeApi, StakeEntry, StakeEntryMarshal, StakeList, StakeListMarshal};
pub use swap::{
    SwapApi, SwapAssetEntry, SwapAssetEntryMarshal, SwapAssetEntrySimple,
    SwapAssetEntrySimpleMarshal, SwapLegacyPillarEntry,
};
pub use token::{TokenApi, TokenList};
