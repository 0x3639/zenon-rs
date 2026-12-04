//! Node lifecycle and file-lock error types (`node/errors.go`).

use std::fmt;
use std::io;

use zenon_common::fs_lock::FileLockError;

/// Errors returned by [`crate::node`] lifecycle and configuration operations.
#[derive(Debug)]
pub enum NodeError {
    /// Returned when the data directory is already locked by another running node instance
    /// (`node.ErrDataDirUsed`).
    DataDirUsed,

    /// Returned when an operation requires the wallet or Zenon core while the node is stopped
    /// (`node.ErrNodeStopped`).
    NodeStopped,

    /// Returned when starting a node that is already running.
    NodeRunning,

    Io(io::Error),

    Zenon(crate::zenon::ZenonError),

    Other(String),

    /// Joined error from multiple subsystems failing during [`crate::node::Node::stop`]
    /// (matching Go `errors.Join`).
    Multiple(Vec<NodeError>),
}

impl fmt::Display for NodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DataDirUsed => f.write_str("dataDir already used by another process"),
            Self::NodeStopped => f.write_str("node not started"),
            Self::NodeRunning => f.write_str("node already running"),
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Zenon(err) => write!(f, "{err}"),
            Self::Other(msg) => f.write_str(msg),
            Self::Multiple(errs) => f.write_str(
                &errs
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
        }
    }
}

impl std::error::Error for NodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Zenon(err) => err.source(),
            _ => None,
        }
    }
}

impl From<io::Error> for NodeError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<crate::zenon::ZenonError> for NodeError {
    fn from(err: crate::zenon::ZenonError) -> Self {
        Self::Zenon(err)
    }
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

/// Maps a [`zenon_common::fs_lock::DirLock`] acquisition failure onto [`NodeError`]
/// (`Contended` -> [`NodeError::DataDirUsed`]).
pub fn convert_dir_lock_error(err: FileLockError) -> NodeError {
    match err {
        FileLockError::Contended(_) => NodeError::DataDirUsed,
        FileLockError::Io(err) => convert_file_lock_error(err),
    }
}
