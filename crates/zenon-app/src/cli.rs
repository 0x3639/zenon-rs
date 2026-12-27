#![forbid(unsafe_code)]

//! The `znnd` command line (go-zenon-v1 `cmd/znnd/main.go`), without its `rollback` command.

use std::env;
use std::fmt;
use std::io::{self, Write};
use std::process::ExitCode;

use zenon_common::cancel::CancellationToken;
use zenon_common::go_fmt::go_quote;
use zenon_common::{logs, metadata};
use zenon_node::node::{Node, NodeError};

use crate::action_license::LICENSE_TEXT;
use crate::config::{make_config, password_warning};
use crate::error::AppError;
use crate::flags::{parse_root_flags, root_flag_set, HELP_FLAG, PPROF_FLAG, VERSION_FLAG};
use crate::goflag::{FlagError, FlagSet, ParsedFlags};
use crate::signals::shutdown_requested;

/// The commands, each of them also a topic of `help`.
const COMMANDS: [&str; 4] = ["version", "license", "help", "h"];

/// The last words of the program, and its exit code.
#[derive(Debug, Default, PartialEq, Eq)]
struct Answer {
    code: u8,
    stdout: String,
    stderr: String,
}

impl Answer {
    fn text(stdout: String) -> Self {
        Self {
            stdout,
            ..Self::default()
        }
    }

    fn error(code: u8, stderr: fmt::Arguments<'_>) -> Self {
        Self {
            code,
            stderr: format!("{stderr}\n"),
            ..Self::default()
        }
    }

    /// A command line that is wrong: `error` and then the help.
    fn misuse(error: fmt::Arguments<'_>) -> Self {
        let mut answer = Self::error(1, error);
        answer.stderr.push_str(&usage());
        answer
    }
}

fn usage() -> String {
    format!(
        "Usage: znnd [global options] [command]\n\
         \n\
         Commands:\n\
         \x20 version   Print version and commit information\n\
         \x20 license   Print license text\n\
         \x20 help      Show this help message\n\
         \n\
         Global Options:\n\
         {}",
        root_flag_set().print_defaults()
    )
}

fn command_help(command: &str) -> String {
    match command {
        "version" => "Usage: znnd version\nPrint version and commit information.\n".into(),
        "license" => "Usage: znnd license\nPrint license text.\n".into(),
        _ => usage(),
    }
}

fn version() -> String {
    let commit = match metadata::commit_hash() {
        "" => "unknown",
        commit => commit,
    };
    format!("znnd version {} (commit {commit})\n", metadata::VERSION)
}

/// Reads the command line of a node to start, or answers it.
fn parse(args: Vec<String>) -> Result<ParsedFlags, Answer> {
    let flags = parse_root_flags(args).map_err(|err| Answer::misuse(format_args!("{err}")))?;
    let first = flags.args().first();
    if flags.bool(HELP_FLAG) {
        return Err(match first {
            Some(arg) => Answer::misuse(format_args!(
                "error: unexpected argument {} after --help",
                go_quote(arg)
            )),
            None => Answer::text(usage()),
        });
    }
    if flags.bool(VERSION_FLAG) {
        return Err(Answer::text(version()));
    }
    match first {
        Some(command) => Err(run_command(command, &flags.args()[1..])),
        None => Ok(flags),
    }
}

fn run_command(command: &str, args: &[String]) -> Answer {
    if !COMMANDS.contains(&command) {
        return Answer::misuse(format_args!(
            "error: unknown subcommand {}",
            go_quote(command)
        ));
    }
    // The commands have no flags of their own.
    let flags = match FlagSet::new(Vec::new()).parse(args.iter().cloned()) {
        Ok(flags) => flags,
        Err(FlagError::Help) => return Answer::text(command_help(command)),
        Err(err) => return Answer::misuse(format_args!("{err}")),
    };
    match (command, flags.args().first().map(String::as_str)) {
        ("version", _) => Answer::text(version()),
        ("license", _) => Answer::text(format!("{LICENSE_TEXT}\n")),
        (_, None) => Answer::text(usage()),
        (_, Some(topic)) if COMMANDS.contains(&topic) => Answer::text(command_help(topic)),
        (_, Some(topic)) => Answer::error(3, format_args!("No help topic for '{topic}'")),
    }
}

/// The arguments of this process. Settings are text here, so anything else is refused.
fn process_args() -> Result<Vec<String>, Answer> {
    let args = env::args_os().skip(1).map(|arg| {
        arg.into_string().map_err(|arg| {
            let arg = go_quote(&arg.to_string_lossy());
            Answer::error(1, format_args!("error: argument {arg} is not valid UTF-8"))
        })
    });
    args.collect()
}

/// Runs the `znnd` program and returns its exit code.
pub fn run() -> ExitCode {
    logs::log_panics();
    let answer = match process_args().and_then(parse) {
        Ok(flags) => run_node(&flags).err().unwrap_or_default(),
        Err(answer) => answer,
    };
    // Whoever closed the output does not want it.
    let _ = io::stdout().write_all(answer.stdout.as_bytes());
    logs::flush_logging(&answer.stderr);
    ExitCode::from(answer.code)
}

/// `<what>: <err>`, with the exit code 2 for a chain with which no node can go on safely.
fn failure(what: &str, err: impl Into<AppError>) -> Answer {
    let err = err.into();
    let code = if err.is_fatal_state() { 2 } else { 1 };
    Answer::error(code, format_args!("{what}: {err}"))
}

/// Runs a node until a signal or a failure stops it.
fn run_node(flags: &ParsedFlags) -> Result<(), Answer> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|err| failure("error", err))?;
    runtime.block_on(async {
        // A node that is starting finishes that before it stops.
        let shutdown = shutdown_requested().map_err(|err| failure("error", err))?;
        let config = make_config(flags).map_err(|err| failure("error", err))?;
        if let Some(warning) = password_warning(flags, &config) {
            let _ = writeln!(logs::Stderr, "{warning}");
        }
        if flags.bool(PPROF_FLAG) {
            // It would show the state of the Go runtime.
            let _ = writeln!(
                logs::Stderr,
                "warning: --pprof has no effect, this node has no pprof server"
            );
        }
        let node = Node::new(config).map_err(|err| failure("error", err))?;
        run_until(&node, &shutdown).await
    })
}

/// Starts `node`, and stops it once `shutdown` is requested or the node cannot go on.
async fn run_until(node: &Node, shutdown: &CancellationToken) -> Result<(), Answer> {
    let started = node.start().await;
    end(node, started, shutdown).await
}

/// The part of [`run_until`] after the start.
async fn end(
    node: &Node,
    started: Result<(), NodeError>,
    shutdown: &CancellationToken,
) -> Result<(), Answer> {
    let halted = node.halted();
    if started.is_ok() {
        tokio::select! {
            () = shutdown.cancelled() => {}
            () = halted.cancelled() => {}
        }
    }
    let stopped = node.stop().await;
    // It counts whatever else ended the node, and also if it came as late as in the stop.
    if halted.is_cancelled() {
        let err = node.fatal_error().unwrap_or_default();
        return Err(Answer::error(2, format_args!("fatal runtime error: {err}")));
    }
    started.map_err(|err| failure("error", err))?;
    stopped.map_err(|err| failure("shutdown error", err))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpStream;
    use zenon_chain::{ChainError, Genesis};
    use zenon_common::fs_lock::ScratchDir;
    use zenon_common::types::Hash;

    use super::*;
    use crate::config::config_from_json;
    use crate::controller::tests::quiet_config;

    #[test]
    fn a_chain_that_is_not_safe_ends_with_2() {
        let unknown_spork = ChainError::UnimplementedSporks {
            hash: Hash::default(),
            height: 2,
            spork_ids: Vec::new(),
            message: "unknown active spork".into(),
        };
        let answer = failure("error", NodeError::Zenon(unknown_spork.into()));
        assert_eq!(answer.code, 2);
        assert_eq!(answer.stderr, "error: unknown active spork\n");
        assert_eq!(failure("error", NodeError::NodeStopped).code, 1);
    }

    /// Whenever the failure comes, also together with something else that ends the node. The end
    /// after signals is in `tests/cli_smoke.rs`.
    #[tokio::test]
    async fn a_node_that_cannot_go_on_ends_with_2() {
        let fatal = Err(Answer {
            code: 2,
            stdout: String::new(),
            stderr: "fatal runtime error: \n".into(),
        });
        let dir = ScratchDir::new("zenon-app-cli").unwrap();
        let config = config_from_json(&quiet_config(&dir)).unwrap();
        let (never, now) = (CancellationToken::new(), CancellationToken::new());
        now.cancel();

        // While it runs, and while it stops after a signal.
        for shutdown in [&never, &now] {
            let node = Node::new(config.clone()).unwrap();
            let started = node.start().await;
            assert!(started.is_ok());
            // Its turn comes when the other one waits for a signal, or for a step of the stop.
            let failure = async { node.halted().cancel() };
            let ended = tokio::join!(biased; end(&node, started, shutdown), failure);
            assert_eq!(ended.0, fatal);
            assert!(matches!(node.start().await, Err(NodeError::NodeStopped)));
        }

        // Together with a signal: which one is seen first is chance.
        for _ in 0..8 {
            let node = Node::new(config.clone()).unwrap();
            node.halted().cancel();
            assert_eq!(run_until(&node, &now).await, fatal);
        }

        // While it starts, which fails for another reason.
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut config = config;
        config.net.listen_port = i64::from(taken.local_addr().unwrap().port());
        let node = Node::new(config.clone()).unwrap();
        assert_eq!(run_until(&node, &never).await.unwrap_err().code, 1);
        drop(node);
        let node = Node::new(config).unwrap();
        node.halted().cancel();
        assert_eq!(run_until(&node, &never).await, fatal);
    }

    /// Also while the stop waits for an RPC client, which has a second to finish its request.
    #[tokio::test]
    async fn a_failure_while_the_stop_waits_for_rpc_ends_with_2() {
        // Once more if the second was over before the failure came.
        for _ in 0..5 {
            let dir = ScratchDir::new("zenon-app-cli").unwrap();
            let mut config = config_from_json(&quiet_config(&dir)).unwrap();
            config.rpc.enable_http = true;
            (config.rpc.http_host, config.rpc.http_port) = ("127.0.0.1".into(), 0);
            let node = Node::new(config).unwrap();
            let shutdown = CancellationToken::new();
            let failure = async {
                while node.http_endpoint().ends_with(":0") {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                let address = node.http_endpoint();
                let mut client = TcpStream::connect(&address).await.unwrap();
                let request =
                    "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
                Content-Length: 9\r\n\r\n{";
                client.write_all(request.as_bytes()).await.unwrap();
                shutdown.cancel();
                while TcpStream::connect(&address).await.is_ok() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                node.halted().cancel();
                let still_open = client.try_read(&mut [0; 1]);
                still_open.is_err_and(|err| err.kind() == io::ErrorKind::WouldBlock)
            };
            let (ended, in_time) = tokio::join!(run_until(&node, &shutdown), failure);
            if in_time {
                assert_eq!(ended.unwrap_err().code, 2);
                return;
            }
        }
        panic!("the failure never came in time");
    }

    /// A chain that takes no more writes does not keep the node from stopping, nor from starting
    /// again.
    #[tokio::test]
    async fn a_halted_chain_ends_the_node_with_2() {
        let dir = ScratchDir::new("zenon-app-cli").unwrap();
        let config = config_from_json(&quiet_config(&dir)).unwrap();
        let node = Node::new(config.clone()).unwrap();
        let failure = async {
            let zenon = node.zenon().unwrap();
            let chain = zenon.chain();
            chain.halt(&chain.acquire_insert("a failed import"), &"half a rollback");
            // A producer is the next one to write, whatever it is.
            let transaction = chain.get_genesis_transaction();
            let producer = zenon.broadcaster();
            producer.create_momentum(transaction, Default::default());
        };
        let never = CancellationToken::new();
        let (ended, ()) = tokio::join!(run_until(&node, &never), failure);
        let ended = ended.unwrap_err();
        assert_eq!(ended.code, 2);
        let (reason, cause) = ended.stderr.split_once(", can't continue: ").unwrap();
        assert_eq!(
            reason,
            "fatal runtime error: canonical chain state uncertain after failed momentum insertion"
        );
        assert!(cause.ends_with(": half a rollback\n"), "{cause}");
        drop(node);

        let now = CancellationToken::new();
        now.cancel();
        let node = Node::new(config).unwrap();
        assert!(run_until(&node, &now).await.is_ok());
    }
}
