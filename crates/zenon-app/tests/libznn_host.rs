#![forbid(unsafe_code)]

//! `libznn` in a host process with arguments and a home directory of its own. The host is this test
//! program, started again.

use std::env;
use std::fs;
use std::process::Command;

use serde_json::{json, Value};
use zenon_common::fs_lock::ScratchDir;
use zenon_node::node::default_data_dir;

/// The `config.json` that the host finds in its default data directory.
const HOST_CONFIG: &str = "ZENON_TEST_LIBZNN_HOST_CONFIG";

/// Is the host process when [`run_node_ignores_the_arguments_of_the_host`] starts it.
#[test]
fn host_process() {
    let Ok(config) = env::var(HOST_CONFIG) else {
        return;
    };
    fs::create_dir_all(default_data_dir()).unwrap();
    fs::write(format!("{}/config.json", default_data_dir()), config).unwrap();
    zenon_app::libznn::RunNode();
    zenon_app::libznn::StopNode();
}

/// `tools/go-v1-cli` recorded what `RunNode` of go-zenon-v1 prints for these files. None of them
/// starts a node, and `--exact` is no flag of `znnd`.
#[test]
fn run_node_ignores_the_arguments_of_the_host() {
    let recorded: Value = serde_json::from_str(include_str!("fixtures/go_v1_libznn.json")).unwrap();
    let cases = recorded["run_node"].as_array().unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let dir = ScratchDir::new("zenon-app-libznn-host").unwrap();
        let path = dir.path().to_string_lossy();
        let in_json = json!(path).to_string();
        let config = case["config"].as_str().unwrap();
        let config = config.replace("<D>", in_json.trim_matches('"'));
        let out = Command::new(env::current_exe().unwrap())
            .args(["--exact", "host_process", "--nocapture"])
            .env("HOME", dir.path())
            .env("LOCALAPPDATA", dir.path())
            .env(HOST_CONFIG, &config)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        let said: Vec<&str> = stderr
            .lines()
            .filter(|line| line.starts_with("libznn: "))
            .collect();
        let want = case["stderr"].as_str().unwrap().replace("<D>", &path);
        if cfg!(unix) {
            assert_eq!(said, want.lines().collect::<Vec<_>>(), "{config}: {stderr}");
        } else {
            assert_eq!(said.len(), 1, "{config}: {stderr}");
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(!stdout.contains("znnd successfully stopped"), "{stdout}");
    }
}
