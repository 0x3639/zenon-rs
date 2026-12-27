//! There is one dial to a peer at a time, at every address that we know, for all who want to reach it
//! (go-libp2p `dialSync`, `dialWorker`, `Swarm.addrsForDial`).

use super::dial_hints::unreachable;
use super::*;
use crate::modern::dialer::{dial_together, Target, DIALS};
use crate::modern::protocols::encode_tcp_multiaddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::AsyncWriteExt;

/// Takes connections and says nothing.
async fn silent() -> (tokio::net::TcpListener, Multiaddr) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = socket_to_multiaddr(listener.local_addr().unwrap());
    (listener, at)
}

fn soon() -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs(3)
}

fn with_dht() -> ModernBackendConfig {
    ModernBackendConfig {
        discovery: true,
        ..quiet(4)
    }
}

/// Whether whoever has connected hangs up.
async fn hangs_up(mut tcp: tokio::net::TcpStream) -> bool {
    let mut said = Vec::new();
    let end = tokio::io::AsyncReadExt::read_to_end(&mut tcp, &mut said);
    let end = tokio::time::timeout(Duration::from_secs(2), end).await;
    end.is_ok()
}

/// A dial is told of one address, but uses those too that the DHT or a peer itself has told us.
#[tokio::test]
async fn a_dial_tries_every_address_we_know() {
    let srv = start_node(quiet(4)).await;
    let raw = RawHost::new().await;
    let server = &srv.handles.read().clone().unwrap().transport.server;
    server.heard_of(&raw.pid, &[raw.info().addrs[0].to_vec()]);
    let transport = &srv.handles.read().clone().unwrap().transport;
    let stale = unreachable(raw.pid.clone());
    transport.connect(&stale, soon()).await.unwrap();
    srv.stop_server().await;
}

/// The address book has only so many of each peer, and those that the peer itself has told us stay.
/// The one that we are to dial is dialed all the same.
#[tokio::test]
async fn a_dial_tries_the_given_address_even_if_the_book_is_full() {
    let srv = start_node(quiet(4)).await;
    let raw = RawHost::new().await;
    let transport = &srv.handles.read().clone().unwrap().transport;
    let own: Vec<Vec<u8>> = (0..16)
        .map(|_| unreachable(raw.pid.clone()).addrs[0].to_vec())
        .collect();
    let mut book = transport.server.shared.addr_book.lock();
    book.identified(&raw.pid, &own, false, Instant::now());
    drop(book);
    transport.connect(&raw.info(), soon()).await.unwrap();
    srv.stop_server().await;
}

/// A dial that hangs at an old address does not keep a later one with the right address waiting, and
/// succeeds with it.
#[tokio::test]
async fn a_later_dial_brings_its_addresses_along() {
    let srv = start_node(quiet(4)).await;
    let raw = RawHost::new().await;
    let (old, at) = silent().await;
    let transport = Arc::clone(&srv.handles.read().clone().unwrap().transport);
    let first = tokio::spawn({
        let transport = Arc::clone(&transport);
        let (id, addrs) = (raw.pid.clone(), vec![at]);
        async move { transport.connect(&AddrInfo { id, addrs }, soon()).await }
    });
    let (hanging, _) = old.accept().await.unwrap();
    transport.connect(&raw.info(), soon()).await.unwrap();
    first.await.unwrap().unwrap();
    assert!(hangs_up(hanging).await);
    assert_eq!(transport.server.sessions(&raw.pid).len(), 1);
    srv.stop_server().await;
}

/// A dial that has nothing left to try looks for what others have brought before it gives up.
#[tokio::test]
async fn a_dial_does_not_end_while_others_bring_addresses() {
    let [node, target] = [RawHost::new().await, RawHost::new().await].map(|raw| raw.host);
    let id = target.local_peer_id();
    let mut alone = dial_together(&node.shared, id, Vec::new());
    alone.changed().await.unwrap();
    let outcome = alone.borrow().clone().unwrap();
    assert!(matches!(*outcome.unwrap_err(), ModernError::NoAddress));

    let mut first = dial_together(&node.shared, id, Vec::new());
    let at = Target::At(target.listen_addr());
    let second = dial_together(&node.shared, id, vec![at]);
    first.changed().await.unwrap();
    assert!(first.same_channel(&second));
    let outcome = second.borrow().clone().unwrap();
    outcome.unwrap();
    assert!(node.shared.dials.lock().is_empty());
}

/// Whoever tells us of a peer may give a name for it that takes long to look up. The other addresses
/// do not wait for that.
#[test]
fn a_dial_does_not_wait_for_names() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    // Names are looked up on this thread.
    let (over, busy) = std::sync::mpsc::channel::<()>();
    runtime.spawn_blocking(move || busy.recv());
    runtime.block_on(async {
        let [node, target] = [RawHost::new().await, RawHost::new().await].map(|raw| raw.host);
        let id = target.local_peer_id();
        let name: Multiaddr = "/dns4/localhost/tcp/9".parse().unwrap();
        node.heard_of(id, &[encode_tcp_multiaddr(target.listen_addr())]);
        node.connect(id, &[name.to_vec()], soon()).await.unwrap();
    });
    drop(over);
}

/// Anybody may name addresses for a peer that stands in the configuration, slow names and more
/// addresses than are dialed at once, all at places that take the connection and say nothing. The
/// node gets to the peer where the configuration says all the same, whether others say that too or not.
#[test]
fn nobody_keeps_us_from_a_configured_peer() {
    for (named, known, all_busy) in [
        (false, true, false),
        (true, false, false),
        (true, true, false),
        (true, true, true),
    ] {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let (over, busy) = std::sync::mpsc::channel::<()>();
        runtime.block_on(async {
            let mut listeners = Vec::new();
            for _ in 0..16 {
                listeners.push(silent().await);
            }
            let port =
                |silent: &(tokio::net::TcpListener, _)| silent.0.local_addr().unwrap().port();
            listeners.sort_by_key(port);
            // Lower ports are dialed first.
            let peer = loop {
                let peer = RawHost::new().await;
                if peer.host.listen_addr().port() > port(&listeners[7]) {
                    break peer;
                }
            };
            let port = peer.host.listen_addr().port();
            // Numbers are looked up without the thread that names wait for.
            let at = if named { "dns4" } else { "ip4" };
            let info = AddrInfo {
                id: peer.pid.clone(),
                addrs: vec![format!("/{at}/127.0.0.1/tcp/{port}").parse().unwrap()],
            };
            let config = ModernBackendConfig {
                bootstrap_peers: vec![info.clone()],
                ..quiet(4)
            };
            let srv = start_node(config).await;
            tokio::task::spawn_blocking(move || busy.recv());

            let transport = &srv.handles.read().clone().unwrap().transport;
            let shared = &transport.server.shared;
            let others = listeners[..8].iter().map(|(_, at)| at.to_vec());
            let mut others: Vec<Vec<u8>> = others.collect();
            for port in 1..5 {
                let slow: Multiaddr = format!("/dns4/localhost/tcp/{port}").parse().unwrap();
                others.push(slow.to_vec());
            }
            if known {
                others.push(encode_tcp_multiaddr(peer.host.listen_addr()));
            }
            transport.server.heard_of(&peer.pid, &others);
            // The name is known when the others are being dialed, or wait for dials to other peers.
            let slot = &shared.configured[&peer.pid][0].1;
            let slot = slot.acquire().await.unwrap();
            let busy = if all_busy { DIALS } else { 0 };
            let busy = shared.dial_slots.acquire_many(busy as u32).await;
            let others_come_first = async {
                let open = || shared.conn_limiter.open_with_peer(&peer.pid);
                if named && !all_busy {
                    eventually("others are being dialed", || open() >= 4).await;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                drop(slot);
            };
            let dialed = transport.connect(&info, soon());
            let (dialed, ()) = tokio::join!(dialed, others_come_first);
            assert!(dialed.is_ok(), "{named} {known} {all_busy}: {dialed:?}");
            drop(busy);
            srv.stop_server().await;
        });
        drop(over);
    }
}

/// Nor does a stop, whoever wants to reach the peer.
#[test]
fn a_stop_does_not_wait_for_names() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (over, busy) = std::sync::mpsc::channel::<()>();
    runtime.block_on(async {
        let srv = start_node(with_dht()).await;
        tokio::task::spawn_blocking(move || busy.recv());
        let server = Arc::clone(&srv.handles.read().clone().unwrap().transport.server);
        let addrs: Vec<Multiaddr> = vec!["/dns4/localhost/tcp/9".parse().unwrap()];
        let [dialed, asked] = [(); 2].map(|()| peer_id_from_ecdsa(&generate_key()));
        server.add_kad_peer(asked, vec![addrs[0].to_vec()]);
        let lookup = tokio::spawn(async move { server.kad_lookup(b"key").await });
        assert!(srv.dial_auto(AddrInfo { id: dialed, addrs }));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!lookup.is_finished() && !srv.peer_mu.read().dialing.is_empty());

        let stop = async {
            srv.stop_server().await;
            lookup.await.unwrap()
        };
        let stop = tokio::time::timeout(Duration::from_secs(4), stop);
        stop.await.expect("both have ended");
    });
    drop(over);
}

/// The one who has waited longest may give up. The dial goes on as long as anybody waits for it, and
/// no longer.
#[tokio::test]
async fn a_dial_ends_with_the_last_who_waits_for_it() {
    let srv = start_node(quiet(4)).await;
    let peer = RawHost::new().await.pid.clone();
    let (listener, at) = silent().await;
    let transport = Arc::clone(&srv.handles.read().clone().unwrap().transport);
    let dial = || {
        let transport = Arc::clone(&transport);
        let info = AddrInfo {
            id: peer.clone(),
            addrs: vec![at.clone()],
        };
        tokio::spawn(async move { transport.connect(&info, soon()).await })
    };
    let first = dial();
    let (tcp, _) = listener.accept().await.unwrap();
    let second = dial();
    let accept = |limit| tokio::time::timeout(Duration::from_millis(limit), listener.accept());
    assert!(accept(200).await.is_err(), "one dial for both");
    first.abort();
    let mut end = Box::pin(hangs_up(tcp));
    let early = tokio::time::timeout(Duration::from_millis(200), &mut end).await;
    assert!(early.is_err(), "the other one still waits");
    second.abort();
    assert!(end.await);
    // Who comes later has a dial of their own.
    let third = dial();
    assert!(accept(3000).await.is_ok());
    third.abort();
    srv.stop_server().await;
}

/// The DHT and the dial loop often want to reach the same peer at the same time.
#[tokio::test]
async fn a_lookup_and_a_dial_share_one_connection() {
    let srv = start_node(with_dht()).await;
    let raw = RawHost::new().await;
    let transport = Arc::clone(&srv.handles.read().clone().unwrap().transport);
    let server = &transport.server;
    server.add_kad_peer(raw.pid.clone(), vec![raw.info().addrs[0].to_vec()]);
    let info = raw.info();
    let (dialed, found) = tokio::join!(
        transport.connect(&info, soon()),
        server.kad_lookup(raw.pid.as_bytes())
    );
    dialed.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(server.sessions(&raw.pid).len(), 1);
    srv.stop_server().await;
}

/// The Kademlia peer of a `/dns4` address is asked like others.
#[tokio::test]
async fn a_lookup_resolves_names() {
    let srv = start_node(with_dht()).await;
    let raw = RawHost::new().await;
    let server = &srv.handles.read().clone().unwrap().transport.server;
    let port = raw.host.listen_addr().port();
    let at: Multiaddr = format!("/dns4/localhost/tcp/{port}").parse().unwrap();
    server.add_kad_peer(raw.pid.clone(), vec![at.to_vec()]);
    assert_eq!(server.kad_lookup(raw.pid.as_bytes()).await.len(), 1);
    srv.stop_server().await;
}

/// A lookup does not dial a peer again that has just failed (`DialBackoff`), until it connects to us or
/// is wanted: v1 forgets the failures before each dial of its own (`dialAddrInfoClaimed`).
#[tokio::test]
async fn a_lookup_leaves_those_alone_that_have_just_failed() {
    let srv = start_node(with_dht()).await;
    let raw = RawHost::new().await;
    let transport = Arc::clone(&srv.handles.read().clone().unwrap().transport);
    let server = &transport.server;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let info = AddrInfo {
        id: raw.pid.clone(),
        addrs: vec![socket_to_multiaddr(at)],
    };
    let dials = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&dials);
    // The connections stay open here. If they did not, the next one would come from the same port, and
    // the system may take it for the old one.
    let somebody_else = tokio::spawn(async move {
        let mut open = Vec::new();
        loop {
            let (mut tcp, _) = listener.accept().await.unwrap();
            seen.fetch_add(1, Ordering::SeqCst);
            // The dial reads two messages before it judges them.
            tcp.write_all(b"\x03hi\n\x03no\n").await.unwrap();
            open.push(tcp);
        }
    });
    let dialed = async |lookup: bool| {
        let before = dials.load(Ordering::SeqCst);
        if lookup {
            server.add_kad_peer(info.id.clone(), vec![info.addrs[0].to_vec()]);
            assert!(server.kad_lookup(b"any key").await.is_empty());
            assert!(server.kad_peers().is_empty());
        } else {
            assert!(transport.connect(&info, soon()).await.is_err());
        }
        dials.load(Ordering::SeqCst) > before
    };
    assert!(dialed(true).await);
    assert!(!dialed(true).await);
    assert!(dialed(false).await);
    assert!(dialed(false).await);
    assert!(!dialed(true).await);

    let held = || {
        let backoff = server.shared.dial_backoff.lock();
        backoff.holds(&raw.pid, &at, Instant::now())
    };
    assert!(held());
    let id = server.local_peer_id();
    raw.host.dial(server.listen_addr(), Some(id)).await.unwrap();
    eventually("the peer is there", || server.is_connected(&raw.pid)).await;
    assert!(!held());
    somebody_else.abort();
    srv.stop_server().await;
}

/// Who wants to reach a peer joins a lookup's dial that has left an address out, and it is dialed then
/// (`dialWorker.dispatchError`).
#[tokio::test]
async fn an_address_that_a_lookup_leaves_out_can_be_dialed_with_it() {
    let srv = start_node(quiet(4)).await;
    let raw = RawHost::new().await;
    let transport = Arc::clone(&srv.handles.read().clone().unwrap().transport);
    let mut backoff = transport.server.shared.dial_backoff.lock();
    backoff.failed(&raw.pid, raw.host.listen_addr(), Instant::now());
    drop(backoff);
    let (other, at) = silent().await;
    let lookup = tokio::spawn({
        let (server, id) = (Arc::clone(&transport.server), raw.pid.clone());
        let both = [raw.info().addrs[0].to_vec(), at.to_vec()];
        async move { server.connect(&id, &both, soon()).await.map(drop) }
    });
    let _hanging = other.accept().await.unwrap();
    assert!(!transport.is_connected(&raw.pid));
    transport.connect(&raw.info(), soon()).await.unwrap();
    lookup.await.unwrap().unwrap();
    srv.stop_server().await;
}
