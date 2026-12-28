//! Genesis files with `PlasmaConfig.Variables`: section `plasma_variables` of
//! `testdata/vectors/genesis.json`, generated from the real go-zenon-v1.

use std::path::Path;

use serde::Deserialize;
use serde_json::Value;
use zenon_common::encoding::hex::encode_hex;
use zenon_common::types::PLASMA_CONTRACT;
use zenon_genesis::{
    check_genesis, decode_genesis_config_json, new_genesis_concrete, GenesisConfig,
};

#[derive(Deserialize)]
struct Vectors {
    mock_genesis: MockGenesis,
    plasma_variables: Vec<Case>,
}

#[derive(Deserialize)]
struct MockGenesis {
    config_json: String,
    momentum_hash: String,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    chain_identifier: u64,
    variables_json: String,
    #[serde(default)]
    error: String,
    #[serde(default)]
    momentum_hash: String,
    #[serde(default)]
    momentum_changes_hash: String,
    #[serde(default)]
    plasma_changes_hash: String,
    #[serde(default)]
    stored_hex: String,
}

fn load() -> Vectors {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/vectors/genesis.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The genesis file of `case`: the mock genesis with its chain identifier and variables.
fn config(mock_json: &str, case: &Case) -> GenesisConfig {
    let mut file: Value = serde_json::from_str(mock_json).unwrap();
    file["ChainIdentifier"] = case.chain_identifier.into();
    file["PlasmaConfig"]["Variables"] = serde_json::from_str(&case.variables_json).unwrap();
    decode_genesis_config_json(file.to_string().as_bytes()).unwrap()
}

#[test]
fn a_genesis_file_without_variables_builds_the_mock_genesis() {
    let mock = load().mock_genesis;
    let config = decode_genesis_config_json(mock.config_json.as_bytes()).unwrap();
    check_genesis(Some(&config)).unwrap();
    let genesis = new_genesis_concrete(&config);
    assert_eq!(genesis.momentum().hash.to_string(), mock.momentum_hash);
}

#[test]
fn genesis_stores_the_plasma_variables() {
    let vectors = load();
    let accepted: Vec<_> = (vectors.plasma_variables.iter())
        .filter(|case| case.error.is_empty())
        .collect();
    assert_eq!(accepted.len(), 2);
    for case in accepted {
        let config = config(&vectors.mock_genesis.config_json, case);
        check_genesis(Some(&config)).unwrap();
        let genesis = new_genesis_concrete(&config);

        let plasma = (genesis.account_block_transactions().iter())
            .find(|tx| tx.block.address == PLASMA_CONTRACT)
            .unwrap();
        // The record of the key [0x04, 0x03] in the block's patch.
        let stored = format!("01020403a001{}", case.stored_hex);
        let patch = encode_hex(&plasma.changes.as_ref().unwrap().dump());
        assert!(patch.contains(&stored), "{}: not stored", case.name);
        assert_eq!(
            plasma.block.changes_hash.to_string(),
            case.plasma_changes_hash,
            "{}",
            case.name
        );

        let momentum = genesis.momentum();
        assert_eq!(
            (momentum.changes_hash.to_string(), momentum.hash.to_string()),
            (
                case.momentum_changes_hash.clone(),
                case.momentum_hash.clone()
            ),
            "{}",
            case.name
        );
    }
}

#[test]
fn genesis_refuses_plasma_variables_go_zenon_v1_refuses() {
    let vectors = load();
    let refused: Vec<_> = (vectors.plasma_variables.iter())
        .filter(|case| !case.error.is_empty())
        .collect();
    assert_eq!(refused.len(), 7);
    let mut got = Vec::new();
    let mut want = Vec::new();
    for case in refused {
        let config = config(&vectors.mock_genesis.config_json, case);
        let error = check_genesis(Some(&config)).err().map(|e| e.to_string());
        got.push((case.name.as_str(), error));
        want.push((case.name.as_str(), Some(case.error.clone())));
    }
    assert_eq!(got, want);
}
