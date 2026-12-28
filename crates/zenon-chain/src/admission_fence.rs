//! Keeps account blocks that were checked against a chain a reorg then replaced out of the pool
//! (go-zenon-v1 `internal/chain/account_pool.go`, "Momentum reorg admission fence").
//!
//! A reorg is a *window*: it opens with the first rollback under an
//! [`InsertGuard`](crate::InsertGuard) and closes when that guard is released, that is, when the
//! chain is settled again. Whoever wants to admit a block takes an [`AdmissionTicket`] before
//! reading any chain state, checks the block, and inserts it with that ticket. Opening a window
//! voids every ticket, so a block never enters the pool on the strength of a state that was
//! rolled back, and a block that did enter is in the pool the reorg started from.

use std::cell::Cell;
use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Wake, Waker};
use std::time::{Duration, Instant};

use zenon_common::cancel::CancellationToken;
use zenon_common::sync::{lock_rank, Condvar, Mutex};
use zenon_nom::AccountBlockTransaction;

use crate::account_pool::PriceGrace;
use crate::chain::Chain;
use crate::error::ChainError;

/// How often one admission checks its block again after a reorg overlapped it
/// (`chain.MaxAdmissionReorgAttempts`).
pub const MAX_ADMISSION_REORG_ATTEMPTS: usize = 4;

/// How long one admission may wait in total (`chain.MaxAdmissionReorgWait`).
pub const MAX_ADMISSION_REORG_WAIT: Duration = Duration::from_secs(5);

/// Proof that whatever was read since it was issued still holds, as far as reorgs go
/// (`chain.AdmissionTicket`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdmissionTicket {
    epoch: u64,
}

/// Limits how many admissions wait for a reorg at once (`AdmissionWaitPolicy.ParkSlots`).
#[derive(Debug)]
pub struct ParkSlots {
    free: Mutex<usize>,
}

impl ParkSlots {
    #[must_use]
    pub const fn new(limit: usize) -> Self {
        Self {
            free: Mutex::new(limit),
        }
    }

    fn try_take(&self) -> Option<ParkSlot<'_>> {
        let mut free = self.free.lock();
        *free = free.checked_sub(1)?;
        Some(ParkSlot(self))
    }
}

struct ParkSlot<'a>(&'a ParkSlots);

impl Drop for ParkSlot<'_> {
    fn drop(&mut self) {
        *self.0.free.lock() += 1;
    }
}

/// How long an admission waits, for a running reorg and for the insert lock
/// (`chain.AdmissionWaitPolicy`).
#[derive(Debug, Clone, Copy)]
pub struct AdmissionWaitPolicy<'a> {
    /// Total time to wait, shared by all attempts of one admission. With none, an admission fails
    /// at once during a reorg and tries the insert lock only once.
    pub max_wait: Duration,
    /// Admissions sharing these slots fail at once during a reorg when none is free.
    pub park_slots: Option<&'a ParkSlots>,
    /// Ends the admission when whoever asked for it is gone; a block already inserted stays.
    pub cancel: Option<&'a CancellationToken>,
}

impl AdmissionWaitPolicy<'_> {
    const DEFAULT: Self = Self {
        max_wait: MAX_ADMISSION_REORG_WAIT,
        park_slots: None,
        cancel: None,
    };

    /// For threads that must not stall (`AdmissionWaitPolicy.NoWait`; go-zenon-v1 needs no insert
    /// lock to admit a block).
    pub const NO_WAIT: Self = Self {
        max_wait: Duration::ZERO,
        ..Self::DEFAULT
    };
}

impl Default for AdmissionWaitPolicy<'_> {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// An [`AdmissionWaitPolicy`] whose time is running (`chain.admissionWaitBudget`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct WaitBudget<'a> {
    policy: AdmissionWaitPolicy<'a>,
    deadline: Instant,
}

impl<'a> From<AdmissionWaitPolicy<'a>> for WaitBudget<'a> {
    fn from(policy: AdmissionWaitPolicy<'a>) -> Self {
        Self {
            policy,
            deadline: Instant::now() + policy.max_wait,
        }
    }
}

impl WaitBudget<'_> {
    fn left(&self) -> Option<Duration> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        (!left.is_zero()).then_some(left)
    }

    fn check_cancelled(&self) -> Result<(), ChainError> {
        match self.policy.cancel {
            Some(cancel) if cancel.is_cancelled() => Err(ChainError::AdmissionCancelled),
            _ => Ok(()),
        }
    }

    /// Completes when the admission is cancelled.
    async fn cancelled(&self) {
        match self.policy.cancel {
            Some(cancel) => cancel.cancelled().await,
            None => std::future::pending().await,
        }
    }
}

#[derive(Debug, Default)]
struct FenceState {
    /// Windows opened so far; a ticket from before the latest one is void.
    epoch: u64,
    window_open: bool,
    /// Why no block is admitted and no momentum written any more; set once and never cleared.
    halted: Option<String>,
    /// Whether the chain was stopped.
    stopped: bool,
    waiting: usize,
    /// How often the chain's insert lock was released.
    insert_releases: u64,
}

impl FenceState {
    /// The current ticket, or `None` while a window is open.
    fn ticket(&self) -> Option<Result<AdmissionTicket, ChainError>> {
        if let Some(ref cause) = self.halted {
            return Some(Err(ChainError::AdmissionHalted(cause.clone())));
        }
        if self.stopped {
            return Some(Err(ChainError::MomentumPoolClosed));
        }
        (!self.window_open).then_some(Ok(AdmissionTicket { epoch: self.epoch }))
    }

    fn validate(&self, ticket: Option<AdmissionTicket>) -> Result<(), ChainError> {
        match self.ticket() {
            Some(Err(over)) => Err(over),
            Some(Ok(current)) if ticket.is_none_or(|ticket| ticket == current) => Ok(()),
            _ => Err(ChainError::AdmissionReorgInProgress),
        }
    }
}

/// See the module documentation. The mutex is a leaf held only for a look at or a change of the
/// state; waiting releases it.
#[derive(Debug)]
pub(crate) struct AdmissionFence(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    state: Mutex<FenceState>,
    /// Signalled when a window opens or closes, admission ends, the insert lock is released, or
    /// a waiting admission is cancelled.
    changed: Condvar,
}

/// Counts an admission as waiting for a reorg while it lives.
struct Waiting<'a>(&'a Shared);

impl<'a> Waiting<'a> {
    fn new(shared: &'a Shared) -> Self {
        shared.state.lock().waiting += 1;
        Self(shared)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.state.lock().waiting -= 1;
    }
}

/// Lets a [`CancellationToken`] end a wait.
impl Wake for Shared {
    fn wake(self: Arc<Self>) {
        // Under the lock, so that it can't fall between a waiter's last look and its sleep.
        let _state = self.state.lock();
        self.changed.notify_all();
    }
}

impl AdmissionFence {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Shared {
            state: Mutex::with_rank(FenceState::default(), lock_rank::L6),
            changed: Condvar::new(),
        }))
    }

    /// Changes the state and lets every waiting admission have a look at it.
    fn update(&self, change: impl FnOnce(&mut FenceState)) {
        change(&mut self.0.state.lock());
        self.0.changed.notify_all();
    }

    pub(crate) fn open_window(&self) {
        self.update(|state| {
            if !state.window_open {
                state.window_open = true;
                state.epoch += 1;
            }
        });
    }

    pub(crate) fn close_window(&self) {
        self.update(|state| state.window_open = false);
    }

    /// Refuses every admission from now on. The first cause wins: it is returned, with whether it
    /// is this one.
    pub(crate) fn halt(&self, cause: String) -> (String, bool) {
        let mut kept = (String::new(), false);
        self.update(|state| {
            let is_first = state.halted.is_none();
            kept = (state.halted.get_or_insert(cause).clone(), is_first);
        });
        kept
    }

    /// Ends all admission along with the chain.
    pub(crate) fn stop(&self) {
        self.update(|state| state.stopped = true);
    }

    pub(crate) fn insert_lock_released(&self) {
        self.update(|state| state.insert_releases = state.insert_releases.wrapping_add(1));
    }

    pub(crate) fn is_window_open(&self) -> bool {
        let state = self.0.state.lock();
        state.window_open && state.halted.is_none()
    }

    /// Why no block is admitted and no momentum written any more, if that is so.
    pub(crate) fn halted(&self) -> Option<String> {
        self.0.state.lock().halted.clone()
    }

    pub(crate) fn waiting(&self) -> usize {
        self.0.state.lock().waiting
    }

    /// Reports whether a block may be inserted now, under `ticket` if there is one.
    pub(crate) fn validate(&self, ticket: Option<AdmissionTicket>) -> Result<(), ChainError> {
        self.0.state.lock().validate(ticket)
    }

    /// Sleeps until `ready` finds what it looks for, or `budget` allows no more waiting.
    fn wait_until<T>(
        &self,
        budget: &WaitBudget<'_>,
        ready: impl Fn(&FenceState) -> Option<T>,
    ) -> Result<T, ChainError> {
        // Asked once, which is enough to be woken; whether it happened is looked up below.
        let mut cancelled = pin!(budget.cancelled());
        let waker = Waker::from(Arc::clone(&self.0));
        let _ = cancelled.as_mut().poll(&mut Context::from_waker(&waker));

        let mut state = self.0.state.lock();
        loop {
            if let Some(found) = ready(&state) {
                return Ok(found);
            }
            budget.check_cancelled()?;
            let left = budget.left().ok_or(ChainError::AdmissionReorgInProgress)?;
            self.0.changed.wait_for(&mut state, left);
        }
    }

    /// Returns a ticket, waiting for an open window to close as far as `budget` allows.
    pub(crate) fn await_ticket(
        &self,
        budget: &WaitBudget<'_>,
    ) -> Result<AdmissionTicket, ChainError> {
        if let Some(ticket) = self.0.state.lock().ticket() {
            return ticket;
        }
        if budget.left().is_none() {
            return Err(ChainError::AdmissionReorgInProgress);
        }
        let _slot = match budget.policy.park_slots {
            Some(slots) => Some(
                slots
                    .try_take()
                    .ok_or(ChainError::AdmissionReorgInProgress)?,
            ),
            None => None,
        };
        let _waiting = Waiting::new(&self.0);
        let wait = || {
            let ticket = self.wait_until(budget, FenceState::ticket)??;
            budget.check_cancelled()?;
            Ok(ticket)
        };
        wait().map_err(|err| match err {
            ChainError::AdmissionCancelled => ChainError::AdmissionCancelledDuringReorg,
            err => err,
        })
    }

    /// Calls `try_lock` until it returns the insert lock, sleeping until each next release, as
    /// far as `budget` allows.
    ///
    /// Gives up when `ticket` is void: a reorg holds that lock for as long as it runs, and the
    /// block has to be checked again anyway.
    /// A free lock is taken even for a caller that is gone, as go-zenon-v1 does: only waiting ends
    /// with the caller. That is a plain [`ChainError::AdmissionCancelled`]: go-zenon-v1 needs no
    /// such lock to admit a block, and there may be no reorg to blame.
    pub(crate) fn lock_with_ticket<T>(
        &self,
        ticket: AdmissionTicket,
        budget: &WaitBudget<'_>,
        try_lock: impl Fn() -> Option<T>,
    ) -> Result<T, ChainError> {
        loop {
            let seen = {
                let state = self.0.state.lock();
                state.validate(Some(ticket))?;
                state.insert_releases
            };
            if let Some(lock) = try_lock() {
                return Ok(lock);
            }
            budget.check_cancelled()?;
            if budget.left().is_none() {
                return Err(ChainError::AdmissionReorgInProgress);
            }
            // A release after `seen` was read is not missed: the count has moved then.
            self.wait_until(budget, |state| {
                let look_again =
                    state.insert_releases != seen || state.validate(Some(ticket)).is_err();
                look_again.then_some(())
            })?;
        }
    }
}

/// One try at checking and inserting a block; see [`Chain::admit_account_block`].
pub struct AdmissionAttempt<'a> {
    chain: &'a Chain,
    budget: &'a WaitBudget<'a>,
    ticket: AdmissionTicket,
    inserted: Cell<bool>,
}

impl AdmissionAttempt<'_> {
    /// Inserts the block this attempt checked. At most one insertion per attempt succeeds; any
    /// further one is [`ChainError::BlockAlreadyInPool`].
    pub fn insert(
        &self,
        reason: &str,
        transaction: AccountBlockTransaction,
        grace: PriceGrace,
    ) -> Result<(), ChainError> {
        if self.inserted.get() {
            return Err(ChainError::BlockAlreadyInPool);
        }
        self.chain
            .insert_with_ticket(self.ticket, self.budget, reason, transaction, grace)?;
        self.inserted.set(true);
        Ok(())
    }
}

impl Chain {
    /// Runs `check`, which reads the chain, checks one account block and inserts it through the
    /// attempt it is given, again whenever a reorg made its verdict worthless
    /// (`AccountPool.AdmitAccountBlockTransactionWith`).
    ///
    /// Every read a verdict depends on belongs inside `check`. A verdict no reorg overlapped is
    /// final, good or bad, and so is one with an inserted block. After
    /// [`MAX_ADMISSION_REORG_ATTEMPTS`] attempts, or when `policy` allows no more waiting, the
    /// result is [`ChainError::AdmissionReorgInProgress`]; once its caller is gone it is
    /// [`ChainError::AdmissionCancelled`], or [`ChainError::AdmissionCancelledDuringReorg`] if that
    /// ended a wait for a reorg. The caller must hold no lock.
    pub fn admit_account_block<T, E: From<ChainError>>(
        &self,
        policy: AdmissionWaitPolicy<'_>,
        mut check: impl FnMut(&AdmissionAttempt<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        let pool = self.account_pool();
        let budget = WaitBudget::from(policy);
        for _ in 0..MAX_ADMISSION_REORG_ATTEMPTS {
            budget.check_cancelled()?;
            let attempt = AdmissionAttempt {
                chain: self,
                budget: &budget,
                ticket: pool.fence().await_ticket(&budget)?,
                inserted: Cell::new(false),
            };
            let verdict = check(&attempt);
            if attempt.inserted.get() {
                return verdict;
            }
            match pool.validate_admission_ticket(attempt.ticket) {
                Ok(()) => return verdict,
                Err(ChainError::AdmissionReorgInProgress) => {}
                Err(over) => return Err(over.into()),
            }
        }
        Err(ChainError::AdmissionReorgInProgress.into())
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    /// Whoever is gone by the time the reorg ends gets no ticket: it is for checking a block
    /// (go-zenon-v1 `awaitAdmissionTicket`).
    #[test]
    fn reorg_that_ends_after_the_caller_is_gone_gives_no_ticket() {
        let fence = AdmissionFence::new();
        let cancel = CancellationToken::new();
        let budget = WaitBudget::from(AdmissionWaitPolicy {
            max_wait: Duration::from_secs(60),
            cancel: Some(&cancel),
            ..AdmissionWaitPolicy::DEFAULT
        });
        fence.open_window();
        let err = thread::scope(|scope| {
            let admission = scope.spawn(|| fence.await_ticket(&budget));
            // The admission can't look at the state while it is locked here, so at its next look
            // the caller is gone and the reorg is over.
            let mut state = loop {
                assert!(!admission.is_finished());
                let state = fence.0.state.lock();
                if state.waiting == 1 {
                    break state;
                }
                drop(state);
                thread::yield_now();
            };
            scope.spawn(|| cancel.cancel());
            while !cancel.is_cancelled() {
                thread::yield_now();
            }
            state.window_open = false;
            drop(state);
            admission.join().unwrap().unwrap_err()
        });
        assert!(matches!(err, ChainError::AdmissionCancelledDuringReorg));
    }
}
