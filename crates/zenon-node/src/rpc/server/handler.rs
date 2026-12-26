//! Per-connection JSON-RPC 2.0 message/batch handler and subscription lifecycle manager.
//!
//! 1:1 port of Go `rpc/server/handler.go`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::value::RawValue;
use tokio::sync::{mpsc, OwnedSemaphorePermit};
use tokio::task::JoinSet;
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex;

use crate::rpc::server::errors::RpcCallError;
use crate::rpc::server::json::{
    encode_batch, error_message, parse_positional_params, parse_subscription_name, JsonRpcMessage,
    SubscriptionResult, MAX_BATCH_RESPONSE_BYTES, NOTIFICATION_METHOD_SUFFIX,
};
use crate::rpc::server::metrics::RpcMetrics;
use crate::rpc::server::service::{check_max_args, decode_arg, Args, RpcContext, ServiceRegistry};
use crate::rpc::server::subscription::{
    ClientSubEntry, IdGenerator, Notifier, Subscription, SubscriptionId,
    DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN, ERR_NOTIFICATIONS_UNSUPPORTED, ERR_SUBSCRIPTION_NOT_FOUND,
    ERR_TOO_MANY_SUBSCRIPTIONS,
};
use crate::rpc::server::types::JsonWriter;
use zenon_common::{zdebug, zwarn};

/// Maximum concurrently executing calls per persistent connection (TCP/WebSocket/InProc).
pub const MAX_CONCURRENT_CALLS_PER_CONN: usize = 64;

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
    max_server_subs: usize,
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
    max_batch_response_bytes: AtomicUsize,
}

impl Handler {
    pub fn new(
        base_ctx: RpcContext,
        conn: Arc<dyn JsonWriter>,
        idgen: IdGenerator,
        reg: Arc<ServiceRegistry>,
        metrics: Arc<RpcMetrics>,
        max_server_subs: usize,
        allow_subscribe: bool,
    ) -> Arc<Self> {
        let max_subs = if max_server_subs < 1 {
            DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN
        } else {
            max_server_subs
        };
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
                max_server_subs: max_subs,
            }),
            call_tasks: tokio::sync::Mutex::new(JoinSet::new()),
            max_batch_response_bytes: AtomicUsize::new(MAX_BATCH_RESPONSE_BYTES),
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

    /// Executes non-call messages inline; returns `true` if handled.
    pub fn handle_immediate(&self, msg: &JsonRpcMessage) -> bool {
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

    /// Processes a single incoming message on a tracked background task.
    pub async fn handle_msg(
        self: &Arc<Self>,
        msg: JsonRpcMessage,
        slot: Option<OwnedSemaphorePermit>,
    ) {
        if self.handle_immediate(&msg) {
            return;
        }
        let h = Arc::clone(self);
        let mut tasks = self.call_tasks.lock().await;
        tasks.spawn(async move {
            let _slot = slot;
            let mut cp = CallProc {
                ctx: h.child_ctx(),
                notifiers: Vec::new(),
            };
            let answer = h.handle_call_msg(&mut cp, &msg).await;
            h.add_subscriptions(&cp.notifiers);
            if let Some(ans) = answer {
                let _ = h
                    .conn
                    .write_json(cp.ctx.cancel.clone(), None, ans.encode())
                    .await;
            }
            for n in cp.notifiers {
                let _ = n.activate().await;
            }
        });
    }

    /// Processes a single message synchronously (used by HTTP `serve_single_request`).
    pub async fn handle_msg_sync(self: &Arc<Self>, msg: JsonRpcMessage) -> Option<JsonRpcMessage> {
        if self.handle_immediate(&msg) {
            return None;
        }
        let mut cp = CallProc {
            ctx: self.child_ctx(),
            notifiers: Vec::new(),
        };
        let answer = self.handle_call_msg(&mut cp, &msg).await;
        self.add_subscriptions(&cp.notifiers);
        for n in cp.notifiers {
            let _ = n.activate().await;
        }
        answer
    }

    /// Processes a batch of messages sequentially on a tracked background task.
    pub async fn handle_batch(
        self: &Arc<Self>,
        msgs: Vec<JsonRpcMessage>,
        slot: Option<OwnedSemaphorePermit>,
    ) {
        if msgs.is_empty() {
            let h = Arc::clone(self);
            let mut tasks = self.call_tasks.lock().await;
            tasks.spawn(async move {
                let _slot = slot;
                let err_msg = error_message(&RpcCallError::invalid_request("empty batch"));
                let _ = h
                    .conn
                    .write_json(h.root_cancel.clone(), None, err_msg.encode())
                    .await;
            });
            return;
        }

        let mut calls = Vec::with_capacity(msgs.len());
        for msg in msgs {
            if !self.handle_immediate(&msg) {
                calls.push(msg);
            }
        }
        if calls.is_empty() {
            return;
        }

        let h = Arc::clone(self);
        let mut tasks = self.call_tasks.lock().await;
        tasks.spawn(async move {
            let _slot = slot;
            let mut cp = CallProc {
                ctx: h.child_ctx(),
                notifiers: Vec::new(),
            };
            let answers = h.execute_batch_calls(&mut cp, &calls).await;
            h.add_subscriptions(&cp.notifiers);
            if !answers.is_empty() {
                let _ = h
                    .conn
                    .write_json(cp.ctx.cancel.clone(), None, encode_batch(&answers))
                    .await;
            }
            for n in cp.notifiers {
                let _ = n.activate().await;
            }
        });
    }

    /// Processes a batch synchronously (used by HTTP `serve_single_request`).
    pub async fn handle_batch_sync(self: &Arc<Self>, msgs: Vec<JsonRpcMessage>) -> Option<String> {
        if msgs.is_empty() {
            let err_msg = error_message(&RpcCallError::invalid_request("empty batch"));
            return Some(err_msg.encode());
        }
        let mut calls = Vec::with_capacity(msgs.len());
        for msg in msgs {
            if !self.handle_immediate(&msg) {
                calls.push(msg);
            }
        }
        if calls.is_empty() {
            return None;
        }
        let mut cp = CallProc {
            ctx: self.child_ctx(),
            notifiers: Vec::new(),
        };
        let answers = self.execute_batch_calls(&mut cp, &calls).await;
        self.add_subscriptions(&cp.notifiers);
        for n in cp.notifiers {
            let _ = n.activate().await;
        }
        if answers.is_empty() {
            None
        } else {
            Some(encode_batch(&answers))
        }
    }

    async fn execute_batch_calls(
        &self,
        cp: &mut CallProc,
        calls: &[JsonRpcMessage],
    ) -> Vec<JsonRpcMessage> {
        let mut answers = Vec::with_capacity(calls.len());
        let mut response_bytes = 0usize;

        for (i, msg) in calls.iter().enumerate() {
            if i > 0 {
                // Inline (non-blocking-pool) calls complete without suspending: yield between
                // items so a 1,000-call batch cannot monopolize this worker thread.
                tokio::task::yield_now().await;
            }
            if cp.ctx.is_cancelled() {
                zdebug!(target: zenon_common::logs::targets::RPC, skipped = calls.len() - i, "Batch stopped, its context ended");
                break;
            }
            if let Some(answer) = self.handle_call_msg(cp, msg).await {
                response_bytes = response_bytes.saturating_add(answer.payload_size());
                answers.push(answer);
            }
            if cp.ctx.is_cancelled() {
                if i + 1 < calls.len() {
                    zdebug!(target: zenon_common::logs::targets::RPC, skipped = calls.len() - i - 1, "Batch stopped, its context ended");
                }
                break;
            }
            if response_bytes > self.max_batch_response_bytes.load(Ordering::Relaxed) {
                if cp.ctx.is_cancelled() {
                    zdebug!(target: zenon_common::logs::targets::RPC, skipped = calls.len() - i - 1, "Batch stopped, its context ended");
                    break;
                }
                zwarn!(target: zenon_common::logs::targets::RPC, response_bytes = response_bytes, skipped = calls.len() - i - 1, "Batch response too large");
                let budget_err = RpcCallError::batch_response_too_large();
                let invalid_err = RpcCallError::invalid_request("invalid request");
                for rest in &calls[i + 1..] {
                    if rest.is_notification() {
                        continue;
                    } else if rest.is_call() {
                        answers.push(rest.error_response(&budget_err));
                    } else if rest.has_valid_id() {
                        answers.push(rest.error_response(&invalid_err));
                    } else {
                        answers.push(error_message(&invalid_err));
                    }
                }
                break;
            }
        }
        answers
    }

    fn child_ctx(&self) -> RpcContext {
        let mut ctx = self.base_ctx.clone();
        ctx.cancel = self.root_cancel.child_token();
        ctx
    }

    async fn handle_call_msg(
        &self,
        cp: &mut CallProc,
        msg: &JsonRpcMessage,
    ) -> Option<JsonRpcMessage> {
        if msg.is_notification() {
            let _ = self.handle_call(cp, msg).await;
            return None;
        }
        if msg.is_call() {
            let resp = self.handle_call(cp, msg).await;
            return Some(resp);
        }
        if msg.has_valid_id() {
            return Some(msg.error_response(&RpcCallError::invalid_request("invalid request")));
        }
        Some(error_message(&RpcCallError::invalid_request(
            "invalid request",
        )))
    }

    async fn handle_call(&self, cp: &mut CallProc, msg: &JsonRpcMessage) -> JsonRpcMessage {
        if msg.is_subscribe() {
            return self.handle_subscribe(cp, msg).await;
        }
        if msg.is_unsubscribe() {
            return self.handle_unsubscribe(msg);
        }
        let Some(cb) = self.reg.callback(&msg.method) else {
            return msg.error_response(&RpcCallError::method_not_found(&msg.method));
        };
        let args = match parse_positional_params(msg.params.as_ref()) {
            Ok(a) => a,
            Err(e) => return msg.error_response(&e),
        };
        let answer = match cb
            .call_method(cp.ctx.clone(), &msg.method, Args::new(args))
            .await
        {
            Ok(res) => msg.raw_response(res),
            Err(err) => msg.error_response(&err),
        };
        self.metrics.inc_request(answer.error.is_none());
        answer
    }

    async fn handle_subscribe(&self, cp: &mut CallProc, msg: &JsonRpcMessage) -> JsonRpcMessage {
        if !self.allow_subscribe {
            return msg.error_response(&RpcCallError::default_code(ERR_NOTIFICATIONS_UNSUPPORTED));
        }
        let sub_name = match parse_subscription_name(msg.params.as_ref()) {
            Ok(n) => n,
            Err(e) => return msg.error_response(&RpcCallError::invalid_params(e)),
        };
        let namespace = msg.namespace();
        let Some(cb) = self.reg.subscription(namespace, &sub_name) else {
            return msg.error_response(&RpcCallError::subscription_not_found(namespace, &sub_name));
        };
        let mut all_args = match parse_positional_params(msg.params.as_ref()) {
            Ok(a) => a,
            Err(e) => return msg.error_response(&e),
        };
        if !all_args.is_empty() {
            all_args.remove(0); // strip subscription name
        }
        // Go counts the subscription name as argument 0 in error messages.
        let all_args = Args::with_offset(all_args, 1);

        if let Err(err) = self.reserve_subscription() {
            return msg.error_response(&err);
        }

        let notifier = Notifier::new(Arc::clone(&self.conn), Arc::clone(&self.idgen), namespace);
        let ctx = cp.ctx.clone().with_notifier(Arc::clone(&notifier));

        let answer = match cb.call_subscription(ctx, &msg.method, all_args).await {
            Ok(sub) => msg.response(&sub.id),
            Err(err) => msg.error_response(&err),
        };

        // Go parity (`TestSubscriptionCreatedBeforeErrorHoldsSlot`): if the service
        // created a subscription via `notifier.create_subscription()` before returning an
        // error, the handler still records it so the reservation converts rather than leaks.
        if notifier.take_subscription().is_none() {
            self.release_subscription();
            return answer;
        }
        cp.notifiers.push(notifier);
        answer
    }

    fn handle_unsubscribe(&self, msg: &JsonRpcMessage) -> JsonRpcMessage {
        let args = match parse_positional_params(msg.params.as_ref()) {
            Ok(a) => a,
            Err(e) => return msg.error_response(&e),
        };
        let args = Args::new(args);
        if let Err(e) = check_max_args(&args, 1) {
            return msg.error_response(&e);
        }
        let sub_id: SubscriptionId = match decode_arg(&args, 0) {
            Ok(id) => id,
            Err(e) => return msg.error_response(&e),
        };
        let mut state = self.sub_state.lock();
        if let Some(sub) = state.server_subs.remove(&sub_id) {
            sub.close_unsubscribed();
            msg.response(&true)
        } else {
            msg.error_response(&RpcCallError::default_code(ERR_SUBSCRIPTION_NOT_FOUND))
        }
    }

    fn reserve_subscription(&self) -> Result<(), RpcCallError> {
        let mut state = self.sub_state.lock();
        if state.server_subs.len() + state.pending_subs >= state.max_server_subs {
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

    /// Helper for tests that want a custom batch response byte limit.
    #[cfg(test)]
    pub fn set_max_batch_response_bytes_for_test(&self, limit: usize) {
        self.max_batch_response_bytes
            .store(limit, Ordering::Relaxed);
    }
}
