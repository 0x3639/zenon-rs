//! Time-indexed momentum binary search (`chain/momentum/range.go`).

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use zenon_common::storage::KvRead;
use zenon_common::time::system_time_to_unix_secs;
use zenon_nom::Momentum;

use crate::error::ChainError;
use crate::store::read_entry_by_height;

use super::ledger_store::MomentumStore;

#[inline]
fn system_time_to_unix_nanos(t: SystemTime) -> i128 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i128) * 1_000_000_000 + (d.subsec_nanos() as i128),
        Err(err) => {
            let d = err.duration();
            -((d.as_secs() as i128) * 1_000_000_000 + (d.subsec_nanos() as i128))
        }
    }
}

#[inline]
fn momentum_unix_nanos(m: &Momentum) -> i128 {
    (m.timestamp_unix as i128) * 1_000_000_000
}

impl<S: KvRead> MomentumStore<S> {
    /// Returns the highest momentum with timestamp strictly before `timestamp`, or `Ok(None)` if
    /// `timestamp <= genesis.timestamp` or the chain is empty.
    pub fn get_momentum_before_time(
        &self,
        timestamp: SystemTime,
    ) -> Result<Option<Momentum>, ChainError> {
        let genesis = self.genesis_ref().get_genesis_momentum();
        let Some(frontier_momentum) = self.get_frontier_momentum()? else {
            return Ok(None);
        };

        let time_nanosecond = system_time_to_unix_nanos(timestamp);
        if momentum_unix_nanos(&genesis) >= time_nanosecond {
            return Ok(None);
        }
        if momentum_unix_nanos(&frontier_momentum) < time_nanosecond {
            return Ok(Some(frontier_momentum));
        }

        let end_sec = i128::from(frontier_momentum.timestamp_unix);
        let time_sec = i128::from(system_time_to_unix_secs(timestamp));

        let gap = (end_sec - time_sec).clamp(0, i128::from(u64::MAX)) as u64;
        let mut estimate_height = if frontier_momentum.height > gap {
            frontier_momentum.height - gap
        } else {
            1
        };

        let mut high_boundary: Option<Momentum> = None;
        let mut low_boundary: Option<Momentum> = None;

        while high_boundary.is_none() || low_boundary.is_none() {
            let block = self
                .momentum_or_genesis(estimate_height, &genesis)
                .map_err(|err| {
                    ChainError::Other(format!(
                        "GetMomentumByHeight failed; reason: {err}; height: {estimate_height}"
                    ))
                })?;
            let Some(block) = block else {
                return Err(ChainError::Other(format!(
                    "GetMomentumByHeight failed; reason: block is nil;  height: {estimate_height}"
                )));
            };

            if momentum_unix_nanos(&block) >= time_nanosecond {
                let mut gap = (i128::from(block.timestamp_unix) - time_sec)
                    .clamp(0, i128::from(u64::MAX)) as u64;
                if gap == 0 {
                    gap = 1;
                }
                let block_height = block.height;
                high_boundary = Some(block);

                if block_height <= gap {
                    low_boundary = Some(genesis.clone());
                    break;
                } else {
                    estimate_height = block_height - gap;
                }
            } else {
                let block_height = block.height;
                let block_sec = i128::from(block.timestamp_unix);
                low_boundary = Some(block);

                let delta = (time_sec - block_sec).clamp(0, i128::from(u64::MAX)) as u64;
                estimate_height = block_height.saturating_add(delta);
                // A target inside the same second as block gives a zero step;
                // move up anyway or the next pass reads this height again.
                if estimate_height <= block_height {
                    estimate_height = block_height.saturating_add(1);
                }
                if estimate_height > frontier_momentum.height {
                    high_boundary = Some(frontier_momentum.clone());
                }
            }
        }

        let low = low_boundary.expect("low_boundary set by loop");
        let high = high_boundary.expect("high_boundary set by loop");
        if high.height == low.height.saturating_add(1) {
            return Ok(Some(low));
        }

        self.binary_search_before_time(&low, &high, time_nanosecond)
            .map_err(|err| {
                ChainError::Other(format!(
                    "binarySearchBeforeTime failed; reason: {err}; lowBoundary: {low:?}, highBoundary: {high:?}; timeNanosecond:  {time_nanosecond}"
                ))
            })
    }

    /// `GetMomentumByHeight(height)`, except that height 1 (the genesis momentum, pinned to the
    /// configured genesis hash by `Chain::init`) is answered with `genesis` once its stored entry
    /// has been read: the read keeps a stale pinned view failing closed, and skipping the decode
    /// matters because the estimate above lands on height 1 for every target older than
    /// `frontier.height` seconds and the Alphanet genesis momentum is large (`RS-27`).
    fn momentum_or_genesis(
        &self,
        height: u64,
        genesis: &Momentum,
    ) -> Result<Option<Momentum>, ChainError> {
        if height == 1 && genesis.height == 1 {
            return Ok(read_entry_by_height(&self.kv, height)?.map(|_| genesis.clone()));
        }
        self.get_momentum_by_height(height)
    }

    pub(crate) fn binary_search_before_time(
        &self,
        start: &Momentum,
        end: &Momentum,
        time_nanosecond: i128,
    ) -> Result<Option<Momentum>, ChainError> {
        let span = end
            .height
            .checked_sub(start.height)
            .and_then(|d| d.checked_add(1))
            .ok_or_else(|| ChainError::Other("momentum binary search span overflow".into()))?;
        let n = usize::try_from(span)
            .map_err(|_| ChainError::Other("momentum binary search span overflow".into()))?;

        // O(log n) map allocation: never pre-size for the full span.
        let mut block_map: HashMap<usize, Momentum> = HashMap::new();
        let mut lo = 0usize;
        let mut hi = n;

        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let height = start.height + mid as u64;
            let Some(block) = self.momentum_or_genesis(height, start)? else {
                return Err(ChainError::Other(
                    "GetMomentumByHeight failed; reason: block is nill".into(),
                ));
            };
            let ge = momentum_unix_nanos(&block) >= time_nanosecond;
            block_map.insert(mid, block);
            if !ge {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }

        let i = lo;
        if i >= n || i == 0 {
            return Ok(None);
        }
        if let Some(block) = block_map.remove(&(i - 1)) {
            return Ok(Some(block));
        }
        self.get_momentum_by_height(start.height + (i - 1) as u64)
    }
}
