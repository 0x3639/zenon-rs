//! What a momentum reorg does to pending account blocks, on a real chain (go-zenon-v1
//! `internal/chain/recency_prune_rearm_test.go`, `internal/protocol/reorg_admission_fence_test.go`).

use std::cell::Cell;
use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use zenon_chain::{
    AdmissionAttempt, AdmissionWaitPolicy, Chain, ChainError, InsertGuard, PriceGrace,
    RemovedMomentum,
};
use zenon_common::cancel::CancellationToken;
use zenon_common::math::WireInt;
use zenon_common::types::{Address, HashHeight, ZNN_TOKEN_STANDARD};
use zenon_genesis::mock as g;
use zenon_node::mock::{new_mock_zenon, MockZenon, MockZenonImpl, SKIP_VM_CHANGES};
use zenon_node::zenon::Zenon;
use zenon_nom::{AccountBlock, AccountBlockTransaction, MomentumTransaction, BLOCK_TYPE_USER_SEND};
use zenon_vm::VmExecError;

fn frontier(chain: &Chain) -> HashHeight {
    chain
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap()
}

fn send_from(
    z: &MockZenonImpl,
    from: &g::MockKeyPair,
    amount: i64,
    acknowledged: HashHeight,
) -> AccountBlock {
    z.insert_send_block(
        AccountBlock {
            address: from.address,
            to_address: g::USER2.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from(amount),
            momentum_acknowledged: acknowledged,
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    )
    .unwrap()
}

/// Rolls back to `target` and returns the momentums that were removed.
fn cut(chain: &Chain, insert: &InsertGuard<'_>, target: HashHeight) -> Vec<RemovedMomentum> {
    let removed = chain.capture_branch_above(insert, target).unwrap();
    chain.rollback_to(insert, target).unwrap();
    removed
}

/// Puts a captured branch back on top of the frontier, as an import does: the momentum's blocks
/// go through the pool first.
fn apply(chain: &Chain, insert: &InsertGuard<'_>, branch: &[RemovedMomentum]) {
    for removed in branch {
        for block in &removed.detailed.account_blocks {
            let patch = zenon_store::Patch::new();
            chain
                .force_add_account_block_transaction(
                    insert,
                    AccountBlockTransaction::new(block.copy(), patch),
                )
                .unwrap();
        }
        chain
            .add_momentum_transaction(
                insert,
                MomentumTransaction::new(
                    removed.detailed.momentum.clone(),
                    removed.changes.clone(),
                ),
            )
            .unwrap();
    }
}

fn pending(chain: &Chain, address: Address) -> Vec<HashHeight> {
    chain
        .get_uncommitted_account_blocks_by_address(address)
        .iter()
        .map(AccountBlock::identifier)
        .collect()
}

struct Forked {
    z: Arc<MockZenonImpl>,
    chain: Arc<Chain>,
    /// The common ancestor.
    fork: HashHeight,
    /// One momentum with `first`.
    ours: Vec<RemovedMomentum>,
    /// Two other momentums, the first one with `first` as well.
    theirs: Vec<RemovedMomentum>,
    first: AccountBlock,
}

/// Two branches that both confirm USER1's block `first`, with `ours` canonical.
fn forked() -> Forked {
    let z = new_mock_zenon();
    z.insert_momentums_to(3);
    let chain = z.chain();
    let fork = frontier(&chain);

    let first = send_from(&z, &g::USER1, 1, fork);
    send_from(&z, &g::USER3, 1, fork);
    z.insert_new_momentum();
    z.insert_new_momentum();
    let theirs = {
        let insert = chain.acquire_insert("capture their branch");
        cut(&chain, &insert, fork)
    };
    assert_eq!(theirs.len(), 2);

    let again = send_from(&z, &g::USER1, 1, fork);
    assert_eq!(again.hash, first.hash);
    z.insert_new_momentum();
    let ours = {
        let insert = chain.acquire_insert("capture our branch");
        let ours = cut(&chain, &insert, fork);
        apply(&chain, &insert, &ours);
        ours
    };
    assert_ne!(
        ours[0].detailed.momentum.hash,
        theirs[0].detailed.momentum.hash
    );
    Forked {
        z,
        chain,
        fork,
        ours,
        theirs,
        first,
    }
}

/// The winning branch confirms the same block of an account, so what the account has pending on
/// top of it stays valid; only what rests on the losing branch goes.
#[test]
fn winning_side_chain_cuts_only_the_invalid_tail() {
    let f = forked();
    let ours = f.ours[0].detailed.momentum.identifier();
    let second = send_from(&f.z, &g::USER1, 2, f.fork);
    let third = send_from(&f.z, &g::USER1, 3, ours);
    let bystander = send_from(&f.z, &g::USER4, 4, f.fork);
    assert_eq!(
        pending(&f.chain, g::USER1.address),
        vec![second.identifier(), third.identifier()]
    );

    let insert = f.chain.acquire_insert("reorg");
    cut(&f.chain, &insert, f.fork);
    apply(&f.chain, &insert, &f.theirs);
    insert.unlock();

    assert_eq!(second.previous(), f.first.identifier());
    assert_eq!(
        pending(&f.chain, g::USER1.address),
        vec![second.identifier()]
    );
    assert_eq!(
        pending(&f.chain, g::USER4.address),
        vec![bystander.identifier()]
    );
    f.z.stop_panic();
}

/// A side chain that fails leaves the pool exactly as it was, although every momentum the
/// pending blocks acknowledge was gone in between.
#[test]
fn failed_side_chain_restores_every_pending_block() {
    let f = forked();
    let ours = f.ours[0].detailed.momentum.identifier();
    let second = send_from(&f.z, &g::USER1, 2, ours);
    let other = send_from(&f.z, &g::USER4, 4, ours);

    let insert = f.chain.acquire_insert("failed reorg");
    cut(&f.chain, &insert, f.fork);
    apply(&f.chain, &insert, &f.theirs[..1]);
    cut(&f.chain, &insert, f.fork);
    apply(&f.chain, &insert, &f.ours);
    insert.unlock();

    assert_eq!(frontier(&f.chain), ours);
    assert_eq!(
        pending(&f.chain, g::USER1.address),
        vec![second.identifier()]
    );
    assert_eq!(
        pending(&f.chain, g::USER4.address),
        vec![other.identifier()]
    );
    f.z.stop_panic();
}

/// A block executed before a reorg and inserted after it was never checked against the chain it
/// lands on.
#[test]
fn block_validated_before_a_reorg_is_not_admitted_after_it() {
    let z = new_mock_zenon();
    z.insert_momentums_to(3);
    let chain = z.chain();
    let fork = frontier(&chain);
    let funding = send_from(&z, &g::USER1, 5, fork);
    z.insert_new_momentum();

    let ticket = chain
        .account_pool()
        .await_admission_ticket(AdmissionWaitPolicy::NO_WAIT)
        .unwrap();
    let mut receive = AccountBlock {
        block_type: zenon_nom::BLOCK_TYPE_USER_RECEIVE,
        address: g::USER2.address,
        from_block_hash: funding.hash,
        ..AccountBlock::default()
    };
    let key = g::USER2.clone();
    let sign: Box<zenon_vm::SignFunc> =
        Box::new(move |data| Ok((key.sign(data).to_vec(), key.address, key.public.to_vec())));
    let transaction = z
        .supervisor()
        .generate_from_template(&mut receive, Some(&*sign))
        .unwrap();

    let insert = chain.acquire_insert("reorg");
    cut(&chain, &insert, fork);
    insert.unlock();

    let res = chain.add_account_block_transaction_with_ticket(
        ticket,
        AdmissionWaitPolicy::default(),
        "late insert",
        transaction,
        PriceGrace::Strict,
    );
    assert!(matches!(res, Err(ChainError::AdmissionReorgInProgress)));
    assert_eq!(pending(&chain, g::USER2.address), vec![]);
    z.stop_panic();
}

/// Opens and closes a reorg window.
fn pass_through_a_reorg(chain: &Chain) {
    let insert = chain.acquire_insert("reorg");
    chain.rollback_to(&insert, frontier(chain)).unwrap();
    insert.unlock();
}

/// Fails if a reorg comes between two of its reads.
fn generate(
    z: &MockZenonImpl,
    from: &g::MockKeyPair,
    amount: i64,
) -> Result<AccountBlockTransaction, ChainError> {
    let mut template = AccountBlock {
        block_type: BLOCK_TYPE_USER_SEND,
        address: from.address,
        to_address: g::USER2.address,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: WireInt::from(amount),
        ..AccountBlock::default()
    };
    let key = from.clone();
    let sign: Box<zenon_vm::SignFunc> =
        Box::new(move |data| Ok((key.sign(data).to_vec(), key.address, key.public.to_vec())));
    z.supervisor()
        .generate_from_template(&mut template, Some(&*sign))
        .map_err(chain_error)
}

fn chain_error(err: VmExecError) -> ChainError {
    match err {
        VmExecError::Chain(err) => err,
        err => ChainError::Other(err.to_string()),
    }
}

// Port of TestAccountPoolReorgFenceAdmitRevalidatesWhenWindowOverlapsBuild.
#[test]
fn verdict_counts_only_if_no_reorg_overlapped_it() {
    let z = new_mock_zenon();
    let chain = z.chain();
    let attempts = Cell::new(0);
    let count = || {
        attempts.set(attempts.get() + 1);
        attempts.get()
    };
    let admit = |check: &mut dyn FnMut(&AdmissionAttempt<'_>) -> Result<(), ChainError>| {
        attempts.set(0);
        chain
            .admit_account_block(AdmissionWaitPolicy::default(), check)
            .map_err(|err| err.to_string())
    };
    let refusal = || ChainError::Other("refused".into());
    let overlapped = ChainError::AdmissionReorgInProgress.to_string();

    // Final at once, good or bad.
    assert_eq!(
        admit(&mut |_| {
            count();
            Err(refusal())
        }),
        Err("refused".into())
    );
    assert_eq!(attempts.get(), 1);

    // A refusal and a pass that a reorg overlapped are both forgotten.
    for overlapped_verdict in [|| Ok(()), || Err(ChainError::Other("transient".into()))] {
        let res = admit(&mut |_| {
            if count() == 1 {
                pass_through_a_reorg(&chain);
                return overlapped_verdict();
            }
            Err(refusal())
        });
        assert_eq!(res, Err("refused".into()));
        assert_eq!(attempts.get(), 2);
    }

    // Not for ever.
    let res = admit(&mut |_| {
        count();
        pass_through_a_reorg(&chain);
        Ok(())
    });
    assert_eq!(res, Err(overlapped.clone()));
    assert_eq!(attempts.get(), 4);

    // An insertion under a void ticket is refused, and one that succeeded settles the matter.
    let transaction = generate(&z, &g::USER1, 1).unwrap();
    let hash = transaction.block.hash;
    let insert = |attempt: &AdmissionAttempt<'_>| {
        attempt.insert("test", transaction.clone(), PriceGrace::Strict)
    };
    let res = admit(&mut |attempt| {
        if count() == 1 {
            pass_through_a_reorg(&chain);
            let err = insert(attempt).unwrap_err();
            assert_eq!(err.to_string(), overlapped);
            return Err(err);
        }
        insert(attempt)?;
        assert!(matches!(
            insert(attempt),
            Err(ChainError::BlockAlreadyInPool)
        ));
        pass_through_a_reorg(&chain);
        Ok(())
    });
    assert_eq!(res, Ok(()));
    assert_eq!(attempts.get(), 2);
    let pending = chain.get_uncommitted_account_blocks_by_address(g::USER1.address);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].hash, hash);
    z.stop_panic();
}

/// In the middle of a reorg the pool can lack the block that the checked one builds on. What the
/// check says then is not the answer.
#[test]
fn check_that_fails_in_the_middle_of_a_reorg_is_repeated() {
    let z = new_mock_zenon();
    let chain = z.chain();
    z.insert_momentums_to(3);
    let fork = frontier(&chain);
    z.insert_momentums_to(5);
    let admit = |check: &mut dyn FnMut(&AdmissionAttempt<'_>) -> Result<(), ChainError>| {
        chain.admit_account_block(AdmissionWaitPolicy::default(), check)
    };

    let first = generate(&z, &g::USER1, 1).unwrap();
    let mut identifiers = vec![first.block.identifier()];
    admit(&mut |attempt| attempt.insert("first", first.clone(), PriceGrace::Strict)).unwrap();
    let second = generate(&z, &g::USER1, 2).unwrap().block;
    identifiers.push(second.identifier());

    let mut verdicts = Vec::new();
    admit(&mut |attempt| {
        let reorg = verdicts.is_empty().then(|| {
            let insert = chain.acquire_insert("failed reorg");
            let ours = cut(&chain, &insert, fork);
            (insert, ours)
        });
        let checked = z
            .supervisor()
            .apply_block(&mut second.copy())
            .map_err(chain_error);
        if let Some((insert, ours)) = reorg {
            apply(&chain, &insert, &ours);
            insert.unlock();
        }
        verdicts.push(checked.as_ref().map(|_| ()).map_err(ToString::to_string));
        attempt.insert("second", checked?, PriceGrace::Strict)
    })
    .unwrap();
    let missing = "account-block previous block is missing".to_string();
    assert_eq!(verdicts, [Err(missing), Ok(())]);
    assert_eq!(pending(&chain, g::USER1.address), identifiers);
    z.stop_panic();
}

/// Nothing is checked for a caller that is gone already.
#[test]
fn cancelled_admission_checks_nothing() {
    let z = new_mock_zenon();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let policy = AdmissionWaitPolicy {
        cancel: Some(&cancel),
        ..AdmissionWaitPolicy::default()
    };
    let res: Result<(), ChainError> = z
        .chain()
        .admit_account_block(policy, |_| panic!("checked a block"));
    assert!(matches!(res, Err(ChainError::AdmissionCancelled)));
    z.stop_panic();
}

// Port of TestAccountPoolReorgFenceConcurrentAdmissionsNeverLost.
#[test]
fn blocks_admitted_between_reorgs_are_never_lost() {
    const BLOCKS: i64 = 12;
    let z = new_mock_zenon();
    let chain = z.chain();
    z.insert_momentums_to(3);
    let fork = frontier(&chain);
    z.insert_momentums_to(5);
    let users = [&*g::USER1, &*g::USER3, &*g::USER4];
    let admitted = AtomicUsize::new(0);
    let total = users.len() * BLOCKS as usize;
    let policy = AdmissionWaitPolicy {
        max_wait: Duration::from_secs(60),
        ..AdmissionWaitPolicy::default()
    };

    let admit_all = |from: &g::MockKeyPair| -> Vec<HashHeight> {
        let mut identifiers = Vec::new();
        for amount in 1..=BLOCKS {
            let identifier = loop {
                let res = chain.admit_account_block(policy, |attempt| {
                    let transaction = generate(&z, from, amount)?;
                    let identifier = transaction.block.identifier();
                    attempt.insert("test", transaction, PriceGrace::Strict)?;
                    Ok::<_, ChainError>(identifier)
                });
                match res {
                    Ok(identifier) => break identifier,
                    Err(ChainError::AdmissionReorgInProgress) => {}
                    Err(err) => panic!("{err}"),
                }
            };
            identifiers.push(identifier);
            admitted.fetch_add(1, Ordering::SeqCst);
        }
        identifiers
    };

    thread::scope(|scope| {
        let admitters: BTreeMap<_, _> = users
            .iter()
            .map(|&user| (user.address, scope.spawn(|| admit_all(user))))
            .collect();
        // Reorgs that fail, each after at least one more admission, until all blocks are in.
        let mut seen = 0;
        while seen < total {
            let now = admitted.load(Ordering::SeqCst);
            if now == seen {
                assert!(
                    !admitters.values().all(|admitter| admitter.is_finished())
                        || admitted.load(Ordering::SeqCst) > seen,
                    "an admitter failed"
                );
                thread::yield_now();
                continue;
            }
            seen = now;
            let insert = chain.acquire_insert("failed reorg");
            let ours = cut(&chain, &insert, fork);
            apply(&chain, &insert, &ours);
            insert.unlock();
        }
        for (address, admitter) in admitters {
            assert_eq!(pending(&chain, address), admitter.join().unwrap());
        }
    });
    z.stop_panic();
}

/// A panic in the middle of a reorg leaves the chain wherever it was.
#[test]
fn panic_during_a_reorg_ends_block_admission() {
    let z = new_mock_zenon();
    let chain = z.chain();
    let transaction = generate(&z, &g::USER1, 1).unwrap();
    let res = catch_unwind(AssertUnwindSafe(|| {
        let insert = chain.acquire_insert("reorg");
        chain.rollback_to(&insert, frontier(&chain)).unwrap();
        panic!("in the middle of a reorg");
    }));
    assert!(res.is_err());

    let insert = chain.acquire_insert("test");
    let err = chain
        .add_account_block_transaction(&insert, transaction)
        .unwrap_err();
    assert!(matches!(err, ChainError::AdmissionHalted(_)), "got {err}");
    insert.unlock();
    z.stop_panic();
}
