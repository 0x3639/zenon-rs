//! Differential parity integration tests against the deterministic Go-oracle golden vectors
//! in `testdata/vectors/consensus.json` (generated from go-zenon-v1 by
//! `tools/go-oracle`).

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::path::PathBuf;

use serde::Deserialize;
use zenon_common::encoding::hex::{decode_hex as hex_decode, encode_hex};
use zenon_common::math::I512;
use zenon_common::params::ConsensusConfig;
use zenon_common::time::unix_secs_to_system_time;
use zenon_common::types::{Address, Hash, HashHeight, PillarDelegation, ZNN_TOKEN_STANDARD};
use zenon_consensus::storage::{ElectionData, Point, ProducerDetail};
use zenon_consensus::{
    new_algorithm_context, new_election_algorithm, Context, ElectionAlgorithm, GoRand,
};

fn vector_path(filename: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/vectors")
        .join(filename)
}

fn load_consensus_vectors() -> ConsensusVectors {
    let path = vector_path("consensus.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()))
}

fn decode_hex(s: &str) -> Vec<u8> {
    if s.is_empty() {
        Vec::new()
    } else {
        hex_decode(s).unwrap_or_else(|e| panic!("invalid hex {s:?}: {e}"))
    }
}

fn parse_i512(s: &str) -> I512 {
    I512::from_dec_str(s).unwrap_or_else(|e| panic!("invalid I512 {s:?}: {e}"))
}

#[derive(Deserialize)]
struct ConsensusVectors {
    go_math_rand_perms: Vec<GoRandPermVector>,
    election_schedules: Vec<ElectionScheduleVector>,
    points: Vec<ConsensusStoragePointVector>,
    point_left_appends: Vec<PointLeftAppendVector>,
    point_decode_edge_cases: Vec<PointDecodeEdgeCase>,
    election_datas: Vec<ElectionDataProtoVector>,
    election_decode_cases: Vec<ElectionDecodeCase>,
}

#[derive(Deserialize)]
struct ElectionDecodeCase {
    name: String,
    proto_hex: String,
    reencoded_hex: String,
    error: Option<String>,
}

#[derive(Deserialize)]
struct GoRandPermVector {
    seed: i64,
    n: usize,
    perm: Vec<usize>,
}

#[derive(Deserialize)]
struct ConsensusPillarInput {
    name: String,
    producing: String,
    weight_dec: String,
}

impl ConsensusPillarInput {
    fn to_delegation(&self) -> PillarDelegation {
        PillarDelegation::new(
            self.name.clone(),
            Address::parse(&self.producing).unwrap(),
            parse_i512(&self.weight_dec),
        )
    }
}

#[derive(Deserialize)]
struct ElectionScheduleVector {
    name: String,
    node_count: u8,
    rand_count: u8,
    proof_height: u64,
    proof_hash: String,
    delegations: Vec<ConsensusPillarInput>,
    error: Option<String>,
    producers: Vec<ConsensusPillarInput>,
}

#[derive(Deserialize)]
struct ProducerDetailEntry {
    name: String,
    expected_num: u32,
    factual_num: u32,
    weight_dec: String,
}

#[derive(Deserialize)]
struct ConsensusStoragePointVector {
    name: String,
    prev_hash: String,
    end_hash: String,
    is_empty: bool,
    total_weight_dec: String,
    pillars_sorted: Vec<ProducerDetailEntry>,
    canonical_sorted_proto_hex: String,
    exact_go_marshal_order: bool,
}

impl ConsensusStoragePointVector {
    fn to_point(&self) -> Point {
        let mut pillars = HashMap::with_capacity(self.pillars_sorted.len());
        for entry in &self.pillars_sorted {
            pillars.insert(
                entry.name.clone(),
                ProducerDetail::new(
                    entry.expected_num,
                    entry.factual_num,
                    parse_i512(&entry.weight_dec),
                ),
            );
        }
        Point {
            prev_hash: Hash::from_hex(&self.prev_hash).unwrap(),
            end_hash: Hash::from_hex(&self.end_hash).unwrap(),
            pillars,
            total_weight: parse_i512(&self.total_weight_dec),
        }
    }
}

#[derive(Deserialize)]
struct PointLeftAppendVector {
    name: String,
    right: ConsensusStoragePointVector,
    left: ConsensusStoragePointVector,
    error: Option<String>,
    merged: Option<ConsensusStoragePointVector>,
}

#[derive(Deserialize)]
struct PointDecodeEdgeCase {
    name: String,
    proto_hex: String,
    error: Option<String>,
    decoded_prev_hash: String,
    decoded_end_hash: String,
    decoded_total_weight_dec: String,
    decoded_pillars_sorted: Vec<ProducerDetailEntry>,
}

#[derive(Deserialize)]
struct ElectionDataProtoVector {
    name: String,
    producers: Vec<String>,
    delegations: Vec<ConsensusPillarInput>,
    proto_hex: String,
}

#[test]
fn oracle_go_math_rand_v1_perms() {
    let vectors = load_consensus_vectors();
    assert_eq!(vectors.go_math_rand_perms.len(), 12);

    for v in &vectors.go_math_rand_perms {
        let mut rng = GoRand::new(v.seed);
        let got = rng.perm(v.n);
        assert_eq!(
            got, v.perm,
            "GoRand::perm mismatch for seed={} n={}",
            v.seed, v.n
        );
    }
}

#[test]
fn oracle_election_algorithm_schedules() {
    let vectors = load_consensus_vectors();
    assert_eq!(vectors.election_schedules.len(), 14);

    for v in &vectors.election_schedules {
        let cfg = ConsensusConfig {
            block_time: 10,
            node_count: v.node_count,
            rand_count: v.rand_count,
            counting_zts: ZNN_TOKEN_STANDARD,
        };
        let cg = Context::with_config(unix_secs_to_system_time(1_000_000_000), cfg);
        let algo = new_election_algorithm(cg);

        let delegations: Vec<PillarDelegation> = v
            .delegations
            .iter()
            .map(ConsensusPillarInput::to_delegation)
            .collect();
        let hh = HashHeight::new(Hash::from_hex(&v.proof_hash).unwrap(), v.proof_height);

        let result = algo.select_producers(&new_algorithm_context(delegations, hh));
        match &v.error {
            Some(expected_err) => {
                let err = result.expect_err(&format!("expected error for schedule {}", v.name));
                assert_eq!(
                    err.to_string(),
                    *expected_err,
                    "error mismatch for schedule {}",
                    v.name
                );
            }
            None => {
                let got = result
                    .unwrap_or_else(|e| panic!("unexpected error for schedule {}: {e}", v.name));
                let expected: Vec<PillarDelegation> = v
                    .producers
                    .iter()
                    .map(ConsensusPillarInput::to_delegation)
                    .collect();
                assert_eq!(got, expected, "producer schedule mismatch for {}", v.name);
            }
        }
    }
}

#[test]
fn oracle_storage_points_marshal_and_unmarshal() {
    let vectors = load_consensus_vectors();
    assert_eq!(vectors.points.len(), 3);

    for v in &vectors.points {
        let pt = v.to_point();
        assert_eq!(
            pt.is_empty(),
            v.is_empty,
            "is_empty mismatch for {}",
            v.name
        );

        // Rust Point::marshal emits canonical name-sorted protobuf bytes (PORTING.md §2.1).
        let encoded = pt.marshal();
        let expected_bytes = decode_hex(&v.canonical_sorted_proto_hex);
        assert_eq!(
            encoded, expected_bytes,
            "canonical proto bytes mismatch for {} (exact_go_marshal_order={})",
            v.name, v.exact_go_marshal_order
        );

        // Unmarshal canonical proto bytes and compare decoded Point values (L5).
        let decoded = Point::unmarshal(&expected_bytes)
            .unwrap_or_else(|e| panic!("Point::unmarshal failed for {}: {e}", v.name));
        assert_eq!(decoded, pt, "decoded Point mismatch for {}", v.name);
        assert_eq!(decoded.is_empty(), v.is_empty);
    }
}

#[test]
fn oracle_storage_point_left_appends() {
    let vectors = load_consensus_vectors();
    assert_eq!(vectors.point_left_appends.len(), 2);

    for v in &vectors.point_left_appends {
        let mut right = v.right.to_point();
        let left = v.left.to_point();

        assert_eq!(
            right.marshal(),
            decode_hex(&v.right.canonical_sorted_proto_hex),
            "right proto mismatch for {}",
            v.name
        );
        assert_eq!(
            left.marshal(),
            decode_hex(&v.left.canonical_sorted_proto_hex),
            "left proto mismatch for {}",
            v.name
        );

        let res = right.left_append(&left);
        match &v.error {
            Some(expected_err) => {
                let err = res.expect_err(&format!("expected LeftAppend error for {}", v.name));
                assert_eq!(
                    err.to_string(),
                    *expected_err,
                    "LeftAppend error string mismatch for {}",
                    v.name
                );
            }
            None => {
                res.unwrap_or_else(|e| panic!("LeftAppend failed for {}: {e}", v.name));
                let expected = v.merged.as_ref().expect("merged point present on success");
                assert_eq!(
                    right,
                    expected.to_point(),
                    "merged Point mismatch for {}",
                    v.name
                );
                assert_eq!(
                    right.marshal(),
                    decode_hex(&expected.canonical_sorted_proto_hex),
                    "merged proto mismatch for {}",
                    v.name
                );
            }
        }
    }
}

#[test]
fn oracle_storage_point_decode_edge_cases() {
    let vectors = load_consensus_vectors();
    assert_eq!(vectors.point_decode_edge_cases.len(), 18);

    for v in &vectors.point_decode_edge_cases {
        let res = Point::unmarshal(&decode_hex(&v.proto_hex));
        if let Some(expected_err) = &v.error {
            let err = res.expect_err(&format!("expected unmarshal error for {}", v.name));
            assert_eq!(
                err.to_string(),
                *expected_err,
                "unmarshal error mismatch for {}",
                v.name
            );
            continue;
        }
        let recv = res.unwrap_or_else(|e| panic!("unmarshal failed for {}: {e}", v.name));

        assert_eq!(
            recv.prev_hash,
            Hash::from_hex(&v.decoded_prev_hash).unwrap(),
            "decoded prev_hash mismatch for {}",
            v.name
        );
        assert_eq!(
            recv.end_hash,
            Hash::from_hex(&v.decoded_end_hash).unwrap(),
            "decoded end_hash mismatch for {}",
            v.name
        );
        assert_eq!(
            recv.total_weight,
            parse_i512(&v.decoded_total_weight_dec),
            "decoded total_weight mismatch for {}",
            v.name
        );
        assert_eq!(
            recv.pillars.len(),
            v.decoded_pillars_sorted.len(),
            "decoded pillar count mismatch for {}",
            v.name
        );
        for entry in &v.decoded_pillars_sorted {
            let got = recv
                .pillars
                .get(&entry.name)
                .unwrap_or_else(|| panic!("missing pillar {} in {}", entry.name, v.name));
            assert_eq!(got.expected_num, entry.expected_num);
            assert_eq!(got.factual_num, entry.factual_num);
            assert_eq!(got.weight, parse_i512(&entry.weight_dec));
        }
    }
}

#[test]
fn oracle_storage_election_datas() {
    let vectors = load_consensus_vectors();
    assert_eq!(vectors.election_datas.len(), 3);

    for v in &vectors.election_datas {
        let producers: Vec<Address> = v
            .producers
            .iter()
            .map(|s| Address::parse(s).unwrap())
            .collect();
        let delegations: Vec<PillarDelegation> = v
            .delegations
            .iter()
            .map(ConsensusPillarInput::to_delegation)
            .collect();

        let ed = ElectionData::new(producers, delegations);
        let expected_bytes = decode_hex(&v.proto_hex);
        let encoded = ed.marshal();
        assert_eq!(
            encoded, expected_bytes,
            "ElectionData::marshal bytes mismatch for {}",
            v.name
        );

        let decoded = ElectionData::unmarshal(&expected_bytes)
            .unwrap_or_else(|e| panic!("ElectionData::unmarshal failed for {}: {e}", v.name));
        assert_eq!(
            decoded, ed,
            "ElectionData roundtrip mismatch for {}",
            v.name
        );
        assert_eq!(decoded.marshal(), expected_bytes);
    }
}

#[test]
fn oracle_storage_election_data_decode_cases() {
    let cases = load_consensus_vectors().election_decode_cases;
    assert_eq!(cases.len(), 13);
    let mut got = Vec::new();
    let mut want = Vec::new();
    for case in &cases {
        let result = ElectionData::unmarshal(&decode_hex(&case.proto_hex))
            .map(|data| encode_hex(&data.marshal()))
            .map_err(|err| err.to_string());
        got.push((case.name.as_str(), result));
        let result = match &case.error {
            Some(err) => Err(err.clone()),
            None => Ok(case.reencoded_hex.clone()),
        };
        want.push((case.name.as_str(), result));
    }
    assert_eq!(got, want);
}
