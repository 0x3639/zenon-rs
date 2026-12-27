#![forbid(unsafe_code)]

//! The `znnd` command line (go-zenon-v1 `cmd/znnd/main.go`), without its `rollback` command.

use std::env;
use std::fmt;
use std::io::{self, Write};
use std::process::ExitCode;

use zenon_common::cancel::CancellationToken;
use zenon_common::go_fmt::go_quote;
use zenon_common::{logs, metadata};
use zenon_node::node::Node;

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
    let answer = match process_args().and_then(parse) {
        Ok(flags) => run_node(&flags).err().unwrap_or_default(),
        Err(answer) => answer,
    };
    logs::flush_logging();
    // Whoever closed the output does not want it.
    let _ = io::stdout().write_all(answer.stdout.as_bytes());
    let _ = io::stderr().write_all(answer.stderr.as_bytes());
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
            let _ = writeln!(io::stderr(), "{warning}");
        }
        if flags.bool(PPROF_FLAG) {
            // It would show the state of the Go runtime.
            let _ = writeln!(
                io::stderr(),
                "warning: --pprof has no effect, this node has no pprof server"
            );
        }
        let node = Node::new(config).map_err(|err| failure("error", err))?;
        if let Err(err) = node.start().await {
            let _ = node.stop().await;
            return Err(failure("error", err));
        }
        run_until(&node, &shutdown).await
    })
}

/// Stops the started `node` once `shutdown` is requested or the node cannot go on.
async fn run_until(node: &Node, shutdown: &CancellationToken) -> Result<(), Answer> {
    let halted = node.zenon().ok().and_then(|zenon| zenon.halted());
    let halted = halted.unwrap_or_default();
    let fatal = tokio::select! {
        () = shutdown.cancelled() => None,
        () = halted.cancelled() => Some(node.fatal_error().unwrap_or_default()),
    };
    let stopped = node.stop().await;
    if let Some(err) = fatal {
        return Err(Answer::error(2, format_args!("fatal runtime error: {err}")));
    }
    stopped.map_err(|err| failure("shutdown error", err))
}

#[cfg(test)]
mod tests {
    use zenon_chain::ChainError;
    use zenon_common::fs_lock::ScratchDir;
    use zenon_common::types::Hash;
    use zenon_node::node::NodeError;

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

    /// The end after signals is in `tests/cli_smoke.rs`.
    #[tokio::test]
    async fn a_node_that_cannot_go_on_ends_with_2() {
        let dir = ScratchDir::new("zenon-app-cli").unwrap();
        let node = Node::new(config_from_json(&quiet_config(&dir)).unwrap()).unwrap();
        node.start().await.unwrap();
        node.zenon().unwrap().halted().unwrap().cancel();
        assert_eq!(
            run_until(&node, &CancellationToken::new()).await,
            Err(Answer {
                code: 2,
                stdout: String::new(),
                stderr: "fatal runtime error: \n".into(),
            })
        );
        assert!(matches!(node.start().await, Err(NodeError::NodeStopped)));
    }
}
