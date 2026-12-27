//! Texts of the price comparison of go-zenon-v1 (`testdata/vectors/pow_dp.json`). `Chain` returns
//! them for a block that does not pay enough to replace another.

use std::path::Path;

use serde::Deserialize;
use zenon_pow::dp::DpError;

#[derive(Deserialize)]
struct Vectors {
    higher_price_cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    result: String,
    #[serde(default)]
    error: String,
}

#[test]
fn price_errors_have_the_texts_of_go_zenon_v1() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/vectors/pow_dp.json");
    let vectors: Vectors = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();

    let mut got = Vec::new();
    let mut want = Vec::new();
    for case in &vectors.higher_price_cases {
        let error = match case.result.as_str() {
            "worse" => DpError::BlockPriceWorse,
            "same" => DpError::BlockPriceSame,
            _ => continue,
        };
        got.push((case.name.as_str(), error.to_string()));
        want.push((case.name.as_str(), case.error.clone()));
    }
    assert_eq!(want.len(), 2);
    assert_eq!(got, want);
}
