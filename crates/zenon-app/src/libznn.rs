//! C-ABI shared library (`libznn`) entry points (go-zenon-v1 `cmd/libznn/exports.go`).
//!
//! `unsafe` in this crate is strictly confined to the C FFI boundary in this file:
//! `#[unsafe(no_mangle)]`, `CStr::from_ptr` (guarded by a null-pointer check), and `catch_unwind`
//! so Rust panics never unwind across `extern "C"`.

use std::any::Any;
use std::ffi::{c_char, c_int, CStr};
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, LazyLock};

use zenon_common::logs;

use crate::controller::Controller;

struct Libznn {
    rt: tokio::runtime::Runtime,
    controller: Arc<Controller>,
}

static LIBZNN: LazyLock<Option<Libznn>> = LazyLock::new(|| {
    logs::log_panics();
    let controller = Controller::new(io::stdout(), logs::Stderr);
    match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => Some(Libznn { rt, controller }),
        Err(err) => {
            controller.say(format_args!("start async runtime: {err}"));
            controller.flush();
            None
        }
    }
});

/// Runs `call`, which the host process makes as `name`. A panic ends here, with a line on stderr.
fn guarded<T>(name: &str, call: impl FnOnce(&Libznn) -> T) -> Option<T> {
    let libznn = LIBZNN.as_ref()?;
    catch_unwind(AssertUnwindSafe(|| call(libznn)))
        .inspect_err(|panic| {
            let reason = panic_text(&**panic);
            let controller = &libznn.controller;
            controller.say(format_args!("recovered panic in {name}: {reason}"));
            controller.flush();
        })
        .ok()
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
    use std::ffi::CString;

    use super::*;
    use crate::config::config_from_json;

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
        assert_eq!(guarded("RunNode", |_| 7), Some(7));
        let text = |call: fn()| panic_text(&*catch_unwind(call).unwrap_err()).to_owned();
        assert_eq!(text(|| panic!("on {}", "purpose")), "on purpose");
        assert_eq!(text(|| panic!("plain")), "plain");
    }
}
