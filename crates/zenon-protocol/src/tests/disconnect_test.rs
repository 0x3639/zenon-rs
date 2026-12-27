//! What ends a peer's session and the reason it is told (go-zenon-v1
//! `internal/protocol/manager.go` `HandlePeer` / `handleMessage`).

use std::net::IpAddr;
use std::sync::Arc;

use tokio::time::{sleep, timeout, Duration, Instant};
use zenon_common::types::{Hash, HashHeight, ZERO_HASH};
use zenon_nom::{
    encode_account_blocks, encode_detailed_momentum, encode_detailed_momentums, AccountBlock,
    DetailedMomentum, Momentum,
};
use zenon_p2p::{
    disc_reason_for_error, msg_pipe, BoxFuture, DiscReason, Msg, MsgPipeRw, MsgReadWriter,
    MsgReader, MsgWriter, P2pError,
};
use zenon_vm::verifier::VerifierError;

use crate::clock::SteppedClock;
use crate::downloader::MAX_HASH_FETCH;
use crate::error::ProtocolError;
use crate::handler::ProtocolManager;
use crate::interfaces::{ChainBridge, ChainManager};
use crate::protocol::{
    encode_hash_list, GetBlockHashesData, GetBlockHashesFromNumberData, StatusData, BLOCKS_MSG,
    BLOCK_HASHES_MSG, GET_BLOCKS_MSG, GET_BLOCK_HASHES_FROM_NUMBER_MSG, GET_BLOCK_HASHES_MSG,
    NEW_BLOCK_HASHES_MSG, NEW_BLOCK_MSG, STATUS_MSG, TX_MSG,
};
use crate::quarantine::PEER_QUARANTINE_MAX_PER_SUBNET;
use crate::request_budget::{REQUEST_LOOKUP_BURST, REQUEST_LOOKUP_MAX_DEBT, REQUEST_MISS_COST};
use crate::tests::announce_test::{linked_chain, MemChain};
use crate::tests::{StubChainBridge, StubP2pPeer};

fn status() -> StatusData {
    StatusData {
        protocol_version: 61,
        network_id: 1,
        td: 0,
        current_block: ZERO_HASH,
        genesis_block: ZERO_HASH,
    }
}

/// Ends with the reason the peer is told.
type Session = tokio::task::JoinHandle<DiscReason>;

/// Runs the subprotocol for node 1. As in the p2p layers, the first of a requested
/// disconnect and the end of the subprotocol decides the reason, and the connection is
/// closed then.
fn run(pm: &ProtocolManager) -> (Arc<MsgPipeRw>, Session) {
    let (app, net) = msg_pipe();
    let run = Arc::clone(&pm.sub_protocols[0].run);
    let (peer, mut requested) = StubP2pPeer::with_disconnect(1, None);
    let session = tokio::spawn(async move {
        let result = run(peer, Arc::clone(&net) as _).await;
        net.close();
        requested.try_recv().unwrap_or_else(|_| {
            disc_reason_for_error(&result.expect_err("session ended without an error"))
        })
    });
    (app, session)
}

/// Connects `peer`, and returns once it is admitted.
async fn connect(
    pm: &Arc<ProtocolManager>,
    peer: Arc<StubP2pPeer>,
) -> (
    Arc<MsgPipeRw>,
    tokio::task::JoinHandle<Result<(), P2pError>>,
) {
    let (app, net) = msg_pipe();
    let id = peer.id.to_string();
    let session = tokio::spawn((pm.sub_protocols[0].run)(peer, net));
    app.read_msg().await.expect("status").read_all();
    let theirs = Msg::from_bytes(STATUS_MSG, status().rlp_encode());
    app.write_msg(theirs).await.expect("send status");
    timeout(Duration::from_secs(5), async {
        while pm.peers.peer(&id).is_none() {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("not admitted");
    (app, session)
}

/// Runs the subprotocol against a remote that sends `first` as its first message.
async fn start(first: Msg) -> (Arc<ProtocolManager>, Arc<MsgPipeRw>, Session) {
    start_on(Arc::new(StubChainBridge), first).await
}

async fn start_on(
    chain: Arc<dyn ChainBridge>,
    first: Msg,
) -> (Arc<ProtocolManager>, Arc<MsgPipeRw>, Session) {
    let pm = ProtocolManager::new(1, 1, chain);
    let (app, session) = run(&pm);
    let mut ours = app.read_msg().await.expect("status");
    assert_eq!(ours.code, STATUS_MSG);
    ours.read_all();
    let _ = app.write_msg(first).await;
    (pm, app, session)
}

async fn reason_of(session: Session) -> DiscReason {
    timeout(Duration::from_secs(5), session)
        .await
        .expect("the session went on")
        .unwrap()
}

/// The reason the session ends with after the messages, or `None` if it goes on.
async fn after(msgs: Vec<Msg>) -> Option<DiscReason> {
    let (pm, app, session) = start(Msg::from_bytes(STATUS_MSG, status().rlp_encode())).await;
    let reader = tokio::spawn({
        let app = Arc::clone(&app);
        async move {
            while let Ok(mut msg) = app.read_msg().await {
                msg.read_all();
            }
        }
    });
    for msg in msgs {
        let _ = app.write_msg(msg).await;
    }
    // An empty transaction list, taken only if the session went on.
    let goes_on = app.write_msg(Msg::from_bytes(TX_MSG, vec![0xc0])).await;
    let reason = if goes_on.is_ok() {
        app.close();
        let _ = timeout(Duration::from_secs(5), session).await;
        None
    } else {
        Some(reason_of(session).await)
    };
    app.close();
    let _ = reader.await;
    pm.stop().await;
    reason
}

fn momentum() -> DetailedMomentum {
    let mut m = Momentum {
        height: 5,
        ..Default::default()
    };
    m.hash = m.compute_hash();
    DetailedMomentum::new(m, Vec::new())
}

/// One well-formed message per code a peer may send after the handshake.
fn well_formed() -> Vec<(u64, Vec<u8>)> {
    let mut block = AccountBlock {
        height: 1,
        ..Default::default()
    };
    block.hash = block.compute_hash();
    let hashes = encode_hash_list(&[Hash::new(b"a"), Hash::new(b"b")]);
    let by_hash = GetBlockHashesData {
        hash: Hash::new(b"a"),
        amount: 1,
    };
    let by_number = GetBlockHashesFromNumberData {
        number: 1,
        amount: 1,
    };
    vec![
        (NEW_BLOCK_HASHES_MSG, hashes.clone()),
        (TX_MSG, encode_account_blocks(&[block]).unwrap()),
        (GET_BLOCK_HASHES_MSG, by_hash.rlp_encode()),
        (BLOCK_HASHES_MSG, hashes.clone()),
        (GET_BLOCKS_MSG, hashes),
        (
            BLOCKS_MSG,
            encode_detailed_momentums(&[momentum()]).unwrap(),
        ),
        (
            NEW_BLOCK_MSG,
            encode_detailed_momentum(&momentum()).unwrap(),
        ),
        (GET_BLOCK_HASHES_FROM_NUMBER_MSG, by_number.rlp_encode()),
    ]
}

#[tokio::test]
async fn malformed_messages_are_a_breach_of_protocol() {
    for (code, good) in well_formed() {
        assert_eq!(
            after(vec![Msg::from_bytes(code, good.clone())]).await,
            None,
            "well-formed message {code}"
        );

        let mut trailing = good.clone();
        trailing.push(0x00);
        let mut cut = good.clone();
        cut.pop();
        for (what, raw) in [
            ("trailing byte", trailing),
            ("cut short", cut),
            ("empty", Vec::new()),
            ("a string", vec![0x81, 0xff]),
            ("a list with a short string", vec![0xc2, 0x81, 0xff]),
        ] {
            assert_eq!(
                after(vec![Msg::from_bytes(code, raw)]).await,
                Some(DiscReason::PROTOCOL_ERROR),
                "message {code}: {what}"
            );
        }
    }
}

#[tokio::test]
async fn unexpected_codes_are_a_breach_of_protocol() {
    for code in [STATUS_MSG, 9, 15] {
        let raw = status().rlp_encode();
        assert_eq!(
            after(vec![Msg::from_bytes(code, raw)]).await,
            Some(DiscReason::PROTOCOL_ERROR),
            "code {code}"
        );
    }
}

/// Hash lists are decoded up to the number of hashes used; what follows inside the
/// list is not looked at.
#[tokio::test]
async fn hash_lists_are_decoded_up_to_the_limit() {
    for (code, limit) in [
        (NEW_BLOCK_HASHES_MSG, MAX_HASH_FETCH),
        (BLOCK_HASHES_MSG, MAX_HASH_FETCH),
        (GET_BLOCKS_MSG, 256),
    ] {
        let list = |hashes: usize| {
            let mut body: Vec<u8> = Vec::new();
            for i in 0..hashes as u32 {
                body.push(0xa0);
                body.extend_from_slice(&Hash::new(&i.to_be_bytes()).0);
            }
            body.push(0xc0); // not a hash
            let mut raw = Vec::new();
            zenon_common::rlp::encode_list_header(body.len(), &mut raw);
            raw.extend_from_slice(&body);
            Msg::from_bytes(code, raw)
        };
        assert_eq!(after(vec![list(limit)]).await, None, "message {code}");
        assert_eq!(
            after(vec![list(limit - 1)]).await,
            Some(DiscReason::PROTOCOL_ERROR),
            "message {code}"
        );
    }
}

#[tokio::test]
async fn handshake_mismatches_have_their_reason() {
    let chain = MemChain::new(&linked_chain(1));
    let genesis = ChainManager::status(&*chain).unwrap().2;
    let status = || StatusData {
        genesis_block: genesis,
        ..status()
    };
    let reply = |s: StatusData| Msg::from_bytes(STATUS_MSG, s.rlp_encode());
    let mut trailing = status().rlp_encode();
    trailing.push(0x00);
    for (what, first, want) in [
        (
            "version",
            reply(StatusData {
                protocol_version: 60,
                ..status()
            }),
            DiscReason::INCOMPATIBLE_VERSION,
        ),
        // The version is judged first.
        (
            "version and genesis",
            reply(StatusData {
                protocol_version: 60,
                genesis_block: Hash::new(b"other"),
                ..status()
            }),
            DiscReason::INCOMPATIBLE_VERSION,
        ),
        (
            "network",
            reply(StatusData {
                network_id: 2,
                ..status()
            }),
            DiscReason::PROTOCOL_ERROR,
        ),
        (
            "genesis",
            reply(StatusData {
                genesis_block: Hash::new(b"other"),
                ..status()
            }),
            DiscReason::PROTOCOL_ERROR,
        ),
        (
            "no status",
            Msg::from_bytes(TX_MSG, vec![0xc0]),
            DiscReason::PROTOCOL_ERROR,
        ),
        (
            "undecodable",
            Msg::from_bytes(STATUS_MSG, vec![0xc0]),
            DiscReason::PROTOCOL_ERROR,
        ),
        (
            "trailing byte",
            Msg::from_bytes(STATUS_MSG, trailing),
            DiscReason::PROTOCOL_ERROR,
        ),
    ] {
        let (pm, app, session) = start_on(chain.clone(), first).await;
        assert_eq!(reason_of(session).await, want, "{what}");
        app.close();
        pm.stop().await;
    }
}

/// Sending our status and receiving the peer's share one deadline (go-zenon-v1 `exchangeStatus`).
#[tokio::test(start_paused = true)]
async fn handshake_ends_after_five_seconds() {
    let theirs = || Msg::from_bytes(STATUS_MSG, status().rlp_encode());
    for what in ["reads", "writes", "is slow", "is in time"] {
        let pm = ProtocolManager::new(1, 1, Arc::new(StubChainBridge));
        let start = Instant::now();
        let (app, session) = run(&pm);
        let remote = tokio::spawn({
            let app = Arc::clone(&app);
            async move {
                match what {
                    "reads" => {
                        app.read_msg().await.unwrap().read_all();
                    }
                    "writes" => app.write_msg(theirs()).await.unwrap(),
                    _ => {
                        sleep(Duration::from_secs(3)).await;
                        app.read_msg().await.unwrap().read_all();
                        let rest = if what == "is slow" { 2500 } else { 1500 };
                        sleep(Duration::from_millis(rest)).await;
                        let _ = app.write_msg(theirs()).await;
                    }
                }
            }
        });
        if what == "is in time" {
            sleep(Duration::from_secs(60)).await;
            assert!(!session.is_finished(), "a peer that {what} was dropped");
        } else {
            let reason = timeout(Duration::from_secs(60), session).await;
            let reason = reason.unwrap_or_else(|_| panic!("a peer that only {what} was kept"));
            assert_eq!(reason.unwrap(), DiscReason::READ_TIMEOUT, "{what}");
            assert_eq!(start.elapsed(), Duration::from_secs(5), "{what}");
        }
        app.close();
        remote.await.unwrap();
        pm.stop().await;
    }
}

/// The peer gets our status before it is refused for its own.
#[tokio::test]
async fn refused_status_is_answered_first() {
    let pm = ProtocolManager::new(1, 1, Arc::new(StubChainBridge));
    let (app, session) = run(&pm);
    let refused = StatusData {
        network_id: 2,
        ..status()
    };
    let theirs = Msg::from_bytes(STATUS_MSG, refused.rlp_encode());
    app.write_msg(theirs).await.unwrap();
    sleep(Duration::from_millis(20)).await;
    let mut ours = app.read_msg().await.expect("our status");
    assert_eq!(ours.code, STATUS_MSG);
    ours.read_all();
    assert_eq!(reason_of(session).await, DiscReason::PROTOCOL_ERROR);
    pm.stop().await;
}

/// A connection that fails in the handshake: the write, or the read, with an error of its own.
struct BrokenRw {
    write: Option<fn() -> P2pError>,
    read: Option<fn() -> P2pError>,
}

impl MsgReader for BrokenRw {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
        Box::pin(async {
            match &self.read {
                Some(err) => Err(err()),
                None => std::future::pending().await,
            }
        })
    }
}

impl MsgWriter for BrokenRw {
    fn write_msg(&self, _msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async {
            match &self.write {
                Some(err) => Err(err()),
                None => std::future::pending().await,
            }
        })
    }
}

impl MsgReadWriter for BrokenRw {}

#[tokio::test]
async fn broken_handshakes_have_their_reason() {
    let broken: fn() -> P2pError = || P2pError::other("broken");
    let left: fn() -> P2pError = || P2pError::Disc(DiscReason::TOO_MANY_PEERS);
    let cases = [
        ("write", Some(broken), None, DiscReason::NETWORK_ERROR),
        ("write, gone", Some(left), None, DiscReason::NETWORK_ERROR),
        ("read", None, Some(broken), DiscReason::PROTOCOL_ERROR),
        ("read, gone", None, Some(left), DiscReason::TOO_MANY_PEERS),
    ];
    for (what, write, read, want) in cases {
        let pm = ProtocolManager::new(1, 1, Arc::new(StubChainBridge));
        let run = &pm.sub_protocols[0].run;
        let session = run(StubP2pPeer::new(1), Arc::new(BrokenRw { write, read }));
        let err = timeout(Duration::from_secs(2), session)
            .await
            .unwrap_or_else(|_| panic!("{what}: the handshake went on"))
            .expect_err("handshake");
        assert_eq!(disc_reason_for_error(&err), want, "{what}");
        pm.stop().await;
    }
}

#[tokio::test]
async fn refused_peers_are_told_why() {
    let first = || Msg::from_bytes(STATUS_MSG, status().rlp_encode());
    let (pm, app, session) = start(first()).await;
    pm.start();
    let id = zenon_p2p::Peer::id(&*StubP2pPeer::new(1)).to_string();
    timeout(Duration::from_secs(5), async {
        while pm.peers.peer(&id).is_none() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("not admitted");

    // The same node again.
    let (again, second) = run(&pm);
    let mut ours = again.read_msg().await.unwrap();
    ours.read_all();
    let _ = again.write_msg(first()).await;
    assert_eq!(reason_of(second).await, DiscReason::ALREADY_CONNECTED);

    app.close();
    let _ = session.await;
    pm.quarantine.add(&id);
    let (_refused, third) = run(&pm);
    assert_eq!(reason_of(third).await, DiscReason::USELESS_PEER);
    pm.stop().await;
}

/// Port of go-zenon-v1 `TestProtocolManagerPersistentRequestBudgetAndQuarantineOnReconnect` up to
/// the exceeded budget, which the next test covers.
#[tokio::test]
async fn reconnecting_does_not_refill_the_request_budget() {
    // The clock stands still, so nothing is refilled.
    let now = SteppedClock::new().now_fn();
    let pm = ProtocolManager::new_with_clock(1, 1, Arc::new(StubChainBridge), now);
    pm.start();
    let left = |id: u8| {
        let peer = pm.peers.peer(&StubP2pPeer::new(id).id.to_string());
        peer.expect("connected").request_budget().lookup_tokens()
    };
    let unknown: Vec<Hash> = (0..256u32).map(|i| Hash::new(&i.to_be_bytes())).collect();
    let cost = 1 + 256 * REQUEST_MISS_COST;

    let (app, session) = connect(&pm, StubP2pPeer::new(1)).await;
    for _ in 0..10 {
        let request = Msg::from_bytes(GET_BLOCKS_MSG, encode_hash_list(&unknown));
        app.write_msg(request).await.unwrap();
        app.read_msg().await.expect("reply").read_all();
    }
    app.close();
    session.await.unwrap().expect_err("closed");

    let (again, session) = connect(&pm, StubP2pPeer::new(1)).await;
    assert_eq!(left(1), (REQUEST_LOOKUP_BURST - 10 * cost) as i64);
    let (other, other_session) = connect(&pm, StubP2pPeer::new(2)).await;
    assert_eq!(left(2), REQUEST_LOOKUP_BURST as i64);
    for (app, session) in [(again, session), (other, other_session)] {
        app.close();
        let _ = session.await;
    }
    pm.stop().await;
}

/// The rest of it, with the default limits. A request that takes a peer past the largest debt it
/// left behind ends the session, and the node stays out.
#[tokio::test]
async fn a_peer_past_its_request_budget_is_quarantined() {
    let unknown: Vec<Hash> = (0..256u32).map(|i| Hash::new(&i.to_be_bytes())).collect();
    let hashes = GetBlockHashesData {
        hash: ZERO_HASH,
        amount: 512,
    };
    let from_number = GetBlockHashesFromNumberData {
        number: 1,
        amount: 512,
    };
    for (code, request, cost) in [
        (GET_BLOCKS_MSG, encode_hash_list(&unknown), 1 + 256),
        (GET_BLOCK_HASHES_MSG, hashes.rlp_encode_to_vec(), 1 + 512),
        (
            GET_BLOCK_HASHES_FROM_NUMBER_MSG,
            from_number.rlp_encode_to_vec(),
            1 + 512,
        ),
    ] {
        let now = SteppedClock::new().now_fn();
        let pm = ProtocolManager::new_with_clock(1, 1, Arc::new(StubChainBridge), now);
        pm.start();
        let id = StubP2pPeer::new(1).id.to_string();
        let (app, session) = connect(&pm, StubP2pPeer::new(1)).await;
        let budget = pm.peers.peer(&id).expect("connected").request_budget();
        // One unit short of what the request may still borrow.
        let floor = REQUEST_LOOKUP_BURST + REQUEST_LOOKUP_MAX_DEBT;
        budget.charge(floor + 1 - cost, 0).unwrap();
        app.close();
        let _ = session.await;

        let (app, session) = connect(&pm, StubP2pPeer::new(1)).await;
        app.write_msg(Msg::from_bytes(code, request)).await.unwrap();
        let err = timeout(Duration::from_secs(2), session)
            .await
            .expect("the session went on")
            .unwrap()
            .expect_err("past the budget");
        assert_eq!(disc_reason_for_error(&err), DiscReason::USELESS_PEER);
        assert!(pm.quarantined(&id));
        assert_eq!(budget.lookup_tokens(), -(REQUEST_LOOKUP_MAX_DEBT as i64));

        let (_refused, session) = run(&pm);
        assert_eq!(reason_of(session).await, DiscReason::USELESS_PEER);
        pm.stop().await;
    }
}

/// A peer that leaves while its request waits for the refill does not pay for it: nothing was read
/// for it. Otherwise one with a bad line ran up a debt that no wait covers.
#[tokio::test]
async fn an_abandoned_request_costs_nothing() {
    // The clock stands still, so nothing is refilled.
    let now = SteppedClock::new().now_fn();
    let pm = ProtocolManager::new_with_clock(1, 1, Arc::new(StubChainBridge), now);
    pm.start();
    let id = StubP2pPeer::new(1).id.to_string();
    let left = || {
        let peer = pm.peers.peer(&id).expect("connected");
        peer.request_budget().lookup_tokens()
    };
    let request = || {
        let request = GetBlockHashesData {
            hash: ZERO_HASH,
            amount: 511,
        };
        Msg::from_bytes(GET_BLOCK_HASHES_MSG, request.rlp_encode_to_vec())
    };

    let (app, session) = connect(&pm, StubP2pPeer::new(1)).await;
    for _ in 0..REQUEST_LOOKUP_BURST / 512 {
        app.write_msg(request()).await.unwrap();
        app.read_msg().await.expect("reply").read_all();
    }
    assert_eq!(left(), 0);
    app.close();
    let _ = session.await;

    for _ in 0..100 {
        let (app, session) = connect(&pm, StubP2pPeer::new(1)).await;
        app.write_msg(request()).await.unwrap();
        app.close();
        let _ = session.await;
    }
    let (_app, _session) = connect(&pm, StubP2pPeer::new(1)).await;
    assert_eq!(left(), 0);
    assert!(!pm.quarantined(&id));
    pm.stop().await;
}

/// A verdict puts a peer into the bucket of the subnet it connected from, also when it has left
/// since.
#[tokio::test]
async fn quarantine_knows_where_a_peer_came_from() {
    let verdict = ProtocolError::side_chain_rejected(
        HashHeight::default(),
        VerifierError::MSignatureInvalid.into(),
    );
    for gone in [false, true] {
        let pm = ProtocolManager::new(1, 1, Arc::new(StubChainBridge));
        pm.start();
        let peer = StubP2pPeer::at(1, "203.0.113.7:40001");
        let id = peer.id.to_string();
        let (app, session) = connect(&pm, peer).await;
        if gone {
            app.close();
            let _ = session.await;
            assert!(pm.peers.peer(&id).is_none());
        }
        pm.reject_peer(&id, &verdict);
        assert!(pm.quarantined(&id));
        for i in 0..PEER_QUARANTINE_MAX_PER_SUBNET {
            assert!(pm.quarantined(&id), "gone: {gone}, {i} others");
            let ip = Some(IpAddr::from([203, 0, 1, i as u8]));
            pm.quarantine.add_from(&i.to_string(), ip);
        }
        assert!(
            !pm.quarantined(&id),
            "gone: {gone}: not in the bucket of its subnet"
        );
        app.close();
        pm.stop().await;
    }
}
