//! A server that has stopped no longer has its port (`Libp2pServer.Stop` closes the host before it
//! returns).

use std::future::Future as _;
use std::task::Poll;

use super::*;

fn node_at(listen_addr: &str) -> Arc<ModernBackend> {
    ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        listen_addr: listen_addr.to_owned(),
        ..quiet(4)
    })
}

fn port_is_free(addr: SocketAddr) {
    std::net::TcpListener::bind(addr).expect("the port is free");
}

/// On one thread nothing else runs between the return of `stop` and the next line.
#[tokio::test]
async fn the_transport_closes_its_listener_before_stop_returns() {
    let any = "127.0.0.1:0".parse().unwrap();
    let identity = ecdsa_to_modern_identity(&generate_key());
    let server = ModernServer::bind(any, identity, ModernConfig::default());
    let server = server.await.unwrap();
    server.stop().await;
    port_is_free(server.listen_addr());
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_port_is_used_again_right_after_each_stop() {
    let mut listen_addr = "127.0.0.1:0".to_owned();
    for run in 0..100 {
        let srv = node_at(&listen_addr);
        let started = srv.start_server().await;
        started.unwrap_or_else(|err| panic!("run {run}: {err}"));
        listen_addr = listener_of(&srv).to_string();
        srv.stop_server().await;
        assert!(srv.handles.read().is_none(), "run {run}");
    }
}

fn listener_of(srv: &ModernBackend) -> SocketAddr {
    let handles = srv.handles.read();
    handles.as_ref().unwrap().transport.server.listen_addr()
}

/// The switcher stops each server that did not start, however far it got.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_cleans_up_after_a_start_that_broke_off() {
    let srv = node_at("127.0.0.1:0");
    *srv.test_start_hook.write() = Some(Arc::new(|| panic!("injected panic")));
    let starting = Arc::clone(&srv);
    let started = tokio::spawn(async move { starting.start_server().await });
    assert!(started.await.unwrap_err().is_panic());
    assert!(!srv.is_running());
    let addr = listener_of(&srv);
    srv.stop_server().await;
    assert!(srv.handles.read().is_none());
    port_is_free(addr);

    *srv.test_start_hook.write() = None;
    srv.start_server().await.unwrap();
    srv.stop_server().await;
}

/// A start that is dropped where it waits, which is for the lock, leaves nothing. Nor can one be
/// dropped half way, as it waits for nothing else.
#[tokio::test]
async fn stop_cleans_up_after_a_start_that_was_dropped() {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = free.local_addr().unwrap();
    drop(free);
    let srv = node_at(&addr.to_string());
    let taken = srv.lock.lock().await;
    let waited = tokio::time::timeout(Duration::from_millis(50), srv.start_server()).await;
    assert!(waited.is_err());
    drop(taken);
    srv.stop_server().await;
    port_is_free(addr);

    let mut start = std::pin::pin!(srv.start_server());
    let started = std::future::poll_fn(|cx| Poll::Ready(start.as_mut().poll(cx))).await;
    let Poll::Ready(started) = started else {
        panic!("waits for something else");
    };
    started.unwrap();
    srv.stop_server().await;
    port_is_free(addr);
}

/// Whatever happened to the driver, which closes the transport as its last step, nothing is left of it
/// after `stop_server`.
#[tokio::test]
async fn stop_closes_the_transport_of_a_driver_that_died() {
    let srv = node_at("127.0.0.1:0");
    srv.start_server().await.unwrap();
    let addr = listener_of(&srv);
    let any = "127.0.0.1:0".parse().unwrap();
    let identity = ecdsa_to_modern_identity(&generate_key());
    let peer = ModernServer::bind(any, identity, ModernConfig::default());
    let peer = peer.await.unwrap();
    let session = peer.dial(addr, None).await.unwrap();
    // To a server this looks like a panic in the driver.
    srv.lock.lock().await.as_ref().unwrap().abort();

    srv.stop_server().await;
    port_is_free(addr);
    eventually("the peer sees the end", || session.is_closed()).await;
    peer.stop().await;
}

/// A stop that is given up while it closes the transport is made up for by the next one.
#[tokio::test]
async fn a_stop_that_was_cut_short_can_be_repeated() {
    let srv = node_at("127.0.0.1:0");
    srv.start_server().await.unwrap();
    let addr = listener_of(&srv);
    // The transport has to be closed by the stop itself, which gets no further than this.
    srv.lock.lock().await.as_ref().unwrap().abort();
    let server = Arc::clone(&srv.handles.read().as_ref().unwrap().transport.server);
    let held = server.accept_task.lock().await;
    let stop = tokio::time::timeout(Duration::from_millis(100), srv.stop_server()).await;
    assert!(stop.is_err());
    drop(held);
    srv.stop_server().await;
    port_is_free(addr);
    assert!(srv.handles.read().is_none());
}
