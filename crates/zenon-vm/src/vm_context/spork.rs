//! Fallible spork-enforcement queries for [`UserVmCtx`], [`EmbeddedVmCtx`], and [`PlasmaVmCtx`]
//! (`vm/vm_context/spork.go`).
//!
//! Reads spork IDs exclusively from `self.params.spork_ids` (zero global statics, zero
//! `deal_with_err`).

use std::sync::Arc;

use zenon_common::params::ProtocolParams;

use crate::error::{ExecError, ExecResult};

use super::account_context::{EmbeddedVmCtx, PlasmaVmCtx, UserVmCtx};
use super::interfaces::SporkQuery;

macro_rules! impl_cache_spork_query {
    ($($ty:ident),+ $(,)?) => {
        $(
            impl $ty<'_> {
                #[inline]
                pub fn is_accelerator_spork_enforced(&self) -> ExecResult<bool> {
                    self.cache_store
                        .is_spork_active(&self.params.spork_ids.accelerator)
                        .map_err(ExecError::from_dwe_chain)
                }

                #[inline]
                pub fn is_htlc_spork_enforced(&self) -> ExecResult<bool> {
                    self.cache_store
                        .is_spork_active(&self.params.spork_ids.htlc)
                        .map_err(ExecError::from_dwe_chain)
                }

                #[inline]
                pub fn is_bridge_and_liquidity_spork_enforced(&self) -> ExecResult<bool> {
                    self.cache_store
                        .is_spork_active(&self.params.spork_ids.bridge_and_liquidity)
                        .map_err(ExecError::from_dwe_chain)
                }

                #[inline]
                pub fn is_dynamic_plasma_spork_enforced(&self) -> ExecResult<bool> {
                    self.cache_store
                        .is_spork_active(&self.params.spork_ids.dynamic_plasma)
                        .map_err(ExecError::from_dwe_chain)
                }

                #[inline]
                pub fn is_ptlc_spork_enforced(&self) -> ExecResult<bool> {
                    self.cache_store
                        .is_spork_active(&self.params.spork_ids.ptlc)
                        .map_err(ExecError::from_dwe_chain)
                }

                #[inline]
                pub fn is_embedded_refund_spork_enforced(&self) -> ExecResult<bool> {
                    self.cache_store
                        .is_spork_active(&self.params.spork_ids.embedded_refund)
                        .map_err(ExecError::from_dwe_chain)
                }

                #[inline]
                pub fn is_epoch_reward_terms_spork_enforced(&self) -> ExecResult<bool> {
                    self.cache_store
                        .is_spork_active(&self.params.spork_ids.epoch_reward_terms)
                        .map_err(ExecError::from_dwe_chain)
                }
            }

            impl SporkQuery for $ty<'_> {
                #[inline]
                fn params(&self) -> &Arc<ProtocolParams> {
                    &self.params
                }

                #[inline]
                fn is_accelerator_spork_enforced(&self) -> ExecResult<bool> {
                    $ty::is_accelerator_spork_enforced(self)
                }

                #[inline]
                fn is_htlc_spork_enforced(&self) -> ExecResult<bool> {
                    $ty::is_htlc_spork_enforced(self)
                }

                #[inline]
                fn is_bridge_and_liquidity_spork_enforced(&self) -> ExecResult<bool> {
                    $ty::is_bridge_and_liquidity_spork_enforced(self)
                }

                #[inline]
                fn is_dynamic_plasma_spork_enforced(&self) -> ExecResult<bool> {
                    $ty::is_dynamic_plasma_spork_enforced(self)
                }

                #[inline]
                fn is_ptlc_spork_enforced(&self) -> ExecResult<bool> {
                    $ty::is_ptlc_spork_enforced(self)
                }

                #[inline]
                fn is_embedded_refund_spork_enforced(&self) -> ExecResult<bool> {
                    $ty::is_embedded_refund_spork_enforced(self)
                }

                #[inline]
                fn is_epoch_reward_terms_spork_enforced(&self) -> ExecResult<bool> {
                    $ty::is_epoch_reward_terms_spork_enforced(self)
                }
            }
        )+
    };
}

impl_cache_spork_query!(UserVmCtx, EmbeddedVmCtx);

impl PlasmaVmCtx<'_> {
    #[inline]
    pub fn is_accelerator_spork_enforced(&self) -> ExecResult<bool> {
        self.sporks
            .is_spork_active(&self.params.spork_ids.accelerator)
    }

    #[inline]
    pub fn is_htlc_spork_enforced(&self) -> ExecResult<bool> {
        self.sporks.is_spork_active(&self.params.spork_ids.htlc)
    }

    #[inline]
    pub fn is_bridge_and_liquidity_spork_enforced(&self) -> ExecResult<bool> {
        self.sporks
            .is_spork_active(&self.params.spork_ids.bridge_and_liquidity)
    }

    #[inline]
    pub fn is_dynamic_plasma_spork_enforced(&self) -> ExecResult<bool> {
        self.sporks
            .is_spork_active(&self.params.spork_ids.dynamic_plasma)
    }

    #[inline]
    pub fn is_ptlc_spork_enforced(&self) -> ExecResult<bool> {
        self.sporks.is_spork_active(&self.params.spork_ids.ptlc)
    }

    #[inline]
    pub fn is_embedded_refund_spork_enforced(&self) -> ExecResult<bool> {
        self.sporks
            .is_spork_active(&self.params.spork_ids.embedded_refund)
    }

    #[inline]
    pub fn is_epoch_reward_terms_spork_enforced(&self) -> ExecResult<bool> {
        self.sporks
            .is_spork_active(&self.params.spork_ids.epoch_reward_terms)
    }
}

impl SporkQuery for PlasmaVmCtx<'_> {
    #[inline]
    fn params(&self) -> &Arc<ProtocolParams> {
        &self.params
    }

    #[inline]
    fn is_accelerator_spork_enforced(&self) -> ExecResult<bool> {
        PlasmaVmCtx::is_accelerator_spork_enforced(self)
    }

    #[inline]
    fn is_htlc_spork_enforced(&self) -> ExecResult<bool> {
        PlasmaVmCtx::is_htlc_spork_enforced(self)
    }

    #[inline]
    fn is_bridge_and_liquidity_spork_enforced(&self) -> ExecResult<bool> {
        PlasmaVmCtx::is_bridge_and_liquidity_spork_enforced(self)
    }

    #[inline]
    fn is_dynamic_plasma_spork_enforced(&self) -> ExecResult<bool> {
        PlasmaVmCtx::is_dynamic_plasma_spork_enforced(self)
    }

    #[inline]
    fn is_ptlc_spork_enforced(&self) -> ExecResult<bool> {
        PlasmaVmCtx::is_ptlc_spork_enforced(self)
    }

    #[inline]
    fn is_embedded_refund_spork_enforced(&self) -> ExecResult<bool> {
        PlasmaVmCtx::is_embedded_refund_spork_enforced(self)
    }

    #[inline]
    fn is_epoch_reward_terms_spork_enforced(&self) -> ExecResult<bool> {
        PlasmaVmCtx::is_epoch_reward_terms_spork_enforced(self)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;

    use zenon_chain::store::CacheReader;
    use zenon_chain::ChainError;
    use zenon_common::math::U256;
    use zenon_common::params::{ProtocolParams, SporkKind};
    use zenon_common::storage::KvError;
    use zenon_common::types::{Address, Hash, HashHeight, ImplementedSpork};

    use crate::vm_context::PlasmaVmCtx;

    struct SetSporkCache {
        active: HashSet<Hash>,
    }

    impl CacheReader for SetSporkCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }

        fn get_stake_beneficial_amount(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }

        fn get_chain_plasma(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }

        fn is_spork_active(&self, implemented: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(self.active.contains(&implemented.spork_id))
        }
    }

    struct CorruptSporkCache;

    impl CacheReader for CorruptSporkCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }

        fn get_stake_beneficial_amount(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }

        fn get_chain_plasma(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }

        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Err(ChainError::Kv(KvError::Corrupt("bad page".into())))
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

        let ctx = PlasmaVmCtx::new(Arc::new(SetSporkCache { active }), Arc::clone(&params));
        assert!(ctx.is_dynamic_plasma_spork_enforced().unwrap());
        assert!(ctx.is_embedded_refund_spork_enforced().unwrap());
        assert!(!ctx.is_accelerator_spork_enforced().unwrap());
        assert!(!ctx.is_htlc_spork_enforced().unwrap());
        assert!(!ctx.is_bridge_and_liquidity_spork_enforced().unwrap());
        assert!(!ctx.is_ptlc_spork_enforced().unwrap());
        assert!(!ctx.is_epoch_reward_terms_spork_enforced().unwrap());

        let corrupt_ctx = PlasmaVmCtx::new(Arc::new(CorruptSporkCache), params);
        assert!(corrupt_ctx
            .is_dynamic_plasma_spork_enforced()
            .unwrap_err()
            .is_fatal_store());
    }
}
