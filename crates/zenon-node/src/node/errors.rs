//! Node lifecycle and file-lock error types (`node/errors.go`).

use std::io;

/// Errors returned by [`crate::node`] lifecycle and configuration operations.
#[derive(Debug, thiserror::Error)]
pub enum NodeError {
    /// Returned when the data directory is already locked by another running node instance
    /// (`node.ErrDataDirUsed`).
    #[error("dataDir already used by another process")]
    DataDirUsed,

    /// Returned when an operation requires the wallet or Zenon core while the node is stopped
    /// (`node.ErrNodeStopped`).
    #[error("node not started")]
    NodeStopped,

    /// Returned when starting a node that is already running.
    #[error("node already running")]
    NodeRunning,

    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    #[error(transparent)]
    Zenon(#[from] crate::zenon::ZenonError),

    #[error("{0}")]
    Other(String),

    /// Joined error from multiple subsystems failing during [`crate::node::Node::stop`]
    /// (matching Go `errors.Join`).
    #[error("{}", format_multiple(.0))]
    Multiple(Vec<NodeError>),
}

fn format_multiple(errs: &[NodeError]) -> String {
    errs.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

impl NodeError {
    /// Joins zero, one, or more [`NodeError`] values (matching Go `errors.Join`).
    pub fn join(mut errs: Vec<NodeError>) -> Option<NodeError> {
        match errs.len() {
            0 => None,
            1 => errs.pop(),
            _ => Some(NodeError::Multiple(errs)),
        }
    }

    /// Returns `true` if `self` is or contains [`NodeError::NodeStopped`].
    pub fn is_node_stopped(&self) -> bool {
        match self {
            NodeError::NodeStopped => true,
            NodeError::Multiple(list) => list.iter().any(NodeError::is_node_stopped),
            _ => false,
        }
    }
}

/// Converts OS file-lock contention errnos (`EAGAIN`/`EWOULDBLOCK` = 11/35, `EPIPE`/Windows
/// sharing violation = 32) into [`NodeError::DataDirUsed`], matching Go's `convertFileLockError`.
pub fn convert_file_lock_error(err: io::Error) -> NodeError {
    if err.kind() == io::ErrorKind::WouldBlock {
        return NodeError::DataDirUsed;
    }
    if let Some(code) = err.raw_os_error() {
        if matches!(code, 11 | 32 | 35) {
            return NodeError::DataDirUsed;
        }
    }
    NodeError::Io(err)
}
