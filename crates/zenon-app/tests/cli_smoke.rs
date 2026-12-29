#![forbid(unsafe_code)]

//! CLI binary smoke tests for `znnd` and `genesishash`.
//!
//! Compares them with the programs of go-zenon-v1 (`tools/go-v1-cli`), and has end-to-end regression
//! tests for the lowercase `config.json` overlay (M1) and CWD isolation
//! (`TestConfig_WithoutConfigFlagIgnoresTheWorkingDirectory`).

use std::fs;
#[cfg(unix)]
use std::io::{self, BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;
#[cfg(unix)]
use std::process::Stdio;
#[cfg(unix)]
use std::sync::mpsc;
use std::thread;
#[cfg(unix)]
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use zenon_chain::Chain;
use zenon_common::fs_lock::ScratchDir;
use zenon_common::metadata;
use zenon_common::types::{Hash, HashHeight};
use zenon_genesis::{read_genesis_config_from_file, EMBEDDED_GENESIS_JSON};
use zenon_nom::{Momentum, MomentumTransaction};
use zenon_store::{
    Patch, RedbEngine, StateBackend, StoreConfig, TableId, VersionedStore, WriteBatch,
    FRONTIER_IDENTIFIER_KEY,
};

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

/// What `tools/go-v1-cli` recorded of the programs of go-zenon-v1.
struct Recorded {
    all: Value,
    /// Texts of go-zenon-v1, and what is there here.
    ours: Vec<(String, String)>,
}

impl Recorded {
    fn load() -> Self {
        let all: Value = serde_json::from_str(include_str!("fixtures/go_v1_cli.json")).unwrap();
        let help = |name: &str, texts: &[(&str, &str)]| {
            let mut help = all[name].as_str().unwrap().to_owned();
            for (theirs, ours) in texts {
                assert_eq!(help.matches(theirs).count(), 1, "{theirs}");
                help = help.replace(theirs, ours);
            }
            help
        };
        // The licence is another one, and so is the database.
        let usage = help(
            "usage",
            &[("Print MIT license text\n", "Print license text\n")],
        );
        let rollback_usage = help(
            "rollback_usage",
            &[
                ("per atomic Pebble batch", "per atomic redb batch"),
                ("compact Pebble databases", "compact redb databases"),
            ],
        );
        let commit = match metadata::commit_hash() {
            "" => "unknown",
            commit => commit,
        };
        let ours = [
            ("<usage>", usage.as_str()),
            ("<rollback usage>", &rollback_usage),
            ("Print MIT license text.", "Print license text."),
            (
                "an initialized Pebble database",
                "an initialized redb database",
            ),
            ("<version>", metadata::VERSION),
            ("<commit>", commit),
        ];
        let ours = ours
            .map(|(theirs, ours)| (theirs.into(), ours.into()))
            .into();
        Self { all, ours }
    }

    /// Runs what `record` says in `dir` and tells how the answer differs.
    fn difference(&self, dir: &Path, record: &Value) -> Option<String> {
        // Go prints the path of a temporary directory as it is, without a symlink in it.
        let path = dir.canonicalize().unwrap();
        let filled_in = |text: &str| {
            let text = text.replace("<D>", &path.to_string_lossy());
            let ours = self.ours.iter();
            ours.fold(text, |text, (theirs, ours)| text.replace(theirs, ours))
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
    }
}

fn check_all<'a>(records: Vec<&'a Value>, differ: impl Fn(&'a Value) -> Option<String> + Sync) {
    let differ = &differ;
    let wrong: Vec<String> = thread::scope(|scope| {
        let parts = records.chunks(records.len().div_ceil(4));
        let parts = parts.map(|part| {
            scope.spawn(move || -> Vec<String> { part.iter().filter_map(|r| differ(r)).collect() })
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

/// Every command line that `tools/go-v1-cli` gave to the programs of go-zenon-v1 has the same exit
/// code and the same output here, the help with the name, default and text of every flag included.
#[test]
fn programs_answer_like_those_of_go_v1() {
    let recorded = Recorded::load();
    let records: Vec<_> = recorded.all["records"].as_array().unwrap().iter().collect();
    assert!(records.len() > 130);
    check_all(records, |record| {
        let dir = ScratchDir::new("zenon-app-cli").unwrap();
        recorded.difference(dir.path(), record)
    });
}

/// Also what it says about a chain: the pillar of go-zenon-v1 made the same momentums.
#[cfg(unix)]
#[test]
fn znnd_rollback_answers_like_that_of_go_v1() {
    let recorded = Recorded::load();
    let rollbacks = &recorded.all["rollbacks"];
    let dir = ScratchDir::new("zenon-app-cli").unwrap();
    let genesis = rollbacks["genesis"].as_str().unwrap();
    write_chain(dir.path(), genesis, rollbacks["height"].as_u64().unwrap());
    let runs = rollbacks["runs"].as_array().unwrap().iter().collect();
    check_all(runs, |run| {
        let copy = ScratchDir::new("zenon-app-cli").unwrap();
        copy_dir(dir.path(), &copy.path().join("d"));
        // Each line of a run finds what the one before has left.
        let mut lines = run.as_array().unwrap().iter();
        lines.find_map(|line| recorded.difference(copy.path(), line))
    });
}

/// Writes a chain of momentums without any block into the data directory `dir`.
fn write_chain(dir: &Path, genesis: &str, height: u64) {
    let file = dir.join("genesis.json");
    fs::write(&file, genesis).unwrap();
    let genesis = read_genesis_config_from_file(file).unwrap();
    let nom = dir.join("nom");
    fs::create_dir_all(&nom).unwrap();
    let store = VersionedStore::open_redb(&nom, StoreConfig::default()).unwrap();
    let first = genesis.get_genesis_momentum();
    let chain = Chain::new(store, "chain", false, Some(genesis));
    chain.init().unwrap();
    let mut previous = first.clone();
    let insert = chain.acquire_insert("chain");
    for height in 2..=height {
        let mut momentum = Momentum {
            version: 1,
            chain_identifier: first.chain_identifier,
            previous_hash: previous.hash,
            height,
            timestamp_unix: previous.timestamp_unix + 10,
            changes_hash: Patch::new().hash(),
            ..Momentum::default()
        };
        momentum.hash = momentum.compute_hash();
        previous = momentum.clone();
        let next = MomentumTransaction::new(momentum, Patch::new());
        chain.add_momentum_transaction(&insert, next).unwrap();
    }
    drop(insert);
    chain.stop().unwrap();
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let from = entry.unwrap().path();
        let to = to.join(from.file_name().unwrap());
        if from.is_dir() {
            copy_dir(&from, &to);
        } else {
            fs::copy(from, to).unwrap();
        }
    }
}

/// `znnd` with the data directory `dir`, which talks to nobody.
fn znnd(dir: &Path, args: &[&str]) -> Command {
    let config = json!({
        "DataPath": dir,
        "GenesisFile": dir.join("genesis.json"),
        "RPC": {"EnableHTTP": false, "EnableWS": false},
        "Net": {"ListenHost": "127.0.0.1", "ListenPort": 0, "Seeders": [], "MinPeers": 0},
    });
    fs::write(dir.join("config.json"), config.to_string()).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_znnd"));
    command.arg("--data").arg(dir).args(args);
    command
}

/// The exit code of `znnd rollback`, and what it wrote.
fn rollback(dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = znnd(dir, &[&["rollback"], args].concat()).output().unwrap();
    let [stdout, stderr] = [out.stdout, out.stderr].map(|text| String::from_utf8(text).unwrap());
    (out.status.code(), stdout, stderr)
}

fn recorded_genesis() -> String {
    let recorded = Recorded::load();
    recorded.all["rollbacks"]["genesis"]
        .as_str()
        .unwrap()
        .into()
}

#[cfg(unix)]
fn send(signal: &str, to: &std::process::Child) {
    let kill = Command::new("kill")
        .args(["-s", signal, &to.id().to_string()])
        .status();
    assert!(kill.unwrap().success());
}

/// A rollback ends after the commit that it is at if it is told to, and wherever it is if it is
/// killed. The next one goes on from there.
#[cfg(unix)]
#[test]
fn a_rollback_that_is_ended_goes_on_later() {
    let dir = ScratchDir::new("zenon-app-cli-smoke").unwrap();
    write_chain(dir.path(), &recorded_genesis(), 3000);
    let to = |height: &str| ["rollback", "--chunk-size=1", "--height", height].map(String::from);
    let mut from = 3000;
    for (signal, target) in [("INT", "2"), ("KILL", "2"), ("TERM", "2"), ("KILL", "1")] {
        let args = to(target);
        let mut running = znnd(dir.path(), &args.each_ref().map(String::as_str))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stderr = BufReader::new(running.stderr.take().unwrap());
        let mut said = String::new();
        stderr.read_line(&mut said).unwrap();
        let first = format!("rollback progress: height {} (rolled back 1/", from - 1);
        assert!(said.starts_with(&first), "{said}");
        send(signal, &running);
        stderr.read_to_string(&mut said).unwrap();
        let out = running.wait_with_output().unwrap();
        assert_eq!(out.stdout, b"", "it was done before the signal came");

        let (code, now, nothing) = rollback(dir.path(), &["--height=1", "--dry-run"]);
        assert_eq!((code, nothing.as_str()), (Some(0), ""));
        let now = now.lines().find(|line| line.starts_with("  from:"));
        let (_, now) = now.unwrap().split_once(" height ").unwrap();
        let (height, hash) = now.trim_end_matches(')').split_once(" (").unwrap();
        let height: u64 = height.parse().unwrap();
        assert!((3..from).contains(&height), "{height} {from}");
        if signal == "KILL" {
            assert_eq!(out.status.code(), None);
        } else {
            assert_eq!(out.status.code(), Some(1));
            let name = if signal == "INT" {
                "interrupt"
            } else {
                "terminated"
            };
            let received = format!(
                "received signal {name}; shutting down gracefully (send again to force quit)\n"
            );
            assert!(said.contains(&received), "{said}");
            let last = format!(
                "\nerror: rollback stopped at height {height} ({hash}; rolled back {}/{} \
                 momentums); re-run with --height 2 to resume: context canceled\n",
                from - height,
                from - 2
            );
            assert!(said.ends_with(&last), "{said}");
        }
        from = height;
    }
    let (code, done, _) = rollback(dir.path(), &["--height=1", "--rebuild-cache"]);
    assert_eq!(code, Some(0));
    for line in [
        format!("  removed:   {} momentum(s) in ", from - 1),
        "  cache:     rebuilt (3000 -> 1)\n".into(),
    ] {
        assert!(done.contains(&line), "{done}");
    }
}

/// Not while the node runs. It starts from the new height, with a chain cache that fits.
#[cfg(unix)]
#[test]
fn a_node_goes_on_from_where_a_rollback_ends() {
    let dir = ScratchDir::new("zenon-app-cli-smoke").unwrap();
    let dir = dir.path();
    write_chain(dir, &recorded_genesis(), 110);
    let run_while = |with: &dyn Fn()| {
        let mut node = znnd(dir, &[]).stderr(Stdio::piped()).spawn().unwrap();
        let mut stderr = BufReader::new(node.stderr.take().unwrap()).lines();
        let started = stderr.any(|line| line.unwrap().contains("zenon node started"));
        assert!(started);
        with();
        send("TERM", &node);
        stderr.for_each(drop);
        assert_eq!(node.wait().unwrap().code(), Some(0));
    };
    let aligned = |height: u64| {
        let args = ["--compact", "--dry-run", "--height", &height.to_string()];
        let (code, plan, _) = rollback(dir, &args);
        assert_eq!(code, Some(0));
        let cache = format!("  cache:     already-aligned (height {height})\n");
        assert!(plan.contains(&cache), "{plan}");
    };
    run_while(&|| {
        for args in [["--height=5", "--dry-run"], ["--height=5", "--compact"]] {
            let (code, stdout, stderr) = rollback(dir, &args);
            assert_eq!((code, stdout.as_str()), (Some(1), ""));
            let lock = dir.join(".lock");
            let locked = "error: node: data directory is already locked by another process";
            assert_eq!(stderr, format!("{locked}: {}\n", lock.display()));
        }
    });
    aligned(110);
    let (code, done, _) = rollback(dir, &["--height=5"]);
    assert_eq!(code, Some(0));
    assert!(done.contains("  cache:     reset (110 -> 0;"), "{done}");
    run_while(&|| ());
    aligned(5);
}

/// The end of the chain is another momentum than the one that the database names.
#[test]
fn a_rollback_of_an_uncertain_chain_ends_with_2() {
    let dir = ScratchDir::new("zenon-app-cli-smoke").unwrap();
    write_chain(dir.path(), &recorded_genesis(), 3);
    let engine = RedbEngine::open(&dir.path().join("nom"), 1 << 20).unwrap();
    let mut batch = WriteBatch::new();
    let other = HashHeight::new(Hash::default(), 3).serialize();
    batch.put(TableId::NomState, FRONTIER_IDENTIFIER_KEY.to_vec(), other);
    engine.commit_batch(batch).unwrap();
    drop(engine);
    for height in ["--height=3", "--height=2"] {
        let (code, stdout, stderr) = rollback(dir.path(), &[height]);
        assert_eq!((code, stdout.as_str()), (Some(2), ""));
        assert!(
            stderr.starts_with(
                "error: canonical state is uncertain: chain: canonical state uncertain after \
                 failed rollback: frontier momentum mismatch (got=(3,"
            ) && stderr.lines().count() == 1,
            "{stderr}"
        );
    }
}

/// `--data "$UNSET"` must not lead to the chain in the home directory.
#[test]
fn an_empty_path_is_not_the_default_directory() {
    let home = ScratchDir::new("zenon-app-cli-smoke").unwrap();
    let chain = home.path().join("chain");
    fs::create_dir(&chain).unwrap();
    write_chain(&chain, &recorded_genesis(), 3);
    for data in ["Library/znn", ".znn", "znn"] {
        let data = home.path().join(data);
        fs::create_dir_all(data.parent().unwrap()).unwrap();
        copy_dir(&chain, &data);
    }
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_znnd"))
            .args(args)
            .env("HOME", home.path())
            .env("LOCALAPPDATA", home.path())
            .output()
            .unwrap();
        (out.status.code(), String::from_utf8(out.stdout).unwrap())
    };
    for args in [
        ["--data", "", "rollback", "--height=1"],
        ["rollback", "--data", "", "--height=1"],
        ["rollback", "--data", " ", "--height=1"],
        ["rollback", "--config", "", "--height=1"],
    ] {
        assert_eq!(run(&args), (Some(1), String::new()), "{args:?}");
    }
    // Without a path it is the default directory.
    let (code, plan) = run(&["rollback", "--height=1", "--dry-run"]);
    assert_eq!(code, Some(0));
    assert!(plan.contains("  rollback:  2 momentum(s)\n"), "{plan}");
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

/// Like in go-zenon-v1, the exit code of a program that panics is 2. Tokio panics over the first
/// setting, on the main thread. The second one leaves no thread any room for its stack, so there is
/// none for the log.
#[test]
fn znnd_ends_with_2_when_it_panics() {
    let dir = ScratchDir::new("zenon-app-cli-smoke").unwrap();
    for (setting, value) in [
        ("TOKIO_WORKER_THREADS", "0"),
        ("RUST_MIN_STACK", "1152921504606846976"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_znnd"))
            .args(["--genesis=no-such-genesis.json", "--data"])
            .arg(dir.path().join("d"))
            .env_remove("RUST_BACKTRACE")
            .env(setting, value)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{setting}: {stderr}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "");
        if setting == "TOKIO_WORKER_THREADS" {
            let line = " level=crit msg=panic thread=main reason=";
            assert_eq!(stderr.matches(line).count(), 1, "{stderr}");
            let said = without_log(&out.stderr);
            assert!(said.starts_with("fatal runtime error: panic: "), "{stderr}");
            assert_eq!(said.lines().count(), 1, "{stderr}");
        }
    }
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

/// Whoever closed the output does not want it, and gets no panic. Go is killed then.
#[test]
fn genesishash_needs_no_reader() {
    let dir = ScratchDir::new("zenon-app-cli-smoke").unwrap();
    let genesis = dir.path().join("genesis.json");
    fs::write(&genesis, EMBEDDED_GENESIS_JSON).unwrap();
    let missing = dir.path().join("missing.json");
    for (args, code) in [(vec![], 2), (vec![&missing], 1), (vec![&genesis], 0)] {
        let closed = || {
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            writer
        };
        let status = Command::new(env!("CARGO_BIN_EXE_genesishash"))
            .args(&args)
            .stdout(closed())
            .stderr(closed())
            .status();
        assert_eq!(status.unwrap().code(), Some(code), "{args:?}");
    }
}

/// go-zenon-v1 counts the arguments first, and opens the file whatever its name is.
#[cfg(unix)]
#[test]
fn genesishash_takes_a_path_that_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let dir = ScratchDir::new("zenon-app-cli-smoke").unwrap();
    let genesis = dir.path().join(std::ffi::OsStr::from_bytes(b"\xff.json"));
    let written = fs::write(&genesis, EMBEDDED_GENESIS_JSON);
    // macOS has no such names.
    let exists = written.is_ok() || !cfg!(target_os = "macos");
    for (args, code) in [
        (vec![&genesis], if exists { 0 } else { 1 }),
        (vec![&genesis, &genesis], 2),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_genesishash"))
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
    }
}
