#![forbid(unsafe_code)]

//! Node lifecycle [`Manager`] for the standalone `znnd` CLI binary.
//!
//! 1:1 behavioral port of Go `app/manager.go` (`!libznn`) with SIGINT/SIGTERM
//! graceful shutdown per `OWNERSHIP.tsv`.

use std::fmt;
use std::sync::Arc;

use zenon_common::logs::targets;
use zenon_common::{zerror, zinfo, zwarn};
use zenon_node::node::{Config, Node};
use zenon_node::zenon::NodeFatalPolicy;

use crate::app_err;
use crate::config::{init_process_logging, make_config};
use crate::error::Result;
use crate::goflag::ParsedFlags;

/// Exit status of `znnd` when the node cannot continue safely (Go `log.Crit` + `os.Exit(2)`).
pub const ZNND_FATAL_EXIT_CODE: i32 = 2;

/// The fatal policy of the standalone `znnd` binary: log and exit the process with
/// [`ZNND_FATAL_EXIT_CODE`]. Embedded hosts (`libznn`) and tests use
/// [`NodeFatalPolicy::ReturnError`] instead and never exit the host process.
pub const ZNND_FATAL_POLICY: NodeFatalPolicy = NodeFatalPolicy::ExitProcess(ZNND_FATAL_EXIT_CODE);

/// Owns the [`Node`] for the lifetime of the process: builds the node from CLI
/// matches or an explicit [`Config`], starts it, handles graceful shutdown
/// signals, and stops it cleanly (`app.Manager`).
pub struct Manager {
    node: Option<Arc<Node>>,
    fatal_policy: NodeFatalPolicy,
}

impl fmt::Debug for Manager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Manager")
            .field("has_node", &self.node.is_some())
            .field("fatal_policy", &self.fatal_policy)
            .finish()
    }
}

impl Manager {
    /// Creates an empty manager with no underlying [`Node`] (a no-op on `stop`/`wait`).
    ///
    /// Mirrors Go's bare `&Manager{}` sentinel used in lifecycle guard tests.
    pub fn empty() -> Self {
        Self {
            node: None,
            fatal_policy: NodeFatalPolicy::ReturnError,
        }
    }

    /// Builds the node configuration from parsed CLI `flags` ([`make_config`]) and
    /// constructs the [`Node`] (locking the data directory and opening the wallet,
    /// without starting networking or RPC yet) (`app.NewNodeManager`).
    ///
    /// The node never exits the process on a fatal failure
    /// ([`NodeFatalPolicy::ReturnError`]); `znnd` uses [`Manager::new_with_fatal_policy`].
    pub fn new(flags: &ParsedFlags) -> Result<Self> {
        Self::new_with_fatal_policy(flags, NodeFatalPolicy::ReturnError)
    }

    /// [`Manager::new`] with an explicit [`NodeFatalPolicy`] (`znnd` passes
    /// [`ZNND_FATAL_POLICY`]).
    pub fn new_with_fatal_policy(
        flags: &ParsedFlags,
        fatal_policy: NodeFatalPolicy,
    ) -> Result<Self> {
        ensure_no_fault_injection_hooks(zenon_node::BEND_FAULTS_COMPILED_IN)?;
        let node_config = make_config(flags)?;
        Self::with_node(node_config, fatal_policy)
    }

    fn with_node(node_config: Config, fatal_policy: NodeFatalPolicy) -> Result<Self> {
        let new_node = Node::new_with_fatal_policy(node_config, fatal_policy).map_err(|err| {
            zerror!(target: targets::ZENON, reason = %err, "failed to create the node");
            err
        })?;
        Ok(Self {
            node: Some(new_node),
            fatal_policy,
        })
    }

    /// Builds a [`Manager`] directly from an explicit [`Config`], bypassing CLI
    /// flag parsing (`app.NewNodeManagerFromConfig`).
    ///
    /// Performs the same config initialization as [`make_config`] (mutating
    /// `node_config` in place via `make_paths_absolute` and configuring file
    /// logging) so that a bare `default_node_config()` with an empty `wallet_path`
    /// works cleanly.
    ///
    /// The node never exits the process on a fatal failure ([`NodeFatalPolicy::ReturnError`]).
    pub fn from_config(node_config: &mut Config) -> Result<Self> {
        Self::from_config_with_fatal_policy(node_config, NodeFatalPolicy::ReturnError)
    }

    /// [`Manager::from_config`] with an explicit [`NodeFatalPolicy`].
    pub fn from_config_with_fatal_policy(
        node_config: &mut Config,
        fatal_policy: NodeFatalPolicy,
    ) -> Result<Self> {
        ensure_no_fault_injection_hooks(zenon_node::BEND_FAULTS_COMPILED_IN)?;
        node_config.make_paths_absolute()?;
        init_process_logging(&node_config.data_path, &node_config.log_level);
        Self::with_node(node_config.clone(), fatal_policy)
    }

    /// Returns a reference to the underlying [`Node`], if present.
    pub fn node(&self) -> Option<&Arc<Node>> {
        self.node.as_ref()
    }

    /// The [`NodeFatalPolicy`] the node was built with.
    pub fn fatal_policy(&self) -> NodeFatalPolicy {
        self.fatal_policy
    }

    /// Brings the node online, prints status (producer coinbase and any RPC
    /// exposure warnings), installs SIGINT/SIGTERM handlers, and awaits node
    /// shutdown (`Manager.Start` in CLI mode).
    ///
    /// Under [`NodeFatalPolicy::ReturnError`] a node that halted itself on a fatal
    /// canonical-state failure is reported as an error once it has stopped.
    pub async fn start(&self) -> Result<()> {
        self.start_node().await?;

        let Some(node) = self.node.as_ref().map(Arc::clone) else {
            return Ok(());
        };

        let signal_task = spawn_shutdown_signal_handler(Arc::clone(&node));

        // Wait for the node to finish shutting down.
        node.wait().await;
        signal_task.abort();

        match node.fatal_error() {
            Some(fatal) => Err(app_err!("node halted on a fatal failure: {fatal}")),
            None => Ok(()),
        }
    }

    /// Performs the non-blocking startup sequence — `node.start()`, status
    /// printout, and RPC exposure warnings — and returns immediately without
    /// installing signal handlers or blocking in `wait()` (`Manager.startNode`).
    pub async fn start_node(&self) -> Result<()> {
        let Some(node) = self.node.as_ref() else {
            return Ok(());
        };

        zinfo!(target: targets::ZENON, "starting znnd");
        if let Err(err) = node.start().await {
            println!("failed to start node; reason:{err}");
            zerror!(target: targets::ZENON, reason = %err, "failed to start node");
            return Err(app_err!("failed to start node: {err}"));
        }

        println!("znnd successfully started");
        println!("*** Node status ***");
        let coinbase = node
            .zenon()
            .ok()
            .and_then(|z| z.producer())
            .and_then(|p| p.get_coin_base());
        match coinbase {
            None => println!("* No Pillar configured for current node"),
            Some(address) => println!("* Producer address detected: {address}"),
        }
        for warning in node.rpc_exposure_warnings() {
            println!("* WARNING: {warning}");
        }

        Ok(())
    }

    /// Shuts the node down (`Manager.Stop`).
    ///
    /// A failure to stop is logged and not returned; an empty manager is a no-op.
    pub async fn stop(&self) -> Result<()> {
        zwarn!(target: targets::ZENON, "Stopping znnd ...");
        let Some(node) = self.node.as_ref() else {
            return Ok(());
        };
        if let Err(err) = node.stop().await {
            zerror!(target: targets::ZENON, reason = %err, "Failed to stop node");
        }
        Ok(())
    }

    /// Waits until the underlying node has stopped (no-op for an empty manager).
    pub async fn wait(&self) {
        if let Some(node) = self.node.as_ref() {
            node.wait().await;
        }
    }
}

/// Refuses to build a node when this binary links the test-only `bend-faults` hooks.
///
/// Cargo unifies features across a workspace-wide build, so `cargo build --workspace
/// --all-features` compiles `zenon-vm`'s fault-injection hooks into `znnd` and `libznn`; with
/// them, `ZENON_BEND_FAULT=<name>` switches off consensus checks such as the balance check.
/// Release builds with the feature already fail to compile; this also covers debug builds.
/// Runs before any configuration, data-directory, or logging side effect.
fn ensure_no_fault_injection_hooks(compiled_in: bool) -> Result<()> {
    if compiled_in {
        return Err(app_err!(
            "refusing to start: this binary was built with the test-only `bend-faults` feature \
             (for example by `cargo build --workspace --all-features`), which lets \
             ZENON_BEND_FAULT disable consensus checks; rebuild without it"
        ));
    }
    Ok(())
}

/// Spawns an OS signal handler listening for SIGINT and SIGTERM (Unix) / Ctrl-C
/// (all platforms) that triggers graceful [`Node::stop`] on the first signal and
/// warns on subsequent interrupts, matching Go `app/manager.go:86-103`.
fn spawn_shutdown_signal_handler(node: Arc<Node>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut sigint = match signal(SignalKind::interrupt()) {
                Ok(s) => s,
                Err(err) => {
                    zerror!(target: targets::ZENON, error = %err, "failed to install SIGINT handler");
                    return;
                }
            };
            let mut sigterm = match signal(SignalKind::terminate()) {
                Ok(s) => s,
                Err(err) => {
                    zerror!(target: targets::ZENON, error = %err, "failed to install SIGTERM handler");
                    return;
                }
            };

            let recv_signal = async |sigint: &mut tokio::signal::unix::Signal,
                                     sigterm: &mut tokio::signal::unix::Signal|
                   -> bool {
                tokio::select! {
                    s = sigint.recv() => s.is_some(),
                    s = sigterm.recv() => s.is_some(),
                }
            };

            if !recv_signal(&mut sigint, &mut sigterm).await {
                return;
            }
            println!("Shutting down znnd");

            let stop_node = Arc::clone(&node);
            tokio::spawn(async move {
                zwarn!(target: targets::ZENON, "Stopping znnd ...");
                if let Err(err) = stop_node.stop().await {
                    zerror!(target: targets::ZENON, reason = %err, "Failed to stop node");
                }
            });

            for i in (1..=10).rev() {
                if !recv_signal(&mut sigint, &mut sigterm).await {
                    break;
                }
                if i > 1 {
                    zwarn!(
                        target: targets::ZENON,
                        times = i - 1,
                        "Please DO NOT interrupt the shutdown process, panic may occur."
                    );
                }
            }
        }

        #[cfg(not(unix))]
        {
            if tokio::signal::ctrl_c().await.is_err() {
                return;
            }
            println!("Shutting down znnd");

            let stop_node = Arc::clone(&node);
            tokio::spawn(async move {
                zwarn!(target: targets::ZENON, "Stopping znnd ...");
                if let Err(err) = stop_node.stop().await {
                    zerror!(target: targets::ZENON, reason = %err, "Failed to stop node");
                }
            });

            for i in (1..=10).rev() {
                if tokio::signal::ctrl_c().await.is_err() {
                    break;
                }
                if i > 1 {
                    zwarn!(
                        target: targets::ZENON,
                        times = i - 1,
                        "Please DO NOT interrupt the shutdown process, panic may occur."
                    );
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn znnd_exits_with_status_2_and_every_other_constructor_returns_errors() {
        assert_eq!(ZNND_FATAL_POLICY, NodeFatalPolicy::ExitProcess(2));
        assert_eq!(
            Manager::empty().fatal_policy(),
            NodeFatalPolicy::ReturnError
        );
    }

    #[test]
    fn fault_injection_hooks_refuse_to_build_a_node() {
        let err = ensure_no_fault_injection_hooks(true).unwrap_err();
        assert!(err.to_string().contains("bend-faults"), "got {err}");
        assert!(ensure_no_fault_injection_hooks(false).is_ok());
    }
}
