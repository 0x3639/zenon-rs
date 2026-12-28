#![forbid(unsafe_code)]

//! Command `genesishash` prints the hash of the genesis momentum that a genesis
//! file produces, computed here from the file and not asked of a running node.
//!
//! It is `cmd/genesishash` of go-zenon-v1.
//!
//! Usage: `genesishash <genesis.json>`

use std::io::{self, Write};
use std::process::ExitCode;

use zenon_app::goflag::process_args;
use zenon_genesis::read_genesis_config_from_file;

fn compute_genesis_hash(path: &str) -> Result<String, String> {
    let genesis = read_genesis_config_from_file(path).map_err(|err| err.to_string())?;
    let momentum = genesis.get_genesis_momentum();
    if momentum.height != 1 {
        return Err("no genesis momentum at height 1".to_string());
    }
    Ok(momentum.hash.to_string())
}

fn run_args(args: &[&str]) -> ExitCode {
    let &[path] = args else {
        complain("usage: genesishash <genesis.json>");
        return ExitCode::from(2);
    };
    match compute_genesis_hash(path) {
        Ok(hash) => {
            let _ = writeln!(io::stdout(), "{hash}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            complain(&format!("error: {err}"));
            ExitCode::from(1)
        }
    }
}

/// Whoever closed the output does not want it.
fn complain(line: &str) {
    let _ = writeln!(io::stderr(), "{line}");
}

fn main() -> ExitCode {
    match process_args() {
        Ok(args) => run_args(&args.iter().map(String::as_str).collect::<Vec<_>>()),
        Err(err) => {
            complain(&format!("error: {err}"));
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_common::fs_lock::ScratchDir;
    use zenon_genesis::EMBEDDED_GENESIS_JSON;

    #[test]
    fn computes_hash_for_valid_genesis_file() {
        let dir = ScratchDir::new("zenon-app-genesishash").unwrap();
        let path = dir.path().join("genesis.json");
        std::fs::write(&path, EMBEDDED_GENESIS_JSON).unwrap();

        let hash = compute_genesis_hash(path.to_str().unwrap()).unwrap();
        assert_eq!(hash.len(), 64);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));

        // Must match the embedded genesis momentum hash deterministically.
        let embedded = zenon_genesis::make_embedded_genesis_config();
        assert_eq!(hash, embedded.get_genesis_momentum().hash.to_string());
    }

    #[test]
    fn rejects_missing_and_empty_paths() {
        let dir = ScratchDir::new("zenon-app-genesishash").unwrap();
        let missing = dir.path().join("missing.json");
        assert!(compute_genesis_hash(missing.to_str().unwrap()).is_err());
        assert!(compute_genesis_hash("").is_err());
    }

    #[test]
    fn wrong_arg_count_returns_exit_2() {
        assert_eq!(run_args(&[]), ExitCode::from(2));
        assert_eq!(run_args(&["a", "b"]), ExitCode::from(2));
    }
}
