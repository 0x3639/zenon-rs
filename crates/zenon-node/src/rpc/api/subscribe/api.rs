//! Per-instance `SubscribeServer` and `SubscribeApi` implementing the publish/subscribe half
//! of the `"ledger"` JSON-RPC namespace.
//!
//! 1:1 port of Go `rpc/api/subscribe/api.go`, eliminating Go's process-global singleton
//! per `PORTING.md` §5.3 and `OWNERSHIP.tsv`.

use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use zenon_chain::{Chain, MomentumEventListener};
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex;
use zenon_common::types::{Address, Hash};
use zenon_nom::{is_send_block, AccountBlock as NomAccountBlock, DetailedMomentum};

use crate::rpc::api::subscribe::subscription::{
    Subscription, SubscriptionOptions, SubscriptionType,
};
use crate::rpc::server::{
    check_max_args, decode_arg, RpcCallError, RpcContext, RpcService, ServiceBuilder,
    Subscription as RpcSubscription, SubscriptionId, ERR_NOTIFICATIONS_UNSUPPORTED,
};
use crate::zenon::{BoxFuture, SubscribeHook, ZenonError};
use zenon_common::{zdebug, zerror, zinfo};

/// Minimal task tracker (`tokio_util::task::TaskTracker` semantics): [`TaskTracker::wait`]
/// resolves once the tracker is closed and every tracked task has finished.
struct TaskTracker {
    inner: Arc<TrackerInner>,
}

struct TrackerInner {
    state: zenon_common::sync::Mutex<(bool, usize)>,
    idle: tokio::sync::Notify,
}

struct TrackerGuard(Arc<TrackerInner>);

impl Drop for TrackerGuard {
    fn drop(&mut self) {
        let done = {
            let mut st = self.0.state.lock();
            st.1 -= 1;
            st.0 && st.1 == 0
        };
        if done {
            self.0.idle.notify_waiters();
        }
    }
}

impl TaskTracker {
    fn new() -> Self {
        Self {
            inner: Arc::new(TrackerInner {
                state: zenon_common::sync::Mutex::new((false, 0)),
                idle: tokio::sync::Notify::new(),
            }),
        }
    }

    fn spawn<F>(&self, fut: F) -> JoinHandle<F::Output>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.inner.state.lock().1 += 1;
        let guard = TrackerGuard(Arc::clone(&self.inner));
        tokio::spawn(async move {
            let _guard = guard;
            fut.await
        })
    }

    fn close(&self) {
        let done = {
            let mut st = self.inner.state.lock();
            st.0 = true;
            st.1 == 0
        };
        if done {
            self.inner.idle.notify_waiters();
        }
    }

    async fn wait(&self) {
        loop {
            let notified = self.inner.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let st = self.inner.state.lock();
                if st.0 && st.1 == 0 {
                    return;
                }
            }
            notified.await;
        }
    }
}

pub const ERR_SUBSCRIBE_BACKLOG_FULL: &str = "subscribe server backlog is full";
pub const ERR_SUBSCRIPTION_LIMIT_REACHED: &str = "subscribe server subscription limit reached";
pub const ERR_SUBSCRIBE_SERVER_STOPPED: &str = "subscribe server is stopped";

pub const AC_CHAN_SIZE: usize = 100;
pub const M_CHAN_SIZE: usize = 100;
pub const INSTALL_SIZE: usize = 100;
pub const DEFAULT_MAX_SUBSCRIPTIONS: usize = 4096;

/// Notification payload for the `momentums` subscription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Momentum {
    pub hash: Hash,
    pub height: u64,
}

/// Notification payload for account-block subscriptions (`allAccountBlocks`,
/// `accountBlocksByAddress`, `unreceivedAccountBlocksByAddress`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountBlock {
    #[serde(rename = "blockType")]
    pub block_type: u64,
    pub hash: Hash,
    pub height: u64,
    pub address: Address,
    #[serde(rename = "toAddress")]
    pub to_address: Address,
    #[serde(rename = "fromHash")]
    pub from_hash: Hash,
}

fn new_account_block_filtered(
    block: &NomAccountBlock,
    top_level_blocks: &std::collections::HashSet<Hash>,
) -> Vec<AccountBlock> {
    let mut all = Vec::with_capacity(block.descendant_blocks.len() + 1);
    all.push(AccountBlock {
        block_type: block.block_type,
        hash: block.hash,
        height: block.height,
        address: block.address,
        to_address: block.to_address,
        from_hash: block.from_block_hash,
    });
    for d_block in &block.descendant_blocks {
        if !top_level_blocks.contains(&d_block.hash) {
            all.extend(new_account_block_filtered(d_block, top_level_blocks));
        }
    }
    all
}

/// Flattens a momentum's account blocks into notification events in content order,
/// expanding unlisted descendant blocks right after their parent without duplicating
/// descendants that also appear as top-level content entries.
pub fn account_block_events(blocks: &[NomAccountBlock]) -> Vec<AccountBlock> {
    let listed: std::collections::HashSet<Hash> = blocks.iter().map(|b| b.hash).collect();
    let mut events = Vec::with_capacity(blocks.len());
    for block in blocks {
        events.extend(new_account_block_filtered(block, &listed));
    }
    events
}

/// Per-broadcast delivery statistics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BroadcastStats {
    pub num_notify: usize,
    pub num_dropped: usize,
    pub num_uninstalls: usize,
}

struct StopState {
    has_started: bool,
    is_stopped: bool,
    install_tx: Option<mpsc::Sender<Arc<Subscription>>>,
}

type SubTable = HashMap<SubscriptionType, HashMap<SubscriptionId, Arc<Subscription>>>;

/// Per-instance subscription fan-out server (NO global singleton!).
///
/// Implements [`MomentumEventListener`] (for `Chain::register`) and [`SubscribeHook`]
/// (for `Zenon` lifecycle management).
pub struct SubscribeServer {
    self_weak: Weak<Self>,
    chain: Arc<Chain>,
    started: AtomicBool,

    /// Serializes `has_started`, `is_stopped`, `live < max`, install backlog capacity check,
    /// and enqueue against `start()` / `stop()` (`OWNERSHIP.tsv`).
    stop_lock: Mutex<StopState>,
    stopped: CancellationToken,

    max_subscriptions: AtomicI64,
    live: AtomicI64,

    install_rx: Mutex<Option<mpsc::Receiver<Arc<Subscription>>>>,
    m_tx: mpsc::Sender<Momentum>,
    m_rx: Mutex<Option<mpsc::Receiver<Momentum>>>,
    ac_tx: mpsc::Sender<Vec<AccountBlock>>,
    ac_rx: Mutex<Option<mpsc::Receiver<Vec<AccountBlock>>>>,

    subs_mu: Mutex<Option<SubTable>>,
    /// Dedicated handle for the `work` event loop (kept separate from `tasks` so `stop()`
    /// awaiting `work` can never deadlock with `install()` spawning watcher/deliverer tasks).
    work_handle: Mutex<Option<JoinHandle<()>>>,
    /// Lock-free tracker for per-subscription watcher & deliverer tasks.
    tasks: TaskTracker,
    /// Self-reference stored on `start()` so `stop()` can pass the identical `Arc` to `chain.unregister`.
    registered_listener: Mutex<Option<Arc<dyn MomentumEventListener>>>,
}

impl SubscribeServer {
    /// Creates a fresh per-instance `SubscribeServer` bound to `chain`.
    pub fn new(chain: Arc<Chain>) -> Arc<Self> {
        let (install_tx, install_rx) = mpsc::channel(INSTALL_SIZE);
        let (m_tx, m_rx) = mpsc::channel(M_CHAN_SIZE);
        let (ac_tx, ac_rx) = mpsc::channel(AC_CHAN_SIZE);

        Arc::new_cyclic(|weak| Self {
            self_weak: weak.clone(),
            chain,
            started: AtomicBool::new(false),
            stop_lock: Mutex::new(StopState {
                has_started: false,
                is_stopped: false,
                install_tx: Some(install_tx),
            }),
            stopped: CancellationToken::new(),
            max_subscriptions: AtomicI64::new(DEFAULT_MAX_SUBSCRIPTIONS as i64),
            live: AtomicI64::new(0),
            install_rx: Mutex::new(Some(install_rx)),
            m_tx,
            m_rx: Mutex::new(Some(m_rx)),
            ac_tx,
            ac_rx: Mutex::new(Some(ac_rx)),
            subs_mu: Mutex::new(Some(HashMap::new())),
            work_handle: Mutex::new(None),
            tasks: TaskTracker::new(),
            registered_listener: Mutex::new(None),
        })
    }

    /// Returns the RPC `SubscribeApi` view tied to this server instance.
    pub fn api(self: &Arc<Self>) -> Arc<SubscribeApi> {
        Arc::new(SubscribeApi {
            server: Arc::clone(self),
        })
    }

    /// Configures the global limit on live subscriptions across all connections.
    /// Values `< 1` restore `DEFAULT_MAX_SUBSCRIPTIONS`.
    pub fn set_max_subscriptions(&self, n: usize) {
        let effective = if n < 1 { DEFAULT_MAX_SUBSCRIPTIONS } else { n };
        self.max_subscriptions
            .store(effective as i64, Ordering::Release);
    }

    /// Reports the configured global live subscription limit.
    pub fn max_subscriptions(&self) -> usize {
        self.max_subscriptions_limit() as usize
    }

    /// Reports the current number of live (queued + installed) subscriptions.
    pub fn live_subscriptions(&self) -> usize {
        self.live.load(Ordering::Acquire).max(0) as usize
    }

    pub fn is_started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn installed_count(&self, ty: SubscriptionType) -> usize {
        self.installed(ty).len()
    }

    #[cfg(test)]
    pub(super) fn subscribe_with_ctx(
        &self,
        ctx: &RpcContext,
        options: SubscriptionOptions,
    ) -> Result<Arc<RpcSubscription>, RpcCallError> {
        self.subscribe(ctx, options)
    }

    fn max_subscriptions_limit(&self) -> i64 {
        let limit = self.max_subscriptions.load(Ordering::Acquire);
        if limit > 0 {
            limit
        } else {
            DEFAULT_MAX_SUBSCRIPTIONS as i64
        }
    }

    /// Allocates per-type subscription tables (must run before `start`).
    pub fn init(&self) -> Result<(), ZenonError> {
        zinfo!(target: zenon_common::logs::targets::RPC, module = "subscribe_api", "init");
        let mut table = HashMap::new();
        for ty in SubscriptionType::ALL {
            table.insert(ty, HashMap::new());
        }
        *self.subs_mu.lock() = Some(table);
        zinfo!(target: zenon_common::logs::targets::RPC, module = "subscribe_api", "finish init");
        Ok(())
    }

    /// Registers this server on `chain` as a `MomentumEventListener` and spawns the worker loop.
    /// Guarded under `stop_lock` against double-start and post-stop start.
    pub fn start(self: &Arc<Self>) -> Result<(), ZenonError> {
        zinfo!(target: zenon_common::logs::targets::RPC, module = "subscribe_api", "start");
        {
            let mut state = self.stop_lock.lock();
            if state.is_stopped {
                return Err(ZenonError::Subscribe(
                    "subscribe server already stopped".to_owned(),
                ));
            }
            if state.has_started {
                return Ok(());
            }
            state.has_started = true;
            // Ensure tables exist even if caller skipped explicit init.
            {
                let mut guard = self.subs_mu.lock();
                if guard.as_ref().is_none_or(HashMap::is_empty) {
                    let mut table = HashMap::new();
                    for ty in SubscriptionType::ALL {
                        table.insert(ty, HashMap::new());
                    }
                    *guard = Some(table);
                }
            }
            self.started.store(true, Ordering::Release);

            let install_rx = self.install_rx.lock().take();
            let m_rx = self.m_rx.lock().take();
            let ac_rx = self.ac_rx.lock().take();

            if let (Some(install_rx), Some(m_rx), Some(ac_rx)) = (install_rx, m_rx, ac_rx) {
                let srv = Arc::clone(self);
                let handle = tokio::spawn(async move {
                    srv.work(install_rx, m_rx, ac_rx).await;
                });
                *self.work_handle.lock() = Some(handle);
            }
        }

        let listener: Arc<dyn MomentumEventListener> = Arc::clone(self) as _;
        self.chain.register(Arc::clone(&listener));
        if self.stopped.is_cancelled() {
            self.chain.unregister(&listener);
        } else {
            *self.registered_listener.lock() = Some(listener);
            // Re-check in case stop() raced between the check and storing registered_listener.
            if self.stopped.is_cancelled() {
                if let Some(l) = self.registered_listener.lock().take() {
                    self.chain.unregister(&l);
                }
            }
        }
        zinfo!(target: zenon_common::logs::targets::RPC, module = "subscribe_api", "finish start");
        Ok(())
    }

    /// Unregisters from `chain`, signals worker/watchers/deliverers to stop, and joins all tasks.
    /// Idempotent and deadlock-free even when racing with `install()`.
    pub async fn stop(&self) -> Result<(), ZenonError> {
        zinfo!(target: zenon_common::logs::targets::RPC, module = "subscribe_api", "stop");
        self.started.store(false, Ordering::Release);
        {
            let mut state = self.stop_lock.lock();
            state.is_stopped = true;
            state.install_tx = None;
        }
        self.stopped.cancel();

        let listener = self.registered_listener.lock().take();
        if let Some(listener) = listener {
            self.chain.unregister(&listener);
        }

        let work_handle = self.work_handle.lock().take();
        if let Some(handle) = work_handle {
            let _ = handle.await;
        }
        self.tasks.close();
        self.tasks.wait().await;
        zinfo!(target: zenon_common::logs::targets::RPC, module = "subscribe_api", "finish stop");
        Ok(())
    }

    async fn work(
        self: &Arc<Self>,
        mut install_rx: mpsc::Receiver<Arc<Subscription>>,
        mut m_rx: mpsc::Receiver<Momentum>,
        mut ac_rx: mpsc::Receiver<Vec<AccountBlock>>,
    ) {
        zinfo!(target: zenon_common::logs::targets::RPC, module = "subscribe_api", "start event loop");
        loop {
            tokio::select! {
                biased;
                _ = self.stopped.cancelled() => {
                    zinfo!(target: zenon_common::logs::targets::RPC, module = "subscribe_api", "stopped");
                    *self.subs_mu.lock() = None;
                    return;
                }
                sub = install_rx.recv() => {
                    if let Some(sub) = sub {
                        self.install(sub);
                    }
                }
                m = m_rx.recv() => {
                    if let Some(m) = m {
                        self.broadcast_momentums(&m);
                    }
                }
                blocks = ac_rx.recv() => {
                    if let Some(blocks) = blocks {
                        self.broadcast_blocks(&blocks);
                    }
                }
            }
        }
    }

    fn install(self: &Arc<Self>, subscription: Arc<Subscription>) {
        zdebug!(target: zenon_common::logs::targets::RPC, id = %subscription.rpc.id, "install");
        let unsub_rx = subscription.rpc.subscribe_err();
        let disconnected = subscription.notifier.closed();
        let notifier = Arc::clone(&subscription.notifier);
        let deliver_rx = subscription.take_deliver_rx();

        {
            let mut guard = self.subs_mu.lock();
            let Some(table) = guard.as_mut() else {
                // Server already stopped; release slot.
                self.live.fetch_sub(1, Ordering::AcqRel);
                return;
            };
            table
                .entry(subscription.options.subscription_type)
                .or_default()
                .insert(subscription.rpc.id.clone(), Arc::clone(&subscription));
        }

        let done = CancellationToken::new();
        let watch_srv = Arc::clone(self);
        let watch_sub = Arc::clone(&subscription);
        let watch_done = done.clone();
        let stopped = self.stopped.clone();

        self.tasks.spawn(async move {
            let mut unsub_rx = unsub_rx;
            let unsub_fut = async {
                loop {
                    if unsub_rx.borrow().is_some() {
                        return;
                    }
                    if unsub_rx.changed().await.is_err() {
                        return;
                    }
                }
            };
            tokio::select! {
                _ = stopped.cancelled() => {}
                _ = unsub_fut => {
                    watch_srv.uninstall(&watch_sub);
                }
                _ = disconnected.cancelled() => {
                    watch_srv.uninstall(&watch_sub);
                }
            }
            watch_done.cancel();
        });

        if let Some(mut deliver_rx) = deliver_rx {
            let deliver_sub = Arc::clone(&subscription);
            let deliver_done = done;
            self.tasks.spawn(async move {
                loop {
                    if deliver_done.is_cancelled() {
                        return;
                    }
                    tokio::select! {
                        biased;
                        _ = deliver_done.cancelled() => return,
                        data = deliver_rx.recv() => {
                            let Some(data) = data else { return; };
                            if let Err(err) = notifier.notify(&deliver_sub.rpc.id, &data).await {
                                zinfo!(target: zenon_common::logs::targets::RPC, id = %deliver_sub.rpc.id, reason = %err, "failed to notify");
                            }
                        }
                    }
                }
            });
        }
    }

    fn uninstall(&self, subscription: &Subscription) {
        let mut guard = self.subs_mu.lock();
        let Some(table) = guard.as_mut() else {
            return;
        };
        let Some(installed) = table.get_mut(&subscription.options.subscription_type) else {
            return;
        };
        if installed.remove(&subscription.rpc.id).is_some() {
            zdebug!(target: zenon_common::logs::targets::RPC, id = %subscription.rpc.id, "uninstall");
            self.live.fetch_sub(1, Ordering::AcqRel);
        }
    }

    fn installed(&self, sub_type: SubscriptionType) -> Vec<Arc<Subscription>> {
        let guard = self.subs_mu.lock();
        let Some(table) = guard.as_ref() else {
            return Vec::new();
        };
        table
            .get(&sub_type)
            .map(|entries| entries.values().cloned().collect())
            .unwrap_or_default()
    }

    fn broadcast(
        &self,
        subscription: &Subscription,
        data: serde_json::Value,
        stats: &mut BroadcastStats,
    ) {
        if subscription.is_closed() {
            stats.num_uninstalls += 1;
            self.uninstall(subscription);
        } else {
            stats.num_notify += 1;
            if subscription.deliver_tx.try_send(data).is_err() {
                stats.num_dropped += 1;
            }
        }
    }

    pub fn broadcast_momentums(&self, momentum: &Momentum) -> BroadcastStats {
        let start = Instant::now();
        let mut stats = BroadcastStats::default();
        let payload = serde_json::to_value(vec![momentum]).unwrap_or(serde_json::Value::Null);

        for sub in self.installed(SubscriptionType::Momentums) {
            self.broadcast(&sub, payload.clone(), &mut stats);
        }

        zinfo!(target: zenon_common::logs::targets::RPC, height = momentum.height, elapsed = ?start.elapsed(), stats = ?stats, "finish broadcasting momentum");
        stats
    }

    pub fn broadcast_blocks(&self, blocks: &[AccountBlock]) -> BroadcastStats {
        let mut stats = BroadcastStats::default();
        if blocks.is_empty() {
            return stats;
        }
        let start = Instant::now();

        let mut by_address: HashMap<Address, Vec<&AccountBlock>> = HashMap::new();
        let mut unreceived_by_address: HashMap<Address, Vec<&AccountBlock>> = HashMap::new();
        for block in blocks {
            by_address.entry(block.address).or_default().push(block);
            if is_send_block(block.block_type) {
                unreceived_by_address
                    .entry(block.to_address)
                    .or_default()
                    .push(block);
            }
        }

        let all_payload = serde_json::to_value(blocks).unwrap_or(serde_json::Value::Null);
        for sub in self.installed(SubscriptionType::AllAccountBlocks) {
            self.broadcast(&sub, all_payload.clone(), &mut stats);
        }
        for sub in self.installed(SubscriptionType::AccountBlocksByAddress) {
            if let Some(matched) = by_address.get(&sub.options.address) {
                let payload = serde_json::to_value(matched).unwrap_or(serde_json::Value::Null);
                self.broadcast(&sub, payload, &mut stats);
            }
        }
        for sub in self.installed(SubscriptionType::UnreceivedAccountBlocksByAddress) {
            if let Some(matched) = unreceived_by_address.get(&sub.options.address) {
                let payload = serde_json::to_value(matched).unwrap_or(serde_json::Value::Null);
                self.broadcast(&sub, payload, &mut stats);
            }
        }

        zinfo!(target: zenon_common::logs::targets::RPC, elapsed = ?start.elapsed(), stats = ?stats, "finish broadcasting account-blocks");
        stats
    }

    fn subscribe(
        &self,
        ctx: &RpcContext,
        options: SubscriptionOptions,
    ) -> Result<Arc<RpcSubscription>, RpcCallError> {
        let Some(notifier) = ctx.notifier() else {
            return Err(RpcCallError::default_code(ERR_NOTIFICATIONS_UNSUPPORTED));
        };

        let state = self.stop_lock.lock();
        if state.is_stopped {
            return Err(RpcCallError::default_code(ERR_SUBSCRIBE_SERVER_STOPPED));
        }
        if self.live.load(Ordering::Acquire) >= self.max_subscriptions_limit() {
            return Err(RpcCallError::default_code(ERR_SUBSCRIPTION_LIMIT_REACHED));
        }
        let Some(ref install_tx) = state.install_tx else {
            return Err(RpcCallError::default_code(ERR_SUBSCRIBE_SERVER_STOPPED));
        };
        // Check capacity BEFORE creating the notifier subscription so a full backlog
        // never leaks a subscription onto the RPC connection (Go api.go:618).
        let permit = match install_tx.try_reserve() {
            Ok(p) => p,
            Err(mpsc::error::TrySendError::Full(())) => {
                return Err(RpcCallError::default_code(ERR_SUBSCRIBE_BACKLOG_FULL));
            }
            Err(mpsc::error::TrySendError::Closed(())) => {
                return Err(RpcCallError::default_code(ERR_SUBSCRIBE_SERVER_STOPPED));
            }
        };

        let subscription = Subscription::new(notifier, options);
        self.live.fetch_add(1, Ordering::AcqRel);
        let rpc_sub = Arc::clone(&subscription.rpc);
        permit.send(subscription);
        Ok(rpc_sub)
    }
}

impl MomentumEventListener for SubscribeServer {
    fn insert_momentum(&self, detailed: &DetailedMomentum) {
        let m_ev = Momentum {
            hash: detailed.momentum.hash,
            height: detailed.momentum.height,
        };
        if self.m_tx.try_send(m_ev).is_err() {
            zerror!(target: zenon_common::logs::targets::RPC, reason = "channel is full", momentum_height = detailed.momentum.height, "can't insert momentum for broadcast");
        }

        let ab_events = account_block_events(&detailed.account_blocks);
        if self.ac_tx.try_send(ab_events).is_err() {
            zerror!(target: zenon_common::logs::targets::RPC, reason = "channel is full", momentum_height = detailed.momentum.height, "can't insert account-blocks for broadcast");
        }
    }

    fn delete_momentum(&self, _detailed: &DetailedMomentum) {
        // Rollbacks are not broadcast to subscribers (Go api.go:357).
    }
}

impl SubscribeHook for SubscribeServer {
    fn init(&self) -> Result<(), ZenonError> {
        SubscribeServer::init(self)
    }

    fn start(&self) -> Result<(), ZenonError> {
        if let Some(arc) = self.self_weak.upgrade() {
            SubscribeServer::start(&arc)
        } else {
            Err(ZenonError::Subscribe(
                "subscribe server Arc dropped".to_owned(),
            ))
        }
    }

    fn stop(&self) -> BoxFuture<'_, Result<(), ZenonError>> {
        Box::pin(SubscribeServer::stop(self))
    }

    fn set_max_subscriptions(&self, max: usize) {
        SubscribeServer::set_max_subscriptions(self, max);
    }

    fn as_any_arc(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

/// RPC service exposing `ledger.subscribe` endpoints (`momentums`, `allAccountBlocks`,
/// `accountBlocksByAddress`, `unreceivedAccountBlocksByAddress`).
pub struct SubscribeApi {
    server: Arc<SubscribeServer>,
}

impl SubscribeApi {
    pub fn new(server: Arc<SubscribeServer>) -> Self {
        Self { server }
    }

    pub fn momentums(&self, ctx: &RpcContext) -> Result<Arc<RpcSubscription>, RpcCallError> {
        zdebug!("new subscription: Momentums");
        self.server.subscribe(ctx, SubscriptionOptions::momentums())
    }

    pub fn all_account_blocks(
        &self,
        ctx: &RpcContext,
    ) -> Result<Arc<RpcSubscription>, RpcCallError> {
        zdebug!("new subscription: AllAccountBlocks");
        self.server.subscribe(ctx, SubscriptionOptions::blocks())
    }

    pub fn account_blocks_by_address(
        &self,
        ctx: &RpcContext,
        address: Address,
    ) -> Result<Arc<RpcSubscription>, RpcCallError> {
        zdebug!("new subscription: AccountBlocksByAddress");
        self.server
            .subscribe(ctx, SubscriptionOptions::blocks_by_address(address))
    }

    pub fn unreceived_account_blocks_by_address(
        &self,
        ctx: &RpcContext,
        address: Address,
    ) -> Result<Arc<RpcSubscription>, RpcCallError> {
        zdebug!("new subscription: UnreceivedAccountBlocksByAddress");
        self.server.subscribe(
            ctx,
            SubscriptionOptions::unreceived_blocks_by_address(address),
        )
    }
}

impl RpcService for SubscribeApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let srv = Arc::clone(&self.server);
        builder.subscription("momentums", move |ctx, args| {
            check_max_args(&args, 0)?;
            srv.subscribe(&ctx, SubscriptionOptions::momentums())
        });

        let srv = Arc::clone(&self.server);
        builder.subscription("allAccountBlocks", move |ctx, args| {
            check_max_args(&args, 0)?;
            srv.subscribe(&ctx, SubscriptionOptions::blocks())
        });

        let srv = Arc::clone(&self.server);
        builder.subscription("accountBlocksByAddress", move |ctx, args| {
            check_max_args(&args, 1)?;
            let address: Address = decode_arg(&args, 0)?;
            srv.subscribe(&ctx, SubscriptionOptions::blocks_by_address(address))
        });

        let srv = Arc::clone(&self.server);
        builder.subscription("unreceivedAccountBlocksByAddress", move |ctx, args| {
            check_max_args(&args, 1)?;
            let address: Address = decode_arg(&args, 0)?;
            srv.subscribe(
                &ctx,
                SubscriptionOptions::unreceived_blocks_by_address(address),
            )
        });
    }
}
