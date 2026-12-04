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
use zenon_common::math::{WireInt, I512, U512};
use zenon_common::types::{
    Address, HTLC_CONTRACT, PILLAR_CONTRACT, PLASMA_CONTRACT, PTLC_CONTRACT, SENTINEL_CONTRACT,
    STAKE_CONTRACT,
};

use crate::embedded::implementation::common::{
    CollectRewardMethod, DepositQsrMethod, WithdrawQsrMethod,
};
use crate::embedded::{EmbeddedMethod, SimpleContract, SporkFlags};
use crate::error::{ExecError, ExecResult};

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

/// Converts a [`WireInt`] block amount into a bounded [`I512`], returning
/// `Err(ExecError::VmRunPanic)` if the magnitude exceeds 512 bits (never silently truncating).
#[inline]
pub(crate) fn wire_int_to_i512(w: &WireInt) -> ExecResult<I512> {
    match w {
        WireInt::Inline { neg, mag } => Ok(I512::from_parts(*neg, mag.widen::<8>())),
        WireInt::Oversized { neg, mag_be } => {
            let mag = U512::from_be_slice(mag_be)
                .ok_or_else(|| ExecError::vm_panic("wire int magnitude exceeds 512 bits"))?;
            Ok(I512::from_parts(*neg, mag))
        }
    }
}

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
pub(crate) mod test_helpers {
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;
    use std::time::Duration;

    use zenon_chain::momentum::MomentumStore;
    use zenon_chain::store::{write_frontier_entry, CacheReader};
    use zenon_chain::ChainError;
    use zenon_common::crypto::{
        ed25519_pubkey_to_address, ed25519_public_key, ed25519_sign, hash_bytes,
    };
    use zenon_common::math::{I512, U256};
    use zenon_common::params::ProtocolParams;
    use zenon_common::storage::{KvError, KvIter, KvRead, MemKv};
    use zenon_common::sync::Mutex;
    use zenon_common::ticker::{new_ticker, Ticker};
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{
        Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail,
    };
    use zenon_consensus::{ConsensusError, EpochStats, PillarReader};
    use zenon_nom::Momentum as NomMomentum;
    use zenon_store::{FlatOverlay, StateView};

    use crate::embedded::SporkFlags;
    use crate::vm_context::EmbeddedVmCtx;

    /// Thread-safe in-memory [`KvRead`] backing a test [`MomentumStore`] so tests can advance
    /// frontier height / timestamp in place without recreating the account [`FlatOverlay`].
    #[derive(Clone, Default)]
    pub(crate) struct SharedMemKv(Arc<Mutex<MemKv>>);

    impl SharedMemKv {
        pub(crate) fn new() -> Self {
            Self(Arc::new(Mutex::new(MemKv::new())))
        }

        pub(crate) fn set_frontier_momentum(
            &self,
            chain_id: u64,
            height: u64,
            timestamp_unix: i64,
        ) {
            let mut m = NomMomentum {
                chain_identifier: chain_id,
                height,
                timestamp_unix: timestamp_unix as u64,
                timestamp: Some(unix_secs_to_system_time(timestamp_unix)),
                ..Default::default()
            };
            m.hash = m.compute_hash();
            m.ensure_cache();
            let raw = m.serialize().expect("serialize test momentum");
            let mut guard = self.0.lock();
            write_frontier_entry(&mut *guard, m.identifier(), &raw)
                .expect("write test frontier momentum");
        }
    }

    impl KvRead for SharedMemKv {
        fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            self.0.lock().get(key)
        }

        fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
            let guard = self.0.lock();
            let items: Vec<_> = guard.iter_prefix(prefix)?.collect();
            Ok(Box::new(items.into_iter()))
        }
    }

    /// Mutable spork cache shared between a test harness and its [`EmbeddedVmCtx`].
    #[derive(Clone, Default)]
    pub(crate) struct SharedSporkCache {
        active: Arc<Mutex<HashSet<Hash>>>,
    }

    impl SharedSporkCache {
        pub(crate) fn from_flags(flags: SporkFlags, params: &ProtocolParams) -> Self {
            let mut set = HashSet::new();
            if flags.has_accelerator() {
                set.insert(params.spork_ids.accelerator.spork_id);
            }
            if flags.has_bridge_and_liquidity() {
                set.insert(params.spork_ids.bridge_and_liquidity.spork_id);
            }
            if flags.has_htlc() {
                set.insert(params.spork_ids.htlc.spork_id);
            }
            if flags.has_dynamic_plasma() {
                set.insert(params.spork_ids.dynamic_plasma.spork_id);
            }
            if flags.has_ptlc() {
                set.insert(params.spork_ids.ptlc.spork_id);
            }
            Self {
                active: Arc::new(Mutex::new(set)),
            }
        }

        pub(crate) fn set_spork(&self, spork_id: Hash, active: bool) {
            let mut guard = self.active.lock();
            if active {
                guard.insert(spork_id);
            } else {
                guard.remove(&spork_id);
            }
        }
    }

    impl CacheReader for SharedSporkCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }

        fn get_stake_beneficial_amount(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }

        fn get_chain_plasma(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }

        fn is_spork_active(&self, spork: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(self.active.lock().contains(&spork.spork_id))
        }
    }

    #[derive(Default)]
    pub(crate) struct PillarReaderState {
        pub(crate) epoch_stats_map: HashMap<u64, EpochStats>,
        pub(crate) pillar_delegations: HashMap<u64, HashMap<String, PillarDelegationDetail>>,
        pub(crate) default_empty_stats: bool,
    }

    #[derive(Clone)]
    pub(crate) struct SharedPillarReader {
        ticker: Arc<dyn Ticker>,
        pub(crate) state: Arc<Mutex<PillarReaderState>>,
    }

    impl SharedPillarReader {
        pub(crate) fn new(default_empty_stats: bool) -> Self {
            Self {
                ticker: Arc::new(new_ticker(
                    unix_secs_to_system_time(0),
                    Duration::from_secs(1),
                )),
                state: Arc::new(Mutex::new(PillarReaderState {
                    default_empty_stats,
                    ..Default::default()
                })),
            }
        }
    }

    impl PillarReader for SharedPillarReader {
        fn get_pillar_weights(&self) -> Result<HashMap<String, I512>, ConsensusError> {
            Ok(HashMap::new())
        }

        fn epoch_ticker(&self) -> Arc<dyn Ticker> {
            Arc::clone(&self.ticker)
        }

        fn epoch_stats(&self, epoch: u64) -> Result<Option<EpochStats>, ConsensusError> {
            let guard = self.state.lock();
            if let Some(stats) = guard.epoch_stats_map.get(&epoch) {
                Ok(Some(stats.clone()))
            } else if guard.default_empty_stats {
                Ok(Some(EpochStats {
                    epoch,
                    pillars: HashMap::new(),
                    total_weight: I512::ZERO,
                    total_blocks: 0,
                }))
            } else {
                Ok(None)
            }
        }

        fn get_pillar_delegations_by_epoch(
            &self,
            epoch: u64,
        ) -> Result<HashMap<String, PillarDelegationDetail>, ConsensusError> {
            Ok(self
                .state
                .lock()
                .pillar_delegations
                .get(&epoch)
                .cloned()
                .unwrap_or_default())
        }
    }

    /// Reusable v2 test harness owning an [`EmbeddedVmCtx`] plus handles to update the frontier
    /// momentum, spork flags, and consensus pillar stats in place.
    pub(crate) struct GroupBTestHarness {
        pub(crate) ctx: EmbeddedVmCtx<'static>,
        pub(crate) mom_kv: SharedMemKv,
        pub(crate) spork_cache: SharedSporkCache,
        pub(crate) pillar_reader: SharedPillarReader,
        pub(crate) chain_id: u64,
        pub(crate) height: u64,
        pub(crate) timestamp_unix: i64,
    }

    impl GroupBTestHarness {
        pub(crate) fn with_all(
            contract: Address,
            chain_id: u64,
            height: u64,
            timestamp_unix: i64,
            sporks: SporkFlags,
            params: Arc<ProtocolParams>,
            default_empty_stats: bool,
        ) -> Self {
            let mom_kv = SharedMemKv::new();
            mom_kv.set_frontier_momentum(chain_id, height, timestamp_unix);
            let mom_store = MomentumStore::with_params(
                None,
                Arc::new(mom_kv.clone()) as Arc<dyn KvRead + Send + Sync>,
                Arc::clone(&params),
            );
            let spork_cache = SharedSporkCache::from_flags(sporks, &params);
            let pillar_reader = SharedPillarReader::new(default_empty_stats);
            let ctx = EmbeddedVmCtx::new(
                contract,
                FlatOverlay::for_nom(StateView::Empty),
                mom_store,
                Arc::new(spork_cache.clone()),
                Arc::new(pillar_reader.clone()),
                params,
            );
            Self {
                ctx,
                mom_kv,
                spork_cache,
                pillar_reader,
                chain_id,
                height,
                timestamp_unix,
            }
        }

        pub(crate) fn new(
            contract: Address,
            timestamp_unix: i64,
            height: u64,
            sporks: SporkFlags,
        ) -> Self {
            Self::with_all(
                contract,
                100,
                height,
                timestamp_unix,
                sporks,
                Arc::new(ProtocolParams::alphanet()),
                false,
            )
        }

        pub(crate) fn set_time(&mut self, timestamp_unix: i64) {
            self.timestamp_unix = timestamp_unix;
            self.mom_kv
                .set_frontier_momentum(self.chain_id, self.height, timestamp_unix);
        }

        pub(crate) fn set_height(&mut self, height: u64) {
            self.height = height;
            self.mom_kv
                .set_frontier_momentum(self.chain_id, height, self.timestamp_unix);
        }

        pub(crate) fn set_dp_enforced(&self, enforced: bool) {
            self.spork_cache.set_spork(
                self.ctx.params().spork_ids.dynamic_plasma.spork_id,
                enforced,
            );
        }

        pub(crate) fn set_terms_enforced(&self, enforced: bool) {
            self.spork_cache.set_spork(
                self.ctx.params().spork_ids.epoch_reward_terms.spork_id,
                enforced,
            );
        }
    }

    /// Deterministic Ed25519 test keypair built exclusively from `zenon_common::crypto`
    /// (zero dependency on `zenon-wallet`).
    #[derive(Clone, Copy)]
    pub(crate) struct TestEd25519Key {
        pub(crate) seed: [u8; 32],
        pub(crate) public: [u8; 32],
        pub(crate) address: Address,
    }

    impl TestEd25519Key {
        pub(crate) fn from_index(index: u32) -> Self {
            let mut input = [0u8; 20];
            input[..16].copy_from_slice(b"zenon-vm-testkey");
            input[16..20].copy_from_slice(&index.to_be_bytes());
            let seed = hash_bytes(&input);
            let public = ed25519_public_key(&seed);
            let address = ed25519_pubkey_to_address(&public);
            Self {
                seed,
                public,
                address,
            }
        }

        pub(crate) fn sign(&self, msg: &[u8]) -> [u8; 64] {
            ed25519_sign(&self.seed, msg)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::test_helpers::GroupBTestHarness;
    #[cfg(feature = "bend-faults")]
    use super::test_helpers::TestEd25519Key;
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

    #[test]
    fn embedded_dispatch_and_trailing_bytes_integration() {
        use zenon_abi::constants::VmError;

        let origin = GroupBTestHarness::new(PLASMA_CONTRACT, 100, 10, SporkFlags::default());
        let fuse_id = ABI_PLASMA.method(FUSE_METHOD_NAME).unwrap().id();
        let set_vars_id = ABI_PLASMA.method(SET_VARIABLES_METHOD_NAME).unwrap().id();
        let htlc_create_id = ABI_HTLC.method(CREATE_HTLC_METHOD_NAME).unwrap().id();
        let ptlc_create_id = ABI_PTLC.method(CREATE_PTLC_METHOD_NAME).unwrap().id();
        let collect_id = ABI_PILLARS.method(COLLECT_REWARD_METHOD_NAME).unwrap().id();

        assert!(
            crate::embedded::get_embedded_method(&origin.ctx, PLASMA_CONTRACT, fuse_id).is_ok()
        );
        assert!(
            crate::embedded::get_embedded_method(&origin.ctx, PLASMA_CONTRACT, set_vars_id)
                .err()
                .unwrap()
                .is_vm_error(VmError::ContractMethodNotFound)
        );
        assert!(
            crate::embedded::get_embedded_method(&origin.ctx, HTLC_CONTRACT, htlc_create_id)
                .err()
                .unwrap()
                .is_vm_error(VmError::ContractDoesntExist)
        );
        assert!(
            crate::embedded::get_embedded_method(&origin.ctx, PTLC_CONTRACT, ptlc_create_id)
                .err()
                .unwrap()
                .is_vm_error(VmError::ContractDoesntExist)
        );
        let pre_collect =
            crate::embedded::get_embedded_method(&origin.ctx, PILLAR_CONTRACT, collect_id).unwrap();
        assert_eq!(
            pre_collect.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_simple + ALPHANET_PLASMA_TABLE.embedded_w_withdraw
        );

        // HTLC alone closes ladder down to Accelerator, and enables HTLC_CONTRACT.
        let htlc_h = GroupBTestHarness::new(HTLC_CONTRACT, 100, 10, SporkFlags(SporkFlags::HTLC));
        assert!(
            crate::embedded::get_embedded_method(&htlc_h.ctx, HTLC_CONTRACT, htlc_create_id)
                .is_ok()
        );
        let post_collect =
            crate::embedded::get_embedded_method(&htlc_h.ctx, PILLAR_CONTRACT, collect_id).unwrap();
        assert_eq!(
            post_collect.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_simple
        );

        // DynamicPlasma + PTLC independently activate SetVariables and PTLC_CONTRACT.
        let dp_ptlc = GroupBTestHarness::new(
            PTLC_CONTRACT,
            100,
            10,
            SporkFlags(SporkFlags::DYNAMIC_PLASMA | SporkFlags::PTLC),
        );
        assert!(
            crate::embedded::get_embedded_method(&dp_ptlc.ctx, PLASMA_CONTRACT, set_vars_id)
                .is_ok()
        );
        assert!(
            crate::embedded::get_embedded_method(&dp_ptlc.ctx, PTLC_CONTRACT, ptlc_create_id)
                .is_ok()
        );

        // Trailing bytes rejected on canonical Fuse payload.
        let user = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        let mut fuse_data = ABI_PLASMA.pack_method_panic(FUSE_METHOD_NAME, &[user.into()]);
        assert!(
            crate::embedded::check_no_trailing_bytes(&origin.ctx, PLASMA_CONTRACT, &fuse_data)
                .is_ok()
        );
        fuse_data.push(0x00);
        assert!(
            crate::embedded::check_no_trailing_bytes(&origin.ctx, PLASMA_CONTRACT, &fuse_data)
                .unwrap_err()
                .is_vm_error(VmError::AbDataTrailingBytes)
        );
    }

    #[cfg(feature = "bend-faults")]
    #[test]
    fn bend_fault_hooks_when_env_armed() {
        use zenon_abi::definition::{
            self, DelegationInfo, FusedAmount, FusionInfo, HtlcInfo, PtlcInfo, SentinelInfo,
            StakeInfo, UnlockHtlcParam, UnlockPtlcParam, HASH_TYPE_SHA3, POINT_TYPE_ED25519,
        };
        use zenon_common::crypto::hash_bytes;
        use zenon_common::math::{WireInt, I512, U256};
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
        let owner = TestEd25519Key::from_index(1).address;
        let other = TestEd25519Key::from_index(2).address;
        let id = Hash::new(b"bend-fault-entry");

        match armed.as_str() {
            bend_faults::HTLC_UNLOCK_KEEPS_ENTRY => {
                let mut h = GroupBTestHarness::new(HTLC_CONTRACT, 100, 10, SporkFlags::default());
                let preimage = b"secret".to_vec();
                HtlcInfo {
                    id,
                    time_locked: owner,
                    hash_locked: other,
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: I512::from_u64(100),
                    expiration_time: 200,
                    hash_type: HASH_TYPE_SHA3,
                    key_max_size: 32,
                    hash_lock: hash_bytes(&preimage).to_vec(),
                }
                .save(&mut h.ctx.storage_mut())
                .unwrap();
                let blk = AccountBlock {
                    address: other,
                    amount: WireInt::ZERO,
                    data: UnlockHtlcParam { id, preimage }.pack().unwrap(),
                    ..Default::default()
                };
                let paid = UnlockHtlcMethod {
                    method_name: UNLOCK_HTLC_METHOD_NAME,
                }
                .receive_block(&mut h.ctx, &blk)
                .unwrap();
                assert_eq!(paid.len(), 1);
                assert!(definition::get_htlc_info(&h.ctx.storage(), id).is_ok());
            }
            bend_faults::HTLC_EXPIRED_UNLOCK_SUCCEEDS => {
                let mut h = GroupBTestHarness::new(HTLC_CONTRACT, 200, 10, SporkFlags::default());
                let preimage = b"secret".to_vec();
                HtlcInfo {
                    id,
                    time_locked: owner,
                    hash_locked: other,
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: I512::from_u64(100),
                    expiration_time: 200,
                    hash_type: HASH_TYPE_SHA3,
                    key_max_size: 32,
                    hash_lock: hash_bytes(&preimage).to_vec(),
                }
                .save(&mut h.ctx.storage_mut())
                .unwrap();
                let blk = AccountBlock {
                    address: other,
                    amount: WireInt::ZERO,
                    data: UnlockHtlcParam { id, preimage }.pack().unwrap(),
                    ..Default::default()
                };
                let paid = UnlockHtlcMethod {
                    method_name: UNLOCK_HTLC_METHOD_NAME,
                }
                .receive_block(&mut h.ctx, &blk)
                .unwrap();
                assert!(paid.is_empty());
                assert!(definition::get_htlc_info(&h.ctx.storage(), id).is_ok());
            }
            bend_faults::HTLC_RECLAIM_BEFORE_EXPIRY => {
                let mut h = GroupBTestHarness::new(HTLC_CONTRACT, 100, 10, SporkFlags::default());
                HtlcInfo {
                    id,
                    time_locked: owner,
                    hash_locked: other,
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: I512::from_u64(100),
                    expiration_time: 200,
                    hash_type: HASH_TYPE_SHA3,
                    key_max_size: 32,
                    hash_lock: hash_bytes(b"s").to_vec(),
                }
                .save(&mut h.ctx.storage_mut())
                .unwrap();
                let blk = AccountBlock {
                    address: owner,
                    amount: WireInt::ZERO,
                    data: ABI_HTLC.pack_method_panic(RECLAIM_HTLC_METHOD_NAME, &[id.into()]),
                    ..Default::default()
                };
                let paid = ReclaimHtlcMethod {
                    method_name: RECLAIM_HTLC_METHOD_NAME,
                }
                .receive_block(&mut h.ctx, &blk)
                .unwrap();
                assert_eq!(paid.len(), 1);
            }
            bend_faults::HTLC_RECLAIM_BY_ANYONE => {
                let mut h = GroupBTestHarness::new(HTLC_CONTRACT, 200, 10, SporkFlags::default());
                HtlcInfo {
                    id,
                    time_locked: owner,
                    hash_locked: other,
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: I512::from_u64(100),
                    expiration_time: 200,
                    hash_type: HASH_TYPE_SHA3,
                    key_max_size: 32,
                    hash_lock: hash_bytes(b"s").to_vec(),
                }
                .save(&mut h.ctx.storage_mut())
                .unwrap();
                let blk = AccountBlock {
                    address: other,
                    amount: WireInt::ZERO,
                    data: ABI_HTLC.pack_method_panic(RECLAIM_HTLC_METHOD_NAME, &[id.into()]),
                    ..Default::default()
                };
                let paid = ReclaimHtlcMethod {
                    method_name: RECLAIM_HTLC_METHOD_NAME,
                }
                .receive_block(&mut h.ctx, &blk)
                .unwrap();
                assert_eq!(paid.len(), 1);
            }
            bend_faults::PTLC_UNLOCK_KEEPS_ENTRY => {
                let kp = TestEd25519Key::from_index(1);
                let mut h = GroupBTestHarness::new(PTLC_CONTRACT, 100, 10, SporkFlags::default());
                PtlcInfo {
                    id,
                    time_locked: kp.address,
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: I512::from_u64(100),
                    expiration_time: 200,
                    point_type: POINT_TYPE_ED25519,
                    point_lock: kp.public.to_vec(),
                    destination: ZERO_ADDRESS,
                }
                .save(&mut h.ctx.storage_mut())
                .unwrap();
                let msg =
                    definition::get_ptlc_unlock_message(100, POINT_TYPE_ED25519, id, kp.address);
                let sig = kp.sign(&msg);
                let blk = AccountBlock {
                    address: kp.address,
                    amount: WireInt::ZERO,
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
                .receive_block(&mut h.ctx, &blk)
                .unwrap();
                assert_eq!(paid.len(), 1);
                assert!(definition::get_ptlc_info(&h.ctx.storage(), id).is_ok());
            }
            bend_faults::STAKE_CANCEL_KEEPS_AMOUNT => {
                let mut h = GroupBTestHarness::new(STAKE_CONTRACT, 200, 10, SporkFlags::default());
                StakeInfo {
                    id,
                    stake_address: owner,
                    amount: I512::from_u64(100),
                    weighted_amount: I512::from_u64(100),
                    start_time: 100,
                    revoke_time: 0,
                    expiration_time: 200,
                }
                .save(&mut h.ctx.storage_mut())
                .unwrap();
                let blk = AccountBlock {
                    address: owner,
                    amount: WireInt::ZERO,
                    data: ABI_STAKE.pack_method_panic(CANCEL_STAKE_METHOD_NAME, &[id.into()]),
                    ..Default::default()
                };
                let paid = CancelStakeMethod {
                    method_name: CANCEL_STAKE_METHOD_NAME,
                }
                .receive_block(&mut h.ctx, &blk)
                .unwrap();
                assert_eq!(paid.len(), 1);
                assert_eq!(
                    definition::get_stake_info(&h.ctx.storage(), id, owner)
                        .unwrap()
                        .amount,
                    I512::from_u64(100)
                );
            }
            bend_faults::STAKE_CANCEL_TWICE_AFTER_SPORK => {
                let mut h = GroupBTestHarness::new(
                    STAKE_CONTRACT,
                    200,
                    10,
                    SporkFlags(SporkFlags::DYNAMIC_PLASMA),
                );
                StakeInfo {
                    id,
                    stake_address: owner,
                    amount: I512::ZERO,
                    weighted_amount: I512::from_u64(100),
                    start_time: 100,
                    revoke_time: 150,
                    expiration_time: 200,
                }
                .save(&mut h.ctx.storage_mut())
                .unwrap();
                let blk = AccountBlock {
                    address: owner,
                    amount: WireInt::ZERO,
                    data: ABI_STAKE.pack_method_panic(CANCEL_STAKE_METHOD_NAME, &[id.into()]),
                    ..Default::default()
                };
                let paid = CancelStakeMethod {
                    method_name: CANCEL_STAKE_METHOD_NAME,
                }
                .receive_block(&mut h.ctx, &blk)
                .unwrap();
                assert_eq!(paid.len(), 1);
            }
            bend_faults::FUSION_CANCEL_KEEPS_ENTRY | bend_faults::PLASMA_CANCEL_KEEPS_FUSED => {
                let mut h =
                    GroupBTestHarness::new(PLASMA_CONTRACT, 200, 100, SporkFlags::default());
                FusionInfo {
                    owner,
                    id,
                    amount: I512::from_u64(100),
                    expiration_height: 50,
                    beneficiary: other,
                }
                .save(&mut h.ctx.storage_mut())
                .unwrap();
                FusedAmount {
                    beneficiary: other,
                    amount: I512::from_u64(100),
                }
                .save(&mut h.ctx.storage_mut())
                .unwrap();
                let blk = AccountBlock {
                    address: owner,
                    amount: WireInt::ZERO,
                    token_standard: QSR_TOKEN_STANDARD,
                    data: ABI_PLASMA.pack_method_panic(CANCEL_FUSE_METHOD_NAME, &[id.into()]),
                    ..Default::default()
                };
                let paid = CancelFuseMethod {
                    method_name: CANCEL_FUSE_METHOD_NAME,
                }
                .receive_block(&mut h.ctx, &blk)
                .unwrap();
                assert_eq!(paid.len(), 1);
                if armed == bend_faults::FUSION_CANCEL_KEEPS_ENTRY {
                    assert!(definition::get_fusion_info(&h.ctx.storage(), owner, id).is_ok());
                } else {
                    assert_eq!(
                        definition::get_fused_amount(&h.ctx.storage(), other)
                            .unwrap()
                            .amount,
                        I512::from_u64(100)
                    );
                }
            }
            bend_faults::REWARDS_REVOKED_EARNS => {
                let info = SentinelInfo {
                    owner,
                    registration_timestamp: 0,
                    revoke_timestamp: 50,
                    znn_amount: I512::ZERO,
                    qsr_amount: I512::ZERO,
                };
                assert_eq!(sentinel::get_weighted_sentinel(&info, 0, 100), U256::ONE);
            }
            bend_faults::REWARDS_UNDELEGATE_KEEPS_DEL => {
                let mut h = GroupBTestHarness::new(PILLAR_CONTRACT, 200, 10, SporkFlags::default());
                DelegationInfo {
                    backer: owner,
                    name: zenon_abi::GoString::from("pillar-1"),
                }
                .save(&mut h.ctx.storage_mut())
                .unwrap();
                let blk = AccountBlock {
                    address: owner,
                    amount: WireInt::ZERO,
                    data: ABI_PILLARS.pack_method_panic(UNDELEGATE_METHOD_NAME, &[]),
                    ..Default::default()
                };
                UndelegateMethod {
                    method_name: UNDELEGATE_METHOD_NAME,
                }
                .receive_block(&mut h.ctx, &blk)
                .unwrap();
                assert!(definition::get_delegation_info(&h.ctx.storage(), owner).is_ok());
            }
            _ => unreachable!(),
        }

        let fired = bend_faults::take_armed_faults();
        assert_eq!(fired, vec![armed.as_str()]);
    }
}
