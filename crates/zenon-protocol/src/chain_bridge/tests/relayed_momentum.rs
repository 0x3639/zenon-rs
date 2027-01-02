//! What the import makes of momentums that are ahead of the clock, and of those a peer merely
//! relayed. Port of the reorg part of go-zenon-v1 `internal/protocol/gossip_relay_test.go`.

use zenon_chain::test_hooks::{ChainTestHooks, Moment};

use super::*;

/// The child of `parent` that `signer` makes `step` seconds later.
pub(super) fn child(parent: &Momentum, step: u64, signer: &MockKeyPair) -> Arc<DetailedMomentum> {
    let mut m = Momentum {
        version: 1,
        chain_identifier: parent.chain_identifier,
        previous_hash: parent.hash,
        height: parent.height + 1,
        timestamp_unix: parent.timestamp_unix + step,
        changes_hash: Patch::new().hash(),
        ..Momentum::default()
    };
    sign(&mut m, signer);
    Arc::new(DetailedMomentum::new(m, Vec::new()))
}

/// Completes `m` with its hash and the signature of `signer`.
pub(super) fn sign(m: &mut Momentum, signer: &MockKeyPair) {
    m.hash = m.compute_hash();
    m.signature = signer.sign(m.hash.bytes()).to_vec();
    m.public_key = signer.public.to_vec();
}

/// An account-block that no momentum lists.
fn unlisted() -> AccountBlock {
    AccountBlock {
        version: 1,
        ..AccountBlock::default()
    }
}

/// A node at genesis where only [`USER1`] makes momentums.
pub(super) fn node() -> BridgeFixture {
    let f = BridgeFixture::new();
    f.consensus.elects_user1.store(true, Ordering::SeqCst);
    f
}

/// How far the clock of `f` is ahead of its genesis.
fn age(f: &BridgeFixture) -> u64 {
    f.clock.now_unix() as u64 - f.momentum_at(1).timestamp_unix
}

/// Imports `batch` as an answer of `server`. Returns the failure, and whether `server` is
/// quarantined for it.
fn served(f: &BridgeFixture, batch: &[Arc<DetailedMomentum>]) -> (ProtocolError, bool) {
    let pm = ProtocolManager::new(1, 1, Arc::new(f.bridge.clone()));
    let server: Arc<str> = Arc::from("server");
    let attribution = BatchAttribution {
        session: Arc::clone(&server),
        deliverers: vec![Arc::clone(&server); batch.len()],
    };
    let failure = pm.import_from_download(&attribution, batch).failure;
    (failure.expect("a failure").err, pm.quarantined(&server))
}

/// A timestamp ahead of the local clock excuses only what the elected producer signed. Anything
/// else is a forgery on any clock, and its server is penalized (`TestForgedFutureTimestamp-
/// IsPenalized` and the first part of `TestFutureTimestampPenalizesNobody`).
#[test]
fn only_a_genuine_momentum_may_be_ahead_of_the_clock() {
    type Forge = fn(&mut DetailedMomentum);
    let forgeries: [(&str, Forge); 9] = [
        ("nothing", |_| {}),
        ("timestamp of another hash", |d| {
            d.momentum.timestamp_unix += 60;
        }),
        ("another producer", |d| {
            let hash = d.momentum.hash;
            d.momentum.public_key = USER2.public.to_vec();
            d.momentum.signature = USER2.sign(hash.bytes()).to_vec();
        }),
        ("no signature", |d| d.momentum.signature.clear()),
        ("short key", |d| d.momentum.public_key = vec![1]),
        ("data under the signature", |d| {
            d.momentum.data = b"x".to_vec();
            d.momentum.hash = d.momentum.compute_hash();
        }),
        ("fusion price outside the hash", |d| {
            d.momentum.next_fusion_price = 1;
        }),
        ("work price outside the hash", |d| {
            d.momentum.next_work_price = 1;
        }),
        ("unlisted account-block", |d| {
            d.account_blocks = vec![unlisted()];
        }),
    ];
    for (name, forge) in forgeries {
        // The child of the head, and the start of a side chain.
        for height in [1, 2] {
            let f = node();
            f.insert_momentums_to(height, 10);
            let genesis = f.momentum_at(1);
            let mut forged = (*child(&genesis, age(&f) + 60, &USER1)).clone();
            forge(&mut forged);
            let next = child(&forged.momentum, 10, &USER1);
            let (err, quarantined) = served(&f, &[Arc::new(forged), next]);
            let genuine = name == "nothing";
            assert_eq!(
                (err.is_momentum_early(), quarantined),
                (genuine, !genuine),
                "{name}, {height}: {err}"
            );
            assert!(f.bridge.rejected_candidates().is_empty(), "{name}: {err}");
            assert_eq!(f.bridge.current_block().unwrap().height, height);
        }
    }
}

/// Whoever serves a momentum chooses its timestamp. However far ahead that is, it excuses the pillar
/// that is elected for this slot, and nobody else.
#[test]
fn no_timestamp_is_so_far_ahead_that_it_excuses_a_stranger() {
    const CEILING: u64 = i64::MAX as u64;
    for height in [1, 2] {
        let mut f = BridgeFixture::new();
        f.insert_momentums_to(height, 10);
        let elections = elections_of(&f);
        f.bridge.consensus = Arc::clone(&elections) as Arc<dyn ConsensusVerifier>;
        let genesis = f.momentum_at(1);
        let soon = f.clock.now_unix() as u64 + 60;
        for time in [soon, CEILING, CEILING + 10, u64::MAX] {
            // The start of the slot that it is in, counted from genesis.
            let slot = (time - genesis.timestamp_unix) / 10 * 10;
            let mut excused = Vec::new();
            for (step, signer) in [
                (slot, &*PILLAR1),
                (slot, &*PILLAR2),
                (slot, &*PILLAR3),
                (slot, &*USER1),
                (slot + 1, &*PILLAR1),
                (slot + 1, &*PILLAR2),
                (slot + 1, &*PILLAR3),
            ] {
                let first = child(&genesis, step, signer);
                let next = child(&first.momentum, 1, signer);
                let (err, quarantined) = served(&f, &[Arc::clone(&first), next]);
                assert_eq!(quarantined, !err.is_momentum_early(), "{step}: {err}");
                if quarantined {
                    let verdict = Some(&VerifierError::MTimestampInTheFuture);
                    assert_eq!(err.verifier_error(), verdict, "{step}: {err}");
                } else {
                    excused.push((step, first.momentum.producer()));
                }
            }
            let elected = |signer: &&MockKeyPair| {
                let momentum = &child(&genesis, slot, signer).momentum;
                let elected = elections.verify_momentum_producer_at(genesis.identifier(), momentum);
                elected.unwrap()
            };
            let pillars = [&*PILLAR1, &*PILLAR2, &*PILLAR3];
            let elected = pillars.into_iter().find(elected).expect("somebody");
            assert_eq!(excused, [(slot, elected.address)], "{height}, {slot}");
        }
        assert_eq!(f.bridge.current_block().unwrap().height, height);
    }
}

/// Imports `batch`, each momentum as an answer of a peer of its own. Returns whether the chain
/// grew, the failure, and who is quarantined for it by the place in the batch.
fn served_by_many(
    f: &BridgeFixture,
    batch: &[Arc<DetailedMomentum>],
) -> (bool, ProtocolError, Vec<usize>) {
    let pm = ProtocolManager::new(1, 1, Arc::new(f.bridge.clone()));
    let deliverers: Vec<Arc<str>> = (0..batch.len())
        .map(|i| Arc::from(format!("peer-{i}")))
        .collect();
    let attribution = BatchAttribution {
        session: Arc::from("session"),
        deliverers: deliverers.clone(),
    };
    let outcome = pm.import_from_download(&attribution, batch);
    assert!(!pm.quarantined("session"));
    let quarantined = (0..batch.len())
        .filter(|&i| pm.quarantined(&deliverers[i]))
        .collect();
    let failure = outcome.failure.expect("a failure");
    (outcome.imported, failure.err, quarantined)
}

/// What is due of a longer side chain replaces the local one and stays. Its tail that is ahead of
/// the clock is imported once that has caught up, and nobody pays for it (the future timestamp of
/// `TestReorgSideChainKeepsWinningPrefixOnLateFailure`).
#[test]
fn a_side_chain_with_an_early_tail_keeps_what_is_due() {
    let f = node();
    f.insert_momentums_to(6, 10);
    let mut side: Vec<Arc<DetailedMomentum>> = Vec::new();
    for step in [13, 10, 10, age(&f)] {
        let parent = side
            .last()
            .map_or_else(|| f.momentum_at(4), |detailed| detailed.momentum.clone());
        side.push(child(&parent, step, &USER1));
    }
    let (grew, err, quarantined) = served_by_many(&f, &side);
    assert!(grew && err.is_momentum_early(), "{err}");
    assert!(!err.is_side_chain_rejected() && quarantined.is_empty());
    assert!(f.bridge.rejected_candidates().is_empty());
    let head = f.bridge.current_block().unwrap().identifier();
    assert_eq!(head, side[2].momentum.identifier());

    f.clock.set_unix(side[3].momentum.timestamp_unix as i64);
    assert!(f.bridge.insert_chain(&side[3..]).1.is_none());
    let head = f.bridge.current_block().unwrap().identifier();
    assert_eq!(head, side[3].momentum.identifier());
}

/// A batch starts with momentums the node has. The new ones before a failure stay, and it is held
/// against the peer that served an altered momentum, not against one whose momentum is only ahead
/// of the clock (`TestReorgCanonicalLeadFrontierExtensionKeepsValidPrefix`).
#[test]
fn an_extension_keeps_what_came_before_the_failure() {
    for early in [true, false] {
        let f = node();
        f.insert_momentums_to(5, 10);
        let mut batch: Vec<Arc<DetailedMomentum>> = [4, 5]
            .map(|height| Arc::new(DetailedMomentum::new(f.momentum_at(height), Vec::new())))
            .into();
        for step in [10, 10, age(&f)] {
            batch.push(child(&batch.last().unwrap().momentum, step, &USER1));
        }
        if !early {
            Arc::make_mut(&mut batch[4]).momentum.signature[0] ^= 1;
        }
        let (grew, err, quarantined) = served_by_many(&f, &batch);
        assert!(grew, "{err}");
        assert_eq!(err.is_momentum_early(), early, "{err}");
        assert_eq!(err.is_side_chain_rejected(), !early, "{err}");
        assert_eq!(quarantined, if early { vec![] } else { vec![4] });
        let head = f.bridge.current_block().unwrap().identifier();
        assert_eq!(head, batch[3].momentum.identifier());
    }
}

/// When it can't be told who is elected, a timestamp ahead of the clock proves nothing, and nobody
/// pays for that either (`TestFutureTimestampWithoutProducerLookup`).
#[test]
fn a_failed_lookup_of_the_producer_blames_nobody() {
    for height in [1, 2] {
        let f = node();
        f.insert_momentums_to(height, 10);
        let ahead = child(&f.momentum_at(1), age(&f) + 60, &USER1);
        let next = child(&ahead.momentum, 10, &USER1);
        f.consensus.down.store(true, Ordering::SeqCst);
        let (err, quarantined) = served(&f, &[ahead, next]);
        let lookup = ConsensusError::NoMomentumStore.to_string();
        assert!(err.to_string().contains(&lookup), "{height}: {err}");
        assert!(!err.is_momentum_early() && !quarantined, "{height}: {err}");
    }
}

/// Nobody answers for a relayed momentum, so the work on its account-blocks does not start before
/// it is known that the elected producer signed it (`TestRelayedMomentumIsCheckedBeforeItsBody`).
#[test]
fn a_relayed_momentum_is_checked_before_its_body() {
    type Make = fn(&BridgeFixture, &Momentum) -> DetailedMomentum;
    type Expect = fn(&ProtocolError) -> bool;
    fn verdict_is(err: &ProtocolError, want: &VerifierError) -> bool {
        err.verifier_error() == Some(want) && err.quarantines_peer()
    }
    let far = |f: &BridgeFixture| age(f) + RELAYED_MAX_AHEAD_SECS;
    let cases: [(&str, Make, Expect); 6] = [
        (
            "another producer",
            |_, parent| (*child(parent, 10, &USER2)).clone(),
            |err| verdict_is(err, &VerifierError::MProducerInvalid),
        ),
        (
            "with the timestamp of the parent",
            |_, parent| (*child(parent, 0, &USER1)).clone(),
            |err| verdict_is(err, &VerifierError::MTimestampNotIncreasing),
        ),
        (
            "altered signature",
            |_, parent| {
                let mut d = (*child(parent, 10, &USER1)).clone();
                d.momentum.signature[0] ^= 1;
                d
            },
            |err| verdict_is(err, &VerifierError::MSignatureInvalid),
        ),
        (
            "unlisted account-block",
            |_, parent| {
                let mut d = (*child(parent, 10, &USER1)).clone();
                d.account_blocks = vec![unlisted()];
                d
            },
            |err| err.is_uncommitted_body(),
        ),
        (
            "far ahead",
            |f, parent| {
                f.consensus.panic_at(1);
                let step = age(f) + RELAYED_MAX_AHEAD_SECS + 1;
                (*child(parent, step, &USER1)).clone()
            },
            |err| verdict_is(err, &VerifierError::MTimestampInTheFuture),
        ),
        (
            "nobody knows who is elected",
            |f, parent| {
                f.consensus.down.store(true, Ordering::SeqCst);
                (*child(parent, 10, &USER1)).clone()
            },
            |err| !err.quarantines_peer() && err.verifier_error().is_some(),
        ),
    ];
    for (name, make, expected) in cases {
        let f = node();
        let relayed = Arc::new(make(&f, &f.momentum_at(1)));
        let body = || panic!("{name}: went on past the check");
        let err = f.bridge.insert_relayed(&relayed, &body).unwrap_err();
        assert!(expected(&err) && !err.is_momentum_early(), "{name}: {err}");
        assert_eq!(f.bridge.current_block().unwrap().height, 1, "{name}");
    }

    // The last one whose producer is looked up is early, and a good one is imported.
    let f = node();
    let genesis = f.momentum_at(1);
    let looked_at = AtomicUsize::new(0);
    let body = || {
        looked_at.fetch_add(1, Ordering::SeqCst);
        Vec::new()
    };
    let early = child(&genesis, far(&f), &USER1);
    let err = f.bridge.insert_relayed(&early, &body).unwrap_err();
    assert!(err.is_momentum_early(), "{err}");
    let good = child(&genesis, 10, &USER1);
    f.bridge.insert_relayed(&good, &body).expect("a good one");
    assert_eq!(looked_at.load(Ordering::SeqCst), 2);
    assert_eq!(f.momentum_at(2).hash, good.momentum.hash);
}

/// What was refused before, or is no child of the head, costs no work on its account-blocks.
#[test]
fn a_relayed_momentum_that_can_not_be_next_is_not_looked_at() {
    let f = node();
    f.insert_momentums_to(3, 10);
    let body = || panic!("looked at the account-blocks");
    let relay = |relayed: &Arc<DetailedMomentum>| f.bridge.insert_relayed(relayed, &body);

    let gap = child(&child(&f.momentum_at(3), 10, &USER1).momentum, 10, &USER1);
    assert!(relay(&gap).unwrap_err().is_batch_misplaced());
    let sibling = child(&f.momentum_at(2), 11, &USER1);
    assert!(relay(&sibling).unwrap_err().is_batch_inconclusive());
    let known = Arc::new(DetailedMomentum::new(f.momentum_at(3), Vec::new()));
    assert!(is_already_there(&relay(&known).unwrap_err()));

    let mut refused = child(&f.momentum_at(3), 10, &USER1).momentum.clone();
    refused.data = vec![1];
    sign(&mut refused, &USER1);
    let refused = Arc::new(DetailedMomentum::new(refused, Vec::new()));
    let err = f.bridge.insert_relayed(&refused, &Vec::new).unwrap_err();
    assert_eq!(err.verifier_error(), Some(&VerifierError::MDataMustBeZero));
    assert!(relay(&refused).unwrap_err().is_side_chain_known_invalid());
}

/// Any peer may relay as many as it likes, also the same one again and again, so there is no line at
/// the level info for one that is not signed by the elected producer, leaves a gap to the head or
/// was refused before.
#[test]
fn a_relayed_momentum_that_is_refused_is_not_in_the_info_log() {
    let f = node();
    f.insert_momentums_to(3, 10);
    let head = f.momentum_at(3);
    let relay = |relayed| f.bridge.insert_relayed(relayed, &Vec::new).unwrap_err();
    let mut wrong = child(&head, 10, &USER1).momentum.clone();
    wrong.data = vec![1];
    sign(&mut wrong, &USER1);
    let wrong = Arc::new(DetailedMomentum::new(wrong, Vec::new()));
    assert!(!relay(&wrong).is_side_chain_known_invalid());

    let unelected = child(&head, 10, &USER2);
    let gap = child(&child(&head, 10, &USER1).momentum, 10, &USER1);
    let (known_invalid, logs) = SaveLogs::of(|| {
        [&unelected, &gap, &wrong].map(|relayed| relay(relayed).is_side_chain_known_invalid())
    });
    assert_eq!(known_invalid, [false, false, true]);
    assert!(logs.contains("rejected earlier"), "{logs}");
    assert!(logs.lines().all(|l| l.contains("level=debug")), "{logs}");
}

/// The head may move to the parent of a relayed momentum after that turned out to be no child of
/// it. The momentum is checked nevertheless (`TestRelayedMomentumIsCheckedBeforeItsBody`).
#[test]
fn a_relayed_momentum_is_checked_when_the_head_moves_to_its_parent() {
    let f = node();
    let parent = child(&f.momentum_at(1), 10, &USER1);
    let step = age(&f) + RELAYED_MAX_AHEAD_SECS;
    let far = child(&parent.momentum, step, &USER1);

    // The parent arrives right after the node has looked what its head is.
    let hooks = ChainTestHooks::new();
    f.chain.set_test_hooks(Arc::clone(&hooks));
    let bridge = f.bridge.clone();
    hooks.interrupt_frontier_store(Moment::After, move || {
        let (_, err) = bridge.insert_chain(std::slice::from_ref(&parent));
        assert!(err.is_none(), "{err:?}");
    });
    let body = || panic!("checked before its parent");
    let err = f.bridge.insert_relayed(&far, &body).unwrap_err();
    assert_eq!(f.bridge.current_block().unwrap().height, 2);
    // Only the check for relayed momentums rejects it outright.
    let verdict = Some(&VerifierError::MTimestampInTheFuture);
    assert_eq!(err.verifier_error(), verdict);
    assert!(!err.is_momentum_early());
}

/// The head may also move while a relayed momentum is checked. The import then decides what the
/// momentum is, as if the head had moved before (`TestHeadMovesWhileRelayedMomentumIsChecked`).
#[test]
fn the_head_may_move_while_a_relayed_momentum_is_checked() {
    let relayed = |other_wins: bool| {
        let f = node();
        let genesis = f.momentum_at(1);
        let relayed = child(&genesis, 10, &USER1);
        let winner = if other_wins {
            child(&genesis, 20, &USER1)
        } else {
            Arc::clone(&relayed)
        };
        f.bridge.insert_relayed(&relayed, &|| {
            let (_, err) = f.bridge.insert_chain(std::slice::from_ref(&winner));
            assert!(err.is_none(), "{err:?}");
            Vec::new()
        })
    };
    let err = relayed(false).unwrap_err();
    assert!(is_already_there(&err), "{err}");
    let err = relayed(true).unwrap_err();
    assert!(err.is_batch_inconclusive(), "{err}");
    assert!(!is_already_there(&err), "{err}");
}

/// The head may leave the parent of a relayed momentum just before the producer is looked up, which
/// fails without the parent. Whether the momentum fits is for the import to say then (`mustCheck`).
#[test]
fn the_parent_of_a_relayed_momentum_may_go_while_it_is_checked() {
    let f = node();
    let genesis = f.momentum_at(1);
    f.insert_momentums_to(2, 10);
    let relayed = child(&f.momentum_at(2), 10, &USER1);
    let first = child(&genesis, 11, &USER1);
    let winner = vec![Arc::clone(&first), child(&first.momentum, 10, &USER1)];
    let bridge = f.bridge.clone();
    let lookup = move || {
        let (_, err) = bridge.insert_chain(&winner);
        assert!(err.is_none(), "{err:?}");
        Err(ConsensusError::NoMomentumStore)
    };
    *f.consensus.next_answer.lock().unwrap() = Some(Box::new(lookup));
    let body = || panic!("looked at the account-blocks");
    let err = f.bridge.insert_relayed(&relayed, &body).unwrap_err();
    assert!(err.is_batch_misplaced(), "{err}");

    // With the parent still there, the failed lookup is what is wrong.
    let relayed = child(&f.momentum_at(3), 10, &USER1);
    let lookup = || Err(ConsensusError::NoMomentumStore);
    *f.consensus.next_answer.lock().unwrap() = Some(Box::new(lookup));
    let err = f.bridge.insert_relayed(&relayed, &body).unwrap_err();
    let lookup = ConsensusError::NoMomentumStore.to_string();
    assert!(err.to_string().contains(&lookup), "{err}");
}

fn is_already_there(err: &ProtocolError) -> bool {
    err.is_batch_inconclusive() && err.to_string().contains("already canonical")
}

/// The node may come by a momentum on another way while a copy of it waits. The copy is not looked at
/// then. It can be altered, so it does not count as imported, or it would be passed on.
#[test]
fn a_copy_of_a_momentum_that_is_there_is_not_imported() {
    let f = node();
    let pm = ProtocolManager::new(1, 1, Arc::new(f.bridge.clone()));
    let original = child(&f.momentum_at(1), 10, &USER1);
    assert!(pm.import_gossiped(&original, false).is_ok());
    let mut altered = (*original).clone();
    altered.momentum.signature[0] ^= 1;
    for copy in [original, Arc::new(altered)] {
        for requested in [false, true] {
            let err = pm.import_gossiped(&copy, requested).unwrap_err();
            assert!(is_already_there(&err) && !err.quarantines_peer(), "{err}");
        }
    }
}
