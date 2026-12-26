//! 1:1 port of Go `rpc/api/subscribe/*_test.go` (all 23 tests across 5 files)
//! plus `#322` shutdown/install-race/double-start regression tests:
//! - `api_internal_test.go` (10)
//! - `api_test.go` (1)
//! - `async_delivery_test.go` (7)
//! - `insert_momentum_broadcast_test.go` (1) + `insert_momentum_test.go` (1)
//! - `teardown_test.go` (3)

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncWrite, AsyncWriteExt, BufReader, DuplexStream};
use tokio::sync::Notify;
use zenon_chain::MomentumEventListener;
use zenon_common::types::{Address, Hash};
use zenon_nom::{
    AccountBlock as NomAccountBlock, DescendantBlocks, DetailedMomentum, Momentum as NomMomentum,
    BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_SEND,
};

use crate::rpc::api::subscribe::api::{
    account_block_events, SubscribeServer, DEFAULT_MAX_SUBSCRIPTIONS, ERR_SUBSCRIBE_BACKLOG_FULL,
    ERR_SUBSCRIBE_SERVER_STOPPED, ERR_SUBSCRIPTION_LIMIT_REACHED, INSTALL_SIZE,
};
use crate::rpc::api::subscribe::subscription::{
    SubscriptionOptions, SubscriptionType, DELIVER_QUEUE_SIZE,
};
use crate::rpc::server::json::read_next_json_value;
use crate::rpc::server::{
    dial_in_proc, CodecOption, JsonWriter, RpcService, Server, ServerCodec, ServiceBuilder,
    StreamCodec, MAX_PENDING_NOTIFICATIONS,
};
use crate::zenon::mock::{new_mock_zenon, MockZenon};
use crate::zenon::Zenon;

fn momentum_at(height: u64) -> DetailedMomentum {
    DetailedMomentum {
        momentum: NomMomentum {
            hash: Hash::new(&height.to_be_bytes()),
            height,
            ..Default::default()
        },
        account_blocks: Vec::new(),
    }
}

async fn wait_live(server: &SubscribeServer, want: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.live_subscriptions() != want {
        if Instant::now() > deadline {
            panic!(
                "live_subscriptions = {}, want {want}",
                server.live_subscriptions()
            );
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

async fn wait_installed(server: &SubscribeServer, ty: SubscriptionType, want: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.installed_count(ty) != want {
        if Instant::now() > deadline {
            panic!(
                "installed({ty:?}) = {}, want {want}",
                server.installed_count(ty)
            );
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// Custom AsyncWrite wrapper whose writes fail once `fail` is flipped on.
struct FailableWrite {
    inner: tokio::io::WriteHalf<DuplexStream>,
    fail: Arc<AtomicBool>,
}

impl AsyncWrite for FailableWrite {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        if self.fail.load(Ordering::Acquire) {
            return Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "peer gone",
            )));
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        if self.fail.load(Ordering::Acquire) {
            return Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "peer gone",
            )));
        }
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Custom AsyncWrite wrapper that blocks writes once `block` is enabled until `release` notifies.
struct GateAfterWrite {
    inner: tokio::io::WriteHalf<DuplexStream>,
    block: Arc<AtomicBool>,
    release: Arc<Notify>,
    in_gate: Arc<AtomicBool>,
}

impl AsyncWrite for GateAfterWrite {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        if self.block.load(Ordering::Acquire) {
            self.in_gate.store(true, Ordering::Release);
            let notified = self.release.notified();
            tokio::pin!(notified);
            if notified.poll(cx).is_pending() {
                return Poll::Pending;
            }
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn raw_subscribe(
    client_w: &mut tokio::io::WriteHalf<DuplexStream>,
    client_r: &mut BufReader<tokio::io::ReadHalf<DuplexStream>>,
    id: usize,
    params: &str,
) -> String {
    let req =
        format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"ledger.subscribe","params":{params}}}"#);
    client_w.write_all(req.as_bytes()).await.unwrap();
    client_w.write_all(b"\n").await.unwrap();
    client_w.flush().await.unwrap();
    let raw = read_next_json_value(client_r).await.unwrap();
    let val: Value = serde_json::from_slice(&raw).unwrap();
    assert!(val.get("error").is_none(), "subscribe failed: {val}");
    val["result"].as_str().unwrap().to_owned()
}

// ---------------------------------------------------------------------------
// 1. api_internal_test.go (10 tests)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_subscribe_backlog_full_does_not_block() {
    let mock = new_mock_zenon();
    // Do NOT start worker so install_tx fills up at INSTALL_SIZE.
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.set_max_subscriptions(INSTALL_SIZE + 10);
    sub_srv.init().unwrap();

    let rpc_srv = Server::new();
    rpc_srv.set_max_subscriptions_per_conn(INSTALL_SIZE + 10);
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();
    let client = dial_in_proc(Arc::clone(&rpc_srv));

    let mut subs = Vec::new();
    for _ in 0..INSTALL_SIZE {
        subs.push(
            client
                .subscribe::<Value>("ledger", vec![json!("momentums")], 1)
                .await
                .unwrap(),
        );
    }

    // Next subscribe must fail immediately with ERR_SUBSCRIBE_BACKLOG_FULL (never block).
    let err = tokio::time::timeout(
        Duration::from_secs(3),
        client.subscribe::<Value>("ledger", vec![json!("momentums")], 1),
    )
    .await
    .expect("subscribe blocked on full backlog")
    .err()
    .expect("expected backlog full error");
    assert_eq!(err.message(), ERR_SUBSCRIBE_BACKLOG_FULL);

    drop(subs);
    client.close().await;
    rpc_srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_rejected_subscribe_leaves_no_handler_owned_subscription() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.set_max_subscriptions(INSTALL_SIZE + 10);
    sub_srv.init().unwrap();

    // Fill backlog without worker running.
    let fill_rpc = Server::new();
    fill_rpc.set_max_subscriptions_per_conn(INSTALL_SIZE + 10);
    fill_rpc
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();
    let fill_client = dial_in_proc(Arc::clone(&fill_rpc));
    let mut held = Vec::new();
    for _ in 0..INSTALL_SIZE {
        held.push(
            fill_client
                .subscribe::<Value>("ledger", vec![json!("momentums")], 1)
                .await
                .unwrap(),
        );
    }

    // Probe service verifies notifier does NOT hold a subscription after backlog rejection.
    struct BacklogProbe {
        sub_srv: Arc<SubscribeServer>,
        rejected_without_sub: Arc<AtomicBool>,
    }
    impl RpcService for BacklogProbe {
        fn register(&self, builder: &mut ServiceBuilder) {
            let srv = Arc::clone(&self.sub_srv);
            let flag = Arc::clone(&self.rejected_without_sub);
            builder.subscription("momentums", 1, move |ctx, _args| {
                let res = srv.subscribe_with_ctx(&ctx, SubscriptionOptions::momentums());
                if let Err(ref e) = res {
                    if e.message() == ERR_SUBSCRIBE_BACKLOG_FULL {
                        let notifier = ctx.notifier().unwrap();
                        // If no subscription was created before rejecting, take_subscription() is None.
                        if notifier.take_subscription().is_none() {
                            flag.store(true, Ordering::Release);
                        }
                    }
                }
                res
            });
        }
    }

    let flag = Arc::new(AtomicBool::new(false));
    let probe_rpc = Server::new();
    probe_rpc
        .register_name(
            "ledger",
            &BacklogProbe {
                sub_srv: Arc::clone(&sub_srv),
                rejected_without_sub: Arc::clone(&flag),
            },
        )
        .unwrap();
    let probe_client = dial_in_proc(Arc::clone(&probe_rpc));
    let err = probe_client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 1)
        .await
        .err()
        .expect("backlog rejection expected");
    assert_eq!(err.message(), ERR_SUBSCRIBE_BACKLOG_FULL);
    assert!(flag.load(Ordering::Acquire));

    drop(held);
    probe_client.close().await;
    fill_client.close().await;
    probe_rpc.stop();
    fill_rpc.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_global_subscription_limit_and_configured_limit() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    assert_eq!(sub_srv.max_subscriptions(), DEFAULT_MAX_SUBSCRIPTIONS);
    sub_srv.set_max_subscriptions(0);
    assert_eq!(sub_srv.max_subscriptions(), DEFAULT_MAX_SUBSCRIPTIONS);
    sub_srv.set_max_subscriptions(3);
    assert_eq!(sub_srv.max_subscriptions(), 3);
    sub_srv.init().unwrap();
    sub_srv.start().unwrap();

    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();

    let c1 = dial_in_proc(Arc::clone(&rpc_srv));
    let c2 = dial_in_proc(Arc::clone(&rpc_srv));
    let s1 = c1
        .subscribe::<Value>("ledger", vec![json!("momentums")], 2)
        .await
        .unwrap();
    let s2 = c1
        .subscribe::<Value>("ledger", vec![json!("allAccountBlocks")], 2)
        .await
        .unwrap();
    let s3 = c2
        .subscribe::<Value>("ledger", vec![json!("momentums")], 2)
        .await
        .unwrap();
    wait_live(&sub_srv, 3).await;

    let err = c2
        .subscribe::<Value>("ledger", vec![json!("allAccountBlocks")], 2)
        .await
        .err()
        .expect("expected global limit error");
    assert_eq!(err.message(), ERR_SUBSCRIPTION_LIMIT_REACHED);

    // Unsubscribe returns global capacity.
    s1.unsubscribe().await;
    wait_live(&sub_srv, 2).await;
    let s4 = c2
        .subscribe::<Value>("ledger", vec![json!("allAccountBlocks")], 2)
        .await
        .unwrap();
    wait_live(&sub_srv, 3).await;

    // Closing a connection returns all its global capacity.
    drop(s2);
    c1.close().await;
    wait_live(&sub_srv, 2).await;
    drop(s3);
    drop(s4);
    c2.close().await;
    wait_live(&sub_srv, 0).await;

    rpc_srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_unsubscribe_churn_does_not_starve_global_capacity() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.set_max_subscriptions(4);
    sub_srv.init().unwrap();
    sub_srv.start().unwrap();

    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();
    let client = dial_in_proc(Arc::clone(&rpc_srv));

    for _ in 0..25 {
        let s = client
            .subscribe::<Value>("ledger", vec![json!("momentums")], 2)
            .await
            .unwrap();
        s.unsubscribe().await;
    }
    wait_live(&sub_srv, 0).await;
    client.close().await;
    rpc_srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_client_letting_go_reclaims_slot_and_watcher_idempotent() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.set_max_subscriptions(2);
    sub_srv.init().unwrap();
    sub_srv.start().unwrap();

    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();

    {
        let client = dial_in_proc(Arc::clone(&rpc_srv));
        let sub = client
            .subscribe::<Value>("ledger", vec![json!("momentums")], 2)
            .await
            .unwrap();
        wait_installed(&sub_srv, SubscriptionType::Momentums, 1).await;
        // Dropping without explicit unsubscribe triggers Drop + conn close.
        drop(sub);
        client.close().await;
    }
    wait_live(&sub_srv, 0).await;

    rpc_srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_global_subscription_limit_under_concurrent_admission() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.set_max_subscriptions(5);
    sub_srv.init().unwrap();
    sub_srv.start().unwrap();

    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();

    let mut handles = Vec::new();
    for _ in 0..20 {
        let srv = Arc::clone(&rpc_srv);
        handles.push(tokio::spawn(async move {
            let client = dial_in_proc(srv);
            let res = client
                .subscribe::<Value>("ledger", vec![json!("momentums")], 2)
                .await;
            (client, res)
        }));
    }

    let mut admitted = Vec::new();
    let mut rejected = 0usize;
    for h in handles {
        let (client, res) = h.await.unwrap();
        match res {
            Ok(sub) => admitted.push((client, sub)),
            Err(e) => {
                assert_eq!(e.message(), ERR_SUBSCRIPTION_LIMIT_REACHED);
                rejected += 1;
            }
        }
    }
    assert_eq!(admitted.len(), 5);
    assert_eq!(rejected, 15);
    assert_eq!(sub_srv.live_subscriptions(), 5);

    for (client, sub) in admitted {
        drop(sub);
        client.close().await;
    }
    wait_live(&sub_srv, 0).await;
    rpc_srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

// ---------------------------------------------------------------------------
// 2. api_test.go (1 test) + #322 double-start / post-stop-start / stop-vs-install
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_subscribe_after_stop_fails_and_lifecycle_idempotent() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.init().unwrap();
    sub_srv.start().unwrap();
    // Double start is a safe no-op (no duplicate listener).
    sub_srv.start().unwrap();

    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();
    let client = dial_in_proc(Arc::clone(&rpc_srv));

    sub_srv.stop().await.unwrap();
    // Second stop is idempotent.
    sub_srv.stop().await.unwrap();
    // Start after stop returns an error instead of leaking a listener.
    assert!(sub_srv.start().is_err());

    let err = client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 2)
        .await
        .err()
        .expect("subscribe after stop must fail");
    assert_eq!(err.message(), ERR_SUBSCRIBE_SERVER_STOPPED);

    client.close().await;
    rpc_srv.stop();
    mock.stop_panic();
}

#[tokio::test]
async fn test_stop_overlapping_with_concurrent_installs_does_not_deadlock() {
    // Direct regression test for #322 Finding 1: SubscribeServer::stop() overlapping with
    // active install() calls must complete promptly without self-deadlocking.
    for _ in 0..5 {
        let mock = new_mock_zenon();
        let sub_srv = SubscribeServer::new(mock.chain());
        sub_srv.init().unwrap();
        sub_srv.start().unwrap();

        let rpc_srv = Server::new();
        rpc_srv
            .register_name("ledger", sub_srv.api().as_ref())
            .unwrap();

        let mut clients = Vec::new();
        for _ in 0..8 {
            let c = dial_in_proc(Arc::clone(&rpc_srv));
            let c_clone = c.clone();
            tokio::spawn(async move {
                let _ = c_clone
                    .subscribe::<Value>("ledger", vec![json!("momentums")], 2)
                    .await;
            });
            clients.push(c);
        }

        tokio::time::timeout(Duration::from_secs(3), sub_srv.stop())
            .await
            .expect("SubscribeServer::stop deadlocked during concurrent installs")
            .unwrap();

        for c in clients {
            c.close().await;
        }
        rpc_srv.stop();
        mock.stop_panic();
    }
}

// ---------------------------------------------------------------------------
// 3. insert_momentum_test.go & insert_momentum_broadcast_test.go (2 tests)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_insert_momentum_descendant_notified_once_and_order() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.init().unwrap();
    sub_srv.start().unwrap();

    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();
    let client = dial_in_proc(Arc::clone(&rpc_srv));

    let mut sub = client
        .subscribe::<Value>("ledger", vec![json!("allAccountBlocks")], 8)
        .await
        .unwrap();
    wait_installed(&sub_srv, SubscriptionType::AllAccountBlocks, 1).await;

    let child_listed = NomAccountBlock {
        hash: Hash::new(b"child-listed"),
        block_type: BLOCK_TYPE_CONTRACT_SEND,
        ..Default::default()
    };
    let child_unlisted = NomAccountBlock {
        hash: Hash::new(b"child-unlisted"),
        block_type: BLOCK_TYPE_CONTRACT_SEND,
        ..Default::default()
    };
    let parent = NomAccountBlock {
        hash: Hash::new(b"parent"),
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        descendant_blocks: DescendantBlocks(vec![child_unlisted.clone(), child_listed.clone()]),
        ..Default::default()
    };

    let flattened = account_block_events(&[parent.clone(), child_listed.clone()]);
    assert_eq!(flattened.len(), 3);
    assert_eq!(flattened[0].hash, parent.hash);
    assert_eq!(flattened[1].hash, child_unlisted.hash);
    assert_eq!(flattened[2].hash, child_listed.hash);

    let dm = DetailedMomentum {
        momentum: NomMomentum {
            height: 7,
            hash: Hash::new(b"m7"),
            ..Default::default()
        },
        account_blocks: vec![parent.clone(), child_listed.clone()],
    };
    sub_srv.insert_momentum(&dm);

    let ev = tokio::time::timeout(Duration::from_secs(2), sub.recv())
        .await
        .unwrap()
        .unwrap();
    let arr = ev.as_array().unwrap();
    assert_eq!(arr.len(), 3);
    assert_eq!(arr[0]["hash"], json!(parent.hash));
    assert_eq!(arr[1]["hash"], json!(child_unlisted.hash));
    assert_eq!(arr[2]["hash"], json!(child_listed.hash));

    sub.unsubscribe().await;
    client.close().await;
    rpc_srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

// ---------------------------------------------------------------------------
// 4. async_delivery_test.go (7 tests) & teardown_test.go (3 tests)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_blocked_connection_does_not_stall_healthy_subscriber_and_preserves_order() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.init().unwrap();
    sub_srv.start().unwrap();

    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();

    // Blocked connection via GateAfterWrite.
    let (server_end, client_end) = tokio::io::duplex(64 * 1024);
    let (s_r, s_w) = tokio::io::split(server_end);
    let (c_r, mut c_w) = tokio::io::split(client_end);
    let mut c_r = BufReader::new(c_r);
    let block_flag = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Notify::new());
    let in_gate = Arc::new(AtomicBool::new(false));
    let gated = GateAfterWrite {
        inner: s_w,
        block: Arc::clone(&block_flag),
        release: Arc::clone(&release),
        in_gate: Arc::clone(&in_gate),
    };
    let codec = StreamCodec::with_timeout(s_r, gated, "gated", Duration::from_secs(10));
    let srv_clone = Arc::clone(&rpc_srv);
    let codec_clone = Arc::clone(&codec);
    let serve_task = tokio::spawn(async move {
        srv_clone.serve_codec(codec_clone, CodecOption(0)).await;
    });

    raw_subscribe(&mut c_w, &mut c_r, 1, r#"["momentums"]"#).await;
    wait_installed(&sub_srv, SubscriptionType::Momentums, 1).await;
    block_flag.store(true, Ordering::Release);

    // Healthy subscriber.
    let healthy = dial_in_proc(Arc::clone(&rpc_srv));
    let mut events = healthy
        .subscribe::<Value>("ledger", vec![json!("momentums")], 32)
        .await
        .unwrap();
    wait_installed(&sub_srv, SubscriptionType::Momentums, 2).await;

    // Broadcast ordered sequence; healthy subscriber receives all in exact height order quickly.
    for h in 1..=10u64 {
        sub_srv.insert_momentum(&momentum_at(h));
    }
    for h in 1..=10u64 {
        let ev = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("healthy subscriber stalled behind blocked connection")
            .unwrap();
        assert_eq!(ev[0]["height"], json!(h));
    }

    // Overflowing the blocked connection's deliver queue drops only its events, not healthy's.
    for h in 11..=(11 + DELIVER_QUEUE_SIZE as u64 + 10) {
        sub_srv.insert_momentum(&momentum_at(h));
    }
    // Disconnect during blocked write reclaims slot.
    block_flag.store(false, Ordering::Release);
    release.notify_waiters();
    drop(c_w);
    drop(c_r);
    codec.close();
    let _ = serve_task.await;
    wait_live(&sub_srv, 1).await;

    events.unsubscribe().await;
    healthy.close().await;
    wait_live(&sub_srv, 0).await;
    rpc_srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_terminal_write_failure_reclaims_subscriptions_once() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.init().unwrap();
    sub_srv.start().unwrap();

    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();

    let (server_end, client_end) = tokio::io::duplex(64 * 1024);
    let (s_r, s_w) = tokio::io::split(server_end);
    let (c_r, mut c_w) = tokio::io::split(client_end);
    let mut c_r = BufReader::new(c_r);
    let fail_flag = Arc::new(AtomicBool::new(false));
    let failable = FailableWrite {
        inner: s_w,
        fail: Arc::clone(&fail_flag),
    };
    let codec = StreamCodec::new(s_r, failable, "failable");
    let srv_clone = Arc::clone(&rpc_srv);
    let codec_clone = Arc::clone(&codec);
    let serve_task = tokio::spawn(async move {
        srv_clone.serve_codec(codec_clone, CodecOption(0)).await;
    });

    raw_subscribe(&mut c_w, &mut c_r, 1, r#"["momentums"]"#).await;
    raw_subscribe(&mut c_w, &mut c_r, 2, r#"["allAccountBlocks"]"#).await;

    let healthy = dial_in_proc(Arc::clone(&rpc_srv));
    let mut events = healthy
        .subscribe::<Value>("ledger", vec![json!("momentums")], 8)
        .await
        .unwrap();
    wait_live(&sub_srv, 3).await;

    // Trigger terminal write failure on the first connection.
    fail_flag.store(true, Ordering::Release);
    sub_srv.insert_momentum(&momentum_at(1));

    // Both subscriptions on the failing conn are reclaimed once; healthy keeps working.
    wait_live(&sub_srv, 1).await;
    let ev = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev[0]["height"], json!(1));

    let _ = serve_task.await;
    events.unsubscribe().await;
    healthy.close().await;
    wait_live(&sub_srv, 0).await;
    rpc_srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_overflow_before_activation_tears_down_connection() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.init().unwrap();
    sub_srv.start().unwrap();

    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();

    // Gate the subscribe reply itself so notifier stays unactivated while events overflow
    // MAX_PENDING_NOTIFICATIONS (128).
    let (server_end, client_end) = tokio::io::duplex(64 * 1024);
    let (s_r, s_w) = tokio::io::split(server_end);
    let (_c_r, mut c_w) = tokio::io::split(client_end);
    let block_flag = Arc::new(AtomicBool::new(true));
    let release = Arc::new(Notify::new());
    let in_gate = Arc::new(AtomicBool::new(false));
    let gated = GateAfterWrite {
        inner: s_w,
        block: Arc::clone(&block_flag),
        release: Arc::clone(&release),
        in_gate: Arc::clone(&in_gate),
    };
    let codec = StreamCodec::with_timeout(s_r, gated, "gated-reply", Duration::from_secs(10));
    let srv_clone = Arc::clone(&rpc_srv);
    let codec_clone = Arc::clone(&codec);
    let serve_task = tokio::spawn(async move {
        srv_clone.serve_codec(codec_clone, CodecOption(0)).await;
    });

    let req = r#"{"jsonrpc":"2.0","id":1,"method":"ledger.subscribe","params":["momentums"]}"#;
    c_w.write_all(req.as_bytes()).await.unwrap();
    c_w.write_all(b"\n").await.unwrap();
    c_w.flush().await.unwrap();

    // Wait until subscription is installed while subscribe reply is still gated.
    wait_installed(&sub_srv, SubscriptionType::Momentums, 1).await;

    // Push more than MAX_PENDING_NOTIFICATIONS momentums to trigger pre-activation overflow.
    for h in 1..=(MAX_PENDING_NOTIFICATIONS as u64 + 32) {
        sub_srv.insert_momentum(&momentum_at(h));
        if codec.closed().is_cancelled() {
            break;
        }
        tokio::task::yield_now().await;
    }

    tokio::time::timeout(Duration::from_secs(3), codec.closed().cancelled())
        .await
        .expect("pre-activation overflow must tear down connection");
    block_flag.store(false, Ordering::Release);
    release.notify_waiters();
    let _ = serve_task.await;
    wait_live(&sub_srv, 0).await;

    rpc_srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_teardown_under_concurrent_churn_and_address_filters() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.init().unwrap();
    sub_srv.start().unwrap();

    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();

    let addr_a = Address::from_bytes(&[1u8; 20]).unwrap();
    let addr_b = Address::from_bytes(&[2u8; 20]).unwrap();

    // Concurrent subscribers & broadcasts & disconnects must end cleanly with live == 0.
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let srv = Arc::clone(&rpc_srv);
        tasks.push(tokio::spawn(async move {
            let client = dial_in_proc(srv);
            if let Ok(sub) = client
                .subscribe::<Value>(
                    "ledger",
                    vec![json!("accountBlocksByAddress"), json!(addr_a)],
                    4,
                )
                .await
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
                sub.unsubscribe().await;
            }
            if let Ok(sub2) = client
                .subscribe::<Value>(
                    "ledger",
                    vec![json!("unreceivedAccountBlocksByAddress"), json!(addr_b)],
                    4,
                )
                .await
            {
                drop(sub2);
            }
            client.close().await;
        }));
    }

    for h in 1..=10u64 {
        let send = NomAccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            hash: Hash::new(&h.to_be_bytes()),
            height: h,
            address: addr_a,
            to_address: addr_b,
            ..Default::default()
        };
        sub_srv.insert_momentum(&DetailedMomentum {
            momentum: NomMomentum {
                height: h,
                hash: Hash::new(&h.to_le_bytes()),
                ..Default::default()
            },
            account_blocks: vec![send],
        });
        tokio::task::yield_now().await;
    }

    for t in tasks {
        t.await.unwrap();
    }
    wait_live(&sub_srv, 0).await;
    rpc_srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

// ---------------------------------------------------------------------------
// Un-consolidated 1:1 Go `rpc/api/subscribe/*_test.go` tests (M6)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_configured_global_subscription_limit() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.set_max_subscriptions(3);
    sub_srv.start().unwrap();
    assert_eq!(sub_srv.max_subscriptions(), 3);

    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();
    let client = dial_in_proc(Arc::clone(&rpc_srv));

    let mut subs = Vec::new();
    for _ in 0..3 {
        subs.push(
            client
                .subscribe::<Value>("ledger", vec![json!("momentums")], 4)
                .await
                .unwrap(),
        );
    }
    let err = match client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 4)
        .await
    {
        Ok(_) => panic!("4th subscription should hit configured limit 3"),
        Err(e) => e,
    };
    assert!(err.to_string().contains(ERR_SUBSCRIPTION_LIMIT_REACHED));

    for s in subs {
        s.unsubscribe().await;
    }
    wait_live(&sub_srv, 0).await;
    client.close().await;
    rpc_srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_unsubscribe_returns_global_capacity() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.set_max_subscriptions(2);
    sub_srv.start().unwrap();

    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();
    let client = dial_in_proc(Arc::clone(&rpc_srv));

    let s1 = client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 4)
        .await
        .unwrap();
    let s2 = client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 4)
        .await
        .unwrap();
    assert!(client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 4)
        .await
        .is_err());

    s1.unsubscribe().await;
    wait_live(&sub_srv, 1).await;

    let s3 = client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 4)
        .await
        .expect("unsubscribing s1 must return global capacity");
    s2.unsubscribe().await;
    s3.unsubscribe().await;
    wait_live(&sub_srv, 0).await;

    client.close().await;
    rpc_srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_closed_connections_return_global_capacity() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.set_max_subscriptions(2);
    sub_srv.start().unwrap();

    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();

    let c1 = dial_in_proc(Arc::clone(&rpc_srv));
    let _s1 = c1
        .subscribe::<Value>("ledger", vec![json!("momentums")], 4)
        .await
        .unwrap();
    let _s2 = c1
        .subscribe::<Value>("ledger", vec![json!("momentums")], 4)
        .await
        .unwrap();
    wait_live(&sub_srv, 2).await;

    c1.close().await;
    wait_live(&sub_srv, 0).await;

    let c2 = dial_in_proc(Arc::clone(&rpc_srv));
    let s3 = c2
        .subscribe::<Value>("ledger", vec![json!("momentums")], 4)
        .await
        .expect("closing c1 must return global capacity for c2");
    s3.unsubscribe().await;
    wait_live(&sub_srv, 0).await;

    c2.close().await;
    rpc_srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_watcher_ignores_worker_cleanup_of_left_entry() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.set_max_subscriptions(4);
    sub_srv.start().unwrap();

    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();
    let client = dial_in_proc(Arc::clone(&rpc_srv));

    let s1 = client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 4)
        .await
        .unwrap();
    let s2 = client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 4)
        .await
        .unwrap();
    wait_live(&sub_srv, 2).await;

    // Unsubscribe s1, then trigger broadcast so worker sees cleaned entry while s2 stays live.
    s1.unsubscribe().await;
    wait_live(&sub_srv, 1).await;
    sub_srv.insert_momentum(&momentum_at(77));
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(sub_srv.live_subscriptions(), 1);

    s2.unsubscribe().await;
    wait_live(&sub_srv, 0).await;
    client.close().await;
    rpc_srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[test]
fn test_account_block_events_order() {
    let child_a = NomAccountBlock {
        block_type: BLOCK_TYPE_CONTRACT_SEND,
        hash: Hash::new(b"child-a"),
        ..Default::default()
    };
    let child_b = NomAccountBlock {
        block_type: BLOCK_TYPE_CONTRACT_SEND,
        hash: Hash::new(b"child-b"),
        ..Default::default()
    };
    let parent = NomAccountBlock {
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        hash: Hash::new(b"parent"),
        descendant_blocks: DescendantBlocks(vec![child_a.clone(), child_b.clone()]),
        ..Default::default()
    };
    let events = account_block_events(std::slice::from_ref(&parent));
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].hash, parent.hash);
    assert_eq!(events[1].hash, child_a.hash);
    assert_eq!(events[2].hash, child_b.hash);
}

#[tokio::test]
async fn test_blocked_connection_queue_overflow_drops_only_that_subscription() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.start().unwrap();
    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();

    // Healthy subscriber
    let healthy_client = dial_in_proc(Arc::clone(&rpc_srv));
    let mut healthy_sub = healthy_client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 512)
        .await
        .unwrap();

    // Blocked subscriber whose write side gates after subscribe reply
    let (client_end, server_end) = tokio::io::duplex(64 * 1024);
    let (server_r, server_w) = tokio::io::split(server_end);
    let (client_r, mut client_w) = tokio::io::split(client_end);
    let mut client_r = BufReader::new(client_r);

    let block = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Notify::new());
    let in_gate = Arc::new(AtomicBool::new(false));
    let gated_w = GateAfterWrite {
        inner: server_w,
        block: Arc::clone(&block),
        release: Arc::clone(&release),
        in_gate: Arc::clone(&in_gate),
    };
    let codec = StreamCodec::new(server_r, gated_w, "gated-overflow");
    let srv_clone = Arc::clone(&rpc_srv);
    let serve_task = tokio::spawn(async move {
        srv_clone.serve_codec(codec, CodecOption(0)).await;
    });

    let _sub_id = raw_subscribe(&mut client_w, &mut client_r, 1, r#"["momentums"]"#).await;
    wait_installed(&sub_srv, SubscriptionType::Momentums, 2).await;

    // Gate writes for the slow subscriber, trigger 1 event so the delivery task blocks in write_json,
    // and then push more than DELIVER_QUEUE_SIZE events to overflow only its queue.
    block.store(true, Ordering::Release);
    sub_srv.insert_momentum(&momentum_at(1));
    let gate_deadline = Instant::now() + Duration::from_secs(2);
    while !in_gate.load(Ordering::Acquire) {
        assert!(
            Instant::now() < gate_deadline,
            "timed out waiting for gated write"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let total = DELIVER_QUEUE_SIZE as u64 + 64;
    for h in 2..=total {
        sub_srv.insert_momentum(&momentum_at(h));
        if h % 16 == 0 {
            tokio::task::yield_now().await;
        }
    }

    // Healthy subscriber receives EVERY momentum in order without losing any,
    // even while the blocked subscriber's queue overflowed and dropped events.
    for h in 1..=total {
        let ev = tokio::time::timeout(Duration::from_secs(3), healthy_sub.recv())
            .await
            .expect("healthy subscriber must receive all momentums without stalling")
            .unwrap();
        assert_eq!(ev.as_array().unwrap()[0]["height"], json!(h));
    }

    release.notify_waiters();
    healthy_sub.unsubscribe().await;
    healthy_client.close().await;
    rpc_srv.stop();
    let _ = serve_task.await;
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_slow_connection_does_not_stall_worker() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.start().unwrap();
    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();

    let (client_end, server_end) = tokio::io::duplex(64 * 1024);
    let (server_r, server_w) = tokio::io::split(server_end);
    let (client_r, mut client_w) = tokio::io::split(client_end);
    let mut client_r = BufReader::new(client_r);

    let block = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Notify::new());
    let in_gate = Arc::new(AtomicBool::new(false));
    let gated_w = GateAfterWrite {
        inner: server_w,
        block: Arc::clone(&block),
        release: Arc::clone(&release),
        in_gate: Arc::clone(&in_gate),
    };
    let codec = StreamCodec::new(server_r, gated_w, "slow-worker-test");
    let srv_clone = Arc::clone(&rpc_srv);
    let serve_task = tokio::spawn(async move {
        srv_clone.serve_codec(codec, CodecOption(0)).await;
    });

    let _sub_id = raw_subscribe(&mut client_w, &mut client_r, 1, r#"["momentums"]"#).await;
    wait_installed(&sub_srv, SubscriptionType::Momentums, 1).await;

    block.store(true, Ordering::Release);
    sub_srv.insert_momentum(&momentum_at(1));

    // A new subscriber can still install and receive while the first connection is blocked.
    let fast_client = dial_in_proc(Arc::clone(&rpc_srv));
    let mut fast_sub = fast_client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 16)
        .await
        .unwrap();
    wait_installed(&sub_srv, SubscriptionType::Momentums, 2).await;

    sub_srv.insert_momentum(&momentum_at(2));
    let ev = tokio::time::timeout(Duration::from_secs(2), fast_sub.recv())
        .await
        .expect("worker must not be stalled by slow connection")
        .unwrap();
    assert_eq!(ev.as_array().unwrap()[0]["height"], json!(2));

    release.notify_waiters();
    fast_sub.unsubscribe().await;
    fast_client.close().await;
    rpc_srv.stop();
    let _ = serve_task.await;
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_event_ordering_preserved_per_subscription() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.start().unwrap();
    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();

    let client = dial_in_proc(Arc::clone(&rpc_srv));
    let mut sub = client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 64)
        .await
        .unwrap();
    wait_installed(&sub_srv, SubscriptionType::Momentums, 1).await;

    for h in 1..=25u64 {
        sub_srv.insert_momentum(&momentum_at(h));
    }
    for h in 1..=25u64 {
        let ev = tokio::time::timeout(Duration::from_secs(2), sub.recv())
            .await
            .expect("timed out waiting for ordered momentum")
            .unwrap();
        assert_eq!(ev.as_array().unwrap()[0]["height"], json!(h));
    }

    sub.unsubscribe().await;
    wait_live(&sub_srv, 0).await;
    client.close().await;
    rpc_srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_unsubscribe_during_blocked_write_reclaims_slot() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.set_max_subscriptions(2);
    sub_srv.start().unwrap();
    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();

    let (client_end, server_end) = tokio::io::duplex(64 * 1024);
    let (server_r, server_w) = tokio::io::split(server_end);
    let (client_r, mut client_w) = tokio::io::split(client_end);
    let mut client_r = BufReader::new(client_r);

    let block = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Notify::new());
    let in_gate = Arc::new(AtomicBool::new(false));
    let gated_w = GateAfterWrite {
        inner: server_w,
        block: Arc::clone(&block),
        release: Arc::clone(&release),
        in_gate: Arc::clone(&in_gate),
    };
    let codec = StreamCodec::new(server_r, gated_w, "unsub-blocked-write");
    let srv_clone = Arc::clone(&rpc_srv);
    let serve_task = tokio::spawn(async move {
        srv_clone.serve_codec(codec, CodecOption(0)).await;
    });

    let sub_id = raw_subscribe(&mut client_w, &mut client_r, 1, r#"["momentums"]"#).await;
    wait_installed(&sub_srv, SubscriptionType::Momentums, 1).await;

    block.store(true, Ordering::Release);
    sub_srv.insert_momentum(&momentum_at(1));
    tokio::time::sleep(Duration::from_millis(20)).await;

    let unsub = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"ledger.unsubscribe","params":["{sub_id}"]}}"#
    );
    client_w.write_all(unsub.as_bytes()).await.unwrap();
    client_w.write_all(b"\n").await.unwrap();
    client_w.flush().await.unwrap();

    wait_live(&sub_srv, 0).await;

    release.notify_waiters();
    rpc_srv.stop();
    let _ = serve_task.await;
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_disconnect_during_blocked_write_reclaims_slot() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.set_max_subscriptions(2);
    sub_srv.start().unwrap();
    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();

    let (client_end, server_end) = tokio::io::duplex(64 * 1024);
    let (server_r, server_w) = tokio::io::split(server_end);
    let (client_r, mut client_w) = tokio::io::split(client_end);
    let mut client_r = BufReader::new(client_r);

    let block = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Notify::new());
    let in_gate = Arc::new(AtomicBool::new(false));
    let gated_w = GateAfterWrite {
        inner: server_w,
        block: Arc::clone(&block),
        release: Arc::clone(&release),
        in_gate: Arc::clone(&in_gate),
    };
    let codec = StreamCodec::new(server_r, gated_w, "disc-blocked-write");
    let srv_clone = Arc::clone(&rpc_srv);
    let serve_task = tokio::spawn(async move {
        srv_clone.serve_codec(codec, CodecOption(0)).await;
    });

    let _sub_id = raw_subscribe(&mut client_w, &mut client_r, 1, r#"["momentums"]"#).await;
    wait_installed(&sub_srv, SubscriptionType::Momentums, 1).await;

    block.store(true, Ordering::Release);
    sub_srv.insert_momentum(&momentum_at(1));
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Client disconnects abruptly while server write is blocked.
    drop(client_w);
    drop(client_r);
    wait_live(&sub_srv, 0).await;

    release.notify_waiters();
    rpc_srv.stop();
    let _ = serve_task.await;
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_disconnect_during_blocked_subscribe_reply_reclaims_slot() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.set_max_subscriptions(2);
    sub_srv.start().unwrap();
    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();

    let (client_end, server_end) = tokio::io::duplex(64 * 1024);
    let (server_r, server_w) = tokio::io::split(server_end);
    let (client_r, mut client_w) = tokio::io::split(client_end);

    // Block writes BEFORE sending the subscribe request so the subscribe reply itself blocks!
    let block = Arc::new(AtomicBool::new(true));
    let release = Arc::new(Notify::new());
    let in_gate = Arc::new(AtomicBool::new(false));
    let gated_w = GateAfterWrite {
        inner: server_w,
        block: Arc::clone(&block),
        release: Arc::clone(&release),
        in_gate: Arc::clone(&in_gate),
    };
    let codec = StreamCodec::new(server_r, gated_w, "disc-blocked-sub-reply");
    let srv_clone = Arc::clone(&rpc_srv);
    let serve_task = tokio::spawn(async move {
        srv_clone.serve_codec(codec, CodecOption(0)).await;
    });

    client_w
        .write_all(
            br#"{"jsonrpc":"2.0","id":1,"method":"ledger.subscribe","params":["momentums"]}"#,
        )
        .await
        .unwrap();
    client_w.write_all(b"\n").await.unwrap();
    client_w.flush().await.unwrap();

    // Wait until the subscribe handler has reserved/installed and entered the blocked write.
    wait_live(&sub_srv, 1).await;

    // Client disconnects while subscribe reply write is still blocked.
    drop(client_w);
    drop(client_r);
    wait_live(&sub_srv, 0).await;

    release.notify_waiters();
    rpc_srv.stop();
    let _ = serve_task.await;
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}
