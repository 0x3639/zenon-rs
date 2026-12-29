//! JSON-RPC 2.0 `Server`, built-in `rpc` metadata module, and codec lifecycle management.
//!
//! 1:1 port of Go `rpc/server/server.go`.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex;

use crate::rpc::server::admission::{
    AdmissionLimiter, AdmissionPermit, CallThreads, DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS,
    DEFAULT_MAX_CONCURRENT_WS_REQUESTS,
};
use crate::rpc::server::client::Client;
use crate::rpc::server::envelope::{encode_error, first_value, is_blank};
use crate::rpc::server::errors::RpcCallError;
use crate::rpc::server::handler::{ConnLimits, Handler};
use crate::rpc::server::metrics::RpcMetrics;
use crate::rpc::server::raw::NULL;
use crate::rpc::server::service::{
    decode_params, RpcContext, RpcService, ServiceBuilder, ServiceRegistry,
};
use crate::rpc::server::subscription::{random_id_generator, IdGenerator};
use crate::rpc::server::types::{CodecOption, JsonWriter, ServerCodec};
use crate::rpc::transport::conn::{ConnGuard, ConnTracker};
use zenon_common::zdebug;

/// Namespace exposing built-in server metadata methods (`rpc.modules`).
pub const METADATA_API: &str = "rpc";

/// JSON-RPC 2.0 server supporting HTTP, WebSocket, InProc, and custom `ServerCodec` transports.
pub struct Server {
    services: Arc<ServiceRegistry>,
    idgen: IdGenerator,
    running: AtomicBool,
    /// Ends with the server, and with it the contexts of its calls.
    stopped: CancellationToken,
    /// The codecs being served, each for as long as anything of its calls runs.
    served: Arc<ConnTracker>,
    limits: Mutex<ConnLimits>,
    http_requests: Mutex<AdmissionLimiter>,
    metrics: Arc<RpcMetrics>,

    /// Orders codec registration against `stop()`. Never held while calling `codec.close()`,
    /// because closing a codec may re-enter `Server::stop()`.
    mu: Mutex<()>,
    codecs: Mutex<HashMap<usize, Arc<dyn ServerCodec>>>,

    /// Optional test seam invoked inside `track_codec` after the running check and before registration.
    before_register: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Server {
    /// Creates a new RPC server with the built-in `"rpc"` (`rpc.modules`) metadata service registered.
    pub fn new() -> Arc<Self> {
        Self::with_threads(CallThreads::default())
    }

    /// Creates an RPC server like [`Self::new`] whose calls run on `threads`.
    pub fn with_threads(threads: CallThreads) -> Arc<Self> {
        let services = Arc::new(ServiceRegistry::with_threads(threads));
        let server = Arc::new(Self {
            services: Arc::clone(&services),
            idgen: random_id_generator(),
            running: AtomicBool::new(true),
            stopped: CancellationToken::new(),
            served: ConnTracker::new(),
            limits: Mutex::new(ConnLimits::default()),
            http_requests: Mutex::new(AdmissionLimiter::new(DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS)),
            metrics: Arc::new(RpcMetrics::new()),
            mu: Mutex::new(()),
            codecs: Mutex::new(HashMap::new()),
            before_register: Mutex::new(None),
        });
        let meta = RpcMetadataService {
            services: Arc::clone(&services),
        };
        let _ = server.register_name(METADATA_API, &meta);
        server
    }

    /// Sets how many server subscriptions one connection may hold at a time.
    /// Values `< 1` restore `DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN`.
    pub fn set_max_subscriptions_per_conn(&self, n: usize) {
        let effective = if n < 1 {
            ConnLimits::default().subscriptions
        } else {
            n
        };
        self.limits.lock().subscriptions = effective;
    }

    /// Reports the subscription budget given to each connection.
    pub fn max_subscriptions_per_conn(&self) -> usize {
        self.limits.lock().subscriptions
    }

    /// Sets the size of the reply to a batch above which the rest of the batch is refused.
    /// Values `< 1` restore `MAX_BATCH_RESPONSE_BYTES`.
    pub fn set_max_batch_response_bytes(&self, n: usize) {
        let effective = if n < 1 {
            ConnLimits::default().batch_response_bytes
        } else {
            n
        };
        self.limits.lock().batch_response_bytes = effective;
    }

    /// Sets how long the calls of one payload may take together. Zero restores
    /// `DEFAULT_REQUEST_TIMEOUT`.
    pub fn set_request_timeout(&self, timeout: Duration) {
        let effective = if timeout.is_zero() {
            ConnLimits::default().request_timeout
        } else {
            timeout
        };
        self.limits.lock().request_timeout = effective;
    }

    /// Reports how long the calls of one payload may take together.
    pub fn request_timeout(&self) -> Duration {
        self.limits.lock().request_timeout
    }

    /// Sets the server-wide concurrent HTTP JSON-RPC request limit.
    /// Values `< 1` restore `DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS`.
    pub fn set_max_concurrent_http_requests(&self, n: usize) {
        let effective = if n < 1 {
            DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS
        } else {
            n
        };
        *self.http_requests.lock() = AdmissionLimiter::new(effective);
    }

    /// Reports the configured concurrent HTTP request limit.
    pub fn max_concurrent_http_requests(&self) -> usize {
        self.http_requests.lock().limit()
    }

    /// Sets how many calls run at once on all WebSocket connections together. Values `< 1` restore
    /// `DEFAULT_MAX_CONCURRENT_WS_REQUESTS`.
    pub fn set_max_concurrent_ws_requests(&self, n: usize) {
        let effective = if n < 1 {
            DEFAULT_MAX_CONCURRENT_WS_REQUESTS
        } else {
            n
        };
        self.limits.lock().calls = AdmissionLimiter::new(effective);
    }

    /// Reports how many calls may run at once on all WebSocket connections together.
    pub fn max_concurrent_ws_requests(&self) -> usize {
        self.limits.lock().calls.limit()
    }

    /// Reports how many calls are running on WebSocket connections.
    pub fn ws_requests_in_flight(&self) -> usize {
        self.limits.lock().calls.in_flight()
    }

    /// Reports how many HTTP admission slots are currently in flight.
    pub fn http_requests_in_flight(&self) -> usize {
        self.http_requests.lock().in_flight()
    }

    /// Non-blockingly acquires an HTTP admission slot, returning `None` if saturated.
    pub fn try_acquire_http_slot(&self) -> Option<AdmissionPermit> {
        let limiter = self.http_requests.lock().clone();
        let permit = limiter.try_acquire();
        if permit.is_none() {
            self.metrics.inc_overloaded_http();
        }
        permit
    }

    /// Registers an RPC service under `name`.
    pub fn register_name(&self, name: &str, receiver: &dyn RpcService) -> Result<(), RpcCallError> {
        self.services.register_name(name, receiver)
    }

    /// Returns the server's metrics counters.
    pub fn metrics(&self) -> &Arc<RpcMetrics> {
        &self.metrics
    }

    /// Returns the number of currently tracked active codecs.
    pub fn active_codec_count(&self) -> usize {
        self.codecs.lock().len()
    }

    /// Returns whether the server is currently running.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// Returns registered modules (`name -> "1.0"`).
    pub fn modules(&self) -> BTreeMap<String, String> {
        self.services.modules()
    }

    /// Sets a test hook run inside `track_codec` between the running check and registration.
    #[cfg(test)]
    pub(crate) fn set_before_register<F: Fn() + Send + Sync + 'static>(&self, f: F) {
        *self.before_register.lock() = Some(Arc::new(f));
    }

    /// Serves a persistent connection codec until the codec closes or the server is stopped. If this
    /// is dropped before, the codec and its calls end as well.
    pub async fn serve_codec(&self, codec: Arc<dyn ServerCodec>, _options: CodecOption) {
        let Some(served) = self.track_codec(&codec) else {
            codec.close();
            return;
        };
        let serving = Serving {
            server: self,
            codec,
            closing: self.stopped.child_token(),
        };
        let closed = serving.codec.closed();
        let client = Client::serve(
            Arc::clone(&serving.codec),
            Arc::clone(&self.idgen),
            Arc::clone(&self.services),
            Arc::clone(&self.metrics),
            self.limits.lock().clone(),
            serving.closing.clone(),
            Some(served),
        );
        closed.cancelled().await;
        client.close().await;
    }

    /// Waits until nothing runs anymore of the calls on the codecs of a stopped server (go-zenon-v1
    /// `rpcLifecycle.wait`): it serves no more codecs, and each counts until its last call is over.
    pub async fn finished(&self) {
        self.served.wait_idle().await;
    }

    /// Counts a codec that is about to be served. `None` once the server is stopped.
    fn track_codec(&self, codec: &Arc<dyn ServerCodec>) -> Option<ConnGuard> {
        let _guard = self.mu.lock();
        if !self.running.load(Ordering::Acquire) {
            return None;
        }
        let hook = self.before_register.lock().clone();
        if let Some(f) = hook {
            f();
        }
        self.codecs
            .lock()
            .insert(codec.codec_id(), Arc::clone(codec));
        Some(self.served.track())
    }

    fn untrack_codec(&self, codec: &Arc<dyn ServerCodec>) {
        let _guard = self.mu.lock();
        self.codecs.lock().remove(&codec.codec_id());
    }

    /// Processes a single HTTP JSON-RPC request body (single call or batch).
    /// Subscriptions are disabled in this mode.
    ///
    /// Returns `Some(json_bytes)` for replies, or `None` when the body is empty or the request
    /// consisted solely of notifications and replies. On a stopped server a call answers
    /// `context canceled` and a batch, which stops before its next call, may be left empty.
    pub async fn serve_single_request_bytes(
        &self,
        ctx: RpcContext,
        body: &[u8],
    ) -> Option<Vec<u8>> {
        if is_blank(body) {
            return None;
        }
        let value = match first_value(body) {
            Ok(value) => &body[value],
            Err(err) => return Some(line(encode_error(NULL, &err.error()))),
        };

        let dummy_writer: Arc<dyn JsonWriter> = Arc::new(SingleRequestWriter {
            remote: ctx.remote_addr.clone().unwrap_or_default(),
            closed: ctx.cancel.clone(),
        });
        let cancel = ctx.cancel.clone();
        let handler = Handler::new(
            ctx,
            dummy_writer,
            Arc::clone(&self.idgen),
            Arc::clone(&self.services),
            Arc::clone(&self.metrics),
            self.limits.lock().clone(),
            false,
        );

        let reply = {
            let mut answer = std::pin::pin!(handler.answer_payload(value));
            tokio::select! {
                biased;
                () = self.stopped.cancelled() => {
                    cancel.cancel();
                    answer.await
                }
                reply = &mut answer => reply,
            }
        };

        handler
            .close(RpcCallError::Transport("EOF".to_owned()), None)
            .await;

        reply.map(line)
    }

    /// Stops admitting new codecs, closes every codec registered prior to the snapshot, and ends the
    /// context of every call.
    ///
    /// Lock-free during `codec.close()` so re-entrant `Server::stop()` calls return immediately.
    pub fn stop(&self) {
        let codecs: Vec<Arc<dyn ServerCodec>> = {
            let _guard = self.mu.lock();
            if self
                .running
                .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return;
            }
            self.codecs.lock().values().cloned().collect()
        };

        zdebug!("RPC server shutting down");
        // First, as a codec on which a write is cancelled ends without telling the client.
        for codec in codecs {
            codec.close();
        }
        self.stopped.cancel();
    }
}

/// A codec that a server serves. When it does not anymore, it ends as in [`Server::stop`].
struct Serving<'a> {
    server: &'a Server,
    codec: Arc<dyn ServerCodec>,
    closing: CancellationToken,
}

impl Drop for Serving<'_> {
    fn drop(&mut self) {
        self.codec.close();
        self.closing.cancel();
        self.server.untrack_codec(&self.codec);
    }
}

/// Ends an HTTP reply with a newline.
fn line(mut reply: Vec<u8>) -> Vec<u8> {
    reply.push(b'\n');
    reply
}

/// Built-in `rpc` metadata service exposing `rpc.modules`.
struct RpcMetadataService {
    services: Arc<ServiceRegistry>,
}

impl RpcService for RpcMetadataService {
    fn register(&self, builder: &mut ServiceBuilder) {
        let services = Arc::clone(&self.services);
        builder.method("modules", move |_ctx, params| {
            decode_params(&params, 0, 0)?;
            Ok(services.modules())
        });
    }
}

/// Lightweight `JsonWriter` placeholder for single-request HTTP execution where
/// responses are collected and returned directly rather than pushed asynchronously.
struct SingleRequestWriter {
    remote: String,
    closed: CancellationToken,
}

impl JsonWriter for SingleRequestWriter {
    fn write_json(
        &self,
        _cancel: CancellationToken,
        _timeout: Option<std::time::Duration>,
        _encoded: Vec<u8>,
    ) -> crate::BoxFuture<'_, Result<(), RpcCallError>> {
        Box::pin(async { Ok(()) })
    }

    fn closed(&self) -> CancellationToken {
        self.closed.clone()
    }

    fn remote_addr(&self) -> String {
        self.remote.clone()
    }
}
