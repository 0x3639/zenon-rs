//! Server & client RPC subscriptions, `Notifier` state machine, and ID generation.
//!
//! 1:1 port of Go `rpc/server/subscription.go`.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use tokio::sync::{mpsc, watch};
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex;

use crate::rpc::server::errors::RpcCallError;
use crate::rpc::server::json::{
    JsonRpcMessage, SubscriptionResult, NOTIFICATION_METHOD_SUFFIX, VSN,
};
use crate::rpc::server::raw::RawJson;
use crate::rpc::server::types::JsonWriter;

/// Maximum notifications buffered on a `Notifier` before activation.
pub const MAX_PENDING_NOTIFICATIONS: usize = 128;

/// Default maximum server subscriptions allowed per connection.
pub const DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN: usize = 64;

/// Maximum notifications buffered in a `ClientSubscription` before overflow.
pub const MAX_CLIENT_SUBSCRIPTION_BUFFER: usize = 20_000;

/// Maximum total encoded bytes buffered in a `ClientSubscription` before overflow.
pub const MAX_CLIENT_SUBSCRIPTION_BUFFER_BYTES: usize = 32 * 1024 * 1024;

pub const ERR_NOTIFICATIONS_UNSUPPORTED: &str = "notifications not supported on HTTP";
pub const ERR_SUBSCRIPTION_NOT_FOUND: &str = "subscription not found";
pub const ERR_TOO_MANY_SUBSCRIPTIONS: &str = "too many subscriptions on this connection";
pub const ERR_NOTIFICATION_BUFFER_FULL: &str =
    "too many notifications buffered before the subscription was activated";
pub const ERR_SUBSCRIPTION_QUEUE_OVERFLOW: &str = "subscription queue overflow";
pub const ERR_DUPLICATE_SUBSCRIPTION_ID: &str = "duplicate subscription ID";
pub const ERR_UNSUBSCRIBE_NOT_CONFIRMED: &str = "server did not confirm the unsubscribe";

/// Pseudo-random hexadecimal quantity identifying an RPC subscription (e.g. `"0x..."`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SubscriptionId(pub String);

impl SubscriptionId {
    pub fn new_random() -> Self {
        let mut bytes = [0u8; 16];
        zenon_common::crypto::fill_random_bytes(&mut bytes)
            .expect("OS CSPRNG unavailable for subscription ID");
        encode_id(&bytes)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SubscriptionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for SubscriptionId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for SubscriptionId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Encodes raw bytes into an RPC quantity ID (`"0x"` with leading zeros stripped; all-zero -> `"0x0"`).
pub fn encode_id(bytes: &[u8]) -> SubscriptionId {
    let encoded = zenon_common::encoding::hex::encode_hex(bytes);
    let trimmed = encoded.trim_start_matches('0');
    if trimmed.is_empty() {
        SubscriptionId("0x0".to_owned())
    } else {
        SubscriptionId(format!("0x{trimmed}"))
    }
}

/// Function type for generating subscription IDs (injectable per `Server` for deterministic tests).
pub type IdGenerator = Arc<dyn Fn() -> SubscriptionId + Send + Sync>;

/// Returns a new random `IdGenerator`.
pub fn random_id_generator() -> IdGenerator {
    Arc::new(SubscriptionId::new_random)
}

/// Server-side subscription handle created by [`Notifier::create_subscription`].
///
/// Uses a `watch` channel so multiple observers (`watch`, `Closed()`, tests) can
/// observe unsubscribe or connection termination both non-blockingly and asynchronously.
pub struct Subscription {
    pub id: SubscriptionId,
    pub namespace: String,
    /// `None` while live; `Some(Ok(()))` on client unsubscribe; `Some(Err(reason))` on disconnect.
    err_tx: watch::Sender<Option<Result<(), String>>>,
    err_rx: watch::Receiver<Option<Result<(), String>>>,
}

impl Subscription {
    pub fn new(id: SubscriptionId, namespace: impl Into<String>) -> Arc<Self> {
        let (err_tx, err_rx) = watch::channel(None);
        Arc::new(Self {
            id,
            namespace: namespace.into(),
            err_tx,
            err_rx,
        })
    }

    /// Returns a cloned watch receiver that resolves when the subscription ends.
    pub fn subscribe_err(&self) -> watch::Receiver<Option<Result<(), String>>> {
        self.err_rx.clone()
    }

    /// Non-blocking check returning `Some(Ok(()))` (unsubscribed) or `Some(Err(e))` (disconnected).
    pub fn poll_err(&self) -> Option<Result<(), String>> {
        self.err_rx.borrow().clone()
    }

    /// Waits asynchronously until the subscription ends, returning `None` on clean
    /// unsubscribe or `Some(err)` if terminated by a connection error.
    pub async fn wait_err(&self) -> Option<String> {
        let mut rx = self.err_rx.clone();
        loop {
            if let Some(status) = rx.borrow().clone() {
                return status.err();
            }
            if rx.changed().await.is_err() {
                return None;
            }
        }
    }

    /// Ends the subscription cleanly (client sent `<ns>.unsubscribe`).
    pub(crate) fn close_unsubscribed(&self) {
        let _ = self.err_tx.send_if_modified(|slot| {
            if slot.is_none() {
                *slot = Some(Ok(()));
                true
            } else {
                false
            }
        });
    }

    /// Ends the subscription due to connection error/teardown.
    pub(crate) fn close_with_err(&self, err: String) {
        let _ = self.err_tx.send_if_modified(|slot| {
            if slot.is_none() {
                *slot = Some(Err(err));
                true
            } else {
                false
            }
        });
    }
}

impl Serialize for Subscription {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.id.serialize(serializer)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum NotifierState {
    Buffering,
    Flushing,
    Active,
    Failed(RpcCallError),
}

struct NotifierInner {
    sub: Option<Arc<Subscription>>,
    buffer: Vec<Box<RawValue>>,
    call_returned: bool,
    state: NotifierState,
}

/// Tied to a subscription-capable RPC connection; server callbacks use it to
/// create a subscription and push notifications without holding locks across I/O.
pub struct Notifier {
    conn: Arc<dyn JsonWriter>,
    idgen: IdGenerator,
    namespace: String,
    inner: Mutex<NotifierInner>,
}

impl Notifier {
    pub fn new(
        conn: Arc<dyn JsonWriter>,
        idgen: IdGenerator,
        namespace: impl Into<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            conn,
            idgen,
            namespace: namespace.into(),
            inner: Mutex::new(NotifierInner {
                sub: None,
                buffer: Vec::new(),
                call_returned: false,
                state: NotifierState::Buffering,
            }),
        })
    }

    /// Creates the subscription coupled to this notifier.
    ///
    /// Panics if called twice or after the subscribe callback has returned (matching Go).
    pub fn create_subscription(&self) -> Arc<Subscription> {
        let mut inner = self.inner.lock();
        if inner.sub.is_some() {
            panic!("can't create multiple subscriptions with Notifier");
        }
        if inner.call_returned {
            panic!("can't create subscription after subscribe call has returned");
        }
        let sub = Subscription::new((self.idgen)(), self.namespace.clone());
        inner.sub = Some(Arc::clone(&sub));
        sub
    }

    /// Sends a notification payload to the client.
    ///
    /// Buffers up to `MAX_PENDING_NOTIFICATIONS` before activation; on overflow, transitions
    /// to `Failed` and aborts the underlying connection outside the lock.
    pub async fn notify(
        &self,
        id: &SubscriptionId,
        data: &impl Serialize,
    ) -> Result<(), RpcCallError> {
        let encoded = serde_json::to_string(data)
            .and_then(RawValue::from_string)
            .map_err(|e| RpcCallError::default_code(e.to_string()))?;
        self.notify_raw(id, encoded).await
    }

    /// Sends a pre-serialized `RawValue` notification payload to the client.
    pub async fn notify_raw(
        &self,
        id: &SubscriptionId,
        encoded: Box<RawValue>,
    ) -> Result<(), RpcCallError> {
        let sub = {
            let mut inner = self.inner.lock();
            let sub = match inner.sub.as_ref() {
                None => panic!("can't Notify before subscription is created"),
                Some(s) if &s.id != id => panic!("Notify with wrong ID"),
                Some(s) => Arc::clone(s),
            };
            match &inner.state {
                NotifierState::Failed(err) => return Err(err.clone()),
                NotifierState::Buffering | NotifierState::Flushing => {
                    if inner.buffer.len() >= MAX_PENDING_NOTIFICATIONS {
                        let overflow = RpcCallError::default_code(ERR_NOTIFICATION_BUFFER_FULL);
                        inner.state = NotifierState::Failed(overflow.clone());
                        inner.buffer.clear();
                        drop(inner);
                        self.conn.abort(overflow.clone());
                        return Err(overflow);
                    }
                    inner.buffer.push(encoded);
                    return Ok(());
                }
                NotifierState::Active => sub,
            }
        };

        if let Err(err) = self.send(&sub, encoded).await {
            let mut inner = self.inner.lock();
            match &inner.state {
                NotifierState::Failed(existing) => return Err(existing.clone()),
                _ => {
                    inner.state = NotifierState::Failed(err.clone());
                    inner.buffer.clear();
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    /// Synchronous helper for buffering a notification before activation (useful in sync callbacks).
    pub fn notify_buffered(
        &self,
        id: &SubscriptionId,
        data: &impl Serialize,
    ) -> Result<(), RpcCallError> {
        let encoded = serde_json::to_string(data)
            .and_then(RawValue::from_string)
            .map_err(|e| RpcCallError::default_code(e.to_string()))?;
        let mut inner = self.inner.lock();
        match inner.sub.as_ref() {
            None => panic!("can't Notify before subscription is created"),
            Some(s) if &s.id != id => panic!("Notify with wrong ID"),
            Some(_) => {}
        }
        match &inner.state {
            NotifierState::Failed(err) => Err(err.clone()),
            NotifierState::Buffering | NotifierState::Flushing => {
                if inner.buffer.len() >= MAX_PENDING_NOTIFICATIONS {
                    let overflow = RpcCallError::default_code(ERR_NOTIFICATION_BUFFER_FULL);
                    inner.state = NotifierState::Failed(overflow.clone());
                    inner.buffer.clear();
                    drop(inner);
                    self.conn.abort(overflow.clone());
                    return Err(overflow);
                }
                inner.buffer.push(encoded);
                Ok(())
            }
            NotifierState::Active => Err(RpcCallError::default_code(
                "notifier already active; use async notify()",
            )),
        }
    }

    /// Returns the connection's closed cancellation token.
    pub fn closed(&self) -> CancellationToken {
        self.conn.closed()
    }

    /// Marks the subscribe call as returned and returns the created subscription, if any.
    pub(crate) fn take_subscription(&self) -> Option<Arc<Subscription>> {
        let mut inner = self.inner.lock();
        inner.call_returned = true;
        inner.sub.clone()
    }

    /// Flushes buffered notifications after the subscribe response has been written,
    /// then transitions the notifier to `Active`.
    pub(crate) async fn activate(&self) -> Result<(), RpcCallError> {
        {
            let mut inner = self.inner.lock();
            match &inner.state {
                NotifierState::Buffering => {
                    inner.state = NotifierState::Flushing;
                }
                NotifierState::Failed(err) => return Err(err.clone()),
                NotifierState::Flushing | NotifierState::Active => return Ok(()),
            }
        }

        loop {
            let (pending, sub) = {
                let mut inner = self.inner.lock();
                if let NotifierState::Failed(err) = &inner.state {
                    return Err(err.clone());
                }
                if inner.buffer.is_empty() {
                    inner.state = NotifierState::Active;
                    return Ok(());
                }
                let pending = std::mem::take(&mut inner.buffer);
                let sub = inner
                    .sub
                    .clone()
                    .expect("subscription exists when flushing");
                (pending, sub)
            };

            for data in pending {
                if let Err(err) = self.send(&sub, data).await {
                    let mut inner = self.inner.lock();
                    match &inner.state {
                        NotifierState::Failed(existing) => return Err(existing.clone()),
                        _ => {
                            inner.state = NotifierState::Failed(err.clone());
                            inner.buffer.clear();
                            return Err(err);
                        }
                    }
                }
            }
        }
    }

    async fn send(&self, sub: &Subscription, data: Box<RawValue>) -> Result<(), RpcCallError> {
        let sub_res = SubscriptionResult {
            id: sub.id.0.clone(),
            result: Some(data),
        };
        let params_str = serde_json::to_string(&sub_res)
            .map_err(|e| RpcCallError::default_code(e.to_string()))?;
        let msg = JsonRpcMessage {
            version: VSN.to_owned(),
            method: format!("{}{}", self.namespace, NOTIFICATION_METHOD_SUFFIX),
            params: Some(RawJson::from_validated(&params_str)),
            ..JsonRpcMessage::default()
        };
        self.conn
            .write_json(CancellationToken::new(), None, msg.encode().into_bytes())
            .await
    }
}

/// Internal delivery handle kept by `Handler` for an active client-side subscription.
pub(crate) struct ClientSubEntry {
    pub in_tx: mpsc::UnboundedSender<Box<RawValue>>,
    pub quit_tx: mpsc::UnboundedSender<Result<(), RpcCallError>>,
    pub forward_done: CancellationToken,
}

impl ClientSubEntry {
    pub fn deliver(&self, raw: Box<RawValue>) -> bool {
        if self.forward_done.is_cancelled() {
            return false;
        }
        self.in_tx.send(raw).is_ok()
    }

    pub fn close(&self, err: RpcCallError) {
        if !self.forward_done.is_cancelled() {
            let _ = self.quit_tx.send(Err(err));
        }
    }
}

/// Callback invoked by `ClientSubscription` when it needs to send `<ns>.unsubscribe`.
pub type UnsubscribeFn = Arc<
    dyn Fn(String, String) -> crate::BoxFuture<'static, Result<bool, RpcCallError>> + Send + Sync,
>;

/// Pre-allocated channels for a `ClientSubscription` so `Handler::handle_response` can
/// register the subscription synchronously before any subsequent notification frames are read.
pub(crate) struct PreparedClientSub {
    pub entry: ClientSubEntry,
    pub in_rx: mpsc::UnboundedReceiver<Box<RawValue>>,
    pub quit_tx: mpsc::UnboundedSender<Result<(), RpcCallError>>,
    pub quit_rx: mpsc::UnboundedReceiver<Result<(), RpcCallError>>,
    pub forward_done: CancellationToken,
}

impl PreparedClientSub {
    pub fn new() -> Self {
        let (in_tx, in_rx) = mpsc::unbounded_channel::<Box<RawValue>>();
        let (quit_tx, quit_rx) = mpsc::unbounded_channel::<Result<(), RpcCallError>>();
        let forward_done = CancellationToken::new();
        let entry = ClientSubEntry {
            in_tx,
            quit_tx: quit_tx.clone(),
            forward_done: forward_done.clone(),
        };
        Self {
            entry,
            in_rx,
            quit_tx,
            quit_rx,
            forward_done,
        }
    }
}

/// Client-side subscription handle returned by `Client::subscribe`.
pub struct ClientSubscription<T> {
    sub_id: String,
    namespace: String,
    rx: mpsc::Receiver<T>,
    err_rx: watch::Receiver<Option<Result<(), RpcCallError>>>,
    quit_tx: mpsc::UnboundedSender<Result<(), RpcCallError>>,
    unsub_done: CancellationToken,
    unsubscribe_err: Arc<Mutex<Option<RpcCallError>>>,
}

impl<T: DeserializeOwned + Send + 'static> ClientSubscription<T> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_from_prepared(
        namespace: String,
        sub_id: String,
        conn_cancel: CancellationToken,
        unsub_fn: UnsubscribeFn,
        channel_buf: usize,
        subscribe_timeout: Duration,
        mut in_rx: mpsc::UnboundedReceiver<Box<RawValue>>,
        quit_tx: mpsc::UnboundedSender<Result<(), RpcCallError>>,
        mut quit_rx: mpsc::UnboundedReceiver<Result<(), RpcCallError>>,
        forward_done: CancellationToken,
    ) -> (Self, tokio::task::JoinHandle<()>) {
        let (out_tx, out_rx) = mpsc::channel::<T>(channel_buf.max(1));
        let (err_tx, err_rx) = watch::channel::<Option<Result<(), RpcCallError>>>(None);
        let unsub_done = CancellationToken::new();
        let unsubscribe_err = Arc::new(Mutex::new(None));

        let f_done = forward_done;
        let u_done = unsub_done.clone();
        let ns_clone = namespace.clone();
        let id_clone = sub_id.clone();
        let unsub_err_slot = Arc::clone(&unsubscribe_err);

        let handle = tokio::spawn(async move {
            let mut buffer: VecDeque<(T, usize)> = VecDeque::new();
            let mut buffer_bytes: usize = 0;

            let (should_unsub, final_err): (bool, Option<RpcCallError>) = loop {
                if let Some((front_item, front_size)) = buffer.pop_front() {
                    tokio::select! {
                        biased;
                        quit_msg = quit_rx.recv() => {
                            match quit_msg {
                                Some(Ok(())) | None => break (true, None),
                                Some(Err(e)) => break (false, Some(e)),
                            }
                        }
                        permit = out_tx.reserve() => {
                            match permit {
                                Ok(p) => {
                                    p.send(front_item);
                                    buffer_bytes = buffer_bytes.saturating_sub(front_size);
                                }
                                Err(_) => break (true, None),
                            }
                        }
                        raw = in_rx.recv() => {
                            buffer.push_front((front_item, front_size));
                            let Some(raw) = raw else { break (false, None); };
                            let raw_len = raw.get().len();
                            if buffer.len() >= MAX_CLIENT_SUBSCRIPTION_BUFFER
                                || buffer_bytes.saturating_add(raw_len)
                                    > MAX_CLIENT_SUBSCRIPTION_BUFFER_BYTES
                            {
                                break (true, Some(RpcCallError::Transport(ERR_SUBSCRIPTION_QUEUE_OVERFLOW.to_owned())));
                            }
                            match serde_json::from_str::<T>(raw.get()) {
                                Ok(val) => {
                                    buffer.push_back((val, raw_len));
                                    buffer_bytes = buffer_bytes.saturating_add(raw_len);
                                }
                                Err(e) => break (true, Some(RpcCallError::default_code(e.to_string()))),
                            }
                        }
                    }
                } else {
                    tokio::select! {
                        biased;
                        quit_msg = quit_rx.recv() => {
                            match quit_msg {
                                Some(Ok(())) | None => break (true, None),
                                Some(Err(e)) => break (false, Some(e)),
                            }
                        }
                        _ = out_tx.closed() => break (true, None),
                        raw = in_rx.recv() => {
                            let Some(raw) = raw else { break (false, None); };
                            let raw_len = raw.get().len();
                            if raw_len > MAX_CLIENT_SUBSCRIPTION_BUFFER_BYTES {
                                break (true, Some(RpcCallError::Transport(ERR_SUBSCRIPTION_QUEUE_OVERFLOW.to_owned())));
                            }
                            match serde_json::from_str::<T>(raw.get()) {
                                Ok(val) => {
                                    buffer.push_back((val, raw_len));
                                    buffer_bytes = buffer_bytes.saturating_add(raw_len);
                                }
                                Err(e) => break (true, Some(RpcCallError::default_code(e.to_string()))),
                            }
                        }
                    }
                }
            };

            f_done.cancel();

            if should_unsub {
                let res = tokio::select! {
                    _ = conn_cancel.cancelled() => Err(RpcCallError::Transport("client is closed".to_owned())),
                    r = tokio::time::timeout(subscribe_timeout, unsub_fn(ns_clone, id_clone)) => {
                        match r {
                            Ok(Ok(true)) => Ok(()),
                            Ok(Ok(false)) => Err(RpcCallError::Transport(ERR_UNSUBSCRIBE_NOT_CONFIRMED.to_owned())),
                            Ok(Err(e)) => Err(e),
                            Err(_) => Err(RpcCallError::Transport("context deadline exceeded".to_owned())),
                        }
                    }
                };
                if let Err(e) = res {
                    *unsub_err_slot.lock() = Some(e);
                }
            }

            let reported = match final_err {
                Some(ref e) if e.to_string() == "client is closed" => Ok(()),
                Some(e) => Err(e),
                None => Ok(()),
            };
            let _ = err_tx.send(Some(reported));
            u_done.cancel();
        });

        let sub = Self {
            sub_id,
            namespace,
            rx: out_rx,
            err_rx,
            quit_tx,
            unsub_done,
            unsubscribe_err,
        };
        (sub, handle)
    }

    pub fn id(&self) -> &str {
        &self.sub_id
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Receives the next decoded notification payload.
    pub async fn recv(&mut self) -> Option<T> {
        self.rx.recv().await
    }

    /// Waits for the subscription to end and returns any terminal error (`Ok(())` if cleanly closed).
    pub async fn wait_err(&self) -> Result<(), RpcCallError> {
        let mut rx = self.err_rx.clone();
        loop {
            if let Some(status) = rx.borrow().clone() {
                return status;
            }
            if rx.changed().await.is_err() {
                return Ok(());
            }
        }
    }

    /// Unsubscribes from the server and waits for the unsubscribe handshake to complete.
    pub async fn unsubscribe(&self) {
        let _ = self.quit_tx.send(Ok(()));
        self.unsub_done.cancelled().await;
    }

    /// Returns the error from the unsubscribe RPC, if any.
    pub fn unsubscribe_err(&self) -> Option<RpcCallError> {
        self.unsubscribe_err.lock().clone()
    }
}

impl<T> Drop for ClientSubscription<T> {
    fn drop(&mut self) {
        let _ = self.quit_tx.send(Ok(()));
    }
}
