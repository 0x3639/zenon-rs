//! Live loopback in-process 2-way interop tests between hand-rolled `P2P-A`
//! (`zenon_p2p::modern`) and `rust-libp2p` (`libp2p 0.54` + `libp2p-stream`).
//!
//! Verifies in BOTH directions (P2P-A -> rust-libp2p AND rust-libp2p -> P2P-A):
//! - Secp256k1 AND Ed25519 Noise XX (`Noise_XX_25519_ChaChaPoly_SHA256`) peer identities
//! - Exact multihash `PeerId` parity (`ModernPeerId::as_bytes() == libp2p::PeerId::to_bytes()`)
//! - `/ipfs/id/1.0.0` Identify exchange
//! - `/ipfs/ping/1.0.0` 32-byte echo ping
//! - `/znn/kad/1.0.0` Kademlia `FIND_NODE` RPC
//! - `/znn/eth/1` Zenon `[be_u32(code) || be_u32(len) || RLP]` transfer with `> 256 KiB` (`512 KiB`)
//!   bidirectional payloads proving Yamux `WindowUpdate` flow control avoids the `256 KiB` deadlock.

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::time::Duration;

use libp2p::futures::{AsyncReadExt as _, AsyncWriteExt as _, StreamExt as _};
use libp2p::identity::Keypair as Libp2pKeypair;
use libp2p::multiaddr::Protocol as MaProto;
use libp2p::swarm::{NetworkBehaviour, SwarmEvent};
use libp2p::{
    identify, kad, noise, ping, tcp, yamux, Multiaddr, PeerId, StreamProtocol, SwarmBuilder,
};
use zenon_common::rlp;
use zenon_p2p::modern::noise::{ModernIdentity, ModernPeerId};
use zenon_p2p::modern::protocols::{
    encode_tcp_multiaddr, ETH_PROTOCOL_ID, KAD_PROTOCOL_ID, ZENON_IDENTIFY_PROTOCOL_VERSION,
    ZENON_P2P_A_AGENT_VERSION,
};
use zenon_p2p::modern::{ModernConfig, ModernServer};

#[derive(NetworkBehaviour)]
struct InteropBehaviour {
    stream: libp2p_stream::Behaviour,
    identify: identify::Behaviour,
    ping: ping::Behaviour,
    kad: kad::Behaviour<kad::store::MemoryStore>,
}

fn build_libp2p_swarm(keypair: Libp2pKeypair) -> libp2p::Swarm<InteropBehaviour> {
    let local_peer_id = PeerId::from(keypair.public());
    SwarmBuilder::with_existing_identity(keypair)
        .with_tokio()
        .with_tcp(
            tcp::Config::default().nodelay(true),
            noise::Config::new,
            yamux::Config::default,
        )
        .expect("build tcp/noise/yamux transport")
        .with_behaviour(|key| {
            let stream = libp2p_stream::Behaviour::new();
            let identify = identify::Behaviour::new(
                identify::Config::new(ZENON_IDENTIFY_PROTOCOL_VERSION.to_owned(), key.public())
                    .with_agent_version("rust-libp2p-ref".to_owned()),
            );
            let ping =
                ping::Behaviour::new(ping::Config::new().with_interval(Duration::from_millis(200)));
            let mut kcfg = kad::Config::new(StreamProtocol::new(KAD_PROTOCOL_ID));
            kcfg.set_kbucket_inserts(kad::BucketInserts::OnConnected);
            let store = kad::store::MemoryStore::new(local_peer_id);
            let mut kad = kad::Behaviour::with_config(local_peer_id, store, kcfg);
            kad.set_mode(Some(kad::Mode::Server));
            InteropBehaviour {
                stream,
                identify,
                ping,
                kad,
            }
        })
        .expect("build behaviour")
        .with_swarm_config(|cfg| cfg.with_idle_connection_timeout(Duration::from_secs(30)))
        .build()
}

fn multiaddr_to_socket_addr(ma: &Multiaddr) -> Option<SocketAddr> {
    let mut ip = None;
    let mut port = None;
    for proto in ma.iter() {
        match proto {
            MaProto::Ip4(v4) => ip = Some(std::net::IpAddr::V4(v4)),
            MaProto::Ip6(v6) => ip = Some(std::net::IpAddr::V6(v6)),
            MaProto::Tcp(p) => port = Some(p),
            _ => {}
        }
    }
    Some(SocketAddr::new(ip?, port?))
}

fn socket_addr_to_multiaddr(addr: SocketAddr) -> Multiaddr {
    let mut ma = Multiaddr::empty();
    match addr.ip() {
        std::net::IpAddr::V4(v4) => ma.push(MaProto::Ip4(v4)),
        std::net::IpAddr::V6(v6) => ma.push(MaProto::Ip6(v6)),
    }
    ma.push(MaProto::Tcp(addr.port()));
    ma
}

async fn write_eth_frame_fut<W: libp2p::futures::AsyncWrite + Unpin>(
    w: &mut W,
    code: u32,
    payload: &[u8],
) {
    let mut hdr = [0u8; 8];
    hdr[0..4].copy_from_slice(&code.to_be_bytes());
    hdr[4..8].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    w.write_all(&hdr).await.unwrap();
    w.write_all(payload).await.unwrap();
    w.flush().await.unwrap();
}

async fn read_eth_frame_fut<R: libp2p::futures::AsyncRead + Unpin>(r: &mut R) -> (u32, Vec<u8>) {
    let mut hdr = [0u8; 8];
    r.read_exact(&mut hdr).await.unwrap();
    let code = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let len = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await.unwrap();
    (code, buf)
}

/// Runs full `P2P-A (dialer)` -> `rust-libp2p (listener)` interop for a given identity pair.
async fn run_p2p_a_dials_rust_libp2p(
    p2p_a_identity: ModernIdentity,
    libp2p_keypair: Libp2pKeypair,
) {
    let mut swarm = build_libp2p_swarm(libp2p_keypair.clone());
    let libp2p_peer_id = *swarm.local_peer_id();
    let expected_remote_pid = ModernPeerId::from_bytes(libp2p_peer_id.to_bytes()).unwrap();

    // Seed a known peer in rust-libp2p's Kademlia routing table for FIND_NODE verification.
    let seeded_peer_id = Libp2pKeypair::generate_ed25519().public().to_peer_id();
    let seeded_ma: Multiaddr = "/ip4/127.0.0.1/tcp/45123".parse().unwrap();
    swarm
        .behaviour_mut()
        .kad
        .add_address(&seeded_peer_id, seeded_ma);

    let mut incoming_eth = swarm
        .behaviour_mut()
        .stream
        .new_control()
        .accept(StreamProtocol::new(ETH_PROTOCOL_ID))
        .expect("accept /znn/eth/1");

    swarm
        .listen_on("/ip4/127.0.0.1/tcp/0".parse().unwrap())
        .expect("listen");

    // Wait for listen address.
    let listen_addr = loop {
        if let SwarmEvent::NewListenAddr { address, .. } = swarm.select_next_some().await {
            if let Some(sa) = multiaddr_to_socket_addr(&address) {
                break sa;
            }
        }
    };

    // Drive rust-libp2p Swarm in background.
    let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<()>();
    let swarm_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut done_rx => break,
                _ = swarm.select_next_some() => {}
            }
        }
    });

    // Echo handler on rust-libp2p `/znn/eth/1` verifying >256 KiB payload arrival & echo.
    let eth_echo_task = tokio::spawn(async move {
        let (_peer, mut stream) = incoming_eth
            .next()
            .await
            .expect("rust-libp2p accepted /znn/eth/1 stream");
        let (code, payload) = read_eth_frame_fut(&mut stream).await;
        assert_eq!(code, 0x11);
        write_eth_frame_fut(&mut stream, 0x12, &payload).await;
        stream.close().await.unwrap();
    });

    let client = ModernServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        p2p_a_identity,
        ModernConfig::default(),
    )
    .await
    .unwrap();

    // 1. Multistream + Noise XX + Yamux dial.
    let session = client
        .dial(listen_addr, Some(&expected_remote_pid))
        .await
        .expect("P2P-A dial rust-libp2p");
    assert_eq!(
        session.remote_peer_id().as_bytes(),
        libp2p_peer_id.to_bytes()
    );

    // 2. `/ipfs/id/1.0.0` Identify.
    let id_info = tokio::time::timeout(Duration::from_secs(5), session.identify())
        .await
        .expect("identify timeout")
        .expect("identify ok");
    assert_eq!(id_info.protocol_version, ZENON_IDENTIFY_PROTOCOL_VERSION);
    assert_eq!(id_info.agent_version, "rust-libp2p-ref");
    assert_eq!(
        id_info.decode_public_key().unwrap().to_peer_id(),
        expected_remote_pid
    );
    assert!(id_info.protocols.iter().any(|p| p == KAD_PROTOCOL_ID));
    assert!(id_info.protocols.iter().any(|p| p == ETH_PROTOCOL_ID));

    // 3. `/ipfs/ping/1.0.0` Ping.
    let rtt = tokio::time::timeout(Duration::from_secs(5), session.ping())
        .await
        .expect("ping timeout")
        .expect("ping ok");
    assert!(rtt < Duration::from_secs(5));

    // 4. `/znn/kad/1.0.0` FIND_NODE.
    let closer = tokio::time::timeout(
        Duration::from_secs(5),
        session.find_node(&seeded_peer_id.to_bytes()),
    )
    .await
    .expect("kad timeout")
    .expect("kad find_node ok");
    let expected_seeded_pid = ModernPeerId::from_bytes(seeded_peer_id.to_bytes()).unwrap();
    assert!(
        closer.iter().any(|p| p.peer_id == expected_seeded_pid),
        "rust-libp2p FIND_NODE response did not include seeded peer"
    );

    // 5. `/znn/eth/1` > 256 KiB (512 KiB RLP-encoded bytes) bidirectional roundtrip proving
    // Yamux WindowUpdate flow control interop with rust-libp2p.
    let raw_512k: Vec<u8> = (0..(512 * 1024)).map(|i| (i * 29 + 11) as u8).collect();
    let mut rlp_payload = Vec::with_capacity(raw_512k.len() + 8);
    rlp::encode_bytes(&raw_512k, &mut rlp_payload);
    assert!(rlp_payload.len() > 256 * 1024);

    let mut eth = session.open_eth_stream().await.expect("open /znn/eth/1");
    tokio::time::timeout(Duration::from_secs(10), async {
        eth.write_msg(0x11, &rlp_payload).await.unwrap();
        let (reply_code, reply_payload) = eth.read_msg().await.unwrap();
        assert_eq!(reply_code, 0x12);
        assert_eq!(reply_payload, rlp_payload);
        let mut slice = reply_payload.as_slice();
        let decoded = rlp::decode_bytes(&mut slice).unwrap();
        assert_eq!(decoded, raw_512k.as_slice());
        eth.shutdown().await.unwrap();
    })
    .await
    .expect("/znn/eth/1 >256 KiB roundtrip timeout");

    eth_echo_task.await.unwrap();
    session.close().await;
    client.stop().await;
    let _ = done_tx.send(());
    let _ = swarm_task.await;
}

/// Runs full `rust-libp2p (dialer)` -> `P2P-A (listener)` interop for a given identity pair.
async fn run_rust_libp2p_dials_p2p_a(
    p2p_a_identity: ModernIdentity,
    libp2p_keypair: Libp2pKeypair,
) {
    let server = ModernServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        p2p_a_identity,
        ModernConfig::default(),
    )
    .await
    .unwrap();
    let p2p_a_peer_id = PeerId::from_bytes(server.local_peer_id().as_bytes())
        .expect("P2P-A ModernPeerId must decode as canonical libp2p::PeerId");

    // Bind a real second P2P-A node and seed it inside server #1's Kademlia routing table so
    // rust-libp2p discovers it via FIND_NODE, dials it, and returns it in GetClosestPeersOk!
    let seeded_id = ModernIdentity::generate_secp256k1().unwrap();
    let seeded_server = ModernServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        seeded_id,
        ModernConfig::default(),
    )
    .await
    .unwrap();
    let seeded_pid = seeded_server.local_peer_id().clone();
    let seeded_lp2p_pid = PeerId::from_bytes(seeded_pid.as_bytes()).unwrap();
    server.add_kad_peer(
        seeded_pid.clone(),
        vec![encode_tcp_multiaddr(seeded_server.listen_addr())],
    );

    let mut swarm = build_libp2p_swarm(libp2p_keypair);
    let stream_ctrl = swarm.behaviour_mut().stream.new_control();

    let dial_ma = socket_addr_to_multiaddr(server.listen_addr());
    swarm.dial(dial_ma).expect("rust-libp2p dial P2P-A");

    // Echo handler on P2P-A `/znn/eth/1` verifying >256 KiB bidirectional Yamux flow control.
    let raw_512k: Vec<u8> = (0..(512 * 1024)).map(|i| (i * 37 + 19) as u8).collect();
    let mut rlp_payload = Vec::with_capacity(raw_512k.len() + 8);
    rlp::encode_bytes(&raw_512k, &mut rlp_payload);
    let expected_rlp = rlp_payload.clone();

    let eth_server_task = tokio::spawn(async move {
        let mut inc = server
            .accept_eth_stream()
            .await
            .expect("P2P-A accepted /znn/eth/1 from rust-libp2p");
        let (code, data) = inc.stream.read_msg().await.unwrap();
        assert_eq!(code, 0x21);
        assert_eq!(data, expected_rlp);
        inc.stream.write_msg(0x22, &data).await.unwrap();
        inc.stream.shutdown().await.unwrap();
        server
    });

    let mut got_identify = false;
    let mut got_ping = false;
    let mut got_kad = false;
    let mut kad_started = false;
    let mut eth_started = false;
    let (eth_done_tx, mut eth_done_rx) = tokio::sync::oneshot::channel::<()>();
    let mut eth_done = false;
    let mut eth_done_tx_opt = Some(eth_done_tx);

    let res = tokio::time::timeout(Duration::from_secs(5), async {
        while !(got_identify && got_ping && got_kad && eth_done) {
            tokio::select! {
                _ = &mut eth_done_rx, if !eth_done => {
                    eth_done = true;
                }
                ev = swarm.select_next_some() => {
                    match ev {
                        SwarmEvent::ConnectionEstablished { peer_id, .. } => {
                            assert!(
                                peer_id == p2p_a_peer_id || peer_id == seeded_lp2p_pid,
                                "unexpected peer connected: {peer_id}"
                            );
                            if peer_id == p2p_a_peer_id && !eth_started {
                                eth_started = true;
                                let mut ctrl = stream_ctrl.clone();
                                let payload_out = rlp_payload.clone();
                                let tx = eth_done_tx_opt.take().unwrap();
                                tokio::spawn(async move {
                                    let mut stream = ctrl
                                        .open_stream(peer_id, StreamProtocol::new(ETH_PROTOCOL_ID))
                                        .await
                                        .expect("rust-libp2p open /znn/eth/1 to P2P-A");
                                    write_eth_frame_fut(&mut stream, 0x21, &payload_out).await;
                                    let (rc, rdata) = read_eth_frame_fut(&mut stream).await;
                                    assert_eq!(rc, 0x22);
                                    assert_eq!(rdata, payload_out);
                                    stream.close().await.unwrap();
                                    let _ = tx.send(());
                                });
                            }
                        }
                        SwarmEvent::Behaviour(InteropBehaviourEvent::Identify(
                            identify::Event::Received { peer_id, info, .. },
                        )) => {
                            if peer_id == p2p_a_peer_id {
                                assert_eq!(info.protocol_version, ZENON_IDENTIFY_PROTOCOL_VERSION);
                                assert_eq!(info.agent_version, ZENON_P2P_A_AGENT_VERSION);
                                got_identify = true;
                                if !kad_started {
                                    kad_started = true;
                                    swarm.behaviour_mut().kad.add_address(
                                        &p2p_a_peer_id,
                                        socket_addr_to_multiaddr(
                                            multiaddr_to_socket_addr(&info.listen_addrs[0])
                                                .unwrap(),
                                        ),
                                    );
                                    swarm.behaviour_mut().kad.get_closest_peers(seeded_lp2p_pid);
                                }
                            }
                        }
                        SwarmEvent::Behaviour(InteropBehaviourEvent::Ping(ping::Event {
                            peer,
                            result: Ok(_),
                            ..
                        })) if peer == p2p_a_peer_id => {
                            got_ping = true;
                        }
                        SwarmEvent::Behaviour(InteropBehaviourEvent::Kad(
                            kad::Event::OutboundQueryProgressed {
                                result: kad::QueryResult::GetClosestPeers(Ok(ok)),
                                ..
                            },
                        )) if ok.peers.iter().any(|p| p.peer_id == seeded_lp2p_pid) => {
                            got_kad = true;
                        }
                        _ => {}
                    }
                }
            }
        }
    })
    .await;
    assert!(
        res.is_ok(),
        "rust-libp2p -> P2P-A timed out: got_identify={got_identify} got_ping={got_ping} got_kad={got_kad} eth_done={eth_done}"
    );

    let server = eth_server_task.await.unwrap();
    server.stop().await;
    seeded_server.stop().await;
}

#[tokio::test]
async fn p2p_a_dials_rust_libp2p_secp256k1() {
    let p2p_a_id = ModernIdentity::generate_secp256k1().unwrap();
    let lp2p_kp = Libp2pKeypair::generate_secp256k1();
    run_p2p_a_dials_rust_libp2p(p2p_a_id, lp2p_kp).await;
}

#[tokio::test]
async fn p2p_a_dials_rust_libp2p_ed25519() {
    let p2p_a_id = ModernIdentity::generate_ed25519().unwrap();
    let lp2p_kp = Libp2pKeypair::generate_ed25519();
    run_p2p_a_dials_rust_libp2p(p2p_a_id, lp2p_kp).await;
}

#[tokio::test]
async fn rust_libp2p_dials_p2p_a_secp256k1() {
    let p2p_a_id = ModernIdentity::generate_secp256k1().unwrap();
    let lp2p_kp = Libp2pKeypair::generate_secp256k1();
    run_rust_libp2p_dials_p2p_a(p2p_a_id, lp2p_kp).await;
}

#[tokio::test]
async fn rust_libp2p_dials_p2p_a_ed25519() {
    let p2p_a_id = ModernIdentity::generate_ed25519().unwrap();
    let lp2p_kp = Libp2pKeypair::generate_ed25519();
    run_rust_libp2p_dials_p2p_a(p2p_a_id, lp2p_kp).await;
}
