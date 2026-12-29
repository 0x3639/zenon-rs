//! Poison-proof `std::sync` concurrency wrappers with debug-build lock-rank enforcement.
//!
//! Replaces `parking_lot` with Rust 1.90's futex-backed `std::sync::{Mutex, RwLock, Condvar}`
//! while enforcing the strict `L0..=L7` lock-ordering hierarchy (`OWNERSHIP.tsv` / v2 §7.1)
//! in debug and test builds.

#![forbid(unsafe_code)]

#[cfg(debug_assertions)]
use std::cell::Cell;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::{
    Condvar as StdCondvar, Mutex as StdMutex, MutexGuard as StdMutexGuard, PoisonError,
    RwLock as StdRwLock, RwLockReadGuard as StdRwLockReadGuard,
    RwLockWriteGuard as StdRwLockWriteGuard, TryLockError,
};
use std::time::Duration;

/// Canonical v2 lock ranks (`L0` outermost -> `L7` innermost).
///
/// Any ranked lock acquisition while already holding a lock at rank `prev` MUST satisfy
/// `next > prev` in debug builds, catching rank inversions before they can deadlock.
pub mod lock_rank {
    pub const L0: u8 = 0;
    pub const L1: u8 = 1;
    pub const L2: u8 = 2;
    pub const L3: u8 = 3;
    pub const L4: u8 = 4;
    pub const L5: u8 = 5;
    pub const L6: u8 = 6;
    pub const L7: u8 = 7;
}

#[cfg(debug_assertions)]
const NUM_RANKS: usize = 8;

#[cfg(debug_assertions)]
thread_local! {
    /// Per-thread held-lock counts indexed by rank `L0..=L7`. Sound under arbitrary
    /// non-LIFO guard drops (unlike a single saved `prev` scalar).
    static HELD_LOCK_RANKS: Cell<[u16; NUM_RANKS]> = const { Cell::new([0; NUM_RANKS]) };
}

#[cfg(debug_assertions)]
#[inline]
fn highest_held_rank(held: &[u16; NUM_RANKS]) -> Option<u8> {
    let mut i = NUM_RANKS;
    while i > 0 {
        i -= 1;
        if held[i] > 0 {
            return Some(i as u8);
        }
    }
    None
}

/// Returns the calling thread's highest currently held lock rank in debug builds
/// (`None` if no ranked locks are held or in release builds).
#[inline]
pub fn current_lock_rank() -> Option<u8> {
    #[cfg(debug_assertions)]
    {
        HELD_LOCK_RANKS.with(|cell| {
            let held = cell.get();
            highest_held_rank(&held)
        })
    }
    #[cfg(not(debug_assertions))]
    {
        None
    }
}

#[cfg(debug_assertions)]
struct RankToken {
    rank: Option<u8>,
}

#[cfg(debug_assertions)]
impl RankToken {
    #[inline]
    fn enter(rank: Option<u8>) -> Self {
        let Some(next) = rank else {
            return Self { rank: None };
        };
        assert!(
            (next as usize) < NUM_RANKS,
            "invalid lock rank L{next} (expected L0..=L7)"
        );
        HELD_LOCK_RANKS.with(|cell| {
            let mut held = cell.get();
            if let Some(cur) = highest_held_rank(&held) {
                assert!(
                    next > cur,
                    "lock rank inversion detected: acquiring rank L{next} while holding rank L{cur} (requires strictly ascending order L0 -> L7)"
                );
            }
            held[next as usize] = held[next as usize]
                .checked_add(1)
                .expect("held lock rank counter overflow");
            cell.set(held);
        });
        Self { rank: Some(next) }
    }
}

#[cfg(debug_assertions)]
impl Drop for RankToken {
    #[inline]
    fn drop(&mut self) {
        if let Some(r) = self.rank {
            HELD_LOCK_RANKS.with(|cell| {
                let mut held = cell.get();
                debug_assert!(held[r as usize] > 0, "unbalanced RankToken drop for L{r}");
                held[r as usize] = held[r as usize].saturating_sub(1);
                cell.set(held);
            });
        }
    }
}

/// Poison-proof mutual exclusion lock backed by `std::sync::Mutex`.
pub struct Mutex<T: ?Sized> {
    #[cfg(debug_assertions)]
    rank: Option<u8>,
    inner: StdMutex<T>,
}

impl<T> Mutex<T> {
    /// Creates an unranked `Mutex`.
    #[inline]
    pub const fn new(value: T) -> Self {
        Self {
            #[cfg(debug_assertions)]
            rank: None,
            inner: StdMutex::new(value),
        }
    }

    /// Creates a `Mutex` participating in debug-build `L0..=L7` rank-order checking.
    #[inline]
    pub const fn with_rank(value: T, rank: u8) -> Self {
        let _ = rank;
        Self {
            #[cfg(debug_assertions)]
            rank: Some(rank),
            inner: StdMutex::new(value),
        }
    }

    /// Consumes the mutex and returns the inner value, recovering from poison.
    #[inline]
    pub fn into_inner(self) -> T {
        self.inner
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T: ?Sized> Mutex<T> {
    /// Acquires the lock, recovering transparently if a previous holder panicked.
    #[inline]
    pub fn lock(&self) -> MutexGuard<'_, T> {
        #[cfg(debug_assertions)]
        let rank_token = RankToken::enter(self.rank);
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        MutexGuard {
            inner: Some(guard),
            #[cfg(debug_assertions)]
            _rank: rank_token,
        }
    }

    /// Attempts to acquire the lock without blocking.
    #[inline]
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        match self.inner.try_lock() {
            Ok(guard) => {
                #[cfg(debug_assertions)]
                let rank_token = RankToken::enter(self.rank);
                Some(MutexGuard {
                    inner: Some(guard),
                    #[cfg(debug_assertions)]
                    _rank: rank_token,
                })
            }
            Err(TryLockError::Poisoned(p)) => {
                #[cfg(debug_assertions)]
                let rank_token = RankToken::enter(self.rank);
                Some(MutexGuard {
                    inner: Some(p.into_inner()),
                    #[cfg(debug_assertions)]
                    _rank: rank_token,
                })
            }
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// Returns a mutable reference to the underlying data without locking.
    #[inline]
    pub fn get_mut(&mut self) -> &mut T {
        self.inner.get_mut().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T: Default> Default for Mutex<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for Mutex<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Bypass rank checking so Debug formatting a lower-ranked lock while holding a
        // higher-ranked lock never panics in debug builds.
        match self.inner.try_lock() {
            Ok(guard) => f.debug_struct("Mutex").field("data", &&*guard).finish(),
            Err(TryLockError::Poisoned(p)) => f
                .debug_struct("Mutex")
                .field("data", &&*p.into_inner())
                .finish(),
            Err(TryLockError::WouldBlock) => {
                f.debug_struct("Mutex").field("data", &"<locked>").finish()
            }
        }
    }
}

/// RAII guard for [`Mutex`].
pub struct MutexGuard<'a, T: ?Sized + 'a> {
    inner: Option<StdMutexGuard<'a, T>>,
    #[cfg(debug_assertions)]
    _rank: RankToken,
}

impl<T: ?Sized> Deref for MutexGuard<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        self.inner.as_ref().expect("MutexGuard active")
    }
}

impl<T: ?Sized> DerefMut for MutexGuard<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        self.inner.as_mut().expect("MutexGuard active")
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for MutexGuard<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

/// Poison-proof condition variable backed by `std::sync::Condvar`.
#[derive(Default)]
pub struct Condvar {
    inner: StdCondvar,
}

impl Condvar {
    /// Creates a new condition variable.
    #[inline]
    pub const fn new() -> Self {
        Self {
            inner: StdCondvar::new(),
        }
    }

    /// Blocks the current thread until notified, releasing and re-acquiring `guard`.
    #[inline]
    pub fn wait<T>(&self, guard: &mut MutexGuard<'_, T>) {
        let inner = guard.inner.take().expect("MutexGuard active");
        let next = self
            .inner
            .wait(inner)
            .unwrap_or_else(PoisonError::into_inner);
        guard.inner = Some(next);
    }

    /// Blocks until notified or `timeout` elapses, returning `true` if timed out.
    #[inline]
    pub fn wait_for<T>(&self, guard: &mut MutexGuard<'_, T>, timeout: Duration) -> bool {
        let inner = guard.inner.take().expect("MutexGuard active");
        let (next, res) = self
            .inner
            .wait_timeout(inner, timeout)
            .unwrap_or_else(PoisonError::into_inner);
        guard.inner = Some(next);
        res.timed_out()
    }

    /// Wakes one waiting thread.
    #[inline]
    pub fn notify_one(&self) {
        self.inner.notify_one();
    }

    /// Wakes all waiting threads.
    #[inline]
    pub fn notify_all(&self) {
        self.inner.notify_all();
    }
}

impl fmt::Debug for Condvar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Condvar").finish()
    }
}

/// Poison-proof reader-writer lock backed by `std::sync::RwLock`.
pub struct RwLock<T: ?Sized> {
    #[cfg(debug_assertions)]
    rank: Option<u8>,
    inner: StdRwLock<T>,
}

impl<T> RwLock<T> {
    /// Creates an unranked `RwLock`.
    #[inline]
    pub const fn new(value: T) -> Self {
        Self {
            #[cfg(debug_assertions)]
            rank: None,
            inner: StdRwLock::new(value),
        }
    }

    /// Creates an `RwLock` participating in debug-build `L0..=L7` rank-order checking.
    #[inline]
    pub const fn with_rank(value: T, rank: u8) -> Self {
        let _ = rank;
        Self {
            #[cfg(debug_assertions)]
            rank: Some(rank),
            inner: StdRwLock::new(value),
        }
    }

    /// Consumes the lock and returns the inner value, recovering from poison.
    #[inline]
    pub fn into_inner(self) -> T {
        self.inner
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T: ?Sized> RwLock<T> {
    /// Whether a panic has ended somebody's write access, and maybe left half a change behind.
    #[inline]
    #[must_use]
    pub fn is_poisoned(&self) -> bool {
        self.inner.is_poisoned()
    }

    /// Acquires shared read access, recovering from poison.
    #[inline]
    pub fn read(&self) -> RwLockReadGuard<'_, T> {
        #[cfg(debug_assertions)]
        let rank_token = RankToken::enter(self.rank);
        let guard = self.inner.read().unwrap_or_else(PoisonError::into_inner);
        RwLockReadGuard {
            inner: guard,
            #[cfg(debug_assertions)]
            _rank: rank_token,
        }
    }

    /// Attempts to acquire shared read access without blocking.
    #[inline]
    pub fn try_read(&self) -> Option<RwLockReadGuard<'_, T>> {
        match self.inner.try_read() {
            Ok(guard) => {
                #[cfg(debug_assertions)]
                let rank_token = RankToken::enter(self.rank);
                Some(RwLockReadGuard {
                    inner: guard,
                    #[cfg(debug_assertions)]
                    _rank: rank_token,
                })
            }
            Err(TryLockError::Poisoned(p)) => {
                #[cfg(debug_assertions)]
                let rank_token = RankToken::enter(self.rank);
                Some(RwLockReadGuard {
                    inner: p.into_inner(),
                    #[cfg(debug_assertions)]
                    _rank: rank_token,
                })
            }
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// Acquires exclusive write access, recovering from poison.
    #[inline]
    pub fn write(&self) -> RwLockWriteGuard<'_, T> {
        #[cfg(debug_assertions)]
        let rank_token = RankToken::enter(self.rank);
        let guard = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        RwLockWriteGuard {
            inner: guard,
            #[cfg(debug_assertions)]
            _rank: rank_token,
        }
    }

    /// Attempts to acquire exclusive write access without blocking.
    #[inline]
    pub fn try_write(&self) -> Option<RwLockWriteGuard<'_, T>> {
        match self.inner.try_write() {
            Ok(guard) => {
                #[cfg(debug_assertions)]
                let rank_token = RankToken::enter(self.rank);
                Some(RwLockWriteGuard {
                    inner: guard,
                    #[cfg(debug_assertions)]
                    _rank: rank_token,
                })
            }
            Err(TryLockError::Poisoned(p)) => {
                #[cfg(debug_assertions)]
                let rank_token = RankToken::enter(self.rank);
                Some(RwLockWriteGuard {
                    inner: p.into_inner(),
                    #[cfg(debug_assertions)]
                    _rank: rank_token,
                })
            }
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// Returns a mutable reference to the underlying data without locking.
    #[inline]
    pub fn get_mut(&mut self) -> &mut T {
        self.inner.get_mut().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T: Default> Default for RwLock<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for RwLock<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Bypass rank checking so Debug formatting a lower-ranked lock while holding a
        // higher-ranked lock never panics in debug builds.
        match self.inner.try_read() {
            Ok(guard) => f.debug_struct("RwLock").field("data", &&*guard).finish(),
            Err(TryLockError::Poisoned(p)) => f
                .debug_struct("RwLock")
                .field("data", &&*p.into_inner())
                .finish(),
            Err(TryLockError::WouldBlock) => {
                f.debug_struct("RwLock").field("data", &"<locked>").finish()
            }
        }
    }
}

/// Shared read guard for [`RwLock`].
pub struct RwLockReadGuard<'a, T: ?Sized + 'a> {
    inner: StdRwLockReadGuard<'a, T>,
    #[cfg(debug_assertions)]
    _rank: RankToken,
}

impl<T: ?Sized> Deref for RwLockReadGuard<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for RwLockReadGuard<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

/// Exclusive write guard for [`RwLock`].
pub struct RwLockWriteGuard<'a, T: ?Sized + 'a> {
    inner: StdRwLockWriteGuard<'a, T>,
    #[cfg(debug_assertions)]
    _rank: RankToken,
}

impl<T: ?Sized> Deref for RwLockWriteGuard<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T: ?Sized> DerefMut for RwLockWriteGuard<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        &mut self.inner
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for RwLockWriteGuard<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn mutex_and_rwlock_recover_from_poison() {
        let m = Arc::new(Mutex::new(10u64));
        let m2 = Arc::clone(&m);
        let _ = std::thread::spawn(move || {
            let mut g = m2.lock();
            *g = 20;
            panic!("poison mutex");
        })
        .join();
        assert_eq!(*m.lock(), 20);

        let rw = Arc::new(RwLock::new(30u64));
        let rw2 = Arc::clone(&rw);
        assert!(!rw.is_poisoned());
        let _ = std::thread::spawn(move || {
            let mut g = rw2.write();
            *g = 40;
            panic!("poison rwlock");
        })
        .join();
        assert_eq!(*rw.read(), 40);
        assert!(rw.is_poisoned());
    }

    #[test]
    fn condvar_wakes_waiter() {
        let pair = Arc::new((Mutex::new(false), Condvar::new()));
        let pair2 = Arc::clone(&pair);
        let handle = std::thread::spawn(move || {
            let (m, cv) = &*pair2;
            let mut g = m.lock();
            *g = true;
            cv.notify_one();
        });
        let (m, cv) = &*pair;
        let mut g = m.lock();
        while !*g {
            cv.wait(&mut g);
        }
        assert!(*g);
        handle.join().unwrap();
    }

    #[test]
    fn ascending_lock_ranks_succeed_and_restore() {
        let a = Mutex::with_rank(1u32, lock_rank::L1);
        let b = RwLock::with_rank(2u32, lock_rank::L4);
        assert_eq!(current_lock_rank(), None);
        {
            let _ga = a.lock();
            #[cfg(debug_assertions)]
            assert_eq!(current_lock_rank(), Some(lock_rank::L1));
            {
                let _gb = b.read();
                #[cfg(debug_assertions)]
                assert_eq!(current_lock_rank(), Some(lock_rank::L4));
            }
            #[cfg(debug_assertions)]
            assert_eq!(current_lock_rank(), Some(lock_rank::L1));
        }
        assert_eq!(current_lock_rank(), None);
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "lock rank inversion detected")]
    fn descending_lock_rank_panics_in_debug() {
        let high = Mutex::with_rank(1u32, lock_rank::L5);
        let low = Mutex::with_rank(2u32, lock_rank::L2);
        let _g1 = high.lock();
        let _g2 = low.lock();
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "lock rank inversion detected")]
    fn non_lifo_drop_still_detects_lock_inversion() {
        // Lock L1, lock L3, drop L1 while still holding L3 -> acquiring L2 MUST still panic!
        let m1 = Mutex::with_rank(1u32, lock_rank::L1);
        let m2 = Mutex::with_rank(2u32, lock_rank::L2);
        let m3 = Mutex::with_rank(3u32, lock_rank::L3);
        let g1 = m1.lock();
        let _g3 = m3.lock();
        drop(g1);
        assert_eq!(current_lock_rank(), Some(lock_rank::L3));
        let _g2 = m2.lock();
    }

    #[test]
    fn non_lifo_drop_clears_rank_state_cleanly_after_all_guards_drop() {
        // Lock L1, lock L3, drop L1, drop L3 -> thread holds no locks, so acquiring L1 MUST succeed!
        let m1 = Mutex::with_rank(1u32, lock_rank::L1);
        let m3 = Mutex::with_rank(3u32, lock_rank::L3);
        let g1 = m1.lock();
        let g3 = m3.lock();
        drop(g1);
        #[cfg(debug_assertions)]
        assert_eq!(current_lock_rank(), Some(lock_rank::L3));
        drop(g3);
        assert_eq!(current_lock_rank(), None);
        let g1_again = m1.lock();
        #[cfg(debug_assertions)]
        assert_eq!(current_lock_rank(), Some(lock_rank::L1));
        drop(g1_again);
        assert_eq!(current_lock_rank(), None);
    }

    #[test]
    fn debug_formatting_lower_rank_lock_while_holding_higher_rank_does_not_panic() {
        let low_mu = Mutex::with_rank(7u32, lock_rank::L1);
        let low_rw = RwLock::with_rank(9u32, lock_rank::L2);
        let high_mu = Mutex::with_rank(42u32, lock_rank::L6);
        let _high_guard = high_mu.lock();
        assert!(format!("{low_mu:?}").contains('7'));
        assert!(format!("{low_rw:?}").contains('9'));
    }
}
