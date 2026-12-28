//! Genesis parity with go-zenon-v1, against `tests/fixtures/go_v1_genesis.json`.
//!
//! The fixture is the output of the real go-zenon-v1 genesis package; `tools/go-v1-genesis/run.sh`
//! regenerates it.

use std::sync::LazyLock;

use serde_json::Value;
use zenon_abi::definition::VARIABLES_KEY_PREFIX;
use zenon_abi::GoString;
use zenon_common::encoding::hex::{decode_hex, encode_hex};
use zenon_common::math::U256;
use zenon_common::params::{PlasmaProfile, ProtocolParams};
use zenon_common::types::{PLASMA_CONTRACT, ZNN_TOKEN_STANDARD};
use zenon_genesis::{
    check_genesis, decode_genesis_config_json, marshal_genesis_json, new_genesis_concrete,
    GenesisConfig, GenesisImpl, GenesisPillarInfo, PillarContractConfig, EMBEDDED_GENESIS_JSON,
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

/// What Rust makes of a decoded document, in the words of the fixture's `outcomes`.
fn outcome(doc: &[u8]) -> String {
    let cfg = match decode_genesis_config_json(doc) {
        Ok(cfg) => cfg,
        Err(err) => return format!("parse {err}"),
    };
    if let Err(err) = check_genesis(Some(&cfg)) {
        return format!("check {err}");
    }
    format!(
        "ok {} {}",
        new_genesis_concrete(&cfg).momentum().hash,
        cfg.spork_address.expect("checked")
    )
}

fn go_outcome(case: &Value) -> String {
    match text(case, "error_stage") {
        "" => format!(
            "ok {} {}",
            text(case, "genesis_hash"),
            text(case, "spork_address")
        ),
        stage => format!("{stage} {}", text(case, "error")),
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
        assert_eq!(
            outcome(doc.as_bytes()),
            go_outcome(case),
            "{}",
            text(case, "name")
        );
    }
}

/// The plasma variables a node falls back to under each `PlasmaProfile`.
#[test]
fn plasma_profiles_match_go_v1() {
    for case in cases("profiles") {
        let name = text(case, "name");
        let profile = PlasmaProfile::from_name(name).expect(name);
        assert_eq!(profile.name(), name);
        let params = ProtocolParams::default().with_plasma_profile(profile);
        assert_eq!(params.plasma_profile, profile);
        assert_eq!(
            serde_json::json!({
                "name": name,
                "max_base_plasma_in_momentum": params.default_max_base_plasma_in_momentum,
                "fused_plasma_target": params.default_fused_plasma_target,
                "pow_plasma_target": params.default_pow_plasma_target,
                "max_price_change_percent": params.default_max_price_change_percent,
                "price_change_denominator": params.default_price_change_denominator,
            }),
            *case
        );
    }
}

/// Hand-written documents: `PlasmaConfig.Variables`, the accepted spellings of every section,
/// syntax and nesting limits, the consistency rules, and the `encoding/json` corner cases of
/// `tools/go-v1-genesis/documents.txt`.
#[test]
fn documents_match_go_v1() {
    for section in [
        "variable_documents",
        "shape_documents",
        "parse_documents",
        "check_documents",
        "encoding_json_documents",
    ] {
        for case in cases(section) {
            let name = text(case, "name");
            let doc = match case["json"].as_str() {
                Some(doc) => doc.as_bytes().to_vec(),
                None => decode_hex(case["json_hex"].as_str().unwrap_or_default()).unwrap(),
            };
            assert_eq!(outcome(&doc), go_outcome(case), "{section}/{name}");
            if text(case, "error_stage").is_empty() {
                let cfg = decode_genesis_config_json(&doc).expect(name);
                assert_eq!(
                    stored_plasma_variables(&new_genesis_concrete(&cfg)),
                    text(case, "plasma_variables_hex"),
                    "{section}/{name}"
                );
            }
        }
    }
}

/// What is written for a genesis, byte for byte.
#[test]
fn a_genesis_is_written_like_by_go_v1() {
    for case in cases("marshalled") {
        let cfg = decode_genesis_config_json(text(case, "json").as_bytes()).unwrap();
        assert_eq!(
            marshal_genesis_json(&cfg).unwrap(),
            text(case, "marshalled"),
            "{}",
            text(case, "name")
        );
    }

    // No document gives such a name: what is not UTF-8 is replaced in it.
    let name = GoString(b"<a>&\xe2\x80\xa8\xe2\x80\xa9\xff<\xef\xbf\xbd".to_vec());
    let pillar = GenesisPillarInfo {
        name,
        ..Default::default()
    };
    let cfg = GenesisConfig {
        pillar_config: Some(PillarContractConfig {
            pillars: vec![Some(pillar)],
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(
        marshal_genesis_json(&cfg).unwrap(),
        text(&VECTORS, "marshalled_name")
    );
}

/// What is said about a genesis that cannot be written, for one that gets worse from its last entry
/// to its first: always the newest problem.
#[test]
fn a_genesis_that_cannot_be_written_has_the_errors_of_go_v1() {
    type Spoil = fn(&mut GenesisConfig, U256);
    let steps: [Spoil; 15] = [
        |g, _| g.genesis_blocks.as_mut().unwrap().blocks.push(None),
        |g, amount| {
            let block = g.genesis_blocks.as_mut().unwrap().blocks[0].as_mut();
            let balances = &mut block.unwrap().balance_list;
            balances.insert(ZNN_TOKEN_STANDARD, amount);
        },
        |g, _| g.swap_config.as_mut().unwrap().entries.push(None),
        |g, amount| {
            let entry = &mut g.swap_config.as_mut().unwrap().entries[0];
            entry.as_mut().unwrap().qsr = amount;
        },
        |g, amount| {
            let entry = &mut g.swap_config.as_mut().unwrap().entries[0];
            entry.as_mut().unwrap().znn = amount;
        },
        |g, _| g.plasma_config.as_mut().unwrap().fusions.push(None),
        |g, amount| {
            let fusion = &mut g.plasma_config.as_mut().unwrap().fusions[0];
            fusion.as_mut().unwrap().amount = amount;
        },
        |g, _| g.token_config.as_mut().unwrap().tokens.push(None),
        |g, amount| {
            let token = &mut g.token_config.as_mut().unwrap().tokens[0];
            token.as_mut().unwrap().max_supply = amount;
        },
        |g, amount| {
            let token = &mut g.token_config.as_mut().unwrap().tokens[0];
            token.as_mut().unwrap().total_supply = amount;
        },
        |g, _| g.pillar_config.as_mut().unwrap().pillars.push(None),
        |g, amount| {
            let pillar = &mut g.pillar_config.as_mut().unwrap().pillars[0];
            let pillar = pillar.as_mut().unwrap();
            pillar.name = GoString(b"\"\xff".to_vec());
            pillar.amount = amount;
        },
        |g, _| g.pillar_config.as_mut().unwrap().legacy_entries.push(None),
        |g, _| g.pillar_config.as_mut().unwrap().delegations.push(None),
        |g, _| {
            let sporks = g.spork_config.as_mut().unwrap().sporks.as_mut();
            sporks.unwrap().push(None);
        },
    ];
    let entries = &cases("marshalled")[1];
    assert_eq!(text(entries, "name"), "entries");
    let mut cfg = decode_genesis_config_json(text(entries, "json").as_bytes()).unwrap();
    let too_long = U256::from_dec_str(&format!("1{}", "0".repeat(77))).unwrap();
    let errors = steps.map(|spoil| {
        spoil(&mut cfg, too_long);
        marshal_genesis_json(&cfg).map_err(|err| err.to_string())
    });
    let expected: Vec<_> = cases("marshal_errors")
        .iter()
        .map(|text| Err(text.as_str().unwrap().to_owned()))
        .collect();
    assert_eq!(errors.as_slice(), expected);
}

/// Every sequence of one to four tokens, on its own and at nesting depth 63: the first of the syntax,
/// depth and trailing-token errors is the one Go reports.
#[test]
fn json_syntax_errors_match_go_v1() {
    let syntax = &VECTORS["syntax"];
    let list = |field: &str| -> Vec<&str> {
        let list = syntax[field].as_array().expect(field);
        list.iter().map(|v| v.as_str().expect(field)).collect()
    };
    let tokens = list("tokens");
    let mut documents = Vec::new();
    for prefix in list("prefixes") {
        let mut sequences = vec![prefix.to_owned()];
        for _ in 0..4 {
            let longer = |sequence| tokens.iter().map(move |token| format!("{sequence}{token}"));
            sequences = sequences.iter().flat_map(longer).collect();
            documents.extend(sequences.iter().cloned());
        }
    }
    let expected = text(syntax, "outcomes");
    assert_eq!(documents.len(), expected.len());
    let mut wrong = Vec::new();
    for (doc, want) in documents.iter().zip(expected.chars()) {
        let error = decode_genesis_config_json(doc.as_bytes()).map_err(|err| err.to_string());
        let got = match error.err().unwrap_or_default().as_str() {
            err if err.ends_with("invalid JSON syntax") => 's',
            err if err.ends_with("trailing tokens after top-level JSON value") => 't',
            err if err.ends_with("maximum JSON nesting depth exceeded") => 'd',
            _ => '.',
        };
        if got != want {
            wrong.push(format!("{doc:?}: rust {got}, go {want}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} cases differ: {:#?}",
        wrong.len(),
        documents.len(),
        &wrong[..wrong.len().min(5)]
    );
}

/// Every value and key of a full document replaced or repeated, alone and in pairs: the same
/// documents are accepted, with the same hash, and the others report the same first problem.
#[test]
fn mutated_documents_match_go_v1() {
    let mutations = &VECTORS["mutations"];
    let document = text(mutations, "document");
    let list = |field: &str| -> Vec<&str> {
        let list = mutations[field].as_array().expect(field);
        list.iter().map(|v| v.as_str().expect(field)).collect()
    };
    let (texts, outcomes) = (list("texts"), list("outcomes"));
    let mut wrong = Vec::new();
    let cases = list("cases");
    for case in &cases {
        let (edits, expected) = case.split_once('=').expect("edits=outcome");
        let (mut doc, mut last) = (String::new(), 0);
        for edit in edits.split(';') {
            let numbers: Vec<usize> = edit.split(',').map(|n| n.parse().unwrap()).collect();
            doc += &document[last..numbers[0]];
            doc += texts[numbers[2]];
            last = numbers[1];
        }
        doc += &document[last..];
        let (got, want) = (
            outcome(doc.as_bytes()),
            outcomes[expected.parse::<usize>().unwrap()],
        );
        if got != want {
            wrong.push(format!(
                "{case}\n  rust: {got}\n  go:   {want}\n  doc:  {doc}"
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} cases differ:\n{}",
        wrong.len(),
        cases.len(),
        wrong[..wrong.len().min(5)].join("\n")
    );
}
