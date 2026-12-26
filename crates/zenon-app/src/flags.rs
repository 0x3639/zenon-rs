#![forbid(unsafe_code)]

//! Command-line flag definitions mirroring Go `app/flags.go`.
//!
//! Flags are parsed with Go `flag` semantics (see [`crate::goflag`]) exactly as
//! `urfave/cli/v2` registers them: `IntFlag` -> `flag.intValue`,
//! `UintFlag` -> `flag.uintValue`, `Uint64Flag` -> `flag.uint64Value`,
//! `BoolFlag` -> `flag.boolValue`, `StringFlag` -> `flag.stringValue`, plus the
//! `urfave/cli` built-in `--help/-h` and `--version/-v` boolean flags.

use zenon_node::node::default_data_dir;
use zenon_p2p::{
    DEFAULT_HTTP_PORT, DEFAULT_LISTEN_HOST, DEFAULT_LISTEN_PORT, DEFAULT_MAX_PEERS, DEFAULT_WS_PORT,
};

use crate::goflag::{FlagKind, FlagSet, FlagSpec, ParsedFlags};

// Flag names matching Go `app/flags.go` verbatim.

// pprof
pub const PPROF_FLAG: &str = "pprof";
pub const PPROF_PORT_FLAG: &str = "pprof.port";
pub const PPROF_ADDR_FLAG: &str = "pprof.addr";

// config
pub const CONFIG_FILE_FLAG: &str = "config";

// general
pub const DATA_PATH_FLAG: &str = "data";
pub const WALLET_DIR_FLAG: &str = "wallet";
pub const GENESIS_FILE_FLAG: &str = "genesis";
pub const IDENTITY_FLAG: &str = "name";

// network
pub const LISTEN_HOST_FLAG: &str = "host";
pub const LISTEN_PORT_FLAG: &str = "port";
pub const MAX_PEERS_FLAG: &str = "max-peers";
pub const MAX_PENDING_PEERS_FLAG: &str = "max-pending-peers";

// rpc
pub const RPC_ENABLED_FLAG: &str = "http";
pub const RPC_LISTEN_ADDR_FLAG: &str = "http-addr";
pub const RPC_PORT_FLAG: &str = "http-port";
pub const WS_ENABLED_FLAG: &str = "ws";
pub const WS_LISTEN_ADDR_FLAG: &str = "ws-addr";
pub const WS_PORT_FLAG: &str = "ws-port";

// log
pub const LOG_LVL_FLAG: &str = "loglevel";

// Dynamic Plasma (go-zenon-v1 `cmd/znnd/main.go`)
pub const PLASMA_PROFILE_FLAG: &str = "plasma-profile";

// urfave/cli built-ins (`cli.HelpFlag`, `cli.VersionFlag`).
pub const HELP_FLAG: &str = "help";
pub const VERSION_FLAG: &str = "version";

/// Default pprof listening host (`PprofAddrFlag.Value`).
pub const DEFAULT_PPROF_ADDR: &str = "127.0.0.1";
/// Default pprof listening port (`PprofPortFlag.Value`).
pub const DEFAULT_PPROF_PORT: u64 = 6060;

/// `cli.HelpFlag`: `--help`, alias `-h`.
pub fn help_flag() -> FlagSpec {
    FlagSpec::new(HELP_FLAG, FlagKind::Bool, "false", "show help").with_aliases(&["h"])
}

/// `cli.VersionFlag`: `--version`, alias `-v`.
pub fn version_flag() -> FlagSpec {
    FlagSpec::new(VERSION_FLAG, FlagKind::Bool, "false", "print the version").with_aliases(&["v"])
}

/// The `znnd` flags in the declaration order of Go `app/flags.go:AllFlags`, then
/// go-zenon-v1's `--plasma-profile`.
pub fn all_flags() -> Vec<FlagSpec> {
    vec![
        // config
        FlagSpec::new(
            CONFIG_FILE_FLAG,
            FlagKind::String,
            "DataPath/config.json",
            "Node configuration file in JSON format",
        ),
        // pprof
        FlagSpec::new(
            PPROF_FLAG,
            FlagKind::Bool,
            "false",
            "Enable the pprof HTTP server",
        ),
        FlagSpec::new(
            PPROF_PORT_FLAG,
            FlagKind::Uint64,
            DEFAULT_PPROF_PORT.to_string(),
            "pprof HTTP server listening port",
        ),
        FlagSpec::new(
            PPROF_ADDR_FLAG,
            FlagKind::String,
            DEFAULT_PPROF_ADDR,
            "pprof HTTP server listening interface",
        ),
        // general
        FlagSpec::new(
            DATA_PATH_FLAG,
            FlagKind::String,
            default_data_dir(),
            "Path to the main zenon data folder. Used for store all files.",
        ),
        FlagSpec::new(
            WALLET_DIR_FLAG,
            FlagKind::String,
            "DataPath/wallet",
            "Directory for the wallet.",
        ),
        FlagSpec::new(
            GENESIS_FILE_FLAG,
            FlagKind::String,
            "DataPath/genesis.json",
            "Path to genesis file. Used to override embedded genesis from the binary source-code.",
        ),
        FlagSpec::new(
            IDENTITY_FLAG,
            FlagKind::String,
            "",
            "Node's name. Visible in the network.",
        ),
        // network
        FlagSpec::new(
            LISTEN_HOST_FLAG,
            FlagKind::String,
            DEFAULT_LISTEN_HOST,
            "P2P network listening host, an IPv4 address or a bracketed IPv6 address (the RPC servers use --http-addr and --ws-addr)",
        ),
        FlagSpec::new(
            LISTEN_PORT_FLAG,
            FlagKind::Int,
            DEFAULT_LISTEN_PORT.to_string(),
            "Network listening port",
        ),
        FlagSpec::new(
            MAX_PEERS_FLAG,
            FlagKind::Uint,
            DEFAULT_MAX_PEERS.to_string(),
            "Maximum number of network peers (network disabled if set to 0)",
        ),
        // Go `MaxPendingPeersFlag.Value` is `p2p.DefaultMaxPeers` as well.
        FlagSpec::new(
            MAX_PENDING_PEERS_FLAG,
            FlagKind::Uint,
            DEFAULT_MAX_PEERS.to_string(),
            "Maximum number of db connection attempts (defaults used if set to 0)",
        ),
        // http rpc
        FlagSpec::new(
            RPC_ENABLED_FLAG,
            FlagKind::Bool,
            "false",
            "Enable the HTTP-RPC server",
        ),
        FlagSpec::new(
            RPC_LISTEN_ADDR_FLAG,
            FlagKind::String,
            "",
            "HTTP-RPC server listening interface (--host does not affect it)",
        ),
        FlagSpec::new(
            RPC_PORT_FLAG,
            FlagKind::Int,
            DEFAULT_HTTP_PORT.to_string(),
            "HTTP-RPC server listening port",
        ),
        // ws
        FlagSpec::new(
            WS_ENABLED_FLAG,
            FlagKind::Bool,
            "false",
            "Enable the WS-RPC server",
        ),
        FlagSpec::new(
            WS_LISTEN_ADDR_FLAG,
            FlagKind::String,
            "",
            "WS-RPC server listening interface (--host does not affect it)",
        ),
        FlagSpec::new(
            WS_PORT_FLAG,
            FlagKind::Int,
            DEFAULT_WS_PORT.to_string(),
            "WS-RPC server listening port",
        ),
        // log
        FlagSpec::new(
            LOG_LVL_FLAG,
            FlagKind::String,
            "",
            "log level (info,error,warn,debug)",
        ),
        FlagSpec::new(
            PLASMA_PROFILE_FLAG,
            FlagKind::String,
            "",
            "fallback Dynamic Plasma profile for non-Alphanet testnets (default, flat, stress, high; refused on Alphanet)",
        ),
    ]
}

/// The root `znnd` flag set as `urfave/cli` builds it: [`all_flags`] followed by
/// the built-in help and version flags.
pub fn root_flag_set() -> FlagSet {
    let mut specs = all_flags();
    specs.push(help_flag());
    specs.push(version_flag());
    FlagSet::new(specs)
}

/// Flag set of a subcommand (`version`, `license`, `help`): only `--help/-h`.
pub fn subcommand_flag_set() -> FlagSet {
    FlagSet::new(vec![help_flag()])
}

/// Parses `args` (without the program name) against the root flag set.
pub fn parse_root_flags<I, S>(args: I) -> Result<ParsedFlags, crate::goflag::FlagError>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    root_flag_set().parse(args)
}

/// Reports whether `--pprof` requested the pprof server: the boolean value of
/// `--pprof`, so `--pprof=false` keeps it off (`app/cli.go:pprofRequested`).
pub fn pprof_requested(flags: &ParsedFlags) -> bool {
    flags.bool(PPROF_FLAG)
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
            assert_eq!(
                pprof_requested(&parse(args)),
                *want,
                "pprof_requested({args:?})"
            );
        }
    }

    #[test]
    fn defaults_match_go_flag_values() {
        let p = parse(&[]);
        assert_eq!(p.int(LISTEN_PORT_FLAG), i64::from(DEFAULT_LISTEN_PORT));
        assert_eq!(p.int(MAX_PEERS_FLAG), DEFAULT_MAX_PEERS as i64);
        assert_eq!(p.int(MAX_PENDING_PEERS_FLAG), DEFAULT_MAX_PEERS as i64);
        assert_eq!(p.int(RPC_PORT_FLAG), i64::from(DEFAULT_HTTP_PORT));
        assert_eq!(p.int(WS_PORT_FLAG), i64::from(DEFAULT_WS_PORT));
        assert_eq!(p.int(PPROF_PORT_FLAG), DEFAULT_PPROF_PORT as i64);
        assert_eq!(p.string(PPROF_ADDR_FLAG), DEFAULT_PPROF_ADDR);
        assert_eq!(p.string(CONFIG_FILE_FLAG), "DataPath/config.json");
        assert_eq!(p.string(DATA_PATH_FLAG), default_data_dir());
        assert_eq!(p.string(LISTEN_HOST_FLAG), DEFAULT_LISTEN_HOST);
        for name in [
            CONFIG_FILE_FLAG,
            DATA_PATH_FLAG,
            LISTEN_HOST_FLAG,
            LISTEN_PORT_FLAG,
            RPC_PORT_FLAG,
            WS_PORT_FLAG,
            RPC_ENABLED_FLAG,
            WS_ENABLED_FLAG,
            HELP_FLAG,
            VERSION_FLAG,
        ] {
            assert!(!p.is_set(name), "{name} must not be set");
        }
    }

    #[test]
    fn explicit_default_values_are_marked_set() {
        let p = parse(&[
            "--host",
            DEFAULT_LISTEN_HOST,
            "--port",
            &DEFAULT_LISTEN_PORT.to_string(),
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
    fn max_peers_flags_accept_full_uint_range_like_go() {
        let p = parse(&["--max-peers", "3000000000", "--max-pending-peers", "0x10"]);
        assert_eq!(p.int(MAX_PEERS_FLAG), 3_000_000_000);
        assert_eq!(p.int(MAX_PENDING_PEERS_FLAG), 16);
        // `ctx.Int` re-parses the uint as int64 and yields 0 beyond `i64::MAX`.
        assert_eq!(
            parse(&["--max-peers", "18446744073709551615"]).int(MAX_PEERS_FLAG),
            0
        );
        assert_eq!(
            parse_root_flags(["--max-peers", "18446744073709551616"])
                .unwrap_err()
                .to_string(),
            "invalid value \"18446744073709551616\" for flag -max-peers: value out of range"
        );
        assert_eq!(
            parse_root_flags(["--max-peers", "-1"])
                .unwrap_err()
                .to_string(),
            "invalid value \"-1\" for flag -max-peers: parse error"
        );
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
