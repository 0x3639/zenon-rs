use std::sync::Arc;

use zenon_chain::ChainError;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::Hash;
use zenon_nom::{DetailedMomentum, Momentum};

use super::{noop_abs, noop_blocks, noop_rel};
use crate::downloader::peer::Peer;
use crate::downloader::{Block, ChainInsertFn, Downloader, Session, ETH61};
use crate::error::{Error, ProtocolError};

struct ImportFailureRun {
    d: Arc<Downloader>,
    insert: Arc<Mutex<ChainInsertFn>>,
    head: Arc<Mutex<Hash>>,
    dropped: Arc<Mutex<Vec<String>>>,
    reported: Arc<Mutex<Vec<String>>>,
}

impl ImportFailureRun {
    fn new() -> Self {
        let insert: Arc<Mutex<ChainInsertFn>> =
            Arc::new(Mutex::with_rank(Arc::new(|_| (0, None)), lock_rank::L6));
        let head = Arc::new(Mutex::with_rank(Hash::ZERO, lock_rank::L6));
        let dropped = Arc::new(Mutex::with_rank(Vec::new(), lock_rank::L6));
        let reported = Arc::new(Mutex::with_rank(Vec::new(), lock_rank::L6));

        let head_c = Arc::clone(&head);
        let insert_c = Arc::clone(&insert);
        let dropped_c = Arc::clone(&dropped);
        let reported_c = Arc::clone(&reported);

        let d = Downloader::new(
            Arc::new(|_| false),
            Arc::new(|_| None),
            Arc::new(move || Momentum {
                hash: *head_c.lock(),
                ..Default::default()
            }),
            Arc::new(move |batch| {
                let f = Arc::clone(&insert_c.lock());
                f(batch)
            }),
            Arc::new(move |id| {
                dropped_c.lock().push(id.to_string());
            }),
            Some(Arc::new(move |id, _| {
                reported_c.lock().push(id.to_string());
            })),
        );

        Self {
            d,
            insert,
            head,
            dropped,
            reported,
        }
    }

    fn fail_at(&self, index: usize, err: Error) {
        *self.insert.lock() = Arc::new(move |_| (index, Some(err.clone())));
    }

    fn file(&self, height: u64, deliverer: &str, s: Option<Arc<Session>>) {
        let hash = height_hash(height);
        let mut q = self.d.inner.queue.state.write();
        let idx = (height - 1 - q.block_offset) as usize;
        q.block_cache[idx] = Some(Block {
            raw_block: Arc::new(DetailedMomentum {
                momentum: Momentum {
                    height,
                    hash,
                    ..Default::default()
                },
                ..Default::default()
            }),
            origin_peer: deliverer.to_string(),
            session: s,
        });
        q.block_pool.insert(hash, height);
    }

    fn expect(&self, dropped: &[&str], reported: &[&str]) {
        let got_dropped: Vec<String> = self.dropped.lock().clone();
        let want_dropped: Vec<String> = dropped.iter().map(|s| s.to_string()).collect();
        assert_eq!(got_dropped, want_dropped, "dropped peers mismatch");

        let got_reported: Vec<String> = self.reported.lock().clone();
        let want_reported: Vec<String> = reported.iter().map(|s| s.to_string()).collect();
        assert_eq!(
            got_reported, want_reported,
            "reported to import-failure hook mismatch"
        );
    }
}

fn height_hash(height: u64) -> Hash {
    Hash::new(&[height as u8])
}

fn err_rejected() -> Error {
    ProtocolError::batch_rejected(Error::msg("momentums to insert do not chain"))
}

fn err_misplaced() -> Error {
    ProtocolError::batch_misplaced(Error::msg("can't rollback. Too far"))
}

fn err_inconclusive() -> Error {
    ProtocolError::batch_inconclusive(Error::msg("won't insert side-chain which is not longer"))
}

/// Port of `TestProcessDropsThePeerAnImportFailureBelongsTo`.
#[tokio::test(start_paused = true)]
async fn process_drops_the_peer_an_import_failure_belongs_to() {
    let session_head = Hash::new(b"local head when the session began");

    struct Case {
        name: &'static str,
        err: Error,
        no_session: bool,
        head_moved: bool,
        want_dropped: &'static [&'static str],
        want_reported: &'static [&'static str],
    }

    let cases = [
        Case {
            name: "a verdict on the block at the index",
            err: Error::msg("momentum failed verification"),
            no_session: false,
            head_moved: false,
            want_dropped: &["second"],
            want_reported: &["second"],
        },
        Case {
            name: "a verdict the hashes decide",
            err: err_rejected(),
            no_session: false,
            head_moved: false,
            want_dropped: &["origin"],
            want_reported: &[],
        },
        Case {
            name: "a verdict the hashes decide, after the local chain moved",
            err: err_rejected(),
            no_session: false,
            head_moved: true,
            want_dropped: &["origin"],
            want_reported: &[],
        },
        Case {
            name: "a verdict the hashes decide, on a batch requested outside a session",
            err: err_rejected(),
            no_session: true,
            head_moved: false,
            want_dropped: &[],
            want_reported: &[],
        },
        Case {
            name: "a verdict against a local chain that has not moved",
            err: err_misplaced(),
            no_session: false,
            head_moved: false,
            want_dropped: &["origin"],
            want_reported: &[],
        },
        Case {
            name: "a verdict against a local chain that has moved",
            err: err_misplaced(),
            no_session: false,
            head_moved: true,
            want_dropped: &[],
            want_reported: &[],
        },
        Case {
            name: "a verdict against the local chain, on a batch requested outside a session",
            err: err_misplaced(),
            no_session: true,
            head_moved: false,
            want_dropped: &[],
            want_reported: &[],
        },
        Case {
            name: "an inconclusive verdict",
            err: err_inconclusive(),
            no_session: false,
            head_moved: false,
            want_dropped: &[],
            want_reported: &[],
        },
        Case {
            name: "a spork that this node does not know",
            err: ChainError::UnimplementedSporks {
                hash: Hash::ZERO,
                height: 2,
                spork_ids: Vec::new(),
                message: "unknown active spork".into(),
            }
            .into(),
            no_session: false,
            head_moved: false,
            want_dropped: &[],
            want_reported: &[],
        },
        Case {
            name: "a chain that this node could not restore",
            err: ChainError::CanonicalStateUncertain {
                cause: Box::new(ChainError::Other("insert failed".into())),
                rollback_err: Box::new(ChainError::Other("rollback failed".into())),
            }
            .into(),
            no_session: false,
            head_moved: false,
            want_dropped: &[],
            want_reported: &[],
        },
    ];

    for c in cases {
        let r = ImportFailureRun::new();
        r.fail_at(1, c.err);
        *r.head.lock() = session_head;
        let s = if c.no_session {
            None
        } else {
            Some(Session::new("origin", session_head))
        };
        r.file(1, "first", s.clone());
        r.file(2, "second", s);
        if c.head_moved {
            *r.head.lock() = Hash::new(b"a momentum another import path added");
        }

        r.d.inner.process().await;

        r.expect(c.want_dropped, c.want_reported);
        let (pending, cached) = r.d.inner.queue.size();
        assert_eq!(
            (pending, cached),
            (0, 0),
            "{}: a failed import must end the session's queue",
            c.name
        );
    }
}

/// Port of `TestOwnImportsDoNotCountAsTheLocalChainMoving`.
#[tokio::test(start_paused = true)]
async fn own_imports_do_not_count_as_the_local_chain_moving() {
    for moved_by_another in [false, true] {
        let r = ImportFailureRun::new();
        let init_head = Hash::new(b"local head when the session began");
        *r.head.lock() = init_head;
        let s = Session::new("origin", init_head);

        let head_c = Arc::clone(&r.head);
        *r.insert.lock() = Arc::new(move |batch| {
            *head_c.lock() = batch[batch.len() - 1].momentum.hash;
            (0, None)
        });
        r.file(1, "first", Some(Arc::clone(&s)));
        r.file(2, "second", Some(Arc::clone(&s)));
        r.d.inner.process().await;
        r.expect(&[], &[]);
        assert!(
            s.knows_head(height_hash(2)),
            "the session does not know the head its own import left"
        );

        if moved_by_another {
            *r.head.lock() = Hash::new(b"a momentum another import path added");
        }
        r.fail_at(0, err_misplaced());
        r.file(3, "third", Some(Arc::clone(&s)));
        r.d.inner.process().await;

        if moved_by_another {
            r.expect(&[], &[]);
        } else {
            r.expect(&["origin"], &[]);
        }
    }
}

/// Port of `TestBatchVerdictFollowsTheSessionThatRequestedTheBatch`.
#[tokio::test(start_paused = true)]
async fn batch_verdict_follows_the_session_that_requested_the_batch() {
    let r = ImportFailureRun::new();
    let q = &r.d.inner.queue;

    let deliver = |s: &Arc<Session>, height: u64| -> Hash {
        q.reset();
        q.set_session(Some(Arc::clone(s)));
        q.prepare(height);
        let hash = height_hash(height);
        q.insert(&[hash], true);
        let supplier = Arc::new(Peer::new(
            "supplier",
            ETH61,
            Hash::ZERO,
            noop_rel(),
            noop_abs(),
            noop_blocks(),
        ));
        assert!(q.reserve(&supplier, 1).is_some(), "nothing reserved");
        q.deliver(
            &supplier.id,
            vec![Arc::new(DetailedMomentum {
                momentum: Momentum {
                    height,
                    hash,
                    ..Default::default()
                },
                ..Default::default()
            })],
        )
        .expect("deliver failed");
        hash
    };

    let head = *r.head.lock();
    let first = Session::new("first origin", head);
    deliver(&first, 1);
    let taken = q.take_blocks();
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].origin_peer, "supplier");
    assert!(Arc::ptr_eq(taken[0].session.as_ref().unwrap(), &first));

    // The next session starts while the batch above is still being imported,
    // and files a block of its own.
    let second = Session::new("second origin", head);
    let hash = deliver(&second, 5);
    let block = q.get_block(hash).expect("block of second session missing");
    assert!(Arc::ptr_eq(block.session.as_ref().unwrap(), &second));
    assert!(Arc::ptr_eq(taken[0].session.as_ref().unwrap(), &first));

    r.d.inner
        .drop_for_import_failure(&taken[0], &err_rejected());
    r.expect(&["first origin"], &[]);

    // Resetting the queue forgets the session with the cache.
    q.reset();
    assert!(q.state.read().session.is_none());
}
