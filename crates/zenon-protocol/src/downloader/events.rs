//! Downloader event types retained from the upstream go-ethereum downloader
//! (`protocol/downloader/events.go`). Nothing in go-zenon emits or consumes
//! them.

use crate::error::Error;

/// Signals that a synchronisation run finished successfully (`DoneEvent`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DoneEvent;

/// Signals that a synchronisation run has started (`StartEvent`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StartEvent;

/// Signals that a synchronisation run failed, carrying the error that ended it
/// (`FailedEvent`).
#[derive(Debug, Clone)]
pub struct FailedEvent {
    pub err: Error,
}
