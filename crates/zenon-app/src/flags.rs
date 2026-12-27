#![forbid(unsafe_code)]

//! The flags of `znnd`, with the names, defaults and texts of go-zenon-v1 (`bindFlags` in
//! `cmd/znnd/main.go`).

use crate::goflag::{FlagKind, FlagSet, FlagSpec, ParsedFlags};

pub const HELP_FLAG: &str = "help";
pub const VERSION_FLAG: &str = "version";
pub const CONFIG_FILE_FLAG: &str = "config";

// Accepted without effect: there is no Go runtime to profile.
pub const PPROF_FLAG: &str = "pprof";
pub const PPROF_ADDR_FLAG: &str = "pprof.addr";
pub const PPROF_PORT_FLAG: &str = "pprof.port";

pub const DATA_PATH_FLAG: &str = "data";
pub const WALLET_DIR_FLAG: &str = "wallet";
pub const GENESIS_FILE_FLAG: &str = "genesis";
pub const IDENTITY_FLAG: &str = "name";

pub const LISTEN_HOST_FLAG: &str = "host";
pub const LISTEN_PORT_FLAG: &str = "port";
pub const MAX_PEERS_FLAG: &str = "max-peers";
pub const MAX_PENDING_PEERS_FLAG: &str = "max-pending-peers";

pub const RPC_ENABLED_FLAG: &str = "http";
pub const RPC_LISTEN_ADDR_FLAG: &str = "http-addr";
pub const RPC_PORT_FLAG: &str = "http-port";
pub const WS_ENABLED_FLAG: &str = "ws";
pub const WS_LISTEN_ADDR_FLAG: &str = "ws-addr";
pub const WS_PORT_FLAG: &str = "ws-port";

pub const LOG_LVL_FLAG: &str = "loglevel";
pub const PLASMA_PROFILE_FLAG: &str = "plasma-profile";

/// The flags of `znnd`. The help shows the defaults, but a setting without its flag comes from the
/// configuration file.
pub fn root_flag_set() -> FlagSet {
    use FlagKind::{Bool, Int, String};
    FlagSet::new(vec![
        FlagSpec::new(VERSION_FLAG, Bool, "false", "print version and exit").with_aliases(&["v"]),
        FlagSpec::new(HELP_FLAG, Bool, "false", "show help and exit").with_aliases(&["h"]),
        FlagSpec::new(CONFIG_FILE_FLAG, String, "", "path to config.json"),
        FlagSpec::new(PPROF_FLAG, Bool, "false", "enable HTTP pprof server"),
        FlagSpec::new(
            PPROF_ADDR_FLAG,
            String,
            "127.0.0.1",
            "pprof HTTP listen address",
        ),
        FlagSpec::new(PPROF_PORT_FLAG, Int, "6060", "pprof HTTP listen port"),
        FlagSpec::new(DATA_PATH_FLAG, String, "", "path to node data directory"),
        FlagSpec::new(
            WALLET_DIR_FLAG,
            String,
            "",
            "path to wallet keyfiles directory",
        ),
        FlagSpec::new(GENESIS_FILE_FLAG, String, "", "path to genesis.json"),
        FlagSpec::new(IDENTITY_FLAG, String, "", "node identity name"),
        FlagSpec::new(LISTEN_HOST_FLAG, String, "", "P2P listen host"),
        FlagSpec::new(LISTEN_PORT_FLAG, Int, "0", "P2P listen port"),
        FlagSpec::new(MAX_PEERS_FLAG, Int, "0", "maximum P2P peers"),
        FlagSpec::new(
            MAX_PENDING_PEERS_FLAG,
            Int,
            "0",
            "maximum pending P2P handshakes",
        ),
        FlagSpec::new(RPC_ENABLED_FLAG, Bool, "true", "enable HTTP JSON-RPC server"),
        FlagSpec::new(RPC_LISTEN_ADDR_FLAG, String, "", "HTTP JSON-RPC listen host"),
        FlagSpec::new(RPC_PORT_FLAG, Int, "0", "HTTP JSON-RPC listen port"),
        FlagSpec::new(
            WS_ENABLED_FLAG,
            Bool,
            "true",
            "enable WebSocket JSON-RPC server",
        ),
        FlagSpec::new(
            WS_LISTEN_ADDR_FLAG,
            String,
            "",
            "WebSocket JSON-RPC listen host",
        ),
        FlagSpec::new(WS_PORT_FLAG, Int, "0", "WebSocket JSON-RPC listen port"),
        FlagSpec::new(
            LOG_LVL_FLAG,
            String,
            "",
            "log verbosity (crit, error, warn, info, debug, trace)",
        ),
        FlagSpec::new(
            PLASMA_PROFILE_FLAG,
            String,
            "",
            "fallback Dynamic Plasma profile for non-Alphanet testnets (default, flat, stress, high; refused on Alphanet)",
        ),
    ])
}

/// Parses `args` (without the program name) against the root flag set.
pub fn parse_root_flags<I, S>(args: I) -> Result<ParsedFlags, crate::goflag::FlagError>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    root_flag_set().parse(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> ParsedFlags {
        parse_root_flags(args.iter().copied()).unwrap()
    }

    /// 1:1 port of Go `TestPprof_FlagValueDecides` (`app/config_select_test.go`).
    #[test]
    fn test_pprof_flag_value_decides() {
        let cases: &[(&[&str], bool)] = &[
            (&[], false),
            (&["--pprof=false"], false),
            (&["--pprof"], true),
            (&["--pprof=true"], true),
        ];
        for (args, want) in cases {
            assert_eq!(parse(args).bool(PPROF_FLAG), *want, "{args:?}");
        }
    }

    #[test]
    fn no_flag_is_set_by_default() {
        let p = parse(&[]);
        for spec in root_flag_set().specs() {
            assert!(!p.is_set(spec.name), "{}", spec.name);
            assert_eq!(p.value(spec.name), Some(spec.default.as_str()));
        }
    }

    #[test]
    fn explicit_default_values_are_marked_set() {
        let p = parse(&[
            "--host",
            "",
            "--port",
            "0",
            "--http=false",
            "--ws=true",
            "--config=",
        ]);
        assert!(p.is_set(LISTEN_HOST_FLAG));
        assert!(p.is_set(LISTEN_PORT_FLAG));
        assert!(p.is_set(RPC_ENABLED_FLAG) && !p.bool(RPC_ENABLED_FLAG));
        assert!(p.is_set(WS_ENABLED_FLAG) && p.bool(WS_ENABLED_FLAG));
        assert!(p.is_set(CONFIG_FILE_FLAG));
        assert_eq!(p.string(CONFIG_FILE_FLAG), "");
    }

    /// The six `znnd` CLI incompatibilities of the Phase 6 gate review (M3).
    #[test]
    fn single_dash_long_flags_are_accepted() {
        let p = parse(&[
            "-pprof=false",
            "-config=/c.json",
            "-data=/d",
            "-http",
            "-ws",
            "version",
        ]);
        assert!(p.is_set(PPROF_FLAG) && !p.bool(PPROF_FLAG));
        assert_eq!(p.string(CONFIG_FILE_FLAG), "/c.json");
        assert_eq!(p.string(DATA_PATH_FLAG), "/d");
        assert!(p.bool(RPC_ENABLED_FLAG));
        assert!(p.bool(WS_ENABLED_FLAG));
        assert_eq!(p.args(), ["version"]);
        let p = parse(&["-data", "/d2", "-port", "-1"]);
        assert_eq!(p.string(DATA_PATH_FLAG), "/d2");
        assert_eq!(p.int(LISTEN_PORT_FLAG), -1);
    }

    #[test]
    fn bool_flags_accept_strconv_parse_bool_spellings() {
        for t in ["1", "t", "T", "TRUE", "true", "True"] {
            assert!(
                parse(&[&format!("--http={t}")]).bool(RPC_ENABLED_FLAG),
                "{t}"
            );
        }
        for f in ["0", "f", "F", "FALSE", "false", "False"] {
            let p = parse(&[&format!("--http={f}")]);
            assert!(
                p.is_set(RPC_ENABLED_FLAG) && !p.bool(RPC_ENABLED_FLAG),
                "{f}"
            );
        }
        assert_eq!(
            parse_root_flags(["--http=yes"]).unwrap_err().to_string(),
            "invalid boolean value \"yes\" for -http: parse error"
        );
        // A separate `false` is not a value for a boolean flag; it is a positional argument.
        let p = parse(&["--http", "false"]);
        assert!(p.bool(RPC_ENABLED_FLAG));
        assert_eq!(p.args(), ["false"]);
    }

    #[test]
    fn int_flags_accept_go_base_prefixes() {
        let cases: &[(&str, i64)] = &[
            ("0x10", 16),
            ("010", 8),
            ("0o17", 15),
            ("0b11", 3),
            ("1_000", 1000),
            ("+5", 5),
            ("-1", -1),
        ];
        for (arg, want) in cases {
            assert_eq!(
                parse(&["--port", arg]).int(LISTEN_PORT_FLAG),
                *want,
                "{arg}"
            );
        }
        assert_eq!(
            parse_root_flags(["--port", "99999999999999999999"])
                .unwrap_err()
                .to_string(),
            "invalid value \"99999999999999999999\" for flag -port: value out of range"
        );
        assert_eq!(parse(&["--pprof.port", "0x10"]).int(PPROF_PORT_FLAG), 16);
    }

    #[test]
    fn max_peers_flags_are_ints_like_go() {
        let p = parse(&["--max-peers", "3000000000", "--max-pending-peers", "0x10"]);
        assert_eq!(p.int(MAX_PEERS_FLAG), 3_000_000_000);
        assert_eq!(p.int(MAX_PENDING_PEERS_FLAG), 16);
        // Refused as a setting, not as a flag.
        assert_eq!(parse(&["--max-peers", "-1"]).int(MAX_PEERS_FLAG), -1);
        for flag in [MAX_PEERS_FLAG, MAX_PENDING_PEERS_FLAG] {
            assert_eq!(
                parse_root_flags([format!("--{flag}"), "9223372036854775808".into()])
                    .unwrap_err()
                    .to_string(),
                format!(
                    "invalid value \"9223372036854775808\" for flag -{flag}: value out of range"
                )
            );
        }
    }

    #[test]
    fn help_and_version_aliases() {
        for a in ["-h", "--h", "-help", "--help"] {
            assert!(parse(&[a]).bool(HELP_FLAG), "{a}");
        }
        for a in ["-v", "--v", "-version", "--version"] {
            assert!(parse(&[a]).bool(VERSION_FLAG), "{a}");
        }
        assert!(!parse(&["-v=false"]).bool(VERSION_FLAG));
    }
}
