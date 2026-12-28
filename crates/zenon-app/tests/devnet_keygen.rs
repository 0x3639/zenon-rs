#![forbid(unsafe_code)]
// Modes and links, and the separator in every path.
#![cfg(unix)]

//! `devnet-keygen` against that of go-zenon-v1 (`tools/go-v1-devnet-keygen`).

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::{Command, Output};
use std::thread;

use serde_json::{json, Value};
use zenon_common::encoding::hex::encode_hex;
use zenon_common::fs_lock::ScratchDir;
use zenon_genesis::read_genesis_config_from_file;
use zenon_node::node::default_node_config;
use zenon_p2p::{load_ecdsa, DEFAULT_NET_PRIVATE_KEY_FILE};
use zenon_wallet::read_key_file;

const PROGRAM: &str = env!("CARGO_BIN_EXE_devnet-keygen");

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/go_v1_devnet_keygen.json")).unwrap()
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
}

/// The text without the number in the name of a temporary file.
fn without_numbers(text: &str) -> String {
    let mut clean = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("/.") {
        let (before, after) = rest.split_at(at);
        let end = after.find(' ').unwrap_or(after.len());
        let (name, after) = after.split_at(end);
        let digits = |c: char| c.is_ascii_digit();
        let (start, tail) = name.split_once(digits).unwrap_or((name, ""));
        let mark = if start == name { "" } else { "<n>" };
        clean = clean + before + start + mark + tail.trim_start_matches(digits);
        rest = after;
    }
    clean + rest
}

/// The key file without what is random in it.
fn without_secrets(path: &Path, text: &str) -> String {
    let crypto = read_key_file(path.to_str().unwrap()).unwrap().crypto;
    let secrets = [
        &crypto.cipher_data,
        &crypto.aes_nonce,
        &crypto.argon2_params.salt,
    ];
    secrets.iter().fold(text.into(), |text, secret| {
        let secret = encode_hex(secret);
        assert_eq!(text.matches(&secret).count(), 1);
        text.replace(&secret, &format!("<{}>", "x".repeat(secret.len())))
    })
}

/// Everything below `dir`, as `tools/go-v1-devnet-keygen` lists it.
fn files_below(dir: &Path, top: &Path, found: &mut Vec<Value>) {
    let paths: BTreeSet<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    for path in paths {
        let meta = fs::symlink_metadata(&path).unwrap();
        let short = path.strip_prefix(top).unwrap().to_str().unwrap();
        let mode = meta.permissions().mode() & 0o777;
        if meta.is_symlink() {
            found.push(json!({"path": short, "mode": 0}));
            continue;
        }
        set_mode(&path, 0o700);
        if meta.is_dir() {
            found.push(json!({"path": short, "mode": mode}));
            files_below(&path, top, found);
            continue;
        }
        let mut text = String::from_utf8(fs::read(&path).unwrap()).unwrap();
        if text.contains("cipherData") {
            text = without_secrets(&path, &text);
        }
        let text = text.replace(top.to_str().unwrap(), "<D>");
        found.push(json!({"path": short, "mode": mode, "text": text}));
    }
}

/// The umask that the recording was made with.
const UMASK: &str = "022";

/// Runs the program with a umask of its own: that of the tests is the one of whoever runs them, and
/// of all of them.
fn keygen(dir: &Path, umask: &str, args: &[impl AsRef<OsStr>]) -> Output {
    let mut shell = Command::new("sh");
    shell.args(["-c", r#"umask "$0" && exec "$@""#, umask, PROGRAM]);
    shell.args(args).current_dir(dir).output().unwrap()
}

/// Makes a directory and those above it, with the rights that [`UMASK`] leaves.
fn make_dirs(path: &Path) {
    if !path.exists() {
        make_dirs(path.parent().unwrap());
        fs::create_dir(path).unwrap();
        set_mode(path, 0o755);
    }
}

/// Runs the command lines of a scenario and tells what is different after them.
fn difference(recorded: &Value, scenario: &Value) -> Option<String> {
    let dir = ScratchDir::new("zenon-app-keygen").unwrap();
    let dir = dir.path().canonicalize().unwrap();
    let place = dir.to_str().unwrap();
    for there in list(&scenario["before"]) {
        let path = dir.join(text(&there["path"]));
        make_dirs(path.parent().unwrap());
        if let Some(target) = there["link"].as_str() {
            symlink(target.replace("<D>", place), path).unwrap();
            continue;
        }
        match there["text"].as_str() {
            Some(text) => {
                fs::write(&path, text).unwrap();
                set_mode(&path, 0o600);
            }
            None => make_dirs(&path),
        }
        if let Some(mode) = there["mode"].as_u64() {
            set_mode(&path, mode as u32);
            // Nothing is refused to root of a container.
            if mode & 0o200 == 0 && fs::write(path.join("root"), "").is_ok() {
                return None;
            }
            if mode & 0o400 == 0 && fs::read(&path).is_ok() {
                return None;
            }
        }
    }
    for run in list(&scenario["runs"]) {
        let args = list(&run["args"]).iter();
        let args: Vec<_> = args.map(|arg| text(arg).replace("<D>", place)).collect();
        let out = keygen(&dir, run["umask"].as_str().unwrap_or(UMASK), &args);
        let clean = |text: Vec<u8>| {
            let text = String::from_utf8(text).unwrap();
            without_numbers(&text.replace(place, "<D>"))
        };
        let got = json!([out.status.code(), clean(out.stdout), clean(out.stderr)]);
        let want = json!([run["code"], run["stdout"], run["stderr"]]);
        if got != want {
            return Some(format!("{}\n  got:  {got}\n  want: {want}", run["args"]));
        }
    }
    let mut found = Vec::new();
    files_below(&dir, &dir, &mut found);
    let mut found = found.into_iter();
    for want in list(&scenario["after"]) {
        let mut want = want.clone();
        if let Some(number) = want["text"].as_u64() {
            want["text"] = recorded["texts"][number as usize].clone();
        }
        let got = found.next().unwrap_or_default();
        if got["path"] != want["path"] || got["text"] != want["text"] {
            return Some(format!("got:  {got}\n  want: {want}"));
        }
        // That of a link says nothing.
        if got["mode"] != 0 && got["mode"] != want["mode"] {
            return Some(format!("got:  {got}\n  want: {want}"));
        }
    }
    found.next().map(|more| format!("nothing for {more}"))
}

/// Every command line has the same exit code and output, and leaves the same files with the same
/// modes behind, byte for byte except for what is random in the key file.
#[test]
fn devnets_are_those_of_go_v1() {
    let recorded = &recorded();
    let scenarios = list(&recorded["scenarios"]);
    assert!(scenarios.len() > 50);
    let wrong: Vec<String> = thread::scope(|scope| {
        let parts = scenarios.chunks(scenarios.len().div_ceil(4));
        let parts = parts.map(|part| {
            scope.spawn(move || -> Vec<String> {
                let differ =
                    |s: &Value| Some(format!("{}: {}", s["name"], difference(recorded, s)?));
                part.iter().filter_map(differ).collect()
            })
        });
        let parts: Vec<_> = parts.collect();
        parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
    });
    assert!(
        wrong.is_empty(),
        "{} of {} differ:\n{}",
        wrong.len(),
        scenarios.len(),
        wrong[..wrong.len().min(4)].join("\n")
    );
}

/// A node finds all of its files, and the wallet has the keys of the producers. Another devnet has
/// the same keys, but not the same key file.
#[test]
fn a_node_reads_the_files_of_its_devnet() {
    let dir = ScratchDir::new("zenon-app-keygen").unwrap();
    let mut key_files = Vec::new();
    for devnet in ["a", "b"] {
        let out = keygen(
            dir.path(),
            UMASK,
            &["-out", dir.path().join(devnet).to_str().unwrap()],
        );
        assert!(out.status.success(), "{out:?}");
        let mut producers = Vec::new();
        for node_dir in fs::read_dir(dir.path().join(devnet).join("nodes")).unwrap() {
            let node_dir = node_dir.unwrap().path();
            let mut config = default_node_config();
            let file = fs::read(node_dir.join("config.json")).unwrap();
            config.apply_json_overlay(&file).unwrap();
            assert_eq!(Path::new(&config.data_path), node_dir);
            let genesis = read_genesis_config_from_file(&config.genesis_file).unwrap();
            assert_eq!(genesis.chain_identifier(), 69);
            load_ecdsa(node_dir.join(DEFAULT_NET_PRIVATE_KEY_FILE)).unwrap();
            producers.extend(config.producer);
        }
        assert_eq!(producers.len(), 3);
        let file = read_key_file(&producers[0].key_file_path).unwrap();
        let wallet = file.decrypt(producers[0].password.expose()).unwrap();
        assert_eq!(encode_hex(&wallet.entropy), text(&recorded()["entropy"]));
        for producer in producers {
            assert_eq!(producer.key_file_path, file.path);
            let key = wallet.derive_for_index(producer.index).unwrap();
            assert_eq!(key.address.to_string(), producer.address);
        }
        key_files.push(file.crypto);
    }
    let [a, b] = &key_files[..] else {
        unreachable!()
    };
    assert_ne!(a.argon2_params.salt, b.argon2_params.salt);
    assert_ne!(a.aes_nonce, b.aes_nonce);
}

/// A program that cannot say what is wrong does not end in a panic.
#[test]
fn the_exit_code_does_not_need_a_reader_of_the_errors() {
    for (args, code) in [
        (["-help"], 0),
        (["-nothing"], 2),
        (["-verify-genesis=/nothing"], 1),
    ] {
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        let status = Command::new(PROGRAM).args(args).stderr(writer).status();
        assert_eq!(status.unwrap().code(), Some(code), "{args:?}");
    }
}
