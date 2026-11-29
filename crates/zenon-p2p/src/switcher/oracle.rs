//! Minimal chain spork oracle trait consumed by [`super::SwitcherServer`]
//! (`p2p/switcher/oracle.go`).

/// Minimal chain dependency the switcher carries (`switcher.SporkOracle`).
///
/// The node layer constructs a concrete adapter querying the frontier momentum
/// store's `is_spork_active` for `Libp2pSpork`. Keeping this narrow trait inside
/// `zenon-p2p` avoids any dependency on higher-layer ledger/chain crates and lets
/// unit tests inject deterministic fake oracles.
pub trait SporkOracle: Send + Sync {
    /// Reports whether the libp2p activation spork is active on the caller's
    /// local chain (`EnforcementHeight <= frontier momentum height`).
    ///
    /// Implementations should be cheap since the switcher polls on a 1-second
    /// ticker by default.
    fn is_libp2p_active(&self) -> bool;
}
