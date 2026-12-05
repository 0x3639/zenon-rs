//! Sticky level-triggered cooperative cancellation token with child propagation.
//!
//! Replaces `tokio_util::sync::CancellationToken` with zero external crate overhead
//! beyond `tokio::sync::Notify`, fixing lost-wakeup edge cases (`zenon-rs` PR #10)
//! by registering the `Notify` waiter (`enable()`) before re-checking the `AtomicBool`.

#![forbid(unsafe_code)]

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use tokio::sync::Notify;

use crate::sync::Mutex;

const INITIAL_PRUNE_THRESHOLD: usize = 16;

struct ChildrenState {
    entries: Vec<Weak<CancelInner>>,
    prune_threshold: usize,
}

impl ChildrenState {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            prune_threshold: INITIAL_PRUNE_THRESHOLD,
        }
    }
}

struct CancelInner {
    cancelled: AtomicBool,
    notify: Notify,
    /// Keeps the parent alive while any descendant exists so dropping an intermediate
    /// token never orphans grandchildren. Zero reference cycles because parents only
    /// hold `Weak<CancelInner>` links to children. Drained iteratively in [`Drop`] via
    /// `Arc::into_inner` in `O(1)` stack space.
    parent: Option<Arc<CancelInner>>,
    children: Mutex<ChildrenState>,
}

impl CancelInner {
    fn new(cancelled: bool, parent: Option<Arc<CancelInner>>) -> Arc<Self> {
        Arc::new(Self {
            cancelled: AtomicBool::new(cancelled),
            notify: Notify::new(),
            parent,
            children: Mutex::new(ChildrenState::new()),
        })
    }
}

impl Drop for CancelInner {
    fn drop(&mut self) {
        let mut next = self.parent.take();
        while let Some(mut inner) = next.and_then(Arc::into_inner) {
            next = inner.parent.take();
        }
    }
}

/// Sticky, level-triggered cooperative cancellation token supporting parent -> child cascades.
#[derive(Clone)]
pub struct CancellationToken {
    inner: Arc<CancelInner>,
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancellationToken {
    /// Creates a fresh uncancelled token.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: CancelInner::new(false, None),
        }
    }

    /// Returns `true` if this token (or any ancestor) has been cancelled.
    #[inline]
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    /// Cancels this token and all descendant child tokens idempotently.
    pub fn cancel(&self) {
        let mut stack = Vec::new();
        stack.push(Arc::clone(&self.inner));

        while let Some(node) = stack.pop() {
            if node.cancelled.swap(true, Ordering::AcqRel) {
                continue;
            }
            node.notify.notify_waiters();
            let children = {
                let mut guard = node.children.lock();
                guard.prune_threshold = INITIAL_PRUNE_THRESHOLD;
                std::mem::take(&mut guard.entries)
            };
            for weak in children {
                if let Some(child) = weak.upgrade() {
                    stack.push(child);
                }
            }
        }
    }

    /// Creates a child token cancelled automatically when `self` is cancelled.
    ///
    /// Cancelling the child does NOT cancel the parent. Dropping an intermediate token does
    /// NOT sever propagation to live descendants, and dead weak entries are pruned in
    /// amortized `O(1)` time so long-lived root tokens do not leak memory.
    #[must_use]
    pub fn child_token(&self) -> Self {
        if self.is_cancelled() {
            return Self {
                inner: CancelInner::new(true, None),
            };
        }
        let mut guard = self.inner.children.lock();
        if self.is_cancelled() {
            return Self {
                inner: CancelInner::new(true, None),
            };
        }
        if guard.entries.len() >= guard.prune_threshold {
            guard.entries.retain(|w| w.strong_count() > 0);
            guard.prune_threshold = (guard.entries.len() * 2).max(INITIAL_PRUNE_THRESHOLD);
        }
        let child = CancelInner::new(false, Some(Arc::clone(&self.inner)));
        guard.entries.push(Arc::downgrade(&child));
        Self { inner: child }
    }

    /// Resolves once this token has been cancelled (immediately if already cancelled).
    ///
    /// Level-triggered and race-free: enables the `Notify` waiter before re-checking
    /// the atomic flag so concurrent `cancel()` calls can never be missed.
    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        let notified = self.inner.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_cancelled() {
            return;
        }
        notified.await;
    }
}

impl fmt::Debug for CancellationToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancellationToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn sticky_level_triggered_cancel_and_child_cascade() {
        let root = CancellationToken::new();
        let child = root.child_token();
        let grandchild = child.child_token();
        let independent = root.child_token();

        // Cancelling a child does not affect the parent or siblings.
        independent.cancel();
        assert!(independent.is_cancelled());
        assert!(!root.is_cancelled());
        assert!(!child.is_cancelled());

        // Already-cancelled await returns immediately.
        independent.cancelled().await;

        let waiter = tokio::spawn({
            let gc = grandchild.clone();
            async move {
                gc.cancelled().await;
            }
        });
        tokio::task::yield_now().await;
        root.cancel();
        root.cancel(); // idempotent

        tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("grandchild was not notified")
            .unwrap();
        assert!(root.is_cancelled());
        assert!(child.is_cancelled());
        assert!(grandchild.is_cancelled());

        // Child spawned after cancel starts already cancelled.
        let late_child = root.child_token();
        assert!(late_child.is_cancelled());
        late_child.cancelled().await;
    }

    #[tokio::test]
    async fn dropped_intermediate_token_still_cancels_grandchildren() {
        let root = CancellationToken::new();
        // Intermediate child is dropped immediately; grandchild must stay linked to root.
        let grandchild = root.child_token().child_token();
        let great_grandchild = grandchild.child_token();

        let waiter = tokio::spawn({
            let gc = grandchild.clone();
            let ggc = great_grandchild.clone();
            async move {
                gc.cancelled().await;
                ggc.cancelled().await;
            }
        });
        tokio::task::yield_now().await;

        root.cancel();
        tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("grandchild was orphaned on intermediate drop")
            .unwrap();
        assert!(grandchild.is_cancelled());
        assert!(great_grandchild.is_cancelled());

        // Dropping all descendants releases intermediate inner nodes with zero cycles.
        let root2 = CancellationToken::new();
        {
            let _gc = root2.child_token().child_token();
            assert_eq!(root2.inner.children.lock().entries.len(), 1);
            assert!(root2.inner.children.lock().entries[0].strong_count() > 0);
        }
        assert_eq!(root2.inner.children.lock().entries[0].strong_count(), 0);
    }

    #[test]
    fn dropped_children_are_pruned_without_leaking() {
        let root = CancellationToken::new();
        for _ in 0..1_000 {
            let _child = root.child_token();
        }
        assert!(root.inner.children.lock().entries.len() <= INITIAL_PRUNE_THRESHOLD);
    }

    #[test]
    fn dropping_deep_child_chain_uses_constant_stack() {
        let root = CancellationToken::new();
        let mut cur = root.child_token();
        for _ in 0..200_000 {
            cur = cur.child_token();
        }
        // Dropping `cur` drops all 200,000 intermediate nodes iteratively without stack overflow
        // (even in optimized `--release` builds).
        drop(cur);
        assert_eq!(root.inner.children.lock().entries[0].strong_count(), 0);
    }

    #[test]
    fn child_token_observes_cancel_under_lock_race() {
        use std::sync::Barrier;

        // Barrier-synchronized lock-held rounds: on every round Thread A holds `children.lock()`
        // across `barrier.wait()` so Thread B immediately passes the unlocked `is_cancelled()`
        // fast path and blocks on `children.lock()`. Thread A then flips `cancelled = true` and
        // releases the lock, exercising the locked re-check in `child_token()`.
        for _ in 0..8 {
            let root = CancellationToken::new();
            let barrier = Arc::new(Barrier::new(2));
            let guard = root.inner.children.lock();

            let root_clone = root.clone();
            let b_clone = Arc::clone(&barrier);
            let handle = std::thread::spawn(move || {
                b_clone.wait();
                root_clone.child_token()
            });

            barrier.wait();
            // Yield + tiny pause so Thread B enters `children.lock()` while `guard` is held.
            for _ in 0..64 {
                std::thread::yield_now();
            }
            std::thread::sleep(Duration::from_millis(2));
            root.inner.cancelled.store(true, Ordering::Release);
            root.inner.notify.notify_waiters();
            drop(guard);

            let child = handle.join().unwrap();
            assert!(
                child.is_cancelled(),
                "child_token missed concurrent cancel between fast check and lock acquisition"
            );
        }

        // Tight barrier-aligned concurrent stress check across `cancel()` + `child_token()`.
        for _ in 0..128 {
            let r = CancellationToken::new();
            let b = Arc::new(Barrier::new(2));
            let r_cancel = r.clone();
            let b1 = Arc::clone(&b);
            let r_child = r.clone();
            let b2 = Arc::clone(&b);
            let t1 = std::thread::spawn(move || {
                b1.wait();
                r_cancel.cancel();
            });
            let t2 = std::thread::spawn(move || {
                b2.wait();
                r_child.child_token()
            });
            t1.join().unwrap();
            let c = t2.join().unwrap();
            assert!(r.is_cancelled());
            assert!(c.is_cancelled());
        }
    }
}
