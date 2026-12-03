//! Differential parity integration tests against the deterministic Go-oracle golden vectors
//! in `testdata/vectors/crypto_types.json` (generated from `go-zenon/dev` commit
//! `175f30560fa7347880f0c98cabb1ad27ba849f06`).

use std::collections::HashMap;
use std::path::PathBuf;

use serde::Deserialize;

use zenon_common::bytes::{
    bytes_to_wire_int, i512_to_minimal_bytes, opt_wire_int_to_bytes, wire_int_to_bytes,
};
use zenon_common::crypto;
use zenon_common::db::{
    apply_patch, debug_db, debug_patch, new_mem_db, patch_hash, prefix_patch_values, remove_keys,
    rollback_patch, Patch,
};
use zenon_common::encoding::hex::{decode_hex, encode_hex};
use zenon_common::math::{WireInt, I512};
use zenon_common::types::{
    de_proto_address, de_proto_hash, default_implemented_sporks_map, deserialize_account_header,
    deserialize_hash_height, is_embedded_address, pub_key_to_address, sort_pd_by_weight,
    sort_pdd_by_weight, to_pillar_delegation, AccountHeader, Address, AddressProto, Hash,
    HashHeight, HashProto, PillarDelegation, PillarDelegationDetail, ZenonTokenStandard,
    ACCELERATOR_CONTRACT, ACCELERATOR_SPORK, BRIDGE_AND_LIQUIDITY_SPORK, BRIDGE_CONTRACT,
    COMMUNITY_SPORK_ADDRESS, DYNAMIC_PLASMA_SPORK, EMBEDDED_CONTRACTS, EMBEDDED_REFUND_SPORK,
    EMBEDDED_W_UPDATE, EPOCH_REWARD_TERMS_SPORK, HTLC_CONTRACT, HTLC_SPORK, LIBP2P_SPORK,
    LIQUIDITY_CONTRACT, PILLAR_CONTRACT, PLASMA_CONTRACT, PTLC_CONTRACT, PTLC_SPORK,
    QSR_TOKEN_STANDARD, SENTINEL_CONTRACT, SPORK_CONTRACT, STAKE_CONTRACT, SWAP_CONTRACT,
    TOKEN_CONTRACT, ZERO_ADDRESS, ZERO_HASH, ZERO_TOKEN_STANDARD, ZNN_TOKEN_STANDARD,
};

#[derive(Deserialize)]
struct CryptoTypesVectors {
    hashes: Vec<HashVector>,
    zero_hash: ZeroHashVector,
    hash_parse_cases: Vec<HashParseCase>,
    hash_deproto_invalid_cases: Vec<DeProtoInvalidCase>,
    zero_address: AddressVector,
    embedded_addresses: Vec<EmbeddedAddressVector>,
    community_spork_address: AddressVector,
    pubkey_to_address: Vec<PubKeyAddressVector>,
    address_parse_cases: Vec<AddressParseCase>,
    address_deproto_invalid_cases: Vec<DeProtoInvalidCase>,
    token_constants: Vec<TokenConstantVector>,
    token_derived: Vec<TokenDerivedVector>,
    token_parse_cases: Vec<TokenParseCase>,
    hash_heights: Vec<HashHeightVector>,
    account_headers: Vec<AccountHeaderVector>,
    implemented_sporks: Vec<ImplementedSporkVector>,
    spork_entries: Vec<SporkEntryVector>,
    pillar_delegations: Vec<PillarDelegationVector>,
    pillar_sort_case: PillarSortVector,
    pillar_merge_reduce_case: PillarMergeReduceVector,
    election_data_cases: Vec<ElectionDataVector>,
    consensus_point_cases: Vec<ConsensusPointVector>,
    common_bigint_bytes: Vec<CommonBigIntBytesVector>,
    // M4 crypto parity vector sections (157 deterministic Go-generated vectors)
    secp256k1_recover_cases: Vec<Secp256k1RecoverCase>,
    secp256k1_decompress_cases: Vec<Secp256k1DecompressCase>,
    bip340_schnorr_cases: Vec<Bip340SchnorrCase>,
    ed25519_verify_cases: Vec<Ed25519VerifyCase>,
    ed25519_point_lock_cases: Vec<Ed25519PointLockCase>,
    secp256k1_point_scalar_cases: Vec<Secp256k1PointScalarCase>,
    base64_std_cases: Vec<Base64StdCase>,
    bech32_pad_cases: Vec<Bech32PadCase>,
}

#[derive(Deserialize)]
struct Secp256k1RecoverCase {
    name: String,
    msg_hex: String,
    sig_hex: String,
    valid: bool,
    recovered_pubkey_65_hex: Option<String>,
    #[allow(dead_code)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct Secp256k1DecompressCase {
    name: String,
    compressed_hex: String,
    valid: bool,
    uncompressed_padded_hex: Option<String>,
    uncompressed_unpadded_hex: Option<String>,
    x_len: Option<usize>,
    y_len: Option<usize>,
}

#[derive(Deserialize)]
struct Bip340SchnorrCase {
    name: String,
    msg_hex: String,
    pubkey_hex: String,
    sig_hex: String,
    pubkey_valid: bool,
    #[allow(dead_code)]
    sig_parse_valid: bool,
    verify_valid: bool,
}

#[derive(Deserialize)]
struct Ed25519VerifyCase {
    name: String,
    pubkey_hex: String,
    msg_hex: String,
    sig_hex: String,
    valid: bool,
}

#[derive(Deserialize)]
struct Ed25519PointLockCase {
    name: String,
    point_lock_hex: String,
    set_bytes_valid: bool,
    is_small_order: bool,
    valid: bool,
}

#[derive(Deserialize)]
struct Secp256k1PointScalarCase {
    name: String,
    point_lock_hex: String,
    scalar_hex: String,
    valid: bool,
}

#[derive(Deserialize)]
struct Base64StdCase {
    name: String,
    input: String,
    valid: bool,
    #[serde(default)]
    decoded_hex: String,
    #[serde(default)]
    reencoded: String,
    #[allow(dead_code)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct Bech32PadCase {
    name: String,
    kind: String,
    #[allow(dead_code)]
    symbol_count: usize,
    input: String,
    valid: bool,
    raw_bytes_hex: Option<String>,
    normalized: Option<String>,
    #[allow(dead_code)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct HashVector {
    name: String,
    inputs_hex: Vec<String>,
    sha3_256_hex: String,
    keccak256_hex: String,
    sha256_hex: String,
    types_hash_hex: String,
    types_hash_json: String,
    proto_hex: String,
}

#[derive(Deserialize)]
struct ZeroHashVector {
    hex: String,
    is_zero: bool,
    json: String,
    proto_hex: String,
}

#[derive(Deserialize)]
struct HashParseCase {
    name: String,
    input: String,
    valid: bool,
    output_hex: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct DeProtoInvalidCase {
    name: String,
    proto_hex: String,
    error: String,
}

#[derive(Deserialize)]
struct AddressVector {
    name: String,
    raw_bytes_hex: String,
    bech32: String,
    is_zero: bool,
    is_embedded: bool,
    json: String,
    proto_hex: String,
}

#[derive(Deserialize)]
struct EmbeddedAddressVector {
    name: String,
    raw_bytes_hex: String,
    bech32: String,
    is_embedded: bool,
    in_embedded_w_update: bool,
    json: String,
    proto_hex: String,
}

#[derive(Deserialize)]
struct PubKeyAddressVector {
    name: String,
    pubkey_hex: String,
    sha3_256_hex: String,
    raw_bytes_hex: String,
    bech32: String,
    is_embedded: bool,
    json: String,
    proto_hex: String,
}

#[derive(Deserialize)]
struct AddressParseCase {
    name: String,
    input: String,
    valid: bool,
    raw_bytes_hex: Option<String>,
    normalized: Option<String>,
    is_embedded: Option<bool>,
    #[allow(dead_code)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct TokenConstantVector {
    name: String,
    raw_bytes_hex: String,
    bech32: String,
    json: String,
}

#[derive(Deserialize)]
struct TokenDerivedVector {
    name: String,
    inputs_hex: Vec<String>,
    sha3_256_hex: String,
    raw_bytes_hex: String,
    bech32: String,
    json: String,
}

#[derive(Deserialize)]
struct TokenParseCase {
    name: String,
    input: String,
    valid: bool,
    raw_bytes_hex: Option<String>,
    normalized: Option<String>,
    #[allow(dead_code)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct HashHeightVector {
    name: String,
    hash_hex: String,
    height: u64,
    is_zero: bool,
    raw_bytes_hex: String,
    proto_hex: String,
    json: String,
}

#[derive(Deserialize)]
struct AccountHeaderVector {
    name: String,
    address: String,
    hash_hex: String,
    height: u64,
    raw_bytes_hex: String,
    proto_hex: String,
    json: String,
}

#[derive(Deserialize)]
struct ImplementedSporkVector {
    name: String,
    spork_id_hex: String,
}

#[derive(Deserialize)]
struct SporkEntryVector {
    name: String,
    id_hex: String,
    storage_key_hex: String,
}

#[derive(Deserialize)]
struct PillarDelegationVector {
    name: String,
    pillar_name: String,
    producing: String,
    weight_dec: String,
    weight_bytes_hex: String,
    string_repr: String,
    json: String,
}

#[derive(Deserialize)]
struct PillarSortItem {
    name: String,
    producing: String,
    weight_dec: String,
}

#[derive(Deserialize)]
struct PillarSortVector {
    input: Vec<PillarSortItem>,
    sorted: Vec<PillarSortItem>,
}

#[derive(Deserialize)]
struct BackerAmount {
    address: String,
    amount_dec: String,
}

#[derive(Deserialize)]
struct PillarMergeReduceVector {
    divisor: i64,
    merged_weight_dec: String,
    merged_backers: Vec<BackerAmount>,
    reduced_weight_dec: String,
    reduced_backers: Vec<BackerAmount>,
}

#[derive(Deserialize)]
struct ElectionDataVector {
    name: String,
    producers: Vec<String>,
    delegations: Vec<PillarSortItem>,
}

#[derive(Deserialize)]
struct ProducerDetailItem {
    #[allow(dead_code)]
    name: String,
    weight_dec: String,
}

#[derive(Deserialize)]
struct ConsensusPointVector {
    name: String,
    prev_hash_hex: String,
    end_hash_hex: String,
    total_weight_dec: String,
    content: Vec<ProducerDetailItem>,
}

#[derive(Deserialize)]
struct CommonBigIntBytesVector {
    name: String,
    is_nil: bool,
    value_dec: String,
    encoded_hex: String,
    decoded_dec: String,
}

fn load_vectors() -> CryptoTypesVectors {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/vectors/crypto_types.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&raw).expect("failed to parse crypto_types.json")
}

fn parse_i512(s: &str) -> I512 {
    I512::from_dec_str(s).unwrap_or_else(|e| panic!("invalid I512 {s}: {e}"))
}

fn parse_wire_int(s: &str) -> WireInt {
    WireInt::from_dec_str(s).unwrap_or_else(|e| panic!("invalid WireInt {s}: {e}"))
}

#[test]
fn oracle_parity_hashes() {
    let v = load_vectors();
    assert!(!v.hashes.is_empty());

    for tc in &v.hashes {
        let parts_owned: Vec<Vec<u8>> = tc
            .inputs_hex
            .iter()
            .map(|h| decode_hex(h).unwrap())
            .collect();
        let parts: Vec<&[u8]> = parts_owned.iter().map(|p| p.as_slice()).collect();
        let joined: Vec<u8> = parts_owned.iter().flatten().copied().collect();

        assert_eq!(
            encode_hex(&crypto::hash(&parts)),
            tc.sha3_256_hex,
            "sha3_256 mismatch for {}",
            tc.name
        );
        assert_eq!(
            encode_hex(&crypto::keccak256(&parts)),
            tc.keccak256_hex,
            "keccak256 mismatch for {}",
            tc.name
        );
        assert_eq!(
            encode_hex(&crypto::hash_sha256(&parts)),
            tc.sha256_hex,
            "sha256 mismatch for {}",
            tc.name
        );

        let th = Hash::new(&joined);
        assert_eq!(th.to_string(), tc.types_hash_hex, "{}", tc.name);
        assert_eq!(
            serde_json::to_string(&th).unwrap(),
            tc.types_hash_json,
            "{}",
            tc.name
        );
        let proto_bytes = th.to_proto().encode_to_vec();
        assert_eq!(encode_hex(&proto_bytes), tc.proto_hex, "{}", tc.name);

        let decoded_pb = HashProto::decode(proto_bytes.as_slice()).unwrap();
        assert_eq!(de_proto_hash(Some(&decoded_pb)).unwrap(), th);
    }

    // ZeroHash
    assert_eq!(ZERO_HASH.to_string(), v.zero_hash.hex);
    assert_eq!(ZERO_HASH.is_zero(), v.zero_hash.is_zero);
    assert_eq!(serde_json::to_string(&ZERO_HASH).unwrap(), v.zero_hash.json);
    assert_eq!(
        encode_hex(&ZERO_HASH.to_proto().encode_to_vec()),
        v.zero_hash.proto_hex
    );

    // Hash parse cases
    for tc in &v.hash_parse_cases {
        let res = Hash::from_hex(&tc.input);
        assert_eq!(res.is_ok(), tc.valid, "hash parse case {}", tc.name);
        if tc.valid {
            assert_eq!(
                res.unwrap().to_string(),
                tc.output_hex.as_deref().unwrap(),
                "{}",
                tc.name
            );
        } else if let Some(ref want_err) = tc.error {
            let got_err = res.unwrap_err().to_string();
            if want_err.starts_with("error hex hash size") {
                assert_eq!(got_err, *want_err, "{}", tc.name);
            }
        }
    }

    // Hash DeProto invalid cases
    for tc in &v.hash_deproto_invalid_cases {
        let raw = decode_hex(&tc.proto_hex).unwrap();
        let pb = HashProto::decode(raw.as_slice()).unwrap();
        let err = de_proto_hash(Some(&pb)).unwrap_err();
        assert_eq!(err.to_string(), tc.error, "{}", tc.name);
    }
}

#[test]
fn oracle_parity_addresses() {
    let v = load_vectors();

    let check_addr_vec = |addr: Address, expected: &AddressVector| {
        assert_eq!(
            encode_hex(addr.bytes()),
            expected.raw_bytes_hex,
            "{}",
            expected.name
        );
        assert_eq!(addr.to_string(), expected.bech32, "{}", expected.name);
        assert_eq!(addr.is_zero(), expected.is_zero, "{}", expected.name);
        assert_eq!(
            is_embedded_address(addr),
            expected.is_embedded,
            "{}",
            expected.name
        );
        assert_eq!(
            serde_json::to_string(&addr).unwrap(),
            expected.json,
            "{}",
            expected.name
        );
        let proto_bytes = addr.to_proto().encode_to_vec();
        assert_eq!(
            encode_hex(&proto_bytes),
            expected.proto_hex,
            "{}",
            expected.name
        );
        let pb = AddressProto::decode(proto_bytes.as_slice()).unwrap();
        assert_eq!(de_proto_address(Some(&pb)).unwrap(), addr);
    };

    check_addr_vec(ZERO_ADDRESS, &v.zero_address);
    check_addr_vec(COMMUNITY_SPORK_ADDRESS, &v.community_spork_address);

    // Embedded addresses (all 12 + order + EmbeddedWUpdate membership)
    assert_eq!(v.embedded_addresses.len(), EMBEDDED_CONTRACTS.len());
    for (idx, tc) in v.embedded_addresses.iter().enumerate() {
        let constant = match tc.name.as_str() {
            "PlasmaContract" => PLASMA_CONTRACT,
            "PillarContract" => PILLAR_CONTRACT,
            "TokenContract" => TOKEN_CONTRACT,
            "SentinelContract" => SENTINEL_CONTRACT,
            "SwapContract" => SWAP_CONTRACT,
            "StakeContract" => STAKE_CONTRACT,
            "SporkContract" => SPORK_CONTRACT,
            "LiquidityContract" => LIQUIDITY_CONTRACT,
            "AcceleratorContract" => ACCELERATOR_CONTRACT,
            "HtlcContract" => HTLC_CONTRACT,
            "PtlcContract" => PTLC_CONTRACT,
            "BridgeContract" => BRIDGE_CONTRACT,
            other => panic!("unexpected embedded contract {other}"),
        };
        assert_eq!(EMBEDDED_CONTRACTS[idx], constant, "order mismatch at {idx}");
        assert_eq!(
            encode_hex(constant.bytes()),
            tc.raw_bytes_hex,
            "{}",
            tc.name
        );
        assert_eq!(constant.to_string(), tc.bech32, "{}", tc.name);
        assert_eq!(is_embedded_address(constant), tc.is_embedded, "{}", tc.name);
        assert_eq!(
            EMBEDDED_W_UPDATE.contains(&constant),
            tc.in_embedded_w_update,
            "{}",
            tc.name
        );
        assert_eq!(
            serde_json::to_string(&constant).unwrap(),
            tc.json,
            "{}",
            tc.name
        );
        assert_eq!(
            encode_hex(&constant.to_proto().encode_to_vec()),
            tc.proto_hex,
            "{}",
            tc.name
        );
    }

    // PubKeyToAddress
    for tc in &v.pubkey_to_address {
        let pubkey = decode_hex(&tc.pubkey_hex).unwrap();
        assert_eq!(
            encode_hex(&crypto::hash_bytes(&pubkey)),
            tc.sha3_256_hex,
            "{}",
            tc.name
        );
        let addr = pub_key_to_address(&pubkey);
        assert_eq!(encode_hex(addr.bytes()), tc.raw_bytes_hex, "{}", tc.name);
        assert_eq!(addr.to_string(), tc.bech32, "{}", tc.name);
        assert_eq!(is_embedded_address(addr), tc.is_embedded, "{}", tc.name);
        assert_eq!(
            serde_json::to_string(&addr).unwrap(),
            tc.json,
            "{}",
            tc.name
        );
        assert_eq!(
            encode_hex(&addr.to_proto().encode_to_vec()),
            tc.proto_hex,
            "{}",
            tc.name
        );
    }

    // Address parse cases
    for tc in &v.address_parse_cases {
        let res = Address::parse(&tc.input);
        assert_eq!(res.is_ok(), tc.valid, "address parse case {}", tc.name);
        if tc.valid {
            let a = res.unwrap();
            assert_eq!(
                encode_hex(a.bytes()),
                tc.raw_bytes_hex.as_deref().unwrap(),
                "{}",
                tc.name
            );
            assert_eq!(
                a.to_string(),
                tc.normalized.as_deref().unwrap(),
                "{}",
                tc.name
            );
            assert_eq!(
                is_embedded_address(a),
                tc.is_embedded.unwrap_or(false),
                "{}",
                tc.name
            );
        }
    }

    // Address DeProto invalid cases
    for tc in &v.address_deproto_invalid_cases {
        let raw = decode_hex(&tc.proto_hex).unwrap();
        let pb = AddressProto::decode(raw.as_slice()).unwrap();
        let err = de_proto_address(Some(&pb)).unwrap_err();
        assert_eq!(err.to_string(), tc.error, "{}", tc.name);
    }
}

#[test]
fn oracle_parity_tokens() {
    let v = load_vectors();

    for tc in &v.token_constants {
        let zts = match tc.name.as_str() {
            "ZNN" => ZNN_TOKEN_STANDARD,
            "QSR" => QSR_TOKEN_STANDARD,
            "EMPTY" => ZERO_TOKEN_STANDARD,
            other => panic!("unexpected token constant {other}"),
        };
        assert_eq!(encode_hex(zts.bytes()), tc.raw_bytes_hex, "{}", tc.name);
        assert_eq!(zts.to_string(), tc.bech32, "{}", tc.name);
        assert_eq!(serde_json::to_string(&zts).unwrap(), tc.json, "{}", tc.name);
    }

    for tc in &v.token_derived {
        let parts_owned: Vec<Vec<u8>> = tc
            .inputs_hex
            .iter()
            .map(|h| decode_hex(h).unwrap())
            .collect();
        let parts: Vec<&[u8]> = parts_owned.iter().map(|p| p.as_slice()).collect();
        assert_eq!(
            encode_hex(&crypto::hash(&parts)),
            tc.sha3_256_hex,
            "{}",
            tc.name
        );
        let zts = ZenonTokenStandard::new(&parts);
        assert_eq!(encode_hex(zts.bytes()), tc.raw_bytes_hex, "{}", tc.name);
        assert_eq!(zts.to_string(), tc.bech32, "{}", tc.name);
        assert_eq!(serde_json::to_string(&zts).unwrap(), tc.json, "{}", tc.name);
    }

    for tc in &v.token_parse_cases {
        let res = ZenonTokenStandard::parse(&tc.input);
        assert_eq!(res.is_ok(), tc.valid, "token parse case {}", tc.name);
        if tc.valid {
            let z = res.unwrap();
            assert_eq!(
                encode_hex(z.bytes()),
                tc.raw_bytes_hex.as_deref().unwrap(),
                "{}",
                tc.name
            );
            assert_eq!(
                z.to_string(),
                tc.normalized.as_deref().unwrap(),
                "{}",
                tc.name
            );
        }
    }
}

#[test]
fn oracle_parity_hash_heights_and_account_headers() {
    let v = load_vectors();

    for tc in &v.hash_heights {
        let hh = HashHeight::new(Hash::from_hex(&tc.hash_hex).unwrap(), tc.height);
        assert_eq!(hh.is_zero(), tc.is_zero, "{}", tc.name);
        assert_eq!(encode_hex(&hh.bytes()), tc.raw_bytes_hex, "{}", tc.name);
        let ser = hh.serialize();
        assert_eq!(encode_hex(&ser), tc.proto_hex, "{}", tc.name);
        assert_eq!(deserialize_hash_height(&ser).unwrap(), hh, "{}", tc.name);
        assert_eq!(serde_json::to_string(&hh).unwrap(), tc.json, "{}", tc.name);
        let from_json: HashHeight = serde_json::from_str(&tc.json).unwrap();
        assert_eq!(from_json, hh, "{}", tc.name);
    }

    for tc in &v.account_headers {
        let ah = AccountHeader::new(
            Address::parse(&tc.address).unwrap(),
            HashHeight::new(Hash::from_hex(&tc.hash_hex).unwrap(), tc.height),
        );
        assert_eq!(encode_hex(&ah.bytes()), tc.raw_bytes_hex, "{}", tc.name);
        let ser = ah.serialize();
        assert_eq!(encode_hex(&ser), tc.proto_hex, "{}", tc.name);
        assert_eq!(deserialize_account_header(&ser).unwrap(), ah, "{}", tc.name);
        assert_eq!(serde_json::to_string(&ah).unwrap(), tc.json, "{}", tc.name);
        let from_json: AccountHeader = serde_json::from_str(&tc.json).unwrap();
        assert_eq!(from_json, ah, "{}", tc.name);
    }
}

#[test]
fn oracle_parity_sporks_and_pillar_delegations() {
    let v = load_vectors();
    let spork_map = default_implemented_sporks_map();
    assert_eq!(spork_map.len(), v.implemented_sporks.len());

    for tc in &v.implemented_sporks {
        let sp = match tc.name.as_str() {
            "AcceleratorSpork" => ACCELERATOR_SPORK,
            "HtlcSpork" => HTLC_SPORK,
            "PtlcSpork" => PTLC_SPORK,
            "BridgeAndLiquiditySpork" => BRIDGE_AND_LIQUIDITY_SPORK,
            "Libp2pSpork" => LIBP2P_SPORK,
            "DynamicPlasmaSpork" => DYNAMIC_PLASMA_SPORK,
            "EmbeddedRefundSpork" => EMBEDDED_REFUND_SPORK,
            "EpochRewardTermsSpork" => EPOCH_REWARD_TERMS_SPORK,
            other => panic!("unexpected spork {other}"),
        };
        assert_eq!(sp.spork_id.to_string(), tc.spork_id_hex, "{}", tc.name);
        assert!(spork_map.contains(&sp.spork_id), "{}", tc.name);
    }

    // Verify spork entry IDs & storage key prefix (`0x01 || id[32]`)
    for tc in &v.spork_entries {
        let id = Hash::from_hex(&tc.id_hex).unwrap();
        let mut expected_key = vec![0x01u8];
        expected_key.extend_from_slice(id.bytes());
        assert_eq!(encode_hex(&expected_key), tc.storage_key_hex, "{}", tc.name);
    }

    // PillarDelegation
    for tc in &v.pillar_delegations {
        let producing = Address::parse(&tc.producing).unwrap();
        let weight = parse_i512(&tc.weight_dec);
        let pd = PillarDelegation::new(&tc.pillar_name, producing, weight);
        assert_eq!(
            encode_hex(&i512_to_minimal_bytes(&weight)),
            tc.weight_bytes_hex,
            "{}",
            tc.name
        );
        assert_eq!(pd.to_string(), tc.string_repr, "{}", tc.name);
        let json = serde_json::to_string(&pd).unwrap();
        assert_eq!(json, tc.json, "{}", tc.name);
        let roundtrip: PillarDelegation = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip, pd, "{}", tc.name);
    }

    // SortPDByWeight & SortPDDByWeight
    let mut pds: Vec<PillarDelegation> = v
        .pillar_sort_case
        .input
        .iter()
        .map(|it| {
            PillarDelegation::new(
                &it.name,
                Address::parse(&it.producing).unwrap(),
                parse_i512(&it.weight_dec),
            )
        })
        .collect();
    let mut pdds: Vec<PillarDelegationDetail> = pds
        .iter()
        .map(|pd| PillarDelegationDetail {
            delegation: pd.clone(),
            backers: HashMap::new(),
        })
        .collect();

    sort_pd_by_weight(&mut pds);
    sort_pdd_by_weight(&mut pdds);

    let expected_sorted: Vec<PillarDelegation> = v
        .pillar_sort_case
        .sorted
        .iter()
        .map(|it| {
            PillarDelegation::new(
                &it.name,
                Address::parse(&it.producing).unwrap(),
                parse_i512(&it.weight_dec),
            )
        })
        .collect();
    assert_eq!(pds, expected_sorted);
    assert_eq!(to_pillar_delegation(&pdds), expected_sorted);

    // PillarDelegationDetail Merge + Reduce (exact inputs from tools/go-oracle/gen_crypto_types.go:771-797)
    let user1 = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
    let user2 = Address::parse("z1qr4pexnnfaexqqz8nscjjcsajy5hdqfkgadvwx").unwrap();
    let user3 = Address::parse("z1qrs2lpccnsneglhnnfwvlsj0qncnxjnwlfmjac").unwrap();
    let pillar1 = Address::parse("z1qqq43dyrswfehx9w9td43exflqzcxrt7g6alah").unwrap();

    let mut pdd1 = PillarDelegationDetail::new(
        "TEST-pillar-1",
        pillar1,
        I512::from_u64(1000),
        HashMap::from([(user1, I512::from_u64(700)), (user2, I512::from_u64(300))]),
    );
    let pdd2 = PillarDelegationDetail::new(
        "TEST-pillar-1",
        pillar1,
        I512::from_u64(505),
        HashMap::from([(user2, I512::from_u64(205)), (user3, I512::from_u64(300))]),
    );
    pdd1.merge(&pdd2);

    assert_eq!(
        pdd1.delegation.weight.to_string(),
        v.pillar_merge_reduce_case.merged_weight_dec
    );
    let mut got_merged: Vec<(String, String)> = pdd1
        .backers
        .iter()
        .map(|(a, amt)| (a.to_string(), amt.to_string()))
        .collect();
    got_merged.sort_by(|a, b| a.0.cmp(&b.0));
    let want_merged: Vec<(String, String)> = v
        .pillar_merge_reduce_case
        .merged_backers
        .iter()
        .map(|b| (b.address.clone(), b.amount_dec.clone()))
        .collect();
    assert_eq!(got_merged, want_merged);

    pdd1.reduce(v.pillar_merge_reduce_case.divisor);
    assert_eq!(
        pdd1.delegation.weight.to_string(),
        v.pillar_merge_reduce_case.reduced_weight_dec
    );
    let mut got_reduced: Vec<(String, String)> = pdd1
        .backers
        .iter()
        .map(|(a, amt)| (a.to_string(), amt.to_string()))
        .collect();
    got_reduced.sort_by(|a, b| a.0.cmp(&b.0));
    let want_reduced: Vec<(String, String)> = v
        .pillar_merge_reduce_case
        .reduced_backers
        .iter()
        .map(|b| (b.address.clone(), b.amount_dec.clone()))
        .collect();
    assert_eq!(got_reduced, want_reduced);

    // Cross-check embedded addresses/hashes/weights in consensus vector cases
    for tc in &v.election_data_cases {
        for p in &tc.producers {
            assert_eq!(Address::parse(p).unwrap().to_string(), *p, "{}", tc.name);
        }
        for d in &tc.delegations {
            let _ = Address::parse(&d.producing).unwrap();
            let _ = parse_i512(&d.weight_dec);
        }
    }
    for tc in &v.consensus_point_cases {
        assert_eq!(
            Hash::from_hex(&tc.prev_hash_hex).unwrap().to_string(),
            tc.prev_hash_hex,
            "{}",
            tc.name
        );
        assert_eq!(
            Hash::from_hex(&tc.end_hash_hex).unwrap().to_string(),
            tc.end_hash_hex,
            "{}",
            tc.name
        );
        let _ = parse_i512(&tc.total_weight_dec);
        for item in &tc.content {
            let _ = parse_i512(&item.weight_dec);
        }
    }
}

#[test]
fn oracle_parity_common_bigint_bytes() {
    let v = load_vectors();
    assert!(!v.common_bigint_bytes.is_empty());

    for tc in &v.common_bigint_bytes {
        let encoded = if tc.is_nil {
            opt_wire_int_to_bytes(None)
        } else {
            let n = parse_wire_int(&tc.value_dec);
            wire_int_to_bytes(&n)
        };
        assert_eq!(encode_hex(&encoded), tc.encoded_hex, "{}", tc.name);

        let decoded = bytes_to_wire_int(&encoded);
        assert_eq!(decoded.to_string(), tc.decoded_dec, "{}", tc.name);
    }
}

// ============================================================================
// M4 Crypto & Bech32 golden vector parity (all 157 vectors, 0 exceptions)
// ============================================================================

#[test]
fn oracle_parity_secp256k1_recover() {
    let v = load_vectors();
    assert_eq!(v.secp256k1_recover_cases.len(), 23);

    for tc in &v.secp256k1_recover_cases {
        let msg = decode_hex(&tc.msg_hex).unwrap();
        let sig = decode_hex(&tc.sig_hex).unwrap();
        let res = crypto::secp256k1_recover_pubkey(&msg, &sig);
        assert_eq!(
            res.is_ok(),
            tc.valid,
            "secp256k1_recover case {} (got {:?})",
            tc.name,
            res
        );
        if tc.valid {
            assert_eq!(
                encode_hex(&res.unwrap()),
                tc.recovered_pubkey_65_hex.as_deref().unwrap(),
                "secp256k1_recover pubkey mismatch for {}",
                tc.name
            );
        }
    }
}

#[test]
fn oracle_parity_secp256k1_decompress() {
    let v = load_vectors();
    assert_eq!(v.secp256k1_decompress_cases.len(), 15);

    for tc in &v.secp256k1_decompress_cases {
        let compressed = decode_hex(&tc.compressed_hex).unwrap();
        let padded = crypto::secp256k1_decompress_pubkey(&compressed);
        let unpadded = crypto::secp256k1_decompress_pubkey_minimal_coords(&compressed);
        assert_eq!(
            padded.is_ok(),
            tc.valid,
            "secp256k1_decompress padded case {} (got {:?})",
            tc.name,
            padded
        );
        assert_eq!(
            unpadded.is_ok(),
            tc.valid,
            "secp256k1_decompress unpadded case {} (got {:?})",
            tc.name,
            unpadded
        );
        if tc.valid {
            let p = padded.unwrap();
            let u = unpadded.unwrap();
            assert_eq!(
                encode_hex(&p),
                tc.uncompressed_padded_hex.as_deref().unwrap(),
                "padded mismatch for {}",
                tc.name
            );
            assert_eq!(
                encode_hex(&u),
                tc.uncompressed_unpadded_hex.as_deref().unwrap(),
                "unpadded mismatch for {}",
                tc.name
            );
            if let (Some(xl), Some(yl)) = (tc.x_len, tc.y_len) {
                assert_eq!(u.len(), 1 + xl + yl, "unpadded length for {}", tc.name);
            }
        }
    }
}

#[test]
fn oracle_parity_bip340_schnorr() {
    let v = load_vectors();
    assert_eq!(v.bip340_schnorr_cases.len(), 19);

    for tc in &v.bip340_schnorr_cases {
        let msg = decode_hex(&tc.msg_hex).unwrap();
        let pk = decode_hex(&tc.pubkey_hex).unwrap();
        let sig = decode_hex(&tc.sig_hex).unwrap();

        assert_eq!(
            crypto::bip340_parse_pubkey(&pk).is_ok(),
            tc.pubkey_valid,
            "bip340_parse_pubkey case {}",
            tc.name
        );
        let verify_res = crypto::bip340_verify_raw(&msg, &pk, &sig);
        assert_eq!(
            verify_res.is_ok(),
            tc.verify_valid,
            "bip340_verify_raw case {} (got {:?})",
            tc.name,
            verify_res
        );
    }
}

#[test]
fn oracle_parity_ed25519_verify_and_point_lock() {
    let v = load_vectors();
    assert_eq!(v.ed25519_verify_cases.len(), 16);
    assert_eq!(v.ed25519_point_lock_cases.len(), 21);

    for tc in &v.ed25519_verify_cases {
        let pk = decode_hex(&tc.pubkey_hex).unwrap();
        let msg = decode_hex(&tc.msg_hex).unwrap();
        let sig = decode_hex(&tc.sig_hex).unwrap();
        assert_eq!(
            crypto::ed25519_verify(&pk, &msg, &sig),
            tc.valid,
            "ed25519_verify case {}",
            tc.name
        );
    }

    for tc in &v.ed25519_point_lock_cases {
        let lock = decode_hex(&tc.point_lock_hex).unwrap();
        let res = crypto::check_ed25519_point_lock(&lock);
        assert_eq!(
            res.is_ok(),
            tc.valid,
            "ed25519_point_lock case {} (got {:?})",
            tc.name,
            res
        );
        if tc.is_small_order {
            assert_eq!(
                res,
                Err(crypto::CryptoError::SmallOrderEd25519Point),
                "expected SmallOrderEd25519Point for {}",
                tc.name
            );
        } else if !tc.set_bytes_valid {
            assert!(
                matches!(
                    res,
                    Err(crypto::CryptoError::InvalidEd25519Point)
                        | Err(crypto::CryptoError::InvalidPublicKeyLength { .. })
                ),
                "expected invalid point/length error for {}, got {:?}",
                tc.name,
                res
            );
        }
    }
}

#[test]
fn oracle_parity_secp256k1_point_scalar() {
    let v = load_vectors();
    assert_eq!(v.secp256k1_point_scalar_cases.len(), 14);

    for tc in &v.secp256k1_point_scalar_cases {
        let point = decode_hex(&tc.point_lock_hex).unwrap();
        let scalar = decode_hex(&tc.scalar_hex).unwrap();
        let res = crypto::secp256k1_verify_point_scalar(&point, &scalar);
        assert_eq!(
            res.is_ok(),
            tc.valid,
            "secp256k1_point_scalar case {} (got {:?})",
            tc.name,
            res
        );
    }
}

#[test]
fn oracle_parity_base64_std() {
    let v = load_vectors();
    assert_eq!(v.base64_std_cases.len(), 35);

    for tc in &v.base64_std_cases {
        let res = crypto::decode_base64_go_std(&tc.input);
        assert_eq!(
            res.is_ok(),
            tc.valid,
            "base64_std case {} (input={:?}, got {:?})",
            tc.name,
            tc.input,
            res
        );
        if tc.valid {
            let decoded = res.unwrap();
            assert_eq!(
                encode_hex(&decoded),
                tc.decoded_hex,
                "base64 decoded_hex mismatch for {}",
                tc.name
            );
            assert_eq!(
                crypto::encode_base64_std(&decoded),
                tc.reencoded,
                "base64 reencoded mismatch for {}",
                tc.name
            );
        }
    }
}

#[test]
fn oracle_parity_bech32_pad_and_bech32m_decode() {
    let v = load_vectors();
    assert_eq!(v.bech32_pad_cases.len(), 14);

    for tc in &v.bech32_pad_cases {
        match tc.kind.as_str() {
            "address" => {
                let res = Address::parse(&tc.input);
                assert_eq!(
                    res.is_ok(),
                    tc.valid,
                    "bech32 address case {} (got {:?})",
                    tc.name,
                    res
                );
                if tc.valid {
                    let addr = res.unwrap();
                    assert_eq!(
                        encode_hex(addr.bytes()),
                        tc.raw_bytes_hex.as_deref().unwrap(),
                        "raw_bytes mismatch for {}",
                        tc.name
                    );
                    assert_eq!(
                        addr.to_string(),
                        tc.normalized.as_deref().unwrap(),
                        "normalized mismatch for {}",
                        tc.name
                    );
                }
            }
            "zts" => {
                let res = ZenonTokenStandard::parse(&tc.input);
                assert_eq!(
                    res.is_ok(),
                    tc.valid,
                    "bech32 zts case {} (got {:?})",
                    tc.name,
                    res
                );
                if tc.valid {
                    let zts = res.unwrap();
                    assert_eq!(
                        encode_hex(zts.bytes()),
                        tc.raw_bytes_hex.as_deref().unwrap(),
                        "raw_bytes mismatch for {}",
                        tc.name
                    );
                    assert_eq!(
                        zts.to_string(),
                        tc.normalized.as_deref().unwrap(),
                        "normalized mismatch for {}",
                        tc.name
                    );
                }
            }
            other => panic!("unexpected bech32_pad_cases kind {other}"),
        }
    }
}

// ============================================================================
// Patch & DB golden vector parity (`testdata/vectors/patch_db.json`)
// ============================================================================

#[derive(Deserialize)]
struct PatchDbVectors {
    patches: Vec<PatchVector>,
    prefix_patch_values: Vec<PrefixPatchValuesVector>,
    remove_keys: Vec<RemoveKeysVector>,
    rollback_scenarios: Vec<RollbackScenarioVector>,
    malformed_patch_dumps: Vec<MalformedPatchDumpVector>,
}

#[derive(Deserialize)]
struct PatchOpVector {
    op: String,
    key_hex: String,
    #[serde(default)]
    value_hex: String,
}

#[derive(Deserialize)]
struct PatchVector {
    name: String,
    ops: Vec<PatchOpVector>,
    op_count: usize,
    dump_len: usize,
    dump_hex: String,
    patch_hash: String,
    debug_text: String,
}

#[derive(Deserialize)]
struct PrefixPatchValuesVector {
    name: String,
    prefix_hex: String,
    input_ops: Vec<PatchOpVector>,
    output_dump_hex: String,
    output_patch_hash: String,
    output_debug_text: String,
}

#[derive(Deserialize)]
struct RemoveKeysVector {
    name: String,
    input_ops: Vec<PatchOpVector>,
    removed_keys_hex: Vec<String>,
    output_dump_hex: String,
    output_patch_hash: String,
    output_debug_text: String,
}

#[derive(Deserialize)]
struct KvHex {
    key_hex: String,
    value_hex: String,
}

#[derive(Deserialize)]
struct RollbackScenarioVector {
    name: String,
    initial_db: Vec<KvHex>,
    mutations: Vec<PatchOpVector>,
    forward_dump_hex: String,
    forward_patch_hash: String,
    forward_debug_text: String,
    rollback_dump_hex: String,
    rollback_patch_hash: String,
    rollback_debug_text: String,
}

#[derive(Deserialize)]
struct MalformedPatchDumpVector {
    name: String,
    dump_hex: String,
    accepted: bool,
    #[allow(dead_code)]
    error: Option<String>,
}

fn build_patch(ops: &[PatchOpVector]) -> Patch {
    let mut p = Patch::new();
    for op in ops {
        let key = decode_hex(&op.key_hex).unwrap();
        match op.op.as_str() {
            "put" => {
                let value = decode_hex(&op.value_hex).unwrap();
                p.put(&key, &value);
            }
            "delete" => p.delete(&key),
            other => panic!("unexpected patch op {other}"),
        }
    }
    p
}

#[test]
fn oracle_parity_patch_db() {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/vectors/patch_db.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let v: PatchDbVectors = serde_json::from_str(&raw).expect("failed to parse patch_db.json");

    assert!(!v.patches.is_empty());
    for tc in &v.patches {
        let p = build_patch(&tc.ops);
        assert_eq!(p.len(), tc.op_count, "op_count mismatch for {}", tc.name);
        assert_eq!(
            p.dump().len(),
            tc.dump_len,
            "dump_len mismatch for {}",
            tc.name
        );
        assert_eq!(
            encode_hex(p.dump()),
            tc.dump_hex,
            "dump_hex mismatch for {}",
            tc.name
        );
        assert_eq!(
            patch_hash(&p).to_string(),
            tc.patch_hash,
            "patch_hash mismatch for {}",
            tc.name
        );
        assert_eq!(
            debug_patch(&p),
            tc.debug_text,
            "debug_text mismatch for {}",
            tc.name
        );

        let roundtrip = Patch::from_dump(p.dump()).unwrap();
        assert_eq!(roundtrip.len(), tc.op_count, "roundtrip len {}", tc.name);
        assert_eq!(roundtrip.dump(), p.dump(), "roundtrip dump {}", tc.name);
        assert_eq!(
            debug_patch(&roundtrip),
            tc.debug_text,
            "roundtrip debug {}",
            tc.name
        );
    }

    assert!(!v.prefix_patch_values.is_empty());
    for tc in &v.prefix_patch_values {
        let input = build_patch(&tc.input_ops);
        let prefix = decode_hex(&tc.prefix_hex).unwrap();
        let out = prefix_patch_values(&input, &prefix);
        assert_eq!(encode_hex(out.dump()), tc.output_dump_hex, "{}", tc.name);
        assert_eq!(
            patch_hash(&out).to_string(),
            tc.output_patch_hash,
            "{}",
            tc.name
        );
        assert_eq!(debug_patch(&out), tc.output_debug_text, "{}", tc.name);
    }

    assert!(!v.remove_keys.is_empty());
    for tc in &v.remove_keys {
        let input = build_patch(&tc.input_ops);
        let removed_owned: Vec<Vec<u8>> = tc
            .removed_keys_hex
            .iter()
            .map(|h| decode_hex(h).unwrap())
            .collect();
        let removed_refs: Vec<&[u8]> = removed_owned.iter().map(|b| b.as_slice()).collect();
        let out = remove_keys(&input, &removed_refs);
        assert_eq!(encode_hex(out.dump()), tc.output_dump_hex, "{}", tc.name);
        assert_eq!(
            patch_hash(&out).to_string(),
            tc.output_patch_hash,
            "{}",
            tc.name
        );
        assert_eq!(debug_patch(&out), tc.output_debug_text, "{}", tc.name);
    }

    assert!(!v.rollback_scenarios.is_empty());
    for tc in &v.rollback_scenarios {
        let base = new_mem_db();
        for kv in &tc.initial_db {
            base.put(
                &decode_hex(&kv.key_hex).unwrap(),
                &decode_hex(&kv.value_hex).unwrap(),
            )
            .unwrap();
        }
        let initial_dump = debug_db(&*base);

        let snap = base.snapshot();
        for m in &tc.mutations {
            let key = decode_hex(&m.key_hex).unwrap();
            match m.op.as_str() {
                "put" => snap.put(&key, &decode_hex(&m.value_hex).unwrap()).unwrap(),
                "delete" => snap.delete(&key).unwrap(),
                other => panic!("unexpected mutation op {other}"),
            }
        }
        let forward = snap.changes().unwrap();
        assert_eq!(
            encode_hex(forward.dump()),
            tc.forward_dump_hex,
            "{}",
            tc.name
        );
        assert_eq!(
            patch_hash(&forward).to_string(),
            tc.forward_patch_hash,
            "{}",
            tc.name
        );
        assert_eq!(debug_patch(&forward), tc.forward_debug_text, "{}", tc.name);

        let rb = rollback_patch(&*base, &forward).unwrap();
        assert_eq!(encode_hex(rb.dump()), tc.rollback_dump_hex, "{}", tc.name);
        assert_eq!(
            patch_hash(&rb).to_string(),
            tc.rollback_patch_hash,
            "{}",
            tc.name
        );
        assert_eq!(debug_patch(&rb), tc.rollback_debug_text, "{}", tc.name);

        // Applying rollback to the mutated snapshot restores exact initial DB state.
        apply_patch(&*snap, &rb).unwrap();
        assert_eq!(
            debug_db(&*snap),
            initial_dump,
            "rollback restore {}",
            tc.name
        );
    }

    assert!(!v.malformed_patch_dumps.is_empty());
    for tc in &v.malformed_patch_dumps {
        let bytes = decode_hex(&tc.dump_hex).unwrap();
        let res = Patch::from_dump(&bytes);
        assert_eq!(
            res.is_ok(),
            tc.accepted,
            "malformed_patch_dumps case {} (got {:?})",
            tc.name,
            res
        );
    }
}
