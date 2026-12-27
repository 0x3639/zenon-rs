//! What becomes of the calls on connections when their server stops: once the stop has returned,
//! none of them may start (go-zenon-v1 `rpcLifecycle`, `internal/rpc/server.go`). Each task runs
//! until it waits, so the order of things is the one that a test gives.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex;

use crate::rpc::server::admission::{AdmissionLimiter, CallThreads};
use crate::rpc::server::errors::RpcCallError;
use crate::rpc::server::inproc::dial_in_proc;
use crate::rpc::server::server::Server;
use crate::rpc::server::service::{RpcContext, RpcService, ServiceBuilder};
use crate::rpc::server::types::{CodecOption, CodecReadError, JsonWriter, ServerCodec};
use crate::BoxFuture;

/// Less than a call waits for its slots.
const A_MOMENT: Duration = Duration::from_millis(100);

#[derive(Clone, Default)]
struct Calls {
    /// How many calls of `read` have run.
    read: Arc<AtomicUsize>,
    /// The calls of `deaf`.
    deaf: Arc<Mutex<Vec<RpcContext>>>,
    /// Ends them.
    leave: CancellationToken,
}

impl RpcService for Calls {
    fn register(&self, builder: &mut ServiceBuilder) {
        let read = Arc::clone(&self.read);
        builder.method("read", move |_ctx, _params| {
            read.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        // Takes no notice of its end.
        let calls = self.clone();
        builder.method_async("deaf", move |ctx, _params| {
            let calls = calls.clone();
            async move {
                calls.deaf.lock().push(ctx);
                calls.leave.cancelled().await;
                Ok(())
            }
        });
    }
}

impl Calls {
    fn server(&self, threads: CallThreads) -> Arc<Server> {
        let server = Server::with_threads(threads);
        server.register_name("t", self).unwrap();
        server
    }

    fn read(&self) -> usize {
        self.read.load(Ordering::SeqCst)
    }

    /// The only call of `deaf`.
    fn deaf(&self) -> RpcContext {
        let calls = self.deaf.lock();
        assert_eq!(calls.len(), 1);
        calls[0].clone()
    }
}

/// A connection that is read from until everything else waits, although it has been closed. An
/// empty payload makes it panic.
struct Pipe {
    payloads: tokio::sync::Mutex<mpsc::UnboundedReceiver<Vec<u8>>>,
    closed: CancellationToken,
    on_close: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl JsonWriter for Pipe {
    fn write_json(
        &self,
        _cancel: CancellationToken,
        _timeout: Option<Duration>,
        _encoded: Vec<u8>,
    ) -> BoxFuture<'_, Result<(), RpcCallError>> {
        Box::pin(async { Ok(()) })
    }

    fn closed(&self) -> CancellationToken {
        self.closed.clone()
    }

    fn remote_addr(&self) -> String {
        "test".to_owned()
    }
}

impl ServerCodec for Pipe {
    fn read_message(&self) -> BoxFuture<'_, Result<Vec<u8>, CodecReadError>> {
        Box::pin(async move {
            let mut payloads = self.payloads.lock().await;
            tokio::select! {
                Some(payload) = payloads.recv() => {
                    assert!(!payload.is_empty(), "an empty payload");
                    Ok(payload)
                }
                () = self.closed.cancelled() => {
                    sleep(A_MOMENT / 2).await;
                    Err(CodecReadError::Eof)
                }
            }
        })
    }

    fn close(&self) {
        let on_close = self.on_close.lock().take();
        if let Some(on_close) = on_close {
            on_close();
        }
        self.closed.cancel();
    }
}

struct Connection {
    pipe: Arc<Pipe>,
    client: mpsc::UnboundedSender<Vec<u8>>,
    /// Aborted when the server is forced to stop.
    serving: JoinHandle<()>,
}

impl Connection {
    fn open(server: &Arc<Server>) -> Self {
        let (client, payloads) = mpsc::unbounded_channel();
        let pipe = Arc::new(Pipe {
            payloads: tokio::sync::Mutex::new(payloads),
            closed: CancellationToken::new(),
            on_close: Mutex::new(None),
        });
        let (server, codec) = (Arc::clone(server), Arc::clone(&pipe));
        let serving = async move { server.serve_codec(codec, CodecOption(0)).await };
        Self {
            pipe,
            client,
            serving: tokio::spawn(serving),
        }
    }

    /// Calls `method`, and returns when nothing goes on anymore without something else happening.
    async fn call(&self, method: &str) {
        let call = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"t.{method}"}}"#);
        self.client.send(call.into_bytes()).unwrap();
        sleep(A_MOMENT).await;
    }
}

/// go-zenon-v1 `beginStop` cancels the context that those of all calls derive from.
#[tokio::test(start_paused = true)]
async fn a_stop_ends_the_calls_on_connections_before_it_returns() {
    let calls = Calls::default();
    let server = calls.server(CallThreads::default());
    let conn = Connection::open(&server);
    conn.call("deaf").await;
    let call = calls.deaf();
    // The connection is closed first: a write that is cancelled ends it without a word.
    let ended = Arc::new(Mutex::new(None));
    *conn.pipe.on_close.lock() = Some(Box::new({
        let (call, ended) = (call.clone(), Arc::clone(&ended));
        move || *ended.lock() = Some(call.is_cancelled())
    }));
    server.stop();
    assert_eq!((*ended.lock(), call.is_cancelled()), (Some(false), true));

    let calls = Calls::default();
    let server = calls.server(CallThreads::default());
    let client = dial_in_proc(Arc::clone(&server));
    tokio::spawn(async move { client.call::<()>("t.deaf", Vec::new()).await });
    sleep(A_MOMENT).await;
    server.stop();
    assert!(calls.deaf().is_cancelled(), "in this process");
}

/// The call waits for its slots, which another connection has. It gets them after the stop, whose
/// time is up at once: nobody serves the connection anymore that would tell it.
#[tokio::test(start_paused = true)]
async fn a_call_that_has_no_slots_yet_does_not_run_after_a_stop() {
    let calls = Calls::default();
    let server = calls.server(CallThreads::default());
    server.set_max_concurrent_ws_requests(1);
    let busy = Connection::open(&server);
    busy.call("deaf").await;
    let waiting = Connection::open(&server);
    waiting.call("read").await;
    let patient = Connection::open(&server);
    patient.call("read").await;
    assert_eq!(server.ws_requests_in_flight(), 1);

    server.stop();
    waiting.serving.abort();
    // Where somebody does, the slots are not waited for.
    let served = tokio::time::timeout(A_MOMENT, patient.serving).await;
    served.expect("the end of the connection").unwrap();
    calls.leave.cancel();
    sleep(A_MOMENT).await;
    assert_eq!((calls.read(), server.ws_requests_in_flight()), (0, 0));
}

/// The call has its slots and is about to get a thread when the server is forced to stop.
#[tokio::test(start_paused = true)]
async fn a_call_that_has_no_thread_yet_does_not_run_after_a_stop() {
    let calls = Calls::default();
    let threads = CallThreads {
        calls: AdmissionLimiter::new(1),
        ..CallThreads::default()
    };
    let thread = threads.calls.try_acquire().unwrap();
    let server = calls.server(threads.clone());
    let conn = Connection::open(&server);
    conn.call("read").await;
    assert_eq!(server.ws_requests_in_flight(), 1);

    server.stop();
    conn.serving.abort();
    drop(thread);
    threads.idle().await;
    assert_eq!(calls.read(), 0);
}

/// Also while the server goes on.
#[tokio::test(start_paused = true)]
async fn a_connection_that_is_not_served_anymore_ends_with_its_calls() {
    let calls = Calls::default();
    let server = calls.server(CallThreads::default());
    let conn = Connection::open(&server);
    conn.call("deaf").await;
    conn.serving.abort();
    // Before the end of the connection has been read.
    sleep(A_MOMENT / 4).await;
    assert!(conn.pipe.closed.is_cancelled() && calls.deaf().is_cancelled());
    assert_eq!(
        (server.is_running(), server.active_codec_count()),
        (true, 0)
    );
}

/// go-zenon-v1 `serveConn` defers its cleanup (`internal/rpc/ws.go`): however the reading of a
/// connection ends, its calls are told, and the server waits for them.
#[tokio::test(start_paused = true)]
async fn a_connection_whose_reading_panics_ends_with_its_calls() {
    let calls = Calls::default();
    let server = calls.server(CallThreads::default());
    let conn = Connection::open(&server);
    conn.call("deaf").await;
    conn.client.send(Vec::new()).unwrap();
    sleep(A_MOMENT).await;
    assert!(conn.pipe.closed.is_cancelled() && calls.deaf().is_cancelled());

    server.stop();
    let finished = tokio::time::timeout(A_MOMENT, server.finished()).await;
    assert!(finished.is_err(), "the call goes on");
    calls.leave.cancel();
    let finished = tokio::time::timeout(A_MOMENT, server.finished()).await;
    finished.expect("the end of the call");
    conn.serving.await.unwrap();
}
