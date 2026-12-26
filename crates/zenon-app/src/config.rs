#![forbid(unsafe_code)]

//! Node configuration loading, JSON overlay, and CLI flag overrides.
//!
//! 1:1 behavioral port of Go `app/config.go`, `app/config_test.go`,
//! `app/config_select_test.go`, and `app/flags_test.go`.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use serde::Serialize;
use serde_json::ser::PrettyFormatter;
use zenon_common::go_fs::go_filepath_join;
use zenon_common::logs::{self, targets, LogInitError};
use zenon_common::{zerror, zinfo, zwarn};
use zenon_node::node::{default_node_config, expand_path, Config, DEFAULT_WALLET_DIR};

use crate::app_err;
use crate::error::Result;

use crate::flags::{
    CONFIG_FILE_FLAG, DATA_PATH_FLAG, GENESIS_FILE_FLAG, IDENTITY_FLAG, LISTEN_HOST_FLAG,
    LISTEN_PORT_FLAG, LOG_LVL_FLAG, MAX_PEERS_FLAG, MAX_PENDING_PEERS_FLAG, PLASMA_PROFILE_FLAG,
    RPC_ENABLED_FLAG, RPC_LISTEN_ADDR_FLAG, RPC_PORT_FLAG, WALLET_DIR_FLAG, WS_ENABLED_FLAG,
    WS_LISTEN_ADDR_FLAG, WS_PORT_FLAG,
};
use crate::goflag::ParsedFlags;

/// Default configuration filename searched under `<data_path>` when `--config` is omitted.
pub const DEFAULT_NODE_CONFIG_FILE_NAME: &str = "config.json";

/// Serializes `value` with 4-space indentation matching Go's `json.MarshalIndent(v, "", "    ")`.
pub(crate) fn to_json_indent_4<T: Serialize>(value: &T) -> serde_json::Result<String> {
    let mut buf = Vec::new();
    let formatter = PrettyFormatter::with_indent(b"    ");
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
    value.serialize(&mut ser)?;
    Ok(String::from_utf8(buf).expect("serde_json emits valid UTF-8"))
}

/// Initializes the process-wide file logger under `<data_path>/log`, keeping the first one if
/// a logger is already installed.
pub(crate) fn init_process_logging(data_path: &str, log_level: &str) {
    match logs::init_logging(Path::new(data_path), log_level) {
        Ok(_logger) => {}
        Err(LogInitError::AlreadyInitialized) => {}
        Err(LogInitError::Io(err)) => {
            zwarn!(
                target: targets::ZENON,
                data_path = data_path,
                error = %err,
                "failed to initialize file logging"
            );
        }
    }
}

/// Builds the effective [`Config`] for the parsed CLI `flags` (`app.MakeConfig`).
///
/// 1. Starts from a fresh [`default_node_config()`].
/// 2. Overlays the JSON config file (`--config` or `<data>/config.json`) and validates it.
/// 3. Applies overriding command-line flags.
/// 4. Normalizes the result ([`Config::normalize`]) and validates it again.
/// 5. Configures file logging under `<DataPath>/log` and prints/logs the effective
///    configuration (with `Producer.Password` redacted).
pub fn make_config(flags: &ParsedFlags) -> Result<Config> {
    let mut stdout = io::stdout().lock();
    make_config_inner(flags, &mut stdout, LoggingMode::Global)
}

#[derive(Clone, Copy)]
enum LoggingMode {
    Global,
    #[cfg(test)]
    ScopedFile,
    #[cfg(test)]
    None,
}

fn make_config_inner<W: Write>(
    flags: &ParsedFlags,
    out: &mut W,
    logging_mode: LoggingMode,
) -> Result<Config> {
    let mut cfg = default_node_config();

    // 1: Load config file.
    read_config_from_file(flags, &mut cfg)?;

    // 2: Apply flags, overriding the configuration file values.
    apply_flags_to_config(flags, &mut cfg);

    // 3: The flags can leave a setting empty or make it invalid.
    cfg.normalize();
    cfg.validate()?;

    // 4 & 5: Configure file logging and print/log the effective config.
    let log_and_print = |out: &mut W| {
        if let Ok(json_str) = to_json_indent_4(&cfg) {
            let _ = writeln!(out, "Using the following znnd config: {json_str}");
        }
        zinfo!(target: targets::ZENON, config = ?cfg, "using znnd config");
    };

    match logging_mode {
        LoggingMode::Global => {
            init_process_logging(&cfg.data_path, &cfg.log_level);
            log_and_print(out);
        }
        #[cfg(test)]
        LoggingMode::ScopedFile => {
            let logger =
                logs::ChannelLogger::with_files(Path::new(&cfg.data_path), &cfg.log_level, None)
                    .map_err(|err| app_err!("{err}"))?;
            logs::with_logger(std::sync::Arc::clone(&logger), || log_and_print(out));
            logger.flush();
        }
        #[cfg(test)]
        LoggingMode::None => {
            log_and_print(out);
        }
    }

    Ok(cfg)
}

/// Applies explicitly provided CLI flags onto `cfg` (go-zenon-v1 `applyExplicitFlags`).
///
/// A flag applies when it is set, also to an empty text: that is the default path, name, log level,
/// RPC host or Plasma profile. An empty P2P listen host means all addresses. Omitted flags never
/// overwrite values read from `config.json`.
pub fn apply_flags_to_config(flags: &ParsedFlags, cfg: &mut Config) {
    if flags.is_set(DATA_PATH_FLAG) {
        // A wallet directory that is the default one of the old data directory moves along.
        let default = go_filepath_join(&cfg.data_path, DEFAULT_WALLET_DIR);
        let follows = cfg.wallet_path == default;
        cfg.data_path = flags.string(DATA_PATH_FLAG);
        if follows {
            cfg.wallet_path.clear();
        }
    }

    // Wallet
    if flags.is_set(WALLET_DIR_FLAG) {
        cfg.wallet_path = flags.string(WALLET_DIR_FLAG);
    }

    if flags.is_set(GENESIS_FILE_FLAG) {
        cfg.genesis_file = flags.string(GENESIS_FILE_FLAG);
    }

    // Network Config
    if flags.is_set(IDENTITY_FLAG) {
        cfg.name = flags.string(IDENTITY_FLAG);
    }

    if flags.is_set(MAX_PEERS_FLAG) {
        cfg.net.max_peers = flags.int(MAX_PEERS_FLAG);
    }

    if flags.is_set(MAX_PENDING_PEERS_FLAG) {
        cfg.net.max_pending_peers = flags.int(MAX_PENDING_PEERS_FLAG);
    }

    if flags.is_set(LISTEN_HOST_FLAG) {
        cfg.net.listen_host = flags.string(LISTEN_HOST_FLAG);
    }

    if flags.is_set(LISTEN_PORT_FLAG) {
        cfg.net.listen_port = flags.int(LISTEN_PORT_FLAG);
    }

    // Http Config
    if flags.is_set(RPC_ENABLED_FLAG) {
        cfg.rpc.enable_http = flags.bool(RPC_ENABLED_FLAG);
    }

    if flags.is_set(RPC_LISTEN_ADDR_FLAG) {
        cfg.rpc.http_host = flags.string(RPC_LISTEN_ADDR_FLAG);
    }

    if flags.is_set(RPC_PORT_FLAG) {
        cfg.rpc.http_port = flags.int(RPC_PORT_FLAG);
    }

    // WS Config
    if flags.is_set(WS_ENABLED_FLAG) {
        cfg.rpc.enable_ws = flags.bool(WS_ENABLED_FLAG);
    }

    if flags.is_set(WS_LISTEN_ADDR_FLAG) {
        cfg.rpc.ws_host = flags.string(WS_LISTEN_ADDR_FLAG);
    }

    if flags.is_set(WS_PORT_FLAG) {
        cfg.rpc.ws_port = flags.int(WS_PORT_FLAG);
    }

    // Log Level Config
    if flags.is_set(LOG_LVL_FLAG) {
        cfg.log_level = flags.string(LOG_LVL_FLAG);
    }

    // Dynamic Plasma Config
    if flags.is_set(PLASMA_PROFILE_FLAG) {
        cfg.plasma_profile = flags.string(PLASMA_PROFILE_FLAG);
    }
}

/// The config `json` that a host process passes to `libznn` (go-zenon-v1 `RunWithConfigJSON`).
pub(crate) fn config_from_json(json: &[u8]) -> Result<Config> {
    let mut cfg = default_node_config();
    cfg.wallet_path = cfg.wallet_dir();
    cfg.apply_json_overlay(json)?;
    Ok(cfg)
}

/// Overlays the JSON config file onto `cfg` (`app.readConfigFromFile`). `--data` names the default
/// directories already here, and `~` stands for the home directory in both flags.
///
/// - An explicit non-empty `--config` names the file; read or parse errors fail.
/// - Without `--config` (or with `--config=`), reads `<data_path>/config.json`:
///   an entry that genuinely does not exist logs a warning and keeps defaults,
///   while an existing entry that cannot be read or parsed (including a dangling
///   symlink) returns an error naming the config file.
pub fn read_config_from_file(flags: &ParsedFlags, cfg: &mut Config) -> Result<()> {
    let data_dir = flags.string(DATA_PATH_FLAG);
    if flags.is_set(DATA_PATH_FLAG) && !data_dir.is_empty() {
        cfg.data_path = expand_path(&data_dir);
        cfg.wallet_path.clear();
    }
    cfg.wallet_path = cfg.wallet_dir();

    let file = expand_path(&flags.string(CONFIG_FILE_FLAG));
    if flags.is_set(CONFIG_FILE_FLAG) && !file.is_empty() {
        let file = file.as_str();
        let json_conf = fs::read(file).map_err(|err| {
            zerror!(
                target: targets::ZENON,
                configPath = file,
                error = %err,
                "Config file given with --config cannot be read"
            );
            app_err!("read {file}: {err}")
        })?;
        return Ok(cfg.apply_json_overlay(&json_conf).inspect_err(|err| {
            zerror!(
                target: targets::ZENON,
                configPath = file,
                error = %err,
                "Config malformed: cannot unmarshal the config file content"
            );
        })?);
    }

    // Second: read default settings from `<data_path>/config.json`.
    let config_path = go_filepath_join(&cfg.data_path, DEFAULT_NODE_CONFIG_FILE_NAME);

    let json_conf = match fs::read(&config_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            // A dangling symlink also reports NotFound on open/read, but the
            // directory entry itself is present via lstat (`symlink_metadata`).
            match fs::symlink_metadata(&config_path) {
                Err(lstat_err) if lstat_err.kind() == io::ErrorKind::NotFound => {
                    zwarn!(
                        target: targets::ZENON,
                        configPath = %config_path,
                        "Config file missing: you can provide a data path using the --data flag or provide a config file using the --config flag"
                    );
                    cfg.normalize();
                    return Ok(cfg.validate()?);
                }
                _ => {
                    let wrapped = app_err!(
                        "config file {config_path} exists but cannot be read (a symlink to a missing target?): {err}"
                    );
                    zerror!(
                        target: targets::ZENON,
                        configPath = %config_path,
                        error = %wrapped,
                        "Config file exists but cannot be read"
                    );
                    return Err(wrapped);
                }
            }
        }
        Err(err) => {
            zerror!(
                target: targets::ZENON,
                configPath = %config_path,
                error = %err,
                "Config file exists but cannot be read"
            );
            return Err(app_err!("read {config_path}: {err}"));
        }
    };

    Ok(cfg.apply_json_overlay(&json_conf).inspect_err(|err| {
        zerror!(
            target: targets::ZENON,
            configPath = %config_path,
            error = %err,
            "Config malformed: please check"
        );
    })?)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;
    use zenon_common::fs_lock::ScratchDir;
    use zenon_common::go_fs::go_filepath_clean;
    use zenon_common::logs::{ChannelLogger, Level, SaveLogs};
    use zenon_common::time::RealClock;

    use super::*;
    use crate::flags::parse_root_flags;

    fn parse_znnd(args: &[&str]) -> ParsedFlags {
        parse_root_flags(args.iter().copied()).unwrap()
    }

    fn write_name_config(path: &Path, name: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, format!(r#"{{"Name":"{name}"}}"#)).unwrap();
    }

    fn read_logs(data_path: &Path) -> String {
        let mut all = String::new();
        fn visit(dir: &Path, out: &mut String) {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        visit(&p, out);
                    } else if let Ok(text) = fs::read_to_string(&p) {
                        out.push_str(&text);
                    }
                }
            }
        }
        visit(&data_path.join("log"), &mut all);
        all
    }

    // ------------------------------------------------------------------------
    // 1:1 port of Go `app/config_test.go`
    // ------------------------------------------------------------------------

    #[test]
    fn test_make_config_does_not_reveal_producer_password() {
        const SENTINEL: &str = "sentinel-producer-password-7f3a";

        let dir = ScratchDir::new("zenon-app-config").unwrap();
        let data_path = dir.path();
        let cfg_path = data_path.join("config.json");
        let file = json!({
            "DataPath": data_path.to_str().unwrap(),
            "Producer": {
                "Address": "z1qqjnwjjpnue8xmmpanz6csze6tcmtzzdtfsww7",
                "Index": 0,
                "KeyFilePath": "producer",
                "Password": SENTINEL,
            }
        });
        fs::write(&cfg_path, serde_json::to_vec(&file).unwrap()).unwrap();

        let matches = parse_znnd(&["--config", cfg_path.to_str().unwrap()]);
        let mut stdout_buf = Vec::new();
        let cfg = make_config_inner(&matches, &mut stdout_buf, LoggingMode::ScopedFile).unwrap();
        let out = String::from_utf8(stdout_buf).unwrap();

        assert!(
            out.contains("Using the following znnd config"),
            "configuration was not printed: {out:?}"
        );
        assert!(
            !out.contains(SENTINEL),
            "stdout reveals the producer password:\n{out}"
        );
        assert!(
            out.contains("\"KeyFilePath\""),
            "stdout lost the producer section:\n{out}"
        );

        let log_contents = read_logs(data_path);
        assert!(
            log_contents.contains("using znnd config"),
            "configuration was not logged:\n{log_contents}"
        );
        assert!(
            !log_contents.contains(SENTINEL),
            "log file reveals the producer password:\n{log_contents}"
        );

        // The value is still available for the unlock.
        let producer = cfg.producer.as_ref().expect("producer should be present");
        assert_eq!(producer.password.expose(), SENTINEL);
    }

    // ------------------------------------------------------------------------
    // 1:1 port of Go `app/config_select_test.go`
    // ------------------------------------------------------------------------

    // `TestConfig_WithoutConfigFlagIgnoresTheWorkingDirectory` changes the working
    // directory, so it runs as a `znnd` subprocess with its own working directory in
    // `tests/cli_smoke.rs` (`config_without_config_flag_ignores_the_working_directory`).

    #[test]
    fn test_config_explicit_config_flag_wins() {
        let data_dir = ScratchDir::new("zenon-app-config").unwrap();
        write_name_config(&data_dir.path().join("config.json"), "operator");
        let named_dir = ScratchDir::new("zenon-app-config").unwrap();
        let named = named_dir.path().join("named.json");
        write_name_config(&named, "named");

        let matches = parse_znnd(&[
            "--config",
            named.to_str().unwrap(),
            "--data",
            data_dir.path().to_str().unwrap(),
        ]);
        let mut sink = Vec::new();
        let cfg = make_config_inner(&matches, &mut sink, LoggingMode::None).unwrap();
        assert_eq!(cfg.name, "named");
    }

    #[test]
    fn test_config_explicit_missing_config_is_an_error() {
        let data_dir = ScratchDir::new("zenon-app-config").unwrap();
        write_name_config(&data_dir.path().join("config.json"), "operator");
        let missing_dir = ScratchDir::new("zenon-app-config").unwrap();
        let missing = missing_dir.path().join("missing.json");

        let matches = parse_znnd(&[
            "--config",
            missing.to_str().unwrap(),
            "--data",
            data_dir.path().to_str().unwrap(),
        ]);
        let mut sink = Vec::new();
        assert!(make_config_inner(&matches, &mut sink, LoggingMode::None).is_err());

        // A read error other than absence, deterministically: a directory.
        let a_dir = ScratchDir::new("zenon-app-config").unwrap();
        let matches = parse_znnd(&[
            "--config",
            a_dir.path().to_str().unwrap(),
            "--data",
            data_dir.path().to_str().unwrap(),
        ]);
        let mut sink = Vec::new();
        assert!(make_config_inner(&matches, &mut sink, LoggingMode::None).is_err());
    }

    #[test]
    fn test_config_empty_explicit_config_falls_back_to_the_data_path() {
        let data_dir = ScratchDir::new("zenon-app-config").unwrap();
        write_name_config(&data_dir.path().join("config.json"), "operator");

        let matches = parse_znnd(&["--config=", "--data", data_dir.path().to_str().unwrap()]);
        let mut sink = Vec::new();
        let cfg = make_config_inner(&matches, &mut sink, LoggingMode::None).unwrap();
        assert_eq!(cfg.name, "operator");
    }

    #[test]
    fn test_config_missing_implicit_config_is_only_a_warning() {
        let data_dir = ScratchDir::new("zenon-app-config").unwrap();
        let matches = parse_znnd(&["--data", data_dir.path().to_str().unwrap()]);

        let saver = SaveLogs::new(Arc::new(RealClock));
        let logger =
            ChannelLogger::with_sink(Level::DEBUG, Arc::new(RealClock), Arc::new(saver.clone()));
        let mut sink = Vec::new();
        let cfg = logs::with_logger(Arc::clone(&logger), || {
            make_config_inner(&matches, &mut sink, LoggingMode::None)
        })
        .unwrap();
        logger.flush();

        assert_eq!(cfg.name, default_node_config().name);
        let logged = saver.contents();
        assert!(
            logged.contains("Config file missing"),
            "missing-config warning was not logged:\n{logged}"
        );
    }

    fn require_implicit_config_error(data_path: &Path) {
        let matches = parse_znnd(&["--data", data_path.to_str().unwrap()]);
        let mut sink = Vec::new();
        let err = make_config_inner(&matches, &mut sink, LoggingMode::None)
            .expect_err("expected implicit config read error");
        assert!(
            err.to_string().contains(DEFAULT_NODE_CONFIG_FILE_NAME),
            "error {err:?} does not name the config file"
        );
    }

    #[test]
    fn test_config_unreadable_implicit_config_is_an_error() {
        // Subcase 1: directory at config.json
        let dir = ScratchDir::new("zenon-app-config").unwrap();
        fs::create_dir(dir.path().join(DEFAULT_NODE_CONFIG_FILE_NAME)).unwrap();
        require_implicit_config_error(dir.path());

        // Subcase 2: permission denied (Unix)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = ScratchDir::new("zenon-app-config").unwrap();
            let path = dir.path().join(DEFAULT_NODE_CONFIG_FILE_NAME);
            write_name_config(&path, "from-the-data-path");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
            struct RestorePerms(std::path::PathBuf);
            impl Drop for RestorePerms {
                fn drop(&mut self) {
                    let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o600));
                }
            }
            let _restore = RestorePerms(path.clone());
            if fs::read(&path).is_err() {
                require_implicit_config_error(dir.path());
            }
        }
    }

    #[test]
    fn test_config_dangling_symlink_implicit_config_is_an_error() {
        // Missing file falls back to defaults.
        let dir = ScratchDir::new("zenon-app-config").unwrap();
        let matches = parse_znnd(&["--data", dir.path().to_str().unwrap()]);
        let mut sink = Vec::new();
        let cfg = make_config_inner(&matches, &mut sink, LoggingMode::None).unwrap();
        assert_eq!(cfg.name, default_node_config().name);

        // Dangling symlink is an error.
        #[cfg(unix)]
        {
            let dir = ScratchDir::new("zenon-app-config").unwrap();
            let target_dir = ScratchDir::new("zenon-app-config").unwrap();
            let target = target_dir.path().join("gone.json");
            std::os::unix::fs::symlink(&target, dir.path().join(DEFAULT_NODE_CONFIG_FILE_NAME))
                .unwrap();
            require_implicit_config_error(dir.path());
        }
    }

    #[test]
    fn test_config_malformed_explicit_config_is_an_error() {
        let dir = ScratchDir::new("zenon-app-config").unwrap();
        let named = dir.path().join("named.json");
        fs::write(&named, r#"{"Name":"#).unwrap();

        let matches = parse_znnd(&["--config", named.to_str().unwrap()]);
        let mut sink = Vec::new();
        assert!(make_config_inner(&matches, &mut sink, LoggingMode::None).is_err());
    }

    // ------------------------------------------------------------------------
    // 1:1 port of Go `app/flags_test.go`
    // ------------------------------------------------------------------------

    fn file_config() -> Config {
        let mut cfg = default_node_config();
        cfg.net.listen_host = "10.1.1.1".to_string();
        cfg.net.listen_port = 41000;
        cfg.rpc.http_host = "10.2.2.2".to_string();
        cfg.rpc.http_port = 42000;
        cfg.rpc.ws_host = "10.3.3.3".to_string();
        cfg.rpc.ws_port = 43000;
        cfg
    }

    fn apply_args(mut initial: Config, args: &[&str]) -> Config {
        let matches = parse_znnd(args);
        apply_flags_to_config(&matches, &mut initial);
        initial
    }

    #[test]
    fn test_listen_flags_map_to_their_fields() {
        type Mutator = fn(&mut Config);
        let cases: &[(&str, &str, Mutator)] = &[
            (LISTEN_HOST_FLAG, "10.0.0.5", |c| {
                c.net.listen_host = "10.0.0.5".to_string()
            }),
            (LISTEN_PORT_FLAG, "40000", |c| c.net.listen_port = 40000),
            (RPC_LISTEN_ADDR_FLAG, "10.0.0.6", |c| {
                c.rpc.http_host = "10.0.0.6".to_string()
            }),
            (RPC_PORT_FLAG, "40001", |c| c.rpc.http_port = 40001),
            (WS_LISTEN_ADDR_FLAG, "10.0.0.7", |c| {
                c.rpc.ws_host = "10.0.0.7".to_string()
            }),
            (WS_PORT_FLAG, "40002", |c| c.rpc.ws_port = 40002),
        ];

        for (flag, arg, mutate) in cases {
            let long = format!("--{flag}");
            for initial in [default_node_config(), file_config()] {
                let mut want = initial.clone();
                mutate(&mut want);
                let got = apply_args(initial, &[&long, arg]);
                assert_eq!(got, want, "{long} {arg}");
            }
        }
    }

    #[test]
    fn test_omitted_listen_flags_preserve_the_configuration() {
        for initial in [default_node_config(), file_config()] {
            assert_eq!(apply_args(initial.clone(), &[]), initial);
        }
    }

    #[test]
    fn test_listen_flags_with_default_values_still_apply() {
        let def = default_node_config();
        let mut want = file_config();
        want.net.listen_host = def.net.listen_host.clone();
        want.net.listen_port = def.net.listen_port;
        let port_str = def.net.listen_port.to_string();
        let got = apply_args(
            file_config(),
            &["--host", &def.net.listen_host, "--port", &port_str],
        );
        assert_eq!(got, want);
    }

    #[test]
    fn test_listen_flags_combined() {
        let mut want = file_config();
        want.net.listen_host = "10.0.0.5".to_string();
        want.net.listen_port = 40000;
        want.rpc.http_host = "10.0.0.6".to_string();
        want.rpc.http_port = 40001;
        want.rpc.ws_host = "10.0.0.7".to_string();
        want.rpc.ws_port = 40002;
        let got = apply_args(
            file_config(),
            &[
                "--host",
                "10.0.0.5",
                "--port",
                "40000",
                "--http-addr",
                "10.0.0.6",
                "--http-port",
                "40001",
                "--ws-addr",
                "10.0.0.7",
                "--ws-port",
                "40002",
            ],
        );
        assert_eq!(got, want);
    }

    /// An empty flag replaces the setting of the file; what that means is up to the setting
    /// (`startup_settings_match_go_v1`).
    #[test]
    fn test_empty_text_flags_apply() {
        let mut want = file_config();
        let got = apply_args(
            want.clone(),
            &["--host", "", "--http-addr=", "--ws-addr", "", "--name="],
        );
        want.net.listen_host.clear();
        want.rpc.http_host.clear();
        want.rpc.ws_host.clear();
        want.name.clear();
        assert_eq!(got, want);
    }

    #[test]
    fn test_all_remaining_flags_override_config() {
        let initial = default_node_config();
        let got = apply_args(
            initial,
            &[
                "--data",
                "/tmp/custom-data",
                "--wallet",
                "/tmp/custom-wallet",
                "--genesis",
                "/tmp/custom-genesis.json",
                "--name",
                "custom-node",
                "--max-peers",
                "25",
                "--max-pending-peers",
                "5",
                "--http=false",
                "--ws=false",
                "--loglevel",
                "debug",
            ],
        );
        assert_eq!(got.data_path, "/tmp/custom-data");
        assert_eq!(got.wallet_path, "/tmp/custom-wallet");
        assert_eq!(got.genesis_file, "/tmp/custom-genesis.json");
        assert_eq!(got.name, "custom-node");
        assert_eq!(got.net.max_peers, 25);
        assert_eq!(got.net.max_pending_peers, 5);
        assert!(!got.rpc.enable_http);
        assert!(!got.rpc.enable_ws);
        assert_eq!(got.log_level, "debug");
    }

    // ------------------------------------------------------------------------
    // go-zenon-v1 `PlasmaProfile` (`cmd/znnd/main_test.go`, `internal/node/config.go:Validate`)
    // ------------------------------------------------------------------------

    fn effective_config(file: &str, args: &[&str]) -> Result<Config> {
        let dir = ScratchDir::new("zenon-app-config").unwrap();
        let path = dir.path().join(DEFAULT_NODE_CONFIG_FILE_NAME);
        fs::write(&path, file).unwrap();
        let mut all = vec!["--config", path.to_str().unwrap()];
        all.extend(args);
        make_config_inner(&parse_znnd(&all), &mut Vec::new(), LoggingMode::None)
    }

    #[test]
    fn plasma_profile_comes_from_the_file_unless_the_flag_is_given() {
        let profile =
            |file: &str, args: &[&str]| effective_config(file, args).map(|cfg| cfg.plasma_profile);
        assert_eq!(profile("{}", &[]).unwrap(), "");
        assert_eq!(
            profile("{}", &["--plasma-profile", "flat"]).unwrap(),
            "flat"
        );
        let file = r#"{"plasmaprofile": " High "}"#;
        // The configured spelling is kept: later errors quote it.
        assert_eq!(profile(file, &[]).unwrap(), " High ");
        assert_eq!(
            profile(file, &["--plasma-profile=stress"]).unwrap(),
            "stress"
        );
        // Unlike the older string flags, an explicit empty value applies.
        assert_eq!(profile(file, &["--plasma-profile="]).unwrap(), "");
    }

    #[test]
    fn unsupported_plasma_profile_is_refused_from_the_file_and_the_flag() {
        let refused = |file: &str, args: &[&str]| {
            effective_config(file, args)
                .expect_err("unsupported profile")
                .to_string()
        };
        assert_eq!(
            refused("{}", &["--plasma-profile", "bogus"]),
            "node: invalid configuration: unsupported PlasmaProfile \"bogus\" \
             (want default, flat, stress, or high)"
        );
        // The file is checked before the flags are applied.
        assert_eq!(
            refused(
                r#"{"PlasmaProfile": " Bo\"gus"}"#,
                &["--plasma-profile", "flat"]
            ),
            "node: invalid configuration: unsupported PlasmaProfile \" Bo\\\"gus\" \
             (want default, flat, stress, or high)"
        );
    }

    // ------------------------------------------------------------------------
    // go-zenon-v1 paths (`internal/node/config.go:LoadConfig`, `cmd/znnd/main.go`)
    // ------------------------------------------------------------------------

    #[test]
    fn tilde_in_the_data_and_config_flags_is_the_home_directory() {
        let below_home = expand_path("~/no-such-zenon-dir");
        let load = |args: &[&str]| {
            make_config_inner(&parse_znnd(args), &mut Vec::new(), LoggingMode::None)
        };
        let error = load(&["--config=~/no-such-zenon-dir"]).unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with(&format!("read {below_home}: ")),
            "{error}"
        );

        let mut cfg = default_node_config();
        let flags = parse_znnd(&["--data=~/no-such-zenon-dir"]);
        read_config_from_file(&flags, &mut cfg).unwrap();
        let wallet = go_filepath_clean(&format!("{below_home}/wallet"));
        assert_eq!(cfg.data_path, below_home);
        assert_eq!(cfg.wallet_path, wallet);

        // The flag applies once more as it was given; the node expands it when it starts.
        let mut cfg = load(&["--data=~/no-such-zenon-dir"]).unwrap();
        cfg.normalize();
        assert_eq!(cfg.data_path, below_home);
        assert_eq!(cfg.wallet_path, wallet);
    }

    /// Every spelling of the data directory, combined with the DataPath and WalletPath of the config
    /// file and the other path flags, against the real go-zenon-v1 (`tools/go-v1-config/run.sh`).
    /// The last field of an outcome tells whether the config file was read.
    #[cfg(unix)]
    #[test]
    fn startup_paths_match_go_v1() {
        use std::os::unix::fs::symlink;

        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/go_v1_startup_paths.json"))
                .unwrap();
        let texts = |list: &serde_json::Value| -> Vec<String> {
            let list = list.as_array().unwrap().iter();
            list.map(|text| text.as_str().unwrap().to_owned()).collect()
        };
        let lists = |field: &str| -> Vec<Vec<String>> {
            fixture[field]
                .as_array()
                .unwrap()
                .iter()
                .map(texts)
                .collect()
        };
        let outcomes = texts(&fixture["outcomes"]);
        let mut expected = fixture["cases"].as_str().unwrap().split(',');

        // As prepared by `tools/go-v1-config/startup_paths_test.go`.
        let dir = ScratchDir::new("zenon-app-config").unwrap();
        let root = dir.path().to_str().unwrap();
        for sub in ["a/sub", "b/sub"] {
            fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        symlink("../b/sub", dir.path().join("a/link")).unwrap();
        symlink("../a/sub", dir.path().join("b/link")).unwrap();
        let default_dir = default_node_config().data_path;
        assert!(!default_dir.is_empty(), "this test needs a home directory");

        let paths = |cfg: &Config| {
            let read = if cfg.name == "read" { "read" } else { "-" };
            [&cfg.data_path, &cfg.wallet_path, &cfg.genesis_file, read]
                .join("|")
                .replace(&default_dir, "%DEFAULT%")
                .replace(root, "%DIR%")
        };

        let mut wrong = Vec::new();
        let mut count = 0;
        let (sources, extras) = (lists("sources"), lists("extras"));
        for source in &sources {
            for data_path in texts(&fixture["data_paths"]) {
                for wallet_path in texts(&fixture["wallet_paths"]) {
                    let mut file = json!({"Name": "read", "GenesisFile": "file/../genesis.json"});
                    for (field, path) in [("DataPath", &data_path), ("WalletPath", &wallet_path)] {
                        if path != "-" {
                            let path = path.replace("%DEFAULT%", &default_dir);
                            file[field] = path.replace("%DIR%", root).into();
                        }
                    }
                    fs::write(dir.path().join("a/config.json"), file.to_string()).unwrap();
                    for extra in &extras {
                        let args = source.iter().chain(extra);
                        let args: Vec<_> = args.map(|arg| arg.replace("%DIR%", root)).collect();
                        let flags = parse_root_flags(args.iter().map(String::as_str)).unwrap();
                        let cfg = make_config_inner(&flags, &mut Vec::new(), LoggingMode::None);
                        let mut got = vec![paths(&cfg.unwrap())];
                        // A host process that passes the text of the file to libznn gets the same.
                        if source.len() == 1
                            && source[0].starts_with("--config")
                            && extra.is_empty()
                        {
                            let mut cfg = config_from_json(file.to_string().as_bytes()).unwrap();
                            cfg.normalize();
                            got.push(paths(&cfg));
                        }
                        let want = &outcomes[expected.next().unwrap().parse::<usize>().unwrap()];
                        if got.iter().any(|got| got != want) {
                            wrong.push(format!("{args:?} {file}\n  rust: {got:?}\n  go:   {want}"));
                        }
                        count += 1;
                    }
                }
            }
        }
        assert_eq!(expected.next(), None);
        assert!(
            wrong.is_empty(),
            "{} of {count} cases differ:\n{}",
            wrong.len(),
            wrong[..wrong.len().min(8)].join("\n")
        );
    }

    /// Config files together with flags, against the real go-zenon-v1 (`tools/go-v1-config/run.sh`):
    /// the settings, or the error of the file, of the flags, or of what both give.
    #[test]
    fn startup_settings_match_go_v1() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/go_v1_startup_settings.json"
        ))
        .unwrap();
        let cases = fixture["cases"].as_array().unwrap();
        assert_eq!(cases.len(), 140);
        let dir = ScratchDir::new("zenon-app-config").unwrap();
        let file = dir.path().join("config.json");
        let mut wrong = Vec::new();
        for case in cases {
            match case["file"].as_str() {
                Some(text) => fs::write(&file, text).unwrap(),
                None => drop(fs::remove_file(&file)),
            }
            let mut args = vec![format!("--data={}", dir.path().display())];
            let flags = case["args"].as_array().unwrap().iter();
            args.extend(flags.map(|flag| flag.as_str().unwrap().to_owned()));
            let flags = parse_root_flags(args.iter().map(String::as_str)).unwrap();
            let got = match make_config_inner(&flags, &mut Vec::new(), LoggingMode::None) {
                Err(err) => err.to_string(),
                Ok(Config {
                    name,
                    log_level,
                    plasma_profile,
                    rpc,
                    net,
                    ..
                }) => {
                    let (http_host, ws_host) = (rpc.http_listen_host(), rpc.ws_listen_host());
                    format!(
                        "{name}|{log_level}|{plasma_profile}|{}|{http_host}|{ws_host}|{}|{}|{}|{}|{}|{}|{}",
                        net.listen_host,
                        rpc.enable_http,
                        rpc.enable_ws,
                        net.listen_port,
                        rpc.http_port,
                        rpc.ws_port,
                        net.max_peers,
                        net.max_pending_peers,
                    )
                }
            };
            let want = case.get("is").or(case.get("error")).unwrap();
            if got != *want {
                wrong.push(format!("{case}\n  rust: {got}"));
            }
        }
        assert!(
            wrong.is_empty(),
            "{} differ:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
    }

    #[test]
    fn default_wallet_directory_follows_the_data_directory() {
        let wallet = |file: &str, args: &[&str]| {
            let mut cfg = effective_config(file, args).unwrap();
            cfg.normalize();
            cfg.wallet_path
        };
        let clean = go_filepath_clean;
        assert_eq!(wallet(r#"{"DataPath": "/a/"}"#, &[]), clean("/a/wallet"));
        let default = r#"{"DataPath": "/a", "WalletPath": "/a/./wallet"}"#;
        assert_eq!(wallet(default, &[]), clean("/a/wallet"));
        assert_eq!(wallet(default, &["--data=/b"]), clean("/b/wallet"));
        assert_eq!(wallet(default, &["--data=/b", "--wallet=/w"]), clean("/w"));
        let elsewhere = r#"{"DataPath": "/a", "WalletPath": "/keys"}"#;
        assert_eq!(wallet(elsewhere, &["--data=/b"]), clean("/keys"));
    }

    /// As in go-zenon-v1 (`applyExplicitFlags`), a path flag also counts when it is empty.
    #[test]
    fn empty_path_flags_choose_the_defaults() {
        let file = r#"{"DataPath": "/a", "WalletPath": "/keys", "GenesisFile": "/genesis.json"}"#;
        let paths = |args: &[&str]| {
            let cfg = effective_config(file, args).unwrap();
            [cfg.data_path, cfg.wallet_path, cfg.genesis_file]
        };
        let clean = go_filepath_clean;
        let default = default_node_config().data_path;
        let (keys, genesis) = (clean("/keys"), clean("/genesis.json"));
        assert_eq!(paths(&["--wallet="])[1], clean("/a/wallet"));
        assert_eq!(paths(&["--genesis="])[2], "");
        assert_eq!(paths(&["--data="]), [default.clone(), keys, genesis]);
        let [_, wallet, _] = paths(&["--data=", "--wallet="]);
        assert_eq!(wallet, clean(&format!("{default}/wallet")));
    }
}
