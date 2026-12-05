//! JSON-RPC 2.0 `Server`, built-in `rpc` metadata module, and codec lifecycle management.
//!
//! 1:1 port of Go `rpc/server/server.go`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use zenon_common::sync::Mutex;

use crate::rpc::server::admission::{
    AdmissionLimiter, AdmissionPermit, DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS,
};
use crate::rpc::server::client::Client;
use crate::rpc::server::errors::RpcCallError;
use crate::rpc::server::handler::Handler;
use crate::rpc::server::json::{error_message, parse_message};
use crate::rpc::server::metrics::RpcMetrics;
use crate::rpc::server::service::{
    check_max_args, RpcContext, RpcService, ServiceBuilder, ServiceRegistry,
};
use crate::rpc::server::subscription::{
    random_id_generator, IdGenerator, DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN,
};
use crate::rpc::server::types::{CodecOption, CodecReadError, JsonWriter, ServerCodec};
use zenon_common::zdebug;

/// Namespace exposing built-in server metadata methods (`rpc.modules`).
pub const METADATA_API: &str = "rpc";

/// JSON-RPC 2.0 server supporting HTTP, WebSocket, InProc, and custom `ServerCodec` transports.
pub struct Server {
    services: Arc<ServiceRegistry>,
    idgen: IdGenerator,
    running: AtomicBool,
    max_subscriptions_per_conn: AtomicUsize,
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
        let services = Arc::new(ServiceRegistry::new());
        let server = Arc::new(Self {
            services: Arc::clone(&services),
            idgen: random_id_generator(),
            running: AtomicBool::new(true),
            max_subscriptions_per_conn: AtomicUsize::new(DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN),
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
            DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN
        } else {
            n
        };
        self.max_subscriptions_per_conn
            .store(effective, Ordering::Release);
    }

    /// Reports the subscription budget given to each connection.
    pub fn max_subscriptions_per_conn(&self) -> usize {
        self.max_subscriptions_per_conn.load(Ordering::Acquire)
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
    pub fn modules(&self) -> HashMap<String, String> {
        self.services.modules()
    }

    /// Sets a test hook run inside `track_codec` between the running check and registration.
    #[cfg(test)]
    pub(crate) fn set_before_register<F: Fn() + Send + Sync + 'static>(&self, f: F) {
        *self.before_register.lock() = Some(Arc::new(f));
    }

    /// Serves a persistent connection codec until the codec closes or the server is stopped.
    pub async fn serve_codec(&self, codec: Arc<dyn ServerCodec>, _options: CodecOption) {
        if !self.track_codec(&codec) {
            codec.close();
            return;
        }
        let closed = codec.closed();
        let client = Client::init_server_side(
            Arc::clone(&codec),
            Arc::clone(&self.idgen),
            Arc::clone(&self.services),
            Arc::clone(&self.metrics),
            self.max_subscriptions_per_conn(),
        );
        closed.cancelled().await;
        client.close().await;
        codec.close();
        self.untrack_codec(&codec);
    }

    fn track_codec(&self, codec: &Arc<dyn ServerCodec>) -> bool {
        let _guard = self.mu.lock();
        if !self.running.load(Ordering::Acquire) {
            return false;
        }
        let hook = self.before_register.lock().clone();
        if let Some(f) = hook {
            f();
        }
        self.codecs
            .lock()
            .insert(codec.codec_id(), Arc::clone(codec));
        true
    }

    fn untrack_codec(&self, codec: &Arc<dyn ServerCodec>) {
        let _guard = self.mu.lock();
        self.codecs.lock().remove(&codec.codec_id());
    }

    /// Processes a single HTTP JSON-RPC request body (single call or batch).
    /// Subscriptions are disabled in this mode.
    ///
    /// Returns `Some(json_bytes)` for replies, or `None` when the server is stopped,
    /// the body is empty (EOF), or the request consisted solely of notifications.
    pub async fn serve_single_request_bytes(
        &self,
        ctx: RpcContext,
        body: &[u8],
    ) -> Option<Vec<u8>> {
        if !self.running.load(Ordering::Acquire) {
            return None;
        }
        let trimmed = body
            .iter()
            .position(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
            .map(|i| &body[i..])
            .unwrap_or(&[]);
        if trimmed.is_empty() {
            return None;
        }

        let (reqs, is_batch) = match parse_message(trimmed) {
            Ok(parsed) => parsed,
            Err(CodecReadError::BatchTooLarge) => {
                let err = error_message(&RpcCallError::invalid_request("batch too large"));
                let mut out = err.encode().into_bytes();
                out.push(b'\n');
                return Some(out);
            }
            Err(CodecReadError::Eof) => return None,
            Err(_) => {
                let err = error_message(&RpcCallError::invalid_message("parse error"));
                let mut out = err.encode().into_bytes();
                out.push(b'\n');
                return Some(out);
            }
        };

        let dummy_writer: Arc<dyn JsonWriter> = Arc::new(SingleRequestWriter {
            remote: ctx.remote_addr.clone().unwrap_or_default(),
            closed: ctx.cancel.clone(),
        });
        let handler = Handler::new(
            ctx,
            dummy_writer,
            Arc::clone(&self.idgen),
            Arc::clone(&self.services),
            Arc::clone(&self.metrics),
            self.max_subscriptions_per_conn(),
            false,
        );

        let reply_json = if is_batch {
            handler.handle_batch_sync(reqs).await
        } else {
            let msg = reqs.into_iter().next()?;
            handler.handle_msg_sync(msg).await.map(|m| m.encode())
        };

        handler
            .close(RpcCallError::Transport("EOF".to_owned()), None)
            .await;

        reply_json.map(|s| {
            let mut out = s.into_bytes();
            out.push(b'\n');
            out
        })
    }

    /// Stops admitting new codecs and closes every codec registered prior to the snapshot.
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
        for codec in codecs {
            codec.close();
        }
    }
}

/// Built-in `rpc` metadata service exposing `rpc.modules`.
struct RpcMetadataService {
    services: Arc<ServiceRegistry>,
}

impl RpcService for RpcMetadataService {
    fn register(&self, builder: &mut ServiceBuilder) {
        let services = Arc::clone(&self.services);
        builder.method("modules", move |_ctx, args| {
            check_max_args(&args, 0)?;
            let modules = services.modules();
            Ok(serde_json::to_value(modules)?)
        });
    }
}

/// Lightweight `JsonWriter` placeholder for single-request HTTP execution where
/// responses are collected and returned directly rather than pushed asynchronously.
struct SingleRequestWriter {
    remote: String,
    closed: zenon_common::cancel::CancellationToken,
}

impl JsonWriter for SingleRequestWriter {
    fn write_json(
        &self,
        _cancel: zenon_common::cancel::CancellationToken,
        _timeout: Option<std::time::Duration>,
        _encoded: String,
    ) -> crate::BoxFuture<'_, Result<(), RpcCallError>> {
        Box::pin(async { Ok(()) })
    }

    fn closed(&self) -> zenon_common::cancel::CancellationToken {
        self.closed.clone()
    }

    fn remote_addr(&self) -> String {
        self.remote.clone()
    }
}
