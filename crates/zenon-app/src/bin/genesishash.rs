#![forbid(unsafe_code)]

//! Command `genesishash` prints the hash of the genesis momentum that a genesis
//! file produces, computed here from the file and not asked of a running node.
//!
//! 1:1 port of Go `test/devnet/genesishash/main.go`.
//!
//! Usage: `genesishash <genesis.json>`

use std::env;
use std::process::ExitCode;

use zenon_genesis::read_genesis_config_from_file;

fn compute_genesis_hash(path: &str) -> Result<String, String> {
    let genesis = read_genesis_config_from_file(path)
        .map_err(|err| err.to_string())?
        .ok_or_else(|| "no genesis momentum at height 1".to_string())?;
    let momentum = genesis.get_genesis_momentum();
    if momentum.height != 1 {
        return Err("no genesis momentum at height 1".to_string());
    }
    Ok(momentum.hash.to_string())
}

fn run_args<I, S>(args: I) -> ExitCode
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
    if args.len() != 2 {
        eprintln!("usage: genesishash <genesis.json>");
        return ExitCode::from(2);
    }
    match compute_genesis_hash(&args[1]) {
        Ok(hash) => {
            println!("{hash}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("genesishash: {err}");
            ExitCode::from(1)
        }
    }
}

fn main() -> ExitCode {
    run_args(env::args())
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
        let embedded = zenon_genesis::make_embedded_genesis_config().unwrap();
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
        assert_eq!(run_args(["genesishash"]), ExitCode::from(2));
        assert_eq!(run_args(["genesishash", "a", "b"]), ExitCode::from(2));
    }
}
