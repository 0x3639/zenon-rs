//! Answers of go-zenon-v1 that reach RPC clients through the chain
//! (`testdata/vectors/chain.json`, `testdata/vectors/pow_dp.json`).

use std::path::Path;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use zenon_chain::momentum::MomentumStore;
use zenon_chain::ChainError;
use zenon_common::encoding::hex::decode_hex;
use zenon_common::storage::MemKv;
use zenon_nom::deserialize_momentum;

#[derive(Deserialize)]
struct ChainVectors {
    momentum_queries: Queries,
}

#[derive(Deserialize)]
struct Queries {
    hole_below_frontier: Hole,
}

#[derive(Deserialize)]
struct Hole {
    frontier_momentum_proto_hex: String,
    query_height: u64,
    higher: bool,
    count: u64,
    expected_error: String,
}

#[derive(Deserialize)]
struct PowVectors {
    higher_price_cases: Vec<PriceCase>,
}

#[derive(Deserialize)]
struct PriceCase {
    result: String,
    #[serde(default)]
    error: String,
}

fn load<T: DeserializeOwned>(name: &str) -> T {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/vectors")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// A list by height ends at a momentum that is missing.
#[test]
fn a_missing_momentum_ends_the_list() {
    let hole = load::<ChainVectors>("chain.json")
        .momentum_queries
        .hole_below_frontier;
    assert_eq!(hole.expected_error, "");

    let mut store = MomentumStore::new(None, MemKv::new());
    let bytes = decode_hex(&hole.frontier_momentum_proto_hex).unwrap();
    let frontier = deserialize_momentum(&bytes).unwrap();
    store.set_frontier(frontier.identifier(), &bytes).unwrap();

    match store.get_momentums_by_height(hole.query_height, hole.higher, hole.count) {
        Ok(list) => assert_eq!(list, []),
        Err(err) => panic!("go-zenon-v1 answers with an empty list, here: {err}"),
    }
}

#[test]
fn a_block_that_pays_less_has_the_text_of_go_zenon_v1() {
    let cases = load::<PowVectors>("pow_dp.json").higher_price_cases;
    let worse = cases.iter().find(|c| c.result == "worse").unwrap();
    assert_eq!(ChainError::BlockPriceWorse.to_string(), worse.error);
}
