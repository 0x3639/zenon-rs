//! Per-connection JSON-RPC 2.0 message/batch handler and subscription lifecycle manager.
//!
//! Requests are answered as go-zenon-v1 does (`internal/rpc/batch.go`). The connection keeps the
//! structure of Go `rpc/server/handler.go`.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::value::RawValue;
use tokio::sync::{mpsc, OwnedSemaphorePermit};
use tokio::task::JoinSet;
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex;

use crate::rpc::server::envelope::{encode_error, encode_reply, refused_id, Request};
use crate::rpc::server::errors::RpcCallError;
use crate::rpc::server::json::{
    parse_message, JsonRpcMessage, SubscriptionResult, MAX_BATCH_REQUESTS,
    MAX_BATCH_RESPONSE_BYTES, NOTIFICATION_METHOD_SUFFIX, SUBSCRIBE_METHOD_SUFFIX,
    UNSUBSCRIBE_METHOD_SUFFIX,
};
use crate::rpc::server::metrics::RpcMetrics;
use crate::rpc::server::raw::{array_elements, RawJson, NULL};
use crate::rpc::server::service::{
    decode_arg, decode_params, Args, Callback, Params, RpcContext, ServiceRegistry,
};
use crate::rpc::server::subscription::{
    ClientSubEntry, IdGenerator, Notifier, Subscription, SubscriptionId,
    DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN, ERR_NOTIFICATIONS_UNSUPPORTED, ERR_SUBSCRIPTION_NOT_FOUND,
    ERR_TOO_MANY_SUBSCRIPTIONS,
};
use crate::rpc::server::types::JsonWriter;
use zenon_common::{zdebug, zwarn};

/// Maximum concurrently executing calls per persistent connection (TCP/WebSocket/InProc).
pub const MAX_CONCURRENT_CALLS_PER_CONN: usize = 64;

/// What one connection, or one HTTP request, may use.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ConnLimits {
    pub subscriptions: usize,
    /// Size of the reply to a batch above which the rest of it is refused.
    pub batch_response_bytes: usize,
}

impl Default for ConnLimits {
    fn default() -> Self {
        Self {
            subscriptions: DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN,
            batch_response_bytes: MAX_BATCH_RESPONSE_BYTES,
        }
    }
}

/// Pending outgoing client request tracked by `Handler`.
pub(crate) struct RequestOp {
    pub ids: Vec<String>,
    pub resp_tx: mpsc::UnboundedSender<Result<JsonRpcMessage, RpcCallError>>,
    pub answered: usize,
    pub pending_sub: Option<ClientSubEntry>,
}

struct SubState {
    server_subs: HashMap<SubscriptionId, Arc<Subscription>>,
    pending_subs: usize,
}

struct CallProc {
    ctx: RpcContext,
    notifiers: Vec<Arc<Notifier>>,
}

/// Handles JSON-RPC messages for a single connection (or single HTTP request).
pub(crate) struct Handler {
    reg: Arc<ServiceRegistry>,
    idgen: IdGenerator,
    conn: Arc<dyn JsonWriter>,
    metrics: Arc<RpcMetrics>,
    root_cancel: CancellationToken,
    allow_subscribe: bool,
    base_ctx: RpcContext,

    resp_wait: Mutex<HashMap<String, Arc<Mutex<RequestOp>>>>,
    client_subs: Mutex<HashMap<String, ClientSubEntry>>,
    sub_state: Mutex<SubState>,
    call_tasks: tokio::sync::Mutex<JoinSet<()>>,
    limits: ConnLimits,
}

impl Handler {
    pub fn new(
        base_ctx: RpcContext,
        conn: Arc<dyn JsonWriter>,
        idgen: IdGenerator,
        reg: Arc<ServiceRegistry>,
        metrics: Arc<RpcMetrics>,
        limits: ConnLimits,
        allow_subscribe: bool,
    ) -> Arc<Self> {
        let root_cancel = base_ctx.cancel.child_token();
        let mut ctx = base_ctx;
        ctx.cancel = root_cancel.clone();

        Arc::new(Self {
            reg,
            idgen,
            conn,
            metrics,
            root_cancel,
            allow_subscribe,
            base_ctx: ctx,
            resp_wait: Mutex::new(HashMap::new()),
            client_subs: Mutex::new(HashMap::new()),
            sub_state: Mutex::new(SubState {
                server_subs: HashMap::new(),
                pending_subs: 0,
            }),
            call_tasks: tokio::sync::Mutex::new(JoinSet::new()),
            limits,
        })
    }

    pub fn root_cancel(&self) -> CancellationToken {
        self.root_cancel.clone()
    }

    pub fn add_request_op(&self, op: Arc<Mutex<RequestOp>>) {
        let ids = op.lock().ids.clone();
        let mut wait = self.resp_wait.lock();
        for id in ids {
            wait.insert(id, Arc::clone(&op));
        }
    }

    pub fn remove_request_op(&self, op: &Arc<Mutex<RequestOp>>) {
        let ids = op.lock().ids.clone();
        let mut wait = self.resp_wait.lock();
        for id in ids {
            wait.remove(&id);
        }
    }

    pub fn register_client_sub(&self, sub_id: String, entry: ClientSubEntry) -> Result<(), String> {
        let mut subs = self.client_subs.lock();
        if let Some(existing) = subs.get(&sub_id) {
            if !existing.forward_done.is_cancelled() {
                return Err(
                    crate::rpc::server::subscription::ERR_DUPLICATE_SUBSCRIPTION_ID.to_owned(),
                );
            }
        }
        subs.insert(sub_id, entry);
        Ok(())
    }

    /// Hands the replies and subscription notifications in `payload` to the calls and
    /// subscriptions of this side of the connection. Returns whether there was nothing else in it.
    pub fn take_replies(&self, payload: &[u8]) -> bool {
        if self.resp_wait.lock().is_empty() && self.client_subs.lock().is_empty() {
            return false;
        }
        // What cannot be read is no reply. It is up to the caller to refuse it.
        let messages = parse_message(payload).map_or_else(|_| Vec::new(), |(msgs, _)| msgs);
        let taken = messages.iter().filter(|msg| self.take_reply(msg)).count();
        taken > 0 && taken == messages.len()
    }

    fn take_reply(&self, msg: &JsonRpcMessage) -> bool {
        if msg.is_notification() && msg.method.ends_with(NOTIFICATION_METHOD_SUFFIX) {
            self.handle_subscription_result(msg);
            return true;
        }
        if msg.is_response() {
            self.handle_response(msg);
            return true;
        }
        false
    }

    fn handle_subscription_result(&self, msg: &JsonRpcMessage) {
        let Some(params) = msg.params.as_ref() else {
            return;
        };
        let Ok(result) = serde_json::from_str::<SubscriptionResult>(params.get()) else {
            zdebug!("Dropping invalid subscription message");
            return;
        };
        let mut subs = self.client_subs.lock();
        let active = match subs.get(&result.id) {
            Some(s) if s.forward_done.is_cancelled() => {
                subs.remove(&result.id);
                return;
            }
            Some(s) => s,
            None => return,
        };
        let payload = result
            .result
            .unwrap_or_else(|| RawValue::from_string("null".to_owned()).expect("valid null json"));
        active.deliver(payload);
    }

    fn handle_response(&self, msg: &JsonRpcMessage) {
        let id_key = msg.id_str().to_owned();
        let op = {
            let mut wait = self.resp_wait.lock();
            wait.remove(&id_key)
        };
        let Some(op) = op else {
            zdebug!(target: zenon_common::logs::targets::RPC, reqid = %id_key, "Unsolicited RPC response");
            return;
        };
        let mut op_guard = op.lock();
        op_guard.answered += 1;
        if let Some(entry) = op_guard.pending_sub.take() {
            if msg.error.is_none() {
                if let Some(ref raw) = msg.result {
                    if let Ok(sub_id) = serde_json::from_str::<String>(raw.get()) {
                        if let Err(dup_err) = self.register_client_sub(sub_id, entry) {
                            let _ = op_guard.resp_tx.send(Err(RpcCallError::Transport(dup_err)));
                            return;
                        }
                    }
                }
            }
        }
        let _ = op_guard.resp_tx.send(Ok(msg.clone()));
    }

    /// Answers `value`, one JSON value, on a tracked background task that holds `slot` meanwhile.
    pub async fn handle_payload(self: &Arc<Self>, value: Vec<u8>, slot: OwnedSemaphorePermit) {
        let h = Arc::clone(self);
        let mut tasks = self.call_tasks.lock().await;
        tasks.spawn(async move {
            let _slot = slot;
            let mut cp = h.call_proc();
            let reply = h.answer(&mut cp, &value).await;
            h.add_subscriptions(&cp.notifiers);
            if let Some(reply) = reply {
                let _ = h.conn.write_json(cp.ctx.cancel.clone(), None, reply).await;
            }
            for n in cp.notifiers {
                let _ = n.activate().await;
            }
        });
    }

    /// Answers `value`, one JSON value, and returns the reply. `None` if it gets none.
    pub async fn answer_payload(&self, value: &[u8]) -> Option<Vec<u8>> {
        let mut cp = self.call_proc();
        let reply = self.answer(&mut cp, value).await;
        self.add_subscriptions(&cp.notifiers);
        for n in cp.notifiers {
            let _ = n.activate().await;
        }
        reply
    }

    fn call_proc(&self) -> CallProc {
        let mut ctx = self.base_ctx.clone();
        ctx.cancel = self.root_cancel.child_token();
        CallProc {
            ctx,
            notifiers: Vec::new(),
        }
    }

    async fn answer(&self, cp: &mut CallProc, value: &[u8]) -> Option<Vec<u8>> {
        match value.first() {
            Some(b'{') => {
                let (id, outcome) = self.answer_request(cp, value).await?;
                Some(encode_reply(id, &outcome))
            }
            Some(b'[') => self.answer_batch(cp, value).await,
            _ => Some(refusal("invalid request: expected JSON object or array")),
        }
    }

    /// Answers a request object with its id and the outcome. `None` if it gets no reply.
    async fn answer_request<'a>(
        &self,
        cp: &mut CallProc,
        object: &'a [u8],
    ) -> Option<(&'a [u8], Result<RawJson, RpcCallError>)> {
        match Request::new(object) {
            Request::Reply => None,
            Request::Invalid { id, error } => Some((id, Err(error))),
            Request::Call { id, method, params } => {
                let outcome = self.handle_call(cp, &method, params).await;
                Some((id?, outcome))
            }
        }
    }

    /// Answers the elements of an array one after the other. Once the reply would exceed the
    /// budget, that element's answer and all later ones are replaced by a short error, and
    /// nothing more is executed.
    async fn answer_batch(&self, cp: &mut CallProc, batch: &[u8]) -> Option<Vec<u8>> {
        let Ok(elements) = array_elements(batch, MAX_BATCH_REQUESTS) else {
            return Some(refusal(&format!(
                "batch exceeds maximum of {MAX_BATCH_REQUESTS} calls"
            )));
        };
        if elements.is_empty() {
            return Some(refusal("empty batch request"));
        }
        let too_large = RpcCallError::batch_response_too_large();
        let mut over_budget = false;
        let mut out = vec![b'['];
        for (i, &(start, end)) in elements.iter().enumerate() {
            if i > 0 {
                // Inline (non-blocking-pool) calls complete without suspending: yield between
                // items so a 1,000-call batch cannot monopolize this worker thread.
                tokio::task::yield_now().await;
            }
            if cp.ctx.is_cancelled() {
                zdebug!(target: zenon_common::logs::targets::RPC, skipped = elements.len() - i, "Batch stopped, its context ended");
                break;
            }
            let element = &batch[start..end];
            let separator = if out.len() > 1 { "," } else { "" };
            let answer = if over_budget {
                refused_id(element).map(|id| encode_error(id, &too_large))
            } else {
                let answered = if element[0] == b'{' {
                    self.answer_request(cp, element).await
                } else {
                    let error = RpcCallError::invalid_request("invalid batch element");
                    Some((NULL, Err(error)))
                };
                answered.map(|(id, outcome)| {
                    let answer = encode_reply(id, &outcome);
                    let size = out.len() + separator.len() + answer.len() + "]".len();
                    if size <= self.limits.batch_response_bytes {
                        return answer;
                    }
                    zwarn!(target: zenon_common::logs::targets::RPC, response_bytes = size, skipped = elements.len() - i - 1, "Batch response too large");
                    over_budget = true;
                    encode_error(id, &too_large)
                })
            };
            if let Some(answer) = answer {
                out.extend_from_slice(separator.as_bytes());
                out.extend_from_slice(&answer);
            }
        }
        if out.len() == 1 {
            return None;
        }
        out.push(b']');
        Some(out)
    }

    async fn handle_call(
        &self,
        cp: &mut CallProc,
        method: &str,
        params: Params,
    ) -> Result<RawJson, RpcCallError> {
        // The namespace that `method` subscribes to or unsubscribes from, if it has any streams.
        let streams = |suffix: &str| {
            let namespace = method.strip_suffix(suffix)?;
            let max_args = self.reg.max_subscription_args(namespace)?;
            Some((namespace, max_args))
        };
        if let Some((namespace, max_args)) = streams(SUBSCRIBE_METHOD_SUFFIX) {
            let (cb, args) = self.requested_subscription(namespace, max_args, &params)?;
            return self
                .handle_subscribe(cp, namespace, method, &cb, args)
                .await;
        }
        if streams(UNSUBSCRIBE_METHOD_SUFFIX).is_some() {
            return self.handle_unsubscribe(&params);
        }
        let Some(cb) = self.reg.callback(method) else {
            return Err(RpcCallError::method_not_found(method));
        };
        let outcome = cb.call_method(cp.ctx.clone(), method, params).await;
        self.metrics.inc_request(outcome.is_ok());
        outcome
    }

    /// Finds the subscription that a subscribe call names in argument 0, and its arguments.
    fn requested_subscription(
        &self,
        namespace: &str,
        max_args: usize,
        params: &Params,
    ) -> Result<(Callback, Args), RpcCallError> {
        if !self.allow_subscribe {
            return Err(RpcCallError::default_code(ERR_NOTIFICATIONS_UNSUPPORTED));
        }
        let name: String = decode_arg(&decode_params(params, 1, max_args)?, 0)?;
        match self.reg.subscription(namespace, &name) {
            Some((cb, args)) => Ok((cb, decode_params(params, args, args)?)),
            None => Err(RpcCallError::subscription_not_found(&name)),
        }
    }

    async fn handle_subscribe(
        &self,
        cp: &mut CallProc,
        namespace: &str,
        method: &str,
        cb: &Callback,
        args: Args,
    ) -> Result<RawJson, RpcCallError> {
        self.reserve_subscription()?;

        let notifier = Notifier::new(Arc::clone(&self.conn), Arc::clone(&self.idgen), namespace);
        let ctx = cp.ctx.clone().with_notifier(Arc::clone(&notifier));
        let subscribed = cb.call_subscription(ctx, method, args).await;

        // Go parity (`TestSubscriptionCreatedBeforeErrorHoldsSlot`): if the service
        // created a subscription via `notifier.create_subscription()` before returning an
        // error, the handler still records it so the reservation converts rather than leaks.
        if notifier.take_subscription().is_none() {
            self.release_subscription();
        } else {
            cp.notifiers.push(notifier);
        }
        Ok(RawJson::from_serialize(&subscribed?.id)?)
    }

    fn handle_unsubscribe(&self, params: &Params) -> Result<RawJson, RpcCallError> {
        let sub_id: String = decode_arg(&decode_params(params, 1, 1)?, 0)?;
        if !self.allow_subscribe {
            return Err(RpcCallError::default_code(ERR_NOTIFICATIONS_UNSUPPORTED));
        }
        let removed = {
            let mut state = self.sub_state.lock();
            state.server_subs.remove(&SubscriptionId(sub_id))
        };
        match removed {
            Some(sub) => {
                sub.close_unsubscribed();
                Ok(RawJson::from_serialize(&true)?)
            }
            None => Err(RpcCallError::default_code(ERR_SUBSCRIPTION_NOT_FOUND)),
        }
    }

    fn reserve_subscription(&self) -> Result<(), RpcCallError> {
        let mut state = self.sub_state.lock();
        if state.server_subs.len() + state.pending_subs >= self.limits.subscriptions {
            return Err(RpcCallError::default_code(ERR_TOO_MANY_SUBSCRIPTIONS));
        }
        state.pending_subs += 1;
        Ok(())
    }

    fn release_subscription(&self) {
        let mut state = self.sub_state.lock();
        state.pending_subs = state.pending_subs.saturating_sub(1);
    }

    fn add_subscriptions(&self, notifiers: &[Arc<Notifier>]) {
        if notifiers.is_empty() {
            return;
        }
        let mut state = self.sub_state.lock();
        for n in notifiers {
            state.pending_subs = state.pending_subs.saturating_sub(1);
            if let Some(sub) = n.take_subscription() {
                state.server_subs.insert(sub.id.clone(), sub);
            }
        }
    }

    fn cancel_server_subscriptions(&self, err: &str) {
        let subs: Vec<Arc<Subscription>> = {
            let mut state = self.sub_state.lock();
            state.server_subs.drain().map(|(_, s)| s).collect()
        };
        for sub in subs {
            sub.close_with_err(err.to_owned());
        }
    }

    /// Removes `op` from `resp_wait` and, if any of its expected replies are still
    /// outstanding (`answered < ids.len()`), delivers `err` on its response channel
    /// (matching Go `client.go:692-700` `lastOp.outstanding()`).
    pub(crate) fn fail_outstanding_op(&self, op: &Arc<Mutex<RequestOp>>, err: RpcCallError) {
        let ids = {
            let guard = op.lock();
            guard.ids.clone()
        };
        {
            let mut wait = self.resp_wait.lock();
            for id in &ids {
                wait.remove(id);
            }
        }
        let guard = op.lock();
        if guard.answered < guard.ids.len() {
            let _ = guard.resp_tx.send(Err(err));
        }
    }

    pub(crate) fn cancel_all_requests(&self, err: &RpcCallError, skip_ids: Option<&[String]>) {
        let ops: Vec<Arc<Mutex<RequestOp>>> = {
            let mut wait = self.resp_wait.lock();
            wait.drain().map(|(_, op)| op).collect()
        };
        let mut seen = std::collections::HashSet::new();
        for op in ops {
            let ptr = Arc::as_ptr(&op) as usize;
            if !seen.insert(ptr) {
                continue;
            }
            let guard = op.lock();
            if let Some(skip) = skip_ids {
                if guard.ids.iter().any(|id| skip.contains(id)) {
                    continue;
                }
            }
            let _ = guard.resp_tx.send(Err(err.clone()));
        }

        let client_subs: Vec<ClientSubEntry> = {
            let mut subs = self.client_subs.lock();
            subs.drain().map(|(_, s)| s).collect()
        };
        for sub in client_subs {
            sub.close(err.clone());
        }
    }

    /// Cancels all pending requests (skipping any whose ID is in `skip_ids`), active call
    /// contexts, and server subscriptions, then awaits in-flight call tasks and sweeps any
    /// subscriptions created during drain.
    pub async fn close(&self, err: RpcCallError, skip_ids: Option<&[String]>) {
        self.cancel_all_requests(&err, skip_ids);
        self.close_tasks_and_subs(&err).await;
    }

    /// Cancels active call contexts and server subscriptions, awaits in-flight call tasks,
    /// and sweeps any subscriptions created during drain — WITHOUT re-running
    /// `cancel_all_requests` (used when `cancel_all_requests` already ran atomically under
    /// `CodecSession::state`).
    pub(crate) async fn close_tasks_and_subs(&self, err: &RpcCallError) {
        self.root_cancel.cancel();
        let err_str = err.to_string();
        self.cancel_server_subscriptions(&err_str);
        {
            let mut tasks = self.call_tasks.lock().await;
            while tasks.join_next().await.is_some() {}
        }
        self.cancel_server_subscriptions(&err_str);
    }

    /// Reaps any completed background call tasks without blocking.
    pub async fn reap_completed_tasks(&self) {
        let mut tasks = self.call_tasks.lock().await;
        while tasks.try_join_next().is_some() {}
    }
}

/// The answer to a payload that is refused as a whole.
fn refusal(reason: &str) -> Vec<u8> {
    encode_error(NULL, &RpcCallError::invalid_request(reason))
}
