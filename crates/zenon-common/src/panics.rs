//! The panics that are recovered. go-zenon-v1 recovers them in a few places, and any other one ends
//! the process. Here the runtime and every join catch them all, long before anybody asks how a task
//! ended. So the places that recover say so while they run, and the hook of
//! [`crate::logs::log_panics`] takes every other panic for the end of the node.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::future::Future;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::task::JoinError;

/// What a panic leaves behind.
pub type PanicPayload = Box<dyn Any + Send>;

thread_local! {
    /// Whether this thread is inside of [`recover`].
    static RECOVERS: Cell<bool> = const { Cell::new(false) };
}

/// Runs `f` where go-zenon-v1 has a `recover`, and returns its panic instead of ending the node.
/// That holds for this thread only: see [`recover_blocking`] for another one.
pub fn recover<R>(f: impl FnOnce() -> R) -> Result<R, PanicPayload> {
    struct Before(bool);
    impl Drop for Before {
        fn drop(&mut self) {
            RECOVERS.set(self.0);
        }
    }
    let _before = Before(RECOVERS.replace(true));
    catch_unwind(AssertUnwindSafe(f))
}

/// Whether a panic on this thread would end in [`recover`] now.
#[must_use]
pub fn is_recovered() -> bool {
    RECOVERS.get()
}

/// Runs `f`, a part of what [`recover`] or [`Recover`] run here, on a thread that may block. If it
/// panics, so does this, which no hook sees.
pub async fn recover_blocking<R: Send + 'static>(
    f: impl FnOnce() -> R + Send + 'static,
) -> Result<R, JoinError> {
    let done = tokio::task::spawn_blocking(move || recover(f)).await?;
    Ok(done.unwrap_or_else(|panic| resume_unwind(panic)))
}

/// [`recover`] for a future: around each poll, as other tasks use the thread in between.
pub struct Recover<F>(pub F);

impl<F: Future + Unpin> Future for Recover<F> {
    type Output = Result<F::Output, PanicPayload>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match recover(|| Pin::new(&mut self.0).poll(cx)) {
            Ok(poll) => poll.map(Ok),
            Err(panic) => Poll::Ready(Err(panic)),
        }
    }
}

/// Returns the panic of a future that ends the node nevertheless, for what has to be done after it.
pub struct Catch<F>(pub F);

impl<F: Future + Unpin> Future for Catch<F> {
    type Output = Result<F::Output, PanicPayload>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match catch_unwind(AssertUnwindSafe(|| Pin::new(&mut self.0).poll(cx))) {
            Ok(poll) => poll.map(Ok),
            Err(panic) => Poll::Ready(Err(panic)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::pin::pin;

    use super::*;

    #[test]
    fn a_panic_is_recovered_only_inside() {
        assert!(!is_recovered());
        assert!(recover(is_recovered).unwrap());
        let nested = recover(|| {
            assert!(recover(|| panic!("inner")).is_err());
            // The outer one goes on after the inner one.
            assert!(is_recovered());
            assert!(!std::thread::spawn(is_recovered).join().unwrap());
            panic!("outer")
        });
        assert_eq!(nested.unwrap_err().downcast_ref(), Some(&"outer"));
        assert!(!is_recovered());
    }

    #[test]
    fn a_future_is_recovered_only_while_it_runs() {
        let mut polls = 0;
        let mut task = pin!(Recover(poll_fn(|_| {
            assert!(is_recovered());
            polls += 1;
            match polls {
                1 => Poll::Pending,
                2 => Poll::Ready(7),
                _ => panic!("again"),
            }
        })));
        let cx = &mut Context::from_waker(std::task::Waker::noop());
        assert!(task.as_mut().poll(cx).is_pending());
        assert!(!is_recovered());
        assert!(matches!(task.as_mut().poll(cx), Poll::Ready(Ok(7))));
        assert!(matches!(task.as_mut().poll(cx), Poll::Ready(Err(_))));
        assert!(!is_recovered());
    }
}
