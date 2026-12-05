//! Differential parity integration tests against the deterministic Go-oracle golden vectors
//! in `testdata/vectors/nom.json` and `testdata/vectors/rlp.json` (generated from `go-zenon/dev`
//! commit `175f30560fa7347880f0c98cabb1ad27ba849f06`).

use std::path::PathBuf;

use serde::Deserialize;
use zenon_common::encoding::hex::{decode_hex as raw_decode_hex, encode_hex};
use zenon_common::math::WireInt;
use zenon_common::rlp::RlpError;
use zenon_common::time::unix_secs_to_system_time;
use zenon_common::types::{AccountHeader, Address, Hash, HashHeight, ZenonTokenStandard};
use zenon_nom::{
    decode_account_block, decode_account_blocks, decode_detailed_momentum,
    decode_detailed_momentums, decode_momentum, deserialize_account_block, deserialize_momentum,
    encode_account_block, encode_account_blocks, encode_detailed_momentum,
    encode_detailed_momentums, encode_momentum, new_momentum_content, AccountBlock,
    DetailedMomentum, Momentum, MomentumContent, NomError, Nonce, MAX_AMOUNT_DIGITS,
    MAX_DESCENDANT_DEPTH,
};

fn vector_path(filename: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/vectors")
        .join(filename)
}

fn load_json<T: for<'de> Deserialize<'de>>(filename: &str) -> T {
    let path = vector_path(filename);
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()))
}

fn decode_hex(s: &str) -> Vec<u8> {
    if s.is_empty() {
        Vec::new()
    } else {
        raw_decode_hex(s).unwrap_or_else(|e| panic!("invalid hex {s:?}: {e}"))
    }
}

fn rlp_decode_exact<T>(
    f: impl FnOnce(&mut &[u8]) -> Result<T, RlpError>,
    bytes: &[u8],
) -> Result<T, RlpError> {
    let mut slice = bytes;
    let val = f(&mut slice)?;
    if !slice.is_empty() {
        return Err(RlpError::TrailingBytes);
    }
    Ok(val)
}

// ---------------------------------------------------------------------------
// Shared vector schema structs
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct HashHeightField {
    hash: String,
    height: u64,
}

#[derive(Deserialize)]
struct AccountHeaderField {
    address: String,
    hash: String,
    height: u64,
}

#[derive(Deserialize)]
struct AccountBlockFields {
    version: u64,
    chain_identifier: u64,
    block_type: u64,
    hash: String,
    previous_hash: String,
    height: u64,
    momentum_acknowledged: HashHeightField,
    address: String,
    to_address: String,
    amount_dec: String,
    #[allow(dead_code)]
    amount_was_nil: bool,
    token_standard: String,
    from_block_hash: String,
    descendant_blocks: Vec<AccountBlockFields>,
    data_hex: String,
    fused_plasma: u64,
    difficulty: u64,
    nonce_hex: String,
    base_plasma: u64,
    total_plasma: u64,
    changes_hash: String,
    public_key_hex: String,
    signature_hex: String,
}

impl AccountBlockFields {
    fn to_block(&self) -> AccountBlock {
        AccountBlock {
            version: self.version,
            chain_identifier: self.chain_identifier,
            block_type: self.block_type,
            hash: Hash::from_hex(&self.hash).unwrap(),
            previous_hash: Hash::from_hex(&self.previous_hash).unwrap(),
            height: self.height,
            momentum_acknowledged: HashHeight::new(
                Hash::from_hex(&self.momentum_acknowledged.hash).unwrap(),
                self.momentum_acknowledged.height,
            ),
            address: Address::parse(&self.address).unwrap(),
            to_address: Address::parse(&self.to_address).unwrap(),
            amount: self.amount_dec.parse::<WireInt>().unwrap(),
            token_standard: ZenonTokenStandard::parse(&self.token_standard).unwrap(),
            from_block_hash: Hash::from_hex(&self.from_block_hash).unwrap(),
            descendant_blocks: self
                .descendant_blocks
                .iter()
                .map(AccountBlockFields::to_block)
                .collect(),
            data: decode_hex(&self.data_hex),
            fused_plasma: self.fused_plasma,
            difficulty: self.difficulty,
            nonce: Nonce::from_hex(&self.nonce_hex).unwrap(),
            base_plasma: self.base_plasma,
            total_plasma: self.total_plasma,
            changes_hash: Hash::from_hex(&self.changes_hash).unwrap(),
            public_key: decode_hex(&self.public_key_hex),
            signature: decode_hex(&self.signature_hex),
        }
    }
}

#[derive(Deserialize)]
struct MomentumFields {
    version: u64,
    chain_identifier: u64,
    hash: String,
    previous_hash: String,
    height: u64,
    timestamp_unix: u64,
    data_hex: String,
    content: Vec<AccountHeaderField>,
    changes_hash: String,
    public_key_hex: String,
    signature_hex: String,
    next_fusion_price: u64,
    next_work_price: u64,
}

impl MomentumFields {
    fn to_momentum(&self) -> Momentum {
        let headers: Vec<AccountHeader> = self
            .content
            .iter()
            .map(|h| {
                AccountHeader::new(
                    Address::parse(&h.address).unwrap(),
                    HashHeight::new(Hash::from_hex(&h.hash).unwrap(), h.height),
                )
            })
            .collect();
        Momentum {
            version: self.version,
            chain_identifier: self.chain_identifier,
            hash: Hash::from_hex(&self.hash).unwrap(),
            previous_hash: Hash::from_hex(&self.previous_hash).unwrap(),
            height: self.height,
            timestamp_unix: self.timestamp_unix,
            timestamp: None,
            data: decode_hex(&self.data_hex),
            content: MomentumContent(headers),
            changes_hash: Hash::from_hex(&self.changes_hash).unwrap(),
            public_key: decode_hex(&self.public_key_hex),
            signature: decode_hex(&self.signature_hex),
            next_fusion_price: self.next_fusion_price,
            next_work_price: self.next_work_price,
        }
    }
}

// ---------------------------------------------------------------------------
// testdata/vectors/nom.json schema & parity tests
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct NomVectors {
    max_amount_digits: usize,
    max_descendant_depth: usize,
    account_blocks: Vec<AccountBlockVector>,
    account_block_json_edge_cases: Vec<AccountBlockJsonEdgeCase>,
    momentum_content_sort: MomentumContentSortVector,
    momentums: Vec<MomentumVector>,
    detailed_momentums: Vec<DetailedMomentumVector>,
}

#[derive(Deserialize)]
struct AccountBlockVector {
    name: String,
    fields: AccountBlockFields,
    descendant_blocks_hash_hex: String,
    computed_hash_hex: String,
    hash_matches: bool,
    is_send_block: bool,
    is_receive_block: bool,
    signature_valid: bool,
    signature_error: Option<String>,
    producer_address: String,
    producer_matches_address: bool,
    proto_hex: String,
    json: String,
}

#[derive(Deserialize)]
struct AccountBlockJsonEdgeCase {
    name: String,
    input_json: String,
    valid: bool,
    decoded_amount_dec: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct MomentumContentSortVector {
    input_headers: Vec<AccountHeaderField>,
    sorted_headers: Vec<AccountHeaderField>,
    content_bytes_hex: String,
    content_hash_hex: String,
}

#[derive(Deserialize)]
struct MomentumVector {
    name: String,
    fields: MomentumFields,
    content_bytes_hex: String,
    content_hash_hex: String,
    computed_hash_hex: String,
    hash_matches: bool,
    signature_valid: bool,
    signature_error: Option<String>,
    proto_hex: String,
    json: String,
}

#[derive(Deserialize)]
struct DetailedMomentumVector {
    name: String,
    momentum_hash: String,
    momentum_proto_hex: String,
    block_hashes: Vec<String>,
    json: String,
}

#[test]
fn oracle_parity_nom_json() {
    let v: NomVectors = load_json("nom.json");
    assert_eq!(v.max_amount_digits, MAX_AMOUNT_DIGITS);
    assert_eq!(v.max_descendant_depth, MAX_DESCENDANT_DEPTH);

    // 1. AccountBlock vectors (all 10 cases)
    assert!(!v.account_blocks.is_empty());
    for tc in &v.account_blocks {
        let ab = tc.fields.to_block();

        assert_eq!(
            ab.descendant_blocks_hash().to_string(),
            tc.descendant_blocks_hash_hex,
            "{}: descendant_blocks_hash mismatch",
            tc.name
        );
        let computed = ab.compute_hash();
        assert_eq!(
            computed.to_string(),
            tc.computed_hash_hex,
            "{}: compute_hash mismatch",
            tc.name
        );
        assert_eq!(
            computed == ab.hash,
            tc.hash_matches,
            "{}: hash_matches",
            tc.name
        );
        assert_eq!(
            ab.is_send_block(),
            tc.is_send_block,
            "{}: is_send_block",
            tc.name
        );
        assert_eq!(
            ab.is_receive_block(),
            tc.is_receive_block,
            "{}: is_receive_block",
            tc.name
        );
        assert_eq!(
            ab.is_valid_signature(),
            tc.signature_valid,
            "{}: is_valid_signature",
            tc.name
        );
        match (&tc.signature_error, ab.verify_signature()) {
            (Some(want_err), Err(got_err)) => {
                assert_eq!(
                    got_err.to_string(),
                    *want_err,
                    "{}: signature_error mismatch",
                    tc.name
                );
            }
            (None, Ok(valid)) => {
                assert_eq!(
                    valid, tc.signature_valid,
                    "{}: verify_signature ok",
                    tc.name
                );
            }
            (want, got) => panic!(
                "{}: signature result mismatch: want err={want:?}, got={got:?}",
                tc.name
            ),
        }

        let producer = ab.producer();
        assert_eq!(
            producer.to_string(),
            tc.producer_address,
            "{}: producer_address mismatch",
            tc.name
        );
        assert_eq!(
            producer == ab.address,
            tc.producer_matches_address,
            "{}: producer_matches_address",
            tc.name
        );

        // Protobuf byte-for-byte parity (encode + decode + re-encode).
        let proto_bytes = ab.serialize().unwrap();
        assert_eq!(ab.proto_encoded_len(), proto_bytes.len());
        assert_eq!(
            encode_hex(&proto_bytes),
            tc.proto_hex,
            "{}: proto_hex mismatch",
            tc.name
        );
        let from_proto = deserialize_account_block(&proto_bytes).unwrap();
        assert_eq!(
            from_proto, ab,
            "{}: proto roundtrip struct mismatch",
            tc.name
        );
        assert!(ab.equal_bytes(&from_proto));

        // JSON decode parity (Go JSON -> Rust AccountBlock via both iterative unmarshal_json & serde_json).
        let from_json = AccountBlock::unmarshal_json(tc.json.as_bytes()).unwrap();
        assert_eq!(from_json, ab, "{}: unmarshal_json mismatch", tc.name);
        let from_serde: AccountBlock = serde_json::from_str(&tc.json).unwrap();
        assert_eq!(
            from_serde, ab,
            "{}: serde_json deserialize mismatch",
            tc.name
        );

        // JSON re-encode roundtrip parity (both iterative marshal_json & serde_json::to_string).
        let reencoded = String::from_utf8(ab.marshal_json().unwrap()).unwrap();
        let reencoded_serde = serde_json::to_string(&ab).unwrap();
        assert_eq!(
            reencoded, reencoded_serde,
            "{}: marshal_json vs serde_json",
            tc.name
        );
        assert_eq!(
            AccountBlock::unmarshal_json(reencoded.as_bytes()).unwrap(),
            ab,
            "{}: JSON roundtrip mismatch",
            tc.name
        );

        // Assert byte-exact JSON parity across ALL 10/10 account-block vectors, normalizing only
        // the two intentional Go-nil vs Rust-empty representations ("data":null -> "data":"" and
        // Go nil *big.Int "\u003cnil\u003e" -> "0").
        let mut expected_json = tc.json.replace(r#""data":null"#, r#""data":"""#);
        if tc.fields.amount_was_nil {
            expected_json =
                expected_json.replace(r#""amount":"\u003cnil\u003e""#, r#""amount":"0""#);
        }
        assert_eq!(
            reencoded, expected_json,
            "{}: exact JSON string mismatch",
            tc.name
        );
    }

    // 2. AccountBlock JSON edge cases
    assert!(!v.account_block_json_edge_cases.is_empty());
    for tc in &v.account_block_json_edge_cases {
        let res_iter = AccountBlock::unmarshal_json(tc.input_json.as_bytes());
        let res_serde: Result<AccountBlock, _> = serde_json::from_str(&tc.input_json);
        assert_eq!(res_iter.is_ok(), tc.valid, "edge {}: iter valid", tc.name);
        assert_eq!(res_serde.is_ok(), tc.valid, "edge {}: serde valid", tc.name);
        if tc.valid {
            let blk = res_iter.unwrap();
            let blk_serde = res_serde.unwrap();
            assert_eq!(blk, blk_serde);
            if let Some(want_amt) = &tc.decoded_amount_dec {
                assert_eq!(
                    blk.amount.to_string(),
                    *want_amt,
                    "edge {}: decoded amount",
                    tc.name
                );
            }
        } else if let Some(want_err) = &tc.error {
            let got_iter = res_iter.unwrap_err().to_string();
            let got_serde = res_serde.unwrap_err().to_string();
            assert_eq!(got_iter, *want_err, "edge {}: iter error mismatch", tc.name);
            assert!(
                got_serde.contains(want_err),
                "edge {}: serde error {got_serde:?} does not contain {want_err:?}",
                tc.name
            );
        }
    }

    // 3. MomentumContent sorting parity
    let input_blocks: Vec<AccountBlock> = v
        .momentum_content_sort
        .input_headers
        .iter()
        .map(|h| AccountBlock {
            address: Address::parse(&h.address).unwrap(),
            hash: Hash::from_hex(&h.hash).unwrap(),
            height: h.height,
            ..Default::default()
        })
        .collect();
    let sorted = new_momentum_content(&input_blocks);
    assert_eq!(sorted.len(), v.momentum_content_sort.sorted_headers.len());
    for (got, want) in sorted
        .iter()
        .zip(v.momentum_content_sort.sorted_headers.iter())
    {
        assert_eq!(got.address.to_string(), want.address);
        assert_eq!(got.hash_height.hash.to_string(), want.hash);
        assert_eq!(got.hash_height.height, want.height);
    }
    assert_eq!(
        encode_hex(&sorted.bytes()),
        v.momentum_content_sort.content_bytes_hex
    );
    assert_eq!(
        sorted.hash().to_string(),
        v.momentum_content_sort.content_hash_hex
    );

    // 4. Momentum vectors (v1, v1 prices ignored, v2 floor, v2 elevated, v2 bad sig)
    assert!(!v.momentums.is_empty());
    for tc in &v.momentums {
        let m = tc.fields.to_momentum();
        assert_eq!(
            encode_hex(&m.content.bytes()),
            tc.content_bytes_hex,
            "{}: content_bytes_hex",
            tc.name
        );
        assert_eq!(
            m.content.hash().to_string(),
            tc.content_hash_hex,
            "{}: content_hash_hex",
            tc.name
        );
        let computed = m.compute_hash();
        assert_eq!(
            computed.to_string(),
            tc.computed_hash_hex,
            "{}: compute_hash",
            tc.name
        );
        assert_eq!(
            computed == m.hash,
            tc.hash_matches,
            "{}: hash_matches",
            tc.name
        );
        assert_eq!(
            m.is_valid_signature(),
            tc.signature_valid,
            "{}: signature_valid",
            tc.name
        );
        match (&tc.signature_error, m.verify_signature()) {
            (Some(want_err), Err(got_err)) => {
                assert_eq!(got_err.to_string(), *want_err, "{}: sig error", tc.name);
            }
            (None, Ok(valid)) => assert_eq!(valid, tc.signature_valid),
            (want, got) => panic!("{}: sig mismatch want={want:?} got={got:?}", tc.name),
        }

        // Protobuf byte-for-byte parity.
        let proto_bytes = m.serialize().unwrap();
        assert_eq!(m.proto_encoded_len(), proto_bytes.len());
        assert_eq!(
            encode_hex(&proto_bytes),
            tc.proto_hex,
            "{}: momentum proto_hex mismatch",
            tc.name
        );
        let from_proto = deserialize_momentum(&proto_bytes).unwrap();
        assert_eq!(from_proto, m, "{}: momentum proto roundtrip", tc.name);
        assert_eq!(
            from_proto.timestamp,
            Some(unix_secs_to_system_time(m.timestamp_unix as i64)),
            "{}: DeProtoMomentum must populate timestamp cache",
            tc.name
        );

        // JSON byte-for-byte parity (every Momentum case matches character-for-character!).
        let json_out = serde_json::to_string(&m).unwrap();
        assert_eq!(json_out, tc.json, "{}: momentum JSON mismatch", tc.name);
        let from_json: Momentum = serde_json::from_str(&tc.json).unwrap();
        assert_eq!(from_json, m, "{}: momentum JSON roundtrip", tc.name);
        let from_unmarshal = Momentum::unmarshal_json(tc.json.as_bytes()).unwrap();
        assert_eq!(
            from_unmarshal, m,
            "{}: Momentum::unmarshal_json roundtrip",
            tc.name
        );
    }

    // 5. DetailedMomentum vectors
    assert!(!v.detailed_momentums.is_empty());
    for tc in &v.detailed_momentums {
        let dm: DetailedMomentum = serde_json::from_str(&tc.json).unwrap();
        let dm_unmarshal = DetailedMomentum::unmarshal_json(tc.json.as_bytes()).unwrap();
        assert_eq!(
            dm_unmarshal, dm,
            "{}: DetailedMomentum::unmarshal_json mismatch",
            tc.name
        );
        assert_eq!(
            dm.momentum.hash.to_string(),
            tc.momentum_hash,
            "{}: momentum_hash",
            tc.name
        );
        assert_eq!(
            encode_hex(&dm.momentum.serialize().unwrap()),
            tc.momentum_proto_hex,
            "{}: momentum_proto_hex",
            tc.name
        );
        let got_hashes: Vec<String> = dm
            .account_blocks
            .iter()
            .map(|b| b.hash.to_string())
            .collect();
        assert_eq!(got_hashes, tc.block_hashes, "{}: block_hashes", tc.name);

        let reencoded_json = serde_json::to_string(&dm).unwrap();
        let expected_dm_json = tc.json.replace(r#""data":null"#, r#""data":"""#);
        assert_eq!(
            reencoded_json, expected_dm_json,
            "{}: exact DetailedMomentum JSON string mismatch",
            tc.name
        );
        assert_eq!(
            String::from_utf8(dm.marshal_json().unwrap()).unwrap(),
            expected_dm_json,
            "{}: DetailedMomentum::marshal_json mismatch",
            tc.name
        );
        let dm2: DetailedMomentum = serde_json::from_str(&reencoded_json).unwrap();
        assert_eq!(dm2, dm, "{}: DetailedMomentum JSON roundtrip", tc.name);
    }
}

// ---------------------------------------------------------------------------
// testdata/vectors/rlp.json schema & parity tests
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct RlpVectors {
    primitives: RlpPrimitives,
    account_blocks: Vec<RlpAccountBlockVector>,
    account_block_encode_errors: Vec<RlpEncodeErrorVector>,
    momentums: Vec<RlpMomentumVector>,
    detailed_momentums: Vec<RlpDetailedMomentumVector>,
    detailed_momentum_batches: Vec<RlpDetailedBatchVector>,
    malformed_detailed_momentum_rlp: Vec<RlpMalformedDetailedVector>,
    p2p_eth61_messages: Vec<RlpP2pMessageVector>,
}

#[derive(Deserialize)]
struct RlpPrimitives {
    hash_heights: Vec<RlpHashHeightVector>,
    account_headers: Vec<RlpAccountHeaderVector>,
    nonces: Vec<RlpNonceVector>,
}

#[derive(Deserialize)]
struct RlpHashHeightVector {
    name: String,
    hash: String,
    height: u64,
    rlp_hex: String,
}

#[derive(Deserialize)]
struct RlpAccountHeaderVector {
    name: String,
    address: String,
    hash: String,
    height: u64,
    rlp_hex: String,
}

#[derive(Deserialize)]
struct RlpNonceVector {
    name: String,
    nonce_hex: String,
    rlp_hex: String,
}

#[derive(Deserialize)]
struct RlpAccountBlockVector {
    name: String,
    fields: AccountBlockFields,
    descendant_count: usize,
    rlp_hex: String,
    proto_hex: String,
}

#[derive(Deserialize)]
struct RlpEncodeErrorVector {
    name: String,
    amount_dec: String,
    error: String,
}

#[derive(Deserialize)]
struct RlpMomentumVector {
    name: String,
    fields: MomentumFields,
    cached_timestamp_populated: bool,
    cached_producer_populated: bool,
    rlp_hex: String,
    proto_hex: String,
}

#[derive(Deserialize)]
struct RlpDetailedMomentumVector {
    name: String,
    momentum_height: u64,
    momentum_version: u64,
    account_block_count: usize,
    momentum_rlp_hex: String,
    rlp_hex: String,
}

#[derive(Deserialize)]
struct RlpDetailedBatchVector {
    name: String,
    count: usize,
    rlp_hex: String,
}

#[derive(Deserialize)]
struct RlpMalformedDetailedVector {
    name: String,
    rlp_hex: String,
    single_ok: bool,
    batch_ok: bool,
    batch_len: usize,
}

#[derive(Deserialize)]
struct RlpP2pMessageVector {
    name: String,
    msg_type: String,
    rlp_hex: String,
    rlp_len: usize,
}

#[test]
fn oracle_parity_rlp_json() {
    let v: RlpVectors = load_json("rlp.json");

    // 1. Primitives: HashHeight, AccountHeader, Nonce
    assert_eq!(v.primitives.hash_heights.len(), 3);
    for tc in &v.primitives.hash_heights {
        let hh = HashHeight::new(Hash::from_hex(&tc.hash).unwrap(), tc.height);
        let mut encoded = Vec::new();
        hh.rlp_encode(&mut encoded);
        assert_eq!(hh.rlp_encoded_len(), encoded.len());
        assert_eq!(
            encode_hex(&encoded),
            tc.rlp_hex,
            "HashHeight {}: encode mismatch",
            tc.name
        );
        let decoded = rlp_decode_exact(HashHeight::rlp_decode, &encoded).unwrap();
        assert_eq!(decoded, hh, "HashHeight {}: decode mismatch", tc.name);
    }

    assert_eq!(v.primitives.account_headers.len(), 3);
    for tc in &v.primitives.account_headers {
        let ah = AccountHeader::new(
            Address::parse(&tc.address).unwrap(),
            HashHeight::new(Hash::from_hex(&tc.hash).unwrap(), tc.height),
        );
        let mut encoded = Vec::new();
        ah.rlp_encode(&mut encoded);
        assert_eq!(ah.rlp_encoded_len(), encoded.len());
        assert_eq!(
            encode_hex(&encoded),
            tc.rlp_hex,
            "AccountHeader {}: encode mismatch",
            tc.name
        );
        let decoded = rlp_decode_exact(AccountHeader::rlp_decode, &encoded).unwrap();
        assert_eq!(decoded, ah, "AccountHeader {}: decode mismatch", tc.name);
    }

    assert_eq!(v.primitives.nonces.len(), 3);
    for tc in &v.primitives.nonces {
        let n = Nonce::from_hex(&tc.nonce_hex).unwrap();
        let encoded = n.encode_rlp();
        assert_eq!(n.rlp_encoded_len(), encoded.len());
        assert_eq!(
            encode_hex(&encoded),
            tc.rlp_hex,
            "Nonce {}: encode mismatch",
            tc.name
        );
        let decoded = Nonce::decode_rlp(&encoded).unwrap();
        assert_eq!(decoded, n, "Nonce {}: decode mismatch", tc.name);
    }

    // 2. AccountBlock RLP + Protobuf vectors (all 13 cases incl. 0/nil, 1, 127, 128, 255, 256, u64_max, i256_max, u256_max, populated, descendants)
    assert!(!v.account_blocks.is_empty());
    for tc in &v.account_blocks {
        let blk = tc.fields.to_block();
        assert_eq!(blk.descendant_blocks.len(), tc.descendant_count);

        let rlp_bytes = encode_account_block(&blk).unwrap();
        assert_eq!(
            encode_hex(&rlp_bytes),
            tc.rlp_hex,
            "AccountBlock RLP {}: encode mismatch",
            tc.name
        );
        assert_eq!(blk.encode_rlp().unwrap(), rlp_bytes);
        assert_eq!(blk.rlp_encoded_len(), rlp_bytes.len());
        assert_eq!(blk.try_rlp_length().unwrap(), rlp_bytes.len());

        let decoded = decode_account_block(&rlp_bytes).unwrap();
        assert_eq!(
            decoded, blk,
            "AccountBlock RLP {}: decode mismatch",
            tc.name
        );
        assert_eq!(
            encode_account_block(&decoded).unwrap(),
            rlp_bytes,
            "AccountBlock RLP {}: re-encode mismatch",
            tc.name
        );

        let proto_bytes = blk.serialize().unwrap();
        assert_eq!(blk.proto_encoded_len(), proto_bytes.len());
        assert_eq!(
            encode_hex(&proto_bytes),
            tc.proto_hex,
            "AccountBlock Proto {}: mismatch",
            tc.name
        );
        assert_eq!(deserialize_account_block(&proto_bytes).unwrap(), blk);
    }

    // 3. Negative Amount encode rejection
    assert!(!v.account_block_encode_errors.is_empty());
    for tc in &v.account_block_encode_errors {
        let neg = AccountBlock {
            version: 1,
            amount: tc.amount_dec.parse::<WireInt>().unwrap(),
            ..Default::default()
        };
        let err = encode_account_block(&neg).unwrap_err();
        assert_eq!(err, NomError::RlpNegativeAmount, "{}", tc.name);
        assert_eq!(err.to_string(), tc.error, "{}", tc.name);
    }

    // 4. Momentum RLP + Protobuf vectors (all 6 cases: v1 trimmed, v1 cached fields ignored, v2 0/0, 1000/0, 0/1000, populated)
    assert!(!v.momentums.is_empty());
    for tc in &v.momentums {
        let mut m = tc.fields.to_momentum();
        if tc.cached_timestamp_populated || tc.cached_producer_populated {
            m.ensure_cache();
            let _ = m.producer();
            assert!(m.timestamp.is_some());
        }

        let rlp_bytes = encode_momentum(&m);
        assert_eq!(m.rlp_encoded_len(), rlp_bytes.len());
        assert_eq!(
            encode_hex(&rlp_bytes),
            tc.rlp_hex,
            "Momentum RLP {}: encode mismatch",
            tc.name
        );
        let decoded = decode_momentum(&rlp_bytes).unwrap();
        assert_eq!(decoded, m, "Momentum RLP {}: decode mismatch", tc.name);
        assert_eq!(encode_momentum(&decoded), rlp_bytes);

        let proto_bytes = m.serialize().unwrap();
        assert_eq!(m.proto_encoded_len(), proto_bytes.len());
        assert_eq!(
            encode_hex(&proto_bytes),
            tc.proto_hex,
            "Momentum Proto {}: mismatch",
            tc.name
        );
        assert_eq!(deserialize_momentum(&proto_bytes).unwrap(), m);
    }

    // 5. DetailedMomentum RLP vectors
    assert!(!v.detailed_momentums.is_empty());
    for tc in &v.detailed_momentums {
        let raw = decode_hex(&tc.rlp_hex);
        let dm = decode_detailed_momentum(&raw).unwrap();
        assert_eq!(dm.rlp_encoded_len(), raw.len());
        assert_eq!(dm.momentum.height, tc.momentum_height, "{}", tc.name);
        assert_eq!(dm.momentum.version, tc.momentum_version, "{}", tc.name);
        assert_eq!(
            dm.account_blocks.len(),
            tc.account_block_count,
            "{}",
            tc.name
        );
        assert_eq!(
            encode_hex(&encode_momentum(&dm.momentum)),
            tc.momentum_rlp_hex,
            "{}: momentum_rlp_hex",
            tc.name
        );
        assert_eq!(
            encode_hex(&encode_detailed_momentum(&dm).unwrap()),
            tc.rlp_hex,
            "{}: re-encode mismatch",
            tc.name
        );
        assert_eq!(dm.encode_rlp().unwrap(), raw);
    }

    // 6. DetailedMomentum batch RLP vectors
    assert!(!v.detailed_momentum_batches.is_empty());
    for tc in &v.detailed_momentum_batches {
        let raw = decode_hex(&tc.rlp_hex);
        let batch = decode_detailed_momentums(&raw).unwrap();
        assert_eq!(batch.len(), tc.count, "{}", tc.name);
        assert_eq!(
            encode_hex(&encode_detailed_momentums(&batch).unwrap()),
            tc.rlp_hex,
            "{}: batch re-encode mismatch",
            tc.name
        );
    }

    // 7. Malformed DetailedMomentum RLP vectors
    assert_eq!(v.malformed_detailed_momentum_rlp.len(), 6);
    for tc in &v.malformed_detailed_momentum_rlp {
        let raw = decode_hex(&tc.rlp_hex);
        let single_res = decode_detailed_momentum(&raw);
        assert_eq!(
            single_res.is_ok(),
            tc.single_ok,
            "malformed {}: single_ok",
            tc.name
        );
        let batch_res = decode_detailed_momentums(&raw);
        assert_eq!(
            batch_res.is_ok(),
            tc.batch_ok,
            "malformed {}: batch_ok",
            tc.name
        );
        if let Ok(list) = batch_res {
            assert_eq!(list.len(), tc.batch_len, "malformed {}: batch_len", tc.name);
        }
    }

    // 8. NOM-typed P2P eth/61 message payloads in rlp.json (TxMsg, BlocksMsg, NewBlockMsg)
    let mut checked_nom_p2p = 0usize;
    for msg in &v.p2p_eth61_messages {
        let raw = decode_hex(&msg.rlp_hex);
        assert_eq!(raw.len(), msg.rlp_len, "p2p {}", msg.name);
        match msg.msg_type.as_str() {
            "TxMsg" => {
                let blocks = decode_account_blocks(&raw).unwrap();
                assert_eq!(blocks.len(), 2);
                assert_eq!(encode_account_blocks(&blocks).unwrap(), raw);
                checked_nom_p2p += 1;
            }
            "BlocksMsg" => {
                let batch = decode_detailed_momentums(&raw).unwrap();
                assert_eq!(batch.len(), 2);
                assert_eq!(encode_detailed_momentums(&batch).unwrap(), raw);
                checked_nom_p2p += 1;
            }
            "NewBlockMsg" => {
                let dm = decode_detailed_momentum(&raw).unwrap();
                assert_eq!(dm.account_blocks.len(), 2);
                assert_eq!(encode_detailed_momentum(&dm).unwrap(), raw);
                checked_nom_p2p += 1;
            }
            _ => {}
        }
    }
    assert_eq!(checked_nom_p2p, 3);
}
