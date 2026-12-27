//! C-ABI shared library (`libznn`) entrypoints mirroring Go `cmd/libznn/main_libznn.go`.
//!
//! The embedded node is built with `NodeFatalPolicy::ReturnError` ([`AppController::new`]):
//! a fatal failure at startup (for example an unimplemented active spork) makes
//! `RunNodeWithConfig` return `1`, and one while running halts the node and is reported by
//! `Node::fatal_error`; nothing here ever calls `std::process::exit` in the host process.
//!
//! `unsafe` in this crate is strictly confined to the C FFI boundary in this file:
//! `#[unsafe(no_mangle)]`, `CStr::from_ptr` (guarded by a null-pointer check), and `catch_unwind`
//! so Rust panics never unwind across `extern "C"`.

use std::env;
use std::ffi::{c_char, c_int, CStr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::OnceLock;

use zenon_common::go_fmt::go_trim_space;
use zenon_node::node::Config;

use crate::cli::AppController;
use crate::config::config_from_json;

struct LibznnState {
    rt: tokio::runtime::Runtime,
    controller: AppController,
}

static LIBZNN: OnceLock<Result<LibznnState, String>> = OnceLock::new();

fn libznn_state() -> Result<&'static LibznnState, &'static str> {
    let init = LIBZNN.get_or_init(|| {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        Ok(LibznnState {
            rt,
            controller: AppController::new(),
        })
    });
    init.as_ref().map_err(String::as_str)
}

/// Starts a node using process arguments (`cmd/libznn/main_libznn.go:RunNode`).
///
/// Runs non-blockingly (matching Go's `libznn` build of `app.Manager.Start`).
#[unsafe(no_mangle)]
pub extern "C" fn RunNode() {
    let _ = catch_unwind(|| {
        if let Ok(state) = libznn_state() {
            if let Err(err) = state
                .rt
                .block_on(state.controller.run_args(env::args(), true))
            {
                eprintln!("{err}");
            }
        }
    });
}

/// The config that a host process passes, or what to print about it.
fn host_config(json: &[u8]) -> Result<Config, String> {
    config_from_json(json).map_err(|err| format!("libznn: invalid config JSON: {err}"))
}

/// Starts a node from a JSON-serialized `node.Config` passed as a NUL-terminated
/// C string (go-zenon-v1 `cmd/libznn/controller.go:RunWithConfigJSON`).
///
/// Returns `0` on success and `1` on error, without ever exiting or unwinding
/// across the FFI boundary. A `NULL`, blank, or malformed JSON input returns `1`,
/// the last with the reason on stderr.
///
/// # Safety
///
/// When `config_json` is non-null, it must point to a valid NUL-terminated C string
/// readable for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn RunNodeWithConfig(config_json: *const c_char) -> c_int {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if config_json.is_null() {
            return 1;
        }
        // SAFETY: Caller guarantees non-null `config_json` points to a valid
        // NUL-terminated C string for the duration of this FFI call.
        let json = unsafe { CStr::from_ptr(config_json) }.to_bytes();
        if go_trim_space(json).is_empty() {
            return 1;
        }

        let mut cfg = match host_config(json) {
            Ok(cfg) => cfg,
            Err(reason) => {
                eprintln!("{reason}");
                return 1;
            }
        };

        let Ok(state) = libznn_state() else {
            return 1;
        };
        if state
            .rt
            .block_on(state.controller.run_with_config(&mut cfg))
            .is_err()
        {
            return 1;
        }
        0
    }));

    result.unwrap_or(1)
}

/// Stops the running embedded node (`cmd/libznn/main_libznn.go:StopNode`).
///
/// Safe no-op when called before any node is started.
#[unsafe(no_mangle)]
pub extern "C" fn StopNode() {
    let _ = catch_unwind(|| {
        if let Some(Ok(state)) = LIBZNN.get() {
            state.rt.block_on(state.controller.stop());
        }
    });
}

#[cfg(test)]
mod tests {
    use std::ffi::CString;

    use super::*;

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

    /// Bytes that are no UTF-8 are replaced inside a text, as Go does it, and a mistake is
    /// reported in the words of go-zenon-v1.
    #[test]
    fn host_config_is_read_like_go_v1() {
        let cfg = host_config(b"{\"Name\":\"a\xffb\"}").expect("a config");
        assert_eq!(cfg.name, "a\u{fffd}b");
        let reason = |json: &[u8]| host_config(json).expect_err("no config");
        assert_eq!(
            reason(b"[]"),
            "libznn: invalid config JSON: node: invalid config JSON: config JSON must be an object"
        );
        assert_eq!(
            reason(br#"{"RPC":{"WSPort":-1}}"#),
            "libznn: invalid config JSON: node: invalid configuration: invalid RPC.WSPort -1"
        );
        assert_eq!(run_node_with_config_str(Some(" \n\u{a0}")), 1);
    }

    /// StopNode before start is a safe no-op.
    #[test]
    fn test_stop_node_before_start_is_noop() {
        StopNode();
    }

    /// The embedded node never exits the host process (v2 §7.3 #5): every node the FFI
    /// controller builds reports fatal failures through `Node::fatal_error` instead.
    #[test]
    fn test_libznn_nodes_never_exit_the_host_process() {
        let state = libznn_state().expect("libznn runtime");
        assert_eq!(
            state.controller.fatal_policy(),
            zenon_node::zenon::NodeFatalPolicy::ReturnError
        );
    }
}
