//! Unit tests for `DetailedMomentum` RLP decode safety (`handler_decode_test.go`),
//! streaming RLP `gather_blocks_for_reply` (`handler_getblocks_test.go`), and
//! soft-limit boundary behavior (`handler_gather_near_limit_test.go`).

use std::sync::Arc;

use alloy_rlp::Encodable;
use zenon_common::types::Hash;
use zenon_nom::{
    decode_detailed_momentum, decode_detailed_momentums, encode_detailed_momentum,
    encode_detailed_momentums, DetailedMomentum, Momentum,
};

use crate::handler::{gather_blocks_for_reply, RlpListStream};
use crate::protocol::{
    MAX_BLOCKS_REQUEST, MAX_DETAILED_MOMENTUM_WIRE_SIZE, PROTOCOL_MAX_MSG_SIZE, SOFT_RESPONSE_LIMIT,
};

fn hash_hex(s: &str) -> Hash {
    Hash::from_hex(s).expect("valid hex hash")
}

fn unknown_hashes(n: usize) -> Vec<Hash> {
    (0..n)
        .map(|i| {
            let mut b = [0u8; 32];
            b[0] = (i & 0xff) as u8;
            b[1] = ((i >> 8) & 0xff) as u8;
            b[2] = ((i >> 16) & 0xff) as u8;
            b[3] = 0x99;
            Hash::from_bytes(&b).unwrap()
        })
        .collect()
}

fn make_test_momentum(hash: Hash) -> Arc<DetailedMomentum> {
    let m = Momentum {
        hash,
        height: 2,
        ..Default::default()
    };
    Arc::new(DetailedMomentum::new(m, Vec::new()))
}

fn make_large_momentum(hash: Hash, data_len: usize) -> Arc<DetailedMomentum> {
    let m = Momentum {
        hash,
        height: 2,
        data: vec![0u8; data_len],
        ..Default::default()
    };
    Arc::new(DetailedMomentum::new(m, Vec::new()))
}

fn encode_hash_list(hashes: &[Hash]) -> Vec<u8> {
    let list = hashes.to_vec();
    let mut buf = Vec::with_capacity(list.length());
    list.encode(&mut buf);
    buf
}

// --- handler_decode_test.go --------------------------------------------------

/// `TestDecodeDetailedMomentum_NeverNilWithoutError`: every malformed payload
/// must be rejected with an error.
///
/// Note: Go's `TestDecodeDetailedMomentum_NilTagIsWhatEnablesNil` tests
/// Go-specific RLP reflection behavior (`rlp:"nil"` struct tags on pointer
/// fields); in Rust `DetailedMomentum.momentum` is a non-optional value
/// (`Momentum`), so nil-pointer decoding is structurally impossible.
#[test]
fn decode_detailed_momentum_malformed_payloads_rejected() {
    let cases: [(&str, &[u8]); 6] = [
        ("empty string", &[0x80]),
        ("empty list", &[0xC0]),
        ("list holding an empty string", &[0xC1, 0x80]),
        ("list holding an empty list", &[0xC1, 0xC0]),
        ("two empty lists", &[0xC2, 0xC0, 0xC0]),
        ("nested empty lists", &[0xC3, 0xC2, 0xC0, 0xC0]),
    ];

    for (name, payload) in cases {
        assert!(
            decode_detailed_momentum(payload).is_err(),
            "{name}: single DetailedMomentum decoded without error"
        );
        // `0xC0` is an empty batch `[]` which validly decodes to 0 elements;
        // every other payload must either fail or contain only complete items.
        if let Ok(batch) = decode_detailed_momentums(payload) {
            assert!(
                batch.is_empty(),
                "{name}: batch decoded unexpected incomplete items: {}",
                batch.len()
            );
        }
    }
}

/// `TestDecodeDetailedMomentum_ValidRoundTrip`.
#[test]
fn decode_detailed_momentum_valid_round_trip() {
    let m7 = Momentum {
        height: 7,
        ..Default::default()
    };
    let m8 = Momentum {
        height: 8,
        ..Default::default()
    };
    let original = vec![
        DetailedMomentum::new(m7, Vec::new()),
        DetailedMomentum::new(m8, Vec::new()),
    ];

    let encoded = encode_detailed_momentums(&original).expect("encode");
    let decoded = decode_detailed_momentums(&encoded).expect("decode");
    assert_eq!(decoded.len(), original.len());
    for (i, elem) in decoded.iter().enumerate() {
        assert_eq!(elem.momentum.height, original[i].momentum.height);
    }
}

// --- handler_gather_near_limit_test.go ---------------------------------------

/// `TestGatherBlocks_NearSoftLimit`.
#[tokio::test]
async fn gather_blocks_near_soft_limit() {
    const NUM_BLOCKS: usize = 5;
    let probe_m = Momentum {
        height: 2,
        ..Default::default()
    };
    let probe = DetailedMomentum::new(probe_m, Vec::new());
    let overhead = encode_detailed_momentum(&probe)
        .expect("encode probe")
        .len();
    let per_block_data = SOFT_RESPONSE_LIMIT / (NUM_BLOCKS - 1) - overhead - 100;

    let mut blocks = Vec::with_capacity(NUM_BLOCKS);
    let mut hashes = Vec::with_capacity(NUM_BLOCKS);
    for i in 0..NUM_BLOCKS {
        let h = Hash::new(&[
            b'b',
            b'l',
            b'k',
            (i >> 24) as u8,
            (i >> 16) as u8,
            (i >> 8) as u8,
            i as u8,
        ]);
        hashes.push(h);
        let m = Momentum {
            hash: h,
            height: (i + 2) as u64,
            data: vec![0u8; per_block_data],
            ..Default::default()
        };
        blocks.push(Arc::new(DetailedMomentum::new(m, Vec::new())));
    }

    let sizes: Vec<usize> = blocks
        .iter()
        .map(|b| encode_detailed_momentum(b).unwrap().len())
        .collect();
    let total_size: usize = sizes.iter().sum();
    let fit_size: usize = total_size - sizes[NUM_BLOCKS - 1];
    assert!(
        fit_size < SOFT_RESPONSE_LIMIT,
        "fit fixture must be under limit"
    );
    assert!(
        total_size > SOFT_RESPONSE_LIMIT,
        "full fixture must exceed limit"
    );

    // Case 1: first (NUM_BLOCKS - 1) blocks — all returned.
    let raw1 = encode_hash_list(&hashes[..NUM_BLOCKS - 1]);
    let mut stream1 = RlpListStream::open(&raw1, raw1.len()).unwrap();
    let (got1, hash_count1, err1) = gather_blocks_for_reply(&mut stream1, |h| {
        blocks[..NUM_BLOCKS - 1]
            .iter()
            .find(|b| b.momentum.hash == h)
            .cloned()
    })
    .await;
    assert!(err1.is_none(), "fit case err: {err1:?}");
    assert_eq!(got1.len(), NUM_BLOCKS - 1);
    assert_eq!(hash_count1, NUM_BLOCKS - 1);
    let reply_size1: usize = got1
        .iter()
        .map(|b| encode_detailed_momentum(b).unwrap().len())
        .sum();
    assert!(reply_size1 <= SOFT_RESPONSE_LIMIT);

    // Case 2: all NUM_BLOCKS + trailing sentinel — sentinel must NOT be looked up.
    let sentinel = Hash::new(&[b's', b'e', b'n', b't', 0, 0, 0, 0]);
    let mut all_hashes = hashes.clone();
    all_hashes.push(sentinel);
    let raw2 = encode_hash_list(&all_hashes);
    let mut stream2 = RlpListStream::open(&raw2, raw2.len()).unwrap();
    let mut sentinel_looked_up = false;
    let (got2, hash_count2, err2) = gather_blocks_for_reply(&mut stream2, |h| {
        if h == sentinel {
            sentinel_looked_up = true;
            return None;
        }
        blocks.iter().find(|b| b.momentum.hash == h).cloned()
    })
    .await;
    assert!(err2.is_none(), "overflow case err: {err2:?}");
    assert!(
        !sentinel_looked_up,
        "sentinel hash was looked up — soft-limit stop broken"
    );
    assert!(!got2.is_empty() && got2.len() <= NUM_BLOCKS);
    assert_eq!(hash_count2, got2.len());

    let mut reply_size2 = 0usize;
    let mut max_block_size = 0usize;
    for b in &got2 {
        let len = encode_detailed_momentum(b).unwrap().len();
        reply_size2 += len;
        max_block_size = max_block_size.max(len);
    }
    assert!(reply_size2 <= SOFT_RESPONSE_LIMIT + max_block_size);
}

// --- handler_getblocks_test.go gather unit tests -----------------------------

/// `TestGatherBlocks_DeduplicatesHashes`.
#[tokio::test]
async fn gather_blocks_deduplicates_hashes() {
    let hash1 = hash_hex("0100000000000000000000000000000000000000000000000000000000000000");
    let hash2 = hash_hex("0200000000000000000000000000000000000000000000000000000000000000");
    let raw = encode_hash_list(&[hash1, hash1, hash1, hash2]);
    let mut stream = RlpListStream::open(&raw, raw.len()).unwrap();

    let mut lookup_count = 0usize;
    let (blocks, hash_count, err) = gather_blocks_for_reply(&mut stream, |h| {
        lookup_count += 1;
        Some(make_test_momentum(h))
    })
    .await;
    assert!(err.is_none());
    assert_eq!(hash_count, 4);
    assert_eq!(lookup_count, 2);
    assert_eq!(blocks.len(), 2);
}

/// `TestGatherBlocks_ReplySizeCap`.
#[tokio::test]
async fn gather_blocks_reply_size_cap() {
    let large_hash = hash_hex("ff00000000000000000000000000000000000000000000000000000000000000");
    let large_block = make_large_momentum(large_hash, 3 * 1024 * 1024);
    let encoded = encode_detailed_momentum(&large_block).unwrap();
    assert!(encoded.len() > SOFT_RESPONSE_LIMIT);

    let trailing_hash =
        hash_hex("ee00000000000000000000000000000000000000000000000000000000000000");
    let raw = encode_hash_list(&[large_hash, trailing_hash]);
    let mut stream = RlpListStream::open(&raw, raw.len()).unwrap();

    let mut lookup_count = 0usize;
    let (blocks, hash_count, err) = gather_blocks_for_reply(&mut stream, |h| {
        lookup_count += 1;
        if h == large_hash {
            Some(Arc::clone(&large_block))
        } else {
            Some(make_test_momentum(h))
        }
    })
    .await;
    assert!(err.is_none());
    assert_eq!(blocks.len(), 1);
    assert_eq!(hash_count, 1);
    assert_eq!(lookup_count, 1);
}

/// `TestGatherBlocks_CapAccumulates`.
#[tokio::test]
async fn gather_blocks_cap_accumulates() {
    let small_hash = hash_hex("0100000000000000000000000000000000000000000000000000000000000000");
    let medium_hash = hash_hex("0200000000000000000000000000000000000000000000000000000000000000");
    let trailing_hash =
        hash_hex("0300000000000000000000000000000000000000000000000000000000000000");

    let small_block = make_test_momentum(small_hash);
    let medium_block = make_large_momentum(medium_hash, 2 * 1024 * 1024);
    let small_encoded = encode_detailed_momentum(&small_block).unwrap();
    let medium_encoded = encode_detailed_momentum(&medium_block).unwrap();
    assert!(
        small_encoded.len() + medium_encoded.len() > SOFT_RESPONSE_LIMIT,
        "fixture must exceed SOFT_RESPONSE_LIMIT across the first two blocks"
    );

    let raw = encode_hash_list(&[small_hash, medium_hash, trailing_hash]);
    let mut stream = RlpListStream::open(&raw, raw.len()).unwrap();

    let mut lookup_count = 0usize;
    let (blocks, hash_count, err) = gather_blocks_for_reply(&mut stream, |h| {
        lookup_count += 1;
        if h == small_hash {
            Some(Arc::clone(&small_block))
        } else if h == medium_hash {
            Some(Arc::clone(&medium_block))
        } else {
            Some(make_test_momentum(h))
        }
    })
    .await;
    assert!(err.is_none());
    assert_eq!(blocks.len(), 2);
    assert_eq!(hash_count, 2);
    assert_eq!(lookup_count, 2);
}

/// `TestGatherBlocks_MaxBlockFetchLimit`.
#[tokio::test]
async fn gather_blocks_max_block_fetch_limit() {
    let hashes: Vec<Hash> = (0..200u16)
        .map(|i| {
            let mut b = [0u8; 32];
            b[0] = (i & 0xff) as u8;
            b[1] = (i >> 8) as u8;
            Hash::from_bytes(&b).unwrap()
        })
        .collect();
    let raw = encode_hash_list(&hashes);
    let mut stream = RlpListStream::open(&raw, raw.len()).unwrap();
    let (blocks, hash_count, err) =
        gather_blocks_for_reply(&mut stream, |h| Some(make_test_momentum(h))).await;
    assert!(err.is_none());
    assert_eq!(blocks.len(), 128);
    assert_eq!(hash_count, 128);
}

/// `TestGatherBlocks_MaxBlocksRequestBound`.
#[tokio::test]
async fn gather_blocks_max_blocks_request_bound() {
    let hashes = unknown_hashes(MAX_BLOCKS_REQUEST + 10);
    let raw = encode_hash_list(&hashes);
    let mut stream = RlpListStream::open(&raw, raw.len()).unwrap();

    let mut lookup_count = 0usize;
    let (blocks, hash_count, err) = gather_blocks_for_reply(&mut stream, |_| {
        lookup_count += 1;
        None
    })
    .await;
    assert!(err.is_none());
    assert_eq!(hash_count, MAX_BLOCKS_REQUEST);
    assert_eq!(lookup_count, MAX_BLOCKS_REQUEST);
    assert!(blocks.is_empty());
}

/// `TestGatherBlocks_EmptyRequest`.
#[tokio::test]
async fn gather_blocks_empty_request() {
    let raw = encode_hash_list(&[]);
    let mut stream = RlpListStream::open(&raw, raw.len()).unwrap();
    let (blocks, hash_count, err) = gather_blocks_for_reply(&mut stream, |_| {
        panic!("get_block called for empty request");
    })
    .await;
    assert!(err.is_none());
    assert!(blocks.is_empty());
    assert_eq!(hash_count, 0);
}

/// `TestGatherBlocks_MissingBlocksSkipped`.
#[tokio::test]
async fn gather_blocks_missing_blocks_skipped() {
    let hash1 = hash_hex("0100000000000000000000000000000000000000000000000000000000000000");
    let hash2 = hash_hex("0200000000000000000000000000000000000000000000000000000000000000");
    let hash3 = hash_hex("0300000000000000000000000000000000000000000000000000000000000000");
    let raw = encode_hash_list(&[hash1, hash2, hash3]);
    let mut stream = RlpListStream::open(&raw, raw.len()).unwrap();

    let (blocks, hash_count, err) = gather_blocks_for_reply(&mut stream, |h| {
        if h == hash2 {
            None
        } else {
            Some(make_test_momentum(h))
        }
    })
    .await;
    assert!(err.is_none());
    assert_eq!(blocks.len(), 2);
    assert_eq!(hash_count, 3);
}

/// `TestMaxDetailedMomentumWireSize`.
#[test]
fn max_detailed_momentum_wire_size_fits_protocol_cap() {
    const _: () =
        assert!(MAX_DETAILED_MOMENTUM_WIRE_SIZE + SOFT_RESPONSE_LIMIT <= PROTOCOL_MAX_MSG_SIZE);
    let total = std::hint::black_box(MAX_DETAILED_MOMENTUM_WIRE_SIZE) + SOFT_RESPONSE_LIMIT;
    assert!(total <= PROTOCOL_MAX_MSG_SIZE);
}
