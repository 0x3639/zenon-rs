//! Simultaneous dials: two nodes open a `/znn/eth/1` stream to each other within one round trip,
//! and exactly one of the two must survive, the same on both sides. Ports go-zenon-v1's
//! `internal/p2p/libp2p/simultaneous_dial_test.go`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::super::super::peer::LIBP2P_BASE_PROTOCOL_LENGTH;
use super::*;
use crate::message::send_empty_list;
use crate::modern::dialer::dial_first;
use crate::modern::multistream::{dialer_select, listener_select};
use crate::modern::protocol_book::KnownProtocols;
use crate::modern::protocols::{
    serve_identify, IdentifyInfo, IDENTIFY_PROTOCOL_ID, IDENTIFY_PUSH_PROTOCOL_ID,
    TIE_BREAK_PROTOCOL_ID,
};
use crate::modern::yamux::{YamuxRole, YamuxSession, YamuxStream};

/// Two keys, lower node id first. Their libp2p peer ids sort the other way round, so a rule that
/// compares those fails here. The node with the lower id keeps the stream it opened.
fn low_high() -> (SigningKey, SigningKey) {
    let key = |scalar: u8| {
        let mut raw = [0u8; 32];
        raw[31] = scalar;
        SigningKey::from_slice(&raw).unwrap()
    };
    let (low, high) = (key(11), key(2));
    let id = |k: &SigningKey| pubkey_to_node_id(k.verifying_key());
    assert!(id(&low) < id(&high));
    assert!(peer_id_from_ecdsa(&low).as_bytes() > peer_id_from_ecdsa(&high).as_bytes());
    (low, high)
}

type Received = mpsc::UnboundedReceiver<u64>;

/// `eth/61` that reports the code of every message it gets.
fn reporting_eth() -> (Protocol, Received) {
    let (tx, rx) = mpsc::unbounded_channel();
    let run = move |rw: Arc<dyn crate::message::MsgReadWriter>| {
        let tx = tx.clone();
        async move {
            loop {
                let msg = rw.read_msg().await?;
                let _ = tx.send(msg.code);
            }
        }
    };
    let protocol = Protocol {
        run: Arc::new(move |_peer, rw| Box::pin(run(rw))),
        ..idle_eth()
    };
    (protocol, rx)
}

async fn node(key: &SigningKey) -> (Arc<ModernBackend>, Received) {
    let (protocol, received) = reporting_eth();
    let cfg = ModernBackendConfig {
        private_key: Some(key.clone()),
        protocols: vec![protocol],
        ..quiet(8)
    };
    (start_node(cfg).await, received)
}

/// Sends subprotocol message `code` on `rw`.
async fn say(rw: &StreamRw, code: u64) {
    send_empty_list(rw, LIBP2P_BASE_PROTOCOL_LENGTH + code)
        .await
        .unwrap();
}

async fn heard(received: &mut Received) -> u64 {
    tokio::time::timeout(Duration::from_secs(2), received.recv())
        .await
        .expect("the message did not arrive promptly")
        .unwrap()
}

fn start_dial(srv: &Arc<ModernBackend>, raw: &RawHost) -> JoinHandle<Result<(), P2pError>> {
    let (srv, info) = (Arc::clone(srv), raw.info());
    tokio::spawn(async move { srv.dial_peer(info).await })
}

/// `srv` dials `raw` and adopts it. Returns `raw`'s end of the stream.
async fn dial_and_adopt(srv: &Arc<ModernBackend>, raw: &RawHost) -> Arc<StreamRw> {
    let dial = start_dial(srv, raw);
    let rw = raw.accept().await;
    raw.shake(&rw).await;
    dial.await.unwrap().unwrap();
    rw
}

fn adopted(srv: &ModernBackend, raw: &RawHost) -> Option<Arc<ModernPeer>> {
    let pt = srv.peer_mu.read();
    pt.peer_map.get(&raw.pid.to_string()).cloned()
}

fn backing_off(srv: &ModernBackend, raw: &RawHost) -> bool {
    !srv.should_dial(&raw.pid.to_string())
}

/// Dials to `raw` that failed in a row.
fn attempts(srv: &ModernBackend, raw: &RawHost) -> Option<u32> {
    let table = srv.backoff_mu.lock();
    table.get(&raw.pid.to_string()).map(|b| b.attempts)
}

fn identify_info(raw: &RawHost, protocols: &[&str]) -> IdentifyInfo {
    IdentifyInfo {
        public_key_pb: ecdsa_to_modern_identity(&raw.key)
            .public_key()
            .encode_protobuf(),
        protocols: protocols.iter().map(|p| (*p).to_owned()).collect(),
        ..IdentifyInfo::default()
    }
}

/// Changes what `raw` said about itself by an Identify push on its connection to `srv`.
async fn push_protocols(raw: &RawHost, srv: &ModernBackend, protocols: &[&str]) {
    let session = raw.host.session(&srv.local_peer_id().unwrap()).unwrap();
    let info = identify_info(raw, protocols);
    let mut stream = session
        .open_protocol_stream(IDENTIFY_PUSH_PROTOCOL_ID)
        .await
        .unwrap();
    serve_identify(&mut stream, &info).await.unwrap();
}

fn known(srv: &ModernBackend, raw: &RawHost) -> KnownProtocols {
    let handles = srv.handles.read().clone().unwrap();
    handles.transport.server.known_protocols(&raw.pid)
}

/// `TestTieBreakMarkerIsAdvertised`: without the marker two nodes take each other for peers without
/// the rule. The marker is never spoken: a stream for it is reset.
#[tokio::test]
async fn the_marker_is_advertised_and_never_spoken() {
    let srv = start_node(quiet(4)).await;
    let raw = RawHost::new().await;
    raw.open(&srv).await;
    let session = raw.host.session(&srv.local_peer_id().unwrap()).unwrap();
    let info = session.identify().await.unwrap();
    assert!(info.protocols.iter().any(|p| p == TIE_BREAK_PROTOCOL_ID));

    let mut stream = session
        .open_protocol_stream(TIE_BREAK_PROTOCOL_ID)
        .await
        .unwrap();
    let mut buf = [0u8; 1];
    let read = tokio::io::AsyncReadExt::read(&mut stream, &mut buf);
    let end = tokio::time::timeout(WAIT, read).await.unwrap();
    assert!(end.is_err(), "want a reset, got {end:?}");
    assert!(raw.connected_to(&srv));
    srv.stop_server().await;
}

/// `TestSimultaneousDialHighIDYieldsUnestablishedOutboundToInbound` and
/// `cannot-churn-inbound-peer-after-single-supersede`: the higher id gives up the stream it opened
/// for the one the lower id opened, once. Both run on one connection, which must survive.
#[tokio::test]
async fn the_higher_id_yields_its_stream_to_the_lower_ids() {
    const GRACE: Duration = Duration::from_secs(1);
    let (low, high) = low_high();
    let (protocol, mut received) = reporting_eth();
    let srv = ModernBackend::new(ModernBackendConfig {
        private_key: Some(high),
        listen_addr: "127.0.0.1:0".into(),
        protocols: vec![protocol],
        ..quiet(8)
    });
    // Connections that lose their protection are closed at once after this time, which therefore
    // has to be enough for the adoption.
    *srv.test_conn_mgr_limits.write() = Some(ConnMgrLimits {
        low: 0,
        high: 0,
        grace: GRACE,
        trim_period: Duration::from_millis(20),
    });
    srv.start_server().await.unwrap();
    let raw = RawHost::with_key(low, true).await;
    let loser = dial_and_adopt(&srv, &raw).await;
    assert!(!adopted(&srv, &raw).unwrap().inbound);

    let winner = raw.open(&srv).await;
    raw.shake(&winner).await;
    let reason = disc_reason(&loser).await;
    assert_eq!(reason, Some(DiscReason::ALREADY_CONNECTED));
    say(&winner, 3).await;
    assert_eq!(heard(&mut received).await, 3);
    let peer = adopted(&srv, &raw).unwrap();
    assert!(peer.inbound);
    assert!(!backing_off(&srv, &raw));

    for _ in 0..3 {
        let dup = raw.open(&srv).await;
        let reason = disc_reason(&dup).await;
        assert_eq!(reason, Some(DiscReason::ALREADY_CONNECTED));
    }
    tokio::time::sleep(GRACE + Duration::from_millis(200)).await;
    say(&winner, 4).await;
    assert_eq!(heard(&mut received).await, 4);
    assert!(Arc::ptr_eq(&peer, &adopted(&srv, &raw).unwrap()));
    srv.stop_server().await;
}

/// `TestSimultaneousDialLowIDReplacesUnestablishedInboundWithOutbound`: the lower id replaces an
/// inbound stream that was adopted while its own was still in its handshake.
#[tokio::test]
async fn the_lower_id_replaces_an_inbound_stream_with_its_own() {
    let (low, high) = low_high();
    let (srv, mut received) = node(&low).await;
    let raw = RawHost::with_key(high, true).await;
    let loser = raw.open(&srv).await;
    assert_eq!(next_frame(&loser).await.unwrap().code, LIBP2P_HANDSHAKE_MSG);

    // The inbound handshake is in progress, which does not hold back the stream that will win.
    let dial = start_dial(&srv, &raw);
    let winner = raw.accept().await;
    send(&*loser, LIBP2P_HANDSHAKE_MSG, &raw.handshake())
        .await
        .unwrap();
    wait_for_peers(&srv, 1, WAIT).await;
    assert!(adopted(&srv, &raw).unwrap().inbound);

    raw.shake(&winner).await;
    let reason = disc_reason(&loser).await;
    assert_eq!(reason, Some(DiscReason::ALREADY_CONNECTED));
    dial.await.unwrap().unwrap();
    say(&winner, 5).await;
    assert_eq!(heard(&mut received).await, 5);
    assert!(!adopted(&srv, &raw).unwrap().inbound);

    // The inbound slot and origin entry went with the loser.
    let handles = srv.handles.read().clone().unwrap();
    eventually("the inbound slot is free again", || {
        handles.inbound_slots.available_permits() == srv.max_inbound_peers()
    })
    .await;
    assert!(srv.peer_mu.read().inbound_handshaking.is_empty());
    assert!(raw.connected_to(&srv));

    // Within the window the higher id still cannot replace the winner
    // (`lowID-outbound-rejects-highID-inbound-even-within-window`).
    let dup = raw.open(&srv).await;
    let reason = disc_reason(&dup).await;
    assert_eq!(reason, Some(DiscReason::ALREADY_CONNECTED));
    assert_eq!(srv.peer_count(), 1);
    srv.stop_server().await;
}

/// While its own handshake is in progress, the lower id refuses the higher id's stream and the
/// higher id accepts the lower id's.
#[tokio::test]
async fn a_handshake_in_progress_only_yields_to_the_winner() {
    let (low, high) = low_high();
    for (own, theirs, yields) in [(&low, &high, false), (&high, &low, true)] {
        let (srv, _received) = node(own).await;
        let raw = RawHost::with_key(theirs.clone(), true).await;
        let dial = start_dial(&srv, &raw);
        let ours = raw.accept().await;
        let rw = raw.open(&srv).await;
        if yields {
            raw.shake(&rw).await;
            wait_for_peers(&srv, 1, WAIT).await;
            raw.shake(&ours).await;
            let reason = disc_reason(&ours).await;
            assert_eq!(reason, Some(DiscReason::ALREADY_CONNECTED));
        } else {
            let reason = disc_reason(&rw).await;
            assert_eq!(reason, Some(DiscReason::ALREADY_CONNECTED));
            raw.shake(&ours).await;
        }
        dial.await.unwrap().expect("connected either way");
        assert_eq!(adopted(&srv, &raw).unwrap().inbound, yields);
        assert!(!backing_off(&srv, &raw));
        srv.stop_server().await;
    }
}

/// `TestSimultaneousDialSecurityGuardsPreventChurn` and `canSupersedeLocked`'s conditions: only
/// the winner's stream replaces a peer, only one that came the other way, only within 5 s of its
/// adoption, and never one that is being thrown out.
#[tokio::test]
async fn only_a_fresh_loser_can_be_replaced() {
    let now = Instant::now();
    let peer = |inbound: bool, age: Duration| {
        let (stream, _) = tokio::io::duplex(64);
        let rw = StreamRw::new(stream, StreamMeta::default());
        let id = NodeId([9; 64]);
        let peer = ModernPeer::from_stream(
            rw,
            id,
            Vec::new(),
            String::new(),
            &[],
            inbound,
            String::new(),
        );
        peer.admit(now - age, Box::new(|_| true));
        peer
    };
    let fresh = Duration::from_secs(1);
    // (existing peer inbound, new stream inbound, we have the lower id) -> replaced
    for (existing, new, we_are_low, want) in [
        (false, true, false, true),
        (true, false, true, true),
        (false, true, true, false),
        (true, false, false, false),
        (true, true, false, false),
        (true, true, true, false),
        (false, false, true, false),
        (false, false, false, false),
    ] {
        assert_eq!(
            peer(existing, fresh).can_be_superseded(new, we_are_low, now),
            want,
            "{existing} {new} {we_are_low}"
        );
    }
    let at = |age| peer(false, age).can_be_superseded(true, false, now);
    assert!(at(SIMULTANEOUS_DIAL_WINDOW));
    assert!(!at(SIMULTANEOUS_DIAL_WINDOW + Duration::from_nanos(1)));

    let leaving = peer(false, fresh);
    leaving.disconnect(DiscReason::QUITTING);
    assert!(leaving.can_be_superseded(true, false, now));
    let bad = peer(false, fresh);
    bad.disconnect(DiscReason::USELESS_PEER);
    assert!(!bad.can_be_superseded(true, false, now));
}

/// `TestSimultaneousDialDisconnectingBadPeerCannotEscapePenalty`: a peer that is being thrown out
/// cannot swap in a new stream and keep a clean record.
#[tokio::test]
async fn a_bad_peer_cannot_escape_its_penalty() {
    let (low, high) = low_high();
    let release = CancellationToken::new();
    let hold = release.clone();
    let protocol = Protocol {
        run: Arc::new(move |_peer, _rw| {
            let hold = hold.clone();
            Box::pin(async move {
                hold.cancelled().await;
                Ok(())
            })
        }),
        ..idle_eth()
    };
    let srv = start_node(ModernBackendConfig {
        private_key: Some(high),
        protocols: vec![protocol],
        ..quiet(8)
    })
    .await;
    let raw = RawHost::with_key(low, true).await;
    let _outbound = dial_and_adopt(&srv, &raw).await;
    let peer = adopted(&srv, &raw).unwrap();
    // Its next stream is let in for the handshake, then the peer turns out to be a bad one.
    let next = raw.open(&srv).await;
    let code = next_frame(&next).await.unwrap().code;
    assert_eq!(code, LIBP2P_HANDSHAKE_MSG);
    peer.disconnect(DiscReason::USELESS_PEER);
    send(&*next, LIBP2P_HANDSHAKE_MSG, &raw.handshake())
        .await
        .unwrap();
    let reason = disc_reason(&next).await;
    assert_eq!(reason, Some(DiscReason::ALREADY_CONNECTED));
    assert!(Arc::ptr_eq(&peer, &adopted(&srv, &raw).unwrap()));
    release.cancel();
    eventually("the penalty", || {
        backing_off(&srv, &raw) && !raw.connected_to(&srv)
    })
    .await;
    srv.stop_server().await;
}

/// `origin-cap-enforced-when-inbound-attempts-supersede`: the winning stream still needs room in
/// its origin group; without it the peer keeps the stream it has.
#[tokio::test]
async fn replacing_a_stream_respects_the_origin_limit() {
    let (low, high) = low_high();
    let (srv, mut received) = node(&high).await;
    let raw = RawHost::with_key(low.clone(), true).await;
    let outbound = dial_and_adopt(&srv, &raw).await;

    let open_from = |key: SigningKey, addr: &str| {
        let (local, remote) = tokio::io::duplex(4096);
        let meta = StreamMeta {
            remote_addr: Some(addr.parse().unwrap()),
            ..StreamMeta::default()
        };
        let srv = Arc::clone(&srv);
        tokio::spawn(async move {
            srv.handle_stream(peer_id_from_ecdsa(&key), StreamRw::new(local, meta))
                .await;
        });
        StreamRw::new(remote, StreamMeta::default())
    };
    // 8 inbound slots, so 2 per origin.
    let _fillers: Vec<_> = (1..=2)
        .map(|i| open_from(generate_key(), &format!("/ip4/203.0.113.{i}/tcp/1")))
        .collect();
    eventually("the origin is full", || {
        srv.peer_mu.read().inbound_handshaking.len() == 2
    })
    .await;
    let late = open_from(low.clone(), "/ip4/203.0.113.9/tcp/1");
    assert_eq!(disc_reason(&late).await, Some(DiscReason::TOO_MANY_PEERS));
    say(&outbound, 6).await;
    assert_eq!(heard(&mut received).await, 6);

    // From an origin with room the same stream goes ahead.
    let winner = open_from(low, "/ip4/198.51.100.9/tcp/1");
    raw.shake(&winner).await;
    let reason = disc_reason(&outbound).await;
    assert_eq!(reason, Some(DiscReason::ALREADY_CONNECTED));
    assert!(adopted(&srv, &raw).unwrap().inbound);
    srv.stop_server().await;
}

/// `TestSimultaneousDialSupersededStreamExitsPromptlyUnderPongFlood`.
#[tokio::test]
async fn a_pong_flood_on_the_loser_does_not_delay_the_winner() {
    let (low, high) = low_high();
    let (srv, mut received) = node(&high).await;
    let raw = RawHost::with_key(low, true).await;
    let loser = dial_and_adopt(&srv, &raw).await;
    let flood = tokio::spawn({
        let loser = Arc::clone(&loser);
        async move {
            while send_empty_list(&*loser, crate::legacy::PONG_MSG)
                .await
                .is_ok()
            {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    });
    let started = Instant::now();
    let winner = raw.open(&srv).await;
    raw.shake(&winner).await;
    let reason = disc_reason(&loser).await;
    assert_eq!(reason, Some(DiscReason::ALREADY_CONNECTED));
    say(&winner, 1).await;
    assert_eq!(heard(&mut received).await, 1);
    assert!(started.elapsed() < Duration::from_secs(2));
    flood.abort();
    srv.stop_server().await;
}

/// `TestSimultaneousDialSupersededStreamUnblocksStalledWriteLoop`: a loser whose remote stopped
/// reading is reset instead of waiting for its write to end.
#[tokio::test]
async fn a_stalled_write_on_the_loser_does_not_delay_the_winner() {
    let (low, high) = low_high();
    let (tx, mut received) = mpsc::unbounded_channel();
    let first = Arc::new(AtomicBool::new(true));
    let protocol = Protocol {
        run: Arc::new(move |_peer, rw| {
            let (tx, first) = (tx.clone(), Arc::clone(&first));
            Box::pin(async move {
                if first.swap(false, Ordering::SeqCst) {
                    let _ = tx.send(100);
                    // Far more than the 256 KiB the remote lets us send without reading.
                    let big = crate::message::Msg::from_bytes(1, vec![0; 2 * 1024 * 1024]);
                    rw.write_msg(big).await?;
                }
                loop {
                    let msg = rw.read_msg().await?;
                    let _ = tx.send(msg.code);
                }
            })
        }),
        ..idle_eth()
    };
    let srv = start_node(ModernBackendConfig {
        private_key: Some(high),
        protocols: vec![protocol],
        ..quiet(8)
    })
    .await;
    let raw = RawHost::with_key(low, true).await;
    let _loser = dial_and_adopt(&srv, &raw).await;
    assert_eq!(heard(&mut received).await, 100);
    tokio::time::sleep(Duration::from_millis(100)).await;

    let started = Instant::now();
    let winner = raw.open(&srv).await;
    raw.shake(&winner).await;
    say(&winner, 2).await;
    assert_eq!(heard(&mut received).await, 2);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(raw.connected_to(&srv));
    srv.stop_server().await;
}

/// A node never has two sessions with us at once: the winner's starts when the loser's is done,
/// however long that takes (`<-supersededPeer.done`).
#[tokio::test]
async fn a_session_waits_for_the_one_that_it_replaces() {
    let (low, high) = low_high();
    let (started_tx, mut started) = mpsc::unbounded_channel();
    let may_end = CancellationToken::new();
    let hold = may_end.clone();
    let protocol = Protocol {
        run: Arc::new(move |_peer, rw| {
            let (started, hold) = (started_tx.clone(), hold.clone());
            Box::pin(async move {
                let _ = started.send(0);
                while rw.read_msg().await.is_ok() {}
                hold.cancelled().await;
                Ok(())
            })
        }),
        ..idle_eth()
    };
    let srv = start_node(ModernBackendConfig {
        private_key: Some(high),
        protocols: vec![protocol],
        ..quiet(8)
    })
    .await;
    let raw = RawHost::with_key(low, true).await;
    let _loser = dial_and_adopt(&srv, &raw).await;
    heard(&mut started).await;
    let winner = raw.open(&srv).await;
    raw.shake(&winner).await;
    eventually("the winner is adopted", || {
        adopted(&srv, &raw).unwrap().inbound
    })
    .await;
    let early = tokio::time::timeout(Duration::from_millis(200), started.recv()).await;
    assert!(early.is_err(), "two sessions with one node");
    may_end.cancel();
    heard(&mut started).await;
    srv.stop_server().await;
}

/// `TestSimultaneousDialHostileDiscAlreadyConnectedTriggersBackoff`: a peer that answers every dial
/// with AlreadyConnected and never connects back is not dialled on every tick.
#[tokio::test]
async fn a_false_already_connected_backs_off() {
    let srv = start_node(quiet(4)).await;
    let raw = RawHost::with_key(generate_key(), true).await;
    let dial = start_dial(&srv, &raw);
    raw.accept()
        .await
        .end_with_disc(DiscReason::ALREADY_CONNECTED, StreamEnd::Fin)
        .await;
    assert!(dial.await.unwrap().is_err());
    assert!(backing_off(&srv, &raw));
    srv.stop_server().await;
}

/// `highID-v1-does-not-supersede-against-non-tiebreak-peer`: a peer without the marker keeps the
/// stream it adopted first, so we keep ours, and nobody waits for a marker that will not come.
#[tokio::test]
async fn a_peer_without_the_marker_keeps_the_first_stream() {
    let (low, high) = low_high();
    let (srv, mut received) = node(&high).await;
    let raw = RawHost::with_key(low, false).await;
    let first = dial_and_adopt(&srv, &raw).await;
    let started = Instant::now();
    let dup = raw.open(&srv).await;
    let reason = disc_reason(&dup).await;
    assert_eq!(reason, Some(DiscReason::ALREADY_CONNECTED));
    assert!(started.elapsed() < IDENTIFY_TIE_BREAK_WAIT / 2);
    say(&first, 7).await;
    assert_eq!(heard(&mut received).await, 7);
    assert!(!adopted(&srv, &raw).unwrap().inbound);
    srv.stop_server().await;
}

/// `TestOutboundYieldsToLegacyInboundHandshake`: our dial stands down while a peer without the
/// marker has a handshake with us in progress, whoever has the lower id.
#[tokio::test]
async fn a_dial_yields_to_a_handshake_of_a_peer_without_the_marker() {
    let (low, high) = low_high();
    for (own, theirs) in [(&low, &high), (&high, &low)] {
        let (srv, _received) = node(own).await;
        let raw = RawHost::with_key(theirs.clone(), false).await;
        let rw = raw.open(&srv).await;
        let code = next_frame(&rw).await.unwrap().code;
        assert_eq!(code, LIBP2P_HANDSHAKE_MSG);
        start_dial(&srv, &raw)
            .await
            .unwrap()
            .expect("standing down is no failure");
        let opened =
            tokio::time::timeout(Duration::from_millis(100), raw.host.accept_eth_stream()).await;
        assert!(opened.is_err(), "a second stream was opened");
        assert!(!backing_off(&srv, &raw));
        srv.stop_server().await;
    }
}

/// `TestDialWaitsForDelayedTieBreakMarkerBeforeOpeningStream`: a peer that was still starting when
/// it answered Identify pushes the marker later.
#[tokio::test]
async fn a_dial_waits_for_a_delayed_marker() {
    let srv = start_node(quiet(4)).await;
    let raw = RawHost::with_key(generate_key(), true).await;
    raw.open(&srv).await.reset_and_drop().await;
    eventually("identify", || known(&srv, &raw).tie_break).await;
    push_protocols(&raw, &srv, &[IDENTIFY_PROTOCOL_ID]).await;
    let unknown = KnownProtocols::default();
    eventually("a stale answer", || known(&srv, &raw) == unknown).await;

    let _dial = start_dial(&srv, &raw);
    let opened = raw.host.accept_eth_stream();
    tokio::pin!(opened);
    let early = tokio::time::timeout(Duration::from_millis(100), &mut opened).await;
    assert!(early.is_err(), "opened a stream before the marker came");
    push_protocols(&raw, &srv, &[TIE_BREAK_PROTOCOL_ID]).await;
    let started = Instant::now();
    assert!(tokio::time::timeout(WAIT, opened).await.unwrap().is_some());
    assert!(started.elapsed() < IDENTIFY_TIE_BREAK_WAIT / 2);
    assert!(known(&srv, &raw).tie_break);
    srv.stop_server().await;
}

/// An inbound stream that only the rule could admit waits for the marker as well.
#[tokio::test]
async fn a_colliding_stream_waits_for_a_delayed_marker() {
    let (low, high) = low_high();
    let (srv, _received) = node(&high).await;
    let raw = RawHost::with_key(low, true).await;
    let loser = dial_and_adopt(&srv, &raw).await;
    push_protocols(&raw, &srv, &[IDENTIFY_PROTOCOL_ID]).await;
    let unknown = KnownProtocols::default();
    eventually("a stale answer", || known(&srv, &raw) == unknown).await;

    let winner = raw.open(&srv).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    push_protocols(&raw, &srv, &[TIE_BREAK_PROTOCOL_ID]).await;
    raw.shake(&winner).await;
    let reason = disc_reason(&loser).await;
    assert_eq!(reason, Some(DiscReason::ALREADY_CONNECTED));
    assert!(adopted(&srv, &raw).unwrap().inbound);
    srv.stop_server().await;
}

/// A connection `raw` made to `srv` on which the test answers every stream itself, and the
/// Identify request that `srv` sends first.
async fn slow_connection(raw: &RawHost, srv: &ModernBackend) -> (YamuxSession, YamuxStream) {
    let (ip, port) = parse_multiaddr_ip_port(&srv.listen_multiaddrs()[0]).unwrap();
    let conn = dial_first(&raw.host.shared, &[SocketAddr::new(ip, port)], None)
        .await
        .unwrap();
    let (reader, writer) = conn.stream.into_split();
    let session = YamuxSession::new(reader, writer, YamuxRole::Client);
    let identify = accept_on(&session, IDENTIFY_PROTOCOL_ID).await;
    (session, identify)
}

async fn accept_on(session: &YamuxSession, protocol: &str) -> YamuxStream {
    let mut stream = tokio::time::timeout(WAIT, session.accept_stream())
        .await
        .expect("no incoming stream")
        .unwrap();
    listener_select(&mut stream, &[protocol]).await.unwrap();
    stream
}

async fn open_on(session: &YamuxSession) -> Arc<StreamRw> {
    let mut stream = session.open_stream().await.unwrap();
    dialer_select(&mut stream, &[PROTO_ID]).await.unwrap();
    StreamRw::new(stream, StreamMeta::default())
}

/// `Host.Connect` returns at once when there is a connection, whether or not the peer has answered
/// Identify on it. A peer that opens its stream meanwhile ends the dial.
#[tokio::test]
async fn a_dial_does_not_wait_for_identify_of_a_connected_peer() {
    let srv = start_node(quiet(4)).await;
    let raw = RawHost::new().await;
    let (session, _unanswered) = slow_connection(&raw, &srv).await;

    let started = Instant::now();
    let dial = start_dial(&srv, &raw);
    let rw = open_on(&session).await;
    raw.shake(&rw).await;
    dial.await.unwrap().unwrap();
    // Identify has 5 s.
    let took = started.elapsed();
    assert!(took < Duration::from_secs(2), "{took:?}");
    // The handshake on the peer's stream was enough to end the dial.
    wait_for_peers(&srv, 1, WAIT).await;
    assert!(adopted(&srv, &raw).unwrap().inbound);
    assert!(!backing_off(&srv, &raw));
    srv.stop_server().await;
}

/// `Host.NewStream` waits for Identify, and the peer may open a stream of its own until then. Ours
/// is only used if it can still replace that one.
#[tokio::test]
async fn a_peer_may_connect_while_a_dial_waits_for_identify() {
    let (low, high) = low_high();
    for marker in [false, true] {
        let (srv, _received) = node(&low).await;
        let raw = RawHost::with_key(high.clone(), marker).await;
        let (session, mut identify) = slow_connection(&raw, &srv).await;
        let dial = start_dial(&srv, &raw);
        // Until the dial waits for nothing but Identify.
        tokio::time::sleep(IDENTIFY_TIE_BREAK_WAIT * 3).await;
        let theirs = open_on(&session).await;
        raw.shake(&theirs).await;
        wait_for_peers(&srv, 1, WAIT).await;
        assert!(adopted(&srv, &raw).unwrap().inbound);

        let protocols = [PROTO_ID, TIE_BREAK_PROTOCOL_ID];
        let info = identify_info(&raw, &protocols[..1 + usize::from(marker)]);
        serve_identify(&mut identify, &info).await.unwrap();
        let mut ours = None;
        if marker {
            let stream = accept_on(&session, PROTO_ID).await;
            let rw = ours.insert(StreamRw::new(stream, StreamMeta::default()));
            raw.shake(rw).await;
            let reason = disc_reason(&theirs).await;
            assert_eq!(reason, Some(DiscReason::ALREADY_CONNECTED));
        } else {
            let mut stream = session.accept_stream().await.unwrap();
            let read = tokio::io::AsyncReadExt::read_u8(&mut stream).await;
            let err = read.unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::ConnectionReset);
        }
        dial.await.unwrap().unwrap();
        assert_eq!(adopted(&srv, &raw).unwrap().inbound, !marker);
        assert!(!backing_off(&srv, &raw));
        srv.stop_server().await;
    }
}

/// A stream that cannot be opened counts as a failed dial, even if the peer has connected to us
/// meanwhile.
#[tokio::test]
async fn a_dial_without_a_stream_has_failed_even_if_the_peer_connected() {
    let (low, high) = low_high();
    let (srv, _received) = node(&low).await;
    let raw = RawHost::with_key(high, false).await;
    let (session, mut identify) = slow_connection(&raw, &srv).await;
    let dial = start_dial(&srv, &raw);
    // Without `/znn/eth/1` in the answer, the stream has to be negotiated.
    serve_identify(&mut identify, &identify_info(&raw, &[]))
        .await
        .unwrap();
    let ours = tokio::time::timeout(WAIT, session.accept_stream())
        .await
        .unwrap()
        .unwrap();

    let theirs = open_on(&session).await;
    raw.shake(&theirs).await;
    wait_for_peers(&srv, 1, WAIT).await;
    assert!(!backing_off(&srv, &raw));
    ours.reset();
    assert!(dial.await.unwrap().is_err());
    assert!(adopted(&srv, &raw).unwrap().inbound);
    assert!(backing_off(&srv, &raw));
    srv.stop_server().await;
}

/// Dials `raw` at a port of its own: macOS loses the reset of a connection whose two addresses were in
/// use a moment before.
async fn dial_way(
    srv: &Arc<ModernBackend>,
    raw: &RawHost,
) -> (
    tokio::task::JoinHandle<Result<(), P2pError>>,
    tokio::net::TcpListener,
) {
    let way = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let info = AddrInfo {
        id: raw.pid.clone(),
        addrs: vec![socket_to_multiaddr(way.local_addr().unwrap())],
    };
    let srv = Arc::clone(srv);
    (tokio::spawn(async move { srv.dial_peer(info).await }), way)
}

async fn accept(way: &tokio::net::TcpListener) -> tokio::net::TcpStream {
    let accepted = tokio::time::timeout(WAIT, way.accept()).await;
    accepted.expect("no connection").unwrap().0
}

/// A connection that both sides opened at the same moment cannot be used. Each dials once more,
/// the lower id at once and the higher id later (`dialAddrInfoClaimed`).
#[tokio::test]
async fn a_simultaneous_open_is_dialed_once_more() {
    let (low, high) = low_high();
    let retry = |wins: bool| if wins { 20..700 } else { 750..1500 };
    for (us, them, wins) in [(&low, &high, true), (&high, &low, false)] {
        let (srv, _received) = node(us).await;
        let raw = RawHost::with_key(them.clone(), true).await;

        // It breaks off again.
        let (dialing, way) = dial_way(&srv, &raw).await;
        drop(accept(&way).await);
        let started = Instant::now();
        drop(accept(&way).await);
        let took = started.elapsed().as_millis();
        assert!(retry(wins).contains(&took), "{took} ms");
        assert!(dialing.await.unwrap().is_err());
        assert_eq!(attempts(&srv, &raw), Some(1));
        // It is still known, and would be dialed again.
        drop(way);

        // The second connection works.
        let (dialing, way) = dial_way(&srv, &raw).await;
        drop(accept(&way).await);
        let mut near = accept(&way).await;
        let mut far = tokio::net::TcpStream::connect(raw.host.listen_addr())
            .await
            .unwrap();
        tokio::spawn(async move { tokio::io::copy_bidirectional(&mut near, &mut far).await });
        let rw = raw.accept().await;
        raw.shake(&rw).await;
        dialing.await.unwrap().unwrap();
        assert!(!adopted(&srv, &raw).unwrap().inbound);
        assert_eq!(attempts(&srv, &raw), None);
        srv.stop_server().await;
    }
}

/// The peer may come in while the higher id waits, and is not dialed again then.
#[tokio::test]
async fn a_peer_that_has_come_in_is_not_dialed_once_more() {
    let (low, high) = low_high();
    let (srv, _received) = node(&high).await;
    let raw = RawHost::with_key(low, true).await;
    let (dialing, way) = dial_way(&srv, &raw).await;
    drop(accept(&way).await);
    let rw = raw.open(&srv).await;
    raw.shake(&rw).await;
    dialing.await.unwrap().unwrap();
    assert!(adopted(&srv, &raw).unwrap().inbound);
    assert!(!backing_off(&srv, &raw));
    srv.stop_server().await;
}

/// If the wait uses up the 15 s of the whole dial it is not repeated, and that does not count
/// against the peer (`dialAddrInfoClaimed`).
#[tokio::test]
async fn a_dial_is_not_repeated_after_its_time() {
    let (low, high) = low_high();
    let (srv, _received) = node(&high).await;
    let raw = RawHost::with_key(low, true).await;
    let way = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let info = AddrInfo {
        id: raw.pid.clone(),
        addrs: vec![socket_to_multiaddr(way.local_addr().unwrap())],
    };
    let dialing = tokio::spawn({
        let srv = Arc::clone(&srv);
        async move { srv.dial_peer(info).await }
    });
    drop(way.accept().await.unwrap());
    tokio::time::sleep(Duration::from_millis(100)).await;
    tokio::time::pause();
    tokio::time::advance(DIAL_TIMEOUT).await;
    tokio::time::resume();
    assert!(dialing.await.unwrap().is_err());
    let again = tokio::time::timeout(Duration::from_millis(200), way.accept()).await;
    assert!(again.is_err(), "it was repeated");
    assert_eq!(attempts(&srv, &raw), None);
    srv.stop_server().await;
}

/// Connecting ends with the time of the whole dial, of which a repeated one has only the rest.
#[tokio::test]
async fn connecting_ends_at_the_deadline() {
    let srv = start_node(quiet(4)).await;
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let info = AddrInfo {
        id: RawHost::new().await.pid.clone(),
        addrs: vec![socket_to_multiaddr(silent.local_addr().unwrap())],
    };
    let handles = srv.handles.read().clone().unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(300);
    let (outcome, ()) = tokio::join!(handles.transport.connect(&info, deadline), async {
        let mut dialed = silent.accept().await.unwrap().0;
        let mut said = Vec::new();
        let gone = tokio::io::AsyncReadExt::read_to_end(&mut dialed, &mut said);
        let gone = tokio::time::timeout(Duration::from_secs(2), gone).await;
        let _ = gone.expect("the attempt goes on");
    });
    assert!(matches!(*outcome.unwrap_err(), ModernError::Timeout));
    srv.stop_server().await;
}

/// A stop does not wait until such a dial is repeated.
#[tokio::test]
async fn a_stop_ends_the_wait_after_a_simultaneous_open() {
    let (low, high) = low_high();
    let (srv, _received) = node(&high).await;
    let raw = RawHost::with_key(low, true).await;
    let way = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    assert!(srv.dial_auto(AddrInfo {
        id: raw.pid.clone(),
        addrs: vec![socket_to_multiaddr(way.local_addr().unwrap())],
    }));
    drop(way.accept().await.unwrap());
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = Instant::now();
    srv.stop_server().await;
    let took = started.elapsed();
    assert!(took < Duration::from_millis(400), "{took:?}");
}

/// A dial that fails after the peer has connected to us succeeds with that connection
/// (`dialWorker.dispatchError`).
#[tokio::test]
async fn a_failed_dial_uses_a_connection_that_came_in_meanwhile() {
    let srv = start_node(quiet(4)).await;
    let raw = RawHost::new().await;
    let dead_end = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let info = AddrInfo {
        id: raw.pid.clone(),
        addrs: vec![socket_to_multiaddr(dead_end.local_addr().unwrap())],
    };
    let dial = tokio::spawn({
        let srv = Arc::clone(&srv);
        async move { srv.dial_peer(info).await }
    });
    let (dialled, _) = dead_end.accept().await.unwrap();
    let rw = raw.open(&srv).await;
    raw.shake(&rw).await;
    wait_for_peers(&srv, 1, WAIT).await;
    drop(dialled);
    dial.await.unwrap().unwrap();
    assert!(adopted(&srv, &raw).unwrap().inbound);
    assert!(!backing_off(&srv, &raw));
    srv.stop_server().await;
}

/// `eth/61` that greets the remote and counts its sessions: how many run now with each node, the most
/// that ever ran at once with one node, and how many of those that run have heard the remote.
#[derive(Clone, Debug, Default)]
struct Sessions {
    running: Arc<SyncMutex<HashMap<NodeId, usize>>>,
    most: Arc<AtomicUsize>,
    greeted: Arc<AtomicUsize>,
}

impl Sessions {
    fn protocol(&self) -> Protocol {
        let me = self.clone();
        Protocol {
            run: Arc::new(move |peer, rw| {
                let me = me.clone();
                Box::pin(async move {
                    let running = {
                        let mut running = me.running.lock();
                        let with_peer = running.entry(peer.id()).or_default();
                        *with_peer += 1;
                        *with_peer
                    };
                    me.most.fetch_max(running, Ordering::SeqCst);
                    let session = async {
                        send_empty_list(&*rw, 1).await?;
                        rw.read_msg().await?;
                        me.greeted.fetch_add(1, Ordering::SeqCst);
                        let ended = rw.read_msg().await.map(|_| ());
                        me.greeted.fetch_sub(1, Ordering::SeqCst);
                        ended
                    };
                    let res = session.await;
                    *me.running.lock().get_mut(&peer.id()).unwrap() -= 1;
                    res
                })
            }),
            ..idle_eth()
        }
    }

    fn running(&self) -> usize {
        self.running.lock().values().sum()
    }

    fn greeted(&self) -> usize {
        self.greeted.load(Ordering::SeqCst)
    }

    fn most(&self) -> usize {
        self.most.load(Ordering::SeqCst)
    }
}

async fn counting_node(key: SigningKey) -> (Arc<ModernBackend>, Sessions) {
    let sessions = Sessions::default();
    let cfg = ModernBackendConfig {
        private_key: Some(key),
        protocols: vec![sessions.protocol()],
        ..quiet(8)
    };
    (start_node(cfg).await, sessions)
}

fn info_of(srv: &ModernBackend) -> AddrInfo {
    AddrInfo {
        id: srv.local_peer_id().unwrap(),
        addrs: srv.listen_multiaddrs(),
    }
}

fn idle(srv: &ModernBackend) -> bool {
    let pt = srv.peer_mu.read();
    pt.inbound_handshaking.is_empty() && pt.outbound_handshaking.is_empty()
}

/// Waits, once the dials are over, until each node has one session with every other one. It works, and
/// both ends have the same stream.
///
/// This has to last, because nobody dials again. It need not be so at once: the stream of one dial
/// may replace that of the other after messages were exchanged (`canInboundSupersedeLocked`).
async fn settle(nodes: &[(Arc<ModernBackend>, Sessions)]) {
    let others = nodes.len() - 1;
    let sessions: Vec<_> = nodes.iter().map(|(_, sessions)| sessions).collect();
    // For each node, whether its stream with each of `nodes` was opened by that one.
    let inbound = || -> Vec<Vec<Option<bool>>> {
        let of = |(node, _): &(Arc<ModernBackend>, Sessions)| {
            let peers = &node.peer_mu.read().peer_map;
            let of_peer = |id: ModernPeerId| peers.get(&id.to_string()).map(|p| p.inbound);
            let ids = nodes.iter().map(|(n, _)| n.local_peer_id().unwrap());
            ids.map(of_peer).collect()
        };
        nodes.iter().map(of).collect()
    };
    let settled = || {
        let inbound = inbound();
        let mut pairs = (0..nodes.len()).flat_map(|i| (0..i).map(move |j| (i, j)));
        pairs.all(|(i, j)| inbound[i][j].is_some() && inbound[j][i] == inbound[i][j].map(|x| !x))
            && nodes.iter().all(|(node, _)| idle(node))
            && sessions
                .iter()
                .all(|s| s.running() == others && s.greeted() == others)
    };
    let deadline = tokio::time::Instant::now() + WAIT;
    let mut lasted = 0;
    while lasted < 10 {
        let late = tokio::time::Instant::now() >= deadline;
        assert!(!late, "inbound: {:?}, {sessions:?}", inbound());
        tokio::time::sleep(Duration::from_millis(5)).await;
        lasted = if settled() { lasted + 1 } else { 0 };
    }
    for sessions in sessions {
        assert_eq!(sessions.most(), 1, "two sessions with one node");
    }
}

/// `TestSimultaneousDialTieBreakerConvergesOnFirstTry`, over many rounds with the two dials 0 to
/// 3 ms apart: without a single retry both sides end up with the same one stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simultaneous_dials_converge_on_the_first_try() {
    let round = |i: u64| async move {
        let nodes: [_; 2] =
            tokio::join!(counting_node(generate_key()), counting_node(generate_key())).into();
        let [(low, _), (high, _)] = &nodes;
        let (to_low, to_high) = (info_of(low), info_of(high));
        let dial = |from: &Arc<ModernBackend>, to: AddrInfo, delay: u64| {
            let from = Arc::clone(from);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_micros(delay)).await;
                from.dial_peer(to).await
            })
        };
        let skew = (i % 7) * 500;
        let (a, b) = if i.is_multiple_of(2) {
            (skew, 0)
        } else {
            (0, skew)
        };
        let dials = (dial(low, to_high, a), dial(high, to_low, b));
        let _ = (dials.0.await.unwrap(), dials.1.await.unwrap());
        settle(&nodes).await;
        tokio::join!(low.stop_server(), high.stop_server());
    };
    let worker = |from: u64| async move {
        for i in (from..40).step_by(4) {
            round(i).await;
        }
    };
    tokio::join!(worker(0), worker(1), worker(2), worker(3));
}

/// `TestSimultaneousDialThreeNodeFullMeshWarmStart`: three nodes that all dial each other at once
/// form a full mesh without a retry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_nodes_dialling_each_other_form_a_full_mesh() {
    for _ in 0..5 {
        let mut nodes = Vec::new();
        for _ in 0..3 {
            nodes.push(counting_node(generate_key()).await);
        }
        let mut dials = tokio::task::JoinSet::new();
        for (from, _) in &nodes {
            for (to, _) in &nodes {
                if !Arc::ptr_eq(from, to) {
                    let (from, info) = (Arc::clone(from), info_of(to));
                    dials.spawn(async move { from.dial_peer(info).await });
                }
            }
        }
        dials.join_all().await;
        settle(&nodes).await;
        for (node, _) in &nodes {
            node.stop_server().await;
        }
    }
}

/// A peer without the rule: it adopts the first stream that completes its handshake and resets any
/// later one.
struct FirstWins {
    raw: RawHost,
    first: SyncMutex<Option<Arc<StreamRw>>>,
    /// Our node spoke to it on the stream it adopted.
    greeted: CancellationToken,
}

impl FirstWins {
    async fn run(self: Arc<Self>, rw: Arc<StreamRw>) {
        let sent = send(&*rw, LIBP2P_HANDSHAKE_MSG, &self.raw.handshake()).await;
        let reply = rw.read_msg().await;
        if sent.is_err() || !reply.is_ok_and(|m| m.code == LIBP2P_HANDSHAKE_MSG) {
            return rw.reset();
        }
        let first = Arc::clone(self.first.lock().get_or_insert_with(|| Arc::clone(&rw)));
        if !Arc::ptr_eq(&first, &rw) {
            return rw.reset();
        }
        let _ = send_empty_list(&*rw, LIBP2P_BASE_PROTOCOL_LENGTH + 1).await;
        while let Ok(msg) = rw.read_msg().await {
            if msg.code == LIBP2P_BASE_PROTOCOL_LENGTH + 1 {
                self.greeted.cancel();
            }
        }
    }

    async fn accept_all(self: Arc<Self>) {
        while let Some(incoming) = self.raw.host.accept_eth_stream().await {
            let rw = StreamRw::new(incoming.stream.into_inner(), StreamMeta::default());
            tokio::spawn(Arc::clone(&self).run(rw));
        }
    }
}

/// `staggered-simultaneous-dial-against-first-wins-legacy-peer`: whoever has the lower id and
/// whichever dial comes first, one working session is left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simultaneous_dials_with_a_first_wins_peer_converge() {
    let round = |own: SigningKey, theirs: SigningKey, delay: u64| async move {
        let (srv, runs) = counting_node(own).await;
        let legacy = Arc::new(FirstWins {
            raw: RawHost::with_key(theirs, false).await,
            first: SyncMutex::new(None),
            greeted: CancellationToken::new(),
        });
        let accepting = tokio::spawn(Arc::clone(&legacy).accept_all());
        let _dial = start_dial(&srv, &legacy.raw);
        tokio::time::sleep(Duration::from_millis(delay)).await;
        match legacy.raw.try_open(&srv).await {
            Ok(rw) => drop(tokio::spawn(Arc::clone(&legacy).run(rw))),
            // Then only our node dials again.
            Err(err) => assert!(matches!(err, ModernError::SimultaneousOpen), "{err}"),
        }

        eventually("one working session", || {
            let connected = srv.peer_count() == 1 && idle(&srv);
            connected && runs.greeted() == 1 && legacy.greeted.is_cancelled()
        })
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let sessions = (runs.running(), runs.greeted());
        assert_eq!((srv.peer_count(), sessions), (1, (1, 1)), "{delay} ms");
        accepting.abort();
        srv.stop_server().await;
    };
    let (low, high) = low_high();
    for (own, theirs) in [(&low, &high), (&high, &low)] {
        for delay in [0, 1, 2, 5, 15, 50] {
            round(own.clone(), theirs.clone(), delay).await;
        }
    }
}

/// `TestJitteredDialIntervalBoundsAndDistribution`.
#[test]
fn dial_loop_intervals_are_spread_by_a_fifth() {
    let base = Duration::from_secs(5);
    let secs = Duration::from_secs;
    assert_eq!(jittered_dial_interval(Duration::ZERO, 0.0), Duration::ZERO);
    assert_eq!(jittered_dial_interval(base, -1.0), secs(4));
    assert_eq!(jittered_dial_interval(base, 0.0), secs(5));
    assert_eq!(jittered_dial_interval(base, 1.0), secs(6));
    assert_eq!(jittered_dial_interval(base, -99.0), secs(4));
    assert_eq!(jittered_dial_interval(base, 99.0), secs(6));
    let tiny = Duration::from_micros(1);
    assert_eq!(jittered_dial_interval(tiny, -1.0), Duration::from_millis(1));

    let mut distinct = HashSet::new();
    for _ in 0..200 {
        let interval = random_dial_loop_interval(base);
        assert!((secs(4)..=secs(6)).contains(&interval), "{interval:?}");
        distinct.insert(interval);
    }
    assert!(distinct.len() >= 50, "only {} values", distinct.len());
}

/// Two nodes started together must not redial each other in step for ever. The dial loop draws a
/// new interval for every tick.
#[tokio::test]
async fn the_dial_loop_does_not_keep_a_fixed_beat() {
    let period = Duration::from_millis(20);
    let srv = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        listen_addr: "127.0.0.1:0".into(),
        discovery: true,
        dial_loop_interval: period,
        ..Default::default()
    });
    let ticks = Arc::new(SyncMutex::new(Vec::new()));
    let seen = Arc::clone(&ticks);
    *srv.test_refresh_hook.write() = Some(Arc::new(move || {
        seen.lock().push(tokio::time::Instant::now());
        Box::pin(async {})
    }));
    srv.start_server().await.unwrap();
    // The clock goes on when nothing else is left to do, so a slow machine adds nothing to the gaps.
    tokio::time::pause();
    eventually("60 ticks", || ticks.lock().len() >= 60).await;
    srv.stop_server().await;

    let ticks = ticks.lock();
    let gaps: Vec<Duration> = ticks.windows(2).map(|w| w[1] - w[0]).collect();
    let early = gaps.iter().filter(|gap| **gap < period * 19 / 20).count();
    assert!(early >= 3, "every tick came a full period apart: {gaps:?}");
}
