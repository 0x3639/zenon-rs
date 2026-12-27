//! A server that has stopped no longer has its port (`Libp2pServer.Stop` closes the host before it
//! returns).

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
