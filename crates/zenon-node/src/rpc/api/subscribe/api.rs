//! `ledger.subscribe`: who listens to what, and what a committed momentum tells them, as
//! go-zenon-v1's `SubscriptionManager` has it (`internal/rpc/ws.go`). One per node.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};

use serde::{Deserialize, Serialize};
use zenon_chain::{Chain, MomentumEventListener};
use zenon_common::sync::Mutex;
use zenon_common::types::{Address, Hash};
use zenon_common::{zerror, zinfo};
use zenon_nom::{
    is_send_block, AccountBlock as NomAccountBlock, DetailedMomentum, MAX_DESCENDANT_DEPTH,
};

use crate::rpc::server::raw::RawJson;
use crate::rpc::server::{
    decode_arg, Notifier, RpcCallError, RpcContext, RpcService, ServiceBuilder, Subscription,
    SubscriptionId, ERR_NOTIFICATIONS_UNSUPPORTED,
};
use crate::zenon::{BoxFuture, SubscribeHook, ZenonError};

pub const ERR_SUBSCRIPTION_LIMIT_REACHED: &str = "global subscription limit reached";

pub const DEFAULT_MAX_SUBSCRIPTIONS: usize = 4096;

/// What a client can subscribe to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stream {
    Momentums,
    AllAccountBlocks,
    AccountBlocksByAddress(Address),
    UnreceivedAccountBlocksByAddress(Address),
}

/// Notification payload for the `momentums` subscription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Momentum {
    pub hash: Hash,
    pub height: u64,
}

/// Notification payload for account-block subscriptions (`allAccountBlocks`,
/// `accountBlocksByAddress`, `unreceivedAccountBlocksByAddress`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountBlock {
    pub block_type: u64,
    pub hash: Hash,
    pub height: u64,
    pub address: Address,
    pub to_address: Address,
    pub from_hash: Hash,
}

impl From<&NomAccountBlock> for AccountBlock {
    fn from(block: &NomAccountBlock) -> Self {
        Self {
            block_type: block.block_type,
            hash: block.hash,
            height: block.height,
            address: block.address,
            to_address: block.to_address,
            from_hash: block.from_block_hash,
        }
    }
}

/// The account blocks of a momentum in the order of its content, each followed by its
/// descendants. A block that comes up again is left out.
pub fn account_block_events(blocks: &[NomAccountBlock]) -> Vec<AccountBlock> {
    let mut events = Vec::with_capacity(blocks.len());
    let mut seen = HashSet::with_capacity(blocks.len());
    let mut open = vec![blocks.iter()];
    while let Some(level) = open.last_mut() {
        let Some(block) = level.next() else {
            open.pop();
            continue;
        };
        if block.hash != Hash::default() && !seen.insert(block.hash) {
            continue;
        }
        events.push(AccountBlock::from(block));
        if !block.descendant_blocks.is_empty() && open.len() <= MAX_DESCENDANT_DEPTH {
            open.push(block.descendant_blocks.iter());
        }
    }
    events
}

#[derive(Default)]
struct Listeners {
    by_stream: HashMap<Stream, HashMap<SubscriptionId, Arc<Notifier>>>,
    count: usize,
}

enum Lifecycle {
    New,
    Started(Arc<dyn MomentumEventListener>),
    Stopped,
}

/// The subscriptions to the chain of one node.
pub struct SubscribeServer {
    self_weak: Weak<Self>,
    chain: Arc<Chain>,
    max_subscriptions: AtomicUsize,
    lifecycle: Mutex<Lifecycle>,
    listeners: Mutex<Listeners>,
}

impl SubscribeServer {
    pub fn new(chain: Arc<Chain>) -> Arc<Self> {
        Arc::new_cyclic(|weak| Self {
            self_weak: weak.clone(),
            chain,
            max_subscriptions: AtomicUsize::new(DEFAULT_MAX_SUBSCRIPTIONS),
            lifecycle: Mutex::new(Lifecycle::New),
            listeners: Mutex::default(),
        })
    }

    /// Returns the RPC service of this server.
    pub fn api(self: &Arc<Self>) -> Arc<SubscribeApi> {
        Arc::new(SubscribeApi {
            server: Arc::clone(self),
        })
    }

    /// Limits the subscriptions over all connections. `0` stands for the default.
    pub fn set_max_subscriptions(&self, n: usize) {
        let n = if n == 0 { DEFAULT_MAX_SUBSCRIPTIONS } else { n };
        self.max_subscriptions.store(n, Ordering::Relaxed);
    }

    pub fn max_subscriptions(&self) -> usize {
        self.max_subscriptions.load(Ordering::Relaxed)
    }

    /// The number of subscriptions over all connections.
    pub fn live_subscriptions(&self) -> usize {
        self.listeners.lock().count
    }

    pub fn is_started(&self) -> bool {
        matches!(*self.lifecycle.lock(), Lifecycle::Started(_))
    }

    /// Starts listening to the chain. Does nothing if it already does.
    pub fn start(self: &Arc<Self>) -> Result<(), ZenonError> {
        let mut lifecycle = self.lifecycle.lock();
        match *lifecycle {
            Lifecycle::Started(_) => return Ok(()),
            Lifecycle::Stopped => {
                let stopped = "subscribe server already stopped".to_owned();
                return Err(ZenonError::Subscribe(stopped));
            }
            Lifecycle::New => {}
        }
        let listener = Arc::clone(self) as Arc<dyn MomentumEventListener>;
        self.chain.register(Arc::clone(&listener));
        *lifecycle = Lifecycle::Started(listener);
        zinfo!(target: zenon_common::logs::targets::RPC, module = "subscribe_api", "started");
        Ok(())
    }

    /// Stops listening to the chain for good.
    pub fn stop(&self) {
        let before = std::mem::replace(&mut *self.lifecycle.lock(), Lifecycle::Stopped);
        if let Lifecycle::Started(listener) = before {
            self.chain.unregister(&listener);
            zinfo!(target: zenon_common::logs::targets::RPC, module = "subscribe_api", "stopped");
        }
    }

    fn subscribe(
        self: &Arc<Self>,
        ctx: &RpcContext,
        stream: Stream,
    ) -> Result<Arc<Subscription>, RpcCallError> {
        let Some(notifier) = ctx.notifier() else {
            return Err(RpcCallError::default_code(ERR_NOTIFICATIONS_UNSUPPORTED));
        };
        let subscription = {
            let mut listeners = self.listeners.lock();
            if listeners.count >= self.max_subscriptions() {
                return Err(RpcCallError::default_code(ERR_SUBSCRIPTION_LIMIT_REACHED));
            }
            let subscription = notifier.create_subscription()?;
            listeners.count += 1;
            let of_stream = listeners.by_stream.entry(stream).or_default();
            of_stream.insert(subscription.id.clone(), notifier);
            subscription
        };
        // The connection may end while this runs, so the lock must be free by now.
        let (server, id) = (Arc::downgrade(self), subscription.id.clone());
        subscription.on_end(move || {
            if let Some(server) = server.upgrade() {
                server.forget(stream, &id);
            }
        });
        Ok(subscription)
    }

    fn forget(&self, stream: Stream, id: &SubscriptionId) {
        let mut listeners = self.listeners.lock();
        let Some(of_stream) = listeners.by_stream.get_mut(&stream) else {
            return;
        };
        let known = of_stream.remove(id).is_some();
        if of_stream.is_empty() {
            listeners.by_stream.remove(&stream);
        }
        if known {
            listeners.count -= 1;
        }
    }

    /// Tells everyone who listens to `stream`. No lock is held meanwhile, and nobody is waited for.
    fn publish(&self, stream: Stream, events: &impl Serialize) {
        let notifiers: Vec<Arc<Notifier>> = match self.listeners.lock().by_stream.get(&stream) {
            Some(of_stream) => of_stream.values().cloned().collect(),
            None => return,
        };
        match RawJson::from_serialize(events) {
            Ok(events) => notifiers.iter().for_each(|n| n.notify(&events)),
            Err(err) => {
                zerror!(target: zenon_common::logs::targets::RPC, reason = %err, "can't encode a notification");
            }
        }
    }

    /// Splits `events` over the streams that someone listens to, and publishes each.
    fn publish_by_stream(
        &self,
        events: &[AccountBlock],
        stream_of: impl Fn(&AccountBlock) -> Option<Stream>,
    ) {
        let mut lists: Vec<(Stream, Vec<&AccountBlock>)> = Vec::new();
        {
            let listeners = self.listeners.lock();
            let mut list_of = HashMap::new();
            for event in events {
                let stream = stream_of(event);
                let listened_to = |stream: &Stream| listeners.by_stream.contains_key(stream);
                let Some(stream) = stream.filter(listened_to) else {
                    continue;
                };
                let list = *list_of.entry(stream).or_insert(lists.len());
                if list == lists.len() {
                    lists.push((stream, Vec::new()));
                }
                lists[list].1.push(event);
            }
        }
        for (stream, events) in lists {
            self.publish(stream, &events);
        }
    }
}

impl MomentumEventListener for SubscribeServer {
    fn insert_momentum(&self, detailed: &DetailedMomentum) {
        let momentum = Momentum {
            hash: detailed.momentum.hash,
            height: detailed.momentum.height,
        };
        self.publish(Stream::Momentums, &[momentum]);

        if self.live_subscriptions() == 0 {
            return;
        }
        let events = account_block_events(&detailed.account_blocks);
        if events.is_empty() {
            return;
        }
        self.publish(Stream::AllAccountBlocks, &events);
        self.publish_by_stream(&events, |block| {
            Some(Stream::AccountBlocksByAddress(block.address))
        });
        self.publish_by_stream(&events, |block| {
            let to_someone = is_send_block(block.block_type) && !block.to_address.is_zero();
            to_someone.then_some(Stream::UnreceivedAccountBlocksByAddress(block.to_address))
        });
    }

    /// Nobody is told about a rollback.
    fn delete_momentum(&self, _detailed: &DetailedMomentum) {}
}

impl SubscribeHook for SubscribeServer {
    fn init(&self) -> Result<(), ZenonError> {
        Ok(())
    }

    fn start(&self) -> Result<(), ZenonError> {
        match self.self_weak.upgrade() {
            Some(server) => SubscribeServer::start(&server),
            None => Err(ZenonError::Subscribe(
                "subscribe server Arc dropped".to_owned(),
            )),
        }
    }

    fn stop(&self) -> BoxFuture<'_, Result<(), ZenonError>> {
        SubscribeServer::stop(self);
        Box::pin(std::future::ready(Ok(())))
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

impl RpcService for SubscribeApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        for (name, stream) in [
            ("momentums", Stream::Momentums),
            ("allAccountBlocks", Stream::AllAccountBlocks),
        ] {
            let server = Arc::clone(&self.server);
            builder.subscription(name, 1, move |ctx, _args| server.subscribe(&ctx, stream));
        }
        let mut by_address = |name, stream: fn(Address) -> Stream| {
            let server = Arc::clone(&self.server);
            builder.subscription(name, 2, move |ctx, args| {
                server.subscribe(&ctx, stream(decode_arg(&args, 1)?))
            });
        };
        by_address("accountBlocksByAddress", Stream::AccountBlocksByAddress);
        by_address(
            "unreceivedAccountBlocksByAddress",
            Stream::UnreceivedAccountBlocksByAddress,
        );
    }
}
