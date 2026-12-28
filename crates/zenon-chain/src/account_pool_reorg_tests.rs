//! What a momentum reorg does to [`AccountPool`] (go-zenon-v1 `internal/chain`:
//! `account_pool_reorg_fence_test.go`, `account_pool_dp_test.go`, `recency_prune_rearm_test.go`).

use std::cell::Cell;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use zenon_common::cancel::CancellationToken;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{KvWrite, MemKv};
use zenon_common::types::{HashHeight, PLASMA_CONTRACT, TOKEN_CONTRACT};
use zenon_nom::{
    AccountBlock, DescendantBlocks, BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_RECEIVE,
};

use super::liveness_tests::{contract_receive, send, user, Fixture};
use super::*;

const REORG: &str = "chain: account-block admission overlapped an in-flight momentum reorg; retry";

/// `block` acknowledging `momentum` instead.
fn acknowledging(mut block: AccountBlock, momentum: HashHeight) -> AccountBlock {
    block.momentum_acknowledged = momentum;
    block.hash = block.compute_hash();
    block
}

fn user_receive(from: &AccountBlock, to: Address, acknowledged: HashHeight) -> AccountBlock {
    let mut block = send(to, None, 21_000, 0);
    block.block_type = BLOCK_TYPE_USER_RECEIVE;
    block.from_block_hash = from.hash;
    acknowledging(block, acknowledged)
}

fn wait_for_waiters(pool: &AccountPool, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let waiting = pool.admissions_waiting_on_reorg();
        if waiting == n {
            return;
        }
        assert!(Instant::now() < deadline, "{waiting} of {n} are waiting");
        thread::yield_now();
    }
}

// Port of TestAccountPoolReorgFenceRefusesAdmissionsAndRestoresAtomically and the failed reorg
// of TestAccountPoolReorgWindowTTLAndUserBlockCountInvariants.
#[test]
fn failed_reorg_admits_nothing_and_leaves_the_pool_as_it_was() {
    let params = ProtocolParams::default().with_uncommitted_pool_limits(100, 1000, 10);
    let f = Fixture::new(params, 0);
    f.commit_empty_to(5);
    let (alice, bob) = (user(1), user(2));
    let a1 = send(alice, None, 21_000, 1);
    let a2 = send(alice, Some(&a1), 21_000, 2);
    let contract = contract_receive(PLASMA_CONTRACT, None, 3);
    for block in [&a1, &a2, &contract] {
        f.add(block).unwrap();
    }
    let b1 = send(bob, None, 21_000, 4);
    let frontier = f.frontier();
    let ticket = f.pool.await_admission_ticket(AdmissionWaitPolicy::NO_WAIT);
    let ticket = ticket.unwrap();

    f.pool.begin_reorg_window();
    assert!(f.pool.reorg_window_open());
    assert_eq!(f.add(&b1), Err(REORG.into()));
    assert_eq!(f.add_with_ticket(&b1, ticket), Err(REORG.into()));
    assert!(f.pool.validate_admission_ticket(ticket).is_err());
    assert!(f
        .pool
        .await_admission_ticket(AdmissionWaitPolicy::NO_WAIT)
        .is_err());
    f.roll_back_to(3);
    // The side chain confirms a1 and, before it fails, runs past the time a1 may wait.
    f.force_add(&b1).unwrap();
    f.commit(&[&a1, &b1]);
    f.commit_empty_to(20);
    f.roll_back_to(3);
    f.commit_empty_to(5);
    f.pool.end_reorg_window();

    assert_eq!(f.frontier(), frontier);
    assert!(!f.pool.reorg_window_open());
    assert_eq!(f.pending(alice), vec![a1.identifier(), a2.identifier()]);
    assert_eq!(f.pending(PLASMA_CONTRACT), vec![contract.identifier()]);
    assert_eq!(f.pending(bob), vec![]);
    assert_eq!(f.pool.uncommitted_count(), 3);
    assert_eq!(f.pool.pooled_address_count(), 2);

    // b1 was checked before the reorg, so it has to be checked again.
    assert_eq!(f.add_with_ticket(&b1, ticket), Err(REORG.into()));
    f.add(&b1).unwrap();

    // a1 still expires ten momentums after it entered the pool.
    f.commit_empty_to(14);
    assert_eq!(f.pending(alice).len(), 2);
    f.commit_empty_to(15);
    assert_eq!(f.pending(alice), vec![]);
}

// Port of TestAccountPoolReorgFenceFullSnapshotRestorePreservesEvictionOrder.
#[test]
fn failed_reorg_keeps_the_eviction_order() {
    let params = ProtocolParams::default().with_uncommitted_pool_limits(3, 100, 0);
    let f = Fixture::new(params, 0);
    f.commit_empty_to(3);
    let accounts = [user(30), user(10), user(20)];
    let blocks = accounts.map(|address| send(address, None, 21_000, 1));
    for block in &blocks {
        f.add(block).unwrap();
    }

    f.pool.begin_reorg_window();
    f.roll_back_to(2);
    f.commit(&blocks.iter().collect::<Vec<_>>());
    f.roll_back_to(2);
    f.commit(&[]);
    f.pool.end_reorg_window();

    for (n, oldest) in accounts.into_iter().enumerate() {
        assert_eq!(f.pending(oldest).len(), 1);
        f.add(&send(user(40 + n as u16), None, 21_000, 9)).unwrap();
        assert_eq!(f.pending(oldest), vec![]);
        assert_eq!(f.pool.pooled_address_count(), 3);
    }
}

// Port of TestRollbackPrunePreservesConfirmedPrefixTTLProgress.
#[test]
fn block_behind_a_confirmed_one_waits_from_that_confirmation_on() {
    let params = ProtocolParams::default().with_uncommitted_pool_limits(100, 1000, 5);
    let f = Fixture::new(params, 4);
    f.commit_empty_to(10);
    let alice = user(1);
    let a = acknowledging(send(alice, None, 21_000, 1), f.frontier());
    let b = acknowledging(send(alice, Some(&a), 21_000, 2), f.frontier());
    f.add(&a).unwrap();
    f.add(&b).unwrap();
    f.commit(&[]);

    f.pool.begin_reorg_window();
    f.roll_back_to(10);
    f.commit_priced(&[], 1100, 1000);
    f.commit(&[&a]);
    f.commit_empty_to(14);
    f.pool.end_reorg_window();
    assert_eq!(f.pending(alice), vec![b.identifier()]);

    // Confirmed at 12, not at the frontier 14 and not admitted at 10.
    f.commit_empty_to(16);
    assert_eq!(f.pending(alice), vec![b.identifier()]);
    f.commit_empty_to(17);
    assert_eq!(f.pending(alice), vec![]);
}

/// The new chain may be so much longer that a block has waited too long by the end.
#[test]
fn reorg_expires_blocks_by_the_height_it_reached() {
    let params = ProtocolParams::default().with_uncommitted_pool_limits(100, 1000, 10);
    let f = Fixture::new(params, 0);
    f.commit_empty_to(5);
    f.add(&send(user(1), None, 21_000, 1)).unwrap();
    for (reached, left) in [(14, 1), (15, 0)] {
        f.pool.begin_reorg_window();
        f.roll_back_to(4);
        f.commit_priced(&[], 1000 + reached, 1000);
        f.commit_empty_to(reached);
        f.pool.end_reorg_window();
        assert_eq!(f.pool.uncommitted_count(), left);
    }
}

/// What a finished reorg removes: the first block that is invalid on the new chain, and
/// everything of the account above it.
#[test]
fn reorg_cuts_an_account_at_its_first_invalid_block() {
    for dynamic_plasma_from in [0, 1_000] {
        let f = Fixture::new(ProtocolParams::default(), dynamic_plasma_from);
        f.commit_empty_to(3);
        let fork = f.frontier();
        let (early, late) = (
            send(user(50), None, 21_000, 1),
            send(user(51), None, 21_000, 1),
        );
        f.commit(&[&early, &late]);
        let ours = f.frontier();

        let keeps_first = user(1);
        let k1 = acknowledging(send(keeps_first, None, 21_000, 1), fork);
        let k2 = acknowledging(send(keeps_first, Some(&k1), 21_000, 2), ours);
        let k3 = acknowledging(send(keeps_first, Some(&k2), 21_000, 3), ours);
        let loses_all = acknowledging(send(user(2), None, 21_000, 1), ours);
        let send_is_gone = user_receive(&late, user(3), fork);
        // The momentum it acknowledges is the one before the one that confirms the send.
        let sent_too_late = user_receive(&early, user(4), fork);
        let contract_receive_of_early = |contract, tag| {
            let mut block = contract_receive(contract, None, tag);
            block.from_block_hash = early.hash;
            block.hash = block.compute_hash();
            block
        };
        let already_received = contract_receive_of_early(TOKEN_CONTRACT, 7);
        let not_received = contract_receive_of_early(PLASMA_CONTRACT, 8);
        for block in [
            &k1,
            &k2,
            &k3,
            &loses_all,
            &send_is_gone,
            &sent_too_late,
            &already_received,
            &not_received,
        ] {
            f.force_add(block).unwrap();
        }

        f.pool.begin_reorg_window();
        f.roll_back_to(fork.height);
        f.commit_priced(&[&early], 1100, 1000);
        f.mark_received(TOKEN_CONTRACT, early.hash);
        f.commit(&[]);
        f.pool.end_reorg_window();

        assert_eq!(f.pending(keeps_first), vec![k1.identifier()]);
        assert_eq!(f.pending(PLASMA_CONTRACT), vec![not_received.identifier()]);
        assert_eq!(f.pool.pooled_address_count(), 2);
        assert_eq!(f.pool.uncommitted_count(), 2);
    }
}

/// Below the height of the rules for contract receives, a block of a contract may lose its height
/// to another one of the same momentum. The momentum confirms it all the same, so what rests on it
/// goes with the momentum.
#[test]
fn what_rests_on_a_block_that_lost_its_height_goes_with_the_momentum() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_empty_to(3);
    let fork = f.frontier();
    let send_of = |contract, tag| {
        let mut block = contract_receive(contract, None, tag);
        block.block_type = BLOCK_TYPE_CONTRACT_SEND;
        block.hash = block.compute_hash();
        block
    };
    let listed = send_of(PLASMA_CONTRACT, 1);
    let only_inside = send_of(PLASMA_CONTRACT, 2);
    // Nothing of what the token contract did has a height.
    let only_listed = send_of(TOKEN_CONTRACT, 3);
    let mut batch = contract_receive(PLASMA_CONTRACT, None, 4);
    batch.descendant_blocks = DescendantBlocks(vec![listed.copy(), only_inside.copy()]);
    batch.hash = batch.compute_hash();
    let commit = || f.commit_with_lost(&[&batch], &[&listed, &only_listed]);
    let of_import = |address| {
        let store = f.pool.get_frontier_account_store(address);
        store.identifier().unwrap()
    };

    let kept = acknowledging(send(user(5), None, 21_000, 6), fork);
    let next_of_token = contract_receive(TOKEN_CONTRACT, None, 7);
    commit();
    f.force_add(&kept).unwrap();
    for gone in [
        user_receive(&listed, user(4), fork),
        user_receive(&only_inside, user(4), fork),
        user_receive(&only_listed, user(4), fork),
        next_of_token,
    ] {
        f.force_add(&gone).unwrap();
        assert_eq!(of_import(gone.address), gone.identifier());

        f.pool.begin_reorg_window();
        f.roll_back_to(fork.height);
        assert_eq!(of_import(gone.address), HashHeight::ZERO);
        assert_eq!(of_import(kept.address), kept.identifier());
        commit();
        f.pool.end_reorg_window();
    }
}

/// The same once the reorg is over: a receive stays pending only if its send is confirmed.
#[test]
fn a_receive_of_a_send_that_lost_its_height_does_not_outlive_a_rollback() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_empty_to(3);
    let fork = f.frontier();
    let mut lost = contract_receive(PLASMA_CONTRACT, None, 1);
    lost.block_type = BLOCK_TYPE_CONTRACT_SEND;
    lost.hash = lost.compute_hash();
    let mut batch = contract_receive(PLASMA_CONTRACT, None, 2);
    batch.descendant_blocks = DescendantBlocks(vec![lost.copy()]);
    batch.hash = batch.compute_hash();
    f.commit_with_lost(&[&batch], &[&lost]);
    let receive = user_receive(&lost, user(4), f.frontier());
    let too_early = user_receive(&lost, user(5), fork);
    for block in [&receive, &too_early] {
        f.force_add(block).unwrap();
    }

    f.pool.begin_reorg_window();
    f.pool.end_reorg_window();
    assert_eq!(f.pool.pooled_address_count(), 2, "nothing happened");
    f.pool.begin_reorg_window();
    f.roll_back_to(fork.height);
    f.pool.end_reorg_window();
    assert_eq!(f.pool.pooled_address_count(), 0);
}

/// An account whose confirmed chain was replaced has nothing left to build on.
#[test]
fn reorg_drops_blocks_that_link_to_a_replaced_one() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_empty_to(2);
    let alice = user(1);
    let (ours, theirs) = (send(alice, None, 21_000, 1), send(alice, None, 21_000, 2));
    f.commit(&[&ours]);
    let on_ours = send(alice, Some(&ours), 21_000, 3);
    f.add(&on_ours).unwrap();

    f.pool.begin_reorg_window();
    f.roll_back_to(2);
    f.commit_priced(&[&theirs], 1100, 1000);
    f.pool.end_reorg_window();

    assert_eq!(f.pending(alice), vec![]);
    f.add(&send(alice, Some(&theirs), 30_000, 4)).unwrap();
}

// Port of TestRollbackToZeroEvictsPendingBlocks.
#[test]
fn chain_without_momentums_leaves_nothing_pending() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.add(&send(user(1), None, 21_000, 1)).unwrap();
    f.add(&contract_receive(PLASMA_CONTRACT, None, 2)).unwrap();

    f.pool.begin_reorg_window();
    f.roll_back_to(0);
    f.pool.end_reorg_window();
    assert_eq!(f.pool.uncommitted_count(), 0);
}

/// Who asks for the pending blocks during a reorg gets those from before it, except for what a
/// momentum on the way confirmed or put another block in place of (`MomentumPool.RollbackTo`
/// leaves the pool alone, and `AccountPool.reconcileMomentumCommittedAt` does the rest).
#[test]
fn pending_blocks_stay_listed_while_a_reorg_runs() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_empty_to(2);
    let [alice, bob, carol] = [1, 2, 3].map(user);
    let funding = send(user(4), None, 21_000, 1);
    let carol_ours = send(carol, None, 21_000, 2);
    f.commit(&[&funding, &carol_ours]);
    let a1 = acknowledging(send(alice, None, 21_000, 3), f.frontier());
    let a2 = acknowledging(send(alice, Some(&a1), 21_000, 4), f.frontier());
    let b1 = user_receive(&funding, bob, f.frontier());
    let c2 = send(carol, Some(&carol_ours), 21_000, 5);
    let batch = |contract, previous, tag| {
        let descendant = contract_receive(contract, previous, tag);
        let mut batch = contract_receive(contract, Some(&descendant), tag + 1);
        batch.descendant_blocks.0.push(descendant.copy());
        (descendant, batch)
    };
    let (descendant, plasma) = batch(PLASMA_CONTRACT, None, 10);
    let of_plasma = vec![descendant.identifier(), plasma.identifier()];
    let (descendant, token) = batch(TOKEN_CONTRACT, None, 20);
    let after_token = contract_receive(TOKEN_CONTRACT, Some(&token), 30);
    for block in [&a1, &a2, &b1, &c2, &plasma, &token, &after_token] {
        f.add(block).unwrap();
    }
    let assert_listed =
        |of_alice: &[&AccountBlock], of_carol: &[&AccountBlock], of_token: &[&AccountBlock]| {
            let ids = |blocks: &[&AccountBlock]| -> Vec<HashHeight> {
                blocks.iter().map(|block| block.identifier()).collect()
            };
            assert_eq!(f.pending(alice), ids(of_alice));
            assert_eq!(f.pending(bob), ids(&[&b1]));
            assert_eq!(f.pending(carol), ids(of_carol));
            assert_eq!(f.pending(PLASMA_CONTRACT), of_plasma);
            assert_eq!(f.pending(TOKEN_CONTRACT), ids(of_token));
            assert_eq!(
                f.pool.get_all_uncommitted_account_blocks().len(),
                of_alice.len() + 1 + of_carol.len() + 2 + of_token.len()
            );
        };

    let all_of_token = [&descendant, &token, &after_token];

    f.pool.begin_reorg_window();
    f.roll_back_to(2);
    assert_listed(&[&a1, &a2], &[&c2], &all_of_token);
    let carol_theirs = send(carol, None, 21_000, 6);
    f.commit_priced(&[&a1, &carol_theirs, &descendant, &token], 1100, 1000);
    assert_listed(&[&a2], &[], &[&after_token]);
    // What the new chain confirmed is not listed again when that is undone, only when the reorg
    // ends.
    f.roll_back_to(2);
    assert_listed(&[&a2], &[], &[&after_token]);
    f.commit(&[&funding, &carol_ours]);
    assert_listed(&[&a2], &[], &[&after_token]);
    f.pool.end_reorg_window();
    assert_listed(&[&a1, &a2], &[&c2], &all_of_token);
}

/// A reader gets the state after the pending blocks if they follow what is confirmed at the moment,
/// and else the confirmed state (`AccountPool.GetFrontierAccountStore`). The import sees its own
/// blocks instead.
#[test]
fn readers_get_what_follows_the_confirmed_state_while_a_reorg_runs() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_empty_to(2);
    let [alice, bob, carol, dave] = [1, 2, 3, 4].map(user);
    let a1 = send(alice, None, 21_000, 1);
    let b1 = send(bob, None, 21_000, 2);
    f.commit(&[&a1, &b1]);
    let a2 = send(alice, Some(&a1), 21_000, 3);
    let a3 = send(alice, Some(&a2), 21_000, 4);
    let b2 = send(bob, Some(&b1), 21_000, 5);
    let c1 = send(carol, None, 21_000, 6);
    let c2 = send(carol, Some(&c1), 21_000, 7);
    for block in [&a2, &a3, &b2, &c1, &c2] {
        f.add(block).unwrap();
    }
    let assert_seen = |seen: [Option<&AccountBlock>; 4]| {
        let expected = seen.map(|block| block.map_or(HashHeight::ZERO, AccountBlock::identifier));
        let stores = [alice, bob, carol, dave].map(|a| f.pool.get_account_store_for_readers(a));
        assert_eq!(stores.each_ref().map(|s| s.identifier().unwrap()), expected);
        for (store, last) in stores.iter().zip(seen) {
            let frontier = store.frontier().unwrap();
            assert_eq!(frontier.map(|b| b.hash), last.map(|b| b.hash));
        }
        let first = stores[0].by_height(1).unwrap();
        assert_eq!(first.is_some(), seen[0].is_some());
    };
    assert_seen([Some(&a3), Some(&b2), Some(&c2), None]);

    f.pool.begin_reorg_window();
    assert_seen([Some(&a3), Some(&b2), Some(&c2), None]);
    f.roll_back_to(2);
    assert_seen([None, None, Some(&c2), None]);

    // What the import puts into the pool is for the import only.
    let d1 = send(dave, None, 21_000, 8);
    f.force_add(&d1).unwrap();
    let of_import = f.pool.get_frontier_account_store(dave);
    assert_eq!(of_import.identifier().unwrap(), d1.identifier());
    assert_seen([None, None, Some(&c2), None]);

    let other_b1 = send(bob, None, 21_000, 9);
    f.commit_priced(&[&a1, &a2, &other_b1, &d1], 1100, 1000);
    assert_seen([Some(&a3), Some(&other_b1), Some(&c2), Some(&d1)]);

    // Undone again: a2 was confirmed, and b2 had lost its place, so both are not pending now.
    f.roll_back_to(2);
    assert_seen([None, None, Some(&c2), None]);
    f.commit(&[&a1, &b1]);
    assert_seen([Some(&a1), Some(&b1), Some(&c2), None]);

    // The store has a new momentum a little earlier than the pool.
    f.confirm_unnoticed(&c1);
    assert_seen([Some(&a1), Some(&b1), Some(&c2), None]);

    f.pool.end_reorg_window();
    assert_seen([Some(&a3), Some(&b2), Some(&c2), None]);
}

/// A reader that has a store already gets the pending blocks that follow what this one confirms,
/// however far the chain is by now (`AccountPool.FrontierAccountStoreOverMomentumStoreErr`).
#[test]
fn readers_with_a_store_get_what_follows_that_store() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_empty_to(2);
    let [alice, bob, carol, dave] = [1, 2, 3, 4].map(user);
    let a1 = send(alice, None, 21_000, 1);
    let b1 = send(bob, None, 21_000, 2);
    f.commit(&[&a1, &b1]);
    let a2 = send(alice, Some(&a1), 21_000, 3);
    let a3 = send(alice, Some(&a2), 21_000, 4);
    let c1 = send(carol, None, 21_000, 5);
    for block in [&a2, &a3, &c1] {
        f.add(block).unwrap();
    }
    let assert_seen = |store: &_, seen: [Option<&AccountBlock>; 4]| {
        for (address, last) in [alice, bob, carol, dave].into_iter().zip(seen) {
            let account = f.pool.get_account_store_over(store, address).unwrap();
            let frontier = account.frontier().unwrap();
            assert_eq!(frontier.map(|b| b.hash), last.map(|b| b.hash));
        }
    };
    let old = f.pin();
    assert_seen(&old, [Some(&a3), Some(&b1), Some(&c1), None]);

    f.commit(&[&a2]);
    let new = f.pin();
    assert_seen(&old, [Some(&a1), Some(&b1), Some(&c1), None]);
    assert_seen(&new, [Some(&a3), Some(&b1), Some(&c1), None]);

    // In a reorg, what the import has in the pool is not for readers.
    f.pool.begin_reorg_window();
    f.roll_back_to(2);
    let d1 = send(dave, None, 21_000, 6);
    f.force_add(&d1).unwrap();
    assert_seen(&f.pin(), [None, None, Some(&c1), None]);
    assert_seen(&old, [Some(&a1), Some(&b1), Some(&c1), None]);
    assert_seen(&new, [Some(&a3), Some(&b1), Some(&c1), None]);
    f.commit_priced(&[&b1, &c1], 1100, 1000);
    assert_seen(&f.pin(), [None, Some(&b1), Some(&c1), None]);
    assert_seen(&new, [Some(&a3), Some(&b1), None, None]);
    f.pool.end_reorg_window();
}

#[test]
fn an_unreadable_account_is_an_error_if_blocks_are_pending() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let [alice, bob] = [1, 2].map(user);
    f.add(&send(alice, None, 21_000, 1)).unwrap();
    let mut kv = MemKv::new();
    for address in [alice, bob] {
        PrefixedKv::new(&mut kv, get_account_store_prefix(address))
            .put(FRONTIER_IDENTIFIER_KEY, b"broken")
            .unwrap();
    }
    let store = MomentumStore::with_params(None, Arc::new(kv), Arc::default());
    assert!(f.pool.get_account_store_over(&store, alice).is_err());
    let account = f.pool.get_account_store_over(&store, bob).unwrap();
    assert!(account.identifier().is_err());
}

/// The reorg waits for the lock of the pool, so readers don't read the store while they hold it
/// (`AccountPool.GetFrontierAccountStore`), and not at all for an account without a pending block.
#[test]
fn readers_leave_the_pool_alone_while_they_read_the_store() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let [alice, bob] = [1, 2].map(user);
    let [a1, b1] = [alice, bob].map(|address| send(address, None, 21_000, 1));
    f.commit(&[&a1, &b1]);
    let a2 = send(alice, Some(&a1), 21_000, 2);
    f.add(&a2).unwrap();
    let pinned = f.pin();
    f.take_account_reads();
    let assert_over_pinned = || {
        let over = |address| f.pool.get_account_store_over(&pinned, address).unwrap();
        let [of_alice, of_bob] = [over(alice), over(bob)];
        let held = f.take_account_reads();
        assert_eq!(held, [None], "the pool was locked");
        assert_eq!(of_alice.identifier().unwrap(), a2.identifier());
        assert_eq!(of_bob.identifier().unwrap(), b1.identifier());
        f.take_account_reads();
    };
    assert_over_pinned();
    let stores = [
        f.pool.get_frontier_account_store(alice),
        f.pool.get_account_store(alice, a2.identifier()).unwrap(),
        f.pool.get_account_store_for_readers(alice),
    ];
    assert_eq!(f.take_account_reads(), [None; 3], "the pool was locked");
    for store in stores {
        assert_eq!(store.identifier().unwrap(), a2.identifier());
    }
    f.take_account_reads();
    f.pool.begin_reorg_window();
    assert_over_pinned();

    let store = f.pool.get_account_store_for_readers(alice);
    let held = f.take_account_reads();
    assert_eq!(held, [None], "the pool was locked");
    assert_eq!(store.identifier().unwrap(), a2.identifier());

    let store = f.pool.get_account_store_for_readers(bob);
    assert_eq!(f.take_account_reads(), []);
    assert_eq!(store.identifier().unwrap(), b1.identifier());
}

/// The pool lists its accounts in the order of their addresses, whatever the order in which they
/// came (`AccountPool.GetAllUncommittedAddresses`), also while a reorg runs. A pillar fills a
/// momentum in this order when it can't take every contract.
#[test]
fn pending_blocks_are_listed_by_address() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_empty_to(2);
    let mut expected = Vec::new();
    for n in [7, 3, 9, 1, 8, 2, 6, 4, 5] {
        let first = send(user(n), None, 21_000, n.into());
        let second = send(user(n), Some(&first), 21_000, 100 + u64::from(n));
        for block in [&first, &second] {
            f.add(block).unwrap();
            expected.push((block.address, block.height));
        }
    }
    for (tag, contract) in [(50, TOKEN_CONTRACT), (60, PLASMA_CONTRACT)] {
        let block = contract_receive(contract, None, tag);
        f.add(&block).unwrap();
        expected.push((contract, block.height));
    }
    expected.sort_unstable();
    let listed = || -> Vec<(Address, u64)> {
        let blocks = f.pool.get_all_uncommitted_account_blocks();
        blocks.iter().map(|b| (b.address, b.height)).collect()
    };

    assert_eq!(listed(), expected);
    f.pool.begin_reorg_window();
    assert_eq!(listed(), expected);
    f.roll_back_to(1);
    assert_eq!(listed(), expected);
    f.commit(&[]);
    f.pool.end_reorg_window();
    assert_eq!(listed(), expected);
}

/// Blocks that can't be checked at the end of a reorg stay, and are checked at the next
/// momentum.
#[test]
fn unreadable_chain_defers_the_cut_to_the_next_momentum() {
    let f = Fixture::new(ProtocolParams::default(), 1_000);
    f.commit_empty_to(3);
    let gone = acknowledging(send(user(1), None, 21_000, 1), f.frontier());
    let stays = send(user(2), None, 21_000, 2);
    f.add(&gone).unwrap();
    f.add(&stays).unwrap();

    f.pool.begin_reorg_window();
    f.roll_back_to(2);
    f.set_readable(false);
    f.pool.end_reorg_window();
    assert_eq!(f.pending(user(1)), vec![gone.identifier()]);

    f.set_readable(true);
    f.commit_priced(&[], 1100, 1000);
    assert_eq!(f.pending(user(1)), vec![]);
    assert_eq!(f.pending(user(2)), vec![stays.identifier()]);
}

/// A deferred cut stays due while another reorg runs, whatever that one commits in between.
#[test]
fn failed_reorg_does_not_use_up_a_deferred_cut() {
    let f = Fixture::new(ProtocolParams::default(), 1_000);
    f.commit_empty_to(3);
    let gone = acknowledging(send(user(1), None, 21_000, 1), f.frontier());
    let stays = send(user(2), None, 21_000, 2);
    f.add(&gone).unwrap();
    f.add(&stays).unwrap();

    f.pool.begin_reorg_window();
    f.roll_back_to(2);
    f.set_readable(false);
    f.pool.end_reorg_window();
    f.set_readable(true);

    f.pool.begin_reorg_window();
    f.roll_back_to(1);
    f.commit_priced(&[], 1100, 1000);
    f.roll_back_to(1);
    f.commit_empty_to(2);
    f.pool.end_reorg_window();
    assert_eq!(f.pending(user(1)), vec![gone.identifier()]);

    f.commit_priced(&[], 1100, 1000);
    assert_eq!(f.pending(user(1)), vec![]);
    assert_eq!(f.pending(user(2)), vec![stays.identifier()]);
}

// Port of TestAccountPoolReorgFenceAwaitParksUntilWindowEnds.
#[test]
fn waiting_admissions_continue_when_the_reorg_ends() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let policy = AdmissionWaitPolicy {
        max_wait: Duration::from_secs(60),
        ..AdmissionWaitPolicy::default()
    };
    f.pool.begin_reorg_window();
    thread::scope(|scope| {
        let waiting: Vec<_> = (0..3)
            .map(|_| scope.spawn(|| f.pool.await_admission_ticket(policy)))
            .collect();
        wait_for_waiters(&f.pool, 3);
        f.pool.end_reorg_window();
        for ticket in waiting {
            let ticket = ticket.join().unwrap().unwrap();
            f.pool.validate_admission_ticket(ticket).unwrap();
        }
    });
    assert_eq!(f.pool.admissions_waiting_on_reorg(), 0);
}

// Port of TestAccountPoolReorgFenceFailWindowPoisonsAndWakesParkedWaiters.
#[test]
fn reorg_that_fails_for_good_ends_all_admission() {
    let halted = "chain: account-block admissions halted after an unrecoverable momentum reorg \
                  failure: first";
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_empty_to(2);
    let pending = acknowledging(send(user(2), None, 21_000, 1), f.frontier());
    f.add(&pending).unwrap();
    let ticket = f
        .pool
        .await_admission_ticket(AdmissionWaitPolicy::NO_WAIT)
        .unwrap();
    let policy = AdmissionWaitPolicy {
        max_wait: Duration::from_secs(60),
        ..AdmissionWaitPolicy::default()
    };
    f.pool.begin_reorg_window();
    f.roll_back_to(1);
    thread::scope(|scope| {
        let waiting = scope.spawn(|| f.pool.await_admission_ticket(policy));
        wait_for_waiters(&f.pool, 1);
        f.pool.halt_admissions("halted", "first");
        assert_eq!(waiting.join().unwrap().unwrap_err().to_string(), halted);
    });

    f.pool.halt_admissions("halted", "second");
    f.pool.end_reorg_window();
    f.pool.begin_reorg_window();
    assert!(!f.pool.reorg_window_open());
    f.pool.end_reorg_window();
    let block = send(user(1), None, 21_000, 1);
    assert_eq!(f.add(&block), Err(halted.into()));
    assert_eq!(f.force_add(&block), Err(halted.into()));
    assert_eq!(f.add_with_ticket(&block, ticket), Err(halted.into()));
    assert_eq!(f.pool.admission_halted_error().unwrap().to_string(), halted);
    // Readers still get what was pending before.
    assert_eq!(f.pending(user(2)), vec![pending.identifier()]);
}

/// A failed write halts the chain without the insert lock, so also while a reorg ends: that has
/// found the chain in order, and waits for the pool.
#[test]
fn a_halt_that_comes_as_the_reorg_ends_keeps_the_pool() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_empty_to(2);
    let pending = acknowledging(send(user(2), None, 21_000, 1), f.frontier());
    f.add(&pending).unwrap();
    f.pool.begin_reorg_window();
    f.roll_back_to(1);
    thread::scope(|scope| {
        let held = f.pool.ap_mu.lock();
        let (ends, ending) = mpsc::channel();
        let pool = &f.pool;
        scope.spawn(move || {
            ends.send(()).unwrap();
            pool.end_reorg_window();
        });
        ending.recv().unwrap();
        // Until it waits for the pool, or else it finds the chain halted at once.
        thread::sleep(Duration::from_millis(50));
        f.pool.fence.halt("a failed write".into());
        drop(held);
    });
    // It is not on the chain as it is now, but nobody knows whether that is the chain.
    assert_eq!(f.pending(user(2)), vec![pending.identifier()]);
}

/// A reorg that panics while it ends has failed for good (`runReorg`'s deferred `failWindow` in
/// go-zenon-v1 `internal/protocol/reorg.go`).
#[test]
fn panic_at_the_end_of_a_reorg_ends_all_admission() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let policy = AdmissionWaitPolicy {
        max_wait: Duration::from_secs(60),
        ..AdmissionWaitPolicy::default()
    };
    f.pool.begin_reorg_window();
    f.panic_on_read();
    let halted = thread::scope(|scope| {
        let waiting = scope.spawn(|| f.pool.await_admission_ticket(policy));
        wait_for_waiters(&f.pool, 1);
        let reorg = || drop(InsertGuard::standalone("reorg").with_pool(&f.pool));
        assert!(scope.spawn(reorg).join().is_err());
        waiting.join().unwrap().unwrap_err().to_string()
    });

    assert_eq!(
        halted,
        "chain: account-block admissions halted after an unrecoverable momentum reorg failure: \
         chain: canonical state uncertain after failed rollback: panic inside momentum reorg window"
    );
    assert_eq!(f.pool.admission_halted_error().unwrap().to_string(), halted);
    assert_eq!(f.add(&send(user(1), None, 21_000, 1)), Err(halted));
}

// Port of TestAccountPoolReorgFenceAwaitNeverBlocksOnPoolLock, and the cancellation in
// TestAccountPoolReorgFenceAwaitParksUntilWindowEnds.
#[test]
fn waiting_needs_no_pool_lock_and_ends_when_cancelled() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let cancel = CancellationToken::new();
    let policy = AdmissionWaitPolicy {
        max_wait: Duration::from_secs(60),
        cancel: Some(&cancel),
        ..AdmissionWaitPolicy::default()
    };
    f.pool.begin_reorg_window();
    thread::scope(|scope| {
        let (done, ended) = mpsc::channel();
        let wait = || {
            let done = done.clone();
            let pool = &f.pool;
            scope.spawn(move || done.send(pool.await_admission_ticket(policy)).unwrap());
        };
        wait();
        wait_for_waiters(&f.pool, 1);
        let state = f.pool.ap_mu.lock();
        wait();
        wait_for_waiters(&f.pool, 2);
        cancel.cancel();
        for _ in 0..2 {
            let ticket = ended.recv_timeout(Duration::from_secs(20));
            assert_eq!(
                ticket.expect("still waiting").unwrap_err().to_string(),
                format!("{REORG}\ncontext canceled")
            );
        }
        drop(state);
    });
    assert_eq!(f.pool.admissions_waiting_on_reorg(), 0);

    // Nothing to wait for, and so nothing to cancel.
    f.pool.end_reorg_window();
    f.pool.await_admission_ticket(policy).unwrap();
}

/// Whoever finds the insert lock taken may see it released, and taken by another, before going
/// to sleep. That must not hide that the time is up or the caller gone.
///
/// A free lock is taken whatever the time and the caller: go-zenon-v1 looks at neither once a block
/// has been checked, so a client that sends its block and hangs up gets it into the pool.
#[test]
fn insert_lock_that_keeps_changing_hands_does_not_prolong_the_wait() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let fence = f.pool.fence();
    let ticket = fence
        .await_ticket(&AdmissionWaitPolicy::NO_WAIT.into())
        .unwrap();
    let lock = |free_at_try, max_wait, cancel_at_try: Option<usize>| {
        let cancel = CancellationToken::new();
        if cancel_at_try == Some(0) {
            cancel.cancel();
        }
        let policy = AdmissionWaitPolicy {
            max_wait,
            cancel: Some(&cancel),
            ..AdmissionWaitPolicy::default()
        };
        let tries = Cell::new(0);
        let locked = fence.lock_with_ticket(ticket, &policy.into(), || {
            tries.set(tries.get() + 1);
            if cancel_at_try == Some(tries.get()) {
                cancel.cancel();
            }
            fence.insert_lock_released();
            (tries.get() == free_at_try).then_some(())
        });
        (locked.map_err(|err| err.to_string()), tries.get())
    };
    let long = Duration::from_secs(60);
    let cancelled = Err(ChainError::AdmissionCancelled.to_string());
    let too_late = Err(ChainError::AdmissionReorgInProgress.to_string());
    assert_eq!(lock(1, Duration::ZERO, Some(0)), (Ok(()), 1));
    assert_eq!(lock(2, long, None), (Ok(()), 2));
    assert_eq!(lock(2, Duration::ZERO, None), (too_late, 1));
    assert_eq!(lock(2, long, Some(0)), (cancelled.clone(), 1));
    assert_eq!(lock(2, long, Some(1)), (cancelled, 1));
}

/// An admission that must not wait takes the insert lock if it is free, and does not wait for it.
#[test]
fn admission_without_waiting_tries_the_insert_lock_once() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let fence = f.pool.fence();
    let budget = AdmissionWaitPolicy::NO_WAIT.into();
    let ticket = fence.await_ticket(&budget).unwrap();
    fence
        .lock_with_ticket(ticket, &budget, || Some(()))
        .unwrap();

    let tries = Cell::new(0);
    let locked: Result<(), _> = fence.lock_with_ticket(ticket, &budget, || {
        tries.set(tries.get() + 1);
        // Somebody else gets it each time, so that a caller that waits comes back at once.
        fence.insert_lock_released();
        (tries.get() > 1).then_some(())
    });
    assert_eq!(tries.get(), 1);
    assert!(matches!(locked, Err(ChainError::AdmissionReorgInProgress)));
}

/// Neither does getting a ticket while no reorg is running.
#[test]
fn tickets_are_issued_while_the_pool_is_busy() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let state = f.pool.ap_mu.lock();
    let (done, finished) = mpsc::channel();
    let pool = Arc::clone(&f.pool);
    let asking = thread::spawn(move || {
        let ticket = pool.await_admission_ticket(AdmissionWaitPolicy::NO_WAIT);
        pool.validate_admission_ticket(ticket.unwrap()).unwrap();
        done.send(()).unwrap();
    });
    finished
        .recv_timeout(Duration::from_secs(60))
        .expect("a ticket needs the pool lock");
    drop(state);
    asking.join().unwrap();
}

/// `verifier.Context.AccountStoreAt`: whoever works on a frontier goes on with it after the next
/// momentum. A block that is nowhere is no failure, and a store that can't be read is one.
#[test]
fn account_store_at_a_frontier_is_found_missing_or_unreadable() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let alice = user(1);
    let blocks = [1, 2].map(|tag| send(alice, None, 21_000, tag));
    let before = f.pin();
    let at = |frontier: &_, id| f.pool.get_account_store_at(frontier, alice, id);
    let found = |frontier: &_, id| {
        let store = at(frontier, id).unwrap()?;
        assert_eq!(store.identifier().unwrap(), id);
        Some(store.kv().is_pooled())
    };
    f.add(&blocks[0]).unwrap();
    assert_eq!(found(&before, HashHeight::ZERO), Some(false));
    assert_eq!(found(&before, blocks[0].identifier()), Some(true));
    assert_eq!(found(&before, blocks[1].identifier()), None);

    f.commit(&[&blocks[0]]);
    assert_eq!(found(&before, HashHeight::ZERO), Some(false));
    let after = f.pin();
    assert_eq!(found(&after, HashHeight::ZERO), None);
    assert_eq!(found(&after, blocks[0].identifier()), Some(false));

    f.set_readable(false);
    assert!(at(&after, blocks[0].identifier()).is_err());
    assert!(at(&after, blocks[1].identifier()).is_err());
}

/// Which pending blocks are on top of the confirmed ones can't be told without reading those. If
/// that fails, a reader doesn't get the account as if nothing was pending, also not once the store
/// can be read again.
#[test]
fn an_account_that_could_not_be_read_is_not_one_without_pending_blocks() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let alice = user(1);
    let blocks = [1, 2].map(|tag| send(alice, None, 21_000, tag));
    f.add(&blocks[0]).unwrap();
    f.commit(&[&blocks[0]]);
    let pending = send(alice, Some(&blocks[0]), 21_000, 3);
    f.add(&pending).unwrap();

    let ways = [
        AccountPool::get_frontier_account_store,
        AccountPool::get_account_store_for_readers,
    ];
    for in_a_reorg in [false, true] {
        if in_a_reorg {
            f.pool.begin_reorg_window();
        }
        for read in ways {
            f.set_readable(false);
            let store = read(&f.pool, alice);
            f.set_readable(true);
            assert!(store.identifier().is_err());
            assert!(store.frontier().is_err());
            assert!(store.by_height(1).is_err());
            assert!(store.kv().iter_prefix(&[]).is_err());
            assert_eq!(
                read(&f.pool, alice).identifier().unwrap(),
                pending.identifier()
            );
        }
    }
    f.pool.end_reorg_window();
}

/// What is pending is copied under the pool's lock, and what of it is confirmed by now is looked up
/// once the lock is released, for accounts that have something pending
/// (`AccountPool.GetUncommittedAccountBlocksExpanded` and its callers in go-zenon-v1).
#[test]
fn pending_blocks_are_listed_without_reading_under_the_pools_lock() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let (alice, bob, carol) = (user(1), user(2), user(3));
    let a1 = send(alice, None, 21_000, 1);
    let a2 = send(alice, Some(&a1), 21_000, 2);
    let b1 = send(bob, None, 21_000, 3);
    for block in [&a1, &a2, &b1] {
        f.add(block).unwrap();
    }
    f.confirm_unnoticed(&a1);
    f.confirm_unnoticed(&b1);
    for reorg in [false, true] {
        if reorg {
            f.pool.begin_reorg_window();
        }
        f.take_account_reads();
        assert_eq!(f.pending(carol), []);
        assert_eq!(f.take_account_reads(), []);
        assert_eq!(f.pending(alice), [a2.identifier()]);
        assert_eq!(f.take_account_reads(), [None]);
        let all = f.pool.get_all_uncommitted_account_blocks();
        assert_eq!(all, std::slice::from_ref(&a2));
        assert_eq!(f.take_account_reads(), [None; 2]);
    }
    f.pool.end_reorg_window();
}

/// The pool hears of a momentum or of a rollback a little later than the store, and it can't tell
/// what that means for an account it could not read. A block that comes meanwhile goes on top of
/// what is confirmed, and what does not follow that is not pending any more
/// (`AccountPool.pruneConfirmedPrefixLocked`).
#[test]
fn a_block_goes_on_top_of_what_is_confirmed_when_it_comes() {
    for insert in [Fixture::add, Fixture::force_add] {
        let f = Fixture::new(ProtocolParams::default(), 0);
        f.commit_empty_to(2);
        let [alice, bob, carol, dave] = [1, 2, 3, 4].map(user);
        let next =
            |previous: &AccountBlock, tag| send(previous.address, Some(previous), 21_000, tag);
        let first = |address| send(address, None, 21_000, 1);
        let left = |address| (f.pool.batch_count(address), f.pending(address));

        // The block below the pending one was taken back.
        let a1 = first(alice);
        let a2 = next(&a1, 2);
        f.commit(&[&a1]);
        f.commit(&[&a2]);
        f.add(&next(&a2, 3)).unwrap();
        f.pool.begin_reorg_window();
        f.roll_back_to(3);
        f.set_readable(false);
        f.pool.end_reorg_window();
        f.set_readable(true);
        assert_eq!(f.pool.batch_count(alice), 1);
        let other_a2 = next(&a1, 4);
        insert(&f, &other_a2).unwrap();
        assert_eq!(left(alice), (1, vec![other_a2.identifier()]));

        // Another block was confirmed in the place of the pending one.
        f.add(&first(bob)).unwrap();
        let other_b1 = send(bob, None, 21_000, 5);
        f.confirm_unnoticed(&other_b1);
        let b2 = next(&other_b1, 6);
        insert(&f, &b2).unwrap();
        assert_eq!(left(bob), (1, vec![b2.identifier()]));

        // Both pending blocks were confirmed.
        let c1 = first(carol);
        let c2 = next(&c1, 7);
        for block in [&c1, &c2] {
            f.add(block).unwrap();
            f.confirm_unnoticed(block);
        }
        let c3 = next(&c2, 8);
        insert(&f, &c3).unwrap();
        assert_eq!(left(carol), (1, vec![c3.identifier()]));

        // One of two was.
        let d1 = first(dave);
        let d2 = next(&d1, 9);
        f.add(&d1).unwrap();
        f.add(&d2).unwrap();
        f.confirm_unnoticed(&d1);
        let d3 = next(&d2, 10);
        insert(&f, &d3).unwrap();
        assert_eq!(left(dave), (2, vec![d2.identifier(), d3.identifier()]));

        assert_eq!(f.pool.uncommitted_count(), 5);
        assert_eq!(f.pool.pooled_address_count(), 4);
        f.commit(&[]);
        assert_eq!(f.pool.uncommitted_count(), 5);
    }
}

/// What is confirmed is read once for a block, whatever becomes of it in the pool, and no pending
/// one is read from the state of its account (`AccountPool.addAccountBlockTransaction`).
#[test]
fn an_insert_reads_the_confirmed_block_once() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let alice = user(1);
    let a1 = send(alice, None, 21_000, 1);
    let a2 = send(alice, Some(&a1), 21_000, 2);
    let dearer = send(alice, Some(&a1), 42_000, 3);
    let mut signed_again = a1.copy();
    signed_again.signature = vec![1; 64];
    f.take_account_reads();
    for (insert, block) in [
        (Fixture::add as fn(&Fixture, &AccountBlock) -> _, &a1),
        (Fixture::add, &a2),
        (Fixture::add, &dearer),
        (Fixture::force_add, &signed_again),
    ] {
        insert(&f, block).unwrap();
        assert_eq!(f.take_account_reads().len(), 1);
    }
    assert!(f.add(&dearer).is_err());
    assert_eq!(f.take_account_reads().len(), 1);
    assert_eq!(f.pending(alice), [a1.identifier(), dearer.identifier()]);
}
