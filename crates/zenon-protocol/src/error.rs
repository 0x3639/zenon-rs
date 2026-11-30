//! Go-style `error` values for the protocol layer.
//!
//! The protocol, downloader and fetcher pass errors through callbacks
//! (`insertChain`, `rejectPeer`, ...) and classify them with Go's
//! `errors.Is` / `errors.As` across `Unwrap` chains: a chain-insert error may be
//! a `*BatchRejected` whose `Is` matches `downloader.ErrBatchRejected`, an
//! `*ImportDeferredError` that `Is` `downloader.ErrImportDeferred`, a wrapped
//! `chain.ErrCanonicalStateUncertain`, and so on. [`Error`] reproduces that model
//! mechanically:
//!
//! - [`Sentinel`] is `errors.New(...)`: compared by identity (`err == target`).
//! - [`GoError`] is the `error` interface, with optional `Unwrap()` and `Is(target)`.
//! - [`Error::is`] is `errors.Is`, [`Error::find`] is `errors.As`.
//! - [`Error::foreign`] adopts any `std::error::Error` (e.g. `ChainError`,
//!   `VerifierError`) so it can be found again with [`Error::find`].

use std::any::Any;
use std::fmt;
use std::sync::Arc;

/// A sentinel error value (`errors.New`). Compared by address, like Go
/// pointer-identity of `*errorString`.
#[derive(Debug)]
pub struct Sentinel {
    msg: &'static str,
}

impl Sentinel {
    /// Declares a sentinel with message `msg`.
    pub const fn new(msg: &'static str) -> Self {
        Self { msg }
    }

    /// The sentinel message.
    pub fn message(&self) -> &'static str {
        self.msg
    }
}

impl fmt::Display for Sentinel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.msg)
    }
}

/// Go's `error` interface.
pub trait GoError: fmt::Display + fmt::Debug + Send + Sync + 'static {
    /// Downcasting hook for `errors.As`.
    fn as_any(&self) -> &dyn Any;

    /// Go `Unwrap() error`.
    fn unwrap_err(&self) -> Option<&Error> {
        None
    }

    /// Go `Is(target error) bool` for sentinel targets.
    fn is_sentinel(&self, _target: &'static Sentinel) -> bool {
        false
    }
}

/// A Go `error` value (cheaply cloneable, shareable across tasks).
#[derive(Clone)]
pub struct Error(Arc<dyn GoError>);

#[derive(Debug)]
struct SentinelRef(&'static Sentinel);

impl fmt::Display for SentinelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.msg)
    }
}

impl GoError for SentinelRef {
    fn as_any(&self) -> &dyn Any {
        self.0
    }
}

#[derive(Debug)]
struct Message(String);

impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl GoError for Message {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `errors.Wrap(cause, msg)` / `fmt.Errorf("msg: %w", cause)`.
#[derive(Debug)]
struct Wrapped {
    msg: String,
    cause: Error,
}

impl fmt::Display for Wrapped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.msg, self.cause)
    }
}

impl GoError for Wrapped {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn unwrap_err(&self) -> Option<&Error> {
        Some(&self.cause)
    }
}

/// A foreign Rust error adopted as a Go `error`.
#[derive(Debug)]
struct Foreign<E>(E);

impl<E: std::error::Error + Send + Sync + 'static> fmt::Display for Foreign<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl<E: std::error::Error + Send + Sync + 'static> GoError for Foreign<E> {
    fn as_any(&self) -> &dyn Any {
        &self.0
    }
}

impl Error {
    /// Wraps a custom [`GoError`] implementation.
    pub fn new<E: GoError>(err: E) -> Self {
        Self(Arc::new(err))
    }

    /// `return ErrX` for a sentinel.
    pub fn sentinel(s: &'static Sentinel) -> Self {
        Self(Arc::new(SentinelRef(s)))
    }

    /// `errors.New(msg)` / `fmt.Errorf(...)` without `%w`.
    pub fn msg(msg: impl Into<String>) -> Self {
        Self(Arc::new(Message(msg.into())))
    }

    /// `errors.Wrap(cause, msg)`: displays `"msg: cause"` and unwraps to `cause`.
    pub fn wrap(cause: Error, msg: impl Into<String>) -> Self {
        Self(Arc::new(Wrapped {
            msg: msg.into(),
            cause,
        }))
    }

    /// Adopts a foreign Rust error, retrievable with [`Error::find`].
    pub fn foreign<E: std::error::Error + Send + Sync + 'static>(err: E) -> Self {
        Self(Arc::new(Foreign(err)))
    }

    /// The outermost error node.
    pub fn inner(&self) -> &dyn GoError {
        &*self.0
    }

    /// Go `errors.Unwrap(err)`.
    pub fn unwrap_err(&self) -> Option<&Error> {
        self.0.unwrap_err()
    }

    /// Go `errors.Is(err, target)` for a sentinel target.
    pub fn is(&self, target: &'static Sentinel) -> bool {
        let mut cur = Some(self);
        while let Some(e) = cur {
            if let Some(s) = e.0.as_any().downcast_ref::<Sentinel>() {
                if std::ptr::eq(s, target) {
                    return true;
                }
            }
            if e.0.is_sentinel(target) {
                return true;
            }
            cur = e.0.unwrap_err();
        }
        false
    }

    /// Go `errors.As(err, &target)`: the first node in the chain of type `T`.
    pub fn find<T: 'static>(&self) -> Option<&T> {
        let mut cur = Some(self);
        while let Some(e) = cur {
            if let Some(t) = e.0.as_any().downcast_ref::<T>() {
                return Some(t);
            }
            cur = e.0.unwrap_err();
        }
        None
    }

    /// Reports whether two values are the same error instance (Go `err == other`
    /// for pointer-typed errors) or the same sentinel.
    pub fn same(&self, other: &Error) -> bool {
        if Arc::ptr_eq(&self.0, &other.0) {
            return true;
        }
        match (
            self.0.as_any().downcast_ref::<Sentinel>(),
            other.0.as_any().downcast_ref::<Sentinel>(),
        ) {
            (Some(a), Some(b)) => std::ptr::eq(a, b),
            _ => false,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&*self.0, f)
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, f)
    }
}

impl std::error::Error for Error {}

impl From<&'static Sentinel> for Error {
    fn from(s: &'static Sentinel) -> Self {
        Error::sentinel(s)
    }
}

impl From<zenon_chain::ChainError> for Error {
    fn from(e: zenon_chain::ChainError) -> Self {
        Error::foreign(e)
    }
}

impl From<zenon_vm::verifier::VerifierError> for Error {
    fn from(e: zenon_vm::verifier::VerifierError) -> Self {
        Error::foreign(e)
    }
}

impl From<zenon_vm::VmExecError> for Error {
    fn from(e: zenon_vm::VmExecError) -> Self {
        Error::foreign(e)
    }
}

impl From<zenon_p2p::peer_error::P2pError> for Error {
    fn from(e: zenon_p2p::peer_error::P2pError) -> Self {
        Error::foreign(e)
    }
}

/// `Result` alias using the protocol [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

// ---------------------------------------------------------------------------
// Chain-insert batch verdicts and import deferral (Go `protocol/downloader`
// `ErrBatchRejected`, `ErrBatchMisplaced`, `ErrBatchInconclusive`,
// `ErrImportDeferred`, `ImportDeferredError`). Declared here because the chain
// bridge, downloader and fetcher all share them; `crate::downloader` re-exports
// them under their Go package path.
// ---------------------------------------------------------------------------

/// The batch fails for a reason its hashes alone decide: two of them at
/// consecutive heights do not chain. The session peer is dropped.
pub static ERR_BATCH_REJECTED: Sentinel = Sentinel::new("batch rejected");

/// The batch is sound in itself and does not fit the local chain. The session
/// peer is dropped only if the local chain has not moved since the session
/// looked for the common ancestor.
pub static ERR_BATCH_MISPLACED: Sentinel = Sentinel::new("batch misplaced");

/// The batch fails for a reason its hashes do not decide (too short to act on).
/// Nobody is dropped.
pub static ERR_BATCH_INCONCLUSIVE: Sentinel = Sentinel::new("batch inconclusive");

/// Chain import deferred a momentum locally (e.g. a per-receive historical
/// reconstruction cooldown) rather than rejecting the peer's bytes. The peer is
/// not dropped or quarantined, and the downloader retries after `retry_after`.
pub static ERR_IMPORT_DEFERRED: Sentinel = Sentinel::new("import deferred");

/// A local import deferral with the time at which the caller may retry
/// (`downloader.ImportDeferredError`). `errors.Is` matches [`ERR_IMPORT_DEFERRED`].
#[derive(Debug, Clone)]
pub struct ImportDeferredError {
    pub retry_after: tokio::time::Instant,
    pub cause: Option<Error>,
}

impl fmt::Display for ImportDeferredError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.cause {
            Some(c) => fmt::Display::fmt(c, f),
            None => f.write_str(ERR_IMPORT_DEFERRED.message()),
        }
    }
}

impl GoError for ImportDeferredError {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn unwrap_err(&self) -> Option<&Error> {
        self.cause.as_ref()
    }

    fn is_sentinel(&self, target: &'static Sentinel) -> bool {
        std::ptr::eq(target, &ERR_IMPORT_DEFERRED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static ERR_A: Sentinel = Sentinel::new("a");
    static ERR_B: Sentinel = Sentinel::new("a");

    #[derive(Debug)]
    struct Verdict {
        verdict: &'static Sentinel,
        cause: Error,
    }

    impl fmt::Display for Verdict {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "{}", self.cause)
        }
    }

    impl GoError for Verdict {
        fn as_any(&self) -> &dyn Any {
            self
        }
        fn unwrap_err(&self) -> Option<&Error> {
            Some(&self.cause)
        }
        fn is_sentinel(&self, target: &'static Sentinel) -> bool {
            std::ptr::eq(self.verdict, target)
        }
    }

    #[test]
    fn sentinel_identity_not_message() {
        let e = Error::sentinel(&ERR_A);
        assert!(e.is(&ERR_A));
        assert!(!e.is(&ERR_B));
        assert_eq!(e.to_string(), "a");
    }

    #[test]
    fn wrap_and_custom_is() {
        let base = Error::msg("boom");
        let v = Error::new(Verdict {
            verdict: &ERR_B,
            cause: base,
        });
        let w = Error::wrap(v, "outer");
        assert_eq!(w.to_string(), "outer: boom");
        assert!(w.is(&ERR_B));
        assert!(!w.is(&ERR_A));
        assert!(w.find::<Verdict>().is_some());
        let wrapped_sentinel = Error::wrap(Error::sentinel(&ERR_A), "x");
        assert!(wrapped_sentinel.is(&ERR_A));
    }

    #[test]
    fn foreign_find() {
        let e = Error::wrap(Error::foreign(std::fmt::Error), "ctx");
        assert!(e.find::<std::fmt::Error>().is_some());
    }
}
