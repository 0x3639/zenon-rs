//! Single flight and memory of oversized momentums for `ledger.getDetailedMomentumsByHeight`
//! (go-zenon-v1 `oversizedMomentumCache`).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use zenon_common::sync::{Condvar, Mutex};
use zenon_common::types::HashHeight;

use crate::rpc::server::{RpcCallError, RpcContext};

/// Oversized momentums remembered at most.
pub const MAX_OVERSIZED_MOMENTUMS: usize = 64;

/// How long a waiting call sleeps before it looks at its own cancellation again.
pub(crate) const WAIT_SLICE: Duration = Duration::from_millis(20);

/// Outcome of one scan: the encoded item, or `None` for a momentum over the size limit.
/// Unset when the scan was abandoned, so that a waiting call takes it over.
type Flight<T> = Arc<OnceLock<Result<Option<Arc<T>>, RpcCallError>>>;

struct State<T> {
    /// Most recently used first; at most one entry per height.
    oversized: VecDeque<HashHeight>,
    /// Running scans with the frontier they read at.
    flights: HashMap<HashHeight, (HashHeight, Flight<T>)>,
}

impl<T> State<T> {
    /// Whether `id` is known to be oversized. Forgets an entry of the same height with another
    /// hash, which a reorg replaced.
    fn is_oversized(&mut self, id: HashHeight) -> bool {
        let Some(at) = self.oversized.iter().position(|e| e.height == id.height) else {
            return false;
        };
        let known = self.oversized.remove(at) == Some(id);
        if known {
            self.oversized.push_front(id);
        }
        known
    }

    fn record_oversized(&mut self, id: HashHeight) {
        self.oversized.retain(|e| e.height != id.height);
        self.oversized.push_front(id);
        self.oversized.truncate(MAX_OVERSIZED_MOMENTUMS);
    }
}

/// Lets concurrent calls for one momentum share a single scan, and answers later calls for a
/// momentum that is over the limit by itself without any scan.
pub struct OversizedMomentums<T> {
    state: Mutex<State<T>>,
    settled: Condvar,
}

impl<T> Default for OversizedMomentums<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                oversized: VecDeque::new(),
                flights: HashMap::new(),
            }),
            settled: Condvar::new(),
        }
    }
}

/// Ends a flight on every path out of the scan, a panic included.
struct Landing<'a, T> {
    momentums: &'a OversizedMomentums<T>,
    id: HashHeight,
}

impl<T> Drop for Landing<'_, T> {
    fn drop(&mut self) {
        self.momentums.state.lock().flights.remove(&self.id);
        self.momentums.settled.notify_all();
    }
}

impl<T: Clone> OversizedMomentums<T> {
    /// Runs `scan` for momentum `id` as read at `frontier`, or takes the outcome of another call
    /// that is scanning it. `None` means `id` alone is over the limit.
    ///
    /// The wait ends when the call of `ctx` ends; the shared scan goes on for the others. If the
    /// scanning call ends first, one of the waiting calls scans in its place.
    pub fn scan(
        &self,
        ctx: &RpcContext,
        id: HashHeight,
        frontier: HashHeight,
        scan: impl FnOnce() -> Result<Option<T>, RpcCallError>,
    ) -> Result<Option<T>, RpcCallError> {
        let flight = Flight::default();
        let mut state = self.state.lock();
        loop {
            ctx.check()?;
            if state.is_oversized(id) {
                return Ok(None);
            }
            let Some((other_frontier, other)) = state.flights.get(&id) else {
                state.flights.insert(id, (frontier, Arc::clone(&flight)));
                break;
            };
            let same_frontier = *other_frontier == frontier;
            let other = Arc::clone(other);
            // By now another call may scan in place of one that was cancelled.
            let running = |state: &State<T>| {
                let now = state.flights.get(&id);
                now.is_some_and(|(_, now)| Arc::ptr_eq(now, &other))
            };
            while other.get().is_none() && running(&state) {
                self.settled.wait_for(&mut state, WAIT_SLICE);
                ctx.check()?;
            }
            match other.get() {
                None => {}
                // Confirmation counts depend on the frontier, being oversized does not.
                Some(Ok(Some(_))) if !same_frontier => {
                    drop(state);
                    return scan();
                }
                Some(outcome) => {
                    drop(state);
                    return Ok(outcome.clone()?.map(Arc::unwrap_or_clone));
                }
            }
        }
        drop(state);

        let landing = Landing {
            momentums: self,
            id,
        };
        let outcome = scan().map(|item| item.map(Arc::new));
        let abandoned = outcome.is_err() && ctx.check().is_err();
        if !abandoned {
            if matches!(outcome, Ok(None)) {
                self.state.lock().record_oversized(id);
            }
            let _ = flight.set(outcome.clone());
        }
        drop(landing);
        Ok(outcome?.map(Arc::unwrap_or_clone))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Barrier;

    use zenon_common::cancel::CancellationToken;
    use zenon_common::types::Hash;

    use super::*;

    const FRONTIER: HashHeight = HashHeight {
        hash: Hash([9; 32]),
        height: 99,
    };

    fn id(height: u64, hash: u8) -> HashHeight {
        HashHeight::new(Hash([hash; 32]), height)
    }

    fn waiting_on<T>(m: &OversizedMomentums<T>, id: HashHeight) -> usize {
        m.state
            .lock()
            .flights
            .get(&id)
            .map_or(0, |(_, flight)| Arc::strong_count(flight) - 2)
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        for _ in 0..2_000 {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out: {what}");
    }

    /// go-zenon-v1 `TestPhase7_P740`/`P749`: a cold burst scans an oversized momentum once, and
    /// later calls do not scan at all.
    #[test]
    fn concurrent_calls_scan_an_oversized_momentum_once() {
        let m = OversizedMomentums::<u32>::default();
        let ctx = RpcContext::default();
        let scans = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..16 {
                s.spawn(|| {
                    let got = m.scan(&ctx, id(2, 1), FRONTIER, || {
                        scans.fetch_add(1, Ordering::SeqCst);
                        wait_until("15 calls wait", || waiting_on(&m, id(2, 1)) == 15);
                        Ok(None)
                    });
                    assert_eq!(got, Ok(None));
                });
            }
        });
        assert_eq!(scans.load(Ordering::SeqCst), 1);
        let cached = m.scan(&ctx, id(2, 1), FRONTIER, || unreachable!("already known"));
        assert_eq!(cached, Ok(None));
    }

    #[test]
    fn waiting_calls_share_an_item_read_at_the_same_frontier_only() {
        let m = OversizedMomentums::<u64>::default();
        let ctx = RpcContext::default();
        let later = HashHeight::new(Hash([8; 32]), 100);
        let started = Barrier::new(3);
        std::thread::scope(|s| {
            s.spawn(|| {
                let got = m.scan(&ctx, id(2, 1), FRONTIER, || {
                    started.wait();
                    wait_until("2 calls wait", || waiting_on(&m, id(2, 1)) == 2);
                    Ok(Some(99))
                });
                assert_eq!(got, Ok(Some(99)));
            });
            s.spawn(|| {
                started.wait();
                let got = m.scan(&ctx, id(2, 1), FRONTIER, || unreachable!("same frontier"));
                assert_eq!(got, Ok(Some(99)));
            });
            s.spawn(|| {
                started.wait();
                assert_eq!(
                    m.scan(&ctx, id(2, 1), later, || Ok(Some(100))),
                    Ok(Some(100))
                );
            });
        });
        assert!(m.state.lock().flights.is_empty());
    }

    #[test]
    fn a_waiting_call_ends_with_its_own_cancellation_and_replaces_a_cancelled_scan() {
        let m = OversizedMomentums::<u32>::default();
        let first = RpcContext::new(CancellationToken::new());
        let impatient = RpcContext::new(CancellationToken::new());
        let patient = RpcContext::default();
        let started = Barrier::new(3);
        std::thread::scope(|s| {
            s.spawn(|| {
                let got = m.scan(&first, id(2, 1), FRONTIER, || {
                    started.wait();
                    wait_until("cancelled", || first.is_cancelled());
                    first.check()?;
                    Ok(None)
                });
                assert_eq!(got.unwrap_err().message(), "context canceled");
            });
            s.spawn(|| {
                started.wait();
                let got = m.scan(&patient, id(2, 1), FRONTIER, || Ok(Some(7)));
                assert_eq!(got, Ok(Some(7)));
            });
            let waiter = s.spawn(|| {
                started.wait();
                m.scan(&impatient, id(2, 1), FRONTIER, || unreachable!("cancelled"))
            });
            wait_until("2 calls wait", || waiting_on(&m, id(2, 1)) == 2);
            impatient.cancel.cancel();
            let got = waiter.join().unwrap();
            assert_eq!(got.unwrap_err().message(), "context canceled");
            first.cancel.cancel();
        });
    }

    /// Of the calls that wait for a cancelled scan one scans in its place, and the others wait for
    /// that one.
    #[test]
    fn a_scan_that_replaces_a_cancelled_one_is_shared() {
        let m = OversizedMomentums::<u32>::default();
        let first = RpcContext::new(CancellationToken::new());
        let ctx = RpcContext::default();
        let scans = AtomicUsize::new(0);
        let started = Barrier::new(4);
        std::thread::scope(|s| {
            s.spawn(|| {
                let got = m.scan(&first, id(2, 1), FRONTIER, || {
                    started.wait();
                    wait_until("3 calls wait", || waiting_on(&m, id(2, 1)) == 3);
                    first.cancel.cancel();
                    first.check()?;
                    Ok(None)
                });
                assert_eq!(got.unwrap_err().message(), "context canceled");
            });
            for _ in 0..3 {
                s.spawn(|| {
                    started.wait();
                    let got = m.scan(&ctx, id(2, 1), FRONTIER, || {
                        scans.fetch_add(1, Ordering::SeqCst);
                        wait_until("2 calls wait", || waiting_on(&m, id(2, 1)) == 2);
                        Ok(Some(7))
                    });
                    assert_eq!(got, Ok(Some(7)));
                });
            }
        });
        assert_eq!(scans.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_reorg_replaces_the_entry_of_a_height_and_the_oldest_entry_is_dropped() {
        let m = OversizedMomentums::<u32>::default();
        let ctx = RpcContext::default();
        let scan = |id, item| m.scan(&ctx, id, FRONTIER, || Ok(item));
        assert_eq!(scan(id(2, 1), None), Ok(None));
        assert_eq!(scan(id(2, 2), Some(1)), Ok(Some(1)));
        assert_eq!(scan(id(2, 1), Some(2)), Ok(Some(2)));

        for height in 0..=MAX_OVERSIZED_MOMENTUMS as u64 {
            assert_eq!(scan(id(height, 1), None), Ok(None));
        }
        assert_eq!(m.state.lock().oversized.len(), MAX_OVERSIZED_MOMENTUMS);
        assert_eq!(scan(id(1, 1), Some(3)), Ok(None));
        assert_eq!(scan(id(0, 1), Some(3)), Ok(Some(3)));
    }
}
