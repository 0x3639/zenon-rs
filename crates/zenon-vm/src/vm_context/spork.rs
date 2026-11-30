//! Spork-enforcement queries for [`AccountVmContextImpl`] (`vm/vm_context/spork.go`).
//!
//! Reads spork IDs exclusively from `self.params.spork_ids` (zero global statics).

use zenon_common::errors::deal_with_err;

use super::account_context::AccountVmContextImpl;

impl AccountVmContextImpl {
    pub(super) fn spork_is_accelerator_enforced(&self) -> bool {
        deal_with_err(
            self.cache_store_ref()
                .is_spork_active(&self.params.spork_ids.accelerator),
        )
    }

    pub(super) fn spork_is_htlc_enforced(&self) -> bool {
        deal_with_err(
            self.cache_store_ref()
                .is_spork_active(&self.params.spork_ids.htlc),
        )
    }

    pub(super) fn spork_is_bridge_and_liquidity_enforced(&self) -> bool {
        deal_with_err(
            self.cache_store_ref()
                .is_spork_active(&self.params.spork_ids.bridge_and_liquidity),
        )
    }

    pub(super) fn spork_is_dynamic_plasma_enforced(&self) -> bool {
        deal_with_err(
            self.cache_store_ref()
                .is_spork_active(&self.params.spork_ids.dynamic_plasma),
        )
    }

    pub(super) fn spork_is_ptlc_enforced(&self) -> bool {
        deal_with_err(
            self.cache_store_ref()
                .is_spork_active(&self.params.spork_ids.ptlc),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;

    use num_bigint::BigInt;
    use zenon_chain::store::Cache;
    use zenon_chain::ChainError;
    use zenon_common::db::Patch;
    use zenon_common::params::{ProtocolParams, SporkKind};
    use zenon_common::types::{Address, Hash, HashHeight, ImplementedSpork};
    use zenon_nom::DetailedMomentum;

    use crate::vm_context::{new_account_context_with_params, AccountVmContext};

    struct SetSporkCache {
        active: HashSet<Hash>,
    }

    impl Cache for SetSporkCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_chain_plasma(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn is_spork_active(&self, implemented: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(self.active.contains(&implemented.spork_id))
        }
        fn apply_momentum(&self, _: &DetailedMomentum, _: &Patch) -> Result<(), ChainError> {
            Ok(())
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
    }

    #[test]
    fn spork_queries_use_per_instance_protocol_params() {
        let custom_dp = Hash::new(b"custom-dp-id");
        let custom_refund = Hash::new(b"custom-refund-id");
        let params = Arc::new(
            ProtocolParams::alphanet()
                .with_spork_override(SporkKind::DynamicPlasma, custom_dp)
                .with_spork_override(SporkKind::EmbeddedRefund, custom_refund),
        );
        let mut active = HashSet::new();
        active.insert(custom_dp);
        active.insert(custom_refund);

        let ctx = new_account_context_with_params(
            None,
            None,
            Some(Arc::new(SetSporkCache { active })),
            None,
            params,
        );
        assert!(ctx.is_dynamic_plasma_spork_enforced());
        assert!(ctx.is_embedded_refund_spork_enforced());
        assert!(!ctx.is_accelerator_spork_enforced());
        assert!(!ctx.is_htlc_spork_enforced());
        assert!(!ctx.is_bridge_and_liquidity_spork_enforced());
        assert!(!ctx.is_ptlc_spork_enforced());
        assert!(!ctx.is_epoch_reward_terms_spork_enforced());
    }
}
