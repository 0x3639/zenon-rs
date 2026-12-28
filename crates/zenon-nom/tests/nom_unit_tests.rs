//! 1:1 port of all Go unit tests from `chain/nom/*_test.go` and `protocol/handler_decode_test.go`,
//! plus stack-safety deep-nesting tests (`MAX_DESCENDANT_DEPTH = 10_000` and `> 10_000`),
//! `AccountBlockTransaction`/`MomentumTransaction` contract tests, and canonical RLP edge cases.

use std::time::Instant;

use zenon_common::encoding::hex::decode_hex;
use zenon_common::math::{WireInt, I512, U256, U256_P255_M1, U512_P256};
use zenon_common::protowire::{encode_varint, varint_len};
use zenon_common::rlp::{self, RlpError};
use zenon_common::types::{
    AccountHeader, AccountHeaderProto, Address, AddressProto, Hash, HashHeight, HashHeightProto,
    HashProto, ZenonTokenStandard, ADDRESS_SIZE, ZENON_TOKEN_STANDARD_SIZE,
};
use zenon_nom::{
    de_proto_account_block, de_proto_momentum, de_serialize_nonce, decode_account_block,
    decode_account_block_with_max_depth, decode_account_blocks, decode_detailed_momentum,
    decode_detailed_momentums, decode_momentum, deserialize_account_block, deserialize_momentum,
    deserialize_momentum_header, encode_account_block, encode_detailed_momentum,
    encode_detailed_momentums, encode_momentum, is_receive_block, is_send_block,
    new_momentum_content, AccountBlock, AccountBlockMarshal, AccountBlockProto,
    AccountBlockTransaction, DetailedMomentum, Momentum, MomentumContent, MomentumProto,
    MomentumTransaction, NomError, Nonce, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
    BLOCK_TYPE_GENESIS_RECEIVE, BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
    DYNAMIC_PLASMA_MOMENTUM_VERSION, MAX_AMOUNT_DIGITS, MAX_DESCENDANT_DEPTH,
    MAX_SERDE_RECURSION_DEPTH,
};
use zenon_store::Patch;

// ---------------------------------------------------------------------------
// Helpers matching Go test fixtures
// ---------------------------------------------------------------------------

fn decode_block_json(text: &str) -> Result<AccountBlock, NomError> {
    AccountBlock::unmarshal_json(text.as_bytes())
}

fn nested_descendants_json(depth: usize) -> String {
    let mut s = String::with_capacity(depth * 64 + 64);
    for _ in 0..depth {
        s.push_str(r#"{"height":1,"nonce":"0000000000000000","descendantBlocks":["#);
    }
    s.push_str(r#"{"height":1,"nonce":"0000000000000000"}"#);
    for _ in 0..depth {
        s.push_str("]}");
    }
    s
}

fn nested_descendants_with_leaf_json(depth: usize, leaf: &str) -> String {
    let mut s = String::with_capacity(depth * 64 + leaf.len() + 16);
    for _ in 0..depth {
        s.push_str(r#"{"height":1,"nonce":"0000000000000000","descendantBlocks":["#);
    }
    s.push_str(leaf);
    for _ in 0..depth {
        s.push_str("]}");
    }
    s
}

fn marshal_chain(depth: usize) -> AccountBlockMarshal {
    let mut cur = AccountBlockMarshal {
        amount: "0".to_owned(),
        nonce: "0000000000000000".to_owned(),
        ..Default::default()
    };
    for _ in 0..depth {
        cur = AccountBlockMarshal {
            amount: "0".to_owned(),
            nonce: "0000000000000000".to_owned(),
            descendant_blocks: vec![Some(cur)].into(),
            ..Default::default()
        };
    }
    cur
}

fn account_block_chain(depth: usize) -> AccountBlock {
    let mut cur = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_CONTRACT_SEND,
        height: 1,
        amount: WireInt::from_u64(depth as u64 + 1),
        ..Default::default()
    };
    for level in (0..depth).rev() {
        cur = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            height: (depth - level + 1) as u64,
            descendant_blocks: vec![cur].into(),
            ..Default::default()
        };
    }
    cur
}

fn valid_account_block_proto() -> AccountBlockProto {
    let addr_bytes: Vec<u8> = (1..=ADDRESS_SIZE as u8).collect();
    let to_addr_bytes: Vec<u8> = (100..100 + ADDRESS_SIZE as u8).collect();
    let ts_bytes: Vec<u8> = (200..200 + ZENON_TOKEN_STANDARD_SIZE as u8).collect();
    let nonce_bytes: Vec<u8> = (50..58).collect();
    let mut pb = AccountBlockProto::default();
    pb.version = 1;
    pb.chain_identifier = 1;
    pb.block_type = BLOCK_TYPE_USER_SEND;
    pb.hash = Some(HashProto {
        hash: vec![0u8; 32],
    });
    pb.previous_hash = Some(HashProto {
        hash: vec![0u8; 32],
    });
    pb.height = 42;
    pb.momentum_acknowledged = Some(HashHeightProto {
        hash: Some(HashProto {
            hash: vec![0u8; 32],
        }),
        height: 1,
    });
    pb.from_block_hash = Some(HashProto {
        hash: vec![0u8; 32],
    });
    pb.address = Some(AddressProto {
        address: addr_bytes,
    });
    pb.to_address = Some(AddressProto {
        address: to_addr_bytes,
    });
    pb.token_standard = ts_bytes;
    pb.nonce = nonce_bytes;
    pb.changes_hash = Some(HashProto {
        hash: vec![0u8; 32],
    });
    pb
}

fn valid_momentum_proto_with_content(n: usize) -> MomentumProto {
    let mut headers = Vec::with_capacity(n);
    for i in 0..n {
        let mut addr = [0u8; ADDRESS_SIZE];
        for (j, byte) in addr.iter_mut().enumerate() {
            *byte = (10 * i + j + 1) as u8;
        }
        let mut h = [0u8; 32];
        h[0] = (i + 1) as u8;
        headers.push(AccountHeader::new(
            Address(addr),
            HashHeight::new(Hash(h), (100 + i) as u64),
        ));
    }
    let mut mh = [0u8; 32];
    mh[0] = 1;
    let mut ph = [0u8; 32];
    ph[0] = 2;
    let mut ch = [0u8; 32];
    ch[0] = 3;
    let m = Momentum {
        version: 1,
        chain_identifier: 1,
        hash: Hash(mh),
        previous_hash: Hash(ph),
        height: 42,
        timestamp_unix: 1_000_000,
        content: MomentumContent(headers),
        changes_hash: Hash(ch),
        ..Default::default()
    };
    m.to_proto()
}

/// Wraps protobuf `payload` inside `depth` levels of field 13 (`descendantBlocks`) iteratively,
/// matching Go's `nestDescendant` in `deserialize_decode_path_test.go`.
fn nest_descendant_proto(wrapper: &[u8], payload: &[u8], depth: usize) -> Vec<u8> {
    const TAG_13_BYTES: u8 = (13 << 3) | 2;
    let mut sizes = vec![0usize; depth + 1];
    sizes[0] = payload.len();
    for k in 1..=depth {
        sizes[k] = wrapper.len() + 1 + varint_len(sizes[k - 1] as u64) + sizes[k - 1];
    }
    let mut out = Vec::with_capacity(sizes[depth]);
    for k in (1..=depth).rev() {
        out.extend_from_slice(wrapper);
        out.push(TAG_13_BYTES);
        encode_varint(sizes[k - 1] as u64, &mut out);
    }
    out.extend_from_slice(payload);
    out
}

// ---------------------------------------------------------------------------
// Port of chain/nom/account_block_json_test.go
// ---------------------------------------------------------------------------

#[test]
fn test_account_block_unmarshal_json_null_descendant_is_an_error() {
    let err =
        decode_block_json(r#"{"nonce":"0000000000000000","descendantBlocks":[null]}"#).unwrap_err();
    assert!(
        err.to_string().contains("index 0"),
        "error does not name the index: {err}"
    );
    // Also verify via serde_json::from_str.
    let serde_err = serde_json::from_str::<AccountBlock>(
        r#"{"nonce":"0000000000000000","descendantBlocks":[null]}"#,
    )
    .unwrap_err();
    assert!(
        serde_err.to_string().contains("index 0"),
        "got: {serde_err}"
    );

    let err =
        decode_block_json(r#"{"descendantBlocks":[{"height":1,"nonce":"0000000000000000"},null]}"#)
            .unwrap_err();
    assert!(
        err.to_string().contains("index 1"),
        "second null entry: got {err}"
    );

    let err = decode_block_json(
        r#"{"nonce":"0000000000000000","descendantBlocks":[{"height":1,"nonce":"0000000000000000","descendantBlocks":[null]}]}"#,
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("descendant block at index 0 is null"),
        "nested null: got {err}"
    );
}

/// A null or a list, from a format that reports null as `None`; serde_json reports a unit.
#[derive(Clone)]
enum NoneOrList {
    None,
    List(Vec<NoneOrList>),
}

impl<'de> serde::de::IntoDeserializer<'de, serde::de::value::Error> for NoneOrList {
    type Deserializer = Self;
    fn into_deserializer(self) -> Self {
        self
    }
}

impl<'de> serde::Deserializer<'de> for NoneOrList {
    type Error = serde::de::value::Error;
    fn deserialize_any<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        match self {
            Self::None => visitor.visit_none(),
            Self::List(list) => {
                visitor.visit_seq(serde::de::value::SeqDeserializer::new(list.into_iter()))
            }
        }
    }
    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option
        unit unit_struct newtype_struct seq tuple tuple_struct map struct enum identifier ignored_any
    }
}

#[test]
fn null_descendants_reported_as_none_are_read_as_null() {
    let read = |descendants: NoneOrList| {
        let fields = std::iter::once(("descendantBlocks", descendants));
        <AccountBlockMarshal as serde::Deserialize>::deserialize(
            serde::de::value::MapDeserializer::new(fields),
        )
    };
    let block = read(NoneOrList::None).expect("no descendants");
    assert_eq!(block.descendant_blocks.len(), 0);

    let err = read(NoneOrList::List(vec![NoneOrList::None])).unwrap_err();
    assert_eq!(
        err.to_string(),
        NomError::NullDescendant { index: 0 }.to_string()
    );
}

#[test]
fn test_account_block_unmarshal_json_descendants_round_trip() {
    let block =
        decode_block_json(r#"{"height":1,"nonce":"0000000000000000","descendantBlocks":[]}"#)
            .unwrap();
    assert_eq!(block.descendant_blocks.len(), 0);

    let block = decode_block_json(
        r#"{"height":1,"nonce":"0000000000000000","descendantBlocks":[{"height":2,"nonce":"0000000000000000","descendantBlocks":[{"height":3,"nonce":"0000000000000000"}]}]}"#,
    )
    .unwrap();
    assert_eq!(block.descendant_blocks.len(), 1);
    assert_eq!(block.descendant_blocks[0].height, 2);
    assert_eq!(block.descendant_blocks[0].descendant_blocks[0].height, 3);

    let copied = block.copy();
    assert_eq!(copied.descendant_blocks[0].descendant_blocks[0].height, 3);

    let block = decode_block_json(r#"{"height":1,"nonce":"0000000000000000"}"#).unwrap();
    assert_eq!(block.descendant_blocks.len(), 0);

    // Same via serde_json::from_str.
    let block2: AccountBlock =
        serde_json::from_str(r#"{"height":1,"nonce":"0000000000000000"}"#).unwrap();
    assert_eq!(block2, block);
}

// ---------------------------------------------------------------------------
// Port of chain/nom/account_block_json_bounds_test.go
// ---------------------------------------------------------------------------

#[test]
fn test_account_block_unmarshal_json_amount_length_is_bounded() {
    let largest_amount_digits = U256_P255_M1.to_dec_string().len();
    assert_eq!(largest_amount_digits, MAX_AMOUNT_DIGITS);
    assert_eq!(MAX_AMOUNT_DIGITS, 77);

    let longest = "9".repeat(largest_amount_digits);
    let block = decode_block_json(&format!(
        r#"{{"height":1,"nonce":"0000000000000000","amount":"{longest}"}}"#
    ))
    .unwrap();
    assert_eq!(block.amount.to_string(), longest);

    let too_long = format!("{longest}9");
    let err = decode_block_json(&format!(
        r#"{{"height":1,"nonce":"0000000000000000","amount":"{too_long}"}}"#
    ))
    .unwrap_err();
    assert!(err.to_string().contains("amount"), "got: {err}");

    let err = decode_block_json(&format!(
        r#"{{"height":1,"nonce":"0000000000000000","descendantBlocks":[{{"height":2,"nonce":"0000000000000000"}},{{"height":3,"nonce":"0000000000000000","amount":"{too_long}"}}]}}"#
    ))
    .unwrap_err();
    assert_eq!(
        err.to_string(),
        "jsonx: amount exceeds maximum digits",
        "go-zenon-v1 does not name the descendant"
    );

    // 2 MiB of digits rejected quickly without BigInt parsing.
    let digits = "7".repeat(2 << 20);
    let payload = format!(r#"{{"height":1,"nonce":"0000000000000000","amount":"{digits}"}}"#);
    let start = Instant::now();
    let err = decode_block_json(&payload).unwrap_err();
    let elapsed = start.elapsed();
    assert!(err.to_string().contains("amount"));
    assert!(
        elapsed.as_secs() < 2,
        "rejecting 2 MiB amount took {elapsed:?}"
    );
}

#[test]
fn test_account_block_unmarshal_json_descendant_decode_is_linear() {
    let chain = nested_descendants_json(4000);
    let wide = format!(
        r#"{{"height":1,"nonce":"0000000000000000","descendantBlocks":[{}{}]}}"#,
        format!("{chain},").repeat(7),
        chain
    );
    let start = Instant::now();
    let block = decode_block_json(&wide).unwrap();
    let elapsed = start.elapsed();
    assert!(
        elapsed.as_secs() < 5,
        "decoding {} bytes of nested descendants took {:?}",
        wide.len(),
        elapsed
    );
    assert_eq!(block.descendant_blocks.len(), 8);
    let mut cur = &block.descendant_blocks[7];
    for level in 1..4000 {
        assert_eq!(
            cur.descendant_blocks.len(),
            1,
            "level {level} should have 1 descendant"
        );
        cur = &cur.descendant_blocks[0];
    }
    assert_eq!(cur.descendant_blocks.len(), 1);
    assert!(cur.descendant_blocks[0].descendant_blocks.is_empty());

    let deeper = nested_descendants_json(6000);
    assert!(
        decode_block_json(&deeper).is_err(),
        "6000 nested descendants must be rejected"
    );
}

#[test]
fn test_account_block_unmarshal_json_deep_rejection_is_linear() {
    let too_long = "9".repeat(MAX_AMOUNT_DIGITS + 1);
    let leaves = [
        (
            "oversized amount",
            format!(r#"{{"height":1,"nonce":"0000000000000000","amount":"{too_long}"}}"#),
            4900usize,
            NomError::AmountTooLong {
                len: MAX_AMOUNT_DIGITS + 1,
                max: MAX_AMOUNT_DIGITS,
            },
        ),
        (
            "invalid nonce",
            r#"{"height":1,"nonce":"zz"}"#.to_owned(),
            4900usize,
            NomError::InvalidNonceHex,
        ),
        (
            "null entry",
            "null".to_owned(),
            4900usize,
            NomError::NullDescendant { index: 0 },
        ),
    ];

    for (name, leaf, depth, want) in &leaves {
        let text = nested_descendants_with_leaf_json(*depth, leaf);
        let start = Instant::now();
        let err = decode_block_json(&text).unwrap_err();
        let elapsed = start.elapsed();
        assert!(
            elapsed.as_secs() < 5,
            "{name} at depth 4900 took {elapsed:?}"
        );
        assert_eq!(&err, want, "{name}");
    }
}

#[test]
fn test_account_block_unmarshal_json_repeated_descendant_key_replaces() {
    // The second list does not see the blocks of the first one.
    let first = r#""nonce":"0000000000000000","descendantBlocks":[{"height":7,"nonce":"0000000000000000"}]"#;
    let input = format!(r#"{{{first},"descendantBlocks":[{{"nonce":"0000000000000001"}}]}}"#);
    for block in [
        decode_block_json(&input).unwrap(),
        serde_json::from_str::<AccountBlock>(&input).unwrap(),
    ] {
        assert_eq!(block.descendant_blocks.len(), 1);
        assert_eq!(block.descendant_blocks[0].height, 0);
        assert_eq!(block.descendant_blocks[0].nonce.data[7], 1);
    }

    let input = format!(r#"{{{first},"descendantBlocks":[{{"height":8}}]}}"#);
    assert_eq!(
        decode_block_json(&input).unwrap_err(),
        NomError::InvalidNonceHex
    );
    let err = serde_json::from_str::<AccountBlock>(&input).unwrap_err();
    assert!(err.to_string().contains("nonce"), "serde got: {err}");
}

#[test]
fn test_account_block_unmarshal_json_descendant_nonce_is_still_checked() {
    let err = decode_block_json(
        r#"{"height":1,"nonce":"0000000000000000","descendantBlocks":[{"height":2,"nonce":"zz"}]}"#,
    )
    .unwrap_err();
    assert_eq!(err, NomError::InvalidNonceHex);

    let err = decode_block_json(
        r#"{"height":1,"nonce":"0000000000000000","descendantBlocks":[{"height":2,"nonce":"0000000000000000"},{"height":3}]}"#,
    )
    .unwrap_err();
    assert_eq!(err, NomError::InvalidNonceHex);

    let err = decode_block_json(r#"{"height":1,"nonce":"zz"}"#).unwrap_err();
    assert!(err.to_string().contains("nonce"), "got: {err}");
}

#[test]
fn test_account_block_marshal_json_nested_descendants_round_trip() {
    let text = nested_descendants_json(3);
    let block = decode_block_json(&text).unwrap();
    let encoded = block.marshal_json().unwrap();
    let again = AccountBlock::unmarshal_json(&encoded).unwrap();
    let reencoded = again.marshal_json().unwrap();
    assert_eq!(encoded, reencoded);
    assert_eq!(
        again.descendant_blocks[0].descendant_blocks[0].descendant_blocks[0].height,
        1
    );

    // Also verify serde_json::to_vec produces byte-identical JSON.
    let serde_encoded = serde_json::to_vec(&block).unwrap();
    assert_eq!(serde_encoded, encoded);
}

#[test]
fn test_account_block_marshal_check_descendant_depth_is_bounded() {
    assert_eq!(MAX_DESCENDANT_DEPTH, 10_000);
    assert_eq!(MAX_AMOUNT_DIGITS, U256_P255_M1.to_dec_string().len());
    assert_eq!(MAX_AMOUNT_DIGITS, 77);

    // Exactly MAX_DESCENDANT_DEPTH (10_000) passes without stack overflow!
    let at_limit = marshal_chain(MAX_DESCENDANT_DEPTH);
    at_limit
        .check()
        .expect("10_000 levels of descendants must pass check()");

    // One level deeper (10_001) is rejected.
    let over_limit = marshal_chain(MAX_DESCENDANT_DEPTH + 1);
    let err = over_limit.check().unwrap_err();
    assert!(
        err.to_string()
            .ends_with(": nom: descendant block depth exceeds 10000"),
        "error is not the depth bound: {err}"
    );
}

#[test]
fn test_account_block_marshal_json_preserves_null_descendant_entries() {
    // Immediate null in wire form.
    let wire_immediate = AccountBlockMarshal {
        height: 1,
        amount: "0".to_owned(),
        nonce: "0000000000000000".to_owned(),
        descendant_blocks: vec![None].into(),
        ..Default::default()
    };
    let encoded = String::from_utf8(wire_immediate.marshal_json().unwrap()).unwrap();
    assert!(encoded.contains(r#""descendantBlocks":[null]"#));
    let err = decode_block_json(&encoded).unwrap_err();
    assert!(err.to_string().contains("index 0"), "got: {err}");

    // Null below a non-nil child.
    let wire_nested = AccountBlockMarshal {
        height: 1,
        amount: "0".to_owned(),
        nonce: "0000000000000000".to_owned(),
        descendant_blocks: vec![Some(AccountBlockMarshal {
            height: 2,
            amount: "0".to_owned(),
            nonce: "0000000000000000".to_owned(),
            descendant_blocks: vec![
                Some(AccountBlockMarshal {
                    height: 3,
                    amount: "0".to_owned(),
                    nonce: "0000000000000000".to_owned(),
                    ..Default::default()
                }),
                None,
            ]
            .into(),
            ..Default::default()
        })]
        .into(),
        ..Default::default()
    };
    let encoded = String::from_utf8(wire_nested.marshal_json().unwrap()).unwrap();
    assert!(encoded.contains(r#""height":3,"#));
    assert!(encoded.contains("null]"));
    let err = decode_block_json(&encoded).unwrap_err();
    assert_eq!(err, NomError::NullDescendant { index: 1 });
}

// ---------------------------------------------------------------------------
// Port of chain/nom/deserialize_decode_path_test.go
// ---------------------------------------------------------------------------

#[test]
fn test_deserialize_account_block_malformed_descendant_names_index() {
    let mut bad = valid_account_block_proto();
    bad.address = Some(AddressProto {
        address: vec![0u8; 10],
    });
    let mut pb = valid_account_block_proto();
    pb.descendant_blocks = vec![valid_account_block_proto(), bad];

    let data = pb.encode_to_vec();
    let err = deserialize_account_block(&data).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("invalid descendant block at index 1:"),
        "got: {msg}"
    );
    assert!(
        !msg.contains("index 0"),
        "valid descendant at index 0 must not be blamed: {msg}"
    );
    assert!(msg.contains("invalid address"), "got: {msg}");
}

#[test]
fn test_deserialize_account_block_malformed_nested_descendant_names_path() {
    let mut bad = valid_account_block_proto();
    bad.nonce = vec![0u8; 3];
    let mut inner = valid_account_block_proto();
    inner.descendant_blocks = vec![
        valid_account_block_proto(),
        valid_account_block_proto(),
        bad,
    ];
    let mut pb = valid_account_block_proto();
    pb.descendant_blocks = vec![inner];

    let data = pb.encode_to_vec();
    let err = deserialize_account_block(&data).unwrap_err();
    let want =
        "invalid descendant block at index 0: invalid descendant block at index 2: invalid nonce";
    assert!(
        err.to_string().contains(want),
        "expected {want:?}, got: {err}"
    );
}

#[test]
fn test_deserialize_account_block_valid_descendants_round_trip() {
    let mut first = valid_account_block_proto();
    first.height = 7;
    let mut second = valid_account_block_proto();
    second.height = 8;
    let expected_second_addr = second.address.as_ref().unwrap().address.clone();
    let mut pb = valid_account_block_proto();
    pb.descendant_blocks = vec![first, second];

    let data = pb.encode_to_vec();
    let ab = deserialize_account_block(&data).unwrap();
    assert_eq!(ab.descendant_blocks.len(), 2);
    assert_eq!(ab.descendant_blocks[0].height, 7);
    assert_eq!(ab.descendant_blocks[1].height, 8);
    assert_eq!(
        ab.descendant_blocks[1].address.bytes(),
        expected_second_addr.as_slice()
    );
}

#[test]
fn test_deserialize_momentum_malformed_content_address_names_index() {
    let mut pb = valid_momentum_proto_with_content(3);
    pb.content[2].address = Some(AddressProto {
        address: vec![0u8; 7],
    });
    let data = pb.encode_to_vec();
    let err = deserialize_momentum(&data).unwrap_err();
    let msg = err.to_string();
    let want =
        "invalid content: invalid momentum content at index 2: nom: invalid AccountHeaderProto";
    assert!(msg.contains(want), "expected {want:?}, got: {msg}");
    assert!(!msg.contains("index 0") && !msg.contains("index 1"));
}

#[test]
fn test_deserialize_momentum_malformed_content_hash_names_index() {
    let mut pb = valid_momentum_proto_with_content(2);
    pb.content[0].hash_height.as_mut().unwrap().hash = Some(HashProto {
        hash: vec![0u8; 31],
    });
    let data = pb.encode_to_vec();
    let err = deserialize_momentum(&data).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("invalid content: invalid momentum content at index 0:"),
        "got: {msg}"
    );
    assert!(
        msg.contains("nom: invalid AccountHeaderProto"),
        "got: {msg}"
    );
}

/// Port of go-zenon-v1 `TestDeserializeMomentumHeaderProto`.
#[test]
fn test_deserialize_momentum_header_skips_content_but_checks_its_framing() {
    let pb = valid_momentum_proto_with_content(12);
    let data = pb.encode_to_vec();
    let full = deserialize_momentum(&data).unwrap();
    let header = deserialize_momentum_header(&data).unwrap();
    assert_eq!(header.hash, full.hash);
    assert_eq!(header.previous_hash, full.previous_hash);
    assert_eq!(header.height, full.height);
    assert_eq!(header.timestamp_unix, full.timestamp_unix);

    // An entry that only a full decode looks into.
    let mut bad_entry = pb.clone();
    bad_entry.content[5].address = Some(AddressProto {
        address: vec![0u8; 7],
    });
    let bad_entry = bad_entry.encode_to_vec();
    assert!(deserialize_momentum(&bad_entry).is_err());
    assert_eq!(deserialize_momentum_header(&bad_entry).unwrap(), header);

    // A content entry longer than the message, and a malformed identity, fail both decodes.
    let mut truncated = data.clone();
    truncated.extend_from_slice(&[(8 << 3) | 2, 0x05, 0x00]);
    assert!(deserialize_momentum(&truncated).is_err());
    assert!(deserialize_momentum_header(&truncated).is_err());
    let mut short_hash = pb;
    short_hash.hash = Some(HashProto {
        hash: vec![0u8; 31],
    });
    assert!(deserialize_momentum_header(&short_hash.encode_to_vec()).is_err());
}

#[test]
fn test_deserialize_momentum_valid_content_round_trip() {
    let pb = valid_momentum_proto_with_content(3);
    let data = pb.encode_to_vec();
    let m = deserialize_momentum(&data).unwrap();
    assert_eq!(m.content.len(), 3);
    for (i, h) in m.content.iter().enumerate() {
        assert_eq!(h.hash_height.height, (100 + i) as u64);
        assert_eq!(
            h.address.bytes(),
            pb.content[i].address.as_ref().unwrap().address.as_slice()
        );
    }
}

#[test]
fn test_deserialize_account_block_nested_past_decoder_limit_is_rejected() {
    let wrapper = valid_account_block_proto().encode_to_vec();
    let data = nest_descendant_proto(&wrapper, &wrapper, MAX_DESCENDANT_DEPTH + 1);
    let err = deserialize_account_block(&data).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("recursion depth"),
        "expected decoder recursion-depth error, got: {msg}"
    );
    assert!(
        !msg.contains("invalid descendant block"),
        "de_proto_account_block must not run on over-limit wire input: {msg}"
    );
}

#[test]
fn test_deserialize_account_block_nested_below_decoder_limit_decodes() {
    let wrapper = valid_account_block_proto().encode_to_vec();
    let mut leaf_proto = valid_account_block_proto();
    leaf_proto.height = 99;
    let leaf = leaf_proto.encode_to_vec();

    // prost default recursion limit is 100; depth=50 + 2 nested messages (HashHeightProto -> HashProto) = 53 <= 100.
    let depth = 50usize;
    let data = nest_descendant_proto(&wrapper, &leaf, depth);

    let ab = deserialize_account_block(&data).unwrap();
    let mut cur = &ab;
    for level in 0..depth {
        assert_eq!(cur.descendant_blocks.len(), 1, "level {level}");
        assert_eq!(cur.height, 42, "level {level}");
        cur = &cur.descendant_blocks[0];
    }
    assert_eq!(cur.height, 99);
    assert!(cur.descendant_blocks.is_empty());
}

// ---------------------------------------------------------------------------
// Port of chain/nom/deserialize_fuzz_test.go
// ---------------------------------------------------------------------------

#[test]
fn test_deserialize_account_block_malformed_hash() {
    let mut pb = AccountBlockProto::default();
    pb.version = 1;
    pb.block_type = BLOCK_TYPE_USER_SEND;
    pb.height = 2;
    let data = pb.encode_to_vec();
    let err = deserialize_account_block(&data).unwrap_err();
    assert!(err.to_string().contains("invalid hash"), "got: {err}");
    assert!(de_proto_account_block(None)
        .unwrap_err()
        .to_string()
        .contains("nil account block proto"));
}

#[test]
fn test_deserialize_momentum_malformed_hash() {
    let mut pb = valid_momentum_proto_with_content(0);
    pb.previous_hash = Some(HashProto {
        hash: vec![1, 2, 3, 4, 5],
    });
    let data = pb.encode_to_vec();
    let err = deserialize_momentum(&data).unwrap_err();
    assert!(
        err.to_string().contains("invalid previous hash"),
        "got: {err}"
    );
    assert!(de_proto_momentum(None)
        .unwrap_err()
        .to_string()
        .contains("nil momentum proto"));
}

#[test]
fn test_deserialize_account_block_malformed_nonce() {
    let mut pb = valid_account_block_proto();
    pb.nonce = vec![0u8; 4];
    let data = pb.encode_to_vec();
    let err = deserialize_account_block(&data).unwrap_err();
    assert!(err.to_string().contains("invalid nonce"), "got: {err}");
}

#[test]
fn test_deserialize_account_block_malformed_address() {
    let mut pb = valid_account_block_proto();
    pb.address = Some(AddressProto {
        address: vec![0u8; 10],
    });
    let data = pb.encode_to_vec();
    let err = deserialize_account_block(&data).unwrap_err();
    assert!(err.to_string().contains("invalid address"), "got: {err}");
}

#[test]
fn test_deserialize_account_block_malformed_token_standard() {
    let mut pb = valid_account_block_proto();
    pb.token_standard = vec![0u8; 5];
    let data = pb.encode_to_vec();
    let err = deserialize_account_block(&data).unwrap_err();
    assert!(
        err.to_string().contains("invalid token standard"),
        "got: {err}"
    );
}

#[test]
fn test_deserialize_account_block_malformed_to_address() {
    let mut pb = valid_account_block_proto();
    pb.to_address = Some(AddressProto {
        address: vec![0u8; 15],
    });
    let data = pb.encode_to_vec();
    let err = deserialize_account_block(&data).unwrap_err();
    assert!(err.to_string().contains("invalid to address"), "got: {err}");
}

#[test]
fn test_deserialize_account_block_valid_round_trip() {
    let pb = valid_account_block_proto();
    let data = pb.encode_to_vec();
    let ab = deserialize_account_block(&data).unwrap();
    assert_eq!(ab.version, 1);
    assert_eq!(ab.height, 42);
    assert_eq!(
        ab.address.bytes(),
        pb.address.as_ref().unwrap().address.as_slice()
    );
    assert_eq!(
        ab.to_address.bytes(),
        pb.to_address.as_ref().unwrap().address.as_slice()
    );
    assert_eq!(
        ab.token_standard,
        ZenonTokenStandard::from_bytes_panic(&pb.token_standard)
    );
    assert_eq!(ab.nonce.serialize(), pb.nonce.as_slice());
}

// ---------------------------------------------------------------------------
// Port of protocol/handler_decode_test.go (DetailedMomentum RLP strictness)
// ---------------------------------------------------------------------------

#[test]
fn test_decode_detailed_momentum_malformed_payloads() {
    let cases: [(&str, &[u8], bool, bool, usize); 6] = [
        ("empty_string", &[0x80], false, false, 0),
        ("empty_list", &[0xC0], false, true, 0),
        ("list_holding_empty_string", &[0xC1, 0x80], false, false, 0),
        ("list_holding_empty_list", &[0xC1, 0xC0], false, false, 0),
        ("two_empty_lists", &[0xC2, 0xC0, 0xC0], false, false, 0),
        (
            "nested_empty_lists",
            &[0xC3, 0xC2, 0xC0, 0xC0],
            false,
            false,
            0,
        ),
    ];

    for (name, payload, expect_single_ok, expect_batch_ok, expect_batch_len) in cases {
        let single_res = decode_detailed_momentum(payload);
        assert_eq!(
            single_res.is_ok(),
            expect_single_ok,
            "{name} single: got {single_res:?}"
        );

        let batch_res = decode_detailed_momentums(payload);
        assert_eq!(
            batch_res.is_ok(),
            expect_batch_ok,
            "{name} batch: got {batch_res:?}"
        );
        if let Ok(list) = batch_res {
            assert_eq!(list.len(), expect_batch_len, "{name} batch len");
        }
    }
}

#[test]
fn test_decode_detailed_momentum_valid_round_trip() {
    let original = vec![
        DetailedMomentum {
            momentum: Momentum {
                height: 7,
                ..Default::default()
            },
            account_blocks: Vec::new(),
        },
        DetailedMomentum {
            momentum: Momentum {
                height: 8,
                ..Default::default()
            },
            account_blocks: Vec::new(),
        },
    ];
    let encoded = encode_detailed_momentums(&original).unwrap();
    let decoded = decode_detailed_momentums(&encoded).unwrap();
    assert_eq!(decoded, original);
    assert_eq!(decoded[0].momentum.height, 7);
    assert_eq!(decoded[1].momentum.height, 8);
}

// ---------------------------------------------------------------------------
// Deep-nesting stack safety (RLP, Protobuf, Clone, PartialEq, Drop, Previous)
// ---------------------------------------------------------------------------

#[test]
fn test_rlp_deep_nesting_max_descendant_depth_and_rejection() {
    // Run on a compact 2 MiB thread stack to prove zero recursive stack growth!
    let handle = std::thread::Builder::new()
        .name("deep-rlp-stack-safety".into())
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            // 1. Exactly MAX_DESCENDANT_DEPTH (10_000) succeeds end-to-end:
            //    construct, clone, eq, previous, RLP encode, RLP decode, proto serialize, drop!
            let deep = account_block_chain(MAX_DESCENDANT_DEPTH);
            assert_eq!(deep.previous().height, 0);

            let cloned = deep.clone();
            assert_eq!(deep, cloned);

            let rlp_bytes = encode_account_block(&deep).expect("depth 10_000 RLP encode");
            let decoded = decode_account_block(&rlp_bytes).expect("depth 10_000 RLP decode");
            assert_eq!(decoded, deep);

            // Re-encode yields byte-for-byte identical RLP.
            let rlp_bytes_2 = encode_account_block(&decoded).unwrap();
            assert_eq!(rlp_bytes, rlp_bytes_2);

            // Tighter custom max_depth rejects before allocating deeper frames.
            let mut slice = rlp_bytes.as_slice();
            assert!(decode_account_block_with_max_depth(&mut slice, 64).is_err());

            // Protobuf iterative serialize also succeeds at depth 10_000 without stack overflow.
            let proto_bytes = deep.serialize().expect("depth 10_000 proto serialize");
            assert!(!proto_bytes.is_empty());

            // 2. One level deeper (10_001) is rejected on RLP encode!
            let over_limit = account_block_chain(MAX_DESCENDANT_DEPTH + 1);
            let err = encode_account_block(&over_limit).unwrap_err();
            assert!(
                matches!(
                    err,
                    NomError::DescendantDepthExceeded {
                        max: MAX_DESCENDANT_DEPTH
                    }
                ),
                "expected DescendantDepthExceeded, got {err:?}"
            );

            // 3. Hand-construct a depth 10_001 RLP payload and verify decoder rejects it cleanly!
            // Wrap `rlp_bytes` (depth 10_000) inside one more outer AccountBlock list -> depth 10_001.
            let over_rlp = wrap_rlp_account_block_as_single_descendant(&rlp_bytes);
            let dec_err = decode_account_block(&over_rlp).unwrap_err();
            assert!(
                dec_err.to_string().contains("max depth"),
                "expected max depth error, got: {dec_err}"
            );
        })
        .unwrap();
    handle.join().unwrap();
}

/// Wraps an already-RLP-encoded `AccountBlock` as the sole element of an outer empty
/// `AccountBlock`'s `DescendantBlocks` list (increasing nesting depth by 1).
fn wrap_rlp_account_block_as_single_descendant(inner_block_rlp: &[u8]) -> Vec<u8> {
    let empty = AccountBlock::default();
    let mut inner = Vec::with_capacity(256 + inner_block_rlp.len());
    rlp::encode_u64(empty.version, &mut inner);
    rlp::encode_u64(empty.chain_identifier, &mut inner);
    rlp::encode_u64(empty.block_type, &mut inner);
    empty.hash.rlp_encode(&mut inner);
    empty.previous_hash.rlp_encode(&mut inner);
    rlp::encode_u64(empty.height, &mut inner);
    empty.momentum_acknowledged.rlp_encode(&mut inner);
    empty.address.rlp_encode(&mut inner);
    empty.to_address.rlp_encode(&mut inner);
    rlp::encode_bytes(&[], &mut inner); // amount = 0 (0x80)
    empty.token_standard.rlp_encode(&mut inner);
    empty.from_block_hash.rlp_encode(&mut inner);
    rlp::encode_list_header(inner_block_rlp.len(), &mut inner);
    inner.extend_from_slice(inner_block_rlp);
    rlp::encode_bytes(&empty.data, &mut inner);
    rlp::encode_u64(empty.fused_plasma, &mut inner);
    rlp::encode_u64(empty.difficulty, &mut inner);
    empty.nonce.rlp_encode(&mut inner);
    rlp::encode_u64(empty.base_plasma, &mut inner);
    rlp::encode_u64(empty.total_plasma, &mut inner);
    empty.changes_hash.rlp_encode(&mut inner);
    rlp::encode_bytes(&empty.public_key, &mut inner);
    rlp::encode_bytes(&empty.signature, &mut inner);

    let mut out = Vec::with_capacity(rlp::list_header_len(inner.len()) + inner.len());
    rlp::encode_list_header(inner.len(), &mut out);
    out.extend_from_slice(&inner);
    out
}

// ---------------------------------------------------------------------------
// Additional edge-case tests (RLP canonicality, negative amounts, Commit/Tx,
// MomentumContent order sensitivity, Nonce codecs, BlockType predicates)
// ---------------------------------------------------------------------------

#[test]
fn test_block_type_predicates_and_nonce_codecs() {
    assert!(!is_send_block(0));
    assert!(!is_receive_block(0));

    assert!(!is_send_block(BLOCK_TYPE_GENESIS_RECEIVE));
    assert!(is_receive_block(BLOCK_TYPE_GENESIS_RECEIVE));

    assert!(is_send_block(BLOCK_TYPE_USER_SEND));
    assert!(!is_receive_block(BLOCK_TYPE_USER_SEND));

    assert!(!is_send_block(BLOCK_TYPE_USER_RECEIVE));
    assert!(is_receive_block(BLOCK_TYPE_USER_RECEIVE));

    assert!(is_send_block(BLOCK_TYPE_CONTRACT_SEND));
    assert!(!is_receive_block(BLOCK_TYPE_CONTRACT_SEND));

    assert!(!is_send_block(BLOCK_TYPE_CONTRACT_RECEIVE));
    assert!(is_receive_block(BLOCK_TYPE_CONTRACT_RECEIVE));

    // Nonce text & bytes validation leaves receiver unchanged on error.
    let mut n = Nonce::new([1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(n.marshal_text(), "0102030405060708");
    assert!(n.unmarshal_text("zzzz").is_err());
    assert_eq!(n.data, [1, 2, 3, 4, 5, 6, 7, 8]);
    assert!(n.unmarshal_text("001122").is_err());
    assert_eq!(n.data, [1, 2, 3, 4, 5, 6, 7, 8]);
    assert!(de_serialize_nonce(&[1, 2, 3]).is_err());
    assert_eq!(de_serialize_nonce(&[1, 2, 3, 4, 5, 6, 7, 8]).unwrap(), n);

    // Nonce RLP rejects non-list and trailing elements.
    assert!(Nonce::rlp_decode(&mut [0x88, 0, 0, 0, 0, 0, 0, 0, 0].as_slice()).is_err());
    assert!(Nonce::rlp_decode(&mut [0xca, 0x88, 0, 0, 0, 0, 0, 0, 0, 0, 0x01].as_slice()).is_err());
}

#[test]
fn test_rlp_negative_amount_and_non_canonical_integer_rejection() {
    let neg_root = AccountBlock {
        version: 1,
        amount: WireInt::from_i64(-1),
        ..Default::default()
    };
    let err = encode_account_block(&neg_root).unwrap_err();
    assert_eq!(err, NomError::NegativeAmount);
    assert_eq!(
        err.to_string(),
        "negative value cannot be represented as uint256"
    );

    // Negative amount inside a descendant must also be rejected on encode (including via DetailedMomentum).
    let neg_desc = AccountBlock {
        version: 1,
        descendant_blocks: vec![neg_root].into(),
        ..Default::default()
    };
    assert_eq!(
        encode_account_block(&neg_desc).unwrap_err(),
        NomError::NegativeAmount
    );
    let dm = DetailedMomentum::new(Momentum::default(), vec![neg_desc]);
    assert_eq!(
        encode_detailed_momentum(&dm).unwrap_err(),
        NomError::NegativeAmount
    );

    // Non-canonical RLP integer for Amount: replace 0x80 (zero) with 0x00 (single zero byte)
    // in an otherwise valid AccountBlock RLP encoding -> must fail decode with LeadingZero!
    let zero_block = AccountBlock::default();
    let mut rlp_bytes = encode_account_block(&zero_block).unwrap();
    // Layout of empty AccountBlock:
    // header(2) + ver(1) + cid(1) + bt(1) + hash(33) + prev(33) + h(1) + ma(35) + addr(21) + to(21) = 149
    assert_eq!(rlp_bytes[149], 0x80);
    rlp_bytes[149] = 0x00;
    assert!(
        decode_account_block(&rlp_bytes).is_err(),
        "non-canonical 0x00 amount must be rejected"
    );
}

#[test]
fn test_momentum_content_hash_does_not_sort() {
    let b1 = AccountBlock {
        address: Address([0x02; 20]),
        height: 5,
        hash: Hash::new(b"b1"),
        ..Default::default()
    };
    let b2 = AccountBlock {
        address: Address([0x01; 20]),
        height: 1,
        hash: Hash::new(b"b2"),
        ..Default::default()
    };

    let sorted = new_momentum_content(&[b1.clone(), b2.clone()]);
    assert_eq!(sorted[0].address, b2.address);
    assert_eq!(sorted[1].address, b1.address);

    let unsorted = MomentumContent(vec![b1.header(), b2.header()]);
    assert_ne!(
        unsorted.hash(),
        sorted.hash(),
        "MomentumContent::hash MUST hash in list order without sorting"
    );
    assert_eq!(
        MomentumContent::empty().hash(),
        Hash::new(b""),
        "empty MomentumContent must hash to SHA3_256(b\"\"), not ZeroHash"
    );
}

#[test]
fn test_momentum_v1_vs_v2_hash_and_rlp_optional_fields() {
    let mut m1 = Momentum {
        version: 1,
        chain_identifier: 1,
        height: 5,
        timestamp_unix: 1_700_000_000,
        next_fusion_price: 0,
        next_work_price: 0,
        ..Default::default()
    };
    let h1 = m1.compute_hash();
    m1.next_fusion_price = 12345;
    m1.next_work_price = 67890;
    assert_eq!(
        m1.compute_hash(),
        h1,
        "v1 Momentum::compute_hash must ignore next_fusion_price and next_work_price"
    );

    let mut m2 = Momentum {
        version: DYNAMIC_PLASMA_MOMENTUM_VERSION,
        chain_identifier: 1,
        height: 5,
        timestamp_unix: 1_700_000_000,
        next_fusion_price: 1000,
        next_work_price: 1000,
        ..Default::default()
    };
    let h2 = m2.compute_hash();
    m2.next_work_price = 1001;
    assert_ne!(
        m2.compute_hash(),
        h2,
        "v2 Momentum::compute_hash must include next_fusion_price and next_work_price"
    );

    // Extra trailing elements in Momentum RLP must be rejected.
    let mut encoded = encode_momentum(&m2);
    // Append an extra byte 0x01 and bump the short/long list length by 1.
    assert_eq!(encoded[0], 0xf8);
    encoded[1] += 1;
    encoded.push(0x01);
    assert!(decode_momentum(&encoded).is_err());
}

#[test]
fn test_commit_and_transaction_traits() {
    let mut desc = AccountBlock {
        version: 1,
        height: 2,
        previous_hash: Hash::new(b"h1"),
        ..Default::default()
    };
    desc.hash = desc.compute_hash();

    let mut main = AccountBlock {
        version: 1,
        height: 3,
        previous_hash: desc.hash,
        descendant_blocks: vec![desc.clone()].into(),
        ..Default::default()
    };
    main.hash = main.compute_hash();

    assert_eq!(main.previous(), HashHeight::new(Hash::new(b"h1"), 1));
    assert!(main.equal_bytes(&main.copy()));

    let mut patch = Patch::new();
    patch.put(b"k", b"v");
    let expected_dump = patch.dump().to_vec();

    let mut ab_tx = AccountBlockTransaction::new(main.clone(), patch);
    let blocks = ab_tx.blocks();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0].identifier(), desc.identifier());
    assert_eq!(blocks[1].identifier(), main.identifier());
    assert_eq!(blocks[0].previous(), HashHeight::new(Hash::new(b"h1"), 1));
    assert_eq!(blocks[1].serialize().unwrap(), main.serialize().unwrap());
    let stolen = ab_tx.steal_changes();
    assert_eq!(stolen.dump(), expected_dump.as_slice());
    assert!(ab_tx.steal_changes().is_empty());

    let mut mom = Momentum {
        version: 1,
        height: 10,
        previous_hash: Hash::new(b"m9"),
        ..Default::default()
    };
    mom.hash = mom.compute_hash();
    let mut m_patch = Patch::new();
    m_patch.put(b"mk", b"mv");
    let expected_m_dump = m_patch.dump().to_vec();
    let mut m_tx = MomentumTransaction::new(mom.clone(), m_patch);
    let tx_mom = m_tx.momentum();
    assert_eq!(tx_mom.identifier(), mom.identifier());
    assert_eq!(tx_mom.previous(), HashHeight::new(Hash::new(b"m9"), 9));
    assert_eq!(tx_mom.serialize().unwrap(), mom.serialize().unwrap());
    assert_eq!(m_tx.steal_changes().dump(), expected_m_dump.as_slice());
    assert!(m_tx.steal_changes().is_empty());
}

// ---------------------------------------------------------------------------
// Adversarial fuzz / malformed-input / boundary tests (JSON, Protobuf, RLP)
// ---------------------------------------------------------------------------

#[test]
fn test_json_adversarial_edge_cases_never_panic() {
    let bad_inputs = [
        "",
        "   ",
        "{",
        "}",
        "[]",
        "123",
        r#"{"height":1,}"#,
        r#"{"height":-1,"nonce":"0000000000000000"}"#,
        r#"{"height":1.5,"nonce":"0000000000000000"}"#,
        r#"{"height":01,"nonce":"0000000000000000"}"#,
        r#"{"nonce":123}"#,
        r#"{"nonce":"0000000000000000"} trailing"#,
        r#"{"nonce":"0000000000000000","data":"not!valid!base64"}"#,
        r#"{"nonce":"0000000000000000","hash":"deadbeef"}"#,
        r#"{"nonce":"0000000000000000","descendantBlocks":[123]}"#,
        r#"{"nonce":"0000000000000000","unknown":"\u12"}"#,
        r#"{"nonce":"0000000000000000","unknown":[1,]}"#,
        "{\"nonce\":\"0000000000000000\",\"unknown\":\"\x01\"}",
    ];
    for input in bad_inputs {
        assert!(
            AccountBlock::unmarshal_json(input.as_bytes()).is_err(),
            "expected error for malformed JSON {input:?}"
        );
    }

    // Deeply nested unknown JSON array (> 10_000 open delimiters) rejected iteratively without stack overflow.
    let deep_unknown = format!(
        r#"{{"nonce":"0000000000000000","unknown":{}{}}}"#,
        "[".repeat(10_005),
        "]".repeat(10_005)
    );
    let err = AccountBlock::unmarshal_json(deep_unknown.as_bytes()).unwrap_err();
    assert!(err.to_string().contains("max depth"), "got: {err}");

    // Valid UTF-16 surrogate pair & escapes in an ignored unknown field + repeated keys, where the last one counts.
    let complex_valid = r#"{"version":null,"height":4,"nonce":"0000000000000000","unknown":"hi \uD83D\uDE80 \n\t\/\\","momentumAcknowledged":{"height":9},"momentumAcknowledged":{"hash":"0000000000000000000000000000000000000000000000000000000000000000"},"descendantBlocks":[{"height":7,"nonce":"0000000000000000"},{"height":99,"nonce":"0000000000000000"}],"descendantBlocks":[{"height":8,"nonce":"0000000000000000"}]}"#;
    let blk = AccountBlock::unmarshal_json(complex_valid.as_bytes()).unwrap();
    assert_eq!(blk.height, 4);
    assert_eq!(blk.momentum_acknowledged.height, 0);
    assert_eq!(blk.descendant_blocks.len(), 1);
    assert_eq!(blk.descendant_blocks[0].height, 8);

    // Top-level JSON null -> AccountBlockMarshal::default(), which fails root nonce check in AccountBlock::unmarshal_json.
    assert!(AccountBlockMarshal::unmarshal_json(b"null").is_ok());
    assert!(AccountBlock::unmarshal_json(b"null").is_err());

    // Iterative marshal_json on depth 10_000 on a 2 MiB thread stack never overflows.
    let handle = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let deep = account_block_chain(MAX_DESCENDANT_DEPTH);
            let json_bytes = deep.marshal_json().expect("depth 10_000 marshal_json");
            assert!(json_bytes.starts_with(b"{"));
            assert!(json_bytes.ends_with(b"}"));
        })
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn test_protobuf_and_rlp_malformed_bytes_never_panic() {
    let garbage_cases: &[&[u8]] = &[
        &[],
        &[0x00],
        &[0x80],
        &[0xc0],
        &[0xff],
        &[
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        ],
        &[0x22, 0x22, 0x0a, 0x20], // truncated proto
        &[0xf8, 0xff, 0x01, 0x02], // truncated RLP list
        &[0xc1, 0x80],
        &[0xc2, 0xc0, 0x80],
    ];
    for raw in garbage_cases {
        let _ = deserialize_account_block(raw);
        let _ = deserialize_momentum(raw);
        let _ = decode_account_block(raw);
        let _ = decode_momentum(raw);
        let _ = decode_detailed_momentum(raw);
        let _ = decode_detailed_momentums(raw);
        let mut s = *raw;
        let _ = Nonce::rlp_decode(&mut s);
    }

    // DetailedMomentum missing second element [Momentum] must fail.
    let m_rlp = encode_momentum(&Momentum::default());
    let mut one_elem = Vec::new();
    rlp::encode_list_header(m_rlp.len(), &mut one_elem);
    one_elem.extend_from_slice(&m_rlp);
    assert!(decode_detailed_momentum(&one_elem).is_err());

    // DetailedMomentum with extra 3rd element [Momentum, [], 0x01] must fail.
    let mut three_elem = Vec::new();
    rlp::encode_list_header(m_rlp.len() + 2, &mut three_elem);
    three_elem.extend_from_slice(&m_rlp);
    three_elem.push(0xc0); // empty AccountBlocks list
    three_elem.push(0x01); // extra 3rd element
    assert!(decode_detailed_momentum(&three_elem).is_err());

    // An amount of 2^256 (33 bytes) is refused by both decoders, as in go-zenon-v1.
    let mut wide_amt = AccountBlock {
        version: 1,
        amount: WireInt::from_be_unsigned(&[0xff; 32]),
        ..Default::default()
    };
    let valid_rlp = encode_account_block(&wide_amt).unwrap();
    assert_eq!(decode_account_block(&valid_rlp), Ok(wide_amt.clone()));
    assert!(decode_account_block(&with_amount_of_2_pow_256(&valid_rlp)).is_err());

    wide_amt.amount = WireInt::from_i512(I512::from_uint(U512_P256));
    let too_long = Err(NomError::AmountBytesTooLong);
    assert_eq!(de_proto_account_block(Some(&wide_amt.to_proto())), too_long);
    assert_eq!(
        deserialize_account_block(&wide_amt.to_proto().encode_to_vec()),
        too_long
    );
    let parent = AccountBlock {
        descendant_blocks: vec![wide_amt].into(),
        ..Default::default()
    };
    assert_eq!(
        deserialize_account_block(&parent.to_proto().encode_to_vec()),
        too_long
    );
}

/// go-zenon-v1 `DeserializeAccountBlockProto` checks the length of every amount, also of one that a
/// later amount replaces.
#[test]
fn a_later_amount_does_not_hide_one_of_33_bytes() {
    let block = AccountBlock {
        version: 1,
        amount: WireInt::from_be_unsigned(&[0xff; 32]),
        ..Default::default()
    };
    let bytes = block.serialize().unwrap();
    let after_an_amount_of = |len: u8| {
        let mut out = vec![0x52, len];
        out.extend_from_slice(&vec![0; len.into()]);
        out.extend_from_slice(&bytes);
        deserialize_account_block(&out)
    };
    assert_eq!(after_an_amount_of(32), Ok(block));
    assert_eq!(after_an_amount_of(33), Err(NomError::AmountBytesTooLong));
}

/// The RLP of a block whose amount is 2^256 - 1, with 2^256 in its place, which no block encodes to.
fn with_amount_of_2_pow_256(block_rlp: &[u8]) -> Vec<u8> {
    let mut widest = vec![0xa0];
    widest.extend_from_slice(&[0xff; 32]);
    let mut wide = vec![0xa1, 0x01];
    wide.extend_from_slice(&[0; 32]);
    let mut payload = rlp::decode_list_payload(&mut &*block_rlp).unwrap().to_vec();
    let at = payload.windows(33).position(|w| w == widest).unwrap();
    payload.splice(at..at + 33, wide);
    let mut out = Vec::new();
    rlp::encode_list_header(payload.len(), &mut out);
    out.extend_from_slice(&payload);
    out
}

/// go-zenon-v1 holds an amount in a `uint256.Int`, so it has no bytes for any other value, and its
/// decoders refuse them. Writing such a block would lose the sign or leave bytes nobody can read.
#[test]
fn encoding_refuses_an_amount_outside_256_bits() {
    let with_amount = |amount: WireInt| AccountBlock {
        version: 1,
        amount,
        ..Default::default()
    };
    let results = |block: &AccountBlock| {
        let blocks = std::slice::from_ref(block);
        let detailed = DetailedMomentum::new(Momentum::default(), blocks.to_vec());
        [
            ("protobuf", block.serialize().err()),
            ("rlp", encode_account_block(block).err()),
            ("rlp length", block.try_rlp_length().err()),
            ("rlp list", zenon_nom::encode_account_blocks(blocks).err()),
            ("detailed", encode_detailed_momentum(&detailed).err()),
        ]
    };

    let mut two_pow_256 = [0; 33];
    two_pow_256[0] = 1;
    for (amount, want) in [
        (WireInt::from_be_unsigned(&[0xff; 32]), None),
        (
            WireInt::from_be_unsigned(&two_pow_256),
            Some(NomError::AmountBytesTooLong),
        ),
        (WireInt::from_i64(-1), Some(NomError::NegativeAmount)),
        (
            WireInt::from_be_signed_mag(true, &two_pow_256),
            Some(NomError::NegativeAmount),
        ),
    ] {
        let leaf = with_amount(amount.clone());
        let parent = AccountBlock {
            descendant_blocks: vec![AccountBlock::default(), leaf.clone()].into(),
            ..with_amount(WireInt::ZERO)
        };
        for block in [leaf, parent] {
            for (form, got) in results(&block) {
                assert_eq!(got, want, "{form} of {}", amount.to_dec_string());
            }
        }
    }
}

/// go-zenon-v1 `DecodeUint256` refuses 33 bytes, and with them every block of the message. The
/// hashes are those of the bytes for which its `DecodeTxMsg` gave the results below.
#[test]
fn an_amount_over_256_bits_fails_the_whole_message() {
    let small = AccountBlock {
        version: 1,
        height: 7,
        ..Default::default()
    };
    let widest = AccountBlock {
        amount: WireInt::from_u256(U256::MAX),
        ..small.clone()
    };
    let [small, widest] = [&small, &widest].map(|b| encode_account_block(b).unwrap());
    let message = |second: Vec<u8>| {
        let blocks = [small.clone(), second].concat();
        let mut out = Vec::new();
        rlp::encode_list_header(blocks.len(), &mut out);
        out.extend_from_slice(&blocks);
        out
    };
    let too_large = message(with_amount_of_2_pow_256(&widest));
    let largest = message(widest);
    for (bytes, hash) in [
        (
            &largest,
            "89318c5b6333196964cbdfe43cb9e39c9f511e0d0115de5213ea6b9fd64a3e2a",
        ),
        (
            &too_large,
            "a98c0963fc1bbf63005d75f5c51ead5329188455dfcc99d7dc6dfe2669ef907f",
        ),
    ] {
        assert_eq!(Hash::new(bytes).to_string(), hash);
    }

    let amounts: Vec<_> = decode_account_blocks(&largest)
        .expect("2^256 - 1 fits")
        .into_iter()
        .map(|b| b.amount)
        .collect();
    assert_eq!(amounts, [WireInt::zero(), WireInt::from_u256(U256::MAX)]);
    assert_eq!(
        decode_account_blocks(&too_large),
        Err(NomError::RlpDecode(RlpError::IntegerOverflow.to_string()))
    );
}

// ---------------------------------------------------------------------------
// Adversarial review regression tests (#92.1, #92.2, #94.1, #94.2, #94.3, #94.4)
// ---------------------------------------------------------------------------

#[test]
fn test_deserialize_account_block_iterative_proto_deep_and_wire_semantics() {
    let handle = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let wrapper = valid_account_block_proto().encode_to_vec();
            let mut leaf_proto = valid_account_block_proto();
            leaf_proto.height = 99;
            let leaf = leaf_proto.encode_to_vec();

            // 1. Depths 150 and 500 (previously rejected at ~98 by prost's RECURSION_LIMIT=100).
            for depth in [150usize, 500usize] {
                let data = nest_descendant_proto(&wrapper, &leaf, depth);
                let ab = deserialize_account_block(&data)
                    .unwrap_or_else(|e| panic!("depth {depth} should decode: {e}"));
                let mut cur = &ab;
                for level in 0..depth {
                    assert_eq!(cur.height, 42, "depth {depth} level {level}");
                    assert_eq!(cur.descendant_blocks.len(), 1);
                    cur = &cur.descendant_blocks[0];
                }
                assert_eq!(cur.height, 99);
                assert!(cur.descendant_blocks.is_empty());
            }

            // 2. Exact Go `protowire.DefaultRecursionLimit = 10_000` message-frame budget (L1):
            // root (1) + 9_997 descendants (9_997) + HashHeightProto (1) + HashProto (1) = 10_000 frames -> OK.
            let max_proto_depth = MAX_DESCENDANT_DEPTH - 3; // 9_997
            let deep = account_block_chain(max_proto_depth);
            let wire = deep.serialize().expect("depth 9_997 serialize");
            let decoded =
                deserialize_account_block(&wire).expect("depth 9_997 deserialize_account_block");
            assert_eq!(decoded, deep);

            let wire_9997 = nest_descendant_proto(&wrapper, &leaf, max_proto_depth);
            let ab_9997 =
                deserialize_account_block(&wire_9997).expect("nest_descendant_proto 9_997");
            let mut cur = &ab_9997;
            for _ in 0..max_proto_depth {
                cur = &cur.descendant_blocks[0];
            }
            assert_eq!(cur.height, 99);

            // 3. Depth 9_998 (10_001 frames) and 10_001 rejected with ProtobufRecursionDepth
            // BEFORE de_proto_account_block runs.
            for over_depth in [max_proto_depth + 1, MAX_DESCENDANT_DEPTH + 1] {
                let over_wire = account_block_chain(over_depth)
                    .serialize()
                    .unwrap_or_else(|e| panic!("depth {over_depth} serialize: {e}"));
                let err = deserialize_account_block(&over_wire).unwrap_err();
                assert!(
                    matches!(err, NomError::ProtobufRecursionDepth(_)),
                    "expected ProtobufRecursionDepth at {over_depth}, got: {err:?}"
                );
                assert!(err.to_string().contains("recursion depth"));
                assert!(!err.to_string().contains("invalid descendant block"));
            }
            let wire_9998 = nest_descendant_proto(&wrapper, &leaf, max_proto_depth + 1);
            let err_9998 = deserialize_account_block(&wire_9998).unwrap_err();
            assert!(
                matches!(err_9998, NomError::ProtobufRecursionDepth(_)),
                "expected ProtobufRecursionDepth at nest 9_998, got: {err_9998:?}"
            );

            // 4. Proto3 merge/last-wins + unknown tag (incl. skipped tag 16 and groups).
            let mut base = valid_account_block_proto();
            base.height = 10;
            base.data = vec![1, 2];
            base.momentum_acknowledged = Some(HashHeightProto {
                hash: None,
                height: 77,
            });
            let mut wire = base.encode_to_vec();

            // Second chunk: overrides height (last-wins), overrides data (last-wins),
            // merges momentum_acknowledged.hash without clobbering height=77!
            let mut patch = AccountBlockProto::default();
            patch.height = 20;
            patch.data = vec![3, 4, 5];
            patch.momentum_acknowledged = Some(HashHeightProto {
                hash: Some(HashProto {
                    hash: vec![0x22; 32],
                }),
                height: 0,
            });
            wire.extend_from_slice(&patch.encode_to_vec());

            // Append skipped tag 16 with varint, 32-bit, 64-bit, bytes, and nested group.
            // Tag 16 varint (wire type 0): 16 << 3 = 128 -> varint [0x80, 0x01], value 42.
            encode_varint(16 << 3, &mut wire);
            encode_varint(42, &mut wire);
            // Tag 99 StartGroup (3) containing tag 100 32-bit (5) + tag 101 64-bit (1) + tag 102 bytes (2), then tag 99 EndGroup (4).
            encode_varint((99 << 3) | 3, &mut wire);
            encode_varint((100 << 3) | 5, &mut wire);
            wire.extend_from_slice(&[1, 2, 3, 4]);
            encode_varint((101 << 3) | 1, &mut wire);
            wire.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
            encode_varint((102 << 3) | 2, &mut wire);
            encode_varint(3, &mut wire);
            wire.extend_from_slice(&[9, 8, 7]);
            encode_varint((99 << 3) | 4, &mut wire);

            let merged = deserialize_account_block(&wire).expect("merged proto3 + unknown fields");
            assert_eq!(merged.height, 20);
            assert_eq!(merged.data, vec![3, 4, 5]);
            assert_eq!(merged.momentum_acknowledged.height, 77);
            assert_eq!(merged.momentum_acknowledged.hash, Hash([0x22; 32]));

            // 5. Unknown-group skip budget matches Go `protowire.ConsumeFieldValue` (R4):
            // 10_000 and 10_001 nested unknown groups ahead of a valid block PASS;
            // 10_002+ returns a generic ProtobufDecode error (NOT ProtobufRecursionDepth).
            for pass_groups in [MAX_DESCENDANT_DEPTH, MAX_DESCENDANT_DEPTH + 1] {
                let mut with_groups = Vec::with_capacity(pass_groups * 4 + wrapper.len());
                for _ in 0..pass_groups {
                    encode_varint((99 << 3) | 3, &mut with_groups);
                }
                for _ in 0..pass_groups {
                    encode_varint((99 << 3) | 4, &mut with_groups);
                }
                with_groups.extend_from_slice(&wrapper);
                let ok_ab = deserialize_account_block(&with_groups)
                    .unwrap_or_else(|e| panic!("{pass_groups} unknown groups should pass: {e}"));
                assert_eq!(ok_ab.height, 42);
            }

            let mut over_groups =
                Vec::with_capacity((MAX_DESCENDANT_DEPTH + 2) * 4 + wrapper.len());
            for _ in 0..(MAX_DESCENDANT_DEPTH + 2) {
                encode_varint((99 << 3) | 3, &mut over_groups);
            }
            for _ in 0..(MAX_DESCENDANT_DEPTH + 2) {
                encode_varint((99 << 3) | 4, &mut over_groups);
            }
            over_groups.extend_from_slice(&wrapper);
            let group_err = deserialize_account_block(&over_groups).unwrap_err();
            assert!(
                matches!(group_err, NomError::ProtobufDecode(_)),
                "expected generic ProtobufDecode on 10_002 unknown groups, got: {group_err:?}"
            );
            assert!(
                !group_err.to_string().contains("recursion"),
                "10_002 unknown groups must NOT be ProtobufRecursionDepth: {group_err}"
            );

            // 6. Submessage field whose length crosses the enclosing descendant boundary fails cleanly.
            // Outer has tag 13 len=3 containing tag 14 (data, bytes) with len=10, followed by 20 trailing bytes in outer.
            let mut crossing = wrapper.clone();
            crossing.push((13 << 3) | 2);
            encode_varint(3, &mut crossing);
            crossing.push((14 << 3) | 2);
            encode_varint(10, &mut crossing);
            crossing.push(0xaa);
            crossing.extend_from_slice(&[0xbb; 20]);
            let cross_err = deserialize_account_block(&crossing).unwrap_err();
            assert!(
                matches!(cross_err, NomError::ProtobufDecode(_)),
                "expected ProtobufDecode on boundary-crossing field, got: {cross_err:?}"
            );
        })
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn test_json_go_parity_repeated_ma_byte_arrays_and_detailed_momentum_null() {
    // 1. A repeated "momentumAcknowledged" replaces the first one, as null does.
    let hash_hex = "11".repeat(32);
    let want_hash = Hash::from_hex(&hash_hex).unwrap();
    for (second, want) in [
        (
            format!(r#"{{"hash":"{hash_hex}"}}"#),
            HashHeight::new(want_hash, 0),
        ),
        ("null".to_owned(), HashHeight::ZERO),
    ] {
        let json = format!(
            r#"{{"nonce":"0000000000000000","momentumAcknowledged":{{"height":5}},"momentumAcknowledged":{second}}}"#
        );
        for blk in [
            AccountBlock::unmarshal_json(json.as_bytes()).unwrap(),
            serde_json::from_str(&json).unwrap(),
        ] {
            assert_eq!(blk.momentum_acknowledged, want, "{second}");
        }
    }
    // Keys in another letter case are repeated keys too, also in a serde_json::Value.
    let value = serde_json::json!({
        "nonce": "0000000000000000",
        "MOMENTUMACKNOWLEDGED": { "height": 5 },
        "momentumAcknowledged": { "hash": hash_hex },
    });
    let blk: AccountBlock = serde_json::from_value(value).unwrap();
    assert_eq!(blk.momentum_acknowledged, HashHeight::new(want_hash, 0));

    // 2. data, publicKey and signature are Base64 text or null, never a JSON array.
    for field in ["data", "publicKey", "signature"] {
        for bad in ["[]", "[1,2,3]", "[256]", "[null]", "{}", "1"] {
            let ab_bad = format!(r#"{{"nonce":"0000000000000000","{field}":{bad}}}"#);
            assert!(AccountBlock::unmarshal_json(ab_bad.as_bytes()).is_err());
            assert!(serde_json::from_str::<AccountBlock>(&ab_bad).is_err());
            let mom_bad = format!(r#"{{"{field}":{bad}}}"#);
            assert!(Momentum::unmarshal_json(mom_bad.as_bytes()).is_err());
            assert!(serde_json::from_str::<Momentum>(&mom_bad).is_err());
        }
    }

    // 3. DetailedMomentum: null is the empty one, a repeated "momentum" replaces the first.
    let dm_null: DetailedMomentum = serde_json::from_str("null").unwrap();
    assert_eq!(dm_null, DetailedMomentum::default());

    let dm_repeated: DetailedMomentum =
        serde_json::from_str(r#"{"momentum":{"height":5},"momentum":{"version":2}}"#).unwrap();
    assert_eq!(dm_repeated.momentum.height, 0);
    assert_eq!(dm_repeated.momentum.version, 2);

    let dm_reset: DetailedMomentum =
        serde_json::from_str(r#"{"momentum":{"height":5},"momentum":null}"#).unwrap();
    assert_eq!(dm_reset.momentum, Momentum::default());
}

#[test]
fn test_de_proto_account_block_error_stack_safety_at_10k_and_10k1() {
    let handle = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            // 1. Malformed leaf at depth 10_000 -> flat InvalidDescendantPath (no stack overflow).
            let mut bad_leaf = valid_account_block_proto();
            bad_leaf.nonce = vec![0u8; 3];
            let mut pb = bad_leaf;
            for _ in 0..MAX_DESCENDANT_DEPTH {
                let mut parent = valid_account_block_proto();
                parent.descendant_blocks.push(pb);
                pb = parent;
            }
            let err = de_proto_account_block(Some(&pb)).unwrap_err();
            match &err {
                NomError::InvalidDescendantPath { path, .. } => {
                    assert_eq!(path.len(), MAX_DESCENDANT_DEPTH);
                }
                other => panic!("expected InvalidDescendantPath, got: {other:?}"),
            }
            let msg = err.to_string();
            assert!(
                msg.len() <= 1024,
                "elided message too long: {} bytes",
                msg.len()
            );
            assert!(msg.contains("more levels"), "got: {msg}");
            assert!(msg.contains("invalid nonce"), "got: {msg}");
            let cloned = err.clone();
            assert_eq!(cloned, err);
            let dbg = format!("{err:?}");
            assert!(dbg.contains("InvalidDescendantPath"));
            drop(cloned);
            drop(err);

            // 2. Depth 10_001 -> InvalidDescendantPath wrapping DescendantDepthExceeded (no stack overflow).
            let mut valid_deep = valid_account_block_proto();
            for _ in 0..(MAX_DESCENDANT_DEPTH + 1) {
                let mut parent = valid_account_block_proto();
                parent.descendant_blocks.push(valid_deep);
                valid_deep = parent;
            }
            let depth_err = de_proto_account_block(Some(&valid_deep)).unwrap_err();
            match &depth_err {
                NomError::InvalidDescendantPath { path, source } => {
                    assert_eq!(path.len(), MAX_DESCENDANT_DEPTH + 1);
                    assert_eq!(
                        **source,
                        NomError::DescendantDepthExceeded {
                            max: MAX_DESCENDANT_DEPTH
                        }
                    );
                }
                other => panic!("expected InvalidDescendantPath, got: {other:?}"),
            }
            let msg = depth_err.to_string();
            assert!(msg.len() <= 1024);
            assert!(msg.contains("nom: descendant block depth exceeds 10000"));
            assert_eq!(depth_err.clone(), depth_err);
            let _ = format!("{depth_err:?}");
            drop(depth_err);
            drop(valid_deep);
            drop(pb);
        })
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn test_account_block_proto_iterative_ops_at_max_depth_on_2mb_stack() {
    let handle = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let deep = account_block_chain(MAX_DESCENDANT_DEPTH);
            let proto = deep.to_proto();
            let roundtrip =
                de_proto_account_block(Some(&proto)).expect("de_proto_account_block at 10_000");
            assert_eq!(roundtrip, deep);

            let cloned = proto.clone();
            assert_eq!(cloned, proto);

            let encoded_proto = proto.encode_to_vec();
            let encoded_block = deep.serialize().unwrap();
            assert_eq!(encoded_proto, encoded_block);

            // AccountBlockProto::decode enforces Go's 10_000-frame budget (9_997 descendants with HashHeightProto -> HashProto).
            let proto_9997 = account_block_chain(MAX_DESCENDANT_DEPTH - 3).to_proto();
            let encoded_9997 = proto_9997.encode_to_vec();
            let decoded_proto = AccountBlockProto::decode(encoded_9997.as_slice())
                .expect("AccountBlockProto::decode at 9_997");
            assert_eq!(decoded_proto, proto_9997);

            let dbg = format!("{proto:?}");
            assert!(dbg.starts_with("AccountBlockProto {"));

            let mut cleared = decoded_proto;
            cleared.clear();
            assert!(cleared.descendant_blocks.is_empty());

            drop(proto_9997);
            drop(cloned);
            drop(proto);
        })
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn test_debug_formatting_iterative_at_max_depth_on_2mb_stack() {
    let handle = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let deep = account_block_chain(MAX_DESCENDANT_DEPTH);
            let dbg_block = format!("{deep:?}");
            assert!(dbg_block.starts_with("AccountBlock {"));
            let dbg_pretty = format!("{deep:#?}");
            assert!(dbg_pretty.starts_with("AccountBlock {"));
            let dbg_desc = format!("{:?}", deep.descendant_blocks);
            assert!(dbg_desc.starts_with("DescendantBlocks(["));

            let deep_marshal = deep.to_nom_marshal_json();
            let dbg_marshal = format!("{deep_marshal:?}");
            assert!(dbg_marshal.starts_with("AccountBlockMarshal {"));
            let dbg_marshal_desc = format!("{:?}", deep_marshal.descendant_blocks);
            assert!(dbg_marshal_desc.starts_with("DescendantBlockMarshals(["));
        })
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn test_serde_recursion_depth_guard_on_2mb_stack() {
    let handle = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            // 1. At exact MAX_SERDE_RECURSION_DEPTH (64), serde Serialize & from_value succeed.
            let at_limit = account_block_chain(MAX_SERDE_RECURSION_DEPTH);
            let serde_bytes =
                serde_json::to_vec(&at_limit).expect("depth 64 serde_json::to_vec succeeds");
            assert_eq!(serde_bytes, at_limit.marshal_json().unwrap());

            let at_limit_marshal = at_limit.to_nom_marshal_json();
            assert_eq!(serde_json::to_vec(&at_limit_marshal).unwrap(), serde_bytes);

            let at_limit_val =
                serde_json::to_value(&at_limit).expect("depth 64 serde_json::to_value succeeds");
            let decoded_ok: AccountBlock = serde_json::from_value(at_limit_val)
                .expect("depth 64 serde_json::from_value succeeds");
            assert_eq!(decoded_ok, at_limit);

            // 2. At depth 65 and depth 10_000, recursive serde::Serialize returns Err cleanly (no overflow).
            for depth in [MAX_SERDE_RECURSION_DEPTH + 1, MAX_DESCENDANT_DEPTH] {
                let deep = account_block_chain(depth);
                let err = serde_json::to_vec(&deep).unwrap_err();
                assert!(
                    err.to_string().contains("recursion depth"),
                    "depth {depth}: got {err}"
                );
                let err_val = serde_json::to_value(&deep).unwrap_err();
                assert!(err_val.to_string().contains("recursion depth"));

                let deep_marshal = deep.to_nom_marshal_json();
                let err_m = serde_json::to_vec(&deep_marshal).unwrap_err();
                assert!(err_m.to_string().contains("recursion depth"));

                let err_dm_list = serde_json::to_vec(&deep_marshal.descendant_blocks).unwrap_err();
                assert!(err_dm_list.to_string().contains("recursion depth"));

                let dm = DetailedMomentum::new(Momentum::default(), vec![deep]);
                let err_dm = serde_json::to_vec(&dm).unwrap_err();
                assert!(err_dm.to_string().contains("recursion depth"));
            }

            // 3. serde_json::from_value (which enforces no recursion limit) rejected cleanly at depth 65 & 200.
            for depth in [MAX_SERDE_RECURSION_DEPTH + 1, 200usize] {
                let mut val = serde_json::json!({"height": 1, "nonce": "0000000000000000"});
                for _ in 0..depth {
                    val = serde_json::json!({
                        "height": 1,
                        "nonce": "0000000000000000",
                        "descendantBlocks": [val]
                    });
                }
                let err_val = serde_json::from_value::<AccountBlock>(val).unwrap_err();
                assert!(
                    err_val.to_string().contains("recursion depth"),
                    "from_value depth {depth}: got {err_val}"
                );
            }
        })
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn test_protobuf_mismatched_wire_type_skipped_as_unknown() {
    let mut base = valid_account_block_proto();
    base.version = 5;
    base.data = vec![0xaa, 0xbb];
    let want_hash = base.hash.as_ref().unwrap().hash.clone();
    let mut wire = base.encode_to_vec();

    // Known tag 1 (version, expects Varint) with LengthDelimited (2) -> skipped.
    encode_varint((1 << 3) | 2, &mut wire);
    encode_varint(3, &mut wire);
    wire.extend_from_slice(b"abc");
    // Known tag 4 (hash, expects LengthDelimited) with Varint (0) -> skipped.
    encode_varint(4 << 3, &mut wire);
    encode_varint(12345, &mut wire);
    // Known tag 13 (descendantBlocks, expects LengthDelimited) with 64-bit (1) -> skipped.
    encode_varint((13 << 3) | 1, &mut wire);
    wire.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
    // Known tag 14 (data, expects LengthDelimited) with 32-bit (5) -> skipped.
    encode_varint((14 << 3) | 5, &mut wire);
    wire.extend_from_slice(&[9, 8, 7, 6]);
    // Known tag 7 (momentumAcknowledged) containing mismatched inner tags:
    // inner tag 1 (hash, expects LengthDelimited) with Varint, and inner tag 2 (height, expects Varint) with LengthDelimited.
    let mut inner_ma = Vec::new();
    encode_varint(1 << 3, &mut inner_ma);
    encode_varint(999, &mut inner_ma);
    encode_varint((2 << 3) | 2, &mut inner_ma);
    encode_varint(2, &mut inner_ma);
    inner_ma.extend_from_slice(b"hi");
    encode_varint((7 << 3) | 2, &mut wire);
    encode_varint(inner_ma.len() as u64, &mut wire);
    wire.extend_from_slice(&inner_ma);

    let ab = deserialize_account_block(&wire)
        .expect("mismatched wire types on known tags must be skipped as unknown fields");
    assert_eq!(ab.version, 5);
    assert_eq!(ab.hash.bytes(), want_hash.as_slice());
    assert_eq!(ab.data, vec![0xaa, 0xbb]);
    assert!(ab.descendant_blocks.is_empty());
    assert_eq!(ab.momentum_acknowledged.height, 1);

    // Truncated payload on a mismatched wire type still returns a decode error.
    let mut truncated = base.encode_to_vec();
    encode_varint((1 << 3) | 5, &mut truncated); // 32-bit needs 4 bytes
    truncated.extend_from_slice(&[1, 2]);
    assert!(matches!(
        deserialize_account_block(&truncated).unwrap_err(),
        NomError::ProtobufDecode(_)
    ));
}

#[test]
fn test_json_unicode_simple_case_folding_parity() {
    // U+212A (Kelvin K) and U+017F (long s) do not name a field of an AccountBlock, HashHeight or
    // Momentum, whose decoders fold ASCII letters only.
    let hash_hex = "ab".repeat(32);
    let ab_json = format!(
        r#"{{"ver\u017fion":2,"bloc\u212aType":7,"nonce":"0000000000000000","momentumAcknowledged":{{"ha\u017fh":"{hash_hex}","HEIGHT":9}},"de\u017fcendantBlocks":[{{"height":3}}]}}"#
    );
    let ab_iter = AccountBlock::unmarshal_json(ab_json.as_bytes()).unwrap();
    let ab_serde: AccountBlock = serde_json::from_str(&ab_json).unwrap();
    for blk in [&ab_iter, &ab_serde] {
        assert_eq!(blk.version, 0);
        assert_eq!(blk.block_type, 0);
        assert_eq!(blk.momentum_acknowledged, HashHeight::new(Hash::ZERO, 9));
        assert!(blk.descendant_blocks.is_empty());
    }

    let mom_json = r#"{"ver\u017fion":2,"nextWor\u212aPrice":555,"HEIGHT":11}"#;
    let mom: Momentum = serde_json::from_str(mom_json).unwrap();
    assert_eq!(mom.version, 0);
    assert_eq!(mom.next_work_price, 0);
    assert_eq!(mom.height, 11);

    // Go's encoding/json reads the DetailedMomentum itself, and folds them.
    let dm_json = r#"{"momentum":{"version":2},"bloc\u212a\u017f":[{"height":4,"nonce":"0000000000000000"}]}"#;
    let dm: DetailedMomentum = serde_json::from_str(dm_json).unwrap();
    assert_eq!(dm.momentum.version, 2);
    assert_eq!(dm.account_blocks.len(), 1);
    assert_eq!(dm.account_blocks[0].height, 4);
}

#[test]
fn test_json_invalid_utf8_substituted_with_replacement_char() {
    // 1. Invalid UTF-8 bytes in unknown value, unknown key, and after escapes do not fail decode.
    let mut raw = Vec::new();
    raw.extend_from_slice(br#"{"nonce":"0000000000000000","bad"#);
    raw.extend_from_slice(&[0xff, 0xfe]);
    raw.extend_from_slice(br#"":"x"#);
    raw.extend_from_slice(&[0x80]);
    raw.extend_from_slice(br#"","escaped":"a"#);
    raw.extend_from_slice(&[0xff, 0xfe]);
    raw.extend_from_slice(br#"\nb"#);
    raw.extend_from_slice(&[0xe2, 0x82]); // truncated 3-byte UTF-8 sequence
    raw.extend_from_slice(br#"c","height":12}"#);

    let ab = AccountBlock::unmarshal_json(&raw)
        .expect("invalid UTF-8 inside JSON strings must be coerced with U+FFFD like Go");
    assert_eq!(ab.height, 12);

    // 2. In a string field they are replaced as well, so the amount is refused as an amount.
    let mut raw_amount = Vec::new();
    raw_amount.extend_from_slice(br#"{"amount":"a"#);
    raw_amount.extend_from_slice(&[0xff, 0xfe]);
    raw_amount.extend_from_slice(br#"\nb"#);
    raw_amount.extend_from_slice(&[0xe2, 0x82]);
    raw_amount.extend_from_slice(br#"c"}"#);
    assert_eq!(
        AccountBlockMarshal::unmarshal_json(&raw_amount).unwrap_err(),
        NomError::InvalidAmount
    );

    // Also test fast path (no escapes) with invalid UTF-8.
    let mut raw_fast = Vec::new();
    raw_fast.extend_from_slice(br#"{"amount":"p"#);
    raw_fast.extend_from_slice(&[0xe2, 0x82]);
    raw_fast.extend_from_slice(br#"q"}"#);
    assert_eq!(
        AccountBlockMarshal::unmarshal_json(&raw_fast).unwrap_err(),
        NomError::InvalidAmount
    );
}

#[test]
fn test_deserialize_momentum_mismatched_wire_types_and_deep_unknown_groups() {
    let pb = valid_momentum_proto_with_content(2);
    let base_wire = pb.encode_to_vec();

    // 1. Mismatched wire types on known MomentumProto tags (1, 3, 5 = `2a 00`, 7, 8) + inside content header.
    let mut wire = base_wire.clone();
    // Tag 5 (height, expects Varint) with LengthDelimited len 0 -> exact bytes `[0x2a, 0x00]`.
    wire.extend_from_slice(&[0x2a, 0x00]);
    // Tag 1 (version, expects Varint) with LengthDelimited bytes.
    encode_varint((1 << 3) | 2, &mut wire);
    encode_varint(3, &mut wire);
    wire.extend_from_slice(b"xyz");
    // Tag 3 (hash, expects LengthDelimited) with Varint.
    encode_varint(3 << 3, &mut wire);
    encode_varint(999, &mut wire);
    // Tag 7 (data, expects LengthDelimited) with 32-bit.
    encode_varint((7 << 3) | 5, &mut wire);
    wire.extend_from_slice(&[1, 2, 3, 4]);
    // Tag 8 (content, expects LengthDelimited) with 64-bit.
    encode_varint((8 << 3) | 1, &mut wire);
    wire.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);

    let m = deserialize_momentum(&wire)
        .expect("MomentumProto must skip mismatched wire types on known tags");
    assert_eq!(m.version, 1);
    assert_eq!(m.height, 42);
    assert_eq!(m.content.len(), 2);

    // 2. 150 nested unknown groups (exceeding prost's 100-depth limit) + 10_001 pass, 10_002 rejects cleanly.
    let handle = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            for depth in [150usize, MAX_DESCENDANT_DEPTH, MAX_DESCENDANT_DEPTH + 1] {
                let mut g = Vec::with_capacity(depth * 4 + base_wire.len());
                for _ in 0..depth {
                    encode_varint((77 << 3) | 3, &mut g);
                }
                for _ in 0..depth {
                    encode_varint((77 << 3) | 4, &mut g);
                }
                g.extend_from_slice(&base_wire);
                let decoded = deserialize_momentum(&g)
                    .unwrap_or_else(|e| panic!("Momentum with {depth} unknown groups failed: {e}"));
                assert_eq!(decoded.height, 42);
                assert_eq!(decoded.content.len(), 2);
            }

            // 10_002 nested unknown groups rejected with generic ProtobufDecode (NOT ProtobufRecursionDepth).
            let mut over = Vec::with_capacity((MAX_DESCENDANT_DEPTH + 2) * 4 + base_wire.len());
            for _ in 0..(MAX_DESCENDANT_DEPTH + 2) {
                encode_varint((77 << 3) | 3, &mut over);
            }
            for _ in 0..(MAX_DESCENDANT_DEPTH + 2) {
                encode_varint((77 << 3) | 4, &mut over);
            }
            over.extend_from_slice(&base_wire);
            let err = deserialize_momentum(&over).unwrap_err();
            assert!(
                matches!(err, NomError::ProtobufDecode(_)),
                "expected generic ProtobufDecode on 10_002 groups, got: {err:?}"
            );
            assert!(!err.to_string().contains("recursion"));
        })
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn test_momentum_and_detailed_momentum_unmarshal_json_invalid_utf8_and_lone_surrogates() {
    // 1. Momentum::unmarshal_json handles invalid UTF-8 bytes, lone UTF-16 surrogates,
    // and content headers.
    let mut mom_raw = Vec::new();
    mom_raw.extend_from_slice(br#"{"version":2,"nextWorkPrice":777,"height":15,"bad"#);
    mom_raw.extend_from_slice(&[0xff, 0xfe]);
    mom_raw.extend_from_slice(br#"":"raw"#);
    mom_raw.extend_from_slice(&[0xe2, 0x82]);
    mom_raw.extend_from_slice(
        br#"\uD800lone\uDC00","data":"AQID","content":[{"height":9,"unknown":"\uD83D"}]}"#,
    );

    let mom = Momentum::unmarshal_json(&mom_raw)
        .expect("Momentum::unmarshal_json must coerce invalid UTF-8 & lone surrogates");
    assert_eq!(mom.version, 2);
    assert_eq!(mom.next_work_price, 777);
    assert_eq!(mom.height, 15);
    assert_eq!(mom.data, vec![1, 2, 3]);
    assert_eq!(mom.content.len(), 1);
    assert_eq!(mom.content[0].hash_height.height, 9);

    // Top-level null -> default.
    assert_eq!(
        Momentum::unmarshal_json(b"null").unwrap(),
        Momentum::default()
    );

    // 2. DetailedMomentum::unmarshal_json handles invalid UTF-8 bytes, lone UTF-16 surrogates,
    // a repeated "momentum", Unicode case folding, and deep account blocks.
    let mut dm_raw = Vec::new();
    dm_raw.extend_from_slice(br#"{"momentum":{"height":21,"bad":"#);
    dm_raw.extend_from_slice(br#""\uD800"#);
    dm_raw.extend_from_slice(&[0xff]);
    dm_raw.extend_from_slice(
        br#""},"momentum":{"version":2},"bloc\u212a\u017f":[{"height":33,"nonce":"0000000000000000","extra":"\uDC00"#,
    );
    dm_raw.extend_from_slice(&[0xfe, 0x80]);
    dm_raw.extend_from_slice(br#"","data":"CQgH"}]}"#);

    let dm = DetailedMomentum::unmarshal_json(&dm_raw)
        .expect("DetailedMomentum::unmarshal_json must coerce invalid UTF-8 & lone surrogates");
    assert_eq!(dm.momentum.version, 2);
    assert_eq!(dm.momentum.height, 0);
    assert_eq!(dm.account_blocks.len(), 1);
    assert_eq!(dm.account_blocks[0].height, 33);
    assert_eq!(dm.account_blocks[0].data, vec![9, 8, 7]);

    // Top-level null -> default.
    assert_eq!(
        DetailedMomentum::unmarshal_json(b"null").unwrap(),
        DetailedMomentum::default()
    );
}

#[test]
fn test_protobuf_unknown_group_wide_field_numbers_vs_top_level() {
    let valid_ab = valid_account_block_proto().encode_to_vec();
    let valid_mom = valid_momentum_proto_with_content(1).encode_to_vec();

    // 1. Field 2^29 inside skipped unknown group -> ACCEPTED.
    let group_2_29 = decode_hex("0b8080808010010c").unwrap();
    // 2. Field 2^31 - 1 (i32::MAX) inside skipped unknown group -> ACCEPTED.
    let group_i32_max = decode_hex("0bf8ffffff3f010c").unwrap();
    // 3. Field 2^31 inside skipped unknown group -> REJECTED.
    let group_2_31 = decode_hex("0b8080808040010c").unwrap();
    // 4. Field 2^29 at top level -> REJECTED.
    let top_2_29 = decode_hex("808080801001").unwrap();

    for (name, suffix) in [
        ("group_2_29", &group_2_29),
        ("group_i32_max", &group_i32_max),
    ] {
        let mut ab_wire = valid_ab.clone();
        ab_wire.extend_from_slice(suffix);
        let ab = deserialize_account_block(&ab_wire)
            .unwrap_or_else(|e| panic!("AccountBlock {name} should accept: {e}"));
        assert_eq!(ab.height, 42);

        let mut mom_wire = valid_mom.clone();
        mom_wire.extend_from_slice(suffix);
        let mom = deserialize_momentum(&mom_wire)
            .unwrap_or_else(|e| panic!("Momentum {name} should accept: {e}"));
        assert_eq!(mom.height, 42);
    }

    for (name, suffix) in [("group_2_31", &group_2_31), ("top_2_29", &top_2_29)] {
        let mut ab_wire = valid_ab.clone();
        ab_wire.extend_from_slice(suffix);
        let ab_err = deserialize_account_block(&ab_wire)
            .expect_err(&format!("AccountBlock {name} must reject"));
        assert!(matches!(ab_err, NomError::ProtobufDecode(_)));

        let mut mom_wire = valid_mom.clone();
        mom_wire.extend_from_slice(suffix);
        let mom_err =
            deserialize_momentum(&mom_wire).expect_err(&format!("Momentum {name} must reject"));
        assert!(matches!(mom_err, NomError::ProtobufDecode(_)));
    }
}

#[test]
fn test_de_proto_momentum_error_precedence() {
    // Go `chain/nom/momentum.go:197-212` decodes fields strictly in order:
    // `hash -> previous_hash -> changes_hash -> content`.
    let valid = valid_momentum_proto_with_content(1);
    let bad_hash = Some(HashProto {
        hash: vec![1, 2, 3],
    });
    let bad_content = vec![AccountHeaderProto::default()];

    // 1. All four invalid -> "invalid hash".
    let mut pb = MomentumProto {
        hash: bad_hash.clone(),
        previous_hash: bad_hash.clone(),
        changes_hash: bad_hash.clone(),
        content: bad_content.clone(),
        ..valid.clone()
    };
    let err = de_proto_momentum(Some(&pb)).unwrap_err().to_string();
    assert!(
        err.starts_with("invalid hash:"),
        "expected hash error first, got: {err}"
    );

    // 2. Valid hash, invalid previous_hash + changes_hash + content -> "invalid previous hash".
    pb.hash = valid.hash.clone();
    let err = de_proto_momentum(Some(&pb)).unwrap_err().to_string();
    assert!(
        err.starts_with("invalid previous hash:"),
        "expected previous hash error second, got: {err}"
    );

    // 3. Valid hash + previous_hash, BOTH invalid changes_hash [1,2,3] AND invalid content ->
    // MUST report "invalid changes hash" BEFORE inspecting content.
    pb.previous_hash = valid.previous_hash.clone();
    let err = de_proto_momentum(Some(&pb)).unwrap_err().to_string();
    assert!(
        err.starts_with("invalid changes hash:"),
        "expected changes hash error before content, got: {err}"
    );

    // 4. Valid hash + previous_hash + changes_hash, invalid content -> "invalid content".
    pb.changes_hash = valid.changes_hash.clone();
    let err = de_proto_momentum(Some(&pb)).unwrap_err().to_string();
    assert!(
        err.starts_with("invalid content:"),
        "expected content error fourth, got: {err}"
    );

    // 5. All valid -> Ok.
    pb.content = valid.content.clone();
    assert!(de_proto_momentum(Some(&pb)).is_ok());
}
