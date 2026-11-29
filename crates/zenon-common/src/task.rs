//! Cooperatively cancellable background task primitive.
//!
//! 1:1 port of Go `common/task.go` following `OWNERSHIP.tsv` line 2:
//! `Arc<Task>` with `CancellationToken` + `parking_lot::Mutex<TaskState>` + join handle.
//! Lock `state` only to check/set finished state or take the join handle; never hold across
//! `.await` or blocking join. Unrecovered task panics are logged with stack traces
//! (`errors::log_panic_payload`) and propagated via `std::panic::resume_unwind` on
//! `wait`/`wait_blocking` (matching Go unrecovered goroutine panic visibility).

use std::any::Any;
use std::future::Future;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use parking_lot::{Condvar, Mutex};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::errors::log_panic_payload;

type PanicPayload = Box<dyn Any + Send + 'static>;

/// Action-side cooperative cancellation handle, matching Go's `common.TaskResolver`.
#[derive(Debug, Clone)]
pub struct TaskResolver {
    cancel: CancellationToken,
}

impl TaskResolver {
    /// Returns `true` once [`Task::force_stop`] has been requested.
    pub fn should_stop(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Resolves when [`Task::force_stop`] is called.
    pub async fn cancelled(&self) {
        self.cancel.cancelled().await;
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

/// Safe `Pin<Box<F>>` future wrapper catching any panic raised during polling without `unsafe`.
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
///
/// Mirrors Go's `common.Task`: `wait` / `wait_blocking` waits until the action returns
/// (re-throwing any unrecovered task panic via `std::panic::resume_unwind`),
/// `finished_token` signals completion for `tokio::select!`, and `force_stop` triggers
/// cooperative cancellation idempotently from any thread. Dropping the last caller handle
/// cancels the task via [`Drop`] without being self-retained by the worker.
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
        let cancel = CancellationToken::new();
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

    /// Spawns an asynchronous action on the current Tokio runtime.
    pub fn spawn_async<F, Fut>(action: F) -> Arc<Self>
    where
        F: FnOnce(TaskResolver) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let cancel = CancellationToken::new();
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

    /// Returns a [`CancellationToken`] that is cancelled when the action finishes,
    /// for use in `tokio::select!` (analogous to Go's `Finished() chan struct{}`).
    pub fn finished_token(&self) -> CancellationToken {
        self.shared.finished.clone()
    }

    /// Asynchronously waits until the task finishes, joins its underlying handle, and
    /// propagates any unrecovered panic payload via `std::panic::resume_unwind`.
    pub async fn wait(&self) {
        self.shared.finished.cancelled().await;
        let handle = self.shared.state.lock().handle.take();
        if let Some(h) = handle {
            match h {
                TaskHandle::Tokio(jh) => {
                    if let Err(join_err) = jh.await {
                        if join_err.is_panic() {
                            let payload = join_err.into_panic();
                            log_panic_payload(&*payload);
                            resume_unwind(payload);
                        }
                    }
                }
                TaskHandle::Thread(th) => {
                    if let Ok(Err(payload)) = tokio::task::spawn_blocking(move || th.join()).await {
                        resume_unwind(payload);
                    }
                }
            }
        }
        if let Some(payload) = self.shared.take_panic() {
            resume_unwind(payload);
        }
    }

    /// Synchronously blocks the calling thread until the task finishes and propagates any
    /// unrecovered panic payload via `std::panic::resume_unwind`.
    pub fn wait_blocking(&self) {
        let mut st = self.shared.state.lock();
        while !st.finished {
            self.shared.condvar.wait(&mut st);
        }
        let handle = st.handle.take();
        let panic_payload = st.panic_payload.take();
        drop(st);
        if let Some(TaskHandle::Thread(th)) = handle {
            if let Err(payload) = th.join() {
                resume_unwind(payload);
            }
        }
        if let Some(payload) = panic_payload {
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
        // When the worker is a plain OS thread (spawned outside a Tokio runtime),
        // join it cleanly on drop so the background thread terminates before returning.
        // Never resume_unwind inside Drop (would double-panic/abort if already unwinding).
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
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
        // ForceStop is idempotent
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

        // Dropping the last caller handle must invoke Task::drop, cancel the worker, and join.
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

        // Dropping the caller handle must cancel the async worker without self-retention.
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
}
