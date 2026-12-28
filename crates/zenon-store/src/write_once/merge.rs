//! The merges that no commit waits for.
//!
//! A thread merges runs that lie next to each other, one group at a time. Meanwhile commits go on:
//! they only put new runs in front, so the place of the group stays where it is. The next commit
//! after the merge puts the new run there, in the same manifest with what it brings itself. Until
//! then the old runs are the store, whatever happens to the merge.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{io, ops::Range, thread};

use zenon_common::logs::targets;
use zenon_common::sync::MutexGuard;
use zenon_common::zwarn;

use super::{plan_merge, Fresh, RunReader, StoreState, WriteOnceStore};
use crate::error::StoreError;

/// So many entries a merge writes before it looks again whether it should go on.
const LOOK_EVERY: usize = 4_096;
/// How long to wait after a merge has failed. It doubles with each failure in a row: on a full disk
/// every attempt takes the last space for a moment.
const FIRST_RETRY: Duration = Duration::from_secs(60);
const LAST_RETRY: Duration = Duration::from_secs(24 * 60 * 60);

/// Runs that get merged into one.
pub(super) struct MergeJob {
    run_id: u64,
    /// The newest first.
    pub(super) runs: Vec<Arc<RunReader>>,
    /// How many older runs the store has. A deletion has nothing left to hide if there are none.
    older: usize,
    cancelled: AtomicBool,
}

impl MergeJob {
    /// Where its runs are among the `all` runs of the store.
    pub(super) fn span(&self, all: usize) -> Range<usize> {
        let end = all - self.older;
        end - self.runs.len()..end
    }
}

/// A merge under way or, with what is left of its runs, a finished one.
pub(super) struct Merge {
    pub(super) job: Arc<MergeJob>,
    pub(super) merged: Option<Option<Arc<RunReader>>>,
}

impl StoreState {
    fn cancel_merge(&self) {
        if let Some(merge) = &self.merge {
            merge.job.cancelled.store(true, Ordering::Release);
        }
    }
}

/// A merge has ended, also if it failed or panicked: whoever waits for it goes on. A commit may have
/// come for its result by then, and have begun the next merge.
pub(super) struct EndOfMerge<'a>(pub(super) &'a WriteOnceStore, pub(super) &'a Arc<MergeJob>);

impl Drop for EndOfMerge<'_> {
    fn drop(&mut self) {
        let mut st = self.0.state.lock();
        st.merge
            .take_if(|merge| Arc::ptr_eq(&merge.job, self.1) && merge.merged.is_none());
        drop(st);
        self.0.changed.notify_all();
    }
}

impl WriteOnceStore {
    /// Starts the thread that merges, until [`Self::stop_merging`].
    pub(crate) fn spawn_merger(self: &Arc<Self>) -> io::Result<thread::JoinHandle<()>> {
        let store = Arc::clone(self);
        thread::Builder::new()
            .name("zenon-store-merger".into())
            .spawn(move || {
                while let Some(job) = store.next_merge() {
                    store.merge_or_wait(&job);
                }
            })
    }

    /// Ends the merge under way, and lets none begin any more. Commits go on, also with more runs
    /// than they should leave. It does not wait for anything.
    pub fn stop_merging(&self) {
        let mut st = self.state.lock();
        st.stopping = true;
        st.cancel_merge();
        drop(st);
        self.changed.notify_all();
    }

    /// Deletes the result of a merge that no commit has come for. From the next start on its id may
    /// belong to another run.
    pub(crate) fn forget_merge(&self) {
        let forgotten = self.state.lock().merge.take();
        drop(forgotten);
    }

    /// What a commit builds on that has to replace all runs: ends the merge under way.
    pub(super) fn base_without_merge(&self) -> super::Base {
        let mut st = self.state.lock();
        st.cancel_merge();
        self.changed.notify_all();
        while st.merge.as_ref().is_some_and(|m| m.merged.is_none()) {
            self.changed.wait(&mut st);
        }
        let forgotten = st.merge.take();
        let base = st.base();
        drop(st);
        // Its file is deleted here.
        drop(forgotten);
        base
    }

    /// Waits for the next merge to do. `None` once there will be none.
    pub(super) fn next_merge(&self) -> Option<Arc<MergeJob>> {
        let mut st = self.state.lock();
        loop {
            let unread = st
                .replaced
                .extract_if(.., |run| Arc::strong_count(run) == 1);
            let unread: Vec<_> = unread.collect();
            if !unread.is_empty() {
                drop(st);
                drop(unread);
                st = self.state.lock();
            }
            if st.stopping {
                return None;
            }
            if let Some(job) = self.due_merge(&mut st) {
                return Some(job);
            }
            self.changed.wait(&mut st);
        }
    }

    /// Begins the merge that is due, if one is.
    pub(super) fn due_merge(&self, st: &mut MutexGuard<'_, StoreState>) -> Option<Arc<MergeJob>> {
        let too_early = st.retry.is_some_and(|(at, _)| Instant::now() < at);
        if too_early || st.pending_prepare || st.merge.is_some() {
            return None;
        }
        self.begin_merge(st).ok()?
    }

    /// Begins the next merge, if there is something to merge.
    pub(super) fn begin_merge(
        &self,
        st: &mut MutexGuard<'_, StoreState>,
    ) -> Result<Option<Arc<MergeJob>>, StoreError> {
        let entry_counts: Vec<_> = st.runs.iter().map(|r| r.meta.entry_count).collect();
        let span = plan_merge(&entry_counts);
        #[cfg(any(test, feature = "test-hooks"))]
        let span = match st.held {
            Some(_) => Some(0..st.runs.len()).filter(|all| !all.is_empty()),
            None => span,
        };
        span.map(|span| self.begin_merge_of(st, span)).transpose()
    }

    /// Begins the merge of the runs in `span`. There must be none yet.
    pub(super) fn begin_merge_of(
        &self,
        st: &mut MutexGuard<'_, StoreState>,
        span: Range<usize>,
    ) -> Result<Arc<MergeJob>, StoreError> {
        let job = Arc::new(MergeJob {
            run_id: self.alloc_run_id()?,
            older: st.runs.len() - span.end,
            runs: st.runs[span].to_vec(),
            cancelled: AtomicBool::new(false),
        });
        st.merge = Some(Merge {
            job: Arc::clone(&job),
            merged: None,
        });
        Ok(job)
    }

    /// Does the merge that has begun. The next commit finds what comes out of it.
    pub(super) fn run_merge(&self, job: &Arc<MergeJob>) -> Result<(), StoreError> {
        let _end = EndOfMerge(self, job);
        let go_on = |entry: usize| !entry.is_multiple_of(LOOK_EVERY) || self.goes_on(job, entry);
        let run = self.write_run(job.run_id, Fresh::NOTHING, &job.runs, job.older == 0, go_on);
        if let Ok(Some(run)) = &run {
            // Until a commit comes for it.
            run.storage.set_unlink_on_drop(true);
        }
        let mut st = self.state.lock();
        if job.cancelled.load(Ordering::Acquire) {
            return Ok(());
        }
        let run = run?.map(Arc::new);
        st.retry = None;
        st.merge = Some(Merge {
            job: Arc::clone(job),
            merged: Some(run),
        });
        Ok(())
    }

    /// Does a merge in the background. The chain needs none of it, so a failure is no reason to
    /// stop: it is tried again later.
    pub(super) fn merge_or_wait(&self, job: &Arc<MergeJob>) {
        let Err(err) = self.run_merge(job) else {
            return;
        };
        let mut st = self.state.lock();
        let (first, wait) = match st.retry {
            Some((_, last)) => (false, (last * 2).min(LAST_RETRY)),
            None => (true, FIRST_RETRY),
        };
        st.retry = Some((Instant::now() + wait, wait));
        drop(st);
        if first {
            zwarn!(
                target: targets::CHAIN,
                reason = %err,
                "failed to merge files of the store; it works without, and tries again later"
            );
        }
    }

    fn goes_on(&self, job: &MergeJob, _entry: usize) -> bool {
        #[cfg(any(test, feature = "test-hooks"))]
        self.wait_while_held(job, _entry);
        !job.cancelled.load(Ordering::Acquire)
    }
}

/// How tests hold a merge while they do something else.
#[cfg(any(test, feature = "test-hooks"))]
impl WriteOnceStore {
    /// Lets the thread merge all runs, however few there are, and holds it once it has written
    /// about `entries` of them. Returns when it is there.
    ///
    /// # Panics
    /// If it does not get there within a minute.
    pub fn hold_a_merge(&self, entries: usize) {
        let mut st = self.state.lock();
        st.held = Some((entries, false));
        self.changed.notify_all();
        let deadline = Instant::now() + Duration::from_secs(60);
        while st.held.is_some_and(|(_, there)| !there) {
            assert!(Instant::now() < deadline, "no merge has begun");
            // One that has ended before, and waits for a commit.
            st.merge.take_if(|merge| merge.merged.is_some());
            self.changed.notify_all();
            self.changed.wait_for(&mut st, Duration::from_millis(100));
        }
    }

    /// Lets the merge go on, and waits until it has ended.
    pub fn let_the_merge_go(&self) {
        self.state.lock().held = None;
        self.changed.notify_all();
        self.wait_for_the_merge();
    }

    /// Waits until the merge has ended.
    ///
    /// # Panics
    /// If it has not within a minute.
    pub fn wait_for_the_merge(&self) {
        let mut st = self.state.lock();
        let deadline = Instant::now() + Duration::from_secs(60);
        while st.merge.as_ref().is_some_and(|m| m.merged.is_none()) {
            assert!(Instant::now() < deadline, "the merge does not end");
            self.changed.wait_for(&mut st, Duration::from_millis(100));
        }
    }

    fn wait_while_held(&self, job: &MergeJob, entry: usize) {
        let mut st = self.state.lock();
        while !job.cancelled.load(Ordering::Acquire) {
            match &mut st.held {
                Some((entries, there)) if entry >= *entries => *there = true,
                _ => return,
            }
            self.changed.notify_all();
            self.changed.wait(&mut st);
        }
    }
}
