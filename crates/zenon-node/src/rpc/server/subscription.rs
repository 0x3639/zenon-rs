//! Subscriptions of the clients of a server and of a client, and their ids.
//!
//! The server's half does what go-zenon-v1's WebSocket connection does (`internal/rpc/ws.go`).

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex;

use crate::rpc::server::errors::RpcCallError;
use crate::rpc::server::json::{json_quote, NOTIFICATION_METHOD_SUFFIX};
use crate::rpc::server::raw::RawJson;
use crate::rpc::server::types::JsonWriter;

/// Notifications that a connection may be behind. Further ones are dropped.
pub const MAX_QUEUED_NOTIFICATIONS: usize = 256;

/// Default maximum server subscriptions allowed per connection.
pub const DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN: usize = 64;

/// Maximum notifications buffered in a `ClientSubscription` before overflow.
pub const MAX_CLIENT_SUBSCRIPTION_BUFFER: usize = 20_000;

/// Maximum total encoded bytes buffered in a `ClientSubscription` before overflow.
pub const MAX_CLIENT_SUBSCRIPTION_BUFFER_BYTES: usize = 32 * 1024 * 1024;

pub const ERR_NOTIFICATIONS_UNSUPPORTED: &str = "notifications not supported on HTTP";
pub const ERR_SUBSCRIPTION_NOT_FOUND: &str = "subscription not found";
pub const ERR_TOO_MANY_SUBSCRIPTIONS: &str = "per-connection subscription limit reached";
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

type OnEnd = Box<dyn FnOnce() + Send>;

/// A subscription of a client, created by [`Notifier::create_subscription`].
pub struct Subscription {
    pub id: SubscriptionId,
    /// `None` once the subscription has ended.
    on_end: Mutex<Option<Vec<OnEnd>>>,
}

impl Subscription {
    fn new(id: SubscriptionId) -> Arc<Self> {
        Arc::new(Self {
            id,
            on_end: Mutex::new(Some(Vec::new())),
        })
    }

    /// Calls `f` when the client unsubscribes or its connection ends, at once if it already has.
    pub fn on_end(&self, f: impl FnOnce() + Send + 'static) {
        if let Some(waiting) = self.on_end.lock().as_mut() {
            waiting.push(Box::new(f));
            return;
        }
        f();
    }

    fn end(&self) {
        let waiting = self.on_end.lock().take();
        for f in waiting.unwrap_or_default() {
            f();
        }
    }
}

impl Serialize for Subscription {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.id.serialize(serializer)
    }
}

/// A notification that waits for its turn on the connection. Those of one event share it.
struct Notification {
    /// The message up to the result.
    head: Arc<str>,
    result: RawJson,
}

impl Notification {
    fn encode(&self) -> Vec<u8> {
        format!("{}{}}}}}", self.head, self.result.get()).into_bytes()
    }
}

struct Delivery {
    queue: mpsc::Sender<Notification>,
    task: JoinHandle<()>,
}

/// The subscriptions that a client has over one connection, and the queue of their notifications.
pub(crate) struct ConnSubscriptions {
    conn: Arc<dyn JsonWriter>,
    /// Cancelled when the connection has ended.
    ended: CancellationToken,
    idgen: IdGenerator,
    max: usize,
    live: Mutex<HashMap<SubscriptionId, Arc<Subscription>>>,
    delivery: Mutex<Option<Delivery>>,
}

impl ConnSubscriptions {
    pub fn new(
        conn: Arc<dyn JsonWriter>,
        ended: CancellationToken,
        idgen: IdGenerator,
        max: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            conn,
            ended,
            idgen,
            max,
            live: Mutex::default(),
            delivery: Mutex::default(),
        })
    }

    fn add(&self) -> Result<Arc<Subscription>, RpcCallError> {
        let mut live = self.live.lock();
        if live.len() >= self.max {
            return Err(RpcCallError::default_code(ERR_TOO_MANY_SUBSCRIPTIONS));
        }
        let sub = Subscription::new((self.idgen)());
        live.insert(sub.id.clone(), Arc::clone(&sub));
        Ok(sub)
    }

    /// Ends a subscription for the client. `false` if this connection has none with that id.
    pub fn end(&self, id: &SubscriptionId) -> bool {
        let removed = self.live.lock().remove(id);
        removed.map(|sub| sub.end()).is_some()
    }

    /// Ends the subscriptions that are left.
    pub fn end_all(&self) {
        let left = std::mem::take(&mut *self.live.lock());
        for sub in left.into_values() {
            sub.end();
        }
    }

    /// The queue, which a task empties as fast as the client takes what is in it.
    fn queue(&self) -> mpsc::Sender<Notification> {
        let mut delivery = self.delivery.lock();
        let delivery = delivery.get_or_insert_with(|| {
            let (queue, mut waiting) = mpsc::channel::<Notification>(MAX_QUEUED_NOTIFICATIONS);
            let (conn, ended) = (Arc::clone(&self.conn), self.ended.clone());
            let task = tokio::spawn(async move {
                loop {
                    let next = tokio::select! {
                        biased;
                        () = ended.cancelled() => return,
                        next = waiting.recv() => next,
                    };
                    let Some(next) = next else { return };
                    let sent = conn.write_json(ended.clone(), None, next.encode());
                    if sent.await.is_err() {
                        return;
                    }
                }
            });
            Delivery { queue, task }
        });
        delivery.queue.clone()
    }

    /// Waits until nothing more is written to a connection that has ended.
    pub async fn finished(&self) {
        let delivery = self.delivery.lock().take();
        if let Some(delivery) = delivery {
            let _ = delivery.task.await;
        }
    }
}

struct NotifierState {
    sub: Option<Arc<Subscription>>,
    call_returned: bool,
    head: Arc<str>,
    /// What came up before the client was told the subscription's id. `None` once it was.
    held: Option<Vec<RawJson>>,
}

/// Creates the subscription of one subscribe call and sends its notifications.
pub struct Notifier {
    subs: Arc<ConnSubscriptions>,
    queue: mpsc::Sender<Notification>,
    namespace: String,
    state: Mutex<NotifierState>,
}

impl Notifier {
    /// Must be called on the runtime: the connection's queue may have to be set up.
    pub(crate) fn new(subs: &Arc<ConnSubscriptions>, namespace: &str) -> Arc<Self> {
        Arc::new(Self {
            subs: Arc::clone(subs),
            queue: subs.queue(),
            namespace: namespace.to_owned(),
            state: Mutex::new(NotifierState {
                sub: None,
                call_returned: false,
                head: Arc::from(""),
                held: Some(Vec::new()),
            }),
        })
    }

    /// Creates the subscription, unless the connection already has as many as it may.
    ///
    /// Panics if called again, or after the subscribe callback has returned.
    pub fn create_subscription(&self) -> Result<Arc<Subscription>, RpcCallError> {
        let mut state = self.state.lock();
        assert!(
            state.sub.is_none(),
            "can't create multiple subscriptions with Notifier"
        );
        assert!(
            !state.call_returned,
            "can't create subscription after subscribe call has returned"
        );
        let sub = self.subs.add()?;
        let method = json_quote(&format!("{}{NOTIFICATION_METHOD_SUFFIX}", self.namespace));
        let id = json_quote(sub.id.as_str());
        state.head = Arc::from(format!(
            r#"{{"jsonrpc":"2.0","method":{method},"params":{{"subscription":{id},"result":"#
        ));
        state.sub = Some(Arc::clone(&sub));
        Ok(sub)
    }

    /// Sends `result` to the client, or drops it if the connection is too far behind: whoever
    /// reports an event never waits for a client.
    ///
    /// Panics if there is no subscription.
    pub fn notify(&self, result: &RawJson) {
        let mut state = self.state.lock();
        assert!(
            state.sub.is_some(),
            "can't Notify before subscription is created"
        );
        match state.held.as_mut() {
            None => self.enqueue(&state.head, result.clone()),
            Some(held) if held.len() < MAX_QUEUED_NOTIFICATIONS => held.push(result.clone()),
            Some(_) => {}
        }
    }

    fn enqueue(&self, head: &Arc<str>, result: RawJson) {
        let head = Arc::clone(head);
        let _full_or_ended = self.queue.try_send(Notification { head, result });
    }

    /// Marks the subscribe call as returned, and tells whether it created its subscription.
    pub(crate) fn has_subscription(&self) -> bool {
        let mut state = self.state.lock();
        state.call_returned = true;
        state.sub.is_some()
    }

    /// Sends what was held back until the client got the answer to its subscribe call.
    pub(crate) fn activate(&self) {
        let mut state = self.state.lock();
        for result in state.held.take().unwrap_or_default() {
            self.enqueue(&state.head, result);
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BoxFuture;

    struct NoWriter;

    impl JsonWriter for NoWriter {
        fn write_json(
            &self,
            _: CancellationToken,
            _: Option<Duration>,
            _: Vec<u8>,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async { Ok(()) })
        }

        fn closed(&self) -> CancellationToken {
            CancellationToken::new()
        }

        fn remote_addr(&self) -> String {
            String::new()
        }
    }

    // Before the reply nothing is in the connection's queue, so its bound does not help.
    #[tokio::test]
    async fn no_more_than_a_full_queue_is_held_until_the_reply() {
        let subs = ConnSubscriptions::new(
            Arc::new(NoWriter),
            CancellationToken::new(),
            random_id_generator(),
            1,
        );
        let notifier = Notifier::new(&subs, "ns");
        let _sub = notifier.create_subscription().unwrap();
        for _ in 0..MAX_QUEUED_NOTIFICATIONS + 50 {
            notifier.notify(&RawJson::null());
        }
        let held = notifier.state.lock().held.as_ref().map(Vec::len);
        assert_eq!(held, Some(MAX_QUEUED_NOTIFICATIONS));
    }
}
