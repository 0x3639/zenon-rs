//! Disconnect reasons and enode records as go-zenon-v1 reads them (`testdata/vectors/p2p.json`).

use std::path::Path;

use serde::Deserialize;
use zenon_common::encoding::hex::decode_hex;
use zenon_p2p::discover::Node;
use zenon_p2p::message::RlpDecode;
use zenon_p2p::peer_error::{decode_disc_reason, decode_disc_reason_lenient, DiscReason};

#[derive(Deserialize)]
struct Vectors {
    disc_reasons: Vec<Reason>,
    disc_reason_decode_cases: Vec<DecodeCase>,
    node_rlp_cases: Vec<NodeCase>,
}

#[derive(Deserialize)]
struct Reason {
    code: u64,
    name: String,
}

#[derive(Deserialize)]
struct DecodeCase {
    name: String,
    input_hex: String,
    decode_bytes_reason: u64,
    decode_bytes_error: Option<String>,
}

#[derive(Deserialize)]
struct NodeCase {
    name: String,
    ip_hex: String,
    rlp_hex: String,
}

fn load_vectors() -> Vectors {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/vectors/p2p.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn disc_reasons_have_the_names_of_go_zenon_v1() {
    let reasons = load_vectors().disc_reasons;
    assert_eq!(reasons.len(), 15);
    let got: Vec<_> = reasons
        .iter()
        .map(|r| DiscReason(r.code).to_string())
        .collect();
    let want: Vec<_> = reasons.iter().map(|r| r.name.clone()).collect();
    assert_eq!(got, want);
}

/// The reason may stand in a list or alone, and an empty list is a requested disconnect. Strict
/// decoding refuses a payload that cannot be read, lenient decoding counts it as a breach of protocol.
#[test]
fn disc_payloads_are_read_as_by_go_zenon_v1() {
    let cases = load_vectors().disc_reason_decode_cases;
    assert_eq!(cases.len(), 8);
    let mut got = Vec::new();
    let mut want = Vec::new();
    for case in &cases {
        let payload = decode_hex(&case.input_hex).unwrap();
        got.push((
            case.name.as_str(),
            decode_disc_reason_lenient(&payload),
            decode_disc_reason(&payload).ok(),
        ));
        let reason = DiscReason(case.decode_bytes_reason);
        let strict = case.decode_bytes_error.is_none().then_some(reason);
        want.push((case.name.as_str(), reason, strict));
    }
    assert_eq!(got, want);
}

/// go-zenon-v1 writes the record of a node without an address but refuses to read it back.
#[test]
fn an_enode_record_without_an_address_is_refused() {
    let cases = load_vectors().node_rlp_cases;
    let case = cases.iter().find(|c| c.name == "zero_ip_and_ports");
    let case = case.expect("zero_ip_and_ports");
    assert!(case.ip_hex.is_empty());
    let record = decode_hex(&case.rlp_hex).unwrap();
    if let Ok(node) = Node::rlp_decode(&mut record.as_slice()) {
        panic!("decoded to {node:?}");
    }
}
