use std::collections::HashMap;
use std::sync::Arc;

use zenon_common::types::Hash;
use zenon_nom::{DetailedMomentum, Momentum};

use super::{noop_blocks, noop_rel, test_hash};
use crate::downloader::peer::Peer;
use crate::downloader::{Downloader, HashPack, MAX_HASH_FETCH};
use crate::error::ProtocolError;

/// Answers a `getAbsHashes` request the way the protocol handler does:
/// the count is capped at `MAX_HASH_FETCH`, a request above the remote head
/// gets an empty reply, the requested range is clipped to the remote head,
/// momentums start at height 1 so height 0 is never included, and hashes are
/// sent newest first (`peerReply`).
fn peer_reply(
    remote_head: u64,
    peer_hash: impl Fn(u64) -> Hash,
    from: u64,
    mut count: usize,
) -> Vec<Hash> {
    if count > MAX_HASH_FETCH {
        count = MAX_HASH_FETCH;
    }
    if from > remote_head || count == 0 {
        return Vec::new();
    }
    let mut last = from + count as u64 - 1;
    if last > remote_head {
        last = remote_head;
    }
    let mut hashes = Vec::with_capacity(count);
    let mut h = last;
    while h >= from && h >= 1 {
        hashes.push(peer_hash(h));
        if h == 0 {
            break;
        }
        h -= 1;
    }
    hashes
}

/// Builds a downloader over a local chain of `head` blocks sharing history with
/// a peer only up to `fork_at`, and a peer whose own chain reaches
/// `remote_head` and answers `get_abs_hashes` like the protocol handler
/// (`mockAncestorChains`).
fn mock_ancestor_chains(head: u64, remote_head: u64, fork_at: u64) -> (Arc<Downloader>, Peer) {
    let local_hash = move |h: u64| {
        if h <= fork_at {
            test_hash(b's', h)
        } else {
            test_hash(b'l', h)
        }
    };
    let peer_hash = move |h: u64| {
        if h <= fork_at {
            test_hash(b's', h)
        } else {
            test_hash(b'p', h)
        }
    };
    let mut local_by_hash = HashMap::with_capacity(head as usize + 1);
    for h in 1..=head {
        local_by_hash.insert(local_hash(h), h);
    }
    let local_by_hash = Arc::new(local_by_hash);

    let map1 = Arc::clone(&local_by_hash);
    let has_block = Arc::new(move |hash: Hash| map1.contains_key(&hash));

    let map2 = Arc::clone(&local_by_hash);
    let get_block = Arc::new(move |hash: Hash| {
        map2.get(&hash).map(|&h| {
            Arc::new(DetailedMomentum {
                momentum: Momentum {
                    height: h,
                    ..Default::default()
                },
                ..Default::default()
            })
        })
    });
    let head_block = Arc::new(move || Momentum {
        height: head,
        ..Default::default()
    });

    let d = Downloader::new(
        has_block,
        get_block,
        head_block,
        Arc::new(|_| (0, None)),
        Arc::new(|_| {}),
        None,
    );

    let hash_tx = d.inner.hash_tx.clone();
    let get_abs_hashes = Arc::new(move |from: u64, count: usize| {
        let hashes = peer_reply(remote_head, peer_hash, from, count);
        let tx = hash_tx.clone();
        Box::pin(async move {
            let _ = tx
                .send(HashPack {
                    peer_id: "test-peer".to_string(),
                    hashes,
                })
                .await;
            Ok(())
        }) as crate::downloader::FetchFuture
    });

    let p = Peer::new(
        "test-peer",
        0,
        peer_hash(remote_head),
        noop_rel(),
        get_abs_hashes,
        noop_blocks(),
    );
    (d, p)
}

#[tokio::test(start_paused = true)]
async fn find_ancestor_long_fork() {
    const HEAD: u64 = 1100;
    const FORK_AT: u64 = 10;
    let (d, p) = mock_ancestor_chains(HEAD, HEAD, FORK_AT);

    let number = d.inner.find_ancestor(&p).await.expect("find_ancestor");
    assert_eq!(number, FORK_AT, "find_ancestor should return fork point");
}

#[tokio::test(start_paused = true)]
async fn find_ancestor_recent_fork() {
    const HEAD: u64 = 1100;
    const FORK_AT: u64 = 1090;
    let (d, p) = mock_ancestor_chains(HEAD, HEAD, FORK_AT);

    let number = d.inner.find_ancestor(&p).await.expect("find_ancestor");
    assert_eq!(number, FORK_AT, "find_ancestor should return fork point");
}

#[tokio::test(start_paused = true)]
async fn find_ancestor_fresh_node() {
    const HEAD: u64 = 1;
    const FORK_AT: u64 = 1;
    let (d, p) = mock_ancestor_chains(HEAD, 2000, FORK_AT);

    let number = d.inner.find_ancestor(&p).await.expect("find_ancestor");
    assert_eq!(number, FORK_AT);
}

#[tokio::test(start_paused = true)]
async fn find_ancestor_short_chain() {
    const HEAD: u64 = 100;
    const FORK_AT: u64 = 100;
    let (d, p) = mock_ancestor_chains(HEAD, 2000, FORK_AT);

    let number = d.inner.find_ancestor(&p).await.expect("find_ancestor");
    assert_eq!(number, FORK_AT);
}

#[tokio::test(start_paused = true)]
async fn find_ancestor_oversized_reply() {
    let (d, mut p) = mock_ancestor_chains(1, 1, 1);
    let hash_tx = d.inner.hash_tx.clone();
    p.get_abs_hashes = Arc::new(move |_, _| {
        let mut hashes = vec![Hash::ZERO; MAX_HASH_FETCH + 1];
        hashes[0] = test_hash(b's', 1);
        let tx = hash_tx.clone();
        Box::pin(async move {
            let _ = tx
                .send(HashPack {
                    peer_id: "test-peer".to_string(),
                    hashes,
                })
                .await;
            Ok(())
        })
    });

    let err = d.inner.find_ancestor(&p).await.unwrap_err();
    assert!(
        matches!(err, ProtocolError::BadPeer),
        "got {}, want BadPeer",
        err
    );
}

#[tokio::test(start_paused = true)]
async fn find_ancestor_clipped_reply() {
    const HEAD: u64 = 100;
    const REMOTE_HEAD: u64 = 300;
    let (d, p) = mock_ancestor_chains(HEAD, REMOTE_HEAD, HEAD);

    let reply = peer_reply(REMOTE_HEAD, |h| test_hash(b's', h), 0, MAX_HASH_FETCH);
    assert_eq!(reply.len(), REMOTE_HEAD as usize);
    assert_eq!(reply[0], test_hash(b's', REMOTE_HEAD));
    assert_eq!(reply[reply.len() - 1], test_hash(b's', 1));

    let number = d.inner.find_ancestor(&p).await.expect("find_ancestor");
    assert_eq!(number, HEAD);
}

#[tokio::test(start_paused = true)]
async fn find_ancestor_window_origin() {
    let window = MAX_HASH_FETCH as u64;
    let cases = [
        (window - 1, window - 1),
        (window, window - 1),
        (window + 1, window),
    ];
    for (head, want) in cases {
        let (d, p) = mock_ancestor_chains(head, head, head);
        let number = d.inner.find_ancestor(&p).await.expect("find_ancestor");
        assert_eq!(number, want, "head {}", head);
    }
}

#[tokio::test(start_paused = true)]
async fn find_ancestor_peer_below_window() {
    const HEAD: u64 = 1100;
    const REMOTE_HEAD: u64 = 500;
    let (d, p) = mock_ancestor_chains(HEAD, REMOTE_HEAD, REMOTE_HEAD);

    let reply = peer_reply(
        REMOTE_HEAD,
        |h| test_hash(b's', h),
        HEAD - MAX_HASH_FETCH as u64,
        MAX_HASH_FETCH,
    );
    assert!(reply.is_empty());

    let err = d.inner.find_ancestor(&p).await.unwrap_err();
    assert!(
        matches!(err, ProtocolError::EmptyHashSet),
        "got {}, want EmptyHashSet",
        err
    );
}

#[tokio::test(start_paused = true)]
async fn find_ancestor_reply_outside_window() {
    struct Case {
        name: &'static str,
        head: u64,
        num_hashes: usize,
        match_height: u64,
        match_index: usize,
    }
    let cases = [
        Case {
            name: "single hash below window",
            head: 1100,
            num_hashes: 1,
            match_height: 1,
            match_index: 0,
        },
        Case {
            name: "full reply with below-window hash first",
            head: 1100,
            num_hashes: MAX_HASH_FETCH,
            match_height: 1,
            match_index: 0,
        },
        Case {
            name: "implied bottom 89 below window",
            head: 1100,
            num_hashes: MAX_HASH_FETCH,
            match_height: 600,
            match_index: 0,
        },
        Case {
            name: "implied top 1100 above window",
            head: 1100,
            num_hashes: MAX_HASH_FETCH,
            match_height: 1099,
            match_index: 1,
        },
        Case {
            name: "reply longer than match height",
            head: 1,
            num_hashes: MAX_HASH_FETCH - 1,
            match_height: 1,
            match_index: 0,
        },
    ];
    for c in cases {
        let (d, mut p) = mock_ancestor_chains(c.head, c.head, c.head);
        let hash_tx = d.inner.hash_tx.clone();
        p.get_abs_hashes = Arc::new(move |_, _| {
            let mut hashes: Vec<Hash> = (0..c.num_hashes)
                .map(|i| test_hash(b'x', i as u64))
                .collect();
            hashes[c.match_index] = test_hash(b's', c.match_height);
            let tx = hash_tx.clone();
            Box::pin(async move {
                let _ = tx
                    .send(HashPack {
                        peer_id: "test-peer".to_string(),
                        hashes,
                    })
                    .await;
                Ok(())
            })
        });

        let err = d.inner.find_ancestor(&p).await.unwrap_err();
        assert!(
            matches!(err, ProtocolError::BadPeer),
            "{}: got {}, want BadPeer",
            c.name,
            err
        );
    }
}
