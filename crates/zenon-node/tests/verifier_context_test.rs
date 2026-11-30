//! Cross-layer account-block verifier context tests ported 1:1 from Go
//! `verifier/account_block_context_test.go`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use num_bigint::BigInt;
use zenon_abi::abi::AbiValue;
use zenon_abi::definition::{ABI_PLASMA, FUSE_METHOD_NAME};
use zenon_chain::store::{
    Account as AccountStore, Cache as CacheStore, Genesis, Momentum as MomentumStore,
};
use zenon_chain::{
    AccountPool, Chain, ChainCache, ChainError, InsertGuard, MomentumEventListener,
    MomentumEventManager, MomentumPool, RemovedMomentum, UncommittedSnapshot,
};
use zenon_common::db::Patch;
use zenon_common::types::{
    pub_key_to_address, Address, Hash, HashHeight, CONTRACT_ADDR_BYTE, PLASMA_CONTRACT,
    QSR_TOKEN_STANDARD, STAKE_CONTRACT, ZERO_HASH, ZNN_TOKEN_STANDARD,
};
use zenon_genesis::mock as g;
use zenon_node::mock::{new_mock_zenon, MockZenon, SKIP_VM_CHANGES};
use zenon_node::zenon::Zenon;
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum, MomentumTransaction,
    BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_SEND,
};
use zenon_vm::new_supervisor_with_params;
use zenon_vm::verifier::{
    new_account_block_verifier_with_params, AccountBlockVerifier, VerifierError,
};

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
            amount: BigInt::from(0),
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
            amount: BigInt::from(10 * g::ZEXP),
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
                amount: BigInt::from(100),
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

struct MomentumStoreCountingChain {
    inner: Arc<dyn Chain>,
    get_momentum_store_calls: AtomicUsize,
    nil_frontier: bool,
}

impl MomentumStoreCountingChain {
    fn wrapping(inner: Arc<dyn Chain>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            get_momentum_store_calls: AtomicUsize::new(0),
            nil_frontier: false,
        })
    }

    fn with_nil_frontier(inner: Arc<dyn Chain>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            get_momentum_store_calls: AtomicUsize::new(0),
            nil_frontier: true,
        })
    }

    fn calls(&self) -> usize {
        self.get_momentum_store_calls.load(Ordering::SeqCst)
    }
}

impl Genesis for MomentumStoreCountingChain {
    fn chain_identifier(&self) -> u64 {
        self.inner.chain_identifier()
    }
    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        self.inner.is_genesis_momentum(hash)
    }
    fn get_genesis_momentum(&self) -> Momentum {
        self.inner.get_genesis_momentum()
    }
    fn get_genesis_transaction(&self) -> MomentumTransaction {
        self.inner.get_genesis_transaction()
    }
    fn get_spork_address(&self) -> Option<Address> {
        self.inner.get_spork_address()
    }
}

impl MomentumEventManager for MomentumStoreCountingChain {
    fn register(&self, listener: Arc<dyn MomentumEventListener>) {
        self.inner.register(listener)
    }
    fn unregister(&self, listener: &Arc<dyn MomentumEventListener>) {
        self.inner.unregister(listener)
    }
}

impl MomentumPool for MomentumStoreCountingChain {
    fn capture_branch_above(
        &self,
        insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<Vec<RemovedMomentum>, ChainError> {
        self.inner.capture_branch_above(insert_guard, identifier)
    }
    fn add_momentum_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: MomentumTransaction,
    ) -> Result<(), ChainError> {
        self.inner
            .add_momentum_transaction(insert_guard, transaction)
    }
    fn rollback_to(
        &self,
        insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<(), ChainError> {
        self.inner.rollback_to(insert_guard, identifier)
    }
    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStore>> {
        if self.nil_frontier {
            None
        } else {
            self.inner.get_frontier_momentum_store()
        }
    }
    fn get_momentum_store(&self, identifier: HashHeight) -> Option<Arc<dyn MomentumStore>> {
        self.get_momentum_store_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.get_momentum_store(identifier)
    }
}

impl AccountPool for MomentumStoreCountingChain {
    fn add_account_block_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        self.inner
            .add_account_block_transaction(insert_guard, transaction)
    }
    fn force_add_account_block_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        self.inner
            .force_add_account_block_transaction(insert_guard, transaction)
    }
    fn get_patch(&self, address: Address, identifier: HashHeight) -> Option<Patch> {
        self.inner.get_patch(address, identifier)
    }
    fn get_account_store(
        &self,
        address: Address,
        identifier: HashHeight,
    ) -> Option<Arc<dyn AccountStore>> {
        self.inner.get_account_store(address, identifier)
    }
    fn get_frontier_account_store(&self, address: Address) -> Arc<dyn AccountStore> {
        self.inner.get_frontier_account_store(address)
    }
    fn get_new_momentum_content(&self) -> Vec<AccountBlock> {
        self.inner.get_new_momentum_content()
    }
    fn get_all_uncommitted_account_blocks(&self) -> Vec<AccountBlock> {
        self.inner.get_all_uncommitted_account_blocks()
    }
    fn get_uncommitted_account_blocks_by_address(&self, address: Address) -> Vec<AccountBlock> {
        self.inner
            .get_uncommitted_account_blocks_by_address(address)
    }
    fn snapshot_uncommitted(
        &self,
        insert_guard: &InsertGuard<'_>,
        addresses: &[Address],
    ) -> UncommittedSnapshot {
        self.inner.snapshot_uncommitted(insert_guard, addresses)
    }
    fn restore_uncommitted(
        &self,
        insert_guard: &InsertGuard<'_>,
        snapshot: Option<UncommittedSnapshot>,
    ) -> Result<(), ChainError> {
        self.inner.restore_uncommitted(insert_guard, snapshot)
    }
}

impl ChainCache for MomentumStoreCountingChain {
    fn update_cache(
        &self,
        insert_guard: &InsertGuard<'_>,
        detailed: &DetailedMomentum,
        changes: Option<&Patch>,
    ) -> Result<(), ChainError> {
        self.inner.update_cache(insert_guard, detailed, changes)
    }
    fn rollback_cache_to(
        &self,
        insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<(), ChainError> {
        self.inner.rollback_cache_to(insert_guard, identifier)
    }
    fn get_cache_store(&self, identifier: HashHeight) -> Option<Arc<dyn CacheStore>> {
        self.inner.get_cache_store(identifier)
    }
    fn get_frontier_cache_store(&self) -> Option<Arc<dyn CacheStore>> {
        self.inner.get_frontier_cache_store()
    }
}

impl Chain for MomentumStoreCountingChain {
    fn init(&self) -> Result<(), ChainError> {
        self.inner.init()
    }
    fn start(&self) -> Result<(), ChainError> {
        self.inner.start()
    }
    fn stop(&self) -> Result<(), ChainError> {
        self.inner.stop()
    }
    fn acquire_insert(&self, reason: &str) -> InsertGuard<'_> {
        self.inner.acquire_insert(reason)
    }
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
                amount: BigInt::from(10 * g::ZEXP),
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
                amount: BigInt::from(0),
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
        let counting = MomentumStoreCountingChain::wrapping(z.chain());
        let v = new_account_block_verifier_with_params(
            Arc::clone(&counting) as Arc<dyn Chain>,
            Some(z.consensus()),
            z.params(),
        );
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

        let supervisor = new_supervisor_with_params(
            Some(Arc::clone(&counting) as Arc<dyn Chain>),
            Some(z.consensus()),
            z.params(),
        );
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
            counting.calls(),
            0,
            "{name}: expected 0 get_momentum_store calls"
        );
    }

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
                amount: BigInt::from(10 * g::ZEXP),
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
                amount: BigInt::from(10 * g::ZEXP),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_new_momentum();

    let frontier_store = z.chain().get_frontier_momentum_store().unwrap();
    let plasma_confirmed = frontier_store.get_account_store(PLASMA_CONTRACT);
    let front = plasma_confirmed
        .sequencer_front(&*frontier_store.get_account_mailbox(PLASMA_CONTRACT))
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
    let plasma_frontier = plasma_confirmed.identifier();

    let counting = MomentumStoreCountingChain::wrapping(z.chain());
    let v = new_account_block_verifier_with_params(
        Arc::clone(&counting) as Arc<dyn Chain>,
        Some(z.consensus()),
        z.params(),
    );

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
    assert_eq!(counting.calls(), 0);

    z.stop_panic();
}

#[test]
fn test_account_block_verifier_nil_frontier_store_returns_ma_missing() {
    let z = new_mock_zenon();
    let nil_chain = MomentumStoreCountingChain::with_nil_frontier(z.chain());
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
    assert_eq!(
        v.account_block(&block).unwrap_err(),
        VerifierError::AbMaMissing
    );
    assert_eq!(
        v.account_block_transaction(&AccountBlockTransaction {
            block,
            changes: None,
        })
        .unwrap_err(),
        VerifierError::AbMaMissing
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
        .identifier();
    let mut descendant = AccountBlock {
        version: 1,
        chain_identifier: z.chain().chain_identifier(),
        block_type: BLOCK_TYPE_CONTRACT_SEND,
        address: STAKE_CONTRACT,
        to_address: g::USER1.address,
        amount: BigInt::from(1),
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

    let counting = MomentumStoreCountingChain::wrapping(z.chain());
    let v = new_account_block_verifier_with_params(
        Arc::clone(&counting) as Arc<dyn Chain>,
        Some(z.consensus()),
        z.params(),
    );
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
    assert_eq!(counting.calls(), 0);

    z.stop_panic();
}
