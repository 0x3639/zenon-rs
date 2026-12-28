//! `ledger.subscribe`: what the subscribers are told, the limits, and that a slow or vanished
//! client costs nobody else anything. What goes over the wire is replayed from go-zenon-v1 in
//! `tests/rpc_v1_parity/ws.rs`.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{
    AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf,
};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use zenon_chain::MomentumEventListener;
use zenon_common::types::{Address, Hash};
use zenon_nom::{
    AccountBlock as NomAccountBlock, DescendantBlocks, DetailedMomentum, Momentum as NomMomentum,
    BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_SEND,
    MAX_DESCENDANT_DEPTH,
};

use crate::rpc::api::subscribe::api::{
    account_block_events, SubscribeServer, DEFAULT_MAX_SUBSCRIPTIONS,
    ERR_SUBSCRIPTION_LIMIT_REACHED,
};
use crate::rpc::server::json::read_next_json_value;
use crate::rpc::server::{
    dial_in_proc, CodecOption, Server, ServerCodec, StreamCodec, ERR_TOO_MANY_SUBSCRIPTIONS,
    MAX_QUEUED_NOTIFICATIONS,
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

/// Custom AsyncWrite wrapper whose writes fail once `fail` is flipped on.
struct FailableWrite {
    inner: WriteHalf<DuplexStream>,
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
    inner: WriteHalf<DuplexStream>,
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
    client_w: &mut WriteHalf<DuplexStream>,
    client_r: &mut BufReader<ReadHalf<DuplexStream>>,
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

/// A client that reads only when it is told to, over a connection that holds little.
struct SlowClient {
    read: BufReader<ReadHalf<DuplexStream>>,
    write: WriteHalf<DuplexStream>,
    served: JoinHandle<()>,
}

impl SlowClient {
    fn connect(server: &Arc<Server>) -> Self {
        let (server_end, client_end) = tokio::io::duplex(64);
        let (read, write) = tokio::io::split(server_end);
        let codec = StreamCodec::new(read, write, "slow");
        let server = Arc::clone(server);
        let served = tokio::spawn(async move { server.serve_codec(codec, CodecOption(0)).await });
        let (read, write) = tokio::io::split(client_end);
        let read = BufReader::new(read);
        Self {
            read,
            write,
            served,
        }
    }

    async fn call(&mut self, id: usize, method: &str, params: Value) {
        let call = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let call = format!("{call}\n");
        self.write.write_all(call.as_bytes()).await.unwrap();
    }

    /// Waits until the server has started to send something, without taking it.
    async fn wait_for_bytes(&mut self) {
        assert!(!self.read.fill_buf().await.unwrap().is_empty());
    }

    async fn next(&mut self) -> Value {
        let message = read_next_json_value(&mut self.read);
        let message = tokio::time::timeout(Duration::from_secs(3), message).await;
        serde_json::from_slice(&message.expect("nothing comes").unwrap()).unwrap()
    }

    async fn hang_up(self) {
        drop((self.read, self.write));
        self.served.await.unwrap();
    }
}

// ---------------------------------------------------------------------------
// Limits
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_rejected_subscribe_leaves_no_subscription_behind() {
    // A call over the global limit takes nothing from what its connection may have, and one over
    // the connection's limit takes nothing from what the server may have.
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.set_max_subscriptions(3);
    let rpc_srv = Server::new();
    rpc_srv.set_max_subscriptions_per_conn(2);
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();
    let momentums = || vec![json!("momentums")];

    let one = dial_in_proc(Arc::clone(&rpc_srv));
    let held = [
        one.subscribe::<Value>("ledger", momentums(), 1)
            .await
            .unwrap(),
        one.subscribe::<Value>("ledger", momentums(), 1)
            .await
            .unwrap(),
    ];
    for _ in 0..3 {
        let refused = one.subscribe::<Value>("ledger", momentums(), 1).await;
        let refused = refused.err().expect("a third one on this connection");
        assert_eq!(refused.message(), ERR_TOO_MANY_SUBSCRIPTIONS);
    }
    assert_eq!(sub_srv.live_subscriptions(), 2);

    let two = dial_in_proc(Arc::clone(&rpc_srv));
    let third = two.subscribe::<Value>("ledger", momentums(), 1).await;
    let third = third.expect("the server has room for one more");
    for _ in 0..3 {
        let refused = two.subscribe::<Value>("ledger", momentums(), 1).await;
        let refused = refused.err().expect("a fourth one on this server");
        assert_eq!(refused.message(), ERR_SUBSCRIPTION_LIMIT_REACHED);
    }
    for sub in held {
        sub.unsubscribe().await;
    }
    let fourth = two.subscribe::<Value>("ledger", momentums(), 1).await;
    let fourth = fourth.expect("this connection still has room for one more");
    assert_eq!(sub_srv.live_subscriptions(), 2);

    drop((third, fourth));
    one.close().await;
    two.close().await;
    wait_live(&sub_srv, 0).await;
    rpc_srv.stop();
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
    sub_srv.stop();
    mock.stop_panic();
}

#[tokio::test]
async fn test_unsubscribe_churn_does_not_starve_global_capacity() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.set_max_subscriptions(4);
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
    sub_srv.stop();
    mock.stop_panic();
}

#[tokio::test]
async fn test_client_letting_go_reclaims_slot() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.set_max_subscriptions(2);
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
        assert_eq!(sub_srv.live_subscriptions(), 1);
        // Dropping without explicit unsubscribe triggers Drop + conn close.
        drop(sub);
        client.close().await;
    }
    wait_live(&sub_srv, 0).await;

    rpc_srv.stop();
    sub_srv.stop();
    mock.stop_panic();
}

#[tokio::test]
async fn test_global_subscription_limit_under_concurrent_admission() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.set_max_subscriptions(5);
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
    sub_srv.stop();
    mock.stop_panic();
}

// ---------------------------------------------------------------------------
// Start and stop
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_start_and_stop_are_idempotent_and_final() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();
    let client = dial_in_proc(Arc::clone(&rpc_srv));
    let chain = mock.chain();
    let listener = Arc::clone(&sub_srv) as Arc<dyn MomentumEventListener>;

    // A second start adds no second listener: one stop takes it away.
    sub_srv.start().unwrap();
    sub_srv.start().unwrap();
    assert!(sub_srv.is_started() && chain.is_registered(&listener));
    sub_srv.stop();
    assert!(!sub_srv.is_started() && !chain.is_registered(&listener));
    sub_srv.stop();
    // There is no way back.
    assert!(sub_srv.start().is_err());
    assert!(!sub_srv.is_started() && !chain.is_registered(&listener));

    // Clients may subscribe all the same: nothing will come up.
    let late = client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 8)
        .await
        .expect("a subscription after the stop");
    assert_eq!(sub_srv.live_subscriptions(), 1);
    late.unsubscribe().await;
    assert_eq!(sub_srv.live_subscriptions(), 0);
    client.close().await;
    rpc_srv.stop();
    mock.stop_panic();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_stop_during_subscribes_and_momentums_does_not_deadlock() {
    for _ in 0..5 {
        let mock = new_mock_zenon();
        let sub_srv = SubscribeServer::new(mock.chain());
        sub_srv.start().unwrap();
        let rpc_srv = Server::new();
        rpc_srv
            .register_name("ledger", sub_srv.api().as_ref())
            .unwrap();

        let mut tasks = Vec::new();
        for _ in 0..8 {
            let client = dial_in_proc(Arc::clone(&rpc_srv));
            tasks.push(tokio::spawn(async move {
                let sub = client
                    .subscribe::<Value>("ledger", vec![json!("momentums")], 32)
                    .await
                    .unwrap();
                drop(sub);
                client.close().await;
            }));
        }
        let telling = Arc::clone(&sub_srv);
        tasks.push(tokio::spawn(async move {
            for height in 1..=20 {
                telling.insert_momentum(&momentum_at(height));
            }
        }));
        let stopping = Arc::clone(&sub_srv);
        tasks.push(tokio::spawn(async move { stopping.stop() }));

        for task in tasks {
            tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("deadlock")
                .unwrap();
        }
        wait_live(&sub_srv, 0).await;
        rpc_srv.stop();
        mock.stop_panic();
    }
}

// ---------------------------------------------------------------------------
// What a momentum tells
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_insert_momentum_descendant_notified_once_and_order() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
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
    assert_eq!(sub_srv.live_subscriptions(), 1);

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
    sub_srv.stop();
    mock.stop_panic();
}

// ---------------------------------------------------------------------------
// Clients that are slow or go away
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_blocked_connection_does_not_stall_healthy_subscriber_and_preserves_order() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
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
    assert_eq!(sub_srv.live_subscriptions(), 1);
    block_flag.store(true, Ordering::Release);

    // Healthy subscriber.
    let healthy = dial_in_proc(Arc::clone(&rpc_srv));
    let mut events = healthy
        .subscribe::<Value>("ledger", vec![json!("momentums")], 32)
        .await
        .unwrap();
    assert_eq!(sub_srv.live_subscriptions(), 2);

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

    // Whoever inserts a momentum is not held up by a full queue either.
    for h in 11..=(11 + MAX_QUEUED_NOTIFICATIONS as u64 + 10) {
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
    sub_srv.stop();
    mock.stop_panic();
}

#[tokio::test]
async fn test_terminal_write_failure_reclaims_subscriptions_once() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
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
    sub_srv.stop();
    mock.stop_panic();
}

#[tokio::test]
async fn test_events_before_the_subscribe_reply_follow_it() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();

    // The client does not even read the answer, which does not fit into the connection.
    let mut client = SlowClient::connect(&rpc_srv);
    client
        .call(1, "ledger.subscribe", json!(["momentums"]))
        .await;
    wait_live(&sub_srv, 1).await;
    let held = MAX_QUEUED_NOTIFICATIONS as u64;
    for height in 1..=held + 32 {
        sub_srv.insert_momentum(&momentum_at(height));
    }

    // It hears first that it has subscribed, then as much as was kept for it.
    let reply = client.next().await;
    assert_eq!(reply["id"], json!(1));
    for height in 1..=held {
        let told = client.next().await;
        assert_eq!(told["params"]["subscription"], reply["result"]);
        assert_eq!(told["params"]["result"][0]["height"], json!(height));
    }
    // It has missed the rest, and is told again from now on.
    sub_srv.insert_momentum(&momentum_at(held + 33));
    let told = client.next().await;
    assert_eq!(told["params"]["result"][0]["height"], json!(held + 33));

    client.hang_up().await;
    wait_live(&sub_srv, 0).await;
    rpc_srv.stop();
    mock.stop_panic();
}

#[tokio::test]
async fn test_teardown_under_concurrent_churn_and_address_filters() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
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
    sub_srv.stop();
    mock.stop_panic();
}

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
    sub_srv.stop();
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
    sub_srv.stop();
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
    sub_srv.stop();
    mock.stop_panic();
}

#[tokio::test]
async fn test_momentum_after_an_unsubscribe_reaches_who_is_left() {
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
    let mut s2 = client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 4)
        .await
        .unwrap();
    assert_eq!(sub_srv.live_subscriptions(), 2);

    s1.unsubscribe().await;
    assert_eq!(sub_srv.live_subscriptions(), 1);
    sub_srv.insert_momentum(&momentum_at(77));
    let told = tokio::time::timeout(Duration::from_secs(2), s2.recv())
        .await
        .expect("the other subscription is not told")
        .unwrap();
    assert_eq!(told[0]["height"], json!(77));
    assert_eq!(sub_srv.live_subscriptions(), 1);

    s2.unsubscribe().await;
    wait_live(&sub_srv, 0).await;
    client.close().await;
    rpc_srv.stop();
    sub_srv.stop();
    mock.stop_panic();
}

#[test]
fn test_account_block_events_order_and_repeats() {
    fn block(name: &str, descendants: &[&NomAccountBlock]) -> NomAccountBlock {
        NomAccountBlock {
            hash: Hash::new(name.as_bytes()),
            descendant_blocks: DescendantBlocks(descendants.iter().map(|b| (*b).clone()).collect()),
            ..Default::default()
        }
    }
    let hashes = |blocks: &[&NomAccountBlock]| {
        let blocks: Vec<_> = blocks.iter().map(|b| (*b).clone()).collect();
        let events = account_block_events(&blocks);
        events.into_iter().map(|e| e.hash).collect::<Vec<_>>()
    };
    let grandchild = block("grandchild", &[]);
    let (a, b) = (block("a", &[&grandchild]), block("b", &[]));
    let parent = block("parent", &[&a, &b]);
    let other = block("other", &[]);
    let depth_first = [parent.hash, a.hash, grandchild.hash, b.hash, other.hash];

    assert_eq!(hashes(&[]), []);
    assert_eq!(hashes(&[&parent, &other]), depth_first);
    // A descendant that the momentum lists itself is told once, where it comes up first.
    assert_eq!(hashes(&[&parent, &b, &other, &a, &parent]), depth_first);
    assert_eq!(
        hashes(&[&b, &parent]),
        [b.hash, parent.hash, a.hash, grandchild.hash]
    );

    // Blocks without a hash are not repeats of each other.
    let nameless = NomAccountBlock::default();
    assert_eq!(hashes(&[&nameless, &nameless]), [Hash::default(); 2]);

    // Descendants of the momentum's blocks are told down to the depth that a block may have.
    let mut chain = block("level", &[]);
    for level in 0..MAX_DESCENDANT_DEPTH + 3 {
        let mut parent = block(&format!("level-{level}"), &[]);
        parent.descendant_blocks = DescendantBlocks(vec![chain]);
        chain = parent;
    }
    assert_eq!(
        account_block_events(&[chain]).len(),
        MAX_DESCENDANT_DEPTH + 1
    );
}

#[tokio::test]
async fn test_slow_connection_misses_only_what_its_queue_cannot_hold() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();
    let healthy_client = dial_in_proc(Arc::clone(&rpc_srv));
    let mut healthy = healthy_client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 8)
        .await
        .unwrap();
    let mut slow = SlowClient::connect(&rpc_srv);
    slow.call(1, "ledger.subscribe", json!(["momentums"])).await;
    let id = slow.next().await["result"].clone();

    // One notification is under way and as many as the queue holds wait behind it.
    let kept = MAX_QUEUED_NOTIFICATIONS as u64 + 1;
    for height in 1..=kept + 64 {
        sub_srv.insert_momentum(&momentum_at(height));
        if height == 1 {
            slow.wait_for_bytes().await;
        }
        let told = tokio::time::timeout(Duration::from_secs(3), healthy.recv()).await;
        let told = told.expect("held up by the slow connection").unwrap();
        assert_eq!(told[0]["height"], json!(height));
    }

    for height in 1..=kept {
        let told = slow.next().await;
        assert_eq!(told["params"]["subscription"], id);
        assert_eq!(told["params"]["result"][0]["height"], json!(height));
    }
    // The connection and the subscription are none the worse for it.
    sub_srv.insert_momentum(&momentum_at(kept + 65));
    let told = slow.next().await;
    assert_eq!(told["params"]["result"][0]["height"], json!(kept + 65));
    slow.call(2, "ledger.unsubscribe", json!([id])).await;
    assert_eq!(slow.next().await["result"], json!(true));

    slow.hang_up().await;
    healthy_client.close().await;
    wait_live(&sub_srv, 0).await;
    rpc_srv.stop();
    mock.stop_panic();
}

#[tokio::test]
async fn test_slow_connection_does_not_stall_new_subscribers() {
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
    assert_eq!(sub_srv.live_subscriptions(), 1);

    block.store(true, Ordering::Release);
    sub_srv.insert_momentum(&momentum_at(1));

    // Others can still subscribe and are told while the first connection is blocked.
    let fast_client = dial_in_proc(Arc::clone(&rpc_srv));
    let mut fast_sub = fast_client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 16)
        .await
        .unwrap();
    assert_eq!(sub_srv.live_subscriptions(), 2);

    sub_srv.insert_momentum(&momentum_at(2));
    let ev = tokio::time::timeout(Duration::from_secs(2), fast_sub.recv())
        .await
        .expect("stalled by a slow connection")
        .unwrap();
    assert_eq!(ev.as_array().unwrap()[0]["height"], json!(2));

    release.notify_waiters();
    fast_sub.unsubscribe().await;
    fast_client.close().await;
    rpc_srv.stop();
    let _ = serve_task.await;
    sub_srv.stop();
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
    assert_eq!(sub_srv.live_subscriptions(), 1);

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
    sub_srv.stop();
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
    assert_eq!(sub_srv.live_subscriptions(), 1);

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
    sub_srv.stop();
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
    assert_eq!(sub_srv.live_subscriptions(), 1);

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
    sub_srv.stop();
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

    // Wait until the subscribe handler has returned and its answer is stuck.
    wait_live(&sub_srv, 1).await;

    // Client disconnects while subscribe reply write is still blocked.
    drop(client_w);
    drop(client_r);
    wait_live(&sub_srv, 0).await;

    release.notify_waiters();
    rpc_srv.stop();
    let _ = serve_task.await;
    sub_srv.stop();
    mock.stop_panic();
}
