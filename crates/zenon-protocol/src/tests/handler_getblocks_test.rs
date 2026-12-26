//! Port of `protocol/handler_getblocks_test.go` (handleMsg + RequestBlocks
//! tests) and `protocol/handler_blockhashes_dos_test.go`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use zenon_common::cancel::CancellationToken;
use zenon_common::rlp::{encode_bytes, encode_list_header};
use zenon_common::types::Hash;
use zenon_nom::{decode_detailed_momentums, AccountBlock, DetailedMomentum, Momentum};
use zenon_p2p::{
    msg_pipe, send_raw, BoxFuture, DiscReason, Msg, MsgReadWriter, MsgReader, MsgWriter, P2pError,
};

use crate::downloader::{MAX_BLOCK_FETCH, MAX_HASH_FETCH};
use crate::error::Error;
use crate::handler::ProtocolManager;
use crate::interfaces::{ChainBridge, ChainManager, InsertChainResult, TxPool};
use crate::peer::Peer;
use crate::protocol::{
    decode_hash_list, encode_hash_list, ErrCode, GetBlockHashesFromNumberData, BLOCKS_MSG,
    BLOCK_HASHES_MSG, GET_BLOCKS_MSG, GET_BLOCK_HASHES_FROM_NUMBER_MSG, MAX_BLOCKS_REQUEST,
};
use crate::tests::StubP2pPeer;

struct LookupCountingChain {
    known: HashMap<Hash, Arc<DetailedMomentum>>,
    /// A momentum the store has and cannot read.
    unreadable: Option<Hash>,
    lookups: AtomicUsize,
}

impl LookupCountingChain {
    fn new(known: HashMap<Hash, Arc<DetailedMomentum>>) -> Arc<Self> {
        Self::with_unreadable(known, None)
    }

    fn with_unreadable(
        known: HashMap<Hash, Arc<DetailedMomentum>>,
        unreadable: Option<Hash>,
    ) -> Arc<Self> {
        Arc::new(Self {
            known,
            unreadable,
            lookups: AtomicUsize::new(0),
        })
    }

    fn lookups(&self) -> usize {
        self.lookups.load(Ordering::SeqCst)
    }
}

impl TxPool for LookupCountingChain {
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

impl ChainManager for LookupCountingChain {
    fn has_block(&self, _hash: Hash) -> bool {
        false
    }
    fn get_block_hashes_from_hash(&self, _hash: Hash, _amount: u64) -> Result<Vec<Hash>, Error> {
        Ok(Vec::new())
    }
    fn get_block(&self, hash: Hash) -> Result<Option<Arc<DetailedMomentum>>, Error> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        if self.unreadable == Some(hash) {
            return Err(Error::msg("unreadable"));
        }
        Ok(self.known.get(&hash).cloned())
    }
    fn get_block_by_number(&self, _num: u64) -> Result<Option<Momentum>, Error> {
        Ok(None)
    }
    fn current_block(&self) -> Result<Momentum, Error> {
        Ok(Momentum::default())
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

pub fn known_blocks(n: usize) -> (HashMap<Hash, Arc<DetailedMomentum>>, Vec<Hash>) {
    let mut known = HashMap::with_capacity(n);
    let mut hashes = Vec::with_capacity(n);
    for i in 0..n {
        let mut m = Momentum {
            height: (i + 2) as u64,
            ..Default::default()
        };
        m.hash = m.compute_hash();
        let h = m.hash;
        known.insert(h, Arc::new(DetailedMomentum::new(m, Vec::new())));
        hashes.push(h);
    }
    (known, hashes)
}

pub fn unknown_hashes(n: usize) -> Vec<Hash> {
    (0..n)
        .map(|i| {
            Hash::new(&[
                b'm',
                b'i',
                b's',
                b's',
                (i >> 24) as u8,
                (i >> 16) as u8,
                (i >> 8) as u8,
                i as u8,
            ])
        })
        .collect()
}

struct GetBlocksResult {
    blocks: Vec<DetailedMomentum>,
    answered: bool,
}

async fn serve_get_blocks_raw(
    chain: Arc<LookupCountingChain>,
    payload: Vec<u8>,
) -> (GetBlocksResult, Option<Error>) {
    let (app, net) = msg_pipe();
    let pm = ProtocolManager::new(1, 1, chain as Arc<dyn ChainBridge>);
    let p = Arc::new(Peer::new(61, 1, StubP2pPeer::new(1), net));

    let app_send = Arc::clone(&app);
    let send_task = tokio::spawn(async move {
        let size = payload.len() as u32;
        app_send
            .write_msg(Msg::with_declared_size(GET_BLOCKS_MSG, size, payload))
            .await
    });

    let app_recv = Arc::clone(&app);
    let recv_task = tokio::spawn(async move {
        let Ok(mut msg) = app_recv.read_msg().await else {
            return GetBlocksResult {
                blocks: Vec::new(),
                answered: false,
            };
        };
        assert_eq!(msg.code, BLOCKS_MSG);
        let raw = msg.payload.read_all();
        let blocks = decode_detailed_momentums(&raw).expect("decode reply");
        GetBlocksResult {
            blocks,
            answered: true,
        }
    });

    let err = pm.handle_msg(&p).await.err();
    send_task.await.unwrap().expect("send request");
    if err.is_some() {
        app.close();
    }
    let res = recv_task.await.unwrap();
    app.close();
    pm.stop().await;
    (res, err)
}

async fn serve_get_blocks(
    chain: Arc<LookupCountingChain>,
    hashes: &[Hash],
) -> (GetBlocksResult, Option<Error>) {
    serve_get_blocks_raw(chain, encode_hash_list(hashes)).await
}

/// `TestHandleGetBlocks_NextMessageAfterOversizedRequestIsServed`.
#[tokio::test]
async fn handle_get_blocks_next_message_after_oversized_request_is_served() {
    let (known, known_hashes) = known_blocks(1);
    let chain = LookupCountingChain::new(known);
    let (app, net) = msg_pipe();
    let pm = ProtocolManager::new(1, 1, Arc::clone(&chain) as Arc<dyn ChainBridge>);
    let p = Arc::new(Peer::new(61, 1, StubP2pPeer::new(1), net));

    let oversized = unknown_hashes(4 * MAX_BLOCKS_REQUEST);
    let follow_up = known_hashes.clone();
    let app_send = Arc::clone(&app);
    let send_task = tokio::spawn(async move {
        send_raw(&*app_send, GET_BLOCKS_MSG, encode_hash_list(&oversized)).await?;
        send_raw(&*app_send, GET_BLOCKS_MSG, encode_hash_list(&follow_up)).await
    });

    let app_recv = Arc::clone(&app);
    let recv_task = tokio::spawn(async move {
        let mut replies = Vec::new();
        for _ in 0..2 {
            let mut msg = app_recv.read_msg().await.expect("read reply");
            assert_eq!(msg.code, BLOCKS_MSG);
            let raw = msg.payload.read_all();
            replies.push(decode_detailed_momentums(&raw).expect("decode reply"));
        }
        replies
    });

    for i in 0..2 {
        pm.handle_msg(&p)
            .await
            .unwrap_or_else(|e| panic!("handle_msg {i}: {e}"));
    }
    send_task.await.unwrap().expect("send requests");
    let replies = recv_task.await.unwrap();
    app.close();
    pm.stop().await;

    assert!(replies[0].is_empty());
    assert_eq!(replies[1].len(), 1);
    assert_eq!(replies[1][0].momentum.hash, known_hashes[0]);
    assert_eq!(chain.lookups(), MAX_BLOCKS_REQUEST + 1);
}

/// `TestMaxBlocksRequest_CoversEveryHonestRequester`.
#[test]
fn max_blocks_request_covers_every_honest_requester() {
    assert_eq!(MAX_BLOCKS_REQUEST, 2 * MAX_BLOCK_FETCH);
}

/// `TestHandleGetBlocks_ServesKnownBlocks`.
#[tokio::test]
async fn handle_get_blocks_serves_known_blocks() {
    let (known, hashes) = known_blocks(3);
    let chain = LookupCountingChain::new(known);
    let (res, err) = serve_get_blocks(Arc::clone(&chain), &hashes).await;
    assert!(err.is_none());
    assert!(res.answered);
    assert_eq!(res.blocks.len(), 3);
    for (i, b) in res.blocks.iter().enumerate() {
        assert_eq!(b.momentum.hash, hashes[i]);
    }
    assert_eq!(chain.lookups(), 3);
}

/// `TestHandleGetBlocks_FullRequestOfUnknownHashesIsAnswered`.
#[tokio::test]
async fn handle_get_blocks_full_request_of_unknown_hashes_is_answered() {
    let chain = LookupCountingChain::new(HashMap::new());
    let (res, err) =
        serve_get_blocks(Arc::clone(&chain), &unknown_hashes(MAX_BLOCKS_REQUEST)).await;
    assert!(err.is_none());
    assert!(res.answered);
    assert!(res.blocks.is_empty());
    assert_eq!(chain.lookups(), MAX_BLOCKS_REQUEST);
}

/// `TestHandleGetBlocks_OversizedRequestIsAnsweredAfterBoundedLookups`.
#[tokio::test]
async fn handle_get_blocks_oversized_request_is_answered_after_bounded_lookups() {
    for count in [MAX_BLOCKS_REQUEST + 1, 8 * MAX_BLOCKS_REQUEST] {
        let chain = LookupCountingChain::new(HashMap::new());
        let (res, err) = serve_get_blocks(Arc::clone(&chain), &unknown_hashes(count)).await;
        assert!(err.is_none(), "{count} hashes: {err:?}");
        assert!(res.answered && res.blocks.is_empty());
        assert_eq!(chain.lookups(), MAX_BLOCKS_REQUEST);
    }
}

/// `TestHandleGetBlocks_MixedRequestPastLimitIsAnsweredWithTheHitsSeen`.
#[tokio::test]
async fn handle_get_blocks_mixed_request_past_limit_is_answered_with_hits_seen() {
    let (known, known_hashes) = known_blocks(16);
    let chain = LookupCountingChain::new(known);
    let unknown = unknown_hashes(MAX_BLOCKS_REQUEST + 1);
    let mut hashes = Vec::with_capacity(MAX_BLOCKS_REQUEST + 1);
    for (i, unk) in unknown.iter().enumerate() {
        if i % 16 == 0 && i / 16 < known_hashes.len() {
            hashes.push(known_hashes[i / 16]);
        } else {
            hashes.push(*unk);
        }
    }
    let (res, err) = serve_get_blocks(Arc::clone(&chain), &hashes).await;
    assert!(err.is_none());
    assert!(res.answered);
    assert_eq!(res.blocks.len(), known_hashes.len());
    assert_eq!(chain.lookups(), MAX_BLOCKS_REQUEST);
}

/// `TestHandleGetBlocks_DuplicateHashesCountTowardLimit`.
#[tokio::test]
async fn handle_get_blocks_duplicate_hashes_count_toward_limit() {
    let chain = LookupCountingChain::new(HashMap::new());
    let h = unknown_hashes(1)[0];
    let hashes = vec![h; MAX_BLOCKS_REQUEST + 1];
    let (res, err) = serve_get_blocks(Arc::clone(&chain), &hashes).await;
    assert!(err.is_none());
    assert!(res.answered && res.blocks.is_empty());
    assert_eq!(chain.lookups(), 1);
}

/// `TestHandleGetBlocks_ReplyStillCappedAtMaxBlockFetch`.
#[tokio::test]
async fn handle_get_blocks_reply_still_capped_at_max_block_fetch() {
    let (known, hashes) = known_blocks(MAX_BLOCKS_REQUEST + 4);
    let chain = LookupCountingChain::new(known);
    let (res, err) = serve_get_blocks(Arc::clone(&chain), &hashes).await;
    assert!(err.is_none());
    assert!(res.answered);
    assert_eq!(res.blocks.len(), MAX_BLOCK_FETCH);
    assert_eq!(chain.lookups(), MAX_BLOCK_FETCH);
}

/// `TestHandleGetBlocks_EmptyRequestIsAnswered`.
#[tokio::test]
async fn handle_get_blocks_empty_request_is_answered() {
    let chain = LookupCountingChain::new(HashMap::new());
    let (res, err) = serve_get_blocks(Arc::clone(&chain), &[]).await;
    assert!(err.is_none());
    assert!(res.answered);
    assert!(res.blocks.is_empty());
    assert_eq!(chain.lookups(), 0);
}

/// A momentum the node has and cannot read fails the request. Skipped like an unknown one, it
/// would look to the peer as if the node had lost it, and cost the peer a miss.
#[tokio::test]
async fn handle_get_blocks_unreadable_momentum_ends_the_peer() {
    let (known, mut hashes) = known_blocks(3);
    let chain = LookupCountingChain::with_unreadable(known, Some(hashes[1]));
    hashes.push(unknown_hashes(1)[0]);
    let (res, err) = serve_get_blocks(Arc::clone(&chain), &hashes).await;
    let err = err.expect("the request must fail");
    assert_eq!(err.disc_reason(), DiscReason::SUBPROTOCOL_ERROR);
    assert!(!res.answered);
    assert_eq!(chain.lookups(), 2, "nothing is looked up after the failure");
}

/// `TestHandleGetBlocks_UnsplitLegacyRequest`.
#[tokio::test]
async fn handle_get_blocks_unsplit_legacy_request() {
    const LEGACY_BATCH: usize = MAX_BLOCKS_REQUEST + 44;

    // enough hits before the bound
    {
        let (known, known_hashes) = known_blocks(MAX_BLOCK_FETCH);
        let chain = LookupCountingChain::new(known);
        let mut hashes = known_hashes;
        hashes.extend(unknown_hashes(LEGACY_BATCH - hashes.len()));
        let (res, err) = serve_get_blocks(Arc::clone(&chain), &hashes).await;
        assert!(err.is_none());
        assert!(res.answered && res.blocks.len() == MAX_BLOCK_FETCH);
        assert_eq!(chain.lookups(), MAX_BLOCK_FETCH);
    }

    // last allowed hit completes the reply
    {
        let (known, known_hashes) = known_blocks(MAX_BLOCK_FETCH);
        let chain = LookupCountingChain::new(known);
        let mut hashes = unknown_hashes(MAX_BLOCKS_REQUEST - MAX_BLOCK_FETCH);
        hashes.extend(known_hashes);
        hashes.extend(unknown_hashes(LEGACY_BATCH - hashes.len()));
        let (res, err) = serve_get_blocks(Arc::clone(&chain), &hashes).await;
        assert!(err.is_none());
        assert!(res.answered && res.blocks.len() == MAX_BLOCK_FETCH);
        assert_eq!(chain.lookups(), MAX_BLOCKS_REQUEST);
    }

    // too few hits before the bound gets the hits seen
    {
        let (known, known_hashes) = known_blocks(MAX_BLOCK_FETCH - 1);
        let chain = LookupCountingChain::new(known);
        let mut hashes = known_hashes;
        hashes.extend(unknown_hashes(LEGACY_BATCH - hashes.len()));
        let (res, err) = serve_get_blocks(Arc::clone(&chain), &hashes).await;
        assert!(err.is_none());
        assert!(res.answered && res.blocks.len() == MAX_BLOCK_FETCH - 1);
        assert_eq!(chain.lookups(), MAX_BLOCKS_REQUEST);
    }
}

/// `TestHandleGetBlocks_MalformedPayloadIsRejected`. The request is decoded before anything
/// is looked up (go-zenon-v1 `DecodeHashListMsg`).
#[tokio::test]
async fn handle_get_blocks_malformed_payload_is_rejected() {
    let valid = unknown_hashes(1)[0];

    let mut not_a_list = Vec::new();
    encode_bytes(b"not-a-list", &mut not_a_list);

    let encode_raw_list = |items: &[Vec<u8>]| -> Vec<u8> {
        let payload_len: usize = items.iter().map(|b| b.len()).sum();
        let mut out = Vec::new();
        encode_list_header(payload_len, &mut out);
        for item in items {
            out.extend_from_slice(item);
        }
        out
    };

    let mut enc_valid = Vec::new();
    encode_bytes(valid.as_bytes(), &mut enc_valid);

    let mut enc_short = Vec::new();
    encode_bytes(&valid.as_bytes()[..31], &mut enc_short);

    let mut long_bytes = valid.as_bytes().to_vec();
    long_bytes.push(0);
    let mut enc_long = Vec::new();
    encode_bytes(&long_bytes, &mut enc_long);

    let enc_nested = encode_raw_list(&[enc_valid.clone()]);

    let cases: [(&str, Vec<u8>); 4] = [
        ("not a list", not_a_list),
        (
            "short hash",
            encode_raw_list(&[enc_valid.clone(), enc_short]),
        ),
        ("long hash", encode_raw_list(&[enc_valid.clone(), enc_long])),
        ("nested list", encode_raw_list(&[enc_valid, enc_nested])),
    ];

    for (name, payload) in cases {
        let chain = LookupCountingChain::new(HashMap::new());
        let (res, err) = serve_get_blocks_raw(Arc::clone(&chain), payload).await;
        let err = err.unwrap_or_else(|| panic!("{name}: handle_msg accepted payload"));
        assert!(
            err.to_string().contains(ErrCode::Decode.as_str()),
            "{name}: error {err} does not report {}",
            ErrCode::Decode.as_str()
        );
        assert!(!res.answered, "{name}: rejected request was answered");
        assert_eq!(chain.lookups(), 0, "{name}: lookup count");
    }
}

/// `TestRequestBlocks_SplitsBatchesLargerThanMaxBlockFetch`.
#[tokio::test]
async fn request_blocks_splits_batches_larger_than_max_block_fetch() {
    for count in [
        0,
        1,
        MAX_BLOCK_FETCH,
        MAX_BLOCK_FETCH + 1,
        2 * MAX_BLOCK_FETCH,
        2 * MAX_BLOCK_FETCH + 5,
    ] {
        let (app, net) = msg_pipe();
        let p = Peer::new(61, 1, StubP2pPeer::new(1), net);
        let hashes = unknown_hashes(count);

        let app_reader = Arc::clone(&app);
        let reader_task = tokio::spawn(async move {
            let mut frames: Vec<Vec<Hash>> = Vec::new();
            while let Ok(mut msg) = app_reader.read_msg().await {
                assert_eq!(msg.code, GET_BLOCKS_MSG);
                let raw = msg.payload.read_all();
                let req = decode_hash_list(&raw, usize::MAX).expect("decode");
                frames.push(req);
            }
            frames
        });

        p.request_blocks(&hashes).await.expect("request_blocks");
        app.close();

        let frames = reader_task.await.unwrap();
        let want_frames = if count == 0 {
            1
        } else {
            count.div_ceil(MAX_BLOCK_FETCH)
        };
        assert_eq!(frames.len(), want_frames, "{count} hashes: frame count");

        let mut sent = Vec::new();
        for (i, req) in frames.iter().enumerate() {
            assert!(req.len() <= MAX_BLOCK_FETCH);
            if i + 1 < frames.len() {
                assert_eq!(req.len(), MAX_BLOCK_FETCH);
            }
            sent.extend_from_slice(req);
        }
        assert_eq!(sent, hashes);
    }
}

struct FailAfterWriter {
    succeed: usize,
    attempts: AtomicUsize,
}

impl MsgReader for FailAfterWriter {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
        Box::pin(async { Err(P2pError::other("unused")) })
    }
}

impl MsgWriter for FailAfterWriter {
    fn write_msg(&self, _msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
        let n = self.attempts.fetch_add(1, Ordering::SeqCst) + 1;
        let ok = n <= self.succeed;
        Box::pin(async move {
            if ok {
                Ok(())
            } else {
                Err(P2pError::other("connection reset"))
            }
        })
    }
}

impl MsgReadWriter for FailAfterWriter {}

/// `TestRequestBlocks_StopsAtFirstFailedChunk`.
#[tokio::test]
async fn request_blocks_stops_at_first_failed_chunk() {
    let rw = Arc::new(FailAfterWriter {
        succeed: 1,
        attempts: AtomicUsize::new(0),
    });
    let p = Peer::new(
        61,
        1,
        StubP2pPeer::new(1),
        Arc::clone(&rw) as Arc<dyn MsgReadWriter>,
    );
    let err = p
        .request_blocks(&unknown_hashes(3 * MAX_BLOCK_FETCH + 1))
        .await
        .expect_err("expected failure");
    assert!(err.to_string().contains("connection reset"));
    assert_eq!(rw.attempts.load(Ordering::SeqCst), 2);
}

// --- handler_blockhashes_dos_test.go -----------------------------------------

struct BoundRecordingChain {
    height: u64,
    hash_fetch_calls: AtomicUsize,
    max_fetch_amount: AtomicU64,
    last_fetch_amount: AtomicU64,
}

impl BoundRecordingChain {
    fn new(height: u64) -> Arc<Self> {
        Arc::new(Self {
            height,
            hash_fetch_calls: AtomicUsize::new(0),
            max_fetch_amount: AtomicU64::new(0),
            last_fetch_amount: AtomicU64::new(0),
        })
    }
}

fn momentum_at(height: u64) -> Momentum {
    let mut m = Momentum {
        height,
        ..Default::default()
    };
    m.hash = m.compute_hash();
    m
}

impl TxPool for BoundRecordingChain {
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

impl ChainManager for BoundRecordingChain {
    fn has_block(&self, _hash: Hash) -> bool {
        false
    }
    fn get_block_hashes_from_hash(&self, _hash: Hash, amount: u64) -> Result<Vec<Hash>, Error> {
        self.hash_fetch_calls.fetch_add(1, Ordering::SeqCst);
        self.last_fetch_amount.store(amount, Ordering::SeqCst);
        self.max_fetch_amount.fetch_max(amount, Ordering::SeqCst);
        let n = amount.min(2 * MAX_HASH_FETCH as u64) as usize;
        Ok(vec![Hash::ZERO; n])
    }
    fn get_block(&self, _hash: Hash) -> Result<Option<Arc<DetailedMomentum>>, Error> {
        Ok(None)
    }
    fn get_block_by_number(&self, num: u64) -> Result<Option<Momentum>, Error> {
        if num == 0 || num > self.height {
            return Ok(None);
        }
        Ok(Some(momentum_at(num)))
    }
    fn current_block(&self) -> Result<Momentum, Error> {
        Ok(momentum_at(self.height))
    }
    fn status(&self) -> Result<(u64, Hash, Hash), Error> {
        let head = self.current_block()?;
        Ok((head.height, head.hash, Hash::ZERO))
    }
    fn insert_chain(&self, _chain: &[Arc<DetailedMomentum>]) -> InsertChainResult {
        (0, None)
    }
    fn insert_chain_moved(&self, _chain: &[Arc<DetailedMomentum>]) -> (usize, bool, Option<Error>) {
        (0, false, None)
    }
}

async fn serve_block_hashes_from_number(
    chain: Arc<BoundRecordingChain>,
    number: u64,
    amount: u64,
) -> (Vec<Hash>, bool, Option<Error>) {
    let (app, net) = msg_pipe();
    let pm = ProtocolManager::new(1, 1, chain as Arc<dyn ChainBridge>);
    let p = Arc::new(Peer::new(61, 1, StubP2pPeer::new(1), net));

    let app_send = Arc::clone(&app);
    let req = GetBlockHashesFromNumberData { number, amount }.rlp_encode_to_vec();
    let send_task =
        tokio::spawn(
            async move { send_raw(&*app_send, GET_BLOCK_HASHES_FROM_NUMBER_MSG, req).await },
        );

    let app_recv = Arc::clone(&app);
    let recv_task = tokio::spawn(async move {
        let Ok(mut msg) = app_recv.read_msg().await else {
            return (Vec::new(), false);
        };
        assert_eq!(msg.code, BLOCK_HASHES_MSG);
        let hashes = decode_hash_list(&msg.read_all(), usize::MAX).expect("decode reply");
        (hashes, true)
    });

    let err = pm.handle_msg(&p).await.err();
    send_task.await.unwrap().expect("send");
    if err.is_some() {
        app.close();
    }
    let (hashes, answered) = recv_task.await.unwrap();
    app.close();
    pm.stop().await;
    (hashes, answered, err)
}

/// `TestGetBlockHashesFromNumber_BoundsRecomputedAmount`.
#[tokio::test]
async fn get_block_hashes_from_number_bounds_recomputed_amount() {
    const FRONTIER: u64 = 5_000_000;
    let cases = [
        ("zero-zero", 0u64, 0u64, 0usize, 0u64, true),
        ("one-zero", 1, 0, 0, 0, true),
        ("zero-one", 0, 1, 1, MAX_HASH_FETCH as u64, false),
        ("number-past-frontier", FRONTIER + 5, 10, 0, 0, true),
        ("addition-wrap", u64::MAX - 2, 5, 0, 0, true),
    ];
    for (name, number, amount, want_calls, want_max, want_empty) in cases {
        let chain = BoundRecordingChain::new(FRONTIER);
        let (hashes, answered, err) =
            serve_block_hashes_from_number(Arc::clone(&chain), number, amount).await;
        assert!(err.is_none(), "{name}: {err:?}");
        assert!(answered, "{name}: no reply");
        if want_empty {
            assert!(hashes.is_empty(), "{name}: expected empty reply");
        }
        assert_eq!(
            chain.hash_fetch_calls.load(Ordering::SeqCst),
            want_calls,
            "{name}"
        );
        assert_eq!(
            chain.max_fetch_amount.load(Ordering::SeqCst),
            want_max,
            "{name}"
        );
        assert!(chain.max_fetch_amount.load(Ordering::SeqCst) <= MAX_HASH_FETCH as u64);
    }
}

/// `TestGetBlockHashesFromNumber_ClampsToFrontier`.
#[tokio::test]
async fn get_block_hashes_from_number_clamps_to_frontier() {
    const FRONTIER: u64 = 10;
    let chain = BoundRecordingChain::new(FRONTIER);
    let (hashes, answered, err) =
        serve_block_hashes_from_number(Arc::clone(&chain), 0, MAX_HASH_FETCH as u64).await;
    assert!(err.is_none() && answered);
    assert_eq!(chain.last_fetch_amount.load(Ordering::SeqCst), FRONTIER + 1);
    assert_eq!(hashes.len(), (FRONTIER + 1) as usize);
}

/// `TestGetBlockHashesFromNumber_ClampsToFrontierFromPositiveStart`.
#[tokio::test]
async fn get_block_hashes_from_number_clamps_to_frontier_from_positive_start() {
    const FRONTIER: u64 = 10;
    const START: u64 = 8;
    let chain = BoundRecordingChain::new(FRONTIER);
    let (hashes, answered, err) =
        serve_block_hashes_from_number(Arc::clone(&chain), START, MAX_HASH_FETCH as u64).await;
    assert!(err.is_none() && answered);
    let want = FRONTIER - START + 1;
    assert_eq!(chain.last_fetch_amount.load(Ordering::SeqCst), want);
    assert_eq!(hashes.len(), want as usize);
}

/// `TestGetBlockHashesFromNumber_InRangeServesRequested`.
#[tokio::test]
async fn get_block_hashes_from_number_in_range_serves_requested() {
    let chain = BoundRecordingChain::new(100);
    let (hashes, answered, err) = serve_block_hashes_from_number(Arc::clone(&chain), 5, 3).await;
    assert!(err.is_none() && answered);
    assert_eq!(chain.last_fetch_amount.load(Ordering::SeqCst), 3);
    assert_eq!(hashes.len(), 3);
}
