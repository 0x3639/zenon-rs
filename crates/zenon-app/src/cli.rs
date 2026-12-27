#![forbid(unsafe_code)]

//! Top-level `znnd` CLI wiring, startup hooks, and embedded lifecycle controller.
//!
//! 1:1 behavioral port of Go `app/cli.go` (`urfave/cli/v2` execution order) and
//! `app/run_with_config_test.go`.

use std::env;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use tokio::sync::Mutex;
use zenon_common::go_fmt::go_quote;
use zenon_common::logs::{format_log15_utc_timestamp, targets};
use zenon_common::{metadata, zinfo};
use zenon_node::node::Config;
use zenon_node::zenon::NodeFatalPolicy;

use crate::action_license::{license_action, LICENSE_COMMAND_NAME};
use crate::action_version::{version_action, VERSION_COMMAND_NAME};
use crate::config::init_process_logging;
use crate::error::Result;
use crate::flags::{
    parse_root_flags, pprof_requested, subcommand_flag_set, HELP_FLAG, PPROF_ADDR_FLAG,
    PPROF_PORT_FLAG, VERSION_FLAG,
};
use crate::goflag::ParsedFlags;
use crate::manager::{Manager, ZNND_FATAL_POLICY};
use crate::templates::{render_app_help, render_subcommand_help};
use crate::{app_bail, app_err};

/// Prints the startup banner matching Go `app/cli.go:beforeAction`.
pub fn print_startup_banner() {
    let max_cores = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    let ts = format_log15_utc_timestamp(SystemTime::now());
    let formatted_time = ts.get(..19).unwrap_or(&ts).replace('T', " ");
    println!("Starting znnd.");
    println!("current time is {formatted_time}");
    println!("version: {}", metadata::VERSION);
    println!("git-commit-hash: {}", metadata::commit_hash());
    println!("znnd will use at most {max_cores} cpu-cores");
}

/// Runs the pre-action hook matching Go `app/cli.go:beforeAction`.
pub fn before_action(flags: &ParsedFlags) {
    print_startup_banner();

    if pprof_requested(flags) {
        let listen_host = flags.string(PPROF_ADDR_FLAG);
        let port = flags.int(PPROF_PORT_FLAG);
        let address = format!("{listen_host}:{port}");
        zinfo!(
            target: targets::ZENON,
            addr = format!("http://{address}/debug/pprof"),
            "pprof server requested (Go net/http/pprof is not applicable in zenon-rs)"
        );
    }
}

/// Instantiable lifecycle controller guarding a single active [`Manager`].
///
/// Mirrors Go's `nodeManager` + `nodeManagerMu` in `app/cli.go` without using
/// process-global mutable state, so parallel tests remain completely isolated.
/// The C-FFI layer (`crate::libznn`) holds one `AppController` inside its
/// `OnceLock` lifecycle slot per `OWNERSHIP.tsv`.
///
/// Every node it builds uses the controller's [`NodeFatalPolicy`]: [`AppController::new`]
/// (`libznn`, tests) never exits the process, and only the `znnd` binary
/// ([`run_async`]) builds one with [`ZNND_FATAL_POLICY`].
#[derive(Default)]
pub struct AppController {
    manager: Mutex<Option<Arc<Manager>>>,
    fatal_policy: NodeFatalPolicy,
}

impl AppController {
    /// Creates an idle [`AppController`] whose nodes report fatal failures as errors
    /// ([`NodeFatalPolicy::ReturnError`]).
    pub fn new() -> Self {
        Self::with_fatal_policy(NodeFatalPolicy::ReturnError)
    }

    /// Creates an idle [`AppController`] whose nodes use `fatal_policy`.
    pub fn with_fatal_policy(fatal_policy: NodeFatalPolicy) -> Self {
        Self {
            manager: Mutex::new(None),
            fatal_policy,
        }
    }

    /// The [`NodeFatalPolicy`] of the nodes this controller builds.
    pub fn fatal_policy(&self) -> NodeFatalPolicy {
        self.fatal_policy
    }

    /// Starts a node from an explicit [`Config`], bypassing CLI flag parsing
    /// (`app.RunWithConfig`).
    ///
    /// Returns an error rather than exiting the process. A second call while a
    /// node is already running returns `"node is already running"` and leaves
    /// the first node's stop handle intact.
    pub async fn run_with_config(&self, cfg: &mut Config) -> Result<()> {
        let mut guard = self.manager.lock().await;
        if guard.is_some() {
            app_bail!("node is already running");
        }

        cfg.make_paths_absolute()?;
        init_process_logging(&cfg.data_path, &cfg.log_level);

        let m = Manager::from_config_with_fatal_policy(cfg, self.fatal_policy)?;
        if let Err(err) = m.start_node().await {
            let _ = m.stop().await;
            return Err(err);
        }

        *guard = Some(Arc::new(m));
        Ok(())
    }

    /// Runs the CLI command specified by `args` (`app.Run`), matching Go
    /// `urfave/cli/v2` command/flag execution order:
    ///
    /// 1. Parse root flags with Go `flag.FlagSet` semantics. On error, print
    ///    `Incorrect Usage: <err>\n\n<help>` to stdout and return `Err(err)`.
    /// 2. If `--help` / `-h`, print app help and return `Ok(())` (before banner).
    /// 3. If `--version` / `-v`, print `<name> version <ver>` and return `Ok(())` (before banner).
    /// 4. Run `before_action` (prints startup banner and checks `--pprof`).
    /// 5. Dispatch subcommands (`version`, `license`, `help`/`h`), reject any
    ///    other positional argument with `invalid command: "<arg>"`, or start
    ///    the node when no positional argument is given.
    pub async fn run_args<I, S>(&self, args: I, non_blocking: bool) -> Result<()>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let argv: Vec<String> = args.into_iter().map(Into::into).collect();
        let bin_name = argv
            .first()
            .and_then(|s| Path::new(s).file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("znnd")
            .to_string();

        let tail = argv.get(1..).unwrap_or(&[]);
        let flags = match parse_root_flags(tail.iter().cloned()) {
            Ok(f) => f,
            Err(err) => {
                println!("Incorrect Usage: {err}\n");
                print!("{}", render_app_help(&bin_name));
                return Err(app_err!("{err}"));
            }
        };

        if flags.bool(HELP_FLAG) {
            print!("{}", render_app_help(&bin_name));
            return Ok(());
        }

        if flags.bool(VERSION_FLAG) {
            println!("{bin_name} version {}", metadata::VERSION);
            return Ok(());
        }

        before_action(&flags);

        if let Some(sub_name) = flags.args().first().map(String::as_str) {
            let sub_tail = &flags.args()[1..];
            match sub_name {
                VERSION_COMMAND_NAME => {
                    let sub_help = render_subcommand_help(
                        &bin_name,
                        VERSION_COMMAND_NAME,
                        "Print version numbers",
                        " ",
                    );
                    let sub_flags = match subcommand_flag_set().parse(sub_tail.iter().cloned()) {
                        Ok(f) => f,
                        Err(err) => {
                            println!("Incorrect Usage: {err}\n");
                            print!("{sub_help}");
                            return Err(app_err!("{err}"));
                        }
                    };
                    if sub_flags.bool(HELP_FLAG) {
                        print!("{sub_help}");
                        return Ok(());
                    }
                    if matches!(
                        sub_flags.args().first().map(String::as_str),
                        Some("help" | "h")
                    ) {
                        if let Some(topic) = sub_flags.args().get(1) {
                            app_bail!("No help topic for '{topic}'");
                        }
                        print!("{sub_help}");
                        return Ok(());
                    }
                    version_action()?;
                    return Ok(());
                }
                LICENSE_COMMAND_NAME => {
                    let sub_help = render_subcommand_help(
                        &bin_name,
                        LICENSE_COMMAND_NAME,
                        "Display license information",
                        " ",
                    );
                    let sub_flags = match subcommand_flag_set().parse(sub_tail.iter().cloned()) {
                        Ok(f) => f,
                        Err(err) => {
                            println!("Incorrect Usage: {err}\n");
                            print!("{sub_help}");
                            return Err(app_err!("{err}"));
                        }
                    };
                    if sub_flags.bool(HELP_FLAG) {
                        print!("{sub_help}");
                        return Ok(());
                    }
                    if matches!(
                        sub_flags.args().first().map(String::as_str),
                        Some("help" | "h")
                    ) {
                        if let Some(topic) = sub_flags.args().get(1) {
                            app_bail!("No help topic for '{topic}'");
                        }
                        print!("{sub_help}");
                        return Ok(());
                    }
                    license_action()?;
                    return Ok(());
                }
                "help" | "h" => {
                    let sub_help = render_subcommand_help(
                        "",
                        "help",
                        "Shows a list of commands or help for one command",
                        "[command]",
                    );
                    let sub_flags = match subcommand_flag_set().parse(sub_tail.iter().cloned()) {
                        Ok(f) => f,
                        Err(err) => {
                            println!("Incorrect Usage: {err}\n");
                            print!("{sub_help}");
                            return Err(app_err!("{err}"));
                        }
                    };
                    if let Some(topic) = sub_flags.args().first().map(String::as_str) {
                        match topic {
                            VERSION_COMMAND_NAME => {
                                print!(
                                    "{}",
                                    render_subcommand_help(
                                        &bin_name,
                                        VERSION_COMMAND_NAME,
                                        "Print version numbers",
                                        " "
                                    )
                                );
                                return Ok(());
                            }
                            LICENSE_COMMAND_NAME => {
                                print!(
                                    "{}",
                                    render_subcommand_help(
                                        &bin_name,
                                        LICENSE_COMMAND_NAME,
                                        "Display license information",
                                        " "
                                    )
                                );
                                return Ok(());
                            }
                            "help" | "h" => {
                                if let Some(inner_topic) = sub_flags.args().get(1) {
                                    app_bail!("No help topic for '{inner_topic}'");
                                }
                                print!("{sub_help}");
                                return Ok(());
                            }
                            other => app_bail!("No help topic for '{other}'"),
                        }
                    }
                    print!("{}", render_app_help(&bin_name));
                    return Ok(());
                }
                other => app_bail!("invalid command: {}", go_quote(other)),
            }
        }

        if non_blocking {
            let mut guard = self.manager.lock().await;
            if guard.is_some() {
                app_bail!("node is already running");
            }
            let m = Manager::new_with_fatal_policy(&flags, self.fatal_policy)?;
            if let Err(err) = m.start_node().await {
                let _ = m.stop().await;
                return Err(err);
            }
            *guard = Some(Arc::new(m));
        } else {
            let m = {
                let mut guard = self.manager.lock().await;
                if guard.is_some() {
                    app_bail!("node is already running");
                }
                let m = Arc::new(Manager::new_with_fatal_policy(&flags, self.fatal_policy)?);
                *guard = Some(Arc::clone(&m));
                m
            };
            let start_res = m.start().await;
            let mut guard = self.manager.lock().await;
            if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &m)) {
                *guard = None;
            }
            start_res?;
        }

        Ok(())
    }

    /// Stops the active [`Manager`], waits for shutdown, clears the slot, and
    /// prints `"znnd successfully stopped"` (`app.Stop`).
    ///
    /// Safe no-op when called while no node is running.
    pub async fn stop(&self) {
        let mut guard = self.manager.lock().await;
        let Some(m) = guard.take() else {
            return;
        };
        let _ = m.stop().await;
        m.wait().await;
        println!("znnd successfully stopped");
    }

    /// Returns a clone of the currently active [`Manager`], if any.
    pub async fn current_manager(&self) -> Option<Arc<Manager>> {
        self.manager.lock().await.clone()
    }

    #[cfg(test)]
    async fn set_manager_for_test(&self, manager: Option<Arc<Manager>>) {
        *self.manager.lock().await = manager;
    }
}

/// Parses `std::env::args()` and runs the `znnd` CLI application on the current
/// Tokio runtime (`app.Run`), exiting the process with status 2 on a fatal canonical-state
/// failure ([`ZNND_FATAL_POLICY`], Go `log.Crit` + `os.Exit(2)`).
pub async fn run_async() -> Result<()> {
    let controller = AppController::with_fatal_policy(ZNND_FATAL_POLICY);
    controller.run_args(env::args(), false).await
}

/// Synchronous entry point invoked by `src/bin/znnd.rs` (`app.Run`).
///
/// Builds a multi-threaded Tokio runtime, executes [`run_async`], and on error
/// prints the error to stderr and exits with status 1.
pub fn run() {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("failed to initialize async runtime: {err}");
            std::process::exit(1);
        }
    };
    if let Err(err) = rt.block_on(run_async()) {
        eprintln!("{err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use zenon_common::fs_lock::ScratchDir;
    use zenon_node::node::default_node_config;

    use super::*;

    // ------------------------------------------------------------------------
    // 1:1 port of Go `app/run_with_config_test.go` (all 10 tests)
    // ------------------------------------------------------------------------

    #[test]
    fn test_run_with_config_parses_explicit_options() {
        let data_dir = ScratchDir::new("zenon-app-cli").unwrap();
        let mut cfg = default_node_config();
        cfg.data_path = data_dir.path().to_string_lossy().into_owned();
        cfg.genesis_file = String::new();

        // Must construct directly from explicit config without consulting os::args.
        let res = Manager::from_config(&mut cfg);
        assert!(res.is_ok(), "expected embedded genesis to succeed: {res:?}");
    }

    #[test]
    fn test_run_with_config_invalid_options_returns_error() {
        let data_dir = ScratchDir::new("zenon-app-cli").unwrap();
        let mut cfg = default_node_config();
        cfg.data_path = data_dir.path().to_string_lossy().into_owned();
        cfg.genesis_file = data_dir
            .path()
            .join("nonexistent-genesis.json")
            .to_string_lossy()
            .into_owned();

        let err = Manager::from_config(&mut cfg);
        assert!(
            err.is_err(),
            "expected an error for a nonexistent genesis file, got Ok"
        );
    }

    #[test]
    fn test_run_with_config_process_args_have_no_effect() {
        let data_dir = ScratchDir::new("zenon-app-cli").unwrap();
        let mut cfg = default_node_config();
        cfg.data_path = data_dir.path().to_string_lossy().into_owned();
        cfg.genesis_file = data_dir
            .path()
            .join("nonexistent-genesis.json")
            .to_string_lossy()
            .into_owned();

        // Explicit-config path ignores process args completely and returns an error.
        let err = Manager::from_config(&mut cfg);
        assert!(
            err.is_err(),
            "expected an error for a nonexistent genesis file"
        );
    }

    #[test]
    fn test_new_node_manager_from_config_resolves_empty_wallet_path() {
        let data_dir = ScratchDir::new("zenon-app-cli").unwrap();
        let mut cfg = default_node_config();
        cfg.data_path = data_dir.path().to_string_lossy().into_owned();
        cfg.genesis_file = data_dir
            .path()
            .join("nonexistent-genesis.json")
            .to_string_lossy()
            .into_owned();
        assert!(cfg.wallet_path.is_empty());

        let err = Manager::from_config(&mut cfg);
        assert!(
            err.is_err(),
            "expected an error for a nonexistent genesis file"
        );

        let want_wallet = PathBuf::from(data_dir.path())
            .join("wallet")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            cfg.wallet_path, want_wallet,
            "WalletPath should be resolved to <DataPath>/wallet by make_paths_absolute"
        );
    }

    #[test]
    fn test_new_node_manager_cli_context_still_works() {
        let data_dir = ScratchDir::new("zenon-app-cli").unwrap();
        let flags = parse_root_flags(["--data", data_dir.path().to_str().unwrap()]).unwrap();

        let res = Manager::new(&flags);
        assert!(
            res.is_ok(),
            "Manager::new with valid temp --data should succeed: {res:?}"
        );
    }

    #[tokio::test]
    async fn test_run_with_config_already_running_returns_error() {
        let controller = AppController::new();
        controller
            .set_manager_for_test(Some(Arc::new(Manager::empty())))
            .await;

        let data_dir = ScratchDir::new("zenon-app-cli").unwrap();
        let mut cfg = default_node_config();
        cfg.data_path = data_dir.path().to_string_lossy().into_owned();

        let err = controller
            .run_with_config(&mut cfg)
            .await
            .expect_err("expected error for second run_with_config while running");
        assert_eq!(err.to_string(), "node is already running");
        assert!(
            controller.current_manager().await.is_some(),
            "nodeManager was cleared by failed second run_with_config"
        );
    }

    #[tokio::test]
    async fn test_run_with_config_failed_start_leaves_node_manager_none() {
        let controller = AppController::new();
        let data_dir = ScratchDir::new("zenon-app-cli").unwrap();
        let mut cfg = default_node_config();
        cfg.data_path = data_dir.path().to_string_lossy().into_owned();
        cfg.genesis_file = data_dir
            .path()
            .join("nonexistent-genesis.json")
            .to_string_lossy()
            .into_owned();

        let err = controller.run_with_config(&mut cfg).await;
        assert!(err.is_err());
        assert!(
            controller.current_manager().await.is_none(),
            "nodeManager should be None after failed run_with_config"
        );
    }

    #[tokio::test]
    async fn test_stop_clears_node_manager() {
        let controller = AppController::new();
        controller
            .set_manager_for_test(Some(Arc::new(Manager::empty())))
            .await;

        controller.stop().await;
        assert!(
            controller.current_manager().await.is_none(),
            "stop did not clear nodeManager"
        );
    }

    #[tokio::test]
    async fn test_run_with_config_start_does_not_block() {
        let controller = AppController::new();
        let data_dir = ScratchDir::new("zenon-app-cli").unwrap();

        let mut cfg = default_node_config();
        cfg.data_path = data_dir.path().to_string_lossy().into_owned();
        cfg.genesis_file = String::new();
        cfg.producer = None;
        cfg.rpc.enable_http = false;
        cfg.rpc.enable_ws = false;
        cfg.net.listen_port = 0;

        let res = tokio::time::timeout(
            Duration::from_secs(30),
            controller.run_with_config(&mut cfg),
        )
        .await
        .expect("run_with_config blocked for 30 seconds; it should call non-blocking start_node");

        res.expect("run_with_config returned unexpected error");
        assert!(controller.current_manager().await.is_some());

        controller.stop().await;
        assert!(controller.current_manager().await.is_none());
    }

    #[tokio::test]
    async fn test_run_with_config_second_start_preserves_first_node() {
        let controller = AppController::new();
        let dummy = Arc::new(Manager::empty());
        controller
            .set_manager_for_test(Some(Arc::clone(&dummy)))
            .await;

        let data_dir = ScratchDir::new("zenon-app-cli").unwrap();
        let mut cfg = default_node_config();
        cfg.data_path = data_dir.path().to_string_lossy().into_owned();

        let err = controller
            .run_with_config(&mut cfg)
            .await
            .expect_err("expected error for second run_with_config");
        assert_eq!(err.to_string(), "node is already running");

        let current = controller
            .current_manager()
            .await
            .expect("nodeManager must still be set");
        assert!(
            Arc::ptr_eq(&current, &dummy),
            "nodeManager was replaced by failed second run_with_config"
        );
    }

    #[test]
    fn only_the_znnd_binary_builds_nodes_that_exit_the_process() {
        assert_eq!(
            AppController::new().fatal_policy(),
            NodeFatalPolicy::ReturnError
        );
        assert_eq!(
            AppController::default().fatal_policy(),
            NodeFatalPolicy::ReturnError
        );
        assert_eq!(
            AppController::with_fatal_policy(ZNND_FATAL_POLICY).fatal_policy(),
            NodeFatalPolicy::ExitProcess(2)
        );
    }

    #[tokio::test]
    async fn test_run_with_config_builds_a_node_with_the_controller_policy() {
        let controller = AppController::new();
        let data_dir = ScratchDir::new("zenon-app-cli").unwrap();
        let mut cfg = default_node_config();
        cfg.data_path = data_dir.path().to_string_lossy().into_owned();
        cfg.genesis_file = String::new();
        cfg.producer = None;
        cfg.rpc.enable_http = false;
        cfg.rpc.enable_ws = false;
        cfg.net.listen_port = 0;

        controller.run_with_config(&mut cfg).await.unwrap();
        let manager = controller.current_manager().await.expect("running manager");
        assert_eq!(manager.fatal_policy(), NodeFatalPolicy::ReturnError);
        controller.stop().await;
    }

    #[tokio::test]
    async fn test_cli_subcommands_version_and_license() {
        let controller = AppController::new();
        controller
            .run_args(["znnd", "version"], true)
            .await
            .unwrap();
        controller
            .run_args(["znnd", "license"], true)
            .await
            .unwrap();
        controller.run_args(["znnd", "-v"], true).await.unwrap();
        controller
            .run_args(["znnd", "--version"], true)
            .await
            .unwrap();
        let err = controller
            .run_args(["znnd", "bogus"], true)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "invalid command: \"bogus\"");
    }

    #[tokio::test]
    async fn test_run_args_already_running_preserves_first_manager() {
        let controller = AppController::new();
        let dummy = Arc::new(Manager::empty());
        controller
            .set_manager_for_test(Some(Arc::clone(&dummy)))
            .await;

        let data_dir = ScratchDir::new("zenon-app-cli").unwrap();
        let err = controller
            .run_args(["znnd", "--data", data_dir.path().to_str().unwrap()], true)
            .await
            .expect_err("expected error when node is already running");
        assert_eq!(err.to_string(), "node is already running");

        let current = controller
            .current_manager()
            .await
            .expect("existing manager must be preserved");
        assert!(Arc::ptr_eq(&current, &dummy));
    }
}
