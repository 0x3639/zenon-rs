//! Node lifecycle and file-lock error types (`node/errors.go`).

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use zenon_common::fs_lock::FileLockError;
use zenon_common::go_fmt::go_quote;
use zenon_common::go_fs::path_error;

/// Errors returned by [`crate::node`] lifecycle and configuration operations.
#[derive(Debug)]
pub enum NodeError {
    /// Another running node holds this lock file of the data directory (`node.ErrDataDirLocked`).
    DataDirUsed(PathBuf),

    /// Returned when an operation requires the wallet or Zenon core while the node is stopped
    /// (`node.ErrNodeStopped`).
    NodeStopped,

    /// Returned when starting a node that is already running.
    NodeRunning,

    /// A config file that cannot be read (go-zenon-v1 `node.ErrInvalidConfigJSON`).
    InvalidConfigJson(String),

    /// Settings no node can run with (go-zenon-v1 `node.ErrInvalidConfig`).
    InvalidConfig(String),

    /// The database does not end with the momentum it says it does (go-zenon-v1
    /// `chain.ErrCanonicalStateUncertain`).
    CanonicalStateUncertain(String),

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
            Self::DataDirUsed(lock) => write!(
                f,
                "node: data directory is already locked by another process: {}",
                lock.display()
            ),
            Self::NodeStopped => f.write_str("node not started"),
            Self::NodeRunning => f.write_str("node already running"),
            Self::InvalidConfigJson(reason) => write!(f, "node: invalid config JSON: {reason}"),
            Self::InvalidConfig(reason) => write!(f, "node: invalid configuration: {reason}"),
            Self::CanonicalStateUncertain(reason) => write!(
                f,
                "chain: canonical state uncertain after failed rollback: {reason}"
            ),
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

    /// Whether the chain is in a state with which no node can go on safely: `znnd` ends with exit
    /// code 2 then (go-zenon-v1 `node.IsFatalStateError`).
    pub fn is_fatal_state(&self) -> bool {
        match self {
            Self::Zenon(crate::zenon::ZenonError::Chain(err)) => err.is_fatal_state(),
            Self::CanonicalStateUncertain(_) => true,
            Self::Multiple(errs) => errs.iter().any(Self::is_fatal_state),
            _ => false,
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

/// Maps a failure to lock `<DataPath>/.lock` onto the error of go-zenon-v1 (`acquireDirLock`).
pub(crate) fn convert_dir_lock_error(err: FileLockError, lock_path: &Path) -> NodeError {
    match err {
        FileLockError::Contended(path) => NodeError::DataDirUsed(path),
        // `ERROR_SHARING_VIOLATION`: go-zenon-v1 lets no one else open the file for writing.
        FileLockError::Io(err) if cfg!(windows) && err.raw_os_error() == Some(32) => {
            NodeError::DataDirUsed(lock_path.into())
        }
        FileLockError::Io(err) => NodeError::Other(format!(
            "node: open lock file {}: {}",
            go_quote(&lock_path.to_string_lossy()),
            path_error("open", lock_path, &err)
        )),
    }
}

#[cfg(test)]
mod tests {
    use zenon_chain::ChainError;
    use zenon_common::types::Hash;

    use super::*;
    use crate::zenon::ZenonError;

    #[test]
    fn only_an_uncertain_chain_and_an_unknown_active_spork_are_fatal() {
        let unknown_spork = || ChainError::UnimplementedSporks {
            hash: Hash([1; 32]),
            height: 2,
            spork_ids: vec![Hash([2; 32])],
            message: "unknown".into(),
        };
        let uncertain = ChainError::CanonicalStateUncertain {
            cause: Box::new(ChainError::Other("insert".into())),
            rollback_err: Box::new(ChainError::Other("rollback".into())),
        };
        let node = |err| NodeError::Zenon(ZenonError::Chain(err));
        assert!(node(uncertain).is_fatal_state());
        assert!(node(ChainError::Halted("an earlier insert".into())).is_fatal_state());
        assert!(node(unknown_spork()).is_fatal_state());
        assert!(node(ChainError::Shared(unknown_spork().into())).is_fatal_state());
        assert!(
            NodeError::Multiple(vec![NodeError::NodeStopped, node(unknown_spork())])
                .is_fatal_state()
        );

        assert!(!node(ChainError::Other("unknown".into())).is_fatal_state());
        assert!(!NodeError::Zenon(ZenonError::Other("unknown".into())).is_fatal_state());
        assert!(!NodeError::Multiple(vec![NodeError::NodeStopped]).is_fatal_state());
    }
}
