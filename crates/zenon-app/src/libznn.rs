//! C-ABI shared library (`libznn`) entry points (go-zenon-v1 `cmd/libznn/exports.go`).
//!
//! `unsafe` in this crate is strictly confined to the C FFI boundary in this file:
//! `#[unsafe(no_mangle)]`, `CStr::from_ptr` (guarded by a null-pointer check), and [`recover`] so
//! Rust panics never unwind across `extern "C"`.

use std::any::Any;
use std::ffi::{c_char, c_int, CStr};
use std::io::{self, Write};
use std::mem;
use std::panic::catch_unwind;
use std::sync::{Arc, LazyLock};

use zenon_common::logs;
use zenon_common::panics::recover;

use crate::controller::Controller;

struct Libznn {
    rt: tokio::runtime::Runtime,
    controller: Arc<Controller>,
}

/// `None` if the library did not start, for which the calls have no other answer either. That is so
/// if the host can start no thread at all. If it can start some of the workers of the runtime but not
/// all, `build` does not return: tokio 1.54.1 waits for the ones that it has.
static LIBZNN: LazyLock<Option<Libznn>> = LazyLock::new(|| {
    let start = || {
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        let rt = builder.enable_all().build()?;
        let controller = Controller::new(io::stdout(), logs::Stderr);
        // Until here a panic is for the hook of the host, which needs no thread.
        controller.crash.halt_node();
        io::Result::Ok(Libznn { rt, controller })
    };
    let why = match catch_unwind(start) {
        Ok(Ok(libznn)) => return Some(libznn),
        Ok(Err(err)) => err.to_string(),
        Err(panic) => panic_text(&*panic).to_owned(),
    };
    // Not through the log: there may be no thread for it.
    let _ = writeln!(io::stderr(), "libznn: start async runtime: {why}");
    None
});

/// Runs `call`, which the host process makes as `name`. A panic ends here, with a line on stderr.
fn guarded<T>(name: &str, call: impl FnOnce(&Libznn) -> T) -> Option<T> {
    let answer = || {
        let libznn = LIBZNN.as_ref()?;
        match recover(|| call(libznn)) {
            Ok(answer) => Some(answer),
            Err(panic) => {
                let reason = panic_text(&*panic);
                let controller = &libznn.controller;
                controller.say(format_args!("recovered panic in {name}: {reason}"));
                controller.flush();
                None
            }
        }
    };
    // What a panic leaves behind may panic itself when it is dropped, so the last one is not.
    recover(answer).unwrap_or_else(|panic| {
        mem::forget(panic);
        None
    })
}

fn panic_text(panic: &(dyn Any + Send)) -> &str {
    let text = panic.downcast_ref::<String>().map(String::as_str);
    text.or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("unknown reason")
}

/// Starts a node with the configuration in the default data directory, and returns when it runs.
/// The arguments of the host process are its own.
#[unsafe(no_mangle)]
pub extern "C" fn RunNode() {
    guarded("RunNode", |libznn| {
        libznn.rt.block_on(libznn.controller.run_default())
    });
}

/// Starts a node with the configuration `config_json`, the text of a `config.json`.
///
/// Returns `0` when it runs, and `1` for `NULL`, a blank or wrong text, when it does not start, or
/// when a node is running already. A wrong text and a failed start are explained on stderr.
///
/// # Safety
///
/// When `config_json` is non-null, it must point to a valid NUL-terminated C string
/// readable for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn RunNodeWithConfig(config_json: *const c_char) -> c_int {
    if config_json.is_null() {
        return 1;
    }
    // SAFETY: Caller guarantees non-null `config_json` points to a valid
    // NUL-terminated C string for the duration of this FFI call.
    let json = unsafe { CStr::from_ptr(config_json) }.to_bytes();
    guarded("RunNodeWithConfig", |libznn| {
        let run = libznn.controller.run_with_config_json(json);
        libznn.rt.block_on(run)
    })
    .unwrap_or(1)
}

/// Stops the running node and returns when it is gone. Without a node it does nothing.
#[unsafe(no_mangle)]
pub extern "C" fn StopNode() {
    guarded("StopNode", |libznn| {
        libznn.rt.block_on(libznn.controller.stop());
    });
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::ffi::CString;
    use std::panic::panic_any;
    use std::process::Command;
    use std::thread;
    use std::time::{Duration, Instant};

    use zenon_common::fs_lock::ScratchDir;

    use super::*;
    use crate::config::config_from_json;
    use crate::controller::tests::quiet_config;

    /// Helper mirroring Go `cmd/libznn/test_helpers.go:runNodeWithConfigString`.
    fn run_node_with_config_str(s: Option<&str>) -> c_int {
        match s {
            None => unsafe { RunNodeWithConfig(std::ptr::null()) },
            Some(text) => {
                let cs = CString::new(text).expect("no interior NUL");
                unsafe { RunNodeWithConfig(cs.as_ptr()) }
            }
        }
    }

    /// 1:1 port of Go `TestRunNodeWithConfig_NilReturnsError`.
    #[test]
    fn test_run_node_with_config_nil_returns_error() {
        assert_eq!(run_node_with_config_str(None), 1);
    }

    /// 1:1 port of Go `TestRunNodeWithConfig_EmptyReturnsError`.
    #[test]
    fn test_run_node_with_config_empty_returns_error() {
        assert_eq!(run_node_with_config_str(Some("")), 1);
    }

    /// 1:1 port of Go `TestRunNodeWithConfig_MalformedJSONReturnsError`.
    #[test]
    fn test_run_node_with_config_malformed_json_returns_error() {
        assert_eq!(run_node_with_config_str(Some("{not-valid-json")), 1);
    }

    /// Guard check: invalid UTF-8 bytes at the C FFI boundary must return 1 cleanly.
    #[test]
    fn test_run_node_with_config_invalid_utf8_returns_error() {
        let bytes: [u8; 3] = [0xff, 0xfe, 0x00];
        let rc = unsafe { RunNodeWithConfig(bytes.as_ptr().cast::<c_char>()) };
        assert_eq!(rc, 1);
    }

    /// Bytes that are no UTF-8 are replaced inside a text, as Go does it.
    #[test]
    fn host_config_is_read_like_go_v1() {
        let cfg = config_from_json(b"{\"Name\":\"a\xffb\"}").expect("a config");
        assert_eq!(cfg.name, "a\u{fffd}b");
        assert_eq!(run_node_with_config_str(Some(" \n\u{a0}")), 1);
    }

    /// StopNode before start is a safe no-op.
    #[test]
    fn test_stop_node_before_start_is_noop() {
        StopNode();
    }

    /// `TestControllerMutexNeverLeakedAfterRecoveredPanic`: a panic does not leave the library.
    #[test]
    fn a_panic_ends_at_the_boundary() {
        assert_eq!(
            guarded("RunNode", |_| panic!("on {}", "purpose")),
            None::<()>
        );
        /// Panics so many times when it is dropped, each time with the rest.
        struct Again(u8);
        impl Drop for Again {
            fn drop(&mut self) {
                if self.0 > 0 {
                    panic_any(Again(self.0 - 1));
                }
            }
        }
        assert_eq!(guarded("RunNode", |_| panic_any(Again(2))), None::<()>);
        assert_eq!(guarded("RunNode", |_| 7), Some(7));
        let text = |call: fn()| panic_text(&*catch_unwind(call).unwrap_err()).to_owned();
        assert_eq!(text(|| panic!("on {}", "purpose")), "on purpose");
        assert_eq!(text(|| panic!("plain")), "plain");
    }

    /// No call may end the host because the library cannot start, also none after the first. Tokio
    /// panics over the first setting. The second one leaves no thread any room for its stack, so
    /// there is none for the log either.
    #[test]
    fn a_runtime_that_does_not_start_is_an_answer() {
        const HOST: &str = "ZENON_TEST_LIBZNN_CANNOT_START";
        // The host is this test, started again: the library starts once in a process.
        if env::var_os(HOST).is_some() {
            assert_eq!(run_node_with_config_str(Some("{")), 1);
            assert_eq!(run_node_with_config_str(Some("{")), 1);
            return StopNode();
        }
        let name = "libznn::tests::a_runtime_that_does_not_start_is_an_answer";
        for (setting, value, why) in [
            ("TOKIO_WORKER_THREADS", "0", "TOKIO_WORKER_THREADS"),
            ("RUST_MIN_STACK", "1152921504606846976", "thread"),
        ] {
            let out = Command::new(env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture", "--test-threads=1"])
                .env(HOST, "1")
                .env_remove("TOKIO_WORKER_THREADS")
                .env_remove("RUST_MIN_STACK")
                .env(setting, value)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{setting}: {}: {stderr}", out.status);
            let said = stderr.lines().filter(|line| line.starts_with("libznn: "));
            let said: Vec<&str> = said.collect();
            assert_eq!(said.len(), 1, "{setting}: {stderr}");
            assert!(said[0].starts_with("libznn: start async runtime: "));
            assert!(said[0].contains(why), "{setting}: {stderr}");
        }
    }

    /// go-zenon-v1 ends the host with its node.
    #[test]
    fn a_panic_stops_the_node_but_not_its_host() {
        const CONFIG: &str = "ZENON_TEST_LIBZNN_PANIC_CONFIG";
        let reasons = ["the first node", "the second node"];
        // The host is this test, started again: the hook belongs to the whole process.
        if let Ok(config) = env::var(CONFIG) {
            for reason in reasons {
                // The next node runs as soon as the last one has stopped.
                let start = Instant::now();
                while run_node_with_config_str(Some(&config)) != 0 {
                    assert!(start.elapsed() < Duration::from_secs(60), "{reason}");
                    thread::sleep(Duration::from_millis(5));
                }
                assert!(thread::spawn(move || panic!("{reason}")).join().is_err());
            }
            return StopNode();
        }
        let dir = ScratchDir::new("zenon-app-libznn").unwrap();
        let config = String::from_utf8(quiet_config(&dir)).unwrap();
        let name = "libznn::tests::a_panic_stops_the_node_but_not_its_host";
        let out = Command::new(env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(CONFIG, config)
            .env_remove("RUST_BACKTRACE")
            .env_remove("RUST_LIB_BACKTRACE")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{}: {stderr}", out.status);
        let said = stderr.lines().filter(|line| line.starts_with("libznn: "));
        let said: Vec<&str> = said.collect();
        assert_eq!(said.len(), 2, "{stderr}");
        for (said, reason) in said.iter().zip(reasons) {
            let why = "libznn: fatal runtime node error; stopping node: panic: ";
            let why = format!("{why}{reason} (at {}:", file!());
            assert!(said.starts_with(&why), "{stderr}");
            let line = format!(" level=crit msg=panic thread=\"\" reason=\"{reason}\" ");
            let line = stderr.lines().find(|said| said.contains(&line));
            // Each node has a first panic of its own.
            assert!(
                line.is_some_and(|line| line.contains(" backtrace=")),
                "{stderr}"
            );
        }
    }
}
