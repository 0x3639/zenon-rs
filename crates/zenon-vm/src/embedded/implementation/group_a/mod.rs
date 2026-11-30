//! Wave 4B Group A embedded contract implementations.
//!
//! Owns the 6 embedded contracts:
//! - [`token`] (`TokenContract`)
//! - [`swap`] (`SwapContract` + legacy swap secp256k1 helpers)
//! - [`spork`] (`SporkContract`)
//! - [`accelerator`] (`AcceleratorContract`)
//! - [`liquidity`] (`LiquidityContract`)
//! - [`bridge`] (`BridgeContract`)
//!
//! Registered into [`crate::embedded`] via [`contracts_for_sporks`] (and [`contracts`]) matching
//! Go `vm/embedded/embedded.go` 1:1.

pub mod accelerator;
pub mod bridge;
pub mod liquidity;
pub mod spork;
pub mod swap;
pub mod token;

#[cfg(test)]
mod guardian_majority_tests;
#[cfg(test)]
pub(crate) mod test_support;

use std::sync::Arc;

use zenon_abi::constants::ALPHANET_PLASMA_TABLE;
use zenon_abi::definition::{
    ABI_ACCELERATOR, ABI_BRIDGE, ABI_LIQUIDITY, ABI_SPORK, ABI_SWAP, ABI_TOKEN,
    ADD_PHASE_METHOD_NAME, BURN_METHOD_NAME, BURN_ZNN_METHOD_NAME,
    CANCEL_LIQUIDITY_STAKE_METHOD_NAME, CHANGE_ADMINISTRATOR_METHOD_NAME,
    CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME, COLLECT_REWARD_METHOD_NAME, CREATE_PROJECT_METHOD_NAME,
    DONATE_METHOD_NAME, EMERGENCY_METHOD_NAME, FUND_METHOD_NAME, HALT_METHOD_NAME,
    ISSUE_METHOD_NAME, LIQUIDITY_STAKE_METHOD_NAME, MINT_METHOD_NAME,
    NOMINATE_GUARDIANS_METHOD_NAME, PROPOSE_ADMINISTRATOR_METHOD_NAME, REDEEM_UNWRAP_METHOD_NAME,
    REMOVE_NETWORK_METHOD_NAME, REMOVE_TOKEN_PAIR_METHOD_NAME, RETRIEVE_ASSETS_METHOD_NAME,
    REVOKE_UNWRAP_REQUEST_METHOD_NAME, SET_ADDITIONAL_REWARD_METHOD_NAME,
    SET_ALLOW_KEYGEN_METHOD_NAME, SET_BRIDGE_METADATA_METHOD_NAME, SET_IS_HALTED_METHOD_NAME,
    SET_NETWORK_METADATA_METHOD_NAME, SET_NETWORK_METHOD_NAME, SET_ORCHESTRATOR_INFO_METHOD_NAME,
    SET_TOKEN_PAIR_METHOD, SET_TOKEN_TUPLE_METHOD_NAME, SPORK_ACTIVATE_METHOD_NAME,
    SPORK_CREATE_METHOD_NAME, UNHALT_METHOD_NAME, UNLOCK_LIQUIDITY_STAKE_ENTRIES_METHOD_NAME,
    UNWRAP_TOKEN_METHOD_NAME, UPDATE_METHOD_NAME, UPDATE_PHASE_METHOD_NAME,
    UPDATE_TOKEN_METHOD_NAME, UPDATE_WRAP_REQUEST_METHOD_NAME, VOTE_BY_NAME_METHOD_NAME,
    VOTE_BY_PROD_ADDRESS_METHOD_NAME, WRAP_TOKEN_METHOD_NAME,
};
use zenon_common::types::{
    Address, ACCELERATOR_CONTRACT, BRIDGE_CONTRACT, LIQUIDITY_CONTRACT, SPORK_CONTRACT,
    SWAP_CONTRACT, TOKEN_CONTRACT,
};

use crate::embedded::implementation::common::{
    CollectRewardMethod, DonateMethod, VoteByNameMethod, VoteByProdAddressMethod,
};
use crate::embedded::{EmbeddedMethod, SimpleContract, SporkFlags};

pub use accelerator::{
    is_accelerator_running, AddPhaseMethod, CreateProjectMethod, UpdateEmbeddedAcceleratorMethod,
    UpdatePhaseMethod,
};
pub use bridge::{
    can_perform_action, check_bridge_halted, check_bridge_initialized,
    check_compressed_ecdsa_pub_key, check_ecdsa_signature, check_network_and_pair_exist,
    check_orchestrator_info_initialized, check_signature_string_length, evm_hex_to_address,
    get_basic_method_message, get_change_pub_key_message, get_message_to_sign_evm,
    get_unwrap_token_request_message, get_wrap_token_request_message, hash_by_network_class,
    is_evm_hex_address, is_json, ChangeAdministratorMethod, ChangeTssECDSAPubKeyMethod,
    EmergencyMethod, HaltMethod, NominateGuardiansMethod, ProposeAdministratorMethod, RedeemMethod,
    RemoveNetworkMethod, RemoveTokenPairMethod, RevokeUnwrapRequestMethod, SetAllowKeygenMethod,
    SetBridgeMetadataMethod, SetNetworkMetadataMethod, SetNetworkMethod, SetOrchestratorInfoMethod,
    SetTokenPairMethod, UnhaltMethod, UnwrapTokenMethod, UpdateWrapRequestMethod, WrapTokenMethod,
};
pub use liquidity::{
    check_token_tuple_percentages, BurnZnnMethod, CancelLiquidityStakeMethod,
    ChangeAdministratorLiquidity, EmergencyLiquidity, FundMethod, LiquidityStakeMethod,
    NominateGuardiansLiquidity, ProposeAdministratorLiquidity, SetAdditionalReward, SetIsHalted,
    SetTokenTupleMethod, UnlockLiquidityStakeEntries, UpdateEmbeddedLiquidityMethod,
    UpdateRewardEmbeddedLiquidityMethod,
};
pub use spork::{ActivateSporkMethod, CreateSporkMethod};
pub use swap::{
    apply_decay, check_swap_signature, get_swap_message, pub_key_to_key_id, pub_key_to_key_id_hash,
    sign_legacy_pillar_message, sign_retrieve_assets_message, SwapRetrieveAssetsMethod,
    SWAP_RETRIEVE_ASSETS, SWAP_RETRIEVE_LEGACY_PILLAR,
};
pub use token::{BurnMethod, IssueMethod, MintMethod, UpdateTokenMethod};

fn token_contract() -> (Address, SimpleContract) {
    (
        TOKEN_CONTRACT,
        SimpleContract::from_entries(
            &ABI_TOKEN,
            [
                (
                    ISSUE_METHOD_NAME,
                    Arc::new(IssueMethod {
                        method_name: ISSUE_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    MINT_METHOD_NAME,
                    Arc::new(MintMethod {
                        method_name: MINT_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    BURN_METHOD_NAME,
                    Arc::new(BurnMethod {
                        method_name: BURN_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    UPDATE_TOKEN_METHOD_NAME,
                    Arc::new(UpdateTokenMethod {
                        method_name: UPDATE_TOKEN_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
            ],
        ),
    )
}

fn swap_contract() -> (Address, SimpleContract) {
    (
        SWAP_CONTRACT,
        SimpleContract::from_entries(
            &ABI_SWAP,
            [(
                RETRIEVE_ASSETS_METHOD_NAME,
                Arc::new(SwapRetrieveAssetsMethod {
                    method_name: RETRIEVE_ASSETS_METHOD_NAME,
                }) as Arc<dyn EmbeddedMethod>,
            )],
        ),
    )
}

fn spork_contract() -> (Address, SimpleContract) {
    (
        SPORK_CONTRACT,
        SimpleContract::from_entries(
            &ABI_SPORK,
            [
                (
                    SPORK_CREATE_METHOD_NAME,
                    Arc::new(CreateSporkMethod {
                        method_name: SPORK_CREATE_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    SPORK_ACTIVATE_METHOD_NAME,
                    Arc::new(ActivateSporkMethod {
                        method_name: SPORK_ACTIVATE_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
            ],
        ),
    )
}

fn accelerator_contract(sporks: SporkFlags) -> (Address, SimpleContract) {
    if sporks.has_accelerator() {
        (
            ACCELERATOR_CONTRACT,
            SimpleContract::from_entries(
                &ABI_ACCELERATOR,
                [
                    (
                        DONATE_METHOD_NAME,
                        Arc::new(DonateMethod {
                            method_name: DONATE_METHOD_NAME,
                        }) as Arc<dyn EmbeddedMethod>,
                    ),
                    (
                        CREATE_PROJECT_METHOD_NAME,
                        Arc::new(CreateProjectMethod {
                            method_name: CREATE_PROJECT_METHOD_NAME,
                        }) as Arc<dyn EmbeddedMethod>,
                    ),
                    (
                        ADD_PHASE_METHOD_NAME,
                        Arc::new(AddPhaseMethod {
                            method_name: ADD_PHASE_METHOD_NAME,
                        }) as Arc<dyn EmbeddedMethod>,
                    ),
                    (
                        UPDATE_METHOD_NAME,
                        Arc::new(UpdateEmbeddedAcceleratorMethod {
                            method_name: UPDATE_METHOD_NAME,
                        }) as Arc<dyn EmbeddedMethod>,
                    ),
                    (
                        UPDATE_PHASE_METHOD_NAME,
                        Arc::new(UpdatePhaseMethod {
                            method_name: UPDATE_PHASE_METHOD_NAME,
                        }) as Arc<dyn EmbeddedMethod>,
                    ),
                    (
                        VOTE_BY_NAME_METHOD_NAME,
                        Arc::new(VoteByNameMethod {
                            method_name: VOTE_BY_NAME_METHOD_NAME,
                        }) as Arc<dyn EmbeddedMethod>,
                    ),
                    (
                        VOTE_BY_PROD_ADDRESS_METHOD_NAME,
                        Arc::new(VoteByProdAddressMethod {
                            method_name: VOTE_BY_PROD_ADDRESS_METHOD_NAME,
                        }) as Arc<dyn EmbeddedMethod>,
                    ),
                ],
            ),
        )
    } else {
        (
            ACCELERATOR_CONTRACT,
            SimpleContract::from_entries(
                &ABI_ACCELERATOR,
                [(
                    DONATE_METHOD_NAME,
                    Arc::new(DonateMethod {
                        method_name: DONATE_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                )],
            ),
        )
    }
}

fn liquidity_contract(sporks: SporkFlags) -> (Address, SimpleContract) {
    let mut contract = SimpleContract::from_entries(
        &ABI_LIQUIDITY,
        [
            (
                UPDATE_METHOD_NAME,
                Arc::new(UpdateEmbeddedLiquidityMethod {
                    method_name: UPDATE_METHOD_NAME,
                }) as Arc<dyn EmbeddedMethod>,
            ),
            (
                DONATE_METHOD_NAME,
                Arc::new(DonateMethod {
                    method_name: DONATE_METHOD_NAME,
                }) as Arc<dyn EmbeddedMethod>,
            ),
        ],
    );

    if sporks.has_accelerator() {
        contract.insert(
            FUND_METHOD_NAME,
            Arc::new(FundMethod {
                method_name: FUND_METHOD_NAME,
            }),
        );
        contract.insert(
            BURN_ZNN_METHOD_NAME,
            Arc::new(BurnZnnMethod {
                method_name: BURN_ZNN_METHOD_NAME,
            }),
        );
    }

    if sporks.has_bridge_and_liquidity() {
        contract.insert(
            SET_TOKEN_TUPLE_METHOD_NAME,
            Arc::new(SetTokenTupleMethod {
                method_name: SET_TOKEN_TUPLE_METHOD_NAME,
            }),
        );
        contract.insert(
            LIQUIDITY_STAKE_METHOD_NAME,
            Arc::new(LiquidityStakeMethod {
                method_name: LIQUIDITY_STAKE_METHOD_NAME,
            }),
        );
        contract.insert(
            CANCEL_LIQUIDITY_STAKE_METHOD_NAME,
            Arc::new(CancelLiquidityStakeMethod {
                method_name: CANCEL_LIQUIDITY_STAKE_METHOD_NAME,
            }),
        );
        contract.insert(
            UNLOCK_LIQUIDITY_STAKE_ENTRIES_METHOD_NAME,
            Arc::new(UnlockLiquidityStakeEntries {
                method_name: UNLOCK_LIQUIDITY_STAKE_ENTRIES_METHOD_NAME,
            }),
        );
        // Replaces the origin UpdateEmbeddedLiquidityMethod.
        contract.insert(
            UPDATE_METHOD_NAME,
            Arc::new(UpdateRewardEmbeddedLiquidityMethod {
                method_name: UPDATE_METHOD_NAME,
            }),
        );
        contract.insert(
            COLLECT_REWARD_METHOD_NAME,
            Arc::new(CollectRewardMethod {
                method_name: COLLECT_REWARD_METHOD_NAME,
                plasma: ALPHANET_PLASMA_TABLE.embedded_w_double_withdraw,
            }),
        );
        contract.insert(
            SET_IS_HALTED_METHOD_NAME,
            Arc::new(SetIsHalted {
                method_name: SET_IS_HALTED_METHOD_NAME,
            }),
        );
        contract.insert(
            SET_ADDITIONAL_REWARD_METHOD_NAME,
            Arc::new(SetAdditionalReward {
                method_name: SET_ADDITIONAL_REWARD_METHOD_NAME,
            }),
        );
        contract.insert(
            CHANGE_ADMINISTRATOR_METHOD_NAME,
            Arc::new(ChangeAdministratorLiquidity {
                method_name: CHANGE_ADMINISTRATOR_METHOD_NAME,
            }),
        );
        contract.insert(
            PROPOSE_ADMINISTRATOR_METHOD_NAME,
            Arc::new(ProposeAdministratorLiquidity {
                method_name: PROPOSE_ADMINISTRATOR_METHOD_NAME,
            }),
        );
        contract.insert(
            NOMINATE_GUARDIANS_METHOD_NAME,
            Arc::new(NominateGuardiansLiquidity {
                method_name: NOMINATE_GUARDIANS_METHOD_NAME,
            }),
        );
        contract.insert(
            EMERGENCY_METHOD_NAME,
            Arc::new(EmergencyLiquidity {
                method_name: EMERGENCY_METHOD_NAME,
            }),
        );
    }

    (LIQUIDITY_CONTRACT, contract)
}

fn bridge_contract() -> (Address, SimpleContract) {
    (
        BRIDGE_CONTRACT,
        SimpleContract::from_entries(
            &ABI_BRIDGE,
            [
                (
                    WRAP_TOKEN_METHOD_NAME,
                    Arc::new(WrapTokenMethod {
                        method_name: WRAP_TOKEN_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    UPDATE_WRAP_REQUEST_METHOD_NAME,
                    Arc::new(UpdateWrapRequestMethod {
                        method_name: UPDATE_WRAP_REQUEST_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    REDEEM_UNWRAP_METHOD_NAME,
                    Arc::new(RedeemMethod {
                        method_name: REDEEM_UNWRAP_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    UNWRAP_TOKEN_METHOD_NAME,
                    Arc::new(UnwrapTokenMethod {
                        method_name: UNWRAP_TOKEN_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    REVOKE_UNWRAP_REQUEST_METHOD_NAME,
                    Arc::new(RevokeUnwrapRequestMethod {
                        method_name: REVOKE_UNWRAP_REQUEST_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    SET_NETWORK_METHOD_NAME,
                    Arc::new(SetNetworkMethod {
                        method_name: SET_NETWORK_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    REMOVE_NETWORK_METHOD_NAME,
                    Arc::new(RemoveNetworkMethod {
                        method_name: REMOVE_NETWORK_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    SET_TOKEN_PAIR_METHOD,
                    Arc::new(SetTokenPairMethod {
                        method_name: SET_TOKEN_PAIR_METHOD,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    REMOVE_TOKEN_PAIR_METHOD_NAME,
                    Arc::new(RemoveTokenPairMethod {
                        method_name: REMOVE_TOKEN_PAIR_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    HALT_METHOD_NAME,
                    Arc::new(HaltMethod {
                        method_name: HALT_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    NOMINATE_GUARDIANS_METHOD_NAME,
                    Arc::new(NominateGuardiansMethod {
                        method_name: NOMINATE_GUARDIANS_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    UNHALT_METHOD_NAME,
                    Arc::new(UnhaltMethod {
                        method_name: UNHALT_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    PROPOSE_ADMINISTRATOR_METHOD_NAME,
                    Arc::new(ProposeAdministratorMethod {
                        method_name: PROPOSE_ADMINISTRATOR_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    EMERGENCY_METHOD_NAME,
                    Arc::new(EmergencyMethod {
                        method_name: EMERGENCY_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
                    Arc::new(ChangeTssECDSAPubKeyMethod {
                        method_name: CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    CHANGE_ADMINISTRATOR_METHOD_NAME,
                    Arc::new(ChangeAdministratorMethod {
                        method_name: CHANGE_ADMINISTRATOR_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    SET_ALLOW_KEYGEN_METHOD_NAME,
                    Arc::new(SetAllowKeygenMethod {
                        method_name: SET_ALLOW_KEYGEN_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    SET_ORCHESTRATOR_INFO_METHOD_NAME,
                    Arc::new(SetOrchestratorInfoMethod {
                        method_name: SET_ORCHESTRATOR_INFO_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    SET_BRIDGE_METADATA_METHOD_NAME,
                    Arc::new(SetBridgeMetadataMethod {
                        method_name: SET_BRIDGE_METADATA_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
                (
                    SET_NETWORK_METADATA_METHOD_NAME,
                    Arc::new(SetNetworkMetadataMethod {
                        method_name: SET_NETWORK_METADATA_METHOD_NAME,
                    }) as Arc<dyn EmbeddedMethod>,
                ),
            ],
        ),
    )
}

/// Returns the origin (pre-spork) contracts owned by Group A.
pub fn contracts() -> Vec<(Address, SimpleContract)> {
    contracts_for_sporks(SporkFlags(0))
}

/// Returns the Group A contracts active under `sporks` (normalized via the spork implication
/// ladder in [`SporkFlags::normalize`]).
pub fn contracts_for_sporks(sporks: SporkFlags) -> Vec<(Address, SimpleContract)> {
    let sporks = sporks.normalize();
    let mut out = Vec::with_capacity(6);
    out.push(token_contract());
    out.push(swap_contract());
    out.push(spork_contract());
    out.push(accelerator_contract(sporks));
    out.push(liquidity_contract(sporks));
    if sporks.has_bridge_and_liquidity() {
        out.push(bridge_contract());
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn to_map(sporks: SporkFlags) -> HashMap<Address, SimpleContract> {
        contracts_for_sporks(sporks).into_iter().collect()
    }

    #[test]
    fn spork_gating_matches_go_embedded_registry() {
        // Origin: 5 contracts (no Bridge), Accelerator only Donate, Liquidity only Update+Donate.
        let origin = to_map(SporkFlags(0));
        assert_eq!(origin.len(), 5);
        assert!(!origin.contains_key(&BRIDGE_CONTRACT));
        assert_eq!(origin[&TOKEN_CONTRACT].methods.len(), 4);
        assert_eq!(origin[&SWAP_CONTRACT].methods.len(), 1);
        assert_eq!(origin[&SPORK_CONTRACT].methods.len(), 2);
        assert_eq!(origin[&ACCELERATOR_CONTRACT].methods.len(), 1);
        assert!(origin[&ACCELERATOR_CONTRACT]
            .methods
            .contains_key(DONATE_METHOD_NAME));
        assert_eq!(origin[&LIQUIDITY_CONTRACT].methods.len(), 2);
        assert!(origin[&LIQUIDITY_CONTRACT]
            .methods
            .contains_key(UPDATE_METHOD_NAME));
        assert!(origin[&LIQUIDITY_CONTRACT]
            .methods
            .contains_key(DONATE_METHOD_NAME));

        // Accelerator spork: Accelerator gets all 7 methods, Liquidity adds Fund+BurnZnn (4 total), still no Bridge.
        let accel = to_map(SporkFlags(SporkFlags::ACCELERATOR));
        assert_eq!(accel.len(), 5);
        assert!(!accel.contains_key(&BRIDGE_CONTRACT));
        assert_eq!(accel[&ACCELERATOR_CONTRACT].methods.len(), 7);
        assert_eq!(accel[&LIQUIDITY_CONTRACT].methods.len(), 4);
        assert!(accel[&LIQUIDITY_CONTRACT]
            .methods
            .contains_key(FUND_METHOD_NAME));
        assert!(accel[&LIQUIDITY_CONTRACT]
            .methods
            .contains_key(BURN_ZNN_METHOD_NAME));

        // BridgeAndLiquidity spork (and HTLC alone via ladder): Bridge has 20 methods, Liquidity has 15 methods, Accelerator has 7 methods.
        for flags in [
            SporkFlags(SporkFlags::BRIDGE_AND_LIQUIDITY),
            SporkFlags(SporkFlags::HTLC),
            SporkFlags(
                SporkFlags::BRIDGE_AND_LIQUIDITY | SporkFlags::DYNAMIC_PLASMA | SporkFlags::PTLC,
            ),
        ] {
            let map = to_map(flags);
            assert_eq!(map.len(), 6);
            assert_eq!(map[&BRIDGE_CONTRACT].methods.len(), 20);
            assert_eq!(map[&LIQUIDITY_CONTRACT].methods.len(), 15);
            assert_eq!(map[&ACCELERATOR_CONTRACT].methods.len(), 7);
            assert_eq!(
                map[&LIQUIDITY_CONTRACT].methods[COLLECT_REWARD_METHOD_NAME]
                    .get_plasma(&ALPHANET_PLASMA_TABLE)
                    .unwrap(),
                ALPHANET_PLASMA_TABLE.embedded_w_double_withdraw
            );
        }
    }
}
