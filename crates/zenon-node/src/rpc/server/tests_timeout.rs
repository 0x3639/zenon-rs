//! The time that the calls of one payload have together. Port of go-zenon-v1
//! `internal/rpc/request_timeout_test.go`, on a clock that only moves when everything waits.

use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{duplex, split, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Notify;
use tokio::time::{sleep, Instant};
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex;

use crate::rpc::server::admission::{AdmissionLimiter, CallThreads};
use crate::rpc::server::http::RpcHttpHandler;
use crate::rpc::server::json::StreamCodec;
use crate::rpc::server::server::Server;
use crate::rpc::server::service::{
    decode_arg, decode_params, Params, RpcContext, RpcService, ServiceBuilder,
};
use crate::rpc::server::types::CodecOption;
use crate::rpc::server::RpcCallError;
use crate::rpc::transport::conn::{serve_connection, ConnConfig, ConnInfo};

/// Methods that take as many seconds as their argument says.
#[derive(Clone, Default)]
struct Waiting {
    /// What was run.
    ran: Arc<Mutex<Vec<u64>>>,
}

fn seconds(params: &Params) -> Result<u64, RpcCallError> {
    decode_arg(&decode_params(params, 1, 1)?, 0)
}

impl RpcService for Waiting {
    fn register(&self, builder: &mut ServiceBuilder) {
        // Stops as soon as the call ends.
        let ran = Arc::clone(&self.ran);
        builder.method_async("wait", move |ctx: RpcContext, params| {
            let ran = Arc::clone(&ran);
            async move {
                let seconds = seconds(&params)?;
                ran.lock().push(seconds);
                tokio::select! {
                    () = ctx.cancel.cancelled() => Err(ctx.end()),
                    () = sleep(Duration::from_secs(seconds)) => Ok(seconds),
                }
            }
        });
        // Never looks at the call.
        let ran = Arc::clone(&self.ran);
        builder.method_async("deaf", move |_ctx, params| {
            let ran = Arc::clone(&ran);
            async move {
                let seconds = seconds(&params)?;
                ran.lock().push(seconds);
                sleep(Duration::from_secs(seconds)).await;
                Ok(seconds)
            }
        });
    }
}

impl Waiting {
    fn server(&self) -> Arc<Server> {
        let server = Server::new();
        server.register_name("t", self).unwrap();
        server
    }
}

fn call(id: u32, method: &str, seconds: u64) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"t.{method}","params":[{seconds}]}}"#)
}

fn notification(method: &str, seconds: u64) -> String {
    format!(r#"{{"jsonrpc":"2.0","method":"t.{method}","params":[{seconds}]}}"#)
}

fn answer(id: u32, seconds: u64) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{seconds}}}"#)
}

fn too_late(id: u32) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32000,"message":"context deadline exceeded"}}}}"#
    )
}

/// The payloads with the answer, the second in which it comes and what is run for it.
fn cases() -> Vec<(String, String, u64, Vec<u64>)> {
    let batch = |elements: &[String]| format!("[{}]", elements.join(","));
    vec![
        (call(1, "wait", 24), answer(1, 24), 24, vec![24]),
        (call(1, "wait", 26), too_late(1), 25, vec![26]),
        (call(1, "deaf", 28), answer(1, 28), 28, vec![28]),
        // One time for all of them. What has run keeps its result, the rest is not run.
        (
            batch(&[
                call(1, "wait", 10),
                call(2, "wait", 11),
                call(3, "wait", 12),
                notification("wait", 1),
                call(4, "wait", 2),
                call(5, "wait", 3),
            ]),
            batch(&[
                answer(1, 10),
                answer(2, 11),
                too_late(3),
                too_late(4),
                too_late(5),
            ]),
            25,
            vec![10, 11, 12],
        ),
        (
            batch(&[call(1, "deaf", 27), call(2, "wait", 1)]),
            batch(&[answer(1, 27), too_late(2)]),
            27,
            vec![27],
        ),
        (
            batch(&[
                notification("wait", 26),
                notification("wait", 1),
                call(77, "wait", 1),
            ]),
            batch(&[too_late(77)]),
            25,
            vec![26],
        ),
    ]
}

/// Sends `payload` in an HTTP request, the body `wait` after the head. Returns the body of the
/// answer and the seconds since the head was sent.
async fn post(server: &Arc<Server>, payload: &str, wait: Duration) -> (String, u64) {
    let (mut client, io) = duplex(1 << 16);
    let info = ConnInfo {
        remote_addr: "127.0.0.1:1".parse().unwrap(),
        local_addr: "127.0.0.1:2".parse().unwrap(),
    };
    let never = CancellationToken::new();
    let handler = Arc::new(RpcHttpHandler(Arc::clone(server)));
    let config = ConnConfig::default();
    tokio::spawn(serve_connection(
        io,
        info,
        handler,
        config,
        never.clone(),
        never,
    ));
    let start = Instant::now();
    let head = format!(
        "POST / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        payload.len()
    );
    client.write_all(head.as_bytes()).await.unwrap();
    sleep(wait).await;
    client.write_all(payload.as_bytes()).await.unwrap();
    let mut reply = String::new();
    client.read_to_string(&mut reply).await.unwrap();
    let (head, body) = reply.split_once("\r\n\r\n").expect("a reply");
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
    (body.trim_end().to_owned(), start.elapsed().as_secs())
}

#[tokio::test(start_paused = true)]
async fn the_calls_of_an_http_request_have_25_seconds() {
    for (payload, want, at, ran) in cases() {
        let methods = Waiting::default();
        let got = post(&methods.server(), &payload, Duration::ZERO).await;
        assert_eq!(got, (want, at), "{payload}");
        assert_eq!(*methods.ran.lock(), ran, "{payload}");
    }
}

/// Port of Go `TestLUP65HTTPRequestDeadlineAnchoredAtHandlerEntry`.
#[tokio::test(start_paused = true)]
async fn the_time_of_an_http_request_starts_before_its_body() {
    for (body_after, at, ran) in [(20, 25, vec![6]), (26, 26, vec![])] {
        let methods = Waiting::default();
        let wait = Duration::from_secs(body_after);
        let got = post(&methods.server(), &call(1, "wait", 6), wait).await;
        assert_eq!(got, (too_late(1), at));
        assert_eq!(*methods.ran.lock(), ran);
    }
}

/// On a connection the time starts with every payload, and the connection goes on when it is up.
#[tokio::test(start_paused = true)]
async fn the_calls_of_a_payload_on_a_connection_have_25_seconds() {
    let methods = Waiting::default();
    let server = methods.server();
    let (client, io) = duplex(1 << 16);
    let (read, write) = split(io);
    let codec = StreamCodec::new(read, write, "test");
    let serving = {
        let server = Arc::clone(&server);
        tokio::spawn(async move { server.serve_codec(codec, CodecOption(0)).await })
    };
    let (read, mut write) = split(client);
    let mut replies = BufReader::new(read).lines();
    for (payload, want, at, ran) in cases() {
        methods.ran.lock().clear();
        let start = Instant::now();
        write.write_all(payload.as_bytes()).await.unwrap();
        let reply = replies.next_line().await.unwrap().unwrap();
        assert_eq!((reply, start.elapsed().as_secs()), (want, at), "{payload}");
        assert_eq!(*methods.ran.lock(), ran, "{payload}");
    }

    let start = Instant::now();
    tokio::spawn(async move {
        for (id, seconds) in [(1, 60), (2, 60), (3, 5)] {
            let call = call(id, "wait", seconds);
            write.write_all(call.as_bytes()).await.unwrap();
            sleep(Duration::from_secs(10)).await;
        }
        // Closing this side would end the connection.
        std::future::pending::<()>().await;
        drop(write);
    });
    let mut came = HashMap::new();
    for _ in 0..3 {
        let reply = replies.next_line().await.unwrap().unwrap();
        came.insert(reply, start.elapsed().as_secs());
    }
    let want = [(too_late(1), 25), (too_late(2), 35), (answer(3, 5), 25)];
    assert_eq!(came, HashMap::from(want));

    server.stop();
    serving.await.unwrap();
}

/// A call that waits for a thread is answered when its time is up, although the thread is not free.
#[tokio::test]
async fn a_call_waits_for_a_thread_no_longer_than_it_has_time() {
    struct Holding(Arc<Notify>, Mutex<Option<mpsc::Receiver<()>>>);
    impl RpcService for Holding {
        fn register(&self, builder: &mut ServiceBuilder) {
            let (holds, release) = (Arc::clone(&self.0), Mutex::new(self.1.lock().take()));
            builder.method("hold", move |_ctx, _params| {
                holds.notify_one();
                let release = release.lock().take().expect("called once");
                release.recv().map_err(RpcCallError::from_display)
            });
        }
    }
    let server = Server::with_threads(CallThreads {
        calls: AdmissionLimiter::new(1),
        ..CallThreads::default()
    });
    let (release, held) = mpsc::channel();
    let holds = Arc::new(Notify::new());
    let methods = Holding(Arc::clone(&holds), Mutex::new(Some(held)));
    server.register_name("t", &methods).unwrap();
    let holding = {
        let server = Arc::clone(&server);
        let hold = r#"{"jsonrpc":"2.0","id":1,"method":"t.hold"}"#;
        let ask = async move {
            server
                .serve_single_request_bytes(RpcContext::default(), hold.as_bytes())
                .await
        };
        tokio::spawn(ask)
    };
    // The first call has the only thread, and all the time it needs.
    holds.notified().await;
    server.set_request_timeout(Duration::from_millis(20));
    let modules = br#"{"jsonrpc":"2.0","id":1,"method":"rpc.modules"}"#;
    let reply = server.serve_single_request_bytes(RpcContext::default(), modules);
    let late = format!("{}\n", too_late(1)).into_bytes();
    assert_eq!(reply.await.unwrap(), late);
    release.send(()).unwrap();
    let held = holding.await.unwrap().unwrap();
    assert_eq!(held, b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":null}\n");
}

/// So does a call on a thread, though its result is not encoded if nobody can read it.
#[tokio::test]
async fn a_call_on_a_thread_that_ends_too_late_keeps_its_result() {
    struct Late;
    impl RpcService for Late {
        fn register(&self, builder: &mut ServiceBuilder) {
            builder.method("late", |ctx, _params| {
                let start = std::time::Instant::now();
                while !ctx.is_cancelled() && start.elapsed() < Duration::from_secs(10) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(ctx.is_expired())
            });
        }
    }
    let server = Server::new();
    server.register_name("t", &Late).unwrap();
    server.set_request_timeout(Duration::from_millis(20));
    let request = br#"{"jsonrpc":"2.0","id":1,"method":"t.late"}"#;
    let reply = server.serve_single_request_bytes(RpcContext::default(), request);
    let want = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":true}\n";
    assert_eq!(reply.await.unwrap(), want);
}

/// Go `Context.Err`: the first end of a call is the one that is reported.
#[test]
fn a_call_reports_its_first_end() {
    let message = |call: &RpcContext| call.check().map_err(|err| err.message());
    let call = RpcContext::default();
    assert_eq!(message(&call), Ok(()));
    call.expire();
    call.cancel.cancel();
    assert_eq!(message(&call), Err("context deadline exceeded".to_owned()));
    assert!(call.is_expired());

    let connection = RpcContext::default();
    let call = connection.for_call();
    connection.cancel.cancel();
    call.expire();
    assert_eq!(message(&call), Err("context canceled".to_owned()));
    assert!(!call.is_expired());

    // What ends one call does not end the next.
    let connection = RpcContext::default();
    connection.for_call().expire();
    assert_eq!(message(&connection.for_call()), Ok(()));
    assert_eq!(message(&connection), Ok(()));
}

#[test]
fn the_time_of_a_request_can_be_set() {
    let server = Server::new();
    assert_eq!(server.request_timeout(), Duration::from_secs(25));
    server.set_request_timeout(Duration::from_secs(1));
    assert_eq!(server.request_timeout(), Duration::from_secs(1));
    server.set_request_timeout(Duration::ZERO);
    assert_eq!(server.request_timeout(), Duration::from_secs(25));
}
