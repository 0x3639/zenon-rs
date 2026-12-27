//! Panics in a process of their own: the hook and the logger on stderr belong to the whole process.

use std::io::{self, Write};
use std::process::{Command, Stdio};

use zenon_common::logs;

/// Set for the process that panics.
const CHILD: &str = "ZENON_TEST_LOG_PANICS";

/// A panic is a line of the log, whatever it says, and also before the level is known.
#[test]
fn a_panic_is_a_line_of_the_log() {
    if std::env::var_os(CHILD).is_some() {
        logs::log_panics();
        write!(logs::Stderr, "before {CHILD}, ").unwrap();
        let panic = std::panic::catch_unwind(|| panic!("two\nlines"));
        assert!(panic.is_err());
        logs::init_logging("crit");
        zenon_common::zerror!("too much");
        io::stdout().flush().unwrap();
        logs::flush_logging("after\n");
        return;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_panic_is_a_line_of_the_log"])
        .env(CHILD, "1")
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .stdout(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    let lines: Vec<&str> = stderr.lines().collect();
    assert_eq!(lines.len(), 2, "{stderr}");
    assert!(
        lines[0].starts_with(&format!("before {CHILD}, 2")),
        "{stderr}"
    );
    let panic =
        "level=crit msg=panic thread=a_panic_is_a_line_of_the_log reason=\"two\\nlines\" at=";
    assert!(lines[0].contains(panic), "{stderr}");
    assert_eq!(lines[1], "after");
}
