//! Logs momentum activity (`zenon/printer.go`).

use std::sync::Arc;

use zenon_chain::{Chain, MomentumEventListener};
use zenon_common::logs::targets;
use zenon_common::zinfo;
use zenon_nom::DetailedMomentum;
use zenon_protocol::{Broadcaster, SyncState};

use crate::zenon::interfaces::ZenonError;

/// Chain listener that logs momentum insertion and rollback activity (`zenon.EventPrinter`).
///
/// While syncing, only every fiftieth momentum is logged; once `SyncState::SyncDone`
/// is reached, every inserted momentum is logged. Every deleted momentum is logged.
pub struct EventPrinter {
    chain: Arc<Chain>,
    broadcaster: Arc<dyn Broadcaster>,
}

impl EventPrinter {
    /// Creates a new [`EventPrinter`] observing `chain` and gated by `broadcaster`'s sync state.
    pub fn new(chain: Arc<Chain>, broadcaster: Arc<dyn Broadcaster>) -> Self {
        Self { chain, broadcaster }
    }

    pub fn init(&self) -> Result<(), ZenonError> {
        Ok(())
    }

    pub fn start(self: &Arc<Self>) -> Result<(), ZenonError> {
        self.chain
            .register(Arc::clone(self) as Arc<dyn MomentumEventListener>);
        Ok(())
    }

    pub fn stop(self: &Arc<Self>) -> Result<(), ZenonError> {
        let listener: Arc<dyn MomentumEventListener> =
            Arc::clone(self) as Arc<dyn MomentumEventListener>;
        self.chain.unregister(&listener);
        Ok(())
    }
}

impl MomentumEventListener for EventPrinter {
    fn insert_momentum(&self, detailed: &DetailedMomentum) {
        let block = &detailed.momentum;
        if self.broadcaster.sync_info().state == SyncState::SyncDone
            || block.height.is_multiple_of(50)
        {
            zinfo!(
                target: targets::ZENON,
                height = block.height,
                hash = %block.hash,
                timestamp = block.timestamp_unix,
                producer = %block.producer(),
                txs = detailed.account_blocks.len(),
                "momentum inserted"
            );
        }
    }

    fn delete_momentum(&self, detailed: &DetailedMomentum) {
        zinfo!(
            target: targets::ZENON,
            height = detailed.momentum.height,
            hash = %detailed.momentum.hash,
            "momentum deleted"
        );
    }
}
