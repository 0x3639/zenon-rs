//! Core VM execution context traits (`AccountVmContext`, `MomentumVmContext`).
//!
//! 1:1 port of Go `vm/vm_context/interfaces.go` and `vm/vm_context/momentum_context.go`.

use std::sync::Arc;

use num_bigint::BigInt;
use zenon_chain::store::{Account, Cache, Momentum};
use zenon_chain::ChainError;
use zenon_common::errors::deal_with_err;
use zenon_common::params::ProtocolParams;
use zenon_common::types::ZenonTokenStandard;
use zenon_consensus::PillarReader;
use zenon_nom::Momentum as NomMomentum;

/// Environment an account block executes in (`vm_context.AccountVmContext`).
///
/// Combines the writable [`Account`] store at the block's predecessor, a read-only [`Momentum`]
/// store fixed at the block's acknowledged momentum, the [`Cache`] store at that momentum, the
/// consensus [`PillarReader`] fixed there, and per-instance [`ProtocolParams`].
///
/// Not every context carries all optional stores: user-block contexts omit the momentum store and
/// pillar reader, `CanonicalBasePlasma` carries only the cache store, and genesis contexts carry
/// only an empty in-memory account store.
pub trait AccountVmContext: PillarReader + Account + Send + Sync {
    /// Per-instance protocol parameters (spork IDs, spork addresses, durations, enforcement heights).
    fn params(&self) -> &Arc<ProtocolParams>;

    /// Chain cache store anchored at the block's acknowledged momentum (`CacheStore`).
    fn cache_store(&self) -> Option<Arc<dyn Cache>>;

    /// Read-only momentum store anchored at the block's acknowledged momentum (`MomentumStore`).
    fn momentum_store(&self) -> Option<Arc<dyn Momentum>>;

    // ====== State ======

    /// Returns the frontier of the context's momentum store — the acknowledged momentum, not the
    /// chain's live frontier (`GetFrontierMomentum`).
    fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError>;

    /// Returns the genesis momentum from the context's momentum store (`GetGenesisMomentum`).
    fn get_genesis_momentum(&self) -> NomMomentum;

    // ====== Lifecycle ======

    /// Opens a copy-on-write snapshot window on the account store (`Save`).
    fn save(&mut self);

    /// Discards writes made since [`Self::save`]. Must be a no-op if [`Self::save`] was not
    /// called (`Reset`).
    fn reset(&mut self);

    /// Folds writes made since [`Self::save`] back into the saved account store (`Done`).
    /// Must be a no-op if [`Self::save`] was not called.
    fn done(&mut self);

    // ====== Balance ======

    /// Credits `amount` of `ts` to this account's balance (`AddBalance`).
    fn add_balance(&self, ts: &ZenonTokenStandard, amount: &BigInt);

    /// Debits `amount` of `ts` from this account's balance (`SubBalance`).
    ///
    /// # Panics
    /// Panics with `"negative balance after sub"` if the current balance is smaller than `amount`.
    fn sub_balance(&self, ts: &ZenonTokenStandard, amount: &BigInt);

    // ====== Spork ======

    fn is_accelerator_spork_enforced(&self) -> bool;
    fn is_htlc_spork_enforced(&self) -> bool;
    fn is_bridge_and_liquidity_spork_enforced(&self) -> bool;
    fn is_dynamic_plasma_spork_enforced(&self) -> bool;
    fn is_ptlc_spork_enforced(&self) -> bool;

    /// Reports whether `EmbeddedRefundSpork` is active at this context's momentum.
    fn is_embedded_refund_spork_enforced(&self) -> bool {
        let cache = self
            .cache_store()
            .expect("account vm context has no cache store");
        deal_with_err(cache.is_spork_active(&self.params().spork_ids.embedded_refund))
    }

    /// Reports whether `EpochRewardTermsSpork` is active at this context's momentum.
    fn is_epoch_reward_terms_spork_enforced(&self) -> bool {
        let cache = self
            .cache_store()
            .expect("account vm context has no cache store");
        deal_with_err(cache.is_spork_active(&self.params().spork_ids.epoch_reward_terms))
    }
}

/// Environment a momentum executes in (`vm_context.MomentumVMContext`): the writable
/// [`Momentum`] store the momentum's account-block patches are folded into, plus
/// per-instance [`ProtocolParams`].
pub trait MomentumVmContext: Momentum + Send + Sync {
    /// Per-instance protocol parameters.
    fn params(&self) -> &Arc<ProtocolParams>;
}
