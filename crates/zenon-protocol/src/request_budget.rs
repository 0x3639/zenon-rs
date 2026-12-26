//! Per-peer request budgets (`protocol/request_budget.go`).
//!
//! `GetBlocksMsg`, `GetBlockHashesMsg` and `GetBlockHashesFromNumberMsg` are
//! each bounded per message, but nothing bounded how much work one peer could
//! have the receiver do over time. Every peer has two token buckets, shared by
//! the three request codes and kept from one connection to the next
//! ([`PeerBudgets`]):
//! - Lookup bucket: `8,192 lookups/s`, `32,768` burst, **`8x` DB-miss penalty**.
//! - Reply-byte bucket: `16 MiB/s`, `64 MiB` burst.

use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;

use tokio::time::{Duration, Instant};
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::lru::LruMap;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::zdebug;

use crate::clock::{tokio_now, NowFn};
use crate::error::ProtocolError;
use crate::protocol::ErrCode;

/// Sustained lookup units one peer may spend per second (`RequestLookupRate`).
pub const REQUEST_LOOKUP_RATE: f64 = 8192.0;
/// Lookup units a peer holds when idle; also caps one charge (`RequestLookupBurst`).
pub const REQUEST_LOOKUP_BURST: f64 = 32768.0;
/// Cost of a `GetBlocksMsg` lookup for an unknown hash, including the unit
/// every lookup costs (`RequestMissCost`).
pub const REQUEST_MISS_COST: f64 = 8.0;
/// Sustained reply bytes one peer may be sent per second (`RequestReplyByteRate`).
pub const REQUEST_REPLY_BYTE_RATE: f64 = 16.0 * 1024.0 * 1024.0;
/// Reply bytes a peer holds when idle; caps one reply (`RequestReplyByteBurst`).
pub const REQUEST_REPLY_BYTE_BURST: f64 = 64.0 * 1024.0 * 1024.0;

/// Peers whose budgets are remembered (`PeerBudgetCacheCap`).
pub const PEER_BUDGET_CACHE_CAP: usize = 2048;

/// Go `errResp(code, format, v...)`.
#[inline]
pub fn err_resp(code: ErrCode, detail: impl Into<String>) -> ProtocolError {
    ProtocolError::wire(code, detail)
}

/// A lazily refilled token bucket whose balance may go negative: `reserve`
/// deducts first and reports how long the deficit takes to refill
/// (`tokenBucket`).
pub struct TokenBucket {
    rate: f64,
    burst: f64,
    tokens: f64,
    last: Instant,
    now: NowFn,
}

impl TokenBucket {
    /// `newTokenBucket`; `now = None` uses the tokio clock.
    pub fn new(rate: f64, burst: f64, now: Option<NowFn>) -> Self {
        let now = now.unwrap_or_else(tokio_now);
        let last = now();
        Self {
            rate,
            burst,
            tokens: burst,
            last,
            now,
        }
    }

    /// Credits the time elapsed since the last refill, capped at the burst. A
    /// clock that moved backwards credits nothing and is not recorded.
    fn refill(&mut self) {
        let t = (self.now)();
        if t > self.last {
            let elapsed = t - self.last;
            self.tokens += elapsed.as_secs_f64() * self.rate;
            if self.tokens > self.burst {
                self.tokens = self.burst;
            }
            self.last = t;
        }
    }

    /// Deducts `n` units and returns how long the caller must wait before the
    /// deduction is covered by the refill. Returns `None`, deducting nothing,
    /// when `n` can never be covered.
    pub fn reserve(&mut self, n: f64) -> Option<Duration> {
        if n > self.burst {
            return None;
        }
        self.refill();
        if n <= self.tokens {
            self.tokens -= n;
            return Some(Duration::ZERO);
        }
        if self.rate <= 0.0 {
            return None;
        }
        let deficit = n - self.tokens;
        self.tokens -= n;
        // Go: time.Duration(deficit / rate * float64(time.Second)) truncates to ns.
        let nanos = deficit / self.rate * 1e9;
        Some(Duration::from_nanos(nanos as u64))
    }

    /// Current balance (tests).
    pub fn tokens(&self) -> f64 {
        self.tokens
    }

    /// Bucket capacity.
    pub fn burst(&self) -> f64 {
        self.burst
    }

    /// Refill rate (tests).
    #[cfg(test)]
    pub(crate) fn rate(&self) -> f64 {
        self.rate
    }
}

/// Boxed future alias (zero `futures` crate dependency).
pub type WaitFuture = Pin<Box<dyn Future<Output = Result<(), ProtocolError>> + Send + 'static>>;

/// Waits for a pacing delay, or fails when the peer goes away.
pub type WaitFn = Arc<dyn Fn(Duration) -> WaitFuture + Send + Sync>;

/// What a peer has left. The locks are leaf `L6` locks held only for `reserve`.
struct Buckets {
    lookups: Mutex<TokenBucket>,
    reply_bytes: Mutex<TokenBucket>,
}

impl Buckets {
    fn new(
        lookup_rate: f64,
        lookup_burst: f64,
        byte_rate: f64,
        byte_burst: f64,
        now: Option<NowFn>,
    ) -> Arc<Self> {
        let lookups = TokenBucket::new(lookup_rate, lookup_burst, now.clone());
        let reply_bytes = TokenBucket::new(byte_rate, byte_burst, now);
        Arc::new(Self {
            lookups: Mutex::with_rank(lookups, lock_rank::L6),
            reply_bytes: Mutex::with_rank(reply_bytes, lock_rank::L6),
        })
    }

    fn new_default(now: Option<NowFn>) -> Arc<Self> {
        Self::new(
            REQUEST_LOOKUP_RATE,
            REQUEST_LOOKUP_BURST,
            REQUEST_REPLY_BYTE_RATE,
            REQUEST_REPLY_BYTE_BURST,
            now,
        )
    }
}

/// One peer's budget for the three request codes (`requestBudget`), as one of its connections
/// uses it. The wait runs with no lock held.
pub struct RequestBudget {
    id: String,
    buckets: Arc<Buckets>,
    wait: WaitFn,
}

impl RequestBudget {
    /// `newRequestBudget`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: impl Into<String>,
        lookup_rate: f64,
        lookup_burst: f64,
        byte_rate: f64,
        byte_burst: f64,
        now: Option<NowFn>,
        wait: WaitFn,
    ) -> Self {
        Self {
            id: id.into(),
            buckets: Buckets::new(lookup_rate, lookup_burst, byte_rate, byte_burst, now),
            wait,
        }
    }

    /// `newDefaultRequestBudget`: default rates; a wait ends early, with an
    /// error, when `closed` fires.
    pub fn new_default(id: impl Into<String>, closed: Option<CancellationToken>) -> Self {
        Self {
            id: id.into(),
            buckets: Buckets::new_default(None),
            wait: sleep_unless_closed(closed),
        }
    }

    async fn admit(&self, which: Which, n: f64) -> Result<(), ProtocolError> {
        let (what, reserved, burst) = {
            let mut bucket = match which {
                Which::Lookups => self.buckets.lookups.lock(),
                Which::ReplyBytes => self.buckets.reply_bytes.lock(),
            };
            let burst = bucket.burst();
            (which.name(), bucket.reserve(n), burst)
        };
        let d = match reserved {
            None => {
                return Err(err_resp(
                    ErrCode::RequestBudgetExceeded,
                    format!("{what}: {n:.0} requested, at most {burst:.0} per charge"),
                ))
            }
            Some(d) => d,
        };
        if d.is_zero() {
            return Ok(());
        }
        zdebug!(
            target: targets::PROTOCOL,
            peer_id = %self.id,
            budget = what,
            wait = ?d,
            "pacing peer request"
        );
        (self.wait)(d).await
    }

    /// Charges `n` lookup units, waiting for the refill when short.
    pub async fn admit_lookups(&self, n: f64) -> Result<(), ProtocolError> {
        self.admit(Which::Lookups, n).await
    }

    /// Charges the remainder of [`REQUEST_MISS_COST`] after the unit the lookup
    /// itself cost.
    pub async fn charge_miss(&self) -> Result<(), ProtocolError> {
        self.admit_lookups(REQUEST_MISS_COST - 1.0).await
    }

    /// Charges `n` reply bytes under the same rules.
    pub async fn admit_reply_bytes(&self, n: usize) -> Result<(), ProtocolError> {
        self.admit(Which::ReplyBytes, n as f64).await
    }

    /// Lookup bucket balance (tests).
    pub fn lookup_tokens(&self) -> f64 {
        self.buckets.lookups.lock().tokens()
    }

    /// Reply-byte bucket balance (tests).
    pub fn reply_byte_tokens(&self) -> f64 {
        self.buckets.reply_bytes.lock().tokens()
    }

    /// Lookup refill rate (tests).
    #[cfg(test)]
    pub(crate) fn lookup_rate(&self) -> f64 {
        self.buckets.lookups.lock().rate()
    }

    /// Lookup burst capacity (tests).
    #[cfg(test)]
    pub(crate) fn lookup_burst(&self) -> f64 {
        self.buckets.lookups.lock().burst()
    }

    /// Reply-byte refill rate (tests).
    #[cfg(test)]
    pub(crate) fn reply_byte_rate(&self) -> f64 {
        self.buckets.reply_bytes.lock().rate()
    }

    /// Reply-byte burst capacity (tests).
    #[cfg(test)]
    pub(crate) fn reply_byte_burst(&self) -> f64 {
        self.buckets.reply_bytes.lock().burst()
    }

    /// Directly reserves `n` lookup units without sleeping (tests).
    #[cfg(test)]
    pub(crate) fn reserve_lookups(&self, n: f64) -> Option<Duration> {
        self.buckets.lookups.lock().reserve(n)
    }
}

struct KnownPeer {
    buckets: Arc<Buckets>,
    /// Where it connected from last.
    ip: Option<IpAddr>,
}

/// The budgets of the [`PEER_BUDGET_CACHE_CAP`] peers that connected last (`getOrCreateBudget`).
///
/// A peer could otherwise refill its budget by connecting again. `peers` is an `L6` lock held for
/// the lookup only.
pub struct PeerBudgets {
    peers: Mutex<LruMap<String, KnownPeer>>,
    now: NowFn,
}

impl PeerBudgets {
    pub fn new(now: NowFn) -> Self {
        Self {
            peers: Mutex::with_rank(LruMap::new(PEER_BUDGET_CACHE_CAP), lock_rank::L6),
            now,
        }
    }

    /// The budget `id` left behind, or a full one, for a connection from `ip` that ends when
    /// `closed` fires.
    pub fn open(
        &self,
        id: &str,
        ip: Option<IpAddr>,
        closed: Option<CancellationToken>,
    ) -> RequestBudget {
        let mut peers = self.peers.lock();
        let buckets = if let Some(known) = peers.get_mut(id) {
            known.ip = ip.or(known.ip);
            Arc::clone(&known.buckets)
        } else {
            let buckets = Buckets::new_default(Some(Arc::clone(&self.now)));
            let known = KnownPeer {
                buckets: Arc::clone(&buckets),
                ip,
            };
            peers.put(id.to_string(), known);
            buckets
        };
        RequestBudget {
            id: id.to_string(),
            buckets,
            wait: sleep_unless_closed(closed),
        }
    }

    /// The address `id` connected from last (`peerRemoteAddr`).
    pub fn last_ip(&self, id: &str) -> Option<IpAddr> {
        self.peers.lock().peek(id).and_then(|known| known.ip)
    }
}

#[derive(Clone, Copy)]
enum Which {
    Lookups,
    ReplyBytes,
}

impl Which {
    fn name(self) -> &'static str {
        match self {
            Which::Lookups => "lookups",
            Which::ReplyBytes => "reply bytes",
        }
    }
}

/// A wait that sleeps for the given duration unless `closed` fires first
/// (`sleepUnlessClosed`). A `None` token never fires.
pub fn sleep_unless_closed(closed: Option<CancellationToken>) -> WaitFn {
    Arc::new(move |d: Duration| {
        let closed = closed.clone();
        Box::pin(async move {
            match closed {
                None => {
                    tokio::time::sleep(d).await;
                    Ok(())
                }
                Some(token) => tokio::select! {
                    _ = tokio::time::sleep(d) => Ok(()),
                    _ = token.cancelled() => Err(ProtocolError::msg("request budget: peer closed while paced")),
                },
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeClock(Mutex<Instant>);

    impl FakeClock {
        fn new() -> Arc<Self> {
            Arc::new(Self(Mutex::with_rank(
                Instant::now() + Duration::from_secs(7200),
                lock_rank::L7,
            )))
        }
        fn now_fn(self: &Arc<Self>) -> NowFn {
            let c = Arc::clone(self);
            Arc::new(move || *c.0.lock())
        }
        fn advance(&self, d: Duration) {
            *self.0.lock() += d;
        }
        fn rewind(&self, d: Duration) {
            *self.0.lock() -= d;
        }
    }

    /// `TestTokenBucket_ReserveRefillAndCap` (`handler_budget_test.go`).
    #[test]
    fn token_bucket_reserve_refill_and_cap() {
        let clock = FakeClock::new();
        let mut b = TokenBucket::new(10.0, 100.0, Some(clock.now_fn()));

        assert_eq!(
            b.reserve(100.0),
            Some(Duration::ZERO),
            "fresh bucket must cover its full burst at once"
        );
        assert_eq!(
            b.reserve(5.0),
            Some(Duration::from_millis(500)),
            "5 units short at 10/s must wait 500ms"
        );
        clock.advance(Duration::from_millis(500));
        assert_eq!(
            b.reserve(1.0),
            Some(Duration::from_millis(100)),
            "bucket must be exactly empty after repaid deficit"
        );
        clock.advance(Duration::from_secs(3600));
        assert_eq!(
            b.reserve(100.0),
            Some(Duration::ZERO),
            "refill must cap at burst and cover a full burst"
        );
    }

    /// `TestTokenBucket_RequestAboveBurstIsRefusedWithoutCharge`.
    #[test]
    fn token_bucket_request_above_burst_refused_without_charge() {
        let clock = FakeClock::new();
        let mut b = TokenBucket::new(1.0, 10.0, Some(clock.now_fn()));
        assert!(b.reserve(11.0).is_none());
        assert_eq!(b.reserve(10.0), Some(Duration::ZERO));
    }

    /// `TestTokenBucket_DeficitWithoutRateIsRefused`.
    #[test]
    fn token_bucket_deficit_without_rate_refused() {
        let clock = FakeClock::new();
        let mut b = TokenBucket::new(0.0, 10.0, Some(clock.now_fn()));
        assert_eq!(b.reserve(10.0), Some(Duration::ZERO));
        assert!(b.reserve(1.0).is_none());
    }

    /// A peer that connects again finds its budget as it left it, refilled for the time in between.
    #[test]
    fn peer_budgets_outlive_the_connection() {
        let clock = FakeClock::new();
        let budgets = PeerBudgets::new(clock.now_fn());
        let first = budgets.open("a", None, None);
        assert_eq!(
            first.reserve_lookups(REQUEST_LOOKUP_BURST),
            Some(Duration::ZERO)
        );
        // The wait for this one is given up with the connection. It stays charged.
        assert_eq!(first.reserve_lookups(8192.0), Some(Duration::from_secs(1)));
        drop(first);

        let again = budgets.open("a", None, None);
        assert_eq!(again.lookup_tokens(), -8192.0);
        clock.advance(Duration::from_secs(2));
        assert_eq!(again.reserve_lookups(8192.0), Some(Duration::ZERO));
        assert_eq!(again.lookup_tokens(), 0.0);
        let other = budgets.open("b", None, None);
        assert_eq!(other.lookup_tokens(), REQUEST_LOOKUP_BURST);
    }

    /// A wait ends with the connection that waits, not with an earlier one of the same peer.
    #[tokio::test(start_paused = true)]
    async fn peer_budgets_wait_for_the_connection_at_hand() {
        let budgets = PeerBudgets::new(tokio_now());
        let (gone, open) = (CancellationToken::new(), CancellationToken::new());
        let first = budgets.open("a", None, Some(gone.clone()));
        first.admit_lookups(REQUEST_LOOKUP_BURST).await.unwrap();
        gone.cancel();
        assert!(first.admit_lookups(1.0).await.is_err());
        let again = budgets.open("a", None, Some(open.clone()));
        again.admit_lookups(1.0).await.expect("paced, not refused");
        open.cancel();
        assert!(again.admit_lookups(8192.0).await.is_err());
    }

    #[test]
    fn peer_budgets_forget_who_connected_longest_ago() {
        let budgets = PeerBudgets::new(FakeClock::new().now_fn());
        let spend = |id: &str| budgets.open(id, None, None).reserve_lookups(1.0);
        let left = |id: &str| budgets.open(id, None, None).lookup_tokens();
        for i in 0..PEER_BUDGET_CACHE_CAP {
            spend(&i.to_string());
        }
        assert_eq!(
            left("0"),
            REQUEST_LOOKUP_BURST - 1.0,
            "at the limit, all are known"
        );
        spend("one more");
        // "0" connected again since, so "1" is the one to go.
        assert_eq!(left("0"), REQUEST_LOOKUP_BURST - 1.0);
        assert_eq!(left("2"), REQUEST_LOOKUP_BURST - 1.0);
        assert_eq!(left("1"), REQUEST_LOOKUP_BURST);
    }

    #[test]
    fn peer_budgets_remember_the_last_address() {
        let budgets = PeerBudgets::new(FakeClock::new().now_fn());
        let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
        assert_eq!(budgets.last_ip("a"), None);
        for (connected_from, last) in [
            (None, None),
            (ip("10.0.0.1"), ip("10.0.0.1")),
            (None, ip("10.0.0.1")),
            (ip("2001:db8::1"), ip("2001:db8::1")),
        ] {
            budgets.open("a", connected_from, None);
            assert_eq!(budgets.last_ip("a"), last);
        }
    }

    /// `TestTokenBucket_BackwardClockDoesNotRefill`.
    #[test]
    fn token_bucket_backward_clock_does_not_refill() {
        let clock = FakeClock::new();
        let mut b = TokenBucket::new(10.0, 100.0, Some(clock.now_fn()));
        assert_eq!(b.reserve(100.0), Some(Duration::ZERO));
        clock.rewind(Duration::from_secs(3600));
        assert_eq!(b.reserve(1.0), Some(Duration::from_millis(100)));
        clock.advance(Duration::from_secs(3600));
        assert_eq!(b.reserve(1.0), Some(Duration::from_millis(200)));
    }
}
