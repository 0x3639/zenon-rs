//! Unit and integration tests for `rpc::server`, porting Go `rpc/server/*_test.go`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[allow(unused_imports)]
use crate::rpc::server::test_util::{
    any, body_handler, http_post, no_args, read_raw_response, spawn_handler, ws_connect,
    ws_connect_with, ws_handler, ws_recv_text,
};
use crate::rpc::transport::conn::Router;
use crate::rpc::transport::http::{header, HeaderMap, Method, Request, StatusCode};
use crate::rpc::transport::http::{to_bytes, Body};
use crate::rpc::transport::ws::WebSocketUpgrade;
use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::rpc::server::client::{BatchElem, Client};
use crate::rpc::server::errors::{
    RpcCallError, INVALID_PARAMS_CODE, INVALID_REQUEST_CODE, METHOD_NOT_FOUND_CODE,
    PARSE_ERROR_CODE, SERVER_OVERLOADED_CODE,
};
use crate::rpc::server::http::{
    check_batch_response, serve_http, validate_request, CONTENT_TYPE, ERR_INVALID_BATCH_RESPONSE,
    MAX_REQUEST_CONTENT_LENGTH,
};
use crate::rpc::server::inproc::dial_in_proc;
use crate::rpc::server::json::{
    parse_message, parse_positional_params, parse_subscription_name, JsonRpcMessage, StreamCodec,
    MAX_BATCH_REQUESTS,
};
use crate::rpc::server::raw::RawJson;
use crate::rpc::server::server::Server;
use crate::rpc::server::service::{check_max_args, decode_arg, RpcService, ServiceBuilder};
use crate::rpc::server::subscription::{
    encode_id, Notifier, DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN, ERR_NOTIFICATIONS_UNSUPPORTED,
    ERR_NOTIFICATION_BUFFER_FULL, ERR_TOO_MANY_SUBSCRIPTIONS, MAX_PENDING_NOTIFICATIONS,
};
use crate::rpc::server::types::{
    BlockNumber, BlockNumberOrHash, CodecOption, CodecReadError, JsonWriter, ServerCodec,
    EARLIEST_BLOCK_NUMBER, LATEST_BLOCK_NUMBER, PENDING_BLOCK_NUMBER,
};
use crate::rpc::server::websocket::{
    handle_websocket_upgrade, origin_is_allowed, origin_rule_admits_any_host, ws_client_headers,
    WsOriginValidator,
};

struct TestEchoService;

impl RpcService for TestEchoService {
    fn register(&self, builder: &mut ServiceBuilder) {
        builder.method("echo", |_ctx, args| {
            check_max_args(&args, 1)?;
            let s: String = decode_arg(&args, 0)?;
            Ok(Value::String(s))
        });
        builder.method("add", |_ctx, args| {
            check_max_args(&args, 2)?;
            let a: i64 = decode_arg(&args, 0)?;
            let b: i64 = decode_arg(&args, 1)?;
            Ok(json!(a + b))
        });
        builder.method("panicMethod", |_ctx, _args| -> Result<(), RpcCallError> {
            panic!("boom in handler");
        });
        builder.method_async("slow", |ctx, args| async move {
            check_max_args(&args, 1)?;
            let ms: u64 = decode_arg(&args, 0)?;
            tokio::select! {
                _ = ctx.cancel.cancelled() => Err(RpcCallError::default_code("cancelled")),
                _ = tokio::time::sleep(Duration::from_millis(ms)) => Ok(json!("done")),
            }
        });
    }
}

struct SubTestService {
    fail_before_create: AtomicBool,
    fail_after_create: AtomicBool,
    reject_first: AtomicUsize,
    panic_before_create: AtomicBool,
    notify_before_return: AtomicUsize,
}

impl SubTestService {
    fn new() -> Self {
        Self {
            fail_before_create: AtomicBool::new(false),
            fail_after_create: AtomicBool::new(false),
            reject_first: AtomicUsize::new(0),
            panic_before_create: AtomicBool::new(false),
            notify_before_return: AtomicUsize::new(0),
        }
    }
}

impl RpcService for SubTestService {
    fn register(&self, builder: &mut ServiceBuilder) {
        let fail_before = Arc::new(AtomicBool::new(false));
        let _ = fail_before;
        // Delegate via pointers cloned from self? Since `register` takes `&self`, store state in Arcs.
        let _ = builder;
    }
}

type RecordedNotifiers = Arc<zenon_common::sync::Mutex<Vec<(Arc<Notifier>, String)>>>;

#[derive(Clone)]
struct ArcSubTestService {
    inner: Arc<SubTestService>,
    notifiers: RecordedNotifiers,
}

impl ArcSubTestService {
    fn new() -> Self {
        Self {
            inner: Arc::new(SubTestService::new()),
            notifiers: Arc::new(zenon_common::sync::Mutex::new(Vec::new())),
        }
    }
}

impl RpcService for ArcSubTestService {
    fn register(&self, builder: &mut ServiceBuilder) {
        let state = Arc::clone(&self.inner);
        let notifiers = Arc::clone(&self.notifiers);
        builder.subscription("events", move |ctx, args| {
            check_max_args(&args, 0)?;
            let Some(notifier) = ctx.notifier() else {
                return Err(RpcCallError::default_code(ERR_NOTIFICATIONS_UNSUPPORTED));
            };
            if state.fail_before_create.load(Ordering::SeqCst) {
                return Err(RpcCallError::default_code(
                    "service rejected the subscription",
                ));
            }
            let prev = state.reject_first.load(Ordering::SeqCst);
            if prev > 0
                && state
                    .reject_first
                    .compare_exchange(prev, prev - 1, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            {
                return Err(RpcCallError::default_code(
                    "service rejected the subscription",
                ));
            }
            if state.panic_before_create.load(Ordering::SeqCst) {
                panic!("service panicked before creating the subscription");
            }
            let sub = notifier.create_subscription();
            if state.fail_after_create.load(Ordering::SeqCst) {
                return Err(RpcCallError::default_code(
                    "service rejected the subscription",
                ));
            }
            let count = state.notify_before_return.load(Ordering::SeqCst);
            for i in 0..count {
                notifier.notify_buffered(&sub.id, &i)?;
            }
            notifiers.lock().push((notifier, sub.id.0.clone()));
            Ok(sub)
        });
    }
}

#[test]
fn test_block_number_and_block_number_or_hash_unmarshal() {
    assert_eq!(
        serde_json::from_str::<BlockNumber>(r#""earliest""#).unwrap(),
        EARLIEST_BLOCK_NUMBER
    );
    assert_eq!(
        serde_json::from_str::<BlockNumber>(r#""latest""#).unwrap(),
        LATEST_BLOCK_NUMBER
    );
    assert_eq!(
        serde_json::from_str::<BlockNumber>(r#""pending""#).unwrap(),
        PENDING_BLOCK_NUMBER
    );
    assert_eq!(
        serde_json::from_str::<BlockNumber>(r#""0x2a""#).unwrap(),
        BlockNumber(42)
    );
    assert!(serde_json::from_str::<BlockNumber>(r#""0x8000000000000000""#).is_err());

    let bnh: BlockNumberOrHash = serde_json::from_str(r#""latest""#).unwrap();
    assert_eq!(bnh.number(), Some(LATEST_BLOCK_NUMBER));
    assert_eq!(bnh.hash(), None);

    let hex_hash = format!("0x{}", "ab".repeat(32));
    let bnh: BlockNumberOrHash = serde_json::from_str(&format!("\"{hex_hash}\"")).unwrap();
    assert!(bnh.hash().is_some());
    assert!(bnh.number().is_none());

    // Reject both blockNumber and blockHash
    let both = format!(r#"{{"blockNumber":"0x1","blockHash":"{hex_hash}"}}"#);
    assert!(serde_json::from_str::<BlockNumberOrHash>(&both).is_err());
}

#[test]
fn test_encode_id() {
    assert_eq!(encode_id(&[0u8; 16]).as_str(), "0x0");
    assert_eq!(encode_id(&[0, 0, 0x0a, 0xbc]).as_str(), "0xabc");
}

#[test]
fn test_parse_message_single_batch_and_limits() {
    let (msgs, batch) =
        parse_message(br#"{"jsonrpc":"2.0","id":1,"method":"test.echo","params":["hi"]}"#).unwrap();
    assert!(!batch);
    assert_eq!(msgs.len(), 1);
    assert!(msgs[0].is_call());
    assert_eq!(msgs[0].namespace(), "test");

    // Notification (missing id) vs null id
    let (msgs, _) = parse_message(br#"{"jsonrpc":"2.0","method":"test.echo"}"#).unwrap();
    assert!(msgs[0].is_notification());
    assert!(!msgs[0].is_call());

    let (msgs, _) = parse_message(br#"{"jsonrpc":"2.0","id":null,"method":"test.echo"}"#).unwrap();
    assert!(!msgs[0].is_notification());
    assert!(msgs[0].has_valid_id());
    assert!(msgs[0].is_call());

    // Batch with null element becomes default invalid message
    let (msgs, batch) =
        parse_message(br#"[null,{"jsonrpc":"2.0","id":1,"method":"a.b"}]"#).unwrap();
    assert!(batch);
    assert_eq!(msgs.len(), 2);
    assert!(!msgs[0].is_call());
    assert!(msgs[1].is_call());

    // Batch exceeding MAX_BATCH_REQUESTS rejected with BatchTooLarge
    let over: Vec<Value> = (0..=MAX_BATCH_REQUESTS)
        .map(|i| json!({"jsonrpc":"2.0","id":i,"method":"a.b"}))
        .collect();
    let raw = serde_json::to_vec(&over).unwrap();
    assert_eq!(
        parse_message(&raw).unwrap_err(),
        CodecReadError::BatchTooLarge
    );

    // Positional args & subscription name parsing
    assert!(parse_positional_params(None).unwrap().is_empty());
    let null_raw = RawJson::from_string("null".to_owned()).unwrap();
    assert!(parse_positional_params(Some(&null_raw)).unwrap().is_empty());
    let obj_raw = RawJson::from_string("{}".to_owned()).unwrap();
    assert_eq!(
        parse_positional_params(Some(&obj_raw)).unwrap_err().code(),
        INVALID_PARAMS_CODE
    );
    let sub_raw = RawJson::from_string(r#"["momentums"]"#.to_owned()).unwrap();
    assert_eq!(
        parse_subscription_name(Some(&sub_raw)).unwrap(),
        "momentums"
    );
}

#[test]
fn test_ws_origin_rules_and_admits_any_host() {
    let cases = [
        ("*", "http://attacker.invalid", true),
        ("http://", "http://attacker.invalid", true),
        ("HTTPS://", "https://attacker.invalid", true),
        ("http://:8546", "http://attacker.invalid:8546", true),
        ("http://wallet.example", "http://attacker.invalid", false),
        (
            "http://wallet.example:8546",
            "http://attacker.invalid:8546",
            false,
        ),
        ("wallet.example", "http://attacker.invalid", false),
        ("http://localhost", "http://attacker.invalid", false),
        ("", "http://attacker.invalid", false),
    ];
    for (rule, origin, expected) in cases {
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, origin);
        let validator = WsOriginValidator::new(&[rule.to_owned()]);
        assert_eq!(
            validator.check_headers(&headers),
            expected,
            "handshake check mismatch for rule {rule:?} origin {origin:?}"
        );
        assert_eq!(
            origin_rule_admits_any_host(rule),
            expected,
            "origin_rule_admits_any_host mismatch for {rule:?}"
        );
    }

    // Missing Origin header is allowed
    let validator = WsOriginValidator::new(&["http://wallet.example".to_owned()]);
    assert!(validator.check_headers(&HeaderMap::new()));

    // Malformed rule does not prevent valid rule from matching
    let mut allowed = HashSet::new();
    allowed.insert("http://[bad".to_owned());
    allowed.insert("http://localhost".to_owned());
    assert!(origin_is_allowed(&allowed, "http://localhost"));
    assert!(!origin_is_allowed(&allowed, "http://[also-bad"));

    // Basic auth stripping in ws_client_headers
    let (clean, hdrs) =
        ws_client_headers("ws://alice:secret@127.0.0.1:35998/", "http://localhost").unwrap();
    assert_eq!(clean, "ws://127.0.0.1:35998/");
    assert!(hdrs
        .iter()
        .any(|(k, v)| k == "origin" && v == "http://localhost"));
    assert!(hdrs
        .iter()
        .any(|(k, v)| k == "authorization" && v.starts_with("Basic ")));
}

#[test]
fn test_validate_http_request() {
    let mut headers = HeaderMap::new();
    assert_eq!(
        validate_request(&Method::PUT, &headers, Some(0))
            .unwrap_err()
            .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        validate_request(&Method::DELETE, &headers, Some(0))
            .unwrap_err()
            .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        validate_request(
            &Method::POST,
            &headers,
            Some((MAX_REQUEST_CONTENT_LENGTH + 1) as u64)
        )
        .unwrap_err()
        .0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    // OPTIONS allowed without content-type
    assert!(validate_request(&Method::OPTIONS, &headers, Some(0)).is_ok());
    // Missing content-type -> 415
    assert_eq!(
        validate_request(&Method::POST, &headers, Some(10))
            .unwrap_err()
            .0,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    // Valid content-type with charset parameter
    headers.insert(header::CONTENT_TYPE, "application/json; charset=utf-8");
    assert!(validate_request(&Method::POST, &headers, Some(10)).is_ok());
}

#[test]
fn test_check_batch_response() {
    let m1 = JsonRpcMessage {
        id: Some(RawJson::from_string("1".to_owned()).unwrap()),
        ..JsonRpcMessage::default()
    };
    let m2 = JsonRpcMessage {
        id: Some(RawJson::from_string("2".to_owned()).unwrap()),
        ..JsonRpcMessage::default()
    };
    let msgs = vec![m1.clone(), m2.clone()];

    // Valid reordered
    assert!(check_batch_response(&msgs, &[Some(m2.clone()), Some(m1.clone())]).is_ok());
    // Shorter valid (missing response handled by caller)
    assert!(check_batch_response(&msgs, &[Some(m2.clone())]).is_ok());
    // Duplicate id rejected
    assert!(
        check_batch_response(&msgs, &[Some(m1.clone()), Some(m1.clone())])
            .unwrap_err()
            .to_string()
            .contains(ERR_INVALID_BATCH_RESPONSE)
    );
    // Null element rejected
    assert!(check_batch_response(&msgs, &[Some(m1.clone()), None]).is_err());
    // Extra element rejected
    assert!(check_batch_response(&msgs, &[Some(m1.clone()), Some(m2.clone()), Some(m1)]).is_err());
}

#[tokio::test]
async fn test_inproc_calls_batches_errors_and_panic_recovery() {
    let srv = Server::new();
    srv.register_name("test", &TestEchoService).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    // Basic call
    let res: String = client
        .call("test.echo", vec![json!("hello")])
        .await
        .unwrap();
    assert_eq!(res, "hello");

    // Multi-arg call
    let sum: i64 = client
        .call("test.add", vec![json!(17), json!(25)])
        .await
        .unwrap();
    assert_eq!(sum, 42);

    // Metadata rpc.modules
    let modules = client.supported_modules().await.unwrap();
    assert_eq!(modules.get("rpc").map(String::as_str), Some("1.0"));
    assert_eq!(modules.get("test").map(String::as_str), Some("1.0"));

    // Method not found -> -32601
    let err = client.call::<Value>("test.nope", vec![]).await.unwrap_err();
    assert_eq!(err.code(), METHOD_NOT_FOUND_CODE);

    // Invalid params -> -32602
    let err = client
        .call::<Value>("test.add", vec![json!(1)])
        .await
        .unwrap_err();
    assert_eq!(err.code(), INVALID_PARAMS_CODE);

    // Panic in handler recovered without crashing connection
    let err = client
        .call::<Value>("test.panicMethod", vec![])
        .await
        .unwrap_err();
    assert_eq!(err.message(), "method handler crashed");
    let still_ok: String = client
        .call("test.echo", vec![json!("alive")])
        .await
        .unwrap();
    assert_eq!(still_ok, "alive");

    // Batch call
    let mut batch = vec![
        BatchElem::new("test.echo", vec![json!("a")]),
        BatchElem::new("test.add", vec![json!(2), json!(3)]),
        BatchElem::new("test.missing", vec![]),
    ];
    client.batch_call(&mut batch).await.unwrap();
    assert_eq!(batch[0].result, Some(json!("a")));
    assert_eq!(batch[1].result, Some(json!(5)));
    assert_eq!(
        batch[2].error.as_ref().unwrap().code(),
        METHOD_NOT_FOUND_CODE
    );

    client.close().await;
    srv.stop();
}

#[tokio::test]
async fn test_subscription_limits_batch_reservations_and_preactivation_buffer() {
    let svc = ArcSubTestService::new();
    let srv = Server::new();
    srv.register_name("test", &svc).unwrap();
    srv.set_max_subscriptions_per_conn(3);
    assert_eq!(srv.max_subscriptions_per_conn(), 3);

    let client = dial_in_proc(Arc::clone(&srv));
    let mut subs = Vec::new();
    for _ in 0..3 {
        let sub = client
            .subscribe::<i32>("test", vec![json!("events")], 4)
            .await
            .unwrap();
        subs.push(sub);
    }
    // 4th rejected
    let err = client
        .subscribe::<i32>("test", vec![json!("events")], 4)
        .await
        .err()
        .expect("expected limit error");
    assert_eq!(err.message(), ERR_TOO_MANY_SUBSCRIPTIONS);

    // Unsubscribe frees slot
    subs[0].unsubscribe().await;
    let sub4 = client
        .subscribe::<i32>("test", vec![json!("events")], 4)
        .await
        .unwrap();
    sub4.unsubscribe().await;
    for s in &subs[1..] {
        s.unsubscribe().await;
    }

    // Rejected subscription in batch frees reservation for later elements
    svc.inner.reject_first.store(3, Ordering::SeqCst);
    let mut batch = vec![
        BatchElem::new("test.subscribe", vec![json!("events")]),
        BatchElem::new("test.subscribe", vec![json!("events")]),
        BatchElem::new("test.subscribe", vec![json!("events")]),
        BatchElem::new("test.subscribe", vec![json!("events")]),
    ];
    client.batch_call(&mut batch).await.unwrap();
    for elem in &batch[..3] {
        assert!(elem
            .error
            .as_ref()
            .unwrap()
            .message()
            .contains("service rejected"));
    }
    assert!(batch[3].error.is_none());
    let accepted_id = batch[3]
        .result
        .as_ref()
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    let unsub_ok: bool = client
        .call("test.unsubscribe", vec![json!(accepted_id)])
        .await
        .unwrap();
    assert!(unsub_ok);

    // Pre-activation notifications are flushed in order
    svc.inner.notify_before_return.store(3, Ordering::SeqCst);
    let mut buffered_sub = client
        .subscribe::<i32>("test", vec![json!("events")], 8)
        .await
        .unwrap();
    svc.inner.notify_before_return.store(0, Ordering::SeqCst);
    assert_eq!(buffered_sub.recv().await, Some(0));
    assert_eq!(buffered_sub.recv().await, Some(1));
    assert_eq!(buffered_sub.recv().await, Some(2));
    buffered_sub.unsubscribe().await;

    // Reset limit with 0 restores DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN
    srv.set_max_subscriptions_per_conn(0);
    assert_eq!(
        srv.max_subscriptions_per_conn(),
        DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN
    );

    client.close().await;
    srv.stop();
}

#[tokio::test]
async fn test_notifier_overflow_aborts_connection() {
    let svc = ArcSubTestService::new();
    svc.inner
        .notify_before_return
        .store(MAX_PENDING_NOTIFICATIONS + 1, Ordering::SeqCst);
    let srv = Server::new();
    srv.register_name("test", &svc).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    let err = client
        .subscribe::<i32>("test", vec![json!("events")], 4)
        .await
        .err()
        .expect("expected overflow error");
    assert!(
        err.message().contains(ERR_NOTIFICATION_BUFFER_FULL)
            || err.message().contains("connection")
            || err.message().contains("EOF"),
        "unexpected error: {err}"
    );
    client.close().await;
    srv.stop();
}

#[tokio::test]
async fn test_http_serve_admission_overload_and_errors() {
    let srv = Server::new();
    srv.register_name("test", &TestEchoService).unwrap();
    srv.set_max_concurrent_http_requests(1);
    assert_eq!(srv.max_concurrent_http_requests(), 1);

    // Health-check empty GET -> 200 OK
    let req = Request::builder()
        .method(Method::GET)
        .uri("/")
        .body(Body::empty())
        .unwrap();
    let resp = serve_http(&srv, req).await;
    assert_eq!(resp.status(), StatusCode::OK);

    // Normal JSON-RPC call over HTTP
    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, CONTENT_TYPE)
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"test.echo","params":["ok"]}"#,
        ))
        .unwrap();
    let resp = serve_http(&srv, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = to_bytes(resp.into_body(), 4096).await.unwrap();
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["result"], json!("ok"));

    // Parse error -> -32700
    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, CONTENT_TYPE)
        .body(Body::from("{bad json"))
        .unwrap();
    let resp = serve_http(&srv, req).await;
    let body = to_bytes(resp.into_body(), 4096).await.unwrap();
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["error"]["code"], json!(PARSE_ERROR_CODE));

    // Empty batch -> -32600
    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, CONTENT_TYPE)
        .body(Body::from("[]"))
        .unwrap();
    let resp = serve_http(&srv, req).await;
    let body = to_bytes(resp.into_body(), 4096).await.unwrap();
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["error"]["code"], json!(INVALID_REQUEST_CODE));

    // Admission saturation -> HTTP 503 + JSON-RPC -32005 + null id + Connection: close
    let _held = srv.try_acquire_http_slot().expect("slot available");
    assert_eq!(srv.http_requests_in_flight(), 1);
    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, CONTENT_TYPE)
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"test.echo","params":["blocked"]}"#,
        ))
        .unwrap();
    let resp = serve_http(&srv, req).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        resp.headers()
            .get(header::CONNECTION)
            .and_then(|v| v.to_str().ok()),
        Some("close")
    );
    let body = to_bytes(resp.into_body(), 4096).await.unwrap();
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert!(v["id"].is_null());
    assert_eq!(v["error"]["code"], json!(SERVER_OVERLOADED_CODE));
    assert_eq!(srv.metrics().overloaded_http_count(), 1);
    drop(_held);
    srv.stop();
}

#[tokio::test]
async fn test_server_stop_reentrant_and_after_stop() {
    let srv = Server::new();
    srv.register_name("test", &TestEchoService).unwrap();

    // Codec whose close() re-enters srv.stop() must not deadlock
    let (p1, _p2) = tokio::io::duplex(4096);
    let (r, w) = tokio::io::split(p1);
    let codec = StreamCodec::new(r, w, "reentrant");
    let srv_for_close = Arc::clone(&srv);
    codec.set_on_close(move || {
        srv_for_close.stop();
    });

    let entered = Arc::new(Notify::new());
    let entered_clone = Arc::clone(&entered);
    srv.set_before_register(move || {
        entered_clone.notify_one();
    });

    let srv_serve = Arc::clone(&srv);
    let codec_dyn: Arc<dyn ServerCodec> = codec.clone();
    let serve_handle = tokio::spawn(async move {
        srv_serve.serve_codec(codec_dyn, CodecOption(0)).await;
    });
    entered.notified().await;
    // Wait briefly until registered
    for _ in 0..50 {
        if srv.active_codec_count() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    tokio::time::timeout(Duration::from_secs(2), async {
        srv.stop();
        serve_handle.await.unwrap();
    })
    .await
    .expect("Stop must not deadlock on re-entrant codec close");
    assert_eq!(srv.active_codec_count(), 0);

    // Offering a codec after Stop closes it immediately
    let (p3, _p4) = tokio::io::duplex(1024);
    let (r3, w3) = tokio::io::split(p3);
    let late_codec = StreamCodec::new(r3, w3, "late");
    srv.serve_codec(late_codec.clone(), CodecOption(0)).await;
    assert!(late_codec.closed().is_cancelled());
    assert_eq!(srv.active_codec_count(), 0);
}

#[tokio::test]
async fn test_http_and_websocket_end_to_end() {
    let srv = Server::new();
    srv.register_name("test", &TestEchoService).unwrap();
    let sub_svc = ArcSubTestService::new();
    srv.register_name("sub", &sub_svc).unwrap();

    let validator = WsOriginValidator::new(&["*".to_owned()]);
    let http_srv = Arc::clone(&srv);
    let ws_srv = Arc::clone(&srv);
    let app = Router::new()
        .route(
            "/ws",
            ws_handler(move |ws: WebSocketUpgrade, headers: HeaderMap| {
                let s = Arc::clone(&ws_srv);
                let v = validator.clone();
                async move {
                    handle_websocket_upgrade(s, &v, ws, &headers, "127.0.0.1".to_owned()).await
                }
            }),
        )
        .route(
            "/",
            any(move |req: Request| {
                let s = Arc::clone(&http_srv);
                async move { serve_http(&s, req).await }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let _ = crate::rpc::transport::conn::serve(listener, app).await;
    });

    // HTTP client test
    let http_client = Client::dial_http(&format!("http://{addr}/")).unwrap();
    let echoed: String = http_client
        .call("test.echo", vec![json!("via-http")])
        .await
        .unwrap();
    assert_eq!(echoed, "via-http");

    let mut batch = vec![
        BatchElem::new("test.add", vec![json!(10), json!(20)]),
        BatchElem::new("test.echo", vec![json!("b")]),
    ];
    http_client.batch_call(&mut batch).await.unwrap();
    assert_eq!(batch[0].result, Some(json!(30)));
    assert_eq!(batch[1].result, Some(json!("b")));

    // Subscriptions unsupported over HTTP
    let sub_err = http_client
        .subscribe::<i32>("sub", vec![json!("events")], 2)
        .await
        .err()
        .expect("HTTP subscribe must fail");
    assert_eq!(sub_err.message(), ERR_NOTIFICATIONS_UNSUPPORTED);

    // WebSocket client test (call + subscription + live notification)
    let ws_client = Client::dial_websocket(&format!("ws://{addr}/ws"), "http://localhost")
        .await
        .unwrap();
    let ws_echo: String = ws_client
        .call("test.echo", vec![json!("via-ws")])
        .await
        .unwrap();
    assert_eq!(ws_echo, "via-ws");

    let mut ws_sub = ws_client
        .subscribe::<i32>("sub", vec![json!("events")], 4)
        .await
        .unwrap();
    let (notifier, sub_id) = {
        let guard = sub_svc.notifiers.lock();
        guard.last().cloned().expect("notifier recorded")
    };
    notifier
        .notify(&crate::rpc::server::SubscriptionId(sub_id), &777)
        .await
        .unwrap();
    let received = tokio::time::timeout(Duration::from_secs(2), ws_sub.recv())
        .await
        .expect("ws notification timeout");
    assert_eq!(received, Some(777));

    ws_sub.unsubscribe().await;
    ws_client.close().await;
    srv.stop();
    server_task.abort();
}

#[tokio::test]
async fn test_batch_response_size_limit_exceeded() {
    use crate::rpc::server::errors::BATCH_RESPONSE_TOO_LARGE_CODE;
    use crate::rpc::server::handler::Handler;
    use crate::rpc::server::json::JsonRpcMessage;
    use crate::rpc::server::metrics::RpcMetrics;
    use crate::rpc::server::service::{RpcContext, ServiceRegistry};
    use crate::rpc::server::subscription::random_id_generator;
    use crate::rpc::server::types::JsonWriter;
    use crate::BoxFuture;
    use zenon_common::cancel::CancellationToken;

    struct NullWriter;
    impl JsonWriter for NullWriter {
        fn write_json(
            &self,
            _cancel: CancellationToken,
            _timeout: Option<Duration>,
            _msg: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async { Ok(()) })
        }
        fn closed(&self) -> CancellationToken {
            CancellationToken::new()
        }
        fn remote_addr(&self) -> String {
            "test".to_owned()
        }
    }

    let reg = Arc::new(ServiceRegistry::new());
    reg.register_name("test", &TestEchoService).unwrap();
    let handler = Handler::new(
        RpcContext::new(CancellationToken::new()),
        Arc::new(NullWriter),
        random_id_generator(),
        reg,
        Arc::new(RpcMetrics::new()),
        4,
        false,
    );
    // Tiny budget so the first echo response exceeds it and remaining calls fail with -32003
    handler.set_max_batch_response_bytes_for_test(16);

    let make_call = |id: &str, payload: &str| JsonRpcMessage {
        version: "2.0".to_owned(),
        id: Some(RawJson::from_string(id.to_owned()).unwrap()),
        method: "test.echo".to_owned(),
        params: Some(RawJson::from_string(format!("[\"{payload}\"]")).unwrap()),
        error: None,
        result: None,
    };

    let msgs = vec![
        make_call("1", "0123456789abcdef0123456789"),
        make_call("2", "second"),
        make_call("3", "third"),
    ];
    let resp = handler
        .handle_batch_sync(msgs)
        .await
        .expect("batch must produce responses");
    let resp_val: Value = serde_json::from_str(&resp).expect("valid batch response json");
    let arr = resp_val.as_array().expect("batch response array");
    assert_eq!(arr.len(), 3);
    assert_eq!(arr[0]["result"], json!("0123456789abcdef0123456789"));
    assert_eq!(
        arr[1]["error"]["code"],
        json!(BATCH_RESPONSE_TOO_LARGE_CODE)
    );
    assert_eq!(
        arr[2]["error"]["code"],
        json!(BATCH_RESPONSE_TOO_LARGE_CODE)
    );
}

/// Inline calls never suspend, so the batch loop yields between items: a task woken by the
/// first item runs (on this current-thread runtime) before the second item executes, i.e. a
/// large inline batch cannot starve unrelated tasks on its worker.
#[tokio::test(flavor = "current_thread")]
async fn test_batch_yields_to_other_tasks_between_inline_items() {
    use crate::rpc::server::handler::Handler;
    use crate::rpc::server::metrics::RpcMetrics;
    use crate::rpc::server::service::{RpcContext, ServiceRegistry};
    use crate::rpc::server::subscription::random_id_generator;
    use crate::BoxFuture;
    use zenon_common::cancel::CancellationToken;

    struct NullWriter;
    impl JsonWriter for NullWriter {
        fn write_json(
            &self,
            _cancel: CancellationToken,
            _timeout: Option<Duration>,
            _msg: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async { Ok(()) })
        }
        fn closed(&self) -> CancellationToken {
            CancellationToken::new()
        }
        fn remote_addr(&self) -> String {
            "test".to_owned()
        }
    }

    struct Starvation(Arc<AtomicBool>);
    impl RpcService for Starvation {
        fn register(&self, builder: &mut ServiceBuilder) {
            let ran = Arc::clone(&self.0);
            builder.method_inline("spawn", move |_ctx, _args| {
                let ran = Arc::clone(&ran);
                tokio::spawn(async move { ran.store(true, Ordering::SeqCst) });
                Ok(Value::Bool(false))
            });
            let ran = Arc::clone(&self.0);
            builder.method_inline("seen", move |_ctx, _args| {
                Ok(Value::Bool(ran.load(Ordering::SeqCst)))
            });
        }
    }

    let ran = Arc::new(AtomicBool::new(false));
    let reg = Arc::new(ServiceRegistry::new());
    reg.register_name("starve", &Starvation(Arc::clone(&ran)))
        .unwrap();
    let handler = Handler::new(
        RpcContext::new(CancellationToken::new()),
        Arc::new(NullWriter),
        random_id_generator(),
        reg,
        Arc::new(RpcMetrics::new()),
        4,
        false,
    );
    let call = |id: u32, method: &str| JsonRpcMessage {
        version: "2.0".to_owned(),
        id: Some(RawJson::from_string(id.to_string()).unwrap()),
        method: format!("starve.{method}"),
        params: Some(RawJson::from_string("[]".to_owned()).unwrap()),
        error: None,
        result: None,
    };
    let resp = handler
        .handle_batch_sync(vec![call(1, "spawn"), call(2, "seen")])
        .await
        .expect("batch responses");
    let arr: Value = serde_json::from_str(&resp).unwrap();
    assert_eq!(arr[0]["result"], json!(false));
    assert_eq!(
        arr[1]["result"],
        json!(true),
        "the task spawned by item 1 must run before item 2"
    );
}
