//! Unit and integration tests for `rpc::server`, porting Go `rpc/server/*_test.go`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[allow(unused_imports)]
use crate::rpc::server::test_util::{
    any, body_handler, http_post, no_args, read_raw_response, spawn_handler, ws_connect,
    ws_connect_with, ws_recv_text, WsApp,
};
use crate::rpc::transport::conn::Router;
use crate::rpc::transport::http::{header, HeaderMap, Method, Request, StatusCode};
use crate::rpc::transport::http::{to_bytes, Body};
use serde_json::{json, Value};
use tokio::sync::Notify;
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex;

use crate::rpc::server::admission::{CallThreads, MAX_CALL_THREADS};
use crate::rpc::server::client::{BatchElem, Client};
use crate::rpc::server::errors::{
    RpcCallError, INVALID_PARAMS_CODE, INVALID_REQUEST_CODE, METHOD_NOT_FOUND_CODE,
    PARSE_ERROR_CODE, SERVER_OVERLOADED_CODE,
};
use crate::rpc::server::http::{
    admit_http, check_batch_response, serve_http, CONTENT_TYPE, ERR_INVALID_BATCH_RESPONSE,
    MAX_REQUEST_CONTENT_LENGTH,
};
use crate::rpc::server::inproc::dial_in_proc;
use crate::rpc::server::json::{parse_message, JsonRpcMessage, StreamCodec, MAX_BATCH_REQUESTS};
use crate::rpc::server::raw::RawJson;
use crate::rpc::server::server::Server;
use crate::rpc::server::service::{
    decode_arg, decode_params, Params, RpcContext, RpcService, ServiceBuilder,
};
use crate::rpc::server::subscription::{
    encode_id, Notifier, DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN, ERR_NOTIFICATIONS_UNSUPPORTED,
    ERR_TOO_MANY_SUBSCRIPTIONS, MAX_QUEUED_NOTIFICATIONS,
};
use crate::rpc::server::types::{
    BlockNumber, BlockNumberOrHash, CodecOption, CodecReadError, JsonWriter, ServerCodec,
    EARLIEST_BLOCK_NUMBER, LATEST_BLOCK_NUMBER, PENDING_BLOCK_NUMBER,
};
use crate::rpc::server::websocket::ws_client_headers;

struct TestEchoService;

impl RpcService for TestEchoService {
    fn register(&self, builder: &mut ServiceBuilder) {
        builder.method("echo", |_ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let s: String = decode_arg(&args, 0)?;
            Ok(Value::String(s))
        });
        builder.method("add", |_ctx, params| {
            let args = decode_params(&params, 2, 2)?;
            let a: i64 = decode_arg(&args, 0)?;
            let b: i64 = decode_arg(&args, 1)?;
            Ok(json!(a + b))
        });
        builder.method("panicMethod", |_ctx, _args| -> Result<(), RpcCallError> {
            panic!("boom in handler");
        });
        builder.method_async("slow", |ctx, params| async move {
            let args = decode_params(&params, 1, 1)?;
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

type RecordedNotifiers = Arc<zenon_common::sync::Mutex<Vec<Arc<Notifier>>>>;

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
        builder.subscription("events", 1, move |ctx, _args| {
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
            let sub = notifier.create_subscription()?;
            if state.fail_after_create.load(Ordering::SeqCst) {
                return Err(RpcCallError::default_code(
                    "service rejected the subscription",
                ));
            }
            let count = state.notify_before_return.load(Ordering::SeqCst);
            for i in 0..count {
                notifier.notify(&RawJson::from_serialize(&i).unwrap());
            }
            notifiers.lock().push(notifier);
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
}

/// `error.data` of a message is parsed into a `Value`. The name that serde_json has for raw JSON made
/// it parse a string within that again, with a new limit for the depth (RUSTSEC-2026-0650), so that
/// one message could overflow the stack, which ends the process. The server does not read requests
/// like this. A client that waits for an answer does, so the other side of it could do that.
#[test]
fn a_message_nested_in_strings_does_not_overflow_the_stack() {
    let message = |layers: usize| {
        let mut data = "1".to_string();
        for _ in 0..layers {
            let text = format!("{}{data}{}", "[".repeat(120), "]".repeat(120));
            let text = text.replace('\\', "\\u005c").replace('"', "\\u0022");
            data = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
        }
        format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"a.b","error":{{"code":3,"message":"m","data":{data}}}}}"#
        )
    };
    for layers in [2, 20, 600] {
        let message = message(layers);
        assert!(message.len() < MAX_REQUEST_CONTENT_LENGTH, "{layers}");
        // As much stack as a thread of the runtime has.
        let parse = move || parse_message(message.as_bytes()).unwrap();
        let thread = std::thread::Builder::new().stack_size(2 << 20);
        let (messages, _) = thread.spawn(parse).unwrap().join().unwrap();
        assert_eq!(messages[0].method, "a.b", "{layers}");
        let error = messages[0].error.as_ref().unwrap();
        assert_eq!((error.code, error.message.as_str()), (3, "m"), "{layers}");
        assert!(error.data.is_none(), "{layers}");
    }
}

#[test]
fn test_ws_client_headers_move_user_info_into_basic_auth() {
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
    let srv = Server::new();
    let refusal = |method: Method, headers: &HeaderMap, length: usize| {
        let answer = admit_http(&srv, &method, headers, length as i64);
        answer.err().map(|resp| resp.status())
    };
    let too_long = MAX_REQUEST_CONTENT_LENGTH + 1;
    let mut headers = HeaderMap::new();
    let refused = Some(StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(refusal(Method::PUT, &headers, 0), refused);
    assert_eq!(refusal(Method::DELETE, &headers, 0), refused);
    // OPTIONS and an empty GET are answered whatever their content-type.
    let no_content = Some(StatusCode::NO_CONTENT);
    assert_eq!(refusal(Method::OPTIONS, &headers, too_long), no_content);
    assert_eq!(refusal(Method::GET, &headers, 0), Some(StatusCode::OK));
    // The content-type is looked at before the length.
    let unsupported = Some(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(refusal(Method::POST, &headers, 10), unsupported);
    assert_eq!(refusal(Method::POST, &headers, too_long), unsupported);
    headers.insert(header::CONTENT_TYPE, "application/json; charset=utf-8");
    assert_eq!(refusal(Method::POST, &headers, 10), None);
    let too_large = Some(StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(refusal(Method::POST, &headers, too_long), too_large);
    assert_eq!(srv.http_requests_in_flight(), 0);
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
async fn test_notifications_before_the_reply_are_kept_up_to_a_limit() {
    let svc = ArcSubTestService::new();
    let kept = MAX_QUEUED_NOTIFICATIONS as i32;
    svc.inner
        .notify_before_return
        .store(MAX_QUEUED_NOTIFICATIONS + 1, Ordering::SeqCst);
    let srv = Server::new();
    srv.register_name("test", &svc).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    let mut sub = client
        .subscribe::<i32>("test", vec![json!("events")], MAX_QUEUED_NOTIFICATIONS + 1)
        .await
        .unwrap();
    for i in 0..kept {
        assert_eq!(sub.recv().await, Some(i));
    }
    // The one too many is lost, and that is all.
    let notifier = Arc::clone(&svc.notifiers.lock()[0]);
    notifier.notify(&RawJson::from_serialize(&-1).unwrap());
    assert_eq!(sub.recv().await, Some(-1));
    sub.unsubscribe().await;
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

    // Admission saturation -> HTTP 503 + JSON-RPC -32005 + null id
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

    let http_srv = Arc::clone(&srv);
    let app = any(move |req: Request| {
        let s = Arc::clone(&http_srv);
        async move { serve_http(&s, req).await }
    });
    let (addr, server_task) = spawn_handler(Router::new().route("/", app)).await;
    let (ws_addr, ws_server_task) = spawn_handler(WsApp::new(&srv)).await;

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
    let ws_client = Client::dial_websocket(&format!("ws://{ws_addr}"), "http://localhost")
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
    let notifier = sub_svc.notifiers.lock().last().cloned();
    let notifier = notifier.expect("notifier recorded");
    notifier.notify(&RawJson::from_serialize(&777).unwrap());
    let received = tokio::time::timeout(Duration::from_secs(2), ws_sub.recv())
        .await
        .expect("ws notification timeout");
    assert_eq!(received, Some(777));

    ws_sub.unsubscribe().await;
    ws_client.close().await;
    srv.stop();
    server_task.abort();
    ws_server_task.abort();
}

#[tokio::test]
async fn test_batch_response_size_limit_exceeded() {
    use crate::rpc::server::errors::BATCH_RESPONSE_TOO_LARGE_CODE;
    use crate::rpc::server::handler::{ConnLimits, Handler};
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
            _msg: Vec<u8>,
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
        ConnLimits {
            // Exactly the first answer and the brackets: the second call crosses the budget.
            batch_response_bytes: 64,
            ..ConnLimits::default()
        },
        false,
    );

    let batch = br#"[
        {"jsonrpc":"2.0","id":1,"method":"test.echo","params":["0123456789abcdef0123456789"]},
        {"jsonrpc":"2.0","id":2,"method":"test.echo","params":["second"]},
        {"jsonrpc":"2.0","id":3,"method":"test.echo","params":["third"]}
    ]"#;
    let resp = handler
        .answer_payload(batch)
        .await
        .expect("batch must produce responses");
    let resp_val: Value = serde_json::from_slice(&resp).expect("valid batch response json");
    let arr = resp_val.as_array().expect("batch response array");
    assert_eq!(arr.len(), 3);
    assert_eq!(arr[0]["result"], json!("0123456789abcdef0123456789"));
    for (i, answer) in arr.iter().enumerate().skip(1) {
        assert_eq!(answer["id"], json!(i + 1));
        assert_eq!(
            answer["error"]["code"],
            json!(BATCH_RESPONSE_TOO_LARGE_CODE)
        );
    }
}

/// Inline calls never suspend, so the batch loop yields between items: a task woken by the
/// first item runs (on this current-thread runtime) before the second item executes, i.e. a
/// large inline batch cannot starve unrelated tasks on its worker.
#[tokio::test(flavor = "current_thread")]
async fn test_batch_yields_to_other_tasks_between_inline_items() {
    use crate::rpc::server::handler::{ConnLimits, Handler};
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
            _msg: Vec<u8>,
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
        ConnLimits::default(),
        false,
    );
    let batch = br#"[
        {"jsonrpc":"2.0","id":1,"method":"starve.spawn","params":[]},
        {"jsonrpc":"2.0","id":2,"method":"starve.seen","params":[]}
    ]"#;
    let resp = handler
        .answer_payload(batch)
        .await
        .expect("batch responses");
    let arr: Value = serde_json::from_slice(&resp).unwrap();
    assert_eq!(arr[0]["result"], json!(false));
    assert_eq!(
        arr[1]["result"],
        json!(true),
        "the task spawned by item 1 must run before item 2"
    );
}

/// A call that waits for a thread ends with its context, and one that has got its thread keeps it
/// from others until it returns, even if nobody waits for the call anymore.
#[tokio::test]
async fn test_calls_wait_for_a_thread_and_hold_it_until_they_return() {
    let threads = CallThreads::default();
    let mut service = ServiceBuilder::with_threads(threads.clone());
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
    let released = Mutex::new(released);
    service.method("hold", move |_ctx, _params| {
        started.send(()).unwrap();
        released.lock().recv().unwrap();
        Ok("done")
    });
    let hold = service.callbacks["hold"].clone();
    let call = |ctx: RpcContext| {
        let hold = hold.clone();
        tokio::spawn(async move { hold.call_method(ctx, "t.hold", Params::default()).await })
    };

    let taken: Vec<_> = (1..MAX_CALL_THREADS)
        .map(|_| threads.calls.try_acquire().unwrap())
        .collect();
    let running = call(RpcContext::default());
    starts.recv().await.unwrap();
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());

    let cancel = CancellationToken::new();
    let waiting = call(RpcContext::new(cancel.clone()));
    tokio::time::timeout(Duration::from_millis(100), starts.recv())
        .await
        .expect_err("the call that was given up still has the last thread");
    cancel.cancel();
    let ended = waiting.await.unwrap().unwrap_err();
    assert_eq!(
        (ended.code(), ended.message()),
        (-32000, "context canceled".to_owned())
    );
    assert_eq!(threads.calls.in_flight(), MAX_CALL_THREADS);

    let next = call(RpcContext::default());
    release.send(()).unwrap();
    starts.recv().await.unwrap();
    release.send(()).unwrap();
    assert_eq!(next.await.unwrap().unwrap().get(), "\"done\"");
    drop(taken);
    assert_eq!(threads.calls.in_flight(), 0);
}

struct ReadAndWatch;

impl RpcService for ReadAndWatch {
    fn register(&self, builder: &mut ServiceBuilder) {
        builder.method("read", |_ctx, _params| Ok(()));
        builder.subscription("news", 1, |_ctx, _args| {
            unreachable!("nothing is subscribed to")
        });
    }
}

/// go-zenon-v1 `invokeHandler` looks at the context before any method it knows, those for
/// subscriptions included.
#[tokio::test]
async fn test_every_known_method_fails_first_with_the_end_of_the_call() {
    let srv = Server::new();
    srv.register_name("t", &ReadAndWatch).unwrap();
    let ended = RpcContext::default().with_reader(CancellationToken::new());
    ended.cancel.cancel();
    for (method, code, message) in [
        ("t.read", -32000, "context canceled"),
        ("t.subscribe", -32000, "context canceled"),
        ("t.unsubscribe", -32000, "context canceled"),
        (
            "t.other",
            -32601,
            "the method t.other does not exist/is not available",
        ),
    ] {
        let call = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":[7,7,7]}}"#);
        let reply = srv
            .serve_single_request_bytes(ended.clone(), call.as_bytes())
            .await
            .unwrap();
        let reply: Value = serde_json::from_slice(&reply).unwrap();
        assert_eq!(reply["error"], json!({"code": code, "message": message}));
    }
}

/// Runs `method` of `service`.
fn spawn_method(
    service: &ServiceBuilder,
    method: &str,
    ctx: RpcContext,
) -> tokio::task::JoinHandle<Result<RawJson, RpcCallError>> {
    let callback = service.callbacks[method].clone();
    tokio::spawn(async move { callback.call_method(ctx, "t", Params::default()).await })
}

/// A call can end between getting its place and the pool having a thread for it.
#[test]
fn test_a_call_that_has_ended_is_not_run() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let threads = CallThreads::default();
        let mut service = ServiceBuilder::with_threads(threads.clone());
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&runs);
        service.method("read", move |_ctx, _params| {
            counted.fetch_add(1, Ordering::AcqRel);
            Ok(())
        });
        let (release, released) = std::sync::mpsc::channel::<()>();
        let other_work = tokio::task::spawn_blocking(move || released.recv().unwrap());
        // It can still be told that it has ended.
        let ended = RpcContext::default().with_reader(CancellationToken::new());
        let waiting = spawn_method(&service, "read", ended.clone());
        while threads.calls.in_flight() == 0 {
            tokio::task::yield_now().await;
        }
        ended.cancel.cancel();
        release.send(()).unwrap();
        other_work.await.unwrap();
        let err = waiting.await.unwrap().unwrap_err();
        assert_eq!(err.message(), "context canceled");
        assert_eq!(runs.load(Ordering::Acquire), 0);

        let live = spawn_method(&service, "read", RpcContext::default());
        assert_eq!(live.await.unwrap().unwrap().get(), "null");
        assert_eq!(runs.load(Ordering::Acquire), 1);
    });
}

/// Encodes to `"read"` and counts that.
struct CountedReply(Arc<AtomicUsize>);

impl serde::Serialize for CountedReply {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.fetch_add(1, Ordering::AcqRel);
        serializer.serialize_str("read")
    }
}

/// go-zenon-v1 does not look at the context again once a handler has its result: a client that has
/// only closed its side of the connection gets it.
#[tokio::test]
async fn test_a_result_is_encoded_only_for_someone_who_can_read_it() {
    let mut service = ServiceBuilder::new();
    let encoded = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&encoded);
    service.method("read", move |ctx, _params| {
        // Everything ends while the call runs.
        ctx.cancel.cancel();
        Ok(CountedReply(Arc::clone(&counted)))
    });

    let half_closed = RpcContext::default().with_reader(CancellationToken::new());
    let reply = spawn_method(&service, "read", half_closed).await.unwrap();
    assert_eq!(reply.unwrap().get(), "\"read\"");
    assert_eq!(encoded.load(Ordering::Acquire), 1);

    // A WebSocket that is closed, and a reset HTTP connection.
    let gone = CancellationToken::new();
    gone.cancel();
    for ctx in [
        RpcContext::default(),
        RpcContext::default().with_reader(gone),
    ] {
        let reply = spawn_method(&service, "read", ctx).await.unwrap();
        assert_eq!(reply.unwrap_err().message(), "context canceled");
        assert_eq!(encoded.load(Ordering::Acquire), 1);
    }
}
