//! Cross-layer account-block verifier context tests ported 1:1 from Go
//! `verifier/account_block_context_test.go`.

use std::sync::Arc;

use zenon_abi::abi::AbiValue;
use zenon_abi::definition::{ABI_PLASMA, FUSE_METHOD_NAME};
use zenon_chain::{Chain, ChainTestHooks, Genesis as _};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::math::WireInt;
use zenon_common::types::{
    pub_key_to_address, Address, Hash, HashHeight, CONTRACT_ADDR_BYTE, PLASMA_CONTRACT,
    QSR_TOKEN_STANDARD, STAKE_CONTRACT, ZERO_HASH, ZNN_TOKEN_STANDARD,
};
use zenon_genesis::mock as g;
use zenon_genesis::new_genesis_with_params;
use zenon_node::mock::{new_mock_zenon, MockZenon, SKIP_VM_CHANGES};
use zenon_node::zenon::Zenon;
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
    BLOCK_TYPE_USER_SEND,
};
use zenon_store::{StoreConfig, VersionedStore};
use zenon_vm::new_supervisor_with_params;
use zenon_vm::verifier::{
    new_account_block_verifier_with_params, AccountBlockVerifier, VerifierError,
};

/// Attaches fresh [`ChainTestHooks`] to `chain`, counting `Chain::get_momentum_store` calls like
/// Go's `momentumStoreCountingChain` decorator.
fn momentum_store_counting(chain: &Arc<Chain>) -> Arc<ChainTestHooks> {
    let hooks = ChainTestHooks::new();
    chain.set_test_hooks(Arc::clone(&hooks));
    hooks
}

/// A started-then-stopped chain whose frontier momentum store is unavailable (Go
/// `momentumStoreCountingChain{nilFrontier: true}`).
fn closed_chain(z: &dyn MockZenon, dir: &ScratchDir) -> Arc<Chain> {
    let store = VersionedStore::open_mem(dir.path(), StoreConfig::default()).expect("open store");
    let genesis = new_genesis_with_params(&g::EMBEDDED_GENESIS, z.params());
    let chain = Chain::with_params(store, "closed", false, Some(genesis), z.params());
    chain.init().expect("init chain");
    chain.start().expect("start chain");
    chain.stop().expect("stop chain");
    assert!(chain.get_frontier_momentum_store().is_none());
    chain
}

fn no_chain_blocks(z: &dyn MockZenon) -> Vec<AccountBlock> {
    let address = pub_key_to_address(b"address-without-an-account-chain");
    let frontier = z
        .chain()
        .get_frontier_account_store(address)
        .frontier()
        .expect("frontier lookup");
    assert!(
        frontier.is_none(),
        "test address {address} unexpectedly has an account chain"
    );
    let momentum = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .get_frontier_momentum()
        .unwrap()
        .unwrap();

    [2u64, 3, 1000]
        .into_iter()
        .map(|height| AccountBlock {
            version: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address,
            to_address: address,
            height,
            previous_hash: Hash::new(b"previous"),
            momentum_acknowledged: momentum.identifier(),
            amount: WireInt::from(0_i64),
            token_standard: ZNN_TOKEN_STANDARD,
            ..AccountBlock::default()
        })
        .collect()
}

#[test]
fn test_account_block_verifier_no_account_chain_returns_previous_missing() {
    let z = new_mock_zenon();
    z.insert_momentums_to(5);

    let v = new_account_block_verifier_with_params(z.chain(), Some(z.consensus()), z.params());
    for block in no_chain_blocks(&*z) {
        let err = v
            .account_block(&block)
            .expect_err("expected ErrABPreviousMissing");
        assert_eq!(
            err,
            VerifierError::AbPreviousMissing,
            "height {}: got {err:?}",
            block.height
        );
    }
    z.stop_panic();
}

#[test]
fn test_account_block_verifier_no_account_chain_transaction_returns_previous_missing() {
    let z = new_mock_zenon();
    z.insert_momentums_to(5);

    let v = new_account_block_verifier_with_params(z.chain(), Some(z.consensus()), z.params());
    for block in no_chain_blocks(&*z) {
        let tx = AccountBlockTransaction {
            block: block.clone(),
            changes: None,
        };
        let err = v
            .account_block_transaction(&tx)
            .expect_err("expected ErrABPreviousMissing");
        assert_eq!(
            err,
            VerifierError::AbPreviousMissing,
            "height {}: got {err:?}",
            block.height
        );
    }
    z.stop_panic();
}

#[test]
fn test_account_block_verifier_first_block_of_new_account_chain_is_accepted() {
    let z = new_mock_zenon();
    z.insert_momentums_to(5);

    let frontier = z
        .chain()
        .get_frontier_account_store(g::USER10.address)
        .frontier()
        .unwrap();
    assert!(frontier.is_none());

    z.insert_send_block(
        AccountBlock {
            address: g::USER1.address,
            to_address: PLASMA_CONTRACT,
            data: ABI_PLASMA
                .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(g::USER10.address)])
                .unwrap(),
            token_standard: QSR_TOKEN_STANDARD,
            amount: WireInt::from(10 * g::ZEXP),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    );
    let send = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: g::USER10.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(100_i64),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_momentums_to(8);

    let receive = z
        .insert_receive_block(send.header(), None, None, SKIP_VM_CHANGES)
        .unwrap();
    assert_eq!(receive.height, 1);
    assert!(receive.previous_hash.is_zero());

    let frontier = z
        .chain()
        .get_frontier_account_store(g::USER10.address)
        .frontier()
        .unwrap()
        .expect("User10 frontier");
    assert_eq!(frontier.hash, receive.hash);

    z.stop_panic();
}

#[test]
fn test_account_block_verifier_embedded_address_does_not_call_get_momentum_store() {
    let z = new_mock_zenon();
    z.insert_momentums_to(2);

    let send = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: PLASMA_CONTRACT,
                data: ABI_PLASMA
                    .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(g::USER10.address)])
                    .unwrap(),
                token_standard: QSR_TOKEN_STANDARD,
                amount: WireInt::from(10 * g::ZEXP),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_momentums_to(8);

    let frontier_store = z.chain().get_frontier_momentum_store().unwrap();
    let old_momentum = frontier_store.get_momentum_by_height(1).unwrap().unwrap();
    let send_confirm_height = frontier_store
        .get_block_confirmation_height(send.hash)
        .unwrap();
    let send_confirm_momentum = frontier_store
        .get_momentum_by_height(send_confirm_height)
        .unwrap()
        .unwrap();
    let plasma_frontier = z
        .chain()
        .get_frontier_account_store(PLASMA_CONTRACT)
        .frontier()
        .unwrap()
        .expect("PlasmaContract frontier");

    let mut unregistered_bytes = [0u8; 20];
    unregistered_bytes[0] = CONTRACT_ADDR_BYTE;
    unregistered_bytes[1] = 0xaa;
    unregistered_bytes[2] = 0xbb;
    let unregistered_embedded = Address(unregistered_bytes);
    let chain_id = z.chain().chain_identifier();

    let cases = [
        (
            "contract-receive at real frontier with old MA and non-zero ZTS",
            AccountBlock {
                version: 1,
                chain_identifier: chain_id,
                block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
                address: PLASMA_CONTRACT,
                height: plasma_frontier.height + 1,
                previous_hash: plasma_frontier.hash,
                momentum_acknowledged: old_momentum.identifier(),
                token_standard: ZNN_TOKEN_STANDARD,
                from_block_hash: Hash::new(b"garbage"),
                ..AccountBlock::default()
            },
            VerifierError::AbZtsMustBeZero,
        ),
        (
            "arbitrary embedded-class address height 1 with old MA",
            AccountBlock {
                version: 1,
                chain_identifier: chain_id,
                block_type: BLOCK_TYPE_USER_SEND,
                address: unregistered_embedded,
                height: 1,
                previous_hash: ZERO_HASH,
                momentum_acknowledged: old_momentum.identifier(),
                amount: WireInt::from(0_i64),
                ..AccountBlock::default()
            },
            VerifierError::AbTypeMustBeContract,
        ),
        (
            "contract-receive replaying an already-received historical send",
            AccountBlock {
                version: 1,
                chain_identifier: chain_id,
                block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
                address: PLASMA_CONTRACT,
                height: plasma_frontier.height + 1,
                previous_hash: plasma_frontier.hash,
                momentum_acknowledged: send_confirm_momentum.identifier(),
                from_block_hash: send.hash,
                ..AccountBlock::default()
            },
            VerifierError::AbSequencerNothing,
        ),
        (
            "embedded address with non-existent MA returns ErrABMAMissing",
            AccountBlock {
                version: 1,
                chain_identifier: chain_id,
                block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
                address: PLASMA_CONTRACT,
                height: plasma_frontier.height + 1,
                previous_hash: plasma_frontier.hash,
                momentum_acknowledged: HashHeight {
                    hash: Hash::new(b"missing"),
                    height: 9999,
                },
                ..AccountBlock::default()
            },
            VerifierError::AbMaMissing,
        ),
    ];

    for (name, block, want_err) in cases {
        let counting = momentum_store_counting(&z.chain());
        let v = new_account_block_verifier_with_params(z.chain(), Some(z.consensus()), z.params());
        assert_eq!(
            v.account_block(&block).unwrap_err(),
            want_err,
            "{name}: account_block"
        );

        let want_tx_err = if want_err == VerifierError::AbMaMissing {
            VerifierError::AbMaMissing
        } else {
            VerifierError::AbHashMissing
        };
        assert_eq!(
            v.account_block_transaction(&AccountBlockTransaction {
                block: block.clone(),
                changes: None,
            })
            .unwrap_err(),
            want_tx_err,
            "{name}: account_block_transaction"
        );

        let supervisor =
            new_supervisor_with_params(Some(z.chain()), Some(z.consensus()), z.params());
        let mut block_mut = block.clone();
        let err = supervisor
            .apply_block(&mut block_mut)
            .expect_err("apply_block should fail");
        assert_eq!(
            err.to_string(),
            want_err.to_string(),
            "{name}: supervisor.apply_block"
        );
        assert_eq!(
            counting.get_momentum_store_calls(),
            0,
            "{name}: expected 0 GetMomentumStore calls"
        );
    }

    // Positive control: the counter does observe lookups made through the chain.
    let counting = momentum_store_counting(&z.chain());
    assert!(z
        .chain()
        .get_momentum_store(old_momentum.identifier())
        .is_some());
    assert_eq!(counting.get_momentum_store_calls(), 1);

    z.stop_panic();
}

#[test]
fn test_account_block_verifier_embedded_sequencer_rejects_out_of_order_without_rollback() {
    let z = new_mock_zenon();
    z.insert_momentums_to(2);

    let send1 = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: PLASMA_CONTRACT,
                data: ABI_PLASMA
                    .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(g::USER10.address)])
                    .unwrap(),
                token_standard: QSR_TOKEN_STANDARD,
                amount: WireInt::from(10 * g::ZEXP),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    let send2 = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: PLASMA_CONTRACT,
                data: ABI_PLASMA
                    .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(g::USER10.address)])
                    .unwrap(),
                token_standard: QSR_TOKEN_STANDARD,
                amount: WireInt::from(10 * g::ZEXP),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_new_momentum();

    let frontier_store = z.chain().get_frontier_momentum_store().unwrap();
    let plasma_confirmed = frontier_store.account_store(PLASMA_CONTRACT);
    let front = plasma_confirmed
        .sequencer_front(&frontier_store.account_mailbox(PLASMA_CONTRACT))
        .unwrap()
        .expect("sequencer front");
    assert_eq!(front.hash_height.hash, send1.hash);

    let confirm_height = frontier_store
        .get_block_confirmation_height(send2.hash)
        .unwrap();
    let confirm_momentum = frontier_store
        .get_momentum_by_height(confirm_height)
        .unwrap()
        .unwrap();
    let plasma_frontier = plasma_confirmed.identifier().unwrap();

    let counting = momentum_store_counting(&z.chain());
    let v = new_account_block_verifier_with_params(z.chain(), Some(z.consensus()), z.params());

    let valid_receive = AccountBlock {
        version: 1,
        chain_identifier: z.chain().chain_identifier(),
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        address: PLASMA_CONTRACT,
        height: plasma_frontier.height + 1,
        previous_hash: plasma_frontier.hash,
        momentum_acknowledged: confirm_momentum.identifier(),
        from_block_hash: send1.hash,
        ..AccountBlock::default()
    };
    v.account_block(&valid_receive)
        .expect("valid receive for sequencer front must pass");

    let out_of_order = AccountBlock {
        version: 1,
        chain_identifier: z.chain().chain_identifier(),
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        address: PLASMA_CONTRACT,
        height: plasma_frontier.height + 1,
        previous_hash: plasma_frontier.hash,
        momentum_acknowledged: confirm_momentum.identifier(),
        from_block_hash: send2.hash,
        ..AccountBlock::default()
    };
    assert_eq!(
        v.account_block(&out_of_order).unwrap_err(),
        VerifierError::AbSequencerNotNext
    );
    assert_eq!(
        counting.get_momentum_store_calls(),
        0,
        "expected 0 GetMomentumStore calls"
    );

    z.stop_panic();
}

/// A node without a frontier store can't tell anything about the block (go-zenon-v1
/// `getAccountBlockContext`).
#[test]
fn test_account_block_verifier_nil_frontier_store_is_an_internal_error() {
    let z = new_mock_zenon();
    let dir = ScratchDir::new("zenon-verifier-closed").unwrap();
    let nil_chain = closed_chain(&*z, &dir);
    let v = new_account_block_verifier_with_params(nil_chain, None, z.params());

    let block = AccountBlock {
        version: 1,
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        address: STAKE_CONTRACT,
        height: 1,
        momentum_acknowledged: HashHeight {
            hash: Hash::new(b"m1"),
            height: 1,
        },
        ..AccountBlock::default()
    };
    let missing = || VerifierError::internal("frontier momentum store missing");
    assert_eq!(v.account_block(&block).unwrap_err(), missing());
    assert_eq!(
        v.account_block_transaction(&AccountBlockTransaction {
            block,
            changes: None,
        })
        .unwrap_err(),
        missing()
    );

    z.stop_panic();
}

#[test]
fn test_account_block_transaction_verifier_descendant_ma_mismatch_rejected_directly() {
    let z = new_mock_zenon();
    z.insert_momentums_to(4);

    let frontier_store = z.chain().get_frontier_momentum_store().unwrap();
    let m2 = frontier_store.get_momentum_by_height(2).unwrap().unwrap();
    let m3 = frontier_store.get_momentum_by_height(3).unwrap().unwrap();

    let stake_frontier = z
        .chain()
        .get_frontier_account_store(STAKE_CONTRACT)
        .identifier()
        .unwrap();
    let mut descendant = AccountBlock {
        version: 1,
        chain_identifier: z.chain().chain_identifier(),
        block_type: BLOCK_TYPE_CONTRACT_SEND,
        address: STAKE_CONTRACT,
        to_address: g::USER1.address,
        amount: WireInt::from(1_i64),
        token_standard: ZNN_TOKEN_STANDARD,
        height: stake_frontier.height + 1,
        previous_hash: stake_frontier.hash,
        momentum_acknowledged: m2.identifier(),
        ..AccountBlock::default()
    };
    descendant.hash = descendant.compute_hash();

    let mut parent = AccountBlock {
        version: 1,
        chain_identifier: z.chain().chain_identifier(),
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        address: STAKE_CONTRACT,
        height: stake_frontier.height + 2,
        previous_hash: descendant.hash,
        momentum_acknowledged: m3.identifier(),
        from_block_hash: Hash::new(b"send"),
        descendant_blocks: vec![descendant].into(),
        ..AccountBlock::default()
    };
    parent.hash = parent.compute_hash();

    let counting = momentum_store_counting(&z.chain());
    let v = new_account_block_verifier_with_params(z.chain(), Some(z.consensus()), z.params());
    let tx = AccountBlockTransaction {
        block: parent,
        changes: None,
    };

    let err = v.account_block_transaction(&tx).unwrap_err();
    assert!(
        err.to_string()
            .contains(&VerifierError::AbMaMustBeTheSame.to_string()),
        "got {err:?}"
    );
    let err = v.account_block_transaction_in_momentum(&tx, 1).unwrap_err();
    assert!(
        err.to_string()
            .contains(&VerifierError::AbMaMustBeTheSame.to_string()),
        "got {err:?}"
    );
    let err = v
        .account_block_transaction_in_momentum(&tx, 1u64 << 40)
        .unwrap_err();
    assert!(
        err.to_string()
            .contains(&VerifierError::AbMaMustBeTheSame.to_string()),
        "got {err:?}"
    );
    assert_eq!(
        counting.get_momentum_store_calls(),
        0,
        "expected 0 GetMomentumStore calls"
    );

    z.stop_panic();
}
