//! JSON-RPC 2.0 `Client` supporting HTTP, WebSocket, InProc, StdIO, batches, and subscriptions.
//!
//! 1:1 port of Go `rpc/server/client.go`.

use std::collections::HashMap;
use std::pin::pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use zenon_common::cancel::CancellationToken;
use zenon_common::errors::format_panic_payload;
use zenon_common::panics::Catch;
use zenon_common::sync::Mutex;
use zenon_common::zerror;

use crate::rpc::server::admission::ConnAdmission;
use crate::rpc::server::envelope::{encode_error, first_value};
use crate::rpc::server::errors::RpcCallError;
use crate::rpc::server::handler::{ConnLimits, Handler, RequestOp};
use crate::rpc::server::http::{check_batch_response, HttpTransport, ERR_MISSING_BATCH_RESPONSE};
use crate::rpc::server::json::{
    encode_batch, JsonRpcMessage, MAX_BATCH_REQUESTS, SUBSCRIBE_METHOD_SUFFIX,
    UNSUBSCRIBE_METHOD_SUFFIX, VSN,
};
use crate::rpc::server::metrics::RpcMetrics;
use crate::rpc::server::raw::{RawJson, NULL};
use crate::rpc::server::service::{RpcContext, RpcService, ServiceRegistry};
use crate::rpc::server::subscription::{
    random_id_generator, ClientSubscription, IdGenerator, PreparedClientSub, UnsubscribeFn,
    ERR_NOTIFICATIONS_UNSUPPORTED,
};
use crate::rpc::server::types::{CodecReadError, ServerCodec};
use crate::rpc::server::websocket::WebsocketCodec;
use crate::rpc::transport::conn::ConnGuard;

pub const DEFAULT_DIAL_TIMEOUT: Duration = Duration::from_secs(10);
pub const SUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(5);

pub const ERR_CLIENT_QUIT: &str = "client is closed";
pub const ERR_NO_RESULT: &str = "no result in JSON-RPC response";
pub const ERR_DEAD: &str = "connection lost";
pub const ERR_RECONNECTED: &str = "client reconnected";

/// One element of a JSON-RPC batch call.
#[derive(Debug, Clone)]
pub struct BatchElem {
    pub method: String,
    pub args: Vec<Value>,
    /// Populated with the raw decoded JSON result on success.
    pub result: Option<Value>,
    /// Populated with any per-request RPC error or `ERR_MISSING_BATCH_RESPONSE`.
    pub error: Option<RpcCallError>,
}

impl BatchElem {
    pub fn new(method: impl Into<String>, args: Vec<Value>) -> Self {
        Self {
            method: method.into(),
            args,
            result: None,
            error: None,
        }
    }

    fn set_response(&mut self, resp: &JsonRpcMessage) {
        if let Some(ref err) = resp.error {
            self.error = Some(RpcCallError::Json(err.clone()));
        } else if let Some(ref raw) = resp.result {
            match serde_json::from_str::<Value>(raw.get()) {
                Ok(v) => self.result = Some(v),
                Err(e) => self.error = Some(RpcCallError::default_code(e.to_string())),
            }
        } else {
            self.error = Some(RpcCallError::Transport(ERR_NO_RESULT.to_owned()));
        }
    }
}

/// Async factory invoked by a reconnectable `Client` to establish its initial
/// `ServerCodec` and to reconnect after a write failure (`rpc/server/client.go:579-614`).
pub type ReconnectFn = Arc<
    dyn Fn() -> crate::BoxFuture<'static, Result<Arc<dyn ServerCodec>, RpcCallError>> + Send + Sync,
>;

#[derive(Default)]
struct SessionState {
    inflight: Option<Vec<String>>,
    read_exited: bool,
}

struct CodecSession {
    codec: Arc<dyn ServerCodec>,
    handler: Arc<Handler>,
    state: Arc<Mutex<SessionState>>,
    read_handle: tokio::sync::Mutex<Option<JoinHandle<()>>>,
    session_closing: CancellationToken,
}

enum ClientTransport {
    Http(Arc<HttpTransport>),
    Codec {
        session: Mutex<Arc<CodecSession>>,
        write_lock: tokio::sync::Mutex<()>,
        reconnect: Option<ReconnectFn>,
        idgen: IdGenerator,
        metrics: Arc<RpcMetrics>,
        limits: ConnLimits,
        closing: CancellationToken,
    },
}

/// JSON-RPC 2.0 client (also drives server-side connection dispatch for `ServeCodec`).
pub struct Client {
    id_counter: AtomicU32,
    services: Arc<ServiceRegistry>,
    transport: ClientTransport,
}

impl Client {
    /// Connects to an RPC server given a URL (`http`, `https`, `ws`, `wss`, `stdio`).
    pub async fn dial(raw_url: &str) -> Result<Arc<Self>, RpcCallError> {
        let scheme = raw_url
            .split_once("://")
            .map(|(s, _)| s.to_ascii_lowercase())
            .ok_or_else(|| {
                RpcCallError::Transport(format!("invalid URL {raw_url:?}: missing scheme"))
            })?;
        match scheme.as_str() {
            "http" | "https" => Self::dial_http(raw_url),
            "ws" | "wss" => Self::dial_websocket(raw_url, "").await,
            "stdio" => Ok(crate::rpc::server::stdio::dial_stdio()),
            scheme => Err(RpcCallError::Transport(format!(
                "no known transport for URL scheme \"{scheme}\""
            ))),
        }
    }

    /// Creates an HTTP JSON-RPC client (one connection per request).
    pub fn dial_http(endpoint: &str) -> Result<Arc<Self>, RpcCallError> {
        let transport = HttpTransport::new(endpoint.to_owned())?;
        Ok(Arc::new(Self {
            id_counter: AtomicU32::new(0),
            services: Arc::new(ServiceRegistry::new()),
            transport: ClientTransport::Http(transport),
        }))
    }

    /// Connects a WebSocket JSON-RPC client (reconnectable, matching Go `DialWebsocket`).
    pub async fn dial_websocket(endpoint: &str, origin: &str) -> Result<Arc<Self>, RpcCallError> {
        let ep = endpoint.to_owned();
        let orig = origin.to_owned();
        let reconnect: ReconnectFn = Arc::new(move || {
            let ep = ep.clone();
            let orig = orig.clone();
            Box::pin(async move {
                let codec = WebsocketCodec::connect(&ep, &orig).await?;
                Ok(codec as Arc<dyn ServerCodec>)
            })
        });
        Self::new_with_reconnect(reconnect).await
    }

    /// Wraps an already-connected non-reconnectable `ServerCodec` into a client (matches
    /// Go `DialIO` / `initClient` with `reconnectFunc == nil`).
    pub fn from_codec(codec: Arc<dyn ServerCodec>) -> Arc<Self> {
        Self::init_server_side(
            codec,
            random_id_generator(),
            Arc::new(ServiceRegistry::new()),
            Arc::new(RpcMetrics::new()),
            ConnLimits::default(),
        )
    }

    /// Wraps an already-connected `ServerCodec` into a reconnectable `Client` (used by `dial_in_proc`).
    pub fn from_codec_with_reconnect(
        codec: Arc<dyn ServerCodec>,
        reconnect: ReconnectFn,
    ) -> Arc<Self> {
        let services = Arc::new(ServiceRegistry::new());
        let idgen = random_id_generator();
        let metrics = Arc::new(RpcMetrics::new());
        let limits = ConnLimits::default();
        let closing = CancellationToken::new();
        let session = Self::spawn_session(
            codec,
            Arc::clone(&idgen),
            Arc::clone(&services),
            Arc::clone(&metrics),
            limits.clone(),
            &closing,
            None,
        );
        Arc::new(Self {
            id_counter: AtomicU32::new(0),
            services,
            transport: ClientTransport::Codec {
                session: Mutex::new(session),
                write_lock: tokio::sync::Mutex::new(()),
                reconnect: Some(reconnect),
                idgen,
                metrics,
                limits,
                closing,
            },
        })
    }

    /// Creates a reconnectable connection-oriented `Client` backed by `reconnect`.
    ///
    /// When an in-flight write fails, the client reconnects using `reconnect`, starts a new
    /// read loop, and retries writing the exact same in-flight request (matching Go
    /// `rpc/server/client.go:579-614`).
    pub async fn new_with_reconnect(reconnect: ReconnectFn) -> Result<Arc<Self>, RpcCallError> {
        let initial_codec = reconnect().await?;
        let services = Arc::new(ServiceRegistry::new());
        let idgen = random_id_generator();
        let metrics = Arc::new(RpcMetrics::new());
        let limits = ConnLimits::default();
        let closing = CancellationToken::new();
        let session = Self::spawn_session(
            initial_codec,
            Arc::clone(&idgen),
            Arc::clone(&services),
            Arc::clone(&metrics),
            limits.clone(),
            &closing,
            None,
        );
        Ok(Arc::new(Self {
            id_counter: AtomicU32::new(0),
            services,
            transport: ClientTransport::Codec {
                session: Mutex::new(session),
                write_lock: tokio::sync::Mutex::new(()),
                reconnect: Some(reconnect),
                idgen,
                metrics,
                limits,
                closing,
            },
        }))
    }

    fn spawn_session(
        codec: Arc<dyn ServerCodec>,
        idgen: IdGenerator,
        services: Arc<ServiceRegistry>,
        metrics: Arc<RpcMetrics>,
        limits: ConnLimits,
        client_closing: &CancellationToken,
        served: Option<ConnGuard>,
    ) -> Arc<CodecSession> {
        let session_closing = client_closing.child_token();
        let admission = ConnAdmission::new(limits.calls.clone());
        let mut base_ctx = RpcContext::new(session_closing.child_token());
        base_ctx.remote_addr = Some(codec.remote_addr());
        let handler = Handler::new(
            base_ctx,
            codec.clone(),
            idgen,
            services,
            metrics,
            limits,
            true,
        );

        let state = Arc::new(Mutex::new(SessionState::default()));
        let read_codec = Arc::clone(&codec);
        let read_handler = Arc::clone(&handler);
        let read_state = Arc::clone(&state);
        let read_closing = session_closing.clone();

        let read_handle = tokio::spawn(async move {
            // The loop returns when nothing of the calls runs anymore.
            let _served = served;
            Self::read_loop(
                read_codec,
                read_handler,
                read_state,
                admission,
                read_closing,
            )
            .await;
        });

        Arc::new(CodecSession {
            codec,
            handler,
            state,
            read_handle: tokio::sync::Mutex::new(Some(read_handle)),
            session_closing,
        })
    }

    /// Initializes a connection-oriented `Client` with the given services and subscription limit
    /// (client transports; a `Server` uses [`Self::serve`]).
    pub(crate) fn init_server_side(
        codec: Arc<dyn ServerCodec>,
        idgen: IdGenerator,
        services: Arc<ServiceRegistry>,
        metrics: Arc<RpcMetrics>,
        limits: ConnLimits,
    ) -> Arc<Self> {
        let closing = CancellationToken::new();
        Self::serve(codec, idgen, services, metrics, limits, closing, None)
    }

    /// Serves `codec` until it closes. The calls end with `closing`, and `served` is given back when
    /// nothing of them runs anymore.
    pub(crate) fn serve(
        codec: Arc<dyn ServerCodec>,
        idgen: IdGenerator,
        services: Arc<ServiceRegistry>,
        metrics: Arc<RpcMetrics>,
        limits: ConnLimits,
        closing: CancellationToken,
        served: Option<ConnGuard>,
    ) -> Arc<Self> {
        let session = Self::spawn_session(
            codec,
            Arc::clone(&idgen),
            Arc::clone(&services),
            Arc::clone(&metrics),
            limits.clone(),
            &closing,
            served,
        );

        Arc::new(Self {
            id_counter: AtomicU32::new(0),
            services,
            transport: ClientTransport::Codec {
                session: Mutex::new(session),
                write_lock: tokio::sync::Mutex::new(()),
                reconnect: None,
                idgen,
                metrics,
                limits,
                closing,
            },
        })
    }

    async fn read_loop(
        codec: Arc<dyn ServerCodec>,
        handler: Arc<Handler>,
        state: Arc<Mutex<SessionState>>,
        admission: ConnAdmission,
        closing: CancellationToken,
    ) {
        let calls = Self::read_calls(&*codec, &handler, &admission, &closing);
        // What follows must happen in any case (go-zenon-v1 `serveConn` defers it).
        let close_err = Catch(pin!(calls)).await.unwrap_or_else(|payload| {
            let reason = format_panic_payload(&*payload);
            zerror!(target: zenon_common::logs::targets::RPC, err = %reason, "RPC connection crashed");
            RpcCallError::Transport(reason)
        });
        codec.close();

        // Go `client.go:656-659`: atomically mark `read_exited = true` and fail all
        // non-skipped pending requests under `state.lock()` (strict lock order
        // `sess.state -> handler.resp_wait`, never held across `.await`).
        {
            let mut st = state.lock();
            st.read_exited = true;
            handler.cancel_all_requests(&close_err, st.inflight.as_deref());
        }
        handler.close_tasks_and_subs().await;
    }

    /// Serves what `codec` reads, and returns why that has ended.
    async fn read_calls(
        codec: &dyn ServerCodec,
        handler: &Arc<Handler>,
        admission: &ConnAdmission,
        closing: &CancellationToken,
    ) -> RpcCallError {
        loop {
            let mut payload = match codec.read_message().await {
                Ok(payload) => payload,
                Err(CodecReadError::Syntax(reason)) => {
                    let err = RpcCallError::parse_error(reason.clone());
                    codec.finish(Some(encode_error(NULL, &err))).await;
                    break RpcCallError::Transport(reason);
                }
                Err(err) => break RpcCallError::Transport(err.to_string()),
            };
            if handler.take_replies(&payload) {
                continue;
            }
            // Something cut off ends the connection without a word, anything else that is not
            // JSON after an error.
            match first_value(&payload) {
                Ok(value) => {
                    payload.truncate(value.end);
                    payload.drain(..value.start);
                }
                Err(err) => {
                    let last = (!err.truncated).then(|| encode_error(NULL, &err.error()));
                    codec.finish(last).await;
                    break RpcCallError::Transport(err.reason);
                }
            }
            handler.reap_completed_tasks().await;
            let slots = async { (admission.reply().await, admission.call().await) };
            let (reply_slot, slots) = tokio::select! {
                biased;
                () = closing.cancelled() => {
                    break RpcCallError::Transport(ERR_CLIENT_QUIT.to_owned());
                }
                slots = slots => slots,
            };
            match slots {
                Some(slots) => handler.handle_payload(payload, reply_slot, slots).await,
                None => handler.refuse_payload(payload, reply_slot).await,
            }
        }
    }

    /// Registers a reverse-call service on this client connection.
    pub fn register_name(&self, name: &str, receiver: &dyn RpcService) -> Result<(), RpcCallError> {
        self.services.register_name(name, receiver)
    }

    /// Sets a custom HTTP header (no-op for non-HTTP transports).
    pub fn set_header(&self, key: &str, value: &str) {
        if let ClientTransport::Http(ref http) = self.transport {
            http.set_header(key, value);
        }
    }

    /// Closes the client and cancels all in-flight requests/subscriptions.
    /// No-op for HTTP clients (matching Go `Client.Close`).
    pub async fn close(&self) {
        if let ClientTransport::Codec {
            session, closing, ..
        } = &self.transport
        {
            // Atomically set `closing` and snapshot the active session under `session.lock()`
            // so a concurrent reconnect cannot install a new session after `close()`.
            let sess = {
                let guard = session.lock();
                closing.cancel();
                Arc::clone(&guard)
            };
            // Go `client.go:152-155, 631-638`: cancel pending calls & subscriptions with
            // `ERR_CLIENT_QUIT` BEFORE closing the codec so waiting calls receive
            // `"client is closed"` and active subscriptions end with `Ok(())`.
            let quit_err = RpcCallError::Transport(ERR_CLIENT_QUIT.to_owned());
            sess.session_closing.cancel();
            {
                let mut st = sess.state.lock();
                st.read_exited = true;
                sess.handler.cancel_all_requests(&quit_err, None);
            }
            sess.codec.close();
            if let Some(handle) = sess.read_handle.lock().await.take() {
                let _ = handle.await;
            }
            sess.handler.close_tasks_and_subs().await;
        }
    }

    fn next_id(&self) -> RawJson {
        let id = self
            .id_counter
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        RawJson::from_validated(&id.to_string())
    }

    fn new_message(
        &self,
        method: &str,
        params: &[Value],
        with_id: bool,
    ) -> Result<JsonRpcMessage, RpcCallError> {
        let params_raw = if params.is_empty() {
            None
        } else {
            Some(RawJson::from_serialize(params)?)
        };
        Ok(JsonRpcMessage {
            version: VSN.to_owned(),
            id: if with_id { Some(self.next_id()) } else { None },
            method: method.to_owned(),
            params: params_raw,
            ..JsonRpcMessage::default()
        })
    }

    /// Calls `rpc.modules` to list available RPC namespaces on the server.
    pub async fn supported_modules(&self) -> Result<HashMap<String, String>, RpcCallError> {
        self.call_with_timeout("rpc.modules", vec![], Some(SUBSCRIBE_TIMEOUT))
            .await
    }

    /// Performs a JSON-RPC call and deserializes the result into `T`.
    pub async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        args: Vec<Value>,
    ) -> Result<T, RpcCallError> {
        self.call_context(CancellationToken::new(), None, method, args)
            .await
    }

    /// Performs a JSON-RPC call with a timeout.
    pub async fn call_with_timeout<T: DeserializeOwned>(
        &self,
        method: &str,
        args: Vec<Value>,
        timeout: Option<Duration>,
    ) -> Result<T, RpcCallError> {
        self.call_context(CancellationToken::new(), timeout, method, args)
            .await
    }

    /// Performs a JSON-RPC call with cancellation and optional timeout.
    pub async fn call_context<T: DeserializeOwned>(
        &self,
        cancel: CancellationToken,
        timeout: Option<Duration>,
        method: &str,
        args: Vec<Value>,
    ) -> Result<T, RpcCallError> {
        let deadline = timeout.map(|d| tokio::time::Instant::now() + d);
        let msg = self.new_message(method, &args, true)?;
        let (resp, _) = self.send_single(cancel, deadline, msg, None).await?;
        if let Some(err) = resp.error {
            return Err(RpcCallError::Json(err));
        }
        let Some(raw) = resp.result else {
            return Err(RpcCallError::Transport(ERR_NO_RESULT.to_owned()));
        };
        serde_json::from_str::<T>(raw.get()).map_err(|e| RpcCallError::default_code(e.to_string()))
    }

    /// Sends a JSON-RPC notification (no ID, no response expected).
    pub async fn notify(
        &self,
        cancel: CancellationToken,
        method: &str,
        args: Vec<Value>,
    ) -> Result<(), RpcCallError> {
        let msg = self.new_message(method, &args, false)?;
        let val = msg.encode();
        match &self.transport {
            ClientTransport::Http(http) => {
                let _ = http.do_request(cancel, None, &val).await?;
                Ok(())
            }
            ClientTransport::Codec { .. } => {
                let _ = self.write_with_reconnect(&cancel, None, val, None).await?;
                Ok(())
            }
        }
    }

    /// Sends a batch of JSON-RPC calls and populates each `BatchElem`'s `result` or `error`.
    pub async fn batch_call(&self, elems: &mut [BatchElem]) -> Result<(), RpcCallError> {
        self.batch_call_context(CancellationToken::new(), None, elems)
            .await
    }

    /// Sends a batch of JSON-RPC calls with cancellation and optional timeout.
    pub async fn batch_call_context(
        &self,
        cancel: CancellationToken,
        timeout: Option<Duration>,
        elems: &mut [BatchElem],
    ) -> Result<(), RpcCallError> {
        if elems.len() > MAX_BATCH_REQUESTS {
            return Err(RpcCallError::invalid_request("batch too large"));
        }
        let deadline = timeout.map(|d| tokio::time::Instant::now() + d);
        let mut msgs = Vec::with_capacity(elems.len());
        let mut by_id = HashMap::with_capacity(elems.len());
        for (i, elem) in elems.iter().enumerate() {
            let msg = self.new_message(&elem.method, &elem.args, true)?;
            by_id.insert(msg.id_str().to_owned(), i);
            msgs.push(msg);
        }

        match &self.transport {
            ClientTransport::Http(http) => {
                let payload = encode_batch(&msgs);
                let rem = remaining_timeout(deadline)?;
                let body = http.do_request(cancel, rem, &payload).await?;
                let resps: Option<Vec<Option<JsonRpcMessage>>> = serde_json::from_slice(&body)
                    .map_err(|e| RpcCallError::default_code(e.to_string()))?;
                let resps = resps.unwrap_or_default();
                check_batch_response(&msgs, &resps)?;
                for resp in resps.into_iter().flatten() {
                    if let Some(idx) = by_id.remove(resp.id_str()) {
                        elems[idx].set_response(&resp);
                    }
                }
                for (_, idx) in by_id {
                    elems[idx].error = Some(RpcCallError::Transport(
                        ERR_MISSING_BATCH_RESPONSE.to_owned(),
                    ));
                }
                Ok(())
            }
            ClientTransport::Codec { .. } => {
                let (resp_tx, mut resp_rx) = mpsc::unbounded_channel();
                let ids: Vec<String> = msgs.iter().map(|m| m.id_str().to_owned()).collect();
                let op = Arc::new(Mutex::new(RequestOp {
                    ids,
                    resp_tx,
                    answered: 0,
                    pending_sub: None,
                }));
                let payload = encode_batch(&msgs);
                let active_sess = self
                    .write_with_reconnect(&cancel, deadline, payload, Some(&op))
                    .await?;

                for _ in 0..elems.len() {
                    let next = wait_resp(&mut resp_rx, &cancel, deadline).await;
                    match next {
                        Ok(resp) => {
                            if let Some(&idx) = by_id.get(resp.id_str()) {
                                elems[idx].set_response(&resp);
                            }
                        }
                        Err(e) => {
                            active_sess.handler.remove_request_op(&op);
                            return Err(e);
                        }
                    }
                }
                Ok(())
            }
        }
    }

    /// Subscribes to `<namespace>.subscribe` and returns a typed `ClientSubscription<T>`.
    pub async fn subscribe<T: DeserializeOwned + Send + 'static>(
        self: &Arc<Self>,
        namespace: &str,
        args: Vec<Value>,
        channel_buf: usize,
    ) -> Result<ClientSubscription<T>, RpcCallError> {
        self.subscribe_context(
            CancellationToken::new(),
            Some(SUBSCRIBE_TIMEOUT),
            namespace,
            args,
            channel_buf,
        )
        .await
    }

    /// Subscribes with explicit cancellation and timeout.
    pub async fn subscribe_context<T: DeserializeOwned + Send + 'static>(
        self: &Arc<Self>,
        cancel: CancellationToken,
        timeout: Option<Duration>,
        namespace: &str,
        args: Vec<Value>,
        channel_buf: usize,
    ) -> Result<ClientSubscription<T>, RpcCallError> {
        if matches!(self.transport, ClientTransport::Http(_)) {
            return Err(RpcCallError::default_code(ERR_NOTIFICATIONS_UNSUPPORTED));
        }

        let deadline = timeout.map(|d| tokio::time::Instant::now() + d);
        let prepared = PreparedClientSub::new();
        let method = format!("{namespace}{SUBSCRIBE_METHOD_SUFFIX}");
        let msg = self.new_message(&method, &args, true)?;
        let (resp, active_handler) = self
            .send_single(cancel, deadline, msg, Some(prepared.entry))
            .await?;
        let handler = active_handler
            .ok_or_else(|| RpcCallError::default_code(ERR_NOTIFICATIONS_UNSUPPORTED))?;
        if let Some(err) = resp.error {
            return Err(RpcCallError::Json(err));
        }
        let Some(raw) = resp.result else {
            return Err(RpcCallError::Transport(ERR_NO_RESULT.to_owned()));
        };
        let sub_id: String = serde_json::from_str(raw.get())
            .map_err(|e| RpcCallError::default_code(e.to_string()))?;

        let client_weak = Arc::downgrade(self);
        let unsub_fn: UnsubscribeFn = Arc::new(move |ns: String, id: String| {
            let weak = client_weak.clone();
            Box::pin(async move {
                let Some(client) = weak.upgrade() else {
                    return Err(RpcCallError::Transport(ERR_CLIENT_QUIT.to_owned()));
                };
                let unsub_method = format!("{ns}{UNSUBSCRIBE_METHOD_SUFFIX}");
                client
                    .call_with_timeout::<bool>(
                        &unsub_method,
                        vec![Value::String(id)],
                        Some(SUBSCRIBE_TIMEOUT),
                    )
                    .await
            })
        });

        let (sub, _handle) = ClientSubscription::<T>::spawn_from_prepared(
            namespace.to_owned(),
            sub_id,
            handler.root_cancel(),
            unsub_fn,
            channel_buf,
            SUBSCRIBE_TIMEOUT,
            prepared.in_rx,
            prepared.quit_tx,
            prepared.quit_rx,
            prepared.forward_done,
        );
        Ok(sub)
    }

    /// Unified write + reconnect-and-retry path shared by `call`, `batch_call_context`,
    /// `notify`, and `subscribe` (matching Go `rpc/server/client.go:565-700`).
    async fn write_with_reconnect(
        &self,
        cancel: &CancellationToken,
        deadline: Option<tokio::time::Instant>,
        payload: String,
        op: Option<&Arc<Mutex<RequestOp>>>,
    ) -> Result<Arc<CodecSession>, RpcCallError> {
        let ClientTransport::Codec {
            session,
            write_lock,
            reconnect,
            idgen,
            metrics,
            limits,
            closing,
        } = &self.transport
        else {
            return Err(RpcCallError::Transport(ERR_DEAD.to_owned()));
        };

        if closing.is_cancelled() {
            return Err(RpcCallError::Transport(ERR_CLIENT_QUIT.to_owned()));
        }

        // Go `client.go:565-576`: acquiring the write lock respects closing, cancel, and deadline.
        let _guard = acquire_write_lock(write_lock, closing, cancel, deadline).await?;
        if closing.is_cancelled() {
            return Err(RpcCallError::Transport(ERR_CLIENT_QUIT.to_owned()));
        }

        let op_ids: Option<Vec<String>> = op.map(|o| o.lock().ids.clone());
        let sess = Arc::clone(&session.lock());
        // Check deadline BEFORE registering `op` / setting `inflight` so an expired
        // deadline never leaves stale state.
        let write_timeout = remaining_timeout(deadline)?;
        let already_dead = {
            let mut st = sess.state.lock();
            if st.read_exited {
                true
            } else {
                if let Some(op) = op {
                    sess.handler.add_request_op(Arc::clone(op));
                }
                st.inflight = op_ids.clone();
                false
            }
        };

        let write_res = if already_dead {
            Err(RpcCallError::Transport(ERR_DEAD.to_owned()))
        } else {
            sess.codec
                .write_json(cancel.clone(), write_timeout, payload.clone().into_bytes())
                .await
        };

        match write_res {
            Ok(()) => {
                // Go `client.go:692-700`: atomically clear `inflight` and, if `read_loop`
                // already exited while replies are still outstanding (`answered < ids.len()`),
                // remove the op and deliver `ERR_DEAD` on its response channel (keeping any
                // already-delivered replies intact!).
                {
                    let mut st = sess.state.lock();
                    st.inflight = None;
                    if st.read_exited {
                        if let Some(op) = op {
                            sess.handler.fail_outstanding_op(
                                op,
                                RpcCallError::Transport(ERR_DEAD.to_owned()),
                            );
                        }
                    }
                }
                Ok(sess)
            }
            Err(err) => {
                if !already_dead {
                    let mut st = sess.state.lock();
                    st.inflight = None;
                    if let Some(op) = op {
                        sess.handler.remove_request_op(op);
                    }
                }
                if closing.is_cancelled() {
                    return Err(RpcCallError::Transport(ERR_CLIENT_QUIT.to_owned()));
                }
                if cancel.is_cancelled() {
                    return Err(err);
                }
                // Go `client.go:597-599`: non-reconnectable client returns `errDead` ("connection lost").
                let Some(reconnect_fn) = reconnect else {
                    return Err(RpcCallError::Transport(ERR_DEAD.to_owned()));
                };

                // Go `client.go:601-605`: bound reconnect dial with remaining caller deadline,
                // defaulting to `DEFAULT_DIAL_TIMEOUT` (10s) when no deadline is set.
                let dial_timeout = match remaining_timeout(deadline)? {
                    Some(rem) => rem,
                    None => DEFAULT_DIAL_TIMEOUT,
                };
                let new_codec = tokio::select! {
                    _ = cancel.cancelled() => {
                        return Err(RpcCallError::Transport("context canceled".to_owned()));
                    }
                    dialed = tokio::time::timeout(dial_timeout, reconnect_fn()) => {
                        match dialed {
                            Ok(Ok(c)) => c,
                            Ok(Err(e)) => return Err(e),
                            Err(_) => {
                                return Err(RpcCallError::Transport(
                                    "context deadline exceeded".to_owned(),
                                ));
                            }
                        }
                    }
                };

                // Go `client.go:615-617`: atomically check `closing` and swap `session` under
                // `session.lock()` so `close()` cannot race with installing `new_sess`.
                let (old_sess, new_sess) = {
                    let mut guard = session.lock();
                    if closing.is_cancelled() {
                        drop(guard);
                        new_codec.close();
                        return Err(RpcCallError::Transport(ERR_CLIENT_QUIT.to_owned()));
                    }
                    let new_sess = Self::spawn_session(
                        new_codec,
                        Arc::clone(idgen),
                        Arc::clone(&self.services),
                        Arc::clone(metrics),
                        limits.clone(),
                        closing,
                        None,
                    );
                    let old_sess = std::mem::replace(&mut *guard, Arc::clone(&new_sess));
                    (old_sess, new_sess)
                };

                // Go `client.go:670`: fail any remaining pending ops on the old handler with
                // `"client reconnected"` (`ERR_RECONNECTED`) BEFORE closing old codec.
                let reconn_err = RpcCallError::Transport(ERR_RECONNECTED.to_owned());
                old_sess.session_closing.cancel();
                {
                    let mut st = old_sess.state.lock();
                    st.read_exited = true;
                    old_sess
                        .handler
                        .cancel_all_requests(&reconn_err, op_ids.as_deref());
                }
                old_sess.codec.close();
                old_sess.handler.close_tasks_and_subs().await;
                if let Some(handle) = old_sess.read_handle.lock().await.take() {
                    let _ = handle.await;
                }

                // Check deadline BEFORE registering `op` / setting `inflight` on `new_sess`.
                let retry_timeout = remaining_timeout(deadline)?;
                {
                    let mut st = new_sess.state.lock();
                    if let Some(op) = op {
                        new_sess.handler.add_request_op(Arc::clone(op));
                    }
                    st.inflight = op_ids;
                }
                let retry_res = new_sess
                    .codec
                    .write_json(cancel.clone(), retry_timeout, payload.into_bytes())
                    .await;
                match retry_res {
                    Ok(()) => {
                        let mut st = new_sess.state.lock();
                        st.inflight = None;
                        if st.read_exited {
                            if let Some(op) = op {
                                new_sess.handler.fail_outstanding_op(
                                    op,
                                    RpcCallError::Transport(ERR_DEAD.to_owned()),
                                );
                            }
                        }
                        drop(st);
                        Ok(new_sess)
                    }
                    Err(retry_err) => {
                        let mut st = new_sess.state.lock();
                        st.inflight = None;
                        if let Some(op) = op {
                            new_sess.handler.remove_request_op(op);
                        }
                        Err(retry_err)
                    }
                }
            }
        }
    }

    async fn send_single(
        &self,
        cancel: CancellationToken,
        deadline: Option<tokio::time::Instant>,
        msg: JsonRpcMessage,
        pending_sub: Option<crate::rpc::server::subscription::ClientSubEntry>,
    ) -> Result<(JsonRpcMessage, Option<Arc<Handler>>), RpcCallError> {
        let payload = msg.encode();
        match &self.transport {
            ClientTransport::Http(http) => {
                let rem = remaining_timeout(deadline)?;
                let body = http.do_request(cancel, rem, &payload).await?;
                let resp = serde_json::from_slice::<JsonRpcMessage>(&body)
                    .map_err(|e| RpcCallError::default_code(e.to_string()))?;
                Ok((resp, None))
            }
            ClientTransport::Codec { .. } => {
                let (resp_tx, mut resp_rx) = mpsc::unbounded_channel();
                let op = Arc::new(Mutex::new(RequestOp {
                    ids: vec![msg.id_str().to_owned()],
                    resp_tx,
                    answered: 0,
                    pending_sub,
                }));
                let active_sess = self
                    .write_with_reconnect(&cancel, deadline, payload, Some(&op))
                    .await?;
                let res = wait_resp(&mut resp_rx, &cancel, deadline).await;
                match res {
                    Ok(resp) => Ok((resp, Some(Arc::clone(&active_sess.handler)))),
                    Err(e) => {
                        active_sess.handler.remove_request_op(&op);
                        Err(e)
                    }
                }
            }
        }
    }
}

fn remaining_timeout(
    deadline: Option<tokio::time::Instant>,
) -> Result<Option<Duration>, RpcCallError> {
    let Some(dl) = deadline else {
        return Ok(None);
    };
    let now = tokio::time::Instant::now();
    if now >= dl {
        return Err(RpcCallError::Transport(
            "context deadline exceeded".to_owned(),
        ));
    }
    Ok(Some(dl.saturating_duration_since(now)))
}

async fn acquire_write_lock<'a>(
    write_lock: &'a tokio::sync::Mutex<()>,
    closing: &CancellationToken,
    cancel: &CancellationToken,
    deadline: Option<tokio::time::Instant>,
) -> Result<tokio::sync::MutexGuard<'a, ()>, RpcCallError> {
    if let Some(dl) = deadline {
        tokio::select! {
            biased;
            _ = closing.cancelled() => Err(RpcCallError::Transport(ERR_CLIENT_QUIT.to_owned())),
            _ = cancel.cancelled() => Err(RpcCallError::Transport("context canceled".to_owned())),
            _ = tokio::time::sleep_until(dl) => Err(RpcCallError::Transport("context deadline exceeded".to_owned())),
            guard = write_lock.lock() => Ok(guard),
        }
    } else {
        tokio::select! {
            biased;
            _ = closing.cancelled() => Err(RpcCallError::Transport(ERR_CLIENT_QUIT.to_owned())),
            _ = cancel.cancelled() => Err(RpcCallError::Transport("context canceled".to_owned())),
            guard = write_lock.lock() => Ok(guard),
        }
    }
}

async fn wait_resp(
    resp_rx: &mut mpsc::UnboundedReceiver<Result<JsonRpcMessage, RpcCallError>>,
    cancel: &CancellationToken,
    deadline: Option<tokio::time::Instant>,
) -> Result<JsonRpcMessage, RpcCallError> {
    if let Some(dl) = deadline {
        tokio::select! {
            _ = cancel.cancelled() => Err(RpcCallError::Transport("context canceled".to_owned())),
            _ = tokio::time::sleep_until(dl) => Err(RpcCallError::Transport("context deadline exceeded".to_owned())),
            msg = resp_rx.recv() => match msg {
                Some(res) => res,
                None => Err(RpcCallError::Transport(ERR_DEAD.to_owned())),
            }
        }
    } else {
        tokio::select! {
            _ = cancel.cancelled() => Err(RpcCallError::Transport("context canceled".to_owned())),
            msg = resp_rx.recv() => match msg {
                Some(res) => res,
                None => Err(RpcCallError::Transport(ERR_DEAD.to_owned())),
            }
        }
    }
}
