//! Genesis parity with go-zenon-v1, against `tests/fixtures/go_v1_genesis.json`.
//!
//! The fixture is the output of the real go-zenon-v1 genesis package; `tools/go-v1-genesis/run.sh`
//! regenerates it.

use std::sync::LazyLock;

use serde_json::Value;
use zenon_abi::definition::VARIABLES_KEY_PREFIX;
use zenon_common::encoding::hex::encode_hex;
use zenon_common::types::PLASMA_CONTRACT;
use zenon_genesis::{
    check_genesis, decode_genesis_config_json, new_genesis_concrete, GenesisConfig, GenesisError,
    GenesisErrorKind, GenesisImpl, EMBEDDED_GENESIS_JSON,
};

static VECTORS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("fixtures/go_v1_genesis.json")).expect("valid fixture")
});

fn cases(section: &str) -> &'static [Value] {
    let cases = VECTORS[section].as_array().expect(section);
    assert!(!cases.is_empty(), "{section}");
    cases
}

fn text<'a>(case: &'a Value, field: &str) -> &'a str {
    case[field].as_str().unwrap_or_else(|| panic!("{field}"))
}

/// Raw value stored under the plasma contract's variables key by the genesis account block.
fn stored_plasma_variables(genesis: &GenesisImpl) -> String {
    let block = genesis
        .account_block_transactions()
        .iter()
        .find(|t| t.block.address == PLASMA_CONTRACT)
        .expect("plasma contract genesis block");
    // Account patches carry contract storage under the account-store storage prefix `[0x04]`.
    let key = [&[4u8][..], &VARIABLES_KEY_PREFIX].concat();
    let changes = block.changes.as_ref().expect("genesis patch");
    changes
        .iter()
        .find(|(k, _)| *k == key.as_slice())
        .map(|(_, v)| encode_hex(v.expect("genesis never deletes")))
        .unwrap_or_default()
}

fn assert_outcome(case: &Value, decoded: Result<GenesisConfig, GenesisError>) {
    let name = text(case, "name");
    let go_error = text(case, "error");
    let checked = decoded.and_then(|cfg| check_genesis(Some(&cfg)).map(|()| cfg));
    match text(case, "error_stage") {
        "" => {
            let cfg = checked.unwrap_or_else(|err| panic!("{name}: Go accepts it, got {err}"));
            let genesis = new_genesis_concrete(&cfg);
            assert_eq!(
                genesis.momentum().hash.to_string(),
                text(case, "genesis_hash"),
                "{name}: genesis hash"
            );
            assert_eq!(
                cfg.spork_address.expect("checked").to_string(),
                text(case, "spork_address"),
                "{name}: spork address"
            );
            assert_eq!(
                stored_plasma_variables(&genesis),
                text(case, "plasma_variables_hex"),
                "{name}: stored plasma variables"
            );
        }
        "parse" => assert_eq!(
            checked.expect_err(name),
            GenesisError::InvalidGenesisJson,
            "{name}"
        ),
        "check" => {
            let err = checked.expect_err(name);
            if go_error.starts_with("genesis: invalid PlasmaConfig.Variables") {
                assert_eq!(
                    err.kind(),
                    GenesisErrorKind::InvalidPlasmaVariables,
                    "{name}"
                );
                assert_eq!(err.to_string(), go_error, "{name}");
            } else {
                assert_ne!(
                    err.kind(),
                    GenesisErrorKind::InvalidPlasmaVariables,
                    "{name}"
                );
                assert_ne!(err, GenesisError::InvalidGenesisJson, "{name}");
            }
        }
        stage => panic!("{name}: unknown stage {stage}"),
    }
}

/// The embedded Alphanet genesis with another chain identifier and `PlasmaConfig.Variables`.
/// Covers the unchanged Alphanet hash, one hash per profile, and the refusal on Alphanet.
#[test]
fn embedded_genesis_with_plasma_variables_matches_go_v1() {
    let replace_once = |doc: &str, from: &str, to: &str| {
        assert_eq!(doc.matches(from).count(), 1, "{from}");
        doc.replacen(from, to, 1)
    };
    for case in cases("embedded") {
        // Edited as text: the amounts do not survive a round trip through `serde_json::Value`.
        let doc = replace_once(
            EMBEDDED_GENESIS_JSON,
            r#""ChainIdentifier": 1,"#,
            &format!(r#""ChainIdentifier": {},"#, case["chain_identifier"]),
        );
        let doc = replace_once(
            &doc,
            r#""PlasmaConfig": {"#,
            &format!(r#""PlasmaConfig": {{"Variables": {},"#, case["variables"]),
        );
        assert_outcome(case, decode_genesis_config_json(doc.as_bytes()));
    }
}

/// `PlasmaConfig.Variables` decoding, bounds, the Alphanet refusal and the error order.
#[test]
fn plasma_variables_documents_match_go_v1() {
    for case in cases("variable_documents") {
        assert_outcome(
            case,
            decode_genesis_config_json(text(case, "json").as_bytes()),
        );
    }
}
