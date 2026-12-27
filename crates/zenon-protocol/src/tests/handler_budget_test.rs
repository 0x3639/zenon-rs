//! What the three request codes cost a peer (go-zenon-v1 `internal/protocol/manager.go`
//! `handleMessage`). The buckets themselves are tested in `request_budget.rs`.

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
    sleep_unless_closed, BudgetConfig, RequestBudget, WaitFn, MAX_PACE_WAIT, REQUEST_LOOKUP_BURST,
    REQUEST_LOOKUP_RATE, REQUEST_MISS_COST, REQUEST_REPLY_BYTE_BURST, REQUEST_REPLY_BYTE_RATE,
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
}

impl TxPool for BudgetTestChain {
    fn add_account_blocks(
        &self,
        _blocks: &[AccountBlock],
        _cancel: &CancellationToken,
    ) -> Result<(), Error> {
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
            Some(h) if (1..=h.height).contains(&num) => Ok(Some(h.clone())),
            _ => Ok(None),
        }
    }
    fn current_block(&self) -> Result<Momentum, Error> {
        self.events.lock().push("frontier");
        Ok(self.head.clone().unwrap_or_default())
    }
    fn status(&self) -> Result<(u64, Hash, Hash), Error> {
        Ok((0, Hash::ZERO, Hash::ZERO))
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
    /// As in go-zenon-v1, a debt that is not configured is as large as the burst.
    fn new(
        chain: Arc<BudgetTestChain>,
        lookup_rate: u64,
        lookup_burst: u64,
        byte_rate: u64,
        byte_burst: u64,
    ) -> Self {
        let config = BudgetConfig {
            lookup_rate,
            lookup_burst,
            lookup_max_debt: lookup_burst,
            reply_byte_rate: byte_rate,
            reply_byte_burst: byte_burst,
            reply_byte_max_debt: byte_burst,
            max_pace_wait: MAX_PACE_WAIT,
        };
        Self::with_config(chain, config)
    }

    fn with_config(chain: Arc<BudgetTestChain>, config: BudgetConfig) -> Self {
        let (app, net) = msg_pipe();
        let clock = SteppedClock::new();
        let rec = Arc::new(Mutex::with_rank(
            WaitRecorder {
                waits: Vec::new(),
                lookups_at_wait: Vec::new(),
                events_at_wait: Vec::new(),
                wait_err: None,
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
                    r.waits.push(d);
                    r.lookups_at_wait.push(chain.lookups());
                    r.events_at_wait.push(chain.events().len());
                    r.wait_err.clone()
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
            config,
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

    /// Lookups and reply bytes the peer has left.
    fn left(&self) -> (i64, i64) {
        let budget = self.peer.request_budget();
        (budget.lookup_tokens(), budget.reply_byte_tokens())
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

impl TestPayload for Vec<u8> {
    fn into_rlp_bytes(self) -> Vec<u8> {
        self
    }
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

fn wait_for(units: u64, rate: u64) -> Duration {
    Duration::from_nanos((units * 1_000_000_000).div_ceil(rate))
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

/// `TestHandleRequests_UnknownHashStreamIsPacedOnceBudgetRunsDry`. The hashes are paid before the
/// reads, the misses after them; the next request waits until those are paid off.
#[tokio::test]
async fn handle_requests_unknown_hash_stream_is_paced_once_budget_runs_dry() {
    let chain = BudgetTestChain::new(HashMap::new(), None);
    let per_request = 1 + 10 * REQUEST_MISS_COST;
    const RATE: u64 = 100;
    let mut h = BudgetHarness::new(
        Arc::clone(&chain),
        RATE,
        3 * per_request + 1,
        1 << 30,
        1 << 30,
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

    let mut want = vec![wait_for(10, RATE)];
    for i in 1..=5 {
        let r = h
            .serve_request(GET_BLOCKS_MSG, unknown_hashes(10))
            .await
            .expect("paced request must still be served");
        assert!(decode_blocks_reply(&r).is_empty());
        expect_waits(&h.waits(), &want);
        let read_before = lookups_before + 10 * (i - 1);
        assert_eq!(h.rec.lock().lookups_at_wait[i - 1], read_before);
        assert_eq!(chain.lookups(), read_before + 10);
        assert_eq!(h.left().0, -70);
        want.push(wait_for(per_request, RATE));
    }
    h.close().await;
}

/// `TestHandleRequests_MissCostsMoreThanHit`. A hash that is asked for twice is paid once.
#[tokio::test]
async fn handle_requests_miss_costs_more_than_hit() {
    let (known, known_hashes) = known_blocks(4);
    let mut mixed = known_hashes.clone();
    mixed.extend(unknown_hashes(2));
    mixed.extend(mixed.clone());
    for (request, cost) in [
        (known_hashes, 1 + 4),
        (mixed, 1 + 4 + 2 * REQUEST_MISS_COST as i64),
    ] {
        let chain = BudgetTestChain::new(known.clone(), None);
        let mut h = BudgetHarness::new(chain, 50, 100, 1 << 30, 1 << 30);
        let r = h.serve_request(GET_BLOCKS_MSG, request).await.unwrap();
        assert_eq!(decode_blocks_reply(&r).len(), 4);
        assert_eq!(h.left().0, 100 - cost);
        expect_waits(&h.waits(), &[]);
        h.close().await;
    }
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
    let per_request = 1 + MAX_HASH_FETCH as u64;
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
        REQUESTS as u64 * per_request - REQUEST_LOOKUP_BURST,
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
        total_reply_bytes as u64 / REQUESTS as u64,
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
    const RATE: u64 = 3;
    let mut h = BudgetHarness::new(BudgetTestChain::new(known, None), RATE, 3, 1 << 30, 1 << 30);
    // 1 message + 2 hits = 3 units (exact burst).
    h.serve_request(GET_BLOCKS_MSG, known_hashes.clone())
        .await
        .unwrap();
    expect_waits(&h.waits(), &[]);

    // 500ms at 3/s refills one whole unit; the request waits for the other two.
    h.clock.advance(Duration::from_millis(500));
    h.serve_request(GET_BLOCKS_MSG, known_hashes.clone())
        .await
        .unwrap();
    let want = [wait_for(2, RATE)];
    expect_waits(&h.waits(), &want);

    // A full second refills the entire burst of 3 -> no more waits.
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
        1_000_000_000,
        1_000_000_000,
        100,
        10, // with the debt still smaller than one encoded momentum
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
    // The debt adds as much again to the burst.
    for (burst, served) in [
        (size, true),
        (size - 1, true),
        (size.div_ceil(2), true),
        ((size - 1) / 2, false),
    ] {
        let chain = BudgetTestChain::new(known.clone(), None);
        let mut h = BudgetHarness::new(chain, 1 << 30, 1 << 30, 1, burst as u64);
        match h.serve_request(GET_BLOCKS_MSG, hashes.clone()).await {
            Ok(reply) => {
                assert!(served && reply.payload.len() == size);
                assert_eq!(h.left().1, burst as i64 - size as i64);
            }
            Err(err) => assert!(!served && is_budget_error(&err), "{err}"),
        }
        expect_waits(&h.waits(), &[]);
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
    const BYTE_RATE: u64 = 8 * 1024;
    let mut h = BudgetHarness::new(
        BudgetTestChain::new(known, None),
        1 << 30,
        1 << 30,
        BYTE_RATE,
        20 * 1024,
    );
    // The second reply goes out on credit. The third request waits until that is paid off.
    let mut left = 20 * 1024;
    let mut waits = Vec::new();
    for _ in 0..3 {
        if left < 0 {
            waits.push(wait_for(-left as u64, BYTE_RATE));
            left = 0;
        }
        let r = h
            .serve_request(GET_BLOCKS_MSG, vec![big_hash])
            .await
            .expect("paced, not refused");
        let decoded = decode_blocks_reply(&r);
        assert_eq!(decoded.len(), 1, "the paced reply must be sent in full");
        assert_eq!(decoded[0].momentum.hash, big_hash);
        expect_waits(&h.waits(), &waits);
        left -= r.payload.len() as i64;
        assert_eq!(h.left().1, left);
    }
    assert_eq!(waits.len(), 1);
    h.close().await;
}

/// `TestHandleRequests_HashRequestsDrawFromTheSharedBudget`.
#[tokio::test]
async fn handle_requests_hash_requests_draw_from_shared_budget() {
    let (known, known_hashes) = known_blocks(1);
    let hash_cost = 1 + MAX_HASH_FETCH as u64;
    const RATE: u64 = 1000;
    let chain = BudgetTestChain::new(known, None);
    let mut h = BudgetHarness::new(Arc::clone(&chain), RATE, hash_cost + 2, 1 << 30, 1 << 30);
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
        1,
        1 + MAX_HASH_FETCH as u64,
        1 << 30,
        1 << 30,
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
    const RATE: u64 = 100;
    let chain = BudgetTestChain::new(HashMap::new(), Some(head));
    let mut h = BudgetHarness::new(Arc::clone(&chain), RATE, 102, 1 << 30, 1 << 30);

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
    // One unit of the 11 is left.
    expect_waits(&h.waits(), &[wait_for(10, RATE)]);
    let events_at = h.rec.lock().events_at_wait.clone();
    let events = chain.events();
    assert_eq!(&events[events_at[0]..], &["height", "walk"]);
    assert_eq!(chain.hash_walks(), walks_before + 10);
    h.close().await;
}

/// `TestHandleRequests_MissingHeightFallbackIsCharged`. go-zenon-v1 charges for the hashes asked
/// for before it reads anything, whether or not the chain has as many. The one hash from height 0
/// that a peer asks for is the exception: it is answered with a full reply.
#[tokio::test]
async fn handle_requests_from_number_pays_for_the_amount_asked() {
    let mut head = Momentum {
        height: 1000,
        ..Default::default()
    };
    head.hash = head.compute_hash();
    let full = MAX_HASH_FETCH;
    let fallback = &["height", "frontier", "walk"][..];
    for (number, amount, cost, hashes, events) in [
        (990, 20, 21, 11, fallback),
        (990, 11, 12, 11, &["height", "walk"][..]),
        (1001, 1, 2, 0, &["height", "frontier"][..]),
        (1, 0, 1, 0, &[][..]),
        (0, 1, 1 + full as i64, full, fallback),
        (0, 2, 3, 2, &["height", "walk"][..]),
        (1, 1 << 40, 1 + full as i64, full, &["height", "walk"][..]),
    ] {
        let chain = BudgetTestChain::new(HashMap::new(), Some(head.clone()));
        let mut h = BudgetHarness::new(Arc::clone(&chain), 1000, 1000, 1 << 30, 1 << 30);
        // The bucket is empty, so the request waits, before it reads anything.
        h.peer.request_budget().charge(1000, 0).unwrap();
        let r = h
            .serve_request(
                GET_BLOCK_HASHES_FROM_NUMBER_MSG,
                GetBlockHashesFromNumberData { number, amount },
            )
            .await
            .unwrap();
        let what = format!("{amount} from {number}");
        assert_eq!(decode_hashes_reply(&r).len(), hashes, "{what}");
        expect_waits(&h.waits(), &[wait_for(cost as u64, 1000)]);
        assert_eq!(h.rec.lock().events_at_wait, vec![0], "{what}");
        assert_eq!(chain.events(), events, "{what}");
        assert_eq!(h.left().0, 0, "{what}");
        h.close().await;
    }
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
    let per_request = 1 + MAX_HASH_FETCH as u64;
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
        REQUESTS as u64 * per_request - REQUEST_LOOKUP_BURST,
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
    let per_set_units = (1 + MAX_HASH_FETCH as u64) + 3 * (1 + MAX_BLOCK_FETCH as u64);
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
    let per_set_units = (1 + MAX_HASH_FETCH as u64) + 3 * (1 + MAX_BLOCK_FETCH as u64) + 2;
    let lookup_only = wait_for(per_set_units, REQUEST_LOOKUP_RATE);
    assert!(
        *per_set.last().unwrap() > lookup_only,
        "steady-state wait {:?} did not exceed lookup-only {:?}",
        per_set.last().unwrap(),
        lookup_only
    );
}

/// `TestHandleRequests_PacedWaitAbandonedWhenPeerCloses`: nothing is read for a request whose wait
/// is given up, and nothing is charged or sent.
#[tokio::test]
async fn handle_requests_paced_wait_abandoned_when_peer_closes() {
    let hashes = GetBlockHashesData {
        hash: Hash::ZERO,
        amount: 20,
    };
    let from_number = GetBlockHashesFromNumberData {
        number: 990,
        amount: 20,
    };
    let requests = [
        (GET_BLOCKS_MSG, unknown_hashes(1).into_rlp_bytes()),
        (GET_BLOCK_HASHES_MSG, hashes.into_rlp_bytes()),
        (
            GET_BLOCK_HASHES_FROM_NUMBER_MSG,
            from_number.into_rlp_bytes(),
        ),
    ];
    for (code, request) in requests {
        let chain = BudgetTestChain::new(HashMap::new(), None);
        let mut h = BudgetHarness::new(chain, 10, 30, 1 << 30, 1 << 30);
        h.peer.request_budget().charge(30, 0).unwrap();
        h.rec.lock().wait_err = Some(Error::msg("peer closed while paced"));
        let err = h
            .serve_request(code, request)
            .await
            .expect_err("abandoned wait must return error");
        assert!(err.to_string().contains("peer closed"));
        assert!(!h.pm.quarantined(&h.peer.id), "it stayed inside its budget");
        assert!(h.chain.events().is_empty());
        assert_eq!(h.left(), (0, 1 << 30));
        h.no_reply().await;
        h.close().await;
    }
}

/// `TestHandleRequests_AbandonedWaitStopsBeforeTheNextStep`: the same when it is the reply that
/// waits, which takes a debt smaller than the default one.
#[tokio::test]
async fn handle_requests_abandoned_wait_stops_before_next_step() {
    let big = make_large_momentum(Hash::new(b"big"), 16 * 1024);
    let big_hash = big.momentum.hash;
    let chain = BudgetTestChain::new(HashMap::from([(big_hash, big)]), None);
    let config = BudgetConfig {
        reply_byte_rate: 8 * 1024,
        reply_byte_burst: 20 * 1024,
        reply_byte_max_debt: 1024,
        ..BudgetConfig::default()
    };
    let mut h = BudgetHarness::with_config(chain, config);
    let r = h
        .serve_request(GET_BLOCKS_MSG, vec![big_hash])
        .await
        .unwrap();
    let left = h.left();
    let missing = r.payload.len() as i64 - left.1;

    h.rec.lock().wait_err = Some(Error::msg("closed pipe"));
    let err = h
        .serve_request(GET_BLOCKS_MSG, vec![big_hash])
        .await
        .expect_err("expected byte wait error");
    assert!(err.to_string().contains("closed pipe"));
    expect_waits(&h.waits(), &[wait_for(missing as u64, 8 * 1024)]);
    assert_eq!(
        h.left(),
        (left.0 - 2, left.1),
        "the lookup was made, nothing was sent"
    );
    h.no_reply().await;

    h.rec.lock().wait_err = None;
    h.serve_request(GET_BLOCKS_MSG, vec![big_hash])
        .await
        .expect("paced, not refused");
    assert_eq!(h.left().1, 0);
    h.close().await;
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
    let reply_bytes = 10 * (HASH_SIZE as u64 + 1);
    const RATE: u64 = 1000;
    let mut h = BudgetHarness::new(
        BudgetTestChain::new(known, Some(head)),
        1 << 30,
        1 << 30,
        RATE,
        reply_bytes,
    );
    let from_hash = || GetBlockHashesData {
        hash: known_hashes[0],
        amount: 10,
    };
    h.serve_request(GET_BLOCK_HASHES_MSG, from_hash())
        .await
        .unwrap();
    assert_eq!(h.left().1, 0);
    h.serve_request(
        GET_BLOCK_HASHES_FROM_NUMBER_MSG,
        GetBlockHashesFromNumberData {
            number: 1,
            amount: 10,
        },
    )
    .await
    .unwrap();
    assert_eq!(h.left().1, -(reply_bytes as i64));
    expect_waits(&h.waits(), &[]);
    h.serve_request(GET_BLOCK_HASHES_MSG, from_hash())
        .await
        .unwrap();
    expect_waits(&h.waits(), &[wait_for(reply_bytes, RATE)]);
    h.close().await;
}

/// `TestHandleRequests_EmptyRequestsAreNotFree`.
#[tokio::test]
async fn handle_requests_empty_requests_are_not_free() {
    const RATE: u64 = 10;
    let mut h = BudgetHarness::new(
        BudgetTestChain::new(HashMap::new(), None),
        RATE,
        1,
        1 << 30,
        1 << 30,
    );
    h.serve_request(GET_BLOCKS_MSG, Vec::<Hash>::new())
        .await
        .unwrap();
    expect_waits(&h.waits(), &[]);
    h.serve_request(GET_BLOCKS_MSG, Vec::<Hash>::new())
        .await
        .unwrap();
    expect_waits(&h.waits(), &[wait_for(1, RATE)]);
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
    assert_eq!(b.config(), BudgetConfig::default());
    assert_eq!(b.lookup_tokens(), REQUEST_LOOKUP_BURST as i64);
    assert_eq!(b.reply_byte_tokens(), REQUEST_REPLY_BYTE_BURST as i64);

    // Exhaust burst and verify the default wait executes cleanly.
    b.admit_or_pace(REQUEST_LOOKUP_BURST, 0).await.unwrap();
    b.admit_or_pace(1, 0).await.unwrap();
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
    let block_request = 1 + MAX_BLOCK_FETCH as u64;
    let hash_request = 1 + MAX_HASH_FETCH as u64;
    let fetcher_batch = 1 + MAX_ANNOUNCES_PER_PEER as u64;
    let costliest_block_request = 1 + MAX_BLOCKS_REQUEST as u64 * REQUEST_MISS_COST;
    let soft_limit = SOFT_RESPONSE_LIMIT as u64;

    let half_a_second = Duration::from_millis(500);
    assert!(wait_for(hash_request, REQUEST_LOOKUP_RATE) <= half_a_second);
    assert!(wait_for(costliest_block_request, REQUEST_LOOKUP_RATE) <= half_a_second);
    assert!(wait_for(soft_limit, REQUEST_REPLY_BYTE_RATE) <= half_a_second);
    let outstanding = block_request + hash_request + fetcher_batch;
    assert!(REQUEST_LOOKUP_BURST >= 8 * outstanding);
    assert!(REQUEST_LOOKUP_BURST >= costliest_block_request);
    assert!(REQUEST_REPLY_BYTE_BURST >= 8 * soft_limit);
    assert!(std::hint::black_box(REQUEST_MISS_COST) >= 2);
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
    a.request_budget().charge(REQUEST_LOOKUP_BURST, 0).unwrap();
    assert_eq!(
        b.request_budget().lookup_tokens(),
        REQUEST_LOOKUP_BURST as i64,
        "exhausting peer a must leave peer b's full burst intact"
    );

    let ba = a.request_budget();
    let handle = tokio::spawn(async move { ba.admit_or_pace(REQUEST_LOOKUP_BURST, 0).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    closed_a.cancel();
    let res = timeout(Duration::from_secs(2), handle)
        .await
        .expect("wait did not end when connection closed")
        .unwrap();
    assert!(res.is_err());
}
