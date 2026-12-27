#![forbid(unsafe_code)]

//! CLI binary smoke tests for `znnd`, `devnet-keygen`, and `genesishash`.
//!
//! Includes end-to-end regression tests for all 6 M3 Go `urfave/cli` / `flag`
//! compatibility items, lowercase `config.json` overlay (M1), CWD isolation
//! (`TestConfig_WithoutConfigFlagIgnoresTheWorkingDirectory`), and `devnet-keygen -force=false`.

use std::fs;
use std::process::Command;

use zenon_common::fs_lock::ScratchDir;
use zenon_common::metadata;
use zenon_genesis::EMBEDDED_GENESIS_JSON;

#[test]
fn znnd_version_smoke() {
    let out = Command::new(env!("CARGO_BIN_EXE_znnd"))
        .arg("version")
        .output()
        .expect("failed to execute znnd version");
    assert!(
        out.status.success(),
        "znnd version failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Starting znnd."), "stdout:\n{stdout}");
    assert!(stdout.contains("Version:"), "stdout:\n{stdout}");
    assert!(stdout.contains("Architecture:"), "stdout:\n{stdout}");
    assert!(stdout.contains("Commit hash:"), "stdout:\n{stdout}");
}

#[test]
fn znnd_version_flags_match_go_urfave_format() {
    let want = format!("znnd version {}\n", metadata::VERSION);
    for flag in ["--version", "-v", "-version", "--v"] {
        let out = Command::new(env!("CARGO_BIN_EXE_znnd"))
            .arg(flag)
            .output()
            .expect("failed to execute znnd version flag");
        assert!(
            out.status.success(),
            "{flag} failed: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(stdout, want, "flag={flag}");
    }
}

#[test]
fn znnd_single_dash_bool_int_and_64bit_flags_smoke() {
    let cases: &[&[&str]] = &[
        &["-pprof=false", "version"],
        &["-http=1", "-ws=0", "version"],
        &["--http=t", "--ws=f", "version"],
        &["--http=T", "--ws=F", "version"],
        &["--http=TRUE", "--ws=FALSE", "version"],
        &["--http=True", "--ws=False", "version"],
        &["--port", "0x10", "version"],
        &["--port", "010", "version"],
        &["--port", "0o17", "version"],
        &["--port", "0b11", "version"],
        &["--port", "1_000", "version"],
        &["--max-peers", "3000000000", "version"],
        &["--max-pending-peers", "3000000000", "version"],
        &[
            "-data=/tmp/znn-unused",
            "-config=/tmp/unused.json",
            "version",
        ],
    ];
    for args in cases {
        let out = Command::new(env!("CARGO_BIN_EXE_znnd"))
            .args(*args)
            .output()
            .expect("failed to execute znnd");
        assert!(
            out.status.success(),
            "args={args:?} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("Version:"),
            "args={args:?} stdout:\n{stdout}"
        );
    }

    // Invalid Go bool spelling must fail cleanly.
    let bad_bool = Command::new(env!("CARGO_BIN_EXE_znnd"))
        .args(["--http=yes", "version"])
        .output()
        .expect("failed to execute znnd");
    assert!(!bad_bool.status.success());
}

#[test]
fn znnd_license_smoke() {
    let out = Command::new(env!("CARGO_BIN_EXE_znnd"))
        .arg("license")
        .output()
        .expect("failed to execute znnd license");
    assert!(
        out.status.success(),
        "znnd license failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("GNU General Public License"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("http://www.gnu.org/licenses/"),
        "stdout:\n{stdout}"
    );
}

#[test]
fn znnd_help_and_unknown_command_smoke() {
    let help = Command::new(env!("CARGO_BIN_EXE_znnd"))
        .arg("--help")
        .output()
        .expect("failed to execute znnd --help");
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.contains("--config"), "stdout:\n{stdout}");
    assert!(stdout.contains("--pprof"), "stdout:\n{stdout}");
    assert!(stdout.contains("--http-addr"), "stdout:\n{stdout}");
    assert!(stdout.contains("--ws-addr"), "stdout:\n{stdout}");

    // Unknown subcommand must print startup banner first (Go Before hook),
    // then `invalid command: "bogus"` on stderr and exit non-zero.
    let bad = Command::new(env!("CARGO_BIN_EXE_znnd"))
        .arg("bogus")
        .output()
        .expect("failed to execute znnd bogus");
    assert!(!bad.status.success());
    let bad_stdout = String::from_utf8_lossy(&bad.stdout);
    let bad_stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(
        bad_stdout.contains("Starting znnd."),
        "expected startup banner on stdout before invalid command error:\n{bad_stdout}"
    );
    assert!(
        bad_stderr.contains("invalid command: \"bogus\""),
        "expected Go-formatted invalid command error on stderr:\n{bad_stderr}"
    );
}

/// Subprocess port of Go `TestConfig_WithoutConfigFlagIgnoresTheWorkingDirectory`
/// without mutating the test runner's process-wide working directory.
#[test]
fn config_without_config_flag_ignores_the_working_directory() {
    let cwd = ScratchDir::new("zenon-app-cli-smoke").unwrap();
    let planted_dir = cwd.path().join("DataPath");
    fs::create_dir_all(&planted_dir).unwrap();
    fs::write(planted_dir.join("config.json"), r#"{"Name":"planted"}"#).unwrap();

    let data_dir = ScratchDir::new("zenon-app-cli-smoke").unwrap();
    let missing_genesis = data_dir.path().join("nonexistent-genesis.json");
    fs::write(
        data_dir.path().join("config.json"),
        format!(
            r#"{{"Name":"operator","GenesisFile":"{}"}}"#,
            missing_genesis.display()
        ),
    )
    .unwrap();

    // `znnd` prints the effective config before failing on the missing genesis file,
    // so we can assert `"Name": "operator"` without starting a long-lived node.
    let out = Command::new(env!("CARGO_BIN_EXE_znnd"))
        .current_dir(cwd.path())
        .args(["--data", data_dir.path().to_str().unwrap()])
        .output()
        .expect("failed to execute znnd");
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("\"Name\": \"operator\""),
        "expected operator config from --data, not ./DataPath/config.json:\n{stdout}"
    );
    assert!(
        !stdout.contains("\"Name\": \"planted\""),
        "must not load ./DataPath/config.json from cwd:\n{stdout}"
    );
}

/// End-to-end regression for M1 (case-insensitive `config.json` keys) + `znnd` CLI.
#[test]
fn znnd_lowercase_config_json_end_to_end() {
    let data_dir = ScratchDir::new("zenon-app-cli-smoke").unwrap();
    let cfg_path = data_dir.path().join("config.json");
    let missing_genesis = data_dir.path().join("nonexistent-genesis.json");
    fs::write(
        &cfg_path,
        format!(
            r#"{{"datapath":"{}","genesisfile":"{}","rpc":{{"httpport":41555}},"net":{{"listenport":41556,"maxpeers":7}}}}"#,
            data_dir.path().display(),
            missing_genesis.display()
        ),
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_znnd"))
        .args(["-config", cfg_path.to_str().unwrap()])
        .output()
        .expect("failed to execute znnd with lowercase config.json");
    // Fails cleanly on the nonexistent genesisfile (proving `genesisfile` was honored!).
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("\"HTTPPort\": 41555"),
        "expected rpc.httpport=41555:\n{stdout}"
    );
    assert!(
        stdout.contains("\"ListenPort\": 41556"),
        "expected net.listenport=41556:\n{stdout}"
    );
    assert!(
        stdout.contains("\"MaxPeers\": 7"),
        "expected net.maxpeers=7:\n{stdout}"
    );
}

/// `~` in `--data` and `--config` is `$HOME`, as in go-zenon-v1 `LoadConfig`. The profile that no
/// version supports shows that the file in the home directory was read. Without that file the missing
/// genesis stops the node.
#[test]
fn znnd_reads_the_config_file_below_the_home_directory() {
    let dir = ScratchDir::new("zenon-app-cli-smoke").unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(home.join("node")).unwrap();
    fs::write(
        home.join("node/config.json"),
        r#"{"PlasmaProfile":"from-home"}"#,
    )
    .unwrap();
    for flag in ["--data=~/node", "--config=~/node/config.json"] {
        let out = Command::new(env!("CARGO_BIN_EXE_znnd"))
            .args([flag, "--genesis=no-such-genesis.json"])
            .current_dir(dir.path())
            .env(if cfg!(windows) { "USERPROFILE" } else { "HOME" }, &home)
            .output()
            .expect("failed to execute znnd");
        let output = [out.stdout, out.stderr].concat();
        let output = String::from_utf8_lossy(&output);
        assert!(!out.status.success(), "{flag}:\n{output}");
        assert!(
            output.contains(r#"unsupported PlasmaProfile "from-home""#),
            "{flag}:\n{output}"
        );
    }
}

/// Like go-zenon-v1, in its line form and without a log file.
#[test]
fn znnd_logs_to_stderr() {
    let dir = ScratchDir::new("zenon-app-cli-smoke").unwrap();
    let data = dir.path().join("data");
    for (level, logs) in [(" Info ", true), ("eror", true), ("CRITICAL", false)] {
        let out = Command::new(env!("CARGO_BIN_EXE_znnd"))
            .args(["--genesis=no-such-genesis.json", "--loglevel", level])
            .arg("--data")
            .arg(&data)
            .current_dir(dir.path())
            .output()
            .expect("failed to execute znnd");
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        let is_line = |line: &&str| {
            let mut words = line.splitn(3, ' ');
            let time = words.next().unwrap();
            time.len() == "2006-01-02T15:04:05.000000Z".len()
                && time.ends_with('Z')
                && words.next() == Some("level=info")
                && words.next().is_some_and(|rest| rest.starts_with("msg="))
        };
        assert_eq!(stderr.lines().any(|line| is_line(&line)), logs, "{stderr}");
    }
    let names: Vec<_> = fs::read_dir(&data)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(!names.iter().any(|name| name == "log"), "{names:?}");
}

#[test]
fn genesishash_smoke() {
    let dir = ScratchDir::new("zenon-app-cli-smoke").unwrap();
    let genesis_path = dir.path().join("genesis.json");
    fs::write(&genesis_path, EMBEDDED_GENESIS_JSON).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_genesishash"))
        .arg(&genesis_path)
        .output()
        .expect("failed to execute genesishash");
    assert!(
        out.status.success(),
        "genesishash failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let hash = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert_eq!(hash.len(), 64, "unexpected hash: {hash:?}");
    assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));

    let bad_args = Command::new(env!("CARGO_BIN_EXE_genesishash"))
        .output()
        .expect("failed to execute genesishash with no args");
    assert_eq!(bad_args.status.code(), Some(2));
}

#[test]
fn devnet_keygen_smoke() {
    let dir = ScratchDir::new("zenon-app-cli-smoke").unwrap();
    let devnet_dir = dir.path().join("docker").join("devnet");
    fs::create_dir_all(&devnet_dir).unwrap();
    fs::write(
        devnet_dir.join("genesis.json"),
        r#"{"ChainIdentifier": 69}"#,
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_devnet-keygen"))
        .current_dir(dir.path())
        .output()
        .expect("failed to execute devnet-keygen");
    assert!(
        out.status.success(),
        "devnet-keygen failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("ChainIdentifier: 69"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("z1qq9n7fpaqd8lpcljandzmx4xtku9w4ftwyg0mq"),
        "stdout:\n{stdout}"
    );
    assert!(devnet_dir.join("pillar").join("config.json").exists());
    assert!(devnet_dir.join("rpc").join("config.json").exists());
    assert!(devnet_dir.join("syncnode").join("config.json").exists());

    // `-force=false` must succeed and preserve existing network-private-key.
    let key_path = devnet_dir.join("pillar").join("network-private-key");
    let key_before = fs::read(&key_path).unwrap();
    let out_noforce = Command::new(env!("CARGO_BIN_EXE_devnet-keygen"))
        .current_dir(dir.path())
        .arg("-force=false")
        .output()
        .expect("failed to execute devnet-keygen -force=false");
    assert!(
        out_noforce.status.success(),
        "devnet-keygen -force=false failed: stderr={}",
        String::from_utf8_lossy(&out_noforce.stderr)
    );
    assert_eq!(fs::read(&key_path).unwrap(), key_before);
}
