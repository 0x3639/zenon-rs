//! Shared fixture of the fetcher tests (`retryFetcherEnv`, `fetchRecorder` and
//! `notifyHarness` of go-zenon-v1).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use zenon_common::sync::current_lock_rank;
use zenon_common::types::Hash;
use zenon_nom::{DetailedMomentum, Momentum};

use super::{FetchState, Fetcher, FetcherConfig, ImportFn, RequestFuture};
use crate::clock::SteppedClock;
use crate::error::ProtocolError;

type OnLookup = Arc<dyn Fn(Hash) + Send + Sync>;

pub(super) fn hash(n: u64) -> Hash {
    let mut h = [0x5e; 32];
    h[24..].copy_from_slice(&n.to_be_bytes());
    Hash(h)
}

pub(super) fn hashes(from: u64, count: usize) -> Vec<Hash> {
    (from..from + count as u64).map(hash).collect()
}

pub(super) fn peer(n: u64) -> String {
    format!("peer-{n}")
}

pub(super) fn momentum(height: u64, previous_hash: Hash, hash: Hash) -> Arc<DetailedMomentum> {
    Arc::new(DetailedMomentum::new(
        Momentum {
            height,
            previous_hash,
            hash,
            ..Momentum::default()
        },
        Vec::new(),
    ))
}

/// One request handed to the transport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Call {
    pub(super) peer: String,
    pub(super) hashes: Vec<Hash>,
}

pub(super) fn call(peer: &str, hashes: &[Hash]) -> Call {
    Call {
        peer: peer.to_owned(),
        hashes: hashes.to_vec(),
    }
}

type Outcomes = Arc<tokio::sync::Mutex<UnboundedReceiver<Result<(), ProtocolError>>>>;

#[derive(Default)]
struct RecorderState {
    calls: Vec<Call>,
    fail: HashSet<String>,
    gates: HashMap<String, Outcomes>,
    active: usize,
    max_active: usize,
}

/// Stands in for the transport: records every request, can fail those to a peer
/// and can hold them until the test releases them.
pub(super) struct Recorder {
    state: Mutex<RecorderState>,
    entered_tx: UnboundedSender<Call>,
    entered: tokio::sync::Mutex<UnboundedReceiver<Call>>,
}

impl Recorder {
    fn new() -> Arc<Self> {
        let (entered_tx, entered) = unbounded_channel();
        Arc::new(Self {
            state: Mutex::default(),
            entered_tx,
            entered: tokio::sync::Mutex::new(entered),
        })
    }

    fn request(self: &Arc<Self>, peer: &str, hashes: Vec<Hash>) -> RequestFuture {
        assert_eq!(current_lock_rank(), None, "request made under a lock");
        let rec = Arc::clone(self);
        let call = Call {
            peer: peer.to_owned(),
            hashes,
        };
        Box::pin(async move {
            let (gate, fail) = {
                let mut s = rec.state.lock().unwrap();
                s.calls.push(call.clone());
                s.active += 1;
                s.max_active = s.max_active.max(s.active);
                (
                    s.gates.get(&call.peer).cloned(),
                    s.fail.contains(&call.peer),
                )
            };
            let mut result = if fail {
                Err(ProtocolError::msg("peer gone"))
            } else {
                Ok(())
            };
            if let Some(gate) = gate {
                let _ = rec.entered_tx.send(call);
                if let Some(outcome) = gate.lock().await.recv().await {
                    result = outcome;
                }
            }
            rec.state.lock().unwrap().active -= 1;
            result
        })
    }

    /// Holds requests to `peer` until an outcome is sent for each. Dropping the
    /// sender lets them through.
    pub(super) fn gate(&self, peer: &str) -> UnboundedSender<Result<(), ProtocolError>> {
        let (tx, rx) = unbounded_channel();
        self.state
            .lock()
            .unwrap()
            .gates
            .insert(peer.to_owned(), Arc::new(tokio::sync::Mutex::new(rx)));
        tx
    }

    pub(super) fn fail_for(&self, peer: &str) {
        self.state.lock().unwrap().fail.insert(peer.to_owned());
    }

    pub(super) fn heal(&self, peer: &str) {
        self.state.lock().unwrap().fail.remove(peer);
    }

    /// Waits for the next held request.
    pub(super) async fn entered(&self) -> Call {
        tokio::time::timeout(Duration::from_secs(10), async {
            self.entered.lock().await.recv().await
        })
        .await
        .expect("no gated request was made")
        .expect("recorder gone")
    }

    pub(super) fn calls(&self) -> Vec<Call> {
        self.state.lock().unwrap().calls.clone()
    }

    pub(super) fn calls_to(&self, peer: &str) -> Vec<Vec<Hash>> {
        self.calls()
            .into_iter()
            .filter(|c| c.peer == peer)
            .map(|c| c.hashes)
            .collect()
    }

    /// Returns and clears the requests recorded so far.
    pub(super) fn take(&self) -> Vec<Call> {
        std::mem::take(&mut self.state.lock().unwrap().calls)
    }

    #[track_caller]
    pub(super) fn expect(&self, want: &[Call]) {
        assert_eq!(self.take(), want);
    }

    pub(super) fn active(&self) -> usize {
        self.state.lock().unwrap().active
    }

    pub(super) fn max_active(&self) -> usize {
        self.state.lock().unwrap().max_active
    }
}

/// A fetcher over stub callbacks. The head is at height 10, the clock is stepped
/// by the test, and nothing runs in the background until `f.start()`: the async
/// helpers write the requests they cause before they return.
pub(super) struct Env {
    pub(super) f: Arc<Fetcher>,
    pub(super) rec: Arc<Recorder>,
    pub(super) clock: Arc<SteppedClock>,
    pub(super) head: Hash,
    pub(super) known: Arc<Mutex<HashSet<Hash>>>,
    pub(super) synced: Arc<AtomicBool>,
    pub(super) lookups: Arc<AtomicUsize>,
    on_lookup: Arc<Mutex<Option<OnLookup>>>,
    pub(super) imported: Arc<Mutex<Vec<Hash>>>,
    /// Failed imports of requested momentums, by the peer that served them.
    pub(super) failures: Arc<Mutex<Vec<(String, String)>>>,
    /// Failed imports of gossiped momentums, by the peer that passed them on.
    pub(super) relay_failures: Arc<Mutex<Vec<(String, Hash)>>>,
}

impl Env {
    pub(super) fn new() -> Self {
        Self::with_import(Arc::new(|_, _| Ok(())))
    }

    pub(super) fn with_import(import_block: ImportFn) -> Self {
        let rec = Recorder::new();
        let clock = SteppedClock::new();
        let head = hash(u64::MAX);
        let known: Arc<Mutex<HashSet<Hash>>> = Arc::default();
        let synced = Arc::new(AtomicBool::new(true));
        let lookups = Arc::new(AtomicUsize::new(0));
        let on_lookup: Arc<Mutex<Option<OnLookup>>> = Arc::default();
        let imported: Arc<Mutex<Vec<Hash>>> = Arc::default();
        let failures: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let relay_failures: Arc<Mutex<Vec<(String, Hash)>>> = Arc::default();

        let is_synced = Arc::clone(&synced);
        let (c_known, c_lookups, c_hook) = (
            Arc::clone(&known),
            Arc::clone(&lookups),
            Arc::clone(&on_lookup),
        );
        let c_rec = Arc::clone(&rec);
        let c_failures = Arc::clone(&failures);
        let c_relay_failures = Arc::clone(&relay_failures);
        let c_imported = Arc::clone(&imported);
        let f = Fetcher::new(FetcherConfig {
            is_synced: Arc::new(move || is_synced.load(Ordering::SeqCst)),
            current_head: Arc::new(move || (head, 10)),
            has_momentum: Arc::new(move |h| {
                assert_eq!(current_lock_rank(), None, "store read under a lock");
                c_lookups.fetch_add(1, Ordering::SeqCst);
                let hook = c_hook.lock().unwrap().clone();
                if let Some(hook) = hook {
                    hook(h);
                }
                let known = c_known.lock().unwrap();
                known.contains(&h)
            }),
            request_blocks: Arc::new(move |peer, hashes| c_rec.request(peer, hashes)),
            import_block,
            import_failed: Arc::new(move |peer, err| {
                assert_eq!(current_lock_rank(), None, "failure reported under a lock");
                c_failures
                    .lock()
                    .unwrap()
                    .push((peer.to_owned(), err.to_string()));
            }),
            relay_failed: Arc::new(move |peer, momentum, _| {
                assert_eq!(current_lock_rank(), None, "failure reported under a lock");
                c_relay_failures
                    .lock()
                    .unwrap()
                    .push((peer.to_owned(), momentum.hash));
            }),
            on_imported: Arc::new(move |dm| {
                assert_eq!(current_lock_rank(), None, "import reported under a lock");
                c_imported.lock().unwrap().push(dm.momentum.hash);
            }),
            fatal: Arc::new(|what, err| panic!("fatal: {what}: {err}")),
            now: clock.now_fn(),
        });
        Self {
            f: Arc::new(f),
            rec,
            clock,
            head,
            known,
            synced,
            lookups,
            on_lookup,
            imported,
            failures,
            relay_failures,
        }
    }

    pub(super) async fn notify(&self, peer: &str, hashes: &[Hash]) -> usize {
        let n = self.f.notify(peer, hashes);
        self.f.inner.drain_sends().await;
        n
    }

    pub(super) async fn unregister(&self, peer: &str) {
        self.f.unregister_peer(peer);
        self.f.inner.drain_sends().await;
    }

    /// One expiry sweep, as the loop's ticker would run it.
    pub(super) async fn expire(&self) {
        self.f.inner.prune_expired();
        self.f.inner.drain_sends().await;
    }

    pub(super) async fn filter(
        &self,
        origin: &str,
        blocks: &[Arc<DetailedMomentum>],
        claimed: &[Hash],
    ) -> (Vec<Arc<DetailedMomentum>>, Vec<Arc<DetailedMomentum>>) {
        let claimed = claimed.iter().copied().collect();
        let split = self.f.filter(origin, blocks.to_vec(), &claimed);
        self.f.inner.drain_sends().await;
        split
    }

    /// Feeds a reply through `filter` and `enqueue_requested` as the handler does
    /// and requires every momentum to be requested and admitted.
    pub(super) async fn deliver(&self, origin: &str, blocks: &[Arc<DetailedMomentum>]) {
        let (requested, rest) = self.filter(origin, blocks, &[]).await;
        assert_eq!((requested.len(), rest.len()), (blocks.len(), 0));
        for dm in requested {
            self.f.enqueue_requested(origin, dm).unwrap();
        }
    }

    pub(super) fn mark_known(&self, h: Hash) {
        self.known.lock().unwrap().insert(h);
    }

    pub(super) fn set_synced(&self, v: bool) {
        self.synced.store(v, Ordering::SeqCst);
    }

    /// Runs `hook` inside every store lookup.
    pub(super) fn on_lookup(&self, hook: impl Fn(Hash) + Send + Sync + 'static) {
        *self.on_lookup.lock().unwrap() = Some(Arc::new(hook));
    }

    pub(super) fn take_lookups(&self) -> usize {
        self.lookups.swap(0, Ordering::SeqCst)
    }

    /// A child of the head.
    pub(super) fn child(&self, h: Hash) -> Arc<DetailedMomentum> {
        momentum(11, self.head, h)
    }

    /// `n` consecutive momentums on top of the head with `data_len` bytes of data.
    pub(super) fn chain(
        &self,
        n: usize,
        base: u64,
        data_len: usize,
    ) -> (Vec<Hash>, Vec<Arc<DetailedMomentum>>) {
        let hs = hashes(base, n);
        let mut previous_hash = self.head;
        let dms = hs
            .iter()
            .zip(11..)
            .map(|(&hash, height)| {
                let dm = Arc::new(DetailedMomentum::new(
                    Momentum {
                        height,
                        previous_hash,
                        hash,
                        data: vec![0; data_len],
                        ..Momentum::default()
                    },
                    Vec::new(),
                ));
                previous_hash = hash;
                dm
            })
            .collect();
        (hs, dms)
    }

    #[track_caller]
    pub(super) fn expect_announcers(&self, h: Hash, current: &str, alternates: &[&str]) {
        let want = (
            current.to_owned(),
            alternates.iter().map(|&p| p.to_owned()).collect(),
        );
        assert_eq!(self.f.announcers(&h), Some(want));
    }

    /// Requires `tracked` hashes in all and exactly these allowance counters.
    #[track_caller]
    pub(super) fn expect_announces(&self, tracked: usize, by_peer: &[(&str, usize)]) {
        let want = by_peer.iter().map(|&(p, n)| (p.to_owned(), n)).collect();
        assert_eq!(self.f.announce_state(), (tracked, want));
    }

    pub(super) fn announced_by(&self, peer: &str) -> usize {
        self.f.inner.state.lock().announced_by(peer)
    }

    pub(super) fn tracked(&self, h: &Hash) -> bool {
        self.f.announcers(h).is_some()
    }

    #[track_caller]
    pub(super) fn expect_fetch(&self, h: Hash, state: FetchState, attempt: u32) {
        assert_eq!(self.f.fetch_state(&h), Some((state, attempt)));
    }

    pub(super) async fn await_in_flight(&self, h: Hash) {
        eventually("request to be written", || {
            matches!(self.f.fetch_state(&h), Some((FetchState::InFlight, _)))
        })
        .await;
    }
}

pub(super) async fn eventually(what: &str, cond: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !cond() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

impl Fetcher {
    /// The peer a hash is asked from and the alternates waiting behind it.
    pub(crate) fn announcers(&self, h: &Hash) -> Option<(String, Vec<String>)> {
        let s = self.inner.state.lock();
        s.announces.get(h).map(|e| {
            (
                e.current().to_string(),
                e.peers[e.next..].iter().map(ToString::to_string).collect(),
            )
        })
    }

    /// The number of tracked hashes and every peer's allowance counter.
    pub(crate) fn announce_state(&self) -> (usize, BTreeMap<String, usize>) {
        let s = self.inner.state.lock();
        let by_peer = s
            .announces_by_peer
            .iter()
            .map(|(p, n)| (p.to_string(), *n))
            .collect();
        (s.announces.len(), by_peer)
    }

    pub(super) fn fetch_state(&self, h: &Hash) -> Option<(FetchState, u32)> {
        let s = self.inner.state.lock();
        s.announces.get(h).map(|e| (e.state, e.attempt))
    }

    /// Items waiting in `peer`'s send queue, stale ones included.
    pub(super) fn pending_sends(&self, peer: &str) -> usize {
        let s = self.inner.state.lock();
        s.sends.get(peer).map_or(0, |p| p.items.len())
    }

    pub(crate) fn queued_len(&self) -> usize {
        self.inner.state.lock().queued.len()
    }
}
