//! Port of all handler & budget tests in `protocol/handler_budget_test.go`
//! (the 4 `TokenBucket` unit tests live in `request_budget.rs`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc;
use tokio::time::{timeout, Duration};
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{Hash, HASH_SIZE};
use zenon_nom::{
    decode_detailed_momentums, encode_detailed_momentum, encode_detailed_momentums, AccountBlock,
    DetailedMomentum, Momentum,
};
use zenon_p2p::{msg_pipe, send_raw, BoxFuture, DiscReason, MsgReadWriter, MsgReader};

use crate::clock::SteppedClock;
use crate::downloader::{MAX_BLOCK_FETCH, MAX_HASH_FETCH};
use crate::error::Error;
use crate::fetcher::MAX_ANNOUNCES_PER_PEER;
use crate::handler::ProtocolManager;
use crate::interfaces::{ChainBridge, ChainManager, InsertChainResult, TxPool};
use crate::peer::Peer;
use crate::protocol::{
    decode_hash_list, encode_hash_list, ErrCode, GetBlockHashesData, GetBlockHashesFromNumberData,
    BLOCKS_MSG, BLOCK_HASHES_MSG, GET_BLOCKS_MSG, GET_BLOCK_HASHES_FROM_NUMBER_MSG,
    GET_BLOCK_HASHES_MSG, MAX_BLOCKS_REQUEST, SOFT_RESPONSE_LIMIT,
};
use crate::request_budget::{
    sleep_unless_closed, RequestBudget, WaitFn, REQUEST_LOOKUP_BURST, REQUEST_LOOKUP_RATE,
    REQUEST_MISS_COST, REQUEST_REPLY_BYTE_BURST, REQUEST_REPLY_BYTE_RATE,
};
use crate::tests::handler_getblocks_test::{known_blocks, unknown_hashes};
use crate::tests::{ErrorReadRw, StubP2pPeer};

fn make_large_momentum(hash: Hash, data_len: usize) -> Arc<DetailedMomentum> {
    let m = Momentum {
        hash,
        height: 100,
        data: vec![0u8; data_len],
        ..Default::default()
    };
    Arc::new(DetailedMomentum::new(m, Vec::new()))
}

struct BudgetTestChain {
    known: HashMap<Hash, Arc<DetailedMomentum>>,
    head: Option<Momentum>,
    lookups: AtomicUsize,
    hash_walks: AtomicUsize,
    events: Mutex<Vec<&'static str>>,
}

impl BudgetTestChain {
    fn new(known: HashMap<Hash, Arc<DetailedMomentum>>, head: Option<Momentum>) -> Arc<Self> {
        Arc::new(Self {
            known,
            head,
            lookups: AtomicUsize::new(0),
            hash_walks: AtomicUsize::new(0),
            events: Mutex::with_rank(Vec::new(), lock_rank::L7),
        })
    }

    fn lookups(&self) -> usize {
        self.lookups.load(Ordering::SeqCst)
    }

    fn hash_walks(&self) -> usize {
        self.hash_walks.load(Ordering::SeqCst)
    }

    fn events(&self) -> Vec<&'static str> {
        self.events.lock().clone()
    }

    fn clear_events(&self) {
        self.events.lock().clear();
    }
}

impl TxPool for BudgetTestChain {
    fn add_account_blocks(&self, _blocks: &[AccountBlock]) -> Result<(), Error> {
        Ok(())
    }
    fn get_transactions(&self) -> Vec<AccountBlock> {
        Vec::new()
    }
}

impl ChainManager for BudgetTestChain {
    fn has_block(&self, _hash: Hash) -> bool {
        false
    }
    fn get_block_hashes_from_hash(&self, _hash: Hash, amount: u64) -> Result<Vec<Hash>, Error> {
        self.events.lock().push("walk");
        let mut hashes = Vec::with_capacity(amount as usize);
        for i in 0..amount {
            hashes.push(Hash::new(&[
                b'w',
                b'a',
                b'l',
                b'k',
                (i >> 8) as u8,
                i as u8,
            ]));
        }
        self.hash_walks.fetch_add(hashes.len(), Ordering::SeqCst);
        Ok(hashes)
    }
    fn get_block(&self, hash: Hash) -> Result<Option<Arc<DetailedMomentum>>, Error> {
        self.events.lock().push("lookup");
        self.lookups.fetch_add(1, Ordering::SeqCst);
        Ok(self.known.get(&hash).cloned())
    }
    fn get_block_by_number(&self, num: u64) -> Result<Option<Momentum>, Error> {
        self.events.lock().push("height");
        self.lookups.fetch_add(1, Ordering::SeqCst);
        match &self.head {
            Some(h) if num <= h.height => Ok(Some(h.clone())),
            _ => Ok(None),
        }
    }
    fn current_block(&self) -> Momentum {
        self.events.lock().push("frontier");
        self.head.clone().unwrap_or_default()
    }
    fn status(&self) -> (u64, Hash, Hash) {
        (0, Hash::ZERO, Hash::ZERO)
    }
    fn insert_chain(&self, _chain: &[Arc<DetailedMomentum>]) -> InsertChainResult {
        (0, None)
    }
    fn insert_chain_moved(&self, _chain: &[Arc<DetailedMomentum>]) -> (usize, bool, Option<Error>) {
        (0, false, None)
    }
}

#[derive(Debug)]
struct RequestReply {
    code: u64,
    payload: Vec<u8>,
}

struct WaitRecorder {
    waits: Vec<Duration>,
    lookups_at_wait: Vec<usize>,
    events_at_wait: Vec<usize>,
    wait_err: Option<Error>,
    fail_wait_at: Option<usize>,
}

struct BudgetHarness {
    pm: Arc<ProtocolManager>,
    peer: Arc<Peer>,
    app: Arc<zenon_p2p::MsgPipeRw>,
    chain: Arc<BudgetTestChain>,
    clock: Arc<SteppedClock>,
    rec: Arc<Mutex<WaitRecorder>>,
    replies: mpsc::UnboundedReceiver<RequestReply>,
    reader_task: tokio::task::JoinHandle<()>,
}

impl BudgetHarness {
    fn new(
        chain: Arc<BudgetTestChain>,
        lookup_rate: f64,
        lookup_burst: f64,
        byte_rate: f64,
        byte_burst: f64,
    ) -> Self {
        let (app, net) = msg_pipe();
        let clock = SteppedClock::new();
        let rec = Arc::new(Mutex::with_rank(
            WaitRecorder {
                waits: Vec::new(),
                lookups_at_wait: Vec::new(),
                events_at_wait: Vec::new(),
                wait_err: None,
                fail_wait_at: None,
            },
            lock_rank::L6,
        ));

        let rec_w = Arc::clone(&rec);
        let chain_w = Arc::clone(&chain);
        let clock_w = Arc::clone(&clock);
        let wait: WaitFn = Arc::new(move |d: Duration| {
            let rec = Arc::clone(&rec_w);
            let chain = Arc::clone(&chain_w);
            let clock = Arc::clone(&clock_w);
            Box::pin(async move {
                let err = {
                    let mut r = rec.lock();
                    let idx = r.waits.len();
                    r.waits.push(d);
                    r.lookups_at_wait.push(chain.lookups());
                    r.events_at_wait.push(chain.events().len());
                    if let Some(ref e) = r.wait_err {
                        if r.fail_wait_at.is_none_or(|at| at == idx) {
                            Some(e.clone())
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                if let Some(e) = err {
                    return Err(e);
                }
                clock.advance(d);
                Ok(())
            })
        });

        let pm = ProtocolManager::new(1, 1, Arc::clone(&chain) as Arc<dyn ChainBridge>);
        let peer = Arc::new(Peer::new(61, 1, StubP2pPeer::new(1), net));
        peer.set_request_budget(Some(Arc::new(RequestBudget::new(
            "budget-peer",
            lookup_rate,
            lookup_burst,
            byte_rate,
            byte_burst,
            Some(clock.now_fn()),
            wait,
        ))));

        let (rep_tx, replies) = mpsc::unbounded_channel();
        let app_r = Arc::clone(&app);
        let reader_task = tokio::spawn(async move {
            while let Ok(mut msg) = app_r.read_msg().await {
                let buf = msg.payload.read_all();
                let _ = rep_tx.send(RequestReply {
                    code: msg.code,
                    payload: buf,
                });
            }
        });

        Self {
            pm,
            peer,
            app,
            chain,
            clock,
            rec,
            replies,
            reader_task,
        }
    }

    async fn serve_request<T: TestPayload + Send + 'static>(
        &mut self,
        code: u64,
        payload: T,
    ) -> Result<RequestReply, Error> {
        let app_s = Arc::clone(&self.app);
        let raw = payload.into_rlp_bytes();
        let send_task = tokio::spawn(async move { send_raw(&*app_s, code, raw).await });
        let res = self.pm.handle_msg(&self.peer).await;
        send_task.await.unwrap().expect("send request");
        res?;
        let r = timeout(Duration::from_secs(10), self.replies.recv())
            .await
            .expect("no reply within 10s")
            .expect("reply channel closed");
        Ok(r)
    }

    async fn no_reply(&mut self) {
        if let Ok(Some(r)) = timeout(Duration::from_millis(100), self.replies.recv()).await {
            panic!(
                "expected no reply, got code {} ({} bytes)",
                r.code,
                r.payload.len()
            );
        }
    }

    fn waits(&self) -> Vec<Duration> {
        self.rec.lock().waits.clone()
    }

    fn total_wait(&self) -> Duration {
        self.rec.lock().waits.iter().copied().sum()
    }

    async fn close(self) {
        self.app.close();
        let _ = self.reader_task.await;
        self.pm.stop().await;
    }
}

trait TestPayload {
    fn into_rlp_bytes(self) -> Vec<u8>;
}

impl TestPayload for Vec<Hash> {
    fn into_rlp_bytes(self) -> Vec<u8> {
        encode_hash_list(&self)
    }
}

impl TestPayload for GetBlockHashesData {
    fn into_rlp_bytes(self) -> Vec<u8> {
        self.rlp_encode_to_vec()
    }
}

impl TestPayload for GetBlockHashesFromNumberData {
    fn into_rlp_bytes(self) -> Vec<u8> {
        self.rlp_encode_to_vec()
    }
}

fn decode_blocks_reply(r: &RequestReply) -> Vec<DetailedMomentum> {
    assert_eq!(r.code, BLOCKS_MSG);
    decode_detailed_momentums(&r.payload).expect("decode blocks reply")
}

fn decode_hashes_reply(r: &RequestReply) -> Vec<Hash> {
    assert_eq!(r.code, BLOCK_HASHES_MSG);
    decode_hash_list(&r.payload, usize::MAX).expect("decode hashes reply")
}

fn is_budget_error(err: &Error) -> bool {
    err.to_string()
        .contains(ErrCode::RequestBudgetExceeded.as_str())
}

fn wait_for(units: f64, rate: f64) -> Duration {
    Duration::from_nanos((units / rate * 1e9) as u64)
}

fn expect_waits(got: &[Duration], want: &[Duration]) {
    assert_eq!(got.len(), want.len(), "waits got={got:?} want={want:?}");
    for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
        let diff = g.abs_diff(*w);
        assert!(
            diff <= Duration::from_micros(1),
            "wait {i}: got {g:?}, want {w:?}"
        );
    }
}

/// `TestHandleRequests_UnknownHashStreamIsPacedOnceBudgetRunsDry`.
#[tokio::test]
async fn handle_requests_unknown_hash_stream_is_paced_once_budget_runs_dry() {
    let chain = BudgetTestChain::new(HashMap::new(), None);
    let per_request = 1.0 + 10.0 * REQUEST_MISS_COST;
    const RATE: f64 = 100.0;
    let mut h = BudgetHarness::new(
        Arc::clone(&chain),
        RATE,
        3.0 * per_request + 1.0,
        (1u64 << 30) as f64,
        (1u64 << 30) as f64,
    );

    for _ in 0..3 {
        let r = h
            .serve_request(GET_BLOCKS_MSG, unknown_hashes(10))
            .await
            .expect("within burst");
        assert!(decode_blocks_reply(&r).is_empty());
    }
    expect_waits(&h.waits(), &[]);
    let lookups_before = chain.lookups();

    let r = h
        .serve_request(GET_BLOCKS_MSG, unknown_hashes(10))
        .await
        .expect("paced request must still be served");
    assert!(decode_blocks_reply(&r).is_empty());
    let waits = h.waits();
    assert!(!waits.is_empty());
    assert_eq!(waits[0], wait_for(1.0, RATE));
    assert_eq!(h.rec.lock().lookups_at_wait[0], lookups_before);
    assert_eq!(chain.lookups(), lookups_before + 10);
    assert!(h.total_wait().abs_diff(wait_for(per_request - 1.0, RATE)) <= Duration::from_micros(1));
    h.close().await;
}

/// `TestHandleRequests_MissCostsMoreThanHit`.
#[tokio::test]
async fn handle_requests_miss_costs_more_than_hit() {
    let (known, known_hashes) = known_blocks(4);
    let mut req = known_hashes;
    req.extend(unknown_hashes(2));
    let exact = 1.0 + 4.0 + 2.0 * REQUEST_MISS_COST;
    const RATE: f64 = 50.0;

    let mut h = BudgetHarness::new(
        BudgetTestChain::new(known.clone(), None),
        RATE,
        exact,
        (1u64 << 30) as f64,
        (1u64 << 30) as f64,
    );
    let r = h.serve_request(GET_BLOCKS_MSG, req.clone()).await.unwrap();
    assert_eq!(decode_blocks_reply(&r).len(), 4);
    expect_waits(&h.waits(), &[]);
    h.close().await;

    let mut h2 = BudgetHarness::new(
        BudgetTestChain::new(known, None),
        RATE,
        exact - 1.0,
        (1u64 << 30) as f64,
        (1u64 << 30) as f64,
    );
    h2.serve_request(GET_BLOCKS_MSG, req).await.unwrap();
    expect_waits(&h2.waits(), &[wait_for(1.0, RATE)]);
    h2.close().await;
}

/// `TestHandleRequests_HonestSyncPaceIsNeverPaced`.
#[tokio::test]
async fn handle_requests_honest_sync_pace_is_never_paced() {
    let (known, known_hashes) = known_blocks(MAX_BLOCK_FETCH);
    let mut h = BudgetHarness::new(
        BudgetTestChain::new(known, None),
        REQUEST_LOOKUP_RATE,
        REQUEST_LOOKUP_BURST,
        REQUEST_REPLY_BYTE_RATE,
        REQUEST_REPLY_BYTE_BURST,
    );
    for _ in 0..2000 {
        let r = h
            .serve_request(GET_BLOCKS_MSG, known_hashes.clone())
            .await
            .unwrap();
        assert_eq!(decode_blocks_reply(&r).len(), MAX_BLOCK_FETCH);
        h.clock.advance(Duration::from_millis(100));
    }
    expect_waits(&h.waits(), &[]);
    h.close().await;
}

/// `TestHandleRequests_FlatOutHashSyncIsPacedNotRefused`.
#[tokio::test]
async fn handle_requests_flat_out_hash_sync_is_paced_not_refused() {
    let (known, known_hashes) = known_blocks(1);
    let mut h = BudgetHarness::new(
        BudgetTestChain::new(known, None),
        REQUEST_LOOKUP_RATE,
        REQUEST_LOOKUP_BURST,
        REQUEST_REPLY_BYTE_RATE,
        REQUEST_REPLY_BYTE_BURST,
    );
    const REQUESTS: usize = 512;
    let per_request = 1.0 + MAX_HASH_FETCH as f64;
    for _ in 0..REQUESTS {
        let r = h
            .serve_request(
                GET_BLOCK_HASHES_MSG,
                GetBlockHashesData {
                    hash: known_hashes[0],
                    amount: MAX_HASH_FETCH as u64,
                },
            )
            .await
            .unwrap();
        assert_eq!(decode_hashes_reply(&r).len(), MAX_HASH_FETCH);
    }
    let max_wait = wait_for(per_request, REQUEST_LOOKUP_RATE);
    assert!(
        max_wait <= Duration::from_secs(1),
        "single-request wait {max_wait:?} exceeds 1s"
    );
    for d in h.waits() {
        assert!(d <= max_wait + Duration::from_micros(1));
    }
    let want_total = wait_for(
        REQUESTS as f64 * per_request - REQUEST_LOOKUP_BURST,
        REQUEST_LOOKUP_RATE,
    );
    assert!(h.total_wait().abs_diff(want_total) <= Duration::from_millis(1));
    h.close().await;
}

/// `TestHandleRequests_FlatOutLargeRepliesArePacedNotRefused`.
#[tokio::test]
async fn handle_requests_flat_out_large_replies_are_paced_not_refused() {
    let big = make_large_momentum(Hash::new(b"big"), SOFT_RESPONSE_LIMIT);
    let big_hash = big.momentum.hash;
    let mut known = HashMap::new();
    known.insert(big_hash, big);
    let mut h = BudgetHarness::new(
        BudgetTestChain::new(known, None),
        REQUEST_LOOKUP_RATE,
        REQUEST_LOOKUP_BURST,
        REQUEST_REPLY_BYTE_RATE,
        REQUEST_REPLY_BYTE_BURST,
    );
    const REQUESTS: usize = 48;
    let mut total_reply_bytes = 0usize;
    for _ in 0..REQUESTS {
        let r = h
            .serve_request(GET_BLOCKS_MSG, vec![big_hash])
            .await
            .unwrap();
        total_reply_bytes += r.payload.len();
        assert_eq!(decode_blocks_reply(&r).len(), 1);
    }
    let max_wait = wait_for(
        total_reply_bytes as f64 / REQUESTS as f64,
        REQUEST_REPLY_BYTE_RATE,
    );
    for d in h.waits() {
        assert!(d <= max_wait + Duration::from_millis(1));
    }
    assert!(h.total_wait() > Duration::ZERO);
    h.close().await;
}

/// `TestHandleRequests_BudgetRefillsOverTime`.
#[tokio::test]
async fn handle_requests_budget_refills_over_time() {
    let (known, known_hashes) = known_blocks(2);
    const RATE: f64 = 3.0;
    let mut h = BudgetHarness::new(
        BudgetTestChain::new(known, None),
        RATE,
        3.0,
        (1u64 << 30) as f64,
        (1u64 << 30) as f64,
    );
    // 1 message + 2 hits = 3 units (exact burst).
    h.serve_request(GET_BLOCKS_MSG, known_hashes.clone())
        .await
        .unwrap();
    expect_waits(&h.waits(), &[]);

    // 500ms at 3/s refills 1.5 units: message (1.0) leaves 0.5, first hash
    // waits 0.5/3.0, second hash waits 1.0/3.0.
    h.clock.advance(Duration::from_millis(500));
    h.serve_request(GET_BLOCKS_MSG, known_hashes.clone())
        .await
        .unwrap();
    let want = [wait_for(0.5, RATE), wait_for(1.0, RATE)];
    expect_waits(&h.waits(), &want);

    // A full second refills the entire burst of 3.0 -> no more waits.
    h.clock.advance(Duration::from_secs(1));
    h.serve_request(GET_BLOCKS_MSG, known_hashes).await.unwrap();
    expect_waits(&h.waits(), &want);
    h.close().await;
}

/// `TestHandleRequests_ReplyAboveByteBurstIsRefusedAndNotSent`.
#[tokio::test]
async fn handle_requests_reply_above_byte_burst_is_refused_and_not_sent() {
    let (known, known_hashes) = known_blocks(2);
    let mut h = BudgetHarness::new(
        BudgetTestChain::new(known, None),
        1e9,
        1e9,
        100.0,
        10.0, // smaller than one encoded momentum
    );
    let err = h
        .serve_request(GET_BLOCKS_MSG, known_hashes)
        .await
        .expect_err("reply above byte burst must be refused");
    assert!(is_budget_error(&err));
    expect_waits(&h.waits(), &[]);
    h.no_reply().await;
    // The peer is told it is useless and stays out for the quarantine.
    assert_eq!(err.disc_reason(), DiscReason::USELESS_PEER);
    assert!(h.pm.quarantined(&h.peer.id));
    h.close().await;
}

/// The peer pays for the message it gets, list header included.
#[tokio::test]
async fn handle_requests_blocks_reply_is_charged_in_full() {
    let (known, hashes) = known_blocks(2);
    let size = {
        let blocks: Vec<DetailedMomentum> = hashes.iter().map(|h| (*known[h]).clone()).collect();
        encode_detailed_momentums(&blocks).unwrap().len()
    };
    for (burst, served) in [(size, true), (size - 1, false)] {
        let chain = BudgetTestChain::new(known.clone(), None);
        let mut h = BudgetHarness::new(chain, 1e9, 1e9, 1.0, burst as f64);
        match h.serve_request(GET_BLOCKS_MSG, hashes.clone()).await {
            Ok(reply) => assert!(served && reply.payload.len() == size),
            Err(err) => assert!(!served && is_budget_error(&err), "{err}"),
        }
        h.close().await;
    }
}

/// `TestHandleRequests_ReplyBytesArePaced`.
#[tokio::test]
async fn handle_requests_reply_bytes_are_paced() {
    let big = make_large_momentum(Hash::new(b"big"), 16 * 1024);
    let big_hash = big.momentum.hash;
    let mut known = HashMap::new();
    known.insert(big_hash, big);
    const BYTE_RATE: f64 = 8.0 * 1024.0;
    let mut h = BudgetHarness::new(
        BudgetTestChain::new(known, None),
        (1u64 << 30) as f64,
        (1u64 << 30) as f64,
        BYTE_RATE,
        (20 * 1024) as f64,
    );
    let r1 = h
        .serve_request(GET_BLOCKS_MSG, vec![big_hash])
        .await
        .expect("first reply");
    expect_waits(&h.waits(), &[]);
    let r2 = h
        .serve_request(GET_BLOCKS_MSG, vec![big_hash])
        .await
        .expect("second reply must be paced, not refused");
    assert_eq!(
        r1.payload.len(),
        r2.payload.len(),
        "the paced reply must be sent in full"
    );
    let decoded = decode_blocks_reply(&r2);
    assert_eq!(decoded.len(), 1, "the paced reply must be sent in full");
    assert_eq!(decoded[0].momentum.hash, big_hash);
    let waits = h.waits();
    assert_eq!(
        waits.len(),
        1,
        "expected exactly one byte wait, got {waits:?}"
    );
    assert!(
        waits[0] > Duration::ZERO,
        "expected positive byte wait, got {waits:?}"
    );
    h.close().await;
}

/// `TestHandleRequests_PacedWaitAbandonedWhenPeerCloses`.
#[tokio::test]
async fn handle_requests_paced_wait_abandoned_when_peer_closes() {
    let mut h = BudgetHarness::new(
        BudgetTestChain::new(HashMap::new(), None),
        10.0,
        1.0,
        (1u64 << 30) as f64,
        (1u64 << 30) as f64,
    );
    h.rec.lock().wait_err = Some(Error::msg("peer closed while paced"));
    let err = h
        .serve_request(GET_BLOCKS_MSG, unknown_hashes(1))
        .await
        .expect_err("abandoned wait must return error");
    assert!(err.to_string().contains("peer closed"));
    assert!(!h.pm.quarantined(&h.peer.id), "it stayed inside its budget");
    assert_eq!(h.chain.lookups(), 0);
    h.no_reply().await;
    h.close().await;
}

/// `TestHandleRequests_HashRequestsDrawFromTheSharedBudget`.
#[tokio::test]
async fn handle_requests_hash_requests_draw_from_shared_budget() {
    let (known, known_hashes) = known_blocks(1);
    let hash_cost = 1.0 + MAX_HASH_FETCH as f64;
    const RATE: f64 = 1000.0;
    let chain = BudgetTestChain::new(known, None);
    let mut h = BudgetHarness::new(
        Arc::clone(&chain),
        RATE,
        hash_cost + 2.0,
        (1u64 << 30) as f64,
        (1u64 << 30) as f64,
    );
    let r = h
        .serve_request(
            GET_BLOCK_HASHES_MSG,
            GetBlockHashesData {
                hash: known_hashes[0],
                amount: MAX_HASH_FETCH as u64,
            },
        )
        .await
        .unwrap();
    assert_eq!(decode_hashes_reply(&r).len(), MAX_HASH_FETCH);
    h.serve_request(GET_BLOCKS_MSG, known_hashes.clone())
        .await
        .unwrap();
    expect_waits(&h.waits(), &[]);

    // Bucket is now empty; a second hash request must wait before walking.
    let walks_before = chain.hash_walks();
    let r = h
        .serve_request(
            GET_BLOCK_HASHES_MSG,
            GetBlockHashesData {
                hash: known_hashes[0],
                amount: MAX_HASH_FETCH as u64,
            },
        )
        .await
        .unwrap();
    assert_eq!(decode_hashes_reply(&r).len(), MAX_HASH_FETCH);
    expect_waits(&h.waits(), &[wait_for(hash_cost, RATE)]);
    let events = chain.events();
    let events_at = h.rec.lock().events_at_wait.clone();
    assert_eq!(events_at[0], events.len() - 1);
    assert_eq!(events.last().copied(), Some("walk"));
    assert_eq!(chain.hash_walks(), walks_before + MAX_HASH_FETCH);
    h.close().await;
}

/// `TestHandleRequests_HashRequestIsChargedTheClampedAmount`.
#[tokio::test]
async fn handle_requests_hash_request_is_charged_clamped_amount() {
    let (known, known_hashes) = known_blocks(1);
    let mut h = BudgetHarness::new(
        BudgetTestChain::new(known, None),
        1.0,
        1.0 + MAX_HASH_FETCH as f64,
        (1u64 << 30) as f64,
        (1u64 << 30) as f64,
    );
    let r = h
        .serve_request(
            GET_BLOCK_HASHES_MSG,
            GetBlockHashesData {
                hash: known_hashes[0],
                amount: 1u64 << 40,
            },
        )
        .await
        .unwrap();
    assert_eq!(decode_hashes_reply(&r).len(), MAX_HASH_FETCH);
    expect_waits(&h.waits(), &[]);
    h.close().await;
}

/// `TestHandleRequests_HashesFromNumberDrawFromTheSharedBudget`.
#[tokio::test]
async fn handle_requests_hashes_from_number_draw_from_shared_budget() {
    let mut head = Momentum {
        height: 1000,
        ..Default::default()
    };
    head.hash = head.compute_hash();
    const RATE: f64 = 100.0;
    let chain = BudgetTestChain::new(HashMap::new(), Some(head));
    let mut h = BudgetHarness::new(
        Arc::clone(&chain),
        RATE,
        102.0,
        (1u64 << 30) as f64,
        (1u64 << 30) as f64,
    );

    let r = h
        .serve_request(
            GET_BLOCK_HASHES_FROM_NUMBER_MSG,
            GetBlockHashesFromNumberData {
                number: 1,
                amount: 100,
            },
        )
        .await
        .unwrap();
    assert_eq!(decode_hashes_reply(&r).len(), 100);
    expect_waits(&h.waits(), &[]);

    let walks_before = chain.hash_walks();
    h.serve_request(
        GET_BLOCK_HASHES_FROM_NUMBER_MSG,
        GetBlockHashesFromNumberData {
            number: 1,
            amount: 10,
        },
    )
    .await
    .unwrap();
    expect_waits(&h.waits(), &[wait_for(2.0, RATE), wait_for(10.0, RATE)]);
    let events_at = h.rec.lock().events_at_wait.clone();
    let events = chain.events();
    assert_eq!(&events[events_at[0]..], &["height", "walk"]);
    assert_eq!(events_at[1], events_at[0] + 1);
    assert_eq!(chain.hash_walks(), walks_before + 10);
    h.close().await;
}

/// `TestHandleRequests_MissingHeightFallbackIsCharged`.
#[tokio::test]
async fn handle_requests_missing_height_fallback_is_charged() {
    let mut head = Momentum {
        height: 1000,
        ..Default::default()
    };
    head.hash = head.compute_hash();
    const RATE: f64 = 100.0;
    let chain = BudgetTestChain::new(HashMap::new(), Some(head));
    let mut h = BudgetHarness::new(
        Arc::clone(&chain),
        RATE,
        13.0,
        (1u64 << 30) as f64,
        (1u64 << 30) as f64,
    );
    h.serve_request(
        GET_BLOCK_HASHES_FROM_NUMBER_MSG,
        GetBlockHashesFromNumberData {
            number: 1,
            amount: 11,
        },
    )
    .await
    .unwrap();
    expect_waits(&h.waits(), &[]);
    chain.clear_events();

    let r = h
        .serve_request(
            GET_BLOCK_HASHES_FROM_NUMBER_MSG,
            GetBlockHashesFromNumberData {
                number: 990,
                amount: 20,
            },
        )
        .await
        .unwrap();
    assert_eq!(decode_hashes_reply(&r).len(), 11);
    expect_waits(
        &h.waits(),
        &[
            wait_for(2.0, RATE),
            wait_for(1.0, RATE),
            wait_for(11.0, RATE),
        ],
    );
    assert_eq!(chain.events(), vec!["height", "frontier", "walk"]);
    assert_eq!(h.rec.lock().events_at_wait, vec![0, 1, 2]);

    chain.clear_events();
    let r = h
        .serve_request(
            GET_BLOCK_HASHES_FROM_NUMBER_MSG,
            GetBlockHashesFromNumberData {
                number: 1001,
                amount: 1,
            },
        )
        .await
        .unwrap();
    assert!(decode_hashes_reply(&r).is_empty());
    assert_eq!(chain.events(), vec!["height", "frontier"]);
    h.close().await;
}

/// `TestHandleRequests_FlatOutFromNumberSyncIsPacedNotRefused`.
#[tokio::test]
async fn handle_requests_flat_out_from_number_sync_is_paced_not_refused() {
    let mut head = Momentum {
        height: 1u64 << 40,
        ..Default::default()
    };
    head.hash = head.compute_hash();
    let mut h = BudgetHarness::new(
        BudgetTestChain::new(HashMap::new(), Some(head)),
        REQUEST_LOOKUP_RATE,
        REQUEST_LOOKUP_BURST,
        REQUEST_REPLY_BYTE_RATE,
        REQUEST_REPLY_BYTE_BURST,
    );
    const REQUESTS: usize = 512;
    let per_request = 2.0 + MAX_HASH_FETCH as f64;
    let mut from = 1u64;
    for _ in 0..REQUESTS {
        let r = h
            .serve_request(
                GET_BLOCK_HASHES_FROM_NUMBER_MSG,
                GetBlockHashesFromNumberData {
                    number: from,
                    amount: MAX_HASH_FETCH as u64,
                },
            )
            .await
            .unwrap();
        assert_eq!(decode_hashes_reply(&r).len(), MAX_HASH_FETCH);
        from += MAX_HASH_FETCH as u64;
    }
    let max_wait = wait_for(per_request, REQUEST_LOOKUP_RATE);
    for d in h.waits() {
        assert!(d <= max_wait + Duration::from_micros(1));
    }
    let want_total = wait_for(
        REQUESTS as f64 * per_request - REQUEST_LOOKUP_BURST,
        REQUEST_LOOKUP_RATE,
    );
    assert!(h.total_wait().abs_diff(want_total) <= Duration::from_millis(1));
    h.close().await;
}

fn assert_blocks_equal(got: &[DetailedMomentum], want: &[Arc<DetailedMomentum>]) {
    assert_eq!(got.len(), want.len());
    for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
        let g_enc = encode_detailed_momentum(g).expect("encode got");
        let w_enc = encode_detailed_momentum(w).expect("encode want");
        assert_eq!(g_enc, w_enc, "block {i} RLP mismatch");
    }
}

fn assert_reversed_walk_hashes(got: &[Hash], amount: usize) {
    assert_eq!(got.len(), amount);
    for (i, &h) in got.iter().enumerate() {
        let j = (amount - 1 - i) as u64;
        let want = Hash::new(&[b'w', b'a', b'l', b'k', (j >> 8) as u8, j as u8]);
        assert_eq!(h, want, "hash {i} mismatch");
    }
}

async fn mixed_flat_out_traffic(with_large_reply: bool) -> Vec<Duration> {
    let (mut known, known_hashes) = known_blocks(MAX_ANNOUNCES_PER_PEER);
    let big = make_large_momentum(Hash::new(b"big"), SOFT_RESPONSE_LIMIT);
    let big_hash = big.momentum.hash;
    known.insert(big_hash, Arc::clone(&big));
    let mut head = Momentum {
        height: 1u64 << 40,
        ..Default::default()
    };
    head.hash = head.compute_hash();
    let want_dl: Vec<Arc<DetailedMomentum>> = known_hashes[..MAX_BLOCK_FETCH]
        .iter()
        .map(|h| Arc::clone(&known[h]))
        .collect();
    let want_f2: Vec<Arc<DetailedMomentum>> = known_hashes[MAX_BLOCK_FETCH..MAX_ANNOUNCES_PER_PEER]
        .iter()
        .map(|h| Arc::clone(&known[h]))
        .collect();
    let want_big = vec![Arc::clone(&big)];

    let mut h = BudgetHarness::new(
        BudgetTestChain::new(known, Some(head)),
        REQUEST_LOOKUP_RATE,
        REQUEST_LOOKUP_BURST,
        REQUEST_REPLY_BYTE_RATE,
        REQUEST_REPLY_BYTE_BURST,
    );

    let mut per_set = Vec::new();
    const SETS: usize = 64;
    for _ in 0..SETS {
        let before = h.total_wait();
        let r = h
            .serve_request(
                GET_BLOCK_HASHES_FROM_NUMBER_MSG,
                GetBlockHashesFromNumberData {
                    number: 1,
                    amount: MAX_HASH_FETCH as u64,
                },
            )
            .await
            .unwrap();
        assert_reversed_walk_hashes(&decode_hashes_reply(&r), MAX_HASH_FETCH);

        // Downloader block fetch.
        let r = h
            .serve_request(GET_BLOCKS_MSG, known_hashes[..MAX_BLOCK_FETCH].to_vec())
            .await
            .unwrap();
        assert_blocks_equal(&decode_blocks_reply(&r), &want_dl);

        // Fetcher batch of MAX_ANNOUNCES_PER_PEER split into two MAX_BLOCK_FETCH messages.
        let r = h
            .serve_request(GET_BLOCKS_MSG, known_hashes[..MAX_BLOCK_FETCH].to_vec())
            .await
            .unwrap();
        assert_blocks_equal(&decode_blocks_reply(&r), &want_dl);
        let r = h
            .serve_request(
                GET_BLOCKS_MSG,
                known_hashes[MAX_BLOCK_FETCH..MAX_ANNOUNCES_PER_PEER].to_vec(),
            )
            .await
            .unwrap();
        assert_blocks_equal(&decode_blocks_reply(&r), &want_f2);

        if with_large_reply {
            let r = h
                .serve_request(GET_BLOCKS_MSG, vec![big_hash])
                .await
                .unwrap();
            assert_blocks_equal(&decode_blocks_reply(&r), &want_big);
        }

        per_set.push(h.total_wait() - before);
    }
    h.close().await;
    per_set
}

/// `TestHandleRequests_MixedFlatOutLookupTrafficStaysInsideTimeouts`.
#[tokio::test]
async fn handle_requests_mixed_flat_out_lookup_traffic_stays_inside_timeouts() {
    let per_set = mixed_flat_out_traffic(false).await;
    assert!(per_set.iter().any(|&d| d > Duration::ZERO));
    for &d in &per_set {
        assert!(d < Duration::from_secs(1), "per-set wait {d:?} >= 1s");
    }
    let per_set_units = (2.0 + MAX_HASH_FETCH as f64) + 3.0 * (1.0 + MAX_BLOCK_FETCH as f64);
    let want_steady = wait_for(per_set_units, REQUEST_LOOKUP_RATE);
    assert!(
        per_set.last().unwrap().abs_diff(want_steady) <= Duration::from_millis(1),
        "steady-state wait {:?} != want {:?}",
        per_set.last().unwrap(),
        want_steady
    );
}

/// `TestHandleRequests_MixedFlatOutByteTrafficStaysInsideTimeouts`.
#[tokio::test]
async fn handle_requests_mixed_flat_out_byte_traffic_stays_inside_timeouts() {
    let per_set = mixed_flat_out_traffic(true).await;
    assert!(per_set.iter().any(|&d| d > Duration::ZERO));
    for &d in &per_set {
        assert!(d < Duration::from_secs(1), "per-set wait {d:?} >= 1s");
    }
    let per_set_units = (2.0 + MAX_HASH_FETCH as f64) + 3.0 * (1.0 + MAX_BLOCK_FETCH as f64) + 2.0;
    let lookup_only = wait_for(per_set_units, REQUEST_LOOKUP_RATE);
    assert!(
        *per_set.last().unwrap() > lookup_only,
        "steady-state wait {:?} did not exceed lookup-only {:?}",
        per_set.last().unwrap(),
        lookup_only
    );
}

/// `TestHandleRequests_AbandonedWaitStopsBeforeTheNextStep`.
#[tokio::test]
async fn handle_requests_abandoned_wait_stops_before_next_step() {
    let mut head = Momentum {
        height: 1000,
        ..Default::default()
    };
    head.hash = head.compute_hash();
    let big = make_large_momentum(Hash::new(b"big"), 16 * 1024);
    let big_hash = big.momentum.hash;

    // 1. Reply-byte wait fails: nothing is written.
    {
        let mut known = HashMap::new();
        known.insert(big_hash, big);
        let chain = BudgetTestChain::new(known, Some(head.clone()));
        let mut h = BudgetHarness::new(chain, 1e9, 1e9, 1024.0, (20 * 1024) as f64);
        h.serve_request(GET_BLOCKS_MSG, vec![big_hash])
            .await
            .unwrap();
        h.rec.lock().wait_err = Some(Error::msg("closed pipe"));
        let err = h
            .serve_request(GET_BLOCKS_MSG, vec![big_hash])
            .await
            .expect_err("expected byte wait error");
        assert!(err.to_string().contains("closed pipe"));
        h.no_reply().await;
        h.close().await;
    }

    // 2. From-number: frontier read's wait fails -> height only, no frontier/walk.
    {
        let chain2 = BudgetTestChain::new(HashMap::new(), Some(head.clone()));
        let mut h2 = BudgetHarness::new(
            Arc::clone(&chain2),
            1.0,
            2.0,
            (1u64 << 30) as f64,
            (1u64 << 30) as f64,
        );
        h2.rec.lock().wait_err = Some(Error::msg("closed pipe"));
        let err = h2
            .serve_request(
                GET_BLOCK_HASHES_FROM_NUMBER_MSG,
                GetBlockHashesFromNumberData {
                    number: 990,
                    amount: 20,
                },
            )
            .await
            .expect_err("expected frontier wait error");
        assert!(err.to_string().contains("closed pipe"));
        assert_eq!(chain2.events(), vec!["height"]);
        h2.no_reply().await;
        h2.close().await;
    }

    // 3. From-number: walk's wait fails -> height + frontier, no walk (3 waits).
    {
        let chain3 = BudgetTestChain::new(HashMap::new(), Some(head));
        let mut h3 = BudgetHarness::new(
            Arc::clone(&chain3),
            1.0,
            14.0,
            (1u64 << 30) as f64,
            (1u64 << 30) as f64,
        );
        h3.serve_request(
            GET_BLOCK_HASHES_FROM_NUMBER_MSG,
            GetBlockHashesFromNumberData {
                number: 1,
                amount: 11,
            },
        )
        .await
        .unwrap();
        chain3.clear_events();
        {
            let mut r = h3.rec.lock();
            r.wait_err = Some(Error::msg("closed pipe"));
            r.fail_wait_at = Some(2);
        }
        let err = h3
            .serve_request(
                GET_BLOCK_HASHES_FROM_NUMBER_MSG,
                GetBlockHashesFromNumberData {
                    number: 990,
                    amount: 20,
                },
            )
            .await
            .expect_err("expected walk wait error");
        assert!(err.to_string().contains("closed pipe"));
        assert_eq!(chain3.events(), vec!["height", "frontier"]);
        assert_eq!(h3.waits().len(), 3);
        h3.no_reply().await;
        h3.close().await;
    }
}

/// `TestHandleRequests_HashReplyBytesAreCharged`.
#[tokio::test]
async fn handle_requests_hash_reply_bytes_are_charged() {
    let (known, known_hashes) = known_blocks(1);
    let mut head = Momentum {
        height: 1000,
        ..Default::default()
    };
    head.hash = head.compute_hash();
    let reply_bytes = 10 * (HASH_SIZE + 1);
    const RATE: f64 = 1000.0;
    let mut h = BudgetHarness::new(
        BudgetTestChain::new(known.clone(), Some(head.clone())),
        1e9,
        1e9,
        RATE,
        reply_bytes as f64,
    );
    h.serve_request(
        GET_BLOCK_HASHES_MSG,
        GetBlockHashesData {
            hash: known_hashes[0],
            amount: 10,
        },
    )
    .await
    .unwrap();
    expect_waits(&h.waits(), &[]);
    h.serve_request(
        GET_BLOCK_HASHES_FROM_NUMBER_MSG,
        GetBlockHashesFromNumberData {
            number: 1,
            amount: 10,
        },
    )
    .await
    .unwrap();
    expect_waits(&h.waits(), &[wait_for(reply_bytes as f64, RATE)]);
    h.close().await;

    // Second subcase from Go: burst = 2*cost - 1 at byte_rate = 33.0 ->
    // 2nd GetBlockHashesMsg waits 1.0 / 33.0.
    const SUB_RATE: f64 = 33.0;
    let mut h2 = BudgetHarness::new(
        BudgetTestChain::new(known, Some(head)),
        1e9,
        1e9,
        SUB_RATE,
        (2 * reply_bytes - 1) as f64,
    );
    h2.serve_request(
        GET_BLOCK_HASHES_MSG,
        GetBlockHashesData {
            hash: known_hashes[0],
            amount: 10,
        },
    )
    .await
    .unwrap();
    expect_waits(&h2.waits(), &[]);
    h2.serve_request(
        GET_BLOCK_HASHES_MSG,
        GetBlockHashesData {
            hash: known_hashes[0],
            amount: 10,
        },
    )
    .await
    .unwrap();
    expect_waits(&h2.waits(), &[wait_for(1.0, SUB_RATE)]);
    h2.close().await;
}

/// `TestHandleRequests_EmptyRequestsAreNotFree`.
#[tokio::test]
async fn handle_requests_empty_requests_are_not_free() {
    const RATE: f64 = 10.0;
    let mut h = BudgetHarness::new(
        BudgetTestChain::new(HashMap::new(), None),
        RATE,
        1.0,
        (1u64 << 30) as f64,
        (1u64 << 30) as f64,
    );
    h.serve_request(GET_BLOCKS_MSG, Vec::<Hash>::new())
        .await
        .unwrap();
    expect_waits(&h.waits(), &[]);
    h.serve_request(GET_BLOCKS_MSG, Vec::<Hash>::new())
        .await
        .unwrap();
    expect_waits(&h.waits(), &[wait_for(1.0, RATE)]);
    h.close().await;
}

/// `TestPeer_RequestBudgetDefaultsWhenUnset`.
#[tokio::test]
async fn peer_request_budget_defaults_when_unset() {
    let p = Peer::new(61, 1, StubP2pPeer::new(1), Arc::new(ErrorReadRw));
    p.set_request_budget(None);
    let b = p.request_budget();
    assert!(
        Arc::ptr_eq(&b, &p.request_budget()),
        "request_budget must initialize once and reuse the same instance"
    );
    assert_eq!(b.lookup_rate(), REQUEST_LOOKUP_RATE);
    assert_eq!(b.lookup_burst(), REQUEST_LOOKUP_BURST);
    assert_eq!(b.reply_byte_rate(), REQUEST_REPLY_BYTE_RATE);
    assert_eq!(b.reply_byte_burst(), REQUEST_REPLY_BYTE_BURST);
    assert_eq!(b.lookup_tokens(), REQUEST_LOOKUP_BURST);
    assert_eq!(b.reply_byte_tokens(), REQUEST_REPLY_BYTE_BURST);

    // Exhaust burst and verify the default wait executes cleanly.
    b.admit_lookups(REQUEST_LOOKUP_BURST).await.unwrap();
    b.admit_lookups(1.0).await.unwrap();
}

/// `TestSleepUnlessClosed`.
#[tokio::test]
async fn test_sleep_unless_closed() {
    let closed = CancellationToken::new();
    let wait = sleep_unless_closed(Some(closed.clone()));
    wait(Duration::from_millis(1)).await.unwrap();

    let start = tokio::time::Instant::now();
    let w2 = Arc::clone(&wait);
    let handle = tokio::spawn(async move { w2(Duration::from_secs(10)).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    closed.cancel();
    let res = timeout(Duration::from_secs(2), handle)
        .await
        .expect("wait did not end on close")
        .unwrap();
    assert!(res.is_err());
    assert!(start.elapsed() < Duration::from_secs(1));

    // Already closed: returns at once.
    assert!(wait(Duration::from_secs(2)).await.is_err());
}

/// `TestRequestBudgetDefaults_CoverHonestRequesters`.
#[test]
fn request_budget_defaults_cover_honest_requesters() {
    let block_request = 1.0 + MAX_BLOCK_FETCH as f64;
    let hash_request = 2.0 + MAX_HASH_FETCH as f64;
    let fetcher_batch = 1.0 + MAX_ANNOUNCES_PER_PEER as f64;
    let costliest_block_request = 1.0 + MAX_BLOCKS_REQUEST as f64 * REQUEST_MISS_COST;

    assert!(wait_for(hash_request, REQUEST_LOOKUP_RATE) <= Duration::from_millis(500));
    assert!(wait_for(costliest_block_request, REQUEST_LOOKUP_RATE) <= Duration::from_millis(500));
    assert!(
        wait_for(SOFT_RESPONSE_LIMIT as f64, REQUEST_REPLY_BYTE_RATE) <= Duration::from_millis(500)
    );
    let outstanding = block_request + hash_request + fetcher_batch;
    assert!(REQUEST_LOOKUP_BURST >= 8.0 * outstanding);
    assert!(REQUEST_LOOKUP_BURST >= costliest_block_request);
    assert!(REQUEST_REPLY_BYTE_BURST >= 8.0 * SOFT_RESPONSE_LIMIT as f64);
    assert!(std::hint::black_box(REQUEST_MISS_COST) >= 2.0);
}

/// `TestPeer_DefaultBudgetsAreIndependentAndEndWithTheConnection`.
#[tokio::test]
async fn peer_default_budgets_are_independent_and_end_with_connection() {
    struct TokenRw(CancellationToken);
    impl MsgReader for TokenRw {
        fn read_msg(&self) -> BoxFuture<'_, Result<zenon_p2p::Msg, zenon_p2p::P2pError>> {
            Box::pin(async { Err(zenon_p2p::P2pError::other("unused")) })
        }
    }
    impl zenon_p2p::MsgWriter for TokenRw {
        fn write_msg(&self, _m: zenon_p2p::Msg) -> BoxFuture<'_, Result<(), zenon_p2p::P2pError>> {
            Box::pin(async { Ok(()) })
        }
    }
    impl MsgReadWriter for TokenRw {
        fn closed(&self) -> Option<CancellationToken> {
            Some(self.0.clone())
        }
    }

    let closed_a = CancellationToken::new();
    let a = Peer::new(
        61,
        1,
        StubP2pPeer::new(1),
        Arc::new(TokenRw(closed_a.clone())),
    );
    let b = Peer::new(
        61,
        1,
        StubP2pPeer::new(2),
        Arc::new(TokenRw(CancellationToken::new())),
    );
    assert!(!Arc::ptr_eq(&a.request_budget(), &b.request_budget()));
    assert_eq!(
        a.request_budget().reserve_lookups(REQUEST_LOOKUP_BURST),
        Some(Duration::ZERO),
        "peer a's full burst must reserve with zero wait"
    );
    assert_eq!(
        b.request_budget().reserve_lookups(REQUEST_LOOKUP_BURST),
        Some(Duration::ZERO),
        "exhausting peer a must leave peer b's full burst intact with zero wait"
    );

    let ba = a.request_budget();
    let handle = tokio::spawn(async move { ba.admit_lookups(REQUEST_LOOKUP_BURST).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    closed_a.cancel();
    let res = timeout(Duration::from_secs(2), handle)
        .await
        .expect("wait did not end when connection closed")
        .unwrap();
    assert!(res.is_err());
}
