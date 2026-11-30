#![forbid(unsafe_code)]

//! Embedded library node [`LibznnManager`] for `libznn` consumers.
//!
//! 1:1 behavioral port of Go `app/manager_libznn.go` (`//go:build libznn`):
//! - [`LibznnManager::start`] starts the node non-blockingly without installing
//!   process-global OS signal handlers or blocking in `wait()`.
//! - [`LibznnManager::stop`] stops the node and awaits full shutdown (`wait()`).

use anyhow::Result;
use zenon_node::node::Config;

use crate::goflag::ParsedFlags;
use crate::manager::Manager;

/// Non-blocking [`Manager`] wrapper mirroring Go's `libznn` build of `app.Manager`.
pub struct LibznnManager {
    inner: Manager,
}

impl LibznnManager {
    /// Creates an empty `LibznnManager` with no underlying node.
    pub fn empty() -> Self {
        Self {
            inner: Manager::empty(),
        }
    }

    /// Builds a `LibznnManager` from parsed CLI flags (`NewNodeManager`).
    pub fn new(flags: &ParsedFlags) -> Result<Self> {
        Ok(Self {
            inner: Manager::new(flags)?,
        })
    }

    /// Builds a `LibznnManager` directly from an explicit [`Config`]
    /// (`NewNodeManagerFromConfig`).
    pub fn from_config(node_config: &mut Config) -> Result<Self> {
        Ok(Self {
            inner: Manager::from_config(node_config)?,
        })
    }

    /// Starts the node without installing signal handlers or blocking (`Start`).
    pub async fn start(&self) -> Result<()> {
        self.inner.start_node().await
    }

    /// Stops the node and waits for full shutdown (`Stop`).
    pub async fn stop(&self) -> Result<()> {
        let _ = self.inner.stop().await;
        self.inner.wait().await;
        Ok(())
    }

    /// Consumes this wrapper and returns the inner [`Manager`].
    pub fn into_inner(self) -> Manager {
        self.inner
    }
}

#[cfg(test)]
mod tests {
    use zenon_node::node::default_node_config;

    use super::*;

    #[tokio::test]
    async fn libznn_manager_start_and_stop_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = default_node_config();
        cfg.data_path = dir.path().to_string_lossy().into_owned();
        cfg.genesis_file = String::new();
        cfg.producer = None;
        cfg.rpc.enable_http = false;
        cfg.rpc.enable_ws = false;
        cfg.net.listen_port = 0;

        let mgr = LibznnManager::from_config(&mut cfg).unwrap();
        mgr.start().await.unwrap();
        mgr.stop().await.unwrap();
    }

    #[tokio::test]
    async fn libznn_empty_manager_stop_is_noop() {
        let mgr = LibznnManager::empty();
        mgr.start().await.unwrap();
        mgr.stop().await.unwrap();
    }
}
