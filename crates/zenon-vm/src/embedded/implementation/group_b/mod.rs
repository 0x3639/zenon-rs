//! Wave 4B Group B embedded contract implementations:
//! - [`plasma`] (`Fuse`, `CancelFuse`, `SetVariables`)
//! - [`pillars`] (`Register`, `RegisterLegacy`, `Revoke`, `UpdatePillar`, `Delegate`, `Undelegate`, `Update`)
//! - [`sentinel`] (`Register`, `Revoke`, `Update`)
//! - [`stake`] (`Stake`, `Cancel`, `Update`)
//! - [`htlc`] (`Create`, `Reclaim`, `Unlock`, `DenyProxyUnlock`, `AllowProxyUnlock`)
//! - [`ptlc`] (`Create`, `Reclaim`, `Unlock`, `ProxyUnlock`, `CreateWithReclaimLock`, `ReclaimWithSignature`)
//!
//! Spork-gated contract dispatch in [`contracts_for_sporks`] matches Go `vm/embedded/embedded.go`
//! 1:1.

pub mod htlc;
pub mod pillars;
pub mod plasma;
pub mod ptlc;
pub mod sentinel;
pub mod stake;

use std::sync::Arc;

use zenon_abi::constants::ALPHANET_PLASMA_TABLE;
use zenon_abi::definition::{
    ABI_HTLC, ABI_PILLARS, ABI_PLASMA, ABI_PTLC, ABI_SENTINEL, ABI_STAKE,
    ALLOW_HTLC_PROXY_UNLOCK_METHOD_NAME, CANCEL_FUSE_METHOD_NAME, CANCEL_STAKE_METHOD_NAME,
    COLLECT_REWARD_METHOD_NAME, CREATE_HTLC_METHOD_NAME, CREATE_PTLC_METHOD_NAME,
    CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME, DELEGATE_METHOD_NAME,
    DENY_HTLC_PROXY_UNLOCK_METHOD_NAME, DEPOSIT_QSR_METHOD_NAME, FUSE_METHOD_NAME,
    LEGACY_REGISTER_METHOD_NAME, PROXY_UNLOCK_PTLC_METHOD_NAME, RECLAIM_HTLC_METHOD_NAME,
    RECLAIM_PTLC_METHOD_NAME, RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME, REGISTER_METHOD_NAME,
    REGISTER_SENTINEL_METHOD_NAME, REVOKE_METHOD_NAME, REVOKE_SENTINEL_METHOD_NAME,
    SET_VARIABLES_METHOD_NAME, STAKE_METHOD_NAME, UNDELEGATE_METHOD_NAME, UNLOCK_HTLC_METHOD_NAME,
    UNLOCK_PTLC_METHOD_NAME, UPDATE_METHOD_NAME, UPDATE_PILLAR_METHOD_NAME,
    WITHDRAW_QSR_METHOD_NAME,
};
use zenon_common::types::{
    Address, HTLC_CONTRACT, PILLAR_CONTRACT, PLASMA_CONTRACT, PTLC_CONTRACT, SENTINEL_CONTRACT,
    STAKE_CONTRACT,
};

use crate::embedded::implementation::common::{
    CollectRewardMethod, DepositQsrMethod, WithdrawQsrMethod,
};
use crate::embedded::{EmbeddedMethod, SimpleContract, SporkFlags};

pub use htlc::{
    AllowHtlcProxyUnlockMethod, CreateHtlcMethod, DenyHtlcProxyUnlockMethod, ReclaimHtlcMethod,
    UnlockHtlcMethod,
};
pub use pillars::{
    DelegateMethod, LegacyRegisterMethod, RegisterMethod, RevokeMethod, UndelegateMethod,
    UpdateEmbeddedPillarMethod, UpdatePillarMethod,
};
pub use plasma::{CancelFuseMethod, FuseMethod, SetVariablesMethod};
pub use ptlc::{
    CreatePtlcMethod, CreateWithReclaimLockPtlcMethod, ProxyUnlockPtlcMethod, ReclaimPtlcMethod,
    ReclaimWithSignaturePtlcMethod, UnlockPtlcMethod,
};
pub use sentinel::{RegisterSentinelMethod, RevokeSentinelMethod, UpdateEmbeddedSentinelMethod};
pub use stake::{
    get_weighted_stake_amount, CancelStakeMethod, StakeMethod, UpdateEmbeddedStakeMethod,
};

/// Returns the origin (pre-spork) contracts owned by Group B.
pub fn contracts() -> Vec<(Address, SimpleContract)> {
    contracts_for_sporks(SporkFlags::default())
}

/// Returns the Group B contracts active under `sporks` (already normalized by the spork
/// implication ladder in [`crate::embedded::spork_variant_key`]).
///
/// Exact 1:1 port of the Plasma, Pillar, Sentinel, Stake, HTLC, and PTLC portions of Go
/// `vm/embedded/embedded.go`:
/// - Origin: `PLASMA_CONTRACT` (`Fuse`, `CancelFuse`), `PILLAR_CONTRACT`, `SENTINEL_CONTRACT`,
///   `STAKE_CONTRACT` (with `CollectReward` priced at `embedded_simple + embedded_w_withdraw`).
/// - `AcceleratorSpork`: lowers `CollectReward` plasma to `embedded_simple` on Pillar, Sentinel,
///   and Stake.
/// - `HtlcSpork`: registers `HTLC_CONTRACT`.
/// - `DynamicPlasmaSpork`: adds `SetVariables` to `PLASMA_CONTRACT`.
/// - `PtlcSpork`: registers `PTLC_CONTRACT`.
pub fn contracts_for_sporks(sporks: SporkFlags) -> Vec<(Address, SimpleContract)> {
    let sporks = sporks.normalize();

    let collect_reward_plasma = if sporks.has_accelerator() {
        ALPHANET_PLASMA_TABLE.embedded_simple
    } else {
        ALPHANET_PLASMA_TABLE.embedded_simple + ALPHANET_PLASMA_TABLE.embedded_w_withdraw
    };

    let mut plasma_entries: Vec<(&'static str, Arc<dyn EmbeddedMethod>)> = vec![
        (
            FUSE_METHOD_NAME,
            Arc::new(FuseMethod {
                method_name: FUSE_METHOD_NAME,
            }),
        ),
        (
            CANCEL_FUSE_METHOD_NAME,
            Arc::new(CancelFuseMethod {
                method_name: CANCEL_FUSE_METHOD_NAME,
            }),
        ),
    ];
    if sporks.has_dynamic_plasma() {
        plasma_entries.push((
            SET_VARIABLES_METHOD_NAME,
            Arc::new(SetVariablesMethod {
                method_name: SET_VARIABLES_METHOD_NAME,
            }),
        ));
    }

    let mut result = vec![
        (
            PLASMA_CONTRACT,
            SimpleContract::from_entries(&ABI_PLASMA, plasma_entries),
        ),
        (
            PILLAR_CONTRACT,
            SimpleContract::from_entries(
                &ABI_PILLARS,
                [
                    (
                        REGISTER_METHOD_NAME,
                        Arc::new(RegisterMethod {
                            method_name: REGISTER_METHOD_NAME,
                        }) as Arc<dyn EmbeddedMethod>,
                    ),
                    (
                        LEGACY_REGISTER_METHOD_NAME,
                        Arc::new(LegacyRegisterMethod {
                            method_name: LEGACY_REGISTER_METHOD_NAME,
                        }),
                    ),
                    (
                        REVOKE_METHOD_NAME,
                        Arc::new(RevokeMethod {
                            method_name: REVOKE_METHOD_NAME,
                        }),
                    ),
                    (
                        UPDATE_PILLAR_METHOD_NAME,
                        Arc::new(UpdatePillarMethod {
                            method_name: UPDATE_PILLAR_METHOD_NAME,
                        }),
                    ),
                    (
                        DELEGATE_METHOD_NAME,
                        Arc::new(DelegateMethod {
                            method_name: DELEGATE_METHOD_NAME,
                        }),
                    ),
                    (
                        UNDELEGATE_METHOD_NAME,
                        Arc::new(UndelegateMethod {
                            method_name: UNDELEGATE_METHOD_NAME,
                        }),
                    ),
                    (
                        UPDATE_METHOD_NAME,
                        Arc::new(UpdateEmbeddedPillarMethod {
                            method_name: UPDATE_METHOD_NAME,
                        }),
                    ),
                    (
                        DEPOSIT_QSR_METHOD_NAME,
                        Arc::new(DepositQsrMethod {
                            method_name: DEPOSIT_QSR_METHOD_NAME,
                        }),
                    ),
                    (
                        WITHDRAW_QSR_METHOD_NAME,
                        Arc::new(WithdrawQsrMethod {
                            method_name: WITHDRAW_QSR_METHOD_NAME,
                        }),
                    ),
                    (
                        COLLECT_REWARD_METHOD_NAME,
                        Arc::new(CollectRewardMethod {
                            method_name: COLLECT_REWARD_METHOD_NAME,
                            plasma: collect_reward_plasma,
                        }),
                    ),
                ],
            ),
        ),
        (
            SENTINEL_CONTRACT,
            SimpleContract::from_entries(
                &ABI_SENTINEL,
                [
                    (
                        REGISTER_SENTINEL_METHOD_NAME,
                        Arc::new(RegisterSentinelMethod {
                            method_name: REGISTER_SENTINEL_METHOD_NAME,
                        }) as Arc<dyn EmbeddedMethod>,
                    ),
                    (
                        REVOKE_SENTINEL_METHOD_NAME,
                        Arc::new(RevokeSentinelMethod {
                            method_name: REVOKE_SENTINEL_METHOD_NAME,
                        }),
                    ),
                    (
                        UPDATE_METHOD_NAME,
                        Arc::new(UpdateEmbeddedSentinelMethod {
                            method_name: UPDATE_METHOD_NAME,
                        }),
                    ),
                    (
                        DEPOSIT_QSR_METHOD_NAME,
                        Arc::new(DepositQsrMethod {
                            method_name: DEPOSIT_QSR_METHOD_NAME,
                        }),
                    ),
                    (
                        WITHDRAW_QSR_METHOD_NAME,
                        Arc::new(WithdrawQsrMethod {
                            method_name: WITHDRAW_QSR_METHOD_NAME,
                        }),
                    ),
                    (
                        COLLECT_REWARD_METHOD_NAME,
                        Arc::new(CollectRewardMethod {
                            method_name: COLLECT_REWARD_METHOD_NAME,
                            plasma: collect_reward_plasma,
                        }),
                    ),
                ],
            ),
        ),
        (
            STAKE_CONTRACT,
            SimpleContract::from_entries(
                &ABI_STAKE,
                [
                    (
                        STAKE_METHOD_NAME,
                        Arc::new(StakeMethod {
                            method_name: STAKE_METHOD_NAME,
                        }) as Arc<dyn EmbeddedMethod>,
                    ),
                    (
                        CANCEL_STAKE_METHOD_NAME,
                        Arc::new(CancelStakeMethod {
                            method_name: CANCEL_STAKE_METHOD_NAME,
                        }),
                    ),
                    (
                        UPDATE_METHOD_NAME,
                        Arc::new(UpdateEmbeddedStakeMethod {
                            method_name: UPDATE_METHOD_NAME,
                        }),
                    ),
                    (
                        COLLECT_REWARD_METHOD_NAME,
                        Arc::new(CollectRewardMethod {
                            method_name: COLLECT_REWARD_METHOD_NAME,
                            plasma: collect_reward_plasma,
                        }),
                    ),
                ],
            ),
        ),
    ];

    if sporks.has_htlc() {
        result.push((
            HTLC_CONTRACT,
            SimpleContract::from_entries(
                &ABI_HTLC,
                [
                    (
                        CREATE_HTLC_METHOD_NAME,
                        Arc::new(CreateHtlcMethod {
                            method_name: CREATE_HTLC_METHOD_NAME,
                        }) as Arc<dyn EmbeddedMethod>,
                    ),
                    (
                        RECLAIM_HTLC_METHOD_NAME,
                        Arc::new(ReclaimHtlcMethod {
                            method_name: RECLAIM_HTLC_METHOD_NAME,
                        }),
                    ),
                    (
                        UNLOCK_HTLC_METHOD_NAME,
                        Arc::new(UnlockHtlcMethod {
                            method_name: UNLOCK_HTLC_METHOD_NAME,
                        }),
                    ),
                    (
                        DENY_HTLC_PROXY_UNLOCK_METHOD_NAME,
                        Arc::new(DenyHtlcProxyUnlockMethod {
                            method_name: DENY_HTLC_PROXY_UNLOCK_METHOD_NAME,
                        }),
                    ),
                    (
                        ALLOW_HTLC_PROXY_UNLOCK_METHOD_NAME,
                        Arc::new(AllowHtlcProxyUnlockMethod {
                            method_name: ALLOW_HTLC_PROXY_UNLOCK_METHOD_NAME,
                        }),
                    ),
                ],
            ),
        ));
    }

    if sporks.has_ptlc() {
        result.push((
            PTLC_CONTRACT,
            SimpleContract::from_entries(
                &ABI_PTLC,
                [
                    (
                        CREATE_PTLC_METHOD_NAME,
                        Arc::new(CreatePtlcMethod {
                            method_name: CREATE_PTLC_METHOD_NAME,
                        }) as Arc<dyn EmbeddedMethod>,
                    ),
                    (
                        RECLAIM_PTLC_METHOD_NAME,
                        Arc::new(ReclaimPtlcMethod {
                            method_name: RECLAIM_PTLC_METHOD_NAME,
                        }),
                    ),
                    (
                        UNLOCK_PTLC_METHOD_NAME,
                        Arc::new(UnlockPtlcMethod {
                            method_name: UNLOCK_PTLC_METHOD_NAME,
                        }),
                    ),
                    (
                        PROXY_UNLOCK_PTLC_METHOD_NAME,
                        Arc::new(ProxyUnlockPtlcMethod {
                            method_name: PROXY_UNLOCK_PTLC_METHOD_NAME,
                        }),
                    ),
                    (
                        CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME,
                        Arc::new(CreateWithReclaimLockPtlcMethod {
                            method_name: CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME,
                        }),
                    ),
                    (
                        RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME,
                        Arc::new(ReclaimWithSignaturePtlcMethod {
                            method_name: RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME,
                        }),
                    ),
                ],
            ),
        ));
    }

    result
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn to_map(list: Vec<(Address, SimpleContract)>) -> HashMap<Address, SimpleContract> {
        list.into_iter().collect()
    }

    #[test]
    fn origin_contracts_and_method_sets_match_go() {
        let map = to_map(contracts());
        assert_eq!(map.len(), 4);
        assert!(map.contains_key(&PLASMA_CONTRACT));
        assert!(map.contains_key(&PILLAR_CONTRACT));
        assert!(map.contains_key(&SENTINEL_CONTRACT));
        assert!(map.contains_key(&STAKE_CONTRACT));
        assert!(!map.contains_key(&HTLC_CONTRACT));
        assert!(!map.contains_key(&PTLC_CONTRACT));

        // Plasma origin has only Fuse & CancelFuse (no SetVariables).
        let plasma = &map[&PLASMA_CONTRACT];
        assert_eq!(plasma.methods.len(), 2);
        assert!(plasma.methods.contains_key(FUSE_METHOD_NAME));
        assert!(plasma.methods.contains_key(CANCEL_FUSE_METHOD_NAME));
        assert!(!plasma.methods.contains_key(SET_VARIABLES_METHOD_NAME));

        // Pillar origin has 10 methods; CollectReward has pre-accelerator plasma.
        let pillar = &map[&PILLAR_CONTRACT];
        assert_eq!(pillar.methods.len(), 10);
        let pre_accel =
            ALPHANET_PLASMA_TABLE.embedded_simple + ALPHANET_PLASMA_TABLE.embedded_w_withdraw;
        assert_eq!(
            pillar.methods[COLLECT_REWARD_METHOD_NAME]
                .get_plasma(&ALPHANET_PLASMA_TABLE)
                .unwrap(),
            pre_accel
        );

        // Sentinel origin has 6 methods; CollectReward has pre-accelerator plasma.
        let sentinel = &map[&SENTINEL_CONTRACT];
        assert_eq!(sentinel.methods.len(), 6);
        assert_eq!(
            sentinel.methods[COLLECT_REWARD_METHOD_NAME]
                .get_plasma(&ALPHANET_PLASMA_TABLE)
                .unwrap(),
            pre_accel
        );

        // Stake origin has 4 methods; CollectReward has pre-accelerator plasma.
        let stake = &map[&STAKE_CONTRACT];
        assert_eq!(stake.methods.len(), 4);
        assert_eq!(
            stake.methods[COLLECT_REWARD_METHOD_NAME]
                .get_plasma(&ALPHANET_PLASMA_TABLE)
                .unwrap(),
            pre_accel
        );
    }

    #[test]
    fn spork_gating_all_32_combinations_match_go_embedded_table() {
        let pre_accel =
            ALPHANET_PLASMA_TABLE.embedded_simple + ALPHANET_PLASMA_TABLE.embedded_w_withdraw;
        let post_accel = ALPHANET_PLASMA_TABLE.embedded_simple;

        for raw in 0u8..(SporkFlags::COMBINATIONS as u8) {
            let norm = SporkFlags(raw).normalize();
            let map = to_map(contracts_for_sporks(SporkFlags(raw)));

            let expected_count = 4 + usize::from(norm.has_htlc()) + usize::from(norm.has_ptlc());
            assert_eq!(map.len(), expected_count, "raw spork bits={raw:#07b}");

            // Plasma::SetVariables iff DynamicPlasmaSpork.
            let plasma = &map[&PLASMA_CONTRACT];
            assert_eq!(
                plasma.methods.contains_key(SET_VARIABLES_METHOD_NAME),
                norm.has_dynamic_plasma()
            );
            assert_eq!(
                plasma.methods.len(),
                2 + usize::from(norm.has_dynamic_plasma())
            );

            // CollectReward plasma lowered iff Accelerator (or any higher rung on the ladder).
            let expected_collect_plasma = if norm.has_accelerator() {
                post_accel
            } else {
                pre_accel
            };
            for addr in [PILLAR_CONTRACT, SENTINEL_CONTRACT, STAKE_CONTRACT] {
                assert_eq!(
                    map[&addr].methods[COLLECT_REWARD_METHOD_NAME]
                        .get_plasma(&ALPHANET_PLASMA_TABLE)
                        .unwrap(),
                    expected_collect_plasma,
                    "raw spork bits={raw:#07b}, addr={addr}"
                );
            }

            // HTLC present iff HtlcSpork.
            if norm.has_htlc() {
                let htlc = &map[&HTLC_CONTRACT];
                assert_eq!(htlc.methods.len(), 5);
                for name in [
                    CREATE_HTLC_METHOD_NAME,
                    RECLAIM_HTLC_METHOD_NAME,
                    UNLOCK_HTLC_METHOD_NAME,
                    DENY_HTLC_PROXY_UNLOCK_METHOD_NAME,
                    ALLOW_HTLC_PROXY_UNLOCK_METHOD_NAME,
                ] {
                    assert!(htlc.methods.contains_key(name));
                    assert!(htlc.abi.method(name).is_some());
                }
            } else {
                assert!(!map.contains_key(&HTLC_CONTRACT));
            }

            // PTLC present iff PtlcSpork.
            if norm.has_ptlc() {
                let ptlc = &map[&PTLC_CONTRACT];
                assert_eq!(ptlc.methods.len(), 6);
                for name in [
                    CREATE_PTLC_METHOD_NAME,
                    RECLAIM_PTLC_METHOD_NAME,
                    UNLOCK_PTLC_METHOD_NAME,
                    PROXY_UNLOCK_PTLC_METHOD_NAME,
                    CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME,
                    RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME,
                ] {
                    assert!(ptlc.methods.contains_key(name));
                    assert!(ptlc.abi.method(name).is_some());
                }
            } else {
                assert!(!map.contains_key(&PTLC_CONTRACT));
            }

            // Every registered method in every contract exists in that contract's ABI.
            for contract in map.values() {
                for name in contract.methods.keys() {
                    assert!(
                        contract.abi.method(name).is_some(),
                        "method {name} missing from ABI"
                    );
                }
            }
        }
    }

    struct DispatchContext {
        account: Arc<dyn zenon_chain::store::Account>,
        momentum: zenon_nom::Momentum,
        params: Arc<zenon_common::params::ProtocolParams>,
        sporks: SporkFlags,
    }

    impl DispatchContext {
        fn new(contract: Address, timestamp_unix: i64, height: u64, sporks: SporkFlags) -> Self {
            Self {
                account: zenon_chain::account::new_account_store(
                    contract,
                    zenon_common::db::new_mem_db(),
                ),
                momentum: zenon_nom::Momentum {
                    chain_identifier: 100,
                    height,
                    timestamp_unix: timestamp_unix as u64,
                    timestamp: Some(zenon_common::time::unix_secs_to_system_time(timestamp_unix)),
                    ..Default::default()
                },
                params: Arc::new(zenon_common::params::ProtocolParams::alphanet()),
                sporks,
            }
        }
    }

    impl zenon_chain::store::Account for DispatchContext {
        fn address(&self) -> Address {
            self.account.address()
        }
        fn identifier(&self) -> zenon_common::types::HashHeight {
            self.account.identifier()
        }
        fn frontier(&self) -> Result<Option<zenon_nom::AccountBlock>, zenon_chain::ChainError> {
            self.account.frontier()
        }
        fn by_hash(
            &self,
            hash: zenon_common::types::Hash,
        ) -> Result<Option<zenon_nom::AccountBlock>, zenon_chain::ChainError> {
            self.account.by_hash(hash)
        }
        fn by_height(
            &self,
            height: u64,
        ) -> Result<Option<zenon_nom::AccountBlock>, zenon_chain::ChainError> {
            self.account.by_height(height)
        }
        fn more_by_height(
            &self,
            height: u64,
            count: u64,
        ) -> Result<Vec<zenon_nom::AccountBlock>, zenon_chain::ChainError> {
            self.account.more_by_height(height, count)
        }
        fn get_balance(
            &self,
            ts: zenon_common::types::ZenonTokenStandard,
        ) -> Result<num_bigint::BigInt, zenon_chain::ChainError> {
            self.account.get_balance(ts)
        }
        fn set_balance(
            &self,
            ts: zenon_common::types::ZenonTokenStandard,
            amount: &num_bigint::BigInt,
        ) -> Result<(), zenon_chain::ChainError> {
            self.account.set_balance(ts, amount)
        }
        fn get_balance_map(
            &self,
        ) -> Result<
            HashMap<zenon_common::types::ZenonTokenStandard, num_bigint::BigInt>,
            zenon_chain::ChainError,
        > {
            self.account.get_balance_map()
        }
        fn storage(&self) -> Arc<dyn zenon_common::db::Db> {
            self.account.storage()
        }
        fn get_chain_plasma(&self) -> Result<num_bigint::BigInt, zenon_chain::ChainError> {
            self.account.get_chain_plasma()
        }
        fn add_chain_plasma(&self, add: u64) -> Result<(), zenon_chain::ChainError> {
            self.account.add_chain_plasma(add)
        }
        fn is_received(&self, hash: zenon_common::types::Hash) -> bool {
            self.account.is_received(hash)
        }
        fn mark_as_received(
            &self,
            hash: zenon_common::types::Hash,
        ) -> Result<(), zenon_chain::ChainError> {
            self.account.mark_as_received(hash)
        }
        fn sequencer_front(
            &self,
            mailbox: &dyn zenon_chain::store::AccountMailbox,
        ) -> Result<Option<zenon_common::types::AccountHeader>, zenon_chain::ChainError> {
            self.account.sequencer_front(mailbox)
        }
        fn sequencer_pop_front(&self) {
            self.account.sequencer_pop_front()
        }
        fn snapshot(&self) -> Arc<dyn zenon_chain::store::Account> {
            self.account.snapshot()
        }
        fn changes(&self) -> Result<zenon_common::db::Patch, zenon_chain::ChainError> {
            self.account.changes()
        }
        fn apply(&self, patch: &zenon_common::db::Patch) -> Result<(), zenon_chain::ChainError> {
            self.account.apply(patch)
        }
    }

    impl zenon_consensus::PillarReader for DispatchContext {
        fn get_pillar_weights(
            &self,
        ) -> Result<HashMap<String, num_bigint::BigInt>, zenon_consensus::ConsensusError> {
            Ok(HashMap::new())
        }
        fn epoch_ticker(&self) -> Arc<dyn zenon_common::ticker::Ticker> {
            Arc::new(zenon_common::ticker::new_ticker(
                zenon_common::time::unix_secs_to_system_time(0),
                std::time::Duration::from_secs(1),
            ))
        }
        fn epoch_stats(
            &self,
            _: u64,
        ) -> Result<Option<zenon_consensus::EpochStats>, zenon_consensus::ConsensusError> {
            Ok(None)
        }
        fn get_pillar_delegations_by_epoch(
            &self,
            _: u64,
        ) -> Result<
            HashMap<String, zenon_common::types::PillarDelegationDetail>,
            zenon_consensus::ConsensusError,
        > {
            Ok(HashMap::new())
        }
    }

    impl crate::vm_context::AccountVmContext for DispatchContext {
        fn params(&self) -> &Arc<zenon_common::params::ProtocolParams> {
            &self.params
        }
        fn cache_store(&self) -> Option<Arc<dyn zenon_chain::store::Cache>> {
            None
        }
        fn momentum_store(&self) -> Option<Arc<dyn zenon_chain::store::Momentum>> {
            None
        }
        fn get_frontier_momentum(
            &self,
        ) -> Result<Option<zenon_nom::Momentum>, zenon_chain::ChainError> {
            Ok(Some(self.momentum.clone()))
        }
        fn get_genesis_momentum(&self) -> zenon_nom::Momentum {
            self.momentum.clone()
        }
        fn save(&mut self) {}
        fn reset(&mut self) {}
        fn done(&mut self) {}
        fn add_balance(&self, _: &zenon_common::types::ZenonTokenStandard, _: &num_bigint::BigInt) {
        }
        fn sub_balance(&self, _: &zenon_common::types::ZenonTokenStandard, _: &num_bigint::BigInt) {
        }
        fn is_accelerator_spork_enforced(&self) -> bool {
            self.sporks.has_accelerator()
        }
        fn is_htlc_spork_enforced(&self) -> bool {
            self.sporks.has_htlc()
        }
        fn is_bridge_and_liquidity_spork_enforced(&self) -> bool {
            self.sporks.has_bridge_and_liquidity()
        }
        fn is_dynamic_plasma_spork_enforced(&self) -> bool {
            self.sporks.has_dynamic_plasma()
        }
        fn is_ptlc_spork_enforced(&self) -> bool {
            self.sporks.has_ptlc()
        }
    }

    #[test]
    fn embedded_dispatch_and_trailing_bytes_integration() {
        use zenon_abi::constants::VmError;

        let origin = DispatchContext::new(PLASMA_CONTRACT, 100, 10, SporkFlags::default());
        let fuse_id = ABI_PLASMA.method(FUSE_METHOD_NAME).unwrap().id();
        let set_vars_id = ABI_PLASMA.method(SET_VARIABLES_METHOD_NAME).unwrap().id();
        let htlc_create_id = ABI_HTLC.method(CREATE_HTLC_METHOD_NAME).unwrap().id();
        let ptlc_create_id = ABI_PTLC.method(CREATE_PTLC_METHOD_NAME).unwrap().id();
        let collect_id = ABI_PILLARS.method(COLLECT_REWARD_METHOD_NAME).unwrap().id();

        assert!(crate::embedded::get_embedded_method(&origin, PLASMA_CONTRACT, fuse_id).is_ok());
        assert_eq!(
            crate::embedded::get_embedded_method(&origin, PLASMA_CONTRACT, set_vars_id).err(),
            Some(VmError::ContractMethodNotFound)
        );
        assert_eq!(
            crate::embedded::get_embedded_method(&origin, HTLC_CONTRACT, htlc_create_id).err(),
            Some(VmError::ContractDoesntExist)
        );
        assert_eq!(
            crate::embedded::get_embedded_method(&origin, PTLC_CONTRACT, ptlc_create_id).err(),
            Some(VmError::ContractDoesntExist)
        );
        let pre_collect =
            crate::embedded::get_embedded_method(&origin, PILLAR_CONTRACT, collect_id).unwrap();
        assert_eq!(
            pre_collect.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_simple + ALPHANET_PLASMA_TABLE.embedded_w_withdraw
        );

        // HTLC alone closes ladder down to Accelerator, and enables HTLC_CONTRACT.
        let htlc_ctx = DispatchContext::new(HTLC_CONTRACT, 100, 10, SporkFlags(SporkFlags::HTLC));
        assert!(
            crate::embedded::get_embedded_method(&htlc_ctx, HTLC_CONTRACT, htlc_create_id).is_ok()
        );
        let post_collect =
            crate::embedded::get_embedded_method(&htlc_ctx, PILLAR_CONTRACT, collect_id).unwrap();
        assert_eq!(
            post_collect.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_simple
        );

        // DynamicPlasma + PTLC independently activate SetVariables and PTLC_CONTRACT.
        let dp_ptlc = DispatchContext::new(
            PTLC_CONTRACT,
            100,
            10,
            SporkFlags(SporkFlags::DYNAMIC_PLASMA | SporkFlags::PTLC),
        );
        assert!(
            crate::embedded::get_embedded_method(&dp_ptlc, PLASMA_CONTRACT, set_vars_id).is_ok()
        );
        assert!(
            crate::embedded::get_embedded_method(&dp_ptlc, PTLC_CONTRACT, ptlc_create_id).is_ok()
        );

        // Trailing bytes rejected on canonical Fuse payload.
        let user = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        let mut fuse_data = ABI_PLASMA.pack_method_panic(FUSE_METHOD_NAME, &[user.into()]);
        assert_eq!(
            crate::embedded::check_no_trailing_bytes(&origin, PLASMA_CONTRACT, &fuse_data),
            Ok(())
        );
        fuse_data.push(0x00);
        assert_eq!(
            crate::embedded::check_no_trailing_bytes(&origin, PLASMA_CONTRACT, &fuse_data),
            Err(VmError::AbDataTrailingBytes)
        );
    }

    #[cfg(feature = "bend-faults")]
    #[test]
    fn bend_fault_hooks_when_env_armed() {
        use num_bigint::BigInt;
        use zenon_abi::definition::{
            self, DelegationInfo, FusedAmount, FusionInfo, HtlcInfo, PtlcInfo, SentinelInfo,
            StakeInfo, UnlockHtlcParam, UnlockPtlcParam, HASH_TYPE_SHA3, POINT_TYPE_ED25519,
        };
        use zenon_chain::store::Account as _;
        use zenon_common::crypto::hash_bytes;
        use zenon_common::types::{Hash, QSR_TOKEN_STANDARD, ZERO_ADDRESS, ZNN_TOKEN_STANDARD};
        use zenon_nom::AccountBlock;

        use crate::bend_faults;

        const GROUP_B_FAULTS: [&str; 11] = [
            bend_faults::HTLC_UNLOCK_KEEPS_ENTRY,
            bend_faults::HTLC_EXPIRED_UNLOCK_SUCCEEDS,
            bend_faults::HTLC_RECLAIM_BEFORE_EXPIRY,
            bend_faults::HTLC_RECLAIM_BY_ANYONE,
            bend_faults::PTLC_UNLOCK_KEEPS_ENTRY,
            bend_faults::STAKE_CANCEL_KEEPS_AMOUNT,
            bend_faults::STAKE_CANCEL_TWICE_AFTER_SPORK,
            bend_faults::FUSION_CANCEL_KEEPS_ENTRY,
            bend_faults::PLASMA_CANCEL_KEEPS_FUSED,
            bend_faults::REWARDS_REVOKED_EARNS,
            bend_faults::REWARDS_UNDELEGATE_KEEPS_DEL,
        ];
        for f in GROUP_B_FAULTS {
            assert!(bend_faults::ALL_FAULT_NAMES.contains(&f));
        }

        let Ok(armed) = std::env::var(bend_faults::BEND_FAULT_ENV_VAR) else {
            return;
        };
        if !GROUP_B_FAULTS.contains(&armed.as_str()) {
            return;
        }

        bend_faults::clear_armed_faults();
        let seed = hex::decode("01234567890123456789012345678902").unwrap();
        let owner = zenon_wallet::derive_with_index(1, &seed).unwrap().address;
        let other = zenon_wallet::derive_with_index(2, &seed).unwrap().address;
        let id = Hash::new(b"bend-fault-entry");

        match armed.as_str() {
            bend_faults::HTLC_UNLOCK_KEEPS_ENTRY => {
                let mut ctx = DispatchContext::new(HTLC_CONTRACT, 100, 10, SporkFlags::default());
                let preimage = b"secret".to_vec();
                HtlcInfo {
                    id,
                    time_locked: owner,
                    hash_locked: other,
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: BigInt::from(100),
                    expiration_time: 200,
                    hash_type: HASH_TYPE_SHA3,
                    key_max_size: 32,
                    hash_lock: hash_bytes(&preimage).to_vec(),
                }
                .save(&*ctx.storage())
                .unwrap();
                let mut blk = AccountBlock {
                    address: other,
                    amount: BigInt::ZERO,
                    data: UnlockHtlcParam { id, preimage }.pack().unwrap(),
                    ..Default::default()
                };
                let paid = UnlockHtlcMethod {
                    method_name: UNLOCK_HTLC_METHOD_NAME,
                }
                .receive_block(&mut ctx, &mut blk)
                .unwrap();
                assert_eq!(paid.len(), 1);
                assert!(definition::get_htlc_info(&*ctx.storage(), id).is_ok());
            }
            bend_faults::HTLC_EXPIRED_UNLOCK_SUCCEEDS => {
                let mut ctx = DispatchContext::new(HTLC_CONTRACT, 200, 10, SporkFlags::default());
                let preimage = b"secret".to_vec();
                HtlcInfo {
                    id,
                    time_locked: owner,
                    hash_locked: other,
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: BigInt::from(100),
                    expiration_time: 200,
                    hash_type: HASH_TYPE_SHA3,
                    key_max_size: 32,
                    hash_lock: hash_bytes(&preimage).to_vec(),
                }
                .save(&*ctx.storage())
                .unwrap();
                let mut blk = AccountBlock {
                    address: other,
                    amount: BigInt::ZERO,
                    data: UnlockHtlcParam { id, preimage }.pack().unwrap(),
                    ..Default::default()
                };
                let paid = UnlockHtlcMethod {
                    method_name: UNLOCK_HTLC_METHOD_NAME,
                }
                .receive_block(&mut ctx, &mut blk)
                .unwrap();
                assert!(paid.is_empty());
                assert!(definition::get_htlc_info(&*ctx.storage(), id).is_ok());
            }
            bend_faults::HTLC_RECLAIM_BEFORE_EXPIRY => {
                let mut ctx = DispatchContext::new(HTLC_CONTRACT, 100, 10, SporkFlags::default());
                HtlcInfo {
                    id,
                    time_locked: owner,
                    hash_locked: other,
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: BigInt::from(100),
                    expiration_time: 200,
                    hash_type: HASH_TYPE_SHA3,
                    key_max_size: 32,
                    hash_lock: hash_bytes(b"s").to_vec(),
                }
                .save(&*ctx.storage())
                .unwrap();
                let mut blk = AccountBlock {
                    address: owner,
                    amount: BigInt::ZERO,
                    data: ABI_HTLC.pack_method_panic(RECLAIM_HTLC_METHOD_NAME, &[id.into()]),
                    ..Default::default()
                };
                let paid = ReclaimHtlcMethod {
                    method_name: RECLAIM_HTLC_METHOD_NAME,
                }
                .receive_block(&mut ctx, &mut blk)
                .unwrap();
                assert_eq!(paid.len(), 1);
            }
            bend_faults::HTLC_RECLAIM_BY_ANYONE => {
                let mut ctx = DispatchContext::new(HTLC_CONTRACT, 200, 10, SporkFlags::default());
                HtlcInfo {
                    id,
                    time_locked: owner,
                    hash_locked: other,
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: BigInt::from(100),
                    expiration_time: 200,
                    hash_type: HASH_TYPE_SHA3,
                    key_max_size: 32,
                    hash_lock: hash_bytes(b"s").to_vec(),
                }
                .save(&*ctx.storage())
                .unwrap();
                let mut blk = AccountBlock {
                    address: other,
                    amount: BigInt::ZERO,
                    data: ABI_HTLC.pack_method_panic(RECLAIM_HTLC_METHOD_NAME, &[id.into()]),
                    ..Default::default()
                };
                let paid = ReclaimHtlcMethod {
                    method_name: RECLAIM_HTLC_METHOD_NAME,
                }
                .receive_block(&mut ctx, &mut blk)
                .unwrap();
                assert_eq!(paid.len(), 1);
            }
            bend_faults::PTLC_UNLOCK_KEEPS_ENTRY => {
                let seed = hex::decode("01234567890123456789012345678902").unwrap();
                let kp = zenon_wallet::derive_with_index(1, &seed).unwrap();
                let mut ctx = DispatchContext::new(PTLC_CONTRACT, 100, 10, SporkFlags::default());
                PtlcInfo {
                    id,
                    time_locked: kp.address,
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: BigInt::from(100),
                    expiration_time: 200,
                    point_type: POINT_TYPE_ED25519,
                    point_lock: kp.public.to_vec(),
                    destination: ZERO_ADDRESS,
                }
                .save(&*ctx.storage())
                .unwrap();
                let msg =
                    definition::get_ptlc_unlock_message(100, POINT_TYPE_ED25519, id, kp.address);
                let sig = kp.sign(&msg);
                let mut blk = AccountBlock {
                    address: kp.address,
                    amount: BigInt::ZERO,
                    data: UnlockPtlcParam {
                        id,
                        signature: sig.to_vec(),
                    }
                    .pack()
                    .unwrap(),
                    ..Default::default()
                };
                let paid = UnlockPtlcMethod {
                    method_name: UNLOCK_PTLC_METHOD_NAME,
                }
                .receive_block(&mut ctx, &mut blk)
                .unwrap();
                assert_eq!(paid.len(), 1);
                assert!(definition::get_ptlc_info(&*ctx.storage(), id).is_ok());
            }
            bend_faults::STAKE_CANCEL_KEEPS_AMOUNT => {
                let mut ctx = DispatchContext::new(STAKE_CONTRACT, 200, 10, SporkFlags::default());
                StakeInfo {
                    id,
                    stake_address: owner,
                    amount: BigInt::from(100),
                    weighted_amount: BigInt::from(100),
                    start_time: 100,
                    revoke_time: 0,
                    expiration_time: 200,
                }
                .save(&*ctx.storage())
                .unwrap();
                let mut blk = AccountBlock {
                    address: owner,
                    amount: BigInt::ZERO,
                    data: ABI_STAKE.pack_method_panic(CANCEL_STAKE_METHOD_NAME, &[id.into()]),
                    ..Default::default()
                };
                let paid = CancelStakeMethod {
                    method_name: CANCEL_STAKE_METHOD_NAME,
                }
                .receive_block(&mut ctx, &mut blk)
                .unwrap();
                assert_eq!(paid.len(), 1);
                assert_eq!(
                    definition::get_stake_info(&*ctx.storage(), id, owner)
                        .unwrap()
                        .amount,
                    BigInt::from(100)
                );
            }
            bend_faults::STAKE_CANCEL_TWICE_AFTER_SPORK => {
                let mut ctx = DispatchContext::new(
                    STAKE_CONTRACT,
                    200,
                    10,
                    SporkFlags(SporkFlags::DYNAMIC_PLASMA),
                );
                StakeInfo {
                    id,
                    stake_address: owner,
                    amount: BigInt::ZERO,
                    weighted_amount: BigInt::from(100),
                    start_time: 100,
                    revoke_time: 150,
                    expiration_time: 200,
                }
                .save(&*ctx.storage())
                .unwrap();
                let mut blk = AccountBlock {
                    address: owner,
                    amount: BigInt::ZERO,
                    data: ABI_STAKE.pack_method_panic(CANCEL_STAKE_METHOD_NAME, &[id.into()]),
                    ..Default::default()
                };
                let paid = CancelStakeMethod {
                    method_name: CANCEL_STAKE_METHOD_NAME,
                }
                .receive_block(&mut ctx, &mut blk)
                .unwrap();
                assert_eq!(paid.len(), 1);
            }
            bend_faults::FUSION_CANCEL_KEEPS_ENTRY | bend_faults::PLASMA_CANCEL_KEEPS_FUSED => {
                let mut ctx =
                    DispatchContext::new(PLASMA_CONTRACT, 200, 100, SporkFlags::default());
                FusionInfo {
                    owner,
                    id,
                    amount: BigInt::from(100),
                    expiration_height: 50,
                    beneficiary: other,
                }
                .save(&*ctx.storage())
                .unwrap();
                FusedAmount {
                    beneficiary: other,
                    amount: BigInt::from(100),
                }
                .save(&*ctx.storage())
                .unwrap();
                let mut blk = AccountBlock {
                    address: owner,
                    amount: BigInt::ZERO,
                    token_standard: QSR_TOKEN_STANDARD,
                    data: ABI_PLASMA.pack_method_panic(CANCEL_FUSE_METHOD_NAME, &[id.into()]),
                    ..Default::default()
                };
                let paid = CancelFuseMethod {
                    method_name: CANCEL_FUSE_METHOD_NAME,
                }
                .receive_block(&mut ctx, &mut blk)
                .unwrap();
                assert_eq!(paid.len(), 1);
                if armed == bend_faults::FUSION_CANCEL_KEEPS_ENTRY {
                    assert!(definition::get_fusion_info(&*ctx.storage(), owner, id).is_ok());
                } else {
                    assert_eq!(
                        definition::get_fused_amount(&*ctx.storage(), other)
                            .unwrap()
                            .amount,
                        BigInt::from(100)
                    );
                }
            }
            bend_faults::REWARDS_REVOKED_EARNS => {
                let info = SentinelInfo {
                    owner,
                    registration_timestamp: 0,
                    revoke_timestamp: 50,
                    znn_amount: BigInt::ZERO,
                    qsr_amount: BigInt::ZERO,
                };
                assert_eq!(
                    sentinel::get_weighted_sentinel(&info, 0, 100),
                    BigInt::from(1)
                );
            }
            bend_faults::REWARDS_UNDELEGATE_KEEPS_DEL => {
                let mut ctx = DispatchContext::new(PILLAR_CONTRACT, 200, 10, SporkFlags::default());
                DelegationInfo {
                    backer: owner,
                    name: zenon_abi::GoString::from("pillar-1"),
                }
                .save(&*ctx.storage())
                .unwrap();
                let mut blk = AccountBlock {
                    address: owner,
                    amount: BigInt::ZERO,
                    data: ABI_PILLARS.pack_method_panic(UNDELEGATE_METHOD_NAME, &[]),
                    ..Default::default()
                };
                UndelegateMethod {
                    method_name: UNDELEGATE_METHOD_NAME,
                }
                .receive_block(&mut ctx, &mut blk)
                .unwrap();
                assert!(definition::get_delegation_info(&*ctx.storage(), owner).is_ok());
            }
            _ => unreachable!(),
        }

        let fired = bend_faults::take_armed_faults();
        assert_eq!(fired, vec![armed.as_str()]);
    }
}
