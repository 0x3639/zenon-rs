//! 1:1 port of Go `protocol/fetcher/reject_hook_test.go`.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use zenon_common::types::ZERO_HASH;

use crate::error::{Error, Sentinel};

use super::test_util::{detailed, knows_only, new_test_momentum};
use super::Fetcher;

static ERR_REJECTED_ON_CONSENSUS: Sentinel = Sentinel::new("rejected on consensus");

/// An import failure reaches the reject hook with the originating peer and the
/// error before `insert` gives up, so the protocol layer can classify it.
#[tokio::test]
async fn insert_reject_hook_receives_import_error() {
    let parent = new_test_momentum(1, ZERO_HASH);
    let block = new_test_momentum(2, parent.hash);
    let import_err = Error::sentinel(&ERR_REJECTED_ON_CONSENSUS);

    let (rejections_tx, mut rejections_rx) = mpsc::unbounded_channel::<(String, Error)>();
    let f = Fetcher::new(
        knows_only(parent),
        Arc::new(|_| Ok(())),
        Arc::new(|_, _| {}),
        Arc::new(|| 1),
        Arc::new(move |_| (0, Some(import_err.clone()))),
        Arc::new(|_| {}),
        Some(Arc::new(move |id, err| {
            let _ = rejections_tx.send((id.to_owned(), err));
        })),
    );

    f.insert("peer-a", detailed(block));

    let (peer, err) = tokio::time::timeout(Duration::from_secs(5), rejections_rx.recv())
        .await
        .expect("reject hook not called within 5s")
        .expect("rejections channel closed");
    assert!(
        peer == "peer-a" && err.is(&ERR_REJECTED_ON_CONSENSUS),
        "hook got peer={peer:?} err={err}"
    );

    f.stop().await;
}
