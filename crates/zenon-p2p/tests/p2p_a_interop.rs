//! Live loopback interop tests for the hand-rolled P2P-A stack (`zenon_p2p::modern`), the sole
//! post-`Libp2pSpork` network since Phase 8.
//!
//! The `rust-libp2p` reference these tests ran against through Phase 7 was evicted in Phase 8
//! (`ARCHITECTURE_UPGRADE_PLAN.md` §7.2) after live 3-way interop sign-off
//! (`P2P-A <-> rust-libp2p <-> go-zenon`, secp256k1 and Ed25519 identities; recorded in
//! `docs/TEST_MIGRATION_LEDGER.md` §11). The wire behaviour they pinned is kept here between two
//! independent P2P-A endpoints, across every identity pairing and both dial directions:
//! - Noise XX (`Noise_XX_25519_ChaChaPoly_SHA256`) with canonical secp256k1 / Ed25519 PeerIds
//! - `/ipfs/id/1.0.0` Identify (both directions, identify-on-connect Kademlia gating)
//! - `/ipfs/ping/1.0.0` 32-byte echo ping
//! - `/znn/kad/1.0.0` Kademlia `FIND_NODE`
//! - `/znn/eth/1` `[be_u32(code) || be_u32(len) || RLP]` `512 KiB > 256 KiB` payloads (Yamux
//!   `WindowUpdate` flow control), and the Zenon-level backend exchanging all 9 Go-oracle eth/61
//!   messages (StatusMsg ... NewBlockMsg) in both directions.

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::mpsc;
use zenon_common::cancel::CancellationToken;
use zenon_common::encoding::hex::decode_hex;
use zenon_common::rlp;
use zenon_p2p::config::generate_key;
use zenon_p2p::legacy::BASE_PROTOCOL_LENGTH;
use zenon_p2p::message::Msg;
use zenon_p2p::modern::backend::{
    parse_bootstrap_peers, pubkey_to_node_id, ModernBackend, ModernBackendConfig,
};
use zenon_p2p::modern::noise::ModernIdentity;
use zenon_p2p::modern::protocols::{
    encode_tcp_multiaddr, ETH_PROTOCOL_ID, IDENTIFY_PROTOCOL_ID, KAD_PROTOCOL_ID, PING_PROTOCOL_ID,
    ZENON_IDENTIFY_PROTOCOL_VERSION, ZENON_P2P_A_AGENT_VERSION,
};
use zenon_p2p::modern::{ModernConfig, ModernServer};
use zenon_p2p::protocol::Protocol;

#[derive(Clone, Copy, Debug)]
enum Kind {
    Secp256k1,
    Ed25519,
}

fn identity(kind: Kind) -> ModernIdentity {
    match kind {
        Kind::Secp256k1 => ModernIdentity::generate_secp256k1().unwrap(),
        Kind::Ed25519 => ModernIdentity::generate_ed25519().unwrap(),
    }
}

fn rlp_512k(seed: usize) -> (Vec<u8>, Vec<u8>) {
    let raw: Vec<u8> = (0..(512 * 1024)).map(|i| (i * seed + 11) as u8).collect();
    let mut enc = Vec::with_capacity(raw.len() + 8);
    rlp::encode_bytes(&raw, &mut enc);
    assert!(enc.len() > 256 * 1024);
    (raw, enc)
}

/// Full transport-level exchange: `dialer` dials `listener`, both identify each other, the
/// dialer pings and runs `FIND_NODE`, and a `512 KiB` RLP payload makes a `/znn/eth/1` round trip.
async fn run_transport(dialer_kind: Kind, listener_kind: Kind) {
    let listener = ModernServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        identity(listener_kind),
        ModernConfig::default(),
    )
    .await
    .unwrap();
    let dialer = ModernServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        identity(dialer_kind),
        ModernConfig::default(),
    )
    .await
    .unwrap();

    // A real third P2P-A node seeded in the listener's Kademlia table.
    let seeded = ModernServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        identity(Kind::Secp256k1),
        ModernConfig::default(),
    )
    .await
    .unwrap();
    listener.add_kad_peer(
        seeded.local_peer_id().clone(),
        vec![encode_tcp_multiaddr(seeded.listen_addr())],
    );

    let listener_pid = listener.local_peer_id().clone();
    let dialer_pid = dialer.local_peer_id().clone();
    let session = tokio::time::timeout(
        Duration::from_secs(5),
        dialer.dial(listener.listen_addr(), Some(&listener_pid)),
    )
    .await
    .expect("dial timeout")
    .expect("dial");
    assert_eq!(session.remote_peer_id(), &listener_pid);

    // 1. Identify, dialer -> listener.
    let info = session.identify().await.expect("identify");
    assert_eq!(info.protocol_version, ZENON_IDENTIFY_PROTOCOL_VERSION);
    assert_eq!(info.agent_version, ZENON_P2P_A_AGENT_VERSION);
    assert_eq!(info.decode_public_key().unwrap().to_peer_id(), listener_pid);
    for p in [
        IDENTIFY_PROTOCOL_ID,
        PING_PROTOCOL_ID,
        KAD_PROTOCOL_ID,
        ETH_PROTOCOL_ID,
    ] {
        assert!(info.protocols.iter().any(|x| x == p), "missing {p}");
    }

    // 2. Identify, listener -> dialer, and identify-on-connect Kademlia insertion of the
    //    Kademlia-capable dialer into the listener's routing table.
    let back = listener
        .session(&dialer_pid)
        .expect("listener-side session");
    let back_info = back.identify().await.expect("reverse identify");
    assert_eq!(
        back_info.decode_public_key().unwrap().to_peer_id(),
        dialer_pid
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !listener.kad_peers().iter().any(|p| p.peer_id == dialer_pid) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "listener Kademlia table did not learn the dialer via identify-on-connect"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 3. Ping.
    let rtt = session.ping().await.expect("ping");
    assert!(rtt < Duration::from_secs(5));

    // 4. FIND_NODE.
    let closer = session
        .find_node(seeded.local_peer_id().as_bytes())
        .await
        .expect("find_node");
    let hit = closer
        .iter()
        .find(|p| &p.peer_id == seeded.local_peer_id())
        .expect("FIND_NODE response must contain the seeded peer");
    assert_eq!(hit.addrs, vec![encode_tcp_multiaddr(seeded.listen_addr())]);

    // 5. `/znn/eth/1` 512 KiB RLP round trip.
    let (raw, enc) = rlp_512k(29);
    let expected = enc.clone();
    let echo = tokio::spawn(async move {
        let mut inc = listener.accept_eth_stream().await.expect("eth stream");
        let (code, data) = inc.stream.read_msg().await.unwrap();
        assert_eq!(code, 0x11);
        assert_eq!(data, expected);
        inc.stream.write_msg(0x12, &data).await.unwrap();
        inc.stream.shutdown().await.unwrap();
        listener
    });
    let mut eth = session.open_eth_stream().await.expect("open eth");
    tokio::time::timeout(Duration::from_secs(10), async {
        eth.write_msg(0x11, &enc).await.unwrap();
        let (code, data) = eth.read_msg().await.unwrap();
        assert_eq!(code, 0x12);
        let mut slice = data.as_slice();
        assert_eq!(rlp::decode_bytes(&mut slice).unwrap(), raw.as_slice());
        eth.shutdown().await.unwrap();
    })
    .await
    .expect("/znn/eth/1 512 KiB round trip timed out");

    let listener = echo.await.unwrap();
    session.close().await;
    dialer.stop().await;
    listener.stop().await;
    seeded.stop().await;
}

#[tokio::test]
async fn p2p_a_secp256k1_dials_p2p_a_secp256k1() {
    run_transport(Kind::Secp256k1, Kind::Secp256k1).await;
}

#[tokio::test]
async fn p2p_a_ed25519_dials_p2p_a_ed25519() {
    run_transport(Kind::Ed25519, Kind::Ed25519).await;
}

#[tokio::test]
async fn p2p_a_secp256k1_dials_p2p_a_ed25519() {
    run_transport(Kind::Secp256k1, Kind::Ed25519).await;
}

#[tokio::test]
async fn p2p_a_ed25519_dials_p2p_a_secp256k1() {
    run_transport(Kind::Ed25519, Kind::Secp256k1).await;
}

// ---------------------------------------------------------------------------
// Zenon level: two `ModernBackend`s exchange all 9 Go-oracle eth/61 messages both ways.
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct RlpOracleFile {
    p2p_eth61_messages: Vec<V>,
}

#[derive(Clone, Deserialize)]
struct V {
    name: String,
    code: u64,
    rlp_hex: String,
}

fn vectors() -> Vec<V> {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/vectors/rlp.json");
    let f: RlpOracleFile = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(f.p2p_eth61_messages.len(), 9);
    // The vectors carry the code on the wire. Inside a `Protocol` codes start at 0.
    let relative = |mut v: V| {
        v.code -= BASE_PROTOCOL_LENGTH;
        v
    };
    f.p2p_eth61_messages.into_iter().map(relative).collect()
}

/// eth/61 subprotocol sending all 9 oracle messages and reporting everything it receives.
fn oracle_proto(
    vecs: Vec<V>,
    recv_tx: mpsc::UnboundedSender<(u64, Vec<u8>)>,
    done: CancellationToken,
) -> Protocol {
    Protocol {
        name: "znn".to_owned(),
        version: 61,
        length: 9,
        run: Arc::new(move |_peer, rw| {
            let vecs = vecs.clone();
            let recv_tx = recv_tx.clone();
            let done = done.clone();
            Box::pin(async move {
                let rw2 = Arc::clone(&rw);
                let n = vecs.len();
                let reader = tokio::spawn(async move {
                    for _ in 0..n {
                        let Ok(mut msg) = rw2.read_msg().await else {
                            return;
                        };
                        let _ = recv_tx.send((msg.code, msg.read_all().to_vec()));
                    }
                });
                for v in &vecs {
                    rw.write_msg(Msg::from_bytes(v.code, decode_hex(&v.rlp_hex).unwrap()))
                        .await?;
                }
                let _ = reader.await;
                done.cancelled().await;
                Ok(())
            })
        }),
    }
}

async fn expect_all(rx: &mut mpsc::UnboundedReceiver<(u64, Vec<u8>)>, vecs: &[V], who: &str) {
    for v in vecs {
        let (code, payload) = tokio::time::timeout(Duration::from_secs(15), rx.recv())
            .await
            .unwrap_or_else(|_| panic!("{who}: timeout waiting for {}", v.name))
            .expect("channel");
        assert_eq!(code, v.code, "{who}: code mismatch for {}", v.name);
        assert_eq!(
            payload,
            decode_hex(&v.rlp_hex).unwrap(),
            "{who}: payload mismatch for {}",
            v.name
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zenon_backends_exchange_all_9_oracle_messages_both_directions() {
    let vecs = vectors();
    let done = CancellationToken::new();
    let (a_tx, mut a_rx) = mpsc::unbounded_channel();
    let (b_tx, mut b_rx) = mpsc::unbounded_channel();
    let key_a = generate_key();
    let key_b = generate_key();

    let srv_a = ModernBackend::new(ModernBackendConfig {
        private_key: Some(key_a.clone()),
        name: "p2p-a-node-a".to_owned(),
        max_peers: 8,
        listen_addr: "127.0.0.1:0".to_owned(),
        no_dial: true,
        discovery: true,
        protocols: vec![oracle_proto(vecs.clone(), a_tx, done.clone())],
        ..Default::default()
    });
    srv_a.start_server().await.expect("start A");
    let ma = format!(
        "{}/p2p/{}",
        srv_a.listen_multiaddrs()[0],
        srv_a.local_peer_id().unwrap()
    );
    let srv_b = ModernBackend::new(ModernBackendConfig {
        private_key: Some(key_b.clone()),
        name: "p2p-a-node-b".to_owned(),
        max_peers: 8,
        listen_addr: "127.0.0.1:0".to_owned(),
        discovery: true,
        bootstrap_peers: parse_bootstrap_peers(&[ma]).unwrap(),
        protocols: vec![oracle_proto(vecs.clone(), b_tx, done.clone())],
        ..Default::default()
    });
    srv_b.start_server().await.expect("start B");

    expect_all(&mut a_rx, &vecs, "A received from B").await;
    expect_all(&mut b_rx, &vecs, "B received from A").await;
    assert_eq!(
        srv_a.peers()[0].id(),
        pubkey_to_node_id(key_b.verifying_key())
    );
    assert_eq!(
        srv_b.peers()[0].id(),
        pubkey_to_node_id(key_a.verifying_key())
    );
    assert_eq!(srv_a.peers()[0].name(), "p2p-a-node-b");
    assert_eq!(srv_b.peers()[0].name(), "p2p-a-node-a");

    done.cancel();
    tokio::time::timeout(Duration::from_secs(10), srv_b.stop_server())
        .await
        .expect("stop B");
    tokio::time::timeout(Duration::from_secs(10), srv_a.stop_server())
        .await
        .expect("stop A");
}
