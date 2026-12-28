//! Phase 6 regression tests covering H1, M1, M2, L1, L2, L5, and L7.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[allow(unused_imports)]
use crate::rpc::server::test_util::{
    any, body_handler, http_post, no_args, read_raw_response, spawn_handler, ws_connect,
    ws_connect_with, ws_recv_text, WsApp,
};
use crate::rpc::transport::conn::Router;
use crate::rpc::transport::http::{header, Method, Request, StatusCode};
use crate::rpc::transport::http::{to_bytes, Body};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Notify};
use zenon_common::sync::Mutex;

use crate::rpc::server::http::{serve_http, RpcHttpHandler};
use crate::rpc::server::inproc::dial_in_proc;
use crate::rpc::server::server::Server;
use crate::rpc::server::service::{
    decode_arg, decode_params, RpcContext, RpcService, ServiceBuilder,
};

struct Phase6EchoService;

impl RpcService for Phase6EchoService {
    fn register(&self, builder: &mut ServiceBuilder) {
        builder.method("echo", |_ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let s: String = decode_arg(&args, 0)?;
            Ok(json!(s))
        });
        builder.method("pair", |_ctx, params| {
            let args = decode_params(&params, 2, 2)?;
            let a: String = decode_arg(&args, 0)?;
            let b: i64 = decode_arg(&args, 1)?;
            Ok(json!({ "a": a, "b": b }))
        });
        builder.subscription("events", 2, |ctx, args| {
            let filter: String = decode_arg(&args, 1)?;
            let notifier = ctx.notifier().ok_or_else(|| {
                crate::rpc::server::RpcCallError::default_code("notifications not supported")
            })?;
            let _ = filter;
            notifier.create_subscription()
        });
    }
}

struct BatchCancelSvc {
    started: Arc<AtomicUsize>,
    first_started: Arc<Notify>,
    later_started: Arc<Notify>,
    release_later: Arc<Notify>,
}

impl BatchCancelSvc {
    fn new() -> Self {
        Self {
            started: Arc::new(AtomicUsize::new(0)),
            first_started: Arc::new(Notify::new()),
            later_started: Arc::new(Notify::new()),
            release_later: Arc::new(Notify::new()),
        }
    }
}

impl RpcService for BatchCancelSvc {
    fn register(&self, builder: &mut ServiceBuilder) {
        let started = Arc::clone(&self.started);
        let first_started = Arc::clone(&self.first_started);
        let later_started = Arc::clone(&self.later_started);
        let release_later = Arc::clone(&self.release_later);
        builder.method_async("step", move |ctx, _args| {
            let started = Arc::clone(&started);
            let first_started = Arc::clone(&first_started);
            let later_started = Arc::clone(&later_started);
            let release_later = Arc::clone(&release_later);
            async move {
                let n = started.fetch_add(1, Ordering::AcqRel) + 1;
                if n == 1 {
                    first_started.notify_waiters();
                    ctx.cancel.cancelled().await;
                    Ok(json!("first"))
                } else {
                    later_started.notify_waiters();
                    release_later.notified().await;
                    Ok(json!("later"))
                }
            }
        });
        builder.method("ping", |_ctx, _args| Ok(json!("pong")));
    }
}

fn step_batch_body(n: usize) -> String {
    let items: Vec<String> = (1..=n)
        .map(|i| format!(r#"{{"jsonrpc":"2.0","id":{i},"method":"batch.step","params":[]}}"#))
        .collect();
    format!("[{}]", items.join(","))
}

// ---------------------------------------------------------------------------
// H1: Real over-TCP HTTP & WebSocket batch disconnect cancellation + offload
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_http_batch_stops_when_client_is_gone() {
    let srv = Server::new();
    srv.set_max_concurrent_http_requests(1);
    let svc = BatchCancelSvc::new();
    srv.register_name("batch", &svc).unwrap();

    let srv_http = Arc::clone(&srv);
    let app = Router::new().route(
        "/",
        any(move |req: Request| {
            let s = Arc::clone(&srv_http);
            async move { serve_http(&s, req).await }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let _ = crate::rpc::transport::conn::serve(listener, app).await;
    });

    let url = format!("http://{addr}/");

    // Launch a 5-call batch whose 1st call blocks until server-side ctx cancels. Dropping the
    // client socket below sends an ordinary TCP FIN, matching Go's `TestHTTPBatchStopsWhenClientIsGone`.
    let batch_body = step_batch_body(5);
    let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
    {
        let raw = format!(
            "POST / HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{batch_body}",
            batch_body.len()
        );
        client.write_all(raw.as_bytes()).await.unwrap();
    }

    // Wait until call #1 is running and holding the single admission slot.
    tokio::time::timeout(Duration::from_secs(3), svc.first_started.notified())
        .await
        .expect("first batch call started");

    // Verify slot is saturated (503).
    let overloaded = http_post(
        &url,
        &[],
        br#"{"jsonrpc":"2.0","id":99,"method":"batch.ping","params":[]}"#,
        None,
    )
    .await
    .unwrap();
    assert_eq!(overloaded.status, StatusCode::SERVICE_UNAVAILABLE);

    // Ordinary client disconnect (TCP FIN): cancels the request context so call #1 unblocks,
    // no further batch call starts, and the admission slot is released promptly.
    drop(client);

    // Wait for admission slot to be released without any 2nd call starting.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while srv.http_requests_in_flight() != 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for HTTP batch to release admission slot"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Next request is served cleanly and only call #1 ever ran.
    let ok_resp = http_post(
        &url,
        &[],
        br#"{"jsonrpc":"2.0","id":100,"method":"batch.ping","params":[]}"#,
        None,
    )
    .await
    .unwrap();
    assert_eq!(ok_resp.status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&ok_resp.body).unwrap();
    assert_eq!(body["result"], json!("pong"));
    assert_eq!(
        svc.started.load(Ordering::Acquire),
        1,
        "only the first batch call should have run before client disconnect"
    );

    svc.release_later.notify_waiters();
    server_task.abort();
}

/// `hold.call` runs until it is let go, whether or not its context ends.
struct HoldSvc {
    started: mpsc::UnboundedSender<RpcContext>,
    release: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
}

impl RpcService for HoldSvc {
    fn register(&self, builder: &mut ServiceBuilder) {
        let (started, release) = (self.started.clone(), Arc::clone(&self.release));
        builder.method("call", move |ctx, _params| {
            started.send(ctx).expect("the test waits");
            release.lock().recv().expect("the test lets it go");
            Ok("done")
        });
    }
}

const HOLD_CALL: &str = r#"{"jsonrpc":"2.0","id":1,"method":"hold.call"}"#;

/// A server with [`HoldSvc`], the calls that start on it, and what lets one go.
#[allow(clippy::type_complexity)]
fn hold_server() -> (
    Arc<Server>,
    mpsc::UnboundedReceiver<RpcContext>,
    std::sync::mpsc::Sender<()>,
) {
    let srv = Server::new();
    let (started, calls) = mpsc::unbounded_channel();
    let (release, released) = std::sync::mpsc::channel();
    let release_by = Arc::new(Mutex::new(released));
    let service = HoldSvc {
        started,
        release: release_by,
    };
    srv.register_name("hold", &service).unwrap();
    (srv, calls, release)
}

async fn send_hold_call(addr: std::net::SocketAddr) -> tokio::net::TcpStream {
    let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "POST / HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{HOLD_CALL}",
        HOLD_CALL.len()
    );
    client.write_all(request.as_bytes()).await.unwrap();
    client
}

async fn wait_for_end(ctx: &RpcContext) {
    tokio::time::timeout(Duration::from_secs(5), ctx.cancel.cancelled())
        .await
        .expect("the context of the call ends");
}

#[tokio::test]
async fn test_a_half_closed_http_client_gets_the_result_of_its_call() {
    let (srv, mut calls, release) = hold_server();
    let (addr, server_task) = spawn_handler(RpcHttpHandler(srv)).await;
    let mut client = send_hold_call(addr).await;
    let ctx = calls.recv().await.unwrap();
    client.shutdown().await.unwrap();
    wait_for_end(&ctx).await;
    ctx.check_reader().expect("the client still reads");
    release.send(()).unwrap();
    let (status, _, body) = read_raw_response(&mut client, Duration::from_secs(5)).await;
    assert_eq!(status, 200);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["result"], json!("done"));
    server_task.abort();
}

/// A server that is forced to stop drops the requests it still serves.
#[tokio::test]
async fn test_nobody_reads_the_reply_to_a_dropped_http_request() {
    let (srv, mut calls, release) = hold_server();
    let req = Request::builder()
        .method(Method::POST)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(HOLD_CALL))
        .unwrap();
    let served = tokio::spawn(async move { serve_http(&srv, req).await });
    let ctx = calls.recv().await.unwrap();
    ctx.check().expect("the call is served");
    ctx.check_reader().expect("somebody waits for the reply");
    served.abort();
    assert!(served.await.unwrap_err().is_cancelled());
    ctx.check().unwrap_err();
    ctx.check_reader().unwrap_err();
    release.send(()).unwrap();
}

#[tokio::test]
async fn test_http_call_keeps_its_slot_after_a_reset() {
    // go-zenon-v1 `serveHTTP` gives the slot back when the handler returns. A client that resets
    // its connection must not get another call past the limit while this one still runs.
    let (srv, mut calls, release) = hold_server();
    srv.set_max_concurrent_http_requests(1);
    let (addr, server_task) = spawn_handler(RpcHttpHandler(Arc::clone(&srv))).await;

    let client = send_hold_call(addr).await;
    let ctx = calls.recv().await.unwrap();
    client.set_zero_linger().unwrap();
    drop(client);
    wait_for_end(&ctx).await;
    ctx.check_reader().expect_err("nobody can read the reply");

    // What the server does about the reset, it does at once.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(srv.http_requests_in_flight(), 1, "the call still runs");
    let modules = br#"{"jsonrpc":"2.0","id":2,"method":"rpc.modules"}"#;
    let url = format!("http://{addr}/");
    let refused = http_post(&url, &[], modules, None).await.unwrap();
    assert_eq!(refused.status, StatusCode::SERVICE_UNAVAILABLE);

    release.send(()).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while srv.http_requests_in_flight() != 0 {
        assert!(tokio::time::Instant::now() < deadline, "the slot is lost");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let served = http_post(&url, &[], modules, None).await.unwrap();
    assert_eq!(served.status, StatusCode::OK);
    server_task.abort();
}

#[tokio::test]
async fn test_websocket_batch_stops_when_peer_is_gone() {
    let srv = Server::new();
    let svc = BatchCancelSvc::new();
    srv.register_name("batch", &svc).unwrap();

    let app = WsApp::new(&srv);
    let served_done = app.ended();
    let (addr, server_task) = spawn_handler(app).await;

    let ws_url = format!("ws://{addr}");
    let mut ws_stream = ws_connect(&ws_url).await;
    ws_stream
        .send(crate::rpc::transport::ws::Message::Text(
            step_batch_body(5).into_bytes(),
        ))
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(3), svc.first_started.notified())
        .await
        .expect("first WS batch call started");

    // Drop the underlying WS stream without sending a close handshake.
    drop(ws_stream);

    tokio::time::timeout(Duration::from_secs(5), served_done.notified())
        .await
        .expect("server serve_codec must finish promptly after WS peer disconnects");

    assert_eq!(
        svc.started.load(Ordering::Acquire),
        1,
        "only the first WS batch call should have run before peer disconnect"
    );

    svc.release_later.notify_waiters();
    srv.stop();
    server_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_blocking_sync_rpc_does_not_starve_tokio_workers() {
    struct BlockingSvc {
        gate: Arc<std::sync::Barrier>,
    }
    impl RpcService for BlockingSvc {
        fn register(&self, builder: &mut ServiceBuilder) {
            let gate = Arc::clone(&self.gate);
            builder.method("heavy", move |_ctx, _args| {
                gate.wait();
                Ok(json!("done"))
            });
            builder.method("fast", |_ctx, _args| Ok(json!("fast")));
        }
    }

    // 4 heavy sync calls + 1 test thread = 5 participants on the barrier.
    // Because worker_threads = 2, if sync handlers ran inline on Tokio workers,
    // 2 heavy calls would occupy every Tokio worker and `fast` would deadlock forever!
    let gate = Arc::new(std::sync::Barrier::new(5));
    let srv = Server::new();
    srv.register_name(
        "blk",
        &BlockingSvc {
            gate: Arc::clone(&gate),
        },
    )
    .unwrap();

    let mut handles = Vec::new();
    for _ in 0..4 {
        let s = Arc::clone(&srv);
        handles.push(tokio::spawn(async move {
            let c = dial_in_proc(s);
            let res: String = c.call("blk.heavy", vec![]).await.unwrap();
            c.close().await;
            res
        }));
    }

    // Give spawned tasks a moment to enter `heavy`.
    tokio::time::sleep(Duration::from_millis(50)).await;

    // A fast call must complete rapidly even while 4 heavy sync calls are blocked.
    let fast_client = dial_in_proc(Arc::clone(&srv));
    let fast_res: String = tokio::time::timeout(
        Duration::from_millis(500),
        fast_client.call("blk.fast", vec![]),
    )
    .await
    .expect("fast RPC must not be starved by blocking sync handlers")
    .unwrap();
    assert_eq!(fast_res, "fast");
    fast_client.close().await;

    // Release the 4 heavy calls on a blocking thread so the test thread never blocks Tokio.
    tokio::task::spawn_blocking(move || gate.wait())
        .await
        .unwrap();
    for h in handles {
        assert_eq!(h.await.unwrap(), "done");
    }
}

// ---------------------------------------------------------------------------
// M1: Case-insensitive RPC envelope keys + Unicode SimpleFold
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_case_insensitive_rpc_envelope_keys_and_unicode_simplefold() {
    let srv = Server::new();
    srv.register_name("test", &Phase6EchoService).unwrap();

    // ASCII mixed-case keys
    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"JSONRPC":"2.0","ID":4,"Method":"test.echo","Params":["hello"]}"#,
        ))
        .unwrap();
    let resp = serve_http(&srv, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = to_bytes(resp.into_body(), 1024).await.unwrap();
    let parsed: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(parsed["id"], json!(4));
    assert_eq!(parsed["result"], json!("hello"));

    // Unicode SimpleFold: U+017F (ſ -> s) in "paramſ"
    let req2 = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            "{\"j\u{017f}onrpc\":\"2.0\",\"ID\":5,\"method\":\"test.echo\",\"param\u{017f}\":[\"fold\"]}",
        ))
        .unwrap();
    let resp2 = serve_http(&srv, req2).await;
    assert_eq!(resp2.status(), StatusCode::OK);
    let body2 = to_bytes(resp2.into_body(), 1024).await.unwrap();
    let parsed2: Value = serde_json::from_slice(&body2).unwrap();
    assert_eq!(parsed2["id"], json!(5));
    assert_eq!(parsed2["result"], json!("fold"));
}

// ---------------------------------------------------------------------------
// M2: Verbatim JSON-RPC `id` (30-digit int, 1e2, lone surrogate \ud800)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_verbatim_json_rpc_id_big_int_exponent_and_lone_surrogate() {
    let srv = Server::new();
    srv.register_name("test", &Phase6EchoService).unwrap();

    // 1) 30-digit integer id echoed verbatim
    let req1 = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":123456789012345678901234567890,"method":"test.echo","params":["big"]}"#,
        ))
        .unwrap();
    let resp1 = serve_http(&srv, req1).await;
    assert_eq!(resp1.status(), StatusCode::OK);
    let raw1 =
        String::from_utf8(to_bytes(resp1.into_body(), 1024).await.unwrap().to_vec()).unwrap();
    assert!(
        raw1.contains(r#""id":123456789012345678901234567890"#),
        "expected verbatim 30-digit id, got: {raw1}"
    );
    assert!(raw1.contains(r#""result":"big""#));

    // 2) Scientific notation id `1e2` echoed verbatim
    let req2 = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1e2,"method":"test.echo","params":["sci"]}"#,
        ))
        .unwrap();
    let resp2 = serve_http(&srv, req2).await;
    assert_eq!(resp2.status(), StatusCode::OK);
    let raw2 =
        String::from_utf8(to_bytes(resp2.into_body(), 1024).await.unwrap().to_vec()).unwrap();
    assert!(
        raw2.contains(r#""id":1e2"#),
        "expected verbatim 1e2 id, got: {raw2}"
    );

    // 3) Lone UTF-16 surrogate id `"\ud800"` -> valid non-empty JSON response (never empty 200!),
    // echoing `"\ud800"` verbatim like Go's `json.Marshal(json.RawMessage)`.
    let req3 = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":"\ud800","method":"test.echo","params":["surr"]}"#,
        ))
        .unwrap();
    let resp3 = serve_http(&srv, req3).await;
    assert_eq!(resp3.status(), StatusCode::OK);
    let raw3 =
        String::from_utf8(to_bytes(resp3.into_body(), 1024).await.unwrap().to_vec()).unwrap();
    assert!(!raw3.trim().is_empty(), "must never return empty 200 body");
    assert!(
        raw3.contains(r#""id":"\ud800""#),
        "expected verbatim surrogate id like Go json.RawMessage, got: {raw3}"
    );
    assert!(raw3.contains(r#""result":"surr""#));
    let (parsed_msgs, is_b) =
        crate::rpc::server::parse_message(raw3.as_bytes()).expect("response must parse cleanly");
    assert!(!is_b);
    assert_eq!(parsed_msgs.len(), 1);
    assert_eq!(parsed_msgs[0].id_str(), r#""\ud800""#);
}

// ---------------------------------------------------------------------------
// L1: Explicit JSON `null` positional args substitute zero/default value
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_explicit_null_positional_arg_substitutes_default() {
    let srv = Server::new();
    srv.register_name("test", &Phase6EchoService).unwrap();

    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"test.pair","params":["dev1",null]}"#,
        ))
        .unwrap();
    let resp = serve_http(&srv, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = to_bytes(resp.into_body(), 1024).await.unwrap();
    let parsed: Value = serde_json::from_slice(&body).unwrap();
    assert!(parsed.get("error").is_none(), "unexpected error: {parsed}");
    assert_eq!(parsed["result"], json!({ "a": "dev1", "b": 0 }));
}

// ---------------------------------------------------------------------------
// L2: Subscription arg index error messages count subscription name as arg 0
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_subscription_arg_error_messages_count_subscription_name() {
    let srv = Server::new();
    srv.register_name("test", &Phase6EchoService).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    // Missing required argument after subscription name -> argument 1 (not 0)
    let err_missing = match client
        .subscribe::<Value>("test", vec![json!("events")], 8)
        .await
    {
        Ok(_) => panic!("missing required subscription arg must fail"),
        Err(e) => e,
    };
    assert!(
        err_missing
            .to_string()
            .contains("too few arguments, want at least 2"),
        "expected 'argument 1' in error, got: {err_missing}"
    );

    // Too many arguments -> want at most 2 (counting subscription name)
    let err_many = match client
        .subscribe::<Value>("test", vec![json!("events"), json!("a"), json!("b")], 8)
        .await
    {
        Ok(_) => panic!("too many subscription args must fail"),
        Err(e) => e,
    };
    assert!(
        err_many
            .to_string()
            .contains("too many arguments, want at most 2"),
        "expected 'want at most 2' in error, got: {err_many}"
    );

    // Explicit `null` for required subscription arg substitutes default (L1)
    let sub = match client
        .subscribe::<Value>("test", vec![json!("events"), Value::Null], 8)
        .await
    {
        Ok(s) => s,
        Err(e) => panic!("explicit null subscription arg should substitute default: {e}"),
    };
    sub.unsubscribe().await;
    client.close().await;
}

// ---------------------------------------------------------------------------
// L5: Ignore trailing bytes after first JSON value & reject malformed Content-Type
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_http_ignores_trailing_bytes_after_first_json_value() {
    let srv = Server::new();
    srv.register_name("test", &Phase6EchoService).unwrap();

    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":7,"method":"test.echo","params":["first"]} trailing garbage"#,
        ))
        .unwrap();
    let resp = serve_http(&srv, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = to_bytes(resp.into_body(), 1024).await.unwrap();
    let parsed: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(parsed["id"], json!(7));
    assert_eq!(parsed["result"], json!("first"));
}

#[tokio::test]
async fn test_http_rejects_malformed_content_type_parameters() {
    let srv = Server::new();
    srv.register_name("test", &Phase6EchoService).unwrap();

    for bad_ct in [
        "application/json; charset",
        "application/json; charset=",
        "application/json; =utf-8",
        "application/json; charset=\"unterminated",
        "application/json; charset=utf-8; charset=ascii",
    ] {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/")
            .header(header::CONTENT_TYPE, bad_ct)
            .body(Body::from(
                r#"{"jsonrpc":"2.0","id":1,"method":"test.echo","params":["x"]}"#,
            ))
            .unwrap();
        let resp = serve_http(&srv, req).await;
        assert_eq!(
            resp.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "expected 415 for malformed Content-Type: {bad_ct}"
        );
    }

    // Valid parameters still accepted
    let req_ok = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json; charset=\"utf-8\"")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"test.echo","params":["ok"]}"#,
        ))
        .unwrap();
    let resp_ok = serve_http(&srv, req_ok).await;
    assert_eq!(resp_ok.status(), StatusCode::OK);
}
