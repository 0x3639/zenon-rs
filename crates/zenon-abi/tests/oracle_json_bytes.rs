//! JSON of stored text that is not UTF-8, byte for byte (`testdata/vectors/abi.json`).

use std::path::Path;

use serde::Deserialize;
use zenon_abi::definition::{get_pillar_vote, get_project_entry};
use zenon_common::encoding::hex::decode_hex;
use zenon_common::storage::{KvWrite, MemKv};
use zenon_common::types::Hash;

#[derive(Deserialize)]
struct Vectors {
    non_utf8_storage_cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    kind: String,
    id_hex: String,
    raw_name_hex: String,
    storage_key_hex: String,
    storage_value_hex: String,
    lossy_json: String,
}

/// go-zenon-v1 writes every byte that is not UTF-8 as the escape `\ufffd`, not as the character.
#[test]
fn stored_text_that_is_not_utf8_is_escaped_in_json() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/vectors/abi.json");
    let vectors: Vectors = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(vectors.non_utf8_storage_cases.len(), 2);

    let mut got = Vec::new();
    let mut want = Vec::new();
    for case in vectors.non_utf8_storage_cases {
        let hex = |text: &str| decode_hex(text).unwrap();
        let mut store = MemKv::new();
        store
            .put(&hex(&case.storage_key_hex), &hex(&case.storage_value_hex))
            .unwrap();
        let id = Hash::from_hex(&case.id_hex).unwrap();
        got.push(match case.kind.as_str() {
            "project" => serde_json::to_string(&get_project_entry(&store, id).unwrap()).unwrap(),
            "pillar_vote" => {
                let vote = get_pillar_vote(&store, id, hex(&case.raw_name_hex)).unwrap();
                serde_json::to_string(&vote).unwrap()
            }
            other => panic!("unexpected kind {other}"),
        });
        want.push(case.lossy_json);
    }
    assert_eq!(got, want);
}
