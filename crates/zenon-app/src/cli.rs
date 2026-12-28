#![forbid(unsafe_code)]

//! The `znnd` command line (go-zenon-v1 `cmd/znnd/main.go`).

use std::fmt;
use std::io::{self, Write};
use std::panic::catch_unwind;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use zenon_common::cancel::CancellationToken;
use zenon_common::go_fmt::go_quote;
use zenon_common::{logs, metadata};
use zenon_node::node::{Node, NodeError};

use crate::action_license::LICENSE_TEXT;
use crate::config::{make_config, password_warning};
use crate::crash::{last_words, Crash, STOP_LIMIT};
use crate::error::AppError;
use crate::flags::{parse_root_flags, root_flag_set, HELP_FLAG, PPROF_FLAG, VERSION_FLAG};
use crate::goflag::{process_args, FlagError, FlagSet, ParsedFlags};
use crate::rollback;
use crate::signals::shutdown_requested;

/// The commands, each of them also a topic of `help`.
const COMMANDS: [&str; 5] = [ROLLBACK, "version", "license", "help", "h"];

/// The only one with flags of its own.
const ROLLBACK: &str = "rollback";

/// What a command line asks for that is not answered at once.
enum Task {
    Node(ParsedFlags),
    Rollback(Box<rollback::Request>),
}

/// The last words of the program, and its exit code.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Answer {
    code: u8,
    stdout: String,
    stderr: String,
}

impl Answer {
    pub(crate) fn text(stdout: String) -> Self {
        Self {
            stdout,
            ..Self::default()
        }
    }

    pub(crate) fn error(code: u8, stderr: fmt::Arguments<'_>) -> Self {
        Self {
            code,
            stderr: format!("{stderr}\n"),
            ..Self::default()
        }
    }

    /// A command line that is wrong: `error` and then the help.
    pub(crate) fn misuse(error: fmt::Arguments<'_>, usage: &str) -> Self {
        let mut answer = Self::error(1, error);
        answer.stderr.push_str(usage);
        answer
    }
}

fn usage() -> String {
    format!(
        "Usage: znnd [global options] [command]\n\
         \n\
         Commands:\n\
         \x20 rollback  Roll back local canonical chain (nom) offline to an earlier height\n\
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
        ROLLBACK => rollback::usage(),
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

/// Reads the command line, or answers it.
fn parse(args: Vec<String>) -> Result<Task, Answer> {
    let flags = parse_root_flags(args).map_err(|err| misuse(format_args!("{err}")))?;
    let first = flags.args().first();
    if flags.bool(HELP_FLAG) {
        return Err(match first {
            Some(arg) => misuse(format_args!(
                "error: unexpected argument {} after --help",
                go_quote(arg)
            )),
            None => Answer::text(usage()),
        });
    }
    if flags.bool(VERSION_FLAG) {
        return Err(Answer::text(version()));
    }
    match first.map(String::as_str) {
        None => Ok(Task::Node(flags)),
        Some(ROLLBACK) => {
            let request = rollback::parse(&flags, &flags.args()[1..])?;
            Ok(Task::Rollback(Box::new(request)))
        }
        Some(command) => Err(run_command(command, &flags.args()[1..])),
    }
}

fn misuse(error: fmt::Arguments<'_>) -> Answer {
    Answer::misuse(error, &usage())
}

fn run_command(command: &str, args: &[String]) -> Answer {
    if !COMMANDS.contains(&command) {
        return misuse(format_args!(
            "error: unknown subcommand {}",
            go_quote(command)
        ));
    }
    // These commands have no flags of their own.
    let flags = match FlagSet::new(Vec::new()).parse(args.iter().cloned()) {
        Ok(flags) => flags,
        Err(FlagError::Help) => return Answer::text(command_help(command)),
        Err(err) => return misuse(format_args!("{err}")),
    };
    match (command, flags.args().first().map(String::as_str)) {
        ("version", _) => Answer::text(version()),
        ("license", _) => Answer::text(format!("{LICENSE_TEXT}\n")),
        (_, None) => Answer::text(usage()),
        (_, Some(topic)) if COMMANDS.contains(&topic) => Answer::text(command_help(topic)),
        (_, Some(topic)) => Answer::error(3, format_args!("No help topic for '{topic}'")),
    }
}

/// Runs the `znnd` program and returns its exit code.
pub fn run() -> ExitCode {
    // Without a thread for the log it panics, which Rust itself explains.
    let answer = catch_unwind(|| answer(process_args(), STOP_LIMIT));
    ExitCode::from(answer.unwrap_or(2))
}

/// Does what `args` ask for, says how that went, and returns the exit code. A panic that nobody
/// recovers ends the process if the stop of the node takes longer than `limit`.
fn answer(args: Result<Vec<String>, String>, limit: Duration) -> u8 {
    let crash = Arc::new(Crash::default());
    crash.end_process(limit);
    let args = args.map_err(|err| Answer::error(1, format_args!("error: {err}")));
    let answer = match args.and_then(parse) {
        Ok(Task::Node(flags)) => run_node(&flags, &crash).err().unwrap_or_default(),
        Ok(Task::Rollback(request)) => run_rollback(*request).unwrap_or_else(|failed| failed),
        Err(answer) => answer,
    };
    last(&answer, &crash, logs::flush_logging)
}

/// Says how it went, and returns the exit code. `flush` writes the last words after the log. A panic
/// that ends the process counts more, also one that comes as late as in the flush.
fn last(answer: &Answer, crash: &Crash, flush: impl FnOnce(&str)) -> u8 {
    crash.end_if_panicked();
    // Whoever closed the output does not want it.
    let _ = io::stdout().write_all(answer.stdout.as_bytes());
    flush(&answer.stderr);
    crash.end_if_panicked();
    answer.code
}

/// `<what>: <err>`, with the exit code 2 for a chain with which no node can go on safely.
fn failure(what: &str, err: impl Into<AppError>) -> Answer {
    let err = err.into();
    let code = if err.is_fatal_state() { 2 } else { 1 };
    Answer::error(code, format_args!("{what}: {err}"))
}

/// Rolls the chain back, up to the end or to a signal.
fn run_rollback(request: rollback::Request) -> Result<Answer, Answer> {
    // It only waits for signals.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .map_err(|err| failure("error", err))?;
    let shutdown = runtime.block_on(async { shutdown_requested() });
    let shutdown = shutdown.map_err(|err| failure("error", err))?;
    Ok(rollback::run(&shutdown, request))
}

/// Runs a node until a signal or a failure stops it.
fn run_node(flags: &ParsedFlags, crash: &Crash) -> Result<(), Answer> {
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
        let _watching = crash.watch_while(&node);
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
        return Err(Answer {
            code: 2,
            stderr: last_words(&err),
            ..Answer::default()
        });
    }
    started.map_err(|err| failure("error", err))?;
    stopped.map_err(|err| failure("shutdown error", err))
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read};
    use std::process::{exit, Command, Stdio};
    use std::sync::Barrier;
    use std::thread;
    use std::time::Instant;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use zenon_chain::ChainError;
    use zenon_common::fs_lock::ScratchDir;
    use zenon_common::logs::{ChannelLogger, Level};
    use zenon_common::task::{Task, TaskGroup};
    use zenon_common::time::RealClock;
    use zenon_common::types::Hash;

    use super::*;
    use crate::config::config_from_json;
    use crate::controller::tests::{
        add_momentum, is_failed_write, lose_chain, lose_disk, quiet_config, Loss,
    };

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

    /// Requests the stop of `node`, and calls `failure` once that waits for an RPC client, which has
    /// a second to finish its request. Returns whether that was not over before.
    async fn while_it_stops(
        node: &Node,
        shutdown: &CancellationToken,
        failure: impl FnOnce(),
    ) -> bool {
        while node.http_endpoint().ends_with(":0") {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let address = node.http_endpoint();
        let mut client = TcpStream::connect(&address).await.unwrap();
        let request = "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
             Expect: 100-continue\r\nContent-Length: 9\r\n\r\n";
        client.write_all(request.as_bytes()).await.unwrap();
        // The stop does not wait for a connection that the server has not taken yet.
        let mut go_on = [0; 25];
        client.read_exact(&mut go_on).await.unwrap();
        assert_eq!(&go_on, b"HTTP/1.1 100 Continue\r\n\r\n");
        shutdown.cancel();
        while TcpStream::connect(&address).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        failure();
        let still_open = client.try_read(&mut [0; 1]);
        still_open.is_err_and(|err| err.kind() == io::ErrorKind::WouldBlock)
    }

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
            let failure = while_it_stops(&node, &shutdown, || node.halted().cancel());
            let (ended, in_time) = tokio::join!(run_until(&node, &shutdown), failure);
            if in_time {
                assert_eq!(ended.unwrap_err().code, 2);
                return;
            }
        }
        panic!("the failure never came in time");
    }

    /// A pillar that loses its chain ends its node, also one that is stopping. That chain does not
    /// keep the node from stopping, nor from starting again.
    #[tokio::test]
    async fn a_halted_chain_ends_the_node_with_2() {
        let dir = ScratchDir::new("zenon-app-cli").unwrap();
        let config = config_from_json(&quiet_config(&dir)).unwrap();
        let (never, now) = (CancellationToken::new(), CancellationToken::new());
        now.cancel();
        for how in [Loss::NotCached, Loss::FailedImport] {
            for shutdown in [&never, &now] {
                let node = Node::new(config.clone()).unwrap();
                let started = node.start().await;
                // Its turn comes when the other one waits for a signal, or for a step of the stop.
                let failure = async { lose_chain(&node, how) };
                let (ended, why) = tokio::join!(biased; end(&node, started, shutdown), failure);
                let ended = ended.unwrap_err();
                assert_eq!(ended.code, 2);
                assert_eq!(ended.stderr, format!("fatal runtime error: {why}\n"));
            }
        }
        let node = Node::new(config).unwrap();
        assert!(run_until(&node, &now).await.is_ok());
    }

    /// A momentum gets into the chain before it is on disk. If it can't be written the node ends
    /// with that error, whether it finds out while it runs or only in the stop. If it can, a stop
    /// is a stop.
    #[tokio::test]
    async fn a_failed_write_ends_the_node_with_2() {
        let (never, now) = (CancellationToken::new(), CancellationToken::new());
        now.cancel();
        for (disk_fails, shutdown) in [(true, &never), (true, &now), (false, &now)] {
            let dir = ScratchDir::new("zenon-app-cli").unwrap();
            let config = config_from_json(&quiet_config(&dir)).unwrap();
            let node = Node::new(config.clone()).unwrap();
            let started = node.start().await;
            assert!(started.is_ok());
            let added = add_momentum(&node);
            if disk_fails {
                lose_disk(&dir, true);
            }
            let ended = end(&node, started, shutdown);
            let ended = tokio::time::timeout(Duration::from_secs(60), ended).await;
            let ended = ended.expect("the node goes on");
            drop(node);

            if disk_fails {
                let ended = ended.unwrap_err();
                assert_eq!(ended.code, 2);
                let why = ended.stderr.strip_prefix("fatal runtime error: ");
                assert!(why.is_some_and(is_failed_write), "{}", ended.stderr);
                lose_disk(&dir, false);
            } else {
                assert_eq!(ended, Ok(()));
            }
            let again = Node::new(config).unwrap();
            let chain = again.zenon().unwrap().chain();
            let stored = chain.get_frontier_momentum_store().unwrap().identifier();
            assert_eq!(stored.unwrap() == added, !disk_fails);
        }
    }

    /// The configuration of the process that [`crashing`] starts.
    const CONFIG: &str = "ZENON_TEST_CRASH_CONFIG";
    /// What happens in it.
    const HOW: &str = "ZENON_TEST_CRASH_HOW";

    /// Runs the test `name` once more as [`crash_of_a_process`], in which `how` happens once the
    /// node says `when`. Returns its exit code and what it said.
    fn crashing(name: &str, how: &str, when: &str) -> (Option<i32>, String) {
        let dir = ScratchDir::new("zenon-app-cli").unwrap();
        let config = dir.path().join("config.json");
        std::fs::write(&config, quiet_config(&dir)).unwrap();
        let mut process = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("cli::tests::{name}"), "--nocapture"])
            .envs([(CONFIG, config.as_os_str()), (HOW, how.as_ref())])
            .env_remove("RUST_BACKTRACE")
            .env_remove("RUST_LIB_BACKTRACE")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stderr = String::new();
        let mut pipe = BufReader::new(process.stderr.take().unwrap());
        while !stderr.contains(when) {
            assert_ne!(pipe.read_line(&mut stderr).unwrap(), 0, "{how}: {stderr}");
        }
        drop(process.stdin.take());
        pipe.read_to_string(&mut stderr).unwrap();
        (process.wait().unwrap().code(), stderr)
    }

    /// Whether this is the process in which something happens, and what.
    fn crash_of_a_process() -> Option<String> {
        std::env::var(HOW).ok()
    }

    /// Runs `znnd` in this process, and `crash` when [`crashing`] says so.
    fn run_and(crash: impl FnOnce() + Send + 'static, limit: Duration) -> ! {
        let told = thread::spawn(|| {
            let _ = io::stdin().read(&mut [0]);
            crash();
        });
        let config = std::env::var(CONFIG).unwrap();
        let code = answer(Ok(vec!["--config".into(), config]), limit);
        let _ = told.join();
        exit(code.into())
    }

    /// The last words of the process name one panic, whose reason ends with `reason`. Its line, and no
    /// other one, says how it came to that.
    fn assert_last_words(how: &str, stderr: &str, reason: &str) {
        let last = stderr.lines().last().unwrap();
        let words = last.strip_prefix("fatal runtime error: panic: ");
        let words = words.and_then(|words| words.split_once(concat!(" (at ", file!(), ":")));
        let named = words.map_or("", |(named, _)| named);
        assert!(
            !named.is_empty() && named.ends_with(reason),
            "{how}: {stderr}"
        );
        assert_eq!(stderr.matches("fatal runtime error: ").count(), 1, "{how}");
        let traces = stderr.lines().filter(|line| line.contains(" backtrace="));
        let traces: Vec<&str> = traces.collect();
        assert_eq!(traces.len(), 1, "{how}: {stderr}");
        let named = format!(" reason=\"{named}\" ");
        assert!(traces[0].contains(&named), "{how}: {stderr}");
        assert!(traces[0].contains(" level=crit "), "{how}: {stderr}");
    }

    /// Whatever kind of task it is in, and whoever catches it: a panic stops the node.
    #[test]
    fn a_panic_in_a_task_ends_a_running_node_with_2() {
        let name = "a_panic_in_a_task_ends_a_running_node_with_2";
        if let Some(how) = crash_of_a_process() {
            let crash = move || {
                let runtime = tokio::runtime::Runtime::new().unwrap();
                let _entered = runtime.enter();
                let gone = match &*how {
                    "plain spawn" => {
                        let task = tokio::spawn(async { panic!("in a plain spawn") });
                        runtime.block_on(task).is_err()
                    }
                    "join set" => runtime.block_on(async {
                        let mut tasks = tokio::task::JoinSet::new();
                        tasks.spawn(async { panic!("in a join set") });
                        tasks.join_next().await.unwrap().is_err()
                    }),
                    "spawn blocking" => {
                        let task = tokio::task::spawn_blocking(|| panic!("in a spawn blocking"));
                        runtime.block_on(task).is_err()
                    }
                    "thread" => thread::spawn(|| panic!("in a thread")).join().is_err(),
                    "group async" => {
                        let tasks = TaskGroup::new();
                        tasks.spawn_async(|_| async { panic!("in a group async") });
                        runtime.block_on(tasks.cancel_and_join_all()).is_err()
                    }
                    "group thread" => {
                        let tasks = TaskGroup::new();
                        let started =
                            tasks.spawn_os_thread("worker", |_| panic!("in a group thread"));
                        started.is_ok() && tasks.cancel_and_join_all_blocking().is_err()
                    }
                    "task" => {
                        let task = Task::spawn_blocking(|_| panic!("in a task"));
                        runtime.block_on(task.finished_token().cancelled());
                        true
                    }
                    how => unreachable!("{how}"),
                };
                assert!(gone);
            };
            run_and(crash, STOP_LIMIT);
        }
        let hows = [
            "plain spawn",
            "join set",
            "spawn blocking",
            "thread",
            "group async",
            "group thread",
            "task",
        ];
        thread::scope(|all| {
            for how in hows {
                all.spawn(move || {
                    let (code, stderr) = crashing(name, how, "zenon node started");
                    assert_eq!(code, Some(2), "{how}: {stderr}");
                    assert_last_words(how, &stderr, &format!("in a {how}"));
                    // It has stopped like any other node.
                    assert!(stderr.contains("releasing dataDir lock"), "{how}: {stderr}");
                });
            }
        });
    }

    /// Panics on a thread that nobody asks how it ended.
    fn panic_elsewhere(reason: &'static str) {
        let ended = thread::spawn(move || panic!("{reason}")).join();
        assert!(ended.is_err());
    }

    struct Panics;

    impl zenon_chain::MomentumEventListener for Panics {
        fn insert_momentum(&self, _: &zenon_nom::DetailedMomentum) {
            panic!("in the middle of an import");
        }

        fn delete_momentum(&self, _: &zenon_nom::DetailedMomentum) {}
    }

    /// Lets `how` happen to a node, and ends like `znnd` does then.
    async fn crash_at_some_time(how: &str) -> ! {
        logs::init_logging("info");
        let crash = Arc::new(Crash::default());
        let limit = match how {
            "a stop without an end" => Duration::from_millis(50),
            _ => STOP_LIMIT,
        };
        let (first_is_told, other_is_written) = (Barrier::new(2), Barrier::new(2));
        let turns = Arc::new((first_is_told, other_is_written));
        if how == "the first one last" {
            let (crash, turns) = (Arc::clone(&crash), Arc::clone(&turns));
            logs::log_panics(move |why, write| {
                let write = |is_first: bool| {
                    if thread::current().name() == Some("the first one") {
                        turns.0.wait();
                        turns.1.wait();
                    }
                    write(is_first);
                };
                crash.end_for(why, limit, &write);
            });
        } else {
            crash.end_process(limit);
        }
        if how == "no node yet" {
            panic_elsewhere("no node yet");
            exit(0);
        }
        let config = std::fs::read(std::env::var(CONFIG).unwrap()).unwrap();
        let mut config = config_from_json(&config).unwrap();
        config.rpc.enable_http = true;
        (config.rpc.http_host, config.rpc.http_port) = ("127.0.0.1".into(), 0);
        let node = Node::new(config).unwrap();
        crash.watch(&node);
        let shutdown = CancellationToken::new();
        let ended = match how {
            "a start" => {
                panic_elsewhere("a start");
                run_until(&node, &shutdown).await
            }
            "a stop" | "a stop without an end" => {
                let failure = async {
                    let reason = if how == "a stop" { "a stop" } else { "no end" };
                    let fail = || panic_elsewhere(reason);
                    if !while_it_stops(&node, &shutdown, fail).await {
                        exit(NOT_IN_TIME);
                    }
                    if how != "a stop" {
                        // Like a task that never ends.
                        thread::sleep(Duration::from_secs(60));
                    }
                };
                tokio::join!(run_until(&node, &shutdown), failure).0
            }
            "the main thread" => {
                node.start().await.unwrap();
                panic!("the main thread");
            }
            "an import" => {
                node.start().await.unwrap();
                node.zenon().unwrap().chain().register(Arc::new(Panics));
                thread::scope(|import| {
                    let import = import.spawn(|| add_momentum(&node));
                    assert!(import.join().is_err());
                });
                end(&node, Ok(()), &shutdown).await
            }
            "many at once" => {
                node.start().await.unwrap();
                let now = Arc::new(Barrier::new(16));
                let panic = |n: u8, now: Arc<Barrier>| {
                    move || {
                        now.wait();
                        panic!("number {n} of many")
                    }
                };
                let all: Vec<_> = (0..16)
                    .map(|n| thread::spawn(panic(n, Arc::clone(&now))))
                    .collect();
                for one in all {
                    assert!(one.join().is_err());
                }
                end(&node, Ok(()), &shutdown).await
            }
            "the first one last" => {
                node.start().await.unwrap();
                let first = thread::Builder::new().name("the first one".into());
                let first = first.spawn(|| panic!("the first one last")).unwrap();
                turns.0.wait();
                panic_elsewhere("another one");
                turns.1.wait();
                assert!(first.join().is_err());
                end(&node, Ok(()), &shutdown).await
            }
            "after the stop" => {
                shutdown.cancel();
                let ended = run_until(&node, &shutdown).await;
                assert_eq!(ended, Ok(()));
                panic_elsewhere("after the stop");
                ended
            }
            how => unreachable!("{how}"),
        };
        drop(node);
        let answer = ended.err().unwrap_or_default();
        exit(last(&answer, &crash, logs::flush_logging).into())
    }

    /// The panic came when the stop was over.
    const NOT_IN_TIME: i32 = 99;

    /// Whenever a panic comes, and also if the stop after it never ends. The node is stopped if there
    /// is one, unless that is up to the thread that panics.
    #[test]
    fn a_panic_ends_the_process_with_2_at_any_time() {
        let name = "a_panic_ends_the_process_with_2_at_any_time";
        if let Some(how) = crash_of_a_process() {
            // The node of `znnd` starts and stops on a thread of this name.
            let main = thread::Builder::new().name("main".into());
            let main = main.spawn(move || {
                let runtime = tokio::runtime::Runtime::new().unwrap();
                runtime.block_on(crash_at_some_time(&how))
            });
            main.unwrap().join().unwrap();
        }
        let hows = [
            ("no node yet", "no node yet", false),
            ("a start", "a start", true),
            ("a stop", "a stop", true),
            ("a stop without an end", "no end", false),
            ("the main thread", "the main thread", false),
            ("an import", "in the middle of an import", true),
            ("many at once", " of many", true),
            ("the first one last", "the first one last", true),
            ("after the stop", "after the stop", true),
        ];
        thread::scope(|all| {
            for (how, reason, stops) in hows {
                all.spawn(move || {
                    let start = Instant::now();
                    let mut ended = crashing(name, how, "");
                    for _ in 0..4 {
                        if ended.0 == Some(NOT_IN_TIME) {
                            ended = crashing(name, how, "");
                        }
                    }
                    let (code, stderr) = ended;
                    assert_eq!(code, Some(2), "{how}: {stderr}");
                    assert_last_words(how, &stderr, reason);
                    let stopped = stderr.contains("releasing dataDir lock");
                    assert_eq!(stopped, stops, "{how}: {stderr}");
                    assert!(
                        start.elapsed() < STOP_LIMIT,
                        "{how} takes as long as it may"
                    );
                });
            }
        });
    }

    /// Runs a node that has no port to listen on, and ends like `znnd` with the exit code `code`.
    /// Something panics while the last lines are written.
    fn crash_in_the_last_flush(how: &str, code: u8) -> ! {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, text: &[u8]) -> io::Result<usize> {
                Ok(text.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                panic!("the log thread");
            }
        }

        logs::init_logging("info");
        let crash = Arc::new(Crash::default());
        let told = Arc::new(Barrier::new(2));
        if how == "a slow thread" {
            let (crash, told) = (Arc::clone(&crash), Arc::clone(&told));
            logs::log_panics(move |why, write| {
                let write = |is_first: bool| {
                    told.wait();
                    // The flush ends before the thread does anything more.
                    thread::sleep(Duration::from_millis(500));
                    write(is_first);
                };
                crash.end_for(why, STOP_LIMIT, &write);
            });
        } else {
            crash.end_process(STOP_LIMIT);
        }

        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = taken.local_addr().unwrap().port().to_string();
        let args = ["--config", &std::env::var(CONFIG).unwrap(), "--port", &port];
        let flags = parse_root_flags(args.map(String::from)).unwrap();
        let mut answer = run_node(&flags, &crash).unwrap_err();
        assert_eq!(answer.code, 1);
        if code == 0 {
            answer = Answer::default();
        }
        let flush = |text: &str| {
            logs::flush_logging(text);
            match how {
                "the log thread" => {
                    ChannelLogger::with_writer(Level::Info, Arc::new(RealClock), Broken).flush()
                }
                "another thread" => panic_elsewhere("another thread"),
                "a slow thread" => {
                    thread::spawn(|| panic!("a slow thread"));
                    told.wait();
                    return;
                }
                how => unreachable!("{how}"),
            }
            // Nobody is left to stop a node, so the thread that panics ends the process.
            exit(NOT_AT_ONCE)
        };
        exit(last(&answer, &crash, flush).into())
    }

    /// The panic has not ended the process.
    const NOT_AT_ONCE: i32 = 98;

    /// `znnd` has stopped its node then, and knows its exit code.
    #[test]
    fn a_panic_in_the_last_flush_ends_the_process_with_2() {
        let name = "a_panic_in_the_last_flush_ends_the_process_with_2";
        if let Some(how) = crash_of_a_process() {
            let (how, code) = how.split_once(", ").unwrap();
            crash_in_the_last_flush(how, code.parse().unwrap());
        }
        thread::scope(|all| {
            for how in ["the log thread", "another thread", "a slow thread"] {
                for code in 0..=1 {
                    all.spawn(move || {
                        let what = format!("{how}, {code}");
                        let (ended, stderr) = crashing(name, &what, "");
                        assert_eq!(ended, Some(2), "{what}: {stderr}");
                        assert_last_words(&what, &stderr, how);
                        let failed = stderr.lines().any(|line| line.starts_with("error: "));
                        assert_eq!(failed, code == 1, "{what}: {stderr}");
                    });
                }
            }
        });
    }
}
