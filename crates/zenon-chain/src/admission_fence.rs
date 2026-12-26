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
use std::time::{Duration, Instant};

use zenon_common::sync::{lock_rank, Condvar, Mutex};
use zenon_nom::AccountBlockTransaction;

use crate::account_pool::PriceGrace;
use crate::chain::Chain;
use crate::error::ChainError;

/// How often one admission checks its block again after a reorg overlapped it
/// (`chain.MaxAdmissionReorgAttempts`).
pub const MAX_ADMISSION_REORG_ATTEMPTS: usize = 4;

/// How long one admission may wait for reorgs in total (`chain.MaxAdmissionReorgWait`).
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

/// What an admission does while a reorg is running (`chain.AdmissionWaitPolicy`).
#[derive(Debug, Clone, Copy)]
pub struct AdmissionWaitPolicy<'a> {
    /// Total time to wait, shared by all attempts of one admission. Zero never waits.
    pub max_wait: Duration,
    /// Admissions sharing these slots fail at once when none is free.
    pub park_slots: Option<&'a ParkSlots>,
}

impl AdmissionWaitPolicy<'_> {
    /// Fails at once during a reorg; for threads that must not stall, such as a peer's reader.
    pub const NO_WAIT: Self = Self {
        max_wait: Duration::ZERO,
        park_slots: None,
    };
}

impl Default for AdmissionWaitPolicy<'_> {
    fn default() -> Self {
        Self {
            max_wait: MAX_ADMISSION_REORG_WAIT,
            park_slots: None,
        }
    }
}

#[derive(Debug, Default)]
struct FenceState {
    /// Windows opened so far; a ticket from before the latest one is void.
    epoch: u64,
    window_open: bool,
    /// Why no block is admitted any more; set once and never cleared.
    halted: Option<String>,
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
        (!self.window_open).then_some(Ok(AdmissionTicket { epoch: self.epoch }))
    }

    fn validate(&self, ticket: Option<AdmissionTicket>) -> Result<(), ChainError> {
        match self.ticket() {
            Some(Err(halted)) => Err(halted),
            Some(Ok(current)) if ticket.is_none_or(|ticket| ticket == current) => Ok(()),
            _ => Err(ChainError::AdmissionReorgInProgress),
        }
    }
}

/// See the module documentation. The mutex is a leaf held only for a look at or a change of the
/// state; waiting releases it.
#[derive(Debug)]
pub(crate) struct AdmissionFence {
    state: Mutex<FenceState>,
    /// Signalled when a window opens or closes, admission halts, or the insert lock is released.
    changed: Condvar,
}

impl AdmissionFence {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::with_rank(FenceState::default(), lock_rank::L6),
            changed: Condvar::new(),
        }
    }

    pub(crate) fn open_window(&self) {
        let mut state = self.state.lock();
        if !state.window_open {
            state.window_open = true;
            state.epoch += 1;
            self.changed.notify_all();
        }
    }

    pub(crate) fn close_window(&self) {
        self.state.lock().window_open = false;
        self.changed.notify_all();
    }

    /// Refuses every admission from now on. The first cause wins.
    pub(crate) fn halt(&self, cause: String) {
        let mut state = self.state.lock();
        if state.halted.is_none() {
            state.halted = Some(cause);
            self.changed.notify_all();
        }
    }

    pub(crate) fn is_window_open(&self) -> bool {
        self.state.lock().ticket().is_none()
    }

    pub(crate) fn halted_error(&self) -> Option<ChainError> {
        self.state.lock().ticket()?.err()
    }

    pub(crate) fn waiting(&self) -> usize {
        self.state.lock().waiting
    }

    /// Reports whether a block may be inserted now, under `ticket` if there is one.
    pub(crate) fn validate(&self, ticket: Option<AdmissionTicket>) -> Result<(), ChainError> {
        self.state.lock().validate(ticket)
    }

    /// Returns a ticket, waiting for an open window to close until `deadline` at most.
    pub(crate) fn await_ticket(
        &self,
        deadline: Instant,
        park_slots: Option<&ParkSlots>,
    ) -> Result<AdmissionTicket, ChainError> {
        let mut state = self.state.lock();
        if let Some(ticket) = state.ticket() {
            return ticket;
        }
        let _slot = match park_slots {
            Some(slots) => Some(
                slots
                    .try_take()
                    .ok_or(ChainError::AdmissionReorgInProgress)?,
            ),
            None => None,
        };
        state.waiting += 1;
        let ticket = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Err(ChainError::AdmissionReorgInProgress);
            }
            self.changed.wait_for(&mut state, left);
            if let Some(ticket) = state.ticket() {
                break ticket;
            }
        };
        state.waiting -= 1;
        ticket
    }

    pub(crate) fn insert_lock_released(&self) {
        let mut state = self.state.lock();
        state.insert_releases = state.insert_releases.wrapping_add(1);
        self.changed.notify_all();
    }

    /// Calls `try_lock` until it returns the insert lock, sleeping until each next release.
    ///
    /// Gives up when `ticket` is void: a reorg holds that lock for as long as it runs, and the
    /// block has to be checked again anyway.
    pub(crate) fn lock_with_ticket<T>(
        &self,
        ticket: AdmissionTicket,
        try_lock: impl Fn() -> Option<T>,
    ) -> Result<T, ChainError> {
        loop {
            let seen = {
                let state = self.state.lock();
                state.validate(Some(ticket))?;
                state.insert_releases
            };
            if let Some(lock) = try_lock() {
                return Ok(lock);
            }
            // A release after `seen` was read is not missed: the count has moved then.
            let mut state = self.state.lock();
            while state.insert_releases == seen && state.validate(Some(ticket)).is_ok() {
                self.changed.wait(&mut state);
            }
        }
    }
}

/// One try at checking and inserting a block; see [`Chain::admit_account_block`].
pub struct AdmissionAttempt<'a> {
    chain: &'a Chain,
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
        self.chain.add_account_block_transaction_with_ticket(
            self.ticket,
            reason,
            transaction,
            grace,
        )?;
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
    /// result is [`ChainError::AdmissionReorgInProgress`]. The caller must hold no lock.
    pub fn admit_account_block<T, E: From<ChainError>>(
        &self,
        policy: AdmissionWaitPolicy<'_>,
        mut check: impl FnMut(&AdmissionAttempt<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        let pool = self.account_pool();
        let deadline = Instant::now() + policy.max_wait;
        for _ in 0..MAX_ADMISSION_REORG_ATTEMPTS {
            let attempt = AdmissionAttempt {
                chain: self,
                ticket: pool.fence().await_ticket(deadline, policy.park_slots)?,
                inserted: Cell::new(false),
            };
            let verdict = check(&attempt);
            if attempt.inserted.get() {
                return verdict;
            }
            match pool.validate_admission_ticket(attempt.ticket) {
                Ok(()) => return verdict,
                Err(ChainError::AdmissionReorgInProgress) => {}
                Err(halted) => return Err(halted.into()),
            }
        }
        Err(ChainError::AdmissionReorgInProgress.into())
    }
}
