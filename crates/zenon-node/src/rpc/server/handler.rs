//! Per-connection JSON-RPC 2.0 message/batch handler and subscription lifecycle manager.
//!
//! Requests are answered as go-zenon-v1 does (`internal/rpc/batch.go`). The connection keeps the
//! structure of Go `rpc/server/handler.go`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::value::RawValue;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::Instant;
use zenon_common::cancel::CancellationToken;
use zenon_common::errors::format_panic_payload;
use zenon_common::panics::Recover;
use zenon_common::sync::Mutex;

use crate::rpc::server::admission::{
    AdmissionLimiter, AdmissionPermit, CallSlots, DEFAULT_MAX_CONCURRENT_WS_REQUESTS,
};
use crate::rpc::server::decode::Name;
use crate::rpc::server::envelope::{encode_error, encode_reply, refused_id, Request};
use crate::rpc::server::errors::{RpcCallError, INTERNAL_ERROR_CODE};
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
    ClientSubEntry, ConnSubscriptions, IdGenerator, Notifier, SubscriptionId,
    DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN, ERR_NOTIFICATIONS_UNSUPPORTED, ERR_SUBSCRIPTION_NOT_FOUND,
};
use crate::rpc::server::types::JsonWriter;
use zenon_common::{zdebug, zerror};

/// Maximum concurrently executing calls per persistent connection (TCP/WebSocket/InProc).
pub const MAX_CONCURRENT_CALLS_PER_CONN: usize = 64;

/// How long the calls of one payload may take (`DefaultRequestTimeout`). Less than the 30 s that an
/// HTTP reply has to be written in, so that a call that takes too long is still answered.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(25);

/// What one connection, or one HTTP request, may use.
#[derive(Clone, Debug)]
pub(crate) struct ConnLimits {
    /// Calls of all connections together.
    pub calls: AdmissionLimiter,
    pub subscriptions: usize,
    /// Size of the reply to a batch above which the rest of it is refused.
    pub batch_response_bytes: usize,
    /// Time for the calls of one payload together.
    pub request_timeout: Duration,
}

impl Default for ConnLimits {
    fn default() -> Self {
        Self {
            calls: AdmissionLimiter::new(DEFAULT_MAX_CONCURRENT_WS_REQUESTS),
            subscriptions: DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN,
            batch_response_bytes: MAX_BATCH_RESPONSE_BYTES,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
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

/// What a method name stands for.
enum Target<'a> {
    /// Subscribes to a stream of `namespace`, whose streams take up to `max_args` arguments.
    Subscribe {
        namespace: &'a str,
        max_args: usize,
    },
    Unsubscribe,
    Method(Callback),
}

struct CallProc {
    ctx: RpcContext,
    notifiers: Vec<Arc<Notifier>>,
    /// What every call that would run fails with instead.
    refusal: Option<RpcCallError>,
}

/// Handles JSON-RPC messages for a single connection (or single HTTP request).
pub(crate) struct Handler {
    reg: Arc<ServiceRegistry>,
    conn: Arc<dyn JsonWriter>,
    metrics: Arc<RpcMetrics>,
    root_cancel: CancellationToken,
    allow_subscribe: bool,
    base_ctx: RpcContext,

    resp_wait: Mutex<HashMap<String, Arc<Mutex<RequestOp>>>>,
    client_subs: Mutex<HashMap<String, ClientSubEntry>>,
    subscriptions: Arc<ConnSubscriptions>,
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
        // A call may end before its connection does. Its reply can still be read then.
        ctx.reader_gone.get_or_insert_with(|| root_cancel.clone());

        let subscriptions = ConnSubscriptions::new(
            Arc::clone(&conn),
            root_cancel.clone(),
            idgen,
            limits.subscriptions,
        );
        Arc::new(Self {
            reg,
            conn,
            metrics,
            root_cancel,
            allow_subscribe,
            base_ctx: ctx,
            resp_wait: Mutex::new(HashMap::new()),
            client_subs: Mutex::new(HashMap::new()),
            subscriptions,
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
        // An entry is left behind when its subscription ends.
        subs.retain(|_, sub| !sub.forward_done.is_cancelled());
        if subs.contains_key(&sub_id) {
            return Err(crate::rpc::server::subscription::ERR_DUPLICATE_SUBSCRIPTION_ID.to_owned());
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

    /// Answers `value`, one JSON value, on a tracked background task. It holds `slots` while the
    /// calls run, and `reply_slot` until the client has taken the reply.
    pub async fn handle_payload(
        self: &Arc<Self>,
        value: Vec<u8>,
        reply_slot: AdmissionPermit,
        slots: CallSlots,
    ) {
        let h = Arc::clone(self);
        self.call_tasks.lock().await.spawn(async move {
            let mut cp = h.call_proc();
            let answer = h.answer_in_time(&mut cp, &value);
            let internal = RpcCallError::new(INTERNAL_ERROR_CODE, "internal error");
            let crashed = h.refuse(&value, internal);
            let reply = h.contain_panics(answer, crashed).await;
            // However slowly the client reads, others need these.
            drop((value, slots));
            h.write_reply(cp, reply, reply_slot).await;
        });
    }

    /// Answers `value`, one JSON value, for which there were no slots: as if every call in it that
    /// would have run had failed (go-zenon-v1 `Dispatcher.rejectPayload`).
    pub async fn refuse_payload(self: &Arc<Self>, value: Vec<u8>, reply_slot: AdmissionPermit) {
        let reply = self.refuse(&value, RpcCallError::too_many_calls()).await;
        if reply.is_none() {
            return;
        }
        let (h, cp) = (Arc::clone(self), self.call_proc());
        self.call_tasks
            .lock()
            .await
            .spawn(async move { h.write_reply(cp, reply, reply_slot).await });
    }

    /// Answers `value` as if every call in it that would have run had failed with `why`.
    async fn refuse(&self, value: &[u8], why: RpcCallError) -> Option<Vec<u8>> {
        let mut cp = self.call_proc();
        cp.refusal = Some(why);
        self.answer(&mut cp, value).await
    }

    /// Gives the reply of `answer`, or if it panics that of `crashed`: a panic that is not of a
    /// handler must not leave the client waiting. If that panics too, the connection is closed
    /// (go-zenon-v1 `wsConn.dispatchCall`).
    pub(crate) async fn contain_panics(
        &self,
        answer: impl Future<Output = Option<Vec<u8>>>,
        crashed: impl Future<Output = Option<Vec<u8>>>,
    ) -> Option<Vec<u8>> {
        let conn = self.conn.remote_addr();
        let what = match Recover(pin!(answer)).await {
            Ok(reply) => return reply,
            Err(payload) => format_panic_payload(&*payload),
        };
        zerror!(target: zenon_common::logs::targets::RPC, conn = %conn, panic = %what, "WS RPC dispatch crashed outside a method handler");
        let what = match Recover(pin!(crashed)).await {
            Ok(reply) => return reply,
            Err(payload) => format_panic_payload(&*payload),
        };
        zerror!(target: zenon_common::logs::targets::RPC, conn = %conn, panic = %what, "WS RPC internal error reply crashed; closing connection");
        self.conn.abort(RpcCallError::Transport(what));
        None
    }

    async fn write_reply(&self, cp: CallProc, reply: Option<Vec<u8>>, _slot: AdmissionPermit) {
        if let Some(reply) = reply {
            let cancel = self.root_cancel.clone();
            let _ = self.conn.write_json(cancel, None, reply).await;
        }
        for n in cp.notifiers {
            n.activate();
        }
    }

    /// Answers `value`, one JSON value, and returns the reply. `None` if it gets none.
    pub async fn answer_payload(&self, value: &[u8]) -> Option<Vec<u8>> {
        self.answer_in_time(&mut self.call_proc(), value).await
    }

    fn call_proc(&self) -> CallProc {
        CallProc {
            ctx: self.base_ctx.for_call(),
            notifiers: Vec::new(),
            refusal: None,
        }
    }

    /// Like [`Self::answer`], but the calls are told when their time is up. What runs by then is
    /// still waited for, as in go-zenon-v1: it holds what it has until it returns.
    async fn answer_in_time(&self, cp: &mut CallProc, value: &[u8]) -> Option<Vec<u8>> {
        let ctx = cp.ctx.clone();
        let in_time = || Instant::now() + self.limits.request_timeout;
        let deadline = ctx.deadline.unwrap_or_else(in_time);
        if deadline <= Instant::now() {
            ctx.expire();
        }
        let mut answer = std::pin::pin!(self.answer(cp, value));
        tokio::select! {
            biased;
            reply = &mut answer => reply,
            () = tokio::time::sleep_until(deadline) => {
                ctx.expire();
                answer.await
            }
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
                let outcome = self.handle_call(cp, &method, params, id.is_none()).await;
                Some((id?, outcome))
            }
        }
    }

    /// Answers the elements of an array one after the other. Once the reply would exceed the
    /// budget, that element's answer and all later ones are replaced by a short error, and
    /// nothing more is executed. Once the time is up, nothing more is executed either, but every
    /// call gets its answer.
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
            if cp.ctx.is_expired() {
                cp.refusal = Some(RpcCallError::deadline_exceeded());
            } else if cp.ctx.is_cancelled() {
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
                    zdebug!(target: zenon_common::logs::targets::RPC, response_bytes = size, skipped = elements.len() - i - 1, "Batch response too large");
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
        unanswered: bool,
    ) -> Result<RawJson, RpcCallError> {
        let Some(target) = self.target(method) else {
            return Err(RpcCallError::method_not_found(method));
        };
        if let Some(refusal) = &cp.refusal {
            return Err(refusal.clone());
        }
        cp.ctx.check()?;
        match target {
            Target::Subscribe {
                namespace,
                max_args,
            } => {
                let (cb, args) = self.requested_subscription(namespace, max_args, &params)?;
                self.handle_subscribe(cp, namespace, method, &cb, args)
                    .await
            }
            Target::Unsubscribe => self.handle_unsubscribe(&params),
            Target::Method(cb) => {
                let mut ctx = cp.ctx.clone();
                ctx.unanswered = unanswered;
                let outcome = cb.call_method(ctx, method, params).await;
                self.metrics.inc_request(outcome.is_ok());
                outcome
            }
        }
    }

    fn target<'a>(&self, method: &'a str) -> Option<Target<'a>> {
        // The namespace that `method` subscribes to or unsubscribes from, if it has any streams.
        let streams = |suffix: &str| {
            let namespace = method.strip_suffix(suffix)?;
            let max_args = self.reg.max_subscription_args(namespace)?;
            Some((namespace, max_args))
        };
        if let Some((namespace, max_args)) = streams(SUBSCRIBE_METHOD_SUFFIX) {
            return Some(Target::Subscribe {
                namespace,
                max_args,
            });
        }
        if streams(UNSUBSCRIBE_METHOD_SUFFIX).is_some() {
            return Some(Target::Unsubscribe);
        }
        self.reg.callback(method).map(Target::Method)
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
        let Name(name) = decode_arg(&decode_params(params, 1, max_args)?, 0)?;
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
        let notifier = Notifier::new(&self.subscriptions, namespace);
        let ctx = cp.ctx.clone().with_notifier(Arc::clone(&notifier));
        let subscribed = cb.call_subscription(ctx, method, args).await;

        if notifier.has_subscription() {
            cp.notifiers.push(notifier);
        }
        Ok(RawJson::from_serialize(&subscribed?.id)?)
    }

    fn handle_unsubscribe(&self, params: &Params) -> Result<RawJson, RpcCallError> {
        let Name(sub_id) = decode_arg(&decode_params(params, 1, 1)?, 0)?;
        if !self.allow_subscribe {
            return Err(RpcCallError::default_code(ERR_NOTIFICATIONS_UNSUPPORTED));
        }
        if !self.subscriptions.end(&SubscriptionId(sub_id)) {
            return Err(RpcCallError::default_code(ERR_SUBSCRIPTION_NOT_FOUND));
        }
        Ok(RawJson::from_serialize(&true)?)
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
        self.close_tasks_and_subs().await;
    }

    /// Cancels active call contexts and server subscriptions, awaits in-flight call tasks,
    /// and sweeps any subscriptions created during drain — WITHOUT re-running
    /// `cancel_all_requests` (used when `cancel_all_requests` already ran atomically under
    /// `CodecSession::state`).
    pub(crate) async fn close_tasks_and_subs(&self) {
        self.root_cancel.cancel();
        self.subscriptions.end_all();
        {
            let mut tasks = self.call_tasks.lock().await;
            while tasks.join_next().await.is_some() {}
        }
        self.subscriptions.end_all();
        self.subscriptions.finished().await;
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
