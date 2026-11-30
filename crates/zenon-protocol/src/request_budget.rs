//! Per-connection request budgets (`protocol/request_budget.go`).
//!
//! `GetBlocksMsg`, `GetBlockHashesMsg` and `GetBlockHashesFromNumberMsg` are
//! each bounded per message, but nothing bounded how much work one peer could
//! have the receiver do over time. Every connection carries two token buckets,
//! shared by the three request codes. A charge the buckets cannot cover right
//! away is served after the peer's handler has waited for the refill, so the
//! work one peer causes is bounded by the refill rate; a charge that could
//! never be covered (more than a bucket holds) is refused and disconnects the
//! peer.

use std::fmt;
use std::sync::Arc;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use zenon_common::logs::targets;

use crate::clock::{tokio_now, NowFn};
use crate::error::{Error, GoError};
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

/// A protocol violation reported when disconnecting a peer (Go `errResp`):
/// displays as `"<code text> - <detail>"`.
#[derive(Debug, Clone)]
pub struct ProtocolError {
    pub code: ErrCode,
    pub detail: String,
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} - {}", self.code, self.detail)
    }
}

impl GoError for ProtocolError {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Go `errResp(code, format, v...)`.
pub fn err_resp(code: ErrCode, detail: impl Into<String>) -> Error {
    Error::new(ProtocolError {
        code,
        detail: detail.into(),
    })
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

/// Waits for a pacing delay, or fails when the peer goes away.
pub type WaitFn = Arc<dyn Fn(Duration) -> BoxFuture<'static, Result<(), Error>> + Send + Sync>;

/// One peer's budget for the three request codes (`requestBudget`).
///
/// The bucket locks are leaf locks held only for `reserve`; the wait runs
/// with no lock held.
pub struct RequestBudget {
    id: String,
    lookups: Mutex<TokenBucket>,
    reply_bytes: Mutex<TokenBucket>,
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
            lookups: Mutex::new(TokenBucket::new(lookup_rate, lookup_burst, now.clone())),
            reply_bytes: Mutex::new(TokenBucket::new(byte_rate, byte_burst, now)),
            wait,
        }
    }

    /// `newDefaultRequestBudget`: default rates; a wait ends early, with an
    /// error, when `closed` fires.
    pub fn new_default(id: impl Into<String>, closed: Option<CancellationToken>) -> Self {
        Self::new(
            id,
            REQUEST_LOOKUP_RATE,
            REQUEST_LOOKUP_BURST,
            REQUEST_REPLY_BYTE_RATE,
            REQUEST_REPLY_BYTE_BURST,
            None,
            sleep_unless_closed(closed),
        )
    }

    async fn admit(&self, which: Which, n: f64) -> Result<(), Error> {
        let (what, reserved, burst) = {
            let mut bucket = match which {
                Which::Lookups => self.lookups.lock(),
                Which::ReplyBytes => self.reply_bytes.lock(),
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
        tracing::debug!(target: targets::PROTOCOL, peer_id = %self.id, budget = what, wait = ?d, "pacing peer request");
        (self.wait)(d).await
    }

    /// Charges `n` lookup units, waiting for the refill when short.
    pub async fn admit_lookups(&self, n: f64) -> Result<(), Error> {
        self.admit(Which::Lookups, n).await
    }

    /// Charges the remainder of [`REQUEST_MISS_COST`] after the unit the lookup
    /// itself cost.
    pub async fn charge_miss(&self) -> Result<(), Error> {
        self.admit_lookups(REQUEST_MISS_COST - 1.0).await
    }

    /// Charges `n` reply bytes under the same rules.
    pub async fn admit_reply_bytes(&self, n: usize) -> Result<(), Error> {
        self.admit(Which::ReplyBytes, n as f64).await
    }

    /// Lookup bucket balance (tests).
    pub fn lookup_tokens(&self) -> f64 {
        self.lookups.lock().tokens()
    }

    /// Reply-byte bucket balance (tests).
    pub fn reply_byte_tokens(&self) -> f64 {
        self.reply_bytes.lock().tokens()
    }

    /// Lookup refill rate (tests).
    #[cfg(test)]
    pub(crate) fn lookup_rate(&self) -> f64 {
        self.lookups.lock().rate()
    }

    /// Lookup burst capacity (tests).
    #[cfg(test)]
    pub(crate) fn lookup_burst(&self) -> f64 {
        self.lookups.lock().burst()
    }

    /// Reply-byte refill rate (tests).
    #[cfg(test)]
    pub(crate) fn reply_byte_rate(&self) -> f64 {
        self.reply_bytes.lock().rate()
    }

    /// Reply-byte burst capacity (tests).
    #[cfg(test)]
    pub(crate) fn reply_byte_burst(&self) -> f64 {
        self.reply_bytes.lock().burst()
    }

    /// Directly reserves `n` lookup units without sleeping (tests).
    #[cfg(test)]
    pub(crate) fn reserve_lookups(&self, n: f64) -> Option<Duration> {
        self.lookups.lock().reserve(n)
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
                    _ = token.cancelled() => Err(Error::msg("request budget: peer closed while paced")),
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
            Arc::new(Self(Mutex::new(Instant::now() + Duration::from_secs(7200))))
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
