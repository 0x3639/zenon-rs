//! Implemented protocol upgrade (spork) definitions and default registry.
//!
//! 1:1 port of Go `common/types/spork.go`.

use std::collections::HashSet;

use super::hash::Hash;

/// Identifies a protocol upgrade supported by this build (`types.ImplementedSpork`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImplementedSpork {
    pub spork_id: Hash,
}

impl ImplementedSpork {
    /// Builds an `ImplementedSpork` from its 64-char hex spork ID, panicking on invalid input.
    pub fn new(spork_id_hex: &str) -> Self {
        Self {
            spork_id: Hash::from_hex_panic(spork_id_hex),
        }
    }

    /// Const constructor from a 64-char hex string.
    pub const fn from_hex_const(spork_id_hex: &str) -> Self {
        Self {
            spork_id: Hash::from_hex_const(spork_id_hex),
        }
    }
}

/// Enables Accelerator-Z project/voting methods and Liquidity `Fund`/`BurnZnn`.
pub const ACCELERATOR_SPORK: ImplementedSpork = ImplementedSpork::from_hex_const(
    "6d2b1e6cb4025f2f45533f0fe22e9b7ce2014d91cc960471045fa64eee5a6ba3",
);

/// Activates the HTLC embedded contract.
pub const HTLC_SPORK: ImplementedSpork = ImplementedSpork::from_hex_const(
    "ceb7e3808ef17ea910adda2f3ab547be4cdfb54de8400ce3683258d06be1354b",
);

/// Activates the PTLC embedded contract.
pub const PTLC_SPORK: ImplementedSpork = ImplementedSpork::from_hex_const(
    "e59f1e97f1096a18c2bc8421345b2633b11b839adb153e96dc65034c95f83f8d",
);

/// Activates the Bridge embedded contract and Liquidity admin/staking methods.
pub const BRIDGE_AND_LIQUIDITY_SPORK: ImplementedSpork = ImplementedSpork::from_hex_const(
    "ddd43466769461c5b5d109c639da0f50a7eeb96ad6e7274b1928a35c431d7b1b",
);

/// Placeholder hash gating atomic switch from devp2p/RLPx to libp2p.
pub const LIBP2P_SPORK: ImplementedSpork = ImplementedSpork::from_hex_const(
    "0000000000000000000000000000000000000000000000000000000000000001",
);

/// Placeholder hash gating dynamic plasma pricing, v2 momentums, and PR #339/#346/#347 rules.
pub const DYNAMIC_PLASMA_SPORK: ImplementedSpork = ImplementedSpork::from_hex_const(
    "0000000000000000000000000000000000000000000000000000000000000002",
);

/// Placeholder hash gating failed contract-to-contract refund fix (issue #271).
pub const EMBEDDED_REFUND_SPORK: ImplementedSpork = ImplementedSpork::from_hex_const(
    "0000000000000000000000000000000000000000000000000000000000000004",
);

/// Placeholder hash gating per-epoch pillar reward-sharing terms (issue #228).
pub const EPOCH_REWARD_TERMS_SPORK: ImplementedSpork = ImplementedSpork::from_hex_const(
    "0000000000000000000000000000000000000000000000000000000000000007",
);

/// All 8 sporks implemented by this build.
pub const ALL_IMPLEMENTED_SPORKS: [ImplementedSpork; 8] = [
    ACCELERATOR_SPORK,
    HTLC_SPORK,
    PTLC_SPORK,
    BRIDGE_AND_LIQUIDITY_SPORK,
    LIBP2P_SPORK,
    DYNAMIC_PLASMA_SPORK,
    EMBEDDED_REFUND_SPORK,
    EPOCH_REWARD_TERMS_SPORK,
];

/// Returns the default set of implemented spork IDs matching Go's `types.ImplementedSporksMap`.
pub fn default_implemented_sporks_map() -> HashSet<Hash> {
    ALL_IMPLEMENTED_SPORKS.iter().map(|s| s.spork_id).collect()
}
