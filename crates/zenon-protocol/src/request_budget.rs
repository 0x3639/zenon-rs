//! Per-peer request budgets (go-zenon-v1 `internal/protocol/budget.go`).
//!
//! `GetBlocksMsg`, `GetBlockHashesMsg` and `GetBlockHashesFromNumberMsg` are
//! each bounded per message, but nothing bounded how much work one peer could
//! have the receiver do over time. Every peer has two token buckets, shared by
//! the three request codes and kept from one connection to the next
//! ([`PeerBudgets`]):
//! - Lookup bucket: `8,192 lookups/s`, `32,768` burst, **`8x` DB-miss penalty**.
//! - Reply-byte bucket: `16 MiB/s`, `64 MiB` burst.
//!
//! A request that asks for more than is there waits for the refill, for up to
//! [`MAX_PACE_WAIT`]. What cannot be known before the work may run a bucket into
//! debt, as deep as its burst. Only a peer that would go deeper exceeds its budget.

use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;

use tokio::time::{Duration, Instant};
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::lru::LruMap;
use zenon_common::sync::{lock_rank, Mutex, MutexGuard};
use zenon_common::zdebug;

use crate::clock::{tokio_now, NowFn};
use crate::error::ProtocolError;
use crate::protocol::ErrCode;

/// Sustained lookup units one peer may spend per second (`LookupRatePerSec`).
pub const REQUEST_LOOKUP_RATE: u64 = 8_192;
/// Lookup units a peer holds when idle; also caps one request (`LookupBurst`).
pub const REQUEST_LOOKUP_BURST: u64 = 32_768;
/// How far below zero the lookup units may go (`LookupMaxDebt`).
pub const REQUEST_LOOKUP_MAX_DEBT: u64 = REQUEST_LOOKUP_BURST;
/// Cost of a `GetBlocksMsg` lookup for an unknown hash, including the unit
/// every lookup costs (`LookupMissPenalty`).
pub const REQUEST_MISS_COST: u64 = 8;
/// Sustained reply bytes one peer may be sent per second (`ReplyBytesRatePerSec`).
pub const REQUEST_REPLY_BYTE_RATE: u64 = 16 * 1024 * 1024;
/// Reply bytes a peer holds when idle (`ReplyBytesBurst`).
pub const REQUEST_REPLY_BYTE_BURST: u64 = 64 * 1024 * 1024;
/// How far below zero the reply bytes may go (`ReplyBytesMaxDebt`).
pub const REQUEST_REPLY_BYTE_MAX_DEBT: u64 = REQUEST_REPLY_BYTE_BURST;
/// The longest a request waits for the refill (`DefaultMaxPaceWait`).
pub const MAX_PACE_WAIT: Duration = Duration::from_secs(4);

/// Peers whose budgets are remembered (`PeerBudgetCacheCap`).
pub const PEER_BUDGET_CACHE_CAP: usize = 2048;

const NANOS_PER_SEC: u128 = 1_000_000_000;

/// Go `errResp(code, format, v...)`.
#[inline]
pub fn err_resp(code: ErrCode, detail: impl Into<String>) -> ProtocolError {
    ProtocolError::wire(code, detail)
}

/// A token bucket whose balance may go `max_debt` below zero, never lower (`tokenBucket`).
#[derive(Clone, Debug)]
pub struct TokenBucket {
    rate: u64,
    burst: i64,
    max_debt: i64,
    /// In `-max_debt..=burst`.
    tokens: i64,
    /// What was refilled beyond the last whole token, in billionths of one (`remNano`).
    refilled_nanos: u128,
}

impl TokenBucket {
    /// A full bucket (`newTokenBucket`).
    pub fn new(rate: u64, burst: u64, max_debt: u64) -> Self {
        let burst = i64::try_from(burst).unwrap_or(i64::MAX);
        Self {
            rate,
            burst,
            max_debt: i64::try_from(max_debt).unwrap_or(i64::MAX),
            tokens: burst,
            refilled_nanos: 0,
        }
    }

    /// Credits what `elapsed` refills, up to the burst.
    pub fn refill(&mut self, elapsed: Duration) {
        let refilled = elapsed.as_nanos().saturating_mul(u128::from(self.rate));
        let nanos = self.refilled_nanos.saturating_add(refilled);
        let tokens = i128::from(self.tokens) + (nanos / NANOS_PER_SEC) as i128;
        if tokens >= i128::from(self.burst) {
            self.tokens = self.burst;
            self.refilled_nanos = 0;
        } else {
            self.tokens = tokens as i64;
            self.refilled_nanos = nanos % NANOS_PER_SEC;
        }
    }

    /// Deducts `cost`. `false` means it went past the largest debt, where the balance stops.
    pub fn charge(&mut self, cost: u64) -> bool {
        let floor = -i128::from(self.max_debt);
        let after = i128::from(self.tokens) - i128::from(cost);
        self.tokens = after.max(floor) as i64;
        after >= floor
    }

    /// How long the refill takes to cover `cost`, or `None` if it never does (`waitNeeded`).
    pub fn wait_needed(&self, cost: u64) -> Option<Duration> {
        let cost = i64::try_from(cost).ok().filter(|&c| c <= self.burst)?;
        if self.tokens >= cost {
            return Some(Duration::ZERO);
        }
        if self.rate == 0 {
            return None;
        }
        let missing = i128::from(cost) - i128::from(self.tokens);
        let nanos = (missing as u128 * NANOS_PER_SEC).div_ceil(u128::from(self.rate));
        Some(Duration::from_nanos(
            u64::try_from(nanos).unwrap_or(u64::MAX),
        ))
    }

    /// Whether `cost` fits the largest debt.
    fn covers_in_debt(&self, cost: u64) -> bool {
        i128::from(self.tokens) - i128::from(cost) >= -i128::from(self.max_debt)
    }

    /// The balance as of the last refill.
    pub fn tokens(&self) -> i64 {
        self.tokens
    }
}

/// Boxed future alias (zero `futures` crate dependency).
pub type WaitFuture = Pin<Box<dyn Future<Output = Result<(), ProtocolError>> + Send + 'static>>;

/// Waits for a pacing delay, or fails when the peer goes away.
pub type WaitFn = Arc<dyn Fn(Duration) -> WaitFuture + Send + Sync>;

/// The limits of a [`RequestBudget`] (`BudgetConfig`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BudgetConfig {
    pub lookup_rate: u64,
    pub lookup_burst: u64,
    pub lookup_max_debt: u64,
    pub reply_byte_rate: u64,
    pub reply_byte_burst: u64,
    pub reply_byte_max_debt: u64,
    pub max_pace_wait: Duration,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            lookup_rate: REQUEST_LOOKUP_RATE,
            lookup_burst: REQUEST_LOOKUP_BURST,
            lookup_max_debt: REQUEST_LOOKUP_MAX_DEBT,
            reply_byte_rate: REQUEST_REPLY_BYTE_RATE,
            reply_byte_burst: REQUEST_REPLY_BYTE_BURST,
            reply_byte_max_debt: REQUEST_REPLY_BYTE_MAX_DEBT,
            max_pace_wait: MAX_PACE_WAIT,
        }
    }
}

/// What a peer has left.
struct Buckets {
    /// When both were refilled last.
    last: Instant,
    lookups: TokenBucket,
    reply_bytes: TokenBucket,
}

impl Buckets {
    /// Behind a leaf `L6` lock, held only to refill and charge.
    fn new(config: &BudgetConfig, now: Instant) -> Arc<Mutex<Self>> {
        let buckets = Self {
            last: now,
            lookups: TokenBucket::new(
                config.lookup_rate,
                config.lookup_burst,
                config.lookup_max_debt,
            ),
            reply_bytes: TokenBucket::new(
                config.reply_byte_rate,
                config.reply_byte_burst,
                config.reply_byte_max_debt,
            ),
        };
        Arc::new(Mutex::with_rank(buckets, lock_rank::L6))
    }

    /// A clock that moved backwards credits nothing and is not recorded.
    fn refill(&mut self, now: Instant) {
        if now > self.last {
            let elapsed = now - self.last;
            self.lookups.refill(elapsed);
            self.reply_bytes.refill(elapsed);
            self.last = now;
        }
    }

    /// Charges both. Fails if one of them went past its largest debt.
    fn charge(&mut self, lookups: u64, reply_bytes: u64) -> Result<(), ProtocolError> {
        let lookups_covered = self.lookups.charge(lookups);
        let reply_bytes_covered = self.reply_bytes.charge(reply_bytes);
        if lookups_covered && reply_bytes_covered {
            return Ok(());
        }
        Err(exceeded(lookups, reply_bytes))
    }
}

/// One peer's budget for the three request codes (`RequestBudget`), as one of its connections
/// uses it. The wait runs with no lock held, and one that is cut short charges nothing.
pub struct RequestBudget {
    id: String,
    buckets: Arc<Mutex<Buckets>>,
    max_pace_wait: Duration,
    now: NowFn,
    wait: WaitFn,
}

impl RequestBudget {
    /// `NewRequestBudget`; `now = None` uses the tokio clock.
    pub fn new(
        id: impl Into<String>,
        config: BudgetConfig,
        now: Option<NowFn>,
        wait: WaitFn,
    ) -> Self {
        let now = now.unwrap_or_else(tokio_now);
        Self {
            id: id.into(),
            buckets: Buckets::new(&config, now()),
            max_pace_wait: config.max_pace_wait,
            now,
            wait,
        }
    }

    /// The default limits; a wait ends early, with an error, when `closed` fires.
    pub fn new_default(id: impl Into<String>, closed: Option<CancellationToken>) -> Self {
        let wait = sleep_unless_closed(closed);
        Self::new(id, BudgetConfig::default(), None, wait)
    }

    fn refilled(&self) -> MutexGuard<'_, Buckets> {
        let mut buckets = self.buckets.lock();
        buckets.refill((self.now)());
        buckets
    }

    /// Charges without a wait, as far as the debt allows (`Charge`).
    pub(crate) fn charge(&self, lookups: u64, reply_bytes: u64) -> Result<(), ProtocolError> {
        self.refilled().charge(lookups, reply_bytes)
    }

    async fn pace(&self, wait: Duration) -> Result<(), ProtocolError> {
        zdebug!(
            target: targets::PROTOCOL,
            peer_id = %self.id,
            wait = ?wait,
            "pacing peer request"
        );
        (self.wait)(wait).await
    }

    /// Admits a request before any work is done for it (`AdmitOrPace`).
    ///
    /// Waits for the refill if the buckets are short. When that takes longer than the longest
    /// wait, it does not wait at all and lets the request into debt.
    pub async fn admit_or_pace(&self, lookups: u64, reply_bytes: u64) -> Result<(), ProtocolError> {
        if self.max_pace_wait.is_zero() {
            return self.charge(lookups, reply_bytes);
        }
        let wait = {
            let mut buckets = self.refilled();
            let (Some(for_lookups), Some(for_reply_bytes)) = (
                buckets.lookups.wait_needed(lookups),
                buckets.reply_bytes.wait_needed(reply_bytes),
            ) else {
                // More than the buckets ever hold.
                let _ = buckets.charge(lookups, reply_bytes);
                return Err(exceeded(lookups, reply_bytes));
            };
            let wait = for_lookups.max(for_reply_bytes);
            if wait.is_zero() || wait > self.max_pace_wait {
                return buckets.charge(lookups, reply_bytes);
            }
            wait
        };
        self.pace(wait).await?;
        self.charge(lookups, reply_bytes)
    }

    /// Charges what the work turned out to cost beyond what was admitted (`SettlePostWork`).
    ///
    /// Lookups that missed are charged at once, so that the next request waits for them. So are
    /// reply bytes on their own, unless they do not fit the largest debt; then they wait.
    pub async fn settle_post_work(
        &self,
        extra_lookups: u64,
        reply_bytes: u64,
    ) -> Result<(), ProtocolError> {
        if extra_lookups == 0 && reply_bytes == 0 {
            return Ok(());
        }
        let wait = {
            let mut buckets = self.refilled();
            if extra_lookups > 0 || buckets.reply_bytes.covers_in_debt(reply_bytes) {
                return buckets.charge(extra_lookups, reply_bytes);
            }
            match buckets.reply_bytes.wait_needed(reply_bytes) {
                Some(wait) if wait <= self.max_pace_wait => wait,
                _ => return buckets.charge(0, reply_bytes),
            }
        };
        self.pace(wait).await?;
        self.charge(0, reply_bytes)
    }

    /// Lookup balance as of the last charge (tests).
    pub fn lookup_tokens(&self) -> i64 {
        self.buckets.lock().lookups.tokens()
    }

    /// Reply-byte balance as of the last charge (tests).
    pub fn reply_byte_tokens(&self) -> i64 {
        self.buckets.lock().reply_bytes.tokens()
    }

    /// The limits it was made with (tests).
    #[cfg(test)]
    pub(crate) fn config(&self) -> BudgetConfig {
        let buckets = self.buckets.lock();
        BudgetConfig {
            lookup_rate: buckets.lookups.rate,
            lookup_burst: buckets.lookups.burst as u64,
            lookup_max_debt: buckets.lookups.max_debt as u64,
            reply_byte_rate: buckets.reply_bytes.rate,
            reply_byte_burst: buckets.reply_bytes.burst as u64,
            reply_byte_max_debt: buckets.reply_bytes.max_debt as u64,
            max_pace_wait: self.max_pace_wait,
        }
    }
}

fn exceeded(lookups: u64, reply_bytes: u64) -> ProtocolError {
    err_resp(
        ErrCode::RequestBudgetExceeded,
        format!("{lookups} lookups and {reply_bytes} reply bytes requested"),
    )
}

struct KnownPeer {
    buckets: Arc<Mutex<Buckets>>,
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
            let buckets = Buckets::new(&BudgetConfig::default(), (self.now)());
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
            max_pace_wait: MAX_PACE_WAIT,
            now: Arc::clone(&self.now),
            wait: sleep_unless_closed(closed),
        }
    }

    /// The address `id` connected from last (`peerRemoteAddr`).
    pub fn last_ip(&self, id: &str) -> Option<IpAddr> {
        self.peers.lock().peek(id).and_then(|known| known.ip)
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
    use crate::clock::SteppedClock;

    const BURST: i64 = REQUEST_LOOKUP_BURST as i64;
    const BYTE_BURST: i64 = REQUEST_REPLY_BYTE_BURST as i64;

    /// A budget whose waits take no time but move its clock.
    struct Paced {
        budget: RequestBudget,
        clock: Arc<SteppedClock>,
        waits: Arc<Mutex<Vec<Duration>>>,
    }

    impl Paced {
        fn new(config: BudgetConfig) -> Self {
            let clock = SteppedClock::new();
            let waits = Arc::new(Mutex::with_rank(Vec::new(), lock_rank::L6));
            let wait: WaitFn = {
                let (clock, waits) = (Arc::clone(&clock), Arc::clone(&waits));
                Arc::new(move |d| {
                    waits.lock().push(d);
                    clock.advance(d);
                    Box::pin(async { Ok(()) })
                })
            };
            let budget = RequestBudget::new("peer", config, Some(clock.now_fn()), wait);
            Self {
                budget,
                clock,
                waits,
            }
        }

        /// Puts the balances to these values.
        fn left(config: BudgetConfig, lookups: i64, reply_bytes: i64) -> Self {
            let paced = Self::new(config);
            let lookups = config.lookup_burst as i64 - lookups;
            let reply_bytes = config.reply_byte_burst as i64 - reply_bytes;
            paced
                .budget
                .charge(lookups as u64, reply_bytes as u64)
                .expect("a balance a peer can have");
            paced
        }

        fn balances(&self) -> (i64, i64) {
            (self.budget.lookup_tokens(), self.budget.reply_byte_tokens())
        }
    }

    fn assert_exceeded(result: Result<(), ProtocolError>, what: &str) {
        let err = result.expect_err(what);
        assert!(err.is_request_budget_exceeded(), "{what}: {err}");
    }

    #[test]
    fn token_bucket_refills_exactly_and_stops_at_the_burst() {
        let mut b = TokenBucket::new(3, 100, 50);
        assert!(b.charge(150));
        // A third of a second is one token, less what is lost below a nanosecond.
        for _ in 0..3 {
            b.refill(Duration::from_nanos(333_333_333));
        }
        assert_eq!(b.tokens(), -48);
        b.refill(Duration::from_nanos(1));
        assert_eq!(b.tokens(), -47);
        b.refill(Duration::from_secs(49));
        assert_eq!(b.tokens(), 100);
        // Nothing is saved up beyond the burst.
        b.refill(Duration::from_millis(333));
        assert!(b.charge(1));
        b.refill(Duration::from_millis(1));
        assert_eq!(b.tokens(), 99);
        b.refill(Duration::MAX);
        assert_eq!(b.tokens(), 100);
    }

    #[test]
    fn token_bucket_debt_ends_at_the_floor() {
        let mut b = TokenBucket::new(1, 10, 5);
        assert!(b.charge(0));
        assert!(b.charge(15));
        assert_eq!(b.tokens(), -5);
        assert!(b.charge(0));
        assert!(!b.charge(1));
        assert_eq!(b.tokens(), -5);
        b.refill(Duration::from_secs(8));
        assert!(!b.charge(u64::MAX));
        assert_eq!(b.tokens(), -5);
    }

    #[test]
    fn token_bucket_wait_covers_the_cost() {
        let wait = |rate, left: i64, cost| {
            let mut b = TokenBucket::new(rate, 10, 10);
            assert!(b.charge((10 - left) as u64));
            b.wait_needed(cost)
        };
        assert_eq!(wait(3, 10, 10), Some(Duration::ZERO));
        assert_eq!(wait(3, 10, 11), None, "more than it ever holds");
        assert_eq!(wait(3, 10, u64::MAX), None);
        assert_eq!(wait(3, 4, 5), Some(Duration::from_nanos(333_333_334)));
        assert_eq!(wait(3, -3, 0), Some(Duration::from_secs(1)));
        assert_eq!(wait(0, 5, 5), Some(Duration::ZERO));
        assert_eq!(wait(0, 5, 6), None, "it is never refilled");
    }

    /// `TestTokenBucket_BackwardClockDoesNotRefill`.
    #[test]
    fn a_clock_that_runs_backwards_refills_nothing() {
        let start = Instant::now() + Duration::from_secs(7200);
        let buckets = Buckets::new(&BudgetConfig::default(), start);
        let mut buckets = buckets.lock();
        buckets.charge(REQUEST_LOOKUP_BURST, 0).unwrap();
        for at in [start - Duration::from_secs(3600), start] {
            buckets.refill(at);
            assert_eq!(buckets.lookups.tokens(), 0);
        }
        buckets.refill(start + Duration::from_secs(1));
        assert_eq!(buckets.lookups.tokens(), REQUEST_LOOKUP_RATE as i64);
    }

    #[tokio::test]
    async fn admit_or_pace_waits_borrows_or_refuses() {
        let default = BudgetConfig::default();
        let one_second = BudgetConfig {
            max_pace_wait: Duration::from_secs(1),
            ..default
        };
        let no_pacing = BudgetConfig {
            max_pace_wait: Duration::ZERO,
            ..default
        };
        // The refill takes 4 s for either burst.
        let four = Duration::from_secs(4);
        let unit = Duration::from_nanos(122_071); // 1 / 8,192 s, rounded up
        let none = Duration::ZERO;
        type Case = (
            &'static str,
            BudgetConfig,
            (i64, i64),
            (u64, u64),
            Duration,
            Option<(i64, i64)>,
        );
        // What is left, what is asked for, the wait, and what is left then. `None` is a refusal.
        #[rustfmt::skip]
        let cases: [Case; 15] = [
            ("covered", default, (BURST, BYTE_BURST), (513, 7), none, Some((BURST - 513, BYTE_BURST - 7))),
            ("all of it", default, (513, BYTE_BURST), (513, 0), none, Some((0, BYTE_BURST))),
            ("one short", default, (512, BYTE_BURST), (513, 0), unit, Some((0, BYTE_BURST))),
            ("in debt", default, (-8_192, 0), (0, 0), four / 4, Some((0, BYTE_BURST / 4))),
            ("bytes decide", default, (BURST, -BYTE_BURST / 2), (1, 0), four / 2, Some((BURST - 1, 0))),
            ("the longest wait", default, (0, BYTE_BURST), (REQUEST_LOOKUP_BURST, 0), four, Some((0, BYTE_BURST))),
            ("beyond the longest wait", default, (-1, BYTE_BURST), (REQUEST_LOOKUP_BURST, 0), none, None),
            ("beyond it, bytes", default, (BURST, -1), (1, REQUEST_REPLY_BYTE_BURST), none, None),
            ("more than the bucket holds", default, (BURST, BYTE_BURST), (REQUEST_LOOKUP_BURST + 1, 0), none, None),
            ("more bytes than it holds", default, (BURST, BYTE_BURST), (1, REQUEST_REPLY_BYTE_BURST + 1), none, None),
            // It does not wait, but the debt has room for it.
            ("too long, into debt", one_second, (0, BYTE_BURST), (8_193, 0), none, Some((-8_193, BYTE_BURST))),
            ("too long, to the floor", one_second, (-1, BYTE_BURST), (REQUEST_LOOKUP_BURST - 1, 0), none, Some((-BURST, BYTE_BURST))),
            // Then the debt alone decides, also on more than the bucket holds.
            ("no pacing", no_pacing, (BURST, BYTE_BURST), (REQUEST_LOOKUP_BURST + 1, 0), none, Some((-1, BYTE_BURST))),
            ("no pacing, to the floor", no_pacing, (BURST, BYTE_BURST), (1, 2 * REQUEST_REPLY_BYTE_BURST), none, Some((BURST - 1, -BYTE_BURST))),
            ("no pacing, past the floor", no_pacing, (BURST, BYTE_BURST), (2 * REQUEST_LOOKUP_BURST + 1, 0), none, None),
        ];
        for (name, config, (lookups, reply_bytes), (n, bytes), wait, after) in cases {
            let paced = Paced::left(config, lookups, reply_bytes);
            let admitted = paced.budget.admit_or_pace(n, bytes).await;
            let waits = paced.waits.lock().clone();
            assert_eq!(waits.iter().sum::<Duration>(), wait, "{name}");
            assert_eq!(waits.len(), usize::from(wait > none), "{name}");
            match after {
                Some(after) => {
                    admitted.unwrap_or_else(|err| panic!("{name}: {err}"));
                    assert_eq!(paced.balances(), after, "{name}");
                }
                None => {
                    assert_exceeded(admitted, name);
                    // The refused request is charged too, down to the floor.
                    let after = (lookups - n as i64, reply_bytes - bytes as i64);
                    let after = (after.0.max(-BURST), after.1.max(-BYTE_BURST));
                    assert_eq!(paced.balances(), after, "{name}");
                }
            }
        }
    }

    #[tokio::test]
    async fn settle_post_work_borrows_waits_or_refuses() {
        let default = BudgetConfig::default();
        // With the default debt, the bytes that do not fit it take longer than the longest wait.
        let little_debt = BudgetConfig {
            reply_byte_max_debt: 1024,
            ..default
        };
        let no_pacing = BudgetConfig {
            max_pace_wait: Duration::ZERO,
            ..default
        };
        let second = REQUEST_REPLY_BYTE_RATE as i64;
        let none = Duration::ZERO;
        type Case = (
            &'static str,
            BudgetConfig,
            (i64, i64),
            (u64, u64),
            Duration,
            Option<(i64, i64)>,
        );
        #[rustfmt::skip]
        let cases: [Case; 14] = [
            ("nothing", default, (-5, -5), (0, 0), none, Some((-5, -5))),
            ("misses", default, (0, 0), (7 * 256, 0), none, Some((-7 * 256, 0))),
            ("misses and bytes", default, (0, 0), (7, 5), none, Some((-7, -5))),
            ("misses past the floor", default, (1 - BURST, 0), (2, 5), none, None),
            ("misses, bytes past the floor", default, (0, 1 - BYTE_BURST), (7, 2), none, None),
            ("bytes", default, (0, 5), (0, 5), none, Some((0, 0))),
            ("bytes to the floor", default, (0, 1 - BYTE_BURST), (0, 1), none, Some((0, -BYTE_BURST))),
            ("bytes past the floor", default, (0, -BYTE_BURST), (0, 1), none, None),
            ("both bursts at once", default, (0, BYTE_BURST), (0, 2 * REQUEST_REPLY_BYTE_BURST), none, Some((0, -BYTE_BURST))),
            ("more than that", default, (0, BYTE_BURST), (0, 2 * REQUEST_REPLY_BYTE_BURST + 1), none, None),
            ("no pacing", no_pacing, (0, 0), (0, REQUEST_REPLY_BYTE_BURST), none, Some((0, -BYTE_BURST))),
            ("no pacing, past the floor", no_pacing, (0, 0), (0, REQUEST_REPLY_BYTE_BURST + 1), none, None),
            ("bytes wait", little_debt, (0, 0), (0, 1024 + second as u64), Duration::from_nanos(1_000_061_036), Some((8_192, 0))),
            ("bytes to the small floor", little_debt, (0, 0), (0, 1024), none, Some((0, -1024))),
        ];
        for (name, config, (lookups, reply_bytes), (n, bytes), wait, after) in cases {
            let paced = Paced::left(config, lookups, reply_bytes);
            let settled = paced.budget.settle_post_work(n, bytes).await;
            let waits = paced.waits.lock().clone();
            assert_eq!(waits.iter().sum::<Duration>(), wait, "{name}");
            match after {
                Some(after) => {
                    settled.unwrap_or_else(|err| panic!("{name}: {err}"));
                    assert_eq!(paced.balances(), after, "{name}");
                }
                None => assert_exceeded(settled, name),
            }
        }
    }

    /// What the buckets refill during the wait does not count for a request that is given up.
    #[tokio::test]
    async fn a_wait_cut_short_charges_nothing() {
        let config = BudgetConfig {
            reply_byte_max_debt: 1024,
            ..BudgetConfig::default()
        };
        let clock = SteppedClock::new();
        let wait: WaitFn =
            Arc::new(|_| Box::pin(async { Err(ProtocolError::msg("peer closed while paced")) }));
        let budget = RequestBudget::new("peer", config, Some(clock.now_fn()), wait);
        budget
            .charge(REQUEST_LOOKUP_BURST, REQUEST_REPLY_BYTE_BURST)
            .unwrap();
        for _ in 0..1_000 {
            let err = budget.admit_or_pace(513, 0).await.expect_err("cut short");
            assert!(!err.is_request_budget_exceeded());
            let err = budget.settle_post_work(0, 4096).await.expect_err("too");
            assert!(!err.is_request_budget_exceeded());
        }
        assert_eq!((budget.lookup_tokens(), budget.reply_byte_tokens()), (0, 0));
    }

    /// Replays charges made to go-zenon-v1's `RequestBudget`. The generator is next to the file.
    #[tokio::test]
    async fn charges_match_go_zenon_v1() {
        let mut paced = None;
        let mut steps = 0;
        for line in include_str!("../tests/vectors/request_budget.txt").lines() {
            let mut words = line.split(' ');
            let op = words.next().unwrap();
            let outcome = words.clone().find(|word| word.starts_with(['o', 'e']));
            let n: Vec<i64> = words.filter_map(|word| word.parse().ok()).collect();
            let u = |i: usize| n[i] as u64;
            if op == "config" {
                paced = Some(Paced::new(BudgetConfig {
                    lookup_rate: u(0),
                    lookup_burst: u(1),
                    lookup_max_debt: u(2),
                    reply_byte_rate: u(3),
                    reply_byte_burst: u(4),
                    reply_byte_max_debt: u(5),
                    max_pace_wait: Duration::from_nanos(u(6)),
                }));
                continue;
            }
            let paced = paced.as_ref().expect("the limits come first");
            paced.clock.advance(Duration::from_nanos(u(0)));
            paced.waits.lock().clear();
            let result = match op {
                "admit" => paced.budget.admit_or_pace(u(1), u(2)).await,
                "settle" => paced.budget.settle_post_work(u(1), u(2)).await,
                "charge" => paced.budget.charge(u(1), u(2)),
                _ => panic!("{line}"),
            };
            match outcome.unwrap() {
                "ok" => result.unwrap_or_else(|err| panic!("{line}: {err}")),
                "exceeded" => assert_exceeded(result, line),
                _ => panic!("{line}"),
            }
            let waited: Duration = paced.waits.lock().iter().sum();
            assert_eq!(waited, Duration::from_nanos(u(3)), "{line}");
            assert_eq!(paced.balances(), (n[4], n[5]), "{line}");
            steps += 1;
        }
        assert_eq!(steps, 2_000);
    }

    /// Port of go-zenon-v1 `TestRequestBudgetBurstAnd8xMissPenalty`.
    #[test]
    fn full_miss_requests_run_into_the_floor() {
        let paced = Paced::new(BudgetConfig::default());
        let request = || paced.budget.charge(1 + 256 * REQUEST_MISS_COST, 1024);
        for _ in 0..31 {
            request().expect("within the largest debt");
        }
        assert_eq!(paced.budget.lookup_tokens(), BURST - 31 * 2049);
        assert_exceeded(request(), "past the floor");
        assert_eq!(paced.budget.lookup_tokens(), -BURST);
        paced.clock.advance(Duration::from_secs(4));
        paced.budget.charge(0, 0).unwrap();
        assert_eq!(paced.budget.lookup_tokens(), 0);

        let paced = Paced::new(BudgetConfig::default());
        for _ in 0..2 {
            paced.budget.charge(1, REQUEST_REPLY_BYTE_BURST).unwrap();
        }
        assert_exceeded(paced.budget.charge(1, 1), "one byte past the floor");
    }

    /// Port of go-zenon-v1 `TestPhase6_P6_07_RequestBudgetPacingBeforeStoreWork`.
    #[tokio::test(start_paused = true)]
    async fn a_request_the_refill_covers_is_paced() {
        let config = BudgetConfig {
            lookup_rate: 10_000,
            lookup_burst: 1_000,
            lookup_max_debt: 1_000,
            max_pace_wait: Duration::from_millis(500),
            ..BudgetConfig::default()
        };
        let budget = RequestBudget::new("peer", config, None, sleep_unless_closed(None));
        budget.admit_or_pace(1_000, 0).await.expect("the burst");
        let start = Instant::now();
        budget.admit_or_pace(200, 0).await.expect("paced");
        assert_eq!(start.elapsed(), Duration::from_millis(20));
        assert_exceeded(budget.admit_or_pace(5_000, 0).await, "above the burst");
    }

    /// A peer that connects again finds its budget as it left it, refilled for the time in between.
    #[test]
    fn peer_budgets_outlive_the_connection() {
        let clock = SteppedClock::new();
        let budgets = PeerBudgets::new(clock.now_fn());
        let first = budgets.open("a", None, None);
        first.charge(REQUEST_LOOKUP_BURST + 8_192, 5).unwrap();
        drop(first);

        let again = budgets.open("a", None, None);
        assert_eq!(again.lookup_tokens(), -8_192);
        assert_eq!(again.reply_byte_tokens(), BYTE_BURST - 5);
        clock.advance(Duration::from_secs(2));
        again.charge(8_192, 0).unwrap();
        assert_eq!(again.lookup_tokens(), 0);
        let other = budgets.open("b", None, None);
        assert_eq!(other.lookup_tokens(), BURST);
    }

    /// A wait ends with the connection that waits, not with an earlier one of the same peer.
    #[tokio::test(start_paused = true)]
    async fn peer_budgets_wait_for_the_connection_at_hand() {
        let budgets = PeerBudgets::new(tokio_now());
        let (gone, open) = (CancellationToken::new(), CancellationToken::new());
        let first = budgets.open("a", None, Some(gone.clone()));
        first.admit_or_pace(REQUEST_LOOKUP_BURST, 0).await.unwrap();
        gone.cancel();
        assert!(first.admit_or_pace(1, 0).await.is_err());
        let again = budgets.open("a", None, Some(open.clone()));
        again.admit_or_pace(1, 0).await.expect("paced, not refused");
        open.cancel();
        assert!(again.admit_or_pace(8_192, 0).await.is_err());
    }

    #[test]
    fn peer_budgets_forget_who_connected_longest_ago() {
        let budgets = PeerBudgets::new(SteppedClock::new().now_fn());
        let spend = |id: &str| budgets.open(id, None, None).charge(1, 0).unwrap();
        let left = |id: &str| budgets.open(id, None, None).lookup_tokens();
        for i in 0..PEER_BUDGET_CACHE_CAP {
            spend(&i.to_string());
        }
        assert_eq!(left("0"), BURST - 1, "at the limit, all are known");
        spend("one more");
        // "0" connected again since, so "1" is the one to go.
        assert_eq!(left("0"), BURST - 1);
        assert_eq!(left("2"), BURST - 1);
        assert_eq!(left("1"), BURST);
    }

    #[test]
    fn peer_budgets_remember_the_last_address() {
        let budgets = PeerBudgets::new(SteppedClock::new().now_fn());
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
}
