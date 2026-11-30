//! Momentum activity console event printer (`zenon/printer.go`).

use std::sync::Arc;
use std::time::SystemTime;

use zenon_chain::{Chain, MomentumEventListener};
use zenon_common::time::system_time_to_unix_secs;
use zenon_nom::DetailedMomentum;
use zenon_protocol::{Broadcaster, SyncState};

use crate::zenon::interfaces::ZenonError;

/// Chain listener that logs momentum insertion and rollback activity to stdout
/// (`zenon.EventPrinter`).
///
/// While syncing, only every fiftieth momentum is printed; once `SyncState::SyncDone`
/// is reached, every inserted momentum is printed. Every deleted momentum is printed.
pub struct EventPrinter {
    chain: Arc<dyn Chain>,
    broadcaster: Arc<dyn Broadcaster>,
}

impl EventPrinter {
    /// Creates a new [`EventPrinter`] observing `chain` and gated by `broadcaster`'s sync state.
    pub fn new(chain: Arc<dyn Chain>, broadcaster: Arc<dyn Broadcaster>) -> Self {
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

fn format_utc_datetime(t: SystemTime) -> String {
    let unix_secs = system_time_to_unix_secs(t);
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
}

impl MomentumEventListener for EventPrinter {
    fn insert_momentum(&self, detailed: &DetailedMomentum) {
        let block = &detailed.momentum;
        let txs = detailed.account_blocks.len();
        if self.broadcaster.sync_info().state == SyncState::SyncDone
            || block.height.is_multiple_of(50)
        {
            let now_str = format_utc_datetime(SystemTime::now());
            println!(
                "[Momentum inserted] Height: {}, Hash: {}, Timestamp: {}, Pillar producer address: {}, Current time: {}, Txs: {}",
                block.height,
                block.hash,
                block.timestamp_unix,
                block.producer(),
                now_str,
                txs
            );
        }
    }

    fn delete_momentum(&self, detailed: &DetailedMomentum) {
        println!(
            "[Momentum deleted] Height: {}, Hash: {}",
            detailed.momentum.height, detailed.momentum.hash
        );
    }
}
