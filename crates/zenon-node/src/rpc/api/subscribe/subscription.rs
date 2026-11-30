//! Subscription types, options, and per-subscription state for `rpc::api::subscribe`.
//!
//! 1:1 port of Go `rpc/api/subscribe/subscription.go`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;
use tokio::sync::mpsc;
use zenon_common::types::Address;

use crate::rpc::server::{Notifier, Subscription as RpcSubscription};

/// Queue depth per subscription between the broadcast worker and the delivery task.
/// Must exceed `rpc::server::MAX_PENDING_NOTIFICATIONS` (`128`) so pre-activation
/// overflow can still trip notifier overflow and tear down the connection.
pub const DELIVER_QUEUE_SIZE: usize = 256;

/// Identifies the kind of event stream a subscription delivers and selects its bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SubscriptionType {
    AllAccountBlocks = 1,
    AccountBlocksByAddress = 2,
    UnreceivedAccountBlocksByAddress = 3,
    Momentums = 4,
}

impl SubscriptionType {
    pub const ALL: [SubscriptionType; 4] = [
        SubscriptionType::AllAccountBlocks,
        SubscriptionType::AccountBlocksByAddress,
        SubscriptionType::UnreceivedAccountBlocksByAddress,
        SubscriptionType::Momentums,
    ];
}

#[derive(Debug, Clone)]
pub struct SubscriptionOptions {
    pub subscription_type: SubscriptionType,
    pub create_time: Instant,
    pub address: Address,
}

impl SubscriptionOptions {
    pub fn blocks() -> Self {
        Self {
            subscription_type: SubscriptionType::AllAccountBlocks,
            create_time: Instant::now(),
            address: Address::ZERO,
        }
    }

    pub fn blocks_by_address(addr: Address) -> Self {
        Self {
            subscription_type: SubscriptionType::AccountBlocksByAddress,
            create_time: Instant::now(),
            address: addr,
        }
    }

    pub fn unreceived_blocks_by_address(addr: Address) -> Self {
        Self {
            subscription_type: SubscriptionType::UnreceivedAccountBlocksByAddress,
            create_time: Instant::now(),
            address: addr,
        }
    }

    pub fn momentums() -> Self {
        Self {
            subscription_type: SubscriptionType::Momentums,
            create_time: Instant::now(),
            address: Address::ZERO,
        }
    }
}

/// Pairs an installed event stream with the `rpc::server` subscription & notifier.
pub struct Subscription {
    pub options: SubscriptionOptions,
    pub rpc: Arc<RpcSubscription>,
    pub notifier: Arc<Notifier>,
    closed_latch: AtomicBool,
    pub deliver_tx: mpsc::Sender<Value>,
    deliver_rx: parking_lot::Mutex<Option<mpsc::Receiver<Value>>>,
}

impl Subscription {
    pub fn new(notifier: Arc<Notifier>, options: SubscriptionOptions) -> Arc<Self> {
        let rpc = notifier.create_subscription();
        let (deliver_tx, deliver_rx) = mpsc::channel(DELIVER_QUEUE_SIZE);
        Arc::new(Self {
            options,
            rpc,
            notifier,
            closed_latch: AtomicBool::new(false),
            deliver_tx,
            deliver_rx: parking_lot::Mutex::new(Some(deliver_rx)),
        })
    }

    pub(crate) fn take_deliver_rx(&self) -> Option<mpsc::Receiver<Value>> {
        self.deliver_rx.lock().take()
    }

    /// Non-blocking latched check reporting whether the subscription has ended
    /// (client unsubscribed or underlying RPC connection closed).
    pub fn is_closed(&self) -> bool {
        if self.closed_latch.load(Ordering::Acquire) {
            return true;
        }
        if let Some(res) = self.rpc.poll_err() {
            tracing::info!(
                id = %self.rpc.id,
                reason = ?res,
                "unsubscribing due to rpc-sub"
            );
            self.closed_latch.store(true, Ordering::Release);
            return true;
        }
        if self.notifier.closed().is_cancelled() {
            tracing::info!(
                id = %self.rpc.id,
                reason = "notifier-closed",
                "unsubscribing"
            );
            self.closed_latch.store(true, Ordering::Release);
            return true;
        }
        false
    }
}
