//! 1:1 port of Go `vm/embedded/implementation/guardian_majority_test.go`.
//!
//! Tests `CheckNominatedGuardians`, `NominateGuardians` spork gating on Bridge and Liquidity,
//! `ProposeAdministrator` majority thresholds (5..=1000), pre-spork `uint8` truncation at 512,
//! repeat votes, and decisive final-slot votes.

use std::sync::Arc;

use num_bigint::BigInt;
use zenon_abi::constants::{VmError, MAX_GUARDIANS};
use zenon_abi::definition::{
    self, BridgeInfoVariable, LiquidityInfo, SecurityInfoVariable, ABI_BRIDGE, ABI_LIQUIDITY,
    NOMINATE_GUARDIANS_METHOD_NAME, PROPOSE_ADMINISTRATOR_METHOD_NAME,
};
use zenon_abi::GoString;
use zenon_chain::store::Account;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{
    Address, ADDRESS_SIZE, BRIDGE_CONTRACT, LIQUIDITY_CONTRACT, USER_ADDR_BYTE,
};
use zenon_nom::AccountBlock;

use crate::embedded::implementation::common::check_nominated_guardians;
use crate::embedded::implementation::group_a::bridge::{
    NominateGuardiansMethod, ProposeAdministratorMethod,
};
use crate::embedded::implementation::group_a::liquidity::{
    NominateGuardiansLiquidity, ProposeAdministratorLiquidity,
};
use crate::embedded::implementation::group_a::test_support::{make_test_env, TestMomentumStore};
use crate::embedded::EmbeddedMethod;
use crate::vm_context::AccountVmContextImpl;

fn make_guardian_address(i: usize) -> Address {
    let mut b = [0u8; ADDRESS_SIZE];
    b[0] = USER_ADDR_BYTE;
    b[ADDRESS_SIZE - 2] = ((i >> 8) & 0xff) as u8;
    b[ADDRESS_SIZE - 1] = (i & 0xff) as u8;
    Address(b)
}

fn new_contract_ctx(
    contract: Address,
    dp_spork: bool,
) -> (AccountVmContextImpl, Arc<TestMomentumStore>) {
    let params = Arc::new(ProtocolParams::alphanet());
    let (ctx, m_store, _) = make_test_env(contract, 10, 1_000_000_000, 0, dp_spork, params);
    (ctx, m_store)
}

fn setup_active_bridge(ctx: &AccountVmContextImpl, admin: Address, guardians: &[Address]) {
    BridgeInfoVariable {
        administrator: admin,
        compressed_tss_ecdsa_pub_key: GoString::new(),
        decompressed_tss_ecdsa_pub_key: GoString::new(),
        allow_key_gen: false,
        halted: false,
        unhalted_at: 0,
        unhalt_duration_in_momentums: 0,
        tss_nonce: 0,
        metadata: GoString::new(),
    }
    .save(&*ctx.storage())
    .unwrap();

    SecurityInfoVariable {
        guardians: guardians.to_vec(),
        guardians_votes: vec![Address::ZERO; guardians.len()],
        administrator_delay: 10,
        soft_delay: 10,
    }
    .save(&*ctx.storage())
    .unwrap();
}

fn setup_active_liquidity(ctx: &AccountVmContextImpl, admin: Address, guardians: &[Address]) {
    let liq_info = LiquidityInfo {
        administrator: admin,
        is_halted: false,
        znn_reward: BigInt::ZERO,
        qsr_reward: BigInt::ZERO,
        token_tuples: Vec::new(),
    };
    definition::encode_liquidity_info(&liq_info)
        .unwrap()
        .save(&*ctx.storage())
        .unwrap();

    SecurityInfoVariable {
        guardians: guardians.to_vec(),
        guardians_votes: vec![Address::ZERO; guardians.len()],
        administrator_delay: 10,
        soft_delay: 10,
    }
    .save(&*ctx.storage())
    .unwrap();
}

fn setup_emergency_bridge(ctx: &AccountVmContextImpl, guardians: &[Address]) {
    setup_active_bridge(ctx, Address::ZERO, guardians);
}

fn setup_emergency_liquidity(ctx: &AccountVmContextImpl, guardians: &[Address]) {
    setup_active_liquidity(ctx, Address::ZERO, guardians);
}

/// 1:1 port of Go `TestGuardian_CheckNominatedGuardians`.
#[test]
fn test_guardian_check_nominated_guardians() {
    let params = ProtocolParams::alphanet();

    // < MinGuardians (4)
    let guardians4: Vec<Address> = (1..=4).map(make_guardian_address).collect();
    assert!(check_nominated_guardians(&guardians4, &params)
        .unwrap_err()
        .is_vm_error(VmError::InvalidGuardians));

    // MinGuardians (5)
    let guardians5: Vec<Address> = (1..=5).map(make_guardian_address).collect();
    assert!(check_nominated_guardians(&guardians5, &params).is_ok());

    // MaxGuardians (30)
    let guardians_max: Vec<Address> = (1..=MAX_GUARDIANS).map(make_guardian_address).collect();
    assert!(check_nominated_guardians(&guardians_max, &params).is_ok());

    // MaxGuardians + 1 (31)
    let guardians_over: Vec<Address> = (1..=MAX_GUARDIANS + 1).map(make_guardian_address).collect();
    assert!(check_nominated_guardians(&guardians_over, &params)
        .unwrap_err()
        .is_vm_error(VmError::InvalidGuardians));

    // Duplicates within 5 guardians
    let mut guardians_dup: Vec<Address> = (1..=4).map(make_guardian_address).collect();
    guardians_dup.push(make_guardian_address(1));
    assert!(check_nominated_guardians(&guardians_dup, &params)
        .unwrap_err()
        .is_vm_error(VmError::InvalidGuardians));
}

/// 1:1 port of Go `TestGuardian_NominateGuardians_ReceiveBlock_SporkGating`.
#[test]
fn test_guardian_nominate_guardians_receive_block_spork_gating() {
    let initial_guardians: Vec<Address> = (10..15).map(make_guardian_address).collect();
    let mut guardians_dup: Vec<Address> = (1..=4).map(make_guardian_address).collect();
    guardians_dup.push(make_guardian_address(1));
    let guardians_oversized: Vec<Address> =
        (1..=MAX_GUARDIANS + 1).map(make_guardian_address).collect();
    let admin = make_guardian_address(999);

    // --- Bridge Pre-Spork ---
    {
        let (mut ctx, m_store) = new_contract_ctx(BRIDGE_CONTRACT, false);
        setup_active_bridge(&ctx, admin, &initial_guardians);
        let method = NominateGuardiansMethod {
            method_name: NOMINATE_GUARDIANS_METHOD_NAME,
        };

        let mut send_dup = AccountBlock {
            address: admin,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                NOMINATE_GUARDIANS_METHOD_NAME,
                &[guardians_dup.as_slice().into()],
            ),
            amount: BigInt::ZERO,
            ..Default::default()
        };
        method.receive_block(&mut ctx, &mut send_dup).unwrap();
        m_store.set_height(21);
        method.receive_block(&mut ctx, &mut send_dup).unwrap();
        let sec = definition::get_security_info_variable(&*ctx.storage()).unwrap();
        assert_eq!(sec.guardians.len(), guardians_dup.len());

        let mut send_over = AccountBlock {
            address: admin,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                NOMINATE_GUARDIANS_METHOD_NAME,
                &[guardians_oversized.as_slice().into()],
            ),
            amount: BigInt::ZERO,
            ..Default::default()
        };
        method.receive_block(&mut ctx, &mut send_over).unwrap();
        m_store.set_height(32);
        method.receive_block(&mut ctx, &mut send_over).unwrap();
        let sec = definition::get_security_info_variable(&*ctx.storage()).unwrap();
        assert_eq!(sec.guardians.len(), guardians_oversized.len());
    }

    // --- Bridge Post-Spork ---
    {
        let (mut ctx, _) = new_contract_ctx(BRIDGE_CONTRACT, true);
        setup_active_bridge(&ctx, admin, &initial_guardians);
        let method = NominateGuardiansMethod {
            method_name: NOMINATE_GUARDIANS_METHOD_NAME,
        };

        let mut send_dup = AccountBlock {
            address: admin,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                NOMINATE_GUARDIANS_METHOD_NAME,
                &[guardians_dup.as_slice().into()],
            ),
            amount: BigInt::ZERO,
            ..Default::default()
        };
        assert!(method
            .validate_send_block_dynamic_plasma(&send_dup, &ProtocolParams::alphanet())
            .unwrap_err()
            .is_vm_error(VmError::InvalidGuardians));
        assert!(method
            .receive_block(&mut ctx, &mut send_dup)
            .unwrap_err()
            .is_vm_error(VmError::InvalidGuardians));
        assert_eq!(
            definition::get_security_info_variable(&*ctx.storage())
                .unwrap()
                .guardians
                .len(),
            initial_guardians.len()
        );
        assert!(definition::get_time_challenge_info_variable(
            &*ctx.storage(),
            NOMINATE_GUARDIANS_METHOD_NAME
        )
        .unwrap()
        .is_none());

        let mut send_over = AccountBlock {
            address: admin,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                NOMINATE_GUARDIANS_METHOD_NAME,
                &[guardians_oversized.as_slice().into()],
            ),
            amount: BigInt::ZERO,
            ..Default::default()
        };
        assert!(method
            .validate_send_block_dynamic_plasma(&send_over, &ProtocolParams::alphanet())
            .unwrap_err()
            .is_vm_error(VmError::InvalidGuardians));
        assert!(method
            .receive_block(&mut ctx, &mut send_over)
            .unwrap_err()
            .is_vm_error(VmError::InvalidGuardians));
        assert_eq!(
            definition::get_security_info_variable(&*ctx.storage())
                .unwrap()
                .guardians
                .len(),
            initial_guardians.len()
        );
        assert!(definition::get_time_challenge_info_variable(
            &*ctx.storage(),
            NOMINATE_GUARDIANS_METHOD_NAME
        )
        .unwrap()
        .is_none());
    }

    // --- Liquidity Pre-Spork ---
    {
        let (mut ctx, m_store) = new_contract_ctx(LIQUIDITY_CONTRACT, false);
        setup_active_liquidity(&ctx, admin, &initial_guardians);
        let method = NominateGuardiansLiquidity {
            method_name: NOMINATE_GUARDIANS_METHOD_NAME,
        };

        let mut send_dup = AccountBlock {
            address: admin,
            to_address: LIQUIDITY_CONTRACT,
            data: ABI_LIQUIDITY.pack_method_panic(
                NOMINATE_GUARDIANS_METHOD_NAME,
                &[guardians_dup.as_slice().into()],
            ),
            amount: BigInt::ZERO,
            ..Default::default()
        };
        method.receive_block(&mut ctx, &mut send_dup).unwrap();
        m_store.set_height(21);
        method.receive_block(&mut ctx, &mut send_dup).unwrap();
        let sec = definition::get_security_info_variable(&*ctx.storage()).unwrap();
        assert_eq!(sec.guardians.len(), guardians_dup.len());

        let mut send_over = AccountBlock {
            address: admin,
            to_address: LIQUIDITY_CONTRACT,
            data: ABI_LIQUIDITY.pack_method_panic(
                NOMINATE_GUARDIANS_METHOD_NAME,
                &[guardians_oversized.as_slice().into()],
            ),
            amount: BigInt::ZERO,
            ..Default::default()
        };
        method.receive_block(&mut ctx, &mut send_over).unwrap();
        m_store.set_height(32);
        method.receive_block(&mut ctx, &mut send_over).unwrap();
        let sec = definition::get_security_info_variable(&*ctx.storage()).unwrap();
        assert_eq!(sec.guardians.len(), guardians_oversized.len());
    }

    // --- Liquidity Post-Spork ---
    {
        let (mut ctx, _) = new_contract_ctx(LIQUIDITY_CONTRACT, true);
        setup_active_liquidity(&ctx, admin, &initial_guardians);
        let method = NominateGuardiansLiquidity {
            method_name: NOMINATE_GUARDIANS_METHOD_NAME,
        };

        let mut send_dup = AccountBlock {
            address: admin,
            to_address: LIQUIDITY_CONTRACT,
            data: ABI_LIQUIDITY.pack_method_panic(
                NOMINATE_GUARDIANS_METHOD_NAME,
                &[guardians_dup.as_slice().into()],
            ),
            amount: BigInt::ZERO,
            ..Default::default()
        };
        assert!(method
            .validate_send_block_dynamic_plasma(&send_dup, &ProtocolParams::alphanet())
            .unwrap_err()
            .is_vm_error(VmError::InvalidGuardians));
        assert!(method
            .receive_block(&mut ctx, &mut send_dup)
            .unwrap_err()
            .is_vm_error(VmError::InvalidGuardians));
        assert_eq!(
            definition::get_security_info_variable(&*ctx.storage())
                .unwrap()
                .guardians
                .len(),
            initial_guardians.len()
        );
        assert!(definition::get_time_challenge_info_variable(
            &*ctx.storage(),
            NOMINATE_GUARDIANS_METHOD_NAME
        )
        .unwrap()
        .is_none());

        let mut send_over = AccountBlock {
            address: admin,
            to_address: LIQUIDITY_CONTRACT,
            data: ABI_LIQUIDITY.pack_method_panic(
                NOMINATE_GUARDIANS_METHOD_NAME,
                &[guardians_oversized.as_slice().into()],
            ),
            amount: BigInt::ZERO,
            ..Default::default()
        };
        assert!(method
            .validate_send_block_dynamic_plasma(&send_over, &ProtocolParams::alphanet())
            .unwrap_err()
            .is_vm_error(VmError::InvalidGuardians));
        assert!(method
            .receive_block(&mut ctx, &mut send_over)
            .unwrap_err()
            .is_vm_error(VmError::InvalidGuardians));
        assert_eq!(
            definition::get_security_info_variable(&*ctx.storage())
                .unwrap()
                .guardians
                .len(),
            initial_guardians.len()
        );
        assert!(definition::get_time_challenge_info_variable(
            &*ctx.storage(),
            NOMINATE_GUARDIANS_METHOD_NAME
        )
        .unwrap()
        .is_none());
    }
}

/// 1:1 port of Go `TestGuardian_ProposeAdministrator_ThresholdsPostSpork`.
#[test]
fn test_guardian_propose_administrator_thresholds_post_spork() {
    let test_sizes = [5usize, 255, 256, 510, 511, 512, 513, 1000];
    let new_admin = make_guardian_address(9999);

    for size in test_sizes {
        let guardians: Vec<Address> = (1..=size).map(make_guardian_address).collect();
        let threshold = size / 2;

        // Bridge
        {
            let (mut ctx, _) = new_contract_ctx(BRIDGE_CONTRACT, true);
            setup_emergency_bridge(&ctx, &guardians);
            let method = ProposeAdministratorMethod {
                method_name: PROPOSE_ADMINISTRATOR_METHOD_NAME,
            };
            let data = ABI_BRIDGE
                .pack_method_panic(PROPOSE_ADMINISTRATOR_METHOD_NAME, &[new_admin.into()]);

            for &g in &guardians[..threshold] {
                let mut blk = AccountBlock {
                    address: g,
                    to_address: BRIDGE_CONTRACT,
                    data: data.clone(),
                    amount: BigInt::ZERO,
                    ..Default::default()
                };
                method.receive_block(&mut ctx, &mut blk).unwrap();
            }
            assert!(
                definition::get_bridge_info_variable(&*ctx.storage())
                    .unwrap()
                    .administrator
                    .is_zero(),
                "bridge size {size}: elected prematurely at threshold {threshold}"
            );

            let mut elect = AccountBlock {
                address: guardians[threshold],
                to_address: BRIDGE_CONTRACT,
                data,
                amount: BigInt::ZERO,
                ..Default::default()
            };
            method.receive_block(&mut ctx, &mut elect).unwrap();
            assert_eq!(
                definition::get_bridge_info_variable(&*ctx.storage())
                    .unwrap()
                    .administrator,
                new_admin,
                "bridge size {size}: failed to elect at threshold+1"
            );
        }

        // Liquidity
        {
            let (mut ctx, _) = new_contract_ctx(LIQUIDITY_CONTRACT, true);
            setup_emergency_liquidity(&ctx, &guardians);
            let method = ProposeAdministratorLiquidity {
                method_name: PROPOSE_ADMINISTRATOR_METHOD_NAME,
            };
            let data = ABI_LIQUIDITY
                .pack_method_panic(PROPOSE_ADMINISTRATOR_METHOD_NAME, &[new_admin.into()]);

            for &g in &guardians[..threshold] {
                let mut blk = AccountBlock {
                    address: g,
                    to_address: LIQUIDITY_CONTRACT,
                    data: data.clone(),
                    amount: BigInt::ZERO,
                    ..Default::default()
                };
                method.receive_block(&mut ctx, &mut blk).unwrap();
            }
            assert!(
                definition::get_liquidity_info(&*ctx.storage())
                    .unwrap()
                    .administrator
                    .is_zero(),
                "liquidity size {size}: elected prematurely at threshold {threshold}"
            );

            let mut elect = AccountBlock {
                address: guardians[threshold],
                to_address: LIQUIDITY_CONTRACT,
                data,
                amount: BigInt::ZERO,
                ..Default::default()
            };
            method.receive_block(&mut ctx, &mut elect).unwrap();
            assert_eq!(
                definition::get_liquidity_info(&*ctx.storage())
                    .unwrap()
                    .administrator,
                new_admin,
                "liquidity size {size}: failed to elect at threshold+1"
            );
        }
    }
}

/// 1:1 port of Go `TestGuardian_ProposeAdministrator_PreSporkTruncation`.
#[test]
fn test_guardian_propose_administrator_pre_spork_truncation() {
    let new_admin = make_guardian_address(9999);
    let guardians: Vec<Address> = (1..=512).map(make_guardian_address).collect();

    // Bridge
    {
        let method = ProposeAdministratorMethod {
            method_name: PROPOSE_ADMINISTRATOR_METHOD_NAME,
        };
        let mut send1 = AccountBlock {
            address: guardians[0],
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE
                .pack_method_panic(PROPOSE_ADMINISTRATOR_METHOD_NAME, &[new_admin.into()]),
            amount: BigInt::ZERO,
            ..Default::default()
        };

        let (mut ctx_pre, _) = new_contract_ctx(BRIDGE_CONTRACT, false);
        setup_emergency_bridge(&ctx_pre, &guardians);
        method.receive_block(&mut ctx_pre, &mut send1).unwrap();
        assert_eq!(
            definition::get_bridge_info_variable(&*ctx_pre.storage())
                .unwrap()
                .administrator,
            new_admin
        );

        let (mut ctx_post, _) = new_contract_ctx(BRIDGE_CONTRACT, true);
        setup_emergency_bridge(&ctx_post, &guardians);
        method.receive_block(&mut ctx_post, &mut send1).unwrap();
        assert!(definition::get_bridge_info_variable(&*ctx_post.storage())
            .unwrap()
            .administrator
            .is_zero());
    }

    // Liquidity
    {
        let method = ProposeAdministratorLiquidity {
            method_name: PROPOSE_ADMINISTRATOR_METHOD_NAME,
        };
        let mut send1 = AccountBlock {
            address: guardians[0],
            to_address: LIQUIDITY_CONTRACT,
            data: ABI_LIQUIDITY
                .pack_method_panic(PROPOSE_ADMINISTRATOR_METHOD_NAME, &[new_admin.into()]),
            amount: BigInt::ZERO,
            ..Default::default()
        };

        let (mut ctx_pre, _) = new_contract_ctx(LIQUIDITY_CONTRACT, false);
        setup_emergency_liquidity(&ctx_pre, &guardians);
        method.receive_block(&mut ctx_pre, &mut send1).unwrap();
        assert_eq!(
            definition::get_liquidity_info(&*ctx_pre.storage())
                .unwrap()
                .administrator,
            new_admin
        );

        let (mut ctx_post, _) = new_contract_ctx(LIQUIDITY_CONTRACT, true);
        setup_emergency_liquidity(&ctx_post, &guardians);
        method.receive_block(&mut ctx_post, &mut send1).unwrap();
        assert!(definition::get_liquidity_info(&*ctx_post.storage())
            .unwrap()
            .administrator
            .is_zero());
    }
}

/// 1:1 port of Go `TestGuardian_ProposeAdministrator_RepeatVoteCountsOnce`.
#[test]
fn test_guardian_propose_administrator_repeat_vote_counts_once() {
    let guardians: Vec<Address> = (1..=5).map(make_guardian_address).collect();
    let candidate = make_guardian_address(888);

    // Bridge
    {
        let (mut ctx, _) = new_contract_ctx(BRIDGE_CONTRACT, true);
        setup_emergency_bridge(&ctx, &guardians);
        let method = ProposeAdministratorMethod {
            method_name: PROPOSE_ADMINISTRATOR_METHOD_NAME,
        };
        let mut send = AccountBlock {
            address: guardians[0],
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE
                .pack_method_panic(PROPOSE_ADMINISTRATOR_METHOD_NAME, &[candidate.into()]),
            amount: BigInt::ZERO,
            ..Default::default()
        };
        for _ in 0..10 {
            method.receive_block(&mut ctx, &mut send).unwrap();
        }
        assert!(definition::get_bridge_info_variable(&*ctx.storage())
            .unwrap()
            .administrator
            .is_zero());
    }

    // Liquidity
    {
        let (mut ctx, _) = new_contract_ctx(LIQUIDITY_CONTRACT, true);
        setup_emergency_liquidity(&ctx, &guardians);
        let method = ProposeAdministratorLiquidity {
            method_name: PROPOSE_ADMINISTRATOR_METHOD_NAME,
        };
        let mut send = AccountBlock {
            address: guardians[0],
            to_address: LIQUIDITY_CONTRACT,
            data: ABI_LIQUIDITY
                .pack_method_panic(PROPOSE_ADMINISTRATOR_METHOD_NAME, &[candidate.into()]),
            amount: BigInt::ZERO,
            ..Default::default()
        };
        for _ in 0..10 {
            method.receive_block(&mut ctx, &mut send).unwrap();
        }
        assert!(definition::get_liquidity_info(&*ctx.storage())
            .unwrap()
            .administrator
            .is_zero());
    }
}

/// 1:1 port of Go `TestGuardian_ProposeAdministrator_FinalVoteDecisive`.
#[test]
fn test_guardian_propose_administrator_final_vote_decisive() {
    let new_admin = make_guardian_address(9999);
    let other_candidate = make_guardian_address(8888);

    for size in [510usize, 511] {
        let guardians: Vec<Address> = (1..=size).map(make_guardian_address).collect();
        let threshold = size / 2;
        let last = size - 1;

        // Bridge
        {
            let (mut ctx, _) = new_contract_ctx(BRIDGE_CONTRACT, true);
            setup_emergency_bridge(&ctx, &guardians);
            let mut sec = definition::get_security_info_variable(&*ctx.storage()).unwrap();
            sec.guardians_votes[..threshold].fill(new_admin);
            sec.guardians_votes[threshold..last].fill(other_candidate);
            sec.save(&*ctx.storage()).unwrap();

            let method = ProposeAdministratorMethod {
                method_name: PROPOSE_ADMINISTRATOR_METHOD_NAME,
            };
            let mut send_final = AccountBlock {
                address: guardians[last],
                to_address: BRIDGE_CONTRACT,
                data: ABI_BRIDGE
                    .pack_method_panic(PROPOSE_ADMINISTRATOR_METHOD_NAME, &[new_admin.into()]),
                amount: BigInt::ZERO,
                ..Default::default()
            };
            method.receive_block(&mut ctx, &mut send_final).unwrap();

            assert_eq!(
                definition::get_bridge_info_variable(&*ctx.storage())
                    .unwrap()
                    .administrator,
                new_admin
            );
            let sec_after = definition::get_security_info_variable(&*ctx.storage()).unwrap();
            assert!(sec_after.guardians_votes.iter().all(|v| v.is_zero()));
        }

        // Liquidity
        {
            let (mut ctx, _) = new_contract_ctx(LIQUIDITY_CONTRACT, true);
            setup_emergency_liquidity(&ctx, &guardians);
            let mut sec = definition::get_security_info_variable(&*ctx.storage()).unwrap();
            sec.guardians_votes[..threshold].fill(new_admin);
            sec.guardians_votes[threshold..last].fill(other_candidate);
            sec.save(&*ctx.storage()).unwrap();

            let method = ProposeAdministratorLiquidity {
                method_name: PROPOSE_ADMINISTRATOR_METHOD_NAME,
            };
            let mut send_final = AccountBlock {
                address: guardians[last],
                to_address: LIQUIDITY_CONTRACT,
                data: ABI_LIQUIDITY
                    .pack_method_panic(PROPOSE_ADMINISTRATOR_METHOD_NAME, &[new_admin.into()]),
                amount: BigInt::ZERO,
                ..Default::default()
            };
            method.receive_block(&mut ctx, &mut send_final).unwrap();

            assert_eq!(
                definition::get_liquidity_info(&*ctx.storage())
                    .unwrap()
                    .administrator,
                new_admin
            );
            let sec_after = definition::get_security_info_variable(&*ctx.storage()).unwrap();
            assert!(sec_after.guardians_votes.iter().all(|v| v.is_zero()));
        }
    }
}
