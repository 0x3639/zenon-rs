//! Cooperatively cancellable background tasks (`Task`, `TaskResolver`) and structured
//! lifetime management (`TaskGroup`).
//!
//! Uses [`crate::cancel::CancellationToken`] and [`crate::sync::{Mutex, Condvar}`] with
//! zero `parking_lot` or `tokio-util` dependencies.

#![forbid(unsafe_code)]

use std::any::Any;
use std::future::Future;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};

use tokio::task::JoinHandle;

use crate::cancel::CancellationToken;
use crate::errors::log_panic_payload;
use crate::sync::{Condvar, Mutex};

type PanicPayload = Box<dyn Any + Send + 'static>;

/// Action-side cooperative cancellation handle, matching Go's `common.TaskResolver`.
#[derive(Debug, Clone)]
pub struct TaskResolver {
    cancel: CancellationToken,
}

impl TaskResolver {
    /// Returns `true` once cancellation has been requested.
    pub fn should_stop(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Resolves when cancellation is requested.
    pub async fn cancelled(&self) {
        self.cancel.cancelled().await;
    }

    /// Returns a clone of the underlying [`CancellationToken`].
    pub fn token(&self) -> CancellationToken {
        self.cancel.clone()
    }
}

enum TaskHandle {
    Tokio(JoinHandle<()>),
    Thread(std::thread::JoinHandle<()>),
}

struct TaskState {
    finished: bool,
    handle: Option<TaskHandle>,
    panic_payload: Option<PanicPayload>,
}

struct TaskShared {
    finished: CancellationToken,
    state: Mutex<TaskState>,
    condvar: Condvar,
}

impl TaskShared {
    fn mark_finished(&self) {
        {
            let mut st = self.state.lock();
            st.finished = true;
        }
        self.finished.cancel();
        self.condvar.notify_all();
    }

    fn record_panic(&self, payload: PanicPayload) {
        log_panic_payload(&*payload);
        self.state.lock().panic_payload = Some(payload);
    }

    fn take_panic(&self) -> Option<PanicPayload> {
        self.state.lock().panic_payload.take()
    }
}

struct CatchUnwindFuture<F>(Pin<Box<F>>);

impl<F: Future<Output = ()>> Future for CatchUnwindFuture<F> {
    type Output = Result<(), PanicPayload>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match catch_unwind(AssertUnwindSafe(|| self.0.as_mut().poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(())) => Poll::Ready(Ok(())),
            Err(payload) => Poll::Ready(Err(payload)),
        }
    }
}

/// Caller-side handle to a cooperatively cancellable background task.
pub struct Task {
    cancel: CancellationToken,
    shared: Arc<TaskShared>,
}

impl std::fmt::Debug for Task {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Task")
            .field("cancelled", &self.cancel.is_cancelled())
            .field("finished", &self.is_finished())
            .finish()
    }
}

impl Task {
    /// Spawns a synchronous action on a background worker thread (via
    /// `tokio::task::spawn_blocking` when inside a Tokio runtime, or `std::thread::spawn`
    /// otherwise).
    pub fn spawn_blocking<F>(action: F) -> Arc<Self>
    where
        F: FnOnce(TaskResolver) + Send + 'static,
    {
        Self::spawn_blocking_with_token(CancellationToken::new(), action)
    }

    fn spawn_blocking_with_token<F>(cancel: CancellationToken, action: F) -> Arc<Self>
    where
        F: FnOnce(TaskResolver) + Send + 'static,
    {
        let shared = Arc::new(TaskShared {
            finished: CancellationToken::new(),
            state: Mutex::new(TaskState {
                finished: false,
                handle: None,
                panic_payload: None,
            }),
            condvar: Condvar::new(),
        });

        let resolver = TaskResolver {
            cancel: cancel.clone(),
        };
        let shared_worker = Arc::clone(&shared);
        let body = move || {
            let _guard = FinishGuard(Arc::clone(&shared_worker));
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| action(resolver))) {
                shared_worker.record_panic(payload);
            }
        };

        let handle = if let Ok(rt) = tokio::runtime::Handle::try_current() {
            TaskHandle::Tokio(rt.spawn_blocking(body))
        } else {
            TaskHandle::Thread(std::thread::spawn(body))
        };

        {
            let mut st = shared.state.lock();
            st.handle = Some(handle);
        }

        Arc::new(Self { cancel, shared })
    }

    /// Spawns an explicit named OS thread (`std::thread::Builder`).
    pub fn spawn_os_thread<F>(
        name: impl Into<String>,
        cancel: CancellationToken,
        action: F,
    ) -> std::io::Result<Arc<Self>>
    where
        F: FnOnce(TaskResolver) + Send + 'static,
    {
        let shared = Arc::new(TaskShared {
            finished: CancellationToken::new(),
            state: Mutex::new(TaskState {
                finished: false,
                handle: None,
                panic_payload: None,
            }),
            condvar: Condvar::new(),
        });

        let resolver = TaskResolver {
            cancel: cancel.clone(),
        };
        let shared_worker = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let _guard = FinishGuard(Arc::clone(&shared_worker));
                if let Err(payload) = catch_unwind(AssertUnwindSafe(|| action(resolver))) {
                    shared_worker.record_panic(payload);
                }
            })?;

        {
            let mut st = shared.state.lock();
            st.handle = Some(TaskHandle::Thread(thread));
        }

        Ok(Arc::new(Self { cancel, shared }))
    }

    /// Spawns an asynchronous action on the current Tokio runtime.
    pub fn spawn_async<F, Fut>(action: F) -> Arc<Self>
    where
        F: FnOnce(TaskResolver) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self::spawn_async_with_token(CancellationToken::new(), action)
    }

    fn spawn_async_with_token<F, Fut>(cancel: CancellationToken, action: F) -> Arc<Self>
    where
        F: FnOnce(TaskResolver) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let shared = Arc::new(TaskShared {
            finished: CancellationToken::new(),
            state: Mutex::new(TaskState {
                finished: false,
                handle: None,
                panic_payload: None,
            }),
            condvar: Condvar::new(),
        });

        let resolver = TaskResolver {
            cancel: cancel.clone(),
        };
        let shared_worker = Arc::clone(&shared);
        let handle = tokio::spawn(async move {
            let _guard = FinishGuard(Arc::clone(&shared_worker));
            let fut = match catch_unwind(AssertUnwindSafe(|| action(resolver))) {
                Ok(f) => f,
                Err(payload) => {
                    shared_worker.record_panic(payload);
                    return;
                }
            };
            if let Err(payload) = CatchUnwindFuture(Box::pin(fut)).await {
                shared_worker.record_panic(payload);
            }
        });

        {
            let mut st = shared.state.lock();
            st.handle = Some(TaskHandle::Tokio(handle));
        }

        Arc::new(Self { cancel, shared })
    }

    /// Requests cooperative cancellation. Idempotent and safe from any thread.
    pub fn force_stop(&self) {
        self.cancel.cancel();
    }

    /// Returns `true` once the task action has returned.
    pub fn is_finished(&self) -> bool {
        self.shared.finished.is_cancelled()
    }

    /// Returns a [`CancellationToken`] that is cancelled when the action finishes.
    pub fn finished_token(&self) -> CancellationToken {
        self.shared.finished.clone()
    }

    /// Asynchronously waits until the task finishes and joins its underlying handle, returning
    /// any unrecovered panic payload instead of immediately unwinding.
    async fn wait_collecting_panic(&self) -> Option<PanicPayload> {
        self.shared.finished.cancelled().await;
        let handle = self.shared.state.lock().handle.take();
        let mut collected = None;
        if let Some(h) = handle {
            match h {
                TaskHandle::Tokio(jh) => {
                    if let Err(join_err) = jh.await {
                        if join_err.is_panic() {
                            let payload = join_err.into_panic();
                            log_panic_payload(&*payload);
                            collected = Some(payload);
                        }
                    }
                }
                TaskHandle::Thread(th) => {
                    if let Ok(Err(payload)) = tokio::task::spawn_blocking(move || th.join()).await {
                        collected = Some(payload);
                    }
                }
            }
        }
        collected.or_else(|| self.shared.take_panic())
    }

    /// Asynchronously waits until the task finishes, joins its underlying handle, and
    /// propagates any unrecovered panic payload via `std::panic::resume_unwind`.
    pub async fn wait(&self) {
        if let Some(payload) = self.wait_collecting_panic().await {
            resume_unwind(payload);
        }
    }

    /// Synchronously blocks until the task finishes and joins its thread handle, returning
    /// any unrecovered panic payload instead of immediately unwinding.
    fn wait_blocking_collecting_panic(&self) -> Option<PanicPayload> {
        let mut st = self.shared.state.lock();
        while !st.finished {
            self.shared.condvar.wait(&mut st);
        }
        let handle = st.handle.take();
        let panic_payload = st.panic_payload.take();
        drop(st);
        let mut collected = None;
        if let Some(TaskHandle::Thread(th)) = handle {
            if let Err(payload) = th.join() {
                collected = Some(payload);
            }
        }
        collected.or(panic_payload)
    }

    /// Synchronously blocks the calling thread until the task finishes and propagates any
    /// unrecovered panic payload via `std::panic::resume_unwind`.
    pub fn wait_blocking(&self) {
        if let Some(payload) = self.wait_blocking_collecting_panic() {
            resume_unwind(payload);
        }
    }

    /// Requests cancellation and asynchronously waits for completion.
    pub async fn stop(&self) {
        self.force_stop();
        self.wait().await;
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        self.cancel.cancel();
        let handle = self.shared.state.lock().handle.take();
        if let Some(TaskHandle::Thread(th)) = handle {
            let _ = th.join();
        }
    }
}

struct FinishGuard(Arc<TaskShared>);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.0.mark_finished();
    }
}

struct ActiveCountGuard(Arc<AtomicUsize>);

impl Drop for ActiveCountGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Structured lifecycle manager for node async tasks and dedicated OS worker threads.
///
/// Tracks every spawned task under a shared root [`CancellationToken`] and guarantees
/// deterministic [`TaskGroup::cancel_and_join_all`] shutdown before storage closes.
/// Preserves the first worker panic payload even if finished tasks are opportunistically
/// pruned by later spawns before joining.
pub struct TaskGroup {
    root_cancel: CancellationToken,
    tasks: Mutex<Vec<Arc<Task>>>,
    active: Arc<AtomicUsize>,
    first_panic: Mutex<Option<PanicPayload>>,
}

impl std::fmt::Debug for TaskGroup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskGroup")
            .field("cancelled", &self.root_cancel.is_cancelled())
            .field("active_count", &self.active_count())
            .field("tracked_tasks", &self.tasks.lock().len())
            .field("has_panic", &self.first_panic.lock().is_some())
            .finish()
    }
}

impl Default for TaskGroup {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskGroup {
    /// Creates an empty `TaskGroup` with a fresh root cancellation token.
    #[must_use]
    pub fn new() -> Self {
        Self {
            root_cancel: CancellationToken::new(),
            tasks: Mutex::new(Vec::new()),
            active: Arc::new(AtomicUsize::new(0)),
            first_panic: Mutex::new(None),
        }
    }

    fn save_panic(&self, payload: PanicPayload) {
        let mut slot = self.first_panic.lock();
        if slot.is_none() {
            *slot = Some(payload);
        }
    }

    fn prune_finished_preserving_panics(&self, tasks: &mut Vec<Arc<Task>>) {
        tasks.retain(|t| {
            // Only prune once the task has finished AND the group holds the sole `Arc`
            // reference; if a caller retained its handle, keep the task so `t.wait()` /
            // `t.wait_blocking()` still observes and consumes any panic payload.
            if !t.is_finished() || Arc::strong_count(t) > 1 {
                return true;
            }
            if let Some(payload) = t.shared.take_panic() {
                self.save_panic(payload);
            }
            false
        });
    }

    /// Returns a child cancellation token linked to this group's root token.
    #[must_use]
    pub fn child_token(&self) -> CancellationToken {
        self.root_cancel.child_token()
    }

    /// Returns the root cancellation token.
    #[must_use]
    pub fn token(&self) -> CancellationToken {
        self.root_cancel.clone()
    }

    /// Returns the number of currently running tasks/threads in this group.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    /// Spawns a tracked asynchronous task on the current Tokio runtime.
    pub fn spawn_async<F, Fut>(&self, action: F) -> Arc<Task>
    where
        F: FnOnce(TaskResolver) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let token = self.root_cancel.child_token();
        let active = Arc::clone(&self.active);
        active.fetch_add(1, Ordering::AcqRel);
        let task = Task::spawn_async_with_token(token, move |resolver| async move {
            let _guard = ActiveCountGuard(active);
            action(resolver).await;
        });
        let mut tasks = self.tasks.lock();
        self.prune_finished_preserving_panics(&mut tasks);
        tasks.push(Arc::clone(&task));
        task
    }

    /// Spawns a tracked named OS worker thread (`std::thread::Builder`).
    pub fn spawn_os_thread<F>(
        &self,
        name: impl Into<String>,
        action: F,
    ) -> std::io::Result<Arc<Task>>
    where
        F: FnOnce(TaskResolver) + Send + 'static,
    {
        let token = self.root_cancel.child_token();
        let active = Arc::clone(&self.active);
        active.fetch_add(1, Ordering::AcqRel);
        let task = match Task::spawn_os_thread(name, token, move |resolver| {
            let _guard = ActiveCountGuard(active);
            action(resolver);
        }) {
            Ok(t) => t,
            Err(err) => {
                self.active.fetch_sub(1, Ordering::AcqRel);
                return Err(err);
            }
        };
        let mut tasks = self.tasks.lock();
        self.prune_finished_preserving_panics(&mut tasks);
        tasks.push(Arc::clone(&task));
        Ok(task)
    }

    /// Cancels every task in the group, awaits deterministic completion of all handles,
    /// and re-raises the first recorded worker panic (including any panicked task pruned
    /// by subsequent spawns).
    pub async fn cancel_and_join_all(&self) {
        self.root_cancel.cancel();
        let tasks = {
            let mut guard = self.tasks.lock();
            std::mem::take(&mut *guard)
        };
        for task in tasks {
            if let Some(payload) = task.wait_collecting_panic().await {
                self.save_panic(payload);
            }
        }
        if let Some(payload) = self.first_panic.lock().take() {
            resume_unwind(payload);
        }
    }

    /// Cancels every task in the group, synchronously joins all OS-thread tasks, and
    /// re-raises the first recorded worker panic (including any panicked task pruned by
    /// subsequent spawns).
    pub fn cancel_and_join_all_blocking(&self) {
        self.root_cancel.cancel();
        let tasks = {
            let mut guard = self.tasks.lock();
            std::mem::take(&mut *guard)
        };
        for task in tasks {
            if let Some(payload) = task.wait_blocking_collecting_panic() {
                self.save_panic(payload);
            }
        }
        if let Some(payload) = self.first_panic.lock().take() {
            resume_unwind(payload);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use crate::errors::format_panic_payload;

    #[test]
    fn blocking_task_cooperative_stop() {
        let started = Arc::new(AtomicBool::new(false));
        let started_clone = Arc::clone(&started);
        let task = Task::spawn_blocking(move |resolver| {
            started_clone.store(true, Ordering::Release);
            while !resolver.should_stop() {
                std::thread::sleep(Duration::from_millis(5));
            }
        });

        while !started.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!task.is_finished());
        task.force_stop();
        task.force_stop();
        task.wait_blocking();
        assert!(task.is_finished());
    }

    #[tokio::test]
    async fn async_task_stop_and_finished_token() {
        let task = Task::spawn_async(|resolver| async move {
            resolver.cancelled().await;
        });

        assert!(!task.is_finished());
        let done = task.finished_token();
        task.force_stop();
        done.cancelled().await;
        task.wait().await;
        assert!(task.is_finished());
    }

    #[test]
    fn drop_cancels_and_joins_running_blocking_task() {
        let started = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(AtomicBool::new(false));
        let s = Arc::clone(&started);
        let e = Arc::clone(&exited);

        let task = Task::spawn_blocking(move |resolver| {
            s.store(true, Ordering::Release);
            while !resolver.should_stop() {
                std::thread::sleep(Duration::from_millis(5));
            }
            e.store(true, Ordering::Release);
        });
        let done = task.finished_token();

        while !started.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!done.is_cancelled());

        drop(task);
        assert!(exited.load(Ordering::Acquire));
        assert!(done.is_cancelled());
    }

    #[tokio::test]
    async fn drop_cancels_and_terminates_running_async_task() {
        let started = Arc::new(tokio::sync::Notify::new());
        let exited = Arc::new(AtomicBool::new(false));
        let s = Arc::clone(&started);
        let e = Arc::clone(&exited);

        let task = Task::spawn_async(move |resolver| async move {
            s.notify_one();
            resolver.cancelled().await;
            e.store(true, Ordering::Release);
        });
        let done = task.finished_token();

        started.notified().await;
        assert!(!done.is_cancelled());

        drop(task);
        tokio::time::timeout(Duration::from_secs(2), done.cancelled())
            .await
            .expect("async task did not terminate on Task drop");
        assert!(exited.load(Ordering::Acquire));
    }

    #[test]
    fn blocking_task_panic_propagates_on_wait_blocking() {
        let task = Task::spawn_blocking(|_| {
            panic!("blocking-worker-boom");
        });
        let err = catch_unwind(AssertUnwindSafe(|| {
            task.wait_blocking();
        }))
        .expect_err("wait_blocking must propagate worker panic");
        assert_eq!(format_panic_payload(&*err), "blocking-worker-boom");
        assert!(task.is_finished());
    }

    #[tokio::test]
    async fn async_task_panic_propagates_on_wait() {
        let task = Task::spawn_async(|_| async {
            tokio::task::yield_now().await;
            panic!("async-worker-boom");
        });
        let handle = tokio::spawn(async move {
            task.wait().await;
        });
        let join_err = handle
            .await
            .expect_err("wait() must propagate async worker panic");
        assert!(join_err.is_panic());
        assert_eq!(
            format_panic_payload(&*join_err.into_panic()),
            "async-worker-boom"
        );
    }

    #[tokio::test]
    async fn blocking_task_inside_tokio_panic_propagates_on_wait() {
        let task = Task::spawn_blocking(|_| {
            panic!("tokio-blocking-boom");
        });
        let handle = tokio::spawn(async move {
            task.wait().await;
        });
        let join_err = handle
            .await
            .expect_err("wait() must propagate tokio spawn_blocking panic");
        assert!(join_err.is_panic());
        assert_eq!(
            format_panic_payload(&*join_err.into_panic()),
            "tokio-blocking-boom"
        );
    }

    #[tokio::test]
    async fn task_group_cancels_and_joins_async_and_os_threads() {
        let group = TaskGroup::new();
        let async_done = Arc::new(AtomicBool::new(false));
        let thread_done = Arc::new(AtomicBool::new(false));

        let ad = Arc::clone(&async_done);
        group.spawn_async(move |r| async move {
            r.cancelled().await;
            ad.store(true, Ordering::Release);
        });

        let td = Arc::clone(&thread_done);
        group
            .spawn_os_thread("test-worker", move |r| {
                while !r.should_stop() {
                    std::thread::sleep(Duration::from_millis(2));
                }
                td.store(true, Ordering::Release);
            })
            .unwrap();

        assert_eq!(group.active_count(), 2);
        group.cancel_and_join_all().await;
        assert_eq!(group.active_count(), 0);
        assert!(async_done.load(Ordering::Acquire));
        assert!(thread_done.load(Ordering::Acquire));

        // Opportunistic pruning drops finished task handles on subsequent spawns.
        let group2 = TaskGroup::new();
        for _ in 0..8 {
            let t = group2.spawn_async(|_| async {});
            t.wait().await;
        }
        let final_t = group2.spawn_async(|_| async {});
        final_t.wait().await;
        assert!(group2.tasks.lock().len() <= 2);
    }

    #[tokio::test]
    async fn task_group_preserves_async_panic_across_subsequent_spawns() {
        let group = Arc::new(TaskGroup::new());
        let panicking = group.spawn_async(|_| async {
            panic!("async-pruned-boom");
        });
        panicking.finished_token().cancelled().await;
        drop(panicking);

        // Spawning another task triggers opportunistic pruning of the finished panicking task.
        let survivor_done = Arc::new(AtomicBool::new(false));
        let sd = Arc::clone(&survivor_done);
        group.spawn_async(move |r| async move {
            r.cancelled().await;
            sd.store(true, Ordering::Release);
        });

        let g = Arc::clone(&group);
        let join_err = tokio::spawn(async move {
            g.cancel_and_join_all().await;
        })
        .await
        .expect_err("cancel_and_join_all must re-raise panic from pruned async task");
        assert!(join_err.is_panic());
        assert_eq!(
            format_panic_payload(&*join_err.into_panic()),
            "async-pruned-boom"
        );
        assert!(
            survivor_done.load(Ordering::Acquire),
            "remaining tasks must still be joined before unwinding"
        );
    }

    #[test]
    fn task_group_preserves_os_thread_panic_across_subsequent_spawns() {
        let group = TaskGroup::new();
        let panicking = group
            .spawn_os_thread("panic-worker", |_| {
                panic!("thread-pruned-boom");
            })
            .unwrap();
        while !panicking.is_finished() {
            std::thread::sleep(Duration::from_millis(2));
        }
        drop(panicking);

        // Subsequent spawn prunes the finished panicked thread handle.
        let survivor_done = Arc::new(AtomicBool::new(false));
        let sd = Arc::clone(&survivor_done);
        group
            .spawn_os_thread("survivor-worker", move |r| {
                while !r.should_stop() {
                    std::thread::sleep(Duration::from_millis(2));
                }
                sd.store(true, Ordering::Release);
            })
            .unwrap();

        let err = catch_unwind(AssertUnwindSafe(|| {
            group.cancel_and_join_all_blocking();
        }))
        .expect_err("cancel_and_join_all_blocking must re-raise panic from pruned OS thread");
        assert_eq!(format_panic_payload(&*err), "thread-pruned-boom");
        assert!(
            survivor_done.load(Ordering::Acquire),
            "remaining OS thread must still be joined before unwinding"
        );
    }

    #[tokio::test]
    async fn held_async_handle_retains_panic_across_sibling_spawn_without_double_raise() {
        let group = TaskGroup::new();
        let held = group.spawn_async(|_| async {
            panic!("held-async-boom");
        });
        held.finished_token().cancelled().await;

        // Spawn an unrelated task while caller still holds `held`: pruning MUST NOT steal
        // `held`'s panic payload.
        let sibling = group.spawn_async(|_| async {});
        sibling.wait().await;

        let join_err = tokio::spawn({
            let h = Arc::clone(&held);
            async move {
                h.wait().await;
            }
        })
        .await
        .expect_err("held handle wait() must still panic");
        assert!(join_err.is_panic());
        assert_eq!(
            format_panic_payload(&*join_err.into_panic()),
            "held-async-boom"
        );

        // Once consumed by `held.wait()`, `cancel_and_join_all` MUST NOT re-raise it.
        group.cancel_and_join_all().await;
    }

    #[test]
    fn held_os_thread_handle_retains_panic_across_sibling_spawn_without_double_raise() {
        let group = TaskGroup::new();
        let held = group
            .spawn_os_thread("held-panic-worker", |_| {
                panic!("held-thread-boom");
            })
            .unwrap();
        while !held.is_finished() {
            std::thread::sleep(Duration::from_millis(2));
        }

        // Spawn an unrelated OS thread while caller still holds `held`.
        let sibling = group
            .spawn_os_thread("held-sibling-worker", |_| {})
            .unwrap();
        sibling.wait_blocking();

        let err = catch_unwind(AssertUnwindSafe(|| {
            held.wait_blocking();
        }))
        .expect_err("held handle wait_blocking() must still panic");
        assert_eq!(format_panic_payload(&*err), "held-thread-boom");

        // Once consumed by `held.wait_blocking()`, `cancel_and_join_all_blocking` MUST NOT re-raise it.
        group.cancel_and_join_all_blocking();
    }
}
