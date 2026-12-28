//! Answers of go-zenon-v1 that reach RPC clients through the chain
//! (`testdata/vectors/pow_dp.json`).

use std::path::Path;

use serde::Deserialize;
use zenon_chain::ChainError;

#[derive(Deserialize)]
struct Vectors {
    higher_price_cases: Vec<PriceCase>,
}

#[derive(Deserialize)]
struct PriceCase {
    result: String,
    #[serde(default)]
    error: String,
}

#[test]
fn a_block_that_pays_less_has_the_text_of_go_zenon_v1() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/vectors/pow_dp.json");
    let vectors: Vectors = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let cases = vectors.higher_price_cases;
    let worse = cases.iter().find(|c| c.result == "worse").unwrap();
    assert_eq!(ChainError::BlockPriceWorse.to_string(), worse.error);
}
