//! Panics in a process of their own: the hook and the logger on stderr belong to the whole process.

use std::io::{self, Read, Write};
use std::panic::{catch_unwind, resume_unwind};
use std::process::{exit, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tokio::task::JoinSet;
use zenon_common::logs;
use zenon_common::panics::{recover, Recover};
use zenon_common::task::{Task, TaskGroup};

/// Set for the process that panics.
const CHILD: &str = "ZENON_TEST_LOG_PANICS";

/// The process that runs `test` alone.
fn child(test: &str) -> Command {
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", test])
        .env(CHILD, "1")
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .stdout(Stdio::null());
    child
}

fn is_child() -> bool {
    std::env::var_os(CHILD).is_some()
}

fn log_all_panics() {
    let is_first = AtomicBool::new(true);
    logs::log_panics(move |_, write| write(is_first.swap(false, Ordering::Relaxed)));
}

/// Panics with `reason` on a thread called `name`.
fn panic_on(name: &str, reason: &'static str) {
    let thread = std::thread::Builder::new().name(name.into());
    let thread = thread.spawn(move || panic!("{reason}")).unwrap();
    assert!(thread.join().is_err());
}

/// A panic is a line of the log, whatever it says, and also before the level is known.
#[test]
fn a_panic_is_a_line_of_the_log() {
    if is_child() {
        log_all_panics();
        write!(logs::Stderr, "before {CHILD}, ").unwrap();
        panic_on("other", "two\nlines");
        logs::init_logging("crit");
        zenon_common::zerror!("too much");
        io::stdout().flush().unwrap();
        logs::flush_logging("after\n");
        return;
    }
    let out = child("a_panic_is_a_line_of_the_log").output().unwrap();
    assert!(out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    let lines: Vec<&str> = stderr.lines().collect();
    assert_eq!(lines.len(), 2, "{stderr}");
    assert!(
        lines[0].starts_with(&format!("before {CHILD}, 2")),
        "{stderr}"
    );
    let panic = " level=crit msg=panic thread=other reason=\"two\\nlines\" at=";
    assert!(lines[0].contains(panic), "{stderr}");
    assert_eq!(lines[1], "after");
}

/// The first panic may be the last thing that a process does, and so may every one on the main
/// thread.
#[test]
fn a_panic_that_may_end_the_process_is_written_at_once() {
    // That is what the main thread is called, on which the harness runs no test.
    let threads = ["other", "main"];
    if let Some(panics) = std::env::var_os(CHILD) {
        log_all_panics();
        for thread in &threads[..panics.len()] {
            panic_on(thread, "last");
        }
        exit(0);
    }
    for panics in ["1", "12"] {
        let mut child = child("a_panic_that_may_end_the_process_is_written_at_once");
        let out = child.env(CHILD, panics).output().unwrap();
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(stderr.lines().count(), panics.len(), "{stderr}");
        for (line, thread) in stderr.lines().zip(threads) {
            let panic = format!(" msg=panic thread={thread} reason=last ");
            assert!(line.contains(&panic), "{stderr}");
        }
    }
}

/// Whoever can cause a panic that is caught cannot hold up the node with it.
#[test]
fn panics_do_not_add_up_when_nobody_reads() {
    if is_child() {
        log_all_panics();
        let start = Instant::now();
        // More than a pipe holds.
        let _ = logs::Stderr.write_all(&[b'\n'; 1 << 20]);
        for _ in 0..20 {
            panic_on("other", "again");
        }
        exit(i32::from(start.elapsed() > Duration::from_secs(10)));
    }
    let (mut reader, writer) = io::pipe().unwrap();
    let mut child = child("panics_do_not_add_up_when_nobody_reads");
    let status = child.stderr(writer).status().unwrap();
    assert!(status.success(), "they waited for a reader");
    drop(child);
    reader.read_exact(&mut [0]).unwrap();
}

/// The failure that ends a process is logged also if nobody has set up the log.
#[test]
fn a_crit_line_needs_no_level() {
    if is_child() {
        zenon_common::zerror!("too much");
        zenon_common::zcrit!(target: "t", reason = "it", "gone");
        exit(0);
    }
    let out = child("a_crit_line_needs_no_level").output().unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.ends_with(" level=crit msg=gone reason=it\n"),
        "{stderr}"
    );
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
}

/// A hook that panics ends the process, also for a panic that is caught. So there is none without a
/// thread for the log, for whose stack the setting of the child leaves no room.
#[test]
fn a_process_without_a_thread_for_the_log_goes_on() {
    let name = "a_process_without_a_thread_for_the_log_goes_on";
    if is_child() {
        assert!(catch_unwind(log_all_panics).is_err());
        assert!(catch_unwind(|| panic!("caught")).is_err());
        exit(0);
    }
    let mut child = child(name);
    child.args(["--nocapture", "--test-threads=1"]);
    let out = child.env("RUST_MIN_STACK", "1152921504606846976").output();
    let out = out.unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{}: {stderr}", out.status);
    assert!(stderr.contains("caught"), "{stderr}");
}

/// Whatever catches a panic afterwards, it is told unless somebody recovers it. Each one is told
/// before it is logged.
#[test]
fn a_panic_that_nobody_recovers_is_told_first() {
    let name = "a_panic_that_nobody_recovers_is_told_first";
    if is_child() {
        let (tell, told) = mpsc::channel();
        logs::init_logging("debug");
        logs::log_panics(move |why, write| {
            tell.send(why.to_owned()).unwrap();
            write!(logs::Stderr, "told ").unwrap();
            write(why.contains(WITH_A_BACKTRACE));
        });
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(panic_everywhere());
        logs::flush_logging("");
        let told: Vec<String> = told.try_iter().collect();
        assert_eq!(told.len(), NOT_RECOVERED.len(), "{told:?}");
        for (told, reason) in told.iter().zip(NOT_RECOVERED) {
            let at = concat!(" (at ", file!(), ":");
            assert!(told.starts_with(&format!("panic: {reason}{at}")), "{told}");
        }
        exit(0);
    }
    let out = child(name).output().unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success(), "{stderr}");
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|line| line.contains(" msg=panic "))
        .collect();
    let mut not_recovered = NOT_RECOVERED.iter();
    for line in &lines {
        let level = if line.starts_with("told ") {
            let reason = format!(" reason=\"{}\" ", not_recovered.next().unwrap());
            assert!(line.contains(&reason), "{line}");
            "crit"
        } else {
            assert!(line.contains(" reason=recovered "), "{line}");
            "error"
        };
        assert!(line.contains(&format!(" level={level} ")), "{line}");
    }
    assert_eq!(not_recovered.next(), None);
    assert_eq!(lines.len(), NOT_RECOVERED.len() + RECOVERED);
    // One shows how it came to that, and who is told says which.
    let traces: Vec<_> = lines
        .iter()
        .filter(|line| line.contains(" backtrace="))
        .collect();
    assert_eq!(traces.len(), 1, "{stderr}");
    let reason = format!(" reason=\"{WITH_A_BACKTRACE}\" ");
    assert!(traces[0].contains(&reason), "{}", traces[0]);
    assert!(traces[0].contains("panic_everywhere"), "{}", traces[0]);
}

/// One of [`NOT_RECOVERED`].
const WITH_A_BACKTRACE: &str = "after a recovered call";

/// The panics of [`panic_everywhere`] that end a node.
const NOT_RECOVERED: [&str; 11] = [
    "plain spawn",
    "join set",
    "spawn blocking",
    "std thread",
    "group async",
    "group thread",
    "task blocking",
    "between the polls",
    "thread of a recovered call",
    "task of a recovered call",
    "after a recovered call",
];
/// How many others there are.
const RECOVERED: usize = 5;

/// Panics once in each kind of task, all of which catch it.
async fn panic_everywhere() {
    assert!(tokio::spawn(async { panic!("plain spawn") }).await.is_err());
    let mut set = JoinSet::new();
    set.spawn(async { panic!("join set") });
    assert!(set.join_next().await.unwrap().is_err());
    let blocking = tokio::task::spawn_blocking(|| panic!("spawn blocking"));
    assert!(blocking.await.is_err());
    panic_on("other", "std thread");

    let group = TaskGroup::new();
    let task = group.spawn_async(|_| async { panic!("group async") });
    task.finished_token().cancelled().await;
    let task = group.spawn_os_thread("worker", |_| panic!("group thread"));
    task.unwrap().finished_token().cancelled().await;
    let task = Task::spawn_blocking(|_| panic!("task blocking"));
    task.finished_token().cancelled().await;

    // Another task of the same thread, while the recovered one waits.
    let (tell, mut told) = tokio::sync::oneshot::channel::<()>();
    let waits = Recover(Box::pin(async {
        assert!(tokio::spawn(async { panic!("between the polls") })
            .await
            .is_err());
        drop(tell);
        panic!("recovered")
    }));
    assert!(waits.await.is_err());
    assert!(told.try_recv().is_err());

    // Work for a recovered call is recovered only where it says so itself.
    let call = || std::thread::spawn(|| panic!("thread of a recovered call")).join();
    assert!(recover(call).unwrap().is_err());
    let call = || std::thread::spawn(|| recover(|| panic!("recovered"))).join();
    let call = || resume_unwind(call().unwrap().unwrap_err());
    assert!(recover::<()>(call).is_err());
    let call = Recover(Box::pin(async {
        tokio::spawn(async { panic!("task of a recovered call") }).await
    }));
    assert!(call.await.unwrap().is_err());

    assert!(recover(|| recover(|| panic!("recovered")).is_err() && panic!("recovered")).is_err());
    let nested = recover(|| recover(|| panic!("recovered")).is_err());
    assert!(nested.unwrap());
    assert!(catch_unwind(|| panic!("after a recovered call")).is_err());
}
