#![forbid(unsafe_code)]

//! CLI binary smoke tests for `znnd`, `devnet-keygen`, and `genesishash`.
//!
//! Compares them with the programs of go-zenon-v1 (`tools/go-v1-cli`), and has end-to-end regression
//! tests for the lowercase `config.json` overlay (M1), CWD isolation
//! (`TestConfig_WithoutConfigFlagIgnoresTheWorkingDirectory`), and `devnet-keygen -force=false`.

use std::fs;
#[cfg(unix)]
use std::io::{self, BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::net::TcpStream;
use std::process::Command;
#[cfg(unix)]
use std::process::Stdio;
#[cfg(unix)]
use std::sync::mpsc;
use std::thread;
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
use serde_json::json;
use serde_json::Value;
use zenon_common::fs_lock::ScratchDir;
use zenon_common::metadata;
use zenon_genesis::EMBEDDED_GENESIS_JSON;

/// The lines of a program's stderr that are not of its log, which start with a time.
fn without_log(stderr: &[u8]) -> String {
    let is_log_line = |line: &str| {
        line.split_once(' ').is_some_and(|(time, rest)| {
            time.len() == "2006-01-02T15:04:05.000000Z".len() && rest.starts_with("level=")
        })
    };
    let stderr = String::from_utf8(stderr.to_vec()).unwrap();
    let lines = stderr.split_inclusive('\n');
    lines.filter(|line| !is_log_line(line)).collect()
}

/// Every command line that `tools/go-v1-cli` gave to the programs of go-zenon-v1 has the same exit
/// code and the same output here, the help with the name, default and text of every flag included.
///
/// Two lines of the help differ: there is no `rollback` yet, and the licence is another one.
#[test]
fn programs_answer_like_those_of_go_v1() {
    let recorded: Value = serde_json::from_str(include_str!("fixtures/go_v1_cli.json")).unwrap();
    let mut usage = recorded["usage"].as_str().unwrap().to_owned();
    for (theirs, ours) in [
        (
            "  rollback  Roll back local canonical chain (nom) offline to an earlier height\n",
            "",
        ),
        ("Print MIT license text\n", "Print license text\n"),
    ] {
        assert_eq!(usage.matches(theirs).count(), 1, "{theirs}");
        usage = usage.replace(theirs, ours);
    }
    let commit = match metadata::commit_hash() {
        "" => "unknown",
        commit => commit,
    };

    let records = recorded["records"].as_array().unwrap();
    assert!(records.len() > 70);
    let difference = |record: &Value| -> Option<String> {
        let dir = ScratchDir::new("zenon-app-cli").unwrap();
        // Go prints the path of a temporary directory as it is, without a symlink in it.
        let path = dir.path().canonicalize().unwrap();
        let filled_in = |text: &str| {
            text.replace("<D>", &path.to_string_lossy())
                .replace("<usage>", &usage)
                .replace("Print MIT license text.", "Print license text.")
                .replace("<version>", metadata::VERSION)
                .replace("<commit>", commit)
        };
        // A command line that starts a node by mistake must not reach the network.
        for data in [".znn", "Library/znn", "znn"] {
            let data = path.join("home").join(data);
            fs::create_dir_all(&data).unwrap();
            fs::write(data.join("config.json"), r#"{"GenesisFile":"by-mistake"}"#).unwrap();
        }
        let files: Vec<&Value> = record["files"].as_array().into_iter().flatten().collect();
        // Links and permissions are other ones on Windows.
        if cfg!(windows)
            && files
                .iter()
                .any(|f| f["link"].is_string() || f["mode"].is_u64())
        {
            return None;
        }
        for file in files {
            let to = path.join(file["path"].as_str().unwrap());
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            #[cfg(unix)]
            if let Some(target) = file["link"].as_str() {
                std::os::unix::fs::symlink(filled_in(target), to).unwrap();
                continue;
            }
            fs::write(&to, filled_in(file["text"].as_str().unwrap_or_default())).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = file["mode"].as_u64().unwrap_or(0o600);
                fs::set_permissions(&to, PermissionsExt::from_mode(mode as u32)).unwrap();
                // Go could read it too as the user of this process (root of a container).
                if mode & 0o400 == 0 && fs::read(&to).is_ok() {
                    return None;
                }
            }
        }
        let args = record["args"].as_array().unwrap().iter();
        let args: Vec<String> = args.map(|arg| filled_in(arg.as_str().unwrap())).collect();
        let program = match record["program"].as_str().unwrap() {
            "znnd" => env!("CARGO_BIN_EXE_znnd"),
            "genesishash" => env!("CARGO_BIN_EXE_genesishash"),
            other => panic!("{other}"),
        };
        let out = Command::new(program)
            .args(&args)
            .current_dir(&path)
            .env("HOME", path.join("home"))
            .env("LOCALAPPDATA", path.join("home"))
            .output()
            .unwrap();

        let got = (
            out.status.code().map(i64::from),
            String::from_utf8(out.stdout).unwrap(),
            without_log(&out.stderr),
        );
        let want = (
            record["code"].as_i64(),
            filled_in(record["stdout"].as_str().unwrap()),
            filled_in(record["stderr"].as_str().unwrap()),
        );
        // The system errors have other texts on Windows.
        let same = if cfg!(unix) {
            got == want
        } else {
            (got.0, &got.1) == (want.0, &want.1)
        };
        (!same).then(|| format!("{program} {args:?}\n  got:  {got:?}\n  want: {want:?}"))
    };
    let wrong: Vec<String> = thread::scope(|scope| {
        let parts = records.chunks(records.len().div_ceil(4));
        let parts = parts.map(|part| {
            scope.spawn(|| -> Vec<String> { part.iter().filter_map(difference).collect() })
        });
        let parts: Vec<_> = parts.collect();
        parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
    });
    assert!(
        wrong.is_empty(),
        "{} of {} differ:\n{}",
        wrong.len(),
        records.len(),
        wrong[..wrong.len().min(6)].join("\n")
    );
}

/// Its text is the only answer that is not the one of go-zenon-v1.
#[test]
fn znnd_license_smoke() {
    let out = Command::new(env!("CARGO_BIN_EXE_znnd"))
        .arg("license")
        .output()
        .expect("failed to execute znnd license");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    let stdout = String::from_utf8_lossy(&out.stdout);
    for text in ["GNU General Public License", "http://www.gnu.org/licenses/"] {
        assert!(stdout.contains(text), "{stdout}");
    }
    assert!(stdout.ends_with(".\n"), "{stdout}");
}

/// go-zenon-v1 takes any bytes, a setting is text here.
#[cfg(unix)]
#[test]
fn znnd_refuses_an_argument_that_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;

    let out = Command::new(env!("CARGO_BIN_EXE_znnd"))
        .arg("--name")
        .arg(std::ffi::OsStr::from_bytes(b"\xff"))
        .output()
        .expect("failed to execute znnd");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "error: argument \"\u{fffd}\" is not valid UTF-8\n"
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

    // `znnd` logs its configuration before it fails on the missing genesis file.
    let out = Command::new(env!("CARGO_BIN_EXE_znnd"))
        .current_dir(cwd.path())
        .args(["--data", data_dir.path().to_str().unwrap()])
        .output()
        .expect("failed to execute znnd");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(r#"name: \"operator\""#),
        "expected operator config from --data, not ./DataPath/config.json:\n{stderr}"
    );
    assert!(
        !stderr.contains("planted"),
        "must not load ./DataPath/config.json from cwd:\n{stderr}"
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
    let stderr = String::from_utf8_lossy(&out.stderr);
    for setting in ["http_port: 41555", "listen_port: 41556", "max_peers: 7"] {
        assert!(stderr.contains(setting), "expected {setting}:\n{stderr}");
    }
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

/// A running node ends after signals with the exit code and the words of go-zenon-v1.
///
/// Signals to a node that is still starting do the same here. In go-zenon-v1 it is up to chance then
/// whether the start is finished or ends with the error `context canceled`.
#[cfg(unix)]
#[test]
fn signals_end_a_node_like_go_v1() {
    let recorded: Value = serde_json::from_str(include_str!("fixtures/go_v1_cli.json")).unwrap();
    let records = recorded["signals"].as_array().unwrap();
    assert_eq!(records.len(), 3);
    let first_line = "";
    let moments = [first_line, "zenon node started"];
    for (record, moment) in records.iter().flat_map(|r| moments.map(|m| (r, m))) {
        let dir = ScratchDir::new("zenon-app-cli-smoke").unwrap();
        let genesis = dir.path().join("genesis.json");
        let devnet = include_str!("../../zenon-genesis/tests/fixtures/devnet_genesis.json");
        fs::write(&genesis, devnet).unwrap();
        let config = json!({
            "DataPath": dir.path().join("d"),
            "GenesisFile": genesis,
            "RPC": {"EnableHTTP": false, "EnableWS": false},
            "Net": {"ListenHost": "127.0.0.1", "ListenPort": 0, "Seeders": [], "MinPeers": 0},
        });
        fs::write(dir.path().join("config.json"), config.to_string()).unwrap();

        let mut node = Command::new(env!("CARGO_BIN_EXE_znnd"))
            .arg("--config")
            .arg(dir.path().join("config.json"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = BufReader::new(node.stderr.take().unwrap());
        let mut stderr = String::new();
        while stderr.is_empty() || !stderr.contains(moment) {
            assert_ne!(pipe.read_line(&mut stderr).unwrap(), 0, "{stderr}");
        }
        let signals = record["signals"].as_array().unwrap().iter();
        let kill = signals.map(|name| format!("kill -s {} {}", name.as_str().unwrap(), node.id()));
        let kill = kill.collect::<Vec<_>>().join("; ");
        let sent = Command::new("sh").args(["-c", &kill]).status().unwrap();
        assert!(sent.success(), "{kill}");
        pipe.read_to_string(&mut stderr).unwrap();
        let out = node.wait_with_output().unwrap();

        assert_eq!(out.status.code().map(i64::from), record["code"].as_i64());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "");
        let said = without_log(stderr.as_bytes());
        let mut want = record["stderr"].as_str().unwrap().to_owned();
        if said.starts_with("received signal terminated") && want.contains("second") {
            // Two signals at once have no order.
            want = want.replace("terminated", "?");
            want = want.replace("interrupt", "terminated");
            want = want.replace('?', "interrupt");
        }
        assert_eq!(said, want, "{stderr}");
        if out.status.success() {
            // Nothing of the log is lost.
            assert!(
                stderr.ends_with("msg=\"releasing dataDir lock ... \"\n"),
                "{stderr}"
            );
        }
    }
}

/// A pipe that is full because nobody reads it. It stays so as long as the reader is there.
#[cfg(unix)]
fn full_pipe() -> (io::PipeReader, io::PipeWriter) {
    let (reader, writer) = io::pipe().unwrap();
    let mut filler = writer.try_clone().unwrap();
    let (tx, written) = mpsc::channel();
    thread::spawn(move || while filler.write_all(&[b'\n'; 512]).is_ok() && tx.send(()).is_ok() {});
    while written.recv_timeout(Duration::from_millis(200)).is_ok() {}
    (reader, writer)
}

/// A node starts and ends also when nobody reads its stderr, as if somebody did.
#[cfg(unix)]
#[test]
fn a_stderr_that_nobody_reads_does_not_stop_the_node() {
    let dir = ScratchDir::new("zenon-app-cli-smoke").unwrap();
    let genesis = dir.path().join("genesis.json");
    let devnet = include_str!("../../zenon-genesis/tests/fixtures/devnet_genesis.json");
    fs::write(&genesis, devnet).unwrap();
    for (n, (genesis, signals, code)) in [
        ("no-such-genesis.json", &[][..], 1),
        ("genesis.json", &["TERM"], 0),
        ("genesis.json", &["TERM", "INT"], 1),
    ]
    .into_iter()
    .enumerate()
    {
        let data = dir.path().join(n.to_string());
        let config = json!({
            "DataPath": data,
            "GenesisFile": dir.path().join(genesis),
            "LogLevel": "debug",
            "RPC": {"EnableHTTP": false, "EnableWS": false},
            "Net": {"ListenHost": "127.0.0.1", "ListenPort": 0, "Seeders": [], "MinPeers": 0},
        });
        let config_file = dir.path().join(format!("{n}.json"));
        fs::write(&config_file, config.to_string()).unwrap();
        let (_reader, stderr) = full_pipe();
        let mut node = Command::new(env!("CARGO_BIN_EXE_znnd"))
            .args(["--pprof", "--config"])
            .arg(&config_file)
            .stderr(stderr)
            .spawn()
            .unwrap();
        // By then it listens to signals.
        let end = Instant::now() + Duration::from_secs(20);
        while !data.exists() && Instant::now() < end {
            thread::sleep(Duration::from_millis(1));
        }
        for signal in signals {
            let kill = Command::new("kill")
                .args(["-s", signal, &node.id().to_string()])
                .status();
            assert!(kill.unwrap().success());
        }
        while node.try_wait().unwrap().is_none() && Instant::now() < end {
            thread::sleep(Duration::from_millis(1));
        }
        node.kill().unwrap();
        let status = node.wait().unwrap();
        assert_eq!(status.code(), Some(code), "{genesis} {signals:?}: {status}");
    }
}

/// The second signal does not wait for an RPC client either, which has a second to finish its request.
#[cfg(unix)]
#[test]
fn a_second_signal_ends_a_stop_that_waits_for_rpc() {
    // Once more if the second was over before the signal was sent.
    for _ in 0..5 {
        let dir = ScratchDir::new("zenon-app-cli-smoke").unwrap();
        let genesis = dir.path().join("genesis.json");
        let devnet = include_str!("../../zenon-genesis/tests/fixtures/devnet_genesis.json");
        fs::write(&genesis, devnet).unwrap();
        let config = json!({
            "DataPath": dir.path().join("d"),
            "GenesisFile": genesis,
            "RPC": {"HTTPPort": 0, "EnableWS": false},
            "Net": {"ListenHost": "127.0.0.1", "ListenPort": 0, "Seeders": [], "MinPeers": 0},
        });
        fs::write(dir.path().join("config.json"), config.to_string()).unwrap();
        let mut node = Command::new(env!("CARGO_BIN_EXE_znnd"))
            .arg("--config")
            .arg(dir.path().join("config.json"))
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = BufReader::new(node.stderr.take().unwrap());
        let mut stderr = String::new();
        let mut read_until = |text: &str| {
            while !stderr.contains(text) {
                assert_ne!(pipe.read_line(&mut stderr).unwrap(), 0, "{stderr}");
            }
            stderr.clone()
        };
        let signal = |name: &str| {
            let id = node.id().to_string();
            let kill = Command::new("kill").args(["-s", name, &id]).status();
            assert!(kill.unwrap().success());
        };

        let started = read_until("zenon node started");
        let (_, address) = started.split_once("endpoint=").unwrap();
        let address = address.split_whitespace().next().unwrap();
        let mut client = TcpStream::connect(address).unwrap();
        let request = "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
                Expect: 100-continue\r\nContent-Length: 9\r\n\r\n";
        client.write_all(request.as_bytes()).unwrap();
        // It is waiting for the rest once it asks for it.
        let mut go_on = [0; 25];
        client.read_exact(&mut go_on).unwrap();
        assert_eq!(&go_on, b"HTTP/1.1 100 Continue\r\n\r\n");
        let first = Instant::now();
        signal("TERM");
        read_until("received signal terminated");
        while TcpStream::connect(address).is_ok() {
            thread::sleep(Duration::from_millis(1));
        }
        signal("INT");
        let in_time = first.elapsed() < Duration::from_millis(900);
        let status = node.wait().unwrap();
        if in_time {
            assert_eq!(status.code(), Some(1), "{status}");
            return;
        }
    }
    panic!("the second signal was never sent in time");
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
